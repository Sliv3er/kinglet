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
    // Behind `server.py --slow` the servers are as far away as real ones.
    let far = if std::env::var_os("KINGLET_FAR").is_some() { 1000 } else { 0 };
    let accounts = [crate::live::account("sara", 1143 + far), crate::live::account("nour", 1144 + far)];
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
        assert!(ui.get_has_html() && !ui.get_html_shown(), "opens as text");
        assert_eq!(ui.get_files().row_count(), 0, "the logo is part of the page");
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
        desk.until("older messages", || app.mails.row_count() > 130 && !app.st.borrow().more);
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

        // A filter made from a message, in the windows that look like Thunderbird's.
        app.pick(find("Your invoice for December").unwrap(), false, false);
        desk.until("invoice", || ui.get_subject() == "Your invoice for December");
        let last = || desk.shared.windows.borrow().len() - 1;
        ui.invoke_act("filters".into());
        let n = last();
        let w = app.filters_window().unwrap();
        desk.draw(n, "no-filters", 640, 520);
        ui.invoke_act("filter-message".into());
        let rules = || app.rules_window().unwrap();
        let r = rules();
        let row = |i: usize| r.get_rules().row_data(i).unwrap();
        assert_eq!(r.get_name(), "billing@example.test");
        assert_eq!((row(0).field, row(0).op, row(0).text.as_str()), (1, 2, "billing@example.test"));
        assert_eq!(
            r.get_folders().iter().map(|p| p.to_string()).collect::<Vec<_>>(),
            ["Choose Folder…", "Trash on this PC (corbeille)", "Inbox", "Drafts", "Sent", "Archive", "Trash on the mail server", "Reçus", "Work", "Work/Invoices"]
        );
        desk.draw(last(), "new-filter", 720, 640);
        r.invoke_save();
        assert_eq!(r.get_error(), "You must select a target folder");
        // Another rule, with a field that offers its values, then a header line of its own.
        r.invoke_add_rule(0);
        r.get_rules().set_row_data(1, RuleRow { field: 4, ..row(1) });
        r.invoke_field_chosen(1);
        assert_eq!((row(1).ops.row_count(), row(1).choices.row_count()), (3, 5));
        r.invoke_add_rule(1);
        r.get_rules().set_row_data(2, RuleRow { field: r.get_fields().row_count() as i32 - 1, ..row(2) });
        r.invoke_field_chosen(2);
        assert!(r.get_asking_header());
        desk.draw(last(), "header", 720, 640);
        r.invoke_header_named("List-Id:".into());
        assert_eq!(r.get_fields().row_data(row(2).field as usize).unwrap(), "List-Id");
        r.invoke_add_action(0);
        r.get_actions().set_row_data(1, ActionRow { kind: 2, ..r.get_actions().row_data(1).unwrap() });
        r.invoke_kind_chosen(1);
        r.get_rules().set_row_data(2, RuleRow { text: "promo".into(), ..row(2) });
        r.get_actions().set_row_data(0, ActionRow { folder: 6, ..r.get_actions().row_data(0).unwrap() });
        r.get_actions().set_row_data(1, ActionRow { kind: 3, needs: 0, folder: 0, text: "".into() });
        r.set_error("".into());
        desk.draw(last(), "rules", 720, 640);
        r.invoke_remove_action(1);
        r.invoke_remove_rule(2);
        r.invoke_remove_rule(1);
        r.get_actions().set_row_data(0, ActionRow { kind: 6, needs: 0, folder: 0, text: "".into() });
        r.invoke_save();
        assert!(app.rules_window().is_none(), "{}", r.get_error());
        w.set_folder(0);
        w.invoke_run();
        desk.until("sorted on request", || w.get_status() == "Filters moved 1 message to Trash");
        desk.until("invoice gone", || find("Your invoice for December").is_none());

        // The Trash on this computer, and a date that starts at yesterday.
        app.filter_form("sara", None, crate::filters::tests::filter("Old promo", vec![], vec![]));
        let r = rules();
        r.get_rules().set_row_data(0, RuleRow { field: 3, ..r.get_rules().row_data(0).unwrap() });
        r.invoke_field_chosen(0);
        assert_eq!(r.get_rules().row_data(0).unwrap().text, crate::filters::yesterday().as_str());
        r.get_rules().set_row_data(0, RuleRow { op: 3, ..r.get_rules().row_data(0).unwrap() });
        r.invoke_add_rule(0);
        r.get_rules().set_row_data(1, RuleRow { text: "keep in mind".into(), ..r.get_rules().row_data(1).unwrap() });
        r.get_actions().set_row_data(0, ActionRow { folder: 1, ..r.get_actions().row_data(0).unwrap() });
        desk.draw(last(), "local-trash", 720, 640);
        r.invoke_save();
        assert!(app.rules_window().is_none(), "{}", r.get_error());
        crate::live::deliver("Please keep in mind");
        desk.until("brought home", || ui.get_status() == "Filters moved 1 message to the Trash on this PC");
        app.open_view(View::Folder(local::ID.into(), local::TRASH.into()));
        desk.until("listed here", || find("Please keep in mind") == Some(0));
        app.pick(0, false, false);
        desk.until("read here", || ui.get_message_shown() && ui.get_subject() == "Please keep in mind");
        desk.draw(0, "local-folders", 1240, 1000);
        // Its only way out is back to an inbox, or gone for good after a question.
        assert_eq!(ui.get_targets().iter().map(|t| t.label.to_string()).collect::<Vec<_>>(), ["Inbox of sara@example.test", "Inbox of nour@example.test"]);
        ui.invoke_act("delete".into());
        assert_eq!(ui.get_ask_buttons().row_count(), 2);
        ui.invoke_answer(0);
        ui.invoke_move_to(0);
        desk.until("gone from here", || app.mails.row_count() == 0);
        app.open_view(View::Unified);
        desk.until("back", || find("Please keep in mind").is_some());
        app.filters.lock().unwrap().get_mut("sara").unwrap().retain(|f| f.name != "Old promo");
        app.close_filters();
        ui.invoke_act("filters".into());
        let n = last();
        let w = app.filters_window().unwrap();
        w.invoke_pick(0, false, false);

        // More filters: a copied one, a taken name, order, search, on and off, delete.
        w.invoke_copy();
        let r = rules();
        assert_eq!(r.get_name(), "billing@example.test copy");
        r.set_name("billing@example.test".into());
        r.invoke_save();
        assert!(r.get_error().contains("already exists"));
        r.set_name("Promotions".into());
        r.get_rules().set_row_data(0, RuleRow { field: 0, op: 0, text: "promo".into(), ..r.get_rules().row_data(0).unwrap() });
        r.invoke_field_chosen(0);
        r.invoke_save();
        assert!(app.rules_window().is_none(), "{}", r.get_error());
        app.filter_form("sara", None, crate::filters::tests::filter("Everything", vec![], vec![crate::filters::Action::Star]));
        let r = rules();
        for i in 0..3 {
            r.get_matching().set_row_data(i, Choice { checked: i == 2, ..r.get_matching().row_data(i).unwrap() });
        }
        r.invoke_matching_chosen();
        assert!(r.get_every());
        desk.draw(last(), "every", 720, 640);
        r.invoke_save();
        let names = || app.filters_of("sara").iter().map(|f| f.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(), ["Everything", "Promotions", "billing@example.test"]);
        w.invoke_order("bottom".into());
        assert_eq!(names(), ["Promotions", "billing@example.test", "Everything"]);
        w.invoke_order("up".into());
        w.invoke_order("up".into());
        w.invoke_order("up".into());
        w.invoke_order("down".into());
        assert_eq!(names(), ["Promotions", "Everything", "billing@example.test"]);
        w.invoke_toggle(-1);
        assert_eq!(app.filters_of("sara").iter().map(|f| f.on).collect::<Vec<_>>(), [true, false, true]);
        desk.draw(n, "filters", 640, 520);
        // The mouse reaches a row, shift takes the rows between.
        desk.click(n, 100.0, 152.0);
        assert_eq!(w.get_selected(), 1);
        w.invoke_pick(0, false, false);
        w.invoke_pick(2, false, true);
        assert_eq!(w.get_selected(), 3);
        w.set_search("every".into());
        w.invoke_searched();
        assert_eq!((w.get_filters().row_count(), w.get_can_order(), w.get_count().as_str()), (1, false, "1 of 3"));
        w.invoke_pick(0, false, false);
        w.invoke_remove();
        desk.draw(n, "delete-filter", 640, 520);
        w.invoke_answer(0);
        assert_eq!(names().len(), 3);
        w.invoke_answer(1);
        assert_eq!(names(), ["Promotions", "billing@example.test"]);
        assert_eq!(app.filter_lists(), config::load_filters(&[]).unwrap());

        ui.set_status("".into());
        crate::live::deliver("Promo of the day");
        desk.until("sorted by itself", || ui.get_status() == "Filters moved 1 message to Trash");
        assert!(find("Promo of the day").is_none());
        ui.invoke_act("filter-log".into());
        desk.draw(last(), "log", 680, 380);
        app.close_filters();
        ui.invoke_act("run-filters".into());
        desk.until("nothing left to do", || ui.get_status() == "No message fits these filters");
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
        // Sending does not work here, which must not stop anyone from reading.
        w.set_password("demopass".into());
        w.set_smtp_port("1".into());
        w.invoke_proceed();
        desk.until("account added", || app.account_window().is_none());
        let id = app.st.borrow().accounts.last().unwrap().id.clone();
        assert_eq!((app.st.borrow().accounts.len(), config::password(&id).unwrap().as_str()), (3, "demopass"));
        assert!(ui.get_status().contains("can receive, but not send yet"), "{}", ui.get_status());
        config::forget_password(&id);
        // The small windows go with the main one, or the program would stay without a window.
        app.show_filters();
        ui.window().dispatch_event(WindowEvent::CloseRequested);
        assert!(app.account_window().is_none() && app.filters_window().is_none());
        assert!(desk.shared.windows.borrow().iter().all(|w| !w.window().is_visible()));
        App::close();
    }
}
