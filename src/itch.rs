//! Requests to itch.io (and its CDN, and PortMaster's catalog), with the
//! cache in front: fresh entries skip the network, stale ones answer when
//! the network fails, and the caller learns which happened.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::cache::{self, Cache};
use crate::catalog::{self, Item, Source};
use crate::download::{self, Candidate, DownloadPage, MAX_FILE};
use crate::feed;
use crate::game::{self, GameDetail};
use crate::account::{self, Account, Owned, Pkce, Poll, Started};
use crate::http::{NetError, Request, Transport};
use crate::ports::{self, Port};
use crate::settings::Sort;
use crate::systems::{self, System, SYSTEMS};
use crate::zip;

const MAX_PAGE: u64 = 4 * 1024 * 1024;
const MAX_IMAGE: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Offline,
    RateLimited,
    /// The page or answer did not look like we expect.
    Parse(String),
    /// itch.io refused a free download (paid game) with this message.
    NotFree(String),
    /// No upload fits any enabled system.
    NoFile,
    TooLarge,
    Cancelled,
    /// The API refused the user's key (revoked, or a wrong one typed).
    SignedOut,
    /// itch.io has not approved ArchR's application for QR code login yet.
    NotApproved,
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Offline => f.write_str("offline"),
            Error::RateLimited => f.write_str("rate limited by itch.io"),
            Error::Parse(d) => write!(f, "unexpected answer: {d}"),
            Error::NotFree(d) => write!(f, "not free: {d}"),
            Error::NoFile => f.write_str("no file for an enabled system"),
            Error::TooLarge => f.write_str("file too large"),
            Error::Cancelled => f.write_str("cancelled"),
            Error::SignedOut => f.write_str("the itch.io key no longer works"),
            Error::NotApproved => f.write_str("QR code login not approved for this application"),
            Error::Other(d) => f.write_str(d),
        }
    }
}

impl From<NetError> for Error {
    fn from(e: NetError) -> Self {
        match e {
            NetError::Offline(_) => Error::Offline,
            NetError::RateLimited => Error::RateLimited,
            NetError::TooLarge => Error::TooLarge,
            NetError::Status(s) => Error::Other(format!("HTTP {s}")),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Other(e.to_string())
    }
}

/// A value and whether it came from a stale cache because the network
/// failed.
pub struct Fetched<T> {
    pub value: T,
    pub offline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    /// Relative to `HOME`.
    pub file: String,
    pub system: &'static str,
    pub upload_id: u64,
    pub etag: Option<String>,
}

#[derive(Clone)]
pub struct Itch {
    net: Arc<dyn Transport>,
    cache: Cache,
    home: PathBuf,
    /// Outcome of the last request to the network: 0 none yet, 1 answered,
    /// 2 unreachable. Shared by every clone, read by the app for its
    /// "offline" badge.
    reach: Arc<AtomicU8>,
    /// How long a download that lost the network keeps trying again.
    retry_for: Duration,
}

impl Itch {
    pub fn new(net: Arc<dyn Transport>, home: &Path) -> Self {
        Itch {
            net,
            cache: Cache::new(home),
            home: home.to_path_buf(),
            reach: Arc::new(AtomicU8::new(0)),
            retry_for: Duration::from_secs(180),
        }
    }

    /// `Some(false)` after a request failed for lack of network, `Some(true)`
    /// after one got an answer, `None` before any.
    pub fn online(&self) -> Option<bool> {
        match self.reach.load(Ordering::Relaxed) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    pub fn cache(&self) -> &Cache {
        &self.cache
    }

    fn text(&self, req: Request, limit: u64) -> Result<String, Error> {
        let sent = self.net.send(&req);
        let reached = !matches!(sent, Err(NetError::Offline(_)));
        self.reach.store(if reached { 1 } else { 2 }, Ordering::Relaxed);
        let resp = sent?;
        if resp.status != 200 {
            return Err(Error::Other(format!("HTTP {} for {}", resp.status, req.url)));
        }
        Ok(resp.text(limit)?)
    }

    fn cached<T, F>(&self, rel: &str, age: Duration, fetch: F) -> Result<Fetched<T>, Error>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Result<T, Error>,
    {
        let result = self.cached_inner(rel, age, fetch);
        match &result {
            Ok(f) if f.offline => crate::log!("{rel}: offline, served from the cache"),
            Ok(_) => {}
            Err(e) => crate::log!("{rel}: {e}"),
        }
        result
    }

    fn cached_inner<T, F>(&self, rel: &str, age: Duration, fetch: F) -> Result<Fetched<T>, Error>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Result<T, Error>,
    {
        let hit = self.cache.read(rel, age);
        let stale = match hit {
            Some(h) => match serde_json::from_str::<T>(&h.text) {
                Ok(v) if h.fresh => return Ok(Fetched { value: v, offline: false }),
                Ok(v) => Some(v),
                Err(_) => None,
            },
            None => None,
        };
        match fetch() {
            Ok(value) => {
                if let Ok(json) = serde_json::to_vec(&value) {
                    let _ = self.cache.write(rel, &json);
                }
                Ok(Fetched { value, offline: false })
            }
            Err(e @ (Error::Offline | Error::RateLimited)) => match stale {
                Some(value) => Ok(Fetched { value, offline: true }),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    pub fn feed_page(&self, src: &Source, sort: Sort, free_only: bool, page: u32) -> Result<Fetched<Vec<Item>>, Error> {
        let url = catalog::feed_url(src, sort, free_only, page);
        let rel = cache::data(&format!("lists/{}.json", url_key(&url)));
        self.cached(&rel, cache::LIST_AGE, || {
            let xml = self.text(Request::get(&url), MAX_PAGE)?;
            let items = feed::parse(&xml).map_err(Error::Parse)?;
            crate::log!("feed {url}: {} games", items.len());
            Ok(items.into_iter().map(|feed| Item { system: src.system.to_string(), feed }).collect())
        })
    }

    /// Feed pages already in the cache, whatever their age (for search).
    pub fn cached_page(&self, src: &Source, sort: Sort, free_only: bool, page: u32) -> Option<Vec<Item>> {
        let url = catalog::feed_url(src, sort, free_only, page);
        let hit = self.cache.read(&cache::data(&format!("lists/{}.json", url_key(&url))), Duration::MAX)?;
        serde_json::from_str(&hit.text).ok()
    }

    pub fn detail(&self, id: &str, url: &str) -> Result<Fetched<GameDetail>, Error> {
        let rel = cache::data(&format!("games/{}.json", cache::key(id)));
        self.cached(&rel, cache::DETAIL_AGE, || {
            let page = self.text(Request::get(url), MAX_PAGE)?;
            crate::log!("game page {url}");
            game::parse(&page).map_err(Error::Parse)
        })
    }

    /// A game page already read, whatever its age (content flags for lists).
    pub fn cached_detail(&self, id: &str) -> Option<GameDetail> {
        let hit = self.cache.read(&cache::data(&format!("games/{}.json", cache::key(id))), Duration::MAX)?;
        serde_json::from_str(&hit.text).ok()
    }

    pub fn ports(&self) -> Result<Fetched<Vec<Port>>, Error> {
        self.cached(&cache::data("ports.json"), cache::PORTS_AGE, || {
            let json = self.text(Request::get(ports::CATALOG_URL), ports::MAX_CATALOG)?;
            let ports = ports::parse(&json).map_err(Error::Parse)?;
            crate::log!("PortMaster catalog: {} itch.io ports", ports.len());
            Ok(ports)
        })
    }

    /// The cached image for `stem`, or downloads it. `None` when the image
    /// cannot be had in a format the launcher draws.
    pub fn image(&self, url: &str, stem: &str) -> Option<String> {
        if let Some(rel) = self.cache.image(stem) {
            return Some(rel);
        }
        let resp = self.net.send(&Request::get(url)).ok()?;
        if resp.status != 200 {
            return None;
        }
        let mut bytes = Vec::new();
        resp.body.take(MAX_IMAGE + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > MAX_IMAGE {
            return None;
        }
        self.cache.put_image(stem, &bytes)
    }

    /// Runs the free download flow (see `download.rs`) and leaves a ROM in
    /// `HOME/downloads/`. A cancelled download keeps its partial file and
    /// resumes next time.
    pub fn download(
        &self,
        game_url: &str,
        csrf: Option<&str>,
        listed: &str,
        enabled: &dyn Fn(&str) -> bool,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Downloaded, Error> {
        let (key_id, page) = self.download_page(game_url, csrf)?;
        let downloads = self.home.join("downloads");
        fs::create_dir_all(&downloads)?;
        for candidate in download::candidates(&page.uploads, listed, enabled) {
            let upload = match &candidate {
                Candidate::Rom(u, _) | Candidate::Maybe(u) => u.clone(),
            };
            let form = [("csrf_token", page.csrf.as_str()), ("download_key_id", &key_id.to_string())];
            let answer = self.text(Request::post(format!("{game_url}/file/{}", upload.id), &form), MAX_PAGE)?;
            let cdn = download::json_url(&answer).map_err(Error::Parse)?;
            if let Some(done) = self.take(game_url, candidate, &cdn, (listed, enabled), cancel, progress)? {
                return Ok(done);
            }
        }
        Err(Error::NoFile)
    }

    /// How long a download that lost the network (Wi-Fi off, a suspend)
    /// keeps trying again from where it stopped.
    pub fn with_retry(mut self, retry_for: Duration) -> Self {
        self.retry_for = retry_for;
        self
    }
    pub fn retry_for(&self) -> Duration {
        self.retry_for
    }

    /// One upload from its CDN address (valid for a minute) into
    /// `HOME/downloads/`: `None` when it turned out not to be a ROM of an
    /// enabled system.
    fn take(
        &self,
        game_url: &str,
        candidate: Candidate,
        cdn: &str,
        (listed, enabled): (&str, &dyn Fn(&str) -> bool),
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Option<Downloaded>, Error> {
        let downloads = self.home.join("downloads");
        fs::create_dir_all(&downloads)?;
        let upload = match &candidate {
            Candidate::Rom(u, _) | Candidate::Maybe(u) => u.clone(),
        };
        let (name, system) = match candidate {
            Candidate::Rom(u, system) => (u.name, Some(system)),
            Candidate::Maybe(_) => {
                let Some(name) = self.real_name(&cdn)? else { return Ok(None) };
                let system = systems::system_for_file(&name, listed).filter(|s| enabled(s.id));
                if system.is_none() && !name.to_ascii_lowercase().ends_with(".zip") {
                    return Ok(None);
                }
                (name, system)
            }
        };
        let part = downloads.join(format!(".{}.part", upload.id));
        crate::log!("download {game_url}: upload {} ({})", upload.id, upload.name);
        let etag = self.fetch(&cdn, &part, cancel, progress)?;
        let _ = fs::remove_file(part.with_extension("etag"));
        let (name, system) = match system {
            Some(system) => {
                let name = download::safe_name(&name);
                fs::rename(&part, downloads.join(&name))?;
                (name, system)
            }
            None => {
                let found = rom_in_zip(&part, listed, enabled);
                let _ = fs::remove_file(&part);
                let Some((name, bytes, system)) = found else { return Ok(None) };
                cache::write_atomic(&downloads.join(&name), &bytes)?;
                (name, system)
            }
        };
        Ok(Some(Downloaded { file: format!("downloads/{name}"), system: system.id, upload_id: upload.id, etag }))
    }

    /// An answer of itch.io's API. A key the API refuses (401, 403) is a
    /// signed-out account.
    fn api(&self, req: Request) -> Result<String, Error> {
        let sent = self.net.send(&req);
        let reached = !matches!(sent, Err(NetError::Offline(_)));
        self.reach.store(if reached { 1 } else { 2 }, Ordering::Relaxed);
        let resp = sent?;
        match resp.status {
            200 => Ok(resp.text(MAX_PAGE)?),
            401 | 403 if req.bearer.is_some() => Err(Error::SignedOut),
            s => Err(Error::Other(format!("HTTP {s} from the itch.io API"))),
        }
    }

    /// Step 2 of the QR code login: what the QR code and the screen show.
    pub fn login_start(&self, pkce: &Pkce) -> Result<Started, Error> {
        let form = [
            ("client_id", account::CLIENT_ID),
            ("scope", account::SCOPES),
            ("code_challenge", pkce.challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        let resp = self.net.send(&Request::post(format!("{}/oauth/device", account::API), &form))?;
        match resp.status {
            200 => account::parse_started(&resp.text(MAX_PAGE)?).ok_or_else(|| Error::Parse("login start".into())),
            // Not approved for QR code login (yet), or its redirect is not
            // urn:itchio:poll.
            404 => Err(Error::NotApproved),
            s => Err(Error::Other(format!("HTTP {s} starting the itch.io login"))),
        }
    }

    /// Step 4: whether the user decided. An unknown or used code is expired.
    pub fn login_poll(&self, device_code: &str) -> Result<Poll, Error> {
        let form = [("client_id", account::CLIENT_ID), ("device_code", device_code)];
        let resp = self.net.send(&Request::post(format!("{}/oauth/device/poll", account::API), &form))?;
        match resp.status {
            200 => account::parse_poll(&resp.text(MAX_PAGE)?).ok_or_else(|| Error::Parse("login poll".into())),
            400 => Ok(Poll::Expired),
            s => Err(Error::Other(format!("HTTP {s} waiting for the itch.io login"))),
        }
    }

    /// Step 5: the approved code for the user's key, and their name.
    pub fn login_finish(&self, code: &str, pkce: &Pkce, device: &str) -> Result<Account, Error> {
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", pkce.verifier.as_str()),
            ("redirect_uri", account::REDIRECT),
            ("client_id", account::CLIENT_ID),
            ("device_info", device),
        ];
        let resp = self.net.send(&Request::post(format!("{}/oauth/token", account::API), &form))?;
        if resp.status != 200 {
            return Err(Error::Other(format!("HTTP {} finishing the itch.io login", resp.status)));
        }
        let key = account::parse_token(&resp.text(MAX_PAGE)?).ok_or_else(|| Error::Parse("login token".into()))?;
        self.account(&key, false)
    }

    /// The account a key belongs to (`/profile`); also checks a typed key.
    pub fn account(&self, key: &str, typed: bool) -> Result<Account, Error> {
        let body = self.api(Request::get(format!("{}/profile", account::API)).api(key))?;
        let name = account::parse_profile(&body).ok_or_else(|| Error::Parse("profile".into()))?;
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Ok(Account { key: key.to_string(), name, since, typed })
    }

    /// The games the user owns, newest first, one entry per game; up to
    /// 2000 keys (20 pages of 100).
    pub fn owned(&self, key: &str) -> Result<Vec<Owned>, Error> {
        let mut games: Vec<Owned> = Vec::new();
        for page in 1..=20 {
            let url = format!("{}/profile/owned-keys?page={page}&per_page=100", account::API);
            let body = self.api(Request::get(url).api(key))?;
            let (found, any) = account::parse_owned(&body).ok_or_else(|| Error::Parse("owned keys".into()))?;
            for g in found {
                if !games.iter().any(|o| o.game_id == g.game_id) {
                    games.push(g);
                }
            }
            if !any {
                break;
            }
        }
        Ok(games)
    }

    /// Whether a game the user owns has a file the app can install.
    pub fn owned_fits(&self, key: &str, owned: &Owned, enabled: &dyn Fn(&str) -> bool) -> Result<bool, Error> {
        let (game, key_id) = (owned.game_id, owned.key_id);
        let body = self.api(Request::get(format!("{}/games/{game}/uploads?download_key_id={key_id}", account::API)).api(key))?;
        let uploads = account::parse_uploads(&body).ok_or_else(|| Error::Parse("uploads".into()))?;
        // A ROM by its name only: an archive may as well be the PC build.
        Ok(download::candidates(&uploads, "", enabled).iter().any(|c| matches!(c, Candidate::Rom(..))))
    }

    /// A game the user owns, through the API: its files, a download
    /// session, and the file's address, read from the redirect without
    /// following it so the key never reaches the download server.
    pub fn owned_download(
        &self,
        key: &str,
        owned: &Owned,
        (listed, enabled): (&str, &dyn Fn(&str) -> bool),
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Downloaded, Error> {
        let (game, key_id) = (owned.game_id, owned.key_id);
        let body = self.api(Request::get(format!("{}/games/{game}/uploads?download_key_id={key_id}", account::API)).api(key))?;
        let uploads = account::parse_uploads(&body).ok_or_else(|| Error::Parse("uploads".into()))?;
        for candidate in download::candidates(&uploads, listed, enabled) {
            let upload = match &candidate {
                Candidate::Rom(u, _) | Candidate::Maybe(u) => u.id,
            };
            let mut post = Request::post(format!("{}/games/{game}/download-sessions", account::API), &[]);
            post.bearer = Some(key.to_string());
            let session = account::parse_session(&self.api(post)?).ok_or_else(|| Error::Parse("download session".into()))?;
            let link = format!("{}/uploads/{upload}/download?download_key_id={key_id}&uuid={session}", account::API);
            let resp = self.net.send(&Request { no_redirect: true, ..Request::get(link).api(key) })?;
            let cdn = match resp.status {
                301 | 302 | 303 | 307 | 308 => resp.header("location").filter(|l| l.starts_with("https://")).map(str::to_string),
                401 | 403 => return Err(Error::SignedOut),
                _ => None,
            }
            .ok_or_else(|| Error::Other(format!("HTTP {} for the file of {}", resp.status, owned.title)))?;
            if crate::http::is_api(&cdn) {
                return Err(Error::Parse("the file stayed on the API".into()));
            }
            if let Some(done) = self.take(&owned.url, candidate, &cdn, (listed, enabled), cancel, progress)? {
                return Ok(done);
            }
        }
        Err(Error::NoFile)
    }

    /// Steps 1 and 2 of the free flow: the download key and its page.
    fn download_page(&self, game_url: &str, csrf: Option<&str>) -> Result<(u64, DownloadPage), Error> {
        let form = [("csrf_token", csrf.unwrap_or("")), ("suggested_amount", "0")];
        let answer = self.text(Request::post(format!("{game_url}/download_url"), &form), MAX_PAGE)?;
        let page_url = download::json_url(&answer).map_err(Error::NotFree)?;
        if !page_url.starts_with(&format!("{game_url}/download/")) {
            return Err(Error::Parse(format!("unexpected download page {page_url}")));
        }
        let key_id = download::key_id(&page_url).ok_or_else(|| Error::Parse("download key".into()))?;
        let page = download::parse_page(&self.text(Request::get(&page_url), MAX_PAGE)?).map_err(Error::Parse)?;
        Ok((key_id, page))
    }

    /// Whether the game's page offers a newer file than the installed one:
    /// that upload is gone and another file for the system took its place,
    /// or the CDN serves a different file (`ETag`) under it. Without a kept
    /// `ETag` an upload still there counts as the same.
    pub fn newer(
        &self,
        game_url: &str,
        csrf: Option<&str>,
        installed: (&str, u64, Option<&str>),
    ) -> Result<bool, Error> {
        let (system, upload_id, etag) = installed;
        let (key_id, page) = self.download_page(game_url, csrf)?;
        if !page.uploads.iter().any(|u| u.id == upload_id) {
            return Ok(download::has_file_for(&page.uploads, system));
        }
        let Some(old) = etag else { return Ok(false) };
        let form = [("csrf_token", page.csrf.as_str()), ("download_key_id", &key_id.to_string())];
        let answer = self.text(Request::post(format!("{game_url}/file/{upload_id}"), &form), MAX_PAGE)?;
        let cdn = download::json_url(&answer).map_err(Error::Parse)?;
        let resp = self.net.send(&Request { probe: true, ..Request::get(&cdn) })?;
        Ok(resp.header("etag").is_some_and(|e| e != old))
    }

    /// The file name the CDN gives an upload (`Content-Disposition`).
    fn real_name(&self, cdn: &str) -> Result<Option<String>, Error> {
        let resp = self.net.send(&Request { probe: true, ..Request::get(cdn) })?;
        if !matches!(resp.status, 200 | 206) {
            return Ok(None);
        }
        Ok(resp.header("content-disposition").and_then(download::disposition_name))
    }

    /// Streams `url` into `part`, resuming what is there when the server
    /// still has the same file (same `ETag`). Returns the `ETag`.
    fn fetch(
        &self,
        url: &str,
        part: &Path,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Option<String>, Error> {
        let etag_path = part.with_extension("etag");
        let old_etag = fs::read_to_string(&etag_path).ok();
        for attempt in 0..2 {
            let have = if attempt == 0 { fs::metadata(part).map(|m| m.len()).unwrap_or(0) } else { 0 };
            let resp = self.net.send(&Request { range_from: Some(have), ..Request::get(url) })?;
            let etag = resp.header("etag").map(str::to_string);
            let resumed = resp.status == 206 && have > 0;
            if resumed && etag != old_etag {
                let _ = fs::remove_file(part);
                continue;
            }
            if resp.status == 416 || !matches!(resp.status, 200 | 206) {
                let _ = fs::remove_file(part);
                if resp.status == 416 {
                    continue;
                }
                return Err(Error::Other(format!("HTTP {} from the CDN", resp.status)));
            }
            let start = if resumed { have } else { 0 };
            let total = resp
                .header("content-range")
                .and_then(|r| r.rsplit('/').next()?.parse().ok())
                .or_else(|| resp.header("content-length").and_then(|l| l.parse::<u64>().ok()).map(|l| l + start));
            if total.is_some_and(|t| t > MAX_FILE) {
                return Err(Error::TooLarge);
            }
            if let Some(e) = &etag {
                let _ = fs::write(&etag_path, e);
            }
            let mut file = OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(part)?;
            let mut body = resp.body;
            let mut done = start;
            let mut buf = vec![0u8; 64 * 1024];
            // Bytes so far and expected (0: unknown), each new percent or,
            // without a size, each 256 KiB.
            let mut last_mark = u64::MAX;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
                let n = body.read(&mut buf).map_err(|_| Error::Offline)?;
                if n == 0 {
                    break;
                }
                done += n as u64;
                if done > MAX_FILE {
                    return Err(Error::TooLarge);
                }
                file.write_all(&buf[..n])?;
                let mark = match total.filter(|t| *t > 0) {
                    Some(t) => done * 100 / t,
                    None => done >> 18,
                };
                if mark != last_mark {
                    last_mark = mark;
                    progress(done, total.unwrap_or(0));
                }
            }
            file.sync_all()?;
            if total.is_some_and(|t| t != done) {
                return Err(Error::Offline);
            }
            return Ok(etag);
        }
        Err(Error::Other("the CDN kept refusing the download".into()))
    }
}

/// Zips are opened in memory; with the ROM taken out that is twice this,
/// well inside the app's 96 MiB.
const MAX_ZIP: u64 = 32 * 1024 * 1024;

/// The ROM inside a zip, for the listed system first, then any enabled one.
fn rom_in_zip(path: &Path, listed: &str, enabled: &dyn Fn(&str) -> bool) -> Option<(String, Vec<u8>, &'static System)> {
    if fs::metadata(path).ok()?.len() > MAX_ZIP {
        return None;
    }
    let data = fs::read(path).ok()?;
    let data = data.as_slice();
    let entries = zip::entries(data).ok()?;
    let order = systems::by_id(listed).into_iter().chain(SYSTEMS.iter().filter(|s| s.id != listed && enabled(s.id)));
    for system in order.filter(|s| enabled(s.id)) {
        if let Some(entry) = zip::pick(&entries, system) {
            // The ambiguous extensions count only for the listed system.
            if systems::system_for_file(&entry.name, listed).map(|s| s.id) != Some(system.id) {
                continue;
            }
            let bytes = zip::extract(data, entry, MAX_ZIP).ok()?;
            return Some((download::safe_name(zip::base_name(&entry.name)), bytes, system));
        }
    }
    None
}

/// A file name for a cache entry of `url`.
fn url_key(url: &str) -> String {
    let path = url.trim_start_matches("https://itch.io/games/");
    path.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}
