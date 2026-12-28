//! The Message Filters, Filter Rules and Filter Log windows, and what the engines report about
//! filtered mail.

use super::*;
use crate::filters::{self, ACTIONS, Action, FIELDS, Field, Filter, Lists, Matching, Op, Term, When};
use std::collections::BTreeSet;

/// Lines of the filter log that are kept.
const LOG: usize = 1000;
const MATCHING: [(Matching, &str); 3] = [
    (Matching::All, "Match all of the following"),
    (Matching::Any, "Match any of the following"),
    (Matching::Every, "Match all messages"),
];

/// What the open windows work on.
#[derive(Default)]
pub struct Editor {
    list: Option<Rc<FiltersWindow>>,
    log_window: Option<Rc<LogWindow>>,
    log: VecDeque<String>,
    /// The accounts in the order of "Filters for".
    accounts: Vec<String>,
    /// Which filters the search left in the list.
    visible: Vec<usize>,
    chosen: BTreeSet<usize>,
    anchor: usize,
    /// The folders of the account, for "Run on".
    folders: Vec<String>,
    /// What "Run Now" did so far, over all accounts.
    ran: (Vec<(String, usize)>, usize),
    form: Option<Form>,
}

/// The Filter Rules window.
#[derive(Clone)]
struct Form {
    ui: Rc<RulesWindow>,
    account: String,
    /// The filter as it was, to find it again and to know a changed name. None for a new one.
    before: Option<Filter>,
    /// Whether the filter is on, which only the list can change.
    on: bool,
    fields: Rc<RefCell<Vec<Field>>>,
    /// The folders a message can go to. The first is "Choose Folder…".
    places: Vec<String>,
    matching: Rc<VecModel<Choice>>,
    rules: Rc<VecModel<RuleRow>>,
    actions: Rc<VecModel<ActionRow>>,
    /// The rule that waits for the name of a header line.
    waiting: Rc<Cell<usize>>,
}


impl App {
    pub fn filter_lists(&self) -> Lists {
        self.filters.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn load_filters(&self, accounts: &[String]) -> anyhow::Result<()> {
        let lists = config::load_filters(accounts)?;
        *self.filters.lock().unwrap_or_else(|e| e.into_inner()) = lists;
        Ok(())
    }

    fn keep_filters(&self, lists: Lists) -> bool {
        if let Err(e) = config::save_filters(&lists) {
            self.filter_status(&format!("{e:#}"), true);
            return false;
        }
        *self.filters.lock().unwrap_or_else(|e| e.into_inner()) = lists;
        true
    }

    /// Filters of an account that is removed go with it.
    pub fn drop_filters_of(&self, account: &str) {
        let mut lists = self.filter_lists();
        if lists.remove(account).is_some() {
            self.keep_filters(lists);
        }
        self.close_filters();
    }

    /// In the status line of the main window, and of the filters window when it is open.
    fn filter_status(&self, text: &str, error: bool) {
        self.status(text, error);
        if let Some(w) = self.filters_window() {
            w.set_status(text.into());
            w.set_status_error(error);
        }
    }

    pub fn filters_window(&self) -> Option<Rc<FiltersWindow>> {
        self.editor.borrow().list.clone()
    }

    #[cfg(test)]
    pub fn rules_window(&self) -> Option<Rc<RulesWindow>> {
        self.editor.borrow().form.as_ref().map(|f| f.ui.clone())
    }

    pub fn show_filters(self: &Rc<Self>) -> Option<Rc<FiltersWindow>> {
        if let Some(w) = self.filters_window() {
            raise(w.window());
            return Some(w);
        }
        let current = self.current_account()?;
        let w = Rc::new(FiltersWindow::new().ok()?);
        macro_rules! on {
            ($set:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                w.$set(move |$($arg),*| {
                    if let Some($app) = weak.upgrade() { $body }
                });
            }};
        }
        on!(on_account_chosen, |app| app.filters_of_account());
        on!(on_searched, |app| {
            app.editor.borrow_mut().chosen.clear();
            app.show_filter_rows();
        });
        on!(on_pick, |app, i, ctrl, shift| app.filter_pick(i as usize, ctrl, shift));
        on!(on_step, |app, by, extend| app.filter_step(by, extend));
        on!(on_toggle, |app, i| app.filter_toggle(i));
        on!(on_add, |app| {
            if let Some(a) = app.filters_account() {
                app.filter_form(&a, None, Filter { on: true, ..blank() });
            }
        });
        on!(on_copy, |app| if let Some((a, _, mut f)) = app.chosen_filter() {
            f.name = filters::free_name(&app.filters_of(&a), &format!("{} copy", f.name));
            app.filter_form(&a, None, f);
        });
        on!(on_edit, |app| if let Some((a, _, f)) = app.chosen_filter() {
            app.filter_form(&a, Some(f.clone()), f);
        });
        on!(on_remove, |app| if let Some(w) = app.filters_window() {
            w.set_ask_buttons(strings(["Cancel", "Delete"].iter()));
        });
        on!(on_answer, |app, i| app.filter_delete(i == 1));
        on!(on_order, |app, how| app.filter_order(&how));
        on!(on_log, |app| app.show_log());
        on!(on_run, |app| app.run_chosen());
        on!(on_done, |app| app.close_filters());
        let weak = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                a.close_filters();
            }
            CloseRequestResponse::HideWindow
        });
        let (ids, names): (Vec<_>, Vec<_>) =
            self.st.borrow().accounts.iter().map(|a| (a.id.clone(), a.email.clone())).unzip();
        let at = ids.iter().position(|i| *i == current.id).unwrap_or(0);
        w.set_accounts(strings(names.iter()));
        w.set_account(at as i32);
        {
            let mut e = self.editor.borrow_mut();
            e.accounts = ids;
            e.list = Some(w.clone());
        }
        self.filters_of_account();
        let _ = w.show();
        Some(w)
    }

    /// Closes the three windows. The log stays.
    pub fn close_filters(&self) {
        self.close_form();
        let (list, log) = {
            let mut e = self.editor.borrow_mut();
            (e.list.take(), e.log_window.take())
        };
        list.map(|w| w.hide());
        log.map(|w| w.hide());
    }

    fn close_form(&self) {
        let form = self.editor.borrow_mut().form.take();
        form.map(|f| f.ui.hide());
    }

    // ---- the list ---------------------------------------------------------------------------

    fn filters_account(&self) -> Option<String> {
        let e = self.editor.borrow();
        e.accounts.get(e.list.as_ref()?.get_account() as usize).cloned()
    }

    pub fn filters_of(&self, account: &str) -> Vec<Filter> {
        self.filter_lists().remove(account).unwrap_or_default()
    }

    /// Labels and names on the server of the folders that can hold mail.
    fn folders_of(&self, account: &str) -> (Vec<String>, Vec<String>) {
        let st = self.st.borrow();
        let folders = st.boxes.get(account).map(|b| b.folders.as_slice()).unwrap_or_default();
        let name = |f: &Folder| if f.kind == Kind::Plain { crate::utf7::decode(&f.path) } else { f.label.clone() };
        folders.iter().filter(|f| f.selectable).map(|f| (name(f), f.path.clone())).unzip()
    }

    /// Another account was chosen in "Filters for".
    fn filters_of_account(&self) {
        let (Some(w), Some(account)) = (self.filters_window(), self.filters_account()) else { return };
        let (names, paths) = self.folders_of(&account);
        w.set_folder(paths.iter().position(|p| p == "INBOX").unwrap_or(0) as i32);
        w.set_folders(strings(names.iter()));
        w.set_status("".into());
        {
            let mut e = self.editor.borrow_mut();
            e.folders = paths;
            e.chosen.clear();
        }
        self.show_filter_rows();
    }

    fn show_filter_rows(&self) {
        let (Some(w), Some(account)) = (self.filters_window(), self.filters_account()) else { return };
        let list = self.filters_of(&account);
        let search = w.get_search().trim().to_lowercase();
        let rows: Vec<_> = {
            let mut e = self.editor.borrow_mut();
            e.visible = (0..list.len()).filter(|i| list[*i].name.to_lowercase().contains(&search)).collect();
            let row = |i: &usize| FilterRow { name: list[*i].name.as_str().into(), on: list[*i].on, selected: e.chosen.contains(i) };
            e.visible.iter().map(row).collect()
        };
        let count = match (rows.len(), list.len()) {
            (1, 1) => "1 item".into(),
            (n, all) if n == all => format!("{n} items"),
            (n, all) => format!("{n} of {all}"),
        };
        w.set_count(count.into());
        w.set_selected(rows.iter().filter(|r| r.selected).count() as i32);
        w.set_can_order(search.is_empty());
        w.set_filters(ModelRc::new(VecModel::from(rows)));
    }

    fn filter_pick(&self, row: usize, ctrl: bool, shift: bool) {
        {
            let e = &mut *self.editor.borrow_mut();
            let Some(&i) = e.visible.get(row) else { return };
            if shift {
                let (a, b) = (e.anchor.min(i), e.anchor.max(i));
                e.chosen = e.visible.iter().copied().filter(|v| (a..=b).contains(v)).collect();
            } else {
                if !ctrl {
                    e.chosen.clear();
                }
                if !e.chosen.insert(i) {
                    e.chosen.remove(&i);
                }
                e.anchor = i;
            }
        }
        self.show_filter_rows();
    }

    fn filter_step(&self, by: i32, extend: bool) {
        let row = {
            let e = self.editor.borrow();
            let edge = if by > 0 { e.chosen.last() } else { e.chosen.first() };
            let at = edge.and_then(|c| e.visible.iter().position(|v| v == c));
            let last = e.visible.len() as i32 - 1;
            if last < 0 {
                return;
            }
            at.map_or(0, |a| (a as i32 + by).clamp(0, last)) as usize
        };
        self.filter_pick(row, false, extend);
    }

    /// The one selected filter with its account and place.
    fn chosen_filter(&self) -> Option<(String, usize, Filter)> {
        let account = self.filters_account()?;
        let i = {
            let e = self.editor.borrow();
            if e.chosen.len() != 1 {
                return None;
            }
            *e.chosen.first()?
        };
        let f = self.filters_of(&account).get(i)?.clone();
        Some((account, i, f))
    }

    /// Changes the list of the account, then shows it again.
    fn alter_filters(&self, change: impl FnOnce(&mut Vec<Filter>, &mut BTreeSet<usize>)) {
        let Some(account) = self.filters_account() else { return };
        let mut lists = self.filter_lists();
        let mut chosen = self.editor.borrow().chosen.clone();
        change(lists.entry(account).or_default(), &mut chosen);
        if self.keep_filters(lists) {
            self.editor.borrow_mut().chosen = chosen;
        }
        self.show_filter_rows();
    }

    /// The check box of a row, or the space bar for all selected ones.
    fn filter_toggle(&self, row: i32) {
        let which: Vec<usize> = {
            let e = self.editor.borrow();
            match usize::try_from(row) {
                Ok(r) => e.visible.get(r).copied().into_iter().collect(),
                Err(_) => e.chosen.iter().copied().collect(),
            }
        };
        let mut problem = None;
        self.alter_filters(|list, _| {
            for i in which {
                let Some(f) = list.get_mut(i) else { continue };
                // A filter of the first version can miss its folder.
                match f.problem().filter(|_| !f.on) {
                    Some(p) => problem = Some(format!("“{}” cannot be enabled: {p}", f.name)),
                    None => f.on = !f.on,
                }
            }
        });
        if let Some(p) = problem {
            self.filter_status(&p, true);
        }
    }

    fn filter_delete(&self, sure: bool) {
        if let Some(w) = self.filters_window() {
            w.set_ask_buttons(ModelRc::default());
        }
        if !sure {
            return;
        }
        self.alter_filters(|list, chosen| {
            let mut i = 0;
            list.retain(|_| (!chosen.contains(&i), i += 1).0);
            chosen.clear();
        });
    }

    fn filter_order(&self, how: &str) {
        self.alter_filters(|list, chosen| {
            let picked = |i: usize| chosen.contains(&i);
            let mut order: Vec<usize> = (0..list.len()).collect();
            match how {
                "top" => order.sort_by_key(|i| !picked(*i)),
                "bottom" => order.sort_by_key(|i| picked(*i)),
                // A selected filter passes the one before it, unless that is selected too.
                "up" => (1..order.len()).for_each(|i| {
                    if picked(order[i]) && !picked(order[i - 1]) {
                        order.swap(i, i - 1);
                    }
                }),
                _ => (1..order.len()).rev().for_each(|i| {
                    if picked(order[i - 1]) && !picked(order[i]) {
                        order.swap(i, i - 1);
                    }
                }),
            }
            let after = (0..order.len()).filter(|i| picked(order[*i])).collect();
            *list = order.iter().map(|i| list[*i].clone()).collect();
            *chosen = after;
        });
    }

    // ---- running ----------------------------------------------------------------------------

    /// "Run Now": the selected filters on the chosen folder, also those that are off.
    fn run_chosen(&self) {
        let (Some(w), Some(account)) = (self.filters_window(), self.filters_account()) else { return };
        let list = self.filters_of(&account);
        let (path, rules) = {
            let e = self.editor.borrow();
            let rules: Vec<Filter> = e.chosen.iter().filter_map(|i| list.get(*i).cloned()).collect();
            (e.folders.get(w.get_folder() as usize).cloned(), rules)
        };
        let Some(path) = path else { return };
        if let Some((f, p)) = rules.iter().find_map(|f| Some((f, f.problem()?))) {
            return self.filter_status(&format!("“{}” cannot run: {p}", f.name), true);
        }
        self.run(vec![(account, path, None, rules)]);
    }

    /// The enabled "Manually Run" filters, on the open folder or on the selected messages.
    pub fn run_filters(&self, on_messages: bool) {
        let places: Vec<(String, String, Option<Vec<u32>>)> = if on_messages {
            self.groups().into_iter().map(|(a, p, u)| (a, p, Some(u))).collect()
        } else {
            let st = self.st.borrow();
            match &st.view {
                Some(View::Folder(a, p)) => vec![(a.clone(), p.clone(), None)],
                Some(View::Unified) => st.accounts.iter().map(|a| (a.id.clone(), "INBOX".into(), None)).collect(),
                None => return,
            }
        };
        let jobs: Vec<_> = places
            .into_iter()
            .map(|(a, p, u)| {
                let rules = self.filters_of(&a).into_iter().filter(|f| f.on && f.when.manual && f.problem().is_none());
                let rules: Vec<_> = rules.collect();
                (a, p, u, rules)
            })
            .filter(|(.., rules)| !rules.is_empty())
            .collect();
        if jobs.is_empty() {
            return self.filter_status("No enabled filter has “Manually Run” turned on", false);
        }
        self.run(jobs);
    }

    fn run(&self, jobs: Vec<(String, String, Option<Vec<u32>>, Vec<Filter>)>) {
        self.editor.borrow_mut().ran = Default::default();
        self.filter_status("Running the filters…", false);
        let st = self.st.borrow();
        for (account, path, uids, filters) in jobs {
            if let Some(b) = st.boxes.get(&account) {
                b.engine.send(Cmd::RunFilters { path, uids, filters });
            }
        }
    }

    /// Every account answers on its own, the status line shows them together.
    pub fn sorted(&self, moved: Vec<(String, usize)>, kept: usize, asked: bool) {
        if !asked {
            return self.filter_status(&filters::report(&moved, kept), false);
        }
        let text = {
            let ran = &mut self.editor.borrow_mut().ran;
            for (label, n) in moved {
                match ran.0.iter_mut().find(|(l, _)| *l == label) {
                    Some((_, count)) => *count += n,
                    None => ran.0.push((label, n)),
                }
            }
            ran.1 += kept;
            filters::report(&ran.0, ran.1)
        };
        self.filter_status(&text, false);
    }

    // ---- the log ----------------------------------------------------------------------------

    pub fn log(&self, line: &str) {
        {
            let log = &mut self.editor.borrow_mut().log;
            log.push_back(format!("{}  {line}", Local::now().format("%Y-%m-%d %H:%M:%S")));
            if log.len() > LOG {
                log.pop_front();
            }
        }
        self.refresh_log();
    }

    fn refresh_log(&self) {
        let (w, text) = {
            let e = self.editor.borrow();
            let Some(w) = e.log_window.clone() else { return };
            // The newest first, it is what one looks for.
            (w, e.log.iter().rev().cloned().collect::<Vec<_>>().join("\n"))
        };
        w.set_text(text.into());
    }

    pub fn show_log(self: &Rc<Self>) {
        let open = self.editor.borrow().log_window.clone();
        if let Some(w) = open {
            return raise(w.window());
        }
        let Ok(w) = LogWindow::new() else { return };
        let w = Rc::new(w);
        let weak = Rc::downgrade(self);
        w.on_clear(move || {
            if let Some(a) = weak.upgrade() {
                a.editor.borrow_mut().log.clear();
                a.refresh_log();
            }
        });
        let close = |app: &std::rc::Weak<App>| {
            let w = app.upgrade().and_then(|a| a.editor.borrow_mut().log_window.take());
            w.map(|w| w.hide());
        };
        let weak = Rc::downgrade(self);
        w.on_done(move || close(&weak));
        let weak = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            close(&weak);
            CloseRequestResponse::HideWindow
        });
        self.editor.borrow_mut().log_window = Some(w.clone());
        self.refresh_log();
        let _ = w.show();
    }

    // ---- the rules --------------------------------------------------------------------------

    /// Opens the rules with the sender of the current message, as Thunderbird does.
    pub fn filter_from_message(self: &Rc<Self>) {
        let (account, from) = {
            let st = self.st.borrow();
            let Some(key) = &st.current else { return };
            let Some(item) = st.items.iter().find(|i| i.key == *key) else { return };
            (key.account.clone(), item.mail.from.email.clone())
        };
        let Some(w) = self.show_filters() else { return };
        let at = self.editor.borrow().accounts.iter().position(|a| *a == account);
        w.set_account(at.unwrap_or(0) as i32);
        self.filters_of_account();
        let name = filters::free_name(&self.filters_of(&account), &from);
        let terms = vec![Term { field: Field::From, op: Op::Is, value: from }];
        self.filter_form(&account, None, Filter { name, terms, on: true, ..blank() });
    }

    pub fn filter_form(self: &Rc<Self>, account: &str, before: Option<Filter>, mut f: Filter) {
        self.close_form();
        let Ok(w) = RulesWindow::new() else { return };
        let w = Rc::new(w);
        let mut fields: Vec<Field> = FIELDS.iter().map(|(f, _)| f.clone()).collect();
        // Header lines that any filter uses are offered again.
        for t in self.filter_lists().values().flatten().chain([&f]).flat_map(|f| &f.terms) {
            if !fields.contains(&t.field) {
                fields.push(t.field.clone());
            }
        }
        let (mut names, mut places) = self.folders_of(account);
        // Two of them are called Trash, so both say where they are.
        for (name, path) in names.iter_mut().zip(&places) {
            if self.st.borrow().boxes.get(account).is_some_and(|b| b.folders.iter().any(|f| f.path == *path && f.kind == Kind::Trash)) {
                *name = format!("{name} on the mail server");
            }
        }
        names.splice(0..0, ["Choose Folder…".into(), "Trash on this PC (corbeille)".into()]);
        places.splice(0..0, [String::new(), local::TRASH.into()]);
        for a in &f.actions {
            // A folder that is not there now, offline for example, must survive an edit.
            if let Action::Move(p) | Action::Copy(p) = a
                && !places.contains(p)
            {
                names.push(crate::utf7::decode(p));
                places.push(p.clone());
            }
        }
        if f.terms.is_empty() {
            f.terms.push(Term { field: Field::Subject, op: Op::Contains, value: String::new() });
        }
        if f.actions.is_empty() {
            f.actions.push(Action::Move(String::new()));
        }
        let matching = MATCHING.iter().map(|(m, t)| Choice { text: (*t).into(), checked: *m == f.matching });
        let form = Form {
            ui: w.clone(),
            account: account.into(),
            before,
            on: f.on,
            matching: Rc::new(VecModel::from_iter(matching)),
            rules: Rc::new(VecModel::from_iter(f.terms.iter().map(|t| rule_row(t, &fields)))),
            actions: Rc::new(VecModel::from_iter(f.actions.iter().map(|a| action_row(a, &places)))),
            fields: Rc::new(RefCell::new(fields)),
            places,
            waiting: Default::default(),
        };
        w.set_name(f.name.as_str().into());
        w.set_manual(f.when.manual);
        w.set_incoming(f.when.incoming);
        w.set_archiving(f.when.archiving);
        w.set_sent(f.when.sent);
        w.set_periodic(f.when.periodic);
        w.set_every(f.matching == Matching::Every);
        w.set_folders(strings(names.iter()));
        w.set_kinds(strings(ACTIONS.iter()));
        form.show_fields();
        w.set_matching(ModelRc::from(form.matching.clone()));
        w.set_rules(ModelRc::from(form.rules.clone()));
        w.set_actions(ModelRc::from(form.actions.clone()));

        macro_rules! on {
            ($set:ident, |$form:ident $(, $arg:ident)*| $body:expr) => {{
                let weak = Rc::downgrade(self);
                w.$set(move |$($arg),*| {
                    let form = weak.upgrade().and_then(|a| a.editor.borrow().form.clone());
                    if let Some($form) = form { $body }
                });
            }};
        }
        on!(on_matching_chosen, |form| form.ui.set_every(form.matching() == Matching::Every));
        on!(on_field_chosen, |form, i| form.field_chosen(i as usize));
        on!(on_header_named, |form, name| form.header_named(name.trim().trim_end_matches(':')));
        on!(on_kind_chosen, |form, i| if let Some(mut r) = form.actions.row_data(i as usize) {
            r.needs = needs(&Action::from_index(r.kind as usize));
            form.actions.set_row_data(i as usize, r);
        });
        on!(on_add_rule, |form, i| {
            let t = Term { field: Field::Subject, op: Op::Contains, value: String::new() };
            form.rules.insert(i as usize + 1, rule_row(&t, &form.fields.borrow()));
        });
        on!(on_remove_rule, |form, i| if form.rules.row_count() > 1 {
            form.rules.remove(i as usize);
        });
        on!(on_add_action, |form, i| {
            form.actions.insert(i as usize + 1, action_row(&Action::Move(String::new()), &form.places));
        });
        on!(on_remove_action, |form, i| if form.actions.row_count() > 1 {
            form.actions.remove(i as usize);
        });
        let weak = Rc::downgrade(self);
        w.on_save(move || {
            if let Some(a) = weak.upgrade() {
                a.filter_save();
            }
        });
        let weak = Rc::downgrade(self);
        w.on_cancel(move || {
            if let Some(a) = weak.upgrade() {
                a.close_form();
            }
        });
        let weak = Rc::downgrade(self);
        w.window().on_close_requested(move || {
            if let Some(a) = weak.upgrade() {
                a.close_form();
            }
            CloseRequestResponse::HideWindow
        });
        self.editor.borrow_mut().form = Some(form);
        let _ = w.show();
    }

    fn filter_save(&self) {
        let form = self.editor.borrow().form.clone();
        let Some(form) = form else { return };
        let f = form.filter();
        if let Some(p) = f.problem() {
            return form.ui.set_error(p.into());
        }
        let mut lists = self.filter_lists();
        let list = lists.entry(form.account.clone()).or_default();
        let at = form.before.as_ref().and_then(|b| list.iter().position(|x| x == b));
        if list.iter().enumerate().any(|(i, x)| x.name == f.name && Some(i) != at) {
            let text = "The filter name you entered already exists. Please enter a different filter name.";
            return form.ui.set_error(text.into());
        }
        let at = match at {
            Some(i) => {
                list[i] = f;
                i
            }
            None => {
                // In front of the selected one, as Thunderbird does.
                let i = self.editor.borrow().chosen.first().copied().unwrap_or(0).min(list.len());
                list.insert(i, f);
                i
            }
        };
        if !self.keep_filters(lists) {
            return form.ui.set_error("The filter could not be saved".into());
        }
        {
            let mut e = self.editor.borrow_mut();
            e.chosen = BTreeSet::from([at]);
            e.anchor = at;
        }
        self.close_form();
        if let Some(w) = self.filters_window() {
            w.set_search("".into());
            w.set_status("".into());
        }
        self.show_filter_rows();
    }
}

impl Form {
    fn show_fields(&self) {
        let fields = self.fields.borrow();
        self.ui.set_fields(strings(fields.iter().map(Field::label).chain(["Customize…"])));
    }

    fn matching(&self) -> Matching {
        let at = self.matching.iter().position(|m| m.checked).unwrap_or(0);
        MATCHING[at].0
    }

    fn field_chosen(&self, i: usize) {
        let Some(row) = self.rules.row_data(i) else { return };
        let Some(field) = self.fields.borrow().get(row.field as usize).cloned() else {
            self.waiting.set(i);
            return self.ui.set_asking_header(true);
        };
        self.set_field(i, field);
    }

    /// Another field: the condition and the value stay when they still make sense.
    fn set_field(&self, i: usize, field: Field) {
        let Some(row) = self.rules.row_data(i) else { return };
        let op = Op::from_label(row.ops.row_data(row.op as usize).unwrap_or_default().as_str());
        let op = op.filter(|o| field.ops().contains(o)).unwrap_or(field.ops()[0]);
        let number = matches!(field, Field::Date | Field::Age | Field::Size);
        let value = if field == Field::Date {
            filters::yesterday()
        } else if number || filters::day(&row.text).is_some() || !field.choices().is_empty() { String::new() } else { row.text.into() };
        self.rules.set_row_data(i, rule_row(&Term { field, op, value }, &self.fields.borrow()));
    }

    /// The answer to "Customize…", empty when it was cancelled.
    fn header_named(&self, name: &str) {
        self.ui.set_asking_header(false);
        let valid = !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic() && b != b':');
        let known = FIELDS.iter().find(|(_, l)| l.eq_ignore_ascii_case(name)).map(|(f, _)| f.clone());
        let field = match (valid, known) {
            (false, _) => Field::Subject,
            (_, Some(f)) => f,
            _ => Field::Header(name.into()),
        };
        if !self.fields.borrow().contains(&field) {
            self.fields.borrow_mut().push(field.clone());
            self.show_fields();
        }
        self.set_field(self.waiting.get(), field);
    }

    fn filter(&self) -> Filter {
        let fields = self.fields.borrow();
        let ui = &self.ui;
        let term = |r: RuleRow| {
            let field = fields.get(r.field as usize)?.clone();
            let value = match field.choices() {
                [] => r.text.trim().to_string(),
                list => list.get(r.choice as usize)?.to_string(),
            };
            Some(Term { op: *field.ops().get(r.op as usize)?, field, value })
        };
        let action = |r: ActionRow| match Action::from_index(r.kind as usize) {
            Action::Move(_) => Action::Move(self.places.get(r.folder as usize).cloned().unwrap_or_default()),
            Action::Copy(_) => Action::Copy(self.places.get(r.folder as usize).cloned().unwrap_or_default()),
            Action::Forward(_) => Action::Forward(r.text.trim().into()),
            other => other,
        };
        let matching = self.matching();
        Filter {
            name: ui.get_name().trim().into(),
            on: self.on,
            when: When {
                manual: ui.get_manual(),
                incoming: ui.get_incoming(),
                archiving: ui.get_archiving(),
                sent: ui.get_sent(),
                periodic: ui.get_periodic(),
            },
            matching,
            terms: if matching == Matching::Every { Vec::new() } else { self.rules.iter().filter_map(term).collect() },
            actions: self.actions.iter().map(action).collect(),
        }
    }
}

/// A new filter as Thunderbird opens it.
fn blank() -> Filter {
    Filter { when: When { manual: true, incoming: true, ..Default::default() }, ..Default::default() }
}

fn rule_row(t: &Term, fields: &[Field]) -> RuleRow {
    let choices = t.field.choices();
    RuleRow {
        field: fields.iter().position(|f| *f == t.field).unwrap_or(0) as i32,
        ops: strings(t.field.ops().iter().map(|o| o.label())),
        op: t.field.ops().iter().position(|o| *o == t.op).unwrap_or(0) as i32,
        choices: strings(choices.iter()),
        choice: choices.iter().position(|c| *c == t.value).unwrap_or(0) as i32,
        text: t.value.as_str().into(),
        hint: match t.field {
            Field::Date => "2026-12-31",
            Field::Age => "days",
            Field::Size => "KB",
            _ => "",
        }
        .into(),
    }
}

fn needs(a: &Action) -> i32 {
    match a {
        Action::Move(_) | Action::Copy(_) => 1,
        Action::Forward(_) => 2,
        _ => 0,
    }
}

fn action_row(a: &Action, places: &[String]) -> ActionRow {
    let (mut folder, mut text) = (0, SharedString::default());
    match a {
        Action::Move(p) | Action::Copy(p) => folder = places.iter().position(|x| x == p).unwrap_or(0) as i32,
        Action::Forward(to) => text = to.as_str().into(),
        _ => {}
    }
    ActionRow { kind: a.index() as i32, needs: needs(a), folder, text }
}
