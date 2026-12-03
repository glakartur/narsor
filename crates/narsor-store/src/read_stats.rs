//! Counts of the file reads, file writes and lock waits of one piece of work.
//!
//! The server measures each owner request with these counts, so that the
//! warning of a slow request says where the time went: reading files,
//! waiting for a lock, or something else. The count is a scope on the
//! current thread: [`measure`] opens it, the read, write and lock helpers of
//! this crate fill it, and [`measure`] returns it. Outside a scope the
//! helpers count nothing, so code that nobody measures pays one
//! thread-local check per file.

use std::cell::RefCell;
use std::time::{Duration, Instant};

/// What a piece of work read, wrote and waited for.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IoStats {
    /// Files read and parsed.
    pub files_read: u64,
    /// Bytes of the files read.
    pub bytes_read: u64,
    /// Time spent reading and parsing files.
    pub read_time: Duration,
    /// Bytes written to files.
    pub bytes_written: u64,
    /// Time spent waiting for file locks.
    pub lock_wait: Duration,
}

impl IoStats {
    /// Adds the counts of `other` to these.
    pub fn add(&mut self, other: &IoStats) {
        self.files_read += other.files_read;
        self.bytes_read += other.bytes_read;
        self.read_time += other.read_time;
        self.bytes_written += other.bytes_written;
        self.lock_wait += other.lock_wait;
    }
}

thread_local! {
    static CURRENT: RefCell<Option<IoStats>> = const { RefCell::new(None) };
}

/// Runs `work` in a new scope on this thread and returns its result with
/// what it read, wrote and waited for. A scope opened inside another one
/// also adds its counts to the outer scope.
pub fn measure<T>(work: impl FnOnce() -> T) -> (T, IoStats) {
    /// Ends the scope, also when `work` panics: the outer scope comes back
    /// with the counts of this one added.
    struct Scope {
        outer: Option<IoStats>,
    }
    impl Drop for Scope {
        fn drop(&mut self) {
            CURRENT.with(|current| {
                let mut current = current.borrow_mut();
                let inner = current.take().unwrap_or_default();
                *current = self.outer.map(|mut outer| {
                    outer.add(&inner);
                    outer
                });
            });
        }
    }
    let scope = Scope {
        outer: CURRENT.with(|current| current.borrow_mut().replace(IoStats::default())),
    };
    let result = work();
    let inner = CURRENT.with(|current| current.borrow().unwrap_or_default());
    drop(scope);
    (result, inner)
}

fn record(change: impl FnOnce(&mut IoStats)) {
    CURRENT.with(|current| {
        if let Some(stats) = current.borrow_mut().as_mut() {
            change(stats);
        }
    });
}

/// Counts one file of `bytes` read since `started`.
pub(crate) fn record_read(bytes: usize, started: Instant) {
    record(|stats| {
        stats.files_read += 1;
        stats.bytes_read += bytes as u64;
        stats.read_time += started.elapsed();
    });
}

/// Counts `bytes` written to a file.
pub(crate) fn record_write(bytes: usize) {
    record(|stats| stats.bytes_written += bytes as u64);
}

/// Counts a lock wait that began at `started`.
pub(crate) fn record_lock_wait(started: Instant) {
    record(|stats| stats.lock_wait += started.elapsed());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atomic::{read_json, write_json_atomic};
    use crate::lock::FileLock;

    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("narsor-read-stats-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_scope_counts_the_files_and_bytes_it_reads_and_writes_and_nothing_outside_it() {
        let dir = temp_dir();
        let (small, large) = (dir.join("small.json"), dir.join("large.json"));
        write_json_atomic(&small, &vec![1u8; 10]).unwrap();
        write_json_atomic(&large, &"x".repeat(5000)).unwrap();
        let size = |path: &std::path::Path| std::fs::metadata(path).unwrap().len();
        let _: Vec<u8> = read_json(&small).unwrap();

        let ((), stats) = measure(|| {
            let _: Vec<u8> = read_json(&small).unwrap();
            let _: String = read_json(&large).unwrap();
            write_json_atomic(&small, &vec![2u8; 10]).unwrap();
        });

        assert_eq!(stats.files_read, 2);
        assert_eq!(stats.bytes_read, size(&small) + size(&large));
        assert_eq!(stats.bytes_written, size(&small));
        let ((), empty) = measure(|| {});
        assert_eq!(empty, IoStats::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_append_and_a_prefix_read_count_their_bytes() {
        use crate::atomic::{append_at, read_prefix};
        let dir = temp_dir();
        let file = dir.join("history.jsonl");
        std::fs::write(&file, b"").unwrap();

        let (len, stats) = measure(|| {
            let len = append_at(&file, 0, b"0123456789").unwrap();
            read_prefix(&file, 4).unwrap();
            len
        });

        assert_eq!(len, 10);
        assert_eq!(stats.bytes_written, 10);
        assert_eq!((stats.files_read, stats.bytes_read), (1, 4));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_inner_scope_also_counts_in_the_outer_one() {
        let dir = temp_dir();
        let file = dir.join("file.json");
        write_json_atomic(&file, &1u8).unwrap();

        let (inner, outer) = measure(|| {
            let _: u8 = read_json(&file).unwrap();
            measure(|| {
                let _: u8 = read_json(&file).unwrap();
            })
            .1
        });

        assert_eq!(inner.files_read, 1);
        assert_eq!(outer.files_read, 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_lock_wait_counts_the_time_until_the_lock_is_free() {
        let dir = temp_dir();
        let path = dir.join("task.lock");
        let held = FileLock::acquire(path.clone()).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(held);
        });

        let (lock, stats) = measure(|| FileLock::acquire(path).unwrap());

        drop(lock);
        release.join().unwrap();
        assert!(
            stats.lock_wait >= Duration::from_millis(100),
            "{:?}",
            stats.lock_wait
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
