//! Server settings from an address, found the way Thunderbird does it: Mozilla's provider
//! database, the settings the domain publishes itself, and the provider behind its mail records.
//! What is left is a guess, tried with a connection. Only the domain leaves this computer, never
//! the full address.

use crate::model::{Security, Server};
use quick_xml::events::Event;
use std::net::{TcpStream, ToSocketAddrs};
use std::thread;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub imap: Server,
    pub smtp: Server,
    pub user: String,
    /// False when the servers are only a guess from the domain name.
    pub known: bool,
    /// The provider only takes a sign-in through its web page, which Kinglet does not have.
    pub web_only: bool,
}

pub fn lookup(email: &str) -> Option<Found> {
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
    let ask = |url: String| {
        let xml = agent.get(&url).call().ok().and_then(|mut r| r.body_mut().read_to_string().ok())?;
        parse(&xml, email)
    };
    let database = |domain: &str| ask(format!("https://autoconfig.thunderbird.net/v1.1/{domain}"));
    if let Some(f) = database(&domain) {
        return Some(f);
    }
    // The others at once, the most trusted answer wins.
    thread::scope(|s| {
        let own = [
            format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
            format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        ]
        .map(|url| s.spawn(|| ask(url)));
        let provider = s.spawn(|| parents(&mail_server(&domain)?).iter().find_map(|d| database(d)));
        let guess = s.spawn(|| guess(email, &domain));
        own.into_iter()
            .find_map(|t| t.join().ok()?)
            .or_else(|| provider.join().ok()?)
            .or_else(|| guess.join().ok())
    })
}

/// The domains a mail server can belong to: aspmx.l.google.com, l.google.com, google.com.
fn parents(host: &str) -> Vec<String> {
    let labels: Vec<&str> = host.trim_end_matches('.').split('.').collect();
    (0..labels.len().saturating_sub(1)).map(|i| labels[i..].join(".")).collect()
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

/// The usual names and ports, the first that answers. Nothing is sent to them.
fn guess(email: &str, domain: &str) -> Found {
    let pick = |names: [&str; 3], ports: &[(u16, Security)]| {
        let all: Vec<Server> = ports
            .iter()
            .flat_map(|(port, security)| names.map(|n| Server::new(&format!("{n}{domain}"), *port, *security)))
            .collect();
        let open = thread::scope(|s| {
            let tries: Vec<_> = all.iter().map(|x| s.spawn(|| answers(&x.host, x.port))).collect();
            tries.into_iter().map(|t| t.join().unwrap_or(false)).position(|open| open)
        });
        all[open.unwrap_or(0)].clone()
    };
    Found {
        imap: pick(["imap.", "mail.", ""], &[(993, Security::Tls), (143, Security::StartTls)]),
        smtp: pick(["smtp.", "mail.", ""], &[(465, Security::Tls), (587, Security::StartTls)]),
        user: email.into(),
        known: false,
        web_only: false,
    }
}

fn answers(host: &str, port: u16) -> bool {
    let Ok(addresses) = (host, port).to_socket_addrs() else { return false };
    addresses.take(2).any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok())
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
    Some(Found { imap, smtp: smtp?, user, known: true, web_only })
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
        assert!(parents("localhost").is_empty());
    }
}
