use std::collections::HashMap;
use std::path::Path;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

const CACHE_VERSION: u32 = 5; // bumped: refined Bundler.require splat semantics
const CACHE_FILE: &str = ".unused_gems_cache";

#[derive(Serialize, Deserialize)]
pub(crate) struct CacheEntry {
    mtime_secs: u64,
    mtime_nanos: u32,
    size: u64,
    pub(crate) requires: Vec<String>,
    pub(crate) modules: Vec<String>,
    pub(crate) bundler_groups: Vec<String>,
    pub(crate) bundler_require_all: bool,
}

#[derive(Deserialize, Serialize)]
struct CacheFile {
    version: u32,
    entries: HashMap<String, CacheEntry>,
}

#[derive(Serialize)]
struct CacheFileRef<'a> {
    version: u32,
    entries: &'a HashMap<String, CacheEntry>,
}

pub struct FileCache {
    /// Populated from disk in `load` and mutated only via `&mut self` (`put`).
    /// The scanner walk phase is a read-only user of this map (see
    /// `get_validated`) and only holds `&self` through an `Arc`. Cache updates
    /// discovered during the walk are collected out-of-band and applied by the
    /// caller after `Arc::try_unwrap` restores unique ownership, so no interior
    /// mutability is required.
    entries: HashMap<String, CacheEntry>,
    dirty: std::sync::atomic::AtomicBool,
    cache_path: std::path::PathBuf,
}

impl FileCache {
    pub fn load(dir: &Path) -> Self {
        let cache_path = dir.join(CACHE_FILE);
        let entries = if let Ok(data) = std::fs::read(&cache_path) {
            if let Ok(cf) = bincode::deserialize::<CacheFile>(&data) {
                if cf.version == CACHE_VERSION {
                    cf.entries
                } else {
                    HashMap::new()
                }
            } else {
                HashMap::new()
            }
        } else {
            HashMap::new()
        };
        FileCache {
            entries,
            dirty: std::sync::atomic::AtomicBool::new(false),
            cache_path,
        }
    }

    pub fn disabled() -> Self {
        FileCache {
            entries: HashMap::new(),
            dirty: std::sync::atomic::AtomicBool::new(false),
            cache_path: std::path::PathBuf::new(),
        }
    }

    /// Look up a cache entry by relative path and validate it against the
    /// on-disk mtime/size. Returns a borrowed `&CacheEntry` on a validated hit.
    ///
    /// This is the scanner hot path: it acquires no locks and performs no
    /// allocations. Callers copy out the fields they need directly from the
    /// borrowed entry.
    pub(crate) fn get_validated(
        &self,
        rel_path: &str,
        mtime: SystemTime,
        size: u64,
    ) -> Option<&CacheEntry> {
        let entry = self.entries.get(rel_path)?;
        let duration = mtime.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        if entry.mtime_secs == duration.as_secs()
            && entry.mtime_nanos == duration.subsec_nanos()
            && entry.size == size
        {
            Some(entry)
        } else {
            None
        }
    }

    /// Owning variant of `get_validated`. Kept for tests and any external
    /// reader that wants an owned copy; the scanner uses the borrowing form
    /// to avoid cloning the entry's `Vec<String>` fields.
    #[allow(dead_code)]
    pub fn get(&self, rel_path: &str, mtime: SystemTime, size: u64) -> Option<CacheEntry> {
        self.get_validated(rel_path, mtime, size)
            .map(|entry| CacheEntry {
                mtime_secs: entry.mtime_secs,
                mtime_nanos: entry.mtime_nanos,
                size: entry.size,
                requires: entry.requires.clone(),
                modules: entry.modules.clone(),
                bundler_groups: entry.bundler_groups.clone(),
                bundler_require_all: entry.bundler_require_all,
            })
    }

    /// Insert/update a cache entry.
    #[allow(clippy::too_many_arguments)]
    pub fn put(
        &mut self,
        rel_path: String,
        mtime: SystemTime,
        size: u64,
        requires: &[String],
        modules: Vec<String>,
        bundler_groups: &[String],
        bundler_require_all: bool,
    ) {
        let duration = mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mtime_secs = duration.as_secs();
        let mtime_nanos = duration.subsec_nanos();
        self.entries.insert(
            rel_path,
            CacheEntry {
                mtime_secs,
                mtime_nanos,
                size,
                requires: requires.to_vec(),
                modules,
                bundler_groups: bundler_groups.to_vec(),
                bundler_require_all,
            },
        );
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Write cache to disk if modified.
    pub fn save(&self) {
        if !self.dirty.load(std::sync::atomic::Ordering::Relaxed)
            || self.cache_path.as_os_str().is_empty()
        {
            return;
        }
        let cf = CacheFileRef {
            version: CACHE_VERSION,
            entries: &self.entries,
        };
        if let Ok(data) = bincode::serialize(&cf) {
            let _ = std::fs::write(&self.cache_path, data);
        }
    }

    pub fn is_enabled(&self) -> bool {
        !self.cache_path.as_os_str().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn disabled_cache() {
        let cache = FileCache::disabled();
        assert!(!cache.is_enabled());
        let mtime = SystemTime::now();
        assert!(cache.get("file.rb", mtime, 100).is_none());
    }

    #[test]
    fn put_and_get() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        assert!(cache.is_enabled());

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put(
            "app/foo.rb".to_string(),
            mtime,
            42,
            &["foo".to_string()],
            vec!["Foo".to_string()],
            &["default".to_string()],
            false,
        );

        let entry = cache.get("app/foo.rb", mtime, 42);
        assert!(entry.is_some());
        let entry = entry.unwrap();
        assert_eq!(entry.requires, vec!["foo"]);
        assert_eq!(entry.modules, vec!["Foo"]);
        assert_eq!(entry.bundler_groups, vec!["default"]);
        assert!(!entry.bundler_require_all);
    }

    #[test]
    fn cache_miss_different_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put("f.rb".to_string(), mtime, 42, &[], vec![], &[], false);

        let other_mtime = mtime + Duration::from_secs(1);
        assert!(cache.get("f.rb", other_mtime, 42).is_none());
    }

    #[test]
    fn cache_miss_different_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put("f.rb".to_string(), mtime, 42, &[], vec![], &[], false);

        assert!(cache.get("f.rb", mtime, 99).is_none());
    }

    #[test]
    fn cache_miss_different_nanos() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::new(1000000, 1000);
        cache.put("f.rb".to_string(), mtime, 42, &[], vec![], &[], false);

        // Use a difference >= 200ns to exceed Windows FILETIME 100ns granularity
        let other_mtime = SystemTime::UNIX_EPOCH + Duration::new(1000000, 1200);
        assert!(cache.get("f.rb", other_mtime, 42).is_none());
    }

    #[test]
    fn save_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);

        {
            let mut cache = FileCache::load(dir.path());
            cache.put(
                "app/bar.rb".to_string(),
                mtime,
                100,
                &["bar".to_string()],
                vec!["Bar".to_string()],
                &[],
                true,
            );
            cache.save();
        }

        let cache = FileCache::load(dir.path());
        let entry = cache.get("app/bar.rb", mtime, 100);
        assert!(entry.is_some());
        let entry = entry.unwrap();
        assert_eq!(entry.requires, vec!["bar"]);
        assert_eq!(entry.modules, vec!["Bar"]);
        assert!(entry.bundler_require_all);
    }

    #[test]
    fn version_mismatch_clears_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);

        // Write a cache with a wrong version
        let cf = CacheFile {
            version: 999,
            entries: {
                let mut m = HashMap::new();
                m.insert(
                    "test.rb".to_string(),
                    CacheEntry {
                        mtime_secs: 1000000,
                        mtime_nanos: 0,
                        size: 10,
                        requires: vec!["old".to_string()],
                        modules: vec![],
                        bundler_groups: vec![],
                        bundler_require_all: false,
                    },
                );
                m
            },
        };
        let data = bincode::serialize(&cf).unwrap();
        std::fs::write(dir.path().join(CACHE_FILE), data).unwrap();

        let cache = FileCache::load(dir.path());
        assert!(cache.get("test.rb", mtime, 10).is_none());
    }

    #[test]
    fn empty_cache_file_handled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CACHE_FILE), b"").unwrap();
        let cache = FileCache::load(dir.path());
        assert!(cache.is_enabled());
    }

    #[test]
    fn corrupted_cache_file_handled() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(CACHE_FILE), b"not valid bincode").unwrap();
        let cache = FileCache::load(dir.path());
        assert!(cache.is_enabled());
    }

    #[test]
    fn disabled_cache_save_is_noop() {
        let cache = FileCache::disabled();
        cache.save(); // should not panic or write anything
    }

    #[test]
    fn unmodified_cache_save_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let cache = FileCache::load(dir.path());
        cache.save();
        // No cache file created since nothing was put
        assert!(!dir.path().join(CACHE_FILE).exists());
    }
}
