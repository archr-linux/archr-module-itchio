//! One line per key step on stderr, which the launcher sends to the
//! journal (`journalctl -u 'archr-mod-itchio*'`). Never secrets, never
//! whole pages: URLs, counts, ids and error causes.

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("itchio: {}", format_args!($($arg)*))
    };
}
