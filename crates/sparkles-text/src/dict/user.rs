//! User dictionaries for `ja-dict` (Kuromoji) and `ko-dict` (Nori).
//!
//! Formats follow Lucene 9.11.1's `UserDictionary` classes (Apache-2.0, Copyright The
//! Apache Software Foundation):
//!
//! * Japanese (`ja-dict`): UTF-8 CSV lines `surface,segmentation,readings,pos`. Lines
//!   starting with `#` and blank lines are ignored. `segmentation` and `readings` are
//!   space-separated lists with the same number of entries, and the segments without
//!   whitespace must equal `surface` without whitespace.
//! * Korean (`ko-dict`): UTF-8 whitespace-separated lines `surface [seg1 seg2 ...]`.
//!   Comments starting with `#` anywhere on a line and blank lines are ignored. A single
//!   token adds a custom noun (`NNG`); following tokens decompose it as a compound whose
//!   segments' UTF-16 lengths must not exceed `surface`'s.

use super::{Layout, bad, csv_fields, hex};
use crate::DictError as Error;
use sha2::Digest;
use tantivy_fst::raw::Fst;

type Result<T> = std::result::Result<T, Error>;

/// Kuromoji's fixed connection id and cost for user-dictionary words.
pub(super) const JA_LEFT_ID: u16 = 5;
pub(super) const JA_RIGHT_ID: u16 = 5;
pub(super) const USER_WORD_COST: i32 = -100_000;

/// Nori's fixed connection ids for user-dictionary nouns (`NNG`).
pub(super) const KO_LEFT_ID: u16 = 1781;
const KO_RIGHT_ID: u16 = 3533;
const KO_RIGHT_ID_T: u16 = 3535;
const KO_RIGHT_ID_F: u16 = 3534;

#[derive(Clone, Debug)]
pub(super) struct JaUserEntry {
    /// UTF-16 code-unit length of each segment in the phrase.
    pub(super) segments: Vec<u16>,
    /// Part of speech shared by every segment of the phrase.
    pub(super) pos: String,
}

#[derive(Clone, Debug)]
pub(super) struct KoUserEntry {
    pub(super) right_id: u16,
    /// UTF-16 code-unit length of each morpheme for a compound, or `None` for a single noun.
    pub(super) segments: Option<Vec<u16>>,
}

#[derive(Debug)]
enum Entries {
    Japanese(Vec<JaUserEntry>),
    Korean(Vec<KoUserEntry>),
}

/// A compiled user dictionary for Kuromoji (`ja-dict`) or Nori (`ko-dict`).
pub struct UserDictionary {
    fst: Fst<Vec<u8>>,
    entries: Entries,
    sha256: String,
}

impl std::fmt::Debug for UserDictionary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UserDictionary")
            .field("layout", &self.layout())
            .field("words", &self.words())
            .field("sha256", &self.sha256)
            .finish()
    }
}

impl UserDictionary {
    /// Parses a Kuromoji user dictionary (`surface,segmentation,readings,pos` per line).
    /// Returns `Ok(None)` when the input has no entries (only blank lines or comments),
    /// matching Lucene's `UserDictionary.open`.
    pub fn parse_japanese(text: &str) -> Result<Option<UserDictionary>> {
        let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
        for (idx, raw) in text.lines().enumerate() {
            let line = if raw.starts_with('#') { "" } else { raw };
            if line.trim().is_empty() {
                continue;
            }
            let fields = csv_fields(line);
            if fields.len() < 4 {
                return Err(bad(format!(
                    "user dictionary line {}: expected surface,segmentation,readings,pos",
                    idx + 1
                )));
            }
            rows.push((idx + 1, fields));
        }
        if rows.is_empty() {
            return Ok(None);
        }
        // Sort by surface in UTF-8 byte order (required by tantivy_fst::MapBuilder).
        rows.sort_by(|a, b| a.1[0].as_bytes().cmp(b.1[0].as_bytes()));

        let mut builder = tantivy_fst::MapBuilder::memory();
        let mut entries = Vec::with_capacity(rows.len());
        let mut prev: Option<&str> = None;

        for (line_no, fields) in &rows {
            let token = &fields[0];
            if token.is_empty() {
                return Err(bad(format!(
                    "user dictionary line {line_no}: empty surface form"
                )));
            }
            if prev == Some(token.as_str()) {
                return Err(bad(format!(
                    "user dictionary line {line_no}: duplicate surface form {token:?}"
                )));
            }
            prev = Some(token.as_str());

            let surface: String = token.chars().filter(|c| !c.is_whitespace()).collect();
            let concat_seg: String = fields[1].chars().filter(|c| !c.is_whitespace()).collect();
            let segs = split_spaces(&fields[1]);
            let readings = split_spaces(&fields[2]);
            let pos = fields[3].clone();

            if segs.len() != readings.len() {
                return Err(bad(format!(
                    "user dictionary line {line_no}: entry {token:?} has {} segmentations but {} readings",
                    segs.len(),
                    readings.len()
                )));
            }
            if surface != concat_seg {
                return Err(bad(format!(
                    "user dictionary line {line_no}: entry {token:?} concatenated segmentation {concat_seg:?} does not match surface {surface:?}"
                )));
            }
            let mut seg_lens = Vec::with_capacity(segs.len());
            for seg in segs {
                let len = seg.encode_utf16().count();
                let len = u16::try_from(len).map_err(|_| {
                    bad(format!(
                        "user dictionary line {line_no}: segment {seg:?} is too long"
                    ))
                })?;
                seg_lens.push(len);
            }

            let ord = entries.len() as u64;
            builder.insert(token.as_bytes(), ord).map_err(bad)?;
            entries.push(JaUserEntry {
                segments: seg_lens,
                pos,
            });
        }

        let fst_bytes = builder.into_inner().map_err(bad)?;
        let fst = Fst::new(fst_bytes).map_err(bad)?;
        let sha256 = hex(&sha2::Sha256::digest(text.as_bytes()));
        Ok(Some(UserDictionary {
            fst,
            entries: Entries::Japanese(entries),
            sha256,
        }))
    }

    /// Parses a Nori user dictionary (`surface [seg1 seg2 ...]` per line).
    /// Returns `Ok(None)` when the input has no entries (only blank lines or comments),
    /// matching Lucene's `UserDictionary.open`.
    pub fn parse_korean(text: &str) -> Result<Option<UserDictionary>> {
        let mut raw_entries: Vec<(usize, String, String)> = Vec::new();
        for (idx, raw) in text.lines().enumerate() {
            let line = match raw.find('#') {
                Some(i) => &raw[..i],
                None => raw,
            };
            if line.trim().is_empty() {
                continue;
            }
            let Some(surface) = line.split_whitespace().next() else {
                continue;
            };
            raw_entries.push((idx + 1, surface.to_string(), line.to_string()));
        }
        if raw_entries.is_empty() {
            return Ok(None);
        }
        // Stable sort by surface in UTF-8 byte order; Lucene skips duplicate surfaces,
        // keeping the first one after sorting.
        raw_entries.sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()));

        let mut builder = tantivy_fst::MapBuilder::memory();
        let mut entries = Vec::with_capacity(raw_entries.len());
        let mut last_token: Option<String> = None;

        for (line_no, surface, line) in raw_entries {
            if last_token.as_deref() == Some(surface.as_str()) {
                continue;
            }
            let splits: Vec<&str> = line.split_whitespace().collect();
            let last_unit = line.encode_utf16().last().unwrap_or(0);
            let right_id = if is_nori_hangul(last_unit) {
                if has_hangul_coda(last_unit) {
                    KO_RIGHT_ID_T
                } else {
                    KO_RIGHT_ID_F
                }
            } else {
                KO_RIGHT_ID
            };

            let surface_units = surface.encode_utf16().count();
            let segments = if splits.len() == 1 {
                None
            } else {
                let mut lens = Vec::with_capacity(splits.len() - 1);
                let mut total = 0usize;
                for seg in &splits[1..] {
                    let n = seg.encode_utf16().count();
                    total += n;
                    let n = u16::try_from(n).map_err(|_| {
                        bad(format!(
                            "user dictionary line {line_no}: segment {seg:?} is too long"
                        ))
                    })?;
                    lens.push(n);
                }
                if total > surface_units {
                    return Err(bad(format!(
                        "user dictionary line {line_no}: entry {line:?} segmentation exceeds surface {surface:?}"
                    )));
                }
                Some(lens)
            };

            let ord = entries.len() as u64;
            builder.insert(surface.as_bytes(), ord).map_err(bad)?;
            entries.push(KoUserEntry { right_id, segments });
            last_token = Some(surface);
        }

        let fst_bytes = builder.into_inner().map_err(bad)?;
        let fst = Fst::new(fst_bytes).map_err(bad)?;
        let sha256 = hex(&sha2::Sha256::digest(text.as_bytes()));
        Ok(Some(UserDictionary {
            fst,
            entries: Entries::Korean(entries),
            sha256,
        }))
    }

    /// Which dictionary layout this user dictionary belongs to (`Ipadic` or `KoDic`).
    pub fn layout(&self) -> Layout {
        match self.entries {
            Entries::Japanese(_) => Layout::Ipadic,
            Entries::Korean(_) => Layout::KoDic,
        }
    }

    /// The number of surface entries in this user dictionary.
    pub fn words(&self) -> usize {
        match &self.entries {
            Entries::Japanese(v) => v.len(),
            Entries::Korean(v) => v.len(),
        }
    }

    /// Hex SHA-256 of the source text that built this user dictionary.
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    /// Finds every user-dictionary phrase starting at UTF-8 offset `from` in `text`,
    /// appending `(end_byte, phrase_id)` pairs to `out`.
    pub(super) fn lookup(&self, text: &str, from: usize, out: &mut Vec<(usize, u32)>) {
        let bytes = text.as_bytes();
        let mut node = self.fst.root();
        let mut acc = 0u64;
        for (i, &b) in bytes[from..].iter().enumerate() {
            let Some(t) = node.find_input(b) else {
                return;
            };
            let t = node.transition(t);
            acc += t.out.value();
            node = self.fst.node(t.addr);
            let end = from + i + 1;
            if node.is_final() && text.is_char_boundary(end) {
                let id = (acc + node.final_output().value()) as u32;
                out.push((end, id));
            }
        }
    }

    pub(super) fn ja_entry(&self, id: u32) -> &JaUserEntry {
        match &self.entries {
            Entries::Japanese(v) => &v[id as usize],
            Entries::Korean(_) => panic!("Korean user dictionary used with Japanese tokenizer"),
        }
    }

    pub(super) fn ko_entry(&self, id: u32) -> &KoUserEntry {
        match &self.entries {
            Entries::Korean(v) => &v[id as usize],
            Entries::Japanese(_) => panic!("Japanese user dictionary used with Korean tokenizer"),
        }
    }
}

/// Splits on runs of ASCII spaces, matching Java's `s.replaceAll("  *", " ").split(" ")`
/// (which drops trailing empty fields, preserves a leading empty field if `s` starts with
/// `' '`, and collapses multiple spaces to one).
fn split_spaces(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut start = 0;
    while i < bytes.len() {
        if bytes[i] == b' ' {
            parts.push(&s[start..i]);
            while i < bytes.len() && bytes[i] == b' ' {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        parts.push(&s[start..]);
    }
    while parts.last() == Some(&"") {
        parts.pop();
    }
    if parts.is_empty() {
        parts.push("");
    }
    parts
}

/// Code units classified as `HANGUL` in Nori's `mecab-ko-dic` `char.def`.
fn is_nori_hangul(unit: u16) -> bool {
    matches!(unit, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7A3)
}

/// Nori's `CharacterDefinition.hasCoda(char)`: `((ch - 0xAC00) % 28) != 0`.
fn has_hangul_coda(unit: u16) -> bool {
    ((unit as i32 - 0xAC00) % 28) != 0
}
