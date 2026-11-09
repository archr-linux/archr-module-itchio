//! A game's page on itch.io (`https://<author>.itch.io/<slug>`).
//!
//! Everything we read from the page is parsed here and nowhere else, so a
//! change on the site breaks one file and its tests. A page we cannot read
//! is an error, never a half-filled game: the app then says "could not read
//! this game" instead of downloading the wrong thing.

use serde::{Deserialize, Serialize};

use crate::html::{self, tag_with_class, tags};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Price {
    Free,
    /// "Name your own price": downloadable for nothing.
    PayWhatYouWant,
    /// A minimum price, as the page shows it ("$5.00 USD").
    Paid(String),
}

impl Price {
    pub fn downloadable(&self) -> bool {
        !matches!(self, Price::Paid(_))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameDetail {
    /// itch.io's numeric game id.
    pub game_id: u64,
    pub title: String,
    pub author: String,
    pub description: String,
    /// The page's share image (508×254), for games without a feed cover.
    pub cover: Option<String>,
    pub screenshots: Vec<String>,
    pub price: Price,
    /// The author marked the page as mature content (itch.io's 18+ gate).
    pub adult: bool,
    /// Tag slugs (`tag-horror` → `horror`).
    pub tags: Vec<String>,
    pub genre: Option<String>,
    pub year: Option<u32>,
    /// Upload names and sizes as listed on the page (ids only on the
    /// download page).
    pub files: Vec<(String, String)>,
    pub csrf: Option<String>,
}

/// Tags authors use for strong violence and horror.
const VIOLENCE_TAGS: &[&str] = &[
    "horror",
    "psychological-horror",
    "survival-horror",
    "gore",
    "blood",
    "violent",
    "violence",
    "creepy",
    "scary",
];

/// Explicit tags that also mean adult content, for pages where the author
/// tagged the game but did not turn on itch.io's mature content gate.
const ADULT_TAGS: &[&str] = &["nsfw", "adult", "erotic", "hentai", "porn", "sexual-content", "nudity", "18"];

impl GameDetail {
    pub fn violent(&self) -> bool {
        self.tags.iter().any(|t| VIOLENCE_TAGS.contains(&t.as_str()))
    }

    pub fn is_adult(&self) -> bool {
        self.adult || self.tags.iter().any(|t| ADULT_TAGS.contains(&t.as_str()))
    }
}

/// Longest description we pass on; one protocol line is at most 64 KiB.
const MAX_DESCRIPTION: usize = 6000;

pub fn parse(page: &str) -> Result<GameDetail, String> {
    let game_id = meta(page, "itch:path")
        .and_then(|p| p.strip_prefix("games/").and_then(|n| n.parse().ok()))
        .ok_or("game page: no itch:path")?;
    let title = tag_with_class(page, "h1", "game_title")
        .map(|t| html::to_text(html::inner(page, t.end, "h1")))
        .filter(|t| !t.is_empty())
        .or_else(|| meta(page, "twitter:title").map(|t| t.rsplit_once(" by ").map(|(a, _)| a.to_string()).unwrap_or(t)))
        .ok_or("game page: no title")?;
    let info = info_rows(page);
    let row = |label: &str| info.iter().find(|(l, _)| l.eq_ignore_ascii_case(label)).map(|(_, v)| *v);
    let author = row("Author")
        .or_else(|| row("Authors"))
        .map(html::to_text)
        .or_else(|| meta(page, "twitter:title").and_then(|t| t.rsplit_once(" by ").map(|(_, a)| a.to_string())))
        .unwrap_or_default();
    let tags_found = links_with_prefix(row("Tags").unwrap_or(""), "https://itch.io/games/tag-");
    let genre = row("Genre").map(html::to_text).filter(|g| !g.is_empty());
    let year = row("Release date").or_else(|| row("Published")).and_then(year_of);
    let description = tag_with_class(page, "div", "formatted_description")
        .map(|t| html::to_text(html::inner(page, t.end, "div")))
        .unwrap_or_default();
    let description = truncate(&description, MAX_DESCRIPTION);
    let screenshots = tags(page, "img").filter(|t| t.has_class("screenshot")).filter_map(|t| t.attr("src")).collect();
    let csrf = meta_value(page, "csrf_token");
    Ok(GameDetail {
        game_id,
        title,
        author,
        description,
        cover: meta_property(page, "twitter:image").or_else(|| meta_property(page, "og:image")),
        screenshots,
        price: price(page),
        adult: tag_with_class(page, "div", "content_warning_widget").is_some(),
        tags: tags_found,
        genre,
        year,
        files: page_files(page),
        csrf,
    })
}

fn meta(page: &str, name: &str) -> Option<String> {
    tags(page, "meta").find(|t| t.attr("name").as_deref() == Some(name)).and_then(|t| t.attr("content"))
}

fn meta_property(page: &str, property: &str) -> Option<String> {
    tags(page, "meta")
        .find(|t| t.attr("property").as_deref() == Some(property))
        .and_then(|t| t.attr("content"))
        .filter(|c| c.starts_with("https://"))
}

/// itch.io writes the CSRF token as `<meta name="csrf_token" value="…">`.
pub fn meta_value(page: &str, name: &str) -> Option<String> {
    tags(page, "meta")
        .find(|t| t.attr("name").as_deref() == Some(name))
        .and_then(|t| t.attr("value"))
        .filter(|v| !v.is_empty())
}

/// The "More information" table: (label, raw HTML of the value cell).
fn info_rows(page: &str) -> Vec<(String, &str)> {
    let Some(panel) = tag_with_class(page, "div", "game_info_panel_widget") else {
        return Vec::new();
    };
    let table = html::inner(page, panel.end, "div");
    let mut rows = Vec::new();
    for tr in tags(table, "tr") {
        let row = html::inner(table, tr.end, "tr");
        let mut cells = tags(row, "td").map(|td| html::inner(row, td.end, "td"));
        if let (Some(label), Some(value)) = (cells.next(), cells.next()) {
            rows.push((html::to_text(label), value));
        }
    }
    rows
}

fn links_with_prefix(fragment: &str, prefix: &str) -> Vec<String> {
    tags(fragment, "a")
        .filter_map(|a| a.attr("href"))
        .filter_map(|h| h.strip_prefix(prefix).map(str::to_string))
        .collect()
}

/// "03 December 2017 @ 18:00 UTC" in the cell's `<abbr title>`, or the text.
fn year_of(cell: &str) -> Option<u32> {
    let text = tags(cell, "abbr").next().and_then(|a| a.attr("title")).unwrap_or_else(|| html::to_text(cell));
    text.split(|c: char| !c.is_ascii_digit())
        .filter(|w| w.len() == 4)
        .filter_map(|w| w.parse().ok())
        .find(|y| (1980..2100).contains(y))
}

fn price(page: &str) -> Price {
    let min_price: Option<u64> = page
        .find("\"min_price\":")
        .and_then(|i| page[i + 12..].split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()));
    let row = tag_with_class(page, "div", "buy_row").map(|t| html::inner(page, t.end, "div")).unwrap_or("");
    if let Some(d) = tags(row, "span").find(|t| t.has_class("dollars")) {
        return Price::Paid(html::to_text(html::inner(row, d.end, "span")));
    }
    if min_price.unwrap_or(0) > 0 {
        return Price::Paid(String::new());
    }
    if html::to_text(row).to_ascii_lowercase().contains("name your own price") {
        Price::PayWhatYouWant
    } else {
        Price::Free
    }
}

fn page_files(page: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for up in tags(page, "div").filter(|t| t.has_class("upload")) {
        let block = html::inner(page, up.end, "div");
        let name = tags(block, "strong")
            .find(|t| t.has_class("name"))
            .and_then(|t| t.attr("title").or_else(|| Some(html::to_text(html::inner(block, t.end, "strong")))));
        let size = tags(block, "span")
            .find(|t| t.has_class("file_size"))
            .map(|t| html::to_text(html::inner(block, t.end, "span")))
            .unwrap_or_default();
        if let Some(name) = name {
            files.push((name, size));
        }
    }
    files
}

fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", text[..end].trim_end())
}
