//! The module's settings (written by the launcher, read here) and the
//! content filter they drive.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Popular,
    New,
    Az,
}

impl Sort {
    pub fn parse(s: &str) -> Sort {
        match s {
            "new" => Sort::New,
            "az" => Sort::Az,
            _ => Sort::Popular,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Sort::Popular => "popular",
            Sort::New => "new",
            Sort::Az => "az",
        }
    }

    pub fn next(self) -> Sort {
        match self {
            Sort::Popular => Sort::New,
            Sort::New => Sort::Az,
            Sort::Az => Sort::Popular,
        }
    }
}

/// Chip ids, in order: the six systems and PortMaster.
pub const CHIPS: &[&str] = &["gb", "gbc", "gba", "nes", "megadrive", "pico-8", "ports"];

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// The switch as the user set it. Adult content shows only when this is
    /// on *and* the age confirmation was answered yes (see `App`).
    pub adult: bool,
    pub violence: bool,
    pub paid: bool,
    pub sort: Sort,
    hidden: Vec<&'static str>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { adult: false, violence: true, paid: true, sort: Sort::Popular, hidden: Vec::new() }
    }
}

/// The settings key of the "show this system" check for a chip.
pub fn show_key(chip: &str) -> String {
    format!("show_{}", chip.replace('-', ""))
}

impl Settings {
    pub fn from_json(v: &Value) -> Settings {
        let flag = |k: &str, default: bool| v.get(k).and_then(Value::as_bool).unwrap_or(default);
        Settings {
            adult: flag("adult", false),
            violence: flag("violence", true),
            paid: flag("paid", true),
            sort: Sort::parse(v.get("sort").and_then(Value::as_str).unwrap_or("popular")),
            hidden: CHIPS.iter().copied().filter(|c| !flag(&show_key(c), true)).collect(),
        }
    }

    /// Applies one `settings.changed`; true when the catalog must reload.
    pub fn apply(&mut self, key: &str, value: &Value) -> bool {
        let mut obj = self.to_json();
        obj[key] = value.clone();
        let before = self.clone();
        *self = Settings::from_json(&obj);
        *self != before
    }

    fn to_json(&self) -> Value {
        let mut v = serde_json::json!({
            "adult": self.adult, "violence": self.violence, "paid": self.paid, "sort": self.sort.key(),
        });
        for c in CHIPS {
            v[show_key(c)] = Value::Bool(!self.hidden.contains(c));
        }
        v
    }

    pub fn shows(&self, chip: &str) -> bool {
        !self.hidden.contains(&chip)
    }

    pub fn chips(&self) -> Vec<&'static str> {
        CHIPS.iter().copied().filter(|c| self.shows(c)).collect()
    }
}

/// What we know about one game's content. `None` = not known yet (the
/// game page was not read).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Content {
    pub adult: Option<bool>,
    pub violent: Option<bool>,
    pub paid: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hidden {
    Adult,
    Violence,
    Paid,
}

/// Why a game is hidden, if it is. Unknown content is shown: the filters
/// follow the authors' own marks on itch.io, which may be missing.
pub fn hidden(s: &Settings, adult_allowed: bool, c: Content) -> Option<Hidden> {
    if c.adult == Some(true) && !adult_allowed {
        Some(Hidden::Adult)
    } else if c.violent == Some(true) && !s.violence {
        Some(Hidden::Violence)
    } else if c.paid == Some(true) && !s.paid {
        Some(Hidden::Paid)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_keep_only_adult_off() {
        let s = Settings::from_json(&json!({}));
        assert_eq!(s, Settings::default());
        assert!(!s.adult && s.violence && s.paid);
        assert_eq!(s.chips(), CHIPS.to_vec());
    }

    #[test]
    fn hidden_systems_and_sort() {
        let s = Settings::from_json(&json!({"show_pico8": false, "show_ports": false, "sort": "new"}));
        assert_eq!(s.chips(), vec!["gb", "gbc", "gba", "nes", "megadrive"]);
        assert_eq!(s.sort, Sort::New);
    }

    #[test]
    fn apply_reports_changes() {
        let mut s = Settings::default();
        assert!(!s.apply("violence", &json!(true)));
        assert!(s.apply("violence", &json!(false)));
        assert!(!s.violence);
        assert!(s.apply("show_gb", &json!(false)));
        assert!(!s.shows("gb"));
    }

    #[test]
    fn filter() {
        let s = Settings { violence: false, paid: false, ..Settings::default() };
        let adult = Content { adult: Some(true), ..Content::default() };
        assert_eq!(hidden(&s, false, adult), Some(Hidden::Adult));
        assert_eq!(hidden(&s, true, adult), None);
        assert_eq!(hidden(&s, true, Content { violent: Some(true), ..adult }), Some(Hidden::Violence));
        assert_eq!(hidden(&s, false, Content { paid: Some(true), ..Content::default() }), Some(Hidden::Paid));
        assert_eq!(hidden(&s, false, Content::default()), None);
        assert_eq!(hidden(&Settings::default(), false, Content { violent: Some(true), paid: Some(true), adult: None }), None);
    }
}
