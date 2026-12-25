//! Independent pieces of work on several cores.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// At most this many threads: a build host runs other work beside this.
const THREADS: usize = 8;
/// As much stack as the main thread has: parsing a file recurses as deep as its nesting.
const STACK: usize = 8 << 20;

/// `work` of each of `items`, in their order, on as many threads as there are cores, at most [`THREADS`].
pub fn map<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = cores.min(THREADS).min(items.len()).max(1);
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let pieces = || loop {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(at) else { break };
                let result = work(item);
                done.lock()
                    .expect("another piece panicked")
                    .push((at, result));
            };
            let thread = std::thread::Builder::new().stack_size(STACK);
            thread
                .spawn_scoped(scope, pieces)
                .expect("starting a thread");
        }
    });
    let mut done = done.into_inner().expect("a piece panicked");
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_result_stands_at_its_items_place() {
        let items: Vec<u64> = (0..500).collect();
        // The first pieces take longest, so they end behind later ones.
        let slow = |n: &u64| {
            std::thread::sleep(std::time::Duration::from_micros(500 - n));
            n * n
        };
        let squares: Vec<u64> = items.iter().map(|n| n * n).collect();
        assert_eq!(map(&items, slow), squares);
        assert_eq!(map(&[] as &[u64], slow), Vec::<u64>::new());
    }
}
