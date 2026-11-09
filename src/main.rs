//! The app process: stdin lines and task results go into one channel, the
//! app answers with lines on stdout. Tasks run on their own threads.

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use archr_itchio::app::App;
use archr_itchio::http::Net;
use archr_itchio::itch::Itch;
use archr_itchio::tasks::Done;

enum Input {
    Line(String),
    Done(Done),
    Eof,
}

fn main() {
    let home = std::env::var_os("ARCHR_MODULE_DATA").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let Some(home) = home else {
        eprintln!("itchio: no HOME");
        std::process::exit(1);
    };
    let settings = std::env::var_os("ARCHR_MODULE_SETTINGS")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let itch = Itch::new(Arc::new(Net::new()), &home);
    itch.cache().prune();
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Input>();
    let stdin_tx = tx.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if stdin_tx.send(Input::Line(line)).is_err() {
                return;
            }
        }
        let _ = stdin_tx.send(Input::Eof);
    });
    let mut app = App::new(itch.clone(), &settings);
    let mut stdout = std::io::stdout().lock();
    while let Ok(input) = rx.recv() {
        match input {
            Input::Line(line) if !line.trim().is_empty() => app.handle_line(&line),
            Input::Line(_) => {}
            Input::Done(done) => app.handle_done(done),
            Input::Eof => break,
        }
        for msg in app.out.drain(..) {
            if writeln!(stdout, "{msg}").is_err() {
                std::process::exit(0);
            }
        }
        let _ = stdout.flush();
        for task in app.tasks.drain(..) {
            let (itch, cancel, tx) = (itch.clone(), cancel.clone(), tx.clone());
            std::thread::spawn(move || {
                task.run(&itch, &cancel, &mut |done| {
                    let _ = tx.send(Input::Done(done));
                })
            });
        }
        if app.finished {
            break;
        }
    }
    // Downloads stop here; their partial files resume next time.
    cancel.store(true, Ordering::Relaxed);
    let _ = stdout.flush();
    std::process::exit(0);
}
