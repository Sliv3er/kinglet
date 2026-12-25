use super::*;

fn who(name: &str, email: &str) -> Address {
    Address { name: name.into(), email: email.into() }
}

#[test]
fn replies() {
    let m = Mail {
        from: vec![who("Élodie Mercier", "e@x.tn")],
        to: vec![who("Sara", "SARA@x.tn"), who("Doe, John", "j@x.tn")],
        cc: vec![who("", "c@x.tn"), who("", "e@x.tn")],
        subject: "RE: Plan".into(),
        message_id: Some("2@x".into()),
        references: vec!["1@x".into()],
        ..Default::default()
    };
    let mine = ["sara@x.tn".to_string()];
    let one = reply_to(&m, "a\n> b", &mine, false);
    assert_eq!((one.to.as_str(), one.cc.as_str()), ("Élodie Mercier <e@x.tn>", ""));
    assert_eq!(one.subject, "RE: Plan");
    assert!(one.body.ends_with("wrote:\n> a\n>> b\n"));
    assert_eq!(one.references, ["1@x", "2@x"]);
    let all = reply_to(&m, "", &mine, true);
    assert_eq!(all.to, "Élodie Mercier <e@x.tn>, \"Doe, John\" <j@x.tn>");
    assert_eq!(all.cc, "c@x.tn");
    // To myself: the answer goes to the people I wrote to.
    let own = reply_to(&Mail { from: vec![who("", "sara@x.tn")], to: vec![who("", "j@x.tn")], ..Default::default() }, "", &mine, false);
    assert_eq!(own.to, "j@x.tn");
}

#[test]
fn mailto_links() {
    let m = from_mailto("mailto:a@x.tn?subject=D%C3%A9jeuner%20%26%20co&bcc=spy@x.tn&body=l1%0D%0Al2");
    assert_eq!((m.to.as_str(), m.subject.as_str(), m.body.as_str(), m.bcc.as_str()), ("a@x.tn", "Déjeuner & co", "l1\nl2", ""));
    assert_eq!(from_mailto("mailto:100%").to, "100%");
}

#[test]
fn sizes_and_names() {
    assert_eq!(size(999), "999 bytes");
    assert_eq!(size(48_008), "48 KB");
    assert_eq!(size(2_500_000), "2.5 MB");
    assert_eq!(prefixed("Re:", "é"), "Re: é");
}

#[test]
fn saved_files_never_replace_others() {
    let dir = std::env::temp_dir().join(format!("kinglet-{}", config::random_hex(4)));
    std::fs::create_dir_all(&dir).unwrap();
    let raw = b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Disposition: attachment; filename=\"a.txt\"\r\n\r\none\r\n--b\r\nContent-Disposition: attachment; filename=\"a.txt\"\r\n\r\ntwo\r\n--b--\r\n";
    save_into(&dir, &mime::parse(raw).attachments, raw).unwrap();
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(dir.join("a (2).txt")).unwrap(), b"two");
    let mark = std::fs::read_to_string(format!("{}:Zone.Identifier", dir.join("a.txt").display())).unwrap();
    assert!(mark.contains("ZoneId=3"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Prepares a data folder with the two accounts of the test server, to try the real program:
///   KINGLET_DATA=target/demo cargo test demo_on -- --ignored     (demo_off removes them)
#[test]
#[ignore]
fn demo_on() {
    let accounts = [crate::live::account("sara", 1143), crate::live::account("nour", 1144)];
    config::save(&accounts).unwrap();
    for a in &accounts {
        config::set_password(&a.id, "demopass").unwrap();
        assert_eq!(config::password(&a.id).unwrap(), "demopass");
    }
    assert_eq!(config::load().unwrap(), accounts);
    let file = std::fs::read_to_string(config::dir().join("accounts.json")).unwrap();
    assert!(!file.contains("demopass"), "passwords never go to the file");
}

#[test]
#[ignore]
fn demo_off() {
    for id in ["sara", "nour"] {
        config::forget_password(id);
        assert!(config::password(id).is_err());
    }
    std::fs::remove_file(config::dir().join("accounts.json")).unwrap();
}

/// Runs the whole program without a screen against the test server, with real mouse and
/// keyboard events. KINGLET_SHOTS=<folder> also saves a picture of every step.
mod whole {
    use super::*;
    use crate::filters::{Filter, To};
    use crate::live::{TestServer, account};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Clipboard, EventLoopProxy, Key as K, Platform, PointerEventButton, WindowAdapter, WindowEvent};
    use slint::{LogicalPosition, PhysicalSize};
    use std::sync::Mutex;
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::{Duration, Instant};

    type Call = Box<dyn FnOnce() + Send>;
    #[derive(Default)]
    struct Shared {
        windows: RefCell<Vec<Rc<MinimalSoftwareWindow>>>,
        clipboard: RefCell<String>,
    }
    struct Offscreen(Rc<Shared>, Sender<Call>);
    struct Proxy(Mutex<Sender<Call>>);
    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            Ok(())
        }
        fn invoke_from_event_loop(&self, f: Call) -> Result<(), slint::EventLoopError> {
            self.0.lock().unwrap().send(f).map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }
    impl Platform for Offscreen {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let w = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            self.0.windows.borrow_mut().push(w.clone());
            Ok(w)
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy(Mutex::new(self.1.clone()))))
        }
        fn set_clipboard_text(&self, text: &str, _: Clipboard) {
            *self.0.clipboard.borrow_mut() = text.into();
        }
    }

    struct Desk {
        shared: Rc<Shared>,
        calls: Receiver<Call>,
        shots: Option<std::path::PathBuf>,
        count: Cell<u32>,
    }

    impl Desk {
        fn turn(&self) {
            while let Ok(f) = self.calls.try_recv() {
                f();
            }
            slint::platform::update_timers_and_animations();
        }
        fn rest(&self, ms: u64) {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                self.turn();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        fn until(&self, what: &str, done: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(12);
            while !done() {
                assert!(Instant::now() < end, "never happened: {what}");
                self.turn();
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        /// Lays out and draws a window, 0 being the main one.
        fn draw(&self, window: usize, name: &str, w: u32, h: u32) {
            let win = self.shared.windows.borrow()[window].clone();
            win.set_size(PhysicalSize::new(w, h));
            let mut buf = vec![slint::Rgb8Pixel::default(); (w * h) as usize];
            for _ in 0..3 {
                self.rest(60);
                win.request_redraw();
                win.draw_if_needed(|r| drop(r.render(&mut buf, w as usize)));
            }
            let Some(dir) = &self.shots else { return };
            self.count.set(self.count.get() + 1);
            let mut bytes = format!("P6\n{w} {h}\n255\n").into_bytes();
            bytes.extend(buf.iter().flat_map(|p| [p.r, p.g, p.b]));
            std::fs::write(dir.join(format!("{:02}-{name}.ppm", self.count.get())), bytes).unwrap();
        }
        fn click(&self, window: usize, x: f32, y: f32) {
            let win = self.shared.windows.borrow()[window].clone();
            let position = LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            win.dispatch_event(WindowEvent::PointerMoved { position });
            win.dispatch_event(WindowEvent::PointerPressed { position, button });
            win.dispatch_event(WindowEvent::PointerReleased { position, button });
            self.rest(30);
        }
        fn key(&self, window: usize, text: impl Into<SharedString>) {
            let win = self.shared.windows.borrow()[window].clone();
            let text = text.into();
            win.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            win.dispatch_event(WindowEvent::KeyReleased { text });
            self.rest(30);
        }
    }

    #[test]
    #[ignore]
    fn live_window() {
        let (tx, calls) = channel();
        let shared = Rc::new(Shared::default());
        slint::platform::set_platform(Box::new(Offscreen(shared.clone(), tx))).unwrap();
        let shots = std::env::var_os("KINGLET_SHOTS").map(std::path::PathBuf::from);
        if let Some(d) = &shots {
            std::fs::create_dir_all(d).unwrap();
        }
        let desk = Desk { shared, calls, shots, count: Cell::new(0) };
        let _server = TestServer::start();
        let app = App::new().unwrap();
        app.hush();
        let ui = &app.ui;
        ui.show().unwrap();
        desk.draw(0, "no-account", 1240, 760);
        assert!(!ui.get_has_account());

        app.open_account(account("sara", 1143), "demopass".into());
        app.open_account(account("nour", 1144), "demopass".into());
        let subject = |i: usize| app.mails.row_data(i).map(|r| r.subject.to_string()).unwrap_or_default();
        let find = |s: &str| (0..app.mails.row_count()).find(|i| subject(*i) == s);
        desk.until("both inboxes", || find("Two books are due on Monday").is_some() && find("Your invoice for December").is_some());
        desk.until("both folder lists", || ui.get_folders().row_count() > 14);
        desk.rest(400);
        assert_eq!(ui.get_list_title(), "All inboxes");
        assert_eq!(subject(0), "Two books are due on Monday");
        assert!(app.mails.row_data(app.mails.row_count() - 1).unwrap().older);
        desk.draw(0, "all-inboxes", 1240, 760);

        // A click opens the message and marks it as read. The list starts under the tool bar.
        let list_top = (0..760)
            .step_by(4)
            .find(|y| {
                desk.click(0, 400.0, *y as f32);
                ui.get_current() == 0
            })
            .expect("the first row answers to clicks") as f32;
        desk.until("message", || ui.get_message_shown());
        assert_eq!(ui.get_subject(), "Two books are due on Monday");
        assert!(!app.mails.row_data(0).unwrap().unread);
        desk.click(0, 400.0, list_top + 52.0);
        desk.until("second message", || ui.get_subject() == "Re: Lunch on Friday?");
        desk.draw(0, "conversation", 1240, 760);

        // Down with the keyboard to the meeting, with its attachments.
        desk.key(0, K::DownArrow);
        desk.key(0, K::DownArrow);
        desk.until("meeting", || ui.get_subject().starts_with("Réunion"));
        assert_eq!(ui.get_files().row_count(), 2);
        desk.draw(0, "attachments", 1240, 760);
        let invoice = find("Your invoice for December").unwrap();
        app.pick(invoice, false, false);
        desk.until("invoice", || ui.get_subject() == "Your invoice for December");
        desk.draw(0, "html", 1240, 760);
        app.copy_all();
        assert!(desk.shared.clipboard.borrow().contains("Fibre 100 Mb/s: 39.900 DT"));

        // A misleading link asks before anything opens. Escape closes the question.
        app.st.borrow_mut().shown.as_mut().unwrap().rich.misleading.insert("https://evil.example/x".into(), "mybank.tn".into());
        ui.invoke_link("https://evil.example/x".into());
        desk.draw(0, "misleading-link", 1240, 760);
        assert_eq!(ui.get_ask_buttons().row_count(), 2);
        desk.key(0, K::Escape);
        assert_eq!(ui.get_ask_buttons().row_count(), 0);

        // Star with the keyboard, several messages with shift.
        desk.click(0, 400.0, list_top);
        desk.key(0, "s");
        assert!(app.mails.row_data(0).unwrap().flagged);
        let win = desk.shared.windows.borrow()[0].clone();
        win.dispatch_event(WindowEvent::KeyPressed { text: K::Shift.into() });
        desk.key(0, K::DownArrow);
        desk.key(0, K::DownArrow);
        win.dispatch_event(WindowEvent::KeyReleased { text: K::Shift.into() });
        assert_eq!(app.st.borrow().selected.len(), 3);
        desk.draw(0, "several", 1240, 760);

        // Older messages of every account come in without a gap.
        let before = app.mails.row_count();
        app.older();
        desk.until("older messages", || app.mails.row_count() > before && !app.st.borrow().more);
        assert!(app.st.borrow().items.windows(2).all(|w| w[0].mail.date >= w[1].mail.date));

        // Answer the message of Nour. The answer arrives in the same list by itself.
        app.pick(find("Re: Lunch on Friday?").unwrap(), false, false);
        desk.until("lunch", || ui.get_subject() == "Re: Lunch on Friday?");
        ui.invoke_act("reply".into());
        let ticket = *app.st.borrow().composers.keys().next().unwrap();
        let c = app.composer(ticket).unwrap();
        assert_eq!(c.ui.get_to(), "Nour Trabelsi <nour@example.test>");
        assert_eq!(c.ui.get_sender(), 0);
        desk.draw(1, "reply", 760, 620);
        for ch in "See you there.".chars() {
            desk.key(1, ch);
        }
        assert!(c.ui.get_body().starts_with("See you there.\n\nOn "), "{}", c.ui.get_body());
        assert!(c.ui.get_body().contains("\n>> I can book a table."));
        c.files.borrow_mut().push(("Menu.pdf".into(), Arc::new(vec![1; 234_567])));
        c.show_files();
        // Closing would lose the text, so it asks.
        c.ui.window().dispatch_event(WindowEvent::CloseRequested);
        desk.draw(1, "unsaved", 760, 620);
        assert!(c.ui.window().is_visible());
        c.ui.invoke_answer(0);
        c.ui.set_cc("nobody".into());
        c.ui.invoke_send();
        desk.until("refused address", || !c.ui.get_error().is_empty());
        desk.draw(1, "bad-address", 760, 620);
        c.ui.set_cc("".into());
        let total = app.st.borrow().items.len();
        c.ui.invoke_send();
        desk.until("sent", || app.composer(ticket).is_none());
        desk.until("arrived", || app.st.borrow().items.len() == total + 1);
        assert_eq!(ui.get_status(), "Message sent");
        assert!(app.mails.row_data(0).unwrap().unread && app.mails.row_data(0).unwrap().attachment);
        desk.until("marked as answered", || app.mails.row_data(find("Re: Lunch on Friday?").unwrap_or(0)).unwrap().answered || (0..5).any(|i| app.mails.row_data(i).unwrap().answered));

        // A draft: saved, opened again, sent, gone.
        ui.invoke_act("write".into());
        let ticket = *app.st.borrow().composers.keys().next().unwrap();
        let c = app.composer(ticket).unwrap();
        c.ui.set_to("nour@example.test".into());
        c.ui.set_subject("Brouillon – été".into());
        c.ui.set_body("ligne 1\n\nligne 3".into());
        c.ui.invoke_save();
        desk.until("draft saved", || app.composer(ticket).is_none());
        assert_eq!(ui.get_status(), "Draft saved");
        app.open_view(View::Folder("sara".into(), "Drafts".into()));
        desk.until("draft listed", || find("Brouillon – été").is_some());
        app.pick(0, false, false);
        desk.until("draft open", || ui.get_message_shown());
        assert!(ui.get_draft());
        desk.draw(0, "draft", 1240, 760);
        ui.invoke_edit_draft();
        let ticket = *app.st.borrow().composers.keys().next().unwrap();
        let c = app.composer(ticket).unwrap();
        assert_eq!((c.ui.get_to().as_str(), c.ui.get_body().as_str()), ("nour@example.test", "ligne 1\n\nligne 3"));
        c.ui.invoke_send();
        desk.until("draft sent", || app.composer(ticket).is_none());
        ui.invoke_act("get".into());
        desk.until("draft gone", || app.mails.row_count() == 0);
        assert_eq!(ui.get_list_empty(), "No messages here");

        // Delete opens the next message, delete from the Trash asks first.
        app.open_view(View::Folder("sara".into(), "INBOX".into()));
        desk.until("inbox", || app.mails.row_count() > 5);
        desk.rest(300);
        app.pick(0, false, false);
        let (first, second) = (subject(0), app.st.borrow().items[1].key.clone());
        let total = app.st.borrow().items.len();
        ui.invoke_focus_list();
        desk.key(0, K::Delete);
        assert_eq!(app.st.borrow().current.as_ref(), Some(&second));
        desk.rest(700);
        assert_eq!(app.st.borrow().items.len(), total - 1);
        app.open_view(View::Folder("sara".into(), "Trash".into()));
        desk.until("in the trash", || find(&first).is_some());
        app.pick(find(&first).unwrap(), false, false);
        ui.invoke_act("delete".into());
        desk.draw(0, "delete-for-good", 1240, 760);
        ui.invoke_answer(1);
        desk.until("erased", || find(&first).is_none());

        // The dark look, narrow and wide.
        ui.global::<Palette>().set_color_scheme(slint::language::ColorScheme::Dark);
        app.open_view(View::Unified);
        desk.until("list", || app.mails.row_count() > 5);
        app.pick(find("Your invoice for December").unwrap(), false, false);
        desk.until("invoice", || ui.get_subject() == "Your invoice for December");
        desk.draw(0, "dark", 1240, 760);
        ui.global::<Palette>().set_color_scheme(slint::language::ColorScheme::Light);
        desk.draw(0, "small", 760, 480);

        // A filter made from a message. It sorts the inbox, then new mail.
        app.pick(find("Your invoice for December").unwrap(), false, false);
        desk.until("invoice", || ui.get_subject() == "Your invoice for December");
        ui.invoke_act("filters".into());
        let n = desk.shared.windows.borrow().len() - 1;
        desk.draw(n, "no-filters", 600, 440);
        ui.invoke_act("filter-message".into());
        let w = app.filters_window().unwrap();
        assert_eq!(w.get_from(), "billing@example.test");
        assert_eq!(w.get_account(), 1);
        assert_eq!(w.get_places().iter().map(|p| p.to_string()).collect::<Vec<_>>(), ["Move to Trash", "Move to Spam", "Archive", "Move to Reçus", "Move to Work", "Move to Work/Invoices", "Keep in the inbox"]);
        desk.draw(n, "new-filter", 600, 440);
        w.set_from("".into());
        w.invoke_save();
        assert!(!w.get_error().is_empty() && w.get_editing(), "a filter for everything is refused");
        w.set_from("billing@example.test, nobody@example.test".into());
        w.set_subject("invoice, promo".into());
        w.set_mark_read(true);
        w.invoke_save();
        assert!(!w.get_editing(), "{}", w.get_error());
        desk.until("sorted on request", || ui.get_status() == "Filters moved 1 message to Trash");
        desk.until("invoice gone", || find("Your invoice for December").is_none());
        app.filter_form(None, Filter { on: true, subject: "promo".into(), to: To::Junk, star: true, ..Default::default() });
        w.set_run_too(false);
        w.invoke_save();
        assert_eq!(w.get_filters().row_count(), 2);
        desk.draw(n, "filters", 600, 440);
        w.invoke_up(1);
        w.invoke_toggle(0);
        assert_eq!(app.filter_list(), config::load_filters().unwrap());
        let list = app.filter_list();
        assert!(list[0].subject == "promo" && !list[0].on && list[1].on && list[1].account.as_deref() == Some("sara"));
        w.invoke_remove(0);
        w.invoke_edit(0);
        assert_eq!((w.get_from().as_str(), w.get_place(), w.get_run_too()), ("billing@example.test, nobody@example.test", 0, false));
        w.set_from("amine@".into());
        w.invoke_save();
        ui.set_status("".into());
        crate::live::deliver("Promo of the day");
        desk.until("sorted by itself", || ui.get_status() == "Filters moved 1 message to Trash");
        assert!(find("Promo of the day").is_none());
        app.close_filters();
        ui.invoke_act("about".into());
        desk.draw(desk.shared.windows.borrow().len() - 1, "about", 380, 400);

        // The account window, up to a refused password.
        app.edit_account(None);
        let n = desk.shared.windows.borrow().len() - 1;
        let w = app.account_window().unwrap();
        w.invoke_proceed();
        assert!(!w.get_error().is_empty());
        w.set_email("someone@gmail.com".into());
        w.invoke_email_typed();
        w.set_error("".into());
        desk.draw(n, "account", 540, 440);
        w.set_email("sara2@example.test".into());
        w.invoke_email_typed();
        fill_servers(&w, "sara@example.test", &account("sara", 1143).imap, &account("sara", 1143).smtp);
        w.set_servers_shown(true);
        w.set_password("wrong".into());
        w.invoke_proceed();
        desk.until("refusal", || !w.get_error().is_empty());
        desk.draw(n, "account-refused", 540, 440);
        // The small windows go with the main one, or the program would stay without a window.
        app.show_filters();
        ui.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(app.account_window().is_none() && app.filters_window().is_none());
        assert!(desk.shared.windows.borrow().iter().all(|w| !w.window().is_visible()));
        App::close();
    }
}
