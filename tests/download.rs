//! The free download flow against the fake network: choosing the file,
//! zips, resuming, refusing.

mod common;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use archr_itchio::http::Method;
use archr_itchio::itch::{Error, Itch};
use common::{fixture_bytes, temp_home, Fake};

const TOBU: &str = "https://tangramgames.itch.io/tobutobugirl";
const OPOSSUM: &str = "https://benjelter.itch.io/opossum-country";
const CDN: &str = "https://itchio-mirror.cb031a832f44726753d6267436f3b414.r2.cloudflarestorage.com/upload2/game/850892/3100619";

fn tobu_site(zip: Vec<u8>) -> Arc<Fake> {
    let f = Arc::new(Fake::default());
    f.route(Method::Post, &format!("{TOBU}/download_url"), fixture_bytes("download_url-tobutobugirl.json"));
    f.route(Method::Get, &format!("{TOBU}/download/"), fixture_bytes("download-tobutobugirl.html"));
    f.route(Method::Post, &format!("{TOBU}/file/678889"), r#"{"external":false,"url":"https:\/\/cdn.test\/upload2\/game\/78408\/678889"}"#);
    f.file("https://cdn.test/", zip, "tobutobugirl.zip", "\"z1\"");
    f
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

fn all(_: &str) -> bool {
    true
}

fn run(itch: &Itch, url: &str, listed: &str) -> Result<archr_itchio::itch::Downloaded, Error> {
    let mut seen = Vec::new();
    let r = itch.download(url, Some("token"), listed, &all, &AtomicBool::new(false), later(), &mut |p| seen.push(p));
    if r.is_ok() {
        assert_eq!(seen.last(), Some(&100));
    }
    r
}

#[test]
fn rom_inside_a_zip_with_an_unnamed_upload() {
    let home = temp_home("zip");
    let net = tobu_site(fixture_bytes("sample-rom.zip"));
    let itch = Itch::new(net.clone(), &home);
    let done = run(&itch, TOBU, "gb").unwrap();
    assert_eq!(done.file, "downloads/tobutobugirl.gb");
    assert_eq!(done.system, "gb");
    assert_eq!(done.upload_id, 678889);
    let rom = std::fs::read(home.join(&done.file)).unwrap();
    assert_eq!(rom.len(), 256 * 64);
    // The real name was asked of the CDN with a one-byte request first.
    let log = net.log.lock().unwrap();
    assert!(log.iter().any(|r| r.url.starts_with("https://cdn.test/") && r.probe));
    // No partial files are left behind.
    let left: Vec<_> = std::fs::read_dir(home.join("downloads")).unwrap().flatten().map(|e| e.file_name()).collect();
    assert_eq!(left, vec![std::ffi::OsString::from("tobutobugirl.gb")]);
}

#[test]
fn zip_without_a_rom_is_no_file() {
    let home = temp_home("zip-none");
    let itch = Itch::new(tobu_site(fixture_bytes("sample-rom.zip")), &home);
    // Listed as NES, and the GB system switched off: nothing fits.
    let only_nes = |s: &str| s == "nes";
    let r = itch.download(TOBU, None, "nes", &only_nes, &AtomicBool::new(false), later(), &mut |_| {});
    assert_eq!(r.unwrap_err(), Error::NoFile);
}

#[test]
fn resumes_a_partial_download_of_the_same_file() {
    let home = temp_home("resume");
    let net = Fake::site();
    std::fs::create_dir_all(home.join("downloads")).unwrap();
    std::fs::write(home.join("downloads/.3100619.part"), b"GBC ROM").unwrap();
    std::fs::write(home.join("downloads/.3100619.etag"), "\"etag-1\"").unwrap();
    let itch = Itch::new(net.clone(), &home);
    let done = run(&itch, OPOSSUM, "gb").unwrap();
    assert_eq!(std::fs::read(home.join(done.file)).unwrap(), b"GBC ROM BYTES");
    let log = net.log.lock().unwrap();
    let get = log.iter().find(|r| r.url.starts_with(CDN)).unwrap();
    assert_eq!(get.range_from, Some(7));
    assert!(!home.join("downloads/.3100619.etag").exists());
}

#[test]
fn a_changed_file_starts_over() {
    let home = temp_home("restart");
    let net = Fake::site();
    std::fs::create_dir_all(home.join("downloads")).unwrap();
    std::fs::write(home.join("downloads/.3100619.part"), b"OLD VER").unwrap();
    std::fs::write(home.join("downloads/.3100619.etag"), "\"etag-0\"").unwrap();
    let itch = Itch::new(net.clone(), &home);
    let done = run(&itch, OPOSSUM, "gb").unwrap();
    assert_eq!(std::fs::read(home.join(done.file)).unwrap(), b"GBC ROM BYTES");
    let ranges: Vec<_> = net.log.lock().unwrap().iter().filter(|r| r.url.starts_with(CDN)).map(|r| r.range_from).collect();
    assert_eq!(ranges, vec![Some(7), Some(0)]);
}

#[test]
fn paid_games_are_refused_with_the_sites_words() {
    let home = temp_home("paid");
    let itch = Itch::new(Fake::site(), &home);
    let r = run(&itch, "https://2think.itch.io/glory-hunters", "gb");
    assert_eq!(r.unwrap_err(), Error::NotFree("you must buy this game to download".into()));
}

#[test]
fn files_over_the_launchers_limit_are_refused() {
    let home = temp_home("big");
    let net = Arc::new(Fake::default());
    net.route(Method::Post, &format!("{OPOSSUM}/download_url"), fixture_bytes("download_url-opossum-country.json"));
    net.route(Method::Get, &format!("{OPOSSUM}/download/"), fixture_bytes("download-opossum-country.html"));
    net.route(Method::Post, &format!("{OPOSSUM}/file/3100619"), fixture_bytes("file-opossum-country.json"));
    net.file("https://itchio-mirror.", vec![0u8; 64 * 1024 * 1024 + 1], "Opossum Country.gbc", "\"x\"");
    let itch = Itch::new(net, &home);
    assert_eq!(run(&itch, OPOSSUM, "gb").unwrap_err(), Error::TooLarge);
}

#[test]
fn a_cancelled_download_keeps_its_part() {
    let home = temp_home("cancel");
    let itch = Itch::new(Fake::site(), &home);
    let r = itch.download(OPOSSUM, None, "gb", &all, &AtomicBool::new(true), later(), &mut |_| {});
    assert_eq!(r.unwrap_err(), Error::Cancelled);
    assert!(home.join("downloads/.3100619.part").exists());
}

#[test]
fn a_download_past_its_deadline_stops_and_resumes_later() {
    let home = temp_home("deadline");
    let itch = Itch::new(Fake::site(), &home);
    let r = itch.download(OPOSSUM, None, "gb", &all, &AtomicBool::new(false), Instant::now(), &mut |_| {});
    assert_eq!(r.unwrap_err(), Error::TooSlow);
    assert!(home.join("downloads/.3100619.part").exists(), "kept for the next press");
    // The next press, with a fresh budget, finishes it.
    let done = run(&itch, OPOSSUM, "gb").unwrap();
    assert_eq!(std::fs::read(home.join(done.file)).unwrap(), b"GBC ROM BYTES");
}
