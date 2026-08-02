//! Criterion benches for the matcher hot path.
//!
//! These are designed to isolate matcher work from the file walker and
//! scanner. They construct in-memory `ScanResults` / `GemEntry` inputs
//! representative of a realistic Rails-shaped codebase:
//!
//! * multiple `require` families sharing a top segment (`active_support/*`,
//!   `active_record/*`, `action_controller/*`, …),
//! * module names with top-segment collisions (`Rails::…`, `ActiveSupport::…`,
//!   `ActiveRecord::…`, `Aws::S3::…`, `Aws::SQS::…`), and
//! * gems whose `require_paths` and `module_names` fan out over the same
//!   families, so per-pattern lookups hit crowded buckets.
//!
//! Two axes are covered:
//!   1. gem count: 200 and 1000.
//!   2. `rematch` / index-reuse case: build the shared `MatchIndexes` once
//!      and run initial match + a subset rematch pass; compare against the
//!      status-quo path that rebuilds the indexes for the rematch.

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
        // Exact top-level require, hit by every gem whose require_paths include it.
        requires
            .entry((*family).to_string())
            .or_default()
            .insert(format!("app/{family}.rb"));
        // Sub-requires that share the family's top "/" segment; these all land
        // in the same prefix_map bucket and stress the sub-require prefix scan.
        for i in 0..sub_requires_per_family {
            let key = format!("{family}/module_{i}");
            requires
                .entry(key)
                .or_default()
                .insert(format!("app/{family}/mod_{i}.rb"));
        }
    }

    // Plenty of intermediate names that share a prefix with real module names
    // (`Aws::S30`, `Rails::A123`, …) to make sure the sorted-bucket break/skip
    // logic is exercised, not just a happy path.
    for top in MODULE_TOPS {
        modules
            .entry((*top).to_string())
            .or_default()
            .insert(format!("app/{top}.rb"));
        for i in 0..modules_per_top {
            let name = format!("{top}::Child{i}");
            modules
                .entry(name)
                .or_default()
                .insert(format!("app/{top}/child_{i}.rb"));
        }
        // Intermediate lookalikes that sort *between* an exact match and its
        // `::` descendants (e.g. `Aws::S30` sorts before `Aws::S3::Client`
        // because '0' < ':').
        for i in 0..(modules_per_top / 4).max(4) {
            let name = format!("{top}::S{i}");
            modules
                .entry(name)
                .or_default()
                .insert(format!("app/{top}/s_{i}.rb"));
            let name2 = format!("{top}::S{i}::Client");
            modules
                .entry(name2)
                .or_default()
                .insert(format!("app/{top}/s_{i}/client.rb"));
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

        // Each gem's require_paths span 3 sub-requires in the same family to
        // make sure the sub-require prefix scan is invoked repeatedly.
        let require_paths = vec![
            family.to_string(),
            format!("{family}/module_{}", i % 32),
            format!("{family}/module_{}", (i * 7) % 32),
        ];

        // Half the gems get module_names populated; the other half stay empty
        // so they show up in the "unresolved" rematch set — matching the real
        // pipeline where lazy introspection later fills them in.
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

fn assign_unresolved_module_names(gems: &mut [GemEntry]) {
    let tops = MODULE_TOPS.len();
    for (i, gem) in gems.iter_mut().enumerate() {
        if gem.module_names.is_empty() {
            let top = MODULE_TOPS[i % tops];
            gem.module_names = vec![
                top.to_string(),
                format!("{top}::Child{}", i % 16),
                format!("{top}::S{}", i % 4),
            ];
        }
    }
}

fn bench_match(c: &mut Criterion) {
    let scan_results = build_scan_results(48, 96);

    let mut group = c.benchmark_group("matcher");
    group.sample_size(30);
    group.measurement_time(Duration::from_secs(6));

    for &gem_count in &[200usize, 1000] {
        let gems = build_gems(gem_count);

        // Fresh MatchIndexes build (isolates index construction).
        group.bench_with_input(
            BenchmarkId::new("build_indexes", gem_count),
            &gem_count,
            |b, _| {
                b.iter(|| {
                    let idx = matcher::MatchIndexes::build(&scan_results);
                    criterion::black_box(&idx);
                });
            },
        );

        // Initial full match (rebuilds indexes internally — status-quo path).
        group.bench_with_input(
            BenchmarkId::new("initial_full", gem_count),
            &gem_count,
            |b, _| {
                b.iter(|| {
                    let out = matcher::match_gem_usage(&gems, &scan_results);
                    criterion::black_box(out);
                });
            },
        );

        // Initial full match reusing a prebuilt MatchIndexes (isolates the
        // matching work from index construction).
        group.bench_with_input(
            BenchmarkId::new("initial_full_reused_indexes", gem_count),
            &gem_count,
            |b, _| {
                let indexes = matcher::MatchIndexes::build(&scan_results);
                let all: Vec<usize> = (0..gems.len()).collect();
                b.iter(|| {
                    let out = matcher::match_gem_subset_with_indexes(&gems, &all, &indexes);
                    criterion::black_box(out);
                });
            },
        );

        // Rematch scenario: initial pass + unresolved rematch.
        //
        // "no_reuse" rebuilds MatchIndexes for the rematch (status quo before
        // this PR). "reuse" builds MatchIndexes once and shares it across
        // both passes (the optimization we want to measure).
        let mut gems_with_modules = gems.clone();
        assign_unresolved_module_names(&mut gems_with_modules);
        let unresolved: Vec<usize> = gems
            .iter()
            .enumerate()
            .filter(|(_, g)| g.module_names.is_empty())
            .map(|(i, _)| i)
            .collect();

        group.bench_with_input(
            BenchmarkId::new("initial_plus_rematch_no_reuse", gem_count),
            &gem_count,
            |b, _| {
                b.iter(|| {
                    let a = matcher::match_gem_usage(&gems, &scan_results);
                    let r =
                        matcher::match_gem_subset(&gems_with_modules, &unresolved, &scan_results);
                    criterion::black_box((a, r));
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("initial_plus_rematch_reuse", gem_count),
            &gem_count,
            |b, _| {
                let all: Vec<usize> = (0..gems.len()).collect();
                b.iter(|| {
                    let indexes = matcher::MatchIndexes::build(&scan_results);
                    let a = matcher::match_gem_subset_with_indexes(&gems, &all, &indexes);
                    let r = matcher::match_gem_subset_with_indexes(
                        &gems_with_modules,
                        &unresolved,
                        &indexes,
                    );
                    criterion::black_box((a, r));
                });
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_match);
criterion_main!(benches);
