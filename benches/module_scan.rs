//! Focused microbenchmark for the SIMD-accelerated uppercase byte-class scan
//! and its consumer `scan_modules_filtered_into`.
//!
//! Run with:
//!   cargo bench --bench module_scan
//!
//! These are the ONLY benchmarks touched by the SIMD prototype. Do not run
//! concurrently with the broader `scanner`/`end_to_end` benches — Criterion
//! reserves CPUs and results become non-comparable. To gate a SIMD patch,
//! the scanner-level bench (`benches/scanner.rs`) must show a >=5% median
//! improvement on at least the `ruby/2000` and `comment_heredoc_1000`
//! workloads with no regression on `gitignore_250_of_4250`. A microbench
//! win alone is not sufficient.
#![allow(dead_code, unused_imports)]

use std::sync::Arc;
use std::time::Duration;

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};

#[path = "../src/cache.rs"]
mod cache;
#[path = "../src/scanner.rs"]
mod scanner;
#[path = "../src/scripts.rs"]
mod scripts;
#[path = "../src/types.rs"]
mod types;

use scanner::{
    build_skip_mask, find_ascii_upper, find_ascii_upper_scalar, scan_modules_filtered_into,
    LineCommentKind,
};

// ── Corpora ─────────────────────────────────────────────────────────────────

/// Low-density input: worst case for the SIMD skip (long runs of lowercase).
fn low_density(len: usize) -> Vec<u8> {
    let line =
        b"                                                                                the quick brown fox jumps over the lazy dog and then the quick brown fox jumps some more\n";
    let mut buf = Vec::with_capacity(len);
    while buf.len() < len {
        buf.extend_from_slice(line);
    }
    buf.truncate(len);
    buf
}

/// Realistic Ruby: mix of uppercase constants and lowercase code.
fn realistic_ruby(len: usize) -> Vec<u8> {
    let snippet = br#"
module Billing
  class Invoice < ApplicationRecord
    include ActiveModel::Serialization
    belongs_to :customer, class_name: "Customer"

    def call
      ActiveRecord::Base.transaction do
        Rails.logger.info "processing"
        Gem.bin_path("rubocop", "rubocop")
      end
    end
  end
end
"#;
    let mut buf = Vec::with_capacity(len);
    while buf.len() < len {
        buf.extend_from_slice(snippet);
    }
    buf.truncate(len);
    buf
}

/// High-density: uppercase dominates. Best case for the SIMD hit path.
fn high_density(len: usize) -> Vec<u8> {
    let line = b"ABC::DEF::GHI JKL MNO::PQR STU VWXYZ ABC DEF GHI JKL MNO PQR STU\n";
    let mut buf = Vec::with_capacity(len);
    while buf.len() < len {
        buf.extend_from_slice(line);
    }
    buf.truncate(len);
    buf
}

/// Comment/heredoc-heavy input mirroring the shape used in scanner benches.
fn comment_heavy(len: usize) -> Vec<u8> {
    let snippet = br##"
# This is a comment mentioning Rails and ActiveRecord::Base
template = <<~RUBY
  module FakeModule
  end
RUBY

=begin
module BlockComment
end
=end

MyRealModule.call
"##;
    let mut buf = Vec::with_capacity(len);
    while buf.len() < len {
        buf.extend_from_slice(snippet);
    }
    buf.truncate(len);
    buf
}

// ── Primitive: find_ascii_upper in isolation ────────────────────────────────

fn bench_find_ascii_upper(c: &mut Criterion) {
    let mut group = c.benchmark_group("find_ascii_upper");
    group.sample_size(50);
    group.measurement_time(Duration::from_secs(4));

    for (label, corpus) in [
        ("low_density_64k", low_density(64 * 1024)),
        ("realistic_64k", realistic_ruby(64 * 1024)),
        ("high_density_64k", high_density(64 * 1024)),
    ] {
        group.throughput(Throughput::Bytes(corpus.len() as u64));
        // SIMD path: sweep the buffer end-to-end, exactly the way
        // scan_modules_filtered_into does when it finds no candidates.
        group.bench_with_input(BenchmarkId::new("simd", label), &corpus, |b, corpus| {
            b.iter(|| {
                let mut i = 0;
                let mut count = 0u64;
                while let Some(pos) = find_ascii_upper(black_box(corpus), i) {
                    count += 1;
                    i = pos + 1;
                }
                black_box(count)
            });
        });
        // Scalar baseline for the same sweep. Directly comparable.
        group.bench_with_input(BenchmarkId::new("scalar", label), &corpus, |b, corpus| {
            b.iter(|| {
                let mut i = 0;
                let mut count = 0u64;
                while let Some(pos) = find_ascii_upper_scalar(black_box(corpus), i) {
                    count += 1;
                    i = pos + 1;
                }
                black_box(count)
            });
        });
    }

    group.finish();
}

// ── Full function: scan_modules_filtered_into in isolation ──────────────────

fn bench_scan_modules_filtered_into(c: &mut Criterion) {
    let mut group = c.benchmark_group("scan_modules_filtered_into");
    group.sample_size(30);
    group.measurement_time(Duration::from_secs(5));

    let inputs = [
        ("low_density_16k", low_density(16 * 1024)),
        ("realistic_16k", realistic_ruby(16 * 1024)),
        ("high_density_16k", high_density(16 * 1024)),
        ("comment_heavy_16k", comment_heavy(16 * 1024)),
        // A small input reflects the average-file-size case (Ruby files
        // in typical Rails apps are usually 1–4 KB).
        ("realistic_2k", realistic_ruby(2 * 1024)),
    ];

    for (label, corpus) in inputs.iter() {
        let mask = build_skip_mask(corpus, true, LineCommentKind::Hash);
        let rp: Arc<str> = Arc::from("bench.rb");
        group.throughput(Throughput::Bytes(corpus.len() as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(label),
            &(corpus, mask, rp),
            |b, (corpus, mask, rp)| {
                b.iter(|| {
                    let mut modules = std::collections::HashMap::new();
                    scan_modules_filtered_into(
                        black_box(corpus),
                        black_box(mask),
                        &mut modules,
                        rp,
                    );
                    black_box(modules)
                });
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_find_ascii_upper,
    bench_scan_modules_filtered_into
);
criterion_main!(benches);
