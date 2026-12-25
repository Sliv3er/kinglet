//! The filters window, and what the engines report about filtered mail.

use super::*;
use crate::filters::{self, Filter, To};

/// What the open window works on.
#[derive(Default)]
pub struct Editor {
    ui: Option<Rc<FiltersWindow>>,
    /// The filter in the form, None for a new one.
    index: Option<usize>,
    /// The folders in the order of the Then list.
    places: Vec<To>,
    /// What "Run on the inbox now" did so far, over all accounts.
    ran: Vec<(String, usize)>,
}

impl App {
    pub fn filter_list(&self) -> Vec<Filter> {
        self.filters.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn load_filters(&self) -> anyhow::Result<()> {
        let list = config::load_filters()?;
        *self.filters.lock().unwrap_or_else(|e| e.into_inner()) = list;
        Ok(())
    }

    fn keep_filters(&self, list: Vec<Filter>) -> bool {
        if let Err(e) = config::save_filters(&list) {
            self.status(&format!("{e:#}"), true);
            return false;
        }
        *self.filters.lock().unwrap_or_else(|e| e.into_inner()) = list;
        true
    }

    /// Filters of an account that is removed go with it.
    pub fn drop_filters_of(&self, account: &str) {
        let mut list = self.filter_list();
        let before = list.len();
        list.retain(|f| f.account.as_deref() != Some(account));
        if list.len() != before {
            self.keep_filters(list);
        }
    }

    pub fn filters_window(&self) -> Option<Rc<FiltersWindow>> {
        self.editor.borrow().ui.clone()
    }

    pub fn show_filters(self: &Rc<Self>) -> Option<Rc<FiltersWindow>> {
        if let Some(w) = self.filters_window() {
            raise(w.window());
            return Some(w);
        }
        let w = Rc::new(FiltersWindow::new().ok()?);
        macro_rules! on {
            ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                w.$set(move |$($arg),*| {
                    if let Some($app) = weak.upgrade() { $body }
                });
            }};
        }
        on!(on_add, |app| app.filter_form(None, Filter { on: true, ..Default::default() }));
        on!(on_edit, |app, i| {
            let f = app.filter_list().get(i as usize).cloned();
            if let Some(f) = f {
                app.filter_form(Some(i as usize), f);
            }
        });
        on!(on_remove, |app, i| app.alter_filters(i, |l, i| drop(l.remove(i))));
        on!(on_toggle, |app, i| app.alter_filters(i, |l, i| l[i].on = !l[i].on));
        on!(on_up, |app, i| {
            app.alter_filters(i, |l, i| l.swap(i, i - 1));
            if let Some(w) = app.filters_window() {
                w.set_current(i - 1);
            }
        });
        on!(on_run, |app| app.run_filters());
        on!(on_save, |app| app.filter_save());
        on!(on_back, |app| if let Some(w) = app.filters_window() {
            w.set_editing(false);
        });
        on!(on_account_chosen, |app| app.fill_places(&To::Trash));
        on!(on_done, |app| app.close_filters());
        let weak = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                a.close_filters();
            }
            CloseRequestResponse::HideWindow
        });
        self.editor.borrow_mut().ui = Some(w.clone());
        self.show_filter_rows();
        let _ = w.show();
        Some(w)
    }

    pub fn close_filters(&self) {
        let w = std::mem::take(&mut *self.editor.borrow_mut()).ui;
        if let Some(w) = w {
            let _ = w.hide();
        }
    }

    /// Opens the form with the sender of the current message.
    pub fn filter_from_message(self: &Rc<Self>) {
        let (account, from) = {
            let st = self.st.borrow();
            let Some(key) = &st.current else { return };
            let Some(item) = st.items.iter().find(|i| i.key == *key) else { return };
            (key.account.clone(), item.mail.from.email.clone())
        };
        if self.show_filters().is_some() {
            self.filter_form(None, Filter { on: true, account: Some(account), from, ..Default::default() });
        }
    }

    pub fn run_filters(&self) {
        self.editor.borrow_mut().ran.clear();
        self.status("Sorting the inbox…", false);
        for b in self.st.borrow().boxes.values() {
            b.engine.send(Cmd::RunFilters);
        }
    }

    /// Every account answers on its own, the status line shows them together.
    pub fn sorted(&self, to: Vec<(String, usize)>, asked: bool) {
        if !asked {
            return self.status(&filters::report(&to), false);
        }
        let text = {
            let ran = &mut self.editor.borrow_mut().ran;
            for (label, n) in to {
                match ran.iter_mut().find(|(l, _)| *l == label) {
                    Some((_, count)) => *count += n,
                    None => ran.push((label, n)),
                }
            }
            filters::report(ran)
        };
        self.status(&text, false);
    }

    fn alter_filters(&self, i: i32, f: impl Fn(&mut Vec<Filter>, usize)) {
        let mut list = self.filter_list();
        if (0..list.len() as i32).contains(&i) {
            f(&mut list, i as usize);
            self.keep_filters(list);
        }
        self.show_filter_rows();
    }

    fn show_filter_rows(&self) {
        let Some(w) = self.filters_window() else { return };
        let list = self.filter_list();
        let st = self.st.borrow();
        let rows: Vec<_> = list
            .iter()
            .map(|f| {
                let account = match &f.account {
                    None => "All accounts",
                    Some(id) => st.accounts.iter().find(|a| a.id == *id).map_or("", |a| a.email.as_str()),
                };
                let action = f.action();
                let mut c = action.chars();
                let action: String = c.next().into_iter().flat_map(char::to_uppercase).chain(c).collect();
                FilterRow { on: f.on, condition: f.condition().into(), action: action.into(), account: account.into() }
            })
            .collect();
        w.set_current(w.get_current().min(rows.len() as i32 - 1));
        w.set_filters(ModelRc::new(VecModel::from(rows)));
    }

    pub fn filter_form(&self, index: Option<usize>, f: Filter) {
        let Some(w) = self.filters_window() else { return };
        {
            let st = self.st.borrow();
            let names = std::iter::once("All accounts").chain(st.accounts.iter().map(|a| a.email.as_str()));
            w.set_accounts(strings(names));
            let place = f.account.as_ref().and_then(|id| st.accounts.iter().position(|a| a.id == *id));
            // One account needs no choice between "all" and itself, but offers its own folders.
            let only = st.accounts.len() == 1 && index.is_none();
            w.set_account(place.map_or(only as i32, |p| p as i32 + 1));
        }
        self.editor.borrow_mut().index = index;
        self.fill_places(&f.to);
        w.set_from(f.from.as_str().into());
        w.set_recipient(f.recipient.as_str().into());
        w.set_subject(f.subject.as_str().into());
        w.set_mark_read(f.read);
        w.set_star(f.star);
        w.set_run_too(index.is_none());
        w.set_error("".into());
        w.set_existing(index.is_some());
        w.set_editing(true);
    }

    /// The folders a filter can move to. Those every account has come first, the others depend
    /// on the account.
    fn fill_places(&self, chosen: &To) {
        let Some(w) = self.filters_window() else { return };
        let mut places = vec![To::Trash, To::Junk, To::Archive];
        let mut names: Vec<String> = ["Move to Trash", "Move to Spam", "Archive"].map(Into::into).into();
        {
            let st = self.st.borrow();
            let account = (w.get_account() as usize).checked_sub(1).and_then(|i| st.accounts.get(i));
            if let Some(b) = account.and_then(|a| st.boxes.get(&a.id)) {
                for f in b.folders.iter().filter(|f| f.selectable && f.kind == Kind::Plain) {
                    places.push(To::Folder(f.path.clone()));
                    names.push(format!("Move to {}", crate::utf7::decode(&f.path)));
                }
            }
        }
        // A folder that is not there now, offline for example, must survive an edit.
        if let To::Folder(p) = chosen
            && !places.contains(chosen)
        {
            places.push(chosen.clone());
            names.push(format!("Move to {}", crate::utf7::decode(p)));
        }
        places.push(To::Inbox);
        names.push("Keep in the inbox".into());
        w.set_places(strings(names.iter()));
        w.set_place(places.iter().position(|p| p == chosen).unwrap_or(0) as i32);
        self.editor.borrow_mut().places = places;
    }

    fn filter_save(&self) {
        let Some(w) = self.filters_window() else { return };
        let (index, to) = {
            let e = self.editor.borrow();
            (e.index, e.places.get(w.get_place() as usize).cloned().unwrap_or_default())
        };
        let account = (w.get_account() as usize).checked_sub(1);
        let account = account.and_then(|i| self.st.borrow().accounts.get(i).map(|a| a.id.clone()));
        let mut list = self.filter_list();
        let f = Filter {
            on: index.and_then(|i| list.get(i)).is_none_or(|f| f.on),
            account,
            from: w.get_from().trim().into(),
            recipient: w.get_recipient().trim().into(),
            subject: w.get_subject().trim().into(),
            to,
            read: w.get_mark_read(),
            star: w.get_star(),
        };
        if f.is_empty() {
            return w.set_error("Fill From, To or Subject, so the filter does not take every message".into());
        }
        if f.to == To::Inbox && !f.read && !f.star {
            return w.set_error("This filter does nothing. Choose a folder, or mark the mail".into());
        }
        let at = match index.filter(|i| *i < list.len()) {
            Some(i) => {
                list[i] = f;
                i
            }
            None => {
                list.push(f);
                list.len() - 1
            }
        };
        if !self.keep_filters(list) {
            return w.set_error("The filter could not be saved".into());
        }
        w.set_current(at as i32);
        w.set_editing(false);
        self.show_filter_rows();
        if w.get_run_too() {
            self.run_filters();
        }
    }
}
