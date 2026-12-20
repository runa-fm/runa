//! Cache for sharing of entries betweeen navigation changes.
//!
//! Caches an Arc slice of FileEntry and the sort_column needed
//! to share entry states between panes.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::core::{
    FileEntry,
    listing::{DirListOptions, SortConfig},
};
use crate::utils::text::StrBuffer;

/// Most listings kept.
const DIR_CACHE_CAP: usize = 100;

/// Max dir cached size
const DIR_CACHE_MAX_ENTRIES: usize = 200_000;

/// Number of invalidations remembered
const INVALIDATION_MEMORY: usize = 64;

#[derive(Clone, PartialEq, Eq, Hash)]
struct DirCacheKey {
    path: Arc<Path>,
    sort: SortConfig,
    list: DirListOptions,
}

impl DirCacheKey {
    fn new(path: &Path, sort: SortConfig, list_options: &DirListOptions) -> Self {
        Self {
            path: Arc::from(path),
            sort,
            list: list_options.clone(),
        }
    }
}

pub(crate) struct CachedDir {
    entries: Arc<[FileEntry]>,
    sort_column: Option<Arc<StrBuffer>>,
    read_at: Instant,
}

impl CachedDir {
    crate::getters! {
        entries: &Arc<[FileEntry]>,
        sort_column: &Option<Arc<StrBuffer>>,
        read_at: Instant,
    }
}

struct DirCacheInner {
    entries: HashMap<DirCacheKey, Arc<CachedDir>>,
    invalidated: VecDeque<(Arc<Path>, Instant)>,
}

impl DirCacheInner {
    fn is_invalidated(&self, path: &Path, read_at: Instant) -> bool {
        self.invalidated
            .iter()
            .any(|(p, at)| &**p == path && *at >= read_at)
    }

    /// Evicts the oldest listing until incoming fits.
    /// The incoming key must be removed by the caller.
    fn make_room(&mut self, incoming: usize) {
        loop {
            let mut count = 0;
            let mut total = incoming;
            let mut oldest: Option<(Instant, &DirCacheKey)> = None;

            for (k, v) in &self.entries {
                count += 1;
                total += v.entries.len();

                if oldest.is_none_or(|(at, _)| v.read_at < at) {
                    oldest = Some((v.read_at, k));
                }
            }

            if count < DIR_CACHE_CAP && total <= DIR_CACHE_MAX_ENTRIES {
                return;
            }

            let Some((_, evict)) = oldest else {
                return;
            };

            let evict = evict.clone();
            let Some(removed) = self.entries.remove(&evict) else {
                return;
            };

            // Counts after eviction. If one was enough, skip the rescan.
            if count - 1 < DIR_CACHE_CAP && total - removed.entries().len() <= DIR_CACHE_MAX_ENTRIES
            {
                return;
            }
        }
    }
}

pub(crate) struct DirCache {
    inner: Mutex<DirCacheInner>,
}

impl DirCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(DirCacheInner {
                entries: HashMap::with_capacity(DIR_CACHE_CAP),
                invalidated: VecDeque::with_capacity(INVALIDATION_MEMORY),
            }),
        }
    }

    pub(crate) fn get(
        &self,
        path: &Path,
        sort: SortConfig,
        list_options: &DirListOptions,
    ) -> Option<Arc<CachedDir>> {
        let key = DirCacheKey::new(path, sort, list_options);
        let inner = self.inner.lock().ok()?;
        inner.entries.get(&key).map(Arc::clone)
    }

    pub(crate) fn insert_if_newer(
        &self,
        path: &Path,
        sort: SortConfig,
        list_options: &DirListOptions,
        entries: Arc<[FileEntry]>,
        sort_column: Option<Arc<StrBuffer>>,
        read_at: Instant,
    ) {
        if entries.len() > DIR_CACHE_MAX_ENTRIES {
            return;
        }

        let Ok(mut inner) = self.inner.lock() else {
            return;
        };

        if inner.is_invalidated(path, read_at) {
            return;
        }

        let key = DirCacheKey::new(path, sort, list_options);
        if inner
            .entries
            .get(&key)
            .is_some_and(|existing| read_at < existing.read_at)
        {
            return;
        }

        inner.entries.remove(&key);
        inner.make_room(entries.len());
        inner.entries.insert(
            key,
            Arc::new(CachedDir {
                entries,
                sort_column,
                read_at,
            }),
        );
    }

    pub(crate) fn invalidate_path(&self, path: &Path) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };

        inner.invalidated.retain(|(p, _)| &**p != path);
        if inner.invalidated.len() >= INVALIDATION_MEMORY {
            inner.invalidated.pop_front();
        }

        inner
            .invalidated
            .push_back((Arc::from(path), Instant::now()));
        inner.entries.retain(|key, _| &*key.path != path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsString;
    use std::time::Duration;

    fn opts() -> DirListOptions {
        DirListOptions {
            dirs_first: true,
            show_hidden: false,
            show_symlink: false,
            show_system: false,
            case_insensitive: true,
        }
    }

    fn listing(len: usize) -> Arc<[FileEntry]> {
        (0..len)
            .map(|i| FileEntry::new(OsString::from(format!("f{i}")), 0, None))
            .collect()
    }

    #[test]
    fn listing_read_before_invalidation_is_not_cached() {
        let cache = DirCache::new();
        let path = Path::new("/runa/a");
        let read_at = Instant::now();

        cache.invalidate_path(path);
        cache.insert_if_newer(
            path,
            SortConfig::default(),
            &opts(),
            listing(1),
            None,
            read_at,
        );
        assert!(cache.get(path, SortConfig::default(), &opts()).is_none());

        let fresh = Instant::now() + Duration::from_millis(1);
        cache.insert_if_newer(
            path,
            SortConfig::default(),
            &opts(),
            listing(1),
            None,
            fresh,
        );
        assert!(cache.get(path, SortConfig::default(), &opts()).is_some());
    }

    #[test]
    fn total_entries_stay_under_the_cap() {
        let cache = DirCache::new();
        let per_dir = DIR_CACHE_MAX_ENTRIES / 3;
        let paths: Vec<_> = (0..5).map(|i| format!("/runa/{i}")).collect();

        for path in &paths {
            let path = Path::new(path);
            cache.insert_if_newer(
                path,
                SortConfig::default(),
                &opts(),
                listing(per_dir),
                None,
                Instant::now(),
            );
        }

        let total: usize = cache
            .inner
            .lock()
            .unwrap()
            .entries
            .values()
            .map(|e| e.entries.len())
            .sum();

        assert!(total <= DIR_CACHE_MAX_ENTRIES);
        let newest = Path::new(&paths[4]);
        assert!(cache.get(newest, SortConfig::default(), &opts()).is_some());
        assert!(
            cache
                .get(Path::new(&paths[0]), SortConfig::default(), &opts())
                .is_none()
        );
    }

    #[test]
    fn oversized_listing_is_not_cached() {
        let cache = DirCache::new();
        let path = Path::new("/runa/huge");
        let entries = listing(DIR_CACHE_MAX_ENTRIES + 1);
        cache.insert_if_newer(
            path,
            SortConfig::default(),
            &opts(),
            entries,
            None,
            Instant::now(),
        );
        assert!(cache.get(path, SortConfig::default(), &opts()).is_none());
    }

    #[test]
    fn listing_count_stays_under_the_cap() {
        let cache = DirCache::new();
        for i in 0..DIR_CACHE_CAP + 10 {
            let path = format!("/runa/{i}");
            cache.insert_if_newer(
                Path::new(&path),
                SortConfig::default(),
                &opts(),
                listing(1),
                None,
                Instant::now(),
            );
        }
        assert_eq!(cache.inner.lock().unwrap().entries.len(), DIR_CACHE_CAP);
    }
}
