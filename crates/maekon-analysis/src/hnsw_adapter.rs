//! HNSW-based approximate nearest neighbor adapter.
//!
//! Wraps the `usearch` crate (C++ FFI) behind `spawn_blocking` to keep the
//! async executor responsive. Persistence uses atomic rename to avoid
//! half-written files on crash.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::ports::ann_index::AnnIndex;
use usearch::{Index, IndexOptions, MetricKind, ScalarKind};

use crate::error::AnalysisError;

// Compile-time proof that usearch::Index is Send + Sync.
fn _assert_send_sync() {
    fn _check<T: Send + Sync>() {}
    _check::<Index>();
}

/// Shared HNSW index and bookkeeping state updated atomically inside blocking FFI tasks.
struct HnswInner {
    /// Underlying usearch C++ index.
    index: Index,
    /// Dirty flag — set on mutation, cleared on save or load.
    dirty: AtomicBool,
    /// Cached size counter — kept in sync with the C++ index inside blocking tasks
    /// so caller cancellation after FFI completion cannot leave stale bookkeeping.
    cached_size: AtomicUsize,
}

/// HNSW vector index adapter backed by usearch.
///
/// All FFI calls are dispatched via `tokio::task::spawn_blocking` so that the
/// C++ work does not block the async runtime.
pub struct HnswAdapter {
    /// Shared index + bookkeeping state cloned into `spawn_blocking` closures.
    inner: Arc<HnswInner>,
    /// File path for save/load persistence.
    data_path: PathBuf,
}

impl HnswAdapter {
    /// Create a new HNSW index.
    ///
    /// - `dimensions`: number of vector dimensions
    /// - `data_path`: file path used by `save()` / `load()`
    ///
    /// The index is configured for cosine similarity with I8 scalar
    /// quantization, connectivity 16, and an initial capacity of 50 000.
    pub fn new(dimensions: usize, data_path: PathBuf) -> Result<Self, AnalysisError> {
        let options = IndexOptions {
            dimensions,
            metric: MetricKind::Cos,
            quantization: ScalarKind::I8,
            connectivity: 16,
            expansion_add: 128,
            expansion_search: 64,
            multi: false,
        };
        let index = Index::new(&options)
            .map_err(|e| AnalysisError::VectorIndex(format!("HNSW index creation failed: {e}")))?;
        index
            .reserve(50_000)
            .map_err(|e| AnalysisError::VectorIndex(format!("HNSW reserve failed: {e}")))?;
        Ok(Self {
            inner: Arc::new(HnswInner {
                index,
                dirty: AtomicBool::new(false),
                cached_size: AtomicUsize::new(0),
            }),
            data_path,
        })
    }
}

#[async_trait]
impl AnnIndex for HnswAdapter {
    async fn add(&self, key: u64, vector: &[f32]) -> Result<(), CoreError> {
        let inner = Arc::clone(&self.inner);
        let vec = vector.to_vec();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            // Capacity check + potential growth
            let size = inner.index.size();
            let cap = inner.index.capacity();
            if cap > 0 && size > cap * 80 / 100 {
                let new_cap = cap * 2;
                inner
                    .index
                    .reserve(new_cap)
                    .map_err(|e| CoreError::Analysis {
                        code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                        message: format!("HNSW reserve (grow) failed: {e}"),
                    })?;
                tracing::debug!(
                    old_cap = cap,
                    new_cap = new_cap,
                    "HNSW index capacity doubled"
                );
            }
            inner
                .index
                .add(key, &vec)
                .map_err(|e| CoreError::Analysis {
                    code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                    message: format!("HNSW add failed: {e}"),
                })?;
            inner
                .cached_size
                .store(inner.index.size(), Ordering::Release);
            inner.dirty.store(true, Ordering::Release);
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("HNSW add task join failed: {e}"),
        })?
    }

    async fn search(&self, query: &[f32], k: usize) -> Result<Vec<(u64, f32)>, CoreError> {
        let inner = Arc::clone(&self.inner);
        let q = query.to_vec();
        tokio::task::spawn_blocking(move || {
            let matches = inner.index.search(&q, k).map_err(|e| CoreError::Analysis {
                code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                message: format!("HNSW search failed: {e}"),
            })?;
            Ok(matches
                .keys
                .into_iter()
                .zip(matches.distances)
                .collect::<Vec<_>>())
        })
        .await
        .map_err(|e| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("HNSW search task join failed: {e}"),
        })?
    }

    async fn remove(&self, key: u64) -> Result<(), CoreError> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            inner.index.remove(key).map_err(|e| CoreError::Analysis {
                code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                message: format!("HNSW remove failed: {e}"),
            })?;
            inner
                .cached_size
                .store(inner.index.size(), Ordering::Release);
            inner.dirty.store(true, Ordering::Release);
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("HNSW remove task join failed: {e}"),
        })?
    }

    /// Persist the HNSW index to disk using atomic rename (.tmp → final).
    ///
    /// **Thread safety note:** `usearch::Index::save()` is not documented as
    /// safe during concurrent `search()` or `add()` calls. In practice, saves
    /// are scheduled every 60s from the aggregation loop, making conflicts
    /// unlikely. If `save_to_buffer()` becomes available in the usearch Rust
    /// API, migrate to it for guaranteed thread safety.
    async fn save(&self) -> Result<(), CoreError> {
        if !self.inner.dirty.load(Ordering::Acquire) {
            return Ok(());
        }
        let inner = Arc::clone(&self.inner);
        let path = self.data_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            // Write to a .tmp sibling, then atomic rename.
            let tmp_path = path.with_extension("usearch.tmp");
            let tmp_str = tmp_path.to_str().ok_or_else(|| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: "Non-UTF-8 HNSW data path".into(),
            })?;
            inner.index.save(tmp_str).map_err(|e| CoreError::Analysis {
                code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                message: format!("HNSW save failed: {e}"),
            })?;
            std::fs::rename(&tmp_path, &path).map_err(|e| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: format!("HNSW atomic rename failed: {e}"),
            })?;
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("HNSW save task join failed: {e}"),
        })??;
        self.inner.dirty.store(false, Ordering::Release);
        Ok(())
    }

    async fn load(&self) -> Result<(), CoreError> {
        let inner = Arc::clone(&self.inner);
        let path = self.data_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let path_str = path.to_str().ok_or_else(|| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: "Non-UTF-8 HNSW data path".into(),
            })?;
            inner
                .index
                .load(path_str)
                .map_err(|e| CoreError::Analysis {
                    code: maekon_core::error_codes::ProviderCode::AnalysisFailed,
                    message: format!("HNSW load failed: {e}"),
                })?;
            inner
                .cached_size
                .store(inner.index.size(), Ordering::Release);
            inner.dirty.store(false, Ordering::Release);
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Internal {
            code: maekon_core::error_codes::InternalCode::Generic,
            message: format!("HNSW load task join failed: {e}"),
        })?
    }

    fn len(&self) -> usize {
        self.inner.cached_size.load(Ordering::Acquire)
    }

    fn capacity(&self) -> usize {
        self.inner.index.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_adapter(dims: usize) -> (HnswAdapter, TempDir) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("test_index.usearch");
        let adapter = HnswAdapter::new(dims, path).unwrap();
        (adapter, dir)
    }

    #[tokio::test]
    async fn test_add_search_round_trip() {
        let (adapter, _dir) = make_adapter(4);
        adapter.add(1, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
        adapter.add(2, &[0.0, 1.0, 0.0, 0.0]).await.unwrap();
        adapter.add(3, &[1.0, 1.0, 0.0, 0.0]).await.unwrap();

        let results = adapter.search(&[1.0, 0.0, 0.0, 0.0], 2).await.unwrap();
        assert_eq!(results.len(), 2);
        // Nearest neighbor to [1,0,0,0] should be key 1 (exact match, distance ~0).
        assert_eq!(results[0].0, 1);
        assert!(results[0].1 < 0.01, "distance should be near-zero");
    }

    #[tokio::test]
    async fn test_remove() {
        let (adapter, _dir) = make_adapter(4);
        adapter.add(10, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
        adapter.add(20, &[0.0, 1.0, 0.0, 0.0]).await.unwrap();
        assert_eq!(adapter.len(), 2);

        adapter.remove(10).await.unwrap();
        // After removal the vector is lazily tombstoned — size may or may not
        // decrement depending on usearch internals, but a search for the exact
        // vector should no longer return key 10 as the top result if another
        // vector is present.
        let results = adapter.search(&[0.0, 1.0, 0.0, 0.0], 1).await.unwrap();
        assert_eq!(results[0].0, 20);
    }

    #[tokio::test]
    async fn test_save_load_persistence() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("persist.usearch");

        // Create and populate an index.
        {
            let adapter = HnswAdapter::new(4, path.clone()).unwrap();
            adapter.add(1, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
            adapter.add(2, &[0.0, 1.0, 0.0, 0.0]).await.unwrap();
            adapter.save().await.unwrap();
        }

        // Verify the file exists.
        assert!(path.exists(), "persisted file should exist");

        // Load into a fresh index and verify.
        {
            let adapter = HnswAdapter::new(4, path).unwrap();
            adapter.load().await.unwrap();
            assert!(adapter.len() >= 2);

            let results = adapter.search(&[1.0, 0.0, 0.0, 0.0], 1).await.unwrap();
            assert_eq!(results[0].0, 1);
        }
    }

    #[tokio::test]
    async fn test_is_empty_and_len() {
        let (adapter, _dir) = make_adapter(4);
        assert!(adapter.is_empty());
        assert_eq!(adapter.len(), 0);

        adapter.add(1, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
        assert!(!adapter.is_empty());
        assert_eq!(adapter.len(), 1);
    }

    #[tokio::test]
    async fn test_capacity_growth() {
        // Create an index with very small initial capacity to trigger growth.
        // usearch rounds capacity up internally (e.g. 10 → 64), so we need to
        // fill enough vectors to exceed 80 % of the *actual* capacity.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("grow.usearch");
        let options = IndexOptions {
            dimensions: 4,
            metric: MetricKind::Cos,
            quantization: ScalarKind::I8,
            connectivity: 16,
            expansion_add: 128,
            expansion_search: 64,
            multi: false,
        };
        let index = Index::new(&options).unwrap();
        index.reserve(10).unwrap();
        let adapter = HnswAdapter {
            inner: Arc::new(HnswInner {
                index,
                dirty: AtomicBool::new(false),
                cached_size: AtomicUsize::new(0),
            }),
            data_path: path,
        };

        let initial_cap = adapter.capacity();
        assert!(
            initial_cap >= 10,
            "initial capacity must reflect reserved slots: initial={initial_cap}"
        );
        // Determine how many vectors we need to exceed the 80 % threshold.
        let fill_target = initial_cap * 80 / 100 + 2;

        for i in 0..fill_target as u64 {
            adapter.add(i, &[i as f32, 0.0, 0.0, 0.0]).await.unwrap();
        }

        let grown_cap = adapter.capacity();
        assert!(
            grown_cap >= initial_cap * 2,
            "capacity should have at least doubled: initial={initial_cap}, filled={fill_target}, after={grown_cap}"
        );
    }

    #[tokio::test]
    async fn test_save_skips_when_not_dirty() {
        let (adapter, _dir) = make_adapter(4);
        // save() on a clean index should be a no-op (no file created).
        adapter.save().await.unwrap();
        assert!(
            !adapter.data_path.exists(),
            "no file should be written when index is clean"
        );
    }

    fn run_with_single_blocking_worker<F>(test_fn: F)
    where
        F: std::future::Future<Output = ()>,
    {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .expect("single-blocking-worker runtime should build");
        rt.block_on(async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), test_fn)
                .await
                .expect("cancellation test timed out");
        });
    }

    async fn queue_drop_and_drain_detached<Fut, T>(make_future: impl FnOnce() -> Fut)
    where
        Fut: std::future::Future<Output = T>,
    {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let blocker = tokio::task::spawn_blocking(move || {
            let _ = entered_tx.send(());
            release_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("blocker release timed out");
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), entered_rx)
            .await
            .expect("blocker entry timed out")
            .expect("blocker dropped entered_tx");

        tokio::select! {
            biased;
            _ = make_future() => {
                panic!("target future unexpectedly completed while single blocking worker was occupied");
            }
            () = std::future::ready(()) => {}
        }

        release_tx
            .send(())
            .expect("blocker should still be waiting");
        blocker.await.expect("blocker task should join cleanly");

        // On max_blocking_threads(1), a subsequent blocking task runs strictly after the detached task finishes.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(|| {}),
        )
        .await
        .expect("detached blocking drain timed out")
        .expect("drain task should join cleanly");
    }

    #[test]
    fn test_cancelled_add_retains_bookkeeping_and_persists_on_save() {
        run_with_single_blocking_worker(async {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("cancel_add.usearch");
            let adapter = HnswAdapter::new(4, path.clone()).unwrap();
            assert_eq!(adapter.len(), 0);
            assert!(!adapter.inner.dirty.load(Ordering::Acquire));

            let vec17 = [1.0_f32, 0.0, 0.0, 0.0];
            queue_drop_and_drain_detached(|| adapter.add(17, &vec17)).await;

            // Positive control: prove the detached blocking worker actually mutated the underlying index.
            assert_eq!(
                adapter.inner.index.size(),
                1,
                "detached add worker must have inserted key 17 into the underlying index"
            );
            assert!(
                adapter.inner.index.contains(17),
                "underlying index must contain key 17 after detached worker completion"
            );

            // Bookkeeping must match the completed detached mutation.
            assert_eq!(adapter.len(), 1, "cached len() must reflect detached add");
            assert!(
                adapter.inner.dirty.load(Ordering::Acquire),
                "dirty flag must be true after detached add"
            );

            adapter.save().await.unwrap();
            assert!(
                path.exists(),
                "save() must persist the index after detached add"
            );

            let reopened = HnswAdapter::new(4, path).unwrap();
            reopened.load().await.unwrap();
            assert_eq!(reopened.len(), 1);
            let hits = reopened.search(&vec17, 1).await.unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].0, 17);
        });
    }

    #[test]
    fn test_cancelled_remove_retains_bookkeeping_and_persists_on_save() {
        run_with_single_blocking_worker(async {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("cancel_remove.usearch");
            let adapter = HnswAdapter::new(4, path.clone()).unwrap();
            adapter.add(10, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
            adapter.add(20, &[0.0, 1.0, 0.0, 0.0]).await.unwrap();
            adapter.save().await.unwrap();
            assert_eq!(adapter.len(), 2);
            assert!(!adapter.inner.dirty.load(Ordering::Acquire));

            queue_drop_and_drain_detached(|| adapter.remove(10)).await;

            // Positive control: prove the detached worker actually removed key 10 while retaining sentinel key 20.
            let underlying_size = adapter.inner.index.size();
            assert!(
                !adapter.inner.index.contains(10),
                "underlying index must no longer contain removed key 10"
            );
            assert!(
                adapter.inner.index.contains(20),
                "underlying index must still contain sentinel key 20"
            );

            // Bookkeeping must match the completed detached removal.
            assert_eq!(
                adapter.len(),
                underlying_size,
                "cached len() must match underlying size after detached remove"
            );
            assert!(
                adapter.inner.dirty.load(Ordering::Acquire),
                "dirty flag must be true after detached remove"
            );

            adapter.save().await.unwrap();
            let reopened = HnswAdapter::new(4, path).unwrap();
            reopened.load().await.unwrap();
            assert!(
                !reopened.inner.index.contains(10),
                "reopened index must not retain removed key 10"
            );
            assert!(
                reopened.inner.index.contains(20),
                "reopened index must retain sentinel key 20"
            );
            let hits = reopened.search(&[0.0, 1.0, 0.0, 0.0], 2).await.unwrap();
            assert_eq!(hits.iter().map(|(k, _)| *k).collect::<Vec<_>>(), vec![20]);
        });
    }

    #[test]
    fn test_cancelled_load_updates_len_and_clears_dirty_keeping_fixture_intact() {
        run_with_single_blocking_worker(async {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("cancel_load.usearch");

            // Persist a fixture containing two known keys (1 and 2).
            {
                let seed = HnswAdapter::new(4, path.clone()).unwrap();
                seed.add(1, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
                seed.add(2, &[0.0, 1.0, 0.0, 0.0]).await.unwrap();
                seed.save().await.unwrap();
            }
            let fixture_bytes_before = std::fs::read(&path).unwrap();

            // Separate in-memory adapter with one unsaved different key (99), so len()==1 and dirty==true.
            let adapter = HnswAdapter::new(4, path.clone()).unwrap();
            adapter.add(99, &[0.0, 0.0, 1.0, 0.0]).await.unwrap();
            assert_eq!(adapter.len(), 1);
            assert!(adapter.inner.dirty.load(Ordering::Acquire));

            queue_drop_and_drain_detached(|| adapter.load()).await;

            // Positive control: prove the detached load replaced the in-memory index with the two persisted keys.
            assert_eq!(
                adapter.inner.index.size(),
                2,
                "detached load worker must have loaded the two persisted keys"
            );
            assert!(adapter.inner.index.contains(1));
            assert!(adapter.inner.index.contains(2));
            assert!(!adapter.inner.index.contains(99));

            // Bookkeeping must reflect the completed load (len()==2, dirty==false).
            assert_eq!(adapter.len(), 2, "cached len() must reflect detached load");
            assert!(
                !adapter.inner.dirty.load(Ordering::Acquire),
                "dirty flag must be cleared after successful detached load"
            );

            // Subsequent save() must be a clean no-op, leaving the saved fixture bytes intact.
            adapter.save().await.unwrap();
            let fixture_bytes_after = std::fs::read(&path).unwrap();
            assert_eq!(fixture_bytes_after, fixture_bytes_before);
        });
    }

    #[tokio::test]
    async fn test_failed_load_preserves_existing_bookkeeping_and_propagates_error() {
        let dir = TempDir::new().unwrap();
        let missing_path = dir.path().join("does_not_exist.usearch");
        let adapter = HnswAdapter::new(4, missing_path).unwrap();
        adapter.add(7, &[1.0, 0.0, 0.0, 0.0]).await.unwrap();
        assert_eq!(adapter.len(), 1);
        assert!(adapter.inner.dirty.load(Ordering::Acquire));

        let err = adapter
            .load()
            .await
            .expect_err("loading missing file must fail");
        assert!(matches!(err, CoreError::Analysis { .. }));
        assert_eq!(
            adapter.len(),
            1,
            "failed load must not clobber cached len()"
        );
        assert!(
            adapter.inner.dirty.load(Ordering::Acquire),
            "failed load must not clear dirty flag of unsaved state"
        );
    }

    #[tokio::test]
    async fn test_failed_add_dimension_mismatch_preserves_bookkeeping_and_propagates_error() {
        let (adapter, _dir) = make_adapter(4);
        assert_eq!(adapter.len(), 0);
        assert!(!adapter.inner.dirty.load(Ordering::Acquire));

        // Passing a 2-D slice to a 4-D index must fail in FFI without mutating len() or dirty.
        let err = adapter
            .add(42, &[1.0, 0.0])
            .await
            .expect_err("dimension mismatch add must fail");
        assert!(matches!(err, CoreError::Analysis { .. }));
        assert_eq!(adapter.len(), 0, "failed add must leave cached len() at 0");
        assert!(
            !adapter.inner.dirty.load(Ordering::Acquire),
            "failed add must leave dirty flag false"
        );
    }
}
