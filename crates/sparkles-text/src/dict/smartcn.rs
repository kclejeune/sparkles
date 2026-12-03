//! Lucene's `SmartChineseAnalyzer` segmentation for `zh-dict` (`Layout::SmartCn`).
//!
//! This module is a port of `SmartChineseAnalyzer`, `HMMChineseTokenizer`,
//! `WordSegmenter`, `HHMMSegmenter`, `SegGraph`, `BiSegGraph`, `SegTokenFilter`,
//! `WordDictionary`, `BigramDictionary` and `Utility` in Lucene 9.11.1 (Apache-2.0,
//! Copyright The Apache Software Foundation).
//!
//! A SmartCN source directory contains either:
//! * Lucene's `coredict.mem` and `bigramdict.mem` (serialized Java primitive arrays from
//!   `lucene-analysis-smartcn-9.11.1.jar`), or
//! * plain UTF-8 `coredict.txt` (`word frequency` per line) and `bigramdict.txt`
//!   (`word1@word2 frequency` per line), useful for tests and custom corpora.

use super::{Reader, bad};
use crate::DictError as Error;
use crate::porter;
use std::collections::BTreeMap;
use std::path::Path;
use tantivy::tokenizer::Token;

type Result<T> = std::result::Result<T, Error>;

/// Maximum bigram frequency used in SmartCN's smoothing function (`2079997 + 80000`).
const MAX_FREQUENCE: f64 = 2_159_997.0;
const MAX_FREQUENCE_I32: i32 = 2_159_997;
const SMOOTH: f64 = 0.1;
const TINY_DOUBLE: f64 = 1.0 / MAX_FREQUENCE;
/// `SegmentingTokenizerBase.BUFFERMAX` (in UTF-16 code units).
const BUFFER_MAX: usize = 1024;

// Sentinel tokens used inside the HMM lattice (encoded as UTF-16 code units).
const STRING_SENTINEL: [u16; 4] = [0x672A, 0x0023, 0x0023, 0x4E32]; // 未##串
const NUMBER_SENTINEL: [u16; 4] = [0x672A, 0x0023, 0x0023, 0x6570]; // 未##数
const START_SENTINEL: [u16; 4] = [0x59CB, 0x0023, 0x0023, 0x59CB]; // 始##始
const END_SENTINEL: [u16; 4] = [0x672B, 0x0023, 0x0023, 0x672B]; // 末##末
const WORD_SEGMENT_CHAR: u16 = '@' as u16;

/// Default stop-word set of `SmartChineseAnalyzer` (`stopwords.txt`): punctuation marks
/// plus U+3000 ideographic space. Note that `SegTokenFilter` maps all `DELIMITER` tokens
/// to `,`, which is in this set.
fn is_stop_word(term: &str) -> bool {
    matches!(
        term,
        "," | "."
            | "`"
            | "-"
            | "_"
            | "="
            | "?"
            | "'"
            | "|"
            | "\""
            | "("
            | ")"
            | "{"
            | "}"
            | "["
            | "]"
            | "<"
            | ">"
            | "*"
            | "#"
            | "&"
            | "^"
            | "$"
            | "@"
            | "!"
            | "~"
            | ":"
            | ";"
            | "+"
            | "/"
            | "\\"
            | "《"
            | "》"
            | "—"
            | "－"
            | "，"
            | "。"
            | "、"
            | "："
            | "；"
            | "！"
            | "·"
            | "？"
            | "“"
            | "”"
            | "）"
            | "（"
            | "【"
            | "】"
            | "［"
            | "］"
            | "●"
            | "\u{3000}"
    )
}

type WordEntry = (Vec<u16>, i32);
type WordBucket = (u16, Vec<WordEntry>);
type CharTable3d = Vec<Option<Vec<Option<Vec<u16>>>>>;

/// Compiled SmartCN word + bigram dictionary in memory.
pub(super) struct SmartCnData {
    /// Sorted by `first` UTF-16 code unit; each bucket holds sorted `(suffix, freq)` entries.
    buckets: Vec<WordBucket>,
    /// Sorted `(fnv1_hash, freq)` pairs from `BigramDictionary` (only non-zero hashes).
    bigrams: Vec<(i64, i32)>,
    /// Total word count across all buckets.
    word_count: usize,
}

impl SmartCnData {
    pub(super) fn words(&self) -> usize {
        self.word_count
    }

    fn bucket(&self, first: u16) -> Option<&[(Vec<u16>, i32)]> {
        let idx = self.buckets.binary_search_by_key(&first, |b| b.0).ok()?;
        Some(&self.buckets[idx].1)
    }

    fn word_frequency(&self, word: &[u16]) -> i32 {
        let Some((&first, rest)) = word.split_first() else {
            return 0;
        };
        let Some(items) = self.bucket(first) else {
            return 0;
        };
        items
            .binary_search_by(|(suffix, _)| suffix.as_slice().cmp(rest))
            .map_or(0, |i| items[i].1)
    }

    /// Mirrors `WordDictionary.getPrefixMatch(charArray, knownStart)`: returns the first
    /// index `>= known_start` in `first`'s bucket whose suffix starts with `rest`.
    fn prefix_match(&self, word: &[u16], known_start: usize) -> Option<usize> {
        let (&first, rest) = word.split_first()?;
        let items = self.bucket(first)?;
        if known_start >= items.len() {
            return None;
        }
        let slice = &items[known_start..];
        let pos = slice.partition_point(|(suffix, _)| {
            let common = rest.len().min(suffix.len());
            match suffix[..common].cmp(&rest[..common]) {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Equal => suffix.len() < rest.len(),
                std::cmp::Ordering::Greater => false,
            }
        });
        let idx = known_start + pos;
        if idx < items.len() && items[idx].0.starts_with(rest) {
            Some(idx)
        } else {
            None
        }
    }

    fn is_equal(&self, word: &[u16], item_index: usize) -> bool {
        let Some((&first, rest)) = word.split_first() else {
            return false;
        };
        let Some(items) = self.bucket(first) else {
            return false;
        };
        items
            .get(item_index)
            .is_some_and(|(suffix, _)| suffix.as_slice() == rest)
    }

    fn bigram_frequency(&self, pair: &[u16]) -> i32 {
        let h = hash1_slice(pair);
        if h == 0 {
            return 0;
        }
        self.bigrams
            .binary_search_by_key(&h, |&(k, _)| k)
            .map_or(0, |i| self.bigrams[i].1)
    }
}

/// Exact port of `AbstractDictionary.hash1(char[])` (64-bit FNV-1 over little-endian bytes
/// of each UTF-16 `char`, using Java's signed `long` wrapping arithmetic).
pub(super) fn hash1_slice(carray: &[u16]) -> i64 {
    const P: u64 = 1_099_511_628_211;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &d in carray {
        hash = (hash ^ (d as u64 & 0x00FF)).wrapping_mul(P);
        hash = (hash ^ ((d >> 8) as u64)).wrapping_mul(P);
    }
    hash as i64
}

// ------------------------------------------------------------------ compile & codec

/// Parses a SmartCN source directory: either `coredict.mem` + `bigramdict.mem` (from
/// Lucene's `lucene-analysis-smartcn` jar) or `coredict.txt` + `bigramdict.txt`.
pub(super) fn parse_source(dir: &Path) -> Result<SmartCnData> {
    let core_mem = dir.join("coredict.mem");
    let bi_mem = dir.join("bigramdict.mem");
    if core_mem.is_file() && bi_mem.is_file() {
        return parse_mem_files(&core_mem, &bi_mem);
    }
    let core_txt = dir.join("coredict.txt");
    let bi_txt = dir.join("bigramdict.txt");
    if core_txt.is_file() && bi_txt.is_file() {
        return parse_text_files(&core_txt, &bi_txt);
    }
    Err(bad(format!(
        "{} must contain coredict.mem and bigramdict.mem (or coredict.txt and bigramdict.txt)",
        dir.display()
    )))
}

fn parse_text_files(core_path: &Path, bi_path: &Path) -> Result<SmartCnData> {
    let core_text = super::read_text(core_path)?;
    let mut map: BTreeMap<u16, BTreeMap<Vec<u16>, i32>> = BTreeMap::new();
    for (n, line) in core_text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(word), Some(freq_str)) = (parts.next(), parts.next()) else {
            return Err(bad(format!(
                "{}:{}: expected `word frequency`",
                core_path.display(),
                n + 1
            )));
        };
        let freq: i32 = freq_str.parse().map_err(|_| {
            bad(format!(
                "{}:{}: invalid frequency {freq_str:?}",
                core_path.display(),
                n + 1
            ))
        })?;
        if freq <= 0 {
            return Err(bad(format!(
                "{}:{}: frequency must be positive, got {freq}",
                core_path.display(),
                n + 1
            )));
        }
        let units: Vec<u16> = word.encode_utf16().collect();
        let Some((&first, rest)) = units.split_first() else {
            continue;
        };
        if rest.len() > u16::MAX as usize {
            return Err(bad(format!(
                "{}:{}: word exceeds {} UTF-16 code units",
                core_path.display(),
                n + 1,
                u16::MAX as usize + 1
            )));
        }
        let slot = map
            .entry(first)
            .or_default()
            .entry(rest.to_vec())
            .or_default();
        *slot = slot.checked_add(freq).ok_or_else(|| {
            bad(format!(
                "{}:{}: cumulative frequency overflows i32",
                core_path.display(),
                n + 1
            ))
        })?;
    }

    let bi_text = super::read_text(bi_path)?;
    let mut bi_map: BTreeMap<i64, i32> = BTreeMap::new();
    for (n, line) in bi_text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(pair), Some(freq_str)) = (parts.next(), parts.next()) else {
            return Err(bad(format!(
                "{}:{}: expected `word1@word2 frequency`",
                bi_path.display(),
                n + 1
            )));
        };
        let freq: i32 = freq_str.parse().map_err(|_| {
            bad(format!(
                "{}:{}: invalid frequency {freq_str:?}",
                bi_path.display(),
                n + 1
            ))
        })?;
        if freq <= 0 {
            return Err(bad(format!(
                "{}:{}: frequency must be positive, got {freq}",
                bi_path.display(),
                n + 1
            )));
        }
        let units: Vec<u16> = pair.encode_utf16().collect();
        let h = hash1_slice(&units);
        if h != 0 {
            let slot = bi_map.entry(h).or_default();
            *slot = slot.checked_add(freq).ok_or_else(|| {
                bad(format!(
                    "{}:{}: cumulative bigram frequency overflows i32",
                    bi_path.display(),
                    n + 1
                ))
            })?;
        }
    }

    let mut word_count = 0usize;
    let buckets: Vec<WordBucket> = map
        .into_iter()
        .map(|(first, items)| {
            word_count += items.len();
            (first, items.into_iter().collect())
        })
        .collect();
    if word_count == 0 {
        return Err(bad(format!("{} lists no words", core_path.display())));
    }
    let bigrams: Vec<(i64, i32)> = bi_map.into_iter().collect();
    Ok(SmartCnData {
        buckets,
        bigrams,
        word_count,
    })
}

/// Minimal, bounds-checked reader for the Java `ObjectOutputStream` primitive/nested
/// arrays stored in Lucene's `coredict.mem` and `bigramdict.mem`.
struct JavaSerReader<'a> {
    b: &'a [u8],
    at: usize,
    handles: Vec<JavaHandle>,
}

#[derive(Clone)]
enum JavaHandle {
    Class(String),
    Array,
}

impl<'a> JavaSerReader<'a> {
    fn new(b: &'a [u8]) -> Result<Self> {
        if b.len() < 4 || b[..4] != [0xAC, 0xED, 0x00, 0x05] {
            return Err(bad("not a Java serialization stream"));
        }
        Ok(Self {
            b,
            at: 4,
            handles: Vec::new(),
        })
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| bad("truncated Java serialization stream"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16_be(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn i16_be(&mut self) -> Result<i16> {
        Ok(i16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn i32_be(&mut self) -> Result<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn i64_be(&mut self) -> Result<i64> {
        Ok(i64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.at)
    }

    fn check_array_len(&self, len: usize, elem_min_bytes: usize) -> Result<()> {
        if len
            .checked_mul(elem_min_bytes)
            .is_none_or(|need| need > self.remaining())
        {
            return Err(bad("array length runs past the end of Java stream"));
        }
        Ok(())
    }

    fn read_class_desc(&mut self) -> Result<Option<String>> {
        match self.u8()? {
            0x70 => Ok(None), // TC_NULL
            0x71 => {
                // TC_REFERENCE
                let raw = self.i32_be()?;
                let idx = raw
                    .checked_sub(0x007E_0000)
                    .and_then(|v| usize::try_from(v).ok());
                match idx.and_then(|i| self.handles.get(i)) {
                    Some(JavaHandle::Class(name)) => Ok(Some(name.clone())),
                    _ => Err(bad("invalid class handle in Java stream")),
                }
            }
            0x72 => {
                // TC_CLASSDESC
                let len = self.u16_be()? as usize;
                let name = std::str::from_utf8(self.take(len)?)
                    .map_err(|_| bad("non-UTF-8 class name in Java stream"))?
                    .to_string();
                let _uid = self.take(8)?;
                let _flags = self.u8()?;
                let field_count = self.u16_be()?;
                if field_count != 0 {
                    return Err(bad("unexpected object fields in Java array descriptor"));
                }
                self.handles.push(JavaHandle::Class(name.clone()));
                if self.u8()? != 0x78 {
                    return Err(bad("expected TC_ENDBLOCKDATA in Java class descriptor"));
                }
                // Java array class descriptors always have a null superclass (TC_NULL).
                if self.u8()? != 0x70 {
                    return Err(bad(
                        "unexpected non-null superclass in Java array descriptor",
                    ));
                }
                Ok(Some(name))
            }
            tc => Err(bad(format!(
                "unexpected Java class descriptor tag 0x{tc:02x}"
            ))),
        }
    }

    fn read_array_header(&mut self, expected: &str) -> Result<Option<usize>> {
        match self.u8()? {
            0x70 => Ok(None),
            0x75 => {
                let desc = self
                    .read_class_desc()?
                    .ok_or_else(|| bad("null array class descriptor"))?;
                if desc != expected {
                    return Err(bad(format!("expected Java array {expected}, found {desc}")));
                }
                self.handles.push(JavaHandle::Array);
                let len = self.i32_be()?;
                let len = usize::try_from(len)
                    .map_err(|_| bad("negative array length in Java stream"))?;
                Ok(Some(len))
            }
            tc => Err(bad(format!("expected TC_ARRAY or TC_NULL, got 0x{tc:02x}"))),
        }
    }

    fn read_i16_array(&mut self) -> Result<Vec<i16>> {
        let len = self
            .read_array_header("[S")?
            .ok_or_else(|| bad("null short[] in coredict.mem"))?;
        self.check_array_len(len, 2)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.i16_be()?);
        }
        Ok(out)
    }

    fn read_char_array_opt(&mut self) -> Result<Option<Vec<u16>>> {
        let Some(len) = self.read_array_header("[C")? else {
            return Ok(None);
        };
        self.check_array_len(len, 2)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.u16_be()?);
        }
        Ok(Some(out))
    }

    fn read_i32_array_opt(&mut self) -> Result<Option<Vec<i32>>> {
        let Some(len) = self.read_array_header("[I")? else {
            return Ok(None);
        };
        self.check_array_len(len, 4)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.i32_be()?);
        }
        Ok(Some(out))
    }

    fn read_i64_array(&mut self) -> Result<Vec<i64>> {
        let len = self
            .read_array_header("[J")?
            .ok_or_else(|| bad("null long[] in bigramdict.mem"))?;
        self.check_array_len(len, 8)?;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.i64_be()?);
        }
        Ok(out)
    }

    fn read_char_3d(&mut self) -> Result<CharTable3d> {
        let outer = self
            .read_array_header("[[[C")?
            .ok_or_else(|| bad("null char[][][] in coredict.mem"))?;
        self.check_array_len(outer, 1)?;
        let mut out = Vec::with_capacity(outer);
        for _ in 0..outer {
            let Some(mid) = self.read_array_header("[[C")? else {
                out.push(None);
                continue;
            };
            self.check_array_len(mid, 1)?;
            let mut bucket = Vec::with_capacity(mid);
            for _ in 0..mid {
                bucket.push(self.read_char_array_opt()?);
            }
            out.push(Some(bucket));
        }
        Ok(out)
    }

    fn read_i32_2d(&mut self) -> Result<Vec<Option<Vec<i32>>>> {
        let outer = self
            .read_array_header("[[I")?
            .ok_or_else(|| bad("null int[][] in coredict.mem"))?;
        self.check_array_len(outer, 1)?;
        let mut out = Vec::with_capacity(outer);
        for _ in 0..outer {
            out.push(self.read_i32_array_opt()?);
        }
        Ok(out)
    }
}

fn parse_mem_files(core_path: &Path, bi_path: &Path) -> Result<SmartCnData> {
    let core_bytes =
        std::fs::read(core_path).map_err(|e| bad(format!("{}: {e}", core_path.display())))?;
    let mut cr = JavaSerReader::new(&core_bytes)?;
    let word_index_table = cr.read_i16_array()?;
    let char_index_table = cr
        .read_char_array_opt()?
        .ok_or_else(|| bad("null charIndexTable in coredict.mem"))?;
    let char_table = cr.read_char_3d()?;
    let freq_table = cr.read_i32_2d()?;
    if word_index_table.len() != char_index_table.len() || char_table.len() != freq_table.len() {
        return Err(bad("mismatched table lengths in coredict.mem"));
    }

    let mut buckets: Vec<WordBucket> = Vec::new();
    let mut word_count = 0usize;
    for (&ch, &slot) in char_index_table.iter().zip(&word_index_table) {
        if ch == 0 || slot < 0 {
            continue;
        }
        let slot = slot as usize;
        let (Some(Some(words)), Some(Some(freqs))) = (char_table.get(slot), freq_table.get(slot))
        else {
            continue;
        };
        if words.len() != freqs.len() {
            return Err(bad(
                "word and frequency bucket length mismatch in coredict.mem",
            ));
        }
        let mut items: Vec<(Vec<u16>, i32)> = Vec::with_capacity(words.len());
        for (w, &f) in words.iter().zip(freqs) {
            if f < 0 {
                return Err(bad("negative word frequency in coredict.mem"));
            }
            let suffix = w.clone().unwrap_or_default();
            if suffix.len() > u16::MAX as usize {
                return Err(bad("word exceeds u16 suffix limit in coredict.mem"));
            }
            items.push((suffix, f));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        word_count += items.len();
        buckets.push((ch, items));
    }
    buckets.sort_by_key(|b| b.0);
    if word_count == 0 {
        return Err(bad("coredict.mem contains no words"));
    }

    let bi_bytes =
        std::fs::read(bi_path).map_err(|e| bad(format!("{}: {e}", bi_path.display())))?;
    let mut br = JavaSerReader::new(&bi_bytes)?;
    let hash_table = br.read_i64_array()?;
    let bi_freqs = br
        .read_i32_array_opt()?
        .ok_or_else(|| bad("null frequencyTable in bigramdict.mem"))?;
    if hash_table.len() != bi_freqs.len() {
        return Err(bad("mismatched table lengths in bigramdict.mem"));
    }
    let mut bigrams: Vec<(i64, i32)> = Vec::new();
    for (h, f) in hash_table.into_iter().zip(bi_freqs) {
        if h == 0 {
            continue;
        }
        if f < 0 {
            return Err(bad("negative bigram frequency in bigramdict.mem"));
        }
        bigrams.push((h, f));
    }
    bigrams.sort_by_key(|&(h, _)| h);

    Ok(SmartCnData {
        buckets,
        bigrams,
        word_count,
    })
}

pub(super) fn encode_body(data: &SmartCnData, out: &mut Vec<u8>) {
    out.extend_from_slice(&(data.buckets.len() as u32).to_le_bytes());
    for (first, items) in &data.buckets {
        out.extend_from_slice(&first.to_le_bytes());
        out.extend_from_slice(&(items.len() as u32).to_le_bytes());
        for (suffix, freq) in items {
            out.extend_from_slice(&(suffix.len() as u16).to_le_bytes());
            for &u in suffix {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out.extend_from_slice(&freq.to_le_bytes());
        }
    }
    out.extend_from_slice(&(data.bigrams.len() as u32).to_le_bytes());
    for &(h, f) in &data.bigrams {
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&f.to_le_bytes());
    }
}

pub(super) fn decode_body(r: &mut Reader<'_>) -> Result<SmartCnData> {
    let n_buckets = r.count(6)?;
    let mut buckets = Vec::with_capacity(n_buckets);
    let mut word_count = 0usize;
    let mut prev_first: Option<u16> = None;
    for _ in 0..n_buckets {
        let first = r.u16()?;
        if prev_first.is_some_and(|p| first <= p) {
            return Err(bad("SmartCN buckets are not strictly sorted"));
        }
        prev_first = Some(first);
        let n_items = r.count(6)?;
        let mut items = Vec::with_capacity(n_items);
        for _ in 0..n_items {
            let slen = r.u16()? as usize;
            let raw = r.take(slen * 2)?;
            let mut suffix = Vec::with_capacity(slen);
            for &chunk in raw.as_chunks::<2>().0 {
                suffix.push(u16::from_le_bytes(chunk));
            }
            let freq = r.i32()?;
            if freq < 0 {
                return Err(bad("negative word frequency in SmartCN dictionary"));
            }
            items.push((suffix, freq));
        }
        word_count += items.len();
        buckets.push((first, items));
    }
    let n_bigrams = r.count(12)?;
    let mut bigrams = Vec::with_capacity(n_bigrams);
    let mut prev_hash: Option<i64> = None;
    for _ in 0..n_bigrams {
        let h = r.i64()?;
        let f = r.i32()?;
        if f < 0 {
            return Err(bad("negative bigram frequency in SmartCN dictionary"));
        }
        if prev_hash.is_some_and(|p| h <= p) {
            return Err(bad("SmartCN bigrams are not strictly sorted"));
        }
        prev_hash = Some(h);
        bigrams.push((h, f));
    }
    Ok(SmartCnData {
        buckets,
        bigrams,
        word_count,
    })
}

// ------------------------------------------------------------------ segmentation

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Delimiter,
    Letter,
    Number,
    Hanzi,
    SpaceLike,
    FullWidthLetter,
    FullWidthNumber,
    Other,
    Surrogate,
}

fn char_kind(ch: u16) -> CharKind {
    if (0xD800..=0xDFFF).contains(&ch) {
        return CharKind::Surrogate;
    }
    if (0x4E00..=0x9FA5).contains(&ch) {
        return CharKind::Hanzi;
    }
    if (0x0041..=0x005A).contains(&ch) || (0x0061..=0x007A).contains(&ch) {
        return CharKind::Letter;
    }
    if (0x0030..=0x0039).contains(&ch) {
        return CharKind::Number;
    }
    if matches!(ch, 0x0020 | 0x0009 | 0x000D | 0x000A | 0x3000) {
        return CharKind::SpaceLike;
    }
    if (0x0021..=0x00BB).contains(&ch)
        || (0x2010..=0x2642).contains(&ch)
        || (0x3001..=0x301E).contains(&ch)
    {
        return CharKind::Delimiter;
    }
    if (0xFF21..=0xFF3A).contains(&ch) || (0xFF41..=0xFF5A).contains(&ch) {
        return CharKind::FullWidthLetter;
    }
    if (0xFF10..=0xFF19).contains(&ch) {
        return CharKind::FullWidthNumber;
    }
    if (0xFE30..=0xFF63).contains(&ch) {
        return CharKind::Delimiter;
    }
    CharKind::Other
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordKind {
    SentenceBegin,
    SentenceEnd,
    ChineseWord,
    String,
    Number,
    Delimiter,
    FullWidthNumber,
    FullWidthString,
}

struct SegToken {
    chars: Vec<u16>,
    start: isize,
    end: isize,
    kind: WordKind,
    weight: i32,
    index: usize,
}

fn segment_sentence(dict: &SmartCnData, sentence: &[u16]) -> Vec<(usize, usize, String)> {
    let length = sentence.len();
    let types: Vec<CharKind> = sentence.iter().map(|&c| char_kind(c)).collect();

    // SegGraph: start offset (-1..=length) -> tokens starting there.
    // Slot `s + 1` stores tokens with `start == s`.
    let mut table: Vec<Vec<SegToken>> = (0..=length + 1).map(|_| Vec::new()).collect();
    let mut add_tok = |chars: Vec<u16>, start: isize, end: isize, kind: WordKind, weight: i32| {
        let slot = (start + 1) as usize;
        table[slot].push(SegToken {
            chars,
            start,
            end,
            kind,
            weight,
            index: 0,
        });
    };

    let mut i = 0;
    let mut word_buf: Vec<u16> = Vec::new();
    while i < length {
        match types[i] {
            CharKind::SpaceLike => {
                i += 1;
            }
            CharKind::Surrogate => {
                let count = if i + 1 < length
                    && (0xD800..=0xDBFF).contains(&sentence[i])
                    && (0xDC00..=0xDFFF).contains(&sentence[i + 1])
                {
                    2
                } else {
                    1
                };
                add_tok(
                    sentence[i..i + count].to_vec(),
                    i as isize,
                    (i + count) as isize,
                    WordKind::ChineseWord,
                    0,
                );
                i += count;
            }
            CharKind::Hanzi => {
                let mut j = i + 1;
                word_buf.clear();
                word_buf.push(sentence[i]);
                let single_freq = dict.word_frequency(&word_buf);
                add_tok(
                    word_buf.clone(),
                    i as isize,
                    j as isize,
                    WordKind::ChineseWord,
                    single_freq,
                );

                let mut found_idx = dict.prefix_match(&word_buf, 0);
                while j <= length
                    && let Some(idx) = found_idx
                {
                    if word_buf.len() > 1 && dict.is_equal(&word_buf, idx) {
                        let freq = dict.word_frequency(&word_buf);
                        add_tok(
                            word_buf.clone(),
                            i as isize,
                            j as isize,
                            WordKind::ChineseWord,
                            freq,
                        );
                    }
                    while j < length && types[j] == CharKind::SpaceLike {
                        j += 1;
                    }
                    if j < length && types[j] == CharKind::Hanzi {
                        word_buf.push(sentence[j]);
                        found_idx = dict.prefix_match(&word_buf, idx);
                        j += 1;
                    } else {
                        break;
                    }
                }
                i += 1;
            }
            CharKind::FullWidthLetter | CharKind::Letter => {
                let mut has_fw = types[i] == CharKind::FullWidthLetter;
                let mut j = i + 1;
                while j < length && matches!(types[j], CharKind::Letter | CharKind::FullWidthLetter)
                {
                    if types[j] == CharKind::FullWidthLetter {
                        has_fw = true;
                    }
                    j += 1;
                }
                let freq = dict.word_frequency(&STRING_SENTINEL);
                add_tok(
                    STRING_SENTINEL.to_vec(),
                    i as isize,
                    j as isize,
                    if has_fw {
                        WordKind::FullWidthString
                    } else {
                        WordKind::String
                    },
                    freq,
                );
                i = j;
            }
            CharKind::FullWidthNumber | CharKind::Number => {
                let mut has_fw = types[i] == CharKind::FullWidthNumber;
                let mut j = i + 1;
                while j < length && matches!(types[j], CharKind::Number | CharKind::FullWidthNumber)
                {
                    if types[j] == CharKind::FullWidthNumber {
                        has_fw = true;
                    }
                    j += 1;
                }
                let freq = dict.word_frequency(&NUMBER_SENTINEL);
                add_tok(
                    NUMBER_SENTINEL.to_vec(),
                    i as isize,
                    j as isize,
                    if has_fw {
                        WordKind::FullWidthNumber
                    } else {
                        WordKind::Number
                    },
                    freq,
                );
                i = j;
            }
            CharKind::Delimiter => {
                add_tok(
                    vec![sentence[i]],
                    i as isize,
                    (i + 1) as isize,
                    WordKind::Delimiter,
                    MAX_FREQUENCE_I32,
                );
                i += 1;
            }
            CharKind::Other => {
                let freq = dict.word_frequency(&STRING_SENTINEL);
                add_tok(
                    STRING_SENTINEL.to_vec(),
                    i as isize,
                    (i + 1) as isize,
                    WordKind::String,
                    freq,
                );
                i += 1;
            }
        }
    }

    // SENTENCE_BEGIN (-1..0) and SENTENCE_END (length..length+1)
    add_tok(
        START_SENTINEL.to_vec(),
        -1,
        0,
        WordKind::SentenceBegin,
        dict.word_frequency(&START_SENTINEL),
    );
    add_tok(
        END_SENTINEL.to_vec(),
        length as isize,
        (length + 1) as isize,
        WordKind::SentenceEnd,
        dict.word_frequency(&END_SENTINEL),
    );

    // Index all tokens ordered by start offset (-1..=length).
    let mut ordered: Vec<SegToken> = Vec::new();
    let mut slot_range: Vec<(usize, usize)> = vec![(0, 0); table.len()];
    for (slot, bucket) in table.into_iter().enumerate() {
        let start_idx = ordered.len();
        for mut tok in bucket {
            tok.index = ordered.len();
            ordered.push(tok);
        }
        slot_range[slot] = (start_idx, ordered.len());
    }

    let node_count = ordered.len();
    if node_count <= 2 {
        return Vec::new();
    }

    // BiSegGraph + Viterbi shortest path from node 0 (SENTENCE_BEGIN) to node_count - 1
    // (SENTENCE_END). Because slots are ordered by start index and every transition goes to
    // `next_slot >= t1.end + 1 > slot`, nodes are already in topological order, so edges can
    // be relaxed directly in O(nodes) memory without materializing the O(L^3) edge graph.
    let mut dist = vec![f64::MAX; node_count];
    let mut prev = vec![0usize; node_count];
    dist[0] = 0.0;
    let mut id_buf: Vec<u16> = Vec::with_capacity(32);

    for slot in 0..slot_range.len() - 1 {
        let (a, b) = slot_range[slot];
        if a == b {
            continue;
        }
        for t1_idx in a..b {
            let base = dist[t1_idx];
            if base == f64::MAX {
                continue;
            }
            let t1 = &ordered[t1_idx];
            let one_word_freq = t1.weight as f64;
            let mut next_slot = (t1.end + 1) as usize;
            while next_slot < slot_range.len() && slot_range[next_slot].0 == slot_range[next_slot].1
            {
                next_slot += 1;
            }
            if next_slot >= slot_range.len() {
                break;
            }
            let (na, nb) = slot_range[next_slot];
            for t2_idx in na..nb {
                let t2 = &ordered[t2_idx];
                id_buf.clear();
                id_buf.extend_from_slice(&t1.chars);
                id_buf.push(WORD_SEGMENT_CHAR);
                id_buf.extend_from_slice(&t2.chars);
                let word_pair_freq = dict.bigram_frequency(&id_buf) as f64;
                let weight = -(SMOOTH * (1.0 + one_word_freq) / MAX_FREQUENCE
                    + (1.0 - SMOOTH)
                        * ((1.0 - TINY_DOUBLE) * word_pair_freq / (1.0 + one_word_freq)
                            + TINY_DOUBLE))
                    .ln();
                let candidate = base + weight;
                if candidate < dist[t2_idx] {
                    dist[t2_idx] = candidate;
                    prev[t2_idx] = t1_idx;
                }
            }
        }
    }

    // Reconstruct shortest path, dropping SENTENCE_BEGIN (0) and SENTENCE_END (node_count - 1).
    let mut path = Vec::new();
    let mut cur = prev[node_count - 1];
    while cur != 0 {
        path.push(cur);
        cur = prev[cur];
    }
    path.reverse();

    // WordSegmenter.convertSegToken + SegTokenFilter
    let mut out = Vec::with_capacity(path.len());
    for idx in path {
        let tok = &ordered[idx];
        let s = tok.start as usize;
        let e = tok.end as usize;
        let mut chars: Vec<u16> = match tok.kind {
            WordKind::String
            | WordKind::Number
            | WordKind::FullWidthNumber
            | WordKind::FullWidthString => sentence[s..e].to_vec(),
            WordKind::Delimiter => vec![b',' as u16],
            _ => tok.chars.clone(),
        };
        match tok.kind {
            WordKind::FullWidthNumber | WordKind::FullWidthString => {
                for c in &mut chars {
                    if *c >= 0xFF10 {
                        *c -= 0xFEE0;
                    }
                    if (0x0041..=0x005A).contains(c) {
                        *c += 0x0020;
                    }
                }
            }
            WordKind::String => {
                for c in &mut chars {
                    if (0x0041..=0x005A).contains(c) {
                        *c += 0x0020;
                    }
                }
            }
            _ => {}
        }
        let text = String::from_utf16_lossy(&chars);
        out.push((s, e, text));
    }
    out
}

// ------------------------------------------------------------------ sentence breaking

fn is_safe_end(u: u16) -> bool {
    matches!(u, 0x000D | 0x000A | 0x0085 | 0x2028 | 0x2029)
}

/// Splits `units` into `SegmentingTokenizerBase`-style 1,024-UTF-16-unit chunks, breaking
/// at the last `isSafeEnd` character when more text follows.
fn split_buffers(units: &[u16]) -> Vec<(usize, usize)> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < units.len() {
        let end = (start + BUFFER_MAX).min(units.len());
        if end == units.len() {
            chunks.push((start, end));
            break;
        }
        let slice = &units[start..end];
        let usable = slice
            .iter()
            .rposition(|&u| is_safe_end(u))
            .map_or(slice.len(), |i| i + 1);
        chunks.push((start, start + usable));
        start += usable;
    }
    chunks
}

/// Simplified UAX #29 Sentence Break property matching `BreakIterator.getSentenceInstance(Locale.ROOT)`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Sb {
    Sep,
    Extend,
    Sp,
    Lower,
    Upper,
    OLetter,
    Numeric,
    ATerm,
    STerm,
    Close,
    SContinue,
    Other,
}

fn sb_class(c: char) -> Sb {
    match c {
        // Java 17's `BreakIterator.getSentenceInstance(Locale.ROOT)` treats `\r`, `\n`,
        // U+0085, and U+2028 as whitespace (`Sp`), breaking sentences only on U+2029.
        '\u{2029}' => Sb::Sep,
        '.' | '\u{2024}' | '\u{FE52}' | '\u{FF0E}' => Sb::ATerm,
        '!'
        | '?'
        | '\u{0589}'
        | '\u{061D}'
        | '\u{061E}'
        | '\u{061F}'
        | '\u{06D4}'
        | '\u{0700}'..='\u{0702}'
        | '\u{0964}'
        | '\u{0965}'
        | '\u{104A}'
        | '\u{104B}'
        | '\u{1362}'
        | '\u{1367}'
        | '\u{1368}'
        | '\u{166E}'
        | '\u{1803}'
        | '\u{1809}'
        | '\u{1944}'
        | '\u{1945}'
        | '\u{203C}'
        | '\u{203D}'
        | '\u{2047}'..='\u{2049}'
        | '\u{3002}'
        | '\u{FE56}'
        | '\u{FE57}'
        | '\u{FF01}'
        | '\u{FF1F}'
        | '\u{FF61}' => Sb::STerm,
        ',' | '-' | ':' | '\u{055D}' | '\u{060C}' | '\u{060D}' | '\u{07F8}' | '\u{1802}'
        | '\u{1808}' | '\u{2013}' | '\u{2014}' | '\u{3001}' | '\u{FE10}' | '\u{FE11}'
        | '\u{FE13}' | '\u{FE31}' | '\u{FE32}' | '\u{FE50}' | '\u{FE51}' | '\u{FE55}'
        | '\u{FE58}' | '\u{FE63}' | '\u{FF0C}' | '\u{FF0D}' | '\u{FF1A}' | '\u{FF64}' => {
            Sb::SContinue
        }
        '"'
        | '\''
        | '('
        | ')'
        | '['
        | ']'
        | '{'
        | '}'
        | '\u{00AB}'
        | '\u{00BB}'
        | '\u{2018}'..='\u{201F}'
        | '\u{2039}'
        | '\u{203A}'
        | '\u{3008}'..='\u{3011}'
        | '\u{3014}'..='\u{301F}'
        | '\u{FF08}'
        | '\u{FF09}'
        | '\u{FF3B}'
        | '\u{FF3D}'
        | '\u{FF5B}'
        | '\u{FF5D}'
        | '\u{FF5F}'
        | '\u{FF60}'
        | '\u{FF62}'
        | '\u{FF63}' => Sb::Close,
        '\u{0009}'
        | '\u{000A}'
        | '\u{000B}'
        | '\u{000C}'
        | '\u{000D}'
        | ' '
        | '\u{0085}'
        | '\u{00A0}'
        | '\u{1680}'
        | '\u{2000}'..='\u{200A}'
        | '\u{2028}'
        | '\u{202F}'
        | '\u{205F}'
        | '\u{3000}' => Sb::Sp,
        '\u{200C}' | '\u{200D}' | '\u{0300}'..='\u{036F}' => Sb::Extend,
        _ if c.is_ascii_digit() || c.is_numeric() => Sb::Numeric,
        _ if c.is_lowercase() => Sb::Lower,
        _ if c.is_uppercase() => Sb::Upper,
        _ if c.is_alphabetic() => Sb::OLetter,
        _ => Sb::Other,
    }
}

/// Splits a UTF-16 chunk into sentence ranges `(start, end)` following UAX #29 SB rules
/// (`BreakIterator.getSentenceInstance(Locale.ROOT)`).
fn split_sentences(chunk: &[u16]) -> Vec<(usize, usize)> {
    if chunk.is_empty() {
        return Vec::new();
    }
    // Decode UTF-16 chunk into (u16_offset, u16_len, Sb) items.
    let mut items: Vec<(usize, usize, Sb)> = Vec::with_capacity(chunk.len());
    let mut i = 0;
    while i < chunk.len() {
        let u = chunk[i];
        if (0xD800..=0xDBFF).contains(&u)
            && i + 1 < chunk.len()
            && (0xDC00..=0xDFFF).contains(&chunk[i + 1])
        {
            let cp = 0x10000 + (((u as u32 - 0xD800) << 10) | (chunk[i + 1] as u32 - 0xDC00));
            let c = char::from_u32(cp).unwrap_or('\u{FFFD}');
            items.push((i, 2, sb_class(c)));
            i += 2;
        } else {
            let c = char::from_u32(u as u32).unwrap_or('\u{FFFD}');
            items.push((i, 1, sb_class(c)));
            i += 1;
        }
    }

    let n = items.len();
    // Helper: skip Extend/Format backwards (SB5).
    let prev_non_ext = |mut k: usize| -> Option<usize> {
        loop {
            if items[k].2 != Sb::Extend {
                return Some(k);
            }
            if k == 0 {
                return None;
            }
            k -= 1;
        }
    };
    let is_para_sep = |s: Sb| s == Sb::Sep;
    let is_sa_term = |s: Sb| matches!(s, Sb::ATerm | Sb::STerm);

    let mut sentences = Vec::new();
    let mut sent_start = 0usize;

    for pos in 1..n {
        let left = items[pos - 1].2;
        let right = items[pos].2;

        // SB4: ParaSep ÷ Any
        if is_para_sep(left) {
            sentences.push((sent_start, items[pos].0));
            sent_start = items[pos].0;
            continue;
        }
        // SB5: X × Extend
        if right == Sb::Extend {
            continue;
        }
        let Some(p) = prev_non_ext(pos - 1) else {
            continue;
        };
        let lp = items[p].2;

        // SB6: ATerm × Numeric
        if lp == Sb::ATerm && right == Sb::Numeric {
            continue;
        }
        // SB7: (Upper | Lower) ATerm × Upper
        if lp == Sb::ATerm
            && right == Sb::Upper
            && p > 0
            && let Some(pp) = prev_non_ext(p - 1)
            && matches!(items[pp].2, Sb::Upper | Sb::Lower)
        {
            continue;
        }
        // Check if we are after SATerm Close* Sp*
        let mut back = p;
        let mut saw_sp = false;
        while items[back].2 == Sb::Sp {
            saw_sp = true;
            if back == 0 {
                break;
            }
            match prev_non_ext(back - 1) {
                Some(b) => back = b,
                None => break,
            }
        }
        let mut saw_close = false;
        while items[back].2 == Sb::Close {
            saw_close = true;
            if back == 0 {
                break;
            }
            match prev_non_ext(back - 1) {
                Some(b) => back = b,
                None => break,
            }
        }
        let term = items[back].2;
        if !is_sa_term(term) {
            continue;
        }
        let _ = saw_close;

        // SB8: ATerm Close* Sp* × (¬(OLetter | Upper | Lower | ParaSep | SATerm))* Lower
        if term == Sb::ATerm {
            let mut f = pos;
            let mut found_lower = false;
            while f < n {
                let c = items[f].2;
                if c == Sb::Extend {
                    f += 1;
                    continue;
                }
                if c == Sb::Lower {
                    found_lower = true;
                    break;
                }
                if matches!(c, Sb::OLetter | Sb::Upper) || is_para_sep(c) || is_sa_term(c) {
                    break;
                }
                f += 1;
            }
            if found_lower {
                continue;
            }
        }
        // SB8a: SATerm Close* Sp* × (SContinue | SATerm)
        if right == Sb::SContinue || is_sa_term(right) {
            continue;
        }
        // SB9: SATerm Close* × (Close | Sp | ParaSep)
        if !saw_sp && (right == Sb::Close || right == Sb::Sp || is_para_sep(right)) {
            continue;
        }
        // SB10: SATerm Close* Sp* × (Sp | ParaSep)
        if right == Sb::Sp || is_para_sep(right) {
            continue;
        }
        // SB11: SATerm Close* Sp* ParaSep? ÷ Any
        sentences.push((sent_start, items[pos].0));
        sent_start = items[pos].0;
    }

    if sent_start < chunk.len() {
        sentences.push((sent_start, chunk.len()));
    }
    sentences
}

/// Analyzes `text` with Lucene's `SmartChineseAnalyzer`: sentence segmentation, HMM word
/// segmentation, full-width/Basic-Latin normalization, Porter stemming, and default
/// punctuation stop-word filtering (leaving position gaps).
pub(super) fn smart_chinese(dict: &SmartCnData, text: &str) -> Vec<Token> {
    // Build UTF-16 code units with their source UTF-8 byte ranges.
    let mut units: Vec<u16> = Vec::with_capacity(text.len());
    let mut origin: Vec<(usize, usize)> = Vec::with_capacity(text.len());
    let mut buf = [0u16; 2];
    for (at, c) in text.char_indices() {
        let end = at + c.len_utf8();
        for &u in c.encode_utf16(&mut buf).iter() {
            units.push(u);
            origin.push((at, end));
        }
    }
    if units.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut position = 0usize;

    for (buf_start, buf_end) in split_buffers(&units) {
        let chunk = &units[buf_start..buf_end];
        for (sent_start, sent_end) in split_sentences(chunk) {
            let sent = &chunk[sent_start..sent_end];
            let base = buf_start + sent_start;
            for (s, e, raw_term) in segment_sentence(dict, sent) {
                let stemmed = porter::stem(&raw_term);
                if is_stop_word(&stemmed) {
                    position += 1;
                    continue;
                }
                let abs_s = base + s;
                let abs_e = base + e;
                let offset_from = origin[abs_s].0;
                let offset_to = origin[abs_e - 1].1;
                out.push(Token {
                    offset_from,
                    offset_to,
                    position,
                    text: stemmed,
                    position_length: 1,
                });
                position += 1;
            }
        }
    }
    out
}
