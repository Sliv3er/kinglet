//! Windows notifications for new mail.

use crate::model::Envelope;
use std::sync::Once;
use tauri_winrt_notification::Toast;

const ID: &str = "Kinglet";

/// Windows shows the name and icon registered here above each notification.
fn register() -> windows_registry::Result<()> {
    let key = windows_registry::CURRENT_USER.create(format!("Software\\Classes\\AppUserModelId\\{ID}"))?;
    key.set_string("DisplayName", "Kinglet")?;
    let icon = crate::config::dir().join("kinglet.png");
    if !icon.exists() {
        let _ = std::fs::create_dir_all(crate::config::dir());
        let _ = std::fs::write(&icon, include_bytes!("../assets/kinglet.png"));
    }
    key.set_string("IconUri", icon.to_string_lossy().as_ref())
}

/// `clicked` runs on another thread when the user clicks the notification.
pub fn new_mail(account: &str, mails: &[Envelope], clicked: impl Fn() + Send + 'static) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| drop(register()));
    let (title, line1, line2) = text(account, mails);
    let _ = Toast::new(ID)
        .title(&title)
        .text1(&line1)
        .text2(&line2)
        .on_activated(move |_| {
            clicked();
            Ok(())
        })
        .show();
}

fn text(account: &str, mails: &[Envelope]) -> (String, String, String) {
    match mails {
        [m] => (m.from.short().to_string(), subject(m).to_string(), account.to_string()),
        _ => {
            let mut names: Vec<&str> = Vec::new();
            for m in mails {
                if !names.contains(&m.from.short()) {
                    names.push(m.from.short());
                }
            }
            let more = names.len().saturating_sub(3);
            names.truncate(3);
            let mut from = names.join(", ");
            if more > 0 {
                from = format!("{from} and {more} more");
            }
            (format!("{} new messages", mails.len()), from, account.to_string())
        }
    }
}

pub fn subject(m: &Envelope) -> &str {
    if m.subject.is_empty() { "(no subject)" } else { &m.subject }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Address;

    #[test]
    fn wording() {
        let m = |n: &str| Envelope { from: Address { name: n.into(), email: "a@b".into() }, ..Default::default() };
        assert_eq!(text("x", &[m("Nour")]), ("Nour".into(), "(no subject)".into(), "x".into()));
        let many = [m("A"), m("B"), m("A"), m("C"), m("D")];
        assert_eq!(text("x", &many).0, "5 new messages");
        assert_eq!(text("x", &many).1, "A, B, C and 1 more");
    }
}
