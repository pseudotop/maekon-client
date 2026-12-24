//! Databases opened by many threads as the first SQLite use of the process.
//!
//! This file holds one test because an earlier connection in the same process hides the problem.

use std::sync::Barrier;
use std::thread;

use maekon_storage::encryption::EncryptionKey;
use maekon_storage::sqlite::SqliteStorage;

const THREADS: usize = 8;

#[test]
fn encrypted_databases_open_from_many_threads_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let key = EncryptionKey::from_bytes([7; 32]);
    let start = Barrier::new(THREADS);

    thread::scope(|scope| {
        let opening: Vec<_> = (0..THREADS)
            .map(|index| {
                let path = dir.path().join(format!("{index}.db"));
                let (key, start) = (&key, &start);
                scope.spawn(move || {
                    start.wait();
                    SqliteStorage::open(&path, 30, Some(key)).map(drop)
                })
            })
            .collect();
        for thread in opening {
            thread.join().unwrap().unwrap();
        }
    });
}
