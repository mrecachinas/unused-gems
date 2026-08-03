//! Criterion bench for the matcher index-reuse candidate.
//!
//! This bench isolates the effect of reusing a single `MatchIndexes` across
//! the initial matching pass and the lazy rematch pass. It intentionally does
//! NOT change the internal bucket layout or lookup algorithm — buckets remain
//! unsorted and linearly scanned — so any measured delta is attributable to
//! avoiding a second `HashMap` build over `ScanResults.{requires,modules}`.
//!
//! Realistic inputs used:
//!   * ~12 require families sharing a top "/" segment (`active_support/*`,
//!     `active_record/*`, `action_controller/*`, ...), each with ~48 sub-
//!     requires, so gems whose `require_paths` land in the same bucket stress
//!     the prefix scan.
//!   * ~12 module top segments (`Rails::…`, `ActiveSupport::…`, `Aws::…`, …)
//!     each with ~96 direct children, so per-pattern module lookups hit
//!     crowded buckets.
//!   * 200 and 1000 gems, with half getting `module_names` populated and the
//!     other half left empty so they appear in the "unresolved" rematch set,
//!     matching the real pipeline where lazy introspection later fills them
//!     in.
//!
//! The head-to-head comparison is:
//!   * `initial_plus_rematch_no_reuse/{200,1000}` — status quo, indexes are
//!     rebuilt for the rematch pass.
//!   * `initial_plus_rematch_reuse/{200,1000}` — indexes built once, shared
//!     across both passes.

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
        let module_names = if i % 2 == 0 {
            vec![top.to_string(), format!("{top}::Child{}", i % 16)]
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
            gem.module_names = vec![top.to_string(), format!("{top}::Child{}", i % 16)];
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
        let mut gems_with_modules = gems.clone();
        assign_unresolved_module_names(&mut gems_with_modules);
        let unresolved: Vec<usize> = gems
            .iter()
            .enumerate()
            .filter(|(_, g)| g.module_names.is_empty())
            .map(|(i, _)| i)
            .collect();

        // Status-quo: initial pass rebuilds indexes, rematch pass rebuilds
        // them again. This is what happens today when main.rs calls
        // `match_gem_usage` and then `match_gem_subset` with `scan_results`.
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

        // Candidate: build the indexes once and share them across both
        // passes. Bucket layout and lookup algorithm are unchanged from
        // status quo — the delta measured is purely the avoided rebuild.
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
