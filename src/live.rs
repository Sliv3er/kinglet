//! Tests of the engine against the mail server in `devserver`. They need its Python
//! environment and free ports, so they only run on request: cargo test live -- --ignored

use crate::filters::{Filter, To};
use crate::imap::{Emit, Engine};
use crate::model::*;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

pub struct TestServer {
    child: Child,
    _turn: MutexGuard<'static, ()>,
}

impl TestServer {
    pub fn start() -> TestServer {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("devserver");
        // Safety: only one of these tests runs at a time, and nothing else reads the environment now.
        let data = std::env::temp_dir().join("kinglet-test");
        let _ = std::fs::remove_dir_all(&data);
        unsafe { std::env::set_var("KINGLET_DATA", &data) };
        let mut child = Command::new(dir.join(".venv/Scripts/python.exe"))
            .arg(dir.join("server.py"))
            .arg("--until-stdin-closes")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the test mail server, see README.md");
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.starts_with("ready") {
            line.clear();
            assert!(out.read_line(&mut line).unwrap() > 0, "the test server stopped");
        }
        std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        TestServer { child, _turn: turn }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

/// Puts a new message in the inbox of sara, as if it came from outside.
pub fn deliver(subject: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("devserver");
    let done = Command::new(dir.join(".venv/Scripts/python.exe")).current_dir(&dir).args(["deliver.py", "sara", subject]).status();
    assert!(done.unwrap().success());
}

pub fn account(who: &str, port: u16) -> Account {
    Account {
        id: who.into(),
        name: if who == "sara" { "Sara Mansour" } else { "Nour Trabelsi" }.into(),
        email: format!("{who}@example.test"),
        user: format!("{who}@example.test"),
        imap: Server::new("127.0.0.1", port, Security::None),
        smtp: Server::new("127.0.0.1", 1025, Security::None),
    }
}

struct Box_ {
    engine: Engine,
    events: Receiver<Event>,
}

impl Box_ {
    fn open(rt: &tokio::runtime::Runtime, account: Account, password: &str) -> Box_ {
        Box_::filtered(rt, account, password, Vec::new())
    }

    fn filtered(rt: &tokio::runtime::Runtime, account: Account, password: &str, filters: Vec<Filter>) -> Box_ {
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let emit: Emit = Arc::new(move |e| drop(tx.lock().unwrap().send(e)));
        Box_ { engine: Engine::start(rt.handle(), account, password.into(), Arc::new(Mutex::new(filters)), emit), events }
    }

    fn wait<T>(&self, what: &str, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let e = self.events.recv_timeout(left).unwrap_or_else(|_| panic!("no answer: {what}"));
            if let Event::Failed(t) | Event::Undone { error: t, .. } = &e {
                if let Some(v) = pick(&e) {
                    return v;
                }
                panic!("{what}: {t}");
            }
            if let Some(v) = pick(&e) {
                return v;
            }
        }
    }

    fn list(&self, folder: &str) -> (Arc<Vec<Envelope>>, bool) {
        self.wait(folder, |e| match e {
            Event::List { path, mails, more } if path == folder => Some((mails.clone(), *more)),
            _ => None,
        })
    }

    /// Asks the server again and waits for a list that fits. Lists caused by IDLE come in
    /// between, so the first one is not always the newest.
    fn settles(&self, folder: &str, what: &str, fits: impl Fn(&[Envelope]) -> bool) {
        self.engine.send(Cmd::Refresh(folder.into()));
        self.wait(what, |e| match e {
            Event::List { path, mails, .. } if path == folder && fits(mails) => Some(()),
            _ => None,
        });
    }

    fn refresh(&self, folder: &str) -> Arc<Vec<Envelope>> {
        self.engine.send(Cmd::Refresh(folder.into()));
        self.list(folder).0
    }
}

#[test]
#[ignore]
fn live_mailbox() {
    let _server = TestServer::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sara = Box_::open(&rt, account("sara", 1143), "demopass");

    let folders = sara.wait("folders", |e| match e {
        Event::Folders(f) => Some(f.clone()),
        _ => None,
    });
    let labels: Vec<_> = folders.iter().map(|f| format!("{}{}", "-".repeat(f.depth), f.label)).collect();
    assert_eq!(labels, ["Inbox", "Drafts", "Sent", "Archive", "Trash", "Reçus", "Work", "-Invoices"]);

    // The first page, then the rest.
    let (mails, more) = sara.list("INBOX");
    assert_eq!(mails.len(), 100);
    assert!(more);
    assert_eq!(mails[0].from.name, "Nour Trabelsi");
    assert!(mails[0].flagged && !mails[0].seen);
    assert_eq!(mails[1].subject, "Réunion déplacée à jeudi – salle n° 4");
    assert!(mails[1].attachment && !mails[0].attachment);
    assert!(mails.windows(2).all(|w| w[0].date >= w[1].date));
    sara.engine.send(Cmd::Older("INBOX".into()));
    let (all, more) = sara.list("INBOX");
    assert!(!more && all.len() > 130, "{}", all.len());
    let total = all.len();

    // Reading brings the attachments, and does not mark the message as read by itself.
    let meeting = mails[1].uid;
    sara.engine.send(Cmd::Read("INBOX".into(), meeting));
    let raw = sara.wait("body", |e| match e {
        Event::Body { uid, raw, .. } if *uid == meeting => Some(raw.clone()),
        _ => None,
    });
    let mail = crate::mime::parse(&raw);
    assert_eq!(mail.attachments[0].name, "Plan d'accès – été.txt");
    assert_eq!(crate::mime::attachment(&raw, 1).unwrap().len(), 48008);
    assert!(!sara.refresh("INBOX").iter().find(|m| m.uid == meeting).unwrap().seen);

    let inbox = || "INBOX".to_string();
    sara.engine.send(Cmd::SetFlag { path: inbox(), uids: vec![meeting], flag: Flag::Seen, on: true });
    sara.settles("INBOX", "marked as read", |l| l.iter().any(|m| m.uid == meeting && m.seen));

    sara.engine.send(Cmd::Move { path: inbox(), uids: vec![meeting], to: "Re&AOc-us".into() });
    sara.settles("INBOX", "moved away", |l| l.len() == total - 1 && l.iter().all(|m| m.uid != meeting));
    assert_eq!(sara.refresh("Re&AOc-us").len(), 1);

    let old: Vec<u32> = all.iter().rev().take(3).map(|m| m.uid).collect();
    sara.engine.send(Cmd::Delete { path: inbox(), uids: old });
    sara.settles("INBOX", "deleted", |l| l.len() == total - 4);
    let trash = sara.refresh("Trash");
    sara.engine.send(Cmd::Delete { path: "Trash".into(), uids: vec![trash[0].uid] });
    sara.settles("Trash", "erased", |l| l.len() == trash.len() - 1);
    // Nothing comes back when a different program looks.
    let other = Box_::open(&rt, account("sara", 1143), "demopass");
    other.settles("Trash", "erased for others", |l| l.len() == trash.len() - 1);
}

#[test]
#[ignore]
fn live_filters() {
    let _server = TestServer::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let on = Filter { on: true, ..Default::default() };
    let filters = vec![
        Filter { subject: "promo, soldes".into(), read: true, ..on.clone() },
        Filter { account: Some("nour".into()), subject: "ordinary".into(), ..on.clone() },
        Filter { subject: "lost".into(), to: To::Folder("Nowhere".into()), ..on.clone() },
        Filter { from: "mehdi".into(), to: To::Folder("Work".into()), ..on.clone() },
        Filter { subject: "keep".into(), to: To::Inbox, star: true, ..on.clone() },
    ];
    let open = || Box_::filtered(&rt, account("sara", 1143), "demopass", filters.clone());
    let subjects = |l: &[Envelope]| l.iter().map(|m| m.subject.clone()).collect::<Vec<_>>();
    // Everything that happens until the message with this subject is announced. Filtered mail
    // must never be in the inbox list nor announced on the way.
    let until = |b: &Box_, last: &str, never: &str| {
        let mut sorted = Vec::new();
        b.wait(last, |e| match e {
            Event::List { path, mails, .. } if path == "INBOX" => {
                assert!(!subjects(mails).iter().any(|s| s.contains(never)), "{never} was shown");
                None
            }
            Event::Sorted { to, asked: false } => {
                sorted.extend(to.clone());
                None
            }
            Event::Arrived(m) => {
                assert!(!subjects(m).iter().any(|s| s.contains(never)), "{never} was announced");
                subjects(m).iter().any(|s| s == last).then_some(())
            }
            _ => None,
        });
        sorted
    };

    // Mail from before the filters is left alone.
    let sara = open();
    let (mails, _) = sara.list("INBOX");
    let old = mails.iter().filter(|m| m.from.name.starts_with("Mehdi")).count();
    assert!(old > 3);
    let trash = sara.refresh("Trash").len();
    std::thread::sleep(Duration::from_secs(1));

    // Live mail: one is filtered, one is not.
    deliver("PROMO: half price");
    deliver("An ordinary message");
    assert_eq!(until(&sara, "An ordinary message", "PROMO"), [("Trash".to_string(), 1)]);
    let bin = sara.refresh("Trash");
    assert_eq!(bin.len(), trash + 1);
    assert!(bin.iter().any(|m| m.subject == "PROMO: half price" && m.seen), "in the Trash, marked as read");

    // A filter that only marks, and one whose folder does not exist: the mail stays.
    deliver("Please keep this");
    until(&sara, "Please keep this", "PROMO");
    assert!(sara.refresh("INBOX").iter().any(|m| m.subject == "Please keep this" && m.flagged));
    deliver("A lost message");
    let error = sara.wait("missing folder", |e| match e {
        Event::Failed(t) => Some(t.clone()),
        _ => None,
    });
    assert!(error.starts_with("A filter could not move to Nowhere"), "{error}");
    until(&sara, "A lost message", "PROMO");
    drop(sara);

    // Mail that came while the program was closed.
    deliver("Soldes d'hiver");
    let sara = open();
    let done = sara.wait("filtered at the start", |e| match e {
        Event::List { path, mails, .. } if path == "INBOX" => {
            assert!(!subjects(mails).iter().any(|s| s.starts_with("Soldes")), "shown at the start");
            None
        }
        Event::Sorted { to, asked: false } => Some(to.clone()),
        _ => None,
    });
    assert_eq!(done, [("Trash".to_string(), 1)]);
    assert!(sara.refresh("Trash").iter().any(|m| m.subject.starts_with("Soldes")));

    // On request, the filters go through the whole inbox, not only the page on screen.
    sara.engine.send(Cmd::RunFilters);
    sara.wait("the lost message again", |e| matches!(e, Event::Failed(_)).then_some(()));
    let done = sara.wait("run on the inbox", |e| match e {
        Event::Sorted { to, asked: true } => Some(to.clone()),
        _ => None,
    });
    assert_eq!((done[0].0.as_str(), &done[1]), ("Work", &("Inbox".to_string(), 1)));
    assert!(done[0].1 > old, "{done:?}");
    assert_eq!(sara.refresh("Work").len(), done[0].1);
}

#[test]
#[ignore]
fn live_conversation() {
    let _server = TestServer::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let sara = Box_::open(&rt, account("sara", 1143), "demopass");
    let nour = Box_::open(&rt, account("nour", 1144), "demopass");
    nour.list("INBOX");
    let question = sara.list("INBOX").0[0].clone();
    // Both second connections must be waiting before anything is sent.
    std::thread::sleep(Duration::from_secs(1));

    let mut mail = Outgoing {
        to: "Nour Trabelsi <nour@example.test>".into(),
        subject: "Re: Lunch – déjeuner".into(),
        body: "À vendredi.".into(),
        files: vec![("menu.pdf".into(), Arc::new(vec![7; 300_000]))],
        ..Default::default()
    };
    sara.engine.send(Cmd::SaveDraft { ticket: 1, mail: Box::new(mail.clone()) });
    sara.wait("draft", |e| matches!(e, Event::Done { ticket: 1, note: None }).then_some(()));
    let drafts = sara.refresh("Drafts");
    let draft = drafts.iter().max_by_key(|d| d.uid).unwrap();
    assert_eq!(draft.subject, "Re: Lunch – déjeuner");

    mail.draft = Some(("Drafts".into(), draft.uid));
    mail.answers = Some(("INBOX".into(), question.uid));
    let sent_before = sara.refresh("Sent").len();
    let start = Instant::now();
    sara.engine.send(Cmd::Send { ticket: 2, mail: Box::new(mail) });
    let arrived = nour.wait("live mail", |e| match e {
        Event::Arrived(m) => Some(m.clone()),
        _ => None,
    });
    eprintln!("arrived after {:?}", start.elapsed());
    assert_eq!(arrived.len(), 1);
    assert_eq!(arrived[0].subject, "Re: Lunch – déjeuner");
    sara.wait("sent", |e| matches!(e, Event::Done { ticket: 2, note: None }).then_some(()));
    assert_eq!(sara.refresh("Sent").len(), sent_before + 1);
    assert_eq!(sara.refresh("Drafts").len(), drafts.len() - 1);
    assert!(sara.refresh("INBOX").iter().find(|m| m.uid == question.uid).unwrap().answered);

    // A refused recipient list keeps the composer open.
    sara.engine.send(Cmd::Send { ticket: 3, mail: Box::new(Outgoing { to: "nobody".into(), ..Default::default() }) });
    let error = sara.wait("refusal", |e| match e {
        Event::Undone { ticket: 3, error } => Some(error.clone()),
        _ => None,
    });
    assert!(error.contains("nobody"), "{error}");
}

#[test]
#[ignore]
fn live_wrong_password_and_lost_server() {
    let server = TestServer::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let bad = Box_::open(&rt, account("sara", 1143), "wrong");
    let text = bad.wait("refusal", |e| match e {
        Event::State(State::Refused(t)) => Some(t.clone()),
        _ => None,
    });
    eprintln!("{text}");
    assert!(text.contains("refused the name or password"));

    assert!(rt.block_on(crate::imap::test(&account("sara", 1143), "demopass")).is_ok());
    assert!(rt.block_on(crate::imap::test(&account("sara", 1143), "wrong")).is_err());

    // The server goes away and comes back: the engine recovers without help.
    let sara = Box_::open(&rt, account("sara", 1143), "demopass");
    sara.list("INBOX");
    drop(server);
    sara.engine.send(Cmd::Refresh("Sent".into()));
    sara.wait("offline", |e| match e {
        Event::State(State::Offline(t)) => Some(eprintln!("{t}")),
        Event::Failed(t) => {
            eprintln!("{t}");
            None::<()>
        }
        _ => None,
    });
    let _server = TestServer::start();
    let end = Instant::now() + Duration::from_secs(40);
    loop {
        assert!(Instant::now() < end, "did not reconnect");
        match sara.events.recv_timeout(Duration::from_secs(40)).unwrap() {
            // The new server is still being filled, its mail comes in by IDLE.
            Event::List { path, mails, .. } if path == "INBOX" && mails.len() >= 100 => break,
            _ => {}
        }
    }
}

/// Real servers, without signing in: the encrypted connection and the provider database work.
#[test]
#[ignore]
fn live_internet() {
    let _ = crate::imap::crypto().install_default();
    let gmail = crate::autoconfig::lookup("someone@gmail.com").unwrap();
    assert!(gmail.known);
    assert_eq!(gmail.imap, Server::new("imap.gmail.com", 993, Security::Tls));
    let guess = crate::autoconfig::lookup("someone@example.test").unwrap();
    assert!(!guess.known);
}
