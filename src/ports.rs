//! itch.io games that run through PortMaster, from PortMaster's public
//! catalog (`ports.json` of the latest PortMaster-New release).
//!
//! We only read the catalog. Installing is the launcher's job: it runs
//! PortMaster's own installer, which downloads, checks and sets up the port
//! and its runtimes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::feed;

pub const CATALOG_URL: &str = "https://github.com/PortsMaster/PortMaster-New/releases/latest/download/ports.json";

/// Each port's folder in PortMaster's repository holds the catalog's
/// picture (`attr.image`): one small file, the list cover of a port.
const PICTURES: &str = "https://raw.githubusercontent.com/PortsMaster/PortMaster-New/main/ports/";

/// The catalog is about 2.5 MB; refuse anything far bigger.
pub const MAX_CATALOG: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Port {
    /// The catalog key, e.g. `100liljumps.zip`; what `port.install` takes.
    pub name: String,
    pub title: String,
    pub description: String,
    pub porters: Vec<String>,
    pub genres: Vec<String>,
    /// The itch.io page and its `author/slug`.
    pub itch_url: String,
    pub itch_id: String,
    /// PortMaster's own word: `full`, `free`, `demo`, `paid`, or empty.
    pub availability: String,
    /// Device requirements PortMaster lists (`power`, `!lowres`, …).
    pub requirements: Vec<String>,
    pub size: u64,
    pub updated: String,
    /// PortMaster's picture of the port (its cover, else its screenshot).
    pub picture: Option<String>,
}

#[derive(Deserialize)]
struct Catalog {
    ports: BTreeMap<String, Entry>,
}

#[derive(Deserialize)]
struct Entry {
    attr: Attr,
    #[serde(default, deserialize_with = "or_default")]
    source: Source,
}

#[derive(Deserialize)]
struct Attr {
    #[serde(default, deserialize_with = "or_default")]
    title: String,
    #[serde(default, deserialize_with = "or_default")]
    porter: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    desc: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    inst: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    genres: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    rtr: bool,
    #[serde(default, deserialize_with = "or_default")]
    store: Option<Vec<Store>>,
    #[serde(default, deserialize_with = "or_default")]
    availability: Option<String>,
    #[serde(default, deserialize_with = "or_default")]
    reqs: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    arch: Option<Vec<String>>,
    #[serde(default, deserialize_with = "or_default")]
    image: Image,
}

#[derive(Deserialize, Default)]
struct Image {
    #[serde(default, deserialize_with = "or_default")]
    covers: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    screenshot: Option<String>,
}

/// `<folder>/<file>` in PortMaster's repository, for plain names only.
fn picture_url(name: &str, image: &Image) -> Option<String> {
    let folder = name.strip_suffix(".zip").unwrap_or(name);
    let file = image.covers.first().or(image.screenshot.as_ref())?;
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
    (plain(folder) && plain(file)).then(|| format!("{PICTURES}{folder}/{file}"))
}

#[derive(Deserialize)]
struct Store {
    #[serde(default, deserialize_with = "or_default")]
    gameurl: Option<String>,
}

#[derive(Deserialize, Default)]
struct Source {
    #[serde(default, deserialize_with = "or_default")]
    size: u64,
    #[serde(default, deserialize_with = "or_default")]
    date_updated: String,
}

/// `null` in the catalog means "not set", like a missing field.
fn or_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Ready-to-run aarch64 ports of itch.io games, sorted by title.
pub fn parse(json: &str) -> Result<Vec<Port>, String> {
    let catalog: Catalog = serde_json::from_str(json).map_err(|e| format!("ports.json: {e}"))?;
    let mut ports: Vec<Port> = catalog
        .ports
        .into_iter()
        .filter(|(_, e)| e.attr.rtr)
        .filter(|(_, e)| e.attr.arch.as_ref().is_none_or(|a| a.is_empty() || a.iter().any(|x| x == "aarch64")))
        .filter_map(|(name, e)| {
            let a = e.attr;
            let desc = a.desc.unwrap_or_default();
            let itch_url = a
                .store
                .unwrap_or_default()
                .into_iter()
                .filter_map(|s| s.gameurl)
                .find(|u| feed::game_id(u).is_some())
                .or_else(|| find_itch_link(&desc))
                .or_else(|| find_itch_link(a.inst.as_deref().unwrap_or("")))?;
            let itch_url = itch_url.trim_end_matches('/').to_string();
            Some(Port {
                picture: picture_url(&name, &a.image),
                itch_id: feed::game_id(&itch_url)?,
                title: if a.title.is_empty() { name.trim_end_matches(".zip").to_string() } else { a.title },
                name,
                description: desc,
                porters: a.porter,
                genres: a.genres,
                itch_url,
                availability: a.availability.unwrap_or_default(),
                requirements: a.reqs,
                size: e.source.size,
                updated: e.source.date_updated,
            })
        })
        .collect();
    ports.sort_by_key(|p| p.title.to_lowercase());
    Ok(ports)
}

fn find_itch_link(text: &str) -> Option<String> {
    let mut from = 0;
    while let Some(pos) = text[from..].find("https://") {
        let start = from + pos;
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\'' | '>' | ','))
            .map_or(text.len(), |e| start + e);
        let url = text[start..end].trim_end_matches(['.', '/']);
        if feed::game_id(url).is_some() {
            return Some(url.to_string());
        }
        from = end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures() {
        let image = |covers: &[&str], shot: Option<&str>| Image {
            covers: covers.iter().map(|s| s.to_string()).collect(),
            screenshot: shot.map(str::to_string),
        };
        let base = "https://raw.githubusercontent.com/PortsMaster/PortMaster-New/main/ports/";
        assert_eq!(picture_url("a.zip", &image(&["cover.png"], Some("screenshot.png"))), Some(format!("{base}a/cover.png")));
        assert_eq!(picture_url("a.zip", &image(&[], Some("screenshot.jpg"))), Some(format!("{base}a/screenshot.jpg")));
        assert_eq!(picture_url("a.zip", &image(&[], None)), None);
        assert_eq!(picture_url("a.zip", &image(&["../x.png"], None)), None);
        assert_eq!(picture_url("../a.zip", &image(&["c.png"], None)), None);
    }

    #[test]
    fn links_in_text() {
        assert_eq!(
            find_itch_link("Get it at https://koliao.itch.io/100-lil-jumps. Then copy.").as_deref(),
            Some("https://koliao.itch.io/100-lil-jumps")
        );
        assert_eq!(find_itch_link("see https://store.steampowered.com/app/1"), None);
    }
}
