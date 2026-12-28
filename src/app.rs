//! Joins the engine and the window. Everything here runs on the window's thread.

use crate::imap::{Emit, Engine};
use crate::mime::{self, Mail};
use crate::model::*;
use crate::richtext::{self, Kind as BlockKind, Rich};
use crate::{autoconfig, config, filters, local, notify, store};
use chrono::{Datelike, Local, TimeZone};
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, SharedString, StyledText, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

slint::include_modules!();

mod filtering;
mod htmlview;

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs a function on the window's thread, from any thread.
fn post(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app);
        }
    });
}

/// Account, folder and number of a message.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    account: String,
    path: String,
    uid: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum View {
    /// The inboxes of all accounts together.
    Unified,
    Folder(String, String),
}

struct Item {
    key: Key,
    mail: Envelope,
}

struct Mailbox {
    engine: Engine,
    /// Events of an engine that was replaced are ignored.
    generation: u32,
    state: State,
    folders: Vec<Folder>,
    lists: HashMap<String, (Arc<Vec<Envelope>>, bool)>,
}

struct Shown {
    key: Key,
    mail: Mail,
    rich: Rich,
    raw: Arc<Vec<u8>>,
    /// Only the beginning is here, the attachments follow.
    partial: bool,
}

struct Composer {
    ui: ComposeWindow,
    /// The accounts in the order of the From list.
    accounts: Vec<String>,
    /// What does not appear in the window: references and the draft it came from.
    base: Outgoing,
    /// The account that stores `base.answers` and `base.draft`.
    origin: Option<String>,
    files: RefCell<Vec<(String, Arc<Vec<u8>>)>>,
    /// The fields as they were, to know whether something would be lost.
    before: RefCell<Outgoing>,
}

#[derive(Default)]
struct St {
    accounts: Vec<Account>,
    boxes: HashMap<String, Mailbox>,
    view: Option<View>,
    items: Vec<Item>,
    more: bool,
    selected: HashSet<Key>,
    current: Option<Key>,
    anchor: Option<Key>,
    shown: Option<Shown>,
    /// The last value tells that only the beginning is here.
    bodies: VecDeque<(Key, Arc<Vec<u8>>, bool)>,
    folder_rows: Vec<(String, Option<String>)>,
    targets: Vec<String>,
    composers: HashMap<u32, Rc<Composer>>,
    account_window: Option<Rc<AccountWindow>>,
    editing: Option<Account>,
    /// The servers in the account window were guessed, nobody confirmed them.
    guessed: bool,
    /// Older messages are on their way.
    older: bool,
    counter: u32,
}

type Answer = Box<dyn FnOnce(&Rc<App>, i32)>;

pub struct App {
    pub ui: MainWindow,
    st: RefCell<St>,
    rt: tokio::runtime::Runtime,
    mails: Rc<VecModel<MailRow>>,
    ask: RefCell<Option<Answer>>,
    quiet: Cell<bool>,
    filters: filters::Shared,
    editor: RefCell<filtering::Editor>,
    about: RefCell<Option<AboutWindow>>,
    html: RefCell<Option<htmlview::HtmlView>>,
}

impl App {
    pub fn new() -> Result<Rc<App>, slint::PlatformError> {
        let ui = MainWindow::new()?;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("threads");
        let mails = Rc::new(VecModel::default());
        ui.set_mails(ModelRc::from(mails.clone()));
        let app = Rc::new(App {
            ui,
            st: Default::default(),
            rt,
            mails,
            ask: Default::default(),
            quiet: Cell::new(false),
            filters: Default::default(),
            editor: Default::default(),
            about: Default::default(),
            html: Default::default(),
        });
        APP.with(|a| *a.borrow_mut() = Some(app.clone()));
        app.connect();
        app.refresh_folders();
        app.show_list();
        Ok(app)
    }

    /// Breaks the circle between the window and the program, so the connections close.
    pub fn close() {
        APP.with(|a| a.borrow_mut().take());
    }

    /// No Windows notifications, for tests.
    #[cfg(test)]
    pub fn hush(&self) {
        self.quiet.set(true);
    }

    fn connect(self: &Rc<Self>) {
        macro_rules! on {
            ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                self.ui.$set(move |$($arg),*| {
                    if let Some($app) = weak.upgrade() { $body }
                });
            }};
        }
        let weak = Rc::downgrade(self);
        self.ui.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                a.close_side_windows();
            }
            CloseRequestResponse::HideWindow
        });
        on!(on_act, |app, what| {
            app.leave_page();
            app.act(&what);
        });
        on!(on_open_folder, |app, i| {
            app.leave_page();
            app.open_row(i as usize);
        });
        on!(on_pick, |app, i, ctrl, shift| {
            app.leave_page();
            app.pick(i as usize, ctrl, shift);
        });
        on!(on_html_moved, |app| app.place_html());
        on!(on_menu_for, |app, i| app.menu_for(i as usize));
        on!(on_star, |app, i| app.star(i as usize));
        on!(on_step, |app, by, extend| app.step(by, extend));
        on!(on_older, |app| app.older());
        on!(on_move_to, |app, n| app.move_to(n as usize));
        on!(on_link, |app, url| app.link(&url));
        on!(on_save_file, |app, i| app.save_file(i as usize));
        on!(on_save_all, |app| app.save_all());
        on!(on_edit_draft, |app| app.edit_draft());
        on!(on_copy_all, |app| app.copy_all());
        on!(on_account_settings, |app, i| app.account_settings(i));
        on!(on_account_remove, |app, i| app.account_remove(i));
        on!(on_answer, |app, i| {
            app.ui.set_ask_buttons(ModelRc::default());
            app.place_html();
            let answer = app.ask.borrow_mut().take();
            if let Some(f) = answer {
                f(&app, i);
            }
        });
    }

    fn ask(&self, title: &str, text: &str, buttons: &[&str], answer: impl FnOnce(&Rc<App>, i32) + 'static) {
        *self.ask.borrow_mut() = Some(Box::new(answer));
        self.ui.set_ask_title(title.into());
        self.ui.set_ask_text(text.into());
        self.ui.set_ask_buttons(strings(buttons.iter()));
        self.leave_page();
        self.place_html();
    }

    fn status(&self, text: &str, error: bool) {
        self.ui.set_status(text.into());
        self.ui.set_status_error(error);
    }

    // ---- accounts -------------------------------------------------------------------------

    /// Opens every saved account.
    pub fn start(self: &Rc<Self>) {
        match config::load() {
            Ok(accounts) => {
                let ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
                let filters = self.load_filters(&ids);
                self.open_local();
                store::tidy(&ids);
                for a in accounts {
                    match config::password(&a.id) {
                        Ok(p) => self.open_account(a, p),
                        // Kept in the list, the settings window can store a new password.
                        Err(e) => {
                            let text = format!("{}: {e}", a.email);
                            self.open_account(a, String::new());
                            self.status(&text, true);
                        }
                    }
                }
                if let Err(e) = filters {
                    self.status(&format!("{e:#}. No mail is filtered"), true);
                }
            }
            Err(e) => {
                self.status(&format!("{e:#}"), true);
                return;
            }
        }
        if self.st.borrow().accounts.is_empty() {
            self.edit_account(None);
        }
    }

    /// The folders on this computer stand beside the accounts.
    fn open_local(self: &Rc<Self>) {
        let generation = {
            let mut st = self.st.borrow_mut();
            if st.boxes.contains_key(local::ID) {
                return;
            }
            st.counter += 1;
            st.counter
        };
        let emit: Emit = Arc::new(move |e| post(move |app| app.event(local::ID, generation, e)));
        let engine = Engine::local(self.rt.handle(), emit);
        let b = Mailbox { engine, generation, state: State::Online, folders: local::folders(), lists: HashMap::new() };
        self.st.borrow_mut().boxes.insert(local::ID.into(), b);
        self.refresh_folders();
    }

    pub fn open_account(self: &Rc<Self>, account: Account, password: String) {
        self.open_local();
        let generation = {
            let mut st = self.st.borrow_mut();
            st.counter += 1;
            match st.accounts.iter_mut().find(|a| a.id == account.id) {
                Some(a) => *a = account.clone(),
                None => st.accounts.push(account.clone()),
            }
            st.counter
        };
        let id = account.id.clone();
        let emit: Emit = {
            let id = id.clone();
            Arc::new(move |e| {
                let id = id.clone();
                post(move |app| app.event(&id, generation, e));
            })
        };
        let mut mailbox = Mailbox {
            engine: Engine::start(self.rt.handle(), account, password, self.filters.clone(), emit),
            generation,
            state: State::Connecting,
            folders: Vec::new(),
            lists: HashMap::new(),
        };
        if let Some(l) = mailbox.engine.list("INBOX") {
            mailbox.lists.insert("INBOX".into(), l);
        }
        {
            let mut st = self.st.borrow_mut();
            st.boxes.insert(id.clone(), mailbox);
            st.view = Some(match st.accounts.len() {
                1 => View::Folder(id, "INBOX".into()),
                _ => View::Unified,
            });
        }
        self.refresh_folders();
        self.show_list();
    }

    /// The account of the open folder, else the first one.
    fn current_account(&self) -> Option<Account> {
        let st = self.st.borrow();
        let id = match (&st.view, &st.current) {
            (Some(View::Folder(id, _)), _) => id.clone(),
            (_, Some(k)) => k.account.clone(),
            _ => String::new(),
        };
        st.accounts.iter().find(|a| a.id == id).or(st.accounts.first()).cloned()
    }

    fn row_account(&self, row: i32) -> Option<Account> {
        if row < 0 {
            return self.current_account();
        }
        let st = self.st.borrow();
        let id = &st.folder_rows.get(row as usize)?.0;
        st.accounts.iter().find(|a| a.id == *id).cloned()
    }

    fn account_settings(self: &Rc<Self>, row: i32) {
        if let Some(a) = self.row_account(row) {
            self.edit_account(Some(a));
        }
    }

    fn account_remove(self: &Rc<Self>, row: i32) {
        let Some(a) = self.row_account(row) else { return };
        let title = format!("Remove {}?", a.email);
        let text = "Kinglet forgets the account and its password. The messages stay on the server.";
        self.ask(&title, text, &["Cancel", "Remove account"], move |app, i| {
            if i != 1 {
                return;
            }
            let rest = {
                let mut st = app.st.borrow_mut();
                st.accounts.retain(|x| x.id != a.id);
                st.boxes.remove(&a.id);
                st.bodies.retain(|(k, ..)| k.account != a.id);
                st.selected.clear();
                (st.current, st.anchor, st.shown) = (None, None, None);
                st.view = match st.accounts.as_slice() {
                    [] => None,
                    [one] => Some(View::Folder(one.id.clone(), "INBOX".into())),
                    _ => Some(View::Unified),
                };
                st.accounts.clone()
            };
            if let Err(e) = config::save(&rest) {
                app.status(&format!("{e:#}"), true);
            }
            config::forget_password(&a.id);
            config::forget_mark(&a.id);
            store::forget(a.id.clone());
            app.drop_filters_of(&a.id);
            app.refresh_folders();
            app.show_list();
            app.show_message();
        });
    }

    pub fn edit_account(self: &Rc<Self>, account: Option<Account>) {
        let Ok(w) = AccountWindow::new() else { return };
        let w = Rc::new(w);
        if let Some(a) = &account {
            w.set_existing(true);
            w.set_name(a.name.as_str().into());
            w.set_email(a.email.as_str().into());
            w.set_gmail(a.is_gmail());
            fill_servers(&w, &a.user, &a.imap, &a.smtp);
            w.set_servers_shown(true);
        }
        let old = {
            let mut st = self.st.borrow_mut();
            st.editing = account;
            st.account_window.replace(w.clone())
        };
        if let Some(o) = old {
            let _ = o.hide();
        }
        let app = Rc::downgrade(self);
        w.on_proceed(move || {
            if let Some(a) = app.upgrade() {
                a.account_proceed();
            }
        });
        let app = Rc::downgrade(self);
        w.on_cancel(move || {
            if let Some(a) = app.upgrade() {
                a.close_account_window();
            }
        });
        let app = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            if let Some(a) = app.upgrade() {
                a.close_account_window();
            }
            CloseRequestResponse::HideWindow
        });
        let weak = w.as_weak();
        w.on_email_typed(move || {
            if let Some(w) = weak.upgrade() {
                let e = w.get_email().to_lowercase();
                w.set_gmail(e.ends_with("@gmail.com") || e.ends_with("@googlemail.com"));
                w.set_servers_shown(false);
                w.set_error("".into());
                w.set_note("".into());
            }
        });
        w.on_open_app_passwords(|| drop(open::that_detached("https://myaccount.google.com/apppasswords")));
        let _ = w.show();
        w.invoke_focus_first();
    }

    fn close_account_window(&self) {
        let w = {
            let mut st = self.st.borrow_mut();
            st.editing = None;
            st.account_window.take()
        };
        if let Some(w) = w {
            let _ = w.hide();
        }
    }

    fn account_window(&self) -> Option<Rc<AccountWindow>> {
        self.st.borrow().account_window.clone()
    }

    fn account_proceed(self: &Rc<Self>) {
        let Some(w) = self.account_window() else { return };
        w.set_error("".into());
        let email = w.get_email().trim().to_string();
        let valid = email.rsplit_once('@').is_some_and(|(l, d)| !l.is_empty() && d.contains('.')) && !email.contains(char::is_whitespace);
        if !valid {
            return w.set_error("Enter a complete address, like name@example.com".into());
        }
        if w.get_password().is_empty() && !w.get_existing() {
            return w.set_error("Enter the password".into());
        }
        if self.st.borrow().accounts.iter().any(|a| a.email.eq_ignore_ascii_case(&email)) && !w.get_existing() {
            return w.set_error(format!("{email} is already here").into());
        }
        if w.get_servers_shown() {
            return self.account_check();
        }
        w.set_busy(true);
        w.set_note("Looking for the servers…".into());
        self.rt.spawn(async move {
            let found = autoconfig::lookup(&email).await;
            post(move |app| {
                let Some(w) = app.account_window().filter(|w| w.get_email().trim() == email) else { return };
                w.set_busy(false);
                w.set_note("".into());
                let Some(f) = found else { return w.set_error("Enter a complete address, like name@example.com".into()) };
                fill_servers(&w, &f.user, &f.imap, &f.smtp);
                if f.web_only {
                    let host = f.imap.host;
                    return w.set_error(format!("{host} only accepts a sign-in through its web page, which Kinglet does not support yet").into());
                }
                app.st.borrow_mut().guessed = f.sure != autoconfig::Sure::Known;
                match f.sure {
                    autoconfig::Sure::Known | autoconfig::Sure::Answered => app.account_check(),
                    autoconfig::Sure::Foreign => {
                        w.set_servers_shown(true);
                        w.set_note("These servers answered. Is this your provider?".into());
                    }
                    autoconfig::Sure::Guess => {
                        w.set_servers_shown(true);
                        let domain = email.rsplit('@').next().unwrap_or_default();
                        w.set_error(format!("No mail server was found for {domain}. Enter the names your provider gives for IMAP and SMTP").into());
                    }
                }
            });
        });
    }

    /// Signs in with the settings of the window and keeps them if it works.
    fn account_check(self: &Rc<Self>) {
        let Some(w) = self.account_window() else { return };
        let editing = self.st.borrow().editing.clone();
        let server = |host: SharedString, port: SharedString, security: i32| -> Result<Server, String> {
            let host = host.trim().to_string();
            let port = port.trim().parse::<u16>().ok().filter(|p| *p > 0);
            if host.is_empty() {
                return Err("Enter the name of both servers".into());
            }
            let security = [Security::Tls, Security::StartTls, Security::None][security.clamp(0, 2) as usize];
            let s = Server { host, port: port.ok_or("A port is a number from 1 to 65535")?, security };
            s.check().map_err(|e| e.to_string())?;
            Ok(s)
        };
        let servers = server(w.get_imap_host(), w.get_imap_port(), w.get_imap_security())
            .and_then(|i| Ok((i, server(w.get_smtp_host(), w.get_smtp_port(), w.get_smtp_security())?)));
        let (imap, smtp) = match servers {
            Ok(s) => s,
            Err(e) => return w.set_error(e.into()),
        };
        let email = w.get_email().trim().to_string();
        let account = Account {
            id: editing.as_ref().map(|a| a.id.clone()).unwrap_or_else(|| config::random_hex(8)),
            name: w.get_name().trim().into(),
            user: Some(w.get_user().trim().to_string()).filter(|u| !u.is_empty()).unwrap_or(email.clone()),
            email,
            imap,
            smtp,
        };
        let typed = w.get_password().to_string();
        let password = if typed.is_empty() { config::password(&account.id).unwrap_or_default() } else { typed };
        if password.is_empty() {
            return w.set_error("Enter the password".into());
        }
        w.set_busy(true);
        w.set_note(format!("Signing in at {}…", account.imap.host).into());
        let guessed = self.st.borrow().guessed;
        self.rt.spawn(async move {
            let result = crate::imap::settle(&account, &password, guessed).await;
            post(move |app| {
                let Some(w) = app.account_window().filter(|w| w.get_email().trim() == account.email) else { return };
                w.set_busy(false);
                w.set_note("".into());
                let saved = result.and_then(|(account, trouble)| {
                    config::set_password(&account.id, &password)?;
                    let mut all = app.st.borrow().accounts.clone();
                    match all.iter_mut().find(|a| a.id == account.id) {
                        Some(a) => *a = account.clone(),
                        None => all.push(account.clone()),
                    }
                    config::save(&all)?;
                    Ok((account, trouble))
                });
                match saved {
                    Ok((account, trouble)) => {
                        app.close_account_window();
                        match trouble {
                            None => app.status(&format!("{} is ready", account.email), false),
                            Some(t) => app.status(&format!("{} can receive, but not send yet. {t}", account.email), true),
                        }
                        app.open_account(account, password);
                    }
                    Err(e) => {
                        w.set_servers_shown(true);
                        w.set_error(format!("{e:#}").into());
                    }
                }
            });
        });
    }

    // ---- events of the engine -------------------------------------------------------------

    fn event(self: &Rc<Self>, id: &str, generation: u32, event: Event) {
        let mut st = self.st.borrow_mut();
        let email = st.accounts.iter().find(|a| a.id == id).map(|a| a.email.clone()).unwrap_or_default();
        let Some(b) = st.boxes.get_mut(id).filter(|b| b.generation == generation) else { return };
        match event {
            Event::State(s) => {
                let changed = b.state != s;
                b.state = s.clone();
                drop(st);
                match s {
                    State::Offline(t) | State::Refused(t) if changed => self.status(&t, true),
                    State::Online if self.ui.get_status_error() => self.status("", false),
                    _ => {}
                }
                self.refresh_folders();
                self.show_empty();
            }
            Event::Folders(f) => {
                b.folders = f;
                drop(st);
                self.refresh_folders();
            }
            Event::Unread { path, unread } => {
                if let Some(f) = b.folders.iter_mut().find(|f| f.path == path) {
                    f.unread = unread;
                }
                drop(st);
                self.refresh_folders();
            }
            Event::List { path, mails, more } => {
                b.lists.insert(path.clone(), (mails, more));
                let waited = std::mem::take(&mut st.older);
                let visible = match &st.view {
                    Some(View::Unified) => path == "INBOX",
                    Some(View::Folder(a, p)) => a == id && *p == path,
                    None => false,
                };
                drop(st);
                if visible {
                    self.show_list();
                    if waited {
                        self.status("", false);
                    }
                }
            }
            Event::Body { path, uid, raw, partial } => {
                let key = Key { account: id.into(), path, uid };
                st.bodies.retain(|(k, ..)| *k != key);
                st.bodies.push_back((key.clone(), raw, partial));
                // Forty messages, or fewer when they are large. The last one always stays.
                while st.bodies.len() > 40
                    || (st.bodies.len() > 1 && st.bodies.iter().map(|(_, r, _)| r.len()).sum::<usize>() > 60_000_000)
                {
                    st.bodies.pop_front();
                }
                let wanted = st.current.as_ref() == Some(&key);
                drop(st);
                if wanted {
                    self.show_message();
                }
            }
            Event::Unreadable { path, uid, error } => {
                let wanted = st.current.as_ref().is_some_and(|k| k.account == id && k.path == path && k.uid == uid);
                drop(st);
                if wanted {
                    self.status(&error, true);
                    self.ui.set_message_placeholder("This message could not be loaded".into());
                }
            }
            Event::Arrived(mails) => {
                drop(st);
                if !self.quiet.get() {
                    flash(self.ui.window());
                    let id = id.to_string();
                    let uid = mails.iter().map(|m| m.uid).max().unwrap_or(0);
                    notify::new_mail(&email, &mails, move || {
                        let key = Key { account: id.clone(), path: "INBOX".into(), uid };
                        post(move |app| app.reveal(key));
                    });
                }
            }
            Event::Sorted { moved, kept, asked } => {
                drop(st);
                self.sorted(moved, kept, asked);
            }
            Event::Local => {
                if let Some(b) = st.boxes.get(local::ID) {
                    b.engine.send(Cmd::Refresh(local::TRASH.into()));
                }
            }
            Event::Log(line) => {
                drop(st);
                self.log(&line);
            }
            Event::Done { ticket, note } => {
                let composer = st.composers.remove(&ticket);
                drop(st);
                if let Some(c) = composer {
                    let what = if c.ui.get_busy_text().starts_with("Saving") { "Draft saved" } else { "Message sent" };
                    let _ = c.ui.hide();
                    self.status(note.as_deref().unwrap_or(what), note.is_some());
                }
            }
            Event::Undone { ticket, error } => {
                let composer = st.composers.get(&ticket).cloned();
                drop(st);
                if let Some(c) = composer {
                    c.ui.set_busy(false);
                    c.ui.set_error(error.into());
                }
            }
            Event::Failed(t) => {
                drop(st);
                self.status(&t, true);
                self.show_empty();
            }
        }
    }

    /// Shows a message in its inbox, after a click on a notification.
    fn reveal(self: &Rc<Self>, key: Key) {
        let window = self.ui.window();
        window.set_minimized(false);
        raise(window);
        {
            let mut st = self.st.borrow_mut();
            if !st.boxes.contains_key(&key.account) {
                return;
            }
            if st.view != Some(View::Unified) {
                st.view = Some(View::Folder(key.account.clone(), key.path.clone()));
            }
        }
        self.refresh_folders();
        self.show_list();
        let i = self.st.borrow().items.iter().position(|i| i.key == key);
        if let Some(i) = i {
            self.pick(i, false, false);
        }
    }

    // ---- folders --------------------------------------------------------------------------

    fn refresh_folders(&self) {
        let mut st = self.st.borrow_mut();
        let mut rows = Vec::new();
        let mut keys = Vec::new();
        let unread = |b: &Mailbox| b.folders.iter().find(|f| f.kind == Kind::Inbox).map_or(0, |f| f.unread);
        if st.accounts.len() > 1 {
            rows.push(FolderRow {
                label: "All inboxes".into(),
                icon: 8,
                unread: st.boxes.values().map(unread).sum::<u32>() as i32,
                selectable: true,
                selected: st.view == Some(View::Unified),
                ..Default::default()
            });
            keys.push((String::new(), None));
        }
        // The local folders come last, like in Thunderbird.
        let accounts = st.accounts.iter().map(|a| (a.id.as_str(), a.email.as_str()));
        for (id, name) in accounts.chain([(local::ID, "Local Folders")]) {
            let Some(b) = st.boxes.get(id) else { continue };
            let (note, trouble) = match b.state {
                State::Online => ("", false),
                State::Connecting => ("Connecting…", false),
                State::Offline(_) => ("Offline", true),
                State::Refused(_) => ("Sign-in refused", true),
            };
            rows.push(FolderRow {
                label: name.into(),
                header: true,
                local: id == local::ID,
                note: note.into(),
                trouble,
                ..Default::default()
            });
            keys.push((id.to_string(), None));
            for f in &b.folders {
                let here = matches!(&st.view, Some(View::Folder(a, p)) if a == id && *p == f.path);
                rows.push(FolderRow {
                    label: f.label.as_str().into(),
                    depth: f.depth as i32,
                    icon: f.kind as i32,
                    unread: f.unread as i32,
                    selectable: f.selectable,
                    selected: here,
                    ..Default::default()
                });
                keys.push((id.to_string(), Some(f.path.clone())));
            }
        }
        st.folder_rows = keys;
        let total: u32 = st.boxes.values().map(unread).sum();
        let has_account = !st.accounts.is_empty();
        drop(st);
        self.ui.set_folders(ModelRc::new(VecModel::from(rows)));
        self.ui.set_has_account(has_account);
        self.ui.set_window_title(if total > 0 { format!("Inbox ({total}) - Kinglet").into() } else { "Kinglet".into() });
        self.show_summary();
        self.refresh_targets();
    }

    /// The folders offered by "Move to": those of the account of the selected messages.
    fn refresh_targets(&self) {
        let mut st = self.st.borrow_mut();
        let account = st.current.as_ref().map(|k| k.account.clone()).or(match &st.view {
            Some(View::Folder(a, _)) => Some(a.clone()),
            _ => None,
        });
        let here = st.current.as_ref().map(|k| k.path.clone());
        let mut rows = Vec::new();
        let mut paths = Vec::new();
        if account.as_deref() == Some(local::ID) {
            // Back to a mail server.
            for a in &st.accounts {
                rows.push(Target { label: format!("Inbox of {}", a.email).into(), depth: 0 });
                paths.push(a.id.clone());
            }
        } else if let Some(b) = account.and_then(|a| st.boxes.get(&a)) {
            rows.push(Target { label: "Trash on this PC (corbeille)".into(), depth: 0 });
            paths.push(local::TRASH.into());
            for f in b.folders.iter().filter(|f| f.selectable && Some(&f.path) != here.as_ref()) {
                rows.push(Target { label: format!("{}{}", "    ".repeat(f.depth), f.label).into(), depth: f.depth as i32 });
                paths.push(f.path.clone());
            }
        }
        if st.targets == paths && self.ui.get_targets().row_count() == paths.len() {
            return;
        }
        st.targets = paths;
        drop(st);
        self.ui.set_targets(ModelRc::new(VecModel::from(rows)));
    }

    fn open_row(self: &Rc<Self>, row: usize) {
        let view = {
            let st = self.st.borrow();
            match st.folder_rows.get(row) {
                Some((a, _)) if a.is_empty() => View::Unified,
                Some((a, Some(p))) => {
                    let selectable = st.boxes[a].folders.iter().any(|f| f.path == *p && f.selectable);
                    if !selectable {
                        return;
                    }
                    View::Folder(a.clone(), p.clone())
                }
                Some((a, None)) => {
                    let refused = matches!(st.boxes[a].state, State::Refused(_));
                    let account = st.accounts.iter().find(|x| x.id == *a).cloned();
                    drop(st);
                    if refused {
                        self.edit_account(account);
                    }
                    return;
                }
                None => return,
            }
        };
        self.open_view(view);
    }

    pub fn open_view(self: &Rc<Self>, view: View) {
        {
            let mut st = self.st.borrow_mut();
            if st.view.as_ref() != Some(&view) {
                st.selected.clear();
                (st.current, st.anchor, st.shown) = (None, None, None);
            }
            // What was there last time shows at once, the server corrects it.
            if let View::Folder(a, p) = &view
                && let Some(b) = st.boxes.get_mut(a)
                && !b.lists.contains_key(p)
                && let Some(l) = b.engine.list(p)
            {
                b.lists.insert(p.clone(), l);
            }
            st.older = false;
            st.view = Some(view);
        }
        self.get();
        self.refresh_folders();
        self.show_list();
        self.show_message();
    }

    /// Asks the server for the present state of what is on screen.
    fn get(&self) {
        let st = self.st.borrow();
        match &st.view {
            Some(View::Unified) => {
                for b in st.boxes.values() {
                    b.engine.send(Cmd::Refresh("INBOX".into()));
                }
            }
            Some(View::Folder(a, p)) => {
                if let Some(b) = st.boxes.get(a) {
                    b.engine.send(Cmd::Refresh(p.clone()));
                }
            }
            None => {}
        }
    }

    // ---- the message list -----------------------------------------------------------------

    fn collect(st: &St) -> (Vec<Item>, bool) {
        let sources: Vec<(&String, &str)> = match &st.view {
            Some(View::Unified) => st.accounts.iter().map(|a| (&a.id, "INBOX")).collect(),
            Some(View::Folder(a, p)) => vec![(a, p.as_str())],
            None => Vec::new(),
        };
        let lists: Vec<_> = sources
            .into_iter()
            .filter_map(|(a, p)| Some((a, p, st.boxes.get(a)?.lists.get(p)?)))
            .collect();
        // One account may be loaded further back than another. Older mail is only shown once
        // every account has reached that date, otherwise there would be silent gaps.
        let from = lists
            .iter()
            .filter(|(_, _, (_, more))| *more && lists.len() > 1)
            .filter_map(|(_, _, (mails, _))| mails.iter().map(|m| m.date).min())
            .max()
            .unwrap_or(i64::MIN);
        let mut items: Vec<Item> = Vec::new();
        for (a, p, (mails, _)) in &lists {
            items.extend(mails.iter().filter(|m| m.date >= from).map(|m| Item {
                key: Key { account: a.to_string(), path: p.to_string(), uid: m.uid },
                mail: m.clone(),
            }));
        }
        items.sort_by(|a, b| b.mail.date.cmp(&a.mail.date).then(b.key.uid.cmp(&a.key.uid)));
        (items, lists.iter().any(|(_, _, (_, more))| *more))
    }

    fn show_list(self: &Rc<Self>) {
        let mut st = self.st.borrow_mut();
        let (items, more) = Self::collect(&st);
        let present: HashSet<&Key> = items.iter().map(|i| &i.key).collect();
        st.selected.retain(|k| present.contains(k));
        let lost = st.current.as_ref().is_some_and(|k| !present.contains(k));
        drop(present);
        if lost {
            (st.current, st.shown) = (None, None);
        }
        (st.items, st.more) = (items, more);
        let sent_like = match &st.view {
            Some(View::Folder(a, p)) => st.boxes.get(a).is_some_and(|b| {
                b.folders.iter().any(|f| f.path == *p && matches!(f.kind, Kind::Sent | Kind::Drafts))
            }),
            _ => false,
        };
        let unified = st.view == Some(View::Unified);
        let now = Local::now();
        let mut rows: Vec<MailRow> = st
            .items
            .iter()
            .map(|i| {
                let m = &i.mail;
                let from = if sent_like {
                    let to: Vec<_> = m.to.iter().map(Address::short).collect();
                    if to.is_empty() { "(no recipient)".into() } else { format!("To {}", to.join(", ")) }
                } else if m.from.short().is_empty() {
                    "(unknown sender)".into()
                } else {
                    m.from.short().to_string()
                };
                MailRow {
                    from: from.into(),
                    subject: notify::subject(m).into(),
                    date: short_date(m.date, now).into(),
                    account: match unified {
                        true => st.accounts.iter().find(|a| a.id == i.key.account).map(|a| a.email.as_str().into()).unwrap_or_default(),
                        false => SharedString::default(),
                    },
                    unread: !m.seen,
                    flagged: m.flagged,
                    answered: m.answered,
                    attachment: m.attachment,
                    selected: st.selected.contains(&i.key),
                    older: false,
                }
            })
            .collect();
        if more {
            rows.push(MailRow { older: true, ..Default::default() });
        }
        let current = st.current.as_ref().and_then(|k| st.items.iter().position(|i| i.key == *k));
        drop(st);
        // Only what changed is replaced, so the list keeps its place.
        for (i, row) in rows.iter().enumerate() {
            match self.mails.row_data(i) {
                Some(old) if old == *row => {}
                Some(_) => self.mails.set_row_data(i, row.clone()),
                None => self.mails.push(row.clone()),
            }
        }
        while self.mails.row_count() > rows.len() {
            self.mails.remove(self.mails.row_count() - 1);
        }
        self.ui.set_show_account(unified);
        self.ui.set_has_older(more);
        self.ui.set_current(current.map_or(-1, |i| i as i32));
        if lost {
            self.show_message();
        }
        self.show_summary();
        self.show_empty();
        self.show_actions();
        self.refresh_targets();
    }

    fn show_summary(&self) {
        let st = self.st.borrow();
        let (title, unread) = match &st.view {
            Some(View::Unified) => (
                "All inboxes".to_string(),
                st.boxes.values().flat_map(|b| &b.folders).filter(|f| f.kind == Kind::Inbox).map(|f| f.unread).sum(),
            ),
            Some(View::Folder(a, p)) => match st.boxes.get(a).and_then(|b| b.folders.iter().find(|f| f.path == *p)) {
                Some(f) => (f.label.clone(), f.unread),
                None => ("Inbox".into(), 0),
            },
            None => (String::new(), 0),
        };
        self.ui.set_list_title(title.into());
        let summary = if st.selected.len() > 1 {
            format!("{} selected", st.selected.len())
        } else if unread > 0 {
            format!("{unread} unread")
        } else {
            String::new()
        };
        self.ui.set_list_summary(summary.into());
    }

    /// What the empty list says: loading, no connection, or really empty.
    fn show_empty(&self) {
        let st = self.st.borrow();
        let ids: Vec<&String> = match &st.view {
            Some(View::Unified) => st.accounts.iter().map(|a| &a.id).collect(),
            Some(View::Folder(a, _)) => vec![a],
            None => Vec::new(),
        };
        let path = match &st.view {
            Some(View::Folder(_, p)) => p.as_str(),
            _ => "INBOX",
        };
        let boxes: Vec<_> = ids.iter().filter_map(|a| st.boxes.get(*a)).collect();
        let text = if boxes.is_empty() {
            "No account yet. Add one with Accounts, Add an account."
        } else if boxes.iter().any(|b| b.lists.contains_key(path)) {
            "No messages here"
        } else if boxes.iter().all(|b| matches!(b.state, State::Refused(_))) {
            "The server refused the password. Click the account to change it."
        } else if boxes.iter().all(|b| matches!(b.state, State::Offline(_) | State::Refused(_))) {
            "No connection to the server. Kinglet keeps trying."
        } else {
            "Loading…"
        };
        self.ui.set_list_empty(text.into());
    }

    fn show_actions(&self) {
        let st = self.st.borrow();
        let chosen: Vec<_> = st.items.iter().filter(|i| st.selected.contains(&i.key)).collect();
        self.ui.set_has_selection(!chosen.is_empty());
        self.ui.set_has_message(st.selected.len() == 1 && st.shown.is_some());
        self.ui.set_selection_starred(!chosen.is_empty() && chosen.iter().all(|i| i.mail.flagged));
        self.ui.set_selection_unread(chosen.iter().any(|i| !i.mail.seen));
        let placeholder = match st.selected.len() {
            0 => "No message selected".to_string(),
            1 => "Loading…".to_string(),
            n => format!("{n} messages selected"),
        };
        self.ui.set_message_placeholder(placeholder.into());
    }

    fn pick(self: &Rc<Self>, i: usize, ctrl: bool, shift: bool) {
        {
            let mut st = self.st.borrow_mut();
            let Some(key) = st.items.get(i).map(|x| x.key.clone()) else { return };
            let anchor = st.anchor.clone().and_then(|a| st.items.iter().position(|x| x.key == a));
            if shift && let Some(a) = anchor {
                let range = a.min(i)..=a.max(i);
                st.selected = st.items[range].iter().map(|x| x.key.clone()).collect();
            } else if ctrl {
                if !st.selected.remove(&key) {
                    st.selected.insert(key.clone());
                }
                st.anchor = Some(key.clone());
            } else {
                st.selected = HashSet::from([key.clone()]);
                st.anchor = Some(key.clone());
            }
            st.current = Some(key);
            // With Ctrl the last click may have removed a message, the reading pane follows what is left.
            if st.selected.len() == 1 {
                st.current = st.selected.iter().next().cloned();
            }
        }
        self.show_list();
        self.show_message();
    }

    /// A right click keeps a selection that contains the row, else it selects the row.
    fn menu_for(self: &Rc<Self>, i: usize) {
        let inside = {
            let st = self.st.borrow();
            st.items.get(i).is_some_and(|x| st.selected.contains(&x.key))
        };
        if !inside {
            self.pick(i, false, false);
        }
    }

    fn step(self: &Rc<Self>, by: i32, extend: bool) {
        let to = {
            let st = self.st.borrow();
            if st.items.is_empty() {
                return;
            }
            let last = st.items.len() as i32 - 1;
            let at = st.current.as_ref().and_then(|k| st.items.iter().position(|i| i.key == *k));
            match at {
                Some(at) => (at as i32).saturating_add(by).clamp(0, last),
                None => 0,
            }
        };
        self.pick(to as usize, false, extend);
    }

    fn older(&self) {
        if std::mem::replace(&mut self.st.borrow_mut().older, true) {
            return;
        }
        let st = self.st.borrow();
        let ids: Vec<(&String, &str)> = match &st.view {
            Some(View::Unified) => st.accounts.iter().map(|a| (&a.id, "INBOX")).collect(),
            Some(View::Folder(a, p)) => vec![(a, p.as_str())],
            None => return,
        };
        for (a, p) in ids {
            if let Some(b) = st.boxes.get(a)
                && b.lists.get(p).is_some_and(|(_, more)| *more)
            {
                b.engine.send(Cmd::Older(p.into()));
            }
        }
        drop(st);
        self.status("Loading older messages…", false);
    }

    // ---- actions --------------------------------------------------------------------------

    pub fn act(self: &Rc<Self>, what: &str) {
        match what {
            "write" => self.compose(Outgoing::default(), None, false),
            "get" => {
                self.status("", false);
                self.get();
            }
            "reply" => self.reply(false),
            "reply-all" => self.reply(true),
            "forward" => self.forward(),
            "archive" if self.st.borrow().current.as_ref().is_some_and(|k| k.account == local::ID) => {
                self.status("Use “Move to” to put this mail back into an inbox", false);
            }
            "archive" => self.take_away(|path, uids| Cmd::Archive { path, uids }),
            "delete" => self.delete(),
            "star" => {
                let on = !self.ui.get_selection_starred();
                self.set_flag(Flag::Flagged, on);
            }
            "unread" => {
                let on = self.ui.get_selection_unread();
                self.set_flag(Flag::Seen, on);
            }
            "select-all" => {
                {
                    let mut st = self.st.borrow_mut();
                    st.selected = st.items.iter().map(|i| i.key.clone()).collect();
                }
                self.show_list();
                self.show_message();
            }
            "add-account" => self.edit_account(None),
            "filters" => drop(self.show_filters()),
            "filter-message" => self.filter_from_message(),
            "run-filters" => self.run_filters(false),
            "run-filters-selected" => self.run_filters(true),
            "filter-log" => self.show_log(),
            "about" => self.show_about(),
            "html" => self.toggle_html(),
            "quit" => {
                // The close handler of each composer asks about unsaved text first.
                let composers: Vec<_> = self.st.borrow().composers.values().cloned().collect();
                for c in composers {
                    c.ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested);
                }
                self.close_side_windows();
                let _ = self.ui.hide();
            }
            _ => {}
        }
    }

    /// The small windows never outlive the main one. A message being written does.
    fn close_side_windows(&self) {
        self.close_filters();
        self.close_account_window();
        if let Some(w) = self.about.borrow_mut().take() {
            let _ = w.hide();
        }
    }

    fn show_about(self: &Rc<Self>) {
        let Ok(w) = AboutWindow::new() else { return };
        w.set_version(env!("CARGO_PKG_VERSION").into());
        w.on_website(|| drop(open::that_detached(env!("CARGO_PKG_REPOSITORY"))));
        let weak = w.as_weak();
        w.on_done(move || {
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
        });
        let _ = w.show();
        *self.about.borrow_mut() = Some(w);
    }

    /// The selected messages by account and folder.
    fn groups(&self) -> Vec<(String, String, Vec<u32>)> {
        let st = self.st.borrow();
        let mut groups: Vec<(String, String, Vec<u32>)> = Vec::new();
        for k in &st.selected {
            match groups.iter_mut().find(|(a, p, _)| *a == k.account && *p == k.path) {
                Some(g) => g.2.push(k.uid),
                None => groups.push((k.account.clone(), k.path.clone(), vec![k.uid])),
            }
        }
        groups
    }

    /// Changes the lists at once. The server's answer replaces them a moment later.
    fn change(&self, keys: &HashSet<Key>, f: impl Fn(&mut Envelope)) {
        let mut st = self.st.borrow_mut();
        let mut groups: HashMap<(&str, &str), HashSet<u32>> = HashMap::new();
        for k in keys {
            groups.entry((&k.account, &k.path)).or_default().insert(k.uid);
        }
        for ((account, path), uids) in groups {
            if let Some((mails, _)) = st.boxes.get_mut(account).and_then(|b| b.lists.get_mut(path)) {
                Arc::make_mut(mails).iter_mut().filter(|m| uids.contains(&m.uid)).for_each(&f);
            }
        }
    }

    fn set_flag(self: &Rc<Self>, flag: Flag, on: bool) {
        for (account, path, uids) in self.groups() {
            if let Some(b) = self.st.borrow().boxes.get(&account) {
                b.engine.send(Cmd::SetFlag { path, uids, flag, on });
            }
        }
        let keys = self.st.borrow().selected.clone();
        self.change(&keys, |m| apply(m, flag, on));
        self.show_list();
    }

    fn star(self: &Rc<Self>, i: usize) {
        let (key, on) = {
            let st = self.st.borrow();
            let Some(x) = st.items.get(i) else { return };
            (x.key.clone(), !x.mail.flagged)
        };
        if let Some(b) = self.st.borrow().boxes.get(&key.account) {
            b.engine.send(Cmd::SetFlag { path: key.path.clone(), uids: vec![key.uid], flag: Flag::Flagged, on });
        }
        self.change(&HashSet::from([key]), |m| apply(m, Flag::Flagged, on));
        self.show_list();
    }

    /// Sends a command that removes the selected messages from this folder, then opens the next one.
    fn take_away(self: &Rc<Self>, cmd: impl Fn(String, Vec<u32>) -> Cmd) {
        let groups = self.groups();
        if groups.is_empty() {
            return;
        }
        for (account, path, uids) in groups {
            if let Some(b) = self.st.borrow().boxes.get(&account) {
                b.engine.send(cmd(path, uids));
            }
        }
        let next = {
            let mut st = self.st.borrow_mut();
            let gone = std::mem::take(&mut st.selected);
            let first = st.items.iter().position(|i| gone.contains(&i.key)).unwrap_or(0);
            let next = st.items[first..]
                .iter()
                .find(|i| !gone.contains(&i.key))
                .or(st.items[..first].last())
                .map(|i| i.key.clone());
            for (a, b) in st.boxes.iter_mut() {
                for (p, (mails, _)) in b.lists.iter_mut() {
                    if gone.iter().any(|k| k.account == *a && k.path == *p) {
                        Arc::make_mut(mails).retain(|m| {
                            !gone.contains(&Key { account: a.clone(), path: p.clone(), uid: m.uid })
                        });
                    }
                }
            }
            (st.current, st.shown) = (next.clone(), None);
            st.anchor = next.clone();
            st.selected = next.iter().cloned().collect();
            next
        };
        self.show_list();
        if next.is_none() {
            self.ui.set_message_shown(false);
        }
        self.show_message();
    }

    fn delete(self: &Rc<Self>) {
        let (count, forever) = {
            let st = self.st.borrow();
            let in_trash = |k: &Key| {
                st.boxes.get(&k.account).is_some_and(|b| b.folders.iter().any(|f| f.path == k.path && f.kind == Kind::Trash))
            };
            (st.selected.len(), st.selected.iter().any(in_trash))
        };
        if count == 0 {
            return;
        }
        if !forever {
            return self.take_away(|path, uids| Cmd::Delete { path, uids });
        }
        let title = if count == 1 { "Delete this message for good?".into() } else { format!("Delete {count} messages for good?") };
        let text = if count == 1 { "It leaves the Trash and cannot be brought back." } else { "They leave the Trash and cannot be brought back." };
        self.ask(&title, text, &["Cancel", "Delete"], |app, i| {
            if i == 1 {
                app.take_away(|path, uids| Cmd::Delete { path, uids });
            }
        });
    }

    fn move_to(self: &Rc<Self>, n: usize) {
        let (to, account) = {
            let st = self.st.borrow();
            let account = st.current.as_ref().map(|k| k.account.clone());
            (st.targets.get(n).cloned(), account)
        };
        let (Some(to), Some(account)) = (to, account) else { return };
        // Folders belong to one account, messages of the others stay where they are.
        self.st.borrow_mut().selected.retain(|k| k.account == account);
        if account != local::ID {
            return self.take_away(|path, uids| Cmd::Move { path, uids, to: to.clone() });
        }
        let mails: Vec<_> = {
            let st = self.st.borrow();
            let Some(b) = st.boxes.get(local::ID) else { return };
            let chosen = st.items.iter().filter(|i| st.selected.contains(&i.key));
            chosen.filter_map(|i| Some((i.mail.uid, i.mail.clone(), b.engine.body(local::TRASH, i.mail.uid)?))).collect()
        };
        if let Some(b) = self.st.borrow().boxes.get(&to) {
            b.engine.send(Cmd::Restore(mails));
        }
        self.status("Putting the mail back into the inbox…", false);
    }

    /// The account to answer from. Mail on this computer belongs to whom it was written.
    fn origin(st: &St, s: &Shown) -> String {
        if s.key.account != local::ID {
            return s.key.account.clone();
        }
        let to = |a: &&Account| s.mail.to.iter().chain(&s.mail.cc).any(|t| t.email.eq_ignore_ascii_case(&a.email));
        st.accounts.iter().find(to).or(st.accounts.first()).map(|a| a.id.clone()).unwrap_or_default()
    }

    // ---- the reading pane -----------------------------------------------------------------

    /// Shows the current message, or asks for it when it is not here yet.
    fn show_message(self: &Rc<Self>) {
        let (key, raw, seen, draft) = {
            let st = self.st.borrow();
            let key = st.current.clone().filter(|_| st.selected.len() == 1);
            let Some(key) = key else {
                drop(st);
                self.leave_html(None);
                self.st.borrow_mut().shown = None;
                self.ui.set_message_shown(false);
                self.show_actions();
                return;
            };
            let whole = st.bodies.iter().any(|(k, _, partial)| *k == key && !partial);
            if st.shown.as_ref().is_some_and(|s| s.key == key && !(s.partial && whole)) {
                drop(st);
                self.place_html();
                self.ui.set_message_shown(true);
                self.show_actions();
                return;
            }
            let mut raw = st.bodies.iter().find(|(k, ..)| *k == key).map(|(_, r, p)| (r.clone(), *p));
            let at = st.items.iter().position(|i| i.key == key);
            let seen = at.is_none_or(|i| st.items[i].mail.seen);
            let b = st.boxes.get(&key.account);
            let draft = b.is_some_and(|b| b.folders.iter().any(|f| f.path == key.path && f.kind == Kind::Drafts));
            if raw.is_none()
                && let Some(b) = b
            {
                raw = b.engine.body(&key.path, key.uid).map(|r| (r, false));
                if raw.is_none() {
                    let size = at.map_or(0, |i| st.items[i].mail.size);
                    b.engine.send(Cmd::Read { path: key.path.clone(), uid: key.uid, size });
                }
            }
            // The neighbours are likely next.
            if let (Some(at), Some(b)) = (at, b) {
                let near = st.items[at.saturating_sub(2)..].iter().take(8).filter(|i| i.key.account == key.account && i.key.path == key.path);
                let mails = near.map(|i| (i.mail.uid, i.mail.size)).collect();
                b.engine.send(Cmd::Ahead { path: key.path.clone(), mails });
            }
            (key, raw, seen, draft)
        };
        let Some((raw, partial)) = raw else {
            self.leave_html(None);
            self.st.borrow_mut().shown = None;
            self.ui.set_message_shown(false);
            self.show_actions();
            return;
        };
        let mail = mime::parse(&raw);
        let rich = match &mail.html {
            Some(h) => richtext::from_html(h),
            None => richtext::from_text(&mail.text),
        };
        let blocks: Vec<BlockRow> = rich
            .blocks
            .iter()
            .map(|b| BlockRow {
                kind: match b.kind {
                    BlockKind::Text => 0,
                    BlockKind::Heading => 1,
                    BlockKind::Quote => 2,
                },
                text: StyledText::from_markdown(&b.markdown).unwrap_or_else(|_| StyledText::from_plain_text(&b.plain)),
            })
            .collect();
        // Cut in the middle, an attachment cannot be saved.
        let listed = if partial { &[][..] } else { &mail.attachments[..] };
        let files: Vec<FileRow> =
            listed.iter().map(|a| FileRow { name: a.name.as_str().into(), size: size(a.size).into() }).collect();
        let from = mail.from.first().cloned().unwrap_or_default();
        let ui = &self.ui;
        ui.set_subject(if mail.subject.is_empty() { "(no subject)".into() } else { mail.subject.as_str().into() });
        ui.set_from_name(from.short().into());
        ui.set_from_email(if from.name.is_empty() { SharedString::default() } else { from.email.as_str().into() });
        ui.set_to(people(&mail.to).into());
        ui.set_cc(people(&mail.cc).into());
        ui.set_date(long_date(mail.date).into());
        ui.set_draft(draft);
        ui.set_has_html(mail.html.is_some() && !partial);
        self.close_html();
        // The rest of a large message has arrived: whoever reads it keeps their place.
        let same = self.st.borrow().shown.as_ref().is_some_and(|s| s.key == key && s.rich.plain() == rich.plain());
        if !same {
            ui.set_blocks(ModelRc::new(VecModel::from(blocks)));
            ui.invoke_reader_to_top();
        }
        ui.set_files(ModelRc::new(VecModel::from(files)));
        ui.set_loading_files(partial);
        ui.set_message_shown(true);
        self.st.borrow_mut().shown = Some(Shown { key: key.clone(), mail, rich, raw, partial });
        self.show_actions();
        if !seen {
            if let Some(b) = self.st.borrow().boxes.get(&key.account) {
                b.engine.send(Cmd::SetFlag { path: key.path.clone(), uids: vec![key.uid], flag: Flag::Seen, on: true });
            }
            self.change(&HashSet::from([key]), |m| m.seen = true);
            self.show_list();
        }
    }

    fn link(self: &Rc<Self>, url: &str) {
        if url.to_ascii_lowercase().starts_with("mailto:") {
            return self.compose(from_mailto(url), None, false);
        }
        let real = richtext::host(url).unwrap_or(url).to_string();
        let shown = self.st.borrow().shown.as_ref().and_then(|s| s.rich.misleads(url));
        let Some(shown) = shown else {
            return self.open_link(url);
        };
        let url = url.to_string();
        let text = format!("The message shows {shown}, but the link opens {real}. This is a common trick to steal passwords.");
        self.ask("This link goes somewhere else", &text, &["Cancel", &format!("Open {real}")], move |app, i| {
            if i == 1 {
                app.open_link(&url);
            }
        });
    }

    fn open_link(&self, url: &str) {
        if let Err(e) = open::that_detached(url) {
            self.status(&format!("The browser did not open: {e}"), true);
        }
    }

    fn copy_all(&self) {
        let text = self.st.borrow().shown.as_ref().map(|s| s.rich.plain().replace('\u{a0}', " "));
        if let Some(t) = text {
            self.ui.invoke_copy_text(t.into());
            self.status("Message copied", false);
        }
    }

    fn save_file(&self, i: usize) {
        let found = self.st.borrow().shown.as_ref().and_then(|s| Some((s.mail.attachments.get(i)?.clone(), s.raw.clone())));
        let Some((file, raw)) = found else { return };
        let dialog = rfd::FileDialog::new().set_title("Save attachment").set_file_name(&file.name).set_parent(&self.ui.window().window_handle());
        std::thread::spawn(move || {
            let Some(to) = dialog.save_file() else { return };
            let result = mime::attachment(&raw, file.index).map(|d| write_download(&to, &d)).unwrap_or(Ok(()));
            post(move |app| match result {
                Ok(()) => app.status(&format!("Saved {}", to.display()), false),
                Err(e) => app.status(&format!("{} was not saved: {e}", to.display()), true),
            });
        });
    }

    fn save_all(&self) {
        let found = self.st.borrow().shown.as_ref().map(|s| (s.mail.attachments.clone(), s.raw.clone()));
        let Some((files, raw)) = found else { return };
        let dialog = rfd::FileDialog::new().set_title("Save all attachments in").set_parent(&self.ui.window().window_handle());
        std::thread::spawn(move || {
            let Some(dir) = dialog.pick_folder() else { return };
            let result = save_into(&dir, &files, &raw);
            post(move |app| match result {
                Ok(n) => app.status(&format!("Saved {n} files in {}", dir.display()), false),
                Err(e) => app.status(&format!("Not everything was saved: {e}"), true),
            });
        });
    }

    // ---- writing --------------------------------------------------------------------------

    fn reply(self: &Rc<Self>, all: bool) {
        let (mail, origin) = {
            let st = self.st.borrow();
            let Some(s) = &st.shown else { return };
            // Only the account that holds the message: people also write between their own accounts.
            let mine: Vec<String> =
                st.accounts.iter().filter(|a| a.id == Self::origin(&st, s)).map(|a| a.email.to_lowercase()).collect();
            let mut m = reply_to(&s.mail, &body_text(&s.mail, &s.rich), &mine, all);
            m.answers = (s.key.account != local::ID).then(|| (s.key.path.clone(), s.key.uid));
            (m, Self::origin(&st, s))
        };
        self.compose(mail, Some(origin), true);
    }

    /// Half a message must not be sent on.
    fn still_loading(&self) -> bool {
        let partial = self.st.borrow().shown.as_ref().is_some_and(|s| s.partial);
        if partial {
            self.status("The attachments are still loading, try again in a moment", false);
        }
        partial
    }

    fn forward(self: &Rc<Self>) {
        if self.still_loading() {
            return;
        }
        let (mail, origin) = {
            let st = self.st.borrow();
            let Some(s) = &st.shown else { return };
            let out = forwarded(&s.mail, &s.raw);
            (out, Self::origin(&st, s))
        };
        self.compose(mail, Some(origin), false);
    }

    fn edit_draft(self: &Rc<Self>) {
        if self.still_loading() {
            return;
        }
        let (mail, origin) = {
            let st = self.st.borrow();
            let Some(s) = &st.shown else { return };
            let m = &s.mail;
            let out = Outgoing {
                to: people_full(&m.to),
                cc: people_full(&m.cc),
                bcc: people_full(&m.bcc),
                subject: m.subject.clone(),
                body: body_text(m, &s.rich),
                files: all_files(m, &s.raw),
                in_reply_to: m.in_reply_to.clone(),
                references: m.references.clone(),
                answers: None,
                draft: Some((s.key.path.clone(), s.key.uid)),
            };
            (out, s.key.account.clone())
        };
        self.compose(mail, Some(origin), true);
    }

    pub fn compose(self: &Rc<Self>, mail: Outgoing, origin: Option<String>, in_body: bool) {
        let Some(preferred) = origin.clone().or(self.current_account().map(|a| a.id)) else { return };
        let Ok(ui) = ComposeWindow::new() else { return };
        let (ticket, accounts) = {
            let mut st = self.st.borrow_mut();
            st.counter += 1;
            (st.counter, st.accounts.clone())
        };
        ui.set_senders(strings(accounts.iter().map(|a| Address { name: a.name.clone(), email: a.email.clone() }.full())));
        ui.set_sender(accounts.iter().position(|a| a.id == preferred).unwrap_or(0) as i32);
        ui.set_to(mail.to.as_str().into());
        ui.set_cc(mail.cc.as_str().into());
        ui.set_bcc(mail.bcc.as_str().into());
        ui.set_subject(mail.subject.as_str().into());
        ui.set_body(mail.body.as_str().into());
        let c = Rc::new(Composer {
            ui,
            accounts: accounts.into_iter().map(|a| a.id).collect(),
            files: RefCell::new(mail.files.clone()),
            before: RefCell::new(mail.clone()),
            base: mail,
            origin,
        });
        c.show_files();
        self.st.borrow_mut().composers.insert(ticket, c.clone());

        let on = |f: fn(&Rc<App>, u32)| {
            let app = Rc::downgrade(self);
            move || {
                if let Some(a) = app.upgrade() {
                    f(&a, ticket);
                }
            }
        };
        c.ui.on_send(on(|a, t| a.submit(t, true)));
        c.ui.on_save(on(|a, t| a.submit(t, false)));
        c.ui.on_attach(on(|a, t| a.attach(t)));
        let app = Rc::downgrade(self);
        c.ui.on_remove_file(move |i| {
            if let Some(c) = app.upgrade().and_then(|a| a.composer(ticket)) {
                c.files.borrow_mut().remove(i as usize);
                c.show_files();
            }
        });
        let app = Rc::downgrade(self);
        c.ui.on_answer(move |i| {
            let Some(a) = app.upgrade() else { return };
            let Some(c) = a.composer(ticket) else { return };
            c.ui.set_ask_buttons(ModelRc::default());
            match i {
                1 => {
                    a.st.borrow_mut().composers.remove(&ticket);
                    let _ = c.ui.hide();
                }
                2 => a.submit(ticket, false),
                _ => {}
            }
        });
        let app = Rc::downgrade(self);
        c.ui.window().on_close_requested(move || {
            let Some(a) = app.upgrade() else { return CloseRequestResponse::HideWindow };
            let Some(c) = a.composer(ticket) else { return CloseRequestResponse::HideWindow };
            if c.ui.get_busy() {
                return CloseRequestResponse::KeepWindowShown;
            }
            if c.unchanged() {
                a.st.borrow_mut().composers.remove(&ticket);
                return CloseRequestResponse::HideWindow;
            }
            c.ui.set_ask_title("Save this message as a draft?".into());
            c.ui.set_ask_text("Otherwise what you wrote is lost.".into());
            c.ui.set_ask_buttons(strings(["Keep writing", "Discard", "Save as draft"].iter()));
            CloseRequestResponse::KeepWindowShown
        });
        let _ = c.ui.show();
        if in_body {
            c.ui.invoke_focus_body();
        } else {
            c.ui.invoke_focus_to();
        }
    }

    fn composer(&self, ticket: u32) -> Option<Rc<Composer>> {
        self.st.borrow().composers.get(&ticket).cloned()
    }

    fn submit(&self, ticket: u32, send: bool) {
        let Some(c) = self.composer(ticket) else { return };
        if c.ui.get_busy() {
            return;
        }
        let account = c.accounts.get(c.ui.get_sender().max(0) as usize).cloned().unwrap_or_default();
        let mut mail = c.outgoing();
        // The original message and the draft are in the account they came from.
        if c.origin.as_ref() != Some(&account) {
            mail.answers = None;
            mail.draft = None;
        }
        let st = self.st.borrow();
        let Some(b) = st.boxes.get(&account) else { return c.ui.set_error("This account was removed".into()) };
        c.ui.set_error("".into());
        c.ui.set_busy(true);
        c.ui.set_busy_text(if send { "Sending…" } else { "Saving…" }.into());
        let mail = Box::new(mail);
        b.engine.send(if send { Cmd::Send { ticket, mail } } else { Cmd::SaveDraft { ticket, mail } });
    }

    fn attach(&self, ticket: u32) {
        let Some(c) = self.composer(ticket) else { return };
        let dialog = rfd::FileDialog::new().set_title("Attach files").set_parent(&c.ui.window().window_handle());
        std::thread::spawn(move || {
            let Some(paths) = dialog.pick_files() else { return };
            let read: Vec<_> = paths.into_iter().map(|p| (std::fs::read(&p), p)).collect();
            post(move |app| {
                let Some(c) = app.composer(ticket) else { return };
                for (data, path) in read {
                    match data {
                        Ok(d) => {
                            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                            c.files.borrow_mut().push((name, Arc::new(d)));
                        }
                        Err(e) => c.ui.set_error(format!("{} cannot be read: {e}", path.display()).into()),
                    }
                }
                c.show_files();
            });
        });
    }
}

impl Composer {
    fn outgoing(&self) -> Outgoing {
        Outgoing {
            to: self.ui.get_to().into(),
            cc: self.ui.get_cc().into(),
            bcc: self.ui.get_bcc().into(),
            subject: self.ui.get_subject().into(),
            body: self.ui.get_body().into(),
            files: self.files.borrow().clone(),
            ..self.base.clone()
        }
    }

    fn unchanged(&self) -> bool {
        self.outgoing() == *self.before.borrow()
    }

    fn show_files(&self) {
        let rows: Vec<_> =
            self.files.borrow().iter().map(|(n, d)| FileRow { name: n.as_str().into(), size: size(d.len()).into() }).collect();
        self.ui.set_files(ModelRc::new(VecModel::from(rows)));
    }
}

fn apply(m: &mut Envelope, flag: Flag, on: bool) {
    match flag {
        Flag::Seen => m.seen = on,
        Flag::Flagged => m.flagged = on,
        Flag::Answered => m.answered = on,
    }
}

fn strings<S: AsRef<str>>(items: impl Iterator<Item = S>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.map(|s| s.as_ref().into()).collect::<Vec<SharedString>>()))
}

fn fill_servers(w: &AccountWindow, user: &str, imap: &Server, smtp: &Server) {
    w.set_user(user.into());
    w.set_imap_host(imap.host.as_str().into());
    w.set_imap_port(imap.port.to_string().into());
    w.set_imap_security(imap.security as i32);
    w.set_smtp_host(smtp.host.as_str().into());
    w.set_smtp_port(smtp.port.to_string().into());
    w.set_smtp_security(smtp.security as i32);
}

/// Opens in the middle of the screen, smaller than usual when the screen is small.
pub fn place(window: &slint::Window, width: f32, height: f32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::{HiDpi::GetDpiForSystem, WindowsAndMessaging::*};
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // Safety: SPI_GETWORKAREA fills one RECT, which lives here.
    let (known, dpi) = unsafe { (SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut r).cast(), 0), GetDpiForSystem()) };
    if known == 0 {
        return;
    }
    let scale = dpi as f32 / 96.0;
    // The title bar and the menu come on top of the size.
    let (room_w, room_h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32 - 60.0 * scale);
    let (w, h) = ((width * scale).min(room_w * 0.96), (height * scale).min(room_h * 0.96));
    window.set_size(slint::PhysicalSize::new(w as u32, h as u32));
    window.set_position(slint::PhysicalPosition::new(r.left + ((room_w - w) / 2.0) as i32, r.top + ((room_h - h) / 2.0) as i32));
}

fn handle(window: &slint::Window) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = window.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get() as _),
        _ => None,
    }
}

/// Brings the window in front of the others.
fn raise(window: &slint::Window) {
    if let Some(h) = handle(window) {
        // Safety: the handle belongs to a window that lives as long as this call.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h) };
    }
}

/// Flashes the button in the taskbar until the window comes to the front. This also works for
/// people who turned off notifications in Windows.
fn flash(window: &slint::Window) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
    if let Some(hwnd) = handle(window) {
        let info = FLASHWINFO {
            cbSize: size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 0,
            dwTimeout: 0,
        };
        // Safety: the structure is complete, and the window lives as long as this call.
        unsafe { FlashWindowEx(&info) };
    }
}

fn people(list: &[Address]) -> String {
    list.iter().map(|a| a.short()).collect::<Vec<_>>().join(", ")
}

fn people_full(list: &[Address]) -> String {
    list.iter().map(Address::full).collect::<Vec<_>>().join(", ")
}

fn short_date(t: i64, now: chrono::DateTime<Local>) -> String {
    let Some(d) = Local.timestamp_opt(t, 0).single().filter(|_| t > 0) else { return String::new() };
    if d.date_naive() == now.date_naive() {
        d.format("%H:%M").to_string()
    } else if d.year() == now.year() {
        d.format("%-d %b").to_string()
    } else {
        d.format("%d/%m/%Y").to_string()
    }
}

fn long_date(t: i64) -> String {
    let d = Local.timestamp_opt(t, 0).single().filter(|_| t > 0);
    d.map(|d| d.format("%a %-d %B %Y, %H:%M").to_string()).unwrap_or_default()
}

fn size(bytes: usize) -> String {
    match bytes {
        0..1000 => format!("{bytes} bytes"),
        1000..1_000_000 => format!("{} KB", (bytes + 500) / 1000),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// The text to quote or edit.
fn body_text(mail: &Mail, rich: &Rich) -> String {
    if !mail.text.trim().is_empty() {
        return mail.text.replace("\r\n", "\n").trim_end().to_string();
    }
    let mut out = Vec::new();
    for b in &rich.blocks {
        for l in b.plain.lines() {
            out.push(if b.kind == BlockKind::Quote { format!("> {l}") } else { l.to_string() });
        }
        out.push(String::new());
    }
    out.join("\n").replace('\u{a0}', " ").trim_end().to_string()
}

/// A message as it is passed on to someone else.
pub fn forwarded(m: &Mail, raw: &[u8]) -> Outgoing {
    let rich = m.html.as_deref().map_or_else(|| richtext::from_text(&m.text), richtext::from_html);
    let mut body = format!("\n\n-------- Forwarded message --------\nSubject: {}\nDate: {}\nFrom: {}\nTo: {}\n", m.subject, long_date(m.date), people_full(&m.from), people_full(&m.to));
    if !m.cc.is_empty() {
        body += &format!("Cc: {}\n", people_full(&m.cc));
    }
    body += "\n";
    body += &body_text(m, &rich);
    Outgoing { subject: prefixed("Fwd:", &m.subject), body, files: all_files(m, raw), ..Default::default() }
}

fn prefixed(prefix: &str, subject: &str) -> String {
    let same = subject.get(..prefix.len()).is_some_and(|s| s.eq_ignore_ascii_case(prefix));
    if same { subject.into() } else { format!("{prefix} {subject}") }
}

fn reply_to(m: &Mail, text: &str, mine: &[String], all: bool) -> Outgoing {
    let is_mine = |a: &Address| mine.contains(&a.email.to_lowercase());
    let sender = if m.reply_to.is_empty() { &m.from } else { &m.reply_to };
    // Answering one's own message continues it, towards the same people.
    let own = sender.iter().all(is_mine);
    let mut to: Vec<Address> = if own { m.to.clone() } else { sender.clone() };
    let mut cc = Vec::new();
    if all {
        if !own {
            to.extend(m.to.iter().filter(|a| !is_mine(a)).cloned());
        }
        cc.extend(m.cc.iter().filter(|a| !is_mine(a)).cloned());
    }
    let mut known = HashSet::new();
    to.retain(|a| known.insert(a.email.to_lowercase()));
    cc.retain(|a| known.insert(a.email.to_lowercase()));
    let who = m.from.first().map(|a| a.short().to_string()).unwrap_or_default();
    let quoted: Vec<String> =
        text.lines().map(|l| if l.starts_with('>') { format!(">{l}") } else { format!("> {l}") }).collect();
    let mut references = m.references.clone();
    if references.is_empty() {
        references.extend(m.in_reply_to.clone());
    }
    references.extend(m.message_id.clone());
    Outgoing {
        to: people_full(&to),
        cc: people_full(&cc),
        subject: prefixed("Re:", &m.subject),
        body: format!("\n\nOn {}, {who} wrote:\n{}\n", long_date(m.date), quoted.join("\n")),
        in_reply_to: m.message_id.clone(),
        references,
        ..Default::default()
    }
}

fn all_files(m: &Mail, raw: &[u8]) -> Vec<(String, Arc<Vec<u8>>)> {
    m.attachments.iter().filter_map(|a| Some((a.name.clone(), Arc::new(mime::attachment(raw, a.index)?)))).collect()
}

fn from_mailto(url: &str) -> Outgoing {
    let decode = |s: &str| {
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let hex = b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
            match (b[i], hex) {
                (b'%', Some(v)) => {
                    out.push(v);
                    i += 3;
                }
                (c, _) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).replace('\r', "")
    };
    let rest = &url["mailto:".len()..];
    let (to, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut mail = Outgoing { to: decode(to), ..Default::default() };
    // Only the harmless fields: a page must not add hidden recipients or files.
    for (k, v) in query.split('&').filter_map(|p| p.split_once('=')) {
        match k.to_ascii_lowercase().as_str() {
            "subject" => mail.subject = mime::clean(&decode(v)),
            "body" => mail.body = decode(v),
            "cc" => mail.cc = decode(v),
            _ => {}
        }
    }
    mail
}

/// Writes an attachment and marks it as coming from the internet, so Windows warns before
/// running it, as it does for files saved by a browser.
fn write_download(path: &Path, data: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, data)?;
    let mut mark = path.as_os_str().to_owned();
    mark.push(":Zone.Identifier");
    let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    Ok(())
}

fn save_into(dir: &Path, files: &[mime::Attachment], raw: &[u8]) -> std::io::Result<usize> {
    for f in files {
        let (stem, ext) = match f.name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
            _ => (f.name.clone(), String::new()),
        };
        // An existing file is never replaced.
        let mut path = dir.join(&f.name);
        let mut n = 2;
        while path.exists() {
            path = dir.join(format!("{stem} ({n}){ext}"));
            n += 1;
        }
        write_download(&path, &mime::attachment(raw, f.index).unwrap_or_default())?;
    }
    Ok(files.len())
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
