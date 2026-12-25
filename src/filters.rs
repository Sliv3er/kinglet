//! Filters sort mail as it reaches the inbox: the first one that fits decides what happens.

use crate::model::{Address, Envelope};
use crate::utf7;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// The filters of all accounts, read by every engine and changed by the window.
pub type Shared = Arc<Mutex<Vec<Filter>>>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum To {
    #[default]
    Trash,
    Junk,
    Archive,
    /// Stays, for filters that only mark mail.
    Inbox,
    /// A folder of the filter's account, spelled as the server does.
    Folder(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    pub on: bool,
    /// None means every account.
    pub account: Option<String>,
    // Each field holds words separated by commas, one of which must appear. Empty fields are
    // not looked at, all the others must fit.
    pub from: String,
    pub recipient: String,
    pub subject: String,
    pub to: To,
    pub read: bool,
    pub star: bool,
}

fn words(field: &str) -> impl Iterator<Item = String> {
    field.split(',').map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty())
}

fn person(a: &Address) -> String {
    format!("{} <{}>", a.name, a.email).to_lowercase()
}

impl Filter {
    /// A filter that looks at nothing would take every message.
    pub fn is_empty(&self) -> bool {
        [&self.from, &self.recipient, &self.subject].iter().all(|f| words(f).next().is_none())
    }

    pub fn serves(&self, account: &str) -> bool {
        self.on && !self.is_empty() && self.account.as_deref().is_none_or(|a| a == account)
    }

    pub fn fits(&self, m: &Envelope) -> bool {
        let has = |field: &str, texts: &[String]| {
            words(field).next().is_none() || words(field).any(|w| texts.iter().any(|t| t.contains(&w)))
        };
        let recipients: Vec<_> = m.to.iter().chain(&m.cc).map(person).collect();
        !self.is_empty()
            && has(&self.from, &[person(&m.from)])
            && has(&self.recipient, &recipients)
            && has(&self.subject, &[m.subject.to_lowercase()])
    }

    /// What the filter looks for, in one line.
    pub fn condition(&self) -> String {
        let part = |name: &str, field: &str| {
            let w: Vec<_> = field.split(',').map(str::trim).filter(|w| !w.is_empty()).collect();
            (!w.is_empty()).then(|| format!("{name} has {}", w.join(" or ")))
        };
        let parts = [part("From", &self.from), part("To", &self.recipient), part("Subject", &self.subject)];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", and ")
    }

    /// What the filter does, to follow "will" or "could not".
    pub fn action(&self) -> String {
        let mut parts = match &self.to {
            To::Trash => vec!["move to Trash".to_string()],
            To::Junk => vec!["move to Spam".into()],
            To::Archive => vec!["archive".into()],
            To::Inbox => vec![],
            To::Folder(p) => vec![format!("move to {}", utf7::decode(p))],
        };
        if self.read {
            parts.push("mark as read".into());
        }
        if self.star {
            parts.push("add a star".into());
        }
        parts.join(", ")
    }
}

/// `2 messages sorted: 1 to Trash, 1 to Work`.
pub fn report(to: &[(String, usize)]) -> String {
    let total: usize = to.iter().map(|(_, n)| n).sum();
    let what = if total == 1 { "message" } else { "messages" };
    match to {
        [] => "No message in the inbox fits a filter".into(),
        [(label, _)] if label == "Inbox" => format!("Filters marked {total} {what} in the inbox"),
        [(label, _)] => format!("Filters moved {total} {what} to {label}"),
        _ => {
            let parts: Vec<_> = to
                .iter()
                .map(|(l, n)| if l == "Inbox" { format!("{n} marked in the inbox") } else { format!("{n} to {l}") })
                .collect();
            format!("Filters sorted {total} {what}: {}", parts.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(from: &str, to: &str, subject: &str) -> Envelope {
        let a = |s: &str| Address { name: "Élan Shop".into(), email: s.into() };
        Envelope { from: a(from), to: vec![a("me@x.tn")], cc: vec![a(to)], subject: subject.into(), ..Default::default() }
    }

    #[test]
    fn fields_and_words() {
        let f = |from: &str, recipient: &str, subject: &str| Filter {
            on: true,
            from: from.into(),
            recipient: recipient.into(),
            subject: subject.into(),
            ..Default::default()
        };
        let m = mail("news@shop.com", "list@x.tn", "50% de RÉDUCTION");
        assert!(f("@SHOP.com", "", "").fits(&m));
        assert!(f("élan", "", "").fits(&m), "names count, whatever the case");
        assert!(f("other, news@", "", "").fits(&m), "one word of the list is enough");
        assert!(f("shop", "list@x.tn", "réduction").fits(&m));
        assert!(!f("shop", "", "invoice").fits(&m), "every filled field must fit");
        for empty in [f("", "", ""), f(" , ", "", ",")] {
            assert!(!empty.fits(&m) && !empty.serves("a"), "an empty filter takes nothing");
        }
        let one = Filter { account: Some("a".into()), ..f("shop", "", "") };
        assert!(one.serves("a") && !one.serves("b"));
        assert!(!Filter { on: false, ..one }.serves("a"));
    }

    #[test]
    fn wording() {
        let f = Filter { from: "a@b, c@d".into(), subject: "sale".into(), read: true, ..Default::default() };
        assert_eq!(f.condition(), "From has a@b or c@d, and Subject has sale");
        assert_eq!(f.action(), "move to Trash, mark as read");
        assert_eq!(report(&[("Trash".into(), 1)]), "Filters moved 1 message to Trash");
        assert_eq!(report(&[("Trash".into(), 1), ("Inbox".into(), 2)]), "Filters sorted 3 messages: 1 to Trash, 2 marked in the inbox");
    }
}
