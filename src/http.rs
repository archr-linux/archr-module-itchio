//! HTTP transport. Everything that talks to the network goes through
//! [`Transport`], so tests swap in a fake that serves saved pages.

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const USER_AGENT: &str = concat!("ArchR-Itchio/", env!("CARGO_PKG_VERSION"), " (+https://arch-r.io)");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    /// Form fields for a POST (`application/x-www-form-urlencoded`).
    pub form: Vec<(String, String)>,
    /// Ask for the body from this byte on (`Range: bytes=N-`).
    pub range_from: Option<u64>,
    /// Ask for the first byte only, to read headers of a large file.
    pub probe: bool,
    /// The user's itch.io API key (`Authorization: Bearer`). Sent only to
    /// `https://api.itch.io/`, never to a page or a download server.
    pub bearer: Option<String>,
    /// Hand back a redirect instead of following it (a download link whose
    /// target must not see the key).
    pub no_redirect: bool,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Request {
            method: Method::Get,
            url: url.into(),
            form: Vec::new(),
            range_from: None,
            probe: false,
            bearer: None,
            no_redirect: false,
        }
    }

    /// A request to itch.io's API with the user's key.
    pub fn api(mut self, key: &str) -> Self {
        self.bearer = Some(key.to_string());
        self
    }

    pub fn post(url: impl Into<String>, form: &[(&str, &str)]) -> Self {
        let form = form.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        Request { method: Method::Post, url: url.into(), form, range_from: None, probe: false, bearer: None, no_redirect: false }
    }
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Box<dyn Read + Send>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// The whole body as text, refusing anything larger than `limit`.
    pub fn text(self, limit: u64) -> Result<String, NetError> {
        let mut buf = Vec::new();
        self.body.take(limit + 1).read_to_end(&mut buf).map_err(|e| NetError::Offline(e.to_string()))?;
        if buf.len() as u64 > limit {
            return Err(NetError::TooLarge);
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// No route, DNS failure, reset, timeout: the device is offline or the
    /// site is unreachable. Callers fall back to the cache.
    Offline(String),
    /// itch.io kept answering 429 after our retries.
    RateLimited,
    TooLarge,
    Status(u16),
}

impl std::fmt::Display for NetError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            NetError::Offline(e) => write!(f, "offline: {e}"),
            NetError::RateLimited => write!(f, "rate limited by itch.io"),
            NetError::TooLarge => write!(f, "response too large"),
            NetError::Status(s) => write!(f, "HTTP {s}"),
        }
    }
}

/// itch.io's API, the only place the user's key goes.
pub fn is_api(url: &str) -> bool {
    url.starts_with("https://api.itch.io/")
}

pub trait Transport: Send + Sync {
    fn send(&self, req: &Request) -> Result<Response, NetError>;
}

/// The real transport: ureq with rustls, one session cookie for itch.io,
/// a minimum gap between requests to itch.io and a short back-off on 429.
///
/// itch.io answers 429 quickly to clients that open a new session on every
/// request; keeping its `itchio_token` cookie and spacing requests by two
/// seconds kept every answer at 200 in our tests (2026-11-09).
pub struct Net {
    agent: ureq::Agent,
    cookie: Mutex<Option<String>>,
    /// Last request to itch.io pages and to its image server.
    last_page: Mutex<Option<Instant>>,
    last_image: Mutex<Option<Instant>>,
}

/// Between two requests to itch.io itself (feeds, pages, downloads).
const PAGE_GAP: Duration = Duration::from_secs(2);
/// Between two images (`img.itch.zone`, GitHub's raw files).
const IMAGE_GAP: Duration = Duration::from_millis(250);

const RETRY_WAITS: [u64; 2] = [5, 15];

impl Net {
    pub fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(20)))
            .timeout_recv_body(Some(Duration::from_secs(60)))
            .max_redirects(5)
            .build();
        Net { agent: config.into(), cookie: Mutex::new(None), last_page: Mutex::new(None), last_image: Mutex::new(None) }
    }

    fn is_itch(url: &str) -> bool {
        url.strip_prefix("https://")
            .and_then(|r| r.split('/').next())
            .map(|host| host == "itch.io" || host.ends_with(".itch.io"))
            .unwrap_or(false)
    }

    /// Image servers: itch.io's, and PortMaster's pictures on GitHub.
    fn is_image(url: &str) -> bool {
        url.starts_with("https://img.itch.zone/") || url.starts_with("https://raw.githubusercontent.com/")
    }

    fn wait_turn(slot: &Mutex<Option<Instant>>, gap: Duration) {
        let mut last = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = *last {
            let since = at.elapsed();
            if since < gap {
                std::thread::sleep(gap - since);
            }
        }
        *last = Some(Instant::now());
    }

    fn once(&self, req: &Request, itch: bool) -> Result<Response, NetError> {
        let cookie = if itch { self.cookie.lock().unwrap_or_else(|e| e.into_inner()).clone() } else { None };
        let range = match (req.probe, req.range_from) {
            (true, _) => Some("bytes=0-0".to_string()),
            (false, Some(from)) if from > 0 => Some(format!("bytes={from}-")),
            _ => None,
        };
        let bearer = req.bearer.as_ref().filter(|_| is_api(&req.url)).map(|k| format!("Bearer {k}"));
        let result = match req.method {
            Method::Get => {
                let mut r = self.agent.get(&req.url);
                if req.no_redirect {
                    r = r.config().max_redirects(0).build();
                }
                if let Some(c) = &cookie {
                    r = r.header("Cookie", c);
                }
                if let Some(b) = &bearer {
                    r = r.header("Authorization", b);
                }
                if let Some(range) = &range {
                    r = r.header("Range", range);
                }
                r.call()
            }
            Method::Post => {
                let mut r = self.agent.post(&req.url);
                if let Some(c) = &cookie {
                    r = r.header("Cookie", c);
                }
                if let Some(b) = &bearer {
                    r = r.header("Authorization", b);
                }
                let form: Vec<(&str, &str)> = req.form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                r.send_form(form)
            }
        };
        let resp = result.map_err(|e| NetError::Offline(e.to_string()))?;
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
            .collect();
        if itch {
            if let Some(token) = headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
                .find_map(|(_, v)| v.split(';').next().filter(|c| c.starts_with("itchio_token=")))
            {
                *self.cookie.lock().unwrap_or_else(|e| e.into_inner()) = Some(token.to_string());
            }
        }
        let body = Box::new(resp.into_body().into_reader());
        Ok(Response { status, headers, body })
    }
}

impl Default for Net {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for Net {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        let itch = Self::is_itch(&req.url);
        for wait in RETRY_WAITS.iter().map(Some).chain([None]) {
            if itch {
                Self::wait_turn(&self.last_page, PAGE_GAP);
            } else if Self::is_image(&req.url) {
                Self::wait_turn(&self.last_image, IMAGE_GAP);
            }
            let resp = self.once(req, itch)?;
            if resp.status != 429 {
                return Ok(resp);
            }
            match wait {
                Some(secs) => std::thread::sleep(Duration::from_secs(*secs)),
                None => break,
            }
        }
        Err(NetError::RateLimited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itch_hosts() {
        assert!(Net::is_itch("https://itch.io/games/x.xml"));
        assert!(Net::is_itch("https://tangramgames.itch.io/tobutobugirl"));
        assert!(!Net::is_itch("https://img.itch.zone/a.png"));
        assert!(!Net::is_itch("https://evil-itch.io/x"));
        assert!(!Net::is_itch("https://itchio-mirror.x.r2.cloudflarestorage.com/a"));
    }
}
