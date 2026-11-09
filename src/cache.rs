//! Files under `HOME/cache`: lists, game pages (parsed), the PortMaster
//! catalog (filtered) and images. Every entry has an age; a fresh one is
//! used without asking the network, a stale one only when the network fails.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

pub const LIST_AGE: Duration = Duration::from_secs(6 * 3600);
pub const DETAIL_AGE: Duration = Duration::from_secs(24 * 3600);
pub const PORTS_AGE: Duration = Duration::from_secs(24 * 3600);
pub const IMAGE_AGE: Duration = Duration::from_secs(30 * 24 * 3600);

/// Version of what we write from parsed pages (lists, game pages, the
/// PortMaster catalog). Raise it whenever a parser changes what it keeps,
/// so pages cached by an older version are read again instead of showing
/// the old result. 2: descriptions with table rows as lines; 3: ports carry
/// PortMaster's picture.
pub const FORMAT: u32 = 3;

/// Where parsed data of the current format lives, under `HOME/cache`.
pub fn data(rel: &str) -> String {
    format!("v{FORMAT}/{rel}")
}

/// Images and texts older than this are deleted at start.
const PRUNE_AGE: Duration = Duration::from_secs(45 * 24 * 3600);

#[derive(Debug, Clone)]
pub struct Cache {
    home: PathBuf,
}

pub struct Hit {
    pub text: String,
    pub fresh: bool,
}

impl Cache {
    pub fn new(home: &Path) -> Self {
        Cache { home: home.to_path_buf() }
    }

    pub fn dir(&self) -> PathBuf {
        self.home.join("cache")
    }

    /// `rel` is relative to `HOME/cache`.
    pub fn read(&self, rel: &str, max_age: Duration) -> Option<Hit> {
        let path = self.dir().join(rel);
        let age = age_of(&path)?;
        let text = fs::read_to_string(&path).ok()?;
        Some(Hit { text, fresh: age <= max_age })
    }

    pub fn write(&self, rel: &str, data: &[u8]) -> std::io::Result<()> {
        write_atomic(&self.dir().join(rel), data)
    }

    /// The cached image for `stem` (`covers/<key>`), whatever its format,
    /// as a path relative to `HOME`, if it is young enough.
    pub fn image(&self, stem: &str) -> Option<String> {
        ["png", "jpg", "webp"].iter().find_map(|ext| {
            let rel = format!("cache/{stem}.{ext}");
            let age = age_of(&self.home.join(&rel))?;
            (age <= IMAGE_AGE).then_some(rel)
        })
    }

    /// Stores image bytes under `stem` with the extension of their real
    /// format; anything but PNG, JPEG or WebP is refused (the launcher
    /// draws only those). Returns the path relative to `HOME`.
    pub fn put_image(&self, stem: &str, bytes: &[u8]) -> Option<String> {
        let ext = image_format(bytes)?;
        let rel = format!("cache/{stem}.{ext}");
        write_atomic(&self.home.join(&rel), bytes).ok()?;
        Some(rel)
    }

    pub fn clear(&self) -> std::io::Result<()> {
        match fs::remove_dir_all(self.dir()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Deletes parsed data of other formats (and of the first version,
    /// which had no format folder) and anything too old.
    pub fn prune(&self) {
        let dir = self.dir();
        let current = format!("v{FORMAT}");
        for old in ["lists", "games", "ports.json"] {
            let path = dir.join(old);
            let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let versioned = name.strip_prefix('v').is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
                if versioned && name != current {
                    let _ = fs::remove_dir_all(e.path());
                }
            }
        }
        prune_dir(&dir);
    }
}

fn prune_dir(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(t) if t.is_dir() => prune_dir(&path),
            Ok(t) if t.is_file()
                && age_of(&path).is_some_and(|a| a > PRUNE_AGE) => {
                    let _ = fs::remove_file(&path);
                }
            _ => {}
        }
    }
}

fn age_of(path: &Path) -> Option<Duration> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(SystemTime::now().duration_since(modified).unwrap_or_default())
}

pub fn image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    fs::rename(&tmp, path)
}

/// `author/slug` → a file name stem (`.` is not allowed in either part).
pub fn key(id: &str) -> String {
    id.replace('/', ".")
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn temp_home(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("archr-itchio-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_write_and_freshness() {
        let home = temp_home("cache");
        let c = Cache::new(&home);
        assert!(c.read("lists/x.json", LIST_AGE).is_none());
        c.write("lists/x.json", b"[1]").unwrap();
        let hit = c.read("lists/x.json", LIST_AGE).unwrap();
        assert!(hit.fresh);
        assert_eq!(hit.text, "[1]");
        assert!(!c.read("lists/x.json", Duration::ZERO).unwrap().fresh || cfg!(windows));
        c.clear().unwrap();
        assert!(c.read("lists/x.json", LIST_AGE).is_none());
    }

    #[test]
    fn prune_drops_other_formats_and_keeps_images() {
        let home = temp_home("prune");
        let c = Cache::new(&home);
        c.write("games/a.b.json", b"{}").unwrap();
        c.write("ports.json", b"[]").unwrap();
        c.write("v1/games/a.b.json", b"{}").unwrap();
        c.write(&data("games/a.b.json"), b"{}").unwrap();
        c.put_image("covers/a.b", b"\x89PNG\r\n\x1a\nrest").unwrap();
        c.prune();
        assert!(!home.join("cache/games").exists());
        assert!(!home.join("cache/ports.json").exists());
        assert!(!home.join("cache/v1").exists());
        assert!(c.read(&data("games/a.b.json"), LIST_AGE).is_some());
        assert!(c.image("covers/a.b").is_some());
    }

    #[test]
    fn images_by_real_format() {
        let home = temp_home("images");
        let c = Cache::new(&home);
        assert_eq!(c.put_image("covers/a.b", b"GIF89a...."), None);
        let rel = c.put_image("covers/a.b", b"\x89PNG\r\n\x1a\nrest").unwrap();
        assert_eq!(rel, "cache/covers/a.b.png");
        assert_eq!(c.image("covers/a.b").as_deref(), Some("cache/covers/a.b.png"));
        assert!(home.join(&rel).exists());
    }
}
