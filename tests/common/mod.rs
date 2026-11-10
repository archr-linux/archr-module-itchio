//! A fake network serving saved pages, and a harness that drives the app
//! with JSON lines and runs its tasks inline.

#![allow(dead_code)]

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use archr_itchio::app::App;
use archr_itchio::http::{Method, NetError, Request, Response, Transport};
use archr_itchio::itch::Itch;
use archr_itchio::tasks::{Live, Task};
use serde_json::Value;

pub fn fixture_bytes(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

pub const EMPTY_FEED: &str = r#"<?xml version="1.0" encoding="UTF-8" ?><rss version="2.0"><channel><title>x</title></channel></rss>"#;
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake image";

#[derive(Clone)]
pub struct Route {
    pub method: Method,
    /// Matches when the request URL starts with this.
    pub prefix: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// Serve `Range` requests with 206.
    pub ranged: bool,
}

#[derive(Default)]
pub struct Fake {
    pub routes: Mutex<Vec<Route>>,
    pub log: Mutex<Vec<Request>>,
    pub offline: AtomicBool,
}

impl Fake {
    pub fn route(&self, method: Method, prefix: &str, body: impl Into<Vec<u8>>) {
        self.routes.lock().unwrap().push(Route {
            method,
            prefix: prefix.into(),
            status: 200,
            headers: Vec::new(),
            body: body.into(),
            ranged: false,
        });
    }

    pub fn file(&self, prefix: &str, body: Vec<u8>, name: &str, etag: &str) {
        self.routes.lock().unwrap().push(Route {
            method: Method::Get,
            prefix: prefix.into(),
            status: 200,
            headers: vec![
                ("Content-Disposition".into(), format!("attachment; filename=\"{name}\"")),
                ("ETag".into(), etag.into()),
            ],
            body,
            ranged: true,
        });
    }

    /// The usual site: feeds from fixtures, images as PNG, PortMaster's
    /// catalog from the slice.
    pub fn site() -> Arc<Fake> {
        let f = Arc::new(Fake::default());
        f.route(Method::Get, "https://itch.io/games/tag-gameboy-rom.xml", fixture_bytes("feed-gb-studio-p1.xml"));
        f.route(Method::Get, "https://itch.io/games/free/tag-gameboy-rom.xml", fixture_bytes("feed-gb-studio-p1.xml"));
        f.route(Method::Get, "https://itch.io/games/newest/tag-gameboy-rom.xml", fixture_bytes("feed-gb-studio-newest.xml"));
        f.route(Method::Get, "https://itch.io/games/made-with-pico-8.xml", fixture_bytes("feed-pico-8.xml"));
        f.route(Method::Get, "https://itch.io/games/", EMPTY_FEED);
        f.route(Method::Get, "https://img.itch.zone/", PNG);
        f.route(Method::Get, "https://raw.githubusercontent.com/PortsMaster/", PNG);
        f.route(Method::Get, "https://github.com/PortsMaster/", fixture_bytes("ports-slice.json"));
        f.route(Method::Get, "https://benjelter.itch.io/opossum-country/download/", fixture_bytes("download-opossum-country.html"));
        f.route(Method::Get, "https://benjelter.itch.io/opossum-country", fixture_bytes("game-opossum-country.html"));
        f.route(Method::Get, "https://2think.itch.io/glory-hunters", fixture_bytes("game-glory-hunters.html"));
        f.route(Method::Get, "https://koliao.itch.io/100-lil-jumps", fixture_bytes("game-tobutobugirl.html"));
        f.route(Method::Post, "https://benjelter.itch.io/opossum-country/download_url", fixture_bytes("download_url-opossum-country.json"));
        f.route(Method::Post, "https://benjelter.itch.io/opossum-country/file/3100619", fixture_bytes("file-opossum-country.json"));
        f.route(Method::Post, "https://2think.itch.io/glory-hunters/download_url", fixture_bytes("download_url-paid.json"));
        f.file("https://itchio-mirror.", b"GBC ROM BYTES".to_vec(), "Opossum Country.gbc", "\"etag-1\"");
        f
    }

    pub fn urls(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().map(|r| r.url.clone()).collect()
    }
}

impl Transport for Fake {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        self.log.lock().unwrap().push(req.clone());
        if self.offline.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(NetError::Offline("fake".into()));
        }
        let routes = self.routes.lock().unwrap();
        let Some(route) = routes.iter().find(|r| r.method == req.method && req.url.starts_with(&r.prefix)) else {
            return Ok(Response { status: 404, headers: Vec::new(), body: Box::new(Cursor::new(Vec::new())) });
        };
        let mut headers = route.headers.clone();
        let total = route.body.len() as u64;
        let from = if req.probe { Some(0) } else { req.range_from.filter(|f| *f > 0) };
        let (status, body) = match from {
            Some(from) if route.ranged && from < total => {
                let end = if req.probe { from + 1 } else { total };
                headers.push(("Content-Range".into(), format!("bytes {from}-{}/{total}", end - 1)));
                (206, route.body[from as usize..end as usize].to_vec())
            }
            Some(_) if route.ranged => (416, Vec::new()),
            _ => (route.status, route.body.clone()),
        };
        headers.push(("Content-Length".into(), body.len().to_string()));
        Ok(Response { status, headers, body: Box::new(Cursor::new(body)) })
    }
}

pub fn temp_home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("archr-itchio-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub struct Harness {
    pub app: App,
    pub itch: Itch,
    pub net: Arc<Fake>,
    pub home: PathBuf,
    /// Everything the app wrote, in order.
    pub out: Vec<Value>,
    /// When set, tasks wait in `held` instead of running, so a test can
    /// run them late, out of order, or not at all.
    pub hold: bool,
    pub held: Vec<Task>,
}

impl Harness {
    pub fn new(name: &str, net: Arc<Fake>, settings: Value) -> Harness {
        let home = temp_home(name);
        Harness::at(home, net, settings)
    }

    pub fn at(home: PathBuf, net: Arc<Fake>, settings: Value) -> Harness {
        // A download that loses the network gives up at once, unless a
        // test says otherwise (`retrying`).
        Harness::retrying(home, net, settings, std::time::Duration::ZERO)
    }

    pub fn retrying(home: PathBuf, net: Arc<Fake>, settings: Value, retry: std::time::Duration) -> Harness {
        let itch = Itch::new(net.clone(), &home).with_retry(retry);
        let app = App::new(itch.clone(), &settings);
        Harness { app, itch, net, home, out: Vec::new(), hold: false, held: Vec::new() }
    }

    /// Sends one line and runs every task it starts, until all is quiet.
    pub fn send(&mut self, line: Value) {
        self.app.handle_line(&line.to_string());
        self.pump();
    }

    pub fn pump(&mut self) {
        let cancel = AtomicBool::new(false);
        let live = self.app.live();
        loop {
            self.out.append(&mut self.app.out);
            let tasks: Vec<_> = self.app.tasks.drain(..).collect();
            if self.hold {
                self.held.extend(tasks);
                return;
            }
            if tasks.is_empty() {
                break;
            }
            for task in tasks {
                let mut done = Vec::new();
                task.run(&self.itch, &cancel, &live, &mut |d| done.push(d));
                for d in done {
                    self.app.handle_done(d);
                }
            }
        }
    }

    /// Runs one task as the pool would, against the app's current
    /// generations, and hands its results to the app.
    pub fn run_task(&mut self, task: Task) {
        let live = self.app.live();
        self.run_with(task, &live);
    }

    /// Runs one task as if it had passed its checks before the user moved
    /// on: its results reach the app late, for a list nobody shows.
    pub fn run_late(&mut self, task: Task) {
        let live = Live::default();
        if let Task::List { screen, generation, .. } | Task::Covers { screen, generation, .. } = &task {
            live.set(screen, *generation);
        }
        if let Task::Covers { screen, window, .. } = &task {
            live.set_window(screen, *window);
        }
        self.run_with(task, &live);
    }

    fn run_with(&mut self, task: Task, live: &Live) {
        let mut done = Vec::new();
        task.run(&self.itch, &AtomicBool::new(false), live, &mut |d| done.push(d));
        for d in done {
            self.app.handle_done(d);
        }
        self.pump();
    }

    pub fn initialize(&mut self, settings: Value) {
        self.initialize_with(settings, serde_json::json!({}));
    }

    /// As a launcher that lists these methods in `capabilities`.
    pub fn initialize_with(&mut self, settings: Value, capabilities: Value) {
        self.send(serde_json::json!({"jsonrpc":"2.0","id":"init","method":"initialize","params":{
            "api_version":4,"launcher_version":"0.4.0","language":"en","device":"RK3326","settings":settings,
            "permissions":{},"capabilities":capabilities}}));
    }

    /// Messages with this method, in order.
    pub fn sent(&self, method: &str) -> Vec<&Value> {
        self.out.iter().filter(|m| m["method"] == method).collect()
    }

    pub fn last(&self, method: &str) -> &Value {
        self.sent(method).last().copied().unwrap_or_else(|| panic!("no {method} in {:#?}", self.out))
    }

    /// The id of the last request of this method, to answer it.
    pub fn request_id(&self, method: &str) -> u64 {
        self.last(method)["id"].as_u64().expect("a request")
    }

    pub fn answer(&mut self, id: u64, result: Value) {
        self.send(serde_json::json!({"jsonrpc":"2.0","id":id,"result":result}));
    }

    /// All items shown on `screen`: the last `screen.show` and every
    /// `append` after it.
    pub fn items(&self, screen: &str) -> Vec<Value> {
        let start = self.out.iter().rposition(|m| m["method"] == "screen.show" && m["params"]["id"] == screen);
        let Some(start) = start else { return Vec::new() };
        let mut items: Vec<Value> = self.out[start]["params"]["items"].as_array().cloned().unwrap_or_default();
        for m in &self.out[start + 1..] {
            if m["method"] == "screen.patch" && m["params"]["screen"] == screen {
                if let Some(a) = m["params"]["append"].as_array() {
                    items.extend(a.iter().cloned());
                }
            }
        }
        items
    }

    /// Items appended to `screen` since the last `clear` (when no show
    /// came after it).
    pub fn items_since_clear(&self, screen: &str) -> Vec<Value> {
        if self.out.iter().any(|m| m["method"] == "screen.show" && m["params"]["id"] == screen) {
            return self.items(screen);
        }
        self.out
            .iter()
            .filter(|m| m["method"] == "screen.patch" && m["params"]["screen"] == screen)
            .filter_map(|m| m["params"]["append"].as_array())
            .flatten()
            .cloned()
            .collect()
    }

    pub fn clear(&mut self) {
        self.out.clear();
    }
}
