//! Differential correctness test for the SIMD-accelerated
//! `find_ascii_upper` primitive used by `scan_modules_filtered_into`.
//!
//! For every generated corpus and every start offset, this asserts that the
//! SIMD path returns exactly the same result as the scalar reference. It also
//! smoke-tests `scan_modules_filtered_into` against a pure scalar oracle on a
//! set of realistic Ruby-ish inputs so any semantic drift from the SIMD
//! integration is caught.

#[path = "../src/cache.rs"]
#[allow(dead_code)]
mod cache;
#[path = "../src/scanner.rs"]
#[allow(dead_code)]
mod scanner;
#[path = "../src/scripts.rs"]
#[allow(dead_code)]
mod scripts;
#[path = "../src/types.rs"]
#[allow(dead_code)]
mod types;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use scanner::{
    build_skip_mask, find_ascii_upper, find_ascii_upper_scalar, scan_modules_filtered_into,
    LineCommentKind,
};

// ── Deterministic PRNG (avoid adding a rand dependency) ─────────────────────

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn next_u8(&mut self) -> u8 {
        (self.next_u64() & 0xFF) as u8
    }
    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next_u64() as u32 % (hi - lo))
    }
}

/// Assert SIMD path matches scalar path for every start offset in `bytes`.
fn assert_matches_scalar_for_every_offset(bytes: &[u8], tag: &str) {
    for start in 0..=bytes.len() {
        let simd = find_ascii_upper(bytes, start);
        let scalar = find_ascii_upper_scalar(bytes, start);
        assert_eq!(
            simd,
            scalar,
            "mismatch: {tag} start={start} len={} simd={:?} scalar={:?}",
            bytes.len(),
            simd,
            scalar
        );
    }
}

// ── Primitive: exhaustive small inputs ──────────────────────────────────────

#[test]
fn primitive_empty() {
    assert_eq!(find_ascii_upper(b"", 0), None);
    assert_eq!(find_ascii_upper(b"", 100), None);
}

#[test]
fn primitive_no_uppercase() {
    let inputs: &[&[u8]] = &[
        b"",
        b" ",
        b"abc",
        b"1234567890",
        b"the quick brown fox jumps over the lazy dog",
        b"\x00\x7f\xff",
        b"[a...z]{0..9}",
    ];
    for &b in inputs {
        assert_matches_scalar_for_every_offset(b, "no-upper");
    }
}

#[test]
fn primitive_boundary_lengths() {
    // Exercises the 16-byte chunk boundary in the SIMD paths.
    for len in 0..=64 {
        // All-lowercase buffer with a single uppercase at every position.
        for hit in 0..len {
            let mut buf = vec![b'a'; len];
            buf[hit] = b'A';
            assert_matches_scalar_for_every_offset(&buf, "single-upper");
        }
        // All-lowercase (no hit).
        let buf = vec![b'a'; len];
        assert_matches_scalar_for_every_offset(&buf, "all-lower");
        // All-uppercase (hit at every byte).
        let buf = vec![b'Z'; len];
        assert_matches_scalar_for_every_offset(&buf, "all-upper");
    }
}

#[test]
fn primitive_charclass_boundaries() {
    // Exercise exact boundary bytes around 'A' (0x41) and 'Z' (0x5A) to ensure
    // the SIMD comparison does not off-by-one or misclassify neighbouring
    // ASCII bytes such as '@', '[', '`', 'a'.
    let mut buf = Vec::new();
    for b in 0u8..=127 {
        buf.push(b);
    }
    assert_matches_scalar_for_every_offset(&buf, "0..=127");
    let mut buf = Vec::new();
    for b in 0u8..=255 {
        buf.push(b);
    }
    assert_matches_scalar_for_every_offset(&buf, "0..=255");
}

// ── Primitive: randomised property tests ────────────────────────────────────

fn random_bytes(rng: &mut Rng, len: usize, upper_density_percent: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        let pick = rng.range(0, 100);
        let b = if pick < upper_density_percent {
            b'A' + (rng.next_u8() % 26)
        } else {
            // Pick from the full byte space so we cover non-ASCII too.
            rng.next_u8()
        };
        out.push(b);
    }
    out
}

#[test]
fn primitive_random_uniform_bytes() {
    // Fully random bytes across a wide length spectrum. Random bytes have
    // ~10% probability of being uppercase, so this exercises both hit and
    // miss branches heavily.
    let mut rng = Rng::new(0xB16B_00B5);
    for _ in 0..200 {
        let len = rng.range(0, 300) as usize;
        let buf = random_bytes(&mut rng, len, 0);
        assert_matches_scalar_for_every_offset(&buf, "random-uniform");
    }
}

#[test]
fn primitive_random_low_density() {
    let mut rng = Rng::new(0xDEAD_BEEF);
    for _ in 0..200 {
        let len = rng.range(0, 300) as usize;
        let buf = random_bytes(&mut rng, len, 2);
        assert_matches_scalar_for_every_offset(&buf, "low-density");
    }
}

#[test]
fn primitive_random_high_density() {
    let mut rng = Rng::new(0xFEED_FACE);
    for _ in 0..200 {
        let len = rng.range(0, 300) as usize;
        let buf = random_bytes(&mut rng, len, 60);
        assert_matches_scalar_for_every_offset(&buf, "high-density");
    }
}

#[test]
fn primitive_large_random_buffer() {
    // A single large buffer to exercise many consecutive SIMD chunks.
    let mut rng = Rng::new(0x1234_5678);
    let buf = random_bytes(&mut rng, 16_384, 3);
    // Sampling every offset would be O(n^2); instead sample offsets
    // deterministically to still stress boundary conditions.
    for start in [
        0usize, 1, 2, 3, 7, 8, 15, 16, 17, 31, 32, 33, 8191, 8192, 8193, 16_383, 16_384,
    ] {
        let simd = find_ascii_upper(&buf, start);
        let scalar = find_ascii_upper_scalar(&buf, start);
        assert_eq!(simd, scalar, "large random start={start}");
    }
    // Also assert every offset that is within 40 bytes of a known uppercase.
    let mut anchors: Vec<usize> = Vec::new();
    for (idx, &b) in buf.iter().enumerate() {
        if b.is_ascii_uppercase() {
            anchors.push(idx);
        }
    }
    for a in anchors.iter().take(64) {
        let lo = a.saturating_sub(40);
        let hi = (a + 40).min(buf.len());
        for start in lo..=hi {
            let simd = find_ascii_upper(&buf, start);
            let scalar = find_ascii_upper_scalar(&buf, start);
            assert_eq!(simd, scalar, "anchor {a} start={start}");
        }
    }
}

// ── Integration: full scan_modules_filtered_into vs. scalar oracle ─────────

/// Scalar oracle: a copy of the original loop body without the SIMD skip.
/// Kept verbatim so any behavioural drift shows up as a diff here.
fn scan_modules_scalar_oracle(
    bytes: &[u8],
    mask: &[bool],
    modules: &mut HashMap<String, HashSet<Arc<str>>>,
    rel_path: &Arc<str>,
) {
    fn is_word_char(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }
    fn is_skipped(mask: &[bool], pos: usize) -> bool {
        mask.get(pos).copied().unwrap_or(false)
    }
    let mut i = 0;
    let len = bytes.len();
    while i < len {
        while i < len && !bytes[i].is_ascii_uppercase() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if i == 0 || !is_word_char(bytes[i - 1]) {
            if is_skipped(mask, i) {
                i += 1;
                continue;
            }
            let start = i;
            i += 1;
            let seg_start_after_upper = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i == seg_start_after_upper {
                continue;
            }
            let mut last_good_end = i;
            while i + 1 < bytes.len() && bytes[i] == b':' && bytes[i + 1] == b':' {
                if i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_uppercase() {
                    break;
                }
                let seg_start = i;
                i += 3;
                let seg2_start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                    i += 1;
                }
                if i == seg2_start {
                    i = seg_start;
                    break;
                }
                if i < bytes.len() && is_word_char(bytes[i]) {
                    i = seg_start;
                    break;
                }
                last_good_end = i;
            }
            let match_end = if i < bytes.len() && is_word_char(bytes[i]) {
                last_good_end
            } else {
                i
            };
            if match_end < bytes.len() && is_word_char(bytes[match_end]) {
                while i < bytes.len() && is_word_char(bytes[i]) {
                    i += 1;
                }
                continue;
            }
            if match_end > start {
                let slice = &bytes[start..match_end];
                if let Ok(name) = std::str::from_utf8(slice) {
                    modules
                        .entry(name.to_string())
                        .or_default()
                        .insert(Arc::clone(rel_path));
                }
            }
            if i <= match_end {
                i = match_end;
            }
        } else {
            i += 1;
        }
    }
}

fn assert_scan_matches_oracle(bytes: &[u8], tag: &str) {
    let mask = build_skip_mask(bytes, true, LineCommentKind::Hash);
    let rp: Arc<str> = Arc::from("x.rb");
    let mut simd_out: HashMap<String, HashSet<Arc<str>>> = HashMap::new();
    let mut scalar_out: HashMap<String, HashSet<Arc<str>>> = HashMap::new();
    scan_modules_filtered_into(bytes, &mask, &mut simd_out, &rp);
    scan_modules_scalar_oracle(bytes, &mask, &mut scalar_out, &rp);
    let simd_keys: Vec<&String> = {
        let mut k: Vec<&String> = simd_out.keys().collect();
        k.sort();
        k
    };
    let scalar_keys: Vec<&String> = {
        let mut k: Vec<&String> = scalar_out.keys().collect();
        k.sort();
        k
    };
    assert_eq!(
        simd_keys, scalar_keys,
        "{tag}: scan_modules_filtered_into SIMD-path modules differ from scalar oracle"
    );
}

#[test]
fn integration_matches_oracle_realistic_ruby() {
    let bodies: &[&[u8]] = &[
        b"module Rails\n  class Application < ::Rails::Application\n  end\nend\n",
        b"class MyGem::Config\n  def self.call; ActiveRecord::Base.connection; end\nend\n",
        b"# MyOldModule was removed\nMyNewModule.call\n",
        b"require 'x'\nrequire 'y'\nBundler.require(:default, :test)\n",
        b"ABC = 1\nABCD_EFG = 2\nA::B::C = 3\n",
        b"h = { key: 'Value', mod: MyModule::Thing }\n",
        b"str = \"MyString is not a module\"\nMyModule.call\n",
    ];
    for (i, body) in bodies.iter().enumerate() {
        assert_scan_matches_oracle(body, &format!("body#{i}"));
    }
}

#[test]
fn integration_matches_oracle_random_ruby() {
    // Synthesise semi-random Ruby-ish code and verify byte-for-byte agreement.
    let mut rng = Rng::new(0xCAFE_F00D);
    let words: &[&[u8]] = &[
        b"require",
        b"module",
        b"class",
        b"def",
        b"end",
        b"do",
        b"if",
        b"else",
        b"# comment\n",
        b"\"a string\"",
        b"'literal'",
        b"Rails",
        b"ActiveRecord",
        b"Base",
        b"MyModule",
        b"MyClass",
        b"::",
        b"\n",
        b" ",
        b"foo_bar",
        b"BAZ_QUX",
        b"NotAConstant",
    ];
    for _ in 0..40 {
        let mut buf = Vec::new();
        let n = rng.range(1, 200);
        for _ in 0..n {
            let w = words[rng.range(0, words.len() as u32) as usize];
            buf.extend_from_slice(w);
            if buf.len() > 8_000 {
                break;
            }
        }
        assert_scan_matches_oracle(&buf, "random-ruby");
    }
}
