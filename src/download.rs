//! The free download flow, as the site's own "Download" button runs it:
//!
//! 1. `POST <game>/download_url` with the game page's CSRF token and
//!    `suggested_amount=0` → `{"url": "<game>/download/<key>"}`, or
//!    `{"errors": [...]}` for a game that must be bought;
//! 2. `GET` that page → the uploads (`data-upload_id`, name, size) and a new
//!    CSRF token;
//! 3. `POST <game>/file/<upload_id>` with that token and the numeric id
//!    inside the key → `{"url": "<CDN url>"}`, valid for 60 seconds;
//! 4. `GET` the CDN url (it honours `Range`, and names the real file in
//!    `Content-Disposition`).
//!
//! This file holds the parsing and the choice of upload; the requests are in
//! `itch.rs`.

use base64::Engine;
use serde_json::Value;

use crate::game::meta_value;
use crate::html::{self, tags};
use crate::systems::{self, System};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub id: u64,
    pub name: String,
    /// Approximate size from the page ("3.8 MB"), in bytes.
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadPage {
    pub csrf: String,
    pub uploads: Vec<Upload>,
}

/// The launcher installs files of up to 64 MiB.
pub const MAX_FILE: u64 = 64 * 1024 * 1024;

/// Uploads that are never a ROM, whatever the catalog says.
const NOT_ROMS: &[&str] = &[
    ".exe", ".msi", ".apk", ".dmg", ".app", ".deb", ".rpm", ".appimage", ".html", ".pdf", ".txt", ".png", ".jpg", ".rar",
    ".7z", ".tar.gz", ".pck", ".love", ".x86_64",
];

/// `{"url": "..."}` from `download_url` or `file/<id>`; the site's own
/// error message otherwise.
pub fn json_url(body: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("itch.io answer: {e}"))?;
    if let Some(url) = v.get("url").and_then(Value::as_str).filter(|u| u.starts_with("https://")) {
        return Ok(url.to_string());
    }
    let errors = v.get("errors").and_then(Value::as_array).map(|a| {
        a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")
    });
    Err(errors.filter(|e| !e.is_empty()).unwrap_or_else(|| "itch.io gave no download link".into()))
}

/// The numeric id inside the download key (`<base64 json>.<signature>`,
/// percent-encoded as the last path segment). The file request wants this
/// number, not the key itself.
pub fn key_id(download_url: &str) -> Option<u64> {
    let segment = download_url.rsplit('/').next()?;
    let decoded = percent_decode(segment);
    let payload = decoded.split('.').next()?;
    let engine = base64::engine::general_purpose::STANDARD_NO_PAD;
    let bytes = engine.decode(payload.trim_end_matches('=')).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v.get("id")?.as_u64()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_page(page: &str) -> Result<DownloadPage, String> {
    let csrf = meta_value(page, "csrf_token").ok_or("download page: no csrf token")?;
    let mut uploads = Vec::new();
    for up in tags(page, "div").filter(|t| t.has_class("upload")) {
        let block = html::inner(page, up.end, "div");
        let Some(id) = tags(block, "a")
            .find(|t| t.has_class("download_btn"))
            .and_then(|t| t.attr("data-upload_id"))
            .and_then(|id| id.parse().ok())
        else {
            continue;
        };
        let name = tags(block, "strong")
            .find(|t| t.has_class("name"))
            .and_then(|t| t.attr("title").or_else(|| Some(html::to_text(html::inner(block, t.end, "strong")))))
            .unwrap_or_default();
        let size = tags(block, "span")
            .find(|t| t.has_class("file_size"))
            .and_then(|t| parse_size(&html::to_text(html::inner(block, t.end, "span"))));
        uploads.push(Upload { id, name, size });
    }
    if uploads.is_empty() && !page.contains("class=\"uploads\"") {
        return Err("download page: no upload list".into());
    }
    Ok(DownloadPage { csrf, uploads })
}

/// "3.8 MB", "512 kB", "1 GB" → bytes (rounded up a little, as the page
/// rounds down).
pub fn parse_size(text: &str) -> Option<u64> {
    let mut parts = text.split_whitespace();
    let n: f64 = parts.next()?.replace(',', ".").parse().ok()?;
    let unit = match parts.next()?.to_ascii_lowercase().as_str() {
        "bytes" | "b" => 1.0,
        "kb" => 1024.0,
        "mb" => 1024.0 * 1024.0,
        "gb" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((n * unit * 1.05) as u64)
}

/// What to try for a game listed under `listed`, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Candidate {
    /// The upload's name already says which system it is for.
    Rom(Upload, &'static System),
    /// A `.zip`, or a name without an extension ("Game Boy rom (includes
    /// manual)"): the real file name comes from the CDN, and a zip is opened
    /// to look for a ROM inside.
    Maybe(Upload),
}

/// At most this many unnamed uploads are probed for one game.
const MAX_PROBES: usize = 3;

pub fn candidates(uploads: &[Upload], listed: &str, enabled: &dyn Fn(&str) -> bool) -> Vec<Candidate> {
    let fits = |u: &Upload| u.size.map(|s| s <= MAX_FILE).unwrap_or(true);
    let mut roms: Vec<(bool, usize, Candidate)> = uploads
        .iter()
        .filter(|u| fits(u))
        .filter_map(|u| {
            let system = systems::system_for_file(&u.name, listed).filter(|s| enabled(s.id))?;
            let rank = systems::rank(&u.name, system).unwrap_or(usize::MAX);
            Some((system.id != listed, rank, Candidate::Rom(u.clone(), system)))
        })
        .collect();
    roms.sort_by_key(|(other, rank, _)| (*other, *rank));
    let maybes = uploads
        .iter()
        .filter(|u| fits(u))
        .filter(|u| systems::system_for_file(&u.name, listed).is_none())
        .filter(|u| {
            let lower = u.name.to_ascii_lowercase();
            lower.ends_with(".zip") || !NOT_ROMS.iter().any(|e| lower.ends_with(e)) && !has_extension(&lower)
        })
        .take(MAX_PROBES)
        .map(|u| Candidate::Maybe(u.clone()));
    roms.into_iter().map(|(_, _, c)| c).chain(maybes).collect()
}

/// The page still has a file the app could install for `system` (a ROM of
/// it, or an archive that may hold one).
pub fn has_file_for(uploads: &[Upload], system: &str) -> bool {
    !candidates(uploads, system, &|s| s == system).is_empty()
}

/// "name.ext" with a short alphanumeric extension and no spaces after the dot.
fn has_extension(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| (1..=8).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or(false)
}

/// `attachment; filename="tobutobugirl.zip"` → `tobutobugirl.zip`, without
/// any directory part.
pub fn disposition_name(header: &str) -> Option<String> {
    let at = header.find("filename=")?;
    let value = header[at + 9..].split(';').next()?.trim().trim_matches('"');
    let name = value.rsplit(['/', '\\']).next()?.trim();
    (!name.is_empty() && name != "." && name != "..").then(|| name.to_string())
}

/// A file name safe to create inside `downloads/`.
pub fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "download".into()
    } else {
        cleaned.chars().take(120).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(id: u64, name: &str, size: Option<u64>) -> Upload {
        Upload { id, name: name.into(), size }
    }

    #[test]
    fn key_id_from_signed_url() {
        let url = "https://tangramgames.itch.io/tobutobugirl/download/eyJpZCI6Nzg0MDgsImV4cGlyZXMiOjE3OTQyMzU0Mjl9.%2BiuRAMyEPZeNYWDUtcNsvOwlEb4%3D";
        assert_eq!(key_id(url), Some(78408));
        let padded = "https://benjelter.itch.io/opossum-country/download/eyJleHBpcmVzIjoxNzk0MjM1NDkxLCJpZCI6ODUwODkyfQ%3D%3D.5VZQjM%2BjpItyBnAukr%2FGtEiOePE%3D";
        assert_eq!(key_id(padded), Some(850892));
        assert_eq!(key_id("https://a.itch.io/b/download/garbage"), None);
    }

    #[test]
    fn json_answers() {
        assert_eq!(json_url(r#"{"url":"https:\/\/a.itch.io\/b\/download\/k"}"#).unwrap(), "https://a.itch.io/b/download/k");
        assert_eq!(json_url(r#"{"errors":["you must buy this game to download"]}"#).unwrap_err(), "you must buy this game to download");
        assert!(json_url("<html>").is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("512 kB"), Some(550502));
        assert!(parse_size("3.8 MB").unwrap() > 3_900_000);
        assert_eq!(parse_size("big"), None);
    }

    #[test]
    fn roms_first_then_probes_and_never_pc_builds() {
        let all = |_: &str| true;
        let uploads = vec![
            up(1, "game-windows.exe", None),
            up(2, "Game Boy rom (includes PDF manual)", Some(4_000_000)),
            up(3, "game.gbc", Some(1_000_000)),
            up(4, "game.gb", Some(1_000_000)),
            up(5, "game-web.zip", Some(9_000_000)),
            up(6, "manual.pdf", None),
            up(7, "huge.zip", Some(200 * 1024 * 1024)),
        ];
        let c = candidates(&uploads, "gb", &all);
        let ids: Vec<u64> = c
            .iter()
            .map(|c| match c {
                Candidate::Rom(u, _) | Candidate::Maybe(u) => u.id,
            })
            .collect();
        assert_eq!(ids, vec![4, 3, 2, 5]);
        assert!(matches!(&c[1], Candidate::Rom(_, s) if s.id == "gbc"));
    }

    #[test]
    fn disabled_systems_are_skipped() {
        let no_gbc = |s: &str| s != "gbc";
        let c = candidates(&[up(3, "game.gbc", None)], "gb", &no_gbc);
        assert!(c.is_empty());
    }

    #[test]
    fn disposition() {
        assert_eq!(disposition_name(r#"attachment; filename="tobutobugirl.zip""#).as_deref(), Some("tobutobugirl.zip"));
        assert_eq!(disposition_name(r#"attachment; filename="../../etc/x.gb""#).as_deref(), Some("x.gb"));
        assert_eq!(disposition_name("inline"), None);
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("../Opossum: Country.gbc"), "_Opossum_ Country.gbc");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name(""), "download");
    }

    #[test]
    fn a_replaced_upload_counts_only_with_a_file_for_the_system() {
        let up = |id, name: &str| Upload { id, name: name.into(), size: Some(1000) };
        assert!(has_file_for(&[up(2, "tobu-v2.gb")], "gb"));
        assert!(has_file_for(&[up(2, "tobu.zip")], "gb"));
        assert!(!has_file_for(&[up(2, "tobu-windows.exe"), up(3, "manual.pdf")], "gb"));
        assert!(!has_file_for(&[], "gb"));
    }

}
