//! Which files use a name. Large projects reference the same few thousand
//! constants hundreds of thousands of times, so names and paths are shared.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

/// Required path or constant → files that use it.
pub type FileIndex = FxMap<Arc<str>, Vec<Arc<str>>>;

pub type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Records that `file` uses `name`. One file's names must be added together,
/// which makes repeated ones easy to skip.
pub(crate) fn add_use(index: &mut FileIndex, name: &str, file: &Arc<str>) {
    match index.get_mut(name) {
        Some(files) => push_use(files, file),
        None => {
            index.insert(Arc::from(name), vec![Arc::clone(file)]);
        }
    }
}

/// Like `add_use` for a name that is already shared.
pub(crate) fn add_shared_use(index: &mut FileIndex, name: &Arc<str>, file: &Arc<str>) {
    match index.get_mut(name) {
        Some(files) => push_use(files, file),
        None => {
            index.insert(Arc::clone(name), vec![Arc::clone(file)]);
        }
    }
}

fn push_use(files: &mut Vec<Arc<str>>, file: &Arc<str>) {
    if !files.last().is_some_and(|last| Arc::ptr_eq(last, file)) {
        files.push(Arc::clone(file));
    }
}

pub(crate) fn merge(index: &mut FileIndex, other: FileIndex) {
    if index.is_empty() {
        *index = other;
        return;
    }
    for (name, mut files) in other {
        index.entry(name).or_default().append(&mut files);
    }
}

/// Small, fast non-cryptographic hasher (FxHash) for short keys. Inputs are
/// local source files, so HashDoS resistance is not needed.
#[derive(Default, Clone, Copy)]
pub struct FxHasher {
    hash: u64,
}

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for chunk in chunks {
            self.add(u64::from_le_bytes(*chunk));
        }
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        // Hash tables pick the bucket from the low bits, but multiplying mixes
        // the high bits best.
        self.hash.rotate_left(26)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_lists_each_file_once_per_name() {
        let (a, b): (Arc<str>, Arc<str>) = ("a.rb".into(), "b.rb".into());
        let mut index = FileIndex::default();
        add_use(&mut index, "Foo", &a);
        add_use(&mut index, "Bar", &a);
        add_use(&mut index, "Foo", &a);
        let mut other = FileIndex::default();
        add_shared_use(&mut other, &"Foo".into(), &b);
        merge(&mut index, other);
        assert_eq!(index["Foo"], [a.clone(), b]);
        assert_eq!(index["Bar"], [a]);
    }
}
