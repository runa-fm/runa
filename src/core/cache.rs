//! Cache for sharing of entries betweeen navigation changes.
//!
//! Caches an Arc slice of FileEntry and the sort_column needed
//! to share entry states between panes.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use dashmap::{DashMap, mapref::entry::Entry};

use crate::core::{
    FileEntry,
    listing::{DirListOptions, SortConfig},
};
use crate::utils::text::StrBuffer;

/// Most listings kept.
const DIR_CACHE_CAP: usize = 30;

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

pub(crate) struct DirCache {
    inner: DashMap<DirCacheKey, Arc<CachedDir>>,
    invalidated: Mutex<VecDeque<(Arc<Path>, Instant)>>,
}

impl DirCache {
    pub(crate) fn new() -> Self {
        Self {
            inner: DashMap::new(),
            invalidated: Mutex::new(VecDeque::with_capacity(INVALIDATION_MEMORY)),
        }
    }

    pub(crate) fn get(
        &self,
        path: &Path,
        sort: SortConfig,
        list_options: &DirListOptions,
    ) -> Option<Arc<CachedDir>> {
        let key = DirCacheKey::new(path, sort, list_options);
        self.inner.get(&key).map(|v| Arc::clone(v.value()))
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

        let Ok(invalidated) = self.invalidated.lock() else {
            return;
        };
        if Self::is_invalidated(&invalidated, path, read_at) {
            return;
        }

        let key = DirCacheKey::new(path, sort, list_options);
        if self
            .inner
            .get(&key)
            .is_some_and(|existing| read_at < existing.read_at)
        {
            return;
        }

        self.make_room(&key, entries.len());

        let new_value = Arc::new(CachedDir {
            entries,
            sort_column,
            read_at,
        });
        match self.inner.entry(key) {
            Entry::Occupied(mut occ) => {
                if read_at >= occ.get().read_at {
                    occ.insert(new_value);
                }
            }
            Entry::Vacant(vac) => {
                vac.insert(new_value);
            }
        }
        drop(invalidated);
    }

    pub(crate) fn invalidate_path(&self, path: &Path) {
        let Ok(mut invalidated) = self.invalidated.lock() else {
            self.inner.retain(|key, _| &*key.path != path);
            return;
        };
        invalidated.retain(|(p, _)| &**p != path);
        if invalidated.len() >= INVALIDATION_MEMORY {
            invalidated.pop_front();
        }
        invalidated.push_back((Arc::from(path), Instant::now()));
        self.inner.retain(|key, _| &*key.path != path);
    }

    fn is_invalidated(
        invalidated: &VecDeque<(Arc<Path>, Instant)>,
        path: &Path,
        read_at: Instant,
    ) -> bool {
        invalidated
            .iter()
            .any(|(p, at)| &**p == path && *at >= read_at)
    }

    fn make_room(&self, key: &DirCacheKey, incoming: usize) {
        loop {
            let mut count = 0;
            let mut total = incoming;
            let mut oldest: Option<(Instant, DirCacheKey)> = None;

            for item in self.inner.iter().filter(|item| item.key() != key) {
                count += 1;
                total += item.value().entries.len();
                let read_at = item.value().read_at;
                if oldest.as_ref().is_none_or(|(at, _)| read_at < *at) {
                    oldest = Some((read_at, item.key().clone()));
                }
            }

            if count < DIR_CACHE_CAP && total <= DIR_CACHE_MAX_ENTRIES {
                return;
            }
            let Some((_, evict)) = oldest else {
                return;
            };
            self.inner.remove(&evict);
        }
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

        let total: usize = cache.inner.iter().map(|e| e.value().entries.len()).sum();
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
        assert_eq!(cache.inner.len(), DIR_CACHE_CAP);
    }
}
