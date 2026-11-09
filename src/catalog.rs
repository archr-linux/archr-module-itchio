//! Which itch.io feeds make up a list, and how pages of several feeds merge.
//!
//! Feed URLs take the canonical order the site redirects to (checked
//! 2026-11-09): `/games/[newest/][free/][nsfw/]<tags>.xml?page=N`. The
//! plain feeds leave out games the author marked as adult; `nsfw/` lists
//! only those. The site has no alphabetical order and its feeds ignore
//! `?q=`, so A-Z and search work over the pages we have loaded.

use serde::{Deserialize, Serialize};

use crate::feed::FeedItem;
use crate::settings::{Settings, Sort};
use crate::systems::SYSTEMS;

/// Pages loaded at once for A-Z (the site cannot sort by name).
pub const AZ_PAGES: u32 = 3;
/// Pages searched per feed.
pub const SEARCH_PAGES: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub system: &'static str,
    pub filter: &'static str,
    pub nsfw: bool,
}

/// A catalog entry: a feed item and the system whose list it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub system: String,
    #[serde(flatten)]
    pub feed: FeedItem,
}

pub fn feed_url(src: &Source, sort: Sort, free_only: bool, page: u32) -> String {
    let mut path = String::from("https://itch.io/games/");
    if sort == Sort::New {
        path.push_str("newest/");
    }
    if free_only {
        path.push_str("free/");
    }
    if src.nsfw {
        path.push_str("nsfw/");
    }
    path.push_str(src.filter);
    path.push_str(".xml");
    if page > 1 {
        path.push_str(&format!("?page={page}"));
    }
    path
}

/// The feeds behind a chip. "All" takes the main feed of each shown
/// system (one request per system per page); a system chip takes all of
/// its feeds. With adult content allowed, each feed's `nsfw/` twin joins.
pub fn sources(chip: &str, settings: &Settings, adult_allowed: bool) -> Vec<Source> {
    let mut out = Vec::new();
    for sys in SYSTEMS.iter().filter(|s| settings.shows(s.id)) {
        let feeds: &[&str] = match chip {
            "all" => &sys.feeds[..1],
            c if c == sys.id => sys.feeds,
            _ => continue,
        };
        for filter in feeds {
            out.push(Source { system: sys.id, filter, nsfw: false });
            if adult_allowed {
                out.push(Source { system: sys.id, filter, nsfw: true });
            }
        }
    }
    out
}

/// Adds `incoming` to `list` without repeating a game; the first system
/// that listed a game keeps it.
pub fn merge(list: &mut Vec<Item>, incoming: Vec<Item>) -> Vec<Item> {
    let mut added = Vec::new();
    for item in incoming {
        if !list.iter().any(|i| i.feed.id == item.feed.id) && !added.iter().any(|i: &Item| i.feed.id == item.feed.id) {
            added.push(item);
        }
    }
    list.extend(added.iter().cloned());
    added
}

pub fn sort_az(items: &mut [Item]) {
    items.sort_by_key(|i| i.feed.title.to_lowercase());
}

/// "Thu, 12 Sep 2024 16:09:18 GMT" → 20240912160918, for ordering.
pub fn date_key(rfc2822: &str) -> u64 {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let parts: Vec<&str> = rfc2822.split_whitespace().collect();
    let [_, day, month, year, time, ..] = parts.as_slice() else { return 0 };
    let month = MONTHS.iter().position(|m| m == month).map_or(0, |m| m as u64 + 1);
    let hms: u64 = time.split(':').collect::<String>().parse().unwrap_or(0);
    let (day, year): (u64, u64) = (day.parse().unwrap_or(0), year.parse().unwrap_or(0));
    ((year * 100 + month) * 100 + day) * 1_000_000 + hms
}

/// Every word of the query appears in the title or the summary.
pub fn matches(query: &str, title: &str, text: &str) -> bool {
    let hay = format!("{} {}", title.to_lowercase(), text.to_lowercase());
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    !words.is_empty() && words.iter().all(|w| hay.contains(w.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_in_canonical_order() {
        let src = Source { system: "gb", filter: "tag-gameboy-rom", nsfw: false };
        assert_eq!(feed_url(&src, Sort::Popular, false, 1), "https://itch.io/games/tag-gameboy-rom.xml");
        assert_eq!(feed_url(&src, Sort::New, true, 2), "https://itch.io/games/newest/free/tag-gameboy-rom.xml?page=2");
        let nsfw = Source { nsfw: true, ..src };
        assert_eq!(feed_url(&nsfw, Sort::New, true, 1), "https://itch.io/games/newest/free/nsfw/tag-gameboy-rom.xml");
    }

    #[test]
    fn sources_follow_chip_settings_and_adult() {
        let s = Settings::from_json(&json!({"show_pico8": false}));
        let all = sources("all", &s, false);
        assert_eq!(all.len(), 5);
        assert!(all.iter().all(|x| !x.nsfw));
        let nes = sources("nes", &s, true);
        assert!(nes.len() >= 2 && nes.iter().all(|x| x.system == "nes"));
        assert!(nes.iter().any(|x| x.nsfw));
        assert!(sources("pico-8", &s, false).is_empty());
        assert!(sources("ports", &s, false).is_empty());
    }

    #[test]
    fn dates_order() {
        assert!(date_key("Thu, 12 Sep 2024 16:09:18 GMT") > date_key("Fri, 11 Dec 2020 02:30:01 GMT"));
        assert_eq!(date_key("garbage"), 0);
    }

    #[test]
    fn search_words() {
        assert!(matches("tobu GIRL", "Tobu Tobu Girl", ""));
        assert!(matches("platformer", "X", "An arcade platformer"));
        assert!(!matches("tobu boy", "Tobu Tobu Girl", ""));
        assert!(!matches("  ", "a", "b"));
    }
}
