//! Accounts live in `accounts.json`. Passwords live in Windows Credential Manager, never in the file.

use crate::filters::Filter;
use crate::model::Account;
use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::path::PathBuf;

const SERVICE: &str = "Kinglet";

/// `%APPDATA%\Kinglet`, or the folder in KINGLET_DATA.
pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("KINGLET_DATA") {
        return d.into();
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Kinglet")
}

pub fn load() -> Result<Vec<Account>> {
    read("accounts.json")
}

pub fn save(accounts: &[Account]) -> Result<()> {
    write("accounts.json", accounts)
}

pub fn load_filters() -> Result<Vec<Filter>> {
    read("filters.json")
}

pub fn save_filters(filters: &[Filter]) -> Result<()> {
    write("filters.json", filters)
}

/// How far the filters went through the inbox of an account: its validity and the last message.
/// Kept between runs, so mail that came while the program was closed is filtered too.
pub fn mark(id: &str) -> Option<(u32, u32)> {
    read::<Vec<_>>(&format!("inbox-{id}.json")).ok()?.first().copied()
}

pub fn set_mark(id: &str, mark: (u32, u32)) -> Result<()> {
    write(&format!("inbox-{id}.json"), &[mark])
}

pub fn forget_mark(id: &str) {
    let _ = std::fs::remove_file(dir().join(format!("inbox-{id}.json")));
}

fn read<T: DeserializeOwned + Default>(name: &str) -> Result<T> {
    let file = dir().join(name);
    match std::fs::read(&file) {
        Ok(data) => serde_json::from_slice(&data).with_context(|| format!("{} cannot be read", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e).with_context(|| format!("{} cannot be read", file.display())),
    }
}

fn write<T: Serialize + ?Sized>(name: &str, data: &T) -> Result<()> {
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    // Written beside the old file first, so a crash cannot leave half a file.
    let new = dir.join(format!("{name}.new"));
    std::fs::write(&new, serde_json::to_vec_pretty(data)?)?;
    std::fs::rename(&new, dir.join(name))?;
    Ok(())
}

pub fn password(id: &str) -> Result<String> {
    keyring::Entry::new(SERVICE, id)?.get_password().context("No password is stored for this account")
}

pub fn set_password(id: &str, password: &str) -> Result<()> {
    keyring::Entry::new(SERVICE, id)?.set_password(password).context("Windows refused to store the password")
}

pub fn forget_password(id: &str) {
    if let Ok(e) = keyring::Entry::new(SERVICE, id) {
        let _ = e.delete_credential();
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("Windows random numbers");
    b.iter().map(|b| format!("{b:02x}")).collect()
}
