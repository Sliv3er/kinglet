//! Filters, with the fields, conditions and actions of Thunderbird. Each account has its own
//! list. A message goes through the list from top to bottom until it is moved, deleted or
//! stopped.

use crate::model::Address;
use crate::utf7;
use chrono::{Datelike, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// The filters by account, read by every engine and changed by the window.
pub type Lists = BTreeMap<String, Vec<Filter>>;
pub type Shared = Arc<Mutex<Lists>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Field {
    Subject,
    From,
    Body,
    Date,
    Priority,
    Status,
    To,
    Cc,
    ToOrCc,
    Age,
    Size,
    Anyone,
    Attachment,
    /// Any other header line, by its name.
    Header(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    Contains,
    Lacks,
    Is,
    Isnt,
    Begins,
    Ends,
    Before,
    After,
    Higher,
    Lower,
    Greater,
    Less,
}

pub const FIELDS: [(Field, &str); 13] = [
    (Field::Subject, "Subject"),
    (Field::From, "From"),
    (Field::Body, "Body"),
    (Field::Date, "Date"),
    (Field::Priority, "Priority"),
    (Field::Status, "Status"),
    (Field::To, "To"),
    (Field::Cc, "Cc"),
    (Field::ToOrCc, "To or Cc"),
    (Field::Age, "Age In Days"),
    (Field::Size, "Size (KB)"),
    (Field::Anyone, "From, To, Cc or Bcc"),
    (Field::Attachment, "Attachment Status"),
];
/// From 1 to 5.
pub const PRIORITIES: [&str; 5] = ["Lowest", "Low", "Normal", "High", "Highest"];
pub const STATUSES: [&str; 4] = ["Replied", "Read", "Forwarded", "Starred"];
pub const ATTACHMENTS: [&str; 1] = ["Has Attachments"];

impl Field {
    pub fn ops(&self) -> &'static [Op] {
        match self {
            Field::Body => &[Op::Contains, Op::Lacks, Op::Is, Op::Isnt],
            Field::Date => &[Op::Is, Op::Isnt, Op::Before, Op::After],
            Field::Priority => &[Op::Is, Op::Higher, Op::Lower],
            Field::Status | Field::Attachment => &[Op::Is, Op::Isnt],
            Field::Age | Field::Size => &[Op::Greater, Op::Less, Op::Is],
            _ => &[Op::Contains, Op::Lacks, Op::Is, Op::Isnt, Op::Begins, Op::Ends],
        }
    }

    /// The values to choose from, for the fields that are not typed.
    pub fn choices(&self) -> &'static [&'static str] {
        match self {
            Field::Priority => &PRIORITIES,
            Field::Status => &STATUSES,
            Field::Attachment => &ATTACHMENTS,
            _ => &[],
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Field::Header(name) => name,
            f => FIELDS.iter().find(|(x, _)| x == f).map_or("", |(_, l)| l),
        }
    }
}

const OPS: [Op; 12] = [
    Op::Contains,
    Op::Lacks,
    Op::Is,
    Op::Isnt,
    Op::Begins,
    Op::Ends,
    Op::Before,
    Op::After,
    Op::Higher,
    Op::Lower,
    Op::Greater,
    Op::Less,
];

impl Op {
    pub fn from_label(label: &str) -> Option<Op> {
        OPS.into_iter().find(|o| o.label() == label)
    }

    pub fn label(self) -> &'static str {
        match self {
            Op::Contains => "contains",
            Op::Lacks => "doesn’t contain",
            Op::Is => "is",
            Op::Isnt => "isn’t",
            Op::Begins => "begins with",
            Op::Ends => "ends with",
            Op::Before => "is before",
            Op::After => "is after",
            Op::Higher => "is higher than",
            Op::Lower => "is lower than",
            Op::Greater => "is greater than",
            Op::Less => "is less than",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Term {
    pub field: Field,
    pub op: Op,
    pub value: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Matching {
    #[default]
    All,
    Any,
    /// Every message, whatever the terms say.
    Every,
}

/// The moments a filter runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct When {
    pub manual: bool,
    pub incoming: bool,
    pub archiving: bool,
    pub sent: bool,
    pub periodic: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Action {
    /// To a folder, spelled as the server does.
    Move(String),
    Copy(String),
    Forward(String),
    Read,
    Unread,
    Star,
    /// To the Trash.
    Delete,
    Stop,
}

pub const ACTIONS: [&str; 8] = [
    "Move Message to",
    "Copy Message to",
    "Forward Message to",
    "Mark As Read",
    "Mark As Unread",
    "Add Star",
    "Delete Message",
    "Stop Filter Execution",
];

impl Action {
    pub fn index(&self) -> usize {
        match self {
            Action::Move(_) => 0,
            Action::Copy(_) => 1,
            Action::Forward(_) => 2,
            Action::Read => 3,
            Action::Unread => 4,
            Action::Star => 5,
            Action::Delete => 6,
            Action::Stop => 7,
        }
    }

    pub fn from_index(i: usize) -> Action {
        match i {
            1 => Action::Copy(String::new()),
            2 => Action::Forward(String::new()),
            3 => Action::Read,
            4 => Action::Unread,
            5 => Action::Star,
            6 => Action::Delete,
            7 => Action::Stop,
            _ => Action::Move(String::new()),
        }
    }

    /// What it did, for the filter log.
    pub fn done(&self) -> String {
        match self {
            Action::Move(p) => format!("moved to {}", place(p)),
            Action::Copy(p) => format!("copied to {}", place(p)),
            Action::Forward(a) => format!("forwarded to {a}"),
            Action::Read => "marked as read".into(),
            Action::Unread => "marked as unread".into(),
            Action::Star => "starred".into(),
            Action::Delete => "deleted".into(),
            Action::Stop => "execution stopped".into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub name: String,
    pub on: bool,
    pub when: When,
    pub matching: Matching,
    pub terms: Vec<Term>,
    pub actions: Vec<Action>,
}

/// What the filters look at in a message.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub uid: u32,
    pub from: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    /// When it was written, in seconds since 1970.
    pub date: i64,
    pub size: u32,
    pub priority: usize,
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub forwarded: bool,
    pub attachment: bool,
    /// The other header lines, names in small letters.
    pub headers: Vec<(String, String)>,
    /// None until a filter needs it, because it has to be loaded.
    pub body: Option<String>,
}

fn text(op: Op, value: &str, texts: &[String]) -> bool {
    let v = value.trim().to_lowercase();
    let any = |f: &dyn Fn(&str) -> bool| texts.iter().any(|t| f(t.trim()));
    match op {
        Op::Contains => any(&|t| t.contains(&v)),
        Op::Lacks => !any(&|t| t.contains(&v)),
        Op::Is => any(&|t| t == v),
        Op::Isnt => !any(&|t| t == v),
        Op::Begins => any(&|t| t.starts_with(&v)),
        Op::Ends => any(&|t| t.ends_with(&v)),
        _ => false,
    }
}

/// Each person counts by name, by address, and as both together.
fn people<'a>(list: impl IntoIterator<Item = &'a Address>) -> Vec<String> {
    let forms = |a: &Address| [a.name.to_lowercase(), a.email.to_lowercase(), format!("{} <{}>", a.name, a.email).to_lowercase()];
    list.into_iter().flat_map(forms).filter(|s| !s.is_empty()).collect()
}

fn number(op: Op, have: i64, want: i64) -> bool {
    match op {
        Op::Is => have == want,
        Op::Isnt => have != want,
        Op::Before | Op::Lower | Op::Less => have < want,
        Op::After | Op::Higher | Op::Greater => have > want,
        _ => false,
    }
}

/// 2026-12-31, or 31/12/2026 as people write it.
pub fn day(value: &str) -> Option<NaiveDate> {
    ["%Y-%m-%d", "%d/%m/%Y", "%d.%m.%Y"].iter().find_map(|f| NaiveDate::parse_from_str(value.trim(), f).ok()).filter(|d| d.year() > 1900)
}

/// The day before today, which a new date rule starts with.
pub fn yesterday() -> String {
    let today = Local::now().date_naive();
    today.pred_opt().unwrap_or(today).format("%Y-%m-%d").to_string()
}

/// The name of a folder as people read it.
pub fn place(path: &str) -> String {
    if path == crate::local::TRASH { crate::local::LABEL.into() } else { utf7::decode(path) }
}

impl Term {
    /// None when the text of the message is needed first.
    fn fits(&self, m: &Facts, now: i64) -> Option<bool> {
        let words = |list: Vec<String>| Some(text(self.op, &self.value, &list));
        let flag = |on: bool| Some(on == (self.op == Op::Is));
        match &self.field {
            Field::Subject => words(vec![m.subject.to_lowercase()]),
            Field::From => words(people(&m.from)),
            Field::To => words(people(&m.to)),
            Field::Cc => words(people(&m.cc)),
            Field::ToOrCc => words(people(m.to.iter().chain(&m.cc))),
            Field::Anyone => words(people(m.from.iter().chain(&m.to).chain(&m.cc).chain(&m.bcc))),
            Field::Header(name) => {
                let of_name = m.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name));
                words(of_name.map(|(_, v)| v.to_lowercase()).collect())
            }
            Field::Body => m.body.as_ref().and_then(|b| words(vec![b.clone()])),
            Field::Date => {
                let have = Local.timestamp_opt(m.date, 0).single()?.date_naive();
                let days = |d: NaiveDate| d.signed_duration_since(NaiveDate::default()).num_days();
                Some(day(&self.value).is_some_and(|want| number(self.op, days(have), days(want))))
            }
            Field::Age => Some(self.whole().is_some_and(|n| number(self.op, (now - m.date).max(0) / 86_400, n))),
            Field::Size => Some(self.whole().is_some_and(|n| number(self.op, m.size as i64 / 1024, n))),
            Field::Priority => {
                let want = PRIORITIES.iter().position(|p| *p == self.value);
                Some(want.is_some_and(|w| number(self.op, m.priority as i64, w as i64 + 1)))
            }
            Field::Status => match self.value.as_str() {
                "Replied" => flag(m.answered),
                "Read" => flag(m.seen),
                "Forwarded" => flag(m.forwarded),
                "Starred" => flag(m.flagged),
                _ => Some(false),
            },
            Field::Attachment => flag(m.attachment),
        }
    }

    fn whole(&self) -> Option<i64> {
        self.value.trim().parse().ok().filter(|n| *n >= 0)
    }

    fn valid(&self) -> bool {
        self.field.ops().contains(&self.op)
            && match &self.field {
                Field::Date => day(&self.value).is_some(),
                Field::Age | Field::Size => self.whole().is_some(),
                f if !f.choices().is_empty() => f.choices().contains(&self.value.as_str()),
                _ => !self.value.trim().is_empty(),
            }
    }
}

impl Filter {
    /// None when the text of the message has to be loaded to know.
    pub fn fits(&self, m: &Facts, now: i64) -> Option<bool> {
        if self.matching == Matching::Every {
            return Some(true);
        }
        // Without a term there is nothing to fit, a filter never takes everything by accident.
        if self.terms.is_empty() {
            return Some(false);
        }
        let decisive = self.matching == Matching::Any;
        let mut unknown = false;
        for t in &self.terms {
            match t.fits(m, now) {
                Some(fit) if fit == decisive => return Some(decisive),
                None => unknown = true,
                _ => {}
            }
        }
        if unknown { None } else { Some(!decisive) }
    }

    /// True when the actions would change something. A periodic filter meets the same messages
    /// again and again.
    pub fn changes(&self, m: &Facts) -> bool {
        self.actions.iter().any(|a| match a {
            Action::Read => !m.seen,
            Action::Unread => m.seen,
            Action::Star => !m.flagged,
            _ => true,
        })
    }

    /// Why this filter cannot be saved.
    pub fn problem(&self) -> Option<String> {
        let w = &self.when;
        if self.name.trim().is_empty() {
            return Some("Give the filter a name".into());
        }
        if !(w.manual || w.incoming || w.archiving || w.sent || w.periodic) {
            return Some("Choose at least one moment to apply the filter".into());
        }
        if self.matching != Matching::Every {
            if self.terms.is_empty() {
                return Some("Add a rule, or choose “Match all messages”".into());
            }
            if let Some(i) = self.terms.iter().position(|t| !t.valid()) {
                let t = &self.terms[i];
                let need = match t.field {
                    Field::Date => "a date like 2026-12-31",
                    Field::Age | Field::Size => "a whole number",
                    _ => "a value",
                };
                return Some(format!("Rule {} ({} {}) needs {need}", i + 1, t.field.label(), t.op.label()));
            }
        }
        if self.actions.is_empty() {
            return Some("Add an action".into());
        }
        for a in &self.actions {
            match a {
                Action::Move(p) | Action::Copy(p) if p.is_empty() => return Some("You must select a target folder".into()),
                Action::Forward(to) if crate::smtp::recipients("Forward", to).map_or(true, |l| l.iter().count() == 0) => {
                    return Some("Enter a valid email address to forward to".into());
                }
                _ => {}
            }
        }
        if self.actions.iter().filter(|a| matches!(a, Action::Move(_) | Action::Delete)).count() > 1 {
            return Some("A message can only go to one place. Keep one “Move” or “Delete”".into());
        }
        if w.periodic && self.actions.iter().any(|a| matches!(a, Action::Copy(_) | Action::Forward(_))) {
            return Some("A periodic filter would copy or forward the same message every 10 minutes. Turn off “Periodically”".into());
        }
        None
    }
}

/// The status line after filters ran: how many messages went where, and how many stayed but
/// were changed.
pub fn report(moved: &[(String, usize)], kept: usize) -> String {
    let total = moved.iter().map(|(_, n)| n).sum::<usize>() + kept;
    let what = if total == 1 { "message" } else { "messages" };
    match (moved, kept) {
        ([], 0) => "No message fits these filters".into(),
        ([], _) => format!("Filters applied to {total} {what}"),
        ([(label, _)], 0) => format!("Filters moved {total} {what} to {label}"),
        _ => {
            let mut parts: Vec<_> = moved.iter().map(|(l, n)| format!("{n} to {l}")).collect();
            if kept > 0 {
                parts.push(format!("{kept} left in place"));
            }
            format!("Filters applied to {total} {what}: {}", parts.join(", "))
        }
    }
}

/// The filters of version 0.1.0: one list for all accounts, words separated by commas.
#[derive(Deserialize)]
pub struct Old {
    on: bool,
    account: Option<String>,
    from: String,
    recipient: String,
    subject: String,
    to: OldTo,
    read: bool,
    star: bool,
}

#[derive(Deserialize)]
enum OldTo {
    Trash,
    Junk,
    Archive,
    Inbox,
    Folder(String),
}

pub fn from_old(old: Vec<Old>, accounts: &[String]) -> Lists {
    let mut lists = Lists::new();
    for o in old {
        let fields = [(Field::From, &o.from), (Field::ToOrCc, &o.recipient), (Field::Subject, &o.subject)];
        let mut groups: Vec<Vec<Term>> = fields
            .into_iter()
            .map(|(field, words)| {
                let words = words.split(',').map(str::trim).filter(|w| !w.is_empty());
                words.map(|w| Term { field: field.clone(), op: Op::Contains, value: w.into() }).collect()
            })
            .collect();
        groups.retain(|g: &Vec<Term>| !g.is_empty());
        if groups.is_empty() {
            continue;
        }
        // One field was "any of these words". Several fields had to fit together, which takes
        // one filter for each combination.
        let (matching, sets) = if groups.len() == 1 {
            (Matching::Any, groups)
        } else {
            let mut sets = vec![Vec::new()];
            for g in groups {
                sets = sets.iter().flat_map(|s| g.iter().map(move |t| [s.clone(), vec![t.clone()]].concat())).collect();
            }
            (Matching::All, sets)
        };
        let mut actions = Vec::new();
        let mut on = o.on;
        match &o.to {
            OldTo::Trash => actions.push(Action::Delete),
            OldTo::Folder(p) => actions.push(Action::Move(p.clone())),
            // The folder is not known here. The filter waits, turned off, until it is chosen.
            OldTo::Junk | OldTo::Archive => {
                actions.push(Action::Move(String::new()));
                on = false;
            }
            OldTo::Inbox => {}
        }
        actions.extend(o.read.then_some(Action::Read));
        actions.extend(o.star.then_some(Action::Star));
        for id in accounts.iter().filter(|id| o.account.as_ref().is_none_or(|a| a == *id)) {
            let list = lists.entry(id.clone()).or_default();
            for terms in &sets {
                let name = free_name(list, &terms.iter().map(|t| t.value.as_str()).collect::<Vec<_>>().join(", "));
                let when = When { manual: true, incoming: true, ..Default::default() };
                list.push(Filter { name, on, when, matching, terms: terms.clone(), actions: actions.clone() });
            }
        }
    }
    lists
}

/// The name itself, or with a number behind it when it is taken.
pub fn free_name(list: &[Filter], name: &str) -> String {
    let taken = |n: &str| list.iter().any(|f| f.name == n);
    if !taken(name) {
        return name.into();
    }
    (2..).map(|i| format!("{name} {i}")).find(|n| !taken(n)).unwrap()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn term(field: Field, op: Op, value: &str) -> Term {
        Term { field, op, value: value.into() }
    }
    pub fn filter(name: &str, terms: Vec<Term>, actions: Vec<Action>) -> Filter {
        let when = When { manual: true, incoming: true, ..Default::default() };
        Filter { name: name.into(), on: true, when, matching: Matching::All, terms, actions }
    }
    const DAY: i64 = 86_400;
    const NOW: i64 = 1_798_200_000;

    fn mail() -> Facts {
        let a = |n: &str, e: &str| Address { name: n.into(), email: e.into() };
        Facts {
            from: vec![a("Élan Shop", "news@shop.com")],
            to: vec![a("", "me@x.tn"), a("Nour", "nour@x.tn")],
            cc: vec![a("", "list@x.tn")],
            bcc: vec![a("", "hidden@x.tn")],
            subject: "50% de RÉDUCTION".into(),
            date: NOW - 10 * DAY - 5,
            size: 300 * 1024 + 7,
            priority: 4,
            seen: true,
            attachment: true,
            headers: vec![("list-id".into(), "<promo.shop.com>".into())],
            ..Default::default()
        }
    }

    #[test]
    fn every_field_and_condition() {
        use Field::*;
        let m = mail();
        let yes = |f: Field, op: Op, v: &str| {
            assert!(f.ops().contains(&op), "{f:?} {op:?}");
            assert_eq!(term(f.clone(), op, v).fits(&m, NOW), Some(true), "{f:?} {op:?} {v}");
        };
        let no = |f: Field, op: Op, v: &str| assert_eq!(term(f.clone(), op, v).fits(&m, NOW), Some(false), "{f:?} {op:?} {v}");
        yes(Subject, Op::Contains, "réduction");
        yes(Subject, Op::Lacks, "invoice");
        no(Subject, Op::Lacks, "50%");
        yes(Subject, Op::Is, "50% de réduction");
        yes(Subject, Op::Isnt, "50%");
        yes(Subject, Op::Begins, "50");
        yes(Subject, Op::Ends, "duction");
        no(Subject, Op::Ends, "50");
        yes(From, Op::Is, "NEWS@shop.com");
        yes(From, Op::Is, "élan shop");
        yes(From, Op::Ends, "@shop.com");
        yes(From, Op::Contains, "shop <news");
        yes(To, Op::Is, "nour");
        no(To, Op::Isnt, "nour@x.tn");
        no(To, Op::Contains, "list@");
        yes(Cc, Op::Contains, "list@");
        yes(ToOrCc, Op::Contains, "list@");
        no(ToOrCc, Op::Contains, "hidden");
        yes(Anyone, Op::Contains, "hidden");
        yes(Header("List-Id".into()), Op::Contains, "promo");
        no(Header("X-None".into()), Op::Contains, "promo");
        yes(Header("X-None".into()), Op::Lacks, "promo");
        yes(Age, Op::Greater, "9");
        yes(Age, Op::Is, "10");
        no(Age, Op::Less, "10");
        yes(Size, Op::Greater, "299");
        yes(Size, Op::Is, "300");
        yes(Size, Op::Less, "301");
        yes(Priority, Op::Higher, "Normal");
        yes(Priority, Op::Is, "High");
        no(Priority, Op::Lower, "High");
        yes(Status, Op::Is, "Read");
        yes(Status, Op::Isnt, "Starred");
        no(Status, Op::Is, "Replied");
        yes(Attachment, Op::Is, "Has Attachments");
        let date = Local.timestamp_opt(m.date, 0).unwrap().format("%Y-%m-%d").to_string();
        yes(Date, Op::Is, &date);
        no(Date, Op::Before, &date);
        yes(Date, Op::Before, "2099-01-01");
        yes(Date, Op::After, "2001-01-01");
    }

    #[test]
    fn all_any_every() {
        let hit = || term(Field::Subject, Op::Contains, "50%");
        let miss = || term(Field::Subject, Op::Contains, "invoice");
        let body = || term(Field::Body, Op::Contains, "sale");
        let m = mail();
        let f = |matching, terms| Filter { matching, ..filter("f", terms, vec![Action::Delete]) }.fits(&m, NOW);
        assert_eq!(f(Matching::All, vec![hit(), hit()]), Some(true));
        assert_eq!(f(Matching::All, vec![hit(), miss()]), Some(false));
        assert_eq!(f(Matching::Any, vec![miss(), hit()]), Some(true));
        assert_eq!(f(Matching::Any, vec![miss()]), Some(false));
        assert_eq!(f(Matching::Every, vec![]), Some(true));
        assert_eq!((f(Matching::All, vec![]), f(Matching::Any, vec![])), (Some(false), Some(false)));
        // The text of a message is only loaded when it decides.
        assert_eq!(f(Matching::All, vec![body(), miss()]), Some(false));
        assert_eq!(f(Matching::Any, vec![body(), hit()]), Some(true));
        assert_eq!(f(Matching::All, vec![body(), hit()]), None);
    }

    #[test]
    fn what_cannot_be_saved() {
        let ok = filter("a", vec![term(Field::Subject, Op::Is, "x")], vec![Action::Delete]);
        assert_eq!(ok.problem(), None);
        let bad = |change: &dyn Fn(&mut Filter)| {
            let mut f = ok.clone();
            change(&mut f);
            assert!(f.problem().is_some(), "{f:?}");
        };
        bad(&|f| f.name = " ".into());
        bad(&|f| f.when = When::default());
        bad(&|f| f.terms.clear());
        bad(&|f| f.terms[0].value = " ".into());
        bad(&|f| f.terms[0] = term(Field::Age, Op::Greater, "ten"));
        bad(&|f| f.terms[0] = term(Field::Date, Op::Before, "12/31/2026"));
        assert_eq!((day("31/12/2026"), day("31.12.2026")), (day("2026-12-31"), day(" 2026-12-31 ")));
        assert_eq!(day(&yesterday()).unwrap().succ_opt(), Some(Local::now().date_naive()));
        bad(&|f| f.actions.clear());
        bad(&|f| f.actions = vec![Action::Move(String::new())]);
        bad(&|f| f.actions = vec![Action::Forward("nobody".into())]);
        bad(&|f| f.actions = vec![Action::Forward(String::new())]);
        bad(&|f| f.actions = vec![Action::Delete, Action::Move("A".into())]);
        bad(&|f| (f.when.periodic, f.actions) = (true, vec![Action::Copy("A".into())]));
    }

    #[test]
    fn filters_of_the_first_version() {
        let json = r#"[{"on":true,"account":null,"from":"a@b, c@d","recipient":"","subject":"","to":"Trash","read":true,"star":false},
            {"on":true,"account":"nour","from":"a, b","recipient":"","subject":"x","to":{"Folder":"Work"},"read":false,"star":false}]"#;
        let lists = from_old(serde_json::from_str(json).unwrap(), &["sara".into(), "nour".into()]);
        assert_eq!((lists["sara"].len(), lists["nour"].len()), (1, 3));
        let f = &lists["sara"][0];
        assert_eq!((f.name.as_str(), f.matching, f.terms.len()), ("a@b, c@d", Matching::Any, 2));
        assert_eq!(f.actions, [Action::Delete, Action::Read]);
        assert!(lists.values().flatten().all(|f| f.problem().is_none()));
    }

    #[test]
    fn wording() {
        let t = |n| ("Trash".to_string(), n);
        assert_eq!(report(&[t(1)], 0), "Filters moved 1 message to Trash");
        assert_eq!(report(&[t(1), ("Work".into(), 1)], 2), "Filters applied to 4 messages: 1 to Trash, 1 to Work, 2 left in place");
        assert_eq!(report(&[], 0), "No message fits these filters");
    }
}
