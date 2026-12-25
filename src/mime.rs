//! Reads messages: header lines for the list, whole messages for the reading pane.

use crate::filters::Facts;
use crate::model::{Address, Envelope};
use mail_parser::{AddressList, MessageParser};

fn address(list: Option<AddressList<'_>>) -> Vec<Address> {
    let Some(list) = list else { return Vec::new() };
    list.mailboxes()
        .map(|m| Address {
            name: clean(m.name().unwrap_or_default()),
            email: clean(m.address().unwrap_or_default()),
        })
        .filter(|a| !a.email.is_empty() || !a.name.is_empty())
        .collect()
}

/// One line, without control characters or the direction marks used to disguise names.
pub fn clean(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}' | '\u{feff}'))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Fills the header part of an envelope. Flags and dates come from the server.
pub fn envelope(header: &[u8], uid: u32) -> Envelope {
    let Some(m) = MessageParser::default().parse_headers(header) else {
        return Envelope { uid, ..Default::default() };
    };
    Envelope {
        uid,
        from: address(m.from()).into_iter().next().unwrap_or_default(),
        to: address(m.to()),
        subject: clean(m.subject().unwrap_or_default()),
        date: m.date().map(|d| d.to_timestamp()).unwrap_or(0),
        // The same test as Thunderbird: the structure is only known once the message is loaded.
        attachment: m.content_type().is_some_and(|c| {
            c.ctype().eq_ignore_ascii_case("multipart")
                && c.subtype().is_some_and(|s| s.eq_ignore_ascii_case("mixed"))
        }),
        ..Default::default()
    }
}

/// What the filters need from a complete header. The rest comes from the server.
pub fn facts(header: &[u8], uid: u32) -> Facts {
    let e = envelope(header, uid);
    let lines = String::from_utf8_lossy(header).replace("\r\n", "\n").replace("\n ", " ").replace("\n\t", " ");
    let headers: Vec<(String, String)> = lines
        .lines()
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), clean(v)))
        .collect();
    let get = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.to_ascii_lowercase()).unwrap_or_default();
    let (number, word) = (get("x-priority"), get("priority") + " " + &get("importance"));
    // X-Priority counts from 1, the highest.
    let priority = match number.bytes().next() {
        Some(n @ b'1'..=b'5') => (b'6' - n) as usize,
        _ if word.contains("non-urgent") || word.contains("low") => 2,
        _ if word.contains("urgent") || word.contains("high") => 4,
        _ => 3,
    };
    let Some(m) = MessageParser::default().parse_headers(header) else {
        return Facts { uid, headers, priority, ..Default::default() };
    };
    Facts {
        uid,
        from: address(m.from()),
        to: e.to,
        cc: address(m.cc()),
        bcc: address(m.bcc()),
        subject: e.subject,
        date: e.date,
        attachment: e.attachment,
        priority,
        headers,
        ..Default::default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Attachment {
    pub name: String,
    pub size: usize,
    /// Position among the attachments of the message.
    pub index: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Mail {
    pub from: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub date: i64,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub html: Option<String>,
    pub text: String,
    pub attachments: Vec<Attachment>,
}

pub fn parse(raw: &[u8]) -> Mail {
    let Some(m) = MessageParser::default().parse(raw) else {
        return Mail { text: String::from_utf8_lossy(raw).into_owned(), ..Default::default() };
    };
    let html: Vec<String> = m
        .html_body()
        .filter(|p| p.is_content_type("text", "html"))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .collect();
    let text: Vec<String> = m
        .text_body()
        .filter(|p| p.is_text() && !p.is_content_type("text", "html"))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .collect();
    let attachments = m
        .attachments()
        .enumerate()
        // A picture that the page shows is not an attachment to the reader.
        .filter(|(_, p)| {
            let id = p.content_id().map(|c| format!("cid:{}", c.trim_matches(['<', '>'])));
            !is_image(p) || !id.is_some_and(|c| html.iter().any(|h| h.contains(&c)))
        })
        .map(|(index, p)| Attachment { name: file_name(&p, index), size: p.decoded_len(), index })
        .collect();
    let ids = |list: Option<mail_parser::TextList<'_>>| -> Vec<String> {
        list.map(|l| l.iter().map(str::to_string).collect()).unwrap_or_default()
    };
    Mail {
        from: address(m.from()),
        reply_to: address(m.reply_to()),
        to: address(m.to()),
        cc: address(m.cc()),
        bcc: address(m.bcc()),
        subject: clean(m.subject().unwrap_or_default()),
        date: m.date().map(|d| d.to_timestamp()).unwrap_or(0),
        message_id: m.message_id().map(str::to_string),
        in_reply_to: ids(m.in_reply_to()).into_iter().next(),
        references: ids(m.references()),
        html: (!html.is_empty()).then(|| html.join("<hr>")),
        text: text.join("\n"),
        attachments,
    }
}

/// A picture that the HTML of a message shows by its Content-ID.
pub fn inline_picture(raw: &[u8], id: &str) -> Option<(String, Vec<u8>)> {
    let m = MessageParser::default().parse(raw)?;
    let part = m.parts().find(|p| p.content_id().is_some_and(|c| c.trim_matches(['<', '>']) == id))?;
    let kind = part.content_type().filter(|c| c.ctype().eq_ignore_ascii_case("image"))?;
    let name: String = kind.subtype()?.chars().filter(|c| c.is_ascii_alphanumeric() || "+-.".contains(*c)).collect();
    Some((format!("image/{}", name.to_ascii_lowercase()), part.decoded().into_owned()))
}

/// The words of a message in small letters, for the Body rule of filters.
pub fn searchable(raw: &[u8]) -> String {
    let m = parse(raw);
    let mut text = m.text;
    if let Some(h) = &m.html {
        text += "\n";
        text += &crate::richtext::from_html(h).plain();
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    text.chars().take(65_536).collect()
}

pub fn attachment(raw: &[u8], index: usize) -> Option<Vec<u8>> {
    let m = MessageParser::default().parse(raw)?;
    m.attachments().nth(index).map(|p| p.decoded().into_owned())
}

fn is_image(p: &mail_parser::MessagePart<'_>) -> bool {
    p.content_type().is_some_and(|c| c.ctype().eq_ignore_ascii_case("image"))
}

/// A name that is safe as a file name on Windows, whatever the sender wrote.
fn file_name(p: &mail_parser::MessagePart<'_>, index: usize) -> String {
    let given = p.attachment_name().map(clean).unwrap_or_default();
    let last = given.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut name: String =
        last.chars().map(|c| if "<>:\"|?*".contains(c) { '_' } else { c }).collect::<String>();
    name = name.trim_matches([' ', '.']).to_string();
    let stem = name.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        name.insert(0, '_');
    }
    if !name.is_empty() {
        return name;
    }
    if p.is_message() {
        return format!("message-{}.eml", index + 1);
    }
    let ext = p
        .content_type()
        .and_then(|c| c.subtype().map(str::to_ascii_lowercase))
        .filter(|s| s.len() <= 5 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    format!("attachment-{}.{ext}", index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_headers() {
        let e = envelope(
            b"From: =?UTF-8?Q?=C3=89lodie_Mercier?= <e@x.tn>\r\nSubject: =?iso-8859-1?Q?R=E9union?=\r\n =?utf-8?B?IOKAkyA0?=\r\nContent-Type: multipart/mixed; boundary=a\r\n\r\n",
            7,
        );
        assert_eq!(e.from, Address { name: "Élodie Mercier".into(), email: "e@x.tn".into() });
        assert_eq!(e.subject, "Réunion – 4");
        assert!(e.attachment);
    }

    #[test]
    fn facts_for_filters() {
        let f = facts(b"From: A <a@x.tn>\r\nX-Priority: 1 (Highest)\r\nList-Id: Long\r\n\tname <l.x.tn>\r\nBcc: b@x.tn\r\n\r\n", 3);
        assert_eq!((f.uid, f.priority, f.bcc[0].email.as_str()), (3, 5, "b@x.tn"));
        assert!(f.headers.contains(&("list-id".into(), "Long name <l.x.tn>".into())));
        assert_eq!(facts(b"Importance: Low\r\n\r\n", 1).priority, 2);
        assert_eq!(facts(b"Subject: x\r\n\r\n", 1).priority, 3);
    }

    #[test]
    fn hostile_attachment_names() {
        let raw = |n: &str| {
            format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nhi\r\n--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=\"{n}\"\r\n\r\ndata\r\n--b--\r\n")
        };
        let name = |n: &str| parse(raw(n).as_bytes()).attachments[0].name.clone();
        assert_eq!(name("../../a/evil.exe"), "evil.exe");
        assert_eq!(name("a:b?.txt"), "a_b_.txt");
        assert_eq!(name("con.txt"), "_con.txt");
        assert_eq!(name(".."), "attachment-1.pdf");
    }

    #[test]
    fn garbage_is_not_a_panic() {
        for raw in [&b""[..], b"\0\0\0", b"Subject:", b"Content-Type: multipart/mixed; boundary=\r\n\r\n--\r\n--"] {
            parse(raw);
            envelope(raw, 1);
        }
    }
}
