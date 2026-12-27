//! Sorts the keys of a batch, which are strings that share long prefixes.
//!
//! A comparison sort over key ids reads both keys at each of its some twenty levels, and
//! each read misses the cache twice. This sort keeps the next eight bytes of a key beside
//! its id, sorts on those, and reads the keys again only to refine the groups that tie.
//! The bytes that a whole group shares, such as `<http://dbpedia.org/resource/`, are
//! skipped at once.

use rayon::prelude::*;

/// The next eight bytes of a key and its batch-local id.
type Entry = (u64, u32);

/// The key of an id.
pub(super) trait KeyOf<'k>: Fn(u32) -> &'k [u8] + Copy + Sync {}
impl<'k, F: Fn(u32) -> &'k [u8] + Copy + Sync> KeyOf<'k> for F {}

const WINDOW: usize = size_of::<u64>();
/// Groups of at most this many keys are sorted by comparing the keys.
const SMALL: usize = 8;
/// Groups of at least this many keys are sorted in parallel.
const PARALLEL: usize = 1 << 14;

/// Sort `order`, the ids of distinct keys, by their keys.
///
/// It holds 16 bytes per id until it returns.
pub(super) fn sort<'k>(keys: impl KeyOf<'k>, order: &mut [u32]) {
    let mut entries: Vec<Entry> = order.iter().map(|&id| (0, id)).collect();
    refine(keys, &mut entries, 0);
    for (id, entry) in order.iter_mut().zip(entries) {
        *id = entry.1;
    }
}

/// The bytes of `key` from `at` on, big-endian and padded with zeros.
#[inline]
fn window(key: &[u8], at: usize) -> u64 {
    let rest = &key[at..];
    match rest.first_chunk::<WINDOW>() {
        Some(bytes) => u64::from_be_bytes(*bytes),
        None => {
            let mut bytes = [0; WINDOW];
            bytes[..rest.len()].copy_from_slice(rest);
            u64::from_be_bytes(bytes)
        }
    }
}

/// The length of the longest common prefix of `a` and `b`.
#[inline]
pub(super) fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut at = 0;
    while let (Some(x), Some(y)) = (
        a[at..].first_chunk::<WINDOW>(),
        b[at..].first_chunk::<WINDOW>(),
    ) {
        let differ = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if differ != 0 {
            return at + differ.trailing_zeros() as usize / 8;
        }
        at += WINDOW;
    }
    at + a[at..]
        .iter()
        .zip(&b[at..])
        .take_while(|(x, y)| x == y)
        .count()
}

/// Sort `entries`, whose keys share their first `at` bytes.
///
/// Small groups leave the largest of the groups that tie to this loop, so the recursion
/// halves the entries at each level and keys of any length need little stack.
fn refine<'k>(keys: impl KeyOf<'k>, mut entries: &mut [Entry], mut at: usize) {
    loop {
        if entries.len() <= SMALL {
            entries.sort_unstable_by(|x, y| keys(x.1)[at..].cmp(&keys(y.1)[at..]));
            return;
        }
        let first = &keys(entries[0].1)[at..];
        let mut shared = first.len();
        for e in entries.iter() {
            if shared == 0 {
                break;
            }
            shared = common_prefix(&first[..shared], &keys(e.1)[at..]);
        }
        at += shared;
        for e in entries.iter_mut() {
            e.0 = window(keys(e.1), at);
        }
        let end = at + WINDOW;
        if entries.len() >= PARALLEL {
            entries.par_sort_unstable_by_key(|e| e.0);
            let groups: Vec<_> = entries.chunk_by_mut(|x, y| x.0 == y.0).collect();
            groups
                .into_par_iter()
                .filter(|group| group.len() > 1)
                .for_each(|group| refine(keys, longer(keys, group, end), end));
            return;
        }
        entries.sort_unstable_by_key(|e| e.0);
        let mut largest: &mut [Entry] = &mut [];
        for group in entries.chunk_by_mut(|x, y| x.0 == y.0) {
            if group.len() > 1 {
                let mut group = longer(keys, group, end);
                if group.len() > largest.len() {
                    std::mem::swap(&mut group, &mut largest);
                }
                refine(keys, group, end);
            }
        }
        (entries, at) = (largest, end);
    }
}

/// Order the keys of `group` that end at or before `end`, and return the longer ones.
///
/// The windows before `end` are equal. A key that ends within the window is followed by
/// padding there, so it is a prefix of every longer key of the group and goes before it.
fn longer<'k, 'e>(keys: impl KeyOf<'k>, group: &'e mut [Entry], end: usize) -> &'e mut [Entry] {
    let mut ended = 0;
    for i in 0..group.len() {
        if keys(group[i].1).len() <= end {
            group.swap(ended, i);
            ended += 1;
        }
    }
    let (short, long) = group.split_at_mut(ended);
    short.sort_unstable_by_key(|e| keys(e.1).len());
    long
}

#[cfg(test)]
mod tests {
    use super::super::KeySet;
    use super::*;

    fn check(keys: &[Vec<u8>]) {
        let mut set = KeySet::default();
        for k in keys {
            set.id(k);
        }
        let mut order: Vec<u32> = (0..set.len() as u32).collect();
        let mut expected = order.clone();
        expected.sort_unstable_by(|&a, &b| set.key(a).cmp(set.key(b)));
        sort(|id| set.key(id), &mut order);
        assert_eq!(order, expected);
    }

    #[test]
    fn matches_a_comparison_sort() {
        check(&[]);
        check(&[b"one".to_vec()]);
        let mut x = 7u64;
        let mut next = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            (x >> 33) % n
        };
        // long shared prefixes, high bytes, and enough keys for the parallel path
        let mut keys = Vec::new();
        for _ in 0..PARALLEL * 3 {
            let mut k = match next(4) {
                0 => b"\"".to_vec(),
                1 => b"<http://dbpedia.org/resource/Category:".to_vec(),
                2 => b"<http://dbpedia.org/resource/".to_vec(),
                _ => Vec::new(),
            };
            for _ in 0..next(24) {
                k.push([0, 1, b'a', b'b', 0x7f, 0x80, 0xff][next(7) as usize]);
            }
            keys.push(k);
        }
        check(&keys);
    }

    #[test]
    fn padding_and_prefixes_keep_byte_order() {
        // each key is a prefix of the next, which ends in a zero byte like the padding
        let mut keys: Vec<Vec<u8>> = (0..70).map(|n| vec![0; n]).collect();
        keys.extend((0..70).map(|n| {
            let mut k = b"<http://example.org/".to_vec();
            k.resize(k.len() + n, 0);
            k
        }));
        keys.extend((1..40).map(|n| {
            let mut k = vec![0; n];
            k.push(1);
            k
        }));
        keys.reverse();
        check(&keys);
    }

    #[test]
    fn long_chains_of_prefixes_need_little_stack() {
        // Every key is a prefix of the next one, so each level ends one key.
        let keys: Vec<Vec<u8>> = (0..4000).map(|n| vec![b'a'; n * WINDOW]).collect();
        std::thread::Builder::new()
            .stack_size(128 << 10)
            .spawn(move || check(&keys))
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn common_prefix_matches_a_byte_loop() {
        let a: Vec<u8> = (0..40).collect();
        for n in 0..=40 {
            for differ in 0..=n {
                let mut b = a[..n].to_vec();
                if let Some(x) = b.get_mut(differ) {
                    *x ^= 0x80;
                }
                assert_eq!(common_prefix(&a, &b), differ);
                assert_eq!(common_prefix(&b, &a), differ);
            }
        }
    }
}
