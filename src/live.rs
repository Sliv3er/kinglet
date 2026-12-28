//! Tests of the engine against the mail server in `devserver`. They need its Python
//! environment and free ports, so they only run on request: cargo test live -- --ignored

use crate::autoconfig::Sure;
use crate::filters::tests::{filter, term};
use crate::filters::{Action, Field, Filter, Lists, Matching, Op, When};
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
        TestServer::with(&[])
    }

    fn with(options: &[&str]) -> TestServer {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("devserver");
        // Safety: only one of these tests runs at a time, and nothing else reads the environment now.
        let data = std::env::temp_dir().join("kinglet-test");
        let _ = std::fs::remove_dir_all(&data);
        unsafe { std::env::set_var("KINGLET_DATA", &data) };
        let mut child = Command::new(dir.join(".venv/Scripts/python.exe"))
            .arg(dir.join("server.py"))
            .arg("--until-stdin-closes")
            .args(options)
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
        Box_::filtered(rt, account, password, Lists::new())
    }

    fn filtered(rt: &tokio::runtime::Runtime, account: Account, password: &str, filters: Lists) -> Box_ {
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
            if let Event::Failed(t) | Event::Undone { error: t, .. } | Event::Unreadable { error: t, .. } = &e {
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

    // What fits on the screen comes first, the rest follows by itself.
    let (mails, more) = sara.list("INBOX");
    assert!(mails.len() == 25 && more);
    assert_eq!(mails[0].from.name, "Nour Trabelsi");
    assert!(mails[0].flagged && !mails[0].seen);
    assert_eq!(mails[1].subject, "Réunion déplacée à jeudi – salle n° 4");
    assert!(mails[1].attachment && !mails[0].attachment);
    assert!(mails.windows(2).all(|w| w[0].date >= w[1].date));
    let all = sara.wait("the whole inbox", |e| match e {
        Event::List { path, mails, more: false } if path == "INBOX" => Some(mails.clone()),
        _ => None,
    });
    assert!(all.len() > 130, "{}", all.len());
    let total = all.len();

    // Reading brings the attachments, and does not mark the message as read by itself.
    let meeting = mails[1].uid;
    sara.engine.send(Cmd::Read { path: "INBOX".into(), uid: meeting, size: 0 });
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
    let subject = |v: &str| vec![term(Field::Subject, Op::Contains, v)];
    let to = |p: &str| Action::Move(p.into());
    let only = |mut f: Filter, when: When| {
        f.when = when;
        f
    };
    let mine = vec![
        filter("promo", vec![term(Field::Subject, Op::Contains, "promo"), term(Field::Subject, Op::Contains, "soldes")], vec![Action::Delete, Action::Read]),
        filter("lost", subject("lost"), vec![to("Nowhere")]),
        filter("mehdi", vec![term(Field::From, Op::Contains, "mehdi")], vec![to("Work")]),
        // Two filters work on the same message, a third one is stopped.
        filter("keep", subject("keep"), vec![Action::Star, Action::Copy("Work".into())]),
        filter("keep too", subject("keep"), vec![Action::Read, Action::Stop]),
        filter("keep not", subject("keep"), vec![Action::Delete]),
        filter("body", vec![term(Field::Body, Op::Contains, "just ARRIVED"), term(Field::Subject, Op::Is, "secret")], vec![Action::Forward("nour@example.test".into()), to("Work/Invoices")]),
        only(filter("archive", subject("file me"), vec![to("Work/Invoices")]), When { archiving: true, ..Default::default() }),
        only(filter("sent", subject("sent on"), vec![Action::Star]), When { sent: true, ..Default::default() }),
        only(filter("old", vec![term(Field::Age, Op::Less, "1"), term(Field::Subject, Op::Is, "later")], vec![Action::Delete]), When { periodic: true, ..Default::default() }),
    ];
    let mut mine = mine;
    mine[0].matching = Matching::Any;
    let theirs = vec![filter("not mine", subject("ordinary"), vec![Action::Delete])];
    let lists = Lists::from([("sara".to_string(), mine.clone()), ("nour".to_string(), theirs)]);
    let open = || Box_::filtered(&rt, account("sara", 1143), "demopass", lists.clone());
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
            Event::Sorted { moved, asked: false, .. } => {
                sorted.extend(moved.clone());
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
    let sorted = |b: &Box_, what: &str, on_request: bool| {
        b.wait(what, |e| match e {
            Event::Sorted { moved, kept, asked } if *asked == on_request => Some((moved.clone(), *kept)),
            _ => None,
        })
    };
    let has = |b: &Box_, path: &str, subject: &str| b.refresh(path).iter().find(|m| m.subject == subject).cloned();

    // Mail from before the filters is left alone.
    let sara = open();
    let (mails, _) = sara.list("INBOX");
    let old = mails.iter().filter(|m| m.from.name.starts_with("Mehdi")).count();
    assert!(old > 3);
    let trash = sara.refresh("Trash").len();
    std::thread::sleep(Duration::from_secs(1));

    // Live mail: one is filtered, one is not. The filter of the other account does not count.
    deliver("PROMO: half price");
    deliver("An ordinary message");
    assert_eq!(until(&sara, "An ordinary message", "PROMO"), [("Trash".to_string(), 1)]);
    assert_eq!(sara.refresh("Trash").len(), trash + 1);
    assert!(has(&sara, "Trash", "PROMO: half price").unwrap().seen, "in the Trash, marked as read");

    // Filters that mark and copy, one after the other, until one says stop.
    deliver("Please keep this");
    sorted(&sara, "marked", false);
    let kept = has(&sara, "INBOX", "Please keep this").expect("still in the inbox");
    assert!(kept.flagged && kept.seen);
    assert!(has(&sara, "Work", "Please keep this").is_some(), "copied");
    // A filter whose folder does not exist: the mail stays.
    deliver("A lost message");
    let error = sara.wait("missing folder", |e| match e {
        Event::Failed(t) => Some(t.clone()),
        _ => None,
    });
    assert!(error.starts_with("The filter “lost” failed: moving to Nowhere"), "{error}");
    until(&sara, "A lost message", "PROMO");

    // The text of the message decides. It is forwarded and moved.
    let nour = Box_::open(&rt, account("nour", 1144), "demopass");
    nour.list("INBOX");
    deliver("secret");
    assert_eq!(sorted(&sara, "forwarded", false), (vec![("Invoices".to_string(), 1)], 0));
    nour.wait("the forwarded message", |e| match e {
        Event::Arrived(m) => subjects(m).contains(&"Fwd: secret".to_string()).then_some(()),
        _ => None,
    });
    let logged = std::cell::Cell::new(false);
    deliver("file me");
    until(&sara, "file me", "secret");

    // Archiving goes through its own filters.
    let uid = has(&sara, "INBOX", "file me").unwrap().uid;
    sara.engine.send(Cmd::Archive { path: "INBOX".into(), uids: vec![uid] });
    sara.wait("the log", |e| match e {
        Event::Log(t) => {
            logged.set(t.contains("“file me”") && t.ends_with("filter “archive”: moved to Work/Invoices"));
            Some(())
        }
        _ => None,
    });
    assert!(logged.get());
    assert!(has(&sara, "Work/Invoices", "file me").is_some());

    // After sending, on the copy in the Sent folder.
    let mail = Outgoing { to: "nour@example.test".into(), subject: "sent on time".into(), body: "x".into(), ..Default::default() };
    sara.engine.send(Cmd::Send { ticket: 9, mail: Box::new(mail) });
    assert_eq!(sorted(&sara, "after sending", false), (vec![], 1));
    assert!(has(&sara, "Sent", "sent on time").unwrap().flagged);

    // Periodically: twice, the second time from what is already known.
    deliver("later");
    until(&sara, "later", "secret");
    sara.engine.send(Cmd::Periodic);
    assert_eq!(sorted(&sara, "periodic", false), (vec![("Trash".to_string(), 1)], 0));
    deliver("later");
    until(&sara, "later", "secret");
    sara.engine.send(Cmd::Periodic);
    assert_eq!(sorted(&sara, "periodic again", false), (vec![("Trash".to_string(), 1)], 0));
    drop(sara);

    // Mail that came while the program was closed.
    deliver("Soldes d'hiver");
    let sara = open();
    let done = sara.wait("filtered at the start", |e| match e {
        Event::List { path, mails, .. } if path == "INBOX" => {
            assert!(!subjects(mails).iter().any(|s| s.starts_with("Soldes")), "shown at the start");
            None
        }
        Event::Sorted { moved, asked: false, .. } => Some(moved.clone()),
        _ => None,
    });
    assert_eq!(done, [("Trash".to_string(), 1)]);
    assert!(sara.refresh("Trash").iter().any(|m| m.subject.starts_with("Soldes")));

    // On request, the filters go through the whole folder, not only the page on screen.
    let before = sara.refresh("Work").len();
    sara.engine.send(Cmd::RunFilters { path: "INBOX".into(), uids: None, filters: vec![mine[2].clone()] });
    let (moved, kept) = sorted(&sara, "run on the inbox", true);
    assert_eq!((moved.len(), moved[0].0.as_str(), kept), (1, "Work", 0));
    assert!(moved[0].1 > old, "{moved:?}");
    assert_eq!(sara.refresh("Work").len(), before + moved[0].1);
    // Only on chosen messages.
    let uid = sara.refresh("Work")[0].uid;
    let star = filter("star", vec![term(Field::Size, Op::Less, "9999")], vec![Action::Star]);
    sara.engine.send(Cmd::RunFilters { path: "Work".into(), uids: Some(vec![uid]), filters: vec![star] });
    let result = sorted(&sara, "run on a message", true);
    assert!(result == (vec![], 1) || result == (vec![], 0), "{result:?}");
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

    assert!(rt.block_on(crate::imap::settle(&account("sara", 1143), "demopass", false)).unwrap().1.is_none());
    assert!(rt.block_on(crate::imap::settle(&account("sara", 1143), "wrong", true)).is_err());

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
    let _ = crate::net::crypto().install_default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let start = Instant::now();
    let gmail = rt.block_on(crate::autoconfig::lookup("someone@gmail.com")).unwrap();
    assert!(gmail.sure == Sure::Known && start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    assert_eq!(gmail.imap, Server::new("imap.gmail.com", 993, Security::Tls));
    let guess = rt.block_on(crate::autoconfig::lookup("someone@example.test")).unwrap();
    assert_eq!(guess.sure, Sure::Guess);
    // A domain of its own whose mail is at Google, known from its mail records only.
    let hosted = rt.block_on(crate::autoconfig::lookup("someone@anthropic.com")).unwrap();
    assert_eq!(hosted.sure, Sure::Known);
    assert_eq!((hosted.imap.host.as_str(), hosted.user.as_str()), ("imap.gmail.com", "someone@anthropic.com"));
    assert!(rt.block_on(crate::autoconfig::lookup("someone@outlook.com")).unwrap().web_only);
}

/// Every server name Kinglet knows by heart for 1&1 and IONOS really is one, with a valid
/// certificate. Nobody signs in.
#[test]
#[ignore]
fn live_ionos() {
    let _ = crate::net::crypto().install_default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let all = ["de", "com", "co.uk", "fr", "es", "it", "mx"].map(|c| async move {
            let start = Instant::now();
            let imap = Server::new(&format!("imap.ionos.{c}"), 993, Security::Tls);
            assert!(crate::net::greets(&imap, true).await, "{imap:?}");
            let took = start.elapsed().as_millis();
            for (port, security) in [(465, Security::Tls), (587, Security::StartTls)] {
                let smtp = Server::new(&format!("smtp.ionos.{c}"), port, security);
                assert!(crate::smtp::hello(&smtp).await.unwrap(), "{smtp:?}");
            }
            println!("ionos.{c}: greeting after {took} ms");
        });
        futures::future::join_all(all).await;
    });
}

/// What Kinglet finds for the domains in KINGLET_DOMAINS, separated by commas.
#[test]
#[ignore]
fn live_domains() {
    let _ = crate::net::crypto().install_default();
    let rt = tokio::runtime::Runtime::new().unwrap();
    for d in std::env::var("KINGLET_DOMAINS").unwrap_or_default().split(',').filter(|d| !d.is_empty()) {
        let start = Instant::now();
        let f = rt.block_on(crate::autoconfig::lookup(&format!("info@{d}"))).unwrap();
        let ms = start.elapsed().as_millis();
        println!("{d}: {:?} in {ms} ms, {}:{} and {}:{}", f.sure, f.imap.host, f.imap.port, f.smtp.host, f.smtp.port);
    }
}

/// The Trash on this computer: filters bring mail there and take it off the server, and it can
/// go back.
#[test]
#[ignore]
fn live_local_trash() {
    use crate::local;
    let _server = TestServer::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = filter("home", vec![term(Field::Subject, Op::Contains, "promo")], vec![Action::Move(local::TRASH.into()), Action::Star]);
    let copy = filter("copy", vec![term(Field::Subject, Op::Is, "both")], vec![Action::Copy(local::TRASH.into())]);
    let sara = Box_::filtered(&rt, account("sara", 1143), "demopass", Lists::from([("sara".to_string(), vec![home.clone(), copy])]));
    sara.list("INBOX");
    std::thread::sleep(Duration::from_secs(1));
    let sorted = |what: &str| {
        sara.wait(what, |e| match e {
            Event::Sorted { moved, kept, .. } => Some((moved.clone(), *kept)),
            _ => None,
        })
    };
    let subjects = |l: &[Envelope]| l.iter().map(|m| m.subject.clone()).collect::<Vec<_>>();

    deliver("Promo é 1");
    assert_eq!(sorted("brought home"), (vec![(local::LABEL.to_string(), 1)], 0));
    let kept = local::list().unwrap();
    assert_eq!(subjects(&kept), ["Promo é 1"]);
    assert!(kept[0].flagged && kept[0].from.email == "amine@example.test" && kept[0].date > 0);
    let raw = local::body(kept[0].uid).unwrap();
    assert!(crate::mime::parse(&raw).text.contains("just arrived"));
    // Nowhere on the server any more.
    for f in ["INBOX", "Trash", "Archive"] {
        assert!(!subjects(&sara.refresh(f)).contains(&"Promo é 1".to_string()), "{f}");
    }
    // A copy leaves the message where it is.
    deliver("both");
    assert_eq!(sorted("copied"), (vec![], 1));
    assert_eq!(local::list().unwrap().len(), 2);
    assert!(subjects(&sara.refresh("INBOX")).contains(&"both".to_string()));
    // A message that comes twice after a lost connection is there once.
    let twice = ("sara/1/INBOX/7".to_string(), kept[0].clone(), raw.clone());
    local::keep(&[twice.clone()]).unwrap();
    local::keep(&[twice]).unwrap();
    assert_eq!(local::list().unwrap().len(), 3);
    assert!(local::keep(&[("x".into(), kept[0].clone(), Vec::new())]).is_err(), "an empty message is refused");

    // Back to the inbox. The same filter must not take it again.
    sara.engine.send(Cmd::Restore(vec![(kept[0].uid, kept[0].clone(), Arc::new(raw))]));
    let back = sara.wait("back in the inbox", |e| match e {
        Event::List { path, mails, .. } if path == "INBOX" => mails.iter().find(|m| m.subject == "Promo é 1").cloned(),
        _ => None,
    });
    assert!(back.flagged && back.date == kept[0].date);
    assert!(!local::list().unwrap().iter().any(|m| m.uid == kept[0].uid));
    std::thread::sleep(Duration::from_secs(2));
    assert!(subjects(&sara.refresh("INBOX")).contains(&"Promo é 1".to_string()), "it stays");

    // Many at once, by hand.
    let all: Vec<u32> = sara.refresh("INBOX").iter().map(|m| m.uid).take(25).collect();
    let before = local::list().unwrap().len();
    sara.engine.send(Cmd::Move { path: "INBOX".into(), uids: all.clone(), to: local::TRASH.into() });
    sara.settles("INBOX", "moved home", |l| l.iter().all(|m| !all.contains(&m.uid)));
    // The message that was copied before is the same one, it is kept once.
    let here = local::list().unwrap();
    assert_eq!(here.len(), before + all.len() - 1);
    assert_eq!(subjects(&here).iter().filter(|s| *s == "both").count(), 1);
}

/// How long the user waits with a distant server and a full mailbox. Prints the times.
#[test]
#[ignore]
fn live_speed() {
    let _server = TestServer::with(&["--slow"]);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let start = Instant::now();
    let since = |t: Instant| t.elapsed().as_millis();
    let sara = Box_::open(&rt, account("sara", 2143), "demopass");
    let (mut folders, mut inbox) = (None, None);
    let mails = sara.wait("folders and inbox", |e| {
        match e {
            Event::Folders(_) => _ = folders.get_or_insert(since(start)),
            Event::List { path, mails, .. } if path == "INBOX" => {
                inbox.get_or_insert(since(start));
                if folders.is_some() {
                    return Some(mails.clone());
                }
            }
            _ => {}
        }
        None
    });
    // Everything below is what the window does, step by step.
    println!("first start: folders {} ms, inbox {} ms, {} messages", folders.unwrap(), inbox.unwrap(), mails.len());
    let open = |b: &Box_, path: &str| {
        let t = Instant::now();
        let kept = b.engine.list(path);
        let shown = kept.is_some().then(|| since(t));
        b.engine.send(Cmd::Refresh(path.into()));
        let n = b.list(path).0.len();
        println!("open {path}: {} ms, up to date after {} ms, {n} messages", shown.unwrap_or(since(t)), since(t));
        shown
    };
    let read = |b: &Box_, what: &str, uid: u32, size: u32| {
        let t = Instant::now();
        if b.engine.body("INBOX", uid).is_none() {
            b.engine.send(Cmd::Read { path: "INBOX".into(), uid, size });
            b.wait(what, |e| matches!(e, Event::Body { uid: u, .. } if *u == uid).then_some(()));
        }
        println!("read {what}: {} ms", since(t));
        since(t)
    };
    open(&sara, "Client07");
    read(&sara, "newest", mails[0].uid, 0);
    read(&sara, "next", mails[1].uid, 0);
    std::thread::sleep(Duration::from_secs(8));
    assert!(open(&sara, "Client30").is_some_and(|ms| ms < 50), "loaded ahead");
    assert!(read(&sara, "third, after a rest", mails[2].uid, 0) < 50, "loaded ahead");
    // 1.5 MB of attachment: the text does not wait for it.
    sara.engine.send(Cmd::Refresh("INBOX".into()));
    let large = sara.wait("a large message", |e| match e {
        Event::List { path, mails, .. } if path == "INBOX" => mails.iter().find(|m| m.size > 1_000_000).cloned(),
        _ => None,
    });
    let t = Instant::now();
    sara.engine.send(Cmd::Read { path: "INBOX".into(), uid: large.uid, size: large.size });
    let text = sara.wait("its text", |e| matches!(e, Event::Body { partial: true, .. }).then(|| since(t)));
    let raw = sara.wait("all of it", |e| match e {
        Event::Body { partial: false, raw, .. } => Some(raw.clone()),
        _ => None,
    });
    println!("read 1.5 MB: text {text} ms, complete {} ms", since(t));
    assert_eq!(crate::mime::attachment(&raw, 0).unwrap().len(), 1_500_000);
    drop(sara);
    std::thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    let sara = Box_::open(&rt, account("sara", 2143), "demopass");
    let n = sara.engine.list("INBOX").unwrap().0.len();
    let shown = since(start);
    assert!(shown < 200, "{shown}");
    sara.list("INBOX");
    println!("second start: {n} messages after {shown} ms, up to date after {} ms", since(start));
}
