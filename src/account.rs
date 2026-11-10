//! The user's itch.io account, for the games they bought.
//!
//! Signing in is itch.io's QR code login (OAuth device authorization grant
//! with PKCE, <https://itch.io/docs/api/oauth>): the app asks for a login,
//! the launcher draws the address as a QR code with a short code, the user
//! approves it on their phone, and the app trades the result for an API key.
//! Nothing is typed on the console. Until itch.io approves ArchR's OAuth
//! application for this flow, the start answers 404; an API key typed in the
//! module's settings (a secret row) works meanwhile.
//!
//! The key is kept in `HOME/account.json` (mode 0600, the module's own
//! user) and only ever sent to `https://api.itch.io/` (see `http.rs`).

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// ArchR's OAuth application on itch.io ("Itch.io for Arch R Linux").
/// Public: the device flow has no client secret.
pub const CLIENT_ID: &str = "1dd2c8d4056e4fdec26511e144482da3";
/// What the app needs: the user's name, what they own, and its files.
pub const SCOPES: &str = "profile:me profile:owned game:view:uploads";
/// The redirect of the device flow: the result is polled for.
pub const REDIRECT: &str = "urn:itchio:poll";
pub const API: &str = "https://api.itch.io";

/// PKCE for one login attempt: the verifier stays on the device, only the
/// challenge leaves it first.
#[derive(Debug, Clone)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn new() -> std::io::Result<Pkce> {
        let mut bytes = [0u8; 32];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
            .map_err(|_| std::io::Error::other("no random numbers"))?;
        Ok(Pkce::from_verifier(URL_SAFE_NO_PAD.encode(bytes)))
    }

    pub fn from_verifier(verifier: String) -> Pkce {
        let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
        Pkce { challenge: URL_SAFE_NO_PAD.encode(digest.as_ref()), verifier }
    }
}

/// A login waiting for the user's phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    pub device_code: String,
    pub user_code: String,
    /// What the QR code holds.
    pub url: String,
    pub interval: u64,
    pub expires_in: u64,
}

pub fn parse_started(body: &str) -> Option<Started> {
    let v: Value = serde_json::from_str(body).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let url = s("verification_uri_complete").filter(|u| u.starts_with("https://itch.io/"))?;
    Some(Started {
        device_code: s("device_code").filter(|c| !c.is_empty())?,
        user_code: s("user_code").filter(|c| !c.is_empty() && c.len() <= 16)?,
        url,
        interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5).clamp(1, 60),
        expires_in: v.get("expires_in").and_then(Value::as_u64).unwrap_or(600).min(3600),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Pending,
    Approved(String),
    Denied,
    Expired,
}

pub fn parse_poll(body: &str) -> Option<Poll> {
    let v: Value = serde_json::from_str(body).ok()?;
    Some(match v.get("status")?.as_str()? {
        "pending" => Poll::Pending,
        "approved" => Poll::Approved(v.get("code")?.as_str()?.to_string()),
        "denied" => Poll::Denied,
        "expired" => Poll::Expired,
        _ => return None,
    })
}

/// `{"access_token": ...}` from the token exchange.
pub fn parse_token(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("access_token")?.as_str().filter(|t| !t.is_empty() && t.len() <= 256).map(str::to_string)
}

/// The name to show from `/profile` (`{"user": {...}}`).
pub fn parse_profile(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let user = v.get("user")?;
    user.get("display_name")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .or_else(|| user.get("username").and_then(Value::as_str))
        .map(|n| n.chars().take(64).collect())
}

/// One game the user owns (a download key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owned {
    pub key_id: u64,
    pub game_id: u64,
    pub title: String,
    pub url: String,
    pub cover: Option<String>,
    pub author: String,
}

/// One page of `/profile/owned-keys`: its games (a game page we can read)
/// and whether the page had any key at all. The last page holds
/// `owned_keys: {}`, not `[]`.
pub fn parse_owned(body: &str) -> Option<(Vec<Owned>, bool)> {
    let v: Value = serde_json::from_str(body).ok()?;
    let Some(keys) = v.get("owned_keys")?.as_array() else {
        return Some((Vec::new(), false));
    };
    let mut games = Vec::new();
    for k in keys {
        let game = &k["game"];
        let url = game["url"].as_str().unwrap_or("").replacen("http://", "https://", 1);
        let (Some(key_id), Some(game_id)) = (k["id"].as_u64(), game["id"].as_u64()) else { continue };
        if crate::feed::game_id(&url).is_none() {
            continue;
        }
        games.push(Owned {
            key_id,
            game_id,
            title: game["title"].as_str().unwrap_or("").chars().take(200).collect(),
            url,
            cover: game["cover_url"].as_str().filter(|u| u.starts_with("https://")).map(str::to_string),
            author: game["user"]["display_name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .or_else(|| game["user"]["username"].as_str())
                .unwrap_or("")
                .chars()
                .take(64)
                .collect(),
        });
    }
    Some((games, !keys.is_empty()))
}

/// `/games/<id>/uploads`: the files, as the free flow's uploads.
pub fn parse_uploads(body: &str) -> Option<Vec<crate::download::Upload>> {
    let v: Value = serde_json::from_str(body).ok()?;
    let list = v.get("uploads")?.as_array()?;
    Some(
        list.iter()
            .filter_map(|u| {
                Some(crate::download::Upload {
                    id: u["id"].as_u64()?,
                    name: u["filename"].as_str()?.to_string(),
                    size: u["size"].as_u64(),
                })
            })
            .collect(),
    )
}

/// `{"uuid": ...}` from `download-sessions`.
pub fn parse_session(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("uuid")?
        .as_str()
        .filter(|u| !u.is_empty() && u.len() <= 64 && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .map(str::to_string)
}

/// The signed-in account, as kept on the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub key: String,
    pub name: String,
    /// Seconds since 1970.
    pub since: u64,
    /// Typed in the settings rather than signed in with the phone.
    #[serde(default)]
    pub typed: bool,
}

impl Account {
    fn path(home: &Path) -> PathBuf {
        home.join("account.json")
    }

    pub fn load(home: &Path) -> Option<Account> {
        let text = std::fs::read_to_string(Account::path(home)).ok()?;
        serde_json::from_str::<Account>(&text).ok().filter(|a| !a.key.is_empty())
    }

    /// Written whole, readable by the module's user only.
    pub fn save(&self, home: &Path) -> std::io::Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = Account::path(home);
        let temp = path.with_extension("json.tmp");
        let mut file =
            std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?;
        file.write_all(&serde_json::to_vec(self).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&temp, &path)
    }

    pub fn remove(home: &Path) {
        let _ = std::fs::remove_file(Account::path(home));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636, appendix B.
        let p = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let a = Pkce::new().unwrap();
        assert_eq!(a.verifier.len(), 43);
        assert_ne!(a.verifier, Pkce::new().unwrap().verifier);
    }

    #[test]
    fn the_flow_answers() {
        let started = parse_started(r#"{"device_code":"Gm0k","user_code":"KX7T-4MPB","verification_uri":"https://itch.io/user/oauth/device","verification_uri_complete":"https://itch.io/user/oauth/device?code=tQ8w","expires_in":600,"interval":5}"#).unwrap();
        assert_eq!(started.user_code, "KX7T-4MPB");
        assert_eq!(started.url, "https://itch.io/user/oauth/device?code=tQ8w");
        assert!(parse_started(r#"{"device_code":"x","user_code":"y","verification_uri_complete":"https://evil.example/"}"#).is_none());
        assert_eq!(parse_poll(r#"{"status":"pending"}"#), Some(Poll::Pending));
        assert_eq!(parse_poll(r#"{"status":"approved","code":"hWf3"}"#), Some(Poll::Approved("hWf3".into())));
        assert_eq!(parse_poll(r#"{"status":"denied"}"#), Some(Poll::Denied));
        assert_eq!(parse_token(r#"{"access_token":"KEY","token_type":"bearer"}"#).as_deref(), Some("KEY"));
        assert_eq!(parse_profile(r#"{"user":{"username":"leafo","display_name":""}}"#).as_deref(), Some("leafo"));
        assert_eq!(parse_session(r#"{"uuid":"a1b2-c3"}"#).as_deref(), Some("a1b2-c3"));
        assert_eq!(parse_session(r#"{"uuid":"../x"}"#), None);
    }

    #[test]
    fn owned_keys_and_the_empty_last_page() {
        let page = r#"{"page":1,"owned_keys":[{"id":35859665,"game_id":341190,"game":{"id":341190,"title":"Pikuniku","url":"https://devolverdigital.itch.io/pikuniku","cover_url":"https://img.itch.zone/x.jpg","user":{"username":"DevolverDigital","display_name":"Devolver Digital"}}}]}"#;
        let (games, any) = parse_owned(page).unwrap();
        assert!(any);
        assert_eq!(games[0].key_id, 35859665);
        assert_eq!(games[0].author, "Devolver Digital");
        assert_eq!(parse_owned(r#"{"page":2,"owned_keys":{}}"#), Some((Vec::new(), false)));
        let uploads = parse_uploads(r#"{"uploads":[{"id":7,"filename":"game.gb","size":1024}]}"#).unwrap();
        assert_eq!(uploads[0].name, "game.gb");
    }

    #[test]
    fn the_key_is_kept_for_the_module_alone() {
        use std::os::unix::fs::PermissionsExt;
        let home = crate::cache::tests::temp_home("account");
        let a = Account { key: "K".into(), name: "leafo".into(), since: 1, typed: false };
        a.save(&home).unwrap();
        assert_eq!(Account::load(&home), Some(a));
        let mode = std::fs::metadata(home.join("account.json")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        Account::remove(&home);
        assert_eq!(Account::load(&home), None);
    }
}
