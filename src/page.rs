//! The full HTML of a message, made safe to show in a web view: no scripts, no frames, nothing
//! that opens or sends something by itself. Pictures and styles stay.

use crate::mime;
use ego_tree::NodeId;
use scraper::{Html, Node};

/// The pages of the web view live on this address, which only exists inside the program.
pub const HOME: &str = "http://mail.localhost/";

/// Sent along with the page. The browser enforces it, whatever the message contains.
pub const POLICY: &str = "default-src 'none'; img-src * data:; style-src * 'unsafe-inline'; font-src * data:; form-action 'none'; base-uri 'none'";

const STYLE: &str = "<style>body{font:14px 'Segoe UI',sans-serif;color:#17191c;background:#fff}</style>";

pub fn build(html: &str) -> String {
    let mut doc = Html::parse_document(html);
    let gone: Vec<NodeId> = doc.tree.nodes().filter(|n| matches!(n.value(), Node::Element(e) if unwanted(e))).map(|n| n.id()).collect();
    for id in gone {
        if let Some(mut n) = doc.tree.get_mut(id) {
            n.detach();
        }
    }
    let ids: Vec<NodeId> = doc.tree.nodes().map(|n| n.id()).collect();
    for id in ids {
        let Some(mut node) = doc.tree.get_mut(id) else { continue };
        let Node::Element(e) = node.value() else { continue };
        for (name, value) in e.attrs.iter_mut() {
            let name = &*name.local;
            if name.starts_with("on") || matches!(name, "ping" | "download" | "srcdoc") {
                *value = "".into();
            } else if let Some(cid) = value.trim().strip_prefix("cid:").filter(|_| matches!(name, "src" | "background")) {
                *value = format!("{HOME}cid/{}", hex(cid)).into();
            }
        }
    }
    let page = doc.html();
    // First in the head, so everything the message says about its look still wins.
    match page.split_once("<head>") {
        Some((before, after)) => format!("{before}<head>{STYLE}{after}"),
        None => page,
    }
}

fn unwanted(e: &scraper::node::Element) -> bool {
    match e.name() {
        "script" | "iframe" | "frame" | "frameset" | "object" | "embed" | "applet" | "base" | "portal" => true,
        // A "refresh" would open a site without a click.
        "meta" => e.attr("http-equiv").is_some(),
        "link" => !e.attr("rel").is_some_and(|r| r.trim().eq_ignore_ascii_case("stylesheet")),
        _ => false,
    }
}

/// Answers a request of the page: the page itself, or a picture that came with the message.
pub fn answer(path: &str, page: &str, raw: &[u8]) -> Option<(String, Vec<u8>)> {
    if path == "/" {
        return Some(("text/html; charset=utf-8".into(), page.as_bytes().to_vec()));
    }
    let id = unhex(path.strip_prefix("/cid/")?)?;
    mime::inline_picture(raw, &id)
}

fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<String> {
    let bytes = s.as_bytes().chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok());
    String::from_utf8(bytes.collect::<Option<Vec<u8>>>()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_runs_or_opens_by_itself() {
        let p = build(
            r##"<html><head><meta http-equiv="refresh" content="0;url=https://evil.example"><base href="https://evil.example/">
            <script>alert(1)</script><style>p{color:red}</style></head><body bgcolor="#eee" onload="alert(2)">
            <iframe src="https://evil.example/f"></iframe><object data="x"></object><p onclick="alert(3)">Hi</p>
            <a href="https://a.example/x" ping="https://evil.example/p">link</a><img src="https://a.example/logo.png">
            <svg><script>alert(4)</script></svg></body></html>"##,
        );
        assert!(!p.contains("evil.example") && !p.contains("alert"), "{p}");
        for kept in ["p{color:red}", "bgcolor=\"#eee\"", "https://a.example/logo.png", "https://a.example/x", "<p", STYLE] {
            assert!(p.contains(kept), "{kept} in {p}");
        }
        assert!(p.find(STYLE) < p.find("p{color:red}"));
    }

    #[test]
    fn pictures_inside_the_message() {
        let raw = b"Content-Type: multipart/related; boundary=b\r\n\r\n--b\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:logo@x\"><img src='cid:page@x'>\r\n--b\r\nContent-Type: image/png\r\nContent-ID: <logo@x>\r\nContent-Transfer-Encoding: base64\r\n\r\nAQID\r\n--b\r\nContent-Type: text/html\r\nContent-ID: <page@x>\r\n\r\nno\r\n--b--\r\n";
        let page = build(mime::parse(raw).html.as_deref().unwrap());
        let paths: Vec<_> = page.split(HOME).skip(1).map(|s| format!("/{}", s.split('"').next().unwrap())).collect();
        assert_eq!(paths.len(), 2, "{page}");
        assert_eq!(answer(&paths[0], &page, raw), Some(("image/png".into(), vec![1, 2, 3])));
        assert_eq!(answer(&paths[1], &page, raw), None, "only pictures");
        assert_eq!(answer("/", &page, raw).unwrap().1, page.as_bytes());
        assert_eq!(answer("/cid/zz", &page, raw), None);
    }
}
