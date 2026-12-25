//! Dictionary segmentation of Chinese, Japanese and Korean text for the `ja-dict`,
//! `zh-dict` and `ko-dict` analyzers (cargo feature `text-cjk-dict`).
//!
//! A dictionary lists words with costs, and the text between two word boundaries is cut
//! into the sequence of words whose summed costs are the lowest, found by the Viterbi
//! algorithm over the lattice of every word that starts at every character. This is how
//! MeCab, and after it Lucene's Kuromoji (Japanese) and Nori (Korean), segment text.
//!
//! * `ja-dict` reads a MeCab dictionary laid out as IPADIC: lexicon files of
//!   `surface,left id,right id,cost,` and nine features (four parts of speech, two
//!   inflection fields, the base form and two readings), `matrix.def` with the cost of
//!   each pair of adjacent ids, and `char.def` and `unk.def` for the words the lexicon
//!   lacks. Its text is segmented as Kuromoji's `JapaneseAnalyzer` segments and filters
//!   it, in search mode ([`morph`]).
//! * `ko-dict` reads a MeCab dictionary laid out as mecab-ko-dic, whose features are the
//!   part of speech, a semantic class, the final consonant, the reading, the type, the
//!   first and last parts of speech and the expression. Its text is segmented as Nori's
//!   `KoreanAnalyzer` segments and filters it ([`morph`]).
//! * `zh-dict` reads a word list with frequencies, one `word frequency [tag]` per line,
//!   as jieba's `dict.txt` is laid out. A word costs the negative logarithm of its share
//!   of all occurrences, and a character the list lacks costs as a word seen once. Only
//!   runs of adjacent Han, Hiragana, Katakana and Hangul words, as Lucene's tokenizer
//!   finds them ([`super::standard`]), are segmented, after their widths are folded as
//!   Lucene's CJK width filter folds them. Other words pass through whole.
//!
//! MeCab sources are read as Lucene's dictionary builders read them, in EUC-JP for
//! IPADIC and UTF-8 for mecab-ko-dic. The seven JIS X 0208 characters that the WHATWG
//! decoder maps as Windows does are mapped back to the characters Java's decoder gives.
//!
//! A dictionary is compiled from its source files into one file, `<name>.sdict`, whose
//! format starts with a magic number and a version. A reader refuses a version it does
//! not know, and the file ends with the SHA-256 of what precedes it, which the reader
//! checks. The index configuration records that hash, so a changed dictionary is not
//! read silently into an index built with another.

use crate::DictError as Error;
type Result<T> = std::result::Result<T, Error>;
use sha2::Digest;
use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use tantivy::tokenizer::{Token, Tokenizer};
use tantivy_fst::raw::Fst;

mod fst_check;
#[rustfmt::skip]
mod java_tables;
mod morph;
mod smartcn;
mod user;

pub use user::UserDictionary;

/// Kuromoji's segmentation mode for `ja-dict`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum JapaneseMode {
    /// Pure Viterbi segmentation without compound splitting or unknown-word unigrams.
    Normal,
    /// Search mode (Lucene's default): penalizes and splits long compounds.
    #[default]
    Search,
    /// Extended mode: search mode plus unigram splitting of unknown words.
    Extended,
}

impl JapaneseMode {
    /// The Kuromoji mode implied by an analyzer name (`ja-dict`, `ja-dict-normal`,
    /// `ja-dict-extended`).
    pub fn of_name(name: &str) -> JapaneseMode {
        match name {
            "ja-dict-normal" => JapaneseMode::Normal,
            "ja-dict-extended" => JapaneseMode::Extended,
            _ => JapaneseMode::Search,
        }
    }
}

/// The current version of the compiled dictionary format. Readers accept format versions
/// 1 (IPADIC, mecab-ko-dic, frequency word list) and 2 (adds SmartChineseAnalyzer) and
/// refuse any other version.
pub const FORMAT_VERSION: u32 = 2;
const MAGIC: &[u8; 8] = b"SPKSDICT";
/// A string id that stands for no string.
const NONE: u32 = u32::MAX;
/// The kinds of a mecab-ko-dic word: a plain one, a compound, an inflected word and a
/// preanalyzed one.
const KIND_MORPHEME: u8 = 0;
const KIND_COMPOUND: u8 = 1;
const KIND_INFLECT: u8 = 2;
const KIND_PREANALYSIS: u8 = 3;
/// MeCab's longest group of unknown characters.
const MAX_GROUP: usize = 24;

/// How a dictionary's source is laid out, which fixes its features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// MeCab's IPADIC, for `ja-dict`
    Ipadic = 1,
    /// mecab-ko-dic, for `ko-dict`
    KoDic = 2,
    /// a word list with frequencies, for legacy `zh-dict`
    Frequency = 3,
    /// Lucene's SmartChineseAnalyzer word + bigram dictionary, for `zh-dict`
    SmartCn = 4,
}

impl Layout {
    /// The default layout of a canonical installable dictionary (`ja-dict`, `ko-dict`,
    /// or `zh-dict`). Mode aliases such as `ja-dict-normal` and `ja-dict-extended` share
    /// `ja-dict.sdict` and are accepted by [`Layout::matches_name`] and [`load`].
    pub fn of(name: &str) -> Option<Layout> {
        match name {
            "ja-dict" => Some(Layout::Ipadic),
            "ko-dict" => Some(Layout::KoDic),
            "zh-dict" => Some(Layout::Frequency),
            _ => None,
        }
    }

    /// Whether a compiled dictionary with this layout can serve analyzer `name`.
    /// `zh-dict` accepts both [`Layout::SmartCn`] and [`Layout::Frequency`].
    pub fn matches_name(self, name: &str) -> bool {
        match name {
            "ja-dict" | "ja-dict-normal" | "ja-dict-extended" => self == Layout::Ipadic,
            "ko-dict" => self == Layout::KoDic,
            "zh-dict" => matches!(self, Layout::SmartCn | Layout::Frequency),
            _ => false,
        }
    }

    fn from_u8(b: u8) -> Option<Layout> {
        match b {
            1 => Some(Layout::Ipadic),
            2 => Some(Layout::KoDic),
            3 => Some(Layout::Frequency),
            4 => Some(Layout::SmartCn),
            _ => None,
        }
    }
}

/// The installed `.sdict` stem shared by an analyzer name (`ja-dict-normal` and
/// `ja-dict-extended` share `ja-dict.sdict`).
fn base_dict_name(name: &str) -> &str {
    match name {
        "ja-dict-normal" | "ja-dict-extended" => "ja-dict",
        other => other,
    }
}

fn bad(msg: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("text dictionary: {msg}"))
}

/// A word of the dictionary: its connection ids, its cost and its features.
#[derive(Clone, Copy, Debug)]
struct Entry {
    left: u16,
    right: u16,
    cost: i16,
    /// the part of speech as one string (string id): IPADIC's four levels joined by
    /// `-`, or the first part of speech of a mecab-ko-dic word, as Nori reads them
    pos: u32,
    /// the base form of an inflected Japanese word, or the Hangul reading of a Korean
    /// word written otherwise, or NONE
    base: u32,
    /// the parts of a Korean compound or the morphemes of an inflected or preanalyzed
    /// word, `form/POS/*` joined by `+`, or NONE
    parts: u32,
    /// the kind of a Korean word (`KIND_*`)
    kind: u8,
}

/// A character category of `char.def`.
#[derive(Clone, Debug)]
struct Category {
    name: String,
    /// look for unknown words even where the lexicon has words
    invoke: bool,
    /// make one unknown word of the whole run of the category
    group: bool,
    /// make unknown words of 1 to `length` characters
    length: u8,
}

/// The most character categories a dictionary holds: a range names its categories in a
/// 32-bit mask.
const MAX_CATEGORIES: usize = 32;

/// The source of a dictionary, parsed: what the compiled file holds.
#[derive(Default)]
struct Parts {
    strings: Vec<String>,
    entries: Vec<Entry>,
    /// surface → the entries' range in `entries` (sorted by surface)
    words: BTreeMap<String, (u32, u32)>,
    matrix: (u16, u16, Vec<i16>),
    categories: Vec<Category>,
    /// code point ranges in order, each with its categories (a bit mask) and the
    /// default one; a later range overrides an earlier one
    ranges: Vec<(u32, u32, u32, u8)>,
    /// per category, the range of its unknown-word entries in `entries`
    unknown: Vec<(u32, u32)>,
}

struct Interner {
    strings: Vec<String>,
    ids: std::collections::HashMap<String, u32>,
}

impl Interner {
    fn new() -> Self {
        Interner {
            strings: Vec::new(),
            ids: Default::default(),
        }
    }

    fn id(&mut self, s: &str) -> u32 {
        if let Some(&i) = self.ids.get(s) {
            return i;
        }
        let i = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.ids.insert(s.to_string(), i);
        i
    }
}

/// Splits a MeCab CSV line, where a field may be quoted with `"`.
fn csv_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// The text of a source file, in UTF-8 or else EUC-JP (IPADIC's encoding).
fn read_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(|e| bad(format!("{}: {e}", path.display())))?;
    match String::from_utf8(bytes) {
        Ok(s) => Ok(s),
        Err(e) => {
            let (s, _, errors) = encoding_rs::EUC_JP.decode(e.as_bytes());
            if errors {
                return Err(bad(format!(
                    "{} is neither UTF-8 nor EUC-JP",
                    path.display()
                )));
            }
            // the decoder follows the WHATWG table, which maps seven JIS X 0208
            // characters as Windows does; Java, whose decoder built Lucene's
            // dictionaries, keeps the JIS ones
            Ok(s.chars()
                .map(|c| match c {
                    '\u{2015}' => '\u{2014}',
                    '\u{FF5E}' => '\u{301C}',
                    '\u{2225}' => '\u{2016}',
                    '\u{FF0D}' => '\u{2212}',
                    '\u{FFE0}' => '\u{00A2}',
                    '\u{FFE1}' => '\u{00A3}',
                    '\u{FFE2}' => '\u{00AC}',
                    c => c,
                })
                .collect())
        }
    }
}

/// An entry of a lexicon or `unk.def` line from its fields after the surface.
fn entry_of(
    surface: &str,
    f: &[String],
    layout: Layout,
    strings: &mut Interner,
    at: &str,
) -> Result<Entry> {
    let num = |i: usize| -> Result<i64> {
        f.get(i)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .ok_or_else(|| bad(format!("{at}: field {} is not a number", i + 2)))
    };
    let (left, right, cost) = (num(0)?, num(1)?, num(2)?);
    if !(0..=u16::MAX as i64).contains(&left) || !(0..=u16::MAX as i64).contains(&right) {
        return Err(bad(format!("{at}: connection id out of range")));
    }
    let cost = cost.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
    let feat = |i: usize| f.get(3 + i).map(String::as_str).unwrap_or("*");
    let mut kind = KIND_MORPHEME;
    let (pos, base, parts) = match layout {
        Layout::Ipadic => {
            let pos: Vec<&str> = (0..4).map(feat).filter(|p| *p != "*").collect();
            let base = feat(6);
            (
                strings.id(&pos.join("-")),
                if base == "*" { NONE } else { strings.id(base) },
                NONE,
            )
        }
        Layout::KoDic => {
            // as Nori's dictionary builder reads the features
            kind = match feat(4).to_ascii_lowercase().as_str() {
                "compound" => KIND_COMPOUND,
                "inflect" => KIND_INFLECT,
                "preanalysis" => KIND_PREANALYSIS,
                _ => KIND_MORPHEME,
            };
            let left_pos = if kind == KIND_MORPHEME || kind == KIND_COMPOUND || feat(5) == "*" {
                feat(0)
            } else {
                feat(5)
            };
            let reading = feat(3);
            let base = if kind == KIND_MORPHEME && reading != "*" && reading != surface {
                strings.id(reading)
            } else {
                NONE
            };
            let parts = if kind != KIND_MORPHEME && feat(7) != "*" {
                strings.id(feat(7))
            } else {
                NONE
            };
            (strings.id(left_pos), base, parts)
        }
        Layout::Frequency | Layout::SmartCn => (NONE, NONE, NONE),
    };
    Ok(Entry {
        left: left as u16,
        right: right as u16,
        cost,
        pos,
        base,
        parts,
        kind,
    })
}

/// Parses a MeCab source dictionary: every `*.csv` in `dir`, `matrix.def`, `char.def`
/// and `unk.def`.
fn parse_mecab(dir: &Path, layout: Layout) -> Result<Parts> {
    let mut strings = Interner::new();
    let mut words: BTreeMap<String, Vec<Entry>> = BTreeMap::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| bad(format!("{}: {e}", dir.display())))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("csv")))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(bad(format!(
            "{} has no lexicon (*.csv) files",
            dir.display()
        )));
    }
    for file in &files {
        let text = read_text(file)?;
        for (n, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let f = csv_fields(line);
            let at = format!("{}:{}", file.display(), n + 1);
            if f.len() < 4 || f[0].is_empty() {
                return Err(bad(format!("{at}: expected surface,left,right,cost,…")));
            }
            let e = entry_of(&f[0], &f[1..], layout, &mut strings, &at)?;
            words.entry(f[0].clone()).or_default().push(e);
        }
    }
    // matrix.def: "size1 size2", then "right-id left-id cost" lines
    let matrix_text = read_text(&dir.join("matrix.def"))?;
    let mut lines = matrix_text.lines();
    let dims: Vec<usize> = lines
        .next()
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    let [r, l] = dims[..] else {
        return Err(bad("matrix.def does not start with its two sizes"));
    };
    if r == 0 || l == 0 || r > u16::MAX as usize || l > u16::MAX as usize {
        return Err(bad("matrix.def has sizes out of range"));
    }
    let mut costs = vec![0i16; r * l];
    for (n, line) in lines.enumerate() {
        let v: Vec<i64> = line
            .split_whitespace()
            .filter_map(|v| v.parse().ok())
            .collect();
        match v[..] {
            [] => {}
            [a, b, c] if (0..r as i64).contains(&a) && (0..l as i64).contains(&b) => {
                costs[a as usize * l + b as usize] =
                    c.clamp(i16::MIN as i64, i16::MAX as i64) as i16;
            }
            _ => return Err(bad(format!("matrix.def:{}: bad line", n + 2))),
        }
    }
    let (categories, ranges) = parse_char_def(&read_text(&dir.join("char.def"))?)?;
    // unk.def: lexicon lines whose surface is a category name
    let mut unk: Vec<Vec<Entry>> = vec![Vec::new(); categories.len()];
    let unk_text = read_text(&dir.join("unk.def"))?;
    for (n, line) in unk_text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let f = csv_fields(line);
        let at = format!("unk.def:{}", n + 1);
        let Some(c) = categories.iter().position(|c| c.name == f[0]) else {
            return Err(bad(format!("{at}: unknown category {:?}", f[0])));
        };
        unk[c].push(entry_of(&f[0], &f[1..], layout, &mut strings, &at)?);
    }
    // a character of a category without unknown words could end no path
    if let Some(c) = unk.iter().position(Vec::is_empty) {
        return Err(bad(format!(
            "unk.def has no entry for the category {}",
            categories[c].name
        )));
    }
    let check = |e: &Entry| (e.right as usize) < r && (e.left as usize) < l;
    if !words
        .values()
        .flatten()
        .chain(unk.iter().flatten())
        .all(check)
    {
        return Err(bad(
            "an entry has a connection id beyond matrix.def's sizes",
        ));
    }
    Ok(assemble(
        strings,
        words,
        (r as u16, l as u16, costs),
        categories,
        ranges,
        unk,
    ))
}

fn assemble(
    strings: Interner,
    words: BTreeMap<String, Vec<Entry>>,
    matrix: (u16, u16, Vec<i16>),
    categories: Vec<Category>,
    ranges: Vec<(u32, u32, u32, u8)>,
    unk: Vec<Vec<Entry>>,
) -> Parts {
    let mut entries = Vec::new();
    let mut index = BTreeMap::new();
    for (w, es) in words {
        index.insert(w, (entries.len() as u32, es.len() as u32));
        entries.extend(es);
    }
    let mut unknown = Vec::new();
    for es in unk {
        unknown.push((entries.len() as u32, es.len() as u32));
        entries.extend(es);
    }
    Parts {
        strings: strings.strings,
        entries,
        words: index,
        matrix,
        categories,
        ranges,
        unknown,
    }
}

/// `char.def`: category lines `NAME invoke group length`, then code point lines
/// `0xXXXX[..0xYYYY] NAME [NAME…]`.
#[allow(clippy::type_complexity)]
fn parse_char_def(text: &str) -> Result<(Vec<Category>, Vec<(u32, u32, u32, u8)>)> {
    let mut cats: Vec<Category> = Vec::new();
    let mut ranges = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        let at = format!("char.def:{}", n + 1);
        if f[0].starts_with("0x") {
            let (lo, hi) = match f[0].split_once("..") {
                Some((a, b)) => (a, b),
                None => (f[0], f[0]),
            };
            let hex = |s: &str| u32::from_str_radix(s.trim_start_matches("0x"), 16);
            let (Ok(lo), Ok(hi)) = (hex(lo), hex(hi)) else {
                return Err(bad(format!("{at}: bad code point range")));
            };
            let mut mask = 0u32;
            let mut default = None;
            for name in &f[1..] {
                let Some(c) = cats.iter().position(|c| c.name == *name) else {
                    return Err(bad(format!("{at}: unknown category {name:?}")));
                };
                mask |= 1 << c;
                default.get_or_insert(c as u8);
            }
            let Some(default) = default else {
                return Err(bad(format!("{at}: no category")));
            };
            ranges.push((lo, hi, mask, default));
        } else {
            let [name, invoke, group, length] = f[..] else {
                return Err(bad(format!("{at}: expected NAME invoke group length")));
            };
            if cats.len() == MAX_CATEGORIES {
                return Err(bad(format!(
                    "char.def has more than {MAX_CATEGORIES} categories"
                )));
            }
            cats.push(Category {
                name: name.to_string(),
                invoke: invoke == "1",
                group: group == "1",
                length: length
                    .parse()
                    .map_err(|_| bad(format!("{at}: bad length")))?,
            });
        }
    }
    if !cats.iter().any(|c| c.name == "DEFAULT") {
        return Err(bad("char.def has no DEFAULT category"));
    }
    Ok((cats, ranges))
}

/// Parses a word list with frequencies: `word frequency [tag]` per line.
fn parse_frequency(file: &Path) -> Result<Parts> {
    let text = read_text(file)?;
    let mut freq: BTreeMap<String, u64> = BTreeMap::new();
    for (n, line) in text.lines().enumerate() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        let at = format!("{}:{}", file.display(), n + 1);
        let Some(Ok(c)) = f.get(1).map(|v| v.parse::<u64>()) else {
            return Err(bad(format!("{at}: expected word frequency [tag]")));
        };
        *freq.entry(f[0].to_string()).or_default() += c;
    }
    if freq.is_empty() {
        return Err(bad(format!("{} lists no words", file.display())));
    }
    let total: f64 = freq.values().map(|&c| c as f64).sum();
    // costs are negative log probabilities, scaled to fit i16 (a word seen once in a
    // billion occurrences costs about 20.7 × 1,500)
    let cost = |c: f64| ((total.ln() - c.max(1.0).ln()) * 1500.0).min(i16::MAX as f64) as i16;
    let words = freq
        .into_iter()
        .map(|(w, c)| {
            (
                w,
                vec![Entry {
                    left: 0,
                    right: 0,
                    cost: cost(c as f64),
                    pos: NONE,
                    base: NONE,
                    parts: NONE,
                    kind: KIND_MORPHEME,
                }],
            )
        })
        .collect();
    // one category: a character on its own is always a candidate, at a frequency of one
    let categories = vec![Category {
        name: "DEFAULT".into(),
        invoke: true,
        group: false,
        length: 1,
    }];
    let unk = vec![vec![Entry {
        left: 0,
        right: 0,
        cost: cost(1.0),
        pos: NONE,
        base: NONE,
        parts: NONE,
        kind: KIND_MORPHEME,
    }]];
    Ok(assemble(
        Interner::new(),
        words,
        (1, 1, vec![0]),
        categories,
        Vec::new(),
        unk,
    ))
}

/// Compiles a dictionary from its source: a MeCab dictionary directory for
/// [`Layout::Ipadic`] and [`Layout::KoDic`], a word list file for [`Layout::Frequency`],
/// or a SmartCN dictionary directory (`coredict.mem` + `bigramdict.mem`, or
/// `coredict.txt` + `bigramdict.txt`) for [`Layout::SmartCn`]. Returns the compiled
/// file's bytes.
pub fn compile(source: &Path, layout: Layout) -> Result<Vec<u8>> {
    if layout == Layout::SmartCn {
        let data = smartcn::parse_source(source)?;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        out.push(Layout::SmartCn as u8);
        smartcn::encode_body(&data, &mut out);
        let digest = sha2::Sha256::digest(&out);
        out.extend_from_slice(&digest);
        return Ok(out);
    }
    let parts = match layout {
        Layout::Frequency => parse_frequency(source)?,
        _ => parse_mecab(source, layout)?,
    };
    encode(&parts, layout)
}

fn encode(p: &Parts, layout: Layout) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.push(layout as u8);
    let u32s = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    u32s(&mut out, p.strings.len() as u32);
    for s in &p.strings {
        u32s(&mut out, s.len() as u32);
        out.extend_from_slice(s.as_bytes());
    }
    let put_entry = |out: &mut Vec<u8>, e: &Entry| {
        out.extend_from_slice(&e.left.to_le_bytes());
        out.extend_from_slice(&e.right.to_le_bytes());
        out.extend_from_slice(&e.cost.to_le_bytes());
        out.extend_from_slice(&e.pos.to_le_bytes());
        out.extend_from_slice(&e.base.to_le_bytes());
        out.extend_from_slice(&e.parts.to_le_bytes());
        out.push(e.kind);
    };
    u32s(&mut out, p.entries.len() as u32);
    for e in &p.entries {
        put_entry(&mut out, e);
    }
    // the words: an FST from surface to its index in the ranges, and the ranges
    let mut b = tantivy_fst::MapBuilder::memory();
    let mut word_ranges = Vec::with_capacity(p.words.len());
    for (i, (w, r)) in p.words.iter().enumerate() {
        b.insert(w.as_bytes(), i as u64).map_err(bad)?;
        word_ranges.push(*r);
    }
    let fst = b.into_inner().map_err(bad)?;
    u32s(&mut out, word_ranges.len() as u32);
    for (s, n) in &word_ranges {
        u32s(&mut out, *s);
        u32s(&mut out, *n);
    }
    out.extend_from_slice(&(fst.len() as u64).to_le_bytes());
    out.extend_from_slice(&fst);
    let (r, l, costs) = &p.matrix;
    out.extend_from_slice(&r.to_le_bytes());
    out.extend_from_slice(&l.to_le_bytes());
    for c in costs {
        out.extend_from_slice(&c.to_le_bytes());
    }
    u32s(&mut out, p.categories.len() as u32);
    for c in &p.categories {
        u32s(&mut out, c.name.len() as u32);
        out.extend_from_slice(c.name.as_bytes());
        out.extend_from_slice(&[c.invoke as u8, c.group as u8, c.length]);
    }
    u32s(&mut out, p.ranges.len() as u32);
    for (lo, hi, mask, d) in &p.ranges {
        u32s(&mut out, *lo);
        u32s(&mut out, *hi);
        u32s(&mut out, *mask);
        out.push(*d);
    }
    for (s, n) in &p.unknown {
        u32s(&mut out, *s);
        u32s(&mut out, *n);
    }
    let digest = sha2::Sha256::digest(&out);
    out.extend_from_slice(&digest);
    Ok(out)
}

/// A reader over the compiled bytes.
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| bad("the file is truncated"))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> Result<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| bad("a string is not UTF-8"))
    }
    /// A count of items of at least `size` bytes each, checked against what is left.
    fn count(&mut self, size: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        self.fits(n, size)?;
        Ok(n)
    }
    /// Refuses `n` items of at least `size` bytes each when fewer bytes are left, so that
    /// a table is allocated only for items the file can hold.
    fn fits(&self, n: usize, size: usize) -> Result<()> {
        if n.checked_mul(size)
            .is_none_or(|bytes| bytes > self.b.len() - self.at)
        {
            return Err(bad("a count runs past the end of the file"));
        }
        Ok(())
    }
}

/// Immutable compiled dictionary tables shared across modes and user dictionaries.
struct DictData {
    layout: Layout,
    strings: Vec<String>,
    entries: Vec<Entry>,
    word_ranges: Vec<(u32, u32)>,
    fst: Fst<Vec<u8>>,
    size_r: usize,
    size_l: usize,
    costs: Vec<i16>,
    categories: Vec<Category>,
    /// the categories (mask, default) of each code point below 0x10000
    bmp: Vec<(u32, u8)>,
    /// the ranges above it, last match wins
    astral: Vec<(u32, u32, u32, u8)>,
    unknown: Vec<(u32, u32)>,
    /// the categories whose characters Kuromoji counts as Han (`KANJI`, `KANJINUMERIC`)
    kanji: Vec<u8>,
    /// the `SYMBOL` category
    symbol: Option<u8>,
    /// SmartChineseAnalyzer tables when `layout == Layout::SmartCn`
    smartcn: Option<smartcn::SmartCnData>,
    /// SHA-256 of the compiled `.sdict` bytes, hex
    sha256: String,
}

/// A compiled dictionary in memory, optionally paired with a Kuromoji mode and user
/// dictionary.
#[derive(Clone)]
pub struct Dictionary {
    data: Arc<DictData>,
    mode: JapaneseMode,
    user: Option<Arc<UserDictionary>>,
    /// When true, reproduce pre-upgrade v1 scalar-aligned unknown runs and scalar-category
    /// search-mode penalties (matching pre-upgrade v1 immutable snapshot pins).
    legacy_morph_v1: bool,
    /// the SHA-256 of the compiled `.sdict` file bytes, hex
    pub sha256: String,
}

/// Tokenizer revision folded into [`Dictionary::fingerprint`] for `Ipadic` and `KoDic`
/// dictionaries after switching their lattices to UTF-16 code units, so active stores
/// opened with unchanged v1 `.sdict` bytes detect the tokenizer change and rebuild.
const MORPH_TOKENIZER_REV: &[u8] = b":rev:morph-utf16-v2";

fn effective_fingerprint(
    layout: Layout,
    base_sha: &str,
    mode: JapaneseMode,
    user: Option<&UserDictionary>,
) -> String {
    let needs_rev = matches!(layout, Layout::Ipadic | Layout::KoDic);
    let mode_tag: Option<&[u8]> = if layout == Layout::Ipadic {
        match mode {
            JapaneseMode::Search => None,
            JapaneseMode::Normal => Some(b":mode:normal"),
            JapaneseMode::Extended => Some(b":mode:extended"),
        }
    } else {
        None
    };
    if !needs_rev && mode_tag.is_none() && user.is_none() {
        return base_sha.to_string();
    }
    let mut h = sha2::Sha256::new();
    h.update(base_sha.as_bytes());
    if needs_rev {
        h.update(MORPH_TOKENIZER_REV);
    }
    if let Some(m) = mode_tag {
        h.update(m);
    }
    if let Some(u) = user {
        h.update(b":user:");
        h.update(u.sha256().as_bytes());
    }
    hex(&h.finalize())
}

impl Dictionary {
    /// Reads a compiled dictionary, checking its magic number, version and hash.
    pub fn from_bytes(bytes: &[u8]) -> Result<Dictionary> {
        if bytes.len() < MAGIC.len() + 4 + 1 + 32 || &bytes[..8] != MAGIC {
            return Err(bad("not a compiled Sparkles dictionary"));
        }
        let version = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if version == 0 || version > FORMAT_VERSION {
            return Err(bad(format!(
                "format version {version} is not one this build reads (1..={FORMAT_VERSION}); \
                 compile the dictionary again with this build"
            )));
        }
        let (body, digest) = bytes.split_at(bytes.len() - 32);
        let sum = sha2::Sha256::digest(body);
        if sum.as_slice() != digest {
            return Err(bad("the file is damaged (its checksum does not match)"));
        }
        let mut r = Reader { b: body, at: 12 };
        let layout = Layout::from_u8(r.u8()?).ok_or_else(|| bad("unknown layout"))?;
        if layout == Layout::SmartCn {
            if version < 2 {
                return Err(bad("SmartCN layout requires format version 2"));
            }
            let sc = smartcn::decode_body(&mut r)?;
            if r.at != body.len() {
                return Err(bad("unexpected bytes at the end"));
            }
            let sha256 = hex(&sha2::Sha256::digest(bytes));
            let empty_fst = Fst::new(
                tantivy_fst::MapBuilder::memory()
                    .into_inner()
                    .map_err(bad)?,
            )
            .map_err(bad)?;
            let data = Arc::new(DictData {
                layout,
                strings: Vec::new(),
                entries: Vec::new(),
                word_ranges: Vec::new(),
                fst: empty_fst,
                size_r: 0,
                size_l: 0,
                costs: Vec::new(),
                categories: Vec::new(),
                bmp: Vec::new(),
                astral: Vec::new(),
                unknown: Vec::new(),
                kanji: Vec::new(),
                symbol: None,
                smartcn: Some(sc),
                sha256: sha256.clone(),
            });
            return Ok(Dictionary {
                data,
                mode: JapaneseMode::Search,
                user: None,
                legacy_morph_v1: false,
                sha256,
            });
        }
        let n = r.count(4)?;
        let mut strings = Vec::with_capacity(n);
        for _ in 0..n {
            strings.push(r.string()?);
        }
        let n = r.count(19)?;
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            entries.push(Entry {
                left: r.u16()?,
                right: r.u16()?,
                cost: r.i16()?,
                pos: r.u32()?,
                base: r.u32()?,
                parts: r.u32()?,
                kind: r.u8()?,
            });
        }
        let n = r.count(8)?;
        let mut word_ranges = Vec::with_capacity(n);
        for _ in 0..n {
            word_ranges.push((r.u32()?, r.u32()?));
        }
        let fst_len = r.u64()? as usize;
        let fst = fst_check::open(r.take(fst_len)?, word_ranges.len())?;
        let size_r = r.u16()? as usize;
        let size_l = r.u16()? as usize;
        let cells = size_r
            .checked_mul(size_l)
            .ok_or_else(|| bad("the connection matrix is too large"))?;
        r.fits(cells, 2)?;
        let mut costs = Vec::with_capacity(cells);
        for _ in 0..cells {
            costs.push(r.i16()?);
        }
        let n = r.count(7)?;
        if n > MAX_CATEGORIES {
            return Err(bad(format!(
                "{n} character categories, more than {MAX_CATEGORIES}"
            )));
        }
        let mut categories = Vec::with_capacity(n);
        for _ in 0..n {
            let name = r.string()?;
            let (invoke, group, length) = (r.u8()? != 0, r.u8()? != 0, r.u8()?);
            categories.push(Category {
                name,
                invoke,
                group,
                length,
            });
        }
        let default = categories
            .iter()
            .position(|c| c.name == "DEFAULT")
            .ok_or_else(|| bad("no DEFAULT category"))? as u8;
        let n = r.count(13)?;
        let mut bmp = vec![(1u32 << default, default); 0x10000];
        let mut astral = Vec::new();
        for _ in 0..n {
            let (lo, hi, mask, d) = (r.u32()?, r.u32()?, r.u32()?, r.u8()?);
            if d as usize >= categories.len() || u64::from(mask) >> categories.len() != 0 || lo > hi
            {
                return Err(bad("a character range names no category"));
            }
            for c in lo..=hi.min(0xFFFF) {
                bmp[c as usize] = (mask, d);
            }
            if hi > 0xFFFF {
                astral.push((lo.max(0x10000), hi, mask, d));
            }
        }
        let mut unknown = Vec::with_capacity(categories.len());
        for _ in 0..categories.len() {
            unknown.push((r.u32()?, r.u32()?));
        }
        if r.at != body.len() {
            return Err(bad("unexpected bytes at the end"));
        }
        // every id the segmenter follows must be in range
        let ok = entries.iter().all(|e| {
            e.kind <= KIND_PREANALYSIS
                && (e.right as usize) < size_r
                && (e.left as usize) < size_l
                // the Korean segmenter reads the part of speech of every entry
                && (layout != Layout::KoDic || e.pos != NONE)
                && [e.pos, e.base, e.parts]
                    .iter()
                    .all(|&s| s == NONE || (s as usize) < strings.len())
        }) && word_ranges
            .iter()
            .chain(&unknown)
            .all(|&(s, n)| (s as usize + n as usize) <= entries.len());
        if !ok {
            return Err(bad("an entry refers past the end of a table"));
        }
        if unknown.iter().any(|&(_, n)| n == 0) {
            return Err(bad("a character category has no unknown words"));
        }
        let kanji = categories
            .iter()
            .enumerate()
            .filter(|(_, c)| c.name == "KANJI" || c.name == "KANJINUMERIC")
            .map(|(i, _)| i as u8)
            .collect();
        let symbol = categories
            .iter()
            .position(|c| c.name == "SYMBOL")
            .map(|i| i as u8);
        let raw_sha256 = hex(&sha2::Sha256::digest(bytes));
        let data = Arc::new(DictData {
            symbol,
            kanji,
            layout,
            strings,
            entries,
            word_ranges,
            fst,
            size_r,
            size_l,
            costs,
            categories,
            bmp,
            astral,
            unknown,
            smartcn: None,
            sha256: raw_sha256.clone(),
        });
        Ok(Dictionary {
            data,
            mode: JapaneseMode::Search,
            user: None,
            legacy_morph_v1: false,
            sha256: raw_sha256,
        })
    }

    pub fn layout(&self) -> Layout {
        self.data.layout
    }

    /// Analysis compatibility fingerprint covering the compiled `.sdict` bytes, tokenizer
    /// revision (for `Ipadic`/`KoDic`), Kuromoji mode, and any attached user dictionary.
    /// Unlike [`Self::sha256`] (the raw `.sdict` file digest), this changes whenever
    /// indexed token streams change.
    pub fn fingerprint(&self) -> String {
        if self.legacy_morph_v1 {
            return self.data.sha256.clone();
        }
        effective_fingerprint(
            self.data.layout,
            &self.data.sha256,
            self.mode,
            self.user.as_deref(),
        )
    }

    /// Whether `recorded` matches the pre-upgrade v1 index digest (raw `.sdict` SHA-256
    /// with no user dictionary and Kuromoji search mode) for this `Ipadic` or `KoDic`
    /// dictionary. Used to keep immutable pre-upgrade snapshot pins searchable.
    pub fn matches_legacy_morph_v1(&self, recorded: Option<&str>) -> bool {
        matches!(self.data.layout, Layout::Ipadic | Layout::KoDic)
            && self.mode == JapaneseMode::Search
            && recorded == Some(self.data.sha256.as_str())
    }

    /// Returns a lightweight handle sharing the same compiled tables configured with
    /// pre-upgrade v1 scalar-aligned unknown runs, scalar-category search-mode penalties,
    /// and no user dictionary, matching immutable snapshot text pins created before the
    /// UTF-16 lattice revision.
    pub fn with_legacy_morph_v1(&self) -> Dictionary {
        Dictionary {
            data: self.data.clone(),
            mode: JapaneseMode::Search,
            user: None,
            legacy_morph_v1: true,
            sha256: self.data.sha256.clone(),
        }
    }

    /// The Kuromoji segmentation mode (`Search` by default; ignored for non-IPADIC
    /// dictionaries).
    pub fn mode(&self) -> JapaneseMode {
        self.mode
    }

    /// Returns a lightweight handle sharing the same compiled tables with a different
    /// Kuromoji [`JapaneseMode`].
    pub fn with_mode(&self, mode: JapaneseMode) -> Dictionary {
        Dictionary {
            data: self.data.clone(),
            mode,
            user: self.user.clone(),
            legacy_morph_v1: false,
            sha256: self.data.sha256.clone(),
        }
    }

    /// The attached user dictionary, if any.
    pub fn user_dict(&self) -> Option<&Arc<UserDictionary>> {
        self.user.as_ref()
    }

    /// Returns a lightweight handle sharing the same compiled tables with an attached
    /// user dictionary (for `Ipadic` or `KoDic`). Updates [`Self::fingerprint`] to cover
    /// both while keeping [`Self::sha256`] equal to the raw `.sdict` file digest.
    pub fn with_user_dict(&self, user: Option<Arc<UserDictionary>>) -> Result<Dictionary> {
        if let Some(u) = &user
            && u.layout() != self.data.layout
        {
            return Err(bad(format!(
                "user dictionary layout {:?} does not match dictionary layout {:?}",
                u.layout(),
                self.data.layout
            )));
        }
        Ok(Dictionary {
            data: self.data.clone(),
            mode: self.mode,
            user,
            legacy_morph_v1: false,
            sha256: self.data.sha256.clone(),
        })
    }

    /// The number of words with entries.
    pub fn words(&self) -> usize {
        if let Some(sc) = &self.data.smartcn {
            sc.words()
        } else {
            self.data.word_ranges.len()
        }
    }

    fn category(&self, c: char) -> (u32, u8) {
        let u = c as u32;
        if u < 0x10000 {
            return self.data.bmp[u as usize];
        }
        self.data
            .astral
            .iter()
            .rev()
            .find(|r| r.0 <= u && u <= r.1)
            .map(|r| (r.2, r.3))
            .unwrap_or(self.data.bmp[0])
    }

    /// The category of a UTF-16 code unit as Lucene's dictionary builder keeps it: the
    /// first category of the last `char.def` line that names it.
    fn lucene_class_u16(&self, unit: u16) -> u8 {
        // Lucene's builders make the Katakana middle dot a symbol
        if unit == 0x30FB
            && let Some(symbol) = self.data.symbol
        {
            return symbol;
        }
        self.data.bmp[unit as usize].1
    }

    /// A part of speech by its string id.
    fn tag(&self, id: u32) -> &str {
        &self.data.strings[id as usize]
    }

    fn connect(&self, right: u16, left: u16) -> i32 {
        if (right as usize) < self.data.size_r && (left as usize) < self.data.size_l {
            self.data.costs[right as usize * self.data.size_l + left as usize] as i32
        } else {
            0
        }
    }

    /// The entries of the words that start at `text[from..]`: (end byte, entry index).
    fn lookup(&self, text: &str, from: usize, out: &mut Vec<(usize, u32)>) {
        let bytes = text.as_bytes();
        let mut node = self.data.fst.root();
        let mut acc = 0u64;
        for (i, &b) in bytes[from..].iter().enumerate() {
            let Some(t) = node.find_input(b) else {
                return;
            };
            let t = node.transition(t);
            acc += t.out.value();
            node = self.data.fst.node(t.addr);
            let end = from + i + 1;
            if node.is_final() && text.is_char_boundary(end) {
                let w = (acc + node.final_output().value()) as usize;
                let (s, n) = self.data.word_ranges[w];
                out.extend((s..s + n).map(|e| (end, e)));
            }
        }
    }

    /// Cuts `text`, a run of CJK characters, into words by a word list's frequencies:
    /// the byte range and entry of each, in order.
    fn segment(&self, text: &str) -> Vec<(usize, usize, u32)> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let n = chars.len();
        if n == 0 {
            return Vec::new();
        }
        let byte_at = |i: usize| chars.get(i).map_or(text.len(), |c| c.0);
        let char_at: std::collections::HashMap<usize, usize> =
            (0..=n).map(|i| (byte_at(i), i)).collect();
        // nodes[i]: the nodes ending at character i: (start, entry, total cost, back)
        // where back indexes nodes[start]; BOS is nodes[0][0]
        #[derive(Clone, Copy)]
        struct Node {
            start: usize,
            entry: u32,
            total: i64,
            back: usize,
        }
        let mut nodes: Vec<Vec<Node>> = vec![Vec::new(); n + 1];
        nodes[0].push(Node {
            start: 0,
            entry: NONE,
            total: 0,
            back: 0,
        });
        let mut found = Vec::new();
        for i in 0..n {
            if nodes[i].is_empty() {
                continue;
            }
            found.clear();
            self.lookup(text, byte_at(i), &mut found);
            let mut cands: Vec<(usize, u32)> =
                found.iter().map(|&(end, e)| (char_at[&end], e)).collect();
            self.unknown_words(&chars, i, !cands.is_empty(), &mut cands);
            for (end, e) in cands {
                let entry = &self.data.entries[e as usize];
                let mut best: Option<(i64, usize)> = None;
                for (k, p) in nodes[i].iter().enumerate() {
                    let right = if p.entry == NONE {
                        0
                    } else {
                        self.data.entries[p.entry as usize].right
                    };
                    let c = p.total + self.connect(right, entry.left) as i64;
                    if best.is_none_or(|b| c < b.0) {
                        best = Some((c, k));
                    }
                }
                let (c, k) = best.expect("a reachable start has a node");
                nodes[end].push(Node {
                    start: i,
                    entry: e,
                    total: c + entry.cost as i64,
                    back: k,
                });
            }
        }
        // EOS: the node at n with the lowest total including its connection to EOS
        let mut best: Option<(i64, usize)> = None;
        for (k, p) in nodes[n].iter().enumerate() {
            let c = p.total + self.connect(self.data.entries[p.entry as usize].right, 0) as i64;
            if best.is_none_or(|b| c < b.0) {
                best = Some((c, k));
            }
        }
        let Some((_, mut k)) = best else {
            // unreachable with a DEFAULT category, which always yields a word
            return vec![];
        };
        let mut out = Vec::new();
        let mut end = n;
        while end > 0 {
            let node = nodes[end][k];
            out.push((byte_at(node.start), byte_at(end), node.entry));
            k = node.back;
            end = node.start;
        }
        out.reverse();
        out
    }

    /// The unknown words that start at character `i`, as MeCab makes them from
    /// `char.def` and `unk.def`.
    fn unknown_words(
        &self,
        chars: &[(usize, char)],
        i: usize,
        known: bool,
        out: &mut Vec<(usize, u32)>,
    ) {
        let (mask, cat) = self.category(chars[i].1);
        let c = &self.data.categories[cat as usize];
        if known && !c.invoke {
            return;
        }
        let (s, n) = self.data.unknown[cat as usize];
        let add = |end: usize, out: &mut Vec<(usize, u32)>| {
            out.extend((s..s + n).map(|e| (end, e)));
        };
        let kind = |j: usize| j < chars.len() && self.category(chars[j].1).0 & mask != 0;
        let before = out.len();
        let mut group_end = None;
        if c.group {
            let mut j = i + 1;
            while kind(j) && j - i < MAX_GROUP {
                j += 1;
            }
            add(j, out);
            group_end = Some(j);
        }
        for j in (i + 1..).take(c.length as usize) {
            if Some(j) != group_end {
                add(j, out);
            }
            if !kind(j) {
                break;
            }
        }
        if out.len() == before && !known {
            add(i + 1, out);
        }
    }

    /// The words of a CJK run: (byte range, text).
    fn words_of(&self, text: &str) -> Vec<(usize, usize, String)> {
        self.segment(text)
            .into_iter()
            .map(|(from, to, _)| (from, to, text[from..to].to_string()))
            .collect()
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ------------------------------------------------------------------- installed files

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: std::time::SystemTime,
    len: u64,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

impl FileStamp {
    fn from_metadata(meta: &std::fs::Metadata) -> std::io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            modified: meta.modified()?,
            len: meta.len(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
        })
    }
}

fn file_stamp(path: &Path) -> std::io::Result<FileStamp> {
    FileStamp::from_metadata(&std::fs::metadata(path)?)
}

struct CachedDict {
    name: String,
    path: PathBuf,
    stamp: FileStamp,
    user_stamp: Option<FileStamp>,
    base_only: bool,
    dict: Arc<Dictionary>,
    wrapper: Option<Arc<dyn Any + Send + Sync>>,
}

static DIR: RwLock<Option<PathBuf>> = RwLock::new(None);
static LOADED: Mutex<Vec<CachedDict>> = Mutex::new(Vec::new());

/// Sets the directory of installed dictionaries for this process. Without it, the
/// directory is `$SPARKLES_TEXT_DICTS`, or `data/text-dicts`.
pub fn set_dir(dir: impl Into<PathBuf>) {
    *DIR.write().unwrap() = Some(dir.into());
}

/// The directory of installed dictionaries.
pub fn dir() -> PathBuf {
    if let Some(d) = DIR.read().unwrap().clone() {
        return d;
    }
    std::env::var_os("SPARKLES_TEXT_DICTS")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("data/text-dicts"), PathBuf::from)
}

/// The compiled file of an analyzer's dictionary in [`dir`].
pub fn path_of(name: &str) -> PathBuf {
    let base = base_dict_name(name);
    dir().join(format!("{base}.sdict"))
}

/// Optional sidecar user dictionary file in [`dir`] for `ja-dict` (and its mode variants)
/// or `ko-dict`: `<base>.user.txt`.
pub fn user_dict_path_of(name: &str) -> PathBuf {
    let base = base_dict_name(name);
    dir().join(format!("{base}.user.txt"))
}

fn cache_key(path: &Path) -> PathBuf {
    if let Some(name) = path.file_name() {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            return canon_parent.join(name);
        }
    }
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn detach_matching(
    loaded: &mut Vec<CachedDict>,
    key: &Path,
    mut should_detach: impl FnMut(&CachedDict) -> bool,
    detached: &mut Vec<CachedDict>,
) {
    let mut i = 0;
    while i < loaded.len() {
        if loaded[i].path == key && should_detach(&loaded[i]) {
            detached.reserve(1);
            detached.push(loaded.swap_remove(i));
        } else {
            i += 1;
        }
    }
}

fn is_superseded_by_install(
    entry: &CachedDict,
    installed_sha256: &str,
    installed_stamp: Option<FileStamp>,
    disk_stamp: Option<FileStamp>,
) -> bool {
    match (installed_stamp, disk_stamp) {
        (Some(installed), Some(disk)) if disk == installed => {
            entry.stamp != installed || entry.dict.data.sha256 != installed_sha256
        }
        (_, Some(disk)) => entry.stamp != disk,
        _ => true,
    }
}

fn retire_superseded_after_install(
    path: &Path,
    installed_sha256: &str,
    installed_stamp: Option<FileStamp>,
) {
    let key = cache_key(path);
    let mut detached = Vec::new();
    {
        let mut loaded = LOADED.lock().unwrap();
        let disk_stamp = file_stamp(path).ok();
        detach_matching(
            &mut loaded,
            &key,
            |entry| is_superseded_by_install(entry, installed_sha256, installed_stamp, disk_stamp),
            &mut detached,
        );
    }
    drop(detached);
}

fn load_sidecar_user_dict(
    name: &str,
    layout: Layout,
) -> Result<(Option<FileStamp>, Option<Arc<UserDictionary>>)> {
    if !matches!(layout, Layout::Ipadic | Layout::KoDic) {
        return Ok((None, None));
    }
    let user_path = user_dict_path_of(name);
    let stamp = match file_stamp(&user_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((None, None)),
        Err(e) => return Err(bad(format!("{}: {e}", user_path.display()))),
    };
    let text = std::fs::read_to_string(&user_path)
        .map_err(|e| bad(format!("{}: {e}", user_path.display())))?;
    let parsed = match layout {
        Layout::Ipadic => UserDictionary::parse_japanese(&text)?,
        Layout::KoDic => UserDictionary::parse_korean(&text)?,
        Layout::Frequency | Layout::SmartCn => None,
    };
    Ok((Some(stamp), parsed.map(Arc::new)))
}

fn load_entry<T, F>(name: &str, include_sidecar: bool, extract: F) -> Result<T>
where
    F: FnOnce(&CachedDict) -> T,
{
    let base_only = !include_sidecar;
    let path = path_of(name);
    let stamp = file_stamp(&path).map_err(|_| {
        bad(format!(
            "{name} needs its dictionary at {}; install it with `sparkles text-dict`",
            path.display()
        ))
    })?;
    let expected_layout = Layout::of(base_dict_name(name));
    let user_stamp_probe =
        if include_sidecar && matches!(expected_layout, Some(Layout::Ipadic | Layout::KoDic)) {
            file_stamp(&user_dict_path_of(name)).ok()
        } else {
            None
        };
    let key = cache_key(&path);
    let mut detached = Vec::new();
    let result = {
        let mut loaded = LOADED.lock().unwrap();
        if let Some(entry) = loaded.iter().find(|e| {
            e.name == name
                && e.path == key
                && e.stamp == stamp
                && e.base_only == base_only
                && e.user_stamp == user_stamp_probe
        }) {
            return Ok(extract(entry));
        }
        // Reuse already-parsed compiled tables when another mode variant (e.g.
        // `ja-dict-normal`) or a base-only pin load shares the same `.sdict` stamp.
        let reused_data = loaded
            .iter()
            .find(|e| e.path == key && e.stamp == stamp)
            .map(|e| (e.stamp, e.dict.data.clone()));

        let (actual_stamp, data) = if let Some((s, data)) = reused_data {
            (s, data)
        } else {
            let mut file =
                std::fs::File::open(&path).map_err(|e| bad(format!("{}: {e}", path.display())))?;
            let actual_stamp = file
                .metadata()
                .and_then(|m| FileStamp::from_metadata(&m))
                .map_err(|e| bad(format!("{}: {e}", path.display())))?;
            if actual_stamp != stamp
                && let Some(entry) = loaded.iter().find(|e| {
                    e.name == name
                        && e.path == key
                        && e.stamp == actual_stamp
                        && e.base_only == base_only
                        && e.user_stamp == user_stamp_probe
                })
            {
                return Ok(extract(entry));
            }
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut file, &mut bytes)
                .map_err(|e| bad(format!("{}: {e}", path.display())))?;
            let parsed = Dictionary::from_bytes(&bytes)?;
            (actual_stamp, parsed.data)
        };
        if !data.layout.matches_name(name) {
            return Err(bad(format!(
                "{} is not a dictionary for {name}",
                path.display()
            )));
        }
        let (actual_user_stamp, user) = if include_sidecar {
            load_sidecar_user_dict(name, data.layout)?
        } else {
            (None, None)
        };
        let mode = JapaneseMode::of_name(name);
        let sha256 = data.sha256.clone();
        let dict = Arc::new(Dictionary {
            data,
            mode,
            user,
            legacy_morph_v1: false,
            sha256,
        });
        detach_matching(
            &mut loaded,
            &key,
            |e| (e.name == name && e.base_only == base_only) || e.stamp != actual_stamp,
            &mut detached,
        );
        loaded.push(CachedDict {
            name: name.to_string(),
            path: key,
            stamp: actual_stamp,
            user_stamp: actual_user_stamp,
            base_only,
            dict,
            wrapper: None,
        });
        extract(loaded.last().expect("just pushed"))
    };
    drop(detached);
    Ok(result)
}

/// The installed dictionary of an analyzer (`ja-dict`, …), read once per file version.
pub fn load(name: &str) -> Result<Arc<Dictionary>> {
    load_entry(name, true, |entry| entry.dict.clone())
}

/// Loads only the installed compiled `.sdict` for `name` without reading any sidecar user
/// dictionary. Used so a malformed sidecar does not prevent opening an immutable
/// pre-upgrade v1 snapshot pin whose recorded digest matches the base `.sdict`.
pub fn load_base(name: &str) -> Result<Arc<Dictionary>> {
    load_entry(name, false, |entry| entry.dict.clone())
}

enum WrapperLookup<T> {
    Hit(Arc<T>),
    Build(PathBuf, Arc<Dictionary>),
}

/// Loads the installed dictionary and caches a caller-provided wrapper on the same
/// per-path cache entry so replacing the dictionary detaches both together.
#[doc(hidden)]
pub fn load_with_wrapper<T: Send + Sync + 'static>(
    name: &str,
    wrap: impl FnOnce(Arc<Dictionary>) -> Arc<T>,
) -> Result<Arc<T>> {
    let lookup = load_entry(name, true, |entry| {
        if let Some(existing) = entry.wrapper.as_ref()
            && existing.as_ref().is::<T>()
            && let Ok(typed) = Arc::downcast::<T>(existing.clone())
        {
            WrapperLookup::Hit(typed)
        } else {
            WrapperLookup::Build(entry.path.clone(), entry.dict.clone())
        }
    })?;
    let (key, dict) = match lookup {
        WrapperLookup::Hit(typed) => return Ok(typed),
        WrapperLookup::Build(key, dict) => (key, dict),
    };
    let wrapped = wrap(dict.clone());
    let mut unused: Option<Arc<dyn Any + Send + Sync>> = None;
    let result = {
        let mut loaded = LOADED.lock().unwrap();
        if let Some(entry) = loaded.iter_mut().find(|e| {
            e.name == name && !e.base_only && e.path == key && Arc::ptr_eq(&e.dict, &dict)
        }) {
            if let Some(existing) = entry.wrapper.as_ref()
                && existing.as_ref().is::<T>()
                && let Ok(typed) = Arc::downcast::<T>(existing.clone())
            {
                unused = Some(wrapped);
                typed
            } else {
                unused = entry.wrapper.replace(wrapped.clone());
                wrapped
            }
        } else {
            wrapped
        }
    };
    drop(unused);
    Ok(result)
}

/// Writes a compiled dictionary as a canonical analyzer's installed one (`ja-dict`,
/// `ko-dict`, or `zh-dict`), replacing any existing file, and returns the raw `.sdict`
/// SHA-256.
pub fn install(name: &str, bytes: &[u8]) -> Result<String> {
    if Layout::of(name).is_none() {
        return Err(bad(format!(
            "{name:?} is not a canonical installable dictionary (use ja-dict, ko-dict, or zh-dict)"
        )));
    }
    let d = Dictionary::from_bytes(bytes)?;
    if !d.layout().matches_name(name) {
        return Err(bad(format!("the dictionary's layout does not suit {name}")));
    }
    let path = path_of(name);
    let installed_stamp = replace_file(name, &path, bytes)?;
    retire_superseded_after_install(&path, &d.data.sha256, installed_stamp);
    Ok(d.sha256)
}

/// Validate before atomically replacing the sidecar shared by all modes of a
/// Japanese or Korean analyzer. An empty file clears the user vocabulary.
pub fn install_user(name: &str, text: &str) -> Result<()> {
    match name {
        "ja-dict" => UserDictionary::parse_japanese(text)?,
        "ko-dict" => UserDictionary::parse_korean(text)?,
        _ => return Err(bad("user dictionaries require ja-dict or ko-dict")),
    };
    replace_file(name, &user_dict_path_of(name), text.as_bytes())?;
    Ok(())
}

fn replace_file(name: &str, path: &Path, bytes: &[u8]) -> Result<Option<FileStamp>> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    // a temporary file of its own, so that concurrent installs each rename a whole file,
    // created with the permissions of a new file (0666 under the umask), since a server
    // may run under another account than the one that installs
    let prefix = format!(".{name}.");
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".tmp");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let mut tmp = builder.tempfile_in(parent)?;
    std::io::Write::write_all(&mut tmp, bytes)?;
    tmp.as_file().sync_all()?;
    let persisted = tmp.persist(path).map_err(|e| Error::from(e.error))?;
    let installed_stamp = persisted
        .metadata()
        .and_then(|m| FileStamp::from_metadata(&m))
        .ok();
    drop(persisted);
    sync_dir(parent)?;
    Ok(installed_stamp)
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        std::fs::File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// ------------------------------------------------------------------------ tokenizer

/// The tokenizer of the dictionary analyzers.
#[derive(Clone)]
pub struct DictTokenizer(pub Arc<Dictionary>);

impl DictTokenizer {
    /// Builds a tokenizer using `dict` in the requested Kuromoji [`JapaneseMode`].
    pub fn with_mode(dict: &Dictionary, mode: JapaneseMode) -> Self {
        Self(Arc::new(dict.with_mode(mode)))
    }
}

impl Tokenizer for DictTokenizer {
    type TokenStream<'a> = super::cjk::CjkTokenStream;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> super::cjk::CjkTokenStream {
        super::cjk::CjkTokenStream::of(tokens(&self.0, text))
    }
}

/// The tokens of `text`: Kuromoji's or Nori's words, or for a word list the words as
/// Lucene's tokenizer finds them, with each run of adjacent CJK words segmented by the
/// list's frequencies.
fn tokens(dict: &Dictionary, text: &str) -> Vec<Token> {
    match dict.data.layout {
        Layout::Ipadic => return morph::japanese(dict, text),
        Layout::KoDic => return morph::korean(dict, text),
        Layout::SmartCn => {
            return smartcn::smart_chinese(
                dict.data.smartcn.as_ref().expect("SmartCn data present"),
                text,
            );
        }
        Layout::Frequency => {}
    }
    use super::standard::{Kind, typed_tokens};
    let mut out: Vec<Token> = Vec::new();
    let push = |out: &mut Vec<Token>, text: String, from: usize, to: usize| {
        let position = out.len();
        out.push(Token {
            offset_from: from,
            offset_to: to,
            position,
            text,
            position_length: 1,
        });
    };
    // a run of adjacent CJK words: its start and end in `text`
    let mut run: Option<(usize, usize)> = None;
    let flush = |out: &mut Vec<Token>, run: &mut Option<(usize, usize)>| {
        let Some((from, to)) = run.take() else {
            return;
        };
        // fold widths, keeping the source range of each folded character
        let mut folded = String::new();
        // per byte of `folded`, the source range of its character
        let mut origin: Vec<(usize, usize)> = Vec::new();
        for (c, s, e) in super::cjk::fold_chars(&text[from..to]) {
            folded.push(c);
            origin.extend(std::iter::repeat_n((from + s, from + e), c.len_utf8()));
        }
        for (a, b, word) in dict.words_of(&folded) {
            push(out, word, origin[a].0, origin[b - 1].1);
        }
    };
    for (t, kind) in typed_tokens(text) {
        if kind == Kind::Alphanum {
            flush(&mut out, &mut run);
            push(
                &mut out,
                super::cjk::fold_word(&t.text),
                t.offset_from,
                t.offset_to,
            );
            continue;
        }
        match run {
            Some((f, to)) if to == t.offset_from => run = Some((f, t.offset_to)),
            _ => {
                flush(&mut out, &mut run);
                run = Some((t.offset_from, t.offset_to));
            }
        }
    }
    flush(&mut out, &mut run);
    out
}

#[cfg(test)]
#[path = "dict_tests.rs"]
pub(crate) mod tests;
