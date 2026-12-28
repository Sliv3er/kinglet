//! Builds outgoing messages and hands them to the SMTP server.

use crate::config::random_hex;
use crate::model::{Account, Outgoing, Security, Server};
use crate::net;
use anyhow::{Context, Result, anyhow, bail};
use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, Mailboxes, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use std::time::Duration;
use tokio::time::timeout;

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

/// Finds the address that answers first, lettre would try them one after the other.
async fn transport(server: &Server, sign_in: Option<Credentials>) -> Result<Transport> {
    server.check()?;
    let address = net::dial(&server.host, server.port).await?.peer_addr()?.ip().to_string();
    let tls = || TlsParameters::new(server.host.clone()).map_err(|e| anyhow!("{}: {e}", server.host));
    let tls = match server.security {
        Security::Tls => Tls::Wrapper(tls()?),
        Security::StartTls => Tls::Required(tls()?),
        Security::None => Tls::None,
    };
    let mut b = Transport::builder_dangerous(address).tls(tls).port(server.port).timeout(Some(Duration::from_secs(60)));
    if let Some(c) = sign_in {
        b = b.credentials(c);
    }
    Ok(b.build())
}

fn credentials(account: &Account, password: &str) -> Option<Credentials> {
    Some(Credentials::new(account.user.clone(), password.into()))
}

/// Connects and says hello, without a name or password.
#[cfg(test)]
pub async fn hello(server: &Server) -> Result<bool> {
    transport(server, None).await?.test_connection().await.map_err(|e| explain(server, e))
}

pub async fn send(account: &Account, password: &str, message: Message) -> Result<()> {
    let t = transport(&account.smtp, credentials(account, password)).await?;
    t.send(message).await.map_err(|e| explain(&account.smtp, e))?;
    Ok(())
}

/// Signs in without sending anything. Some networks block one of the two ports for sending, then
/// the other one is taken.
pub async fn settle(account: &Account, password: &str) -> Result<Server> {
    let test = async |server: &Server| -> Result<()> {
        let t = transport(server, credentials(account, password)).await?;
        match timeout(Duration::from_secs(20), t.test_connection()).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => bail!("{} did not answer as an SMTP server", server.host),
            Ok(Err(e)) => Err(explain(server, e)),
            Err(_) => bail!("{} stopped answering", server.host),
        }
    };
    let first = &account.smtp;
    let Err(e) = test(first).await else { return Ok(first.clone()) };
    let other = match (first.port, first.security) {
        (465, Security::Tls) => Server::new(&first.host, 587, Security::StartTls),
        (587, Security::StartTls) => Server::new(&first.host, 465, Security::Tls),
        _ => return Err(e),
    };
    if format!("{e:#}").contains("refused the password") {
        return Err(e);
    }
    test(&other).await.map(|()| other).map_err(|_| e)
}

fn explain(server: &Server, e: lettre::transport::smtp::Error) -> anyhow::Error {
    let host = &server.host;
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
