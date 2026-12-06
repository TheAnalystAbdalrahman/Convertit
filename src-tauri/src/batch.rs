//! Runs a batch of conversions (#19) with a bounded number at once.
//!
//! Items start in the order given, each as soon as one of at most `limit` workers is free,
//! so no more than `limit` engines ever run together. One item failing does not stop the
//! others; the caller decides what each item does and how it ends.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// The most conversions offered at once, whatever the processor count.
pub const MAX_AT_ONCE: usize = 8;

/// How many conversions may run at once: the default and the highest offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AtOnce {
    pub default: usize,
    pub max: usize,
}

impl AtOnce {
    /// FFmpeg's MP3 encoder keeps about one processor busy, so the default leaves half of
    /// them, and at least one, for the window and everything else.
    pub fn for_processors(processors: usize) -> Self {
        let max = processors.clamp(1, MAX_AT_ONCE);
        Self {
            default: (processors / 2).clamp(1, 4).min(max),
            max,
        }
    }

    pub fn here() -> Self {
        Self::for_processors(thread::available_parallelism().map_or(1, NonZeroUsize::get))
    }

    /// `requested`, kept within 1 and the highest offered.
    pub fn clamp(self, requested: usize) -> usize {
        requested.clamp(1, self.max)
    }
}

/// Runs `run(index)` once for each index below `count`, starting them in order on at most
/// `limit` threads at once (at least one). Returns when every item has run. The calling
/// thread is one of the workers, so the batch runs even if no other thread can start.
pub fn run_all(count: usize, limit: usize, run: impl Fn(usize) + Sync) {
    let next = AtomicUsize::new(0);
    let work = || {
        loop {
            let index = next.fetch_add(1, Ordering::SeqCst);
            if index >= count {
                break;
            }
            run(index);
        }
    };
    thread::scope(|scope| {
        for _ in 1..limit.max(1).min(count) {
            // A worker that cannot start only lowers how many run at once.
            let _ = thread::Builder::new()
                .name("convertit-batch-item".into())
                .spawn_scoped(scope, work);
        }
        work();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    /// Runs `count` items that each take a moment and returns the most that ran together
    /// and the order they started in.
    fn observe(count: usize, limit: usize) -> (usize, Vec<usize>) {
        let running = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        let started = Mutex::new(Vec::new());
        run_all(count, limit, |index| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            started.lock().unwrap().push(index);
            thread::sleep(Duration::from_millis(5));
            running.fetch_sub(1, Ordering::SeqCst);
        });
        (most.into_inner(), started.into_inner().unwrap())
    }

    #[test]
    fn no_more_than_the_limit_run_at_once_and_every_item_runs_once() {
        for (count, limit) in [(40, 3), (5, 8), (1, 4), (12, 1)] {
            let (most, mut started) = observe(count, limit);
            assert!(most <= limit, "{most} ran at once with a limit of {limit}");
            started.sort_unstable();
            assert_eq!(started, (0..count).collect::<Vec<_>>());
        }
    }

    #[test]
    fn one_at_a_time_runs_in_order_and_a_zero_limit_still_runs() {
        assert_eq!(observe(6, 1), (1, (0..6).collect()));
        assert_eq!(observe(3, 0), (1, vec![0, 1, 2]));
        assert_eq!(observe(0, 4), (0, vec![]));
    }

    #[test]
    fn a_failing_item_does_not_stop_the_rest() {
        let done = Mutex::new(Vec::new());
        run_all(10, 3, |index| {
            if index == 2 {
                // As a failed conversion would: it ends early, with nothing to show.
                return;
            }
            done.lock().unwrap().push(index);
        });
        let mut done = done.into_inner().unwrap();
        done.sort_unstable();
        assert_eq!(done, vec![0, 1, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn the_default_leaves_room_and_the_maximum_is_bounded() {
        assert_eq!(AtOnce::for_processors(1), AtOnce { default: 1, max: 1 });
        assert_eq!(AtOnce::for_processors(2), AtOnce { default: 1, max: 2 });
        assert_eq!(AtOnce::for_processors(8), AtOnce { default: 4, max: 8 });
        assert_eq!(AtOnce::for_processors(32), AtOnce { default: 4, max: 8 });
        let limits = AtOnce::for_processors(6);
        assert_eq!(
            (limits.clamp(0), limits.clamp(3), limits.clamp(99)),
            (1, 3, 6)
        );
    }
}
