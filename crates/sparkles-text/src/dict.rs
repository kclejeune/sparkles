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
            if cats.len() == 32 {
                return Err(bad("char.def has more than 32 categories"));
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
        if n.saturating_mul(size) > self.b.len() - self.at {
            return Err(bad("a count runs past the end of the file"));
        }
        Ok(n)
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
        let fst = Fst::new(r.take(fst_len)?.to_vec()).map_err(bad)?;
        let size_r = r.u16()? as usize;
        let size_l = r.u16()? as usize;
        let mut costs = Vec::with_capacity(size_r * size_l);
        for _ in 0..size_r * size_l {
            costs.push(r.i16()?);
        }
        let n = r.count(7)?;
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
            if d as usize >= categories.len() || lo > hi {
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
    let persisted = tmp.persist(&path).map_err(|e| Error::from(e.error))?;
    let installed_stamp = persisted
        .metadata()
        .and_then(|m| FileStamp::from_metadata(&m))
        .ok();
    drop(persisted);
    sync_dir(parent)?;
    retire_superseded_after_install(&path, &d.data.sha256, installed_stamp);
    Ok(d.sha256)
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
pub(crate) mod tests {
    use super::*;

    /// Writes a small MeCab dictionary in IPADIC's layout to `dir`.
    pub(crate) fn write_ipadic(dir: &Path) {
        // ids: 0 BOS/EOS, 1 noun, 2 particle, 3 verb, 4 suffix
        std::fs::write(
            dir.join("lex.csv"),
            "東京,1,1,3000,名詞,固有名詞,地域,一般,*,*,東京,トウキョウ,トーキョー\n\
             京都,1,1,2500,名詞,固有名詞,地域,一般,*,*,京都,キョウト,キョート\n\
             東,1,1,6000,名詞,一般,*,*,*,*,東,ヒガシ,ヒガシ\n\
             都,4,4,2000,名詞,接尾,地域,*,*,*,都,ト,ト\n\
             都庁,1,1,3000,名詞,一般,*,*,*,*,都庁,トチョウ,トチョー\n\
             東京都庁,1,1,1000,名詞,固有名詞,組織,*,*,*,東京都庁,トウキョウトチョウ,トーキョートチョー\n\
             に,2,2,500,助詞,格助詞,一般,*,*,*,に,ニ,ニ\n\
             と,2,2,500,助詞,並立助詞,*,*,*,*,と,ト,ト\n\
             住ん,3,3,4000,動詞,自立,*,*,五段・マ行,連用タ接続,住む,スン,スン\n\
             で,2,2,500,助詞,接続助詞,*,*,*,*,で,デ,デ\n\
             いる,3,3,1500,動詞,非自立,*,*,一段,基本形,いる,イル,イル\n",
        )
        .unwrap();
        let mut m = String::from("5 5\n");
        for r in 0..5 {
            for l in 0..5 {
                // a particle after a noun and a verb after a particle are cheap
                let c = match (r, l) {
                    (1, 2) | (4, 2) | (2, 3) | (3, 2) | (1, 4) => -500,
                    _ => 100,
                };
                m.push_str(&format!("{r} {l} {c}\n"));
            }
        }
        std::fs::write(dir.join("matrix.def"), m).unwrap();
        std::fs::write(
            dir.join("char.def"),
            "DEFAULT 0 1 0\nSPACE 0 1 0\nKANJI 0 0 2\nHIRAGANA 0 1 2\nKATAKANA 1 1 2\n\
             0x0020 SPACE\n0x3041..0x309F HIRAGANA\n0x30A1..0x30FF KATAKANA\n\
             0x30FC KATAKANA\n0x4E00..0x9FFF KANJI\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("unk.def"),
            "DEFAULT,1,1,9000,名詞,一般,*,*,*,*,*\nSPACE,2,2,9000,記号,空白,*,*,*,*,*\n\
             KANJI,1,1,9000,名詞,一般,*,*,*,*,*\nHIRAGANA,1,1,9000,名詞,一般,*,*,*,*,*\n\
             KATAKANA,1,1,4000,名詞,一般,*,*,*,*,*\n",
        )
        .unwrap();
    }

    /// Writes a small MeCab dictionary in mecab-ko-dic's layout to `dir`.
    pub(crate) fn write_kodic(dir: &Path) {
        std::fs::write(
            dir.join("lex.csv"),
            "서울,1,1,1000,NNP,지명,T,서울,*,*,*,*\n\
             은,2,2,500,JX,*,T,은,*,*,*,*\n\
             썸남,1,1,1500,NNG,*,T,썸남,Compound,*,*,썸/NNG/*+남/NNG/*\n\
             이,2,2,500,JKS,*,F,이,*,*,*,*\n\
             입니다,2,2,800,VCP+EF,*,F,입니다,Inflect,VCP,EF,이/VCP/*+ㅂ니다/EF/*\n",
        )
        .unwrap();
        std::fs::write(dir.join("matrix.def"), "3 3\n0 1 0\n1 2 -200\n2 0 0\n").unwrap();
        std::fs::write(
            dir.join("char.def"),
            "DEFAULT 0 1 0\nHANGUL 0 1 2\n0xAC00..0xD7A3 HANGUL\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("unk.def"),
            "DEFAULT,1,1,9000,SY,*,*,*,*,*,*,*\nHANGUL,1,1,9000,UNKNOWN,*,*,*,*,*,*,*\n",
        )
        .unwrap();
    }

    pub(crate) fn write_frequency(file: &Path) {
        std::fs::write(
            file,
            "研究 2000 vn\n研究生 300 n\n生命 1500 n\n起源 800 n\n命 20 n\n",
        )
        .unwrap();
    }

    fn texts(d: &Dictionary, s: &str) -> Vec<String> {
        tokens(d, s).into_iter().map(|t| t.text).collect()
    }

    #[test]
    fn japanese_words_parts_of_speech_and_base_forms() {
        let tmp = tempfile::tempdir().unwrap();
        write_ipadic(tmp.path());
        let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::Ipadic).unwrap()).unwrap();
        // particles go and leave a gap, the inflected verb becomes its base form, and
        // いる is one of Kuromoji's stop words
        assert_eq!(texts(&d, "東京都に住んでいる"), ["東京", "都", "住む"]);
        let positions: Vec<usize> = tokens(&d, "東京都に住んでいる")
            .iter()
            .map(|t| t.position)
            .collect();
        assert_eq!(positions, [0, 1, 3]);
        // the search mode penalty splits the four-character compound
        assert_eq!(texts(&d, "東京都庁"), ["東京", "都庁"]);
        // an unknown Katakana run is one word, without its final ー
        assert_eq!(texts(&d, "コンピューター"), ["コンピュータ"]);
        // half-width Katakana is folded first, and offsets point into the original
        let t = tokens(&d, "ｺﾝﾋﾟｭｰﾀｰと東京");
        assert_eq!(t[0].text, "コンピュータ");
        assert_eq!((t[0].offset_from, t[0].offset_to), (0, "ｺﾝﾋﾟｭｰﾀｰ".len()));
        assert_eq!(t[1].text, "東京");
        assert_eq!(
            (t[1].offset_from, t[1].offset_to),
            ("ｺﾝﾋﾟｭｰﾀｰと".len(), "ｺﾝﾋﾟｭｰﾀｰと東京".len())
        );
        // other words pass through
        assert_eq!(texts(&d, "Tokyo 2024 東京"), ["Tokyo", "2024", "東京"]);
    }

    #[test]
    fn categories_need_unknown_words() {
        let tmp = tempfile::tempdir().unwrap();
        write_ipadic(tmp.path());
        // DEFAULT has no unknown words, so a Latin word could end no path
        std::fs::write(
            tmp.path().join("unk.def"),
            "SPACE,2,2,9000,記号,空白,*,*,*,*,*\nKANJI,1,1,9000,名詞,一般,*,*,*,*,*\n\
             HIRAGANA,1,1,9000,名詞,一般,*,*,*,*,*\nKATAKANA,1,1,4000,名詞,一般,*,*,*,*,*\n",
        )
        .unwrap();
        let e = compile(tmp.path(), Layout::Ipadic).unwrap_err().to_string();
        assert!(
            e.contains("unk.def has no entry for the category DEFAULT"),
            "{e}"
        );
    }

    /// Two readings of `a`: a noun that is cheap but costly to end the text with, and a
    /// particle (dropped from the tokens) that costs 1 and ends the text for free.
    /// Switching between them costs 10,000.
    fn write_homographs(dir: &Path) {
        std::fs::write(
            dir.join("lex.csv"),
            "a,1,1,0,NNG,*,F,a,*,*,*,*\na,2,2,1,JKS,*,F,a,*,*,*,*\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("matrix.def"),
            "3 3\n0 0 0\n0 1 0\n0 2 0\n1 0 30000\n1 1 0\n1 2 10000\n\
             2 0 0\n2 1 10000\n2 2 0\n",
        )
        .unwrap();
        std::fs::write(dir.join("char.def"), "DEFAULT 0 1 0\n").unwrap();
        std::fs::write(dir.join("unk.def"), "DEFAULT,1,1,9000,SY,*,*,*,*,*,*,*\n").unwrap();
    }

    #[test]
    fn a_long_ambiguous_text_commits_to_the_cheapest_path_so_far() {
        let tmp = tempfile::tempdir().unwrap();
        write_homographs(tmp.path());
        let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::KoDic).unwrap()).unwrap();
        // within 1,024 UTF-16 units the best path of the whole text wins: particles
        assert!(texts(&d, &"a".repeat(1000)).is_empty());
        // past them, the tokenizer commits to the cheapest path so far, the nouns, as
        // Nori does
        let t = texts(&d, &"a".repeat(1025));
        assert_eq!(t.len(), 1024);
    }

    #[test]
    fn korean_compounds_and_particles() {
        let tmp = tempfile::tempdir().unwrap();
        write_kodic(tmp.path());
        let d = Dictionary::from_bytes(&compile(tmp.path(), Layout::KoDic).unwrap()).unwrap();
        assert_eq!(texts(&d, "서울은"), ["서울"]);
        assert_eq!(texts(&d, "썸남이"), ["썸", "남"]);
        // an inflected word becomes its morphemes, each over the whole word, and the
        // ending goes
        let t = tokens(&d, "서울입니다");
        assert_eq!(
            t.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["서울", "이"]
        );
        assert_eq!((t[1].offset_from, t[1].offset_to), (6, 15));
        // the words of a sentence are segmented together across its spaces, with the
        // offsets of the source
        let t = tokens(&d, "서울은  썸남이");
        assert_eq!(
            t.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            ["서울", "썸", "남"]
        );
        assert_eq!((t[1].offset_from, t[2].offset_to), (11, 17));
    }

    #[test]
    fn chinese_words_by_frequency() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("dict.txt");
        write_frequency(&f);
        let d = Dictionary::from_bytes(&compile(&f, Layout::Frequency).unwrap()).unwrap();
        assert_eq!(texts(&d, "研究生命起源"), ["研究", "生命", "起源"]);
        // characters the list lacks stand alone
        assert_eq!(texts(&d, "研究猫"), ["研究", "猫"]);
        assert_eq!(d.words(), 5);
    }

    #[test]
    fn kuromoji_normal_search_and_extended_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let non_stop_dir = tmp.path().join("non_stop");
        std::fs::create_dir(&non_stop_dir).unwrap();
        write_ipadic(&non_stop_dir);
        let bytes = compile(&non_stop_dir, Layout::Ipadic).unwrap();
        let search = Dictionary::from_bytes(&bytes).unwrap();
        let normal = search.with_mode(JapaneseMode::Normal);
        let extended = search.with_mode(JapaneseMode::Extended);

        // Search mode splits the 4-kanji compound; normal mode keeps it whole.
        assert_eq!(texts(&search, "東京都庁"), ["東京", "都庁"]);
        assert_eq!(texts(&normal, "東京都庁"), ["東京都庁"]);
        assert_eq!(texts(&extended, "東京都庁"), ["東京", "都庁"]);

        // Search and normal modes keep unknown runs grouped; extended mode splits unknown
        // runs into unigrams assigned Lucene's dedicated `CharacterDefinition.NGRAM` POS
        // (`記号-一般`, independent of `unk.def`'s DEFAULT row), which `JapaneseAnalyzer`'s
        // default POS stop filter drops while preserving position gaps (1 per unigram /
        // intact surrogate pair).
        assert_eq!(texts(&search, "コンピューター"), ["コンピュータ"]);
        assert_eq!(texts(&normal, "コンピューター"), ["コンピュータ"]);
        assert!(texts(&extended, "ZZZ").is_empty());
        assert!(texts(&extended, "コンピューター").is_empty());
        let toks = tokens(&extended, "東京ZZZ東京");
        assert_eq!(
            toks.iter()
                .map(|t| (t.position, t.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, "東京"), (4, "東京")]
        );
        // Two astral unknown characters count as 2 unigrams (positions 1 and 2), not 4
        // UTF-16 code units, matching Lucene 9.11.1 `JapaneseAnalyzer(Mode.EXTENDED)`.
        let astral_toks = tokens(&extended, "東京𠀀𠀁東京");
        assert_eq!(
            astral_toks
                .iter()
                .map(|t| (t.position, t.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, "東京"), (3, "東京")]
        );
    }

    #[test]
    fn kuromoji_and_nori_user_dictionaries() {
        let tmp = tempfile::tempdir().unwrap();
        // Kuromoji user dictionary: custom segmentation + POS + comment/blank handling.
        write_ipadic(tmp.path());
        let ja_base =
            Dictionary::from_bytes(&compile(tmp.path(), Layout::Ipadic).unwrap()).unwrap();
        let ja_user = UserDictionary::parse_japanese(
            "# custom Japanese words\n\n\
             東京都庁,東京 都 庁,トウキョウ ト チョウ,カスタム名詞\n\
             捨て語,捨て語,ステゴ,助詞\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(ja_user.layout(), Layout::Ipadic);
        assert_eq!(ja_user.words(), 2);
        let ja = ja_base.with_user_dict(Some(Arc::new(ja_user))).unwrap();
        assert_eq!(ja.sha256, ja_base.sha256);
        assert_ne!(ja.fingerprint(), ja_base.fingerprint());
        assert_eq!(texts(&ja, "東京都庁"), ["東京", "都", "庁"]);
        // A user entry with a stop-tag POS is filtered and leaves a position gap.
        let t = tokens(&ja, "東京捨て語京都");
        assert_eq!(
            t.iter()
                .map(|tok| (tok.position, tok.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, "東京"), (2, "京都")]
        );
        // Mismatched segmentation/reading counts are refused.
        assert!(UserDictionary::parse_japanese("東京,東 京,トウキョウ,名詞\n").is_err());
        assert!(UserDictionary::parse_japanese("東京,京都,キョウト,名詞\n").is_err());

        // Nori user dictionary: custom noun + custom compound + comments.
        let ko_dir = tmp.path().join("ko");
        std::fs::create_dir(&ko_dir).unwrap();
        write_kodic(&ko_dir);
        let ko_base = Dictionary::from_bytes(&compile(&ko_dir, Layout::KoDic).unwrap()).unwrap();
        let ko_user = UserDictionary::parse_korean(
            "# custom Korean entries\n\
             세종시 세종 시 # compound\n\
             스파클즈\n",
        )
        .unwrap()
        .unwrap();
        assert_eq!(ko_user.layout(), Layout::KoDic);
        assert_eq!(ko_user.words(), 2);
        let ko = ko_base.with_user_dict(Some(Arc::new(ko_user))).unwrap();
        assert_eq!(ko.sha256, ko_base.sha256);
        assert_ne!(ko.fingerprint(), ko_base.fingerprint());
        assert_eq!(texts(&ko, "세종시 스파클즈"), ["세종", "시", "스파클즈"]);
        // Cross-layout user dict is refused.
        assert!(ja_base.with_user_dict(ko.user_dict().cloned()).is_err());
    }

    #[test]
    fn ja_and_ko_cut_long_unknown_run_inside_surrogate_pair() {
        // 1 BMP DEFAULT char + 512 astral chars (U+20000) = 1 + 1024 = 1025 UTF-16 units.
        // At MAX_UNKNOWN = 1024, unit 1023 is the high surrogate and unit 1024 is the
        // low surrogate, so Lucene emits U+FFFD at the end of token 0 and U+FFFD as token 1.
        let mut s = String::from("\u{0530}");
        for _ in 0..512 {
            s.push('\u{20000}');
        }

        let tmp = tempfile::tempdir().unwrap();
        let ja_dir = tmp.path().join("ja");
        std::fs::create_dir(&ja_dir).unwrap();
        write_ipadic(&ja_dir);
        let ja = Dictionary::from_bytes(&compile(&ja_dir, Layout::Ipadic).unwrap()).unwrap();
        let ja_toks = tokens(&ja, &s);
        assert_eq!(ja_toks.len(), 2);
        assert_eq!(ja_toks[0].text.encode_utf16().count(), 1024);
        assert!(ja_toks[0].text.ends_with('\u{FFFD}'));
        assert_eq!(ja_toks[1].text, "\u{FFFD}");

        let ko_dir = tmp.path().join("ko");
        std::fs::create_dir(&ko_dir).unwrap();
        write_kodic(&ko_dir);
        let ko = Dictionary::from_bytes(&compile(&ko_dir, Layout::KoDic).unwrap()).unwrap();
        let ko_toks = tokens(&ko, &s);
        assert_eq!(ko_toks.len(), 2);
        assert_eq!(ko_toks[0].text.encode_utf16().count(), 1024);
        assert!(ko_toks[0].text.ends_with('\u{FFFD}'));
        assert_eq!(ko_toks[1].text, "\u{FFFD}");

        // Legacy v1 compatibility mode (used for immutable pre-upgrade snapshot pins)
        // reproduces the earlier cut before the crossing surrogate pair.
        let ja_legacy = ja.with_legacy_morph_v1();
        let ja_legacy_toks = tokens(&ja_legacy, &s);
        assert_eq!(ja_legacy_toks.len(), 2);
        assert_eq!(ja_legacy_toks[0].text.encode_utf16().count(), 1023);
        assert_eq!(ja_legacy_toks[1].text, "\u{20000}");

        let ko_legacy = ko.with_legacy_morph_v1();
        let ko_legacy_toks = tokens(&ko_legacy, &s);
        assert_eq!(ko_legacy_toks.len(), 2);
        assert_eq!(ko_legacy_toks[0].text.encode_utf16().count(), 1023);
        assert_eq!(ko_legacy_toks[1].text, "\u{20000}");

        // Legacy v1 Kuromoji search-mode penalty counted UTF-16 length while checking only
        // each scalar's high-surrogate category. When 0xD840 is classified as KANJI and low
        // surrogates stay DEFAULT, pre-upgrade v1 applies the 6,000 compound penalty to
        // `𠀀𠀀` (splitting it into `["𠀀", "𠀀"]`), whereas UTF-16 v2 applies no penalty
        // (keeping `["𠀀𠀀"]`).
        let astral_ja_dir = tmp.path().join("ja-astral-kanji");
        std::fs::create_dir(&astral_ja_dir).unwrap();
        std::fs::write(
            astral_ja_dir.join("char.def"),
            "DEFAULT 0 1 0\nKANJI 0 0 2\n0xD840 KANJI\n",
        )
        .unwrap();
        std::fs::write(
            astral_ja_dir.join("matrix.def"),
            "2 2\n0 0 0\n0 1 0\n1 0 0\n1 1 0\n",
        )
        .unwrap();
        std::fs::write(
            astral_ja_dir.join("lex.csv"),
            "\u{20000},1,1,1000,名詞,一般,*,*,*,*,*,*,*\n\
             \u{20000}\u{20000},1,1,0,名詞,一般,*,*,*,*,*,*,*\n",
        )
        .unwrap();
        std::fs::write(
            astral_ja_dir.join("unk.def"),
            "DEFAULT,1,1,9000,名詞,一般,*,*,*,*,*\n\
             KANJI,1,1,9000,名詞,一般,*,*,*,*,*\n",
        )
        .unwrap();
        let astral_ja =
            Dictionary::from_bytes(&compile(&astral_ja_dir, Layout::Ipadic).unwrap()).unwrap();
        assert_eq!(
            texts(&astral_ja, "\u{20000}\u{20000}"),
            ["\u{20000}\u{20000}"]
        );
        assert_eq!(
            texts(&astral_ja.with_legacy_morph_v1(), "\u{20000}\u{20000}"),
            ["\u{20000}", "\u{20000}"]
        );
    }

    #[test]
    fn sidecar_user_dict_and_ja_mode_variants_load_from_dir() {
        let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = DirGuard(dir());
        let tmp = tempfile::tempdir().unwrap();
        let dicts = tmp.path().join("dicts");
        set_dir(&dicts);

        let src = tmp.path().join("ja");
        std::fs::create_dir(&src).unwrap();
        write_ipadic(&src);
        let bytes = compile(&src, Layout::Ipadic).unwrap();
        let base_sha = install("ja-dict", &bytes).unwrap();

        // `Layout::of` and `install` accept only canonical installable dictionary names,
        // while `Layout::matches_name` and `load` admit Kuromoji mode aliases.
        assert_eq!(Layout::of("ja-dict"), Some(Layout::Ipadic));
        assert_eq!(Layout::of("ja-dict-normal"), None);
        assert_eq!(Layout::of("ja-dict-extended"), None);
        assert!(install("ja-dict-normal", &bytes).is_err());
        assert!(install("ja-dict-extended", &bytes).is_err());
        assert!(Layout::Ipadic.matches_name("ja-dict-normal"));
        assert!(Layout::Ipadic.matches_name("ja-dict-extended"));

        let d_search = load("ja-dict").unwrap();
        let d_normal = load("ja-dict-normal").unwrap();
        let d_ext = load("ja-dict-extended").unwrap();
        assert_eq!(d_search.mode(), JapaneseMode::Search);
        assert_eq!(d_normal.mode(), JapaneseMode::Normal);
        assert_eq!(d_ext.mode(), JapaneseMode::Extended);
        assert!(Arc::ptr_eq(&d_search.data, &d_normal.data));
        assert!(Arc::ptr_eq(&d_search.data, &d_ext.data));
        // `Dictionary.sha256` and `install()` always match the raw `.sdict` file digest,
        // while `fingerprint()` folds the tokenizer revision, mode, and user dictionary.
        let raw_file_sha = hex(&sha2::Sha256::digest(&bytes));
        assert_eq!(base_sha, raw_file_sha);
        assert_eq!(d_search.sha256, raw_file_sha);
        assert_eq!(d_normal.sha256, raw_file_sha);
        assert_eq!(d_ext.sha256, raw_file_sha);
        assert_ne!(d_search.fingerprint(), raw_file_sha);
        assert_ne!(d_normal.fingerprint(), d_search.fingerprint());
        assert_ne!(d_ext.fingerprint(), d_search.fingerprint());
        assert_ne!(d_normal.fingerprint(), d_ext.fingerprint());
        assert!(d_search.matches_legacy_morph_v1(Some(&raw_file_sha)));
        assert!(!d_normal.matches_legacy_morph_v1(Some(&raw_file_sha)));
        assert_eq!(texts(&d_normal, "東京都庁"), ["東京都庁"]);
        assert_eq!(texts(&d_search, "東京都庁"), ["東京", "都庁"]);

        // Installing a sidecar `ja-dict.user.txt` updates loaded tokens and `fingerprint()`,
        // while keeping `sha256` equal to the raw `.sdict` digest.
        std::fs::write(
            user_dict_path_of("ja-dict"),
            "東京都庁,東京 都 庁,トウキョウ ト チョウ,カスタム名詞\n",
        )
        .unwrap();
        let d_with_user = load("ja-dict").unwrap();
        assert_eq!(d_with_user.sha256, raw_file_sha);
        assert_ne!(d_with_user.fingerprint(), d_search.fingerprint());
        assert_eq!(texts(&d_with_user, "東京都庁"), ["東京", "都", "庁"]);

        // Invalid UTF-8 sidecar bytes (e.g. EUC-JP `A4 A2 0A`) must fail cleanly on normal
        // `load`, while `load_base` still opens the underlying `.sdict` for raw-digest pins.
        let ko_src = tmp.path().join("ko");
        std::fs::create_dir(&ko_src).unwrap();
        write_kodic(&ko_src);
        let ko_bytes = compile(&ko_src, Layout::KoDic).unwrap();
        let ko_raw_sha = hex(&sha2::Sha256::digest(&ko_bytes));
        let ko_sha = install("ko-dict", &ko_bytes).unwrap();
        assert_eq!(ko_sha, ko_raw_sha);
        let ko_loaded = load("ko-dict").unwrap();
        assert_ne!(ko_loaded.fingerprint(), ko_raw_sha);
        assert!(ko_loaded.matches_legacy_morph_v1(Some(&ko_raw_sha)));
        std::fs::write(user_dict_path_of("ko-dict"), [0xA4, 0xA2, 0x0A]).unwrap();
        assert!(load("ko-dict").is_err());
        let ko_base = load_base("ko-dict").unwrap();
        assert_eq!(ko_base.sha256, ko_raw_sha);
        assert!(ko_base.user_dict().is_none());
        assert!(ko_base.matches_legacy_morph_v1(Some(&ko_raw_sha)));

        // Legacy `Layout::Frequency` keeps `fingerprint() == sha256 == raw_file_sha`.
        let freq_file = tmp.path().join("freq.txt");
        write_frequency(&freq_file);
        let freq_bytes = compile(&freq_file, Layout::Frequency).unwrap();
        let freq_raw_sha = hex(&sha2::Sha256::digest(&freq_bytes));
        let freq_d = Dictionary::from_bytes(&freq_bytes).unwrap();
        assert_eq!(freq_d.sha256, freq_raw_sha);
        assert_eq!(freq_d.fingerprint(), freq_raw_sha);
    }

    #[test]
    fn smartcn_segmentation_text_source_and_install() {
        let tmp = tempfile::tempdir().unwrap();
        let sc_dir = tmp.path().join("smartcn");
        std::fs::create_dir(&sc_dir).unwrap();
        std::fs::write(
            sc_dir.join("coredict.txt"),
            "始##始 100000\n末##末 100000\n未##串 10000\n未##数 10000\n\
             研究 5000\n生命 4000\n研究生 200\n的 20000\n起源 3000\n\
             研 50\n究 50\n生 50\n命 50\n起 50\n源 50\n",
        )
        .unwrap();
        std::fs::write(
            sc_dir.join("bigramdict.txt"),
            "始##始@研究 1000\n研究@生命 800\n生命@的 600\n的@起源 500\n起源@末##末 500\n",
        )
        .unwrap();
        let bytes = compile(&sc_dir, Layout::SmartCn).unwrap();
        let d = Dictionary::from_bytes(&bytes).unwrap();
        assert_eq!(d.layout(), Layout::SmartCn);
        assert_eq!(d.words(), 15);
        assert_eq!(texts(&d, "研究生命的起源"), ["研究", "生命", "的", "起源"]);
        // Full-width folding, Basic Latin lowercasing, Porter stemming, and punctuation stop gaps.
        let t = tokens(&d, "Ｈｅｌｌｏ，Running　１２３！");
        assert_eq!(
            t.iter()
                .map(|tok| (tok.position, tok.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, "hello"), (2, "run"), (3, "123")]
        );
        // Layout::SmartCn installs and loads cleanly under `zh-dict`.
        let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = DirGuard(dir());
        set_dir(tmp.path().join("dicts"));
        let sha = install("zh-dict", &bytes).unwrap();
        let loaded = load("zh-dict").unwrap();
        assert_eq!(loaded.sha256, sha);
        assert_eq!(loaded.layout(), Layout::SmartCn);

        // P2-4: ordinary newlines do not break SmartCN sentences, while U+2029 does.
        assert_eq!(texts(&loaded, "研\n究"), ["研究"]);
        assert_eq!(texts(&loaded, "研\r\n究"), ["研究"]);
        assert_eq!(texts(&loaded, "研\n\n究"), ["研究"]);
        let para = tokens(&loaded, "研\u{2029}究");
        assert_eq!(
            para.iter()
                .map(|t| (t.position, t.text.as_str()))
                .collect::<Vec<_>>(),
            [(0, "研"), (2, "究")]
        );

        // P2-5: SmartCN normalizer preserves full-width characters (matching Lucene's
        // `SmartChineseAnalyzer.normalize`), while legacy Frequency folds widths.
        let norm_zh = |s: &str| {
            let mut an = crate::normalizer(Some(crate::Analyzer::ZhDict));
            let mut st = an.token_stream(s);
            let mut out = String::new();
            while st.advance() {
                out.push_str(&st.token().text);
            }
            out
        };
        assert_eq!(norm_zh("ＦＯＯ"), "ｆｏｏ");
        assert_eq!(norm_zh("FOO"), "foo");

        let freq_file = tmp.path().join("legacy.txt");
        write_frequency(&freq_file);
        let freq_bytes = compile(&freq_file, Layout::Frequency).unwrap();
        install("zh-dict", &freq_bytes).unwrap();
        assert_eq!(norm_zh("ＦＯＯ"), "foo");

        // Replacing `zh-dict` on disk beneath an already-open searcher must not change
        // expanded wildcard/prefix normalization for that open index generation.
        use tantivy::collector::Count;
        use tantivy::schema::{IndexRecordOption, Schema, TextFieldIndexing, TextOptions};
        use tantivy::{Index, doc, tokenizer::TextAnalyzer};

        let make_searcher = |d: Arc<Dictionary>| {
            let mut sb = Schema::builder();
            let opts = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer("zh-dict")
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            );
            let field = sb.add_text_field("t", opts);
            let idx = Index::create_in_ram(sb.build());
            let tok = TextAnalyzer::builder(DictTokenizer(d))
                .filter(crate::filters::MapFilter(crate::filters::lowercase))
                .build();
            idx.tokenizers().register("zh-dict", tok);
            let mut w = idx.writer_with_num_threads(1, 15_000_000).unwrap();
            w.add_document(doc!(field => "foobar")).unwrap();
            w.commit().unwrap();
            (idx.reader().unwrap().searcher(), field)
        };

        let (freq_searcher, freq_field) = make_searcher(load("zh-dict").unwrap());
        let q1 = crate::lucene::parse(
            "ＦＯＯ*",
            &freq_searcher,
            freq_field,
            Some(crate::Analyzer::ZhDict),
        )
        .unwrap();
        assert_eq!(freq_searcher.search(&q1.query, &Count).unwrap(), 1);

        // Replace on-disk `zh-dict` with SmartCN while `freq_searcher` stays open.
        install("zh-dict", &bytes).unwrap();
        let q2 = crate::lucene::parse(
            "ＦＯＯ*",
            &freq_searcher,
            freq_field,
            Some(crate::Analyzer::ZhDict),
        )
        .unwrap();
        assert_eq!(freq_searcher.search(&q2.query, &Count).unwrap(), 1);
        let q2_adj = crate::lucene::parse_adjusted(
            "ＦＯＯ*",
            &freq_searcher,
            freq_field,
            Some(crate::Analyzer::ZhDict),
            None,
            None,
        )
        .unwrap();
        assert_eq!(freq_searcher.search(&q2_adj.query, &Count).unwrap(), 1);

        // And conversely: an open SmartCN searcher keeps SmartCN normalization when the
        // on-disk dictionary is swapped back to Frequency.
        let (sc_searcher, sc_field) = make_searcher(load("zh-dict").unwrap());
        install("zh-dict", &freq_bytes).unwrap();
        let q3 = crate::lucene::parse(
            "ＦＯＯ*",
            &sc_searcher,
            sc_field,
            Some(crate::Analyzer::ZhDict),
        )
        .unwrap();
        assert_eq!(sc_searcher.search(&q3.query, &Count).unwrap(), 0);
        let q4 = crate::lucene::parse(
            "foo*",
            &sc_searcher,
            sc_field,
            Some(crate::Analyzer::ZhDict),
        )
        .unwrap();
        assert_eq!(sc_searcher.search(&q4.query, &Count).unwrap(), 1);
    }

    #[test]
    fn smartcn_validation_and_dense_prefix_graph() {
        let tmp = tempfile::tempdir().unwrap();

        // P2-6a: core frequency i32 overflow is rejected cleanly without panicking.
        let d_ovf = tmp.path().join("ovf");
        std::fs::create_dir(&d_ovf).unwrap();
        std::fs::write(d_ovf.join("coredict.txt"), "北 2147483647\n北 1\n").unwrap();
        std::fs::write(d_ovf.join("bigramdict.txt"), "").unwrap();
        assert!(compile(&d_ovf, Layout::SmartCn).is_err());

        // P2-6b: bigram frequency i32 overflow and non-positive frequencies are rejected.
        let d_bovf = tmp.path().join("bovf");
        std::fs::create_dir(&d_bovf).unwrap();
        std::fs::write(d_bovf.join("coredict.txt"), "北 10\n京 10\n").unwrap();
        std::fs::write(d_bovf.join("bigramdict.txt"), "北@京 2147483647\n北@京 1\n").unwrap();
        assert!(compile(&d_bovf, Layout::SmartCn).is_err());

        let d_neg = tmp.path().join("neg");
        std::fs::create_dir(&d_neg).unwrap();
        std::fs::write(d_neg.join("coredict.txt"), "北 -5\n").unwrap();
        std::fs::write(d_neg.join("bigramdict.txt"), "").unwrap();
        assert!(compile(&d_neg, Layout::SmartCn).is_err());

        // P2-6c: word longer than u16::MAX + 1 UTF-16 code units is rejected before encoding.
        let d_long = tmp.path().join("long");
        std::fs::create_dir(&d_long).unwrap();
        std::fs::write(
            d_long.join("coredict.txt"),
            format!("{} 1\n", "北".repeat(65_537)),
        )
        .unwrap();
        std::fs::write(d_long.join("bigramdict.txt"), "").unwrap();
        assert!(compile(&d_long, Layout::SmartCn).is_err());

        // P2-7a: Java serialized array with a non-null superclass descriptor is rejected.
        let d_super = tmp.path().join("super");
        std::fs::create_dir(&d_super).unwrap();
        let mut bad_super = vec![
            0xAC, 0xED, 0x00, 0x05, // STREAM_MAGIC + STREAM_VERSION
            0x75, // TC_ARRAY
            0x72, 0x00, 0x02, b'[', b'S', // TC_CLASSDESC "[S"
            0, 0, 0, 0, 0, 0, 0, 0,    // serialVersionUID
            0x02, // SC_SERIALIZABLE
            0x00, 0x00, // 0 fields
            0x78, // TC_ENDBLOCKDATA
            0x72, // non-null superclass TC_CLASSDESC (must be TC_NULL 0x70)
        ];
        std::fs::write(d_super.join("coredict.mem"), &bad_super).unwrap();
        std::fs::write(d_super.join("bigramdict.mem"), [0xAC, 0xED, 0x00, 0x05]).unwrap();
        assert!(compile(&d_super, Layout::SmartCn).is_err());

        // P2-7b: Truncated serialized short[] with declared length i32::MAX fails before alloc.
        bad_super.pop();
        bad_super.push(0x70); // TC_NULL superclass
        bad_super.extend_from_slice(&i32::MAX.to_be_bytes());
        let d_trunc = tmp.path().join("trunc");
        std::fs::create_dir(&d_trunc).unwrap();
        std::fs::write(d_trunc.join("coredict.mem"), &bad_super).unwrap();
        std::fs::write(d_trunc.join("bigramdict.mem"), [0xAC, 0xED, 0x00, 0x05]).unwrap();
        assert!(compile(&d_trunc, Layout::SmartCn).is_err());

        // P2-8: Pathological dense prefix chain does not materialize O(L^3) edges.
        let d_dense = tmp.path().join("dense");
        std::fs::create_dir(&d_dense).unwrap();
        let mut core = String::from("始##始 100000\n末##末 100000\n");
        for len in 1..=256 {
            core.push_str(&"北".repeat(len));
            core.push_str(" 10\n");
        }
        std::fs::write(d_dense.join("coredict.txt"), core).unwrap();
        std::fs::write(d_dense.join("bigramdict.txt"), "").unwrap();
        let dense = Dictionary::from_bytes(&compile(&d_dense, Layout::SmartCn).unwrap()).unwrap();
        let out = texts(&dense, &"北".repeat(256));
        assert!(!out.is_empty());
    }

    /// Compares `Layout::SmartCn` compiled from `$SPARKLES_SMARTCN_DIR` (`coredict.mem`
    /// and `bigramdict.mem`) against Lucene 9.11.1 `SmartChineseAnalyzer` output in
    /// `$SPARKLES_SMARTCN_IN` / `$SPARKLES_SMARTCN_OUT`.
    #[test]
    #[ignore]
    fn smartcn_agrees_with_lucene() {
        let dir = PathBuf::from(std::env::var("SPARKLES_SMARTCN_DIR").unwrap());
        let bytes = compile(&dir, Layout::SmartCn).unwrap();
        let d = Dictionary::from_bytes(&bytes).unwrap();
        let input = std::fs::read_to_string(std::env::var("SPARKLES_SMARTCN_IN").unwrap()).unwrap();
        let expected =
            std::fs::read_to_string(std::env::var("SPARKLES_SMARTCN_OUT").unwrap()).unwrap();
        let input_lines: Vec<&str> = input.lines().collect();
        let expected_lines: Vec<&str> = expected.lines().collect();
        assert!(!input_lines.is_empty(), "SPARKLES_SMARTCN_IN is empty");
        assert_eq!(
            input_lines.len(),
            expected_lines.len(),
            "SPARKLES_SMARTCN_IN ({}) and SPARKLES_SMARTCN_OUT ({}) line counts differ",
            input_lines.len(),
            expected_lines.len()
        );
        let mut diffs = Vec::new();
        for (idx, (line, exp)) in input_lines.into_iter().zip(expected_lines).enumerate() {
            let mut last: Option<usize> = None;
            let mut words = Vec::new();
            for tok in tokens(&d, line) {
                let inc = match last {
                    Some(l) => tok.position - l,
                    None => tok.position + 1,
                };
                last = Some(tok.position);
                words.push(if inc == 1 {
                    tok.text
                } else {
                    format!("+{inc}:{}", tok.text)
                });
            }
            let got = words.join(" ");
            if got != exp {
                diffs.push(format!("line {}: expected {exp:?}, got {got:?}", idx + 1));
            }
        }
        assert!(diffs.is_empty(), "diffs:\n{}", diffs.join("\n"));
    }

    /// Segments the lines of `$SPARKLES_SEGMENT_IN` with the installed dictionary
    /// `$SPARKLES_DICT` and writes them to `$SPARKLES_SEGMENT_OUT` (for checking a real
    /// dictionary by hand).
    #[test]
    #[ignore]
    fn segment_file() {
        let d = load(&std::env::var("SPARKLES_DICT").unwrap()).unwrap();
        let input = std::fs::read_to_string(std::env::var("SPARKLES_SEGMENT_IN").unwrap()).unwrap();
        let out: Vec<String> = input.lines().map(|l| texts(&d, l).join(" ")).collect();
        std::fs::write(
            std::env::var("SPARKLES_SEGMENT_OUT").unwrap(),
            out.join("\n") + "\n",
        )
        .unwrap();
    }

    #[test]
    fn the_format_is_versioned_and_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("dict.txt");
        write_frequency(&f);
        let bytes = compile(&f, Layout::Frequency).unwrap();
        let mut newer = bytes.clone();
        let next_version = FORMAT_VERSION + 1;
        newer[8..12].copy_from_slice(&next_version.to_le_bytes());
        let e = Dictionary::from_bytes(&newer).err().unwrap().to_string();
        assert!(e.contains(&format!("format version {next_version}")), "{e}");
        // format version 1 files remain readable
        let mut v1 = bytes.clone();
        v1[8..12].copy_from_slice(&1u32.to_le_bytes());
        let n = v1.len();
        let digest = sha2::Sha256::digest(&v1[..n - 32]);
        v1[n - 32..].copy_from_slice(&digest);
        assert_eq!(Dictionary::from_bytes(&v1).unwrap().words(), 5);
        let mut damaged = bytes.clone();
        let n = damaged.len();
        damaged[n / 2] ^= 1;
        let e = Dictionary::from_bytes(&damaged).err().unwrap().to_string();
        assert!(e.contains("damaged"), "{e}");
        assert!(Dictionary::from_bytes(b"not a dictionary at all, really not").is_err());
        // the same source compiles to the same bytes
        assert_eq!(bytes, compile(&f, Layout::Frequency).unwrap());
        // a malformed source is refused with its line
        std::fs::write(&f, "研究 lots\n").unwrap();
        let e = compile(&f, Layout::Frequency).err().unwrap().to_string();
        assert!(e.contains(":1:"), "{e}");
    }

    #[test]
    fn install_with_empty_dir_syncs_current_directory() {
        const CHILD: &str = "SPARKLES_TEXT_DICT_EMPTY_DIR_TEST";
        if std::env::var_os(CHILD).is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "dict::tests::install_with_empty_dir_syncs_current_directory",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .current_dir(tmp.path())
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "child test failed with {status}");
            assert!(tmp.path().join("zh-dict.sdict").is_file());
            return;
        }

        let src = Path::new("dict.txt");
        write_frequency(src);
        let bytes = compile(src, Layout::Frequency).unwrap();
        set_dir("");
        assert_eq!(path_of("zh-dict"), PathBuf::from("zh-dict.sdict"));
        let sha = install("zh-dict", &bytes).unwrap();
        sync_dir(Path::new("")).unwrap();
        let loaded = load("zh-dict").unwrap();
        assert_eq!(loaded.sha256, sha);
        assert_eq!(loaded.words(), 5);
    }

    static TEST_DIR_LOCK: Mutex<()> = Mutex::new(());

    struct DirGuard(PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            set_dir(&self.0);
        }
    }

    #[test]
    fn wrapper_constructor_runs_outside_cache_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = DirGuard(dir());
        let tmp = tempfile::tempdir().unwrap();
        set_dir(tmp.path().join("dicts"));

        let src = tmp.path().join("dict.txt");
        std::fs::write(&src, "研究 100\n生命 100\n").unwrap();
        let v1 = compile(&src, Layout::Frequency).unwrap();
        std::fs::write(&src, "研究 200\n起源 100\n").unwrap();
        let v2 = compile(&src, Layout::Frequency).unwrap();
        let sha_v1 = install("zh-dict", &v1).unwrap();

        // A panic in the wrapper constructor must not poison LOADED.
        let panicked = std::panic::catch_unwind(|| {
            load_with_wrapper::<()>("zh-dict", |_| panic!("test wrapper constructor"))
        });
        assert!(panicked.is_err());

        let plain = load("zh-dict").unwrap();
        assert_eq!(plain.sha256, sha_v1);

        // Re-entering load_with_wrapper from inside the constructor must not deadlock,
        // must reuse the winning wrapper, and must drop the unused wrapper outside LOADED.
        struct ReentrantWrapper {
            inner: Arc<Dictionary>,
            drop_reentered: Option<Arc<AtomicBool>>,
        }
        impl Drop for ReentrantWrapper {
            fn drop(&mut self) {
                if let Some(flag) = &self.drop_reentered {
                    let loaded = load("zh-dict").unwrap();
                    assert!(!loaded.sha256.is_empty());
                    flag.store(true, Ordering::SeqCst);
                }
            }
        }

        let loser_dropped_outside_lock = Arc::new(AtomicBool::new(false));
        let loser_flag = loser_dropped_outside_lock.clone();
        let mut inner_winner: Option<Arc<ReentrantWrapper>> = None;
        let outer = load_with_wrapper::<ReentrantWrapper>("zh-dict", |inner| {
            let winner = load_with_wrapper::<ReentrantWrapper>("zh-dict", |d| {
                Arc::new(ReentrantWrapper {
                    inner: d,
                    drop_reentered: None,
                })
            })
            .unwrap();
            inner_winner = Some(winner);
            Arc::new(ReentrantWrapper {
                inner,
                drop_reentered: Some(loser_flag),
            })
        })
        .unwrap();
        let winner = inner_winner.expect("inner load_with_wrapper ran");
        assert!(Arc::ptr_eq(&outer, &winner));
        assert!(Arc::ptr_eq(&outer.inner, &plain));
        assert!(loser_dropped_outside_lock.load(Ordering::SeqCst));

        let hit = load_with_wrapper::<ReentrantWrapper>("zh-dict", |_| {
            panic!("cached wrapper should be reused")
        })
        .unwrap();
        assert!(Arc::ptr_eq(&outer, &hit));

        // Replacing the dictionary while a wrapper constructor is in flight must not let
        // the stale constructor overwrite the newer version's cached wrapper.
        let sha_v2_cell = std::cell::RefCell::new(String::new());
        let stale = load_with_wrapper::<usize>("zh-dict", |_| {
            let sha_v2 = install("zh-dict", &v2).unwrap();
            *sha_v2_cell.borrow_mut() = sha_v2;
            let installed_v2 = load_with_wrapper::<usize>("zh-dict", |_| Arc::new(2)).unwrap();
            assert_eq!(*installed_v2, 2);
            Arc::new(1)
        })
        .unwrap();
        assert_eq!(*stale, 1);
        let current =
            load_with_wrapper::<usize>("zh-dict", |_| panic!("v2 wrapper should still be cached"))
                .unwrap();
        assert_eq!(*current, 2);
        assert_eq!(load("zh-dict").unwrap().sha256, *sha_v2_cell.borrow());
    }

    #[test]
    fn install_retires_only_superseded_cache_entry() {
        use std::fs::{File, FileTimes};
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, UNIX_EPOCH};

        let _turn = TEST_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _restore = DirGuard(dir());
        let tmp = tempfile::tempdir().unwrap();
        set_dir(tmp.path().join("dicts"));

        let src = tmp.path().join("dict.txt");
        std::fs::write(&src, "研究 100\n生命 100\n").unwrap();
        let v1 = compile(&src, Layout::Frequency).unwrap();
        std::fs::write(&src, "研究 200\n起源 100\n").unwrap();
        let v2 = compile(&src, Layout::Frequency).unwrap();
        std::fs::write(&src, "研究 300\n生命 150\n起源 90\n").unwrap();
        let v3 = compile(&src, Layout::Frequency).unwrap();

        struct TestWrapper {
            inner: Arc<Dictionary>,
            on_drop_reenter: Option<Arc<AtomicBool>>,
        }
        impl Drop for TestWrapper {
            fn drop(&mut self) {
                if let Some(flag) = &self.on_drop_reenter {
                    let loaded = load("zh-dict").unwrap();
                    assert!(!loaded.sha256.is_empty());
                    flag.store(true, Ordering::SeqCst);
                }
            }
        }

        // 1. Install v1, cache it with a wrapper, then overwrite the file on disk with v2
        // without reloading first. Retirement must evict the superseded v1 entry and drop
        // it outside LOADED.lock().
        let sha_v1 = install("zh-dict", &v1).unwrap();
        let path = path_of("zh-dict");
        File::open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1)))
            .unwrap();
        let dropped_outside_lock = Arc::new(AtomicBool::new(false));
        let drop_flag = dropped_outside_lock.clone();
        let w1 = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
            Arc::new(TestWrapper {
                inner,
                on_drop_reenter: Some(drop_flag),
            })
        })
        .unwrap();
        assert_eq!(w1.inner.sha256, sha_v1);
        let weak_w1 = Arc::downgrade(&w1);
        drop(w1);

        let sha_v2 = Dictionary::from_bytes(&v2).unwrap().sha256;
        std::fs::write(&path, &v2).unwrap();
        File::open(&path)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(2)))
            .unwrap();
        let v2_stamp = file_stamp(&path).ok();
        retire_superseded_after_install(&path, &sha_v2, v2_stamp);
        assert!(weak_w1.upgrade().is_none());
        assert!(dropped_outside_lock.load(Ordering::SeqCst));

        // 2. If a concurrent reader already loaded and cached v2 before install acquires
        // LOADED.lock(), retirement must leave that v2 entry untouched (Arc::ptr_eq).
        let w2_first = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
            Arc::new(TestWrapper {
                inner,
                on_drop_reenter: None,
            })
        })
        .unwrap();
        assert_eq!(w2_first.inner.sha256, sha_v2);
        let w2_second =
            load_with_wrapper::<TestWrapper>("zh-dict", |_| panic!("v2 wrapper should be cached"))
                .unwrap();
        assert!(Arc::ptr_eq(&w2_first, &w2_second));

        retire_superseded_after_install(&path, &sha_v2, v2_stamp);

        let w2_third = load_with_wrapper::<TestWrapper>("zh-dict", |_| {
            panic!("install retirement must not evict an already-cached v2")
        })
        .unwrap();
        assert!(Arc::ptr_eq(&w2_first, &w2_third));
        assert!(Arc::ptr_eq(&w2_first.inner, &w2_third.inner));

        // 3. Even if a file stamp collides, a mismatched sha256 still retires the entry.
        let weak_w2 = Arc::downgrade(&w2_first);
        drop((w2_first, w2_second, w2_third));
        retire_superseded_after_install(&path, &sha_v1, v2_stamp);
        assert!(weak_w2.upgrade().is_none());

        // 4. If a newer v3 already replaced v2 on disk and was cached, a lagging v2
        // retirement must not evict the cached v3 entry.
        let sha_v3 = install("zh-dict", &v3).unwrap();
        let w3_first = load_with_wrapper::<TestWrapper>("zh-dict", |inner| {
            Arc::new(TestWrapper {
                inner,
                on_drop_reenter: None,
            })
        })
        .unwrap();
        assert_eq!(w3_first.inner.sha256, sha_v3);
        retire_superseded_after_install(&path, &sha_v2, v2_stamp);
        let w3_second = load_with_wrapper::<TestWrapper>("zh-dict", |_| {
            panic!("lagging v2 retirement must not evict cached v3")
        })
        .unwrap();
        assert!(Arc::ptr_eq(&w3_first, &w3_second));
    }
}
