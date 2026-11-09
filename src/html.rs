//! Small, forgiving helpers for reading itch.io HTML without a DOM.
//!
//! itch.io pages are server-rendered and regular; we only need to find a few
//! tags by name and class, read attributes and turn a fragment into plain
//! text. Anything fancier would be a full HTML parser, which we avoid on
//! purpose (binary size, and the pages are not that varied).

/// One opening tag found in a document.
#[derive(Debug, Clone, Copy)]
pub struct Tag<'a> {
    /// The tag text from `<` to `>` inclusive.
    pub raw: &'a str,
    /// Byte offset just after the closing `>`.
    pub end: usize,
}

impl<'a> Tag<'a> {
    /// Value of an attribute, entity-decoded. Handles `"`, `'` and bare values.
    pub fn attr(&self, name: &str) -> Option<String> {
        let raw = self.raw;
        let lower = raw.to_ascii_lowercase();
        let mut from = 0;
        while let Some(pos) = lower[from..].find(name) {
            let at = from + pos;
            from = at + name.len();
            let before = lower[..at].chars().last().unwrap_or(' ');
            if !before.is_ascii_whitespace() {
                continue;
            }
            let rest = raw[from..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                if rest.starts_with(['>', '/']) || rest.starts_with(char::is_whitespace) || rest.is_empty() {
                    return Some(String::new());
                }
                continue;
            };
            let rest = rest.trim_start();
            let value = match rest.chars().next() {
                Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
                _ => rest.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or(""),
            };
            return Some(decode_entities(value));
        }
        None
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .map(|c| c.split_whitespace().any(|c| c == class))
            .unwrap_or(false)
    }
}

/// Every opening tag named `name` (case-insensitive), in document order.
pub fn tags<'a>(html: &'a str, name: &'a str) -> impl Iterator<Item = Tag<'a>> + 'a {
    let mut from = 0;
    std::iter::from_fn(move || loop {
        let pos = html[from..].find('<')? + from;
        from = pos + 1;
        let after = &html[pos + 1..];
        // Compare bytes: `after` may start with a multibyte character ("<♥").
        let bytes = after.as_bytes();
        if bytes.len() < name.len() || !bytes[..name.len()].eq_ignore_ascii_case(name.as_bytes()) {
            continue;
        }
        let next = bytes.get(name.len()).map_or('>', |&b| b as char);
        if !(next.is_ascii_whitespace() || next == '>' || next == '/') {
            continue;
        }
        let close = html[pos..].find('>')? + pos;
        from = close + 1;
        return Some(Tag { raw: &html[pos..=close], end: close + 1 });
    })
}

/// First tag named `name` carrying `class`.
pub fn tag_with_class<'a>(html: &'a str, name: &'a str, class: &str) -> Option<Tag<'a>> {
    tags(html, name).find(|t| t.has_class(class))
}

/// The content of the element whose opening tag ends at `start`, up to its
/// matching close tag, counting nested elements of the same name.
pub fn inner<'a>(html: &'a str, start: usize, name: &str) -> &'a str {
    let lower = html[start..].to_ascii_lowercase();
    let open = format!("<{name}");
    let close = format!("</{name}");
    let mut depth = 1usize;
    let mut i = 0;
    while i < lower.len() {
        let next_open = lower[i..].find(&open).map(|p| p + i);
        let next_close = lower[i..].find(&close).map(|p| p + i);
        match (next_open, next_close) {
            (Some(o), Some(c)) if o < c => {
                let tail = lower[o + open.len()..].chars().next().unwrap_or(' ');
                if tail.is_ascii_whitespace() || tail == '>' {
                    depth += 1;
                }
                i = o + open.len();
            }
            (_, Some(c)) => {
                depth -= 1;
                if depth == 0 {
                    return &html[start..start + c];
                }
                i = c + close.len();
            }
            _ => break,
        }
    }
    &html[start..]
}

/// Marks a table cell boundary while converting; never in real text.
const CELL: char = '\u{1}';

/// Plain text of an HTML fragment for a screen that shows no markup:
/// paragraphs and headings are separated by a blank line; `<br>` and list
/// items start a new line; a table row is one line with its cells joined
/// by ": " ("ENTER: START"); scripts and styles are dropped; entities are
/// decoded and runs of blank lines collapse to one.
pub fn to_text(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut rest = fragment;
    let mut cells_in_row = 0usize;
    let mut in_cell = false;
    // Line ends in the source are only whitespace in HTML.
    let push_text = |out: &mut String, t: &str| out.extend(t.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }));
    while let Some(lt) = rest.find('<') {
        push_text(&mut out, &rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            rest = "";
            break;
        };
        let closing = rest[lt + 1..].starts_with('/');
        let tag = rest[lt + 1..lt + gt].trim_start_matches('/').to_ascii_lowercase();
        let name = tag.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        let mut next = lt + gt + 1;
        match (name, closing) {
            ("script" | "style", false) => {
                let close = rest[lt..].to_ascii_lowercase().find(&format!("</{name}"));
                next = close.and_then(|c| rest[lt + c..].find('>').map(|g| lt + c + g + 1)).unwrap_or(rest.len());
            }
            ("td" | "th", false) => {
                if cells_in_row > 0 {
                    out.push(CELL);
                }
                cells_in_row += 1;
                in_cell = true;
            }
            ("td" | "th", true) => in_cell = false,
            ("tr", false) => {
                out.push('\n');
                cells_in_row = 0;
                in_cell = false;
            }
            ("table", _) => out.push_str("\n\n"),
            ("br", _) if in_cell => out.push(' '),
            ("br", _) => out.push('\n'),
            ("li", false) => out.push_str("\n• "),
            ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "ul" | "ol" | "blockquote" | "pre", _) => {
                out.push_str("\n\n")
            }
            _ => {}
        }
        rest = &rest[next.min(rest.len())..];
    }
    push_text(&mut out, rest);
    let decoded = decode_entities(&out);
    let mut text = String::with_capacity(decoded.len());
    let mut blank = false;
    for line in decoded.lines() {
        let words = line.split_whitespace().collect::<Vec<_>>().join(" ");
        let cells: Vec<&str> = words.split(CELL).map(str::trim).filter(|c| !c.is_empty()).collect();
        let line = cells.join(": ");
        if line.is_empty() {
            blank = true;
            continue;
        }
        if !text.is_empty() {
            text.push_str(if blank { "\n\n" } else { "\n" });
        }
        blank = false;
        text.push_str(&line);
    }
    text
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|p| p + 1);
        let decoded = match end {
            Some(e) if rest.as_bytes().get(e) == Some(&b';') => {
                let name = &rest[1..e];
                let ch = match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if name.starts_with("#x") || name.starts_with("#X") => {
                        u32::from_str_radix(&name[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if name.starts_with('#') => name[1..].parse().ok().and_then(char::from_u32),
                    _ => None,
                };
                ch.map(|c| (c, e + 1))
            }
            _ => None,
        };
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attributes_in_any_order_and_quoting() {
        let html = r#"<meta content="games/123" name="itch:path"/><a data-upload_id='9' class="download_btn x">"#;
        let meta = tags(html, "meta").next().unwrap();
        assert_eq!(meta.attr("name").as_deref(), Some("itch:path"));
        assert_eq!(meta.attr("content").as_deref(), Some("games/123"));
        let a = tags(html, "a").next().unwrap();
        assert_eq!(a.attr("data-upload_id").as_deref(), Some("9"));
        assert!(a.has_class("download_btn"));
        assert!(a.attr("id").is_none());
    }

    #[test]
    fn attribute_name_must_stand_alone() {
        let t = tags(r#"<a data-name="x" name="y">"#, "a").next().unwrap();
        assert_eq!(t.attr("name").as_deref(), Some("y"));
    }

    #[test]
    fn tag_name_prefix_is_not_a_match() {
        assert_eq!(tags("<abbr><a href=x>", "a").count(), 1);
    }

    #[test]
    fn multibyte_after_lt_is_not_a_crash() {
        let html = "I <♥ this <é <a href=x>link</a> <ア>";
        assert_eq!(tags(html, "a").count(), 1);
        assert!(to_text(html).contains("link"));
        assert_eq!(tag_with_class("<ü class=x><b class=x>", "b", "x").map(|t| t.raw), Some("<b class=x>"));
    }

    #[test]
    fn inner_counts_nesting() {
        let html = r#"<div class="a"><div>one</div>two</div>three"#;
        let t = tag_with_class(html, "div", "a").unwrap();
        assert_eq!(inner(html, t.end, "div"), "<div>one</div>two");
    }

    #[test]
    fn text_from_fragment() {
        let t = to_text("<p>Hello&nbsp;<b>world</b> &amp; you</p><p></p><ul><li>one</li><li>two</li></ul><script>x()</script>");
        assert_eq!(t, "Hello world & you\n\n• one\n• two");
    }

    #[test]
    fn tables_become_one_line_per_row() {
        let html = "<p>Controls:</p><table><tbody><tr><td><strong>Keyboard</strong></td><td><strong>Game Boy</strong><br></td></tr>\
                    <tr><td>ENTER</td><td>START</td></tr><tr><td>Z</td><td></td><td>A</td></tr></tbody></table><p>Art by Ben<br>and Dana</p><p><br></p>";
        assert_eq!(to_text(html), "Controls:\n\nKeyboard: Game Boy\nENTER: START\nZ: A\n\nArt by Ben\nand Dana");
    }

    #[test]
    fn blank_runs_collapse_to_one() {
        assert_eq!(to_text("a<br><br><br><br>b<div><div><p>c</p></div></div>"), "a\n\nb\n\nc");
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("Zelda&#039;s &#x41; &bogus; a&b"), "Zelda's A &bogus; a&b");
    }
}
