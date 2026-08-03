//! Criterion bench for the matcher sorted-buckets candidate (v3).
//!
//! Models the two production phases of the matcher pipeline in main.rs
//! **honestly**, fixing two review findings on the earlier v2 harness:
//!
//! Finding 1 — phase A must have `module_names` empty for **every** gem.
//!   In main.rs step 4 (`match_gem_usage`), the initial pass happens before
//!   `resolve_module_names` runs. Some gems can carry module_names from
//!   known-table hits or gemspec parsing done earlier — but the pattern
//!   this candidate is measuring (crowded module bucket lookup) only
//!   matters in phase B. v2 populated ~20% of phase-A gems' module_names,
//!   which conflated the two phases. v3 leaves phase-A `module_names`
//!   empty for **all** gems, so phase-A measures require-only work.
//!
//! Finding 2 — the "unresolved subset" gems must actually be unresolved.
//!   In main.rs, a gem lands in `unresolved` only if it is **not** already
//!   `Used` after phase A **and** has empty `module_names`. v2 gave the
//!   rematch gems require_paths that DID match ScanResults, so in a real
//!   pipeline they would have been Used in phase A and never reached
//!   phase B. v3 gives the rematch gems require_paths under a distinct
//!   `unresolved_pkg_*` prefix that appears nowhere in the ScanResults
//!   require map or sub-require families, so they are genuinely Unused
//!   after phase A. Then `module_names` are populated with entries that
//!   DO exist in the crowded module buckets, so the rematch pass actually
//!   promotes them to Used — which is the exact scenario the sorted-
//!   bucket lookup is expected to help.
//!
//! Both measured iterations pay for the `MatchIndexes` build because
//! that is what production pays per-phase.
//!
//! Setup-time assertions (run once, before Criterion timing starts) prove
//! that:
//!   1. every phase-A initial gem has empty `module_names`;
//!   2. every phase-B rematch subset gem produces `GemStatus::Unused` when
//!      its `module_names` are still empty; and
//!   3. every phase-B rematch subset gem produces `GemStatus::Used` after
//!      `module_names` are populated.
//!
//! `bundler_require_all` is `false` and `bundler_groups` is empty so
//! assertions 2 and 3 hit the pure `Unused` / `Used` branches instead of
//! `BundlerRequired`.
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

use types::{GemEntry, GemStatus, ScanResults};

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

const UNRESOLVED_PREFIX: &str = "unresolved_pkg_";

/// ScanResults shaped like a realistic Rails-scale codebase. The intermediate
/// lookalikes (`{top}::S{i}`, `{top}::S{i}0`, `{top}::S{i}::Client`) are
/// present specifically so that a future sorted-bucket variant's
/// `continue`-past-intermediate branch is exercised — a `break` there would
/// be a correctness bug that a happy-path bench would not surface.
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

    // bundler_require_all=false + empty bundler_groups → gems with no
    // evidence are Unused (not BundlerRequired), which is what the phase-B
    // "before modules populated" assertion needs.
    ScanResults {
        requires,
        modules,
        bundler_groups: HashSet::new(),
        bundler_require_all: false,
        script_files: Vec::new(),
    }
}

fn make_gem(name: &str, require_paths: Vec<String>, module_names: Vec<String>) -> GemEntry {
    GemEntry {
        name: name.to_string(),
        // Non-default group so bundler_require heuristics never mark these
        // gems, keeping the Used/Unused signal for the assertions clean.
        groups: vec!["runtime".to_string()],
        platforms: Vec::new(),
        require_paths,
        module_names,
        require_false: false,
        source: None,
    }
}

/// Phase-A gems: `module_names` empty for **every** gem. `require_paths`
/// draw from the crowded REQUIRE_FAMILIES so require lookup and the sub-
/// require prefix scan actually run against the sub-require buckets.
fn build_initial_pass_gems(count: usize) -> Vec<GemEntry> {
    let families = REQUIRE_FAMILIES.len();
    let mut gems = Vec::with_capacity(count);
    for i in 0..count {
        let family = REQUIRE_FAMILIES[i % families];
        let require_paths = vec![
            family.to_string(),
            format!("{family}/module_{}", i % 32),
            format!("{family}/module_{}", (i * 7) % 32),
        ];
        gems.push(make_gem(
            &format!("bench-gem-{i}"),
            require_paths,
            Vec::new(),
        ));
    }
    gems
}

/// Phase-B gems as they arrive at rematch. `require_paths` use a distinct
/// `unresolved_pkg_*` prefix that appears **nowhere** in the ScanResults
/// require map or sub-require families, so these gems are genuinely
/// `Unused` after phase A. `module_names` is empty here — the caller
/// populates them via `populate_rematch_module_names` to model what
/// `resolve_module_names` does in main.rs step 6.
fn build_rematch_gems_unpopulated(count: usize) -> Vec<GemEntry> {
    let mut gems = Vec::with_capacity(count);
    for i in 0..count {
        gems.push(make_gem(
            &format!("bench-gem-{i}"),
            vec![
                format!("{UNRESOLVED_PREFIX}{i}"),
                format!("{UNRESOLVED_PREFIX}{i}/inner"),
            ],
            Vec::new(),
        ));
    }
    gems
}

/// Populate `module_names` on every gem with entries that **do** exist in
/// the ScanResults `modules_by_top` bucket for `MODULE_TOPS[i % tops]`.
/// This mirrors what `resolve_module_names` does before rematch in
/// main.rs, and is what the sorted-bucket lookup is expected to help.
fn populate_rematch_module_names(gems: &mut [GemEntry]) {
    let tops = MODULE_TOPS.len();
    for (i, gem) in gems.iter_mut().enumerate() {
        let top = MODULE_TOPS[i % tops];
        gem.module_names = vec![
            top.to_string(),
            format!("{top}::Child{}", i % 16),
            format!("{top}::S{}", i % 4),
        ];
    }
}

/// Run the setup-time invariant assertions. Panics loudly and fails the
/// bench binary if any assumption is violated — that is intentional: a
/// broken assumption invalidates the benchmark.
fn verify_bench_invariants(scan_results: &ScanResults) {
    // Assertion 1: every phase-A initial gem must have empty module_names.
    for &count in &[200usize, 1000] {
        let initial = build_initial_pass_gems(count);
        assert_eq!(initial.len(), count);
        for gem in &initial {
            assert!(
                gem.module_names.is_empty(),
                "phase-A initial gem {} must have empty module_names, got {:?}",
                gem.name,
                gem.module_names
            );
        }
    }

    // Prove the require_paths used by the rematch gems really are absent
    // from ScanResults — they must NOT match any exact require and must
    // NOT share a top "/" segment with any require family bucket. If they
    // did, the gems would already be Used after phase A and never land in
    // the unresolved set.
    for i in [0usize, 1, 42, 199, 999] {
        let rp = format!("{UNRESOLVED_PREFIX}{i}");
        assert!(
            !scan_results.requires.contains_key(&rp),
            "rematch require_path {rp} unexpectedly present in ScanResults.requires"
        );
        assert!(
            !REQUIRE_FAMILIES.contains(&rp.as_str()),
            "rematch require_path {rp} unexpectedly matches a REQUIRE_FAMILIES top segment"
        );
    }

    // Assertions 2 and 3: the rematch subset must be Unused before
    // module_names are populated and Used after.
    for &count in &[200usize, 1000] {
        let subset_size = (count * 3).div_ceil(10);
        let unresolved: Vec<usize> = (0..subset_size).collect();

        let empty = build_rematch_gems_unpopulated(count);
        let pre = matcher::match_gem_subset(&empty, &unresolved, scan_results);
        for &i in &unresolved {
            let name = &empty[i].name;
            let r = pre.get(name).unwrap_or_else(|| {
                panic!("rematch pre-populate result missing for {name}");
            });
            assert!(
                matches!(r.status, GemStatus::Unused),
                "expected Unused for {name} before module_names populated, got {:?}",
                r.status
            );
        }

        let mut populated = build_rematch_gems_unpopulated(count);
        populate_rematch_module_names(&mut populated);
        let post = matcher::match_gem_subset(&populated, &unresolved, scan_results);
        for &i in &unresolved {
            let name = &populated[i].name;
            let r = post.get(name).unwrap_or_else(|| {
                panic!("rematch post-populate result missing for {name}");
            });
            assert!(
                matches!(r.status, GemStatus::Used),
                "expected Used for {name} after module_names populated, got {:?}",
                r.status
            );
        }
    }
}

fn bench_matcher(c: &mut Criterion) {
    let scan_results = build_scan_results(48, 96);

    verify_bench_invariants(&scan_results);

    let mut group = c.benchmark_group("matcher");
    group.sample_size(30);
    group.measurement_time(Duration::from_secs(6));

    for &total_gems in &[200usize, 1000] {
        // Phase A: initial full require-only pass. `module_names` is
        // empty for every gem. Includes MatchIndexes build (paid inside
        // match_gem_usage) because production pays that per-phase.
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

        // Phase B: rematch on the ~30% unresolved subset. Every gem in
        // this input has module_names populated (as if resolve_module_names
        // had already run). require_paths are under UNRESOLVED_PREFIX so
        // the require-lookup branch finds nothing; the module-lookup
        // branch is what does the work and hits crowded buckets. Includes
        // the MatchIndexes rebuild paid by match_gem_subset.
        let subset_size = (total_gems * 3).div_ceil(10);
        let mut rematch_gems = build_rematch_gems_unpopulated(total_gems);
        populate_rematch_module_names(&mut rematch_gems);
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
