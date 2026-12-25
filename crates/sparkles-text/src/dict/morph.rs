//! The segmentation of Lucene's Kuromoji (`ja-dict`) and Nori (`ko-dict`) tokenizers, and
//! the filters of their analyzers.
//!
//! Both tokenizers run the Viterbi search over the lattice of every word of the
//! dictionary, and of every unknown word that `char.def` makes, that starts at each
//! UTF-16 code unit of the whole text, with the costs of the words and of each pair of
//! adjacent ones. They commit to a prefix of the best path wherever a single path is
//! left alive, and they drop words that start with punctuation.
//!
//! * Kuromoji runs on the text with its widths folded, supporting normal, search, and
//!   extended modes as well as an optional user dictionary. An unknown word is one code
//!   unit, or the run of code units of its category, punctuation or not as the first is,
//!   up to 1,024 UTF-16 code units. In search and extended modes, where a non-user word
//!   on the best path is long (more than two Han code units, or more than seven other
//!   code units), the lattice under it is scored again with a penalty on long words, and
//!   the best path under it is taken instead when it costs no more than the long word
//!   with its penalty. In extended mode, unknown words on the best path are additionally
//!   split into unigrams. The analyzer replaces inflected words by their base form, drops
//!   the parts of speech of `stoptags.txt` and the words of `stopwords.txt`, removes the
//!   final `ー` of a Katakana word of four characters or more and lowercases.
//! * Nori skips one space before a word and charges 3,000 for a word after a space that
//!   cannot start one (an ending, a particle, a copula or a suffix), and supports an
//!   optional user dictionary. An unknown word is one code unit, or the run of code units
//!   of one script, punctuation or digits or not as the first is, up to 1,024 UTF-16 code
//!   units. A compound is replaced by its parts and an inflected or preanalyzed word by
//!   its morphemes. The analyzer drops the parts of speech of its default stop tags,
//!   replaces a Hanja word by its Hangul reading and lowercases.
//!
//! The tokenizers read the text as UTF-16 code units, and Java's character properties
//! of Unicode 15.0 ([`super::java_tables`]). A character above U+FFFF occupies two code
//! units (high and low surrogate), so a 1,024-unit unknown run whose boundary falls
//! inside a surrogate pair cuts inside that pair just as Lucene does, emitting U+FFFD for
//! each unpaired half.
//!
//! This module is a port of `JapaneseTokenizer`, `KoreanTokenizer` and the filters of
//! `JapaneseAnalyzer` and `KoreanAnalyzer` in Lucene 9.11.1 (Apache-2.0, Copyright The
//! Apache Software Foundation). Kuromoji's `stoptags.txt` and `stopwords.txt` are copied
//! from the same release.

use super::java_tables::RANGES;
use super::user::{JA_LEFT_ID, JA_RIGHT_ID, KO_LEFT_ID, USER_WORD_COST};
use super::{Dictionary, JapaneseMode, Layout, NONE};
use tantivy::tokenizer::Token;

const PUNCT: u16 = 1;
const SPACE_SEPARATOR: u16 = 2;
const NON_SPACING_MARK: u16 = 4;
const DIGIT: u16 = 8;
const SCRIPT_COMMON: u16 = 1;
const SCRIPT_INHERITED: u16 = 2;
/// Kuromoji's and Nori's longest unknown word, in UTF-16 code units.
const MAX_UNKNOWN: usize = 1024;
/// How far, in UTF-16 code units, the tokenizers search past the committed prefix
/// before they commit to the cheapest path so far.
const MAX_BACKTRACE_GAP: usize = 1024;

/// The Java properties of a UTF-16 code unit.
fn java_u16(unit: u16) -> u16 {
    let i = RANGES.partition_point(|r| r.1 < unit);
    RANGES.get(i).map_or(0, |r| r.2)
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&unit)
}

/// A UTF-16 code unit of the text with what the tokenizers ask of it.
#[derive(Clone, Copy)]
struct Ch {
    /// start byte of the Unicode scalar in the analyzed UTF-8 string
    byte_from: usize,
    /// end byte of the Unicode scalar in the analyzed UTF-8 string
    byte_to: usize,
    /// true for BMP scalars and high surrogates; false for low surrogates
    is_char_start: bool,
    /// its `char.def` category, as Lucene's builder keeps it
    class: u8,
    java: u16,
}

impl Ch {
    fn punct(self) -> bool {
        self.java & PUNCT != 0
    }
    fn script(self) -> u16 {
        self.java >> 8
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Known,
    Unknown,
    User,
}

/// A node of the lattice: a word that ends at a UTF-16 position, with the cost of the
/// best path to its end and the node before it.
#[derive(Clone, Copy)]
struct Node {
    cost: i64,
    right: u16,
    /// where the node before it ends (Nori: before the skipped space)
    back: usize,
    /// where the word starts (after Nori's skipped space)
    start: usize,
    /// the node before it, at `back`
    back_index: usize,
    entry: u32,
    kind: NodeKind,
}

#[derive(Clone, Copy)]
enum WordKind {
    Dict(u32),
    User(u32),
    ExtendedUnigram,
}

/// A word of the best path: its UTF-16 range and dictionary/user origin.
#[derive(Clone, Copy)]
struct Word {
    start: usize,
    end: usize,
    kind: WordKind,
}

struct Lattice<'a> {
    d: &'a Dictionary,
    text: &'a str,
    units: Vec<u16>,
    cs: Vec<Ch>,
    /// the UTF-16 unit index at each UTF-8 char boundary of `text`
    unit_at_byte: Vec<u32>,
    nodes: Vec<Vec<Node>>,
    /// the furthest UTF-16 position a node ends at so far
    max_end: usize,
    /// where the last committed prefix ends (UTF-16 index)
    committed: usize,
    words: Vec<Word>,
    found: Vec<(usize, u32)>,
}

impl<'a> Lattice<'a> {
    fn new(d: &'a Dictionary, text: &'a str) -> Self {
        let mut units = Vec::with_capacity(text.len());
        let mut cs = Vec::with_capacity(text.len());
        let mut unit_at_byte = vec![u32::MAX; text.len() + 1];
        let mut buf = [0u16; 2];
        for (at, c) in text.char_indices() {
            unit_at_byte[at] = cs.len() as u32;
            let end = at + c.len_utf8();
            let encoded = c.encode_utf16(&mut buf);
            for (idx, &u) in encoded.iter().enumerate() {
                units.push(u);
                cs.push(Ch {
                    byte_from: at,
                    byte_to: end,
                    is_char_start: idx == 0,
                    class: d.lucene_class_u16(u),
                    java: java_u16(u),
                });
            }
        }
        unit_at_byte[text.len()] = cs.len() as u32;
        let mut nodes = vec![Vec::new(); cs.len() + 1];
        nodes[0].push(Node {
            cost: 0,
            right: 0,
            back: usize::MAX,
            start: 0,
            back_index: 0,
            entry: NONE,
            kind: NodeKind::Known,
        });
        Lattice {
            d,
            text,
            units,
            cs,
            unit_at_byte,
            nodes,
            max_end: 0,
            committed: 0,
            words: Vec::new(),
            found: Vec::new(),
        }
    }

    /// Whether the search has gone `MAX_BACKTRACE_GAP` UTF-16 units past the committed prefix.
    fn gap(&self, pos: usize) -> bool {
        pos - self.committed >= MAX_BACKTRACE_GAP
    }

    /// Keeps only the cheapest node at or after `pos`, as Lucene does before it forces a
    /// backtrace, and returns its position, where it is now the only node.
    fn prune_to_cheapest(&mut self, pos: usize) -> usize {
        let mut least: Option<(i64, usize, usize)> = None;
        for p in pos..=self.max_end {
            for (k, n) in self.nodes[p].iter().enumerate() {
                if least.is_none_or(|l| n.cost < l.0) {
                    least = Some((n.cost, p, k));
                }
            }
        }
        // a node always ends at `pos`, which the caller checked
        let (_, at, k) = least.expect("a live path");
        for p in pos..=self.max_end {
            if p == at {
                let n = self.nodes[p][k];
                self.nodes[p].clear();
                self.nodes[p].push(n);
            } else {
                self.nodes[p] = Vec::new();
            }
        }
        at
    }

    /// Frees the nodes of the positions before the committed prefix's end, which no path
    /// reads again.
    fn release(&mut self, from: usize) {
        for p in from..self.committed {
            self.nodes[p] = Vec::new();
        }
    }

    /// The dictionary words that start at UTF-16 position `i`: (end_u16, entry).
    fn known(&mut self, i: usize) -> Vec<(usize, u32)> {
        if !self.cs[i].is_char_start {
            return Vec::new();
        }
        self.found.clear();
        self.d
            .lookup(self.text, self.cs[i].byte_from, &mut self.found);
        self.found
            .iter()
            .map(|&(end_byte, e)| (self.unit_at_byte[end_byte] as usize, e))
            .collect()
    }

    /// The user-dictionary phrases that start at UTF-16 position `i`: (end_u16, phrase_id).
    fn user_matches(&mut self, i: usize) -> Vec<(usize, u32)> {
        let Some(user) = self.d.user.as_deref() else {
            return Vec::new();
        };
        if !self.cs[i].is_char_start {
            return Vec::new();
        }
        self.found.clear();
        user.lookup(self.text, self.cs[i].byte_from, &mut self.found);
        self.found
            .iter()
            .map(|&(end_byte, id)| (self.unit_at_byte[end_byte] as usize, id))
            .collect()
    }

    /// The entries of the unknown words of category `class`.
    fn unknown(&self, class: u8) -> std::ops::Range<u32> {
        let (s, n) = self.d.data.unknown[class as usize];
        s..s + n
    }

    /// The best node at `from` for a word with connection id `left`, and the cost
    /// through it.
    fn best_before(&self, from: usize, left: u16, extra: i64) -> (i64, usize) {
        let mut best = (i64::MAX, 0);
        for (k, n) in self.nodes[from].iter().enumerate() {
            let c = n.cost + self.d.connect(n.right, left) as i64 + extra;
            if c < best.0 {
                best = (c, k);
            }
        }
        best
    }

    /// The best node at the end of the text, with the cost of ending there.
    fn best_end(&self) -> usize {
        let n = self.cs.len();
        let mut best = (i64::MAX, 0);
        for (k, node) in self.nodes[n].iter().enumerate() {
            let c = node.cost + self.d.connect(node.right, 0) as i64;
            if c < best.0 {
                best = (c, k);
            }
        }
        best.1
    }

    /// Whether the search may commit to the best path up to `pos`: one node ends there
    /// and none after it.
    fn frontier(&self, pos: usize) -> bool {
        pos > self.committed && self.nodes[pos].len() == 1 && self.max_end <= pos
    }

    // ------------------------------------------------------------------- Kuromoji

    /// The words of the best path of Kuromoji in `mode`.
    fn kuromoji(mut self, mode: JapaneseMode) -> Vec<Word> {
        let search_mode = matches!(mode, JapaneseMode::Search | JapaneseMode::Extended);
        let extended_mode = mode == JapaneseMode::Extended;
        let n = self.cs.len();
        let mut pos = 0;
        let mut unknown_word_end_index: isize = -1;
        while pos < n {
            if self.nodes[pos].is_empty() {
                pos += 1;
                continue;
            }
            if self.frontier(pos) {
                self.backtrace_ja(pos, 0, search_mode, extended_mode);
                self.nodes[pos][0].cost = 0;
            }
            if self.gap(pos) {
                // Lucene's safety: commit to the cheapest path so far, which may not be
                // the best path of the whole text
                let at = self.prune_to_cheapest(pos);
                self.backtrace_ja(at, 0, search_mode, extended_mode);
                for n in &mut self.nodes[at] {
                    n.cost = 0;
                }
                pos = at;
                continue;
            }
            let mut any_matches = false;
            let user_hits = self.user_matches(pos);
            for &(end, id) in &user_hits {
                self.add_ja(pos, end, id, NodeKind::User, false);
                any_matches = true;
            }
            if !any_matches {
                let known = self.known(pos);
                for &(end, e) in &known {
                    self.add_ja(pos, end, e, NodeKind::Known, false);
                    any_matches = true;
                }
            }
            // In normal mode, Kuromoji skips greedy unknown-word generation inside a
            // previously emitted unknown word.
            if !search_mode && unknown_word_end_index > pos as isize {
                pos += 1;
                continue;
            }
            let first = self.cs[pos];
            if self.d.legacy_morph_v1 && !first.is_char_start {
                pos += 1;
                continue;
            }
            let cat = &self.d.data.categories[first.class as usize];
            if !any_matches || cat.invoke {
                let mut len =
                    if self.d.legacy_morph_v1 && pos + 1 < n && !self.cs[pos + 1].is_char_start {
                        2
                    } else {
                        1
                    };
                if cat.group {
                    while pos + len < n
                        && len < MAX_UNKNOWN
                        && self.cs[pos + len].class == first.class
                        && self.cs[pos + len].punct() == first.punct()
                    {
                        let step = if self.d.legacy_morph_v1
                            && pos + len + 1 < n
                            && !self.cs[pos + len + 1].is_char_start
                        {
                            2
                        } else {
                            1
                        };
                        if len + step > MAX_UNKNOWN {
                            break;
                        }
                        len += step;
                    }
                }
                for e in self.unknown(first.class) {
                    self.add_ja(pos, pos + len, e, NodeKind::Unknown, false);
                }
                unknown_word_end_index = (pos + len) as isize;
            }
            pos += 1;
        }
        if n > 0 {
            let k = self.best_end();
            self.backtrace_ja(n, k, search_mode, extended_mode);
        }
        self.words
    }

    fn ja_entry_cost_ids(&self, e: u32, kind: NodeKind) -> (u16, u16, i64) {
        if kind == NodeKind::User {
            (JA_LEFT_ID, JA_RIGHT_ID, USER_WORD_COST as i64)
        } else {
            let entry = self.d.data.entries[e as usize];
            // Kuromoji's dictionary keeps one id, the left one
            (entry.left, entry.left, entry.cost as i64)
        }
    }

    fn add_ja(&mut self, from: usize, end: usize, e: u32, kind: NodeKind, penalize: bool) {
        let (left, right, word_cost) = self.ja_entry_cost_ids(e, kind);
        let (cost, k) = self.best_before(from, left, 0);
        let mut cost = cost + word_cost;
        if penalize && kind != NodeKind::User {
            cost += self.penalty(from, end);
        }
        self.nodes[end].push(Node {
            cost,
            right,
            back: from,
            start: from,
            back_index: k,
            entry: e,
            kind,
        });
        self.max_end = self.max_end.max(end);
    }

    /// Kuromoji's search mode penalty of the word from `from` to `end` (in UTF-16 units).
    fn penalty(&self, from: usize, end: usize) -> i64 {
        let len = (end - from) as i64;
        if len <= 2 {
            return 0;
        }
        let word = &self.cs[from..end];
        let all_kanji = if self.d.legacy_morph_v1 {
            // Pre-upgrade v1 stored one category per Unicode scalar (the high surrogate's
            // category for astral scalars), while measuring length in UTF-16 code units.
            word.iter()
                .filter(|c| c.is_char_start)
                .all(|c| self.d.data.kanji.contains(&c.class))
        } else {
            word.iter().all(|c| self.d.data.kanji.contains(&c.class))
        };
        if all_kanji {
            (len - 2) * 3000
        } else if len > 7 {
            (len - 7) * 1700
        } else {
            0
        }
    }

    /// Follows the best path back from node `k` at `end` to the committed prefix, and
    /// appends its words.
    fn backtrace_ja(&mut self, end: usize, k: usize, search_mode: bool, extended_mode: bool) {
        if end == self.committed {
            return;
        }
        let mut words = Vec::new();
        let mut pos = end;
        let mut best = k;
        // the start of a long word replaced by the path under it
        let mut alternative: Option<usize> = None;
        // the left id of the word after this one
        let mut next_left: Option<u16> = None;
        while pos > self.committed {
            let node = self.nodes[pos][best];
            let (mut back, mut e, mut next, mut kind) =
                (node.back, node.entry, node.back_index, node.kind);
            if search_mode && alternative.is_none() && kind != NodeKind::User {
                let penalty = self.penalty(back, pos);
                if penalty > 0 {
                    let right = node.right;
                    let mut max_cost = node.cost + penalty;
                    if let Some(l) = next_left {
                        max_cost += self.d.connect(right, l) as i64;
                    }
                    self.rescore(back, pos, node.back_index);
                    let mut least: Option<(i64, usize)> = None;
                    for (i, n) in self.nodes[pos].iter().enumerate() {
                        let mut c = n.cost;
                        if let Some(l) = next_left {
                            c += self.d.connect(n.right, l) as i64;
                        }
                        if least.is_none_or(|x| c < x.0) {
                            least = Some((c, i));
                        }
                    }
                    if let Some((c, i)) = least
                        && c <= max_cost
                        && self.nodes[pos][i].back != back
                    {
                        alternative = Some(back);
                        let n = self.nodes[pos][i];
                        (back, e, next, kind) = (n.back, n.entry, n.back_index, n.kind);
                    }
                }
            }
            if alternative.is_some_and(|s| s >= back) {
                alternative = None;
            }
            if kind == NodeKind::User {
                let user = self.d.user.as_deref().expect("user dictionary present");
                let entry = user.ja_entry(e);
                let mut segs = Vec::with_capacity(entry.segments.len());
                let mut cur = back;
                for &seg_len in &entry.segments {
                    let seg_end = (cur + seg_len as usize).min(pos);
                    segs.push((cur, seg_end));
                    cur = seg_end;
                }
                for (s, seg_end) in segs.into_iter().rev() {
                    if seg_end > s {
                        words.push(Word {
                            start: s,
                            end: seg_end,
                            kind: WordKind::User(e),
                        });
                    }
                }
            } else if extended_mode && kind == NodeKind::Unknown {
                let length = pos - back;
                let mut i = length;
                while i > 0 {
                    i -= 1;
                    let mut char_len = 1;
                    if i > 0 && is_low_surrogate(self.units[back + i]) {
                        i -= 1;
                        char_len = 2;
                    }
                    if !self.cs[back + i].punct() {
                        words.push(Word {
                            start: back + i,
                            end: back + i + char_len,
                            kind: WordKind::ExtendedUnigram,
                        });
                    }
                }
            } else if !self.cs[back].punct() {
                words.push(Word {
                    start: back,
                    end: pos,
                    kind: WordKind::Dict(e),
                });
            }
            let (left_id, _, _) = self.ja_entry_cost_ids(e, kind);
            next_left = Some(left_id);
            pos = back;
            best = next;
        }
        let from = self.committed;
        self.committed = end;
        self.release(from);
        words.reverse();
        self.words.extend(words);
    }

    /// Scores the lattice from `start` to `end` again with the penalty on long words,
    /// keeping only the nodes that start at or after `start` and continuing from node
    /// `start_index` at `start` (Kuromoji's `pruneAndRescore`).
    fn rescore(&mut self, start: usize, end: usize, start_index: usize) {
        let mut forward: Vec<Vec<(usize, u32, NodeKind)>> = vec![Vec::new(); end - start];
        for p in (start + 1..=end).rev() {
            for n in &self.nodes[p] {
                if n.back != usize::MAX && n.back >= start {
                    forward[n.back - start].push((p, n.entry, n.kind));
                }
            }
            self.nodes[p].clear();
        }
        for p in start..end {
            let arcs = std::mem::take(&mut forward[p - start]);
            if self.nodes[p].is_empty() {
                continue;
            }
            if p == start {
                let s = self.nodes[start][start_index];
                let prev_right = if start == 0 { 0 } else { s.right };
                for (to, e, kind) in arcs {
                    let (left, right, word_cost) = self.ja_entry_cost_ids(e, kind);
                    let mut cost = s.cost + word_cost + self.d.connect(prev_right, left) as i64;
                    if kind != NodeKind::User {
                        cost += self.penalty(p, to);
                    }
                    self.nodes[to].push(Node {
                        cost,
                        right,
                        back: p,
                        start: p,
                        back_index: start_index,
                        entry: e,
                        kind,
                    });
                }
            } else {
                for (to, e, kind) in arcs {
                    self.add_ja(p, to, e, kind, true);
                }
            }
        }
    }

    // ----------------------------------------------------------------------- Nori

    /// The words of Nori's best path: (start after the skipped space, end, kind).
    fn nori(mut self) -> Vec<Word> {
        let n = self.cs.len();
        let mut pos = 0;
        let mut user_word_max_pos_ahead: isize = -1;
        while pos < n {
            if self.nodes[pos].is_empty() {
                pos += 1;
                continue;
            }
            if self.frontier(pos) {
                self.backtrace_ko(pos, 0);
                self.nodes[pos][0].cost = 0;
            }
            if self.gap(pos) {
                let at = self.prune_to_cheapest(pos);
                self.backtrace_ko(at, 0);
                for n in &mut self.nodes[at] {
                    n.cost = 0;
                }
                pos = at;
                continue;
            }
            let from = pos;
            // one space before the word is skipped
            if self.cs[pos].java & SPACE_SEPARATOR != 0 {
                pos += 1;
                if pos == n {
                    pos = from;
                }
            }
            let mut any_matches = false;
            let user_hits = self.user_matches(pos);
            if let Some(&(end_u16, id)) = user_hits.last() {
                any_matches = true;
                let max_pos_ahead = end_u16 as isize - 1;
                if max_pos_ahead > user_word_max_pos_ahead {
                    self.add_ko_user(from, pos, end_u16, id);
                    user_word_max_pos_ahead = max_pos_ahead;
                }
            }
            if !any_matches {
                let known = self.known(pos);
                for &(end, e) in &known {
                    self.add_ko(from, pos, end, e, NodeKind::Known);
                    any_matches = true;
                }
            }
            let first = self.cs[pos];
            if self.d.legacy_morph_v1 && !first.is_char_start {
                pos += 1;
                continue;
            }
            let cat = &self.d.data.categories[first.class as usize];
            if !any_matches || cat.invoke {
                let mut class = first.class;
                let mut len =
                    if self.d.legacy_morph_v1 && pos + 1 < n && !self.cs[pos + 1].is_char_start {
                        2
                    } else {
                        1
                    };
                if cat.group {
                    let mut script = first.script();
                    let common = |s: u16| s == SCRIPT_COMMON || s == SCRIPT_INHERITED;
                    while pos + len < n && len < MAX_UNKNOWN {
                        let ch = self.cs[pos + len];
                        let sc = ch.script();
                        let same = script == sc
                            || common(script)
                            || common(sc)
                            || ch.java & NON_SPACING_MARK != 0;
                        if same
                            && ch.punct() == first.punct()
                            && (ch.java & DIGIT) == (first.java & DIGIT)
                            && self.d.data.categories[ch.class as usize].group
                        {
                            let step = if self.d.legacy_morph_v1
                                && pos + len + 1 < n
                                && !self.cs[pos + len + 1].is_char_start
                            {
                                2
                            } else {
                                1
                            };
                            if len + step > MAX_UNKNOWN {
                                break;
                            }
                            len += step;
                        } else {
                            break;
                        }
                        if common(script) && !common(sc) {
                            script = sc;
                            class = ch.class;
                        }
                    }
                }
                for e in self.unknown(class) {
                    self.add_ko(from, pos, pos + len, e, NodeKind::Unknown);
                }
            }
            pos += 1;
        }
        if n > 0 {
            let k = self.best_end();
            self.backtrace_ko(n, k);
        }
        self.words
    }

    fn add_ko(&mut self, from: usize, start: usize, end: usize, e: u32, kind: NodeKind) {
        let entry = self.d.data.entries[e as usize];
        let spaces = start - from;
        let penalty = if spaces > 0 && space_penalized(self.d.tag(entry.pos)) {
            3000
        } else {
            0
        };
        let (cost, k) = self.best_before(from, entry.left, penalty);
        self.nodes[end].push(Node {
            cost: cost + entry.cost as i64,
            right: entry.right,
            back: from,
            start,
            back_index: k,
            entry: e,
            kind,
        });
        self.max_end = self.max_end.max(end);
    }

    fn add_ko_user(&mut self, from: usize, start: usize, end: usize, id: u32) {
        let user = self.d.user.as_deref().expect("user dictionary present");
        let right = user.ko_entry(id).right_id;
        // User dictionary words have left POS NNG, which is never space-penalized.
        let (cost, k) = self.best_before(from, KO_LEFT_ID, 0);
        self.nodes[end].push(Node {
            cost: cost + USER_WORD_COST as i64,
            right,
            back: from,
            start,
            back_index: k,
            entry: id,
            kind: NodeKind::User,
        });
        self.max_end = self.max_end.max(end);
    }

    fn backtrace_ko(&mut self, end: usize, k: usize) {
        if end == self.committed {
            return;
        }
        let mut words = Vec::new();
        let mut pos = end;
        let mut best = k;
        while pos > self.committed {
            let node = self.nodes[pos][best];
            let kind = match node.kind {
                NodeKind::User => WordKind::User(node.entry),
                NodeKind::Known | NodeKind::Unknown => WordKind::Dict(node.entry),
            };
            words.push(Word {
                start: node.start,
                end: pos,
                kind,
            });
            pos = node.back;
            best = node.back_index;
        }
        let from = self.committed;
        self.committed = end;
        self.release(from);
        words.reverse();
        self.words.extend(words);
    }
}

/// Nori's part of speech of a tag: every ending is `E` and every particle `J`.
fn resolve(tag: &str) -> &str {
    if tag.starts_with(['J', 'j']) {
        "J"
    } else if tag.starts_with(['E', 'e']) {
        "E"
    } else {
        tag
    }
}

/// Whether Nori charges a word with this left part of speech for following a space.
fn space_penalized(tag: &str) -> bool {
    matches!(resolve(tag), "E" | "J" | "VCP" | "XSA" | "XSN" | "XSV")
}

/// Nori's default stop tags.
fn ko_stop(tag: &str) -> bool {
    matches!(
        resolve(tag),
        "E" | "IC"
            | "J"
            | "MAG"
            | "MAJ"
            | "MM"
            | "SP"
            | "SSC"
            | "SSO"
            | "SC"
            | "SE"
            | "XPN"
            | "XSA"
            | "XSN"
            | "XSV"
            | "UNA"
            | "NA"
            | "VSV"
    )
}

/// The parts of speech of Kuromoji's `stoptags.txt`.
const JA_STOP_TAGS: [&str; 27] = [
    "接続詞",
    "助詞",
    "助詞-格助詞",
    "助詞-格助詞-一般",
    "助詞-格助詞-引用",
    "助詞-格助詞-連語",
    "助詞-接続助詞",
    "助詞-係助詞",
    "助詞-副助詞",
    "助詞-間投助詞",
    "助詞-並立助詞",
    "助詞-終助詞",
    "助詞-副助詞／並立助詞／終助詞",
    "助詞-連体化",
    "助詞-副詞化",
    "助詞-特殊",
    "助動詞",
    "記号",
    "記号-一般",
    "記号-読点",
    "記号-句点",
    "記号-空白",
    "記号-括弧開",
    "記号-括弧閉",
    "その他-間投",
    "フィラー",
    "非言語音",
];

/// The words of Kuromoji's `stopwords.txt`.
const JA_STOP_WORDS: [&str; 109] = [
    "の",
    "に",
    "は",
    "を",
    "た",
    "が",
    "で",
    "て",
    "と",
    "し",
    "れ",
    "さ",
    "ある",
    "いる",
    "も",
    "する",
    "から",
    "な",
    "こと",
    "として",
    "い",
    "や",
    "れる",
    "など",
    "なっ",
    "ない",
    "この",
    "ため",
    "その",
    "あっ",
    "よう",
    "また",
    "もの",
    "という",
    "あり",
    "まで",
    "られ",
    "なる",
    "へ",
    "か",
    "だ",
    "これ",
    "によって",
    "により",
    "おり",
    "より",
    "による",
    "ず",
    "なり",
    "られる",
    "において",
    "ば",
    "なかっ",
    "なく",
    "しかし",
    "について",
    "せ",
    "だっ",
    "その後",
    "できる",
    "それ",
    "う",
    "ので",
    "なお",
    "のみ",
    "でき",
    "き",
    "つ",
    "における",
    "および",
    "いう",
    "さらに",
    "でも",
    "ら",
    "たり",
    "その他",
    "に関する",
    "たち",
    "ます",
    "ん",
    "なら",
    "に対して",
    "特に",
    "せる",
    "及び",
    "これら",
    "とき",
    "では",
    "にて",
    "ほか",
    "ながら",
    "うち",
    "そして",
    "とともに",
    "ただし",
    "かつて",
    "それぞれ",
    "または",
    "お",
    "ほど",
    "ものの",
    "に対する",
    "ほとんど",
    "と共に",
    "といった",
    "です",
    "とも",
    "ところ",
    "ここ",
];

/// A Katakana word of four characters or more without a final `ー`, as Kuromoji's
/// Katakana stem filter makes it: every character is of the Katakana block.
fn katakana_stem(mut word: String) -> String {
    if word.encode_utf16().count() >= 4
        && word.ends_with('ー')
        && word.chars().all(|c| matches!(c as u32, 0x30A0..=0x30FF))
    {
        word.pop();
    }
    word
}

/// The analyzer's tokens of the kept words, each one position after the last kept one
/// and the dropped ones. The analyzer lowercases them afterwards.
struct Out {
    tokens: Vec<Token>,
    position: usize,
}

impl Out {
    fn new() -> Self {
        Out {
            tokens: Vec::new(),
            position: 0,
        }
    }
    fn drop_one(&mut self) {
        self.position += 1;
    }
    fn keep(&mut self, text: String, from: usize, to: usize) {
        self.tokens.push(Token {
            offset_from: from,
            offset_to: to,
            position: self.position,
            text,
            position_length: 1,
        });
        self.position += 1;
    }
}

/// The tokens of `ja-dict`: Kuromoji's words of the text with its widths folded, after
/// the filters of Lucene's `JapaneseAnalyzer`.
pub(super) fn japanese(d: &Dictionary, text: &str) -> Vec<Token> {
    debug_assert_eq!(d.data.layout, Layout::Ipadic);
    let folded = super::super::cjk::fold_chars(text);
    let analyzed: String = folded.iter().map(|c| c.0).collect();
    // per UTF-16 code unit of `analyzed`, its source byte range in `text`
    let mut origin: Vec<(usize, usize)> = Vec::with_capacity(analyzed.len());
    for &(c, s, e) in &folded {
        for _ in 0..c.len_utf16() {
            origin.push((s, e));
        }
    }
    let lattice = Lattice::new(d, &analyzed);
    let surfaces_units = lattice.units.clone();
    let cs = lattice.cs.clone();
    let words = lattice.kuromoji(d.mode);
    let surface = |s: usize, e: usize| -> String {
        if s == e {
            return String::new();
        }
        let clean_start = cs[s].is_char_start;
        let clean_end = e == cs.len() || cs[e].is_char_start;
        if clean_start && clean_end {
            let from = cs[s].byte_from;
            let to = if e == cs.len() {
                analyzed.len()
            } else {
                cs[e].byte_from
            };
            analyzed[from..to].to_string()
        } else {
            String::from_utf16_lossy(&surfaces_units[s..e])
        }
    };
    let mut out = Out::new();
    for w in words {
        let (s, e) = (w.start, w.end);
        let term = match w.kind {
            WordKind::Dict(entry) => {
                let en = d.data.entries[entry as usize];
                if en.pos != NONE
                    && JA_STOP_TAGS.contains(&d.data.strings[en.pos as usize].as_str())
                {
                    out.drop_one();
                    continue;
                }
                if en.base != NONE {
                    d.data.strings[en.base as usize].clone()
                } else {
                    surface(s, e)
                }
            }
            WordKind::User(id) => {
                let user = d.user.as_deref().expect("user dictionary present");
                let pos = &user.ja_entry(id).pos;
                if JA_STOP_TAGS.contains(&pos.as_str()) {
                    out.drop_one();
                    continue;
                }
                surface(s, e)
            }
            WordKind::ExtendedUnigram => {
                // Lucene 9.11.1's UnknownDictionaryBuilder always inserts the synthetic
                // `CharacterDefinition.NGRAM` entry at wordId 0 with POS `記号-一般`,
                // independent of `char.def` order and `unk.def`'s DEFAULT row.
                // `JapaneseAnalyzer`'s default POS stop filter therefore drops NGRAM
                // unigrams while advancing positions by 1 per unigram.
                const JA_NGRAM_POS: &str = "記号-一般";
                if JA_STOP_TAGS.contains(&JA_NGRAM_POS) {
                    out.drop_one();
                    continue;
                }
                surface(s, e)
            }
        };
        if JA_STOP_WORDS.contains(&term.as_str()) {
            out.drop_one();
            continue;
        }
        out.keep(katakana_stem(term), origin[s].0, origin[e - 1].1);
    }
    out.tokens
}

/// The tokens of `ko-dict`: Nori's words, compounds and inflected words split into their
/// parts, after the filters of Lucene's `KoreanAnalyzer`.
pub(super) fn korean(d: &Dictionary, text: &str) -> Vec<Token> {
    debug_assert_eq!(d.data.layout, Layout::KoDic);
    let lattice = Lattice::new(d, text);
    let units = lattice.units.clone();
    let cs = lattice.cs.clone();
    let words = lattice.nori();
    let surface = |s: usize, e: usize| -> String {
        if s == e {
            return String::new();
        }
        let clean_start = cs[s].is_char_start;
        let clean_end = e == cs.len() || cs[e].is_char_start;
        if clean_start && clean_end {
            let from = cs[s].byte_from;
            let to = if e == cs.len() {
                text.len()
            } else {
                cs[e].byte_from
            };
            text[from..to].to_string()
        } else {
            String::from_utf16_lossy(&units[s..e])
        }
    };
    let mut out = Out::new();
    for w in words {
        let (s, e) = (w.start, w.end);
        let (from, to) = (cs[s].byte_from, cs[e - 1].byte_to);
        match w.kind {
            WordKind::User(id) => {
                let user = d.user.as_deref().expect("user dictionary present");
                let entry = user.ko_entry(id);
                let Some(segs) = &entry.segments else {
                    if cs[s].punct() {
                        continue;
                    }
                    out.keep(surface(s, e), from, to);
                    continue;
                };
                // Compound user entry: texts slice forward from `s`, offsets count back from `e`,
                // matching Nori's UserDictionary.getMorphemes and KoreanTokenizer.backtrace.
                let mut forms = Vec::with_capacity(segs.len());
                let mut cur = s;
                for &seg_len in segs {
                    let seg_end = (cur + seg_len as usize).min(e);
                    forms.push((
                        String::from_utf16_lossy(&units[cur..seg_end]),
                        seg_len as usize,
                    ));
                    cur = seg_end;
                }
                let mut ranges = vec![(from, to); forms.len()];
                let mut end_u16 = e;
                for (i, &(_, seg_len)) in forms.iter().enumerate().rev() {
                    let start_u16 = end_u16.saturating_sub(seg_len).max(s);
                    let a = cs[start_u16].byte_from;
                    let b = if end_u16 > start_u16 {
                        cs[end_u16 - 1].byte_to
                    } else {
                        a
                    };
                    ranges[i] = (a, b);
                    end_u16 = start_u16;
                }
                for ((form, _), (a, b)) in forms.into_iter().zip(ranges) {
                    out.keep(form, a, b);
                }
            }
            WordKind::Dict(entry) => {
                let en = d.data.entries[entry as usize];
                let surf = surface(s, e);
                let morphemes = (en.kind != super::KIND_MORPHEME && en.parts != NONE)
                    .then(|| morphemes(&d.data.strings[en.parts as usize], en.kind, &units[s..e]))
                    .filter(|m| !m.is_empty());
                let Some(morphemes) = morphemes else {
                    if en.kind == super::KIND_MORPHEME && cs[s].punct() {
                        continue;
                    }
                    if en.pos != NONE && ko_stop(d.tag(en.pos)) {
                        out.drop_one();
                        continue;
                    }
                    let term = if en.base != NONE {
                        d.data.strings[en.base as usize].clone()
                    } else {
                        surf
                    };
                    out.keep(term, from, to);
                    continue;
                };
                // a compound's parts cover their own characters, counted back from its end;
                // the morphemes of an inflected or preanalyzed word cover all of it
                let mut ranges = vec![(from, to); morphemes.len()];
                if en.kind == super::KIND_COMPOUND {
                    let mut end_u16 = e;
                    for (i, (form, _)) in morphemes.iter().enumerate().rev() {
                        let seg_u16 = form.encode_utf16().count();
                        let start_u16 = end_u16.saturating_sub(seg_u16).max(s);
                        let a = cs[start_u16].byte_from;
                        let b = if end_u16 > start_u16 {
                            cs[end_u16 - 1].byte_to
                        } else {
                            a
                        };
                        ranges[i] = (a, b);
                        end_u16 = start_u16;
                    }
                }
                for ((form, tag), (a, b)) in morphemes.into_iter().zip(ranges) {
                    if ko_stop(tag) {
                        out.drop_one();
                    } else {
                        out.keep(form, a, b);
                    }
                }
            }
            WordKind::ExtendedUnigram => {
                unreachable!("Nori does not emit Kuromoji extended unigrams")
            }
        }
    }
    out.tokens
}

/// The morphemes of a mecab-ko-dic expression (`form/TAG/*` joined by `+`) as Nori reads
/// them: an inflected word keeps the forms of the expression, and a compound or a
/// preanalyzed word takes from its surface as many UTF-16 units as each form has.
fn morphemes<'e>(expr: &'e str, kind: u8, units: &[u16]) -> Vec<(String, &'e str)> {
    let mut out = Vec::new();
    let mut at = 0;
    for part in expr.split('+') {
        let mut f = part.split('/');
        let (Some(form), Some(tag)) = (f.next(), f.next()) else {
            continue;
        };
        if form.trim().is_empty() {
            continue;
        }
        if kind == super::KIND_INFLECT {
            out.push((form.to_string(), tag));
        } else {
            // the parts before this one cover the whole word
            if at == units.len() {
                break;
            }
            let n = form.encode_utf16().count();
            let end = (at + n).min(units.len());
            out.push((String::from_utf16_lossy(&units[at..end]), tag));
            at = end;
        }
    }
    out
}
