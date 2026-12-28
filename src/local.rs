//! Local Folders: mail that exists only on this computer, today a Trash. Unlike the copies in
//! `store`, nothing here can be loaded again, so this file is never thrown away or tidied up.

use crate::model::{Envelope, Flag, Folder, Kind};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;

/// Stands for an account in the window.
pub const ID: &str = "local";
/// Stands for a folder wherever one can be chosen. No server has a folder of this name.
pub const TRASH: &str = "kinglet-local:Trash";
pub const LABEL: &str = "the Trash on this PC";

pub fn folders() -> Vec<Folder> {
    vec![Folder { path: TRASH.into(), label: "Trash (corbeille)".into(), depth: 0, kind: Kind::Trash, selectable: true, unread: 0 }]
}

fn file() -> PathBuf {
    match (std::env::var_os("KINGLET_DATA"), std::env::var_os("LOCALAPPDATA")) {
        (None, Some(local)) => PathBuf::from(local).join("Kinglet"),
        _ => crate::config::dir(),
    }
    .join("local-folders.db")
}

fn open() -> Result<Connection> {
    let file = file();
    let work = || -> Result<Connection> {
        std::fs::create_dir_all(file.parent().context("no folder")?)?;
        let c = Connection::open(&file)?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        // Every message is safely on the disk before the server is told to delete it.
        c.pragma_update(None, "journal_mode", "WAL")?;
        c.pragma_update(None, "synchronous", "FULL")?;
        // The key names the message on the server, so one that is brought twice after a lost
        // connection is kept once.
        c.execute_batch(
            "CREATE TABLE IF NOT EXISTS mail(id INTEGER PRIMARY KEY AUTOINCREMENT, source TEXT NOT NULL UNIQUE, data TEXT NOT NULL, raw BLOB NOT NULL);",
        )?;
        Ok(c)
    };
    work().with_context(|| format!("The local folders cannot be opened ({})", file.display()))
}

/// Keeps messages and only returns without an error once every one can be read back.
pub fn keep(mails: &[(String, Envelope, Vec<u8>)]) -> Result<()> {
    let c = open()?;
    let t = c.unchecked_transaction()?;
    for (source, envelope, raw) in mails {
        ensure!(!raw.is_empty(), "a message came without its content");
        t.execute("INSERT OR IGNORE INTO mail(source, data, raw) VALUES (?1, ?2, ?3)", params![source, serde_json::to_string(envelope)?, raw])?;
    }
    t.commit()?;
    for (source, _, raw) in mails {
        let size: Option<i64> = c.query_row("SELECT length(raw) FROM mail WHERE source = ?1", [source], |r| r.get(0)).optional()?;
        ensure!(size == Some(raw.len() as i64), "a message was not written completely");
    }
    Ok(())
}

pub fn list() -> Result<Vec<Envelope>> {
    let c = open()?;
    let mut q = c.prepare("SELECT id, data FROM mail")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, u32>(0)?, r.get::<_, String>(1)?)))?;
    let mut mails = Vec::new();
    for row in rows {
        let (id, data) = row?;
        mails.push(Envelope { uid: id, ..serde_json::from_str(&data).unwrap_or_default() });
    }
    mails.sort_by_key(|m| std::cmp::Reverse((m.date, m.uid)));
    Ok(mails)
}

pub fn body(id: u32) -> Option<Vec<u8>> {
    open().ok()?.query_row("SELECT raw FROM mail WHERE id = ?1", [id], |r| r.get(0)).ok()
}

pub fn flag(ids: &[u32], flag: Flag, on: bool) -> Result<()> {
    let c = open()?;
    let t = c.unchecked_transaction()?;
    for id in ids {
        let data: Option<String> = t.query_row("SELECT data FROM mail WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        let Some(mut e) = data.and_then(|d| serde_json::from_str::<Envelope>(&d).ok()) else { continue };
        match flag {
            Flag::Seen => e.seen = on,
            Flag::Flagged => e.flagged = on,
            Flag::Answered => e.answered = on,
        }
        t.execute("UPDATE mail SET data = ?2 WHERE id = ?1", params![id, serde_json::to_string(&e)?])?;
    }
    Ok(t.commit()?)
}

pub fn remove(ids: &[u32]) -> Result<()> {
    let c = open()?;
    let t = c.unchecked_transaction()?;
    for id in ids {
        t.execute("DELETE FROM mail WHERE id = ?1", [id])?;
    }
    Ok(t.commit()?)
}
