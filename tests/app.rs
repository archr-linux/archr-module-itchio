//! The app over the protocol: JSON lines in, JSON lines out, the network
//! faked with saved pages.

mod common;

use common::{Fake, Harness};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

const OPOSSUM: &str = "benjelter/opossum-country";

fn call(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","method":method,"params":params})
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn started(name: &str, settings: Value) -> Harness {
    let mut h = Harness::new(name, Fake::site(), settings.clone());
    h.initialize(settings);
    h
}

#[test]
fn initialize_shows_the_catalog() {
    let mut h = started("init", json!({}));
    assert_eq!(h.out[0], json!({"jsonrpc":"2.0","id":"init","result":{"ready":true}}));
    assert!(!h.sent("rom.list").is_empty() && !h.sent("port.list").is_empty());
    let show = h.sent("screen.show")[0];
    assert_eq!(show["params"]["id"], "catalog");
    assert_eq!(show["params"]["layout"], "collection");
    let chips: Vec<&str> = show["params"]["chips"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(chips, ["all", "gb", "gbc", "gba", "nes", "megadrive", "pico-8", "ports"]);
    assert_eq!(show["params"]["buttons"]["x"]["action"], "sort");
    // GB (36) and PICO-8 (36) come from fixtures; the other feeds are empty.
    let items = h.items("catalog");
    assert_eq!(items.len(), 72);
    let opossum = items.iter().find(|i| i["id"] == OPOSSUM).unwrap();
    assert_eq!(opossum["title"], "Opossum Country");
    assert_eq!(opossum["badge"], "@badge.free");
    assert!(opossum["subtitle"].as_str().unwrap().starts_with("GB · "));
    let glory = items.iter().find(|i| i["id"] == "2think/glory-hunters").unwrap();
    assert_eq!(glory["badge"], "$5.00");
    // Covers arrive as patches once the launcher says what is visible.
    assert!(h.net.urls().iter().all(|u| !u.starts_with("https://img.itch.zone/")), "no cover before screen.visible");
    let at = items.iter().position(|i| i["id"] == OPOSSUM).unwrap();
    h.send(call("screen.visible", json!({"screen":"catalog","from":at,"to":at + 5})));
    let cover = h.sent("screen.patch").into_iter().find(|p| p["params"]["target"] == format!("item:{OPOSSUM}")).unwrap();
    let path = cover["params"]["image"].as_str().unwrap();
    assert!(path.starts_with("cache/covers/") && path.ends_with(".png"));
    assert!(h.home.join(path).exists());
    // Adult content is off by default: no nsfw feed was asked for.
    assert!(h.net.urls().iter().all(|u| !u.contains("nsfw")));
    assert!(h.sent("ui.update").iter().any(|u| u["params"]["target"] == "app:summary"));
}

#[test]
fn footer_counts_the_items_listed() {
    let mut h = started("count", json!({}));
    let footer = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["screen"] == "catalog" && p["params"].get("footer").is_some()).unwrap();
    assert_eq!(footer["params"]["footer"]["args"]["n"], h.items("catalog").len());
    // Also after more pages and a hidden-by-filter change.
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"violence","value":false}})));
    let footer = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["screen"] == "catalog" && p["params"].get("footer").is_some()).unwrap();
    assert_eq!(footer["params"]["footer"]["args"]["n"], h.items("catalog").len());
}

#[test]
fn every_line_fits_the_protocol_limit() {
    let h = started("limit", json!({"sort": "az"}));
    for m in &h.out {
        assert!(m.to_string().len() < 64 * 1024);
        if let Some(a) = m["params"]["append"].as_array() {
            assert!(a.len() <= 50);
        }
    }
}

#[test]
fn adult_content_needs_the_age_confirmation() {
    let mut h = started("adult", json!({"adult": true}));
    let confirm = h.last("screen.confirm");
    assert_eq!(confirm["params"]["id"], "adult");
    assert_eq!(confirm["params"]["text"], "@confirm.adult");
    assert!(h.net.urls().iter().all(|u| !u.contains("nsfw")), "nothing adult before the answer");

    h.send(call("screen.answer", json!({"id":"adult","yes":true})));
    assert!(h.net.urls().iter().any(|u| u.contains("/nsfw/")));

    // Turning it off forgets the answer; turning it on asks again.
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"adult","value":false}})));
    h.clear();
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"adult","value":true}})));
    assert_eq!(h.last("screen.confirm")["params"]["id"], "adult");
    h.send(call("screen.answer", json!({"id":"adult","yes":false})));
    let set = h.last("settings.set");
    assert_eq!(set["params"], json!({"key":"adult","value":false}));
}

#[test]
fn paid_games_off_asks_for_free_feeds() {
    let h = started("paid", json!({"paid": false}));
    assert!(h.net.urls().iter().any(|u| u == "https://itch.io/games/free/tag-gameboy-rom.xml"));
}

#[test]
fn sort_cycles_and_reloads() {
    let mut h = started("sort", json!({}));
    h.send(request(5, "action.invoke", json!({"action":"sort","context":{"screen":"catalog"}})));
    assert!(h.out.iter().any(|m| m["id"] == 5 && m["result"] == json!({})));
    assert_eq!(h.last("screen.show")["params"]["buttons"]["x"]["label"], "@sort.new");
    assert!(h.net.urls().iter().any(|u| u == "https://itch.io/games/newest/tag-gameboy-rom.xml"));
}

#[test]
fn chips_and_hidden_systems() {
    let mut h = started("chips", json!({"show_pico8": false}));
    let chips = h.sent("screen.show")[0]["params"]["chips"].as_array().unwrap().len();
    assert_eq!(chips, 7);
    assert_eq!(h.items("catalog").len(), 36);
    h.clear();
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"pico-8"})));
    assert!(h.sent("screen.show").is_empty(), "a hidden chip is ignored");
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"gbc"})));
    assert!(h.net.urls().iter().any(|u| u.ends_with("tag-gameboy-color.xml")));
    assert!(h.net.urls().iter().any(|u| u.ends_with("tag-gbc.xml")));
}

#[test]
fn download_install_play_remove() {
    let mut h = started("download", json!({}));
    h.send(call("screen.select", json!({"screen":"catalog","item":OPOSSUM})));
    let detail = h.last("screen.show");
    assert_eq!(detail["params"]["id"], format!("game:{OPOSSUM}"));
    assert_eq!(detail["params"]["layout"], "detail");
    assert_eq!(detail["params"]["subtitle"], "GB · BenJelter · 2020");
    assert!(detail["params"]["text"].as_str().unwrap().len() > 20);
    assert!(detail["params"]["image"].as_str().unwrap().starts_with("cache/covers/"));
    // The first screenshot and the next one come as gallery patches.
    let gallery = h.sent("screen.patch").into_iter().rfind(|p| p["params"]["gallery"].is_array()).unwrap().clone();
    assert_eq!(gallery["params"]["gallery"].as_array().unwrap().len(), 2);
    let facts = detail["params"]["facts"].as_array().unwrap();
    assert!(facts.contains(&json!({"title":"@fact.price","value":"@price.pwyw","tone":"good"})));
    assert!(facts.contains(&json!({"title":"@fact.size","value":"512 kB"})));
    let buttons: Vec<&str> = detail["params"]["buttons"].as_array().unwrap().iter().map(|b| b["action"].as_str().unwrap()).collect();
    assert_eq!(buttons, ["download"], "no QR: the launcher has no screen.qr");

    h.clear();
    h.send(request(9, "action.invoke", json!({"action":"download","context":{"screen":format!("game:{OPOSSUM}")}})));
    assert_eq!(h.out[0], json!({"jsonrpc":"2.0","id":9,"result":{}}), "the reply comes first");
    let progress: Vec<&Value> = h.sent("screen.patch").into_iter().filter(|p| p["params"]["target"] == "button:get").collect();
    assert!(progress.iter().any(|p| p["params"]["progress"] == 100));
    // Step one ends with the file in downloads/ and an Install button.
    assert!(h.sent("rom.install").is_empty(), "nothing installs without its own press");
    let detail = h.last("screen.show");
    let actions: Vec<&str> = detail["params"]["buttons"].as_array().unwrap().iter().map(|b| b["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["install", "delete-download"]);
    assert_eq!(detail["params"]["buttons"][0]["label"], "@install");
    assert_eq!(detail["params"]["buttons"][1]["key"], "x");
    assert!(detail["params"]["facts"].as_array().unwrap().contains(
        &json!({"title":"@fact.downloaded","value":"Opossum Country.gbc · 1 KB","tone":"good"})));
    let badge = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["target"] == format!("item:{OPOSSUM}")).unwrap();
    assert_eq!(badge["params"]["badge"], "@badge.ready");

    // Step two: the press sends rom.install at once.
    h.clear();
    h.send(request(13, "action.invoke", json!({"action":"install","context":{"screen":format!("game:{OPOSSUM}")}})));
    assert_eq!(h.out[0]["id"], 13);
    assert_eq!(h.out[1]["method"], "rom.install");
    let install = h.last("rom.install");
    assert_eq!(install["params"]["system"], "gbc", ".gbc decides the system");
    assert_eq!(install["params"]["file"], "downloads/Opossum Country.gbc");
    assert_eq!(install["params"]["name"], "Opossum Country");
    assert_eq!(install["params"]["meta"]["developer"], "BenJelter");
    assert_eq!(install["params"]["meta"]["source"], "https://benjelter.itch.io/opossum-country");
    assert_eq!(std::fs::read(h.home.join("downloads/Opossum Country.gbc")).unwrap(), b"GBC ROM BYTES");
    // The file request carried the download page's token and the key id.
    let log = h.net.log.lock().unwrap().clone();
    let file_req = log.iter().find(|r| r.url.ends_with("/file/3100619")).unwrap();
    assert!(file_req.form.contains(&("download_key_id".into(), "850892".into())));
    assert!(file_req.form.iter().any(|(k, v)| k == "csrf_token" && !v.is_empty()));

    let id = h.request_id("rom.install");
    h.clear();
    h.answer(id, json!({"game_key":"gbc/Opossum Country.gbc"}));
    assert!(!h.home.join("downloads/Opossum Country.gbc").exists(), "the launcher has its own copy");
    assert_eq!(h.last("screen.toast")["params"]["tone"], "good");
    let buttons = h.last("screen.show")["params"]["buttons"].clone();
    assert_eq!(buttons[0]["action"], "play");
    assert_eq!(buttons[1]["action"], "remove");
    let badge = h.sent("screen.patch").into_iter().find(|p| p["params"]["target"] == format!("item:{OPOSSUM}")).unwrap();
    assert_eq!(badge["params"]["badge"], "@badge.installed");
    let state = std::fs::read_to_string(h.home.join("state.json")).unwrap();
    assert!(state.contains("gbc/Opossum Country.gbc"));

    h.send(request(10, "action.invoke", json!({"action":"play","context":{"screen":format!("game:{OPOSSUM}")}})));
    assert_eq!(h.last("game.launch")["params"], json!({"system":"gbc","game_key":"gbc/Opossum Country.gbc"}));

    // The launcher asks the user; we send the request straight away.
    h.clear();
    h.send(request(11, "action.invoke", json!({"action":"remove","context":{"screen":format!("game:{OPOSSUM}")}})));
    assert!(h.sent("screen.confirm").is_empty());
    assert_eq!(h.last("rom.remove")["params"], json!({"game_key":"gbc/Opossum Country.gbc"}));
    // "No" in the launcher's dialog: nothing changes.
    let id = h.request_id("rom.remove");
    h.answer(id, json!({"removed": false}));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "play");
    assert!(h.sent("screen.toast").is_empty());
    h.send(request(12, "action.invoke", json!({"action":"remove","context":{"screen":format!("game:{OPOSSUM}")}})));
    let id = h.request_id("rom.remove");
    h.answer(id, json!({"removed": true}));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@toast.removed");
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "download");
    let state = std::fs::read_to_string(h.home.join("state.json")).unwrap();
    assert!(!state.contains("Opossum Country.gbc"), "no download left over: {state}");
}

/// Opens Opossum Country and downloads it (step one).
fn downloaded(name: &str) -> Harness {
    let mut h = started(name, json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    assert!(h.home.join("downloads/Opossum Country.gbc").exists());
    h
}

#[test]
fn reopening_offers_install_for_a_finished_download() {
    let h = downloaded("reopen-ready");
    let home = h.home.clone();
    let mut h = Harness::at(home.clone(), Fake::site(), json!({}));
    h.initialize(json!({}));
    let item = h.items("catalog").into_iter().find(|i| i["id"] == OPOSSUM).unwrap();
    assert_eq!(item["badge"], "@badge.ready");
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "install");
    let downloads_before = h.net.urls().iter().filter(|u| u.contains("download_url")).count();
    h.send(request(3, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    assert_eq!(h.last("rom.install")["params"]["file"], "downloads/Opossum Country.gbc");
    assert_eq!(h.net.urls().iter().filter(|u| u.contains("download_url")).count(), downloads_before, "no new download");
}

#[test]
fn a_vanished_download_is_downloaded_again() {
    let h = downloaded("vanished");
    let home = h.home.clone();
    std::fs::remove_file(home.join("downloads/Opossum Country.gbc")).unwrap();
    let mut h = Harness::at(home, Fake::site(), json!({}));
    h.initialize(json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "download");
}

#[test]
fn delete_a_download_not_installed() {
    let mut h = downloaded("delete");
    h.send(request(3, "action.invoke", json!({"action":"delete-download","context":{"item":OPOSSUM}})));
    assert!(!h.home.join("downloads/Opossum Country.gbc").exists());
    assert_eq!(h.last("screen.toast")["params"]["text"], "@toast.download_deleted");
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "download");
}

#[test]
fn an_interrupted_download_offers_resume() {
    let mut h = started("resume", json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    // The page is read; then the network goes away mid-flow.
    h.net.offline.store(true, Ordering::Relaxed);
    h.clear();
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    let toast = h.last("screen.toast");
    assert_eq!(toast["params"], json!({"text":"@error.download_offline","tone":"bad"}));
    let detail = h.last("screen.show");
    assert_eq!(detail["params"]["buttons"][0]["action"], "download");
    assert_eq!(detail["params"]["buttons"][0]["label"], "@resume_download");
    assert!(detail["params"]["facts"].as_array().unwrap().contains(
        &json!({"title":"@fact.error","value":"@error.download_offline","tone":"bad"})));
    // Still offered after reopening the app.
    let home = h.home.clone();
    let mut h = Harness::at(home, Fake::site(), json!({}));
    h.initialize(json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["label"], "@resume_download");
    // And it finishes; the error line is gone.
    h.send(request(3, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    let detail = h.last("screen.show");
    assert_eq!(detail["params"]["buttons"][0]["action"], "install");
    assert!(detail["params"]["facts"].as_array().unwrap().iter().all(|f| f["title"] != "@fact.error"));
}

#[test]
fn a_download_that_loses_the_network_goes_on_when_it_comes_back() {
    let home = common::temp_home("comeback");
    let mut h = Harness::retrying(home, Fake::site(), json!({}), std::time::Duration::from_secs(30));
    h.initialize(json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    // As after a suspend: no network for a moment, then back.
    h.net.offline.store(true, Ordering::Relaxed);
    let net = h.net.clone();
    let back = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        net.offline.store(false, Ordering::Relaxed);
    });
    h.clear();
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    back.join().unwrap();
    assert!(
        h.sent("screen.patch").iter().any(|m| m["params"]["label"] == "@download_waiting"),
        "the button says it waits for the network"
    );
    assert!(h.sent("screen.toast").is_empty(), "no error: it went on");
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "install");
}

#[test]
fn a_download_error_gives_its_cause() {
    let net = Fake::site();
    let mut h = Harness::new("cause", net, json!({}));
    h.initialize(json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    // The file resolver answers 404.
    h.net.routes.lock().unwrap().retain(|r| !r.prefix.contains("/file/"));
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    let toast = h.last("screen.toast");
    assert_eq!(toast["params"]["text"]["key"], "@error.download");
    assert!(toast["params"]["text"]["args"]["detail"].as_str().unwrap().contains("HTTP 404"));
}

fn refused_install(name: &str, error: Value) -> Harness {
    let mut h = downloaded(name);
    h.send(request(3, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    let id = h.request_id("rom.install");
    h.clear();
    h.send(json!({"jsonrpc":"2.0","id":id,"error":error}));
    let detail = h.last("screen.show");
    assert_eq!(detail["params"]["buttons"][0]["action"], "install", "the file stays for another try");
    assert!(h.home.join("downloads/Opossum Country.gbc").exists());
    assert!(detail["params"]["facts"].as_array().unwrap().iter().any(|f| f["title"] == "@fact.error" && f["tone"] == "bad"));
    h
}

#[test]
fn install_refused_shows_the_launchers_words() {
    // The launcher bug seen on the R36S: -32001 with its own reason.
    let h = refused_install("denied", json!({"code":-32001,"message":"not a games folder"}));
    assert_eq!(h.last("screen.toast")["params"],
        json!({"text":{"key":"@error.install","args":{"detail":"not a games folder"}},"tone":"bad"}));
}

#[test]
fn install_over_the_quota() {
    let h = refused_install("quota", json!({"code":-32003,"message":"quota"}));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@error.quota");
    // The space row is refreshed.
    assert!(!h.sent("rom.list").is_empty());
    let h = refused_install("quota2", json!({"code":-32000,"message":"module quota of 2 GiB exceeded"}));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@error.quota");
}

#[test]
fn install_refused_for_another_reason() {
    let h = refused_install("other", json!({"code":-32000,"message":"disk full"}));
    let toast = h.last("screen.toast");
    assert_eq!(toast["params"]["text"], json!({"key":"@error.install","args":{"detail":"disk full"}}));
}

#[test]
fn used_space_goes_to_the_settings_row() {
    let mut h = started("space", json!({}));
    let id = h.request_id("rom.list");
    h.answer(id, json!({"games": [], "used": 512 * 1024 * 1024u64, "limit": 2048u64 * 1024 * 1024}));
    let row = h.last("ui.update");
    assert_eq!(row["params"]["target"], "row:espaco");
    assert_eq!(row["params"]["value"], json!({"key":"@row.space_value","args":{"used":"512.0 MB","limit":"2048.0 MB"}}));
    assert_eq!(row["params"]["progress"], 25);
}

#[test]
fn a_launcher_that_draws_waits_keeps_three_buttons_and_gets_the_bytes() {
    let mut h = Harness::new("waits", Fake::site(), json!({}));
    let caps = json!(["screen.qr", "screen.transfer", "button.hint", "button.disabled"]);
    h.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"settings":{},"capabilities":caps}}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    assert!(h.last("screen.show")["params"]["transfer"].is_null(), "nothing runs yet");
    h.clear();
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    // While it downloads: three buttons in place, A cancels, Apagar dimmed.
    let during = h.sent("screen.show").into_iter().find(|s| !s["params"]["transfer"].is_null()).unwrap().clone();
    let buttons = during["params"]["buttons"].as_array().unwrap();
    let ids: Vec<&str> = buttons.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["get", "delete", "page"]);
    assert_eq!(buttons[0]["action"], "cancel-download");
    assert_eq!(buttons[0]["hint"], "@cancel_download");
    assert_eq!(buttons[1]["disabled"], true);
    assert_eq!(buttons[2]["label"], "@qr.page_short");
    assert_eq!(during["params"]["transfer"]["steps"][1]["args"]["system"], "GB");
    // The bytes come as transfer patches, the last one whole.
    let waits: Vec<&Value> = h.sent("screen.patch").into_iter().filter(|p| p["params"]["transfer"].is_object()).collect();
    let last = &waits.last().unwrap()["params"]["transfer"];
    assert_eq!((last["step"].as_u64(), last["done"].as_u64()), (Some(0), last["total"].as_u64()));
    // Ready: the same three places, short labels.
    let ready = h.last("screen.show")["params"].clone();
    assert!(ready["transfer"].is_null());
    let labels: Vec<&str> = ready["buttons"].as_array().unwrap().iter().map(|b| b["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["@install", "@delete_short", "@qr.page_short"]);
}

#[test]
fn qr_button_only_with_the_capability() {
    let mut h = Harness::new("qr", Fake::site(), json!({}));
    h.send(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"settings":{},"capabilities":["screen.qr"]}}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    let buttons = h.last("screen.show")["params"]["buttons"].clone();
    assert_eq!(buttons.as_array().unwrap().last().unwrap()["action"], "show-qr");
    h.send(request(2, "action.invoke", json!({"action":"show-qr","context":{"item":OPOSSUM}})));
    let qr = &h.last("screen.qr")["params"];
    assert_eq!(qr["value"], "https://benjelter.itch.io/opossum-country");
    assert_eq!(qr["id"], "page", "the launcher wants an id to close it by");
    assert_eq!(qr["text"], "@qr.text");
    // A game on sale: bought on the phone, no address to copy by hand.
    h.send(call("screen.select", json!({"item":"2think/glory-hunters"})));
    let detail = h.last("screen.show")["params"].clone();
    let button = detail["buttons"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((button["action"].as_str(), button["label"].as_str()), (Some("show-qr"), Some("@qr.buy")));
    assert!(detail["facts"].as_array().unwrap().iter().all(|f| f["title"] != "@fact.buy"));
    h.send(request(3, "action.invoke", json!({"action":"show-qr","context":{"item":"2think/glory-hunters"}})));
    assert_eq!(h.last("screen.qr")["params"]["text"], "@qr.buy_text");

    let mut h = started("noqr", json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    h.send(request(2, "action.invoke", json!({"action":"show-qr","context":{"item":OPOSSUM}})));
    assert!(h.sent("screen.qr").is_empty());
}

#[test]
fn paid_game_has_no_download() {
    let mut h = started("paidgame", json!({}));
    h.send(call("screen.select", json!({"item":"2think/glory-hunters"})));
    let detail = h.last("screen.show");
    let actions: Vec<&str> = detail["params"]["buttons"].as_array().unwrap().iter().map(|b| b["action"].as_str().unwrap()).collect();
    assert!(actions.is_empty());
    assert!(detail["params"]["facts"].as_array().unwrap().contains(&json!({"title":"@fact.price","value":"$5.00 USD"})));
    h.send(request(3, "action.invoke", json!({"action":"download","context":{"item":"2think/glory-hunters"}})));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@error.not_free");
    assert!(h.sent("rom.install").is_empty());
}

#[test]
fn violence_filter_hides_known_horror() {
    let mut h = started("violence", json!({}));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"violence","value":false}})));
    let items = h.items("catalog");
    assert!(!items.is_empty());
    assert!(items.iter().all(|i| i["id"] != OPOSSUM), "horror tag known from its page");
}

#[test]
fn a_page_that_reveals_filtered_content_hides_the_game() {
    // Violence off from the start: the list cannot know Opossum Country is
    // horror until its page is read, so it is listed and opens hidden.
    let mut h = started("reveal", json!({"violence": false}));
    assert!(h.items("catalog").iter().any(|i| i["id"] == OPOSSUM));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    let detail = h.last("screen.show");
    assert_eq!(detail["params"]["text"], "@hidden.violence");
    assert_eq!(detail["params"]["image"], Value::Null);
    assert_eq!(detail["params"]["gallery"], json!([]));
    let actions: Vec<&str> = detail["params"]["buttons"].as_array().unwrap().iter().map(|b| b["action"].as_str().unwrap()).collect();
    assert!(actions.is_empty());
    h.send(request(2, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    assert!(h.sent("rom.install").is_empty());
}

#[test]
fn search_over_loaded_pages() {
    let mut h = started("search", json!({}));
    h.send(call("screen.search", json!({"screen":"catalog","text":"opossum"})));
    let show = h.last("screen.show");
    assert_eq!(show["params"]["id"], "search");
    assert_eq!(show["params"]["title"], json!({"key":"@title.search","args":{"text":"opossum"}}));
    let items = h.items("search");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], OPOSSUM);
    // Selecting a search result opens its detail.
    h.send(call("screen.select", json!({"screen":"search","item":OPOSSUM})));
    assert_eq!(h.last("screen.show")["params"]["id"], format!("game:{OPOSSUM}"));
}

#[test]
fn portmaster_chip_and_install() {
    let mut h = started("ports", json!({}));
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"ports"})));
    let items = h.items("catalog");
    let ids: Vec<&str> = items.iter().map(|i| i["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["port:100liljumps.zip", "port:6feetunder.zip", "port:akeyspath.zip"]);
    assert_eq!(items[0]["subtitle"], "PortMaster · tabreturn");

    h.send(call("screen.select", json!({"item":"port:100liljumps.zip"})));
    let detail = h.last("screen.show");
    assert!(detail["params"]["facts"].as_array().unwrap().contains(&json!({"title":"@fact.porter","value":"tabreturn"})));
    assert!(detail["params"]["text"].as_str().unwrap().starts_with("Nara the frog"));
    h.clear();
    h.send(request(4, "action.invoke", json!({"action":"install","context":{"item":"port:100liljumps.zip"}})));
    // Sent with the reply to the press, before any network work (5 s rule).
    assert_eq!(h.out[0]["id"], 4);
    assert_eq!(h.out[1]["method"], "port.install");
    assert_eq!(h.last("port.install")["params"], json!({"name":"100liljumps.zip"}));
    assert!(h.sent("rom.install").is_empty(), "the module never downloads ports");

    h.send(call("port.progress", json!({"name":"100liljumps.zip","progress":40})));
    let p = h.last("screen.patch");
    assert_eq!(p["params"]["target"], "button:get");
    assert_eq!(p["params"]["progress"], 40);

    let id = h.request_id("port.install");
    h.answer(id, json!({"game_key":"ports/100 Lil Jumps.sh"}));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "play");
    h.send(request(6, "action.invoke", json!({"action":"remove","context":{"item":"port:100liljumps.zip"}})));
    assert_eq!(h.last("port.remove")["params"], json!({"name":"100liljumps.zip"}));
}

#[test]
fn a_newer_file_on_the_page_is_offered_and_takes_the_old_ones_place() {
    let mut h = downloaded("update");
    h.send(request(3, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    let id = h.request_id("rom.install");
    assert!(h.last("rom.install")["params"]["replace"].is_null(), "a first install replaces nothing");
    h.answer(id, json!({"game_key":"gbc/Opossum Country.gbc"}));
    // Installed from an upload the page no longer has, a day ago.
    let path = h.home.join("state.json");
    let mut state: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    state["installed"][OPOSSUM]["upload_id"] = json!(999);
    state["updates_checked"] = json!(0);
    std::fs::write(&path, state.to_string()).unwrap();
    let home = h.home.clone();
    // A launcher that cannot put a file in another's place is never asked to.
    let mut old = Harness::at(home.clone(), Fake::site(), json!({}));
    old.initialize(json!({}));
    assert!(old.net.urls().iter().all(|u| !u.contains("download_url")), "nothing checked");
    old.send(call("screen.select", json!({"item":OPOSSUM})));
    assert_eq!(old.last("screen.show")["params"]["buttons"][0]["action"], "play");
    let mut h = Harness::at(home, Fake::site(), json!({}));
    h.initialize_with(json!({}), json!(["screen.show", "rom.install", "rom.install.replace"]));
    let id = h.request_id("rom.list");
    h.answer(id, json!({"games": [{"game_key":"gbc/Opossum Country.gbc","system":"gbc"}]}));
    let badge = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["target"] == format!("item:{OPOSSUM}")).unwrap();
    assert_eq!(badge["params"]["badge"], "@badge.update", "found once the list was out");
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    let detail = h.last("screen.show")["params"].clone();
    assert_eq!(detail["buttons"][0]["label"], "@update");
    assert_eq!(detail["buttons"][1]["action"], "play", "the old version still plays");
    assert_eq!(detail["buttons"].as_array().unwrap().len(), 3, "never four side by side");
    assert!(detail["facts"].as_array().unwrap().iter().any(|f| f["title"] == "@fact.update"));
    h.send(request(4, "action.invoke", json!({"action":"download","context":{"item":OPOSSUM}})));
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["label"], "@install_update");
    h.send(request(5, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    assert_eq!(h.last("rom.install")["params"]["replace"], "gbc/Opossum Country.gbc");
    let id = h.request_id("rom.install");
    h.answer(id, json!({"game_key":"gbc/Opossum Country.gbc"}));
    let detail = h.last("screen.show")["params"].clone();
    assert_eq!(detail["buttons"][0]["action"], "play");
    let state: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(state["installed"][OPOSSUM]["upload_id"], 3100619);
    assert!(state["updates"].as_array().unwrap().is_empty());
}

#[test]
fn an_installed_game_still_on_the_page_has_no_update() {
    let mut h = downloaded("no-update");
    h.send(request(3, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    let id = h.request_id("rom.install");
    h.answer(id, json!({"game_key":"gbc/Opossum Country.gbc"}));
    h.send(call("screen.back", json!({"screen": format!("game:{OPOSSUM}")})));
    h.send(call("screen.select", json!({"item":OPOSSUM})));
    let detail = h.last("screen.show")["params"].clone();
    assert_eq!(detail["buttons"][0]["action"], "play");
    assert!(detail["facts"].as_array().unwrap().iter().all(|f| f["title"] != "@fact.update"));
}

#[test]
fn installed_games_follow_the_launchers_list() {
    let mut h = downloaded("list");
    h.send(request(3, "action.invoke", json!({"action":"install","context":{"item":OPOSSUM}})));
    let id = h.request_id("rom.install");
    h.answer(id, json!({"game_key":"gbc/Opossum Country.gbc"}));

    // Next opening: the launcher no longer has the game.
    let home = h.home.clone();
    let mut h = Harness::at(home, Fake::site(), json!({}));
    h.initialize(json!({}));
    let id = h.request_id("rom.list");
    h.answer(id, json!({"games": []}));
    assert_eq!(h.last("ui.update")["params"]["value"]["args"]["n"], 0);
}

#[test]
fn offline_serves_the_cache() {
    let mut h = started("offline", json!({}));
    let online_items = h.items("catalog").len();
    let home = h.home.clone();
    h.send(request(99, "shutdown", json!({})));
    assert!(h.app.finished);

    // Make every cached list stale, then lose the network.
    for e in std::fs::read_dir(home.join(format!("cache/v{}/lists", archr_itchio::cache::FORMAT))).unwrap().flatten() {
        let f = std::fs::File::options().write(true).open(e.path()).unwrap();
        f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7 * 24 * 3600)).unwrap();
    }
    let net = Fake::site();
    net.offline.store(true, Ordering::Relaxed);
    let mut h = Harness::at(home, net, json!({}));
    h.initialize(json!({}));
    assert_eq!(h.last("screen.offline")["params"]["text"], "@offline");
    assert_eq!(h.items("catalog").len(), online_items);
    assert!(h.sent("screen.toast").is_empty(), "the badge is enough");
}

#[test]
fn unknown_methods_and_shutdown() {
    let mut h = started("misc", json!({}));
    h.clear();
    h.send(request(42, "something.new", json!({})));
    assert_eq!(h.out[0]["error"]["code"], -32601);
    h.send(call("whatever", json!({})));
    assert_eq!(h.out.len(), 1, "notifications get no answer");
    h.send(request(43, "shutdown", json!({})));
    assert_eq!(h.out.last().unwrap(), &json!({"jsonrpc":"2.0","id":43,"result":{}}));
    assert!(h.app.finished);
}

#[test]
fn a_port_already_installed_by_portmaster() {
    let mut h = started("external", json!({}));
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"ports"})));
    h.send(call("screen.select", json!({"item":"port:6feetunder.zip"})));
    h.send(request(2, "action.invoke", json!({"action":"install","context":{"item":"port:6feetunder.zip"}})));
    let id = h.request_id("port.install");
    h.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":"already installed by PortMaster"}}));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@toast.already_portmaster");
    let detail = h.last("screen.show");
    assert!(detail["params"]["facts"].as_array().unwrap().contains(&json!({"title":"@fact.install","value":"@fact.already_portmaster","tone":"info"})));
    assert!(detail["params"]["buttons"].as_array().unwrap().is_empty(), "not ours: no Remove, no Download");
    let badge = h.sent("screen.patch").into_iter().rev().find(|p| p["params"]["target"] == "item:port:6feetunder.zip").unwrap();
    assert_eq!(badge["params"]["badge"], "@badge.portmaster");
    // Remembered across openings, and never sent to port.remove.
    let home = h.home.clone();
    let mut h = Harness::at(home, Fake::site(), json!({}));
    h.initialize(json!({}));
    let id = h.request_id("port.list");
    h.answer(id, json!({"ports": []}));
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"ports"})));
    let item = h.items("catalog").into_iter().find(|i| i["id"] == "port:6feetunder.zip").unwrap();
    assert_eq!(item["badge"], "@badge.portmaster");
    h.send(request(3, "action.invoke", json!({"action":"remove","context":{"item":"port:6feetunder.zip"}})));
    h.send(request(4, "action.invoke", json!({"action":"install","context":{"item":"port:6feetunder.zip"}})));
    assert!(h.sent("port.remove").is_empty() && h.sent("port.install").is_empty());
}

#[test]
fn a_port_whose_itch_page_cannot_be_read() {
    let mut h = started("portnopage", json!({}));
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"ports"})));
    h.send(call("screen.select", json!({"item":"port:6feetunder.zip"})));
    let detail = h.last("screen.show");
    assert!(detail["params"]["text"].as_str().unwrap().len() > 10, "PortMaster's description");
    assert!(detail["params"]["facts"].as_array().unwrap().iter().any(|f| f["title"] == "@fact.porter"));
    assert_eq!(detail["params"]["buttons"][0]["action"], "install");
    assert_eq!(detail["params"]["buttons"][0]["label"], "@install");
}

// ---- the itch.io account ----------------------------------------------------

const QR: &str = "screen.qr";

fn with_qr(name: &str) -> Harness {
    let mut h = Harness::new(name, Fake::site(), json!({}));
    h.initialize_with(json!({}), json!(["screen.qr", "rom.install.replace"]));
    h
}

/// itch.io's answers for a login that the phone approves, and one bought game.
fn account_routes(net: &Fake) {
    use archr_itchio::http::Method;
    // What arch-r.io's callback page left: the phone approved.
    net.route(Method::Get, "https://arch-r.io/api/itchio-login/", "code=CODE1");
    net.route(Method::Post, "https://api.itch.io/oauth/token", r#"{"access_token":"KEY1","token_type":"bearer"}"#);
    net.route(Method::Get, "https://api.itch.io/profile/owned-keys?page=1&", r#"{"page":1,"owned_keys":[{"id":555,"game_id":777,"game":{"id":777,"title":"Glory Hunters","url":"https://2think.itch.io/glory-hunters","cover_url":"https://img.itch.zone/g.png","user":{"username":"2think","display_name":"2think"}}}]}"#);
    net.route(Method::Get, "https://api.itch.io/profile/owned-keys?page=2&", r#"{"page":2,"owned_keys":{}}"#);
    net.route(Method::Get, "https://api.itch.io/profile", r#"{"user":{"username":"douglas","display_name":"Douglas"}}"#);
    net.route(Method::Get, "https://api.itch.io/games/777/uploads?download_key_id=555", r#"{"uploads":[{"id":42,"filename":"glory.gb","size":13}]}"#);
    net.route(Method::Post, "https://api.itch.io/games/777/download-sessions", r#"{"uuid":"u-1"}"#);
    net.routes.lock().unwrap().insert(0, common::Route {
        method: Method::Get,
        prefix: "https://api.itch.io/uploads/42/download?download_key_id=555&uuid=u-1".into(),
        status: 302,
        headers: vec![("Location".into(), "https://itchio-mirror.example/glory".into())],
        body: Vec::new(),
        ranged: false,
    });
}

#[test]
fn bought_offers_signing_in_and_says_when_the_phone_refused() {
    let mut h = with_qr("login-refused");
    h.net.route(archr_itchio::http::Method::Get, "https://arch-r.io/api/itchio-login/", "error=access_denied");
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"owned"})));
    let items = h.items("catalog");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], "account:login");
    assert_eq!(items[0]["title"], "@login.item");
    h.send(call("screen.select", json!({"screen":"catalog","item":"account:login"})));
    assert!(h.last(QR)["params"]["value"].is_null(), "the code goes");
    assert_eq!(h.last("screen.toast")["params"]["text"], "@login.denied");
    assert!(!h.home.join("account.json").exists());
    // Without screen.qr in the launcher there is no Bought tab at all.
    let h = started("login-noqr", json!({}));
    let chips = h.sent("screen.show")[0]["params"]["chips"].clone();
    assert!(chips.as_array().unwrap().iter().all(|c| c["id"] != "owned"));
}

#[test]
fn signing_in_with_the_phone_lists_and_downloads_the_games_bought() {
    let mut h = with_qr("login-ok");
    account_routes(&h.net);
    h.send(call("screen.chip", json!({"screen":"catalog","chip":"owned"})));
    h.send(call("screen.select", json!({"screen":"catalog","item":"account:login"})));
    let shown = h.sent(QR).into_iter().find(|q| q["params"]["value"].is_string()).unwrap().clone();
    assert_eq!(shown["params"]["id"], "login");
    let url = shown["params"]["value"].as_str().unwrap().to_string();
    assert!(url.starts_with("https://itch.io/user/oauth?client_id="), "{url}");
    let param = |k: &str| url.split(['?', '&']).find_map(|p| p.strip_prefix(&format!("{k}="))).unwrap().to_string();
    // The callback that leaves the code is asked for by this login's state.
    let state = param("state");
    assert_eq!(state.len(), 52);
    assert!(h.net.urls().iter().any(|u| *u == format!("https://arch-r.io/api/itchio-login/{state}")));
    assert!(h.last(QR)["params"]["value"].is_null(), "the code goes once signed in");
    assert_eq!(h.last("screen.toast")["params"]["text"]["key"], "@login.ok");
    // PKCE: the verifier sent at the end hashes to the challenge sent first.
    let log = h.net.log.lock().unwrap().clone();
    let form = |url: &str, k: &str| {
        log.iter().find(|r| r.url == url).and_then(|r| r.form.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone())).unwrap()
    };
    let verifier = form("https://api.itch.io/oauth/token", "code_verifier");
    assert_eq!(archr_itchio::account::Pkce::from_verifier(verifier).challenge, param("code_challenge"));
    assert_eq!(form("https://api.itch.io/oauth/token", "code"), "CODE1");
    assert_eq!(form("https://api.itch.io/oauth/token", "redirect_uri"), "https://arch-r.io/itchio/callback/");
    assert_eq!(param("redirect_uri"), "https%3A%2F%2Farch-r.io%2Fitchio%2Fcallback%2F");
    // Kept for the module alone.
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(h.home.join("account.json")).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let items = h.items("catalog");
    let glory = items.iter().find(|i| i["id"] == "2think/glory-hunters").expect("the game bought");
    assert_eq!(glory["badge"], "@badge.owned");
    // A paid game, bought: it downloads, through the API.
    h.send(call("screen.select", json!({"screen":"catalog","item":"2think/glory-hunters"})));
    let detail = h.last("screen.show")["params"].clone();
    assert_eq!(detail["buttons"][0]["action"], "download");
    h.send(request(5, "action.invoke", json!({"action":"download","context":{"item":"2think/glory-hunters"}})));
    assert!(h.home.join("downloads/glory.gb").exists());
    assert_eq!(h.last("screen.show")["params"]["buttons"][0]["action"], "install");
    // The key only ever went to the API, never to a page or the file server.
    let log = h.net.log.lock().unwrap().clone();
    assert!(log.iter().all(|r| r.bearer.is_none() || r.url.starts_with("https://api.itch.io/")));
    assert!(log.iter().any(|r| r.url.starts_with("https://itchio-mirror.") && r.bearer.is_none()));
    // Signing out forgets the key.
    h.send(request(6, "action.invoke", json!({"action":"logout","context":{}})));
    assert!(!h.home.join("account.json").exists());
    assert_eq!(h.items("catalog")[0]["id"], "account:login");
}

#[test]
fn a_key_typed_in_the_settings_signs_in_and_leaves_when_emptied() {
    let mut h = with_qr("login-key");
    account_routes(&h.net);
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"api_key","value":"KEY9"}})));
    let account: Value = serde_json::from_str(&std::fs::read_to_string(h.home.join("account.json")).unwrap()).unwrap();
    assert_eq!((account["key"].as_str(), account["typed"].as_bool()), (Some("KEY9"), Some(true)));
    assert!(h.sent("ui.update").iter().any(|u| u["params"]["target"] == "row:conta" && u["params"]["value"]["key"] == "@account.signed_in"));
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"api_key","value":""}})));
    assert!(!h.home.join("account.json").exists());
    // A key itch.io refuses.
    h.net.routes.lock().unwrap().retain(|r| !r.prefix.ends_with("/profile"));
    h.net.routes.lock().unwrap().insert(0, common::Route {
        method: archr_itchio::http::Method::Get,
        prefix: "https://api.itch.io/profile".into(),
        status: 401,
        headers: Vec::new(),
        body: Vec::new(),
        ranged: false,
    });
    h.send(call("event", json!({"name":"settings.changed","data":{"key":"api_key","value":"WRONG"}})));
    assert_eq!(h.last("screen.toast")["params"]["text"], "@login.bad_key");
    assert!(!h.home.join("account.json").exists());
}
