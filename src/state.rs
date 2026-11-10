//! What the module remembers between openings, in `HOME/state.json`: the
//! answer to the age question and the games it installed. The launcher
//! keeps its own record of installed games (`rom.list`); ours only maps
//! them back to itch.io pages.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cache::write_atomic;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub system: String,
    /// The launcher's key for the game; empty for a port whose key the
    /// launcher did not give.
    pub game_key: String,
    #[serde(default)]
    pub upload_id: u64,
    #[serde(default)]
    pub etag: Option<String>,
    /// PortMaster port name, for ports.
    #[serde(default)]
    pub port: Option<String>,
}

/// A ROM fully downloaded into `HOME/downloads/`, waiting for "Install".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    /// Relative to `HOME`.
    pub file: String,
    pub system: String,
    pub upload_id: u64,
    #[serde(default)]
    pub etag: Option<String>,
    pub size: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub adult_confirmed: bool,
    /// By catalog item id (`author/slug`, or `port:<name>`).
    #[serde(default)]
    pub installed: BTreeMap<String, Installed>,
    /// Ports the launcher refused to install because PortMaster already
    /// has them (installed outside the app; never removed by us).
    #[serde(default)]
    pub external_ports: BTreeSet<String>,
    /// Downloads finished and not installed yet.
    #[serde(default)]
    pub ready: BTreeMap<String, Ready>,
    /// Downloads started and not finished: their partial file resumes.
    #[serde(default)]
    pub partial: BTreeSet<String>,
    /// Installed games whose page offers a newer file.
    #[serde(default)]
    pub updates: BTreeSet<String>,
    /// When the installed games were last checked for one (seconds since 1970).
    #[serde(default)]
    pub updates_checked: u64,
    #[serde(skip)]
    path: PathBuf,
}

impl State {
    pub fn load(home: &Path) -> State {
        let path = home.join("state.json");
        let mut state: State =
            std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        // A download whose file went away is no longer ready.
        state.ready.retain(|_, r| home.join(&r.file).is_file());
        state.path = path;
        state
    }

    pub fn save(&self) {
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            if let Err(e) = write_atomic(&self.path, &json) {
                eprintln!("itchio: cannot save state: {e}");
            }
        }
    }

    /// Keeps only the games the launcher still has. `keys` are the
    /// `game_key`s it listed; `ports` the port names. Returns true if
    /// something was dropped.
    pub fn retain_present(&mut self, keys: &[String], ports: Option<&[String]>) -> bool {
        let before = self.installed.len();
        self.installed.retain(|_, g| match (&g.port, ports) {
            (Some(name), Some(list)) => list.contains(name),
            (Some(_), None) => true,
            (None, _) => keys.contains(&g.game_key),
        });
        before != self.installed.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::tests::temp_home;

    #[test]
    fn round_trip_and_retain() {
        let home = temp_home("state");
        let mut s = State::load(&home);
        assert!(!s.adult_confirmed);
        s.installed.insert(
            "a/b".into(),
            Installed { system: "gb".into(), game_key: "gb/B.gb".into(), upload_id: 1, etag: None, port: None },
        );
        s.installed.insert(
            "port:x.zip".into(),
            Installed { system: "ports".into(), game_key: String::new(), upload_id: 0, etag: None, port: Some("x.zip".into()) },
        );
        s.adult_confirmed = true;
        s.save();
        let mut again = State::load(&home);
        assert!(again.adult_confirmed);
        assert_eq!(again.installed.len(), 2);
        assert!(!again.retain_present(&["gb/B.gb".into()], None));
        assert!(again.retain_present(&[], Some(&[])));
        assert!(again.installed.is_empty());
    }
}
