//! Work that waits on the network. The app hands out a [`Task`]; the main
//! loop runs it on a worker of the pool (tests run it inline) and feeds the
//! [`Done`] events it emits back to the app. Tasks never touch the app's
//! state or write to stdout.
//!
//! A list task belongs to one generation of its screen. When the user
//! switches chips or sort, the app starts a new generation and the old
//! tasks stop at their next request instead of fetching pages nobody will
//! see (see [`Live`]).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::catalog::{self, Item, Source};
use crate::game::GameDetail;
use crate::account::{self, Account, Owned, Pkce, Poll, Started};
use crate::itch::{Downloaded, Error, Itch};
use crate::ports::Port;
use crate::settings::Sort;

#[derive(Debug, Clone)]
pub enum Task {
    /// Page `page` of every source, merged into one part in the list's
    /// order.
    List { screen: String, generation: u64, sources: Vec<Source>, sort: Sort, free_only: bool, page: u32 },
    /// Search through the first pages of every source.
    Search { generation: u64, sources: Vec<Source>, free_only: bool, query: String },
    Ports,
    /// A game page and its cover.
    Detail { id: String, url: String, cover: Option<String> },
    /// Screenshots of a game: (index, image url), fetched in order.
    Shots { id: String, jobs: Vec<(usize, String)> },
    /// Covers of the items around the visible part of a list, nearest
    /// first: (item id, image url). Stops when the window moves on.
    Covers { screen: String, generation: u64, window: u64, jobs: Vec<(String, String)> },
    Download {
        id: String,
        url: String,
        csrf: Option<String>,
        listed: String,
        enabled: Vec<&'static str>,
        /// A game the user bought: through the API with their key.
        owned: Option<(String, Owned)>,
        /// Raised by "Cancel download": this download stops, its partial
        /// file stays for the next one.
        stop: Arc<AtomicBool>,
    },
    /// QR code login, from the code to the key; `stop` when the user
    /// closed the code.
    Login { pkce: Pkce, stop: Arc<AtomicBool>, device: String },
    /// A key typed in the settings: whose it is.
    CheckKey { key: String },
    /// The games the user owns.
    Owned { key: String },
    /// Whether a game the user owns has a file for an enabled system.
    OwnedFiles { id: String, key: String, game: Owned, enabled: Vec<&'static str> },
    /// Installed games to compare with their pages, one after the other.
    Updates { games: Vec<UpdateCheck> },
}

/// An installed game as the app recorded it.
#[derive(Debug, Clone)]
pub struct UpdateCheck {
    pub id: String,
    pub url: String,
    pub system: String,
    pub upload_id: u64,
    pub etag: Option<String>,
}



#[derive(Debug)]
pub enum Done {
    /// One source's page (`lane`: the source's place in the task), as it
    /// arrives; the app merges the parts into the list.
    ListPart { screen: String, generation: u64, lane: usize, items: Vec<Item> },
    /// `full`: the sources whose page was full, so they may have another.
    ListEnd { screen: String, generation: u64, full: Vec<Source>, error: Option<Error> },
    Ports(Result<Vec<Port>, Error>),
    Detail { id: String, result: Result<Box<GameDetail>, Error>, cover: Option<String> },
    /// `path` is `None` when the picture could not be had.
    Shot { id: String, index: usize, path: Option<String> },
    Cover { screen: String, id: String, path: String },
    /// Bytes so far and expected (0: unknown).
    Progress { id: String, done: u64, total: u64 },
    Downloaded { id: String, result: Result<Downloaded, Error> },
    /// The download lost the network and waits to try again.
    Waiting { id: String },
    /// `None`: the page could not be read this time.
    Update { id: String, newer: Option<bool> },
    /// The login's code is ready for the screen.
    LoginCode(Started),
    LoginEnd(Result<Account, LoginFail>),
    Owned(Result<Vec<Owned>, Error>),
    /// `None`: its files could not be listed this time.
    OwnedFiles { id: String, fits: Option<bool> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginFail {
    Denied,
    Expired,
    /// The user closed the code.
    Stopped,
    Error(Error),
}

/// A full feed page has 36 items.
const FULL_PAGE: usize = 36;

/// The current generation of each list screen, shared by the app (which
/// moves it) and the running tasks (which stop when theirs is gone).
#[derive(Debug, Default)]
pub struct Live {
    catalog: AtomicU64,
    search: AtomicU64,
    /// The current cover window of each list (see `Task::Covers`).
    catalog_window: AtomicU64,
    search_window: AtomicU64,
}

impl Live {
    fn slot(&self, screen: &str) -> &AtomicU64 {
        if screen == "search" {
            &self.search
        } else {
            &self.catalog
        }
    }

    pub fn set(&self, screen: &str, generation: u64) {
        self.slot(screen).store(generation, Ordering::Relaxed);
    }

    pub fn is_live(&self, screen: &str, generation: u64) -> bool {
        self.slot(screen).load(Ordering::Relaxed) == generation
    }

    fn window_slot(&self, screen: &str) -> &AtomicU64 {
        if screen == "search" {
            &self.search_window
        } else {
            &self.catalog_window
        }
    }

    pub fn set_window(&self, screen: &str, window: u64) {
        self.window_slot(screen).store(window, Ordering::Relaxed);
    }

    pub fn window_is_live(&self, screen: &str, window: u64) -> bool {
        self.window_slot(screen).load(Ordering::Relaxed) == window
    }
}

pub fn cover_stem(id: &str) -> String {
    format!("covers/{}", crate::cache::key(id))
}

impl Task {
    /// Whether the pool should run it before background work.
    pub fn urgent(&self) -> bool {
        !matches!(self, Task::Covers { .. } | Task::Updates { .. })
    }

    /// What the app hears if the task dies on a panic, so nothing waits
    /// forever ("Downloading…", a busy list).
    pub fn failure(&self) -> Option<Done> {
        let error = || Error::Other("internal error".into());
        match self {
            Task::List { screen, generation, .. } => {
                Some(Done::ListEnd { screen: screen.clone(), generation: *generation, full: Vec::new(), error: Some(error()) })
            }
            Task::Search { generation, .. } => {
                Some(Done::ListEnd { screen: "search".into(), generation: *generation, full: Vec::new(), error: Some(error()) })
            }
            Task::Ports => Some(Done::Ports(Err(error()))),
            Task::Detail { id, .. } => Some(Done::Detail { id: id.clone(), result: Err(error()), cover: None }),
            Task::Download { id, .. } => Some(Done::Downloaded { id: id.clone(), result: Err(error()) }),
            Task::Shots { id, jobs } => jobs.first().map(|(index, _)| Done::Shot { id: id.clone(), index: *index, path: None }),
            Task::Covers { .. } | Task::Updates { .. } => None,
            Task::Login { .. } | Task::CheckKey { .. } => Some(Done::LoginEnd(Err(LoginFail::Error(error())))),
            Task::Owned { .. } => Some(Done::Owned(Err(error()))),
            Task::OwnedFiles { id, .. } => Some(Done::OwnedFiles { id: id.clone(), fits: None }),
        }
    }

    pub fn run(self, itch: &Itch, cancel: &AtomicBool, live: &Live, emit: &mut dyn FnMut(Done)) {
        match self {
            Task::List { screen, generation, sources, sort, free_only, page } => {
                // The site has no A-Z: those lists are the popular pages,
                // each page sorted by name.
                let fetch_sort = if sort == Sort::Az { Sort::Popular } else { sort };
                let part = |lane, items| Done::ListPart { screen: screen.clone(), generation, lane, items };
                // What the cache has, whatever its age, at once; the network
                // then refreshes it, a source at a time.
                for (lane, src) in sources.iter().enumerate() {
                    if let Some(items) = itch.cached_page(src, fetch_sort, free_only, page) {
                        emit(part(lane, items));
                    }
                }
                let mut error = None;
                let mut full = Vec::new();
                for (lane, src) in sources.iter().enumerate() {
                    if !live.is_live(&screen, generation) {
                        return;
                    }
                    match itch.feed_page(src, fetch_sort, free_only, page) {
                        Ok(f) => {
                            if f.value.len() >= FULL_PAGE {
                                full.push(src.clone());
                            }
                            emit(part(lane, f.value));
                        }
                        Err(e) => {
                            error = Some(e);
                            break;
                        }
                    }
                }
                emit(Done::ListEnd { screen, generation, full, error });
            }
            Task::Search { generation, sources, free_only, query } => {
                // Only what is already in the cache, whatever page; a source
                // never loaded gets its first page. Search costs at most
                // one request per source.
                let mut pages = Vec::new();
                let mut error = None;
                for src in &sources {
                    if !live.is_live("search", generation) {
                        return;
                    }
                    let cached: Vec<Item> =
                        (1..).map_while(|p| itch.cached_page(src, Sort::Popular, free_only, p)).flatten().collect();
                    let page = if cached.is_empty() {
                        match itch.feed_page(src, Sort::Popular, free_only, 1) {
                            Ok(f) => f.value,
                            Err(e) => {
                                error = Some(e);
                                continue;
                            }
                        }
                    } else {
                        cached
                    };
                    pages.push(page.into_iter().filter(|i| catalog::matches(&query, &i.feed.title, &i.feed.summary)).collect());
                }
                emit(Done::ListPart {
                    screen: "search".into(),
                    generation,
                    lane: 0,
                    items: catalog::interleave(pages, Sort::Popular),
                });
                emit(Done::ListEnd { screen: "search".into(), generation, full: Vec::new(), error });
            }
            Task::Ports => emit(Done::Ports(itch.ports().map(|f| f.value))),
            Task::Detail { id, url, cover } => {
                let result = itch.detail(&id, &url).map(|f| Box::new(f.value));
                let cover_path = match &result {
                    // A picture the launcher cannot draw (an animated GIF as
                    // the API gives it) gives way to the page's own.
                    Ok(detail) => cover
                        .and_then(|u| itch.image(&u, &cover_stem(&id)))
                        .or_else(|| detail.cover.as_deref().and_then(|u| itch.image(u, &cover_stem(&id)))),
                    Err(_) => None,
                };
                emit(Done::Detail { id, result, cover: cover_path });
            }
            Task::Shots { id, jobs } => {
                for (index, url) in jobs {
                    let stem = format!("shots/{}-{index}", crate::cache::key(&id));
                    emit(Done::Shot { id: id.clone(), index, path: itch.image(&url, &stem) });
                }
            }
            Task::Covers { screen, generation, window, jobs } => {
                for (id, url) in jobs {
                    if cancel.load(Ordering::Relaxed)
                        || !live.is_live(&screen, generation)
                        || !live.window_is_live(&screen, window)
                    {
                        return;
                    }
                    let path = itch
                        .image(&url, &cover_stem(&id))
                        .or_else(|| page_cover(itch, &id).and_then(|u| itch.image(&u, &cover_stem(&id))));
                    if let Some(path) = path {
                        emit(Done::Cover { screen: screen.clone(), id, path });
                    }
                }
            }
            Task::Download { id, url, csrf, listed, enabled, owned, stop } => {
                // The app's end or this download's own cancel.
                let cancel = &*stop;
                let enabled_fn = |s: &str| enabled.contains(&s);
                let started = Instant::now();
                let mut pause = Duration::from_secs(2);
                let result = loop {
                    let result = {
                        let mut progress = |done, total| emit(Done::Progress { id: id.clone(), done, total });
                        match &owned {
                            Some((key, game)) => {
                                itch.owned_download(key, game, (&listed, &enabled_fn), cancel, &mut progress)
                            }
                            None => itch.download(&url, csrf.as_deref(), &listed, &enabled_fn, cancel, &mut progress),
                        }
                    };
                    // The partial file stays: the next try asks for the rest.
                    if !matches!(result, Err(Error::Offline)) || started.elapsed() >= itch.retry_for() {
                        break result;
                    }
                    emit(Done::Waiting { id: id.clone() });
                    if !rest(cancel, pause) {
                        break Err(Error::Cancelled);
                    }
                    pause = (pause * 2).min(Duration::from_secs(15));
                };
                emit(Done::Downloaded { id, result });
            }
            Task::Login { pkce, stop, device } => {
                let end = login(itch, &pkce, &stop, &device, cancel, emit);
                emit(Done::LoginEnd(end));
            }
            Task::CheckKey { key } => emit(Done::LoginEnd(itch.account(&key, true).map_err(LoginFail::Error))),
            Task::Owned { key } => emit(Done::Owned(itch.owned(&key))),
            Task::OwnedFiles { id, key, game, enabled } => {
                let enabled_fn = |s: &str| enabled.contains(&s);
                let fits = itch.owned_fits(&key, &game, &enabled_fn).ok();
                emit(Done::OwnedFiles { id, fits });
            }
            Task::Updates { games } => {
                for game in games {
                    if cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let newer = itch.detail(&game.id, &game.url).ok().and_then(|detail| {
                        let installed = (game.system.as_str(), game.upload_id, game.etag.as_deref());
                        itch.newer(&game.url, detail.value.csrf.as_deref(), installed).ok()
                    });
                    emit(Done::Update { id: game.id, newer });
                }
            }
        }
    }
}

/// Sleeps `time` unless the task is cancelled first (false then).
fn rest(cancel: &AtomicBool, time: Duration) -> bool {
    let end = Instant::now() + time;
    while Instant::now() < end {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !cancel.load(Ordering::Relaxed)
}

/// The QR code login, from the code on the screen to the user's key.
fn login(
    itch: &Itch,
    pkce: &Pkce,
    stop: &AtomicBool,
    device: &str,
    cancel: &AtomicBool,
    emit: &mut dyn FnMut(Done),
) -> Result<Account, LoginFail> {
    let started = Started::new(pkce).map_err(|e| LoginFail::Error(Error::Other(e.to_string())))?;
    let deadline = Instant::now() + Duration::from_secs(account::LOGIN_TIME);
    let mut interval = Duration::from_secs(account::LOGIN_EVERY);
    let state = started.state.clone();
    emit(Done::LoginCode(started));
    let stopped = || stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed);
    loop {
        if !rest_until(&stopped, interval) {
            return Err(LoginFail::Stopped);
        }
        if Instant::now() >= deadline {
            return Err(LoginFail::Expired);
        }
        match itch.login_poll(&state) {
            Ok(Poll::Pending) => {}
            Ok(Poll::Approved(code)) => return itch.login_finish(&code, pkce, device).map_err(LoginFail::Error),
            Ok(Poll::Denied) => return Err(LoginFail::Denied),
            Ok(Poll::Expired) => return Err(LoginFail::Expired),
            // Asked too often: wait longer; offline for a moment: go on.
            Err(Error::RateLimited) => interval = (interval * 2).min(Duration::from_secs(60)),
            Err(Error::Offline) => {}
            Err(e) => return Err(LoginFail::Error(e)),
        }
    }
}

/// Sleeps `time` unless `stopped` turns true first (false then).
fn rest_until(stopped: &dyn Fn() -> bool, time: Duration) -> bool {
    let end = Instant::now() + time;
    while Instant::now() < end {
        if stopped() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !stopped()
}

/// The cover of a game's page (`og:image`), for a picture the launcher
/// cannot draw (the API gives animated GIFs as they were uploaded).
fn page_cover(itch: &Itch, id: &str) -> Option<String> {
    let (author, slug) = id.split_once('/')?;
    let url = format!("https://{author}.itch.io/{slug}");
    crate::feed::game_id(&url).filter(|g| g == id)?;
    itch.detail(id, &url).ok()?.value.cover
}
