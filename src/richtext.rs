//! Turns a message into styled text: bold, lists, links and quotes stay, page layout goes.
//! Nothing is ever loaded from the network, so opening a message tells the sender nothing.

use ego_tree::NodeRef;
use scraper::{Html, Node};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Heading,
    Quote,
}

/// A run of lines drawn as one text element.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub kind: Kind,
    pub markdown: String,
    pub plain: String,
}

#[derive(Clone, Debug, Default)]
pub struct Rich {
    pub blocks: Vec<Block>,
    /// Links whose visible text names another site than the one they open.
    pub misleading: HashMap<String, String>,
}

impl Rich {
    pub fn plain(&self) -> String {
        self.blocks.iter().map(|b| b.plain.as_str()).collect::<Vec<_>>().join("\n")
    }

    /// The site a link pretends to open. A browser spells addresses in its own way, so the site
    /// decides and not the whole address.
    pub fn misleads(&self, url: &str) -> Option<String> {
        let site = host(url)?.to_lowercase();
        let same = |u: &str| host(u).is_some_and(|h| h.to_lowercase() == site);
        self.misleading.iter().find(|(u, _)| same(u)).map(|(_, shown)| shown.clone())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    pre: bool,
    link: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct Line {
    spans: Vec<(String, Style)>,
    quote: usize,
    heading: bool,
}

impl Line {
    fn plain(&self) -> String {
        self.spans.iter().map(|(t, _)| t.as_str()).collect::<String>().trim_end().to_string()
    }
    fn blank(&self) -> bool {
        self.spans.iter().all(|(t, _)| t.trim().is_empty())
    }
}

/// Above this a block is cut, so the window only lays out what is near the visible part.
const BLOCK: usize = 4000;

pub fn from_html(html: &str) -> Rich {
    let doc = Html::parse_document(html);
    let mut w = Walker { lines: vec![Line::default()], ..Default::default() };
    w.children(*doc.root_element(), &Style::default());
    finish(w.lines)
}

pub fn from_text(text: &str) -> Rich {
    let lines = text
        .lines()
        .map(|l| {
            let (mut quote, mut rest) = (0, l);
            while let Some(r) = rest.strip_prefix('>') {
                quote += 1;
                rest = r.strip_prefix(' ').unwrap_or(r);
            }
            Line { spans: linkify(&strip(rest), &Style { pre: true, ..Default::default() }), quote, heading: false }
        })
        .collect();
    finish(lines)
}

#[derive(Default)]
struct Walker {
    lines: Vec<Line>,
    quote: usize,
    heading: bool,
    /// Open lists: `None` for bullets, the next number otherwise.
    lists: Vec<Option<u32>>,
    depth: usize,
}

impl Walker {
    fn line(&mut self) -> &mut Line {
        self.lines.last_mut().unwrap()
    }

    fn newline(&mut self) {
        self.lines.push(Line { quote: self.quote, heading: self.heading, ..Default::default() });
    }

    /// Starts a new line unless the current one is still empty.
    fn fresh(&mut self) {
        if self.line().spans.is_empty() {
            let (q, h) = (self.quote, self.heading);
            let l = self.line();
            (l.quote, l.heading) = (q, h);
        } else {
            self.newline();
        }
    }

    /// Like `fresh`, with one empty line before.
    fn gap(&mut self) {
        self.fresh();
        let n = self.lines.len();
        if n > 1 && !self.lines[n - 2].blank() {
            self.newline();
        }
    }

    fn push(&mut self, text: &str, style: &Style) {
        let spans = &mut self.line().spans;
        if let Some((t, s)) = spans.last_mut()
            && s == style
        {
            t.push_str(text);
            return;
        }
        spans.push((text.into(), style.clone()));
    }

    fn text(&mut self, text: &str, style: &Style) {
        let text = strip(text);
        if style.pre {
            for (i, part) in text.split('\n').enumerate() {
                if i > 0 {
                    self.newline();
                }
                if !part.is_empty() {
                    self.push(part, style);
                }
            }
            return;
        }
        let mut out = String::new();
        let mut space = self.line().spans.last().is_none_or(|(t, _)| t.ends_with(char::is_whitespace));
        for c in text.chars() {
            // A no-break space is content, the others collapse.
            if c.is_whitespace() && c != '\u{a0}' {
                if !space {
                    out.push(' ');
                }
                space = true;
            } else {
                out.push(c);
                space = false;
            }
        }
        if out.is_empty() {
            return;
        }
        if style.link.is_some() {
            self.push(&out, style);
        } else {
            for (t, s) in linkify(&out, style) {
                self.push(&t, &s);
            }
        }
    }

    fn children(&mut self, node: NodeRef<'_, Node>, style: &Style) {
        // Deeply nested pages are cut rather than allowed to exhaust the stack.
        if self.depth > 200 {
            return;
        }
        self.depth += 1;
        for child in node.children() {
            self.node(child, style);
        }
        self.depth -= 1;
    }

    fn node(&mut self, node: NodeRef<'_, Node>, style: &Style) {
        let e = match node.value() {
            Node::Text(t) => return self.text(t, style),
            Node::Element(e) => e,
            _ => return,
        };
        let css = e.attr("style").unwrap_or_default().to_ascii_lowercase().replace(' ', "");
        let hidden = ["display:none", "visibility:hidden", "max-height:0", "font-size:0"]
            .iter()
            .any(|h| css.split(';').any(|rule| rule == *h || rule.strip_prefix(h).is_some_and(|r| r.starts_with("px") || r.starts_with('!'))));
        if hidden || e.attr("hidden").is_some() {
            return;
        }
        let mut s = style.clone();
        if css.contains("font-weight:bold") || css.contains("font-weight:700") || css.contains("font-weight:600") {
            s.bold = true;
        }
        match e.name() {
            "head" | "script" | "style" | "title" | "template" | "noscript" | "object" | "svg" | "select" | "button" | "textarea" => {}
            "br" => self.newline(),
            "hr" => {
                self.fresh();
                self.push("――――――――", style);
                self.newline();
            }
            "b" | "strong" => {
                s.bold = true;
                self.children(node, &s);
            }
            "i" | "em" | "cite" => {
                s.italic = true;
                self.children(node, &s);
            }
            "s" | "strike" | "del" => {
                s.strike = true;
                self.children(node, &s);
            }
            "a" => {
                let href = e.attr("href").unwrap_or_default().trim();
                if allowed(href) {
                    s.link = Some(href.to_string());
                }
                let before = (self.lines.len(), self.line().spans.len());
                self.children(node, &s);
                // A link around a picture without a description still has to be reachable.
                if s.link.is_some() && before == (self.lines.len(), self.line().spans.len()) && !merged(self, &s) {
                    self.push(&format!("[{}]", host(href).unwrap_or(href)), &s);
                }
            }
            "img" => {
                let tiny = |a| e.attr(a).and_then(|v| v.trim_end_matches("px").parse::<f32>().ok()).is_some_and(|v| v <= 2.0);
                let alt = strip(e.attr("alt").unwrap_or_default());
                if !alt.trim().is_empty() && !tiny("width") && !tiny("height") {
                    self.push(&format!("[{}]", alt.split_whitespace().collect::<Vec<_>>().join(" ")), &s);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.gap();
                self.heading = true;
                self.fresh();
                s.bold = true;
                self.children(node, &s);
                self.heading = false;
                self.newline();
                self.gap();
            }
            "p" => {
                self.gap();
                self.children(node, &s);
                self.gap();
            }
            "blockquote" => {
                self.quote += 1;
                self.fresh();
                self.children(node, &s);
                self.quote -= 1;
                self.newline();
            }
            "pre" => {
                self.gap();
                s.pre = true;
                self.children(node, &s);
                self.gap();
            }
            "ul" | "ol" => {
                let first = e.attr("start").and_then(|v| v.parse().ok()).unwrap_or(1);
                self.lists.push((e.name() == "ol").then_some(first));
                self.fresh();
                self.children(node, &s);
                self.lists.pop();
                self.fresh();
            }
            "li" => {
                self.fresh();
                let indent = "\u{a0}\u{a0}\u{a0}\u{a0}".repeat(self.lists.len().saturating_sub(1));
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}.", *n - 1)
                    }
                    _ => "•".into(),
                };
                self.push(&format!("{indent}{mark} "), &Style::default());
                self.children(node, &s);
                self.fresh();
            }
            "td" | "th" => {
                if e.name() == "th" {
                    s.bold = true;
                }
                if !self.line().blank() {
                    self.push("\u{a0}\u{a0} ", &Style::default());
                }
                self.children(node, &s);
            }
            "div" | "tr" | "table" | "section" | "article" | "header" | "footer" | "main" | "center" | "address"
            | "dl" | "dt" | "dd" | "figure" | "figcaption" | "form" | "caption" | "nav" | "aside" => {
                self.fresh();
                self.children(node, &s);
                self.fresh();
            }
            _ => self.children(node, &s),
        }
    }
}

/// True when the link text was joined to an earlier span of the same link.
fn merged(w: &Walker, s: &Style) -> bool {
    w.lines.last().and_then(|l| l.spans.last()).is_some_and(|(_, last)| last == s)
}

/// The only links that may leave the program.
pub fn allowed(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("https://") || u.starts_with("http://") || u.starts_with("mailto:")
}

/// Drops the invisible characters senders use as padding, and marks that reverse the text.
fn strip(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\u{34f}' | '\u{ad}' | '\u{200b}' | '\u{200c}' | '\u{200e}' | '\u{200f}' | '\u{feff}' | '\u{2007}' => None,
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{e000}'..='\u{f8ff}' => None,
            '\t' => Some(' '),
            '\n' => Some('\n'),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

fn linkify(text: &str, style: &Style) -> Vec<(String, Style)> {
    let mut out = Vec::new();
    let mut rest = text;
    let next = |s: &str| [s.find("https://"), s.find("http://")].into_iter().flatten().min();
    while let Some(start) = next(rest) {
        let tail = &rest[start..];
        let end = tail.find(|c: char| c.is_whitespace() || "<>\"«»”".contains(c)).unwrap_or(tail.len());
        let mut url = tail[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', ']', '*']);
        if url.ends_with(')') && !url.contains('(') {
            url = url.trim_end_matches(')');
        }
        if host(url).is_none() {
            break;
        }
        if start > 0 {
            out.push((rest[..start].into(), style.clone()));
        }
        out.push((url.into(), Style { link: Some(url.into()), ..style.clone() }));
        rest = &rest[start + url.len()..];
    }
    if !rest.is_empty() {
        out.push((rest.into(), style.clone()));
    }
    out
}

pub fn host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    (!host.is_empty()).then_some(host)
}

/// The site a link claims to open, when its text looks like an address.
fn claimed(text: &str) -> Option<String> {
    let t = text.trim();
    if t.contains(char::is_whitespace) || t.contains('@') {
        return None;
    }
    let h = host(t).or_else(|| t.split('/').next())?;
    let (_, tld) = h.rsplit_once('.')?;
    let looks = h.chars().all(|c| c.is_alphanumeric() || c == '.' || c == '-')
        && tld.len() >= 2
        && tld.chars().all(char::is_alphabetic);
    looks.then(|| h.to_ascii_lowercase())
}

fn same_site(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim_start_matches("www."), b.trim_start_matches("www."));
    a == b || a.ends_with(&format!(".{b}")) || b.ends_with(&format!(".{a}"))
}

fn finish(mut lines: Vec<Line>) -> Rich {
    let mut rich = Rich::default();
    for l in &lines {
        for (text, style) in &l.spans {
            if let Some(url) = &style.link
                && let (Some(shown), Some(real)) = (claimed(text), host(url))
                && !same_site(&shown, &real.to_ascii_lowercase())
            {
                rich.misleading.insert(url.clone(), shown);
            }
        }
    }
    while lines.first().is_some_and(Line::blank) {
        lines.remove(0);
    }
    while lines.last().is_some_and(Line::blank) {
        lines.pop();
    }
    let mut blank = 0;
    for l in &lines {
        blank = if l.blank() { blank + 1 } else { 0 };
        if blank > 1 {
            continue;
        }
        let kind = match l {
            Line { heading: true, .. } => Kind::Heading,
            Line { quote: 1.., .. } => Kind::Quote,
            _ => Kind::Text,
        };
        // An empty line belongs to the block before it, whatever its own kind.
        let start = match rich.blocks.last() {
            Some(b) if blank == 0 => b.kind != kind || b.plain.len() > BLOCK,
            Some(_) => false,
            None => true,
        };
        if start {
            // The gap between two blocks is drawn by the window.
            if let Some(b) = rich.blocks.last_mut() {
                while b.plain.ends_with('\n') {
                    b.plain.pop();
                }
                while let Some(m) = b.markdown.strip_suffix("\\\n\u{a0}") {
                    b.markdown.truncate(m.len());
                }
            }
            rich.blocks.push(Block { kind, markdown: String::new(), plain: String::new() });
        }
        let b = rich.blocks.last_mut().unwrap();
        if !start {
            b.markdown.push_str("\\\n");
            b.plain.push('\n');
        }
        if l.blank() {
            b.markdown.push('\u{a0}');
        } else {
            if l.quote > 1 {
                b.markdown.push_str(&"\\>\u{a0}".repeat(l.quote - 1));
            }
            markdown(l, &mut b.markdown);
            b.plain.push_str(&l.plain());
        }
    }
    rich
}

/// Writes a line in the markdown that Slint reads. Every special character of the message is
/// escaped, so a sender cannot inject formatting or links.
fn markdown(line: &Line, out: &mut String) {
    let last = line.spans.len() - 1;
    for (i, (text, style)) in line.spans.iter().enumerate() {
        let mut text = text.as_str();
        if i == last {
            text = text.trim_end();
        }
        let core = text.trim_matches(' ');
        let lead = text.len() - text.trim_start_matches(' ').len();
        let start = out.is_empty() || out.ends_with('\n');
        // Spaces at the start of a line would be dropped, a no-break space is not.
        out.push_str(&if start { "\u{a0}" } else { " " }.repeat(lead));
        if core.is_empty() {
            continue;
        }
        let mut close = Vec::new();
        for (on, mark) in [(style.bold, "**"), (style.italic, "*"), (style.strike, "~~")] {
            if on {
                out.push_str(mark);
                // Next to punctuation the marks only work with a neutral character inside.
                out.push('\u{200b}');
                close.push(mark);
            }
        }
        if style.link.is_some() {
            out.push('[');
        }
        escape(core, style.pre, out);
        if let Some(url) = &style.link {
            out.push_str("](<");
            for c in url.chars() {
                match c {
                    '<' => out.push_str("%3C"),
                    '>' => out.push_str("%3E"),
                    '\\' => out.push_str("%5C"),
                    '&' => out.push_str("\\&"),
                    c if c.is_whitespace() || c.is_control() => out.push_str("%20"),
                    c => out.push(c),
                }
            }
            out.push_str(">)");
        }
        for mark in close.iter().rev() {
            out.push('\u{200b}');
            out.push_str(mark);
        }
        out.push_str(&" ".repeat(text.len() - lead - core.len()));
    }
}

fn escape(text: &str, keep_spaces: bool, out: &mut String) {
    let mut before = ' ';
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
            out.push(c);
        } else if c == ' ' && before == ' ' && keep_spaces {
            out.push('\u{a0}');
        } else {
            out.push(c);
        }
        before = c;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(s: &str) -> String {
        from_html(s).plain()
    }

    #[test]
    fn layout_becomes_lines() {
        assert_eq!(html("<p>Hello  <b>Sara</b>,</p><p>two<br>lines</p>"), "Hello Sara,\n\ntwo\nlines");
        assert_eq!(html("<ul><li>a</li><li>b<ol><li>c</li><li>d</li></ol></li></ul>"),
                   "• a\n• b\n\u{a0}\u{a0}\u{a0}\u{a0}1. c\n\u{a0}\u{a0}\u{a0}\u{a0}2. d");
        assert_eq!(html("<table><tr><td>Fibre</td><td>39.900</td></tr><tr><td>Line</td><td>9.000</td></tr></table>"),
                   "Fibre\u{a0}\u{a0} 39.900\nLine\u{a0}\u{a0} 9.000");
        assert_eq!(html("<div>a</div><div><div>b</div></div><pre>x\n  y</pre>"), "a\nb\n\nx\n  y");
    }

    #[test]
    fn hidden_and_active_content_is_dropped() {
        let s = r#"<style>p{}</style><script>alert(1)</script><div style="display: none">secret</div>
          <span style="font-size:0px">pad</span><span style="font-size:0.9em">kept</span>
          <img src="https://t/x.gif" width="1" height="1" alt="spy"><a href="javascript:alert(1)">click</a>"#;
        let r = from_html(s);
        assert_eq!(r.plain(), "kept click");
        assert!(!r.blocks[0].markdown.contains("javascript"));
    }

    #[test]
    fn misleading_links_are_found() {
        let r = from_html(r#"<a href="https://evil.example/x">www.mybank.tn</a> <a href="https://login.mybank.tn/">mybank.tn</a> <a href="https://a.b/">click here</a>"#);
        assert_eq!(r.misleading.len(), 1);
        assert_eq!(r.misleading["https://evil.example/x"], "www.mybank.tn");
    }

    #[test]
    fn quotes_are_separate_blocks() {
        let r = from_text("Yes.\n\nOn Tue, X wrote:\n> Lunch?\n>> When?\n");
        let kinds: Vec<_> = r.blocks.iter().map(|b| b.kind).collect();
        assert_eq!(kinds, [Kind::Text, Kind::Quote]);
        assert_eq!(r.blocks[1].plain, "Lunch?\nWhen?");
    }

    #[test]
    fn links_in_plain_text() {
        let r = from_text("See https://x.tn/a_b (or http://y.tn/c).");
        assert!(r.blocks[0].markdown.contains("[https\\:\\/\\/x\\.tn\\/a\\_b](<https://x.tn/a_b>)"));
        assert!(r.blocks[0].markdown.contains("(<http://y.tn/c>)"));
    }

    /// Whatever a sender writes must be accepted by Slint's parser and come out unchanged.
    #[test]
    fn markdown_survives_hostile_text() {
        let nasty = "# not a title\n1. x\n- y\n    code\n* a *b* **c** `d` <font color='red'>e</font> &amp; [f](g) \\ | ~~h~~ ![i](j)\n---\n***\n> > \u{e541}\n<!-- c -->\n+ z\n===";
        let shown = |r: &Rich| -> String {
            let mut out = Vec::new();
            for b in &r.blocks {
                let styled = slint::StyledText::from_markdown(&b.markdown);
                assert!(styled.is_ok(), "{styled:?}\n{}", b.markdown);
                // Slint only gives the text back through its debug output.
                for p in format!("{:?}", styled.unwrap()).split("StyledTextParagraph { text: \"").skip(1) {
                    out.push(p.split("\", formatting:").next().unwrap().replace("\\u{a0}", " ").replace("\\u{200b}", "").replace("\\\\", "\\"));
                }
            }
            out.join("\n").split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let plain = |r: &Rich| r.plain().replace('\u{a0}', " ").split_whitespace().collect::<Vec<_>>().join(" ");
        let html = format!("<pre>{}</pre><p>a<b>(b)</b>c<i>.</i><s>x </s><b> y</b>z<a href='http://h/?a=1&copy=2'>*t*</a></p>", nasty.replace('&', "&amp;").replace('<', "&lt;"));
        for r in [from_text(nasty), from_html(&html)] {
            assert_eq!(shown(&r), plain(&r));
        }
        assert!(plain(&from_html(&html)).contains("[f](g) \\ | ~~h~~ ![i](j)"));
        let r = from_text("a *b* <c> &amp; d");
        assert!(format!("{:?}", slint::StyledText::from_markdown(&r.blocks[0].markdown)).contains("a *b* <c> &amp; d"));
        let r = from_html("<a href='http://h/?a=1&amp;copy=2'>t</a>");
        assert!(format!("{:?}", slint::StyledText::from_markdown(&r.blocks[0].markdown)).contains("http://h/?a=1&copy=2"));
    }
}
