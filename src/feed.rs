//! itch.io browse feeds (`https://itch.io/games/<filter>.xml?page=N`).
//!
//! Each `<item>` carries `plainTitle`, `link`, `imageurl`, `price`,
//! `currency`, `description` (a short line plus an `<img>`) and dates. The
//! feed has no author, no content flags and no result count.

use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};

use crate::html;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedItem {
    /// `author/slug`, stable and unique on itch.io.
    pub id: String,
    pub url: String,
    pub title: String,
    pub summary: String,
    pub image: Option<String>,
    /// Price in cents of `currency`; 0 for free and for "name your price".
    pub price_cents: u32,
    pub currency: String,
    /// `pubDate` as published (RFC 2822).
    pub published: String,
}

/// `https://<author>.itch.io/<slug>` → `author/slug`. Other links (custom
/// domains, profile pages) are not games we can handle.
pub fn game_id(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    let author = host.strip_suffix(".itch.io")?;
    let slug = path.trim_end_matches('/');
    let valid = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (valid(author) && valid(slug) && author != "www").then(|| format!("{author}/{slug}"))
}

/// "$5.00" → 500. Unknown formats count as paid with an unknown price (1),
/// so a parse slip never turns a paid game into a free one.
pub fn parse_price(text: &str) -> u32 {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit() || *c == '.' || *c == ',').collect();
    let digits = digits.replace(',', ".");
    if digits.is_empty() {
        return if text.trim().is_empty() { 0 } else { 1 };
    }
    let (whole, frac) = digits.split_once('.').unwrap_or((&digits, "0"));
    let whole: u32 = whole.parse().unwrap_or(0);
    let frac: u32 = format!("{:0<2}", &frac[..frac.len().min(2)]).parse().unwrap_or(0);
    whole.saturating_mul(100).saturating_add(frac)
}

pub fn parse(xml: &str) -> Result<Vec<FeedItem>, String> {
    let mut reader = Reader::from_str(xml);
    let mut items = Vec::new();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut in_item = false;
    let mut field: Option<String> = None;
    let mut text = String::new();
    let mut saw_rss = false;
    loop {
        match reader.read_event().map_err(|e| format!("feed: {e}"))? {
            Event::Start(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "rss" => saw_rss = true,
                    "item" => {
                        in_item = true;
                        fields.clear();
                    }
                    _ if in_item => {
                        field = Some(name);
                        text.clear();
                    }
                    _ => {}
                }
            }
            Event::Text(t) if field.is_some() => {
                text.push_str(&t.unescape().map_err(|e| format!("feed: {e}"))?);
            }
            Event::CData(t) if field.is_some() => text.push_str(&String::from_utf8_lossy(&t)),
            Event::End(e) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref()).into_owned();
                if name == "item" {
                    in_item = false;
                    if let Some(item) = item_from(&fields) {
                        items.push(item);
                    }
                } else if field.as_deref() == Some(name.as_str()) {
                    fields.push((name, std::mem::take(&mut text)));
                    field = None;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_rss {
        return Err("feed: not an RSS document".into());
    }
    Ok(items)
}

fn item_from(fields: &[(String, String)]) -> Option<FeedItem> {
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v.trim().to_string());
    let url = get("link").or_else(|| get("guid"))?;
    let id = game_id(&url)?;
    let title = get("plainTitle").or_else(|| get("title"))?;
    // The description is "<one line>\n<img …>"; keep the text only.
    let summary = get("description").map(|d| html::to_text(&d)).unwrap_or_default();
    Some(FeedItem {
        id,
        url,
        title: html::decode_entities(&title),
        summary,
        image: get("imageurl").filter(|s| s.starts_with("https://")),
        price_cents: get("price").map(|p| parse_price(&p)).unwrap_or(0),
        currency: get("currency").unwrap_or_default(),
        published: get("pubDate").unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_only_for_game_pages() {
        assert_eq!(game_id("https://tangramgames.itch.io/tobutobugirl").as_deref(), Some("tangramgames/tobutobugirl"));
        assert_eq!(game_id("https://a.itch.io/b/").as_deref(), Some("a/b"));
        assert_eq!(game_id("https://itch.io/games"), None);
        assert_eq!(game_id("http://a.itch.io/b"), None);
        assert_eq!(game_id("https://example.com/b"), None);
        assert_eq!(game_id("https://a.itch.io/b/download/x"), None);
    }

    #[test]
    fn prices() {
        assert_eq!(parse_price("$0.00"), 0);
        assert_eq!(parse_price(""), 0);
        assert_eq!(parse_price("$5.00"), 500);
        assert_eq!(parse_price("€6,6"), 660);
        assert_eq!(parse_price("$12"), 1200);
        assert_eq!(parse_price("pay"), 1);
    }
}
