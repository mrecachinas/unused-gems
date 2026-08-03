//! Criterion bench for the matcher sorted-buckets candidate.
//!
//! This bench is added in a benchmark-only parent commit so it can be run
//! against the status-quo (unsorted buckets, linear-scan lookup) to save a
//! baseline, then re-run on the sorted-buckets optimization commit to
//! measure the delta with `--baseline`:
//!
//! ```
//! # on the parent (benchmark-only) commit:
//! cargo bench --bench matcher -- --save-baseline unsorted matcher/
//! # on the sorted-buckets commit:
//! cargo bench --bench matcher -- --baseline unsorted matcher/
//! ```
//!
//! Inputs are shaped to make the bucket lookup work meaningfully:
//!   * 12 require families, each contributing an exact top-level require
//!     plus ~48 sub-requires under the same top "/" segment. Every gem's
//!     `require_paths` land in the same family bucket, so the sub-require
//!     prefix scan iterates the full bucket in the unsorted status quo.
//!   * 12 module top segments (`Rails::…`, `Aws::…`, …), each with ~96
//!     direct children, so per-pattern module lookups touch every entry
//!     in the top-segment bucket.
//!   * Deliberate "intermediate lookalike" module names (`Aws::S3` alongside
//!     `Aws::S30`, `Aws::S30::Client`) that sort *between* an exact match
//!     and its `::` descendants — these keep the sorted variant honest by
//!     forcing it to `continue` past intermediates rather than break.
//!   * 200 and 1000 gems, with half getting `module_names` populated (the
//!     other half stay empty so they don't confound the module-lookup
//!     measurement).

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};

#[path = "../src/matcher.rs"]
mod matcher;
#[path = "../src/types.rs"]
mod types;

use types::{GemEntry, ScanResults};

const REQUIRE_FAMILIES: &[&str] = &[
    "active_support",
    "active_record",
    "action_controller",
    "action_view",
    "action_mailer",
    "action_cable",
    "active_job",
    "active_storage",
    "sidekiq",
    "rspec",
    "faraday",
    "aws_sdk",
];

const MODULE_TOPS: &[&str] = &[
    "Rails",
    "ActiveSupport",
    "ActiveRecord",
    "ActionController",
    "ActionView",
    "ActionMailer",
    "ActionCable",
    "ActiveJob",
    "ActiveStorage",
    "Sidekiq",
    "RSpec",
    "Faraday",
    "Aws",
];

fn build_scan_results(sub_requires_per_family: usize, modules_per_top: usize) -> ScanResults {
    let mut requires: HashMap<String, HashSet<String>> = HashMap::new();
    let mut modules: HashMap<String, HashSet<String>> = HashMap::new();

    for family in REQUIRE_FAMILIES {
        requires
            .entry((*family).to_string())
            .or_default()
            .insert(format!("app/{family}.rb"));
        for i in 0..sub_requires_per_family {
            requires
                .entry(format!("{family}/module_{i}"))
                .or_default()
                .insert(format!("app/{family}/mod_{i}.rb"));
        }
    }

    for top in MODULE_TOPS {
        modules
            .entry((*top).to_string())
            .or_default()
            .insert(format!("app/{top}.rb"));
        for i in 0..modules_per_top {
            modules
                .entry(format!("{top}::Child{i}"))
                .or_default()
                .insert(format!("app/{top}/child_{i}.rb"));
        }
        // Intermediate lookalikes that sort *between* an exact match and its
        // "::" descendants (e.g. `Aws::S30` sorts before `Aws::S3::Client`
        // because '0' < ':'). Ensures the sorted-bucket variant handles
        // this case correctly, not just a happy path.
        for i in 0..(modules_per_top / 4).max(4) {
            modules
                .entry(format!("{top}::S{i}"))
                .or_default()
                .insert(format!("app/{top}/s_{i}.rb"));
            modules
                .entry(format!("{top}::S{i}::Client"))
                .or_default()
                .insert(format!("app/{top}/s_{i}/client.rb"));
            modules
                .entry(format!("{top}::S{i}0"))
                .or_default()
                .insert(format!("app/{top}/s_{i}0.rb"));
        }
    }

    ScanResults {
        requires,
        modules,
        bundler_groups: HashSet::new(),
        bundler_require_all: true,
        script_files: Vec::new(),
    }
}

fn make_gem(name: &str, require_paths: Vec<String>, module_names: Vec<String>) -> GemEntry {
    GemEntry {
        name: name.to_string(),
        groups: vec!["default".to_string()],
        platforms: Vec::new(),
        require_paths,
        module_names,
        require_false: false,
        source: None,
    }
}

fn build_gems(count: usize) -> Vec<GemEntry> {
    let families = REQUIRE_FAMILIES.len();
    let tops = MODULE_TOPS.len();
    let mut gems = Vec::with_capacity(count);
    for i in 0..count {
        let family = REQUIRE_FAMILIES[i % families];
        let top = MODULE_TOPS[i % tops];
        let require_paths = vec![
            family.to_string(),
            format!("{family}/module_{}", i % 32),
            format!("{family}/module_{}", (i * 7) % 32),
        ];
        // Half the gems get module_names populated so per-pattern module
        // lookups actually run against crowded buckets. The other half stay
        // empty and are unused for this bench (kept for parity with
        // realistic gem shape).
        let module_names = if i % 2 == 0 {
            vec![
                top.to_string(),
                format!("{top}::Child{}", i % 16),
                format!("{top}::S{}", i % 4),
            ]
        } else {
            Vec::new()
        };
        gems.push(make_gem(
            &format!("bench-gem-{i}"),
            require_paths,
            module_names,
        ));
    }
    gems
}

fn bench_match(c: &mut Criterion) {
    let scan_results = build_scan_results(48, 96);

    let mut group = c.benchmark_group("matcher");
    group.sample_size(30);
    group.measurement_time(Duration::from_secs(6));

    for &gem_count in &[200usize, 1000] {
        let gems = build_gems(gem_count);

        // Full initial match. Under the status-quo build this pays the
        // linear-scan cost per pattern across the full family/top bucket.
        // Under the sorted-buckets optimization commit, the same call goes
        // through partition_point + prefix-guarded break/continue.
        group.bench_with_input(
            BenchmarkId::new("match_gem_usage", gem_count),
            &gem_count,
            |b, _| {
                b.iter(|| {
                    let out = matcher::match_gem_usage(&gems, &scan_results);
                    criterion::black_box(out);
                });
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_match);
criterion_main!(benches);
