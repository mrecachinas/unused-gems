//! Criterion bench for the matcher sorted-buckets candidate (v2).
//!
//! Models the two production phases of the matcher pipeline in main.rs:
//!
//! 1. **Initial full pass, require-only.** Every gem in `Gemfile.lock` is
//!    matched at least once here. At this point only gems whose module names
//!    were already known ahead of time (KNOWN_MODULE_NAMES, gemspec metadata)
//!    have `module_names` populated; the majority have `require_paths` only.
//!    `MatchIndexes` is built from scratch as part of this phase.
//!
//! 2. **Lazy rematch on the unresolved subset.** After the require-only pass,
//!    gems that are still not `Used` and had no `module_names` go through
//!    introspection (`resolve_module_names`), which fills in `module_names`.
//!    A second `match_gem_subset` runs against just this subset. Under
//!    status quo it rebuilds `MatchIndexes` from scratch again.
//!
//! Both phases include index build cost because that is what production
//! pays. This is the correction over the previous v1 harness, which measured
//! `match_gem_usage` as a single number and did not separate the require-
//! only initial pass from the module-heavy rematch subset.
//!
//! Realistic inputs:
//!   * 12 require families sharing a top "/" segment (`active_support/*`,
//!     `active_record/*`, `action_controller/*`, ...), ~48 sub-requires each.
//!   * 12 module top segments (`Rails::…`, `Aws::…`, `ActionController::…`,
//!     …) with ~96 direct children each plus intermediate lookalikes
//!     (`Aws::S3`, `Aws::S30`, `Aws::S3::Client`) that sort between an
//!     exact match and its `::` descendants — required to exercise the
//!     `continue`-past-intermediate path in the sorted variant.
//!   * 200 and 1000 total gems. In the initial-pass input, ~20% of gems
//!     have `module_names` pre-populated (mimicking known-table hits like
//!     `graphql`, `aws-sdk-*`); the rest have `require_paths` only.
//!   * Unresolved subset for the rematch phase is ~30% of the total (60
//!     for 200 gems, 300 for 1000). Every gem in the subset has
//!     `module_names` populated (as if introspection had already run).
//!
//! Filters:
//!   `matcher/initial_full_require_only/{200,1000}`
//!   `matcher/rematch_unresolved_subset/{200,1000}`

#![allow(dead_code)]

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

/// ScanResults shaped like a realistic Rails-scale codebase. The intermediate
/// lookalikes (`{top}::S{i}`, `{top}::S{i}0`, `{top}::S{i}::Client`) are
/// present specifically so that the sorted-bucket variant's `continue`-past-
/// intermediate branch is exercised — a `break` there would be a
/// correctness bug that a happy-path bench would not surface.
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

/// Gems as they arrive at the initial (require-only) pass. Every gem has
/// require_paths populated. Only ~20% have module_names pre-populated
/// (KNOWN_MODULE_NAMES / gemspec metadata style hits); the rest are empty
/// and will land in the "unresolved" set after this phase.
fn build_initial_pass_gems(count: usize) -> Vec<GemEntry> {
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
        let module_names = if i % 5 == 0 {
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

/// Gems as they arrive at the rematch phase — every gem in the subset has
/// `module_names` populated (introspection has already run) and the
/// require_paths are still there for good measure. This is the input the
/// sorted-bucket optimization is expected to benefit from most.
fn build_rematch_gems(count: usize) -> Vec<GemEntry> {
    let families = REQUIRE_FAMILIES.len();
    let tops = MODULE_TOPS.len();
    let mut gems = Vec::with_capacity(count);
    for i in 0..count {
        let family = REQUIRE_FAMILIES[i % families];
        let top = MODULE_TOPS[i % tops];
        gems.push(make_gem(
            &format!("bench-gem-{i}"),
            vec![family.to_string(), format!("{family}/module_{}", i % 32)],
            vec![
                top.to_string(),
                format!("{top}::Child{}", i % 16),
                format!("{top}::S{}", i % 4),
            ],
        ));
    }
    gems
}

fn bench_matcher(c: &mut Criterion) {
    let scan_results = build_scan_results(48, 96);

    let mut group = c.benchmark_group("matcher");
    group.sample_size(30);
    group.measurement_time(Duration::from_secs(6));

    for &total_gems in &[200usize, 1000] {
        // Phase A: initial full require-only pass. Every gem in
        // Gemfile.lock goes through this. Includes MatchIndexes build,
        // since production pays that cost as part of the phase.
        let initial_gems = build_initial_pass_gems(total_gems);
        group.bench_with_input(
            BenchmarkId::new("initial_full_require_only", total_gems),
            &total_gems,
            |b, _| {
                b.iter(|| {
                    let out = matcher::match_gem_usage(&initial_gems, &scan_results);
                    criterion::black_box(out);
                });
            },
        );

        // Phase B: lazy rematch on the ~30% unresolved subset, which by
        // this point has module_names populated by introspection. This
        // matches the `rematch_unresolved` step in main.rs and includes
        // the MatchIndexes rebuild that step currently pays.
        let subset_size = (total_gems * 3).div_ceil(10);
        let rematch_gems = build_rematch_gems(total_gems);
        let unresolved: Vec<usize> = (0..subset_size).collect();
        group.bench_with_input(
            BenchmarkId::new("rematch_unresolved_subset", total_gems),
            &total_gems,
            |b, _| {
                b.iter(|| {
                    let out = matcher::match_gem_subset(&rematch_gems, &unresolved, &scan_results);
                    criterion::black_box(out);
                });
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_matcher);
criterion_main!(benches);
