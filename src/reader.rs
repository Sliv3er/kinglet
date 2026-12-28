//! The second connection of an account. It loads the messages, so reading never waits for the
//! list, the filters or the unread counts. When nobody waits it loads ahead: the newest messages
//! and the lists of the other folders, until everything one is likely to click is on disk.

use crate::imap::{self, Caps, Conn, Emit, Job, LONG, NORMAL, Refused, within};
use crate::model::*;
use crate::store::Store;
use anyhow::{Context, Result, anyhow, bail};
use async_imap::imap_proto::{AttributeValue, MailboxDatum, Response, ResponseCode, Status, StatusAttribute};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// A message above this shows its text first and brings the attachments after.
const LARGE: u32 = 300_000;
const PIECE: u32 = 1_000_000;
/// Loaded ahead per question, so a click never waits long behind it.
const AHEAD: (usize, u32) = (8, 200_000);
/// The first page of a folder that was never opened.
const PEEK: u32 = 50;
/// Folders looked at with one question.
const FOLDERS: usize = 8;

pub enum Ask {
    /// The user waits for this one.
    Read { path: String, uid: u32, size: u32 },
    /// With their sizes, the most wanted first.
    Ahead { path: String, mails: Vec<(u32, u32)> },
    Counts(Vec<String>),
    /// Folders whose first page is worth having.
    Lists(Vec<String>),
}

pub struct Reader {
    pub account: Account,
    pub password: String,
    pub store: Option<Arc<Store>>,
    pub emit: Emit,
    pub worker: mpsc::UnboundedSender<Job>,
}

#[derive(Default)]
struct Plan {
    read: Option<(String, u32, u32)>,
    counts: Option<Vec<String>>,
    ahead: VecDeque<(String, Vec<(u32, u32)>)>,
    lists: VecDeque<String>,
    /// Steps of loading ahead so far.
    steps: usize,
}

impl Plan {
    fn add(&mut self, a: Ask) {
        match a {
            // Going through the list quickly asks for many messages, the last one matters. The
            // others are still likely to be opened.
            Ask::Read { path, uid, size } => {
                if let Some((p, u, s)) = self.read.replace((path, uid, size)) {
                    self.ahead.push_front((p, vec![(u, s)]));
                }
            }
            Ask::Counts(c) => self.counts = Some(c),
            Ask::Ahead { path, mails } => {
                self.ahead.push_front((path, mails));
                self.ahead.truncate(20);
            }
            Ask::Lists(l) => self.lists = l.into(),
        }
    }

    fn is_empty(&self) -> bool {
        self.read.is_none() && self.counts.is_none() && self.ahead.is_empty() && self.lists.is_empty()
    }
}

struct Line {
    session: Conn,
    caps: Caps,
    /// The selected folder and its validity.
    here: Option<(String, u32)>,
    /// How many messages the folders hold.
    sizes: HashMap<String, u32>,
    used: Instant,
}

impl Reader {
    pub async fn run(self, mut rx: mpsc::UnboundedReceiver<Ask>) {
        // Connected before the first click, not because of it.
        let first = self.connect().await;
        // A wrong password is not tried again and again, that locks accounts. A new one starts a
        // new reader.
        let mut refused = first.as_ref().err().filter(|e| e.is::<Refused>()).map(|e| format!("{e:#}"));
        let mut line = first.ok();
        let mut plan = Plan::default();
        let mut failures = 0;
        loop {
            if plan.is_empty() {
                match rx.recv().await {
                    Some(a) => plan.add(a),
                    None => return,
                }
            }
            while let Ok(a) = rx.try_recv() {
                plan.add(a);
            }
            let urgent = plan.read.take();
            if let Some(text) = &refused {
                plan = Plan::default();
                if let Some((path, uid, _)) = urgent {
                    (self.emit)(Event::Unreadable { path, uid, error: text.clone() });
                }
                continue;
            }
            let result = match &urgent {
                Some((path, uid, size)) => self.read(&mut line, path, *uid, *size, &mut plan, &mut rx).await,
                None => self.next(&mut line, &mut plan).await,
            };
            let Err(e) = result else {
                failures = 0;
                continue;
            };
            if e.is::<Refused>() {
                refused = Some(format!("{e:#}"));
            }
            let alive = imap::harmless(&e);
            if !alive {
                line = None;
            }
            failures += 1;
            match urgent {
                // Once more on a new connection, the old one can be dead since the computer slept.
                Some(r) if !alive && failures < 2 && !e.is::<Refused>() => plan.read = plan.read.take().or(Some(r)),
                Some((path, uid, _)) => {
                    failures = 0;
                    (self.emit)(Event::Unreadable { path, uid, error: format!("{e:#}") });
                }
                None if !alive && refused.is_none() => tokio::time::sleep(Duration::from_secs(2 * failures.min(30))).await,
                None => {}
            }
        }
    }

    async fn connect(&self) -> Result<Line> {
        let caps = self.store.as_ref().and_then(|s| s.note("caps"));
        let (session, caps) = imap::connect(&self.account, &self.password, caps).await?;
        Ok(Line { session, caps, here: None, sizes: HashMap::new(), used: Instant::now() })
    }

    async fn line<'a>(&self, line: &'a mut Option<Line>) -> Result<&'a mut Line> {
        if let Some(l) = line
            && l.used.elapsed() > NORMAL
            && within(Duration::from_secs(5), l.session.noop()).await.is_err()
        {
            *line = None;
        }
        if line.is_none() {
            *line = Some(self.connect().await?);
        }
        let l = line.as_mut().unwrap();
        l.used = Instant::now();
        Ok(l)
    }

    async fn read(&self, line: &mut Option<Line>, path: &str, uid: u32, size: u32, plan: &mut Plan, rx: &mut mpsc::UnboundedReceiver<Ask>) -> Result<()> {
        let show = |raw: Vec<u8>, partial| (self.emit)(Event::Body { path: path.into(), uid, raw: Arc::new(raw), partial });
        if let Some(raw) = self.store.as_ref().and_then(|s| s.body(path, uid)) {
            show(raw, false);
            return Ok(());
        }
        let l = self.line(line).await?;
        const GONE: &str = "This message is no longer on the server";
        let mut raw;
        if size <= LARGE {
            raw = fetch(l, path, &uid.to_string(), "(UID BODY.PEEK[])").await?.remove(&uid).context(GONE)?;
        } else {
            raw = fetch(l, path, &uid.to_string(), &format!("(UID BODY.PEEK[]<0.{LARGE}>)")).await?.remove(&uid).context(GONE)?;
            show(raw.clone(), true);
            let mut more = raw.len() as u32 >= LARGE;
            while more {
                while let Ok(a) = rx.try_recv() {
                    plan.add(a);
                }
                if plan.read.as_ref().is_some_and(|(p, u, _)| (p.as_str(), *u) != (path, uid)) {
                    // Someone waits for another message by now.
                    return Ok(());
                }
                let what = format!("(UID BODY.PEEK[]<{}.{PIECE}>)", raw.len());
                let piece = fetch(l, path, &uid.to_string(), &what).await?.remove(&uid).unwrap_or_default();
                more = piece.len() as u32 >= PIECE;
                raw.extend(piece);
            }
        }
        if let Some(s) = &self.store {
            let validity = l.here.as_ref().map_or(0, |(_, v)| *v);
            s.save_bodies(path, validity, &[(uid, &raw)]);
        }
        show(raw, false);
        Ok(())
    }

    /// One step of the work nobody waits for.
    async fn next(&self, line: &mut Option<Line>, plan: &mut Plan) -> Result<()> {
        if let Some(paths) = plan.counts.take() {
            let l = self.line(line).await?;
            let counts = count(l, &paths).await?;
            let _ = self.worker.send(Job::Counted(counts));
            return Ok(());
        }
        let Some(store) = &self.store else {
            *plan = Plan::default();
            return Ok(());
        };
        // The newest messages first, then a look at every folder, then the rest.
        let turn = plan.lists.is_empty() || plan.steps < 2;
        plan.steps += 1;
        if let Some((path, mut mails)) = if turn { plan.ahead.pop_front() } else { None } {
            let have = store.bodies(&path);
            mails.retain(|(u, size)| !have.contains(u) && *size <= LARGE);
            let (mut now, mut total) = (Vec::new(), 0);
            while let Some((u, size)) = mails.first().copied() {
                if now.len() == AHEAD.0 || (total + size > AHEAD.1 && !now.is_empty()) {
                    break;
                }
                (total, now) = (total + size, [now, vec![u.to_string()]].concat());
                mails.remove(0);
            }
            if now.is_empty() {
                return Ok(());
            }
            let l = self.line(line).await?;
            let found = fetch(l, &path, &now.join(","), "(UID BODY.PEEK[])").await?;
            let bodies: Vec<(u32, &[u8])> = found.iter().map(|(u, b)| (*u, b.as_slice())).collect();
            store.save_bodies(&path, l.here.as_ref().map_or(0, |(_, v)| *v), &bodies);
            if !mails.is_empty() {
                plan.ahead.push_front((path, mails));
            }
        } else {
            plan.lists.retain(|p| !store.has_list(p));
            let some: Vec<String> = plan.lists.drain(..plan.lists.len().min(FOLDERS)).collect();
            let l = self.line(line).await?;
            let asks: Vec<(String, String)> = some
                .into_iter()
                .map(|p| {
                    let first = l.sizes.get(&p).map_or(1, |n| n.saturating_sub(PEEK - 1).max(1));
                    (p, format!("FETCH {first}:* {}", imap::LINE))
                })
                .collect();
            for (seen, (path, _)) in visit(l, &asks).await?.into_iter().zip(&asks) {
                let mails: Vec<Envelope> = seen.found.iter().filter_map(Found::envelope).collect();
                // The user may have opened the folder in the meantime, then its list is better.
                if seen.opened && !store.has_list(path) {
                    store.save_list(path, seen.validity, seen.exists as usize > seen.found.len(), &mails.iter().collect::<Vec<_>>(), &[], true);
                }
            }
        }
        Ok(())
    }
}

/// What a folder answered.
#[derive(Default)]
struct Seen {
    opened: bool,
    validity: u32,
    exists: u32,
    found: Vec<Found>,
}

#[derive(Default)]
struct Found {
    uid: u32,
    size: u32,
    date: String,
    flags: Vec<String>,
    header: Option<Vec<u8>>,
    body: Option<Vec<u8>>,
}

impl Found {
    fn new(attributes: &[AttributeValue]) -> Found {
        let mut f = Found::default();
        for a in attributes {
            match a {
                AttributeValue::Uid(u) => f.uid = *u,
                AttributeValue::Rfc822Size(n) => f.size = *n,
                AttributeValue::InternalDate(d) => f.date = d.to_string(),
                AttributeValue::Flags(l) => f.flags = l.iter().map(|x| x.to_string()).collect(),
                AttributeValue::BodySection { section: None, data: Some(d), .. } => f.body = Some(d.to_vec()),
                AttributeValue::BodySection { data: Some(d), .. } => f.header = Some(d.to_vec()),
                _ => {}
            }
        }
        f
    }

    fn envelope(&self) -> Option<Envelope> {
        let is = |name: &str| self.flags.iter().any(|f| f.eq_ignore_ascii_case(name));
        if is("\\Deleted") || self.uid == 0 {
            return None;
        }
        let mut e = crate::mime::envelope(self.header.as_ref()?, self.uid);
        (e.seen, e.flagged, e.answered, e.size) = (is("\\Seen"), is("\\Flagged"), is("\\Answered"), self.size);
        if let Ok(d) = chrono::DateTime::parse_from_str(self.date.trim(), "%d-%b-%Y %H:%M:%S %z") {
            e.date = d.timestamp();
        }
        Some(e)
    }
}

/// Opens folders without changing anything in them and asks each one thing. All questions leave
/// at once, so many folders take no longer than one.
async fn visit(l: &mut Line, asks: &[(String, String)]) -> Result<Vec<Seen>> {
    let mut tags = Vec::new();
    for (path, what) in asks {
        let name = quoted(path);
        // Already there: opening again would only cost time.
        let open = (l.here.as_ref().is_none_or(|(p, _)| p != path)).then(|| format!("EXAMINE {name}"));
        l.here = None;
        let open = match open {
            Some(c) => Some(l.session.run_command(c).await?.0),
            None => None,
        };
        tags.push((open, l.session.run_command(what).await?.0));
    }
    let mut all: Vec<Seen> = Vec::new();
    let mut trouble = None;
    for (open, ask) in &tags {
        let mut seen = Seen { opened: open.is_none(), ..Default::default() };
        loop {
            let r = within(LONG, l.session.read_response()).await?.ok_or_else(|| std::io::Error::from(std::io::ErrorKind::UnexpectedEof))?;
            match r.parsed() {
                Response::Done { tag, status, .. } if Some(&tag.0) == open.as_ref() => seen.opened = *status == Status::Ok,
                Response::Done { tag, status, outcome } if tag.0 == *ask => {
                    // An empty folder answers a question about its messages with an error.
                    if *status != Status::Ok && seen.exists > 0 {
                        trouble = Some(outcome.information.as_deref().unwrap_or("the server refused").to_string());
                    }
                    break;
                }
                Response::Data { outcome, .. } => {
                    if let Some(ResponseCode::UidValidity(v)) = &outcome.code {
                        seen.validity = *v;
                    }
                }
                Response::MailboxData(MailboxDatum::Exists(n)) => seen.exists = *n,
                Response::Fetch(_, a) => {
                    let f = Found::new(a);
                    // Changes made elsewhere are reported in between, they have no content.
                    if f.uid > 0 && (f.body.is_some() || f.header.is_some()) {
                        seen.found.push(f);
                    }
                }
                _ => {}
            }
        }
        all.push(seen);
    }
    match trouble {
        Some(t) => Err(anyhow!(t)),
        None => Ok(all),
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

async fn fetch(l: &mut Line, path: &str, set: &str, what: &str) -> Result<HashMap<u32, Vec<u8>>> {
    let before = l.here.clone().filter(|(p, _)| p == path);
    let seen = visit(l, &[(path.to_string(), format!("UID FETCH {set} {what}"))]).await?.remove(0);
    if !seen.opened {
        bail!("The folder could not be opened");
    }
    l.here = before.or(Some((path.into(), seen.validity)));
    Ok(seen.found.into_iter().filter_map(|f| Some((f.uid, f.body?))).collect())
}

/// The unread messages of many folders, with one question or with all questions at once.
async fn count(l: &mut Line, paths: &[String]) -> Result<Vec<(String, u32)>> {
    let mut counts = Vec::new();
    let mut open = HashSet::new();
    if l.caps.list_status {
        open.insert(l.session.run_command("LIST \"\" \"*\" RETURN (STATUS (MESSAGES UNSEEN))").await?.0);
    } else {
        for p in paths {
            open.insert(l.session.run_command(format!("STATUS {} (MESSAGES UNSEEN)", quoted(p))).await?.0);
        }
    }
    let answers = async {
        while !open.is_empty() {
            let r = l.session.read_response().await?.context("connection closed")?;
            match r.parsed() {
                // A folder that cannot be counted is not a problem.
                Response::Done { tag, .. } => _ = open.remove(&tag.0),
                Response::MailboxData(MailboxDatum::Status { mailbox, status }) => {
                    let path = if mailbox.eq_ignore_ascii_case("INBOX") { "INBOX" } else { mailbox.as_ref() };
                    if let Some(n) = status.iter().find_map(|s| if let StatusAttribute::Messages(n) = s { Some(*n) } else { None }) {
                        l.sizes.insert(path.into(), n);
                    }
                    let unread = status.iter().find_map(|s| match s {
                        StatusAttribute::Unseen(n) => Some(*n),
                        _ => None,
                    });
                    if let Some(n) = unread {
                        counts.push((path.to_string(), n));
                    }
                }
                _ => {}
            }
        }
        anyhow::Ok(())
    };
    within(NORMAL, answers).await?;
    counts.retain(|(p, _)| paths.contains(p));
    Ok(counts)
}
