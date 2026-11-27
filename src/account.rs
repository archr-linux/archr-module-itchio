//! The user's itch.io account, for the games they bought.
//!
//! Signing in is itch.io's OAuth authorization code flow with PKCE
//! (<https://itch.io/docs/api/oauth>), finished on the phone: the launcher
//! draws itch.io's login address as a QR code; the user
//! approves it on their phone, itch.io sends the phone to arch-r.io's
//! callback page with a one-time code, and that page leaves the code on
//! arch-r.io under this login's `state` for a few minutes. The app fetches it
//! from there and trades it for an API key itself, with the PKCE verifier
//! that never leaves the console: the code alone is worth nothing. Nothing is
//! typed on the console. An API key typed in the module's settings (a secret
//! row) works as well.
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
/// arch-r.io's page that itch.io sends the phone to with the code; the
/// OAuth application's "Authorization callback URL", exactly.
pub const REDIRECT: &str = "https://arch-r.io/itchio/callback/";
/// Where that page leaves the code, by `state`, for a few minutes.
pub const RELAY: &str = "https://arch-r.io/api/itchio-login/";
pub const API: &str = "https://api.itch.io";
/// How long a login waits for the phone, and how often it looks.
pub const LOGIN_TIME: u64 = 600;
pub const LOGIN_EVERY: u64 = 3;

/// The letters of a login's `state`: 32, 5 bits each.
const LETTERS: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
/// 52 letters, 260 random bits: the state is the only name of the code on
/// arch-r.io, so it must not be guessed (arch-r.io's own check:
/// `^[2-9A-HJ-NP-Z]{52}$`).
pub const STATE_LEN: usize = 52;

/// A new login's `state`.
pub fn new_state() -> std::io::Result<String> {
    let mut bytes = [0u8; STATE_LEN];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .map_err(|_| std::io::Error::other("no random numbers"))?;
    Ok(bytes.iter().map(|b| LETTERS[(b & 31) as usize] as char).collect())
}

/// itch.io's login address for one attempt, which the QR code holds.
pub fn login_url(state: &str, pkce: &Pkce) -> String {
    let query = [
        ("client_id", CLIENT_ID),
        ("scope", SCOPES),
        ("redirect_uri", REDIRECT),
        ("response_type", "code"),
        ("code_challenge", pkce.challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("state", state),
    ];
    let query: Vec<String> = query.iter().map(|(k, v)| format!("{k}={}", encode(v))).collect();
    format!("https://itch.io/user/oauth?{}", query.join("&"))
}

/// Percent-encoding of a query value (RFC 3986 unreserved kept).
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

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
    pub state: String,
    /// What the QR code holds.
    pub url: String,
}

impl Started {
    pub fn new(pkce: &Pkce) -> std::io::Result<Started> {
        let state = new_state()?;
        Ok(Started { url: login_url(&state, pkce), state })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Poll {
    Pending,
    Approved(String),
    Denied,
    Expired,
}

/// What the callback page left on arch-r.io: `code=<code>` when the user
/// approved, `error=<why>` when they refused (or itch.io refused the login).
pub fn parse_relay(body: &str) -> Option<Poll> {
    let body = body.trim();
    if let Some(code) = body.strip_prefix("code=") {
        let ok = !code.is_empty() && code.len() <= 512 && code.bytes().all(|b| b.is_ascii_graphic());
        return ok.then(|| Poll::Approved(code.to_string()));
    }
    body.starts_with("error=").then_some(Poll::Denied)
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
    fn a_login_asks_itch_io_to_send_the_phone_to_arch_r_io() {
        let pkce = Pkce::from_verifier("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk".into());
        let started = Started::new(&pkce).unwrap();
        assert_eq!(started.state.len(), STATE_LEN);
        assert!(started.state.bytes().all(|b| LETTERS.contains(&b)));
        assert_ne!(started.state, Started::new(&pkce).unwrap().state);
        assert_eq!(
            login_url("KX7T4MPB", &pkce),
            "https://itch.io/user/oauth?client_id=1dd2c8d4056e4fdec26511e144482da3\
             &scope=profile%3Ame%20profile%3Aowned%20game%3Aview%3Auploads\
             &redirect_uri=https%3A%2F%2Farch-r.io%2Fitchio%2Fcallback%2F&response_type=code\
             &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256&state=KX7T4MPB"
        );
    }

    #[test]
    fn the_flow_answers() {
        assert_eq!(parse_relay("code=hWf3\n"), Some(Poll::Approved("hWf3".into())));
        assert_eq!(parse_relay("error=access_denied"), Some(Poll::Denied));
        assert_eq!(parse_relay("code="), None);
        assert_eq!(parse_relay("code=a b"), None);
        assert_eq!(parse_relay("<html>"), None);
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
