//! Splitting whole-document work over a few short-lived threads.
//!
//! Only opening a note, switching views and resizing measure every line. On a
//! small note one thread is done before a second one has started, so callers
//! say how much work makes a thread worth it and small notes never spawn any.

use std::sync::{Mutex, OnceLock};

/// More threads than this hardly help (memory is the limit by then) and take
/// cores from the rest of the system.
const MAX_THREADS: usize = 8;

/// How many threads to use for `units` of work when each thread should get at
/// least `per_thread`. At least 1.
pub fn threads_for(units: usize, per_thread: usize) -> usize {
    // Asking the system reads files on Linux, so ask once.
    static CORES: OnceLock<usize> = OnceLock::new();
    let wanted = units / per_thread.max(1);
    if wanted < 2 {
        return 1;
    }
    let cores =
        *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |cores| cores.get()));
    wanted.min(cores).min(MAX_THREADS)
}

/// Runs `work` on every item, on up to `threads` threads counting this one,
/// and returns the results in the order of the items. Idle threads take the
/// next item, so uneven items still share out evenly.
///
/// A thread the system refuses to start is done without.
pub fn map_ordered<T: Send, R: Send>(
    items: Vec<T>,
    threads: usize,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let threads = threads.min(items.len());
    if threads < 2 {
        return items.into_iter().map(work).collect();
    }
    let count = items.len();
    let queue = Mutex::new(items.into_iter().enumerate());
    let take = || {
        queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .next()
    };
    let run = || {
        let mut done = Vec::new();
        while let Some((ix, item)) = take() {
            done.push((ix, work(item)));
        }
        done
    };
    let mut done = Vec::with_capacity(count);
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .name("litemark-measure".into())
                    .spawn_scoped(scope, run)
                    .ok()
            })
            .collect();
        done.extend(run());
        for helper in helpers {
            match helper.join() {
                Ok(part) => done.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    done.sort_unstable_by_key(|(ix, _)| *ix);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_work_stays_on_one_thread() {
        assert_eq!(threads_for(0, 100), 1);
        assert_eq!(threads_for(199, 100), 1);
        assert_eq!(
            threads_for(usize::MAX, 0).max(1),
            threads_for(usize::MAX, 1)
        );
        assert!(threads_for(usize::MAX, 1) <= MAX_THREADS);
    }

    #[test]
    fn results_keep_the_order_of_the_items() {
        for threads in [0, 1, 2, 3, 8, 64] {
            for count in [0usize, 1, 2, 7, 500] {
                let got = map_ordered((0..count).collect(), threads, |i| {
                    if i % 5 == 0 {
                        std::thread::yield_now();
                    }
                    i * 3
                });
                let want: Vec<usize> = (0..count).map(|i| i * 3).collect();
                assert_eq!(got, want, "{count} items on {threads} threads");
            }
        }
    }
}
