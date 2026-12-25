//! Server settings from an address, found the way Thunderbird does it: Mozilla's provider
//! database first, then a guess. Only the domain leaves this computer, never the full address.

use crate::model::{Security, Server};
use quick_xml::events::Event;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub imap: Server,
    pub smtp: Server,
    pub user: String,
    /// False when the servers are only a guess from the domain name.
    pub known: bool,
}

pub fn lookup(email: &str) -> Option<Found> {
    let (_, domain) = email.rsplit_once('@')?;
    let domain = domain.trim().to_ascii_lowercase();
    if domain.is_empty() || !domain.chars().all(|c| c.is_ascii_alphanumeric() || ".-".contains(c)) {
        return None;
    }
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .tls_config(tls)
        .build()
        .into();
    let database = format!("https://autoconfig.thunderbird.net/v1.1/{domain}");
    let xml = agent.get(&database).call().ok().and_then(|mut r| r.body_mut().read_to_string().ok());
    xml.and_then(|x| parse(&x, email)).or_else(|| {
        Some(Found {
            imap: Server::new(&format!("imap.{domain}"), 993, Security::Tls),
            smtp: Server::new(&format!("smtp.{domain}"), 465, Security::Tls),
            user: email.into(),
            known: false,
        })
    })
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
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => {
                let name = e.name().as_ref().to_string();
                if name == "incomingServer" || name == "outgoingServer" {
                    let kind = e.try_get_attribute("type").ok()??;
                    inside = kind.value.to_string();
                    (host, port, security, user) = (String::new(), 0, None, String::new());
                }
                tag = name;
            }
            Event::Text(t) if !inside.is_empty() => {
                let text = t.trim().to_string();
                match tag.as_str() {
                    "hostname" => host = fill(&text),
                    "port" => port = text.parse().unwrap_or(0),
                    "username" => user = fill(&text),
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
                            "imap" if imap.is_none() => imap = Some((server, user.clone())),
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
    Some(Found { imap, smtp: smtp?, user, known: true })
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
    }
}
