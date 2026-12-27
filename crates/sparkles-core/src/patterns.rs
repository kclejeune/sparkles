//! Predicate patterns, the "pattern trick" of QLever (X11 Phase 1).
//!
//! A pattern is the set of predicates one subject has. A generation keeps, beside its
//! permutations, the file `patterns.bin`, which gives every subject the number of its
//! pattern and lists the patterns. The question "which predicates do these subjects have,
//! and how many of the subjects have each" then costs one lookup per subject and one
//! addition per pattern and predicate, instead of a scan of every triple of every
//! subject. With no input at all, the per-predicate totals stored with each table answer
//! it without touching a subject.
//!
//! The file holds two tables. The default table covers the default graph. The named table
//! covers the union of the named graphs, which is what a query reads as its default graph
//! when the union default graph is on, and what `GRAPH <urn:x-arq:UnionGraph>` reads.
//! Classes are not part of a pattern, unlike a characteristic set of the statistics,
//! because `?s a <C>` is a join with POS that the table does not need to answer.
//!
//! # The delta
//!
//! The tables describe the base index. A snapshot with a delta (pending commits, an open
//! transaction, a branch's base overlay, a past state replayed from the log) is corrected
//! per subject: every subject that an inserted or deleted quad of the table's graphs
//! names is read again from SPO with the delta merged in, and that set of predicates
//! replaces its base pattern ([`Correction`]). The work grows with the subjects the delta
//! touches, which compaction bounds, and the caller gives up past a limit.
//!
//! # File format, version 1
//!
//! All integers are little-endian. The file starts with the magic `SPKPATT\0`, the
//! version as a u32 and the number of tables as a u32, followed by one directory entry of
//! 96 bytes per table. Each table then stores, at the offsets its entry names:
//!
//! * the patterns, each a varint count and the predicate ids as varints, the first in
//!   full and the others as the difference to the one before;
//! * the pattern directory, 16 bytes per pattern: the offset of its bytes and the number
//!   of subjects that have it;
//! * the predicate totals, 16 bytes per predicate in id order: the predicate and the
//!   number of subjects that have it;
//! * the subjects in blocks of [`BLOCK_SUBJECTS`], each a varint count and per subject the
//!   difference to the subject before as a varint (the first block entry's difference is
//!   to the block's first subject, so it is 0) and its pattern number as a varint;
//! * the block index, 16 bytes per block: its first subject and the offset of its bytes.
//!
//! A footer of 24 bytes ends the file: the length of everything before it, a checksum
//! (the first 8 bytes of a SHA-256 over the header, the directory and a SHA-256 of the
//! rest) and the magic `SPKPATE\0`. Opening a file checks its magic, version and layout.
//! `sparkles check` also checks the checksum and every subject's pattern against SPO.
//! A full build numbers the patterns by decreasing subject count, so that frequent ones
//! have small numbers. A partial compaction appends the new patterns of the subjects it
//! touches and keeps patterns that lost their last subject until the next full build.

use crate::error::{Error, Result};
use crate::id::Id;
use crate::index::{Key, Perm, PermIndex};
use crate::store::{Chunk, Snapshot};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The file of a generation's predicate patterns.
pub const FILE: &str = "patterns.bin";
/// The version of `patterns.bin` this build writes (see [`crate::formats::PATTERNS`]).
pub const VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"SPKPATT\0";
const END: &[u8; 8] = b"SPKPATE\0";
/// Subjects per block of a table.
pub const BLOCK_SUBJECTS: usize = 1024;
const HEADER: usize = 16;
const DIR: usize = 96;
const FOOTER: usize = 24;
/// The default memory budget of the pattern map while a generation is built.
pub const DEFAULT_BUDGET: usize = 1 << 30;
/// The bytes a pattern of `n` predicates is charged while a build collects the patterns:
/// its predicates, the boxed slice and the map entry with its counts.
fn charge(n: usize) -> usize {
    n * 8 + 64
}

/// The graphs a table covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// the default graph
    Default,
    /// the union of the named graphs
    Named,
}

impl Scope {
    pub const ALL: [Scope; 2] = [Scope::Default, Scope::Named];

    pub fn index(self) -> usize {
        self as usize
    }

    /// Whether a quad of graph `g` counts in this table.
    #[inline]
    pub fn accepts(self, g: u64) -> bool {
        match self {
            Scope::Default => g == Id::DEFAULT_GRAPH.0,
            Scope::Named => g != Id::DEFAULT_GRAPH.0,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Scope::Default => "default",
            Scope::Named => "named",
        }
    }

    fn from_code(c: u32) -> Option<Scope> {
        match c {
            0 => Some(Scope::Default),
            1 => Some(Scope::Named),
            _ => None,
        }
    }
}

/// What `meta.json` records about a generation's patterns (`patterns`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternInfo {
    /// the version of `patterns.bin`, 0 when the generation has none
    pub format: u32,
    /// why the generation has no patterns
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// patterns per table, default then named
    #[serde(default)]
    pub patterns: [u64; 2],
    /// subjects per table, default then named
    #[serde(default)]
    pub subjects: [u64; 2],
    /// the size of `patterns.bin`
    #[serde(default)]
    pub bytes: u64,
}

pub(crate) const DISABLED_FOR_BUILD: &str = "turned off for this build";

impl PatternInfo {
    pub fn skipped(why: impl Into<String>) -> PatternInfo {
        PatternInfo {
            skipped: Some(why.into()),
            ..Default::default()
        }
    }
}

// ------------------------------------------------------------------ varints ------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
fn get_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    loop {
        let b = *buf.get(*pos)?;
        *pos += 1;
        if shift == 63 && b > 1 {
            return None;
        }
        v |= u64::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Some(v);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn corrupt(what: impl std::fmt::Display) -> Error {
    Error::Corrupt(format!("{FILE}: {what}"))
}

// ------------------------------------------------------------------ writing ------

/// A table's directory entry.
#[derive(Clone, Copy, Debug, Default)]
struct Table {
    scope: u32,
    block_subjects: u32,
    patterns: u64,
    subjects: u64,
    blocks: u64,
    preds: u64,
    pat_bytes: u64,
    pat_bytes_len: u64,
    pat_dir: u64,
    pred_tot: u64,
    block_data: u64,
    block_data_len: u64,
    block_idx: u64,
}

impl Table {
    fn encode(&self) -> [u8; DIR] {
        let mut b = [0u8; DIR];
        b[0..4].copy_from_slice(&self.scope.to_le_bytes());
        b[4..8].copy_from_slice(&self.block_subjects.to_le_bytes());
        let words = [
            self.patterns,
            self.subjects,
            self.blocks,
            self.preds,
            self.pat_bytes,
            self.pat_bytes_len,
            self.pat_dir,
            self.pred_tot,
            self.block_data,
            self.block_data_len,
            self.block_idx,
        ];
        for (i, w) in words.iter().enumerate() {
            b[8 + i * 8..16 + i * 8].copy_from_slice(&w.to_le_bytes());
        }
        b
    }

    fn decode(b: &[u8]) -> Table {
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let w = |i: usize| u64::from_le_bytes(b[8 + i * 8..16 + i * 8].try_into().unwrap());
        Table {
            scope: u32_at(0),
            block_subjects: u32_at(4),
            patterns: w(0),
            subjects: w(1),
            blocks: w(2),
            preds: w(3),
            pat_bytes: w(4),
            pat_bytes_len: w(5),
            pat_dir: w(6),
            pred_tot: w(7),
            block_data: w(8),
            block_data_len: w(9),
            block_idx: w(10),
        }
    }
}

/// Visits the patterns of a table in number order, as (predicates, subjects).
pub(crate) type PatternSource<'a> =
    Box<dyn FnOnce(&mut dyn FnMut(&[u64], u64) -> Result<()>) -> Result<()> + 'a>;
/// Visits the subjects of a table in id order, as (subject, pattern number).
pub(crate) type SubjectSource<'a> =
    Box<dyn FnOnce(&mut dyn FnMut(u64, u32) -> Result<()>) -> Result<()> + 'a>;

/// One table to write.
pub(crate) struct TableInput<'a> {
    pub scope: Scope,
    pub patterns: PatternSource<'a>,
    pub subjects: SubjectSource<'a>,
}

/// Writes `patterns.bin` front to back, hashing what it writes.
struct FileWriter {
    f: BufWriter<File>,
    pos: u64,
    hash: Sha256,
    tables: Vec<Table>,
    n: usize,
}

impl FileWriter {
    fn create(path: &Path, n: usize) -> Result<FileWriter> {
        let f = File::create(path)?;
        let mut w = FileWriter {
            f: BufWriter::with_capacity(1 << 20, f),
            pos: 0,
            hash: Sha256::new(),
            tables: Vec::new(),
            n,
        };
        // the header and the directory are written last, over these zeros
        let head = vec![0u8; HEADER + n * DIR];
        w.f.write_all(&head)?;
        w.pos = head.len() as u64;
        Ok(w)
    }

    fn put(&mut self, b: &[u8]) -> Result<()> {
        self.f.write_all(b)?;
        self.hash.update(b);
        self.pos += b.len() as u64;
        Ok(())
    }

    fn table(&mut self, input: TableInput<'_>) -> Result<()> {
        let mut t = Table {
            scope: input.scope.index() as u32,
            block_subjects: BLOCK_SUBJECTS as u32,
            pat_bytes: self.pos,
            ..Default::default()
        };
        // the patterns, then their directory and the predicate totals
        let mut dir: Vec<(u64, u64)> = Vec::new();
        let mut totals: FxHashMap<u64, u64> = FxHashMap::default();
        let mut buf: Vec<u8> = Vec::new();
        let start = self.pos;
        let mut err: Option<Error> = None;
        (input.patterns)(&mut |preds: &[u64], subjects: u64| {
            if err.is_some() {
                return Ok(());
            }
            if preds.windows(2).any(|w| w[0] >= w[1]) {
                return Err(Error::Corrupt(
                    "predicate pattern not sorted or with a repeated predicate".into(),
                ));
            }
            buf.clear();
            put_varint(&mut buf, preds.len() as u64);
            let mut prev = 0u64;
            for (i, &p) in preds.iter().enumerate() {
                put_varint(&mut buf, if i == 0 { p } else { p - prev });
                prev = p;
                if subjects > 0 {
                    *totals.entry(p).or_default() += subjects;
                }
            }
            dir.push((self.pos - start, subjects));
            if let Err(e) = self.put(&buf) {
                err = Some(e);
            }
            Ok(())
        })?;
        if let Some(e) = err {
            return Err(e);
        }
        t.patterns = dir.len() as u64;
        t.pat_bytes_len = self.pos - start;
        t.pat_dir = self.pos;
        let mut out = Vec::with_capacity(dir.len().min(1 << 16) * 16);
        for (off, n) in &dir {
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
            if out.len() >= 1 << 20 {
                self.put(&out)?;
                out.clear();
            }
        }
        self.put(&out)?;
        drop(dir);
        let mut totals: Vec<(u64, u64)> = totals.into_iter().collect();
        totals.sort_unstable();
        t.preds = totals.len() as u64;
        t.pred_tot = self.pos;
        out.clear();
        for (p, n) in &totals {
            out.extend_from_slice(&p.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
        }
        self.put(&out)?;
        drop(totals);
        // the subjects in blocks, then the block index
        t.block_data = self.pos;
        let mut index: Vec<(u64, u64)> = Vec::new();
        let mut block: Vec<(u64, u32)> = Vec::with_capacity(BLOCK_SUBJECTS);
        let mut last: Option<u64> = None;
        let npatterns = t.patterns;
        let mut subjects = 0u64;
        let block_data = t.block_data;
        let mut flush = |w: &mut FileWriter, block: &mut Vec<(u64, u32)>| -> Result<()> {
            let Some(&(first, _)) = block.first() else {
                return Ok(());
            };
            index.push((first, w.pos - block_data));
            buf.clear();
            put_varint(&mut buf, block.len() as u64);
            let mut prev = first;
            for &(s, pid) in block.iter() {
                put_varint(&mut buf, s - prev);
                put_varint(&mut buf, u64::from(pid));
                prev = s;
            }
            block.clear();
            w.put(&buf)
        };
        (input.subjects)(&mut |s: u64, pid: u32| {
            if last.is_some_and(|l| l >= s) {
                return Err(Error::Corrupt(format!(
                    "pattern subjects out of order at {s:#x}"
                )));
            }
            if u64::from(pid) >= npatterns {
                return Err(Error::Corrupt(format!(
                    "subject {s:#x} has pattern {pid} of {npatterns}"
                )));
            }
            last = Some(s);
            subjects += 1;
            block.push((s, pid));
            if block.len() == BLOCK_SUBJECTS {
                flush(self, &mut block)?;
            }
            Ok(())
        })?;
        flush(self, &mut block)?;
        t.subjects = subjects;
        t.block_data_len = self.pos - t.block_data;
        t.blocks = index.len() as u64;
        t.block_idx = self.pos;
        out.clear();
        for (first, off) in &index {
            out.extend_from_slice(&first.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
        }
        self.put(&out)?;
        self.tables.push(t);
        Ok(())
    }

    /// Write the footer, the header and the directory, and sync the file. Returns its
    /// size.
    fn finish(mut self) -> Result<u64> {
        if self.tables.len() != self.n {
            return Err(Error::Corrupt(format!(
                "{} pattern tables written, {} announced",
                self.tables.len(),
                self.n
            )));
        }
        let mut head = Vec::with_capacity(HEADER + self.n * DIR);
        head.extend_from_slice(MAGIC);
        head.extend_from_slice(&VERSION.to_le_bytes());
        head.extend_from_slice(&(self.n as u32).to_le_bytes());
        for t in &self.tables {
            head.extend_from_slice(&t.encode());
        }
        let rest = std::mem::take(&mut self.hash).finalize();
        let sum = checksum(&head, &rest);
        let body = self.pos;
        self.f.write_all(&body.to_le_bytes())?;
        self.f.write_all(&sum.to_le_bytes())?;
        self.f.write_all(END)?;
        let mut f = self.f.into_inner().map_err(|e| e.into_error())?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&head)?;
        f.sync_all()?;
        Ok(body + FOOTER as u64)
    }
}

fn checksum(head: &[u8], rest: &[u8]) -> u64 {
    let mut h = Sha256::new();
    h.update(head);
    h.update(rest);
    u64::from_le_bytes(h.finalize()[..8].try_into().unwrap())
}

/// Write `patterns.bin` into `dir` from `tables`, synced. Returns the file's size.
pub(crate) fn write_tables(dir: &Path, tables: Vec<TableInput<'_>>) -> Result<u64> {
    let path = dir.join(FILE);
    let result = (|| {
        let mut w = FileWriter::create(&path, tables.len())?;
        for t in tables {
            w.table(t)?;
        }
        w.finish()
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    result
}

// ------------------------------------------------------------------ building -----

/// Collects the predicate patterns of the subjects while a build streams SPO, in key
/// order. Each subject's two pattern numbers (default graph, named graphs) go to a
/// temporary file in subject order; [`PatternCollector::finish`] renumbers the patterns
/// by decreasing subject count and writes `patterns.bin`.
pub(crate) struct PatternCollector {
    cur: Option<u64>,
    sets: [Vec<u64>; 2],
    ids: FxHashMap<Box<[u64]>, u32>,
    /// subjects per pattern (in order of first appearance) and table
    counts: [Vec<u64>; 2],
    bytes: usize,
    budget: usize,
    skipped: Option<String>,
    run_path: PathBuf,
    run: Option<BufWriter<File>>,
    buf: Vec<u8>,
    last: u64,
    entries: u64,
}

impl PatternCollector {
    /// A collector whose temporary file lives in `tmp`, and whose pattern map may use
    /// `budget` bytes.
    pub(crate) fn new(tmp: &Path, budget: usize) -> PatternCollector {
        let run_path = tmp.join("patterns.run");
        let (run, skipped) = match File::create(&run_path) {
            Ok(f) => (Some(BufWriter::with_capacity(1 << 20, f)), None),
            Err(e) => (None, Some(format!("the temporary pattern file: {e}"))),
        };
        PatternCollector {
            cur: None,
            sets: [Vec::new(), Vec::new()],
            ids: FxHashMap::default(),
            counts: [Vec::new(), Vec::new()],
            bytes: 0,
            budget,
            skipped,
            run_path,
            run,
            buf: Vec::new(),
            last: 0,
            entries: 0,
        }
    }

    pub(crate) fn is_skipped(&self) -> bool {
        self.skipped.is_some()
    }

    fn give_up(&mut self, why: String) {
        tracing::warn!(target: "sparkles::builder", "predicate patterns not built: {why}");
        self.skipped = Some(why);
        self.ids = FxHashMap::default();
        self.counts = [Vec::new(), Vec::new()];
        self.run = None;
        let _ = std::fs::remove_file(&self.run_path);
    }

    /// One SPO key (subject, predicate, object, graph), in key order.
    #[inline]
    pub(crate) fn push(&mut self, k: &Key) {
        if self.skipped.is_some() {
            return;
        }
        if self.cur != Some(k[0]) {
            self.subject_done();
            if self.skipped.is_some() {
                return;
            }
            self.cur = Some(k[0]);
        }
        let set = &mut self.sets[usize::from(!Scope::Default.accepts(k[3]))];
        if set.last() != Some(&k[1]) {
            set.push(k[1]);
        }
    }

    fn intern(&mut self, t: usize) -> Option<u32> {
        if let Some(&id) = self.ids.get(&self.sets[t][..]) {
            self.counts[t][id as usize] += 1;
            return Some(id);
        }
        self.bytes += charge(self.sets[t].len());
        if self.bytes > self.budget {
            let why = format!(
                "the patterns need more than their memory budget of {} bytes (pattern_bytes)",
                self.budget
            );
            self.give_up(why);
            return None;
        }
        let id = self.ids.len() as u32;
        self.ids.insert(self.sets[t].clone().into_boxed_slice(), id);
        for c in &mut self.counts {
            c.push(0);
        }
        self.counts[t][id as usize] = 1;
        Some(id)
    }

    pub(crate) fn subject_done(&mut self) {
        let Some(s) = self.cur.take() else {
            return;
        };
        let mut codes = [0u64; 2];
        for (t, code) in codes.iter_mut().enumerate() {
            if self.sets[t].is_empty() {
                continue;
            }
            match self.intern(t) {
                Some(id) => *code = u64::from(id) + 1,
                None => return,
            }
            self.sets[t].clear();
        }
        self.buf.clear();
        put_varint(&mut self.buf, s - self.last);
        put_varint(&mut self.buf, codes[0]);
        put_varint(&mut self.buf, codes[1]);
        self.last = s;
        self.entries += 1;
        if let Some(run) = &mut self.run
            && let Err(e) = run.write_all(&self.buf)
        {
            self.give_up(format!("the temporary pattern file: {e}"));
        }
    }

    /// Write `patterns.bin` into `dir`, or record why the generation has none.
    pub(crate) fn finish(mut self, dir: &Path) -> Result<PatternInfo> {
        self.subject_done();
        if let Some(why) = self.skipped.take() {
            return Ok(PatternInfo::skipped(why));
        }
        let Some(run) = self.run.take() else {
            return Ok(PatternInfo::skipped(
                "the temporary pattern file is missing",
            ));
        };
        run.into_inner().map_err(|e| e.into_error())?.sync_data()?;
        let mut sets: Vec<Box<[u64]>> = vec![Box::default(); self.ids.len()];
        for (set, id) in std::mem::take(&mut self.ids) {
            sets[id as usize] = set;
        }
        // per table: the new number of each pattern, and the patterns in that order
        let mut renumber: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        let mut order: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        for t in 0..2 {
            let counts = &self.counts[t];
            let mut o: Vec<u32> = (0..sets.len() as u32)
                .filter(|&i| counts[i as usize] > 0)
                .collect();
            if o.is_empty() {
                continue;
            }
            o.sort_unstable_by(|&a, &b| {
                counts[b as usize]
                    .cmp(&counts[a as usize])
                    .then_with(|| sets[a as usize].cmp(&sets[b as usize]))
            });
            let mut r = vec![u32::MAX; sets.len()];
            for (new, &old) in o.iter().enumerate() {
                r[old as usize] = new as u32;
            }
            renumber[t] = r;
            order[t] = o;
        }
        let entries = self.entries;
        let run_path = self.run_path.clone();
        let mut info = PatternInfo {
            format: VERSION,
            ..Default::default()
        };
        for (t, o) in order.iter().enumerate() {
            info.patterns[t] = o.len() as u64;
            info.subjects[t] = o.iter().map(|&i| self.counts[t][i as usize]).sum();
        }
        let tables: Vec<TableInput<'_>> = Scope::ALL
            .iter()
            .map(|&scope| {
                let t = scope.index();
                let (order, renumber, counts, sets, run_path) =
                    (&order[t], &renumber[t], &self.counts[t], &sets, &run_path);
                TableInput {
                    scope,
                    patterns: Box::new(move |f| {
                        for &i in order {
                            f(&sets[i as usize], counts[i as usize])?;
                        }
                        Ok(())
                    }),
                    subjects: Box::new(move |f| {
                        // Keep the empty table in the file, but skip a second
                        // traversal of every subject in a single-scope load.
                        if order.is_empty() {
                            return Ok(());
                        }
                        read_run(run_path, entries, |s, codes| match codes[t] {
                            0 => Ok(()),
                            c => f(s, renumber[(c - 1) as usize]),
                        })
                    }),
                }
            })
            .collect();
        info.bytes = write_tables(dir, tables)?;
        let _ = std::fs::remove_file(&run_path);
        Ok(info)
    }
}

/// Read the temporary file of a [`PatternCollector`]: `entries` subjects with their two
/// pattern codes (0: none, else the pattern number plus one).
fn read_run(
    path: &Path,
    entries: u64,
    mut f: impl FnMut(u64, [u64; 2]) -> Result<()>,
) -> Result<()> {
    let mut r = BufReader::with_capacity(1 << 20, File::open(path)?);
    let bad = || Error::Corrupt(format!("temporary pattern file {}", path.display()));
    let mut byte = || -> Result<u8> {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).map_err(|_| bad())?;
        Ok(b[0])
    };
    let mut varint = || -> Result<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = byte()?;
            if shift == 63 && b > 1 {
                return Err(bad());
            }
            v |= u64::from(b & 0x7F) << shift;
            if b < 0x80 {
                return Ok(v);
            }
            shift += 7;
        }
    };
    let mut s = 0u64;
    for _ in 0..entries {
        s = s.checked_add(varint()?).ok_or_else(bad)?;
        let a = varint()?;
        let b = varint()?;
        f(s, [a, b])?;
    }
    Ok(())
}

// ------------------------------------------------------------------ reading ------

/// An opened `patterns.bin`.
pub struct PatternFile {
    map: memmap2::Mmap,
    tables: [Option<Table>; 2],
}

impl std::fmt::Debug for PatternFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PatternFile")
            .field("bytes", &self.map.len())
            .finish()
    }
}

impl PatternFile {
    /// Open the patterns of the generation in `dir`: `None` when it has none. A file of a
    /// version this build does not read is refused with
    /// [`crate::formats::PATTERNS`]'s message, and a damaged one is [`Error::Corrupt`].
    pub fn open(dir: &Path) -> Result<Option<PatternFile>> {
        let path = dir.join(FILE);
        let f = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let len = f.metadata()?.len() as usize;
        if len < HEADER + FOOTER {
            return Err(corrupt("shorter than its header"));
        }
        // SAFETY: Sparkles never modifies a generation's pattern file after publishing it
        // and unlinks it only once no reader holds the generation. Assumes that no
        // external process modifies or truncates the file while mapped.
        let map = unsafe { sparkles_io::mapping::map_published(&f)? };
        if &map[..8] != MAGIC {
            return Err(corrupt("not a pattern file (bad magic)"));
        }
        let version = u32::from_le_bytes(map[8..12].try_into().unwrap());
        let kind = &crate::formats::PATTERNS;
        if !kind.reads(version) {
            return Err(Error::Unsupported(format!(
                "{} has patterns version {version}; Sparkles {} reads version {}. The \
                 patterns are not used: queries read the permutations instead, and the next \
                 full compaction writes them again",
                path.display(),
                crate::formats::SPARKLES_VERSION,
                kind.readable()
            )));
        }
        let n = u32::from_le_bytes(map[12..16].try_into().unwrap()) as usize;
        let foot = len - FOOTER;
        if &map[foot + 16..] != END {
            return Err(corrupt("incomplete (no end marker)"));
        }
        let body = u64::from_le_bytes(map[foot..foot + 8].try_into().unwrap());
        if body != foot as u64 || n > 2 || HEADER + n * DIR > foot {
            return Err(corrupt("its length does not match its header"));
        }
        let mut tables: [Option<Table>; 2] = [None, None];
        let inside = |off: u64, len: u64| {
            off.checked_add(len)
                .is_some_and(|e| off >= (HEADER + n * DIR) as u64 && e <= foot as u64)
        };
        for i in 0..n {
            let t = Table::decode(&map[HEADER + i * DIR..HEADER + (i + 1) * DIR]);
            let scope = Scope::from_code(t.scope).ok_or_else(|| corrupt("unknown table"))?;
            let ok = t.block_subjects > 0
                && inside(t.pat_bytes, t.pat_bytes_len)
                && t.patterns
                    .checked_mul(16)
                    .is_some_and(|l| inside(t.pat_dir, l))
                && t.preds
                    .checked_mul(16)
                    .is_some_and(|l| inside(t.pred_tot, l))
                && inside(t.block_data, t.block_data_len)
                && t.blocks
                    .checked_mul(16)
                    .is_some_and(|l| inside(t.block_idx, l))
                && t.patterns <= u64::from(u32::MAX)
                && t.blocks <= t.subjects
                && t.subjects
                    <= t.blocks
                        .saturating_mul(u64::from(t.block_subjects).max(1) * 2);
            if !ok || tables[scope.index()].is_some() {
                return Err(corrupt(format!("the {} table's layout", scope.name())));
            }
            tables[scope.index()] = Some(t);
        }
        Ok(Some(PatternFile { map, tables }))
    }

    /// The size of the file.
    pub fn bytes(&self) -> u64 {
        self.map.len() as u64
    }

    /// The table of `scope`, if the file has it.
    pub fn table(&self, scope: Scope) -> Option<TableRef<'_>> {
        self.tables[scope.index()]
            .as_ref()
            .map(|t| TableRef { file: self, t })
    }

    #[inline]
    fn u64_at(&self, off: u64) -> u64 {
        let o = off as usize;
        u64::from_le_bytes(self.map[o..o + 8].try_into().unwrap())
    }

    /// Check the checksum of the whole file.
    pub fn verify_checksum(&self) -> Result<()> {
        let foot = self.map.len() - FOOTER;
        let n = u32::from_le_bytes(self.map[12..16].try_into().unwrap()) as usize;
        let head = &self.map[..HEADER + n * DIR];
        let rest = Sha256::digest(&self.map[HEADER + n * DIR..foot]);
        let want = u64::from_le_bytes(self.map[foot + 8..foot + 16].try_into().unwrap());
        if checksum(head, &rest) != want {
            return Err(corrupt("checksum mismatch"));
        }
        Ok(())
    }
}

/// One table of a [`PatternFile`].
#[derive(Clone, Copy)]
pub struct TableRef<'a> {
    file: &'a PatternFile,
    t: &'a Table,
}

impl<'a> TableRef<'a> {
    pub fn patterns(&self) -> u64 {
        self.t.patterns
    }

    pub fn subjects(&self) -> u64 {
        self.t.subjects
    }

    /// The number of distinct predicates of the table.
    pub fn predicates(&self) -> u64 {
        self.t.preds
    }

    /// The subjects that have pattern `pid`.
    pub fn pattern_subjects(&self, pid: u32) -> u64 {
        self.file.u64_at(self.t.pat_dir + u64::from(pid) * 16 + 8)
    }

    /// The predicates of pattern `pid`, in id order, into `out` (cleared first).
    pub fn pattern(&self, pid: u32, out: &mut Vec<u64>) -> Result<()> {
        out.clear();
        if u64::from(pid) >= self.t.patterns {
            return Err(corrupt(format!("pattern {pid} of {}", self.t.patterns)));
        }
        let off = self.file.u64_at(self.t.pat_dir + u64::from(pid) * 16);
        let lo = self.t.pat_bytes as usize;
        let bytes = &self.file.map[lo..lo + self.t.pat_bytes_len as usize];
        let mut pos = off as usize;
        let bad = || corrupt(format!("pattern {pid}"));
        let n = get_varint(bytes, &mut pos).ok_or_else(bad)?;
        if n > bytes.len() as u64 {
            return Err(bad());
        }
        let mut prev = 0u64;
        for i in 0..n {
            let d = get_varint(bytes, &mut pos).ok_or_else(bad)?;
            let p = if i == 0 {
                d
            } else {
                prev.checked_add(d).filter(|_| d > 0).ok_or_else(bad)?
            };
            out.push(p);
            prev = p;
        }
        Ok(())
    }

    /// (predicate, subjects that have it), in predicate order.
    pub fn predicate_totals(&self) -> impl Iterator<Item = (u64, u64)> + 'a {
        let (file, t) = (self.file, *self.t);
        (0..t.preds).map(move |i| {
            (
                file.u64_at(t.pred_tot + i * 16),
                file.u64_at(t.pred_tot + i * 16 + 8),
            )
        })
    }

    fn block_first(&self, b: u64) -> u64 {
        self.file.u64_at(self.t.block_idx + b * 16)
    }

    /// The block that holds subject `s` if any block does: the last whose first subject
    /// is not above it.
    fn find_block(&self, s: u64) -> Option<u64> {
        let (mut lo, mut hi) = (0u64, self.t.blocks);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.block_first(mid) <= s {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo.checked_sub(1)
    }

    /// The subjects of block `b` with their pattern numbers, into `out` (cleared first).
    fn block(&self, b: u64, out: &mut Vec<(u64, u32)>) -> Result<()> {
        out.clear();
        let first = self.block_first(b);
        let start = self.file.u64_at(self.t.block_idx + b * 16 + 8);
        let end = if b + 1 < self.t.blocks {
            self.file.u64_at(self.t.block_idx + (b + 1) * 16 + 8)
        } else {
            self.t.block_data_len
        };
        let bad = || corrupt(format!("subject block {b}"));
        if start > end || end > self.t.block_data_len {
            return Err(bad());
        }
        let lo = (self.t.block_data + start) as usize;
        let bytes = &self.file.map[lo..(self.t.block_data + end) as usize];
        let mut pos = 0usize;
        let n = get_varint(bytes, &mut pos).ok_or_else(bad)?;
        if n == 0 || n > bytes.len() as u64 {
            return Err(bad());
        }
        let mut s = first;
        for i in 0..n {
            let d = get_varint(bytes, &mut pos).ok_or_else(bad)?;
            if i > 0 && d == 0 {
                return Err(bad());
            }
            s = s.checked_add(d).ok_or_else(bad)?;
            let pid = get_varint(bytes, &mut pos).ok_or_else(bad)?;
            if pid >= self.t.patterns {
                return Err(bad());
            }
            out.push((s, pid as u32));
        }
        Ok(())
    }

    /// Visit every subject with its pattern number, in subject order, until `f` returns
    /// `false`.
    pub fn for_each_until(&self, mut f: impl FnMut(u64, u32) -> Result<bool>) -> Result<()> {
        let mut rows = Vec::with_capacity(BLOCK_SUBJECTS);
        for b in 0..self.t.blocks {
            self.block(b, &mut rows)?;
            for &(s, pid) in &rows {
                if !f(s, pid)? {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// A cursor for looking up subjects, fastest in ascending order.
    pub fn cursor(&self) -> Cursor<'a> {
        Cursor {
            t: *self,
            b: None,
            rows: Vec::new(),
            i: 0,
        }
    }
}

/// Looks subjects up in a table, keeping the block of the last lookup.
pub struct Cursor<'a> {
    t: TableRef<'a>,
    b: Option<u64>,
    rows: Vec<(u64, u32)>,
    i: usize,
}

impl Cursor<'_> {
    /// The pattern number of subject `s` in the base table.
    pub fn seek(&mut self, s: u64) -> Result<Option<u32>> {
        let same = self.b.is_some_and(|b| {
            self.t.block_first(b) <= s
                && (b + 1 >= self.t.t.blocks || s < self.t.block_first(b + 1))
        });
        if !same {
            let Some(b) = self.t.find_block(s) else {
                return Ok(None);
            };
            self.t.block(b, &mut self.rows)?;
            self.b = Some(b);
            self.i = 0;
        }
        if self.rows.get(self.i).is_some_and(|r| r.0 > s) {
            self.i = 0;
        }
        while self.rows.get(self.i).is_some_and(|r| r.0 < s) {
            self.i += 1;
        }
        Ok(self.rows.get(self.i).filter(|r| r.0 == s).map(|r| r.1))
    }
}

// ------------------------------------------------------------- generation state ---

/// A generation's patterns as opened: the file, or why there is none to use.
#[derive(Clone, Default)]
pub struct Loaded {
    pub file: Option<Arc<PatternFile>>,
    /// why `file` is `None`
    pub missing: Option<Arc<str>>,
}

impl Loaded {
    /// Open the patterns of the generation in `dir`, whose metadata records `info`. A
    /// file this build cannot use is left unused with a warning, and queries read the
    /// permutations instead: the patterns are derived data.
    pub fn open(dir: &Path, info: Option<&PatternInfo>) -> Loaded {
        match PatternFile::open(dir) {
            Ok(Some(f)) => Loaded {
                file: Some(Arc::new(f)),
                missing: None,
            },
            Ok(None) => {
                let why: Arc<str> = match info {
                    Some(PatternInfo {
                        skipped: Some(why), ..
                    }) => Arc::from(why.as_str()),
                    Some(i) if i.format > 0 => {
                        tracing::warn!(
                            target: "sparkles::store",
                            "{}: {FILE} is missing; queries read the permutations instead",
                            dir.display()
                        );
                        format!("{FILE} is missing").into()
                    }
                    _ => "the generation was built without predicate patterns".into(),
                };
                Loaded {
                    file: None,
                    missing: Some(why),
                }
            }
            Err(e) => {
                tracing::warn!(
                    target: "sparkles::store",
                    "{}: predicate patterns not used: {e}",
                    dir.display()
                );
                Loaded {
                    file: None,
                    missing: Some(e.to_string().into()),
                }
            }
        }
    }
}

// ------------------------------------------------------------------ the delta ----

/// A subject whose predicates the delta may have changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    pub subject: u64,
    /// its pattern in the base table
    pub base: Option<u32>,
    /// its predicates in the snapshot, in id order (empty: it is no longer a subject)
    pub now: Vec<u64>,
}

/// What a snapshot's delta changes in one table.
#[derive(Clone, Debug, Default)]
pub struct Correction {
    /// sorted by subject
    pub touched: Vec<Touched>,
}

impl Correction {
    pub fn get(&self, s: u64) -> Option<&Touched> {
        self.touched
            .binary_search_by_key(&s, |t| t.subject)
            .ok()
            .map(|i| &self.touched[i])
    }

    pub fn is_empty(&self) -> bool {
        self.touched.is_empty()
    }
}

/// The subjects that inserted or deleted quads of `scope`'s graphs name in the delta of
/// `snap`, sorted, or `None` when there are more than `limit`.
pub fn touched_subjects(snap: &Snapshot, scope: Scope, limit: usize) -> Option<Vec<u64>> {
    let pi = Perm::Spo.index();
    let mut out: Vec<u64> = Vec::new();
    for set in [&snap.delta.ins[pi], &snap.delta.del[pi]] {
        let mut last = None;
        for k in set.iter() {
            if scope.accepts(k[3]) && last != Some(k[0]) {
                last = Some(k[0]);
                out.push(k[0]);
                if out.len() > limit.saturating_mul(2) {
                    return None;
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    (out.len() <= limit).then_some(out)
}

/// The predicates subject `s` has in `scope`'s graphs of `snap`, base and delta merged,
/// into `out` (cleared first), in id order.
pub fn current_predicates(snap: &Snapshot, scope: Scope, s: u64, out: &mut Vec<u64>) -> Result<()> {
    current_predicates_admitted(snap, scope, s, out, &mut |_| Ok(()))
}

/// [`current_predicates`], passing the bytes of each allocation of `out` to `admit`
/// before `out` grows into it.
fn current_predicates_admitted(
    snap: &Snapshot,
    scope: Scope,
    s: u64,
    out: &mut Vec<u64>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<()> {
    out.clear();
    let mut add = |k: &Key| -> Result<()> {
        if scope.accepts(k[3]) && out.last() != Some(&k[1]) {
            if out.len() == out.capacity() {
                let grown = sparkles_budget::sizes::vec_grown(
                    out.capacity(),
                    out.len(),
                    1,
                    size_of::<u64>(),
                );
                admit((grown * size_of::<u64>()) as u64)?;
                out.reserve_exact(grown - out.len());
            }
            out.push(k[1]);
        }
        Ok(())
    };
    snap.scan(Perm::Spo, &[s], |c| {
        match c {
            Chunk::Block(b, lo, hi) => {
                for i in lo..hi {
                    add(&b.key(i))?;
                }
            }
            Chunk::Row(k) => add(&k)?,
        }
        Ok(true)
    })
}

/// The correction of `table` (of `scope`) for the delta of `snap`, or `None` when the
/// delta touches more than `limit` subjects. `check` is called now and then.
pub fn correction(
    snap: &Snapshot,
    table: TableRef<'_>,
    scope: Scope,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Correction>> {
    correction_admitted(snap, table, scope, limit, check, &mut |_| Ok(()))
}

/// [`correction`], passing the bytes it is about to hold to `admit`.
fn correction_admitted(
    snap: &Snapshot,
    table: TableRef<'_>,
    scope: Scope,
    limit: usize,
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<Option<Correction>> {
    let Some(subjects) = touched_subjects(snap, scope, limit) else {
        return Ok(None);
    };
    let mut cursor = table.cursor();
    let mut touched = Vec::with_capacity(subjects.len());
    let mut now = Vec::new();
    for (i, s) in subjects.into_iter().enumerate() {
        if i % 256 == 255 {
            check()?;
        }
        let base = cursor.seek(s)?;
        current_predicates_admitted(snap, scope, s, &mut now, admit)?;
        touched.push(Touched {
            subject: s,
            base,
            now: std::mem::take(&mut now),
        });
    }
    Ok(Some(Correction { touched }))
}

// ------------------------------------------------------------------ answers ------

/// Decoded patterns, the frequent ones (small numbers) kept.
struct Patterns<'a> {
    t: TableRef<'a>,
    kept: Vec<Option<Vec<u64>>>,
    buf: Vec<u64>,
}

/// Patterns kept decoded at most, those with the smallest numbers (the most subjects
/// after a full build).
const KEPT_PATTERNS: usize = 4096;

impl<'a> Patterns<'a> {
    fn new(t: TableRef<'a>) -> Patterns<'a> {
        Patterns {
            t,
            kept: Vec::new(),
            buf: Vec::new(),
        }
    }

    fn get(&mut self, pid: u32) -> Result<&[u64]> {
        let i = pid as usize;
        if i < KEPT_PATTERNS {
            if self.kept.len() <= i {
                self.kept.resize(i + 1, None);
            }
            if self.kept[i].is_none() {
                let mut v = Vec::new();
                self.t.pattern(pid, &mut v)?;
                self.kept[i] = Some(v);
            }
            return Ok(self.kept[i].as_deref().unwrap());
        }
        self.t.pattern(pid, &mut self.buf)?;
        Ok(&self.buf)
    }
}

fn into_sorted(m: FxHashMap<u64, u64>) -> Vec<(u64, u64)> {
    let mut v: Vec<(u64, u64)> = m.into_iter().filter(|&(_, n)| n > 0).collect();
    v.sort_unstable();
    v
}

/// The number of subjects that have each predicate, over every subject of the table
/// corrected by `corr`, in predicate order and without zeros.
pub fn count_all(t: TableRef<'_>, corr: &Correction) -> Result<Vec<(u64, u64)>> {
    let mut totals: FxHashMap<u64, i64> =
        t.predicate_totals().map(|(p, n)| (p, n as i64)).collect();
    let mut pats = Patterns::new(t);
    for x in &corr.touched {
        if let Some(pid) = x.base {
            for &p in pats.get(pid)? {
                *totals.entry(p).or_default() -= 1;
            }
        }
        for &p in &x.now {
            *totals.entry(p).or_default() += 1;
        }
    }
    let mut v: Vec<(u64, u64)> = totals
        .into_iter()
        .filter(|&(_, n)| n > 0)
        .map(|(p, n)| (p, n as u64))
        .collect();
    v.sort_unstable();
    Ok(v)
}

/// The sum of the weights of the subjects that have each predicate, for `subjects`
/// (distinct, in ascending order, each with its weight) and the table corrected by
/// `corr`, in predicate order and without zeros.
pub fn count_subjects(
    t: TableRef<'_>,
    corr: &Correction,
    subjects: &[(u64, u64)],
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<(u64, u64)>> {
    let mut per_pattern: FxHashMap<u32, u64> = FxHashMap::default();
    let mut totals: FxHashMap<u64, u64> = FxHashMap::default();
    let mut cursor = t.cursor();
    for (i, &(s, w)) in subjects.iter().enumerate() {
        if i % 4096 == 4095 {
            check()?;
        }
        if let Some(x) = corr.get(s) {
            for &p in &x.now {
                *totals.entry(p).or_default() += w;
            }
            continue;
        }
        if let Some(pid) = cursor.seek(s)? {
            *per_pattern.entry(pid).or_default() += w;
        }
    }
    let mut pats = Patterns::new(t);
    for (i, (pid, n)) in per_pattern.into_iter().enumerate() {
        if i % 4096 == 4095 {
            check()?;
        }
        for &p in pats.get(pid)? {
            *totals.entry(p).or_default() += n;
        }
    }
    Ok(into_sorted(totals))
}

/// The predicates subject `s` has, base and delta, into `out` (cleared first).
pub fn predicates_of(t: TableRef<'_>, corr: &Correction, s: u64, out: &mut Vec<u64>) -> Result<()> {
    out.clear();
    if let Some(x) = corr.get(s) {
        out.extend_from_slice(&x.now);
        return Ok(());
    }
    if let Some(pid) = t.cursor().seek(s)? {
        t.pattern(pid, out)?;
    }
    Ok(())
}

/// A resumable reader of the (subject, predicate) pairs of a table corrected by a
/// delta, in subject order and then predicate order, or of those with one predicate.
/// It decodes one block of subjects at a time and keeps its place between calls of
/// [`PairCursor::fill`], so that a reader that wants a few pairs reads one block.
#[derive(Default)]
pub struct PairCursor {
    only: Option<u64>,
    /// With one predicate, whether each pattern holds it, found on the first fill.
    holds: Option<Vec<bool>>,
    /// The next block to decode.
    block: u64,
    /// The subjects of the last decoded block, with their pattern numbers.
    rows: Vec<(u64, u32)>,
    /// The next row of `rows`.
    row: usize,
    /// The next subject of the correction.
    touched: usize,
    /// The subject whose predicates `pending` holds from `pending_at` on.
    subject: u64,
    pending: Vec<u64>,
    pending_at: usize,
    /// Decoded patterns, the most frequent ones kept.
    kept: Vec<Option<Vec<u64>>>,
    /// The bytes of the patterns in `kept`.
    kept_bytes: u64,
    /// Whether [`PairCursor::fill_subject`] has read its subject's predicates.
    subject_read: bool,
    /// The bytes the reader's caller last charged for its storage.
    charged: u64,
    done: bool,
}

impl PairCursor {
    /// A reader of every pair, or only of those with predicate `only`.
    pub fn new(only: Option<u64>) -> Self {
        Self {
            only,
            ..Default::default()
        }
    }

    /// Whether every pair has been read.
    pub fn done(&self) -> bool {
        self.done
    }

    /// The bytes the reader's decoded storage holds: the predicate flags of the
    /// patterns, a block of subjects, the predicates of the current subject and the
    /// patterns it keeps.
    pub fn heap_bytes(&self) -> u64 {
        let holds = self.holds.as_ref().map_or(0, |h| h.capacity() as u64);
        holds
            .saturating_add(self.rows.capacity() as u64 * 16)
            .saturating_add(self.pending.capacity() as u64 * 8)
            .saturating_add(self.kept.capacity() as u64 * 24)
            .saturating_add(self.kept_bytes)
    }

    /// Charge through `account` what the reader holds and `more` that it is about to
    /// decode, when that passes what it charged last, with up to a quarter more (at
    /// most 16 KiB) for the growth that follows, so that a reader that keeps many
    /// small patterns charges a few times rather than once for each.
    fn charge(&mut self, more: u64, account: &mut dyn FnMut(u64) -> Result<()>) -> Result<()> {
        let need = self.heap_bytes().saturating_add(more);
        if need > self.charged {
            let to = need.saturating_add((need / 4).min(16 << 10));
            account(to)?;
            self.charged = to;
        }
        Ok(())
    }

    /// Mark every pair read, drop the decoded storage and its charge.
    fn finish(&mut self, account: &mut dyn FnMut(u64) -> Result<()>) -> Result<()> {
        self.done = true;
        self.holds = None;
        self.rows = Vec::new();
        self.pending = Vec::new();
        self.pending_at = 0;
        self.kept = Vec::new();
        self.kept_bytes = 0;
        if self.charged > 0 {
            self.charged = 0;
            account(0)?;
        }
        Ok(())
    }

    /// Hand at most `max` further predicates of subject `s` to `f`, from table `t`
    /// corrected by `corr`, and return how many it handed. The first call reads the
    /// subject's predicates, and later calls go on from where the last one stopped.
    /// `account` sets the charge of the reader's storage, as for [`PairCursor::fill`].
    pub fn fill_subject(
        &mut self,
        t: TableRef<'_>,
        corr: &Correction,
        s: u64,
        max: usize,
        account: &mut dyn FnMut(u64) -> Result<()>,
        f: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<usize> {
        if self.done {
            return Ok(0);
        }
        if !self.subject_read {
            predicates_of(t, corr, s, &mut self.pending)?;
            self.subject = s;
            self.pending_at = 0;
            self.subject_read = true;
            self.charge(0, account)?;
        }
        let mut n = 0;
        while n < max && self.pending_at < self.pending.len() {
            let p = self.pending[self.pending_at];
            self.pending_at += 1;
            if self.only.is_none_or(|o| o == p) {
                f(s, p)?;
                n += 1;
            }
        }
        if self.pending_at == self.pending.len() {
            self.finish(account)?;
        }
        Ok(n)
    }

    /// Hand at most `max` further pairs to `f`, and return how many it handed. Fewer
    /// than `max` means the table has no more, and [`PairCursor::done`] then holds.
    /// `t` and `corr` must be those of every earlier call. `account` sets the charge of
    /// the reader's decoded storage ([`PairCursor::heap_bytes`]): before it decodes the
    /// predicate flags or a block of subjects, after it decodes a pattern, and to 0
    /// once it has read every pair and dropped its storage.
    pub fn fill(
        &mut self,
        t: TableRef<'_>,
        corr: &Correction,
        max: usize,
        check: &dyn Fn() -> Result<()>,
        account: &mut dyn FnMut(u64) -> Result<()>,
        f: &mut dyn FnMut(u64, u64) -> Result<()>,
    ) -> Result<usize> {
        if self.done {
            return Ok(0);
        }
        if let (Some(p), None) = (self.only, &self.holds) {
            self.charge(t.patterns(), account)?;
            let mut holds = vec![false; t.patterns() as usize];
            let mut buf = Vec::new();
            for (pid, x) in holds.iter_mut().enumerate() {
                if pid % 65536 == 65535 {
                    check()?;
                }
                t.pattern(pid as u32, &mut buf)?;
                *x = buf.binary_search(&p).is_ok();
            }
            self.holds = Some(holds);
        }
        let only = self.only;
        let mut n = 0usize;
        loop {
            while self.pending_at < self.pending.len() {
                if n == max {
                    return Ok(n);
                }
                let p = self.pending[self.pending_at];
                self.pending_at += 1;
                if only.is_none_or(|o| o == p) {
                    f(self.subject, p)?;
                    n += 1;
                }
            }
            if n == max || self.done {
                return Ok(n);
            }
            if self.row == self.rows.len() {
                if self.block < t.t.blocks {
                    check()?;
                    let block = (BLOCK_SUBJECTS as u64 * 16)
                        .saturating_sub(self.rows.capacity() as u64 * 16);
                    self.charge(block, account)?;
                    t.block(self.block, &mut self.rows)?;
                    self.block += 1;
                    self.row = 0;
                    continue;
                }
                // the subjects of the delta after the last of the table
                match corr.touched.get(self.touched) {
                    Some(x) => {
                        self.touched += 1;
                        self.take(x.subject, &x.now);
                        self.charge(0, account)?;
                    }
                    None => self.finish(account)?,
                }
                continue;
            }
            let (s, pid) = self.rows[self.row];
            if let Some(x) = corr.touched.get(self.touched).filter(|x| x.subject <= s) {
                self.touched += 1;
                // a subject of the delta replaces the table's row for it
                if x.subject == s {
                    self.row += 1;
                }
                self.take(x.subject, &x.now);
                self.charge(0, account)?;
                continue;
            }
            self.row += 1;
            match (&self.holds, only) {
                (Some(h), Some(p)) => {
                    if h.get(pid as usize).copied().unwrap_or(false) {
                        if n == max {
                            self.subject = s;
                            self.pending.clear();
                            self.pending.push(p);
                            self.pending_at = 0;
                            return Ok(n);
                        }
                        f(s, p)?;
                        n += 1;
                    }
                }
                _ => {
                    let i = pid as usize;
                    let preds: &[u64] = if i < KEPT_PATTERNS {
                        if self.kept.len() <= i {
                            self.kept.resize(i + 1, None);
                        }
                        if self.kept[i].is_none() {
                            let mut v = Vec::new();
                            t.pattern(pid, &mut v)?;
                            self.kept_bytes =
                                self.kept_bytes.saturating_add(v.capacity() as u64 * 8);
                            self.kept[i] = Some(v);
                            self.charge(0, account)?;
                        }
                        self.kept[i].as_deref().unwrap_or_default()
                    } else {
                        t.pattern(pid, &mut self.pending)?;
                        self.subject = s;
                        self.pending_at = 0;
                        self.charge(0, account)?;
                        continue;
                    };
                    let room = (max - n).min(preds.len());
                    for &p in &preds[..room] {
                        f(s, p)?;
                    }
                    n += room;
                    if room < preds.len() {
                        self.subject = s;
                        self.pending.clear();
                        self.pending.extend_from_slice(&preds[room..]);
                        self.pending_at = 0;
                        self.charge(0, account)?;
                    }
                }
            }
        }
    }

    fn take(&mut self, subject: u64, now: &[u64]) {
        self.subject = subject;
        self.pending.clear();
        self.pending.extend_from_slice(now);
        self.pending_at = 0;
    }
}

/// The subjects the delta may touch at most for a reader to correct the tables per
/// subject on `snap`: one SPO probe each, so a share of the quads a scan reads instead.
pub fn touched_limit(snap: &Snapshot) -> usize {
    (snap.len() / crate::sparql::stats::PROBE_ROWS).clamp(1024, 1_000_000) as usize
}

/// The predicates that at least one of `subjects` (distinct, ascending) has in any graph
/// of `snap`, from both tables corrected for the delta, or `None` when the generation has
/// no patterns or the delta touches too many subjects. Every predicate one of the
/// subjects has in any graph is in the set.
pub fn predicates_of_subjects(
    snap: &Snapshot,
    subjects: &[u64],
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<rustc_hash::FxHashSet<u64>>> {
    // The schema profiler may only prune predicates with a complete table.
    if snap.derived_layer().is_some() {
        return Ok(None);
    }
    let Some(file) = snap.generation.patterns.file.clone() else {
        return Ok(None);
    };
    let weighted: Vec<(u64, u64)> = subjects.iter().map(|&s| (s, 1)).collect();
    let mut out = rustc_hash::FxHashSet::default();
    for scope in Scope::ALL {
        let Some(t) = file.table(scope) else {
            return Ok(None);
        };
        let Some(corr) = snap.counts.pattern_correction(scope, snap, |snap| {
            correction(snap, t, scope, touched_limit(snap), check)
        }) else {
            return Ok(None);
        };
        out.extend(
            count_subjects(t, &corr, &weighted, check)?
                .into_iter()
                .map(|(p, _)| p),
        );
    }
    Ok(Some(out))
}

// ------------------------------------------------------------ partial compaction --

/// The bytes [`rewrite`] holds for `t`, apart from the predicates of the subjects the
/// delta touches. Vectors that grow count twice their length and half as much again for
/// the old allocation, and hash tables four times their entries.
fn rewrite_bytes(snap: &Snapshot, t: TableRef<'_>) -> u64 {
    let subjects = [&snap.delta.ins, &snap.delta.del].map(|sets| sets[Perm::Spo.index()].len());
    // a touched subject: its id twice, its entry, its set of predicates and its number
    let touched = (3 * size_of::<u64>() + size_of::<Touched>() + 4 * 24 + 4) as u64;
    // a pattern: its subject count, and its directory entry
    let pattern = 3 * (size_of::<u64>() + 2 * size_of::<u64>()) as u64;
    let block = 4 * 2 * size_of::<u64>() as u64;
    (subjects.iter().sum::<usize>() as u64)
        .saturating_mul(touched + pattern)
        .saturating_add(t.t.patterns.saturating_mul(pattern))
        .saturating_add(t.t.preds.saturating_mul(64 + 32))
        .saturating_add(t.t.blocks.saturating_mul(block))
        .saturating_add(4 << 20)
}

/// Write the patterns of the generation that a partial compaction of `snap` writes into
/// `dir`: the base's tables with each subject the delta touches given its predicates
/// now. A new set of predicates becomes a new pattern with the next number, and a
/// pattern that lost its last subject stays until the next full build. `admit` is asked
/// for the bytes of each part before it is allocated, all of which live to the end.
pub(crate) fn rewrite(
    snap: &Snapshot,
    dir: &Path,
    check: &dyn Fn() -> Result<()>,
    admit: &mut dyn FnMut(u64) -> Result<()>,
) -> Result<PatternInfo> {
    let Some(file) = snap.generation.patterns.file.clone() else {
        return Ok(PatternInfo::skipped(
            "the generation it was compacted from had none; the next full compaction builds them",
        ));
    };
    struct Plan {
        scope: Scope,
        corr: Correction,
        /// the pattern number of each touched subject now (`u32::MAX`: none)
        now: Vec<u32>,
        added: Vec<Vec<u64>>,
        counts: Vec<u64>,
        base_patterns: u32,
    }
    let mut plans = Vec::new();
    for scope in Scope::ALL {
        let Some(t) = file.table(scope) else {
            return Ok(PatternInfo::skipped(format!(
                "the generation it was compacted from has no {} table",
                scope.name()
            )));
        };
        admit(rewrite_bytes(snap, t))?;
        let corr =
            correction_admitted(snap, t, scope, usize::MAX, check, admit)?.unwrap_or_default();
        // the distinct new sets, then their numbers among the old patterns
        let mut sets: FxHashMap<&[u64], u32> = FxHashMap::default();
        for x in &corr.touched {
            if !x.now.is_empty() {
                sets.insert(&x.now, u32::MAX);
            }
        }
        let mut found = 0usize;
        if !sets.is_empty() {
            let mut buf = Vec::new();
            for pid in 0..t.patterns() as u32 {
                if pid % 65536 == 65535 {
                    check()?;
                }
                t.pattern(pid, &mut buf)?;
                if let Some(id) = sets.get_mut(&buf[..])
                    && *id == u32::MAX
                {
                    *id = pid;
                    found += 1;
                    if found == sets.len() {
                        break;
                    }
                }
            }
        }
        let base_patterns = t.patterns() as u32;
        let mut added: Vec<Vec<u64>> = Vec::new();
        let mut next = base_patterns;
        let mut counts: Vec<u64> = (0..base_patterns).map(|p| t.pattern_subjects(p)).collect();
        let mut now = Vec::with_capacity(corr.touched.len());
        for x in &corr.touched {
            if let Some(b) = x.base {
                counts[b as usize] = counts[b as usize].saturating_sub(1);
            }
            if x.now.is_empty() {
                now.push(u32::MAX);
                continue;
            }
            let id = sets.get_mut(&x.now[..]).unwrap();
            if *id == u32::MAX {
                *id = next;
                next = next
                    .checked_add(1)
                    .ok_or_else(|| Error::Corrupt("too many predicate patterns".into()))?;
                // the pattern, and its predicates among the file's totals
                admit((x.now.len() * (size_of::<u64>() + 64)) as u64)?;
                added.push(x.now.clone());
                counts.push(0);
            }
            counts[*id as usize] += 1;
            now.push(*id);
        }
        drop(sets);
        plans.push(Plan {
            scope,
            corr,
            now,
            added,
            counts,
            base_patterns,
        });
    }
    let mut info = PatternInfo {
        format: VERSION,
        ..Default::default()
    };
    let file = &file;
    let tables: Vec<TableInput<'_>> = plans
        .iter()
        .map(|p| {
            let t = file.table(p.scope).unwrap();
            let i = p.scope.index();
            info.patterns[i] = p.counts.len() as u64;
            info.subjects[i] = p.counts.iter().sum();
            TableInput {
                scope: p.scope,
                patterns: Box::new(move |f| {
                    let mut buf = Vec::new();
                    for pid in 0..p.base_patterns {
                        t.pattern(pid, &mut buf)?;
                        f(&buf, p.counts[pid as usize])?;
                    }
                    for (j, set) in p.added.iter().enumerate() {
                        f(set, p.counts[p.base_patterns as usize + j])?;
                    }
                    Ok(())
                }),
                subjects: Box::new(move |f| {
                    let touched = &p.corr.touched;
                    let mut next = 0usize;
                    let put = |j: usize, f: &mut dyn FnMut(u64, u32) -> Result<()>| match p.now[j] {
                        u32::MAX => Ok(()),
                        pid => f(touched[j].subject, pid),
                    };
                    t.for_each_until(|s, pid| {
                        while next < touched.len() && touched[next].subject < s {
                            put(next, f)?;
                            next += 1;
                        }
                        if next < touched.len() && touched[next].subject == s {
                            put(next, f)?;
                            next += 1;
                        } else {
                            f(s, pid)?;
                        }
                        Ok(true)
                    })?;
                    while next < touched.len() {
                        put(next, f)?;
                        next += 1;
                    }
                    Ok(())
                }),
            }
        })
        .collect();
    info.bytes = write_tables(dir, tables)?;
    Ok(info)
}

// ------------------------------------------------------------------ checking -----

/// A table's (subject, pattern) entries in subject order, decoded a block at a time.
struct Entries<'a> {
    t: TableRef<'a>,
    b: u64,
    rows: Vec<(u64, u32)>,
    i: usize,
}

impl Entries<'_> {
    fn peek(&mut self) -> Result<Option<(u64, u32)>> {
        while self.i >= self.rows.len() {
            if self.b >= self.t.t.blocks {
                return Ok(None);
            }
            self.t.block(self.b, &mut self.rows)?;
            self.b += 1;
            self.i = 0;
        }
        Ok(Some(self.rows[self.i]))
    }
}

/// Check the patterns of the generation in `dir` against its SPO permutation: the
/// checksum, every subject's pattern, the subjects of each pattern and the predicate
/// totals. Returns the problems found (at most `max`), and a summary.
pub fn verify(dir: &Path, max: usize) -> Result<(Vec<String>, String)> {
    let Some(file) = PatternFile::open(dir)? else {
        return Ok((Vec::new(), "no predicate patterns".into()));
    };
    let mut problems: Vec<String> = Vec::new();
    let note = |problems: &mut Vec<String>, s: String| {
        if problems.len() < max {
            problems.push(s);
        }
    };
    if let Err(e) = file.verify_checksum() {
        note(&mut problems, e.to_string());
        return Ok((problems, "damaged".into()));
    }
    let spo = PermIndex::open(dir, Perm::Spo)?;
    let mut summary = Vec::new();
    for scope in Scope::ALL {
        let Some(t) = file.table(scope) else {
            note(&mut problems, format!("no {} table", scope.name()));
            continue;
        };
        // every subject's predicates from SPO, against the table in subject order
        let mut counts = vec![0u64; t.patterns() as usize];
        let mut totals: FxHashMap<u64, u64> = FxHashMap::default();
        // the table's subjects, one block at a time
        let mut entries = Entries {
            t,
            b: 0,
            rows: Vec::with_capacity(BLOCK_SUBJECTS),
            i: 0,
        };
        let mut buf = Vec::new();
        let mut cur: Option<u64> = None;
        let mut set: Vec<u64> = Vec::new();
        let mut done = |s: u64, set: &mut Vec<u64>, problems: &mut Vec<String>| -> Result<()> {
            while let Some((x, _)) = entries.peek()?.filter(|e| e.0 < s) {
                note(
                    problems,
                    format!(
                        "{} table: subject {x:#x} has a pattern but no triples",
                        scope.name(),
                    ),
                );
                entries.i += 1;
            }
            let have = entries.peek()?.filter(|e| e.0 == s).map(|e| e.1);
            if have.is_some() {
                entries.i += 1;
            }
            match (have, set.is_empty()) {
                (None, true) => {}
                (None, false) => note(
                    problems,
                    format!("{} table: subject {s:#x} has no pattern", scope.name()),
                ),
                (Some(pid), _) => {
                    t.pattern(pid, &mut buf)?;
                    if buf != *set {
                        note(
                            problems,
                            format!(
                                "{} table: subject {s:#x} has pattern {pid}, which is not its predicates",
                                scope.name()
                            ),
                        );
                    }
                    counts[pid as usize] += 1;
                    for &p in &buf {
                        *totals.entry(p).or_default() += 1;
                    }
                }
            }
            set.clear();
            Ok(())
        };
        for b in 0..spo.blocks.len() {
            let block = spo.decode_block(b)?;
            for i in 0..block.len() {
                let k = block.key(i);
                if cur != Some(k[0]) {
                    if let Some(s) = cur {
                        done(s, &mut set, &mut problems)?;
                    }
                    cur = Some(k[0]);
                }
                if scope.accepts(k[3]) && set.last() != Some(&k[1]) {
                    set.push(k[1]);
                }
            }
        }
        if let Some(s) = cur {
            done(s, &mut set, &mut problems)?;
        }
        done(u64::MAX, &mut Vec::new(), &mut problems)?;
        for (pid, &n) in counts.iter().enumerate() {
            if t.pattern_subjects(pid as u32) != n {
                note(
                    &mut problems,
                    format!(
                        "{} table: pattern {pid} records {} subjects, {n} have it",
                        scope.name(),
                        t.pattern_subjects(pid as u32)
                    ),
                );
            }
        }
        let stored: Vec<(u64, u64)> = t.predicate_totals().collect();
        if stored != into_sorted(totals) {
            note(
                &mut problems,
                format!("{} table: the predicate totals are off", scope.name()),
            );
        }
        summary.push(format!(
            "{}: {} patterns, {} subjects",
            scope.name(),
            t.patterns(),
            t.subjects()
        ));
    }
    Ok((
        problems,
        format!("{} ({} bytes)", summary.join("; "), file.bytes()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(keys: &[Key], budget: usize) -> (tempfile::TempDir, PatternInfo) {
        let dir = tempfile::tempdir().unwrap();
        let mut c = PatternCollector::new(dir.path(), budget);
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        for k in &keys {
            c.push(k);
        }
        let info = c.finish(dir.path()).unwrap();
        (dir, info)
    }

    fn dg() -> u64 {
        Id::DEFAULT_GRAPH.0
    }

    #[test]
    fn predicates_are_admitted_before_their_vector_grows() {
        let store = crate::store::Store::in_memory(Default::default());
        let data: String = (0..100)
            .map(|i| format!("<urn:s> <urn:p{i}> <urn:o> .\n"))
            .collect();
        crate::sparql::update::update(
            &store,
            &format!("INSERT DATA {{ {data} }}"),
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let s = snap.delta.ins[Perm::Spo.index()].iter().next().unwrap()[0];
        for limit in [0u64, 32, 200] {
            let mut out = Vec::new();
            let mut admitted = 0;
            let result =
                current_predicates_admitted(&snap, Scope::Default, s, &mut out, &mut |bytes| {
                    if admitted + bytes > limit {
                        return Err(Error::BudgetExceeded(crate::Budget {
                            kind: crate::BudgetKind::Memory,
                            limit,
                            requested: admitted + bytes,
                        }));
                    }
                    admitted += bytes;
                    Ok(())
                });
            assert!(matches!(result, Err(Error::BudgetExceeded(_))), "{limit}");
            assert!(
                (out.capacity() * size_of::<u64>()) as u64 <= admitted,
                "{limit}: a refused growth was allocated"
            );
        }
        let mut out = Vec::new();
        current_predicates(&snap, Scope::Default, s, &mut out).unwrap();
        assert_eq!(out.len(), 100);
    }

    #[test]
    fn single_scope_patterns_keep_the_empty_table() {
        for graph in [dg(), 77] {
            let (dir, info) = build(&[[1, 10, 1, graph], [2, 10, 1, graph]], DEFAULT_BUDGET);
            let file = PatternFile::open(dir.path()).unwrap().unwrap();
            file.verify_checksum().unwrap();
            for scope in Scope::ALL {
                let table = file.table(scope).unwrap();
                let present = u64::from(scope.accepts(graph));
                assert_eq!(table.patterns(), present);
                assert_eq!(table.subjects(), 2 * present);
                assert_eq!(info.subjects[scope.index()], table.subjects());
                assert_eq!(table.cursor().seek(1).unwrap(), (present == 1).then_some(0));
            }
        }
    }

    #[test]
    fn a_build_round_trips_and_counts() {
        let g = dg();
        let mut keys = Vec::new();
        // 3000 subjects over two blocks and more, with three patterns
        for s in 1..=3000u64 {
            keys.push([s * 3, 10, 1, g]);
            if s % 2 == 0 {
                keys.push([s * 3, 20, 1, g]);
                keys.push([s * 3, 20, 2, g]);
            }
            if s % 3 == 0 {
                keys.push([s * 3, 30, 1, 77]);
            }
        }
        let (dir, info) = build(&keys, DEFAULT_BUDGET);
        assert_eq!(info.format, VERSION);
        assert_eq!(info.subjects, [3000, 1000]);
        let f = PatternFile::open(dir.path()).unwrap().unwrap();
        f.verify_checksum().unwrap();
        let t = f.table(Scope::Default).unwrap();
        assert_eq!(t.patterns(), 2);
        // the most frequent pattern first: {10} and {10, 20} have 1500 each, ordered by set
        let mut v = Vec::new();
        t.pattern(0, &mut v).unwrap();
        assert_eq!(v, vec![10]);
        assert_eq!(
            t.predicate_totals().collect::<Vec<_>>(),
            vec![(10, 3000), (20, 1500)]
        );
        let mut c = t.cursor();
        assert_eq!(c.seek(6).unwrap(), Some(1));
        assert_eq!(c.seek(7).unwrap(), None);
        assert_eq!(c.seek(3).unwrap(), Some(0));
        assert_eq!(c.seek(9000).unwrap(), Some(1));
        assert_eq!(c.seek(9001).unwrap(), None);
        let corr = Correction::default();
        let counted = count_subjects(t, &corr, &[(3, 1), (6, 2), (7, 5)], &|| Ok(())).unwrap();
        assert_eq!(counted, vec![(10, 3), (20, 2)]);
        assert_eq!(count_all(t, &corr).unwrap(), vec![(10, 3000), (20, 1500)]);
        let n = f.table(Scope::Named).unwrap();
        assert_eq!(count_all(n, &corr).unwrap(), vec![(30, 1000)]);
        let mut pairs = Vec::new();
        let mut reader = PairCursor::new(Some(30));
        reader
            .fill(
                n,
                &corr,
                usize::MAX,
                &|| Ok(()),
                &mut |_| Ok(()),
                &mut |s, p| {
                    pairs.push((s, p));
                    Ok(())
                },
            )
            .unwrap();
        assert!(reader.done());
        assert_eq!(pairs.len(), 1000);
        assert_eq!(pairs[0], (9, 30));
        // read again a few pairs at a time, with subjects of a delta before, among and
        // after the table's, one of them no longer a subject
        let corr = Correction {
            touched: vec![
                Touched {
                    subject: 1,
                    base: None,
                    now: vec![10, 40],
                },
                Touched {
                    subject: 3,
                    base: Some(0),
                    now: vec![],
                },
                Touched {
                    subject: 6,
                    base: Some(1),
                    now: vec![20, 30, 40],
                },
                Touched {
                    subject: 9500,
                    base: None,
                    now: vec![10],
                },
            ],
        };
        let mut whole = Vec::new();
        let mut reader = PairCursor::new(None);
        reader
            .fill(
                t,
                &corr,
                usize::MAX,
                &|| Ok(()),
                &mut |_| Ok(()),
                &mut |s, p| {
                    whole.push((s, p));
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(&whole[..5], &[(1, 10), (1, 40), (6, 20), (6, 30), (6, 40)]);
        assert_eq!(whole.last(), Some(&(9500, 10)));
        assert!(!whole.iter().any(|&(s, _)| s == 3));
        for step in [1, 2, 7, 1024] {
            let mut parts = Vec::new();
            let mut reader = PairCursor::new(None);
            let mut calls = 0;
            while !reader.done() {
                let got = reader
                    .fill(t, &corr, step, &|| Ok(()), &mut |_| Ok(()), &mut |s, p| {
                        parts.push((s, p));
                        Ok(())
                    })
                    .unwrap();
                assert!(got <= step);
                calls += 1;
            }
            assert_eq!(parts, whole, "{step}");
            assert!(calls >= whole.len() / step, "{step}");
        }
        let mut twenty = Vec::new();
        let mut reader = PairCursor::new(Some(20));
        while !reader.done() {
            reader
                .fill(t, &corr, 3, &|| Ok(()), &mut |_| Ok(()), &mut |s, p| {
                    twenty.push((s, p));
                    Ok(())
                })
                .unwrap();
        }
        let expected: Vec<_> = whole.iter().copied().filter(|&(_, p)| p == 20).collect();
        assert_eq!(twenty, expected);
    }

    /// A refusal of the receiver stops the reader at once, with the receiver's error.
    #[test]
    fn a_refused_pair_stops_the_reader() {
        let keys: Vec<Key> = (1..3000u64).map(|s| [s, s % 7 + 10, 1, dg()]).collect();
        let (dir, _) = build(&keys, DEFAULT_BUDGET);
        let f = PatternFile::open(dir.path()).unwrap().unwrap();
        let t = f.table(Scope::Default).unwrap();
        let corr = Correction::default();
        for only in [None, Some(12)] {
            let mut calls = 0;
            let mut reader = PairCursor::new(only);
            let got = reader.fill(
                t,
                &corr,
                usize::MAX,
                &|| Ok(()),
                &mut |_| Ok(()),
                &mut |_, _| {
                    calls += 1;
                    if calls == 3 {
                        Err(crate::error::Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(
                matches!(got, Err(crate::error::Error::Cancelled)),
                "{only:?}"
            );
            assert_eq!(calls, 3, "{only:?}");
        }
        // a subject's predicates go out at most `max` at a time, and a refusal stops them
        let mut reader = PairCursor::new(None);
        let mut seen = Vec::new();
        assert_eq!(
            reader
                .fill_subject(t, &corr, 5, 1, &mut |_| Ok(()), &mut |s, p| {
                    seen.push((s, p));
                    Ok(())
                })
                .unwrap(),
            1
        );
        assert_eq!(seen, vec![(5, 15)]);
        assert!(reader.done());
    }

    #[test]
    fn the_budget_skips_the_patterns() {
        let g = dg();
        let keys: Vec<Key> = (1..100u64).map(|s| [s, s, 1, g]).collect();
        let (dir, info) = build(&keys, 1024);
        assert!(
            info.skipped.as_deref().unwrap().contains("budget"),
            "{info:?}"
        );
        assert!(PatternFile::open(dir.path()).unwrap().is_none());
    }

    #[test]
    fn unknown_versions_and_damage_are_refused() {
        let g = dg();
        let (dir, _) = build(&[[1, 2, 3, g]], DEFAULT_BUDGET);
        let path = dir.path().join(FILE);
        let good = std::fs::read(&path).unwrap();
        let mut newer = good.clone();
        newer[8..12].copy_from_slice(&2u32.to_le_bytes());
        std::fs::write(&path, &newer).unwrap();
        let e = PatternFile::open(dir.path()).unwrap_err().to_string();
        assert!(e.contains("version 2") && e.contains("not used"), "{e}");
        let loaded = Loaded::open(dir.path(), None);
        assert!(loaded.file.is_none());
        assert!(loaded.missing.unwrap().contains("version 2"));
        let mut cut = good.clone();
        cut.truncate(good.len() - 3);
        std::fs::write(&path, &cut).unwrap();
        assert!(matches!(
            PatternFile::open(dir.path()),
            Err(Error::Corrupt(_))
        ));
        let mut flipped = good.clone();
        let mid = HEADER + 2 * DIR + 1;
        flipped[mid] ^= 0xFF;
        std::fs::write(&path, &flipped).unwrap();
        let f = PatternFile::open(dir.path()).unwrap().unwrap();
        assert!(f.verify_checksum().is_err());
    }

    #[test]
    fn varints_reject_overlong_input() {
        let mut pos = 0;
        assert_eq!(get_varint(&[0xFF; 11], &mut pos), None);
        let mut out = Vec::new();
        put_varint(&mut out, u64::MAX);
        let mut pos = 0;
        assert_eq!(get_varint(&out, &mut pos), Some(u64::MAX));
    }

    #[test]
    fn temporary_pattern_run_rejects_overflowing_varints() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("patterns.run");

        let write_entry = |delta: &[u8], codes: [u64; 2]| {
            let mut bytes = delta.to_vec();
            put_varint(&mut bytes, codes[0]);
            put_varint(&mut bytes, codes[1]);
            std::fs::write(&path, &bytes).unwrap();
        };

        let mut max_delta = [0xff; 10];
        max_delta[9] = 0x01;
        write_entry(&max_delta, [1, 2]);
        let mut rows = Vec::new();
        read_run(&path, 1, |s, codes| {
            rows.push((s, codes));
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, vec![(u64::MAX, [1, 2])]);

        let mut padded_five = [0x80; 10];
        padded_five[0] = 0x85;
        padded_five[9] = 0x00;
        write_entry(&padded_five, [3, 0]);
        rows.clear();
        read_run(&path, 1, |s, codes| {
            rows.push((s, codes));
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, vec![(5, [3, 0])]);

        for terminal in (0x02u8..=0x7f).chain([0x80, 0xff]) {
            let mut overflowing = [0x80; 10];
            overflowing[0] = 0x85;
            overflowing[9] = terminal;
            write_entry(&overflowing, [1, 0]);
            let mut called = false;
            let err = read_run(&path, 1, |_, _| {
                called = true;
                Ok(())
            })
            .unwrap_err();
            assert!(
                matches!(err, Error::Corrupt(_)),
                "tenth byte {terminal:#x}: {err:?}"
            );
            assert!(!called, "tenth byte {terminal:#x} invoked callback");
        }

        let mut two_entries = Vec::new();
        two_entries.extend_from_slice(&max_delta);
        put_varint(&mut two_entries, 1);
        put_varint(&mut two_entries, 0);
        put_varint(&mut two_entries, 1);
        put_varint(&mut two_entries, 1);
        put_varint(&mut two_entries, 0);
        std::fs::write(&path, &two_entries).unwrap();
        let err = read_run(&path, 2, |_, _| Ok(())).unwrap_err();
        assert!(matches!(err, Error::Corrupt(_)), "{err:?}");
    }
}
