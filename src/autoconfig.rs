//! Server settings from an address. Like Thunderbird: Mozilla's provider database, the settings
//! the domain publishes itself, and the provider behind its mail records. What is left are the
//! usual names, tried with a real connection. Only the domain leaves this computer, never the
//! full address.

use crate::model::{Security, Server};
use crate::net;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use quick_xml::events::Event;
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sure {
    /// From the provider, or from a list that names it.
    Known,
    /// A mail server of the user's own domain that answered, with a valid certificate.
    Answered,
    /// A server of someone else that answered. The user decides whether it is theirs.
    Foreign,
    /// Only a name that would be usual. Nothing answered there.
    Guess,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub imap: Server,
    pub smtp: Server,
    pub user: String,
    pub sure: Sure,
    /// The provider only takes a sign-in through its web page, which Kinglet does not have.
    pub web_only: bool,
}

/// 1&1 and IONOS, today one company. Their customers use domains of their own, which only the
/// mail records give away, and Mozilla's database knows just the oldest of these names.
const IONOS: [(&str, &[&str]); 7] = [
    ("de", &["ionos.de", "1und1.de", "1and1.de", "kundenserver.de", "schlund.de", "ionos.at", "1and1.at", "1und1.at"]),
    ("com", &["ionos.com", "1and1.com", "perfora.net", "ionos.ca", "1and1.ca"]),
    ("co.uk", &["ionos.co.uk", "1and1.co.uk"]),
    ("fr", &["ionos.fr", "1and1.fr"]),
    ("es", &["ionos.es", "1and1.es"]),
    ("it", &["ionos.it", "1and1.it"]),
    ("mx", &["ionos.mx", "1and1.mx"]),
];

/// The provider of a mail server or of an address at the provider itself.
fn ionos(host: &str, email: &str) -> Option<Found> {
    let below = |d: &&str| host == *d || host.strip_suffix(*d).is_some_and(|h| h.ends_with('.'));
    let (country, _) = IONOS.iter().find(|(_, names)| names.iter().any(|n| below(&n)))?;
    Some(Found {
        imap: Server::new(&format!("imap.ionos.{country}"), 993, Security::Tls),
        smtp: Server::new(&format!("smtp.ionos.{country}"), 465, Security::Tls),
        user: email.into(),
        sure: Sure::Known,
        web_only: false,
    })
}

pub async fn lookup(email: &str) -> Option<Found> {
    let (_, domain) = email.rsplit_once('@')?;
    let domain = domain.trim().to_ascii_lowercase();
    if domain.is_empty() || !domain.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c)) {
        return None;
    }
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .tls_config(tls)
        .build()
        .into();
    let ask = {
        let email = email.to_string();
        move |url: String| {
            let xml = agent.get(&url).call().ok().and_then(|mut r| r.body_mut().read_to_string().ok())?;
            parse(&xml, &email)
        }
    };
    let database = |domain: &str| format!("https://autoconfig.thunderbird.net/v1.1/{domain}");
    // Everything starts at once and the most trusted answer wins.
    let (a, d) = (ask.clone(), database(&domain));
    let listed = spawn_blocking(move || a(d));
    let d = domain.clone();
    let record = spawn_blocking(move || mail_server(&d));
    let own = [
        format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
    ]
    .map(|url| {
        let a = ask.clone();
        spawn_blocking(move || a(url))
    });
    let own = async {
        for t in own {
            if let Ok(Some(f)) = t.await {
                return Some(f);
            }
        }
        None
    };
    tokio::pin!(own);
    let record = timeout(Duration::from_secs(5), record).await.ok().and_then(|r| r.ok()).flatten();
    if let Some(f) = ionos(&domain, email).or_else(|| ionos(record.as_deref()?, email)) {
        return Some(f);
    }
    if let Ok(Some(f)) = listed.await {
        return Some(f);
    }
    let behind = async {
        let parents = record.as_deref().map(parents).unwrap_or_default();
        let tries: Vec<_> = parents
            .iter()
            .map(|p| {
                let (a, d) = (ask.clone(), database(p));
                spawn_blocking(move || a(d))
            })
            .collect();
        for t in tries {
            if let Ok(Some(f)) = t.await {
                return Some(f);
            }
        }
        None
    };
    // What the domain says itself counts more, but a web server that hangs must not hold it up.
    const GRACE: Duration = Duration::from_millis(1500);
    let search = async {
        // Not started at once: most addresses have been found by now.
        self::search(email, &domain, record.as_deref()).await
    };
    let (behind, found) = {
        tokio::pin!(behind, search);
        tokio::select! {
            b = &mut behind => match b {
                Some(b) => (Some(b), None),
                None => (None, Some(search.await)),
            },
            f = &mut search => (behind.await, Some(f)),
        }
    };
    if let Some(f) = timeout(GRACE, &mut own).await.ok().flatten() {
        return Some(f);
    }
    behind.or(found)
}

/// The domains a mail server can belong to: aspmx.l.google.com, l.google.com, google.com.
fn parents(host: &str) -> Vec<String> {
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    let all = (0..labels.len().saturating_sub(1)).map(|i| labels[i..].join("."));
    // Not co.uk and the like, which belong to nobody.
    let public = |d: &str| {
        d.split_once('.').is_some_and(|(a, b)| b.len() == 2 && !b.contains('.') && matches!(a, "co" | "com" | "net" | "org" | "ac" | "gov" | "edu" | "or" | "ne"))
    };
    all.filter(|d| !public(d)).collect()
}

/// The first server that receives the mail of a domain, from its MX records.
fn mail_server(domain: &str) -> Option<String> {
    use windows_sys::Win32::NetworkManagement::Dns::*;
    let name: Vec<u16> = domain.encode_utf16().chain([0]).collect();
    let mut first = std::ptr::null_mut();
    // Safety: the name ends with a zero. The answer is a chain of records that Windows owns, it
    // is only read before the matching DnsFree.
    unsafe {
        if DnsQuery_W(name.as_ptr(), DNS_TYPE_MX, DNS_QUERY_STANDARD, std::ptr::null_mut(), &mut first, std::ptr::null_mut()) != 0 {
            return None;
        }
        let mut best: Option<(u16, String)> = None;
        let mut next = first as *const DNS_RECORDW;
        while let Some(r) = next.as_ref() {
            if r.wType == DNS_TYPE_MX && !r.Data.MX.pNameExchange.is_null() {
                let (host, rank) = (r.Data.MX.pNameExchange, r.Data.MX.wPreference);
                let length = (0..256).take_while(|i| *host.add(*i) != 0).count();
                let host = String::from_utf16_lossy(std::slice::from_raw_parts(host, length)).to_ascii_lowercase();
                if best.as_ref().is_none_or(|(b, _)| rank < *b) {
                    best = Some((rank, host));
                }
            }
            next = r.pNext;
        }
        DnsFree(first as _, DnsFreeRecordList);
        best.map(|(_, h)| h).filter(|h| h.contains('.') && h.chars().all(|c| c.is_ascii_alphanumeric() || "-.".contains(c)))
    }
}

/// Tries the usual names at the domain itself and at whoever receives its mail. Nothing but a
/// connection is sent.
async fn search(email: &str, domain: &str, record: Option<&str>) -> Found {
    let mut hosts: Vec<String> = [format!("imap.{domain}"), format!("mail.{domain}"), domain.to_string()].into();
    let mut send: Vec<String> = [format!("smtp.{domain}"), format!("mail.{domain}"), domain.to_string()].into();
    if let Some(r) = record {
        for p in parents(r) {
            hosts.extend([format!("imap.{p}"), format!("mail.{p}")]);
            send.extend([format!("smtp.{p}"), format!("mail.{p}")]);
        }
        hosts.push(r.trim_end_matches('.').into());
        send.push(r.trim_end_matches('.').into());
    }
    // The best name wins. The others get a moment once one has answered, names that lead nowhere
    // would take seconds.
    let first = async |hosts: &[String], ports: [(u16, Security); 2], receives: bool| -> Option<Server> {
        let all: Vec<Server> = ports.iter().flat_map(|(p, s)| hosts.iter().map(|h| Server::new(h, *p, *s))).collect();
        let mut tries: FuturesUnordered<_> = all.iter().enumerate().map(|(i, s)| async move { (i, net::greets(s, receives).await) }).collect();
        let mut best: Option<usize> = None;
        loop {
            let next = match best {
                None => tries.next().await,
                Some(0) => None,
                Some(_) => timeout(Duration::from_millis(700), tries.next()).await.ok().flatten(),
            };
            match next {
                Some((i, true)) => best = Some(best.map_or(i, |b| b.min(i))),
                Some(_) => {}
                None => return best.map(|i| all[i].clone()),
            }
        }
    };
    let (imap, smtp) = tokio::join!(
        first(&hosts, [(993, Security::Tls), (143, Security::StartTls)], true),
        first(&send, [(465, Security::Tls), (587, Security::StartTls)], false),
    );
    let mine = |s: &Server| s.host == domain || s.host.ends_with(&format!(".{domain}"));
    let sure = match (&imap, &smtp) {
        (Some(i), Some(s)) if mine(i) && mine(s) => Sure::Answered,
        (Some(_), _) => Sure::Foreign,
        _ => Sure::Guess,
    };
    // Providers use one name for both directions more often than not.
    let beside = imap.as_ref().map(|i| i.host.replacen("imap.", "smtp.", 1)).unwrap_or(format!("smtp.{domain}"));
    Found {
        imap: imap.unwrap_or_else(|| Server::new(&hosts[0], 993, Security::Tls)),
        smtp: smtp.unwrap_or_else(|| Server::new(&beside, 465, Security::Tls)),
        user: email.into(),
        sure,
        web_only: false,
    }
}

fn parse(xml: &str, email: &str) -> Option<Found> {
    let (local, domain) = email.rsplit_once('@')?;
    let fill = |s: &str| {
        s.replace("%EMAILADDRESS%", email).replace("%EMAILLOCALPART%", local).replace("%EMAILDOMAIN%", domain)
    };
    let mut reader = quick_xml::Reader::from_str(xml);
    let (mut inside, mut tag) = (String::new(), String::new());
    let (mut host, mut port, mut security, mut user) = (String::new(), 0u16, None, String::new());
    let (mut imap, mut smtp) = (None, None);
    // Whether the server takes a password, when the file says how to sign in.
    let (mut password, mut web, mut web_only) = (false, false, false);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                if name == "incomingServer" || name == "outgoingServer" {
                    let kind = e.try_get_attribute("type").ok()??;
                    inside = kind.value.to_string();
                    (host, port, security, user) = (String::new(), 0, None, String::new());
                    (password, web) = (false, false);
                }
                tag = name;
            }
            Event::Text(t) if !inside.is_empty() => {
                let text = t.trim().to_string();
                match tag.as_str() {
                    "hostname" => host = fill(&text),
                    "port" => port = text.parse().unwrap_or(0),
                    "username" => user = fill(&text),
                    "authentication" => {
                        web |= text == "OAuth2";
                        password |= text != "OAuth2";
                    }
                    "socketType" => {
                        security = match text.as_str() {
                            "SSL" => Some(Security::Tls),
                            "STARTTLS" => Some(Security::StartTls),
                            _ => None,
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                tag.clear();
                if matches!(e.name().as_ref(), "incomingServer" | "outgoingServer") {
                    if let (Some(s), false, true) = (security, host.is_empty(), port > 0) {
                        let server = Server::new(&host, port, s);
                        match inside.as_str() {
                            "imap" if imap.is_none() => {
                                imap = Some((server, user.clone()));
                                web_only = web && !password;
                            }
                            "smtp" if smtp.is_none() => smtp = Some(server),
                            _ => {}
                        }
                    }
                    inside.clear();
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let (imap, user) = imap?;
    let user = if user.is_empty() { email.into() } else { user };
    Some(Found { imap, smtp: smtp?, user, sure: Sure::Known, web_only })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_file() {
        let xml = r#"<clientConfig><emailProvider id="x">
          <incomingServer type="pop3"><hostname>pop.x.tn</hostname><port>995</port><socketType>SSL</socketType></incomingServer>
          <incomingServer type="imap"><hostname>plain.x.tn</hostname><port>143</port><socketType>plain</socketType></incomingServer>
          <incomingServer type="imap"><hostname>imap.%EMAILDOMAIN%</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username></incomingServer>
          <outgoingServer type="smtp"><hostname>smtp.x.tn</hostname><port>587</port><socketType>STARTTLS</socketType></outgoingServer>
        </emailProvider></clientConfig>"#;
        let f = parse(xml, "sara@x.tn").unwrap();
        assert_eq!(f.imap, Server::new("imap.x.tn", 993, Security::Tls));
        assert_eq!(f.smtp, Server::new("smtp.x.tn", 587, Security::StartTls));
        assert_eq!(f.user, "sara");
        assert!(!f.web_only);
        let sign_in = |how: &str| parse(&xml.replace("<username>", &format!("{how}<username>")), "sara@x.tn").unwrap().web_only;
        assert!(sign_in("<authentication>OAuth2</authentication>"));
        assert!(!sign_in("<authentication>OAuth2</authentication><authentication>password-cleartext</authentication>"));
    }

    #[test]
    fn provider_of_a_mail_server() {
        assert_eq!(parents("aspmx.l.google.com."), ["aspmx.l.google.com", "l.google.com", "google.com"]);
        assert_eq!(parents("mx.a.co.uk"), ["mx.a.co.uk", "a.co.uk"]);
        assert!(parents("localhost").is_empty());
    }

    #[test]
    fn customers_of_1und1() {
        for (record, imap) in [
            ("mx00.ionos.de", "imap.ionos.de"),
            ("mx01.kundenserver.de", "imap.ionos.de"),
            ("mx00.1and1.co.uk", "imap.ionos.co.uk"),
            ("mx01.1and1.com", "imap.ionos.com"),
            ("mx00.ionos.fr", "imap.ionos.fr"),
        ] {
            let f = ionos(record, "info@my-shop.example").unwrap();
            assert_eq!((f.imap.host.as_str(), f.user.as_str()), (imap, "info@my-shop.example"));
        }
        assert!(ionos("mx.notionos.de", "a@b.c").is_none() && ionos("ionos.de.evil.example", "a@b.c").is_none());
    }
}
