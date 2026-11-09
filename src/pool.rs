//! A fixed set of worker threads with one queue. The app's sandbox allows
//! 32 tasks (threads) in all, so work never gets a thread of its own:
//! jobs wait in the queue instead. Urgent jobs (what the user just asked
//! for) go to the front; background ones (covers) to the back.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};

type Job = Box<dyn FnOnce() + Send>;

pub struct Pool {
    queue: Arc<(Mutex<VecDeque<Job>>, Condvar)>,
}

impl Pool {
    /// Starts up to `workers` threads; fewer if the system refuses more,
    /// at least one or an error.
    pub fn new(workers: usize) -> std::io::Result<Pool> {
        let queue: Arc<(Mutex<VecDeque<Job>>, Condvar)> = Arc::default();
        let mut started = 0;
        let mut last_error = None;
        for n in 0..workers {
            let q = queue.clone();
            match std::thread::Builder::new().name(format!("worker-{n}")).spawn(move || work(&q)) {
                Ok(_) => started += 1,
                Err(e) => last_error = Some(e),
            }
        }
        match (started, last_error) {
            (0, Some(e)) => Err(e),
            (_, e) => {
                if let Some(e) = e {
                    crate::log!("only {started} of {workers} workers: {e}");
                }
                Ok(Pool { queue })
            }
        }
    }

    pub fn push(&self, urgent: bool, job: impl FnOnce() + Send + 'static) {
        let (lock, ready) = &*self.queue;
        let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
        if urgent {
            q.push_front(Box::new(job));
        } else {
            q.push_back(Box::new(job));
        }
        ready.notify_one();
    }
}

fn work(queue: &(Mutex<VecDeque<Job>>, Condvar)) {
    let (lock, ready) = queue;
    loop {
        let job = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = q.pop_front() {
                    break job;
                }
                q = ready.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        // A job that panics (a page we did not expect) loses its own work
        // only; the panic hook has already logged it.
        let _ = catch_unwind(AssertUnwindSafe(job));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn many_jobs_few_threads_and_panics_survive() {
        let pool = Pool::new(3).unwrap();
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        for n in 0..60 {
            let (running, peak, tx) = (running.clone(), peak.clone(), tx.clone());
            pool.push(n % 2 == 0, move || {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(2));
                running.fetch_sub(1, Ordering::SeqCst);
                tx.send(()).unwrap();
                if n == 7 {
                    panic!("a bad page");
                }
            });
        }
        for _ in 0..60 {
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 3);
    }
}
