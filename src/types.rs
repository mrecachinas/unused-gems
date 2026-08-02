use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct GemEntry {
    pub name: String,
    pub groups: Vec<String>,
    pub platforms: Vec<String>,
    pub require_paths: Vec<String>,
    pub module_names: Vec<String>,
    pub require_false: bool,
    pub source: Option<GemSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GemSource {
    Path(PathBuf),
    Git(String),
}

#[derive(Debug, Clone, Default)]
pub struct FileResult {
    /// Interned repository-relative path. Shared as an `Arc<str>` so the
    /// aggregation step in `scan_source_tree` can populate the per-require and
    /// per-module inverted indexes with cheap refcount bumps instead of a
    /// fresh `String` allocation per (file × require) pair.
    pub rel_path: Arc<str>,
    pub requires: Vec<String>,
    pub bundler_groups: Vec<String>,
    pub bundler_require_all: bool,
}

#[derive(Debug, Default)]
pub struct ScanResults {
    /// require_path → set of files. Files are interned as `Arc<str>` so each
    /// file's rel path is heap-allocated at most once regardless of how many
    /// `require`/module hits point at it.
    pub requires: HashMap<String, HashSet<Arc<str>>>,
    /// module_name → set of files. Files are interned as `Arc<str>` (shared
    /// with `requires` and the per-thread module map produced by the walker).
    pub modules: HashMap<String, HashSet<Arc<str>>>,
    pub bundler_groups: HashSet<String>,
    pub bundler_require_all: bool,
    /// Script file contents collected during the walk: (rel_path, content_bytes)
    pub script_files: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GemStatus {
    Used,
    Unused,
    BundlerRequired,
    RequireFalse,
    Ignored,
    PlatformExcluded,
}

impl std::fmt::Display for GemStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GemStatus::Used => write!(f, "used"),
            GemStatus::Unused => write!(f, "unused"),
            GemStatus::BundlerRequired => write!(f, "bundler_required"),
            GemStatus::RequireFalse => write!(f, "require_false"),
            GemStatus::Ignored => write!(f, "ignored"),
            GemStatus::PlatformExcluded => write!(f, "platform_excluded"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Evidence {
    Require { path: String, file: String },
    Module { name: String, file: String },
    Script { file: String },
    BundlerRequire,
    DatabaseAdapter { adapter: String },
}

#[derive(Debug)]
pub struct GemResult {
    pub status: GemStatus,
    pub files: Vec<String>,
    pub evidence: Vec<Evidence>,
    pub gem: GemEntry,
}
