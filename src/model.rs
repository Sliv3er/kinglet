//! Plain data shared by the mail engine and the window.

use crate::filters::Filter;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    Tls,
    StartTls,
    /// Accepted for servers on this computer only, see [`Server::check`].
    None,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

impl Server {
    pub fn new(host: &str, port: u16, security: Security) -> Self {
        Server { host: host.into(), port, security }
    }

    /// Refuses to send a password over an unencrypted connection to another machine.
    pub fn check(&self) -> anyhow::Result<()> {
        let local = matches!(self.host.as_str(), "localhost" | "127.0.0.1" | "::1");
        if self.security == Security::None && !local {
            anyhow::bail!("{} needs an encrypted connection. Choose TLS or STARTTLS", self.host);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account {
    /// Stable key, also the name of the entry in Windows Credential Manager.
    pub id: String,
    pub name: String,
    pub email: String,
    pub user: String,
    pub imap: Server,
    pub smtp: Server,
}

impl Account {
    pub fn is_gmail(&self) -> bool {
        self.imap.host.ends_with(".gmail.com") || self.imap.host.ends_with(".googlemail.com")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Kind {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    /// Gmail's "All Mail".
    All,
    Plain,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    /// The name as the server spells it (modified UTF-7), used in every command.
    pub path: String,
    pub label: String,
    pub depth: usize,
    pub kind: Kind,
    pub selectable: bool,
    pub unread: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Hash, Serialize, Deserialize)]
pub struct Address {
    pub name: String,
    pub email: String,
}

impl Address {
    pub fn short(&self) -> &str {
        if self.name.is_empty() { &self.email } else { &self.name }
    }

    /// `Name <mail>` in a form that can be typed back into a recipient field.
    pub fn full(&self) -> String {
        if self.name.is_empty() {
            return self.email.clone();
        }
        let plain = self.name.chars().all(|c| c.is_alphanumeric() || " -_'".contains(c));
        if plain {
            format!("{} <{}>", self.name, self.email)
        } else {
            let name = self.name.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{name}\" <{}>", self.email)
        }
    }
}

/// One line of the message list.
#[derive(Clone, Debug, Default, PartialEq, Hash, Serialize, Deserialize)]
pub struct Envelope {
    pub uid: u32,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    /// Seconds since 1970, when the server received the message.
    pub date: i64,
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub attachment: bool,
    /// In bytes, with everything attached.
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flag {
    Seen,
    Flagged,
    Answered,
}

impl Flag {
    pub fn imap(self) -> &'static str {
        match self {
            Flag::Seen => "\\Seen",
            Flag::Flagged => "\\Flagged",
            Flag::Answered => "\\Answered",
        }
    }
}

/// A message as written in the composer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outgoing {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub files: Vec<(String, Arc<Vec<u8>>)>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    /// The message this one answers, to mark it as answered once sent.
    pub answers: Option<(String, u32)>,
    /// The stored draft this one came from, removed once sent or saved again.
    pub draft: Option<(String, u32)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Connecting,
    Online,
    Offline(String),
    /// The server refused the name or password. Nothing is retried until they change.
    Refused(String),
}

#[derive(Clone, Debug)]
pub enum Cmd {
    /// Connect and list folders.
    Start,
    /// Load or update a folder.
    Refresh(String),
    Older(String),
    Read { path: String, uid: u32, size: u32 },
    /// Messages the user will likely open next, with their sizes.
    Ahead { path: String, mails: Vec<(u32, u32)> },
    /// Loads older messages when there is nothing else to do.
    Fill(String),
    SetFlag { path: String, uids: Vec<u32>, flag: Flag, on: bool },
    Move { path: String, uids: Vec<u32>, to: String },
    /// Move to the Trash, or remove for good when already there.
    Delete { path: String, uids: Vec<u32> },
    Archive { path: String, uids: Vec<u32> },
    /// Puts messages from this computer back into the inbox: their numbers here and their content.
    Restore(Vec<(u32, Envelope, Arc<Vec<u8>>)>),
    Counts,
    /// Applies these filters to a folder, or only to some of its messages.
    RunFilters { path: String, uids: Option<Vec<u32>>, filters: Vec<Filter> },
    /// Applies the periodic filters to the inbox.
    Periodic,
    Send { ticket: u32, mail: Box<Outgoing> },
    SaveDraft { ticket: u32, mail: Box<Outgoing> },
}

#[derive(Clone, Debug)]
pub enum Event {
    State(State),
    Folders(Vec<Folder>),
    Unread { path: String, unread: u32 },
    List { path: String, mails: Arc<Vec<Envelope>>, more: bool },
    /// `partial` is the beginning of a large message, the whole one follows.
    Body { path: String, uid: u32, raw: Arc<Vec<u8>>, partial: bool },
    /// A message could not be loaded.
    Unreadable { path: String, uid: u32, error: String },
    /// New unread mail in the inbox.
    Arrived(Vec<Envelope>),
    /// The filters handled mail: how many messages went to which folder, and how many were
    /// changed but stayed. `asked` tells an answer to [`Cmd::RunFilters`] from the rest.
    Sorted { moved: Vec<(String, usize)>, kept: usize, asked: bool },
    /// The local folders got or lost messages.
    Local,
    /// A line for the filter log.
    Log(String),
    /// A sent mail or saved draft is done. The note is something the user should still know.
    Done { ticket: u32, note: Option<String> },
    /// A sent mail or saved draft failed, the composer must stay open.
    Undone { ticket: u32, error: String },
    Failed(String),
}
