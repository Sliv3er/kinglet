//! Builds outgoing messages and hands them to the SMTP server.

use crate::config::random_hex;
use crate::model::{Account, Outgoing, Security};
use anyhow::{Context, Result, anyhow, bail};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, Mailboxes, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::time::Duration;

type Transport = AsyncSmtpTransport<Tokio1Executor>;

pub fn recipients(field: &str, text: &str) -> Result<Mailboxes> {
    // People separate addresses with semicolons too, and leave a comma at the end.
    let mut parts = Vec::new();
    let (mut part, mut quoted) = (String::new(), false);
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                part.push(c);
            }
            ',' | ';' | '\n' if !quoted => parts.push(std::mem::take(&mut part)),
            c => part.push(c),
        }
    }
    parts.push(part);
    let mut all = Mailboxes::new();
    for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        all.push(p.parse::<Mailbox>().map_err(|_| anyhow!("\"{p}\" in {field} is not a valid address"))?);
    }
    Ok(all)
}

/// `for_draft` keeps the Bcc line and accepts a message without recipients.
pub fn build(account: &Account, mail: &Outgoing, for_draft: bool) -> Result<Message> {
    let address = account.email.parse().with_context(|| format!("{} is not a valid address", account.email))?;
    let name = Some(account.name.trim().to_string()).filter(|n| !n.is_empty());
    let from = Mailbox::new(name, address);
    // lettre would put the name of this computer in the identifier.
    let domain = account.email.rsplit('@').next().unwrap_or("localhost");
    let mut b = Message::builder()
        .from(from.clone())
        .message_id(Some(format!("<{}@{domain}>", random_hex(16))))
        .date_now()
        .subject(mail.subject.trim());
    let mut count = 0;
    for (field, text) in [("To", &mail.to), ("Cc", &mail.cc), ("Bcc", &mail.bcc)] {
        let list = match recipients(field, text) {
            Ok(l) => l,
            // A half-typed address must not prevent saving a draft.
            Err(_) if for_draft => continue,
            Err(e) => return Err(e),
        };
        for m in list {
            count += 1;
            b = match field {
                "To" => b.to(m),
                "Cc" => b.cc(m),
                _ => b.bcc(m),
            };
        }
    }
    if for_draft {
        b = b.keep_bcc();
        if count == 0 {
            b = b.envelope(lettre::address::Envelope::new(Some(from.email.clone()), vec![from.email])?);
        }
    } else if count == 0 {
        bail!("Add at least one recipient");
    }
    let id = |s: &str| format!("<{}>", s.trim_matches(['<', '>']));
    if let Some(r) = &mail.in_reply_to {
        b = b.in_reply_to(id(r));
    }
    if !mail.references.is_empty() {
        b = b.references(mail.references.iter().map(|r| id(r)).collect::<Vec<_>>().join(" "));
    }
    let text = SinglePart::plain(mail.body.clone());
    if mail.files.is_empty() {
        return Ok(b.singlepart(text)?);
    }
    let mut parts = MultiPart::mixed().singlepart(text);
    for (name, data) in &mail.files {
        let kind = ContentType::parse(mime_type(name)).expect("known type");
        parts = parts.singlepart(Attachment::new(name.clone()).body(data.as_ref().clone(), kind));
    }
    Ok(b.multipart(parts)?)
}

fn mime_type(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "zip" => "application/zip",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

fn transport(account: &Account, password: &str) -> Result<Transport> {
    let s = &account.smtp;
    s.check()?;
    let b = match s.security {
        Security::Tls => Transport::relay(&s.host)?,
        Security::StartTls => Transport::starttls_relay(&s.host)?,
        Security::None => Transport::builder_dangerous(&s.host),
    };
    Ok(b.port(s.port)
        .credentials(Credentials::new(account.user.clone(), password.into()))
        .timeout(Some(Duration::from_secs(60)))
        .build())
}

pub async fn send(account: &Account, password: &str, message: Message) -> Result<()> {
    transport(account, password)?.send(message).await.map_err(|e| explain(account, e))?;
    Ok(())
}

/// Signs in without sending anything.
pub async fn test(account: &Account, password: &str) -> Result<()> {
    let ok = transport(account, password)?.test_connection().await.map_err(|e| explain(account, e))?;
    if !ok {
        bail!("{} did not answer as an SMTP server", account.smtp.host);
    }
    Ok(())
}

fn explain(account: &Account, e: lettre::transport::smtp::Error) -> anyhow::Error {
    let host = &account.smtp.host;
    let mut detail = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        let s_text = s.to_string();
        if !detail.contains(&s_text) {
            detail = format!("{detail}: {s_text}");
        }
        source = s.source();
    }
    match e.status().map(|c| c.to_string()) {
        Some(c) if c == "535" || c == "534" => anyhow!("{host} refused the password. {detail}"),
        _ => anyhow!("{host}: {detail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Server;
    use std::sync::Arc;

    fn account() -> Account {
        Account {
            id: "a".into(),
            name: "Sara Mansour".into(),
            email: "sara@example.test".into(),
            user: "sara".into(),
            imap: Server::new("127.0.0.1", 1143, Security::None),
            smtp: Server::new("127.0.0.1", 1025, Security::None),
        }
    }

    #[test]
    fn recipient_lists() {
        let n = |s: &str| recipients("To", s).map(|m| m.iter().map(|m| m.email.to_string()).collect::<Vec<_>>());
        assert_eq!(n("a@x.tn; b@x.tn,").unwrap(), ["a@x.tn", "b@x.tn"]);
        assert_eq!(n("Élodie Mercier <e@x.tn>, \"Doe, John\" <j@x.tn>").unwrap(), ["e@x.tn", "j@x.tn"]);
        assert!(n("a@x.tn, nobody").unwrap_err().to_string().contains("nobody"));
    }

    #[test]
    fn round_trip() {
        let mail = Outgoing {
            to: "Élodie <e@x.tn>".into(),
            bcc: "hidden@x.tn".into(),
            subject: "Réunion – jeudi".into(),
            body: "Bonjour,\nà jeudi.".into(),
            files: vec![("Reçu n° 4.pdf".into(), Arc::new(b"%PDF".to_vec()))],
            in_reply_to: Some("abc@x.tn".into()),
            references: vec!["1@x.tn".into(), "abc@x.tn".into()],
            ..Default::default()
        };
        let raw = build(&account(), &mail, false).unwrap().formatted();
        let text = String::from_utf8_lossy(&raw).to_lowercase();
        assert!(!text.contains("hidden@x.tn"), "Bcc must not reach the other recipients");
        let computer = std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase();
        assert!(computer.is_empty() || !text.contains(&computer));
        let m = crate::mime::parse(&raw);
        assert_eq!(m.subject, "Réunion – jeudi");
        assert_eq!(m.to[0].name, "Élodie");
        assert_eq!(m.text.trim(), "Bonjour,\nà jeudi.".replace('\n', "\r\n").replace("\r\n", if m.text.contains("\r\n") { "\r\n" } else { "\n" }));
        assert_eq!(m.attachments[0].name, "Reçu n° 4.pdf");
        assert_eq!(m.in_reply_to.as_deref(), Some("abc@x.tn"));
        assert_eq!(m.references, ["1@x.tn", "abc@x.tn"]);
        let draft = build(&account(), &Outgoing { bcc: "h@x.tn".into(), to: "half".into(), ..Default::default() }, true).unwrap();
        assert_eq!(crate::mime::parse(&draft.formatted()).bcc[0].email, "h@x.tn");
        assert!(build(&account(), &Outgoing::default(), false).is_err());
        assert!(build(&account(), &Outgoing::default(), true).is_ok());
    }
}
