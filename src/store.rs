//! What Kinglet keeps of an account on disk, so everything it has seen once opens at once:
//! the folders, the message lists and the messages themselves. One SQLite file per account. It
//! can always be thrown away, the mail itself is on the server.

use crate::model::{Envelope, Folder};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Changes when the tables do. A file of another version is started anew.
const VERSION: i32 = 1;
/// Messages above this are read from the server every time.
const LARGEST: usize = 25_000_000;
/// The oldest messages go when an account has more than this.
const ROOM: i64 = 500_000_000;

pub struct Store {
    write: Mutex<Connection>,
    /// The window reads through its own connection, so it never waits for a write.
    read: Mutex<Connection>,
}

pub struct Saved {
    pub validity: u32,
    pub more: bool,
    pub mails: BTreeMap<u32, Envelope>,
}

fn dir() -> PathBuf {
    match (std::env::var_os("KINGLET_DATA"), std::env::var_os("LOCALAPPDATA")) {
        (None, Some(local)) => PathBuf::from(local).join("Kinglet"),
        _ => crate::config::dir(),
    }
    .join("mail")
}

fn file(id: &str) -> PathBuf {
    dir().join(format!("{id}.db"))
}

fn lock(c: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    c.lock().unwrap_or_else(|e| e.into_inner())
}

impl Store {
    /// None when the disk refuses. Kinglet then works without it, only slower.
    pub fn open(id: &str) -> Option<Arc<Store>> {
        std::fs::create_dir_all(dir()).ok()?;
        Store::load(id).or_else(|_| {
            remove(id);
            Store::load(id)
        })
        .ok()
        .map(Arc::new)
    }

    fn load(id: &str) -> Result<Store> {
        let connect = || -> Result<Connection> {
            let c = Connection::open(file(id))?;
            c.busy_timeout(std::time::Duration::from_secs(5))?;
            c.pragma_update(None, "journal_mode", "WAL")?;
            c.pragma_update(None, "synchronous", "NORMAL")?;
            c.pragma_update(None, "cache_size", -4000)?;
            Ok(c)
        };
        let write = connect()?;
        let version: i32 = write.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != VERSION {
            write.execute_batch(&format!(
                "BEGIN;
                 DROP TABLE IF EXISTS note; DROP TABLE IF EXISTS list; DROP TABLE IF EXISTS mail; DROP TABLE IF EXISTS body;
                 CREATE TABLE note(name TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE list(path TEXT PRIMARY KEY, validity INTEGER NOT NULL, more INTEGER NOT NULL);
                 CREATE TABLE mail(path TEXT NOT NULL, uid INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(path, uid)) WITHOUT ROWID;
                 CREATE TABLE body(path TEXT NOT NULL, uid INTEGER NOT NULL, size INTEGER NOT NULL, raw BLOB NOT NULL, UNIQUE(path, uid));
                 PRAGMA user_version = {VERSION};
                 COMMIT;"
            ))?;
        }
        let store = Store { write: Mutex::new(write), read: Mutex::new(connect()?) };
        store.trim()?;
        Ok(store)
    }

    /// Keeps the newest messages within the room.
    fn trim(&self) -> Result<()> {
        let c = lock(&self.write);
        let used: i64 = c.query_row("SELECT coalesce(sum(size), 0) FROM body", [], |r| r.get(0))?;
        if used > ROOM {
            c.execute(
                "DELETE FROM body WHERE rowid IN (SELECT rowid FROM (SELECT rowid, sum(size) OVER (ORDER BY rowid DESC) AS s FROM body) WHERE s > ?1)",
                [ROOM * 8 / 10],
            )?;
        }
        Ok(())
    }

    pub fn note<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let c = lock(&self.read);
        let text: String = c.prepare_cached("SELECT value FROM note WHERE name = ?1").ok()?.query_row([name], |r| r.get(0)).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn set_note<T: Serialize + ?Sized>(&self, name: &str, value: &T) {
        let Ok(text) = serde_json::to_string(value) else { return };
        let _ = lock(&self.write).execute("INSERT OR REPLACE INTO note VALUES (?1, ?2)", params![name, text]);
    }

    pub fn folders(&self) -> Vec<Folder> {
        self.note("folders").unwrap_or_default()
    }

    pub fn list(&self, path: &str) -> Option<Saved> {
        let c = lock(&self.read);
        let read = || -> rusqlite::Result<Option<Saved>> {
            // Both questions see the same state, whatever is written meanwhile.
            let t = c.unchecked_transaction()?;
            let head = t
                .prepare_cached("SELECT validity, more FROM list WHERE path = ?1")?
                .query_row([path], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let Some((validity, more)) = head else { return Ok(None) };
            let mut q = t.prepare_cached("SELECT data FROM mail WHERE path = ?1")?;
            let rows = q.query_map([path], |r| r.get::<_, String>(0))?;
            let mut mails = BTreeMap::new();
            for text in rows {
                if let Ok(e) = serde_json::from_str::<Envelope>(&text?) {
                    mails.insert(e.uid, e);
                }
            }
            Ok(Some(Saved { validity, more, mails }))
        };
        read().ok().flatten()
    }

    /// Writes the messages that changed. `whole` replaces everything known of the folder.
    pub fn save_list(&self, path: &str, validity: u32, more: bool, changed: &[&Envelope], gone: &[u32], whole: bool) {
        let c = lock(&self.write);
        let write = || -> Result<()> {
            let t = c.unchecked_transaction()?;
            if whole {
                t.execute("DELETE FROM mail WHERE path = ?1", [path])?;
                let before: Option<u32> = t.query_row("SELECT validity FROM list WHERE path = ?1", [path], |r| r.get(0)).optional()?;
                if before != Some(validity) {
                    // The server gave the numbers to other messages.
                    t.execute("DELETE FROM body WHERE path = ?1", [path])?;
                }
            }
            t.execute("INSERT OR REPLACE INTO list VALUES (?1, ?2, ?3)", params![path, validity, more])?;
            {
                let mut put = t.prepare_cached("INSERT OR REPLACE INTO mail VALUES (?1, ?2, ?3)")?;
                for e in changed {
                    put.execute(params![path, e.uid, serde_json::to_string(e)?])?;
                }
                let mut drop_mail = t.prepare_cached("DELETE FROM mail WHERE path = ?1 AND uid = ?2")?;
                let mut drop_body = t.prepare_cached("DELETE FROM body WHERE path = ?1 AND uid = ?2")?;
                for uid in gone {
                    drop_mail.execute(params![path, uid])?;
                    drop_body.execute(params![path, uid])?;
                }
            }
            Ok(t.commit()?)
        };
        let _ = write();
    }

    pub fn has_list(&self, path: &str) -> bool {
        let c = lock(&self.read);
        c.query_row("SELECT 1 FROM list WHERE path = ?1", [path], |_| Ok(())).is_ok()
    }

    pub fn body(&self, path: &str, uid: u32) -> Option<Vec<u8>> {
        let c = lock(&self.read);
        c.prepare_cached("SELECT raw FROM body WHERE path = ?1 AND uid = ?2").ok()?.query_row(params![path, uid], |r| r.get(0)).ok()
    }

    pub fn bodies(&self, path: &str) -> HashSet<u32> {
        let c = lock(&self.read);
        let read = || -> rusqlite::Result<HashSet<u32>> {
            c.prepare_cached("SELECT uid FROM body WHERE path = ?1")?.query_map([path], |r| r.get(0))?.collect()
        };
        read().unwrap_or_default()
    }

    /// `validity` tells whether the numbers still mean the same messages.
    pub fn save_bodies(&self, path: &str, validity: u32, bodies: &[(u32, &[u8])]) {
        let c = lock(&self.write);
        let write = || -> rusqlite::Result<()> {
            let t = c.unchecked_transaction()?;
            let known: Option<u32> = t.query_row("SELECT validity FROM list WHERE path = ?1", [path], |r| r.get(0)).optional()?;
            if known != Some(validity) {
                return Ok(());
            }
            for (uid, raw) in bodies.iter().filter(|(_, raw)| raw.len() <= LARGEST) {
                t.prepare_cached("INSERT OR REPLACE INTO body VALUES (?1, ?2, ?3, ?4)")?.execute(params![path, uid, raw.len() as i64, raw])?;
            }
            t.commit()
        };
        let _ = write();
    }
}

fn remove(id: &str) -> bool {
    let gone = |p: PathBuf| !p.exists() || std::fs::remove_file(p).is_ok();
    ["db-wal", "db-shm", "db"].iter().all(|e| gone(file(id).with_extension(e)))
}

/// Deletes everything kept of an account. Its connections may take a moment to let go of the file.
pub fn forget(id: String) {
    std::thread::spawn(move || {
        for _ in 0..50 {
            if remove(&id) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    });
}

/// Deletes what is left of accounts that are gone.
pub fn tidy(accounts: &[String]) {
    let Ok(files) = std::fs::read_dir(dir()) else { return };
    for f in files.flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if !accounts.iter().any(|a| name.starts_with(&format!("{a}.db"))) && name.contains(".db") {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_and_forgets() {
        let id = format!("test-{}", crate::config::random_hex(6));
        let s = Store::open(&id).unwrap();
        let mail = |uid| Envelope { uid, subject: format!("n° {uid}"), size: 9, ..Default::default() };
        assert!(s.list("INBOX").is_none() && s.folders().is_empty());
        let (a, b) = (mail(1), mail(2));
        s.save_list("INBOX", 7, true, &[&a, &b], &[], true);
        s.save_bodies("INBOX", 7, &[(1, b"one"), (2, b"two")]);
        s.save_bodies("INBOX", 8, &[(3, b"three")]);
        assert_eq!(s.bodies("INBOX"), HashSet::from([1, 2]), "numbers of another validity are ignored");
        s.save_list("INBOX", 7, false, &[], &[1], false);
        let l = s.list("INBOX").unwrap();
        assert_eq!((l.validity, l.more, l.mails.into_values().collect::<Vec<_>>()), (7, false, vec![b]));
        assert_eq!((s.body("INBOX", 1), s.body("INBOX", 2)), (None, Some(b"two".to_vec())));
        drop(s);
        // Still there after a restart, gone when the server starts to count anew.
        let s = Store::open(&id).unwrap();
        assert!(s.has_list("INBOX") && s.body("INBOX", 2).is_some());
        s.save_list("INBOX", 9, false, &[&a], &[], true);
        assert!(s.bodies("INBOX").is_empty());
        drop(s);
        // A damaged file is replaced.
        std::fs::write(file(&id), b"not a database, only some text that is long enough to be read as one").unwrap();
        assert!(Store::open(&id).unwrap().list("INBOX").is_none());
        assert!(remove(&id) && !file(&id).exists());
    }
}
