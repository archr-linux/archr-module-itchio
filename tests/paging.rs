//! Lists that change under running work: chips switched faster than
//! feeds answer, covers for a window that moved, pages loaded on demand.

mod common;

use archr_itchio::tasks::Task;
use common::{Fake, Harness};
use serde_json::{json, Value};

const OPOSSUM: &str = "benjelter/opossum-country";

fn call(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}

fn held(name: &str, settings: Value) -> Harness {
    let mut h = Harness::new(name, Fake::site(), settings.clone());
    h.hold = true;
    h.initialize(settings);
    h
}

fn footer_n(h: &Harness) -> Value {
    let p = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["screen"] == "catalog" && p["params"].get("footer").is_some());
    p.map(|p| p["params"]["footer"].clone()).unwrap_or(Value::Null)
}

fn image_requests(h: &Harness) -> usize {
    h.net.urls().iter().filter(|u| u.starts_with("https://img.itch.zone/")).count()
}

#[test]
fn rapid_chip_switching_with_late_and_out_of_order_answers() {
    let mut h = held("chips-race", json!({}));
    // R pressed again and again before any feed answers, ending on GB.
    for chip in ["gb", "gbc", "gba", "nes", "megadrive", "pico-8", "ports", "all", "nes", "gb"] {
        h.send(call("screen.chip", json!({"screen":"catalog","chip":chip})));
    }
    let mut tasks = std::mem::take(&mut h.held);
    assert!(tasks.len() >= 10);
    // An early task (the first "All" load) finished just before the user
    // moved on: its results arrive now, for a list nobody shows.
    let first = tasks.remove(0);
    assert!(matches!(first, Task::List { .. }));
    h.run_late(first);
    // The rest answer in reverse order; old ones stop before any request.
    let before = h.net.urls().len();
    tasks.reverse();
    let last_is_gb = matches!(&tasks[0], Task::List { sources, .. } if sources.iter().all(|s| s.system == "gb"));
    assert!(last_is_gb, "the newest task is the GB list");
    for t in tasks {
        h.run_task(t);
    }
    // GB's feed came from the cache the late task filled; no old chip's
    // feed was asked for, and PortMaster's catalog only once.
    let requested: Vec<String> = h.net.urls()[before..].to_vec();
    assert!(requested.iter().all(|u| !u.contains(".xml")), "{requested:?}");
    assert!(requested.iter().filter(|u| u.contains("ports.json")).count() <= 1);
    h.hold = false;
    h.pump();
    let items = h.items("catalog");
    assert_eq!(items.len(), 36);
    assert!(items.iter().all(|i| i["subtitle"].as_str().unwrap().starts_with("GB")));
    assert_eq!(footer_n(&h)["args"]["n"], 36);
    let show = h.last("screen.show");
    assert_eq!(show["params"]["chips"].as_array().unwrap().iter().find(|c| c["selected"] == true).unwrap()["id"], "gb");
}

#[test]
fn switching_to_an_empty_chip() {
    let mut h = Harness::new("chips-empty", Fake::site(), json!({}));
    h.initialize(json!({}));
    for chip in ["nes", "gba", "megadrive"] {
        h.send(call("screen.chip", json!({"screen":"catalog","chip":chip})));
    }
    assert!(h.items("catalog").is_empty());
    assert_eq!(footer_n(&h), json!("@footer.empty"));
    let end = h.sent("screen.patch").into_iter().rev().find(|p| p["params"].get("more").is_some()).unwrap();
    assert_eq!(end["params"]["more"], false);
    // A "more" on an empty list asks nothing.
    let before = h.net.urls().len();
    h.send(call("screen.more", json!({"screen":"catalog"})));
    assert_eq!(h.net.urls().len(), before);
}

#[test]
fn first_pages_interleaved_and_more_only_from_full_sources() {
    let mut h = Harness::new("pages", Fake::site(), json!({}));
    h.initialize(json!({}));
    let first: Vec<String> = h.net.urls().into_iter().filter(|u| u.contains(".xml")).collect();
    assert!(first.iter().all(|u| !u.contains("page=")), "only first pages at open: {first:?}");
    // GB and PICO-8 take turns.
    let items = h.items("catalog");
    let systems: Vec<&str> = items.iter().take(4).map(|i| &i["subtitle"].as_str().unwrap()[..2]).collect();
    assert_eq!(systems, ["GB", "PI", "GB", "PI"]);
    assert_eq!(h.sent("screen.patch").into_iter().rev().find(|p| p["params"].get("more").is_some()).unwrap()["params"]["more"], true);

    let before = h.net.urls().len();
    h.send(call("screen.more", json!({"screen":"catalog"})));
    let next: Vec<String> = h.net.urls()[before..].iter().filter(|u| u.contains(".xml")).cloned().collect();
    assert_eq!(next, ["https://itch.io/games/tag-gameboy-rom.xml?page=2", "https://itch.io/games/made-with-pico-8.xml?page=2"]);
}

#[test]
fn covers_follow_the_visible_window() {
    let mut h = held("window", json!({}));
    for t in std::mem::take(&mut h.held) {
        h.run_task(t);
    }
    let items = h.items("catalog");
    assert_eq!(items.len(), 72);
    assert_eq!(image_requests(&h), 0, "nothing before the launcher says what is visible");

    // The user scrolls down, then jumps back to the top before the first
    // window's covers were fetched.
    h.send(call("screen.visible", json!({"screen":"catalog","from":40,"to":45})));
    h.send(call("screen.visible", json!({"screen":"catalog","from":4,"to":6})));
    let mut covers = std::mem::take(&mut h.held);
    assert_eq!(covers.len(), 2);
    let old = covers.remove(0);
    h.run_task(old);
    assert_eq!(image_requests(&h), 0, "the moved window's fetches are dropped");
    h.run_task(covers.remove(0));

    let patched: Vec<String> = h
        .sent("screen.patch")
        .into_iter()
        .filter(|p| p["params"]["image"].is_string())
        .map(|p| p["params"]["target"].as_str().unwrap().trim_start_matches("item:").to_string())
        .collect();
    // [4 - 8, 6 + 16] = items 0..=22, visible ones first.
    let window: Vec<String> = items[..=22].iter().map(|i| i["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(patched.len(), 23);
    assert_eq!(image_requests(&h), 23, "one request per cover, none outside the window");
    assert!(patched.iter().all(|id| window.contains(id)));
    let visible: Vec<&String> = window[4..=6].iter().collect();
    assert!(patched[..3].iter().all(|id| visible.contains(&id)), "visible first: {:?}", &patched[..3]);

    // Covers now on disk come with the items, with no new request.
    h.hold = false;
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"gb"})));
    let gb = h.items("catalog");
    let with_image = gb.iter().filter(|i| i["image"].is_string()).count();
    assert!(with_image > 0);
    let before = image_requests(&h);
    h.send(call("screen.visible", json!({"screen":"catalog","from":0,"to":3})));
    let fetched = image_requests(&h) - before;
    assert!(fetched <= 20 - with_image.min(20), "cached covers are not fetched again");
}

#[test]
fn screenshots_one_at_a_time() {
    let mut h = Harness::new("shots", Fake::site(), json!({}));
    h.initialize(json!({}));
    let before = image_requests(&h);
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    // The cover, the first screenshot and the next one.
    assert_eq!(image_requests(&h) - before, 3);
    let gallery = |h: &Harness| h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["gallery"].is_array()).unwrap()["params"]["gallery"].as_array().unwrap().len();
    assert_eq!(gallery(&h), 2);
    // L/R to the second picture: the third is fetched ahead.
    h.send(call("screen.visible", json!({"screen":format!("game:{OPOSSUM}"),"from":1,"to":1})));
    assert_eq!(gallery(&h), 3);
    assert_eq!(image_requests(&h) - before, 4);
    // Looking again asks nothing new; the page has 4 pictures in all.
    h.send(call("screen.visible", json!({"screen":format!("game:{OPOSSUM}"),"from":1,"to":1})));
    h.send(call("screen.visible", json!({"screen":format!("game:{OPOSSUM}"),"from":3,"to":3})));
    assert_eq!(gallery(&h), 4);
    assert_eq!(image_requests(&h) - before, 5);
}

#[test]
fn no_nsfw_feeds_while_adult_content_is_off() {
    // An earlier "I am 18" is in state.json, but the switch is off now.
    let h = Harness::new("nsfw-off-prep", Fake::site(), json!({}));
    let home = h.home.clone();
    std::fs::write(home.join("state.json"), r#"{"adult_confirmed": true}"#).unwrap();
    let mut h = Harness::at(home.clone(), Fake::site(), json!({"adult": false}));
    h.initialize(json!({"adult": false}));
    for chip in ["gb", "gbc", "gba", "nes", "megadrive", "pico-8", "all"] {
        h.send(call("screen.chip", json!({"screen":"catalog","chip":chip})));
    }
    h.send(call("screen.search", json!({"screen":"catalog","text":"girl"})));
    h.send(call("screen.more", json!({"screen":"catalog"})));
    assert!(h.net.urls().iter().all(|u| !u.contains("nsfw")), "{:?}", h.net.urls());
    let state = std::fs::read_to_string(home.join("state.json")).unwrap();
    assert!(state.contains("\"adult_confirmed\": false"), "the old answer is forgotten: {state}");
    // Turning it on asks again, and only "yes" brings nsfw feeds.
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"adult","value":true}})));
    assert_eq!(h.last("screen.confirm")["params"]["id"], "adult");
    assert!(h.net.urls().iter().all(|u| !u.contains("nsfw")));
}
