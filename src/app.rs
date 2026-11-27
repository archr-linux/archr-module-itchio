//! The app: reads the launcher's messages and the tasks' results, keeps the
//! state, and describes the screens (API 4, `screen.*`). It never blocks:
//! anything that waits on the network is a [`Task`] the main loop runs.
//!
//! Screens: `catalog` (chips per system, sort, paging), `search`, and
//! `game:<item id>` (detail with Download / Play / Remove / QR).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::catalog::{self, Item, Source};
use crate::feed::FeedItem;
use crate::game::{GameDetail, Price};
use crate::itch::{Downloaded, Error, Itch};
use crate::log;
use crate::ports::Port;
use crate::protocol::{self, Incoming, RpcError};
use crate::settings::{self, Content, Hidden, Settings, Sort};
use crate::state::{Installed, Ready, State};
use crate::systems;
use crate::account::{Account, Owned, Pkce};
use crate::tasks::{cover_stem, Done, LoginFail, Live, Task, UpdateCheck};

/// The spec's page size for `screen.show` and each `append`.
const CHUNK: usize = 50;
/// Covers are fetched for the visible items and this many before them...
const COVERS_BEFORE: usize = 8;
/// ...and this many after (one screen of look-ahead).
const COVERS_AFTER: usize = 16;

/// Description passed to `rom.install` for the gamelist.
const MAX_META_DESC: usize = 1500;

#[derive(Debug, Default)]
struct List {
    generation: u64,
    items: Vec<Item>,
    page: u32,
    more: bool,
    loading: bool,
    /// The sources that may have another page.
    sources: Vec<Source>,
    /// Items of the pages loaded before the one loading now; they stay put.
    base: usize,
    /// The parts of the page loading now, by source lane, in arrival order.
    parts: Vec<(usize, Vec<Item>)>,
    /// One past the furthest item the launcher has shown (`screen.visible`):
    /// those stay put too, so the user's selection does not move.
    seen: usize,
}

struct Detail {
    game: GameDetail,
    cover: Option<String>,
    /// Screenshots fetched so far, by their index on the page.
    shots: BTreeMap<usize, String>,
    /// Screenshots asked for so far (indexes below this).
    asked: usize,
}

impl Detail {
    /// The gallery: the screenshots fetched, up to the first missing one,
    /// so the launcher's picture index is the page's.
    fn gallery(&self) -> Vec<String> {
        (0..).map_while(|n| self.shots.get(&n).cloned()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Job {
    Downloading(u8),
    Installing(u8),
    Removing,
}

enum Pending {
    RomList,
    PortList,
    Install { id: String },
    PortInstall { id: String, name: String },
    Remove { id: String },
    Launch,
    SettingsSet,
}

pub struct App {
    /// Messages to write, in order.
    pub out: Vec<Value>,
    /// Tasks to start.
    pub tasks: Vec<Task>,
    /// Set by `shutdown`: write `out` and exit.
    pub finished: bool,
    itch: Itch,
    state: State,
    settings: Settings,
    chip: String,
    sort: Sort,
    generation: u64,
    lists: HashMap<&'static str, List>,
    query: String,
    ports: Option<Vec<Port>>,
    /// The PortMaster catalog is on its way (asked once, however often
    /// the chip is passed).
    ports_loading: bool,
    details: HashMap<String, Detail>,
    failed: HashMap<String, Error>,
    jobs: HashMap<String, Job>,
    pending: HashMap<u64, Pending>,
    next_id: u64,
    open: Option<String>,
    offline_shown: bool,
    /// The launcher draws `screen.qr` (listed in `initialize.capabilities`).
    qr: bool,
    /// The launcher puts a new version in the old one's place
    /// (`rom.install.replace`); an older one would install a second copy.
    replace: bool,
    /// The launcher draws a wait by the buttons (`screen.transfer`,
    /// `button.hint`, `button.disabled`): the buttons keep their places
    /// while a game downloads and installs (Progresso-itch-baixando).
    waits: bool,
    /// Each running download's own stop, for "Cancel download".
    stops: HashMap<String, Arc<std::sync::atomic::AtomicBool>>,
    /// Bytes so far and expected of each running download.
    bytes: HashMap<String, (u64, u64)>,
    /// Why the last download or install of a game failed, shown on its
    /// detail screen until the next try.
    last_error: HashMap<String, Value>,
    /// Current list generations, read by running tasks.
    live: Arc<Live>,
    /// Numbers the cover windows (see `Task::Covers`).
    window: u64,
    /// Downloads waiting for the network to come back.
    waiting: HashSet<String>,
    /// The list a game's page was opened from.
    under: &'static str,
    /// The user's itch.io account, for the games they bought.
    account: Option<Account>,
    /// What they own, by game id (`author/slug`), once read.
    owned: Option<HashMap<String, Owned>>,
    owned_loading: bool,
    /// Games the user owns with no file for an enabled system.
    no_file: HashSet<String>,
    /// A QR code login waiting for the phone: set it to stop it.
    login: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The device's name, for itch.io's list of signed-in devices.
    device: String,
    /// Installed games already compared with their pages this session.
    checked: HashSet<String>,
}

impl App {
    /// `settings` is the module's settings file, used until `initialize`
    /// brings its own copy.
    pub fn new(itch: Itch, settings: &Value) -> App {
        let state = State::load(itch.cache().dir().parent().unwrap_or(std::path::Path::new(".")));
        let settings = Settings::from_json(settings);
        App {
            out: Vec::new(),
            tasks: Vec::new(),
            finished: false,
            itch,
            state,
            sort: settings.sort,
            settings,
            chip: "all".into(),
            generation: 0,
            lists: HashMap::new(),
            query: String::new(),
            ports: None,
            ports_loading: false,
            details: HashMap::new(),
            failed: HashMap::new(),
            jobs: HashMap::new(),
            pending: HashMap::new(),
            next_id: 1,
            open: None,
            offline_shown: false,
            qr: false,
            replace: false,
            waits: false,
            stops: HashMap::new(),
            bytes: HashMap::new(),
            last_error: HashMap::new(),
            live: Arc::default(),
            window: 0,
            waiting: HashSet::new(),
            under: "catalog",
            account: None,
            owned: None,
            owned_loading: false,
            no_file: HashSet::new(),
            login: None,
            device: String::new(),
            checked: HashSet::new(),
        }
    }

    /// Shared with the tasks: a list task of an older generation stops.
    pub fn live(&self) -> Arc<Live> {
        self.live.clone()
    }

    fn adult_allowed(&self) -> bool {
        self.settings.adult && self.state.adult_confirmed
    }

    // ---- output helpers -------------------------------------------------

    fn send(&mut self, method: &str, params: Value) {
        self.out.push(protocol::notify(method, params));
    }

    fn ask(&mut self, method: &str, params: Value, pending: Pending) {
        let id = self.next_id;
        self.next_id += 1;
        self.pending.insert(id, pending);
        self.out.push(protocol::request(id, method, params));
    }

    fn toast(&mut self, text: Value, tone: &str) {
        self.send("screen.toast", json!({"text": text, "tone": tone}));
    }

    // ---- launcher messages ------------------------------------------------

    pub fn handle_line(&mut self, line: &str) {
        match protocol::parse(line) {
            Some(Incoming::Call { id, method, params }) => self.call(id, &method, &params),
            Some(Incoming::Answer { id, result }) => self.answer(id, result),
            None => eprintln!("itchio: unreadable line from the launcher"),
        }
        self.sync_offline();
    }

    fn call(&mut self, id: Option<Value>, method: &str, params: &Value) {
        let s = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let result = match method {
            "initialize" => {
                if let Some(v) = params.get("settings").filter(|v| v.is_object()) {
                    self.settings = Settings::from_json(v);
                    self.sort = self.settings.sort;
                }
                self.qr = has_capability(params.get("capabilities"), "screen.qr");
                self.replace = has_capability(params.get("capabilities"), "rom.install.replace");
                let caps = params.get("capabilities");
                self.waits = ["screen.transfer", "button.hint", "button.disabled"]
                    .iter()
                    .all(|c| has_capability(caps, c));
                self.device = params.get("device").and_then(Value::as_str).unwrap_or("").chars().take(40).collect();
                self.account = Account::load(&self.home());
                let typed = params.get("settings").and_then(|v| v.get(KEY_SETTING)).cloned().unwrap_or(Value::Null);
                self.typed_key(&typed);
                if let Some(id) = &id {
                    self.out.push(protocol::reply(id, json!({"ready": true})));
                }
                self.start();
                self.check_updates(None);
                return;
            }
            "shutdown" => {
                self.finished = true;
                Some(json!({}))
            }
            "event" => {
                let data = params.get("data").cloned().unwrap_or(Value::Null);
                if params.get("name").and_then(Value::as_str) == Some("settings.changed") {
                    let key = data.get("key").and_then(Value::as_str).unwrap_or("").to_string();
                    if key == KEY_SETTING {
                        self.typed_key(data.get("value").unwrap_or(&Value::Null));
                    } else {
                        self.setting_changed(&key, data.get("value").unwrap_or(&Value::Null));
                    }
                }
                Some(json!({}))
            }
            "action.invoke" => {
                let context = params.get("context").cloned().unwrap_or(Value::Null);
                // Reply first: the launcher waits at most a second.
                if let Some(id) = &id {
                    self.out.push(protocol::reply(id, json!({})));
                }
                self.action(&s("action"), &context);
                return;
            }
            "screen.select" => {
                self.under = if s("screen") == "search" { "search" } else { "catalog" };
                if s("item") == LOGIN_ITEM {
                    self.start_login();
                } else {
                    self.open_detail(&s("item"));
                }
                Some(json!({}))
            }
            "screen.chip" => {
                let chip = s("chip");
                if chip != self.chip && (chip == "all" || self.settings.shows(&chip) || chip == "owned" && self.owned_chip()) {
                    self.chip = chip;
                    self.reload();
                }
                Some(json!({}))
            }
            "screen.back" => {
                // Back from a game's page to the list under it: that list's
                // wait sign comes back if it is still loading.
                if s("screen").starts_with("game:") {
                    self.open = None;
                    self.busy_if_loading(self.under);
                }
                Some(json!({}))
            }
            "screen.more" => {
                let screen = if s("screen") == "search" { "search" } else { "catalog" };
                self.more(screen);
                Some(json!({}))
            }
            "screen.visible" => {
                let n = |k: &str| params.get(k).and_then(Value::as_u64).map(|v| v as usize);
                let screen = s("screen");
                if let (Some(from), Some(to)) = (n("from"), n("to")) {
                    match screen.strip_prefix("game:") {
                        Some(id) => self.want_shots(id, to + 1),
                        None if screen == "catalog" || screen == "search" => self.covers(&screen, from, to.max(from)),
                        None => {}
                    }
                }
                Some(json!({}))
            }
            "screen.search" => {
                self.search(&s("text"));
                Some(json!({}))
            }
            "screen.dismissed" => {
                if s("id") == "login" {
                    if let Some(stop) = self.login.take() {
                        stop.store(true, std::sync::atomic::Ordering::Relaxed);
                        log!("login: closed by the user");
                    }
                }
                Some(json!({}))
            }
            "screen.answer" => {
                let yes = params.get("yes").and_then(Value::as_bool).unwrap_or(false);
                self.answered(&s("id"), yes);
                Some(json!({}))
            }
            "port.progress" => {
                let id = format!("port:{}", s("name"));
                let pct = params.get("progress").and_then(Value::as_u64).unwrap_or(0).min(100) as u8;
                if self.jobs.contains_key(&id) {
                    self.jobs.insert(id.clone(), Job::Installing(pct));
                    self.patch_button(&id);
                }
                None
            }
            _ => {
                if let Some(id) = &id {
                    self.out.push(protocol::error(id, protocol::METHOD_NOT_FOUND, method));
                }
                return;
            }
        };
        if let (Some(id), Some(result)) = (id, result) {
            self.out.push(protocol::reply(&id, result));
        }
    }

    fn start(&mut self) {
        // Adult content off forgets an earlier "I am 18", as turning the
        // switch off does while the app is open.
        if !self.settings.adult && self.state.adult_confirmed {
            self.state.adult_confirmed = false;
            self.state.save();
        }
        log!(
            "start: adult {} (confirmed {}), violence {}, paid {}, sort {}, chips {:?}",
            self.settings.adult,
            self.state.adult_confirmed,
            self.settings.violence,
            self.settings.paid,
            self.sort.key(),
            self.settings.chips()
        );
        self.ask("rom.list", json!({}), Pending::RomList);
        self.ask("port.list", json!({}), Pending::PortList);
        self.summary();
        self.account_row();
        self.load_owned();
        self.reload();
        if self.settings.adult && !self.state.adult_confirmed {
            self.ask_adult();
        }
    }

    fn summary(&mut self) {
        let n = self.state.installed.len();
        self.send("ui.update", json!({"target": "app:summary", "value": protocol::text("@summary", json!({"n": n}))}));
    }

    fn ask_adult(&mut self) {
        self.send(
            "screen.confirm",
            json!({"id": "adult", "text": "@confirm.adult", "yes": "@confirm.adult_yes", "no": "@cancel"}),
        );
    }

    fn setting_changed(&mut self, key: &str, value: &Value) {
        let changed = self.settings.apply(key, value);
        if key == "adult" {
            if self.settings.adult && !self.state.adult_confirmed {
                self.ask_adult();
                return;
            }
            if !self.settings.adult && self.state.adult_confirmed {
                self.state.adult_confirmed = false;
                self.state.save();
            }
        }
        if key == "sort" {
            self.sort = self.settings.sort;
        }
        if self.chip != "all" && !self.settings.shows(&self.chip) && !(self.chip == "owned" && self.owned_chip()) {
            self.chip = "all".into();
        }
        if changed {
            self.reload();
        }
    }

    fn answered(&mut self, id: &str, yes: bool) {
        if id == "adult" {
            if yes {
                self.state.adult_confirmed = true;
                self.state.save();
                self.reload();
            } else {
                self.settings.adult = false;
                self.ask("settings.set", json!({"key": "adult", "value": false}), Pending::SettingsSet);
            }
        }
    }

    fn action(&mut self, action: &str, context: &Value) {
        let item = context
            .get("item")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| context.get("screen").and_then(Value::as_str).and_then(|s| s.strip_prefix("game:")).map(str::to_string))
            .or_else(|| self.open.clone());
        match (action, item) {
            ("sort", _) => {
                self.sort = self.sort.next();
                self.reload();
                let label = sort_label(self.sort);
                self.toast(json!(label), "info");
            }
            ("clear-cache", _) => {
                let ok = self.itch.cache().clear().is_ok();
                self.details.clear();
                self.toast(json!(if ok { "@toast.cache_cleared" } else { "@error.other" }), if ok { "good" } else { "bad" });
            }
            ("download", Some(id)) => self.download(&id),
            ("cancel-download", Some(id)) => {
                if let Some(stop) = self.stops.get(&id) {
                    log!("download {id}: cancelled");
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            ("logout", _) => {
                if self.account.is_some() {
                    self.sign_out();
                    self.toast(json!("@toast.signed_out"), "info");
                }
            }
            ("install", Some(id)) => self.install(&id),
            ("delete-download", Some(id)) => self.delete_download(&id),
            ("play", Some(id)) => self.play(&id),
            // The launcher asks the user itself before removing.
            ("remove", Some(id)) => self.remove(&id),
            ("show-qr", Some(id)) if self.qr => {
                if let Some(item) = self.find(&id).cloned() {
                    let paid = !self.owns(&id) && self.details.get(&id).is_some_and(|d| !d.game.price.downloadable());
                    let text = if paid { "@qr.buy_text" } else { "@qr.text" };
                    self.send("screen.qr", json!({"id": "page", "title": item.feed.title, "value": item.feed.url, "text": text}));
                }
            }
            (other, _) => eprintln!("itchio: unknown action {other}"),
        }
    }

    // ---- answers to our requests ----------------------------------------

    fn answer(&mut self, id: u64, result: Result<Value, RpcError>) {
        let Some(pending) = self.pending.remove(&id) else { return };
        match (pending, result) {
            (Pending::RomList, Ok(v)) => {
                self.show_space(&v);
                let keys = list_of(&v, "games", "game_key");
                if self.state.retain_present(&keys, None) {
                    self.state.save();
                    self.summary();
                }
            }
            (Pending::PortList, Ok(v)) => {
                let names = list_of(&v, "ports", "name");
                let keys = self.rom_keys();
                if self.state.retain_present(&keys, Some(&names)) {
                    self.state.save();
                    self.summary();
                }
            }
            (Pending::RomList | Pending::PortList, Err(e)) => eprintln!("itchio: list of installed games: {e}"),
            (Pending::Install { id }, result) => {
                self.jobs.remove(&id);
                match result.map(|v| v.get("game_key").and_then(Value::as_str).map(str::to_string)) {
                    Ok(Some(game_key)) => {
                        log!("rom.install {id}: installed as {game_key}");
                        if let Some(ready) = self.state.ready.remove(&id) {
                            let _ = std::fs::remove_file(self.home().join(&ready.file));
                            self.state.updates.remove(&id);
                            let installed = Installed {
                                system: ready.system,
                                game_key,
                                upload_id: ready.upload_id,
                                etag: ready.etag,
                                port: None,
                            };
                            self.installed(&id, installed);
                        }
                    }
                    Ok(None) => {
                        log!("rom.install {id}: answer without game_key");
                        self.fail(&id, protocol::text("@error.install", json!({"detail": "no game_key"})));
                    }
                    Err(e) => {
                        log!("rom.install {id}: error {} {}", e.code, e.message);
                        self.install_failed(&id, &e);
                    }
                }
                self.refresh(&id);
            }
            (Pending::PortInstall { id, name }, result) => {
                self.jobs.remove(&id);
                match result {
                    Ok(v) => {
                        let game_key = v.get("game_key").and_then(Value::as_str).unwrap_or("").to_string();
                        log!("port.install {name}: installed");
                        let installed =
                            Installed { system: "ports".into(), game_key, upload_id: 0, etag: None, port: Some(name) };
                        self.installed(&id, installed);
                    }
                    // A port installed outside the app is not ours to manage.
                    Err(e) if e.message.to_ascii_lowercase().contains("already") => {
                        log!("port.install {name}: already installed by PortMaster");
                        self.state.external_ports.insert(name);
                        self.state.save();
                        self.toast(json!("@toast.already_portmaster"), "info");
                    }
                    Err(e) => {
                        log!("port.install {name}: error {} {}", e.code, e.message);
                        self.install_failed(&id, &e);
                    }
                }
                self.refresh(&id);
            }
            (Pending::Remove { id }, result) => {
                self.jobs.remove(&id);
                match result {
                    // `false`: the user said no in the launcher's dialog.
                    Ok(v) if v.get("removed").and_then(Value::as_bool) == Some(false) => {}
                    Ok(_) => {
                        self.state.installed.remove(&id);
                        self.state.updates.remove(&id);
                        self.state.save();
                        self.summary();
                        self.toast(json!("@toast.removed"), "info");
                        self.ask("rom.list", json!({}), Pending::RomList);
                    }
                    Err(e) => {
                        log!("remove {id}: error {} {}", e.code, e.message);
                        self.fail(&id, protocol::text("@error.remove", json!({"detail": e.message})));
                    }
                }
                self.refresh(&id);
            }
            (Pending::Launch, Err(e)) => self.toast(protocol::text("@error.launch", json!({"detail": e.message})), "bad"),
            (Pending::Launch | Pending::SettingsSet, _) => {}
        }
    }

    fn installed(&mut self, id: &str, installed: Installed) {
        self.state.installed.insert(id.to_string(), installed);
        self.state.save();
        self.summary();
        self.ask("rom.list", json!({}), Pending::RomList);
        let name = self.find(id).map(|i| i.feed.title.clone()).unwrap_or_default();
        self.toast(protocol::text("@toast.installed", json!({"name": name})), "good");
    }

    /// The launcher's refusal, in its own words unless it is the quota.
    fn install_failed(&mut self, id: &str, e: &RpcError) {
        if e.code == protocol::LIMIT || e.message.to_ascii_lowercase().contains("quota") {
            self.fail(id, json!("@error.quota"));
            self.ask("rom.list", json!({}), Pending::RomList);
        } else {
            self.fail(id, protocol::text("@error.install", json!({"detail": e.message})));
        }
    }

    /// A failure the user must see: a toast now, and a line on the game's
    /// detail screen until the next try.
    fn fail(&mut self, id: &str, text: Value) {
        self.last_error.insert(id.to_string(), text.clone());
        self.toast(text, "bad");
    }

    /// `rom.list` brings the space this module's games use (ROMs and ports)
    /// and its quota; the settings page shows it.
    fn show_space(&mut self, v: &Value) {
        let (Some(used), Some(limit)) = (v.get("used").and_then(Value::as_u64), v.get("limit").and_then(Value::as_u64))
        else {
            return;
        };
        let value = protocol::text("@row.space_value", json!({"used": human_size(used), "limit": human_size(limit)}));
        let progress = (used.saturating_mul(100) / limit.max(1)).min(100);
        self.send("ui.update", json!({"target": "row:espaco", "value": value, "progress": progress}));
    }

    fn rom_keys(&self) -> Vec<String> {
        self.state.installed.values().filter(|g| g.port.is_none()).map(|g| g.game_key.clone()).collect()
    }

    fn home(&self) -> std::path::PathBuf {
        self.itch.cache().dir().parent().map(|p| p.to_path_buf()).unwrap_or_default()
    }

    // ---- task results ---------------------------------------------------

    pub fn handle_done(&mut self, done: Done) {
        if matches!(done, Done::Ports(_)) {
            self.ports_loading = false;
        }
        match done {
            Done::ListPart { screen, generation, lane, items } => self.list_part(&screen, generation, lane, items),
            Done::ListEnd { screen, generation, full, error } => {
                let key = if screen == "search" { "search" } else { "catalog" };
                let Some(list) = self.lists.get_mut(key).filter(|l| l.generation == generation) else { return };
                list.loading = false;
                list.more = !full.is_empty();
                let more = list.more;
                list.sources = full;
                let count = list.items.len();
                self.send("screen.patch", json!({"screen": key, "more": more, "footer": footer(count)}));
                if let Some(e) = error {
                    self.error_toast(&e, "@error.list");
                }
            }
            Done::Ports(result) => match result {
                Ok(ports) => {
                    self.ports = Some(ports);
                    if self.chip == "ports" {
                        if let Some(list) = self.lists.get("catalog") {
                            let generation = list.generation;
                            self.fill_ports(generation);
                        }
                    }
                }
                Err(e) => {
                    if let Some(list) = self.lists.get_mut("catalog") {
                        list.loading = false;
                    }
                    self.error_toast(&e, "@error.list");
                }
            },
            Done::Detail { id, result, cover } => match result {
                Ok(game) => {
                    self.failed.remove(&id);
                    self.details.insert(id.clone(), Detail { game: *game, cover, shots: BTreeMap::new(), asked: 0 });
                    if self.open.as_deref() == Some(&id) {
                        self.show_detail(&id);
                        // The first picture, and the next one ahead of L/R.
                        self.want_shots(&id, 1);
                    }
                    if let Some(path) = self.details[&id].cover.clone() {
                        self.patch_item(&id, json!({"image": path}));
                    }
                }
                Err(e) => {
                    self.failed.insert(id.clone(), e.clone());
                    if self.open.as_deref() == Some(&id) {
                        self.show_detail(&id);
                    }
                }
            },
            Done::Shot { id, index, path } => {
                let Some(d) = self.details.get_mut(&id) else { return };
                let before = d.gallery().len();
                match path {
                    Some(path) => {
                        d.shots.insert(index, path);
                    }
                    // Could not be had: let a later look ask again.
                    None => d.asked = d.asked.min(index),
                }
                let gallery = d.gallery();
                if gallery.len() != before && self.open.as_deref() == Some(&id) {
                    self.send("screen.patch", json!({"screen": format!("game:{id}"), "gallery": gallery}));
                }
            }
            Done::Cover { screen, id, path } => {
                self.send("screen.patch", json!({"screen": screen, "target": format!("item:{id}"), "image": path}));
            }
            Done::Progress { id, done, total } => {
                let percent = if total > 0 { (done.min(total) * 100 / total) as u8 } else { 0 };
                self.bytes.insert(id.clone(), (done, total));
                if self.waits {
                    self.patch_wait(&id);
                }
                if self.waiting.remove(&id) {
                    self.patch_button(&id);
                }
                if let Some(Job::Downloading(p)) = self.jobs.get_mut(&id) {
                    if *p != percent {
                        *p = percent;
                        self.patch_button(&id);
                    }
                }
            }
            Done::Downloaded { id, result } => {
                self.waiting.remove(&id);
                self.downloaded(&id, result);
            }
            Done::Waiting { id } => {
                if self.waiting.insert(id.clone()) {
                    log!("download {id}: lost the network, trying again");
                    self.patch_button(&id);
                }
            }
            Done::LoginCode(started) => {
                if self.login.is_some() {
                    log!("login: code {} shown", started.user_code);
                    self.send("screen.busy", json!({"text": null}));
                    self.send(
                        "screen.qr",
                        json!({"id": "login", "title": "@login.title", "value": started.url, "text": "@login.text", "code": started.user_code}),
                    );
                }
            }
            Done::LoginEnd(end) => self.login_end(end),
            Done::OwnedFiles { id, fits } => {
                if fits == Some(false) && self.no_file.insert(id.clone()) {
                    log!("owned {id}: no file for an enabled system");
                    if self.open.as_deref() == Some(id.as_str()) {
                        self.show_detail(&id);
                    }
                }
            }
            Done::Owned(result) => {
                self.owned_loading = false;
                match result {
                    Ok(games) => {
                        log!("owned: {} games", games.len());
                        let map = games.into_iter().filter_map(|g| Some((crate::feed::game_id(&g.url)?, g))).collect();
                        self.owned = Some(map);
                        if self.chip == "owned" {
                            self.fill_owned();
                        }
                    }
                    Err(Error::SignedOut) => {
                        self.sign_out();
                        self.toast(json!("@error.signed_out"), "bad");
                    }
                    Err(e) => {
                        log!("owned: {e}");
                        if self.chip == "owned" {
                            if let Some(generation) = self.lists.get("catalog").map(|l| l.generation) {
                                self.handle_done(Done::ListEnd { screen: "catalog".into(), generation, full: Vec::new(), error: Some(e) });
                            }
                        }
                    }
                }
            }
            Done::Update { id, newer } => {
                let changed = match newer {
                    Some(true) => self.state.updates.insert(id.clone()),
                    Some(false) => self.state.updates.remove(&id),
                    None => false,
                };
                if changed {
                    log!("update {id}: {}", if newer == Some(true) { "a newer file" } else { "up to date" });
                    self.state.save();
                    self.refresh(&id);
                }
            }
        }
        self.sync_offline();
    }

    fn sync_offline(&mut self) {
        match self.itch.online() {
            Some(false) if !self.offline_shown => {
                self.offline_shown = true;
                self.send("screen.offline", json!({"text": "@offline"}));
            }
            Some(true) if self.offline_shown => {
                self.offline_shown = false;
                self.send("screen.offline", json!({"text": null}));
            }
            _ => {}
        }
    }

    fn error_toast(&mut self, e: &Error, fallback: &str) {
        let key = match e {
            Error::Offline => return, // the header badge says it
            Error::RateLimited => "@error.busy",
            Error::NotFree(_) => "@error.not_free",
            Error::NoFile => "@error.no_file",
            Error::TooLarge => "@error.too_large",
            Error::Cancelled => return,
            Error::SignedOut => "@error.signed_out",
            Error::NotApproved => "@login.unavailable",
            Error::Parse(_) | Error::Other(_) => fallback,
        };
        if let Error::Parse(d) | Error::Other(d) = e {
            eprintln!("itchio: {d}");
        }
        self.toast(json!(key), "bad");
    }

    // ---- lists ------------------------------------------------------------

    fn reload(&mut self) {
        self.generation += 1;
        let generation = self.generation;
        self.lists.insert("catalog", List { generation, page: 1, loading: true, ..List::default() });
        self.live.set("catalog", generation);
        self.show_list("catalog");
        self.send("screen.busy", json!({"text": "@busy.list"}));
        self.load("catalog", 1);
    }

    fn load(&mut self, screen: &'static str, page: u32) {
        let generation = self.lists[screen].generation;
        if self.chip == "owned" {
            if self.account.is_none() || self.owned.is_some() {
                self.fill_owned();
            } else {
                self.load_owned();
            }
            return;
        }
        if self.chip == "ports" {
            match self.ports {
                Some(_) => self.fill_ports(generation),
                None if self.ports_loading => {}
                None => {
                    self.ports_loading = true;
                    self.tasks.push(Task::Ports);
                }
            }
            return;
        }
        let sources = if page == 1 {
            catalog::sources(&self.chip, &self.settings, self.adult_allowed())
        } else {
            self.lists[screen].sources.clone()
        };
        if sources.is_empty() {
            self.handle_done(Done::ListEnd { screen: screen.into(), generation, full: Vec::new(), error: None });
            return;
        }
        self.tasks.push(Task::List {
            screen: screen.into(),
            generation,
            sources,
            sort: self.sort,
            free_only: !self.settings.paid,
            page,
        });
    }

    fn fill_ports(&mut self, generation: u64) {
        let mut items: Vec<Item> = self.ports.iter().flatten().map(port_item).collect();
        if self.sort == Sort::New {
            items.sort_by(|a, b| b.feed.published.cmp(&a.feed.published));
        }
        self.list_part("catalog", generation, 0, items);
        self.handle_done(Done::ListEnd { screen: "catalog".into(), generation, full: Vec::new(), error: None });
    }

    fn more(&mut self, screen: &'static str) {
        let Some(list) = self.lists.get_mut(screen) else { return };
        if list.loading || !list.more {
            return;
        }
        list.loading = true;
        list.page += 1;
        list.base = list.items.len();
        list.parts.clear();
        let page = list.page;
        self.load(screen, page);
    }

    fn search(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.query = text.to_string();
        self.generation += 1;
        let generation = self.generation;
        self.lists.insert("search", List { generation, page: 1, loading: true, ..List::default() });
        self.live.set("search", generation);
        self.show_list("search");
        self.send("screen.busy", json!({"text": "@busy.search"}));
        let ports: Vec<Item> = if self.chip == "ports" || self.chip == "all" {
            self.ports
                .iter()
                .flatten()
                .filter(|p| catalog::matches(text, &p.title, &p.description))
                .map(port_item)
                .collect()
        } else {
            Vec::new()
        };
        if !ports.is_empty() {
            self.list_part("search", generation, usize::MAX, ports);
        }
        let sources = if self.chip == "ports" {
            Vec::new()
        } else {
            catalog::sources(&self.chip, &self.settings, self.adult_allowed())
        };
        if sources.is_empty() {
            self.handle_done(Done::ListEnd { screen: "search".into(), generation, full: Vec::new(), error: None });
        } else {
            self.tasks.push(Task::Search { generation, sources, free_only: !self.settings.paid, query: text.into() });
        }
    }

    /// One source's page reached the list. When the new order only adds
    /// at the end, the launcher gets an append; when it re-sorts what is
    /// not seen yet, the screen is shown again in place (the launcher keeps
    /// the cursor's row, which the kept prefix keeps on the same item).
    fn list_part(&mut self, screen: &str, generation: u64, lane: usize, items: Vec<Item>) {
        let key = if screen == "search" { "search" } else { "catalog" };
        if self.lists.get(key).map(|l| l.generation) != Some(generation) {
            return;
        }
        let incoming: Vec<Item> = items.into_iter().filter(|i| self.hidden_reason(i).is_none()).collect();
        let sort = if key == "search" { Sort::Popular } else { self.sort };
        let list = self.lists.get_mut(key).unwrap();
        match list.parts.iter_mut().find(|(l, _)| *l == lane) {
            Some((_, part)) => {
                for item in incoming {
                    if !part.iter().any(|i| i.feed.id == item.feed.id) {
                        part.push(item);
                    }
                }
            }
            None => list.parts.push((lane, incoming)),
        }
        let parts: Vec<Vec<Item>> = list.parts.iter().map(|(_, p)| p.clone()).collect();
        let keep = list.base.max(list.seen);
        let arranged = catalog::arrange(&list.items, keep, &parts, sort);
        let old = std::mem::replace(&mut list.items, arranged);
        let loading = list.loading;
        let now = &self.lists[key].items;
        let same_start = now.len() >= old.len() && now.iter().zip(&old).all(|(a, b)| a.feed.id == b.feed.id);
        if same_start {
            if now.len() == old.len() {
                return;
            }
            let json: Vec<Value> = now[old.len()..].iter().map(|i| self.item_json(i)).collect();
            for chunk in json.chunks(CHUNK) {
                self.send("screen.patch", json!({"screen": key, "append": chunk}));
            }
        } else {
            self.show_list(key);
        }
        // Any show or patch ends the launcher's busy sign; keep it while
        // sources are still on their way, but only over the list itself:
        // the sign covers whatever screen is on top.
        if loading && self.open.is_none() {
            self.busy_if_loading(key);
        }
    }

    fn busy_if_loading(&mut self, key: &'static str) {
        if self.lists.get(key).is_some_and(|l| l.loading) {
            self.send("screen.busy", json!({"text": if key == "search" { "@busy.search" } else { "@busy.list" }}));
        }
    }

    /// Covers for the items around what the launcher shows: the visible
    /// ones first, then outwards. A new window stops the previous one's
    /// fetches.
    fn covers(&mut self, screen: &str, from: usize, to: usize) {
        let key = if screen == "search" { "search" } else { "catalog" };
        let Some(list) = self.lists.get(key) else { return };
        if list.items.is_empty() {
            return;
        }
        let last = list.items.len() - 1;
        let (lo, hi) = (from.saturating_sub(COVERS_BEFORE).min(last), to.saturating_add(COVERS_AFTER).min(last));
        let distance = |i: usize| if i < from { from - i } else { i.saturating_sub(to) };
        let mut wanted: Vec<(usize, &Item)> = (lo..=hi)
            .map(|i| (i, &list.items[i]))
            .filter(|(_, item)| item.feed.image.is_some())
            .filter(|(_, item)| self.itch.cache().image(&cover_stem(&item.feed.id)).is_none())
            .collect();
        wanted.sort_by_key(|(i, _)| (distance(*i), *i));
        let jobs: Vec<(String, String)> =
            wanted.into_iter().filter_map(|(_, item)| Some((item.feed.id.clone(), item.feed.image.clone()?))).collect();
        let generation = list.generation;
        if let Some(list) = self.lists.get_mut(key) {
            list.seen = list.seen.max(to + 1);
        }
        self.window += 1;
        self.live.set_window(key, self.window);
        if !jobs.is_empty() {
            self.tasks.push(Task::Covers { screen: key.into(), generation, window: self.window, jobs });
        }
    }

    /// Screenshots of a game up to index `upto`, each asked for once.
    fn want_shots(&mut self, id: &str, upto: usize) {
        let Some(d) = self.details.get_mut(id) else { return };
        let urls = &d.game.screenshots;
        let end = (upto + 1).min(urls.len());
        if d.asked >= end {
            return;
        }
        let jobs: Vec<(usize, String)> = (d.asked..end).map(|n| (n, urls[n].clone())).collect();
        d.asked = end;
        self.tasks.push(Task::Shots { id: id.to_string(), jobs });
    }

    fn show_list(&mut self, key: &'static str) {
        let list = &self.lists[key];
        let items: Vec<Value> = list.items.iter().take(CHUNK).map(|i| self.item_json(i)).collect();
        let rest: Vec<Value> = list.items.iter().skip(CHUNK).map(|i| self.item_json(i)).collect();
        let mut screen = json!({
            "id": key, "layout": "collection", "items": items, "more": list.more, "footer": footer(list.items.len()),
        });
        if key == "catalog" {
            screen["title"] = json!("@title.catalog");
            let mut chips = vec![json!({"id": "all", "label": "@chip.all", "selected": self.chip == "all"})];
            if self.owned_chip() {
                chips.push(json!({"id": "owned", "label": "@chip.owned", "selected": self.chip == "owned"}));
            }
            for c in self.settings.chips() {
                chips.push(json!({"id": c, "label": chip_label(c), "selected": self.chip == c}));
            }
            screen["chips"] = json!(chips);
            screen["buttons"] = json!({"x": {"label": sort_label(self.sort), "action": "sort"}});
        } else {
            screen["title"] = protocol::text("@title.search", json!({"text": self.query}));
        }
        self.send("screen.show", screen);
        for chunk in rest.chunks(CHUNK) {
            self.send("screen.patch", json!({"screen": key, "append": chunk}));
        }
    }

    fn find(&self, id: &str) -> Option<&Item> {
        self.lists.values().flat_map(|l| l.items.iter()).find(|i| i.feed.id == id)
    }

    /// A port the user installed with PortMaster itself, outside the app.
    fn external(&self, id: &str) -> bool {
        id.strip_prefix("port:").is_some_and(|n| self.state.external_ports.contains(n))
    }

    fn port(&self, id: &str) -> Option<&Port> {
        let name = id.strip_prefix("port:")?;
        self.ports.iter().flatten().find(|p| p.name == name)
    }

    fn content(&self, item: &Item) -> Content {
        let detail = self.details.get(&item.feed.id).map(|d| d.game.clone()).or_else(|| self.itch.cached_detail(&item.feed.id));
        let port_paid = self.port(&item.feed.id).map(|p| p.availability == "paid");
        Content {
            adult: detail.as_ref().map(GameDetail::is_adult),
            violent: detail.as_ref().map(GameDetail::violent),
            paid: port_paid.or(Some(
                !self.owns(&item.feed.id) && (item.feed.price_cents > 0 || detail.is_some_and(|d| !d.price.downloadable())),
            )),
        }
    }

    fn hidden_reason(&self, item: &Item) -> Option<Hidden> {
        // Feeds without `nsfw/` already leave adult games out; a game only
        // reaches us marked adult through a page we read.
        settings::hidden(&self.settings, self.adult_allowed(), self.content(item))
    }

    fn item_json(&self, item: &Item) -> Value {
        if item.feed.id == LOGIN_ITEM {
            return json!({"id": LOGIN_ITEM, "title": "@login.item", "subtitle": "@login.item_sub", "badge": "@login.badge", "tone": "info"});
        }
        let (badge, tone) = self.badge(item);
        let label = chip_label(&item.system);
        let subtitle = match (label.is_empty(), item.feed.summary.is_empty()) {
            (_, true) => label.to_string(),
            (true, false) => item.feed.summary.clone(),
            (false, false) => format!("{label} · {}", item.feed.summary),
        };
        json!({
            "id": item.feed.id, "title": item.feed.title, "subtitle": subtitle, "badge": badge, "tone": tone,
            "image": self.itch.cache().image(&cover_stem(&item.feed.id)),
        })
    }

    fn badge(&self, item: &Item) -> (Value, &'static str) {
        let id = &item.feed.id;
        match self.jobs.get(id) {
            Some(Job::Downloading(_) | Job::Installing(_)) => return (json!("@badge.downloading"), "info"),
            Some(Job::Removing) | None => {}
        }
        if self.state.updates.contains(id) && self.state.installed.contains_key(id) {
            return (json!("@badge.update"), "info");
        }
        if self.state.installed.contains_key(id) {
            return (json!("@badge.installed"), "good");
        }
        if self.external(id) {
            return (json!("@badge.portmaster"), "good");
        }
        if self.state.ready.contains_key(id) {
            return (json!("@badge.ready"), "info");
        }
        if self.owns(id) {
            return (json!("@badge.owned"), "info");
        }
        if let Some(port) = self.port(id) {
            return match port.availability.as_str() {
                "demo" => (json!("@badge.demo"), "muted"),
                "paid" => (json!("@badge.paid"), "muted"),
                _ => (json!("@badge.free"), "good"),
            };
        }
        match self.details.get(id).map(|d| &d.game.price) {
            Some(Price::Paid(text)) if !text.is_empty() => (json!(text), "muted"),
            Some(Price::Paid(_)) => (json!("@badge.paid"), "muted"),
            Some(Price::PayWhatYouWant) => (json!("@badge.pwyw"), "good"),
            _ if item.feed.price_cents > 0 => (json!(price_text(&item.feed)), "muted"),
            _ => (json!("@badge.free"), "good"),
        }
    }

    fn patch_item(&mut self, id: &str, fields: Value) {
        for key in ["catalog", "search"] {
            if self.lists.get(key).is_some_and(|l| l.items.iter().any(|i| i.feed.id == id)) {
                let mut params = json!({"screen": key, "target": format!("item:{id}")});
                for (k, v) in fields.as_object().into_iter().flatten() {
                    params[k] = v.clone();
                }
                self.send("screen.patch", params);
            }
        }
    }

    /// After a job ends: the open detail's buttons and the list badge.
    fn refresh(&mut self, id: &str) {
        if self.open.as_deref() == Some(id) {
            self.show_detail(id);
        }
        if let Some(item) = self.find(id).cloned() {
            let (badge, tone) = self.badge(&item);
            self.patch_item(id, json!({"badge": badge, "tone": tone}));
        }
    }

    // ---- detail -------------------------------------------------------------

    fn open_detail(&mut self, id: &str) {
        let Some(item) = self.find(id).cloned() else { return };
        self.open = Some(id.to_string());
        self.check_updates(Some(id));
        if let Some((key, game)) = self.owned_key(id).filter(|_| !self.no_file.contains(id)) {
            let enabled = self.settings.chips().into_iter().filter(|c| systems::by_id(c).is_some()).collect();
            self.tasks.push(Task::OwnedFiles { id: id.to_string(), key, game, enabled });
        }
        if self.details.contains_key(id) {
            self.show_detail(id);
            return;
        }
        self.failed.remove(id);
        self.show_detail(id);
        self.send("screen.busy", json!({"text": "@busy.game"}));
        self.tasks.push(Task::Detail { id: id.to_string(), url: item.feed.url.clone(), cover: item.feed.image.clone() });
    }

    fn show_detail(&mut self, id: &str) {
        let Some(item) = self.find(id).cloned() else { return };
        let detail = self.details.get(id);
        let port = self.port(id).cloned();
        let mut screen = json!({
            "id": format!("game:{id}"), "title": item.feed.title, "layout": "detail",
            "image": detail.and_then(|d| d.cover.clone()).or_else(|| self.itch.cache().image(&cover_stem(id))),
            "gallery": detail.map(Detail::gallery).unwrap_or_default(),
            "subtitle": chip_label(&item.system),
            "text": port.as_ref().map(|p| p.description.clone()).unwrap_or_else(|| item.feed.summary.clone()),
            "facts": [], "buttons": [],
        });
        // A port does not need its itch.io page: PortMaster's entry says
        // what we show, the page only adds images and content flags.
        let fallback;
        let game = match (detail, self.failed.get(id), &port) {
            (Some(d), _, _) => &d.game,
            (None, Some(_), Some(p)) => {
                fallback = port_game(p);
                &fallback
            }
            (None, Some(e), None) => {
                screen["text"] = json!(if *e == Error::Offline { "@error.offline_game" } else { "@error.read" });
                screen["buttons"] = json!(self.qr_button(false).into_iter().collect::<Vec<_>>());
                self.send("screen.show", screen);
                return;
            }
            (None, None, _) => {
                self.send("screen.show", screen);
                return;
            }
        };
        if let Some(reason) = self.hidden_reason(&item) {
            let text = match reason {
                Hidden::Adult => "@hidden.adult",
                Hidden::Violence => "@hidden.violence",
                Hidden::Paid => "@hidden.paid",
            };
            screen["image"] = Value::Null;
            screen["gallery"] = json!([]);
            screen["text"] = json!(text);
            screen["buttons"] = json!(self.qr_button(false).into_iter().collect::<Vec<_>>());
            self.send("screen.show", screen);
            return;
        }
        // A game the user bought has no system until its files are known.
        let mut subtitle: Vec<String> = Some(chip_label(&item.system)).filter(|l| !l.is_empty()).map(str::to_string).into_iter().collect();
        if !game.author.is_empty() {
            subtitle.push(game.author.clone());
        }
        if let Some(y) = game.year {
            subtitle.push(y.to_string());
        }
        let mut facts = Vec::new();
        if let Some(p) = &port {
            facts.push(fact("@fact.porter", json!(p.porters.join(", ")), None));
            if !p.genres.is_empty() {
                facts.push(fact("@fact.genre", json!(p.genres.join(", ")), None));
            }
            facts.push(fact("@fact.size", json!(human_size(p.size)), None));
            let by = if self.external(id) { "@fact.already_portmaster" } else { "@fact.by_portmaster" };
            facts.push(fact("@fact.install", json!(by), Some("info")));
        } else {
            facts.push(match &game.price {
                Price::Free => fact("@fact.price", json!("@price.free"), Some("good")),
                Price::PayWhatYouWant => fact("@fact.price", json!("@price.pwyw"), Some("good")),
                Price::Paid(t) if !t.is_empty() => fact("@fact.price", json!(t), None),
                Price::Paid(_) => fact("@fact.price", json!("@badge.paid"), None),
            });
            if let Some((_, size)) = game.files.iter().find(|(n, _)| systems::system_for_file(n, &item.system).is_some()) {
                facts.push(fact("@fact.size", json!(size), None));
            }
            if let Some(g) = &game.genre {
                facts.push(fact("@fact.genre", json!(g), None));
            }
            if !game.price.downloadable() && !self.owns(id) && !self.qr {
                // Bought on the site; the address, where the launcher draws no QR code.
                let address = item.feed.url.trim_start_matches("https://").to_string();
                facts.push(fact("@fact.buy", json!(address), Some("info")));
            }
        }
        screen["subtitle"] = json!(subtitle.join(" · "));
        screen["text"] = json!(if port.is_some() || game.description.is_empty() {
            screen["text"].as_str().unwrap_or("").to_string()
        } else {
            game.description.clone()
        });
        if let Some(ready) = self.state.ready.get(id) {
            let name = ready.file.rsplit('/').next().unwrap_or(&ready.file);
            facts.push(fact("@fact.downloaded", json!(format!("{name} · {}", human_size(ready.size))), Some("good")));
        }
        if self.updatable(id) {
            facts.push(fact("@fact.update", json!("@update_available"), Some("info")));
        }
        if self.no_file.contains(id) {
            facts.push(fact("@fact.files", json!("@no_file_here"), Some("muted")));
        }
        if let Some(e) = self.last_error.get(id) {
            facts.push(fact("@fact.error", e.clone(), Some("bad")));
        }
        screen["facts"] = json!(facts);
        screen["buttons"] = json!(self.buttons(id, game, port.is_some()));
        if self.waits {
            screen["transfer"] = self.transfer(id);
        }
        self.send("screen.show", screen);
    }

    fn buttons(&self, id: &str, game: &GameDetail, is_port: bool) -> Vec<Value> {
        if let Some(buttons) = self.wait_buttons(id) {
            return buttons;
        }
        let button = |label: &str, icon: &str, action: &str| json!({"id": "get", "label": label, "icon": icon, "action": action});
        let mut buttons = Vec::new();
        match (self.jobs.get(id), self.state.installed.get(id)) {
            (Some(Job::Downloading(p)), _) => {
                let label = if self.waiting.contains(id) { "@download_waiting" } else { "@downloading" };
                buttons.push(json!({"id": "get", "label": label, "icon": "download", "action": "none", "progress": p}))
            }
            (Some(Job::Installing(p)), _) => {
                buttons.push(json!({"id": "get", "label": "@installing", "icon": "download", "action": "none", "progress": p}))
            }
            (Some(Job::Removing), _) => buttons.push(json!({"id": "get", "label": "@removing", "icon": "trash-2", "action": "none"})),
            (None, Some(g)) => {
                // A newer file: fetched first, then put in the old one's place.
                if g.port.is_none() && self.state.ready.contains_key(id) {
                    buttons.push(button("@install_update", "download", "install"));
                } else if self.updatable(id) && (game.price.downloadable() || self.owned_gettable(id)) {
                    let label = if self.state.partial.contains(id) { "@resume_download" } else { "@update" };
                    buttons.push(button(label, "download", "download"));
                }
                if !g.game_key.is_empty() {
                    buttons.push(json!({"id": "play", "label": "@play", "icon": "play", "action": "play"}));
                }
                buttons.push(json!({"id": "remove", "label": "@remove", "icon": "trash-2", "action": "remove"}));
            }
            (None, None) if is_port && self.external(id) => {}
            (None, None) if is_port => buttons.push(button("@install", "download", "install")),
            (None, None) if self.state.ready.contains_key(id) => {
                buttons.push(button("@install", "download", "install"));
                // Short, as the three buttons of the wait: they stay in place.
                let label = if self.waits { "@delete_short" } else { "@delete_download" };
                buttons.push(json!({"id": "delete", "label": label, "icon": "trash-2",
                                    "action": "delete-download", "key": "x"}));
            }
            (None, None) if self.state.partial.contains(id) && (game.price.downloadable() || self.owned_gettable(id)) => {
                buttons.push(button("@resume_download", "download", "download"))
            }
            (None, None) if game.price.downloadable() && !self.no_file.contains(id) || self.owned_gettable(id) => {
                buttons.push(button("@download", "download", "download"))
            }
            (None, None) => {}
        }
        // Three buttons at most: a fourth squeezes them all. The page on
        // the phone gives way to an update, and comes back after it.
        if buttons.len() < MAX_BUTTONS {
            let short = self.waits && buttons.len() == MAX_BUTTONS - 1;
            buttons.extend(self.qr_button(!game.price.downloadable() && !self.owns(id)).map(|mut b| {
                if short && b["label"] == "@qr.page" {
                    b["label"] = json!("@qr.page_short");
                }
                b
            }));
        }
        buttons
    }

    /// While a game downloads or installs, with a launcher that draws the
    /// wait: the same three buttons as when it is ready (Instalar, Apagar,
    /// Página), the first one working, Apagar dimmed; A cancels a download.
    fn wait_buttons(&self, id: &str) -> Option<Vec<Value>> {
        if !self.waits {
            return None;
        }
        let first = match self.jobs.get(id)? {
            Job::Downloading(p) => json!({"id": "get", "icon": "download", "progress": p,
                "label": if self.waiting.contains(id) { "@download_waiting" } else { "@downloading" },
                "action": "cancel-download", "hint": "@cancel_download"}),
            Job::Installing(p) => json!({"id": "get", "icon": "download", "progress": p,
                "label": "@installing", "action": "none", "hint": "@installing"}),
            Job::Removing => return None,
        };
        let delete = json!({"id": "delete", "label": "@delete_short", "icon": "trash-2",
                            "action": "none", "disabled": true});
        let mut buttons = vec![first, delete];
        buttons.extend(self.qr_button(false).map(|mut b| {
            b["label"] = json!("@qr.page_short");
            b
        }));
        Some(buttons)
    }

    /// The wait the detail screen shows by its buttons: download, then
    /// install into the game's system; `null` when nothing runs.
    fn transfer(&self, id: &str) -> Value {
        let step = match self.jobs.get(id) {
            Some(Job::Downloading(_)) => 0,
            Some(Job::Installing(_)) => 1,
            _ => return Value::Null,
        };
        let system = self.find(id).map_or("", |item| chip_label(&item.system));
        let (done, total) = if step == 0 { self.bytes.get(id).copied().unwrap_or((0, 0)) } else { (0, 0) };
        json!({
            "steps": ["@step_download", {"key": "@step_install", "args": {"system": system}}],
            "step": step,
            "done": done,
            "total": total,
        })
    }

    /// The open detail's wait, again.
    fn patch_wait(&mut self, id: &str) {
        if self.open.as_deref() != Some(id) {
            return;
        }
        let transfer = self.transfer(id);
        self.send("screen.patch", json!({"screen": format!("game:{id}"), "transfer": transfer}));
    }

    /// The game's page on the phone; for a game on sale, where to buy it.
    fn qr_button(&self, paid: bool) -> Option<Value> {
        let label = if paid { "@qr.buy" } else { "@qr.page" };
        self.qr.then(|| json!({"id": "page", "label": label, "icon": "qr-code", "action": "show-qr"}))
    }

    // ---- account ------------------------------------------------------------

    /// The user owns this game (a key from their account).
    fn owns(&self, id: &str) -> bool {
        self.owned.as_ref().is_some_and(|o| o.contains_key(id))
    }

    /// A game the user owns that has a file for this console (as far as
    /// we know: until its files are listed, it is offered).
    fn owned_gettable(&self, id: &str) -> bool {
        self.owns(id) && !self.no_file.contains(id)
    }

    /// The key and the game, for a download through the API.
    fn owned_key(&self, id: &str) -> Option<(String, Owned)> {
        let account = self.account.as_ref()?;
        Some((account.key.clone(), self.owned.as_ref()?.get(id)?.clone()))
    }

    /// "Bought" is offered when the launcher can draw the login's QR code,
    /// or a key is already there.
    fn owned_chip(&self) -> bool {
        self.qr || self.account.is_some()
    }

    fn load_owned(&mut self) {
        if let (Some(account), false) = (&self.account, self.owned_loading) {
            self.owned_loading = true;
            self.tasks.push(Task::Owned { key: account.key.clone() });
        }
    }

    /// The "Bought" list: the user's games, or the item that signs in.
    fn fill_owned(&mut self) {
        let Some(generation) = self.lists.get("catalog").map(|l| l.generation) else { return };
        let items: Vec<Item> = match (&self.account, &self.owned) {
            (None, _) => vec![Item {
                system: String::new(),
                feed: crate::feed::FeedItem {
                    id: LOGIN_ITEM.into(),
                    url: String::new(),
                    title: String::new(),
                    summary: String::new(),
                    image: None,
                    price_cents: 0,
                    currency: String::new(),
                    published: String::new(),
                },
            }],
            (Some(_), Some(owned)) => owned
                .iter()
                .map(|(id, g)| Item {
                    system: String::new(),
                    feed: crate::feed::FeedItem {
                        id: id.clone(),
                        url: g.url.clone(),
                        title: g.title.clone(),
                        summary: g.author.clone(),
                        image: g.cover.clone(),
                        price_cents: 0,
                        currency: String::new(),
                        published: String::new(),
                    },
                })
                .collect(),
            (Some(_), None) => return,
        };
        self.list_part("catalog", generation, 0, items);
        self.handle_done(Done::ListEnd { screen: "catalog".into(), generation, full: Vec::new(), error: None });
    }

    fn start_login(&mut self) {
        if self.login.is_some() || !self.qr {
            return;
        }
        let pkce = match Pkce::new() {
            Ok(p) => p,
            Err(e) => {
                log!("login: {e}");
                return self.toast(json!("@error.other"), "bad");
            }
        };
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.login = Some(stop.clone());
        log!("login: asking itch.io for a code");
        self.send("screen.busy", json!({"text": "@login.starting"}));
        let device = if self.device.is_empty() { "ArchR".to_string() } else { format!("ArchR {}", self.device) };
        self.tasks.push(Task::Login { pkce, stop, device });
    }

    fn login_end(&mut self, end: Result<Account, LoginFail>) {
        let by_phone = self.login.take().is_some();
        if by_phone {
            self.send("screen.busy", json!({"text": null}));
            self.send("screen.qr", json!({"id": "login", "value": null}));
        }
        match end {
            Ok(account) => {
                log!("login: signed in as {}", account.name);
                if let Err(e) = account.save(&self.home()) {
                    log!("login: cannot keep the key: {e}");
                }
                let name = account.name.clone();
                self.account = Some(account);
                self.owned = None;
                self.account_row();
                self.toast(protocol::text("@login.ok", json!({"name": name})), "good");
                self.load_owned();
                if self.chip == "owned" {
                    self.reload();
                } else if let Some(key) = self.lists.get("catalog").map(|_| "catalog") {
                    self.show_list(key);
                }
            }
            Err(LoginFail::Stopped) => {}
            Err(fail) => {
                log!("login: {fail:?}");
                let text = match fail {
                    LoginFail::Denied => "@login.denied",
                    LoginFail::Expired => "@login.expired",
                    LoginFail::Error(Error::NotApproved) => "@login.unavailable",
                    LoginFail::Error(Error::SignedOut) => "@login.bad_key",
                    LoginFail::Error(Error::Offline) => "@error.offline",
                    _ => "@login.failed",
                };
                self.toast(json!(text), "bad");
            }
        }
    }

    fn sign_out(&mut self) {
        log!("account: signed out");
        Account::remove(&self.home());
        self.account = None;
        self.owned = None;
        self.account_row();
        if self.chip == "owned" {
            self.reload();
        }
    }

    /// The key row of the settings: a new key is checked with itch.io and
    /// kept; emptied, a typed key goes.
    fn typed_key(&mut self, value: &Value) {
        let key = value.as_str().unwrap_or("").trim().to_string();
        match &self.account {
            _ if key.is_empty() => {
                if self.account.as_ref().is_some_and(|a| a.typed) {
                    self.sign_out();
                }
            }
            Some(a) if a.key == key => {}
            _ if key.len() > 64 || !key.chars().all(|c| c.is_ascii_alphanumeric()) => {
                self.toast(json!("@login.bad_key"), "bad");
            }
            _ => self.tasks.push(Task::CheckKey { key }),
        }
    }

    /// The account line of the settings page.
    fn account_row(&mut self) {
        let value = match &self.account {
            Some(a) => protocol::text("@account.signed_in", json!({"name": a.name})),
            None => json!("@account.none"),
        };
        self.send("ui.update", json!({"target": "row:conta", "value": value}));
    }

    /// An installed ROM (not a port) whose page offers a newer file.
    fn updatable(&self, id: &str) -> bool {
        self.replace
            && self.state.updates.contains(id)
            && self.state.installed.get(id).is_some_and(|g| g.port.is_none())
    }

    /// Installed games (not ports) compared with their pages: all of them
    /// at most once a day when the app opens, or the one whose page was
    /// just opened, once a session.
    fn check_updates(&mut self, only: Option<&str>) {
        if !self.replace {
            return;
        }
        let now = now_secs();
        if only.is_none() && now.saturating_sub(self.state.updates_checked) < UPDATE_EVERY {
            return;
        }
        let games: Vec<UpdateCheck> = self
            .state
            .installed
            .iter()
            .filter(|(id, g)| g.port.is_none() && g.upload_id != 0 && only.is_none_or(|o| o == id.as_str()))
            .filter(|(id, _)| !self.checked.contains(*id))
            .filter_map(|(id, g)| {
                Some(UpdateCheck {
                    id: id.clone(),
                    url: game_url(id)?,
                    system: g.system.clone(),
                    upload_id: g.upload_id,
                    etag: g.etag.clone(),
                })
            })
            .take(MAX_UPDATE_CHECKS)
            .collect();
        self.checked.extend(games.iter().map(|g| g.id.clone()));
        if only.is_none() {
            self.state.updates_checked = now;
            self.state.save();
        }
        if !games.is_empty() {
            log!("update: checking {} installed games", games.len());
            self.tasks.push(Task::Updates { games });
        }
    }

    fn patch_button(&mut self, id: &str) {
        if self.open.as_deref() != Some(id) {
            return;
        }
        let (label, progress) = match self.jobs.get(id) {
            Some(Job::Downloading(p)) if self.waiting.contains(id) => ("@download_waiting", *p),
            Some(Job::Downloading(p)) => ("@downloading", *p),
            Some(Job::Installing(p)) => ("@installing", *p),
            _ => return,
        };
        self.send("screen.patch", json!({"screen": format!("game:{id}"), "target": "button:get", "progress": progress, "label": label}));
    }

    // ---- download, install, play, remove ------------------------------------

    /// Step one for ROMs: fetch the file into `HOME/downloads/`.
    fn download(&mut self, id: &str) {
        // An installed game downloads again only for its newer file.
        let busy = self.jobs.contains_key(id) || self.external(id);
        let installed = self.state.installed.contains_key(id) && !self.updatable(id);
        if busy || installed || self.state.ready.contains_key(id) || self.port(id).is_some() {
            return;
        }
        let Some(item) = self.find(id).cloned() else { return };
        if self.hidden_reason(&item).is_some() {
            return;
        }
        let Some(d) = self.details.get(id) else { return };
        if !d.game.price.downloadable() && !self.owned_gettable(id) {
            self.fail(id, json!("@error.not_free"));
            return;
        }
        let enabled: Vec<&'static str> =
            self.settings.chips().into_iter().filter(|c| systems::by_id(c).is_some()).collect();
        log!("download {id}: start ({})", item.feed.url);
        self.tasks.push(Task::Download {
            id: id.to_string(),
            url: item.feed.url.clone(),
            csrf: d.game.csrf.clone(),
            listed: item.system.clone(),
            enabled,
            owned: self.owned_key(id),
            stop: self.stops.entry(id.to_string()).or_default().clone(),
        });
        self.last_error.remove(id);
        self.state.partial.insert(id.to_string());
        self.state.save();
        self.jobs.insert(id.to_string(), Job::Downloading(0));
        self.refresh(id);
    }

    fn downloaded(&mut self, id: &str, result: Result<Downloaded, Error>) {
        self.jobs.remove(id);
        self.stops.remove(id);
        self.bytes.remove(id);
        match result {
            Ok(done) => {
                let size = std::fs::metadata(self.home().join(&done.file)).map(|m| m.len()).unwrap_or(0);
                log!("download {id}: done, {} ({size} bytes) for {}", done.file, done.system);
                self.state.partial.remove(id);
                self.state.ready.insert(
                    id.to_string(),
                    Ready { file: done.file, system: done.system.to_string(), upload_id: done.upload_id, etag: done.etag, size },
                );
                self.state.save();
            }
            Err(e) => {
                log!("download {id}: failed: {e}");
                // What can be resumed keeps its partial file.
                if !matches!(e, Error::Offline | Error::Cancelled | Error::RateLimited | Error::Other(_)) {
                    self.state.partial.remove(id);
                    self.state.save();
                }
                let text = match &e {
                    Error::Offline => json!("@error.download_offline"),
                    Error::RateLimited => json!("@error.busy"),
                    Error::NotFree(_) => json!("@error.not_free"),
                    Error::NoFile => json!("@error.no_file"),
                    Error::TooLarge => json!("@error.too_large"),
                    Error::Cancelled => json!("@error.download_stopped"),
                    Error::SignedOut => json!("@error.signed_out"),
                    Error::NotApproved => json!("@login.unavailable"),
                    Error::Parse(d) | Error::Other(d) => protocol::text("@error.download", json!({"detail": d})),
                };
                if matches!(e, Error::Cancelled) {
                    // The user's own "Cancel download": a note, not a failure.
                    self.toast(json!("@toast.download_cancelled"), "info");
                } else {
                    self.fail(id, text);
                }
            }
        }
        self.refresh(id);
    }

    /// Step two: hand the downloaded ROM to the launcher, or, for a port,
    /// ask the launcher to run PortMaster. Sent at once: the press is the
    /// user action the launcher requires.
    fn install(&mut self, id: &str) {
        // An installed game takes its downloaded newer file in its place.
        let replace = self
            .state
            .installed
            .get(id)
            .filter(|g| self.replace && g.port.is_none() && !g.game_key.is_empty() && self.state.ready.contains_key(id))
            .map(|g| g.game_key.clone());
        if self.jobs.contains_key(id) || self.external(id) || self.state.installed.contains_key(id) && replace.is_none() {
            return;
        }
        self.last_error.remove(id);
        if let Some(port) = self.port(id).cloned() {
            log!("port.install {}: request", port.name);
            self.jobs.insert(id.to_string(), Job::Installing(0));
            self.ask("port.install", json!({"name": port.name}), Pending::PortInstall { id: id.to_string(), name: port.name });
            self.refresh(id);
            return;
        }
        let Some(ready) = self.state.ready.get(id).cloned() else { return };
        let item = self.find(id).cloned();
        let detail = self.details.get(id);
        let title = item.as_ref().map(|i| i.feed.title.clone()).unwrap_or_default();
        let mut meta = json!({"source": item.as_ref().map(|i| i.feed.url.clone())});
        if let Some(d) = detail {
            meta["developer"] = json!(d.game.author);
            meta["description"] = json!(truncate(&d.game.description, MAX_META_DESC));
            if let Some(y) = d.game.year {
                meta["year"] = json!(y);
            }
        }
        let cover = detail.and_then(|d| d.cover.clone()).or_else(|| self.itch.cache().image(&cover_stem(id)));
        log!("rom.install {id}: request {} for {}", ready.file, ready.system);
        self.jobs.insert(id.to_string(), Job::Installing(0));
        self.ask(
            "rom.install",
            json!({"system": ready.system, "file": ready.file, "name": title, "cover": cover, "meta": meta, "replace": replace}),
            Pending::Install { id: id.to_string() },
        );
        self.refresh(id);
    }

    fn delete_download(&mut self, id: &str) {
        if self.jobs.contains_key(id) {
            return;
        }
        if let Some(ready) = self.state.ready.remove(id) {
            let _ = std::fs::remove_file(self.home().join(&ready.file));
            self.state.save();
            log!("download {id}: deleted {}", ready.file);
            self.toast(json!("@toast.download_deleted"), "info");
            self.refresh(id);
        }
    }

    fn play(&mut self, id: &str) {
        let Some(g) = self.state.installed.get(id).filter(|g| !g.game_key.is_empty()) else { return };
        let params = json!({"system": g.system, "game_key": g.game_key});
        self.ask("game.launch", params, Pending::Launch);
    }

    fn remove(&mut self, id: &str) {
        let Some(g) = self.state.installed.get(id).cloned() else { return };
        self.jobs.insert(id.to_string(), Job::Removing);
        match g.port {
            Some(name) => self.ask("port.remove", json!({"name": name}), Pending::Remove { id: id.to_string() }),
            None => self.ask("rom.remove", json!({"game_key": g.game_key}), Pending::Remove { id: id.to_string() }),
        }
        self.refresh(id);
    }
}

// ---- small helpers ------------------------------------------------------------

fn port_item(p: &Port) -> Item {
    Item {
        system: "ports".into(),
        feed: FeedItem {
            id: format!("port:{}", p.name),
            url: p.itch_url.clone(),
            title: p.title.clone(),
            summary: p.porters.join(", "),
            image: p.picture.clone(),
            price_cents: u32::from(p.availability == "paid"),
            currency: String::new(),
            published: p.updated.clone(),
        },
    }
}

/// What a port's detail shows when its itch.io page cannot be read.
fn port_game(p: &Port) -> GameDetail {
    GameDetail {
        game_id: 0,
        title: p.title.clone(),
        author: String::new(),
        description: p.description.clone(),
        cover: None,
        screenshots: Vec::new(),
        price: if p.availability == "paid" { Price::Paid(String::new()) } else { Price::Free },
        adult: false,
        tags: Vec::new(),
        genre: None,
        year: None,
        files: Vec::new(),
        csrf: None,
    }
}

fn chip_label(id: &str) -> &'static str {
    match id {
        // A name, the same in every language.
        "ports" => "PortMaster",
        other => systems::by_id(other).map_or("", |s| s.label),
    }
}

fn sort_label(sort: Sort) -> &'static str {
    match sort {
        Sort::Popular => "@sort.popular",
        Sort::New => "@sort.new",
        Sort::Az => "@sort.az",
    }
}

fn footer(n: usize) -> Value {
    if n == 0 {
        json!("@footer.empty")
    } else {
        protocol::text("@footer.count", json!({"n": n}))
    }
}

fn fact(title: &str, value: Value, tone: Option<&str>) -> Value {
    let mut f = json!({"title": title, "value": value});
    if let Some(t) = tone {
        f["tone"] = json!(t);
    }
    f
}

/// `capabilities` as a list of names or an object of flags.
fn has_capability(caps: Option<&Value>, name: &str) -> bool {
    match caps {
        Some(Value::Array(a)) => a.iter().any(|c| c.as_str() == Some(name)),
        Some(Value::Object(o)) => o.get(name).is_some_and(|v| v.as_bool() != Some(false) && !v.is_null()),
        _ => false,
    }
}

fn price_text(item: &FeedItem) -> String {
    let amount = format!("{}.{:02}", item.price_cents / 100, item.price_cents % 100);
    match item.currency.as_str() {
        "USD" | "" => format!("${amount}"),
        c => format!("{amount} {c}"),
    }
}

fn human_size(bytes: u64) -> String {
    match bytes {
        0 => "—".into(),
        b if b < 1024 * 1024 => format!("{} KB", b.div_ceil(1024)),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// `rom.list`/`port.list` answers: a bare array or `{"<field>": [...]}`, of
/// strings or of objects carrying `key`.
fn list_of(v: &Value, field: &str, key: &str) -> Vec<String> {
    let array = v.as_array().or_else(|| v.get(field).and_then(Value::as_array));
    array
        .into_iter()
        .flatten()
        .filter_map(|e| e.as_str().or_else(|| e.get(key).and_then(Value::as_str)).map(str::to_string))
        .collect()
}

/// The list item that starts the QR code login.
const LOGIN_ITEM: &str = "account:login";
/// The settings row with an API key typed by hand (a secret row).
const KEY_SETTING: &str = "api_key";

/// Buttons on a game's page that still read well side by side.
const MAX_BUTTONS: usize = 3;

/// Installed games are compared with their pages at most this often.
const UPDATE_EVERY: u64 = 24 * 60 * 60;
/// At most this many installed games are compared in one go.
const MAX_UPDATE_CHECKS: usize = 20;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `author/slug` (a game's id) → `https://author.itch.io/slug`.
fn game_url(id: &str) -> Option<String> {
    let (author, slug) = id.split_once('/')?;
    let url = format!("https://{author}.itch.io/{slug}");
    (crate::feed::game_id(&url).as_deref() == Some(id)).then_some(url)
}
