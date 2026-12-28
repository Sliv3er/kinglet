//! The mail engine. Each account has two connections, as in Thunderbird: one works through
//! commands in order, the other stays in IDLE on the inbox and reports changes at once.

use crate::filters::{Action, Facts, Filter, Shared, When};
use crate::model::*;
use crate::net::{self, Stream};
use crate::reader::{Ask, Reader};
use crate::store::Store;
use crate::{config, filters, local, mime, smtp, utf7};
use anyhow::{Context, Result, anyhow, bail};
use async_imap::extensions::idle::IdleResponse;
use async_imap::types::{Flag as ImapFlag, Mailbox, NameAttribute};
use async_imap::{Client, Session};
use futures::TryStreamExt;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::time::timeout;

pub type Conn = Session<Box<dyn Stream>>;

/// Messages fetched at a time.
pub const PAGE: u32 = 100;
/// So many messages of a folder come in by themselves.
const FILL: usize = 1500;
const SHORT: Duration = Duration::from_secs(20);
pub const NORMAL: Duration = Duration::from_secs(60);
pub const LONG: Duration = Duration::from_secs(300);
/// Between two runs of the periodic filters.
const PERIOD: Duration = Duration::from_secs(600);

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

/// The server said no to the name or password.
#[derive(Debug)]
pub struct Refused(String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}

pub async fn within<T, E: Into<anyhow::Error>>(limit: Duration, f: impl Future<Output = Result<T, E>>) -> Result<T> {
    match timeout(limit, f).await {
        Ok(r) => r.map_err(Into::into),
        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the server stopped answering").into()),
    }
}

/// True when the connection can still be used after this error: the server only said no.
pub fn harmless(e: &anyhow::Error) -> bool {
    use async_imap::error::Error::*;
    match e.downcast_ref::<async_imap::error::Error>() {
        Some(e) => matches!(e, No(_) | Bad(_) | Validate(_) | Append),
        None => !e.is::<std::io::Error>(),
    }
}

/// Connects up to the greeting. The password is not needed yet.
async fn reach(server: &Server) -> Result<Client<Box<dyn Stream>>> {
    server.check()?;
    let host = server.host.as_str();
    let greeting = async |client: &mut Client<Box<dyn Stream>>| -> Result<()> {
        let hello = within(SHORT, client.read_response()).await.with_context(|| format!("{host} stopped answering"))?;
        hello.with_context(|| format!("{host} closed the connection"))?;
        Ok(())
    };
    let plain: Box<dyn Stream> = Box::new(net::dial(host, server.port).await?);
    Ok(match server.security {
        Security::Tls => {
            let mut c = Client::new(net::secure(host, plain).await?);
            greeting(&mut c).await?;
            c
        }
        Security::StartTls => {
            let mut c = Client::new(plain);
            greeting(&mut c).await?;
            within(SHORT, c.run_command_and_check_ok("STARTTLS", None)).await?;
            Client::new(net::secure(host, c.into_inner()).await?)
        }
        Security::None => {
            let mut c = Client::new(plain);
            greeting(&mut c).await?;
            c
        }
    })
}

/// Hands over name and password in UTF-8, which `LOGIN` has no way to say.
struct Plain(Option<String>);
impl async_imap::Authenticator for Plain {
    type Response = String;
    fn process(&mut self, _: &[u8]) -> String {
        self.0.take().unwrap_or_default()
    }
}

/// `known` are the abilities of the server from an earlier time, which saves asking again.
pub async fn connect(account: &Account, password: &str, known: Option<Caps>) -> Result<(Conn, Caps)> {
    let host = account.imap.host.as_str();
    let client = reach(&account.imap).await?;
    // Google shows app passwords in groups of four, the spaces are not part of them.
    let password = if account.is_gmail() { password.replace(char::is_whitespace, "") } else { password.into() };
    let sign_in = async {
        if password.is_ascii() && account.user.is_ascii() {
            return client.login_with_capabilities(&account.user, &password).await;
        }
        let both = Plain(Some(format!("\0{}\0{password}", account.user)));
        client.authenticate("PLAIN", both).await.map(|s| (s, None))
    };
    match timeout(SHORT, sign_in).await {
        Ok(Ok((mut session, told))) => {
            let caps = match (told, known) {
                (Some(c), _) => Caps::of(&c),
                (None, Some(c)) => c,
                (None, None) => Caps::of(&within(SHORT, session.capabilities()).await?),
            };
            return Ok((session, caps));
        }
        Ok(Err((e, client))) => {
            if let async_imap::error::Error::No(text) = &e
                && !text.contains("UNAVAILABLE")
            {
                return Err(Refused(refusal(account, text)).into());
            }
            drop(client);
            return Err(anyhow::Error::from(e).context(format!("{host} did not accept the sign-in")));
        }
        Err(_) => bail!("{host} stopped answering during the sign-in"),
    }
}

fn refusal(account: &Account, text: &str) -> String {
    if account.is_gmail() {
        return "Gmail refused the password. It needs an app password, not your Google password".into();
    }
    if account.imap.host.starts_with("imap.ionos.") || account.imap.host.contains("1und1") {
        return "1&1 / IONOS refused the password. Use the one of this mailbox, not the one of the customer account".into();
    }
    // `code: None, info: Some("...")` is how the crate spells the answer of the server.
    let said = text.split("info: Some(\"").nth(1).and_then(|t| t.split("\")").next()).unwrap_or(text);
    let said = said.trim();
    // Without the code for programs in front: `[AUTHENTICATIONFAILED] Invalid credentials`.
    let said = said.strip_prefix('[').and_then(|s| s.split_once(']')).map_or(said, |(_, rest)| rest.trim());
    let said = said.trim_end_matches('.');
    if said.is_empty() {
        return format!("{} refused the name or password", account.imap.host);
    }
    format!("{} refused the name or password: {said}", account.imap.host)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Caps {
    idle: bool,
    moves: bool,
    uidplus: bool,
    pub list_status: bool,
}

impl Caps {
    fn of(c: &async_imap::types::Capabilities) -> Caps {
        Caps { idle: c.has_str("IDLE"), moves: c.has_str("MOVE"), uidplus: c.has_str("UIDPLUS"), list_status: c.has_str("LIST-STATUS") }
    }
}

pub enum Job {
    Cmd(Cmd),
    /// The SMTP server took the message, what follows is filing.
    Sent { ticket: u32, raw: Vec<u8>, mail: Box<Outgoing> },
    /// Filters for a sent message, once its copy with this Message-ID is in the Sent folder.
    AfterSending { id: String, tries: u32 },
    /// Brings the folder on screen up to date, whichever it is by then.
    Again,
    /// The reader counted the unread messages.
    Counted(Vec<(String, u32)>),
}

/// A running account. Dropping it closes its connections.
pub struct Engine {
    tx: mpsc::UnboundedSender<Job>,
    reader: mpsc::UnboundedSender<Ask>,
    store: Option<Arc<Store>>,
    /// The folders on this computer instead of a server.
    local: bool,
    tasks: Vec<tokio::task::AbortHandle>,
}

impl Engine {
    pub fn start(rt: &tokio::runtime::Handle, account: Account, password: String, filters: Shared, emit: Emit) -> Engine {
        let (tx, rx) = mpsc::unbounded_channel();
        let (reader, asks) = mpsc::unbounded_channel();
        let store = Store::open(&account.id);
        // What is known from last time is on screen before the first connection.
        let folders = store.as_ref().map(|s| s.folders()).unwrap_or_default();
        if !folders.is_empty() {
            emit(Event::Folders(folders.clone()));
        }
        let worker = Worker {
            mark: config::mark(&account.id),
            known: None,
            forwarded: HashSet::new(),
            spared: HashSet::new(),
            filters,
            account: account.clone(),
            password: password.clone(),
            emit: emit.clone(),
            tx: tx.clone(),
            reader: reader.clone(),
            store: store.clone(),
            session: None,
            caps: Caps::default(),
            used: Instant::now(),
            refused: None,
            selected: None,
            folders,
            open: HashMap::new(),
            current: None,
        };
        let idle = watch_inbox(account.clone(), password.clone(), store.clone(), tx.clone());
        let ahead = Reader { account, password, store: store.clone(), emit, worker: tx.clone() }.run(asks);
        let tasks = vec![rt.spawn(worker.run(rx)).abort_handle(), rt.spawn(idle).abort_handle(), rt.spawn(ahead).abort_handle()];
        let engine = Engine { tx, reader, store, local: false, tasks };
        engine.send(Cmd::Start);
        engine
    }

    /// The local folders, which take the same commands as an account.
    pub fn local(rt: &tokio::runtime::Handle, emit: Emit) -> Engine {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (reader, mut asks) = mpsc::unbounded_channel();
        let work = async move {
            emit(Event::State(State::Online));
            emit(Event::Folders(local::folders()));
            loop {
                let result = tokio::select! {
                    job = rx.recv() => match job {
                        Some(Job::Cmd(c)) => at_home(c),
                        Some(_) => continue,
                        None => return,
                    },
                    ask = asks.recv() => match ask {
                        Some(Ask::Read { path, uid, .. }) => {
                            emit(match local::body(uid) {
                                Some(raw) => Event::Body { path, uid, raw: Arc::new(raw), partial: false },
                                None => Event::Unreadable { path, uid, error: "This message is no longer here".into() },
                            });
                            continue;
                        }
                        Some(_) => continue,
                        None => return,
                    },
                };
                // Also after an error, the window may have shown the change already.
                if let Err(e) = result.and_then(|()| {
                    emit(Event::List { path: local::TRASH.into(), mails: Arc::new(local::list()?), more: false });
                    Ok(())
                }) {
                    emit(Event::Failed(format!("{e:#}")));
                }
            }
        };
        let tasks = vec![rt.spawn(work).abort_handle()];
        let engine = Engine { tx, reader, store: None, local: true, tasks };
        engine.send(Cmd::Start);
        engine
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = match cmd {
            Cmd::Read { path, uid, size } => self.reader.send(Ask::Read { path, uid, size }).is_ok(),
            Cmd::Ahead { path, mails } => self.reader.send(Ask::Ahead { path, mails }).is_ok(),
            c => self.tx.send(Job::Cmd(c)).is_ok(),
        };
    }

    /// The list of a folder as it was last time, without asking the server.
    pub fn list(&self, path: &str) -> Option<(Arc<Vec<Envelope>>, bool)> {
        if self.local {
            return Some((Arc::new(local::list().ok()?), false));
        }
        let s = self.store.as_ref()?.list(path)?;
        Some((Arc::new(newest_first(&s.mails)), s.more))
    }

    pub fn body(&self, path: &str, uid: u32) -> Option<Arc<Vec<u8>>> {
        if self.local {
            return local::body(uid).map(Arc::new);
        }
        self.store.as_ref()?.body(path, uid).map(Arc::new)
    }
}

/// A command for the local folders.
fn at_home(c: Cmd) -> Result<()> {
    match c {
        Cmd::SetFlag { uids, flag, on, .. } => local::flag(&uids, flag, on),
        Cmd::Delete { uids, .. } => local::remove(&uids),
        _ => Ok(()),
    }
}

fn newest_first(mails: &BTreeMap<u32, Envelope>) -> Vec<Envelope> {
    let mut mails: Vec<_> = mails.values().cloned().collect();
    mails.sort_by_key(|m| std::cmp::Reverse((m.date, m.uid)));
    mails
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|t| t.abort());
    }
}

/// Holds the connection that waits for news. Ends only when the password is refused.
async fn watch_inbox(account: Account, password: String, store: Option<Arc<Store>>, tx: mpsc::UnboundedSender<Job>) {
    let (mut wait, mut first) = (5, true);
    loop {
        let connected = Instant::now();
        let e = match watch_once(&account, &password, store.as_ref().and_then(|s| s.note("caps")), &tx, first).await {
            Ok(never) => match never {},
            Err(e) => e,
        };
        first = false;
        if e.is::<Refused>() {
            return;
        }
        // A connection that held for a while was fine, so the first retry comes quickly.
        if connected.elapsed() > Duration::from_secs(120) {
            wait = 5;
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = (wait * 2).min(300);
    }
}

async fn watch_once(
    account: &Account,
    password: &str,
    known: Option<Caps>,
    tx: &mpsc::UnboundedSender<Job>,
    first: bool,
) -> Result<std::convert::Infallible> {
    let (mut session, caps) = connect(account, password, known).await?;
    within(SHORT, session.select("INBOX")).await?;
    let send = |c| tx.send(Job::Cmd(c)).map_err(|_| anyhow!("closed"));
    if !first {
        send(Cmd::Start)?;
    }
    send(Cmd::Refresh("INBOX".into()))?;
    loop {
        if !caps.idle {
            tokio::time::sleep(Duration::from_secs(60)).await;
            within(SHORT, session.noop()).await?;
            send(Cmd::Refresh("INBOX".into()))?;
            continue;
        }
        let mut idle = session.idle();
        within(SHORT, idle.init()).await?;
        // Restarted often, because a computer that slept keeps a connection that is long dead.
        let answer = idle.wait_with_timeout(LONG).0.await?;
        if matches!(answer, IdleResponse::ManualInterrupt) {
            bail!("connection closed");
        }
        session = within(SHORT, idle.done()).await?;
        if matches!(answer, IdleResponse::NewData(_)) {
            send(Cmd::Refresh("INBOX".into()))?;
        }
    }
}

/// What is known of a folder that was opened.
#[derive(Default)]
struct Open {
    validity: Option<u32>,
    mails: BTreeMap<u32, Envelope>,
    more: bool,
    /// A digest of every message as it is on disk, to write only what changed. None when
    /// nothing on disk can be used.
    saved: Option<HashMap<u32, u64>>,
    saved_more: bool,
}

fn digest(e: &Envelope) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    e.hash(&mut h);
    h.finish()
}

struct Worker {
    account: Account,
    password: String,
    emit: Emit,
    tx: mpsc::UnboundedSender<Job>,
    reader: mpsc::UnboundedSender<Ask>,
    store: Option<Arc<Store>>,
    session: Option<Conn>,
    caps: Caps,
    used: Instant,
    refused: Option<String>,
    selected: Option<String>,
    folders: Vec<Folder>,
    open: HashMap<String, Open>,
    /// The folder the window shows, kept up to date.
    current: Option<String>,
    filters: Shared,
    /// The validity of the inbox and the last message the filters have seen.
    mark: Option<(u32, u32)>,
    /// The inbox as the periodic filters know it, so they load every message only once.
    known: Option<(u32, HashMap<u32, Facts>)>,
    /// Which filter forwarded which message. A command that is repeated after a lost
    /// connection must not send twice.
    forwarded: HashSet<(String, u32)>,
    /// The Message-ID of mail the user put back into the inbox. The filters let it pass.
    spared: HashSet<String>,
}

impl Worker {
    fn emit(&self, e: Event) {
        (self.emit)(e)
    }

    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Job>) {
        let mut queue = VecDeque::new();
        let mut tick = tokio::time::interval(LONG);
        tick.reset();
        let mut period = tokio::time::interval(PERIOD);
        period.reset();
        loop {
            if queue.is_empty() {
                tokio::select! {
                    job = rx.recv() => match job {
                        Some(j) => queue.push_back(j),
                        None => return,
                    },
                    _ = period.tick() => queue.push_back(Job::Cmd(Cmd::Periodic)),
                    _ = tick.tick() => {
                        queue.push_back(Job::Cmd(Cmd::Counts));
                        queue.push_back(Job::Again);
                    }
                }
            }
            while let Ok(j) = rx.try_recv() {
                queue.push_back(j);
            }
            // What the user just did comes before looking for news.
            let at = queue.iter().position(|j| !matches!(j, Job::Again | Job::Cmd(Cmd::Refresh(_) | Cmd::Counts | Cmd::Periodic | Cmd::Fill(_)))).filter(|_| self.session.is_some());
            let Some(job) = queue.remove(at.unwrap_or(0)) else { continue };
            // Going through the list quickly asks for many messages, only the last one matters.
            let overtaken = match &job {
                Job::Cmd(Cmd::Refresh(p)) => {
                    queue.iter().any(|j| matches!(j, Job::Cmd(Cmd::Refresh(q)) if p == q || (p != "INBOX" && q != "INBOX")))
                }
                // Older messages come in while there is nothing else to do.
                Job::Cmd(Cmd::Fill(p)) if queue.iter().any(|j| matches!(j, Job::Cmd(Cmd::Fill(q)) if p == q)) => true,
                Job::Cmd(Cmd::Fill(_)) if queue.iter().any(|j| !matches!(j, Job::Cmd(Cmd::Fill(_)))) => {
                    queue.push_back(job);
                    continue;
                }
                _ => false,
            };
            if !overtaken {
                self.job(job).await;
            }
        }
    }

    async fn job(&mut self, job: Job) {
        let cmd = match job {
            Job::Sent { ticket, raw, mail } => return self.file_sent(ticket, raw, *mail).await,
            Job::AfterSending { id, tries } => return self.after_sending(id, tries).await,
            Job::Counted(counts) => return self.counted(counts),
            Job::Again => match self.current.clone().filter(|p| p != "INBOX") {
                Some(p) => Cmd::Refresh(p),
                None => return,
            },
            Job::Cmd(Cmd::Send { ticket, mail }) => return self.dispatch(ticket, mail),
            Job::Cmd(Cmd::SaveDraft { ticket, mail }) => {
                let result = self.save_draft(&mail).await;
                self.emit(match result {
                    Ok(note) => Event::Done { ticket, note },
                    Err(e) => Event::Undone { ticket, error: format!("{e:#}") },
                });
                return;
            }
            Job::Cmd(c) => c,
        };
        if matches!(cmd, Cmd::RunFilters { .. }) {
            self.forwarded.clear();
        }
        let result = self.retry(&cmd).await;
        let Err(e) = result else { return };
        let background = matches!(cmd, Cmd::Start | Cmd::Counts | Cmd::Periodic | Cmd::Fill(_));
        if !background && self.refused.is_none() {
            self.emit(Event::Failed(format!("{e:#}")));
        }
        // The list showed the change before the server confirmed it: show the truth again.
        if let Cmd::SetFlag { path, .. } | Cmd::Move { path, .. } | Cmd::Delete { path, .. } | Cmd::Archive { path, .. } = &cmd {
            self.publish(path);
        }
    }

    /// Runs a command, once more on a new connection when the old one was dead.
    async fn retry(&mut self, cmd: &Cmd) -> Result<()> {
        let had = self.session.is_some();
        match self.command(cmd).await {
            Err(e) if !harmless(&e) => {
                self.session = None;
                self.selected = None;
                if had && self.command(cmd).await.is_ok() {
                    return Ok(());
                }
                if self.session.is_none() {
                    return Err(e);
                }
                self.emit(Event::State(State::Offline(format!("{e:#}"))));
                self.session = None;
                self.selected = None;
                Err(e)
            }
            r => r,
        }
    }

    async fn session(&mut self) -> Result<&mut Conn> {
        if let Some(text) = &self.refused {
            return Err(Refused(text.clone()).into());
        }
        if self.used.elapsed() > NORMAL
            && let Some(s) = &mut self.session
            && within(Duration::from_secs(8), s.noop()).await.is_err()
        {
            self.session = None;
        }
        if self.session.is_none() {
            self.selected = None;
            self.emit(Event::State(State::Connecting));
            match connect(&self.account, &self.password, self.store.as_ref().and_then(|s| s.note("caps"))).await {
                Ok((s, caps)) => {
                    if let Some(store) = &self.store
                        && store.note("caps") != Some(caps)
                    {
                        store.set_note("caps", &caps);
                    }
                    (self.session, self.caps) = (Some(s), caps);
                    self.emit(Event::State(State::Online));
                }
                Err(e) => {
                    let text = format!("{e:#}");
                    if e.is::<Refused>() {
                        self.refused = Some(text.clone());
                        self.emit(Event::State(State::Refused(text)));
                    } else {
                        self.emit(Event::State(State::Offline(text)));
                    }
                    return Err(e);
                }
            }
        }
        self.used = Instant::now();
        Ok(self.session.as_mut().unwrap())
    }

    async fn select(&mut self, path: &str) -> Result<&mut Conn> {
        self.session().await?;
        if self.selected.as_deref() != Some(path) {
            self.selected = None;
            within(NORMAL, self.session().await?.select(path)).await?;
            self.selected = Some(path.into());
        }
        Ok(self.session.as_mut().unwrap())
    }

    async fn command(&mut self, cmd: &Cmd) -> Result<()> {
        match cmd {
            Cmd::Start => {
                // The inbox first when there is something to show around it already.
                if self.folders.is_empty() {
                    self.list_folders().await?;
                    self.refresh("INBOX").await?;
                } else {
                    self.refresh("INBOX").await?;
                    self.list_folders().await?;
                }
                self.count();
                let paths = self.folders.iter().filter(|f| f.selectable && f.path != "INBOX").map(|f| f.path.clone());
                let _ = self.reader.send(Ask::Lists(paths.take(200).collect()));
                Ok(())
            }
            Cmd::Counts => {
                self.count();
                Ok(())
            }
            Cmd::Fill(path) => self.fill(path).await,
            Cmd::Refresh(path) => self.refresh(path).await,
            Cmd::Older(path) => self.older(path).await,
            Cmd::SetFlag { path, uids, flag, on } => self.set_flag(path, uids, *flag, *on).await,
            Cmd::Move { path, uids, to } => self.move_to(path, uids, to).await,
            Cmd::Delete { path, uids } => match self.special(Kind::Trash).await? {
                Some(trash) if trash != *path => self.move_to(path, uids, &trash).await,
                Some(_) => self.erase(path, uids).await,
                None => bail!("This account has no Trash folder, nothing was deleted"),
            },
            Cmd::Archive { path, uids } => {
                let mut left = uids.clone();
                let rules = self.rules(|w| w.archiving);
                if !rules.is_empty() {
                    let mut mails = self.facts(path, uids).await?;
                    let done = self.apply(path, &mut mails, &rules).await?;
                    left.retain(|u| !done.gone.contains(u));
                    if !done.gone.is_empty() {
                        self.gone(path, &Vec::from_iter(done.gone.iter().copied())).await?;
                    }
                    self.sorted(done, false).await?;
                }
                if left.is_empty() {
                    return Ok(());
                }
                let to = self.archive().await?;
                self.move_to(path, &left, &to).await
            }
            Cmd::Restore(mails) => self.restore(mails).await,
            Cmd::RunFilters { path, uids, filters } => self.run_filters(path, uids.as_deref(), filters).await,
            Cmd::Periodic => self.periodic().await,
            Cmd::Send { .. } | Cmd::SaveDraft { .. } | Cmd::Read { .. } | Cmd::Ahead { .. } => unreachable!("handled elsewhere"),
        }
    }

    /// The Archive folder, made when there is none. Gmail archives by leaving a message in All Mail.
    async fn archive(&mut self) -> Result<String> {
        for kind in [Kind::Archive, Kind::All] {
            if let Some(p) = self.special(kind).await? {
                return Ok(p);
            }
        }
        within(NORMAL, self.session().await?.create("Archive")).await?;
        self.list_folders().await?;
        Ok("Archive".into())
    }

    async fn special(&mut self, kind: Kind) -> Result<Option<String>> {
        if self.folders.is_empty() {
            self.list_folders().await?;
        }
        Ok(self.folders.iter().find(|f| f.kind == kind && f.selectable).map(|f| f.path.clone()))
    }

    async fn list_folders(&mut self) -> Result<()> {
        let s = self.session().await?;
        let names: Vec<_> =
            within(NORMAL, async { s.list(Some(""), Some("\"*\"")).await?.try_collect::<Vec<_>>().await }).await?;
        let raw = names
            .iter()
            .map(|n| Raw {
                path: n.name().to_string(),
                delimiter: n.delimiter().unwrap_or("/").to_string(),
                selectable: !n.attributes().contains(&NameAttribute::NoSelect)
                    && !n.attributes().iter().any(|a| matches!(a, NameAttribute::Extension(x) if x.eq_ignore_ascii_case("\\NonExistent"))),
                kind: n.attributes().iter().find_map(|a| match a {
                    NameAttribute::Drafts => Some(Kind::Drafts),
                    NameAttribute::Sent => Some(Kind::Sent),
                    NameAttribute::Archive => Some(Kind::Archive),
                    NameAttribute::Junk => Some(Kind::Junk),
                    NameAttribute::Trash => Some(Kind::Trash),
                    NameAttribute::All => Some(Kind::All),
                    _ => None,
                }),
            })
            .collect();
        let old: HashMap<_, _> = self.folders.iter().map(|f| (f.path.clone(), f.unread)).collect();
        self.folders = arrange(raw);
        for f in &mut self.folders {
            f.unread = old.get(&f.path).copied().unwrap_or(0);
        }
        self.emit(Event::Folders(self.folders.clone()));
        self.keep_folders();
        Ok(())
    }

    fn keep_folders(&self) {
        if let Some(s) = &self.store
            && s.folders() != self.folders
        {
            s.set_note("folders", &self.folders);
        }
    }

    /// Asks the reader for the unread messages of all folders.
    fn count(&self) {
        // Unread mail in Trash, Junk or All Mail is not news.
        let paths: Vec<_> = self
            .folders
            .iter()
            .filter(|f| f.selectable && matches!(f.kind, Kind::Inbox | Kind::Plain | Kind::Archive))
            .map(|f| f.path.clone())
            .collect();
        let _ = self.reader.send(Ask::Counts(paths));
    }

    fn counted(&mut self, counts: Vec<(String, u32)>) {
        let mut changed = false;
        for (path, unread) in counts {
            if let Some(f) = self.folders.iter_mut().find(|f| f.path == path && f.unread != unread) {
                f.unread = unread;
                changed = true;
            }
        }
        if changed {
            self.emit(Event::Folders(self.folders.clone()));
            self.keep_folders();
        }
    }

    async fn count_selected(&mut self, path: &str) -> Result<()> {
        let s = self.select(path).await?;
        let unread = within(NORMAL, s.uid_search("UNSEEN UNDELETED")).await?.len() as u32;
        self.set_unread(path, unread);
        Ok(())
    }

    fn set_unread(&mut self, path: &str, unread: u32) {
        if let Some(f) = self.folders.iter_mut().find(|f| f.path == path)
            && f.unread != unread
        {
            f.unread = unread;
            self.emit(Event::Unread { path: path.into(), unread });
            self.keep_folders();
        }
    }

    /// Shows a list, keeps it on disk, and has its newest messages loaded ahead.
    fn publish(&mut self, path: &str) {
        let Some(o) = self.open.get_mut(path) else { return };
        let mails = newest_first(&o.mails);
        let ahead: Vec<_> = mails.iter().take(60).map(|m| (m.uid, m.size)).collect();
        (self.emit)(Event::List { path: path.into(), mails: Arc::new(mails), more: o.more });
        let Some(store) = &self.store else { return };
        let now: HashMap<u32, u64> = o.mails.values().map(|e| (e.uid, digest(e))).collect();
        let whole = o.saved.is_none();
        let old = o.saved.take().unwrap_or_default();
        let changed: Vec<&Envelope> = o.mails.values().filter(|e| old.get(&e.uid) != now.get(&e.uid)).collect();
        let gone: Vec<u32> = old.keys().filter(|u| !now.contains_key(u)).copied().collect();
        if whole || !changed.is_empty() || !gone.is_empty() || o.more != o.saved_more {
            store.save_list(path, o.validity.unwrap_or(0), o.more, &changed, &gone, whole);
        }
        (o.saved, o.saved_more) = (Some(now), o.more);
        if !ahead.is_empty() {
            let _ = self.reader.send(Ask::Ahead { path: path.into(), mails: ahead });
        }
    }

    /// Takes over what is on disk of a folder, the first time it is needed.
    fn recall(&mut self, path: &str) {
        if !self.open.contains_key(path)
            && let Some(s) = self.store.as_ref().and_then(|s| s.list(path))
        {
            let saved = s.mails.values().map(|e| (e.uid, digest(e))).collect();
            let o = Open { validity: Some(s.validity), mails: s.mails, more: s.more, saved: Some(saved), saved_more: s.more };
            self.open.insert(path.into(), o);
        }
    }

    async fn fetch(&mut self, set: String, by_uid: bool) -> Result<Vec<Envelope>> {
        envelopes(self.session().await?, &set, by_uid).await
    }

    async fn refresh(&mut self, path: &str) -> Result<()> {
        if path != "INBOX" || self.current.is_none() {
            self.current = Some(path.into());
        }
        self.recall(path);
        let mut arrived: BTreeMap<u32, Envelope> = BTreeMap::new();
        for _ in 0..3 {
            let mut mailbox = self.reselect(path).await?;
            // Filtered mail leaves before the list is made, so it never shows up in the inbox.
            if path == "INBOX" && self.sort_new(&mailbox).await? {
                mailbox = self.reselect(path).await?;
            }
            // An incomplete update is thrown away, the next one starts from nothing.
            let mut open = self.open.remove(path).unwrap_or_default();
            let known = open.validity.is_some() && open.validity == mailbox.uid_validity.or(Some(0));
            if !known {
                open.saved = None;
            }
            open.validity = mailbox.uid_validity.or(Some(0));
            let new = self.update(path, &mut open, known, mailbox.exists).await?;
            arrived.extend(new.into_iter().map(|e| (e.uid, e)));
            let newest = open.mails.keys().next_back().copied().unwrap_or(0);
            self.open.insert(path.into(), open);
            // A message can come in between the two steps. It has to pass the filters first.
            if path != "INBOX" || self.mark.is_none_or(|(_, done)| newest <= done) {
                break;
            }
        }
        self.publish(path);
        let here = &self.open[path].mails;
        let arrived: Vec<_> = arrived.into_values().filter(|e| here.contains_key(&e.uid)).collect();
        if path == "INBOX" && !arrived.is_empty() {
            self.emit(Event::Arrived(arrived));
        }
        if self.wants_more(path) {
            let _ = self.tx.send(Job::Cmd(Cmd::Fill(path.into())));
        }
        self.count_selected(path).await
    }

    /// Selecting again is what makes the server report the present state.
    async fn reselect(&mut self, path: &str) -> Result<Mailbox> {
        self.selected = None;
        let mailbox = within(NORMAL, self.session().await?.select(path)).await?;
        self.selected = Some(path.into());
        Ok(mailbox)
    }

    /// Runs the filters over inbox mail they have not seen yet. True when messages were touched.
    async fn sort_new(&mut self, mailbox: &Mailbox) -> Result<bool> {
        let validity = mailbox.uid_validity.unwrap_or(0);
        let last = match mailbox.uid_next {
            Some(next) => next.saturating_sub(1),
            None => {
                let s = self.session().await?;
                within(NORMAL, s.uid_search("UID *")).await?.into_iter().max().unwrap_or(0)
            }
        };
        let mut result = Outcome::default();
        let mut done = last;
        match self.mark {
            Some((v, seen)) if v == validity => {
                if last <= seen {
                    return Ok(false);
                }
                let rules = self.rules(|w| w.incoming);
                if !rules.is_empty() {
                    let s = self.session().await?;
                    let found = within(NORMAL, s.uid_search(format!("UID {}:* UNDELETED", seen + 1))).await?;
                    let mut new: Vec<u32> = found.into_iter().filter(|u| *u > seen).collect();
                    new.sort_unstable();
                    done = new.last().copied().unwrap_or(0).max(last);
                    for part in new.chunks(200) {
                        let mut mails = self.facts("INBOX", part).await?;
                        mails.retain(|m| !m.headers.iter().any(|(n, v)| n == "message-id" && self.spared.contains(v.trim())));
                        result.add(self.apply("INBOX", &mut mails, &rules).await?);
                    }
                }
            }
            // The first time here: what is already in the inbox stays there.
            _ => {}
        }
        self.mark = Some((validity, done));
        if let Err(e) = config::set_mark(&self.account.id, (validity, done)) {
            self.emit(Event::Failed(format!("The place reached by the filters could not be saved: {e:#}")));
        }
        if result.is_empty() {
            return Ok(false);
        }
        self.sorted(result, false).await?;
        Ok(true)
    }

    async fn run_filters(&mut self, path: &str, uids: Option<&[u32]>, rules: &[Filter]) -> Result<()> {
        let mut uids = match uids {
            Some(u) => u.to_vec(),
            None => {
                let s = self.select(path).await?;
                within(NORMAL, s.uid_search("UNDELETED")).await?.into_iter().collect()
            }
        };
        uids.sort_unstable();
        let mut result = Outcome::default();
        for part in uids.chunks(500) {
            let mut mails = self.facts(path, part).await?;
            result.add(self.apply(path, &mut mails, rules).await?);
        }
        let changed = !result.is_empty();
        self.sorted(result, true).await?;
        if changed { self.refresh(path).await } else { Ok(()) }
    }

    /// The periodic filters meet the whole inbox every time, for rules like "older than 30 days".
    async fn periodic(&mut self) -> Result<()> {
        let rules = self.rules(|w| w.periodic);
        if rules.is_empty() {
            self.known = None;
            return Ok(());
        }
        let mailbox = self.reselect("INBOX").await?;
        let validity = mailbox.uid_validity.unwrap_or(0);
        let mut known = self.known.take().filter(|(v, _)| *v == validity).map(|(_, k)| k).unwrap_or_default();
        if mailbox.exists == 0 {
            return Ok(());
        }
        let s = self.session().await?;
        let present = within(LONG, async { s.uid_fetch("1:*", "(UID FLAGS)").await?.try_collect::<Vec<_>>().await }).await?;
        let mut flags: HashMap<u32, Vec<ImapFlag>> = HashMap::new();
        for f in &present {
            let of_mail: Vec<_> = f.flags().collect();
            if let Some(uid) = f.uid
                && !of_mail.contains(&ImapFlag::Deleted)
            {
                flags.insert(uid, of_mail);
            }
        }
        known.retain(|uid, m| flags.remove(uid).map(|f| mark_facts(m, f.into_iter())).is_some());
        let mut new: Vec<u32> = flags.into_keys().collect();
        new.sort_unstable();
        for part in new.chunks(500) {
            known.extend(self.facts("INBOX", part).await?.into_iter().map(|m| (m.uid, m)));
        }
        let mut mails: Vec<Facts> = known.into_values().collect();
        mails.sort_by_key(|m| m.uid);
        let result = self.apply("INBOX", &mut mails, &rules).await?;
        self.known = Some((validity, mails.into_iter().filter(|m| !result.gone.contains(&m.uid)).map(|m| (m.uid, m)).collect()));
        if result.is_empty() {
            return Ok(());
        }
        self.sorted(result, false).await?;
        self.refresh("INBOX").await
    }

    /// The copy in the Sent folder can take a moment, Gmail makes it by itself.
    async fn after_sending(&mut self, id: String, tries: u32) {
        let rules = self.rules(|w| w.sent);
        if rules.is_empty() || id.contains(['"', '\\']) {
            return;
        }
        let run = async {
            let Some(sent) = self.special(Kind::Sent).await? else { return Ok(true) };
            self.reselect(&sent).await?;
            let s = self.session().await?;
            let uids: Vec<u32> = within(NORMAL, s.uid_search(format!("HEADER Message-ID \"{id}\""))).await?.into_iter().collect();
            if uids.is_empty() {
                return Ok(false);
            }
            let mut mails = self.facts(&sent, &uids).await?;
            let result = self.apply(&sent, &mut mails, &rules).await?;
            self.sorted(result, false).await?;
            anyhow::Ok(true)
        };
        match run.await {
            Ok(true) => {}
            Ok(false) if tries < 4 => {
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    let _ = tx.send(Job::AfterSending { id, tries: tries + 1 });
                });
            }
            Ok(false) => self.emit(Event::Log("The copy of a sent message was not found, no filter was applied to it".into())),
            Err(e) => {
                if !harmless(&e) {
                    (self.session, self.selected) = (None, None);
                }
                self.emit(Event::Failed(format!("The filters for sent mail failed: {e:#}")));
            }
        }
    }

    /// Reports what the filters did and brings the other folders up to date.
    async fn sorted(&mut self, done: Outcome, asked: bool) -> Result<()> {
        let touched = !done.is_empty();
        if touched || asked {
            self.emit(Event::Sorted { moved: done.moved, kept: done.kept.len(), asked });
        }
        if touched {
            self.count();
            let _ = self.tx.send(Job::Again);
        }
        Ok(())
    }

    /// The filters of this account that are on and run at this moment, in their order.
    fn rules(&self, moment: impl Fn(&When) -> bool) -> Vec<Filter> {
        let all = self.filters.lock().unwrap_or_else(|e| e.into_inner());
        let mine = all.get(&self.account.id).into_iter().flatten();
        mine.filter(|f| f.on && moment(&f.when) && f.problem().is_none()).cloned().collect()
    }

    /// Loads what the filters look at, without the text of the messages.
    async fn facts(&mut self, path: &str, uids: &[u32]) -> Result<Vec<Facts>> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let s = self.select(path).await?;
        let found = within(LONG, async {
            s.uid_fetch(join(uids), "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])").await?.try_collect::<Vec<_>>().await
        })
        .await?;
        let mut mails: Vec<Facts> = found
            .iter()
            .filter_map(|f| {
                let mut m = mime::facts(f.header()?, f.uid?);
                m.size = f.size.unwrap_or(0);
                if m.date == 0 {
                    m.date = f.internal_date().map_or(0, |d| d.timestamp());
                }
                mark_facts(&mut m, f.flags());
                Some(m)
            })
            .collect();
        mails.sort_by_key(|m| m.uid);
        Ok(mails)
    }

    async fn whole(&mut self, path: &str, uid: u32, what: &str) -> Result<Vec<u8>> {
        let s = self.select(path).await?;
        let found = within(LONG, async { s.uid_fetch(uid.to_string(), what).await?.try_collect::<Vec<_>>().await }).await?;
        Ok(found.iter().find_map(|f| f.body()).unwrap_or_default().to_vec())
    }

    /// Sends messages of one folder through the filters, one filter after the other.
    async fn apply(&mut self, path: &str, mails: &mut [Facts], rules: &[Filter]) -> Result<Outcome> {
        let now = chrono::Utc::now().timestamp();
        let mut result = Outcome::default();
        let mut finished: HashSet<u32> = HashSet::new();
        for f in rules {
            let mut hits = Vec::new();
            for m in mails.iter_mut().filter(|m| !finished.contains(&m.uid)) {
                let mut fits = f.fits(m, now);
                if fits.is_none() {
                    // The beginning is enough: what follows are attachments.
                    let raw = self.whole(path, m.uid, "(UID BODY.PEEK[]<0.524288>)").await?;
                    m.body = Some(mime::searchable(&raw));
                    fits = f.fits(m, now);
                }
                if fits == Some(true) && f.changes(m) {
                    hits.push(m.uid);
                }
            }
            for part in hits.chunks(500) {
                let to = match self.obey(path, f, part).await {
                    Ok(to) => to,
                    // The server said no, for example because the folder is gone. The mail stays
                    // where it is and the other filters still work.
                    Err(e) if harmless(&e) => {
                        let text = format!("The filter “{}” failed: {e:#}", f.name);
                        self.emit(Event::Log(text.clone()));
                        self.emit(Event::Failed(text));
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let what = f.actions.iter().map(Action::done).collect::<Vec<_>>().join(", ");
                for m in mails.iter_mut().filter(|m| part.contains(&m.uid)) {
                    for a in &f.actions {
                        match a {
                            Action::Read => m.seen = true,
                            Action::Unread => m.seen = false,
                            Action::Star => m.flagged = true,
                            _ => {}
                        }
                    }
                    let from = m.from.first().map_or("", |a| a.short());
                    self.emit(Event::Log(format!("{}: “{}” from {from}, filter “{}”: {what}", self.account.email, m.subject, f.name)));
                }
                if let Some(label) = to {
                    result.kept.retain(|u| !part.contains(u));
                    result.gone.extend(part);
                    finished.extend(part);
                    result.count(label, part.len());
                } else {
                    result.kept.extend(part);
                }
                if f.actions.contains(&Action::Stop) {
                    finished.extend(part);
                }
            }
        }
        Ok(result)
    }

    /// Does what a filter says. The answer is the folder the messages went to. Marks come first
    /// and the move last, whatever the order in the filter, or there would be nothing to mark.
    async fn obey(&mut self, path: &str, f: &Filter, uids: &[u32]) -> Result<Option<String>> {
        let mut to = None;
        for a in &f.actions {
            match a {
                Action::Read => self.store(path, uids, "+FLAGS.SILENT (\\Seen)").await?,
                Action::Unread => self.store(path, uids, "-FLAGS.SILENT (\\Seen)").await?,
                Action::Star => self.store(path, uids, "+FLAGS.SILENT (\\Flagged)").await?,
                Action::Copy(p) if p == local::TRASH => self.bring_home(path, uids).await?,
                Action::Copy(p) => {
                    let s = self.select(path).await?;
                    within(LONG, s.uid_copy(join(uids), p)).await.with_context(|| format!("copying to {}", utf7::decode(p)))?;
                }
                Action::Forward(address) => {
                    for uid in uids {
                        if self.forwarded.insert((f.name.clone(), *uid))
                            && let Err(e) = self.forward(path, *uid, address).await
                        {
                            self.forwarded.remove(&(f.name.clone(), *uid));
                            return Err(e);
                        }
                    }
                }
                Action::Move(p) => to = Some(p.clone()),
                Action::Delete => to = Some(self.special(Kind::Trash).await?.context("this account has no Trash folder")?),
                Action::Stop => {}
            }
        }
        let Some(to) = to.filter(|t| t != path) else { return Ok(None) };
        self.transfer(path, uids, &to).await.with_context(|| format!("moving to {}", filters::place(&to)))?;
        Ok(Some(self.folders.iter().find(|f| f.path == to).map_or_else(|| filters::place(&to), |f| f.label.clone())))
    }

    async fn forward(&mut self, path: &str, uid: u32, to: &str) -> Result<()> {
        const MARK: &str = "X-Kinglet-Forwarded";
        let raw = self.whole(path, uid, "(UID BODY.PEEK[])").await?;
        // Two mailboxes that forward to each other would never stop.
        if mime::facts(&raw, uid).headers.iter().any(|(n, _)| n.eq_ignore_ascii_case(MARK)) {
            self.emit(Event::Log(format!("{}: a message that a filter had forwarded was not forwarded again", self.account.email)));
            return Ok(());
        }
        let mail = Outgoing { to: to.into(), ..crate::app::forwarded(&mime::parse(&raw), &raw) };
        let send = async {
            let mut message = smtp::build(&self.account, &mail, false)?;
            let name = lettre::message::header::HeaderName::new_from_ascii(MARK.into())?;
            message.headers_mut().insert_raw(lettre::message::header::HeaderValue::new(name, "yes".into()));
            smtp::send(&self.account, &smtp_password(&self.account, &self.password), message).await
        };
        // As plain text: a problem of the outgoing server says nothing about this connection.
        send.await.map_err(|e| anyhow!("forwarding to {to}: {e:#}"))?;
        let _ = self.store(path, &[uid], "+FLAGS.SILENT ($Forwarded)").await;
        Ok(())
    }

    async fn update(&mut self, path: &str, open: &mut Open, known: bool, exists: u32) -> Result<Vec<Envelope>> {
        let newest = open.mails.keys().next_back().copied();
        if !known || newest.is_none() {
            open.mails.clear();
            if exists > 0 {
                // The newest that fit on the screen first, the rest of the page right after.
                let middle = exists.saturating_sub(24).max(1);
                for e in self.fetch(format!("{middle}:*"), false).await? {
                    open.mails.insert(e.uid, e);
                }
                if middle > 1 {
                    self.emit(Event::List { path: path.into(), mails: Arc::new(newest_first(&open.mails)), more: true });
                    let first = exists.saturating_sub(PAGE - 1).max(1);
                    for e in self.fetch(format!("{first}:{}", middle - 1), false).await? {
                        open.mails.insert(e.uid, e);
                    }
                }
            }
            open.more = exists > PAGE;
            // Mail in an inbox that was empty a moment ago is new, mail seen for the first time is not.
            return Ok(if known { open.mails.values().filter(|e| !e.seen).cloned().collect() } else { Vec::new() });
        }
        let newest = newest.unwrap();
        let oldest = *open.mails.keys().next().unwrap();
        let s = self.session().await?;
        let present = within(NORMAL, async {
            s.uid_fetch(format!("{oldest}:*"), "(UID FLAGS)").await?.try_collect::<Vec<_>>().await
        })
        .await?;
        let mut flags = HashMap::new();
        for f in present.iter().filter(|f| !f.flags().any(|f| f == ImapFlag::Deleted)) {
            if let Some(uid) = f.uid.filter(|u| *u >= oldest) {
                flags.insert(uid, f);
            }
        }
        open.mails.retain(|uid, e| match flags.get(uid) {
            Some(f) => {
                apply_flags(e, f.flags());
                true
            }
            None => false,
        });
        let mut missing: Vec<_> = flags.keys().filter(|u| !open.mails.contains_key(u)).copied().collect();
        missing.sort_unstable();
        if missing.len() > 1000 {
            // Away for long: like the first time, older messages come in later.
            open.saved = None;
            return Box::pin(self.update(path, open, false, exists)).await;
        }
        let mut arrived = Vec::new();
        for part in missing.chunks(200) {
            let set = part.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            for e in self.fetch(set, true).await? {
                if e.uid > newest && !e.seen {
                    arrived.push(e.clone());
                }
                open.mails.insert(e.uid, e);
            }
        }
        // Emptied by other programs: the next refresh loads the first page again.
        open.more = open.more && exists as usize > open.mails.len();
        Ok(arrived)
    }

    fn wants_more(&self, path: &str) -> bool {
        self.open.get(path).is_some_and(|o| o.more && o.mails.len() < FILL)
    }

    /// Loads older messages of a folder in the background, until there is plenty to scroll.
    async fn fill(&mut self, path: &str) -> Result<()> {
        if self.wants_more(path) {
            let before = self.open[path].mails.len();
            self.page(path, 250).await?;
            if self.wants_more(path) && self.open[path].mails.len() > before {
                let _ = self.tx.send(Job::Cmd(Cmd::Fill(path.into())));
            }
        }
        Ok(())
    }

    async fn older(&mut self, path: &str) -> Result<()> {
        self.recall(path);
        self.page(path, 250).await
    }

    async fn page(&mut self, path: &str, count: usize) -> Result<()> {
        let Some(oldest) = self.open.get(path).and_then(|o| o.mails.keys().next().copied()) else {
            return self.refresh(path).await;
        };
        let mut uids: Vec<u32> = Vec::new();
        if oldest > 1 {
            let s = self.select(path).await?;
            uids.extend(within(NORMAL, s.uid_search(format!("UID 1:{} UNDELETED", oldest - 1))).await?);
        }
        uids.retain(|u| *u < oldest);
        uids.sort_unstable();
        let page = uids.split_off(uids.len().saturating_sub(count));
        let set = page.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let mails = if page.is_empty() { Vec::new() } else { self.fetch(set, true).await? };
        if let Some(o) = self.open.get_mut(path) {
            o.mails.extend(mails.into_iter().map(|e| (e.uid, e)));
            o.more = !uids.is_empty();
        }
        self.publish(path);
        Ok(())
    }

    async fn store(&mut self, path: &str, uids: &[u32], change: &str) -> Result<()> {
        let s = self.select(path).await?;
        within(NORMAL, async {
            s.uid_store(join(uids), change).await?.try_collect::<Vec<_>>().await.map(drop)
        })
        .await
    }

    async fn set_flag(&mut self, path: &str, uids: &[u32], flag: Flag, on: bool) -> Result<()> {
        let sign = if on { '+' } else { '-' };
        self.store(path, uids, &format!("{sign}FLAGS.SILENT ({})", flag.imap())).await?;
        let mut unread = self.folders.iter().find(|f| f.path == path).map_or(0, |f| f.unread);
        if let Some(o) = self.open.get_mut(path) {
            for uid in uids {
                let Some(e) = o.mails.get_mut(uid) else { continue };
                match flag {
                    Flag::Seen if e.seen != on => {
                        e.seen = on;
                        unread = if on { unread.saturating_sub(1) } else { unread + 1 };
                    }
                    Flag::Seen => {}
                    Flag::Flagged => e.flagged = on,
                    Flag::Answered => e.answered = on,
                }
            }
        }
        if flag == Flag::Seen {
            self.set_unread(path, unread);
        }
        self.publish(path);
        Ok(())
    }

    async fn move_to(&mut self, path: &str, uids: &[u32], to: &str) -> Result<()> {
        if path == to {
            return Ok(());
        }
        self.transfer(path, uids, to).await?;
        self.gone(path, uids).await
    }

    /// Copies messages to the Trash on this computer.
    async fn bring_home(&mut self, path: &str, uids: &[u32]) -> Result<()> {
        let mailbox = self.reselect(path).await?;
        let from = format!("{}/{}/{path}", self.account.id, mailbox.uid_validity.unwrap_or(0));
        // A few at a time, they come with everything attached.
        for part in uids.chunks(10) {
            let s = self.select(path).await?;
            let what = "(UID FLAGS INTERNALDATE BODY.PEEK[])";
            let found = within(LONG, async { s.uid_fetch(join(part), what).await?.try_collect::<Vec<_>>().await }).await?;
            let mut mails = Vec::new();
            for f in &found {
                let (Some(uid), Some(raw)) = (f.uid, f.body()) else { continue };
                let mut e = mime::envelope(raw, uid);
                e.size = raw.len() as u32;
                if let Some(d) = f.internal_date() {
                    e.date = d.timestamp();
                }
                apply_flags(&mut e, f.flags());
                mails.push((format!("{from}/{uid}"), e, raw.to_vec()));
            }
            if let Some(lost) = part.iter().find(|u| !mails.iter().any(|(_, e, _)| e.uid == **u)) {
                bail!("message {lost} could not be loaded, nothing was deleted");
            }
            local::keep(&mails)?;
        }
        self.emit(Event::Local);
        Ok(())
    }

    /// The way back from this computer to the inbox.
    async fn restore(&mut self, mails: &[(u32, Envelope, Arc<Vec<u8>>)]) -> Result<()> {
        let mut result = Ok(());
        for (id, e, raw) in mails {
            if let Some(m) = mime::parse(raw).message_id {
                self.spared.insert(format!("<{m}>"));
            }
            let flags: Vec<&str> = [(e.seen, "\\Seen"), (e.flagged, "\\Flagged"), (e.answered, "\\Answered")].iter().filter(|(on, _)| *on).map(|(_, f)| *f).collect();
            let date = chrono::DateTime::from_timestamp(e.date, 0).unwrap_or_default().format("\"%d-%b-%Y %H:%M:%S +0000\"").to_string();
            let s = self.session().await?;
            result = within(LONG, s.append("INBOX", Some(&format!("({})", flags.join(" "))), Some(&date), raw.as_slice())).await;
            if result.is_err() {
                break;
            }
            local::remove(&[*id])?;
        }
        self.emit(Event::Local);
        result?;
        self.refresh("INBOX").await
    }

    async fn transfer(&mut self, path: &str, uids: &[u32], to: &str) -> Result<()> {
        if to == local::TRASH {
            self.bring_home(path, uids).await?;
            // They are on this computer now. Gmail keeps a copy of what is only removed from the
            // inbox, so there they have to go through its Trash.
            let trash = if self.account.is_gmail() { self.special(Kind::Trash).await? } else { None };
            return match trash.filter(|t| t != path) {
                Some(t) => Box::pin(self.transfer(path, uids, &t)).await,
                None => self.remove(path, uids).await,
            };
        }
        let moves = self.caps.moves;
        let s = self.select(path).await?;
        if moves {
            return within(LONG, s.uid_mv(join(uids), to)).await;
        }
        within(LONG, s.uid_copy(join(uids), to)).await?;
        self.remove(path, uids).await
    }

    async fn erase(&mut self, path: &str, uids: &[u32]) -> Result<()> {
        self.remove(path, uids).await?;
        self.gone(path, uids).await
    }

    /// Marks messages as deleted and expunges them, without touching those that another
    /// program marked. Where that is impossible they stay marked, which hides them here.
    async fn remove(&mut self, path: &str, uids: &[u32]) -> Result<()> {
        self.store(path, uids, "+FLAGS.SILENT (\\Deleted)").await?;
        let uidplus = self.caps.uidplus;
        let s = self.select(path).await?;
        if uidplus {
            within(LONG, async { s.uid_expunge(join(uids)).await?.try_collect::<Vec<_>>().await.map(drop) }).await
        } else {
            let marked = within(NORMAL, s.uid_search("DELETED")).await?;
            if marked.iter().all(|u| uids.contains(u)) {
                within(LONG, async { s.expunge().await?.try_collect::<Vec<_>>().await.map(drop) }).await?;
            }
            Ok(())
        }
    }

    async fn gone(&mut self, path: &str, uids: &[u32]) -> Result<()> {
        if let Some(o) = self.open.get_mut(path) {
            o.mails.retain(|u, _| !uids.contains(u));
        }
        self.publish(path);
        self.count_selected(path).await
    }

    fn dispatch(&self, ticket: u32, mail: Box<Outgoing>) {
        let (account, password) = (self.account.clone(), self.password.clone());
        let (tx, emit) = (self.tx.clone(), self.emit.clone());
        // Sending happens beside the queue: a large attachment must not block reading.
        tokio::spawn(async move {
            let result = async {
                let message = smtp::build(&account, &mail, false)?;
                let raw = message.formatted();
                smtp::send(&account, &smtp_password(&account, &password), message).await?;
                anyhow::Ok(raw)
            };
            match result.await {
                Ok(raw) => drop(tx.send(Job::Sent { ticket, raw, mail })),
                Err(e) => emit(Event::Undone { ticket, error: format!("{e:#}") }),
            }
        });
    }

    async fn file_sent(&mut self, ticket: u32, raw: Vec<u8>, mail: Outgoing) {
        let mut note = None;
        // Gmail files a copy of everything that goes through its SMTP server by itself.
        if !self.account.is_gmail() {
            let copy = async {
                let sent = self.special(Kind::Sent).await?.context("there is no Sent folder")?;
                self.append(&sent, "(\\Seen)", &raw).await
            };
            if let Err(e) = copy.await {
                note = Some(format!("The message was sent, but no copy could be saved: {e:#}"));
            }
        }
        if let Some((path, uid)) = &mail.answers {
            let _ = self.set_flag(path, &[*uid], Flag::Answered, true).await;
        }
        if let Some((path, uid)) = &mail.draft
            && let Err(e) = self.erase(path, &[*uid]).await
        {
            note = note.or(Some(format!("The message was sent, but its draft is still there: {e:#}")));
        }
        self.emit(Event::Done { ticket, note });
        if !self.rules(|w| w.sent).is_empty()
            && let Some(id) = mime::parse(&raw).message_id
        {
            self.after_sending(id, 0).await;
        }
    }

    async fn save_draft(&mut self, mail: &Outgoing) -> Result<Option<String>> {
        let raw = smtp::build(&self.account, mail, true)?.formatted();
        let drafts = self.special(Kind::Drafts).await?.context("This account has no Drafts folder")?;
        self.append(&drafts, "(\\Seen \\Draft)", &raw).await?;
        let mut note = None;
        if let Some((path, uid)) = &mail.draft
            && let Err(e) = self.erase(path, &[*uid]).await
        {
            note = Some(format!("The draft was saved, but the older version is still there: {e:#}"));
        }
        if self.open.contains_key(&drafts) {
            let _ = self.refresh(&drafts).await;
        }
        Ok(note)
    }

    async fn append(&mut self, path: &str, flags: &str, raw: &[u8]) -> Result<()> {
        let s = self.session().await?;
        let r = within(LONG, s.append(path, Some(flags), None, raw)).await;
        if r.as_ref().is_err_and(|e| !harmless(e)) {
            self.session = None;
            self.selected = None;
        }
        r
    }
}

fn smtp_password(account: &Account, password: &str) -> String {
    if account.is_gmail() { password.replace(char::is_whitespace, "") } else { password.into() }
}

/// Signs in to both servers at once and returns the account as it works.
///
/// `guessed` are servers nobody confirmed: some providers want the name without the domain. A
/// problem with sending does not stop the account, it can be read without it.
pub async fn settle(account: &Account, password: &str, guessed: bool) -> Result<(Account, Option<String>)> {
    let receive = async {
        let mut a = account.clone();
        let mut result = connect(&a, password, None).await;
        if guessed
            && result.as_ref().is_err_and(|e| e.is::<Refused>())
            && let Some((name, _)) = account.user.split_once('@')
        {
            a.user = name.into();
            if let Ok(r) = connect(&a, password, None).await {
                result = Ok(r);
            } else {
                a.user = account.user.clone();
            }
        }
        let (session, _) = result?;
        tokio::spawn(async move {
            let mut s = session;
            let _ = timeout(SHORT, s.logout()).await;
        });
        anyhow::Ok(a)
    };
    let secret = smtp_password(account, password);
    let send = smtp::settle(account, &secret);
    let (receive, send) = tokio::join!(receive, send);
    let mut account = receive?;
    Ok(match send {
        Ok(server) => {
            account.smtp = server;
            (account, None)
        }
        Err(e) => (account, Some(format!("{e:#}"))),
    })
}

/// What the filters did.
#[derive(Default)]
struct Outcome {
    /// Messages that left the folder.
    gone: HashSet<u32>,
    /// Messages that were changed and stayed.
    kept: HashSet<u32>,
    moved: Vec<(String, usize)>,
}

impl Outcome {
    fn is_empty(&self) -> bool {
        self.gone.is_empty() && self.kept.is_empty()
    }

    fn count(&mut self, label: String, n: usize) {
        match self.moved.iter_mut().find(|(l, _)| *l == label) {
            Some((_, count)) => *count += n,
            None => self.moved.push((label, n)),
        }
    }

    fn add(&mut self, other: Outcome) {
        self.gone.extend(other.gone);
        self.kept.extend(other.kept);
        for (label, n) in other.moved {
            self.count(label, n);
        }
    }
}

fn mark_facts<'a>(m: &mut Facts, flags: impl Iterator<Item = ImapFlag<'a>>) {
    (m.seen, m.flagged, m.answered, m.forwarded) = (false, false, false, false);
    for f in flags {
        match f {
            ImapFlag::Seen => m.seen = true,
            ImapFlag::Flagged => m.flagged = true,
            ImapFlag::Answered => m.answered = true,
            ImapFlag::Custom(c) if c.eq_ignore_ascii_case("$Forwarded") => m.forwarded = true,
            _ => {}
        }
    }
}

fn join(uids: &[u32]) -> String {
    uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

/// What a line of the message list shows.
pub const LINE: &str = "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (FROM TO SUBJECT DATE CONTENT-TYPE)])";

/// The lines of the message list.
pub async fn envelopes(s: &mut Conn, set: &str, by_uid: bool) -> Result<Vec<Envelope>> {
    let found = within(LONG, async {
        if by_uid {
            s.uid_fetch(set, LINE).await?.try_collect::<Vec<_>>().await
        } else {
            s.fetch(set, LINE).await?.try_collect::<Vec<_>>().await
        }
    })
    .await?;
    Ok(found
        .iter()
        .filter(|f| !f.flags().any(|f| f == ImapFlag::Deleted))
        .filter_map(|f| {
            let mut e = mime::envelope(f.header()?, f.uid?);
            e.size = f.size.unwrap_or(0);
            if let Some(d) = f.internal_date() {
                e.date = d.timestamp();
            }
            apply_flags(&mut e, f.flags());
            Some(e)
        })
        .collect())
}

fn apply_flags<'a>(e: &mut Envelope, flags: impl Iterator<Item = ImapFlag<'a>>) {
    (e.seen, e.flagged, e.answered) = (false, false, false);
    for f in flags {
        match f {
            ImapFlag::Seen => e.seen = true,
            ImapFlag::Flagged => e.flagged = true,
            ImapFlag::Answered => e.answered = true,
            _ => {}
        }
    }
}

struct Raw {
    path: String,
    delimiter: String,
    selectable: bool,
    kind: Option<Kind>,
}

/// Orders the folders as a tree, special ones first, and recognises them by name on servers
/// that do not say which is which.
fn arrange(raw: Vec<Raw>) -> Vec<Folder> {
    const NAMES: [(Kind, &[&str]); 5] = [
        (Kind::Drafts, &["drafts", "draft", "brouillons"]),
        (Kind::Sent, &["sent", "sent items", "sent messages", "sent mail", "envoyés", "messages envoyés", "éléments envoyés"]),
        (Kind::Archive, &["archive", "archives"]),
        (Kind::Junk, &["junk", "spam", "junk e-mail", "junk email", "indésirables", "courrier indésirable"]),
        (Kind::Trash, &["trash", "deleted", "deleted items", "deleted messages", "bin", "corbeille", "éléments supprimés"]),
    ];
    // On some servers everything is stored below the inbox. The tree shows them side by side.
    let nested = |r: &Raw| r.path.len() > 6 && r.path.is_char_boundary(5) && r.path[..5].eq_ignore_ascii_case("INBOX") && r.path[5..].starts_with(&r.delimiter);
    let mut kinds: Vec<Option<Kind>> = raw.iter().map(|r| if r.path.eq_ignore_ascii_case("INBOX") { Some(Kind::Inbox) } else { r.kind }).collect();
    for (kind, names) in NAMES {
        if kinds.contains(&Some(kind)) {
            continue;
        }
        let top = |r: &Raw| {
            let p = if nested(r) { &r.path[5 + r.delimiter.len()..] } else { &r.path };
            utf7::decode(p).to_lowercase()
        };
        if let Some(i) = names.iter().find_map(|n| raw.iter().position(|r| r.selectable && top(r) == *n)) {
            kinds[i] = kinds[i].or(Some(kind));
        }
    }
    let kind_of: HashMap<&str, Kind> =
        raw.iter().zip(&kinds).map(|(r, k)| (r.path.as_str(), k.unwrap_or(Kind::Plain))).collect();
    let mut rows: Vec<(Vec<(Kind, String)>, Folder)> = raw
        .iter()
        .map(|r| {
            let skip = if nested(r) { 5 + r.delimiter.len() } else { 0 };
            let (mut key, mut end) = (Vec::new(), skip);
            let mut label = String::new();
            for part in r.path[skip..].split(r.delimiter.as_str()) {
                if end > skip {
                    end += r.delimiter.len();
                }
                end += part.len();
                label = mime::clean(&utf7::decode(part));
                key.push((kind_of.get(&r.path[..end]).copied().unwrap_or(Kind::Plain), label.to_lowercase()));
            }
            let kind = kind_of[r.path.as_str()];
            if kind == Kind::Inbox {
                label = "Inbox".into();
            }
            let f = Folder { path: r.path.clone(), label, depth: key.len() - 1, kind, selectable: r.selectable, unread: 0 };
            (key, f)
        })
        .collect();
    // "[Gmail]" only holds the special folders, they are easier to find beside the others.
    let wrappers: Vec<String> = rows.iter().filter(|(_, f)| !f.selectable && f.path == "[Gmail]" || f.path == "[Google Mail]").map(|(_, f)| f.path.clone()).collect();
    for w in wrappers {
        rows.retain(|(_, f)| f.path != w);
        for (key, f) in &mut rows {
            if f.path.starts_with(&format!("{w}/")) {
                key.remove(0);
                f.depth -= 1;
            }
        }
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows.into_iter().map(|(_, f)| f).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(path: &str, d: &str, kind: Option<Kind>) -> Raw {
        Raw { path: path.into(), delimiter: d.into(), selectable: path != "[Gmail]", kind }
    }
    fn show(f: Vec<Folder>) -> Vec<String> {
        f.iter().map(|f| format!("{}{}:{:?}", "-".repeat(f.depth), f.label, f.kind)).collect()
    }

    #[test]
    fn gmail_folders() {
        let list = vec![
            raw("Courses", "/", None),
            raw("Courses/Crypto", "/", None),
            raw("INBOX", "/", None),
            raw("[Gmail]", "/", None),
            raw("[Gmail]/Tous les messages", "/", Some(Kind::All)),
            raw("[Gmail]/Corbeille", "/", Some(Kind::Trash)),
            raw("[Gmail]/Messages envoy&AOk-s", "/", Some(Kind::Sent)),
        ];
        assert_eq!(
            show(arrange(list)),
            ["Inbox:Inbox", "Messages envoyés:Sent", "Corbeille:Trash", "Tous les messages:All", "Courses:Plain", "-Crypto:Plain"]
        );
    }

    #[test]
    fn folders_below_the_inbox() {
        let list = vec![raw("INBOX", ".", None), raw("INBOX.Sent", ".", None), raw("INBOX.Trash", ".", None), raw("INBOX.Work.2026", ".", None), raw("INBOX.Work", ".", None)];
        assert_eq!(show(arrange(list)), ["Inbox:Inbox", "Sent:Sent", "Trash:Trash", "Work:Plain", "-2026:Plain"]);
    }

    #[test]
    fn passwords_stay_off_open_networks() {
        assert!(Server::new("imap.x.tn", 143, Security::None).check().is_err());
        assert!(Server::new("127.0.0.1", 1143, Security::None).check().is_ok());
    }
}
