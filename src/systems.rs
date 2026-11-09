//! The systems the app installs into, and which download fits which one.
//!
//! Extensions follow the launcher's systems catalog (`es_systems.cfg` of the
//! RK3326 image). `.zip` and `.7z` are accepted there too, but a zip upload
//! on itch.io is just as often a PC build or a manual, so we only take the
//! ROM out of a zip ourselves (see `zip.rs`) and never install the archive.

#[derive(Debug, PartialEq, Eq)]
pub struct System {
    /// The launcher's system id.
    pub id: &'static str,
    /// Chip label; short names are the same in every language.
    pub label: &'static str,
    /// itch.io browse filters merged into this system's catalog, main one
    /// first. Plain platform tags (`tag-nes`, 2,243 games on 2026-11-09)
    /// are mostly PC games in a retro style; ROM tags and "homebrew"
    /// intersections are what carry downloadable ROMs.
    pub feeds: &'static [&'static str],
    /// ROM extensions, in order of preference, lower case.
    pub extensions: &'static [&'static str],
}

pub const SYSTEMS: &[System] = &[
    System { id: "gb", label: "GB", feeds: &["tag-gameboy-rom"], extensions: &[".gb"] },
    System { id: "gbc", label: "GBC", feeds: &["tag-gameboy-color", "tag-gbc"], extensions: &[".gbc"] },
    System { id: "gba", label: "GBA", feeds: &["tag-gameboy-advance/tag-homebrew", "tag-gba-rom"], extensions: &[".gba"] },
    System { id: "nes", label: "NES", feeds: &["tag-nes-rom", "tag-homebrew/tag-nes"], extensions: &[".nes", ".unif", ".unf"] },
    System {
        id: "megadrive",
        label: "Mega Drive",
        feeds: &["tag-homebrew/tag-sega-genesis", "tag-homebrew/tag-mega-drive"],
        extensions: &[".md", ".gen", ".smd", ".bin", ".sg"],
    },
    System { id: "pico-8", label: "PICO-8", feeds: &["made-with-pico-8"], extensions: &[".p8.png", ".p8"] },
];

/// Extensions too generic to trust on their own: a `.bin` is a Mega Drive
/// ROM only when the game came from the Mega Drive catalog.
const AMBIGUOUS: &[&str] = &[".bin", ".sg"];

pub fn by_id(id: &str) -> Option<&'static System> {
    SYSTEMS.iter().find(|s| s.id == id)
}

/// The system a file name belongs to, given the catalog the game came from.
/// `.gb` and `.gbc` decide between GB and GBC by themselves: a GB Studio
/// game in colour is a GBC game even when it was listed as Game Boy.
pub fn system_for_file(name: &str, listed: &str) -> Option<&'static System> {
    let lower = name.to_ascii_lowercase();
    let matches = |s: &System| s.extensions.iter().any(|e| lower.ends_with(e));
    if let Some(s) = by_id(listed).filter(|s| matches(s)) {
        return Some(s);
    }
    SYSTEMS
        .iter()
        .filter(|s| matches(s))
        .find(|s| !s.extensions.iter().any(|e| lower.ends_with(e) && AMBIGUOUS.contains(e)))
}

/// Rank of a file for a system: lower is better, `None` means it does not fit.
pub fn rank(name: &str, system: &System) -> Option<usize> {
    let lower = name.to_ascii_lowercase();
    system.extensions.iter().position(|e| lower.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gb_and_gbc_decide_by_extension() {
        assert_eq!(system_for_file("Opossum Country.gbc", "gb").unwrap().id, "gbc");
        assert_eq!(system_for_file("tobu.GB", "gbc").unwrap().id, "gb");
    }

    #[test]
    fn ambiguous_extensions_need_the_catalog() {
        assert_eq!(system_for_file("game.bin", "megadrive").unwrap().id, "megadrive");
        assert!(system_for_file("game.bin", "gb").is_none());
        assert_eq!(system_for_file("sonic.md", "gb").unwrap().id, "megadrive");
    }

    #[test]
    fn pico8_needs_the_cart_suffix() {
        assert_eq!(system_for_file("celeste.p8.png", "pico-8").unwrap().id, "pico-8");
        assert_eq!(system_for_file("celeste.p8", "nes").unwrap().id, "pico-8");
        assert!(system_for_file("screenshot.png", "pico-8").is_none());
    }

    #[test]
    fn non_roms_do_not_fit() {
        for name in ["game.zip", "Game Boy rom (includes PDF manual)", "game.exe", "manual.pdf", "game.html"] {
            assert!(system_for_file(name, "gb").is_none(), "{name}");
        }
    }

    #[test]
    fn preference_order() {
        let p8 = by_id("pico-8").unwrap();
        assert!(rank("a.p8.png", p8) < rank("a.p8", p8));
        assert_eq!(rank("a.gba", p8), None);
    }
}
