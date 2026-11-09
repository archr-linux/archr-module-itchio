//! The app process: stdin lines and task results go into one channel, the
//! app answers with lines on stdout. Tasks run on a small worker pool; the
//! sandbox allows 32 threads in all.

use std::io::{BufRead, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use archr_itchio::app::App;
use archr_itchio::http::Net;
use archr_itchio::itch::Itch;
use archr_itchio::log;
use archr_itchio::pool::Pool;
use archr_itchio::tasks::Done;

/// Downloads, pages, lists and covers share these; the itch.io request
/// spacing makes more of them pointless.
const WORKERS: usize = 4;

enum Input {
    Line(String),
    Done(Done),
    Eof,
}

fn main() {
    // One line in the journal for any panic, with where it happened.
    std::panic::set_hook(Box::new(|info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown".into());
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        log!("panic in {thread} at {at}: {}", message.replace('\n', " "));
    }));

    let home = std::env::var_os("ARCHR_MODULE_DATA").or_else(|| std::env::var_os("HOME")).map(PathBuf::from);
    let Some(home) = home else {
        log!("no HOME");
        std::process::exit(1);
    };
    let settings = std::env::var_os("ARCHR_MODULE_SETTINGS")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(serde_json::Value::Null);
    let itch = Itch::new(Arc::new(Net::new()), &home);
    itch.cache().prune();
    let pool = match Pool::new(WORKERS) {
        Ok(pool) => pool,
        Err(e) => {
            log!("cannot start workers: {e}");
            std::process::exit(1);
        }
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Input>();
    let stdin_tx = tx.clone();
    let reader = std::thread::Builder::new().name("stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if stdin_tx.send(Input::Line(line)).is_err() {
                return;
            }
        }
        let _ = stdin_tx.send(Input::Eof);
    });
    if let Err(e) = reader {
        log!("cannot start the stdin reader: {e}");
        std::process::exit(1);
    }
    let mut app = App::new(itch.clone(), &settings);
    let live = app.live();
    let mut stdout = std::io::stdout().lock();
    while let Ok(input) = rx.recv() {
        // A bug in handling one message must not take the app down with it.
        let handled = catch_unwind(AssertUnwindSafe(|| match input {
            Input::Line(line) if !line.trim().is_empty() => app.handle_line(&line),
            Input::Line(_) => {}
            Input::Done(done) => app.handle_done(done),
            Input::Eof => app.finished = true,
        }));
        if handled.is_err() {
            log!("message dropped after a panic");
        }
        for msg in app.out.drain(..) {
            if writeln!(stdout, "{msg}").is_err() {
                std::process::exit(0);
            }
        }
        let _ = stdout.flush();
        for task in app.tasks.drain(..) {
            let (itch, cancel, live, tx) = (itch.clone(), cancel.clone(), live.clone(), tx.clone());
            pool.push(task.urgent(), move || {
                let failure = task.failure();
                let ran = catch_unwind(AssertUnwindSafe(|| {
                    task.run(&itch, &cancel, &live, &mut |done| {
                        let _ = tx.send(Input::Done(done));
                    })
                }));
                if let (Err(_), Some(done)) = (ran, failure) {
                    let _ = tx.send(Input::Done(done));
                }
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
