use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::file_index::FxMap;

const CACHE_VERSION: u32 = 17; // Entries refer to names by their position.
const CACHE_FILE: &str = ".unused_gems_cache";
// Fixed-width little-endian ints, matching the bincode 1.x format the version header check relies on.
const BINCODE_CONFIG: bincode::config::Configuration<
    bincode::config::LittleEndian,
    bincode::config::Fixint,
    bincode::config::NoLimit,
> = bincode::config::legacy();

#[derive(Serialize, Deserialize)]
pub(crate) struct CacheEntry {
    #[serde(skip)]
    visited: AtomicBool,
    mtime_secs: u64,
    mtime_nanos: u32,
    size: u64,
    #[cfg(not(unix))]
    content_fingerprint: u64,
    /// Positions of required paths and constants in `FileCache::names`.
    requires: Box<[u32]>,
    modules: Box<[u32]>,
    pub(crate) bundler_groups: Vec<String>,
    pub(crate) bundler_require_all: bool,
    pub(crate) rails: Vec<crate::types::RailsFact>,
}

/// Scan result for one file, produced by the walker on a cache miss and
/// applied to the cache afterwards.
#[derive(Debug, Clone)]
pub struct CacheUpdate {
    #[cfg(not(unix))]
    pub content_fingerprint: u64,
    pub rel_path: String,
    pub mtime: SystemTime,
    pub size: u64,
    pub requires: Vec<String>,
    pub modules: Vec<Arc<str>>,
    pub bundler_groups: Vec<String>,
    pub bundler_require_all: bool,
    pub rails: Vec<crate::types::RailsFact>,
}

#[derive(Deserialize, Serialize)]
struct CacheFile<'a> {
    version: u32,
    #[serde(borrow)]
    names: Vec<&'a str>,
    entries: FxMap<String, CacheEntry>,
}

#[derive(Serialize)]
struct CacheFileRef<'a> {
    version: u32,
    names: Vec<&'a str>,
    entries: &'a FxMap<String, CacheEntry>,
}

#[derive(Default)]
pub struct FileCache {
    /// Every required path and constant in the project once. Entries refer to
    /// them by position.
    names: Vec<Arc<str>>,
    positions: FxMap<Arc<str>, u32>,
    entries: FxMap<String, CacheEntry>,
    walked: AtomicBool,
    dirty: bool,
    cache_path: std::path::PathBuf,
}

impl FileCache {
    pub fn load(dir: &Path) -> Self {
        let cache_path = dir.join(CACHE_FILE);
        let mut cache = FileCache::default();
        if let Ok(data) = std::fs::read(&cache_path) {
            // Check the fixed-width bincode header before decoding changed entry layouts.
            if data.starts_with(&CACHE_VERSION.to_le_bytes()) {
                match bincode::serde::borrow_decode_from_slice::<CacheFile, _>(
                    &data,
                    BINCODE_CONFIG,
                ) {
                    Ok((file, _)) => {
                        cache.names = file.names.into_iter().map(Arc::from).collect();
                        cache.entries = file.entries;
                    }
                    Err(err) => {
                        eprintln!("Warning: cannot decode {}: {err}", cache_path.display())
                    }
                }
            }
        }
        cache.cache_path = cache_path;
        cache
    }

    pub fn disabled() -> Self {
        FileCache::default()
    }

    pub(crate) fn requires<'a>(
        &'a self,
        entry: &'a CacheEntry,
    ) -> impl Iterator<Item = &'a Arc<str>> {
        self.names_at(&entry.requires)
    }

    pub(crate) fn modules<'a>(
        &'a self,
        entry: &'a CacheEntry,
    ) -> impl Iterator<Item = &'a Arc<str>> {
        self.names_at(&entry.modules)
    }

    fn names_at<'a>(&'a self, positions: &'a [u32]) -> impl Iterator<Item = &'a Arc<str>> {
        let positions = positions.iter();
        positions.filter_map(|&position| self.names.get(position as usize))
    }

    fn position(&mut self, name: Arc<str>) -> u32 {
        let next = self.names.len() as u32;
        *self.positions.entry(name).or_insert_with_key(|name| {
            self.names.push(Arc::clone(name));
            next
        })
    }

    pub(crate) fn begin_walk(&self) {
        self.walked.store(true, Ordering::Relaxed);
    }

    fn get(&self, rel_path: &str, mtime: SystemTime, size: u64) -> Option<&CacheEntry> {
        let entry = self.entries.get(rel_path)?;
        let duration = mtime.duration_since(SystemTime::UNIX_EPOCH).ok()?;
        let mtime_secs = duration.as_secs();
        let mtime_nanos = duration.subsec_nanos();
        if entry.mtime_secs == mtime_secs && entry.mtime_nanos == mtime_nanos && entry.size == size
        {
            Some(entry)
        } else {
            None
        }
    }

    /// The walk shares immutable entries. Only the per-entry visit bit changes.
    pub(crate) fn lookup(
        &self,
        rel_path: &str,
        mtime: SystemTime,
        size: u64,
        #[cfg(not(unix))] fingerprint: u64,
    ) -> Option<&CacheEntry> {
        let entry = self.get(rel_path, mtime, size)?;
        #[cfg(not(unix))]
        if entry.content_fingerprint != fingerprint {
            return None;
        }
        entry.visited.store(true, Ordering::Relaxed);
        Some(entry)
    }

    /// Insert/update a cache entry.
    pub fn put(&mut self, update: CacheUpdate) {
        let duration = update
            .mtime
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let mtime_secs = duration.as_secs();
        let mtime_nanos = duration.subsec_nanos();
        if self.positions.is_empty() {
            let names = self.names.iter().cloned();
            self.positions = names.zip(0..).collect();
        }
        let requires = update.requires.iter().map(|path| Arc::from(&**path));
        let requires = requires.map(|path| self.position(path)).collect();
        let modules = update.modules.into_iter();
        let modules = modules.map(|name| self.position(name)).collect();
        self.entries.insert(
            update.rel_path,
            CacheEntry {
                visited: AtomicBool::new(true),
                mtime_secs,
                mtime_nanos,
                size: update.size,
                #[cfg(not(unix))]
                content_fingerprint: update.content_fingerprint,
                requires,
                modules,
                bundler_groups: update.bundler_groups,
                bundler_require_all: update.bundler_require_all,
                rails: update.rails,
            },
        );
        self.dirty = true;
    }

    /// Write cache to disk if modified, dropping entries for files the walk did
    /// not visit. The file is written to a temporary sibling and renamed into
    /// place so readers never observe a partially written cache.
    pub fn save(&mut self) {
        if self.cache_path.as_os_str().is_empty() {
            return;
        }
        if *self.walked.get_mut() {
            let before = self.entries.len();
            self.entries
                .retain(|_, entry| std::mem::take(entry.visited.get_mut()));
            self.dirty |= self.entries.len() != before;
            *self.walked.get_mut() = false;
        }
        if !self.dirty {
            return;
        }
        self.drop_unused_names();
        let cf = CacheFileRef {
            version: CACHE_VERSION,
            names: self.names.iter().map(|name| &**name).collect(),
            entries: &self.entries,
        };
        for attempt in 0..100 {
            let name = if attempt == 0 {
                format!("{CACHE_FILE}.{}.tmp", std::process::id())
            } else {
                format!("{CACHE_FILE}.{}.{attempt}.tmp", std::process::id())
            };
            let tmp_path = self.cache_path.with_file_name(name);
            let file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
            {
                Ok(file) => file,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    eprintln!(
                        "Failed to create cache temp file {}: {err}",
                        tmp_path.display()
                    );
                    return;
                }
            };
            let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
            let written = bincode::serde::encode_into_std_write(&cf, &mut writer, BINCODE_CONFIG)
                .map_err(std::io::Error::other)
                .and_then(|_| writer.flush());
            drop(writer);
            let written = written.and_then(|()| std::fs::rename(&tmp_path, &self.cache_path));
            // Cache writes are best-effort (e.g. read-only checkouts).
            if let Err(err) = written {
                eprintln!("Failed to save cache {}: {err}", self.cache_path.display());
                if let Err(err) = std::fs::remove_file(&tmp_path) {
                    eprintln!(
                        "Failed to remove cache temp file {}: {err}",
                        tmp_path.display()
                    );
                }
            } else {
                self.dirty = false;
            }
            return;
        }
        eprintln!(
            "Failed to save cache {}: exhausted temp file name retries",
            self.cache_path.display()
        );
    }

    /// Names that only changed or deleted files referenced would pile up.
    fn drop_unused_names(&mut self) {
        const UNUSED: u32 = u32::MAX;
        let mut positions = vec![UNUSED; self.names.len()];
        let mut names = Vec::with_capacity(self.names.len());
        let entries = self.entries.values_mut();
        for position in entries.flat_map(|e| e.requires.iter_mut().chain(&mut e.modules)) {
            let Some(new) = positions.get_mut(*position as usize) else {
                continue;
            };
            if *new == UNUSED {
                *new = names.len() as u32;
                names.push(Arc::clone(&self.names[*position as usize]));
            }
            *position = *new;
        }
        self.names = names;
        self.positions.clear();
    }

    pub fn is_enabled(&self) -> bool {
        !self.cache_path.as_os_str().is_empty()
    }
}

pub(crate) fn cache_timestamp(metadata: &std::fs::Metadata) -> SystemTime {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let secs = metadata.ctime().max(0) as u64;
        let nanos = metadata.ctime_nsec().clamp(0, 999_999_999) as u32;
        SystemTime::UNIX_EPOCH + Duration::new(secs, nanos)
    }

    #[cfg(not(unix))]
    {
        metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

#[cfg(not(unix))]
pub(crate) fn content_fingerprint(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    bytes.iter().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RailsFact;
    use std::time::{Duration, SystemTime};

    fn update(rel_path: &str, mtime: SystemTime, size: u64) -> CacheUpdate {
        CacheUpdate {
            #[cfg(not(unix))]
            content_fingerprint: 0,
            rel_path: rel_path.to_string(),
            mtime,
            size,
            requires: Vec::new(),
            modules: Vec::new(),
            bundler_groups: Vec::new(),
            bundler_require_all: false,
            rails: Vec::new(),
        }
    }

    #[test]
    fn disabled_cache() {
        let cache = FileCache::disabled();
        assert!(!cache.is_enabled());
        let mtime = SystemTime::now();
        assert!(cache.get("file.rb", mtime, 100).is_none());
    }

    fn modules<'a>(cache: &'a FileCache, entry: &'a CacheEntry) -> Vec<&'a str> {
        cache.modules(entry).map(|name| &**name).collect()
    }

    fn requires<'a>(cache: &'a FileCache, entry: &'a CacheEntry) -> Vec<&'a str> {
        cache.requires(entry).map(|path| &**path).collect()
    }

    #[test]
    fn put_and_get() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        assert!(cache.is_enabled());

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put(CacheUpdate {
            requires: vec!["foo".to_string()],
            modules: vec!["Foo".into()],
            bundler_groups: vec!["default".to_string()],
            rails: vec![RailsFact::StorageService("amazon".to_string())],
            ..update("app/foo.rb", mtime, 42)
        });

        let entry = cache.get("app/foo.rb", mtime, 42);
        assert!(entry.is_some());
        let entry = entry.unwrap();
        assert_eq!(requires(&cache, entry), ["foo"]);
        assert_eq!(modules(&cache, entry), ["Foo"]);
        assert_eq!(entry.bundler_groups, vec!["default"]);
        assert!(!entry.bundler_require_all);
        assert_eq!(
            entry.rails,
            [RailsFact::StorageService("amazon".to_string())]
        );
    }

    #[test]
    fn cache_miss_different_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put(update("f.rb", mtime, 42));

        let other_mtime = mtime + Duration::from_secs(1);
        assert!(cache.get("f.rb", other_mtime, 42).is_none());
    }

    #[test]
    fn cache_miss_different_size() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        cache.put(update("f.rb", mtime, 42));

        assert!(cache.get("f.rb", mtime, 99).is_none());
    }

    #[test]
    fn cache_miss_different_nanos() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        let mtime = SystemTime::UNIX_EPOCH + Duration::new(1000000, 1000);
        cache.put(update("f.rb", mtime, 42));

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
            cache.put(CacheUpdate {
                requires: vec!["bar".to_string()],
                modules: vec!["Bar".into()],
                bundler_require_all: true,
                ..update("app/bar.rb", mtime, 100)
            });
            cache.save();
        }

        let cache = FileCache::load(dir.path());
        let entry = cache.get("app/bar.rb", mtime, 100);
        assert!(entry.is_some());
        let entry = entry.unwrap();
        assert_eq!(requires(&cache, entry), ["bar"]);
        assert_eq!(modules(&cache, entry), ["Bar"]);
        assert!(entry.bundler_require_all);
    }

    #[test]
    fn version_mismatch_clears_cache() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);

        // Write a cache with a wrong version
        let cf = CacheFile {
            version: 999,
            names: vec![],
            entries: {
                let mut m = FxMap::default();
                m.insert(
                    "test.rb".to_string(),
                    CacheEntry {
                        visited: AtomicBool::new(false),
                        rails: Vec::new(),
                        mtime_secs: 1000000,
                        mtime_nanos: 0,
                        size: 10,
                        #[cfg(not(unix))]
                        content_fingerprint: 0,
                        requires: Box::default(),
                        modules: Box::default(),
                        bundler_groups: vec![],
                        bundler_require_all: false,
                    },
                );
                m
            },
        };
        let data = bincode::serde::encode_to_vec(&cf, BINCODE_CONFIG).unwrap();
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
        let mut cache = FileCache::disabled();
        cache.save(); // should not panic or write anything
    }

    #[test]
    fn save_prunes_entries_for_files_not_visited() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        {
            let mut cache = FileCache::load(dir.path());
            for (file, name) in [("deleted.rb", "Gone"), ("kept.rb", "Kept")] {
                cache.put(CacheUpdate {
                    modules: vec![name.into()],
                    ..update(file, mtime, 1)
                });
            }
            cache.save();
        }

        // A later walk only looks up kept.rb (deleted.rb no longer exists).
        let mut cache = FileCache::load(dir.path());
        cache.begin_walk();
        cache
            .lookup(
                "kept.rb",
                mtime,
                1,
                #[cfg(not(unix))]
                0,
            )
            .unwrap();
        cache.save();

        let cache = FileCache::load(dir.path());
        let kept = cache.get("kept.rb", mtime, 1).unwrap();
        assert_eq!(modules(&cache, kept), ["Kept"]);
        assert_eq!(cache.names.len(), 1);
        assert!(cache.get("deleted.rb", mtime, 1).is_none());
    }

    #[test]
    fn save_without_walk_does_not_prune() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        {
            let mut cache = FileCache::load(dir.path());
            cache.put(update("a.rb", mtime, 1));
            cache.save();
        }
        let mut cache = FileCache::load(dir.path());
        cache.put(update("b.rb", mtime, 1));
        cache.save();

        let cache = FileCache::load(dir.path());
        assert!(cache.get("a.rb", mtime, 1).is_some());
        assert!(cache.get("b.rb", mtime, 1).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn save_replaces_cache_file_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        let mut cache = FileCache::load(dir.path());
        cache.put(update("a.rb", mtime, 1));
        cache.save();

        // A hard link keeps pointing at the old inode only if the cache was
        // replaced via rename rather than truncated and rewritten in place.
        let snapshot = dir.path().join("snapshot");
        std::fs::hard_link(dir.path().join(CACHE_FILE), &snapshot).unwrap();
        let before = std::fs::read(&snapshot).unwrap();
        cache.put(update("b.rb", mtime, 2));
        cache.save();

        assert_eq!(std::fs::read(&snapshot).unwrap(), before);
        assert_ne!(std::fs::read(dir.path().join(CACHE_FILE)).unwrap(), before);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn unmodified_cache_save_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let mut cache = FileCache::load(dir.path());
        cache.save();
        // No cache file created since nothing was put
        assert!(!dir.path().join(CACHE_FILE).exists());
    }

    #[cfg(unix)]
    #[test]
    fn save_does_not_follow_temp_file_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"keep intact").unwrap();
        let tmp_path = dir
            .path()
            .join(format!("{CACHE_FILE}.{}.tmp", std::process::id()));
        std::os::unix::fs::symlink(&target, &tmp_path).unwrap();

        let mtime = SystemTime::UNIX_EPOCH + Duration::from_secs(1000000);
        let mut cache = FileCache::load(dir.path());
        cache.put(update("a.rb", mtime, 1));
        cache.save();

        assert_eq!(std::fs::read(&target).unwrap(), b"keep intact");
        assert_eq!(std::fs::read_link(&tmp_path).unwrap(), target);
        assert!(FileCache::load(dir.path()).get("a.rb", mtime, 1).is_some());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn save_cleans_up_temp_file_on_rename_failure() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(CACHE_FILE)).unwrap();
        let mut cache = FileCache::load(dir.path());
        cache.put(update("a.rb", SystemTime::UNIX_EPOCH, 1));
        cache.save();

        assert!(dir.path().join(CACHE_FILE).is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
