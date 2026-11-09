//! Parsers over pages saved from itch.io and PortMaster on 2026-11-09.

use archr_itchio::download::{self, Candidate};
use archr_itchio::game::{self, Price};
use archr_itchio::{feed, ports};

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn feed_page() {
    let items = feed::parse(&fixture("feed-gb-studio-p1.xml")).unwrap();
    assert_eq!(items.len(), 36);
    let first = &items[0];
    assert_eq!(first.id, "objetdiscret/tai-fab-museum");
    assert_eq!(first.title, "Taiyaki Fabulous Museum of Fish");
    assert_eq!(first.summary, "Nonogram Exploration Adventure");
    assert_eq!(first.price_cents, 0);
    assert!(first.image.as_deref().unwrap().starts_with("https://img.itch.zone/"));
    let glory = items.iter().find(|i| i.id == "2think/glory-hunters").unwrap();
    assert_eq!(glory.price_cents, 500);
    assert_eq!(glory.currency, "USD");
    assert!(items.iter().all(|i| !i.title.contains('[')), "plainTitle has no [tags]");
}

#[test]
fn feed_titles_are_decoded() {
    let items = feed::parse(&fixture("feed-gb-studio-newest.xml")).unwrap();
    assert!(!items.is_empty());
    assert!(items.iter().all(|i| !i.title.contains("&#")));
    let pico = feed::parse(&fixture("feed-pico-8.xml")).unwrap();
    assert_eq!(pico.len(), 36);
}

#[test]
fn feed_rejects_error_pages() {
    assert!(feed::parse("<html><head><title>429 Too Many Requests</title></head></html>").is_err());
}

#[test]
fn game_name_your_own_price() {
    let g = game::parse(&fixture("game-tobutobugirl.html")).unwrap();
    assert_eq!(g.game_id, 78408);
    assert_eq!(g.title, "Tobu Tobu Girl");
    assert_eq!(g.author, "Tangram Games");
    assert_eq!(g.price, Price::PayWhatYouWant);
    assert!(g.price.downloadable());
    assert_eq!(g.genre.as_deref(), Some("Platformer"));
    assert_eq!(g.year, Some(2017));
    assert!(g.tags.contains(&"gameboy".to_string()));
    assert!(!g.adult && !g.is_adult() && !g.violent());
    assert!(g.screenshots.len() >= 4);
    assert!(g.screenshots[0].contains("347x500"));
    assert!(g.description.starts_with("An improved Game Boy Color-compatible version"));
    assert!(!g.description.contains('<'));
    assert!(g.csrf.is_some());
    assert!(g.cover.is_some());
    assert_eq!(g.files[0].0, "Game Boy rom (includes PDF manual, box art and sticker)");
    assert_eq!(g.files[0].1, "3.8 MB");
}

#[test]
fn game_horror_tags() {
    let g = game::parse(&fixture("game-opossum-country.html")).unwrap();
    assert_eq!(g.title, "Opossum Country");
    assert!(g.violent());
    assert!(!g.is_adult());
    assert_eq!(g.files, vec![("Opossum Country.gbc".to_string(), "512 kB".to_string())]);
}

#[test]
fn game_paid() {
    let g = game::parse(&fixture("game-glory-hunters.html")).unwrap();
    assert_eq!(g.price, Price::Paid("$5.00 USD".into()));
    assert!(!g.price.downloadable());
}

#[test]
fn game_adult_gate() {
    let g = game::parse(&fixture("game-adult-reduced.html")).unwrap();
    assert!(g.adult);
    assert!(g.is_adult());
    assert_eq!(g.title, "Redacted Game");
}

#[test]
fn game_page_that_is_not_a_game() {
    assert!(game::parse("<html><body>429 Too Many Requests</body></html>").is_err());
}

#[test]
fn download_url_answers() {
    let url = download::json_url(&fixture("download_url-tobutobugirl.json")).unwrap();
    assert!(url.starts_with("https://tangramgames.itch.io/tobutobugirl/download/"));
    assert_eq!(download::key_id(&url), Some(78408));
    assert_eq!(download::json_url(&fixture("download_url-paid.json")).unwrap_err(), "you must buy this game to download");
    let cdn = download::json_url(&fixture("file-opossum-country.json")).unwrap();
    assert!(cdn.contains("/upload2/game/850892/3100619"));
}

#[test]
fn download_page_with_named_rom() {
    let page = download::parse_page(&fixture("download-opossum-country.html")).unwrap();
    assert!(!page.csrf.is_empty());
    assert_eq!(page.uploads.len(), 1);
    assert_eq!(page.uploads[0].id, 3100619);
    assert_eq!(page.uploads[0].name, "Opossum Country.gbc");
    let c = download::candidates(&page.uploads, "gb", &|_| true);
    assert!(matches!(&c[..], [Candidate::Rom(u, s)] if u.id == 3100619 && s.id == "gbc"));
}

#[test]
fn download_page_with_unnamed_upload() {
    let page = download::parse_page(&fixture("download-tobutobugirl.html")).unwrap();
    assert_eq!(page.uploads.len(), 1);
    assert_eq!(page.uploads[0].id, 678889);
    assert!(page.uploads[0].size.unwrap() > 3_900_000);
    let c = download::candidates(&page.uploads, "gb", &|_| true);
    assert!(matches!(&c[..], [Candidate::Maybe(u)] if u.id == 678889));
}

#[test]
fn portmaster_catalog() {
    let list = ports::parse(&fixture("ports-slice.json")).unwrap();
    let names: Vec<&str> = list.iter().map(|p| p.name.as_str()).collect();
    // Steam-only, non-itch and not-ready-to-run entries are left out.
    assert_eq!(names, vec!["100liljumps.zip", "6feetunder.zip", "akeyspath.zip"]);
    let jumps = &list[0];
    assert_eq!(jumps.title, "100 Lil Jumps");
    assert_eq!(jumps.itch_id, "koliao/100-lil-jumps");
    assert_eq!(jumps.porters, vec!["tabreturn"]);
    assert_eq!(jumps.availability, "full");
    // The itch.io link found in the description instead of the store list.
    assert!(list[2].itch_url.contains(".itch.io/"));
}

#[test]
fn portmaster_skips_other_architectures() {
    let json = r#"{"ports":{"x.zip":{"attr":{"title":"X","rtr":true,"arch":["x86_64"],
        "store":[{"gameurl":"https://a.itch.io/x"}],"porter":null,"genres":null},"source":{}}}}"#;
    assert!(ports::parse(json).unwrap().is_empty());
    let any = json.replace(r#"["x86_64"]"#, "null");
    assert_eq!(ports::parse(&any).unwrap().len(), 1);
}

#[test]
fn description_controls_table_reads_as_lines() {
    let g = game::parse(&fixture("game-opossum-country.html")).unwrap();
    assert!(g.description.contains("Keyboard: Game Boy\nENTER: START\nZ: A\nX: B"), "{}", g.description);
    assert!(!g.description.contains("\n\n\n"));
    assert!(g.description.contains("Art & Game Design by Ben Jelter"));
}
