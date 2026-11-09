//! Work that waits on the network. The app hands out a [`Task`]; the main
//! loop runs it on a thread (tests run it inline) and feeds the
//! [`Done`] events it emits back to the app. Tasks never touch the app's
//! state or write to stdout.

use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crate::catalog::{self, Item, Source};
use crate::game::GameDetail;
use crate::itch::{Downloaded, Error, Itch};
use crate::ports::Port;
use crate::settings::Sort;

#[derive(Debug, Clone)]
pub enum Task {
    /// One page of a list: page `page` of every source, or the first
    /// `AZ_PAGES` pages for A-Z.
    List { screen: String, generation: u64, sources: Vec<Source>, sort: Sort, free_only: bool, page: u32 },
    /// Search through the first pages of every source.
    Search { generation: u64, sources: Vec<Source>, free_only: bool, query: String },
    Ports,
    /// A game page and its images.
    Detail { id: String, url: String, cover: Option<String> },
    /// List covers: (item id, image url).
    Covers { screen: String, jobs: Vec<(String, String)> },
    Download { id: String, url: String, csrf: Option<String>, listed: String, enabled: Vec<&'static str> },
}

#[derive(Debug)]
pub enum Done {
    ListPart { screen: String, generation: u64, items: Vec<Item> },
    /// `more`: the last page was full, so there may be another.
    ListEnd { screen: String, generation: u64, more: bool, error: Option<Error> },
    Ports(Result<Vec<Port>, Error>),
    Detail { id: String, result: Result<Box<GameDetail>, Error>, cover: Option<String>, shots: Vec<String> },
    Cover { screen: String, id: String, path: String },
    Progress { id: String, percent: u8 },
    Downloaded { id: String, result: Result<Downloaded, Error> },
}

/// A press of Download lets the module install for 10 minutes; the
/// download must end before that, with room for `rom.install` itself.
pub const DOWNLOAD_BUDGET: Duration = Duration::from_secs(9 * 60);

/// Screenshots fetched for a detail page.
const MAX_SHOTS: usize = 4;
/// A full feed page has 36 items.
const FULL_PAGE: usize = 36;

pub fn cover_stem(id: &str) -> String {
    format!("covers/{}", crate::cache::key(id))
}

impl Task {
    pub fn run(self, itch: &Itch, cancel: &AtomicBool, emit: &mut dyn FnMut(Done)) {
        match self {
            Task::List { screen, generation, sources, sort, free_only, page } => {
                let pages = if sort == Sort::Az { 1..=catalog::AZ_PAGES } else { page..=page };
                let fetch_sort = if sort == Sort::Az { Sort::Popular } else { sort };
                let mut error = None;
                let mut more = false;
                let mut all = Vec::new();
                for src in &sources {
                    for p in pages.clone() {
                        match itch.feed_page(src, fetch_sort, free_only, p) {
                            Ok(f) => {
                                more |= f.value.len() >= FULL_PAGE;
                                if sort == Sort::Az {
                                    all.extend(f.value);
                                } else {
                                    emit(Done::ListPart { screen: screen.clone(), generation, items: f.value });
                                }
                            }
                            Err(e) => {
                                error = Some(e);
                                break;
                            }
                        }
                    }
                }
                if sort == Sort::Az {
                    catalog::sort_az(&mut all);
                    emit(Done::ListPart { screen: screen.clone(), generation, items: all });
                    more = false;
                }
                emit(Done::ListEnd { screen, generation, more, error });
            }
            Task::Search { generation, sources, free_only, query } => {
                let mut found = Vec::new();
                let mut error = None;
                for src in &sources {
                    for p in 1..=catalog::SEARCH_PAGES {
                        let page = match itch.cached_page(src, Sort::Popular, free_only, p) {
                            Some(items) => items,
                            None => match itch.feed_page(src, Sort::Popular, free_only, p) {
                                Ok(f) => f.value,
                                Err(e) => {
                                    error = Some(e);
                                    break;
                                }
                            },
                        };
                        found.extend(page.into_iter().filter(|i| catalog::matches(&query, &i.feed.title, &i.feed.summary)));
                    }
                }
                emit(Done::ListPart { screen: "search".into(), generation, items: found });
                emit(Done::ListEnd { screen: "search".into(), generation, more: false, error });
            }
            Task::Ports => emit(Done::Ports(itch.ports().map(|f| f.value))),
            Task::Detail { id, url, cover } => {
                let result = itch.detail(&id, &url).map(|f| Box::new(f.value));
                let (mut cover_path, mut shots) = (None, Vec::new());
                if let Ok(detail) = &result {
                    let stem = cover_stem(&id);
                    cover_path = cover.or_else(|| detail.cover.clone()).and_then(|u| itch.image(&u, &stem));
                    for (n, url) in detail.screenshots.iter().take(MAX_SHOTS).enumerate() {
                        let stem = format!("shots/{}-{n}", crate::cache::key(&id));
                        shots.extend(itch.image(url, &stem));
                    }
                }
                emit(Done::Detail { id, result, cover: cover_path, shots });
            }
            Task::Covers { screen, jobs } => {
                for (id, url) in jobs {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    if let Some(path) = itch.image(&url, &cover_stem(&id)) {
                        emit(Done::Cover { screen: screen.clone(), id, path });
                    }
                }
            }
            Task::Download { id, url, csrf, listed, enabled } => {
                let deadline = Instant::now() + DOWNLOAD_BUDGET;
                let enabled_fn = |s: &str| enabled.contains(&s);
                let result = {
                    let mut progress = |percent| emit(Done::Progress { id: id.clone(), percent });
                    itch.download(&url, csrf.as_deref(), &listed, &enabled_fn, cancel, deadline, &mut progress)
                };
                emit(Done::Downloaded { id, result });
            }
        }
    }
}
