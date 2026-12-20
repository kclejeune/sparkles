//! A disposable, commit-scoped index of inferred facts. The WAL publishes the
//! vocabulary and a Reason commit. No layer key enters the asserted delta.
//! On recovery only a complete file for that exact head can be used.

use super::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufReader, BufWriter, Read, Write};

const MAGIC: &[u8; 8] = b"SPKDRV1\n";

/// Canonical rows and their expansion domains. A diagonal of an equality
/// class is present only for the members listed in `diagonal`.
#[derive(Default, Serialize, Deserialize)]
pub struct DerivedFacts {
    pub rows: Vec<[u64; 3]>,
    pub classes: Vec<Vec<u64>>,
    pub same_as: Option<u64>,
    pub diagonal: Vec<u64>,
    /// Exact asserted spellings inside an expansion, excluded from the graph.
    pub asserted: Vec<[u64; 3]>,
}

#[derive(Serialize, Deserialize)]
struct Image {
    dataset: uuid::Uuid,
    branch: uuid::Uuid,
    generation: String,
    commit: u64,
    graph: u64,
    facts: DerivedFacts,
}

/// An immutable index. Permutations contain one key per canonical row,
/// including one placeholder per equality class, regardless of its size.
pub struct DerivedLayer {
    index: Arc<LayerIndex>,
    count: u64,
    mask: Option<Arc<crate::access::triples::Mask>>,
}

struct LayerIndex {
    image: Image,
    keys: [Vec<Key>; 7],
    aliases: BTreeMap<u64, u64>,
    members: BTreeMap<u64, Vec<u64>>,
}

impl DerivedLayer {
    fn build(mut image: Image, check: impl Fn() -> Result<()>) -> Result<Self> {
        let f = &mut image.facts;
        let mut aliases = BTreeMap::new();
        let mut sizes = BTreeMap::new();
        let mut members = BTreeMap::new();
        for class in &f.classes {
            check()?;
            let Some(&root) = class.first() else {
                return Err(Error::invalid("empty derived equivalence class"));
            };
            sizes.insert(root, class.len() as u64);
            let mut sorted = class.clone();
            sorted.sort_unstable();
            members.insert(root, sorted);
            for (i, &id) in class.iter().enumerate() {
                if i % 1024 == 0 {
                    check()?;
                }
                if aliases.insert(id, root).is_some() {
                    return Err(Error::invalid("overlapping derived equivalence classes"));
                }
            }
        }
        f.rows.sort_unstable();
        f.rows.dedup();
        f.asserted.sort_unstable();
        f.asserted.dedup();
        f.diagonal.sort_unstable();
        f.diagonal.dedup();
        let mut count = 0u64;
        for &[s, p, o] in &f.rows {
            check()?;
            if [s, p, o]
                .iter()
                .any(|x| aliases.get(x).is_some_and(|r| r != x))
                || (Some(p) == f.same_as && (s != o || aliases.contains_key(&p)))
            {
                return Err(Error::invalid("invalid canonical derived row"));
            }
            let mut n = 1u64;
            for id in [s, p, o] {
                n = n
                    .checked_mul(*sizes.get(&id).unwrap_or(&1))
                    .ok_or_else(|| Error::invalid("derived expansion overflow"))?;
            }
            if Some(p) == f.same_as {
                n -= sizes.get(&s).copied().unwrap_or(1);
            }
            count = count
                .checked_add(n)
                .ok_or_else(|| Error::invalid("derived count overflow"))?;
        }
        count = count
            .checked_add(f.diagonal.len() as u64)
            .and_then(|n| n.checked_sub(f.asserted.len() as u64))
            .ok_or_else(|| Error::invalid("invalid derived exclusions"))?;
        let rep = |x: &u64| aliases.get(x).copied().unwrap_or(*x);
        if f.diagonal.iter().any(|x| {
            f.same_as
                .is_none_or(|p| f.rows.binary_search(&[rep(x), p, rep(x)]).is_err())
        }) || f.asserted.iter().any(|t| {
            f.rows.binary_search(&t.map(|x| rep(&x))).is_err()
                || Some(t[1]) == f.same_as
                    && t[0] == t[2]
                    && f.diagonal.binary_search(&t[0]).is_err()
        }) {
            return Err(Error::invalid(
                "unmatched derived exclusions or equality diagonals",
            ));
        }
        let mut keys = std::array::from_fn(|_| Vec::new());
        for perm in Perm::ALL {
            check()?;
            let index = &mut keys[perm.index()];
            index.reserve_exact(f.rows.len());
            for &[s, p, o] in &f.rows {
                index.push(perm.to_key(&[Id(s), Id(p), Id(o), Id(image.graph)]));
            }
            index.sort_unstable();
        }
        Ok(Self {
            index: Arc::new(LayerIndex {
                image,
                keys,
                aliases,
                members,
            }),
            count,
            mask: None,
        })
    }

    /// Share the compressed index and filter exact expanded spellings at
    /// the trie leaves. The permission mask owns the exclusions.
    pub(crate) fn masked(&self, mask: Arc<crate::access::triples::Mask>, removed: u64) -> Self {
        Self {
            index: self.index.clone(),
            count: self.count - removed,
            mask: Some(mask),
        }
    }

    pub fn len(&self) -> u64 {
        self.count
    }
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
    /// A filtered view exposes individual visible spellings. The backing
    /// index's canonical rows and equivalence classes may include denied facts.
    pub fn canonical_len(&self) -> usize {
        if self.mask.is_some() {
            usize::try_from(self.count).unwrap_or(usize::MAX)
        } else {
            self.index.image.facts.rows.len()
        }
    }
    pub fn class_sizes(&self) -> impl Iterator<Item = usize> + '_ {
        let classes = &self.index.image.facts.classes;
        let visible = if self.mask.is_some() {
            &classes[..0]
        } else {
            &classes[..]
        };
        visible.iter().map(Vec::len)
    }
    pub(crate) fn graph(&self) -> Id {
        Id(self.index.image.graph)
    }

    // Seek in a trie represented by the sorted permutation. A prefix fixes
    // a contiguous slice of canonical rows. At each level merge the next
    // canonical value with the next alias whose root occurs in that slice.
    // There is no per-query sort, heap of products, or expanded delta.
    pub(super) fn seek<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        control: &C,
    ) -> Result<Option<Key>> {
        control.check(0)?;
        let mut k = [0; 4];
        self.descend(
            perm,
            &self.index.keys[perm.index()],
            0,
            &mut k,
            (lo, hi),
            control,
        )
    }

    fn descend<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        rows: &[Key],
        depth: usize,
        key: &mut Key,
        (lo, hi): (Key, Key),
        control: &C,
    ) -> Result<Option<Key>> {
        if rows.is_empty() {
            return Ok(None);
        }
        if depth == 4 {
            let [s, p, o, _] = perm.to_quad(key).map(|i| i.0);
            let f = &self.index.image.facts;
            if (Some(p) == f.same_as && s == o && f.diagonal.binary_search(&s).is_err())
                || f.asserted.binary_search(&[s, p, o]).is_ok()
                || self
                    .mask
                    .as_ref()
                    .is_some_and(|m| m.hides(&[s, p, o, self.index.image.graph]))
            {
                return Ok(None);
            }
            return Ok(Some(*key));
        }
        let low = if key[..depth] == lo[..depth] {
            lo[depth]
        } else {
            0
        };
        let high = if key[..depth] == hi[..depth] {
            hi[depth]
        } else {
            u64::MAX
        };
        if low > high {
            return Ok(None);
        }
        let group = |v| {
            let start = rows.partition_point(|r| r[depth] < v);
            let end = rows.partition_point(|r| r[depth] <= v);
            &rows[start..end]
        };
        let graph = perm.order()[depth] == 3;
        let mut from = low;
        while from <= high {
            control.check(0)?;
            let next = rows
                .get(rows.partition_point(|r| r[depth] < from))
                .map(|r| r[depth])
                .filter(|v| *v <= high);
            let mut value = next.map(|v| (v, v));
            if !graph && rows[0][depth] == rows[rows.len() - 1][depth] {
                let root = rows[0][depth];
                if let Some(members) = self.index.members.get(&root) {
                    value = members
                        .get(members.partition_point(|x| *x < from))
                        .filter(|x| **x <= high)
                        .map(|x| (*x, root));
                }
            } else if !graph && !self.index.aliases.is_empty() && next != Some(from) {
                for (&alias, &root) in self.index.aliases.range(from..=next.unwrap_or(high)) {
                    control.check(0)?;
                    if !group(root).is_empty() {
                        value = Some((alias, root));
                        break;
                    }
                }
            }
            let Some((v, root)) = value else { break };
            key[depth] = v;
            if let Some(hit) = self.descend(perm, group(root), depth + 1, key, (lo, hi), control)? {
                return Ok(Some(hit));
            }
            let Some(n) = v.checked_add(1) else { break };
            from = n;
        }
        Ok(None)
    }

    pub(super) fn range_count(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        check: &impl Fn() -> Result<()>,
    ) -> Result<u64> {
        check()?;
        // Count products over fixed prefixes without enumerating their rows.
        if lo == [0; 4] && hi == [u64::MAX; 4]
            || perm == Perm::Gspo
                && lo == [self.index.image.graph, 0, 0, 0]
                && hi == [self.index.image.graph, u64::MAX, u64::MAX, u64::MAX]
        {
            return Ok(self.count);
        }
        if perm == Perm::Gspo && !(lo[0]..=hi[0]).contains(&self.index.image.graph) {
            return Ok(0);
        }
        if lo > hi {
            return Ok(0);
        }
        if lo == hi {
            return Ok(u64::from(
                self.seek(perm, lo, hi, &crate::budgeted::FnControl(check))?
                    .is_some(),
            ));
        }
        // Lexicographic rank in each Cartesian product. For a fixed prefix
        // every smaller next value contributes the entire suffix product.
        let f = &self.index.image.facts;
        let mut n = 0u64;
        for (i, row) in self.index.keys[perm.index()].iter().enumerate() {
            if i % 256 == 0 {
                check()?;
            }
            let domains: [&[u64]; 4] = std::array::from_fn(|i| {
                let one = std::slice::from_ref(&row[i]);
                if perm.order()[i] == 3 {
                    one
                } else {
                    self.index.members.get(&row[i]).map_or(one, Vec::as_slice)
                }
            });
            let rank = |bound: Key, inclusive: bool| {
                let mut total = 0u64;
                let mut equal = true;
                for (d, v) in domains.iter().zip(bound) {
                    total *= d.len() as u64;
                    if equal {
                        let less = d.partition_point(|x| *x < v);
                        total += less as u64;
                        equal = d.get(less) == Some(&v);
                    }
                }
                total + u64::from(equal && inclusive)
            };
            n += rank(hi, true) - rank(lo, false);
            let [s, p, _, g] = perm.to_quad(row);
            if Some(p.0) == f.same_as {
                let single = [s.0];
                let members = self
                    .index
                    .members
                    .get(&s.0)
                    .map_or(single.as_slice(), Vec::as_slice);
                let key = |x| perm.to_key(&[Id(x), p, Id(x), g]);
                n -= (members.partition_point(|x| key(*x) <= hi)
                    - members.partition_point(|x| key(*x) < lo)) as u64;
            }
        }
        let in_range = |[s, p, o]: [u64; 3]| {
            (lo..=hi).contains(&perm.to_key(&[Id(s), Id(p), Id(o), self.graph()]))
        };
        if let Some(same) = f.same_as {
            for (i, &x) in f.diagonal.iter().enumerate() {
                if i % 256 == 0 {
                    check()?;
                }
                n += u64::from(in_range([x, same, x]));
            }
        }
        for (i, &t) in f.asserted.iter().enumerate() {
            if i % 256 == 0 {
                check()?;
            }
            n = n.saturating_sub(u64::from(in_range(t)));
        }
        if let Some(mask) = &self.mask {
            for (i, &[s, p, o, g]) in mask.hidden.iter().enumerate() {
                if i.is_multiple_of(256) {
                    check()?;
                }
                if g == self.index.image.graph && in_range([s, p, o]) {
                    n -= 1;
                }
            }
        }
        Ok(n)
    }

    pub(super) fn persist(&self, root: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        let mut writer = BufWriter::new(tmp.as_file_mut());
        writer.write_all(MAGIC)?;
        let mut hash = Sha256::new();
        serde_json::to_writer(HashWriter(&mut writer, &mut hash), &self.index.image)
            .map_err(|e| Error::invalid(format!("writing derived layer: {e}")))?;
        writer.write_all(&hash.finalize())?;
        writer.flush()?;
        drop(writer);
        tmp.as_file().sync_all()?;
        tmp.persist(path(root, self.index.image.commit))
            .map_err(|e| e.error)?;
        Ok(())
    }

    pub(super) fn recover(
        root: &Path,
        snap: &Snapshot,
        head: &CommitInfo,
    ) -> Result<Option<Arc<Self>>> {
        if head.kind != commit::CommitKind::Reason {
            return Ok(None);
        }
        let Some(file) = open_nofollow_read(&path(root, head.seq), "derived layer")? else {
            return Ok(None);
        };
        let len = file
            .metadata()?
            .len()
            .checked_sub(40)
            .ok_or_else(|| Error::invalid("truncated derived layer"))?;
        let mut reader = BufReader::new(file);
        let mut magic = [0; 8];
        reader.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(Error::invalid("unknown derived layer version"));
        }
        let mut hash = Sha256::new();
        let mut body = reader.by_ref().take(len);
        let image: Image = serde_json::from_reader(HashReader(&mut body, &mut hash))
            .map_err(|e| Error::invalid(format!("reading derived layer: {e}")))?;
        let mut expected = [0; 32];
        reader.read_exact(&mut expected)?;
        if hash.finalize()[..] != expected {
            return Err(Error::invalid("derived layer checksum mismatch"));
        }
        if image.dataset != snap.dataset_id
            || image.branch != snap.branch_id
            || image.commit != head.seq
            || image.generation != snap.generation.name
            || snap.lookup_iri(INFERRED_GRAPH) != Some(Id(image.graph))
        {
            return Ok(None);
        }
        Ok(Some(Arc::new(Self::build(image, || Ok(()))?)))
    }
}

pub(super) fn owned_graph() -> Error {
    Error::Conflict("derived-graph: the reasoner owns the inferred graph".into())
}

pub(super) fn retire(root: &Path, seq: u64) {
    let _ = std::fs::remove_file(path(root, seq));
}
fn path(root: &Path, commit: u64) -> PathBuf {
    root.join(format!("derived-{commit}.bin"))
}
struct HashWriter<'a, W>(&'a mut W, &'a mut Sha256);
impl<W: Write> Write for HashWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
struct HashReader<'a, R>(&'a mut R, &'a mut Sha256);
impl<R: Read> Read for HashReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.update(&buf[..n]);
        Ok(n)
    }
}

pub(super) fn successor(mut k: Key) -> Option<Key> {
    for x in k.iter_mut().rev() {
        if *x != u64::MAX {
            *x += 1;
            return Some(k);
        }
        *x = 0;
    }
    None
}

impl Snapshot {
    pub fn derived_layer(&self) -> Option<&DerivedLayer> {
        self.derived.as_deref().filter(|layer| {
            !self.historical
                && match (&self.mask, &layer.mask) {
                    (None, None) => true,
                    (Some(view), Some(filtered)) => Arc::ptr_eq(view, filtered),
                    _ => false,
                }
        })
    }

    /// Read the base alone, excluding the disposable inference layer.
    pub fn asserted(self: &Arc<Self>) -> Arc<Self> {
        if self.derived.is_none() {
            return self.clone();
        }
        Arc::new(self.without_derived())
    }

    fn without_derived(&self) -> Self {
        Self {
            derived: None,
            counts: Default::default(),
            cacheable: false,
            ..self.clone()
        }
    }

    pub(super) fn asserted_view(&self) -> std::borrow::Cow<'_, Self> {
        if self.derived.is_some() {
            std::borrow::Cow::Owned(self.without_derived())
        } else {
            std::borrow::Cow::Borrowed(self)
        }
    }

    pub(super) fn scan_layer<C: crate::budgeted::Control>(
        &self,
        perm: Perm,
        lo: Key,
        hi: Key,
        control: &C,
        mut f: impl FnMut(Chunk<'_>) -> Result<bool>,
    ) -> Result<()> {
        let layer = self.derived_layer().expect("active layer");
        let mut next = layer.seek(perm, lo, hi, control)?;
        let mut through = |bound: Option<Key>| -> Result<bool> {
            while let Some(k) = next
                && bound.is_none_or(|b| k < b)
            {
                if !f(Chunk::Row(k))? {
                    return Ok(false);
                }
                next = match successor(k) {
                    Some(from) if from <= hi => layer.seek(perm, from, hi, control)?,
                    _ => None,
                };
            }
            if let Some(b) = bound {
                f(Chunk::Row(b))
            } else {
                Ok(true)
            }
        };
        let mut stopped = false;
        self.scan_asserted(perm, lo, hi, crate::index::ALL_COLS, control, |chunk| {
            match chunk {
                Chunk::Row(k) => stopped = !through(Some(k))?,
                Chunk::Block(block, s, e) => {
                    for i in s..e {
                        if !through(Some(block.key(i)))? {
                            stopped = true;
                            break;
                        }
                    }
                }
            }
            Ok(!stopped)
        })?;
        if !stopped {
            through(None)?;
        }
        Ok(())
    }
}

impl WriteTxn<'_> {
    /// Publish only through the writer's normal validation and durable fence.
    pub fn stage_derived(&mut self, facts: DerivedFacts) -> Result<u64> {
        if self.kind != commit::CommitKind::Reason || self.is_dirty() || self.opts.graphs.is_some()
        {
            return Err(Error::invalid(
                "derived layer requires an isolated reason commit",
            ));
        }
        if facts
            .rows
            .iter()
            .flatten()
            .chain(facts.classes.iter().flatten())
            .any(|&x| matches!(Id(x).tag(), Tag::Local | Tag::Undef))
        {
            return Err(Error::invalid(
                "cannot publish query-local or unbound terms",
            ));
        }
        let graph = self.intern_key(&crate::id::iri_key(INFERRED_GRAPH))?;
        if self.base.derived.is_none() && self.base.count(Perm::Gspo, &[graph.0])? != 0 {
            return Err(Error::invalid(
                "clear the stored inferred graph before enabling a derived layer",
            ));
        }
        let image = Image {
            dataset: self.base.dataset_id,
            branch: self.base.branch_id,
            generation: self.base.generation.name.clone(),
            commit: self.base.commit + 1,
            graph: graph.0,
            facts,
        };
        let layer = DerivedLayer::build(image, || self.opts.check())?;
        let n = layer.len();
        self.layer = Some(Arc::new(layer));
        self.force = true;
        Ok(n)
    }

    pub fn clear_derived(&mut self) -> Result<u64> {
        if self.kind != commit::CommitKind::ReasonClear {
            return Err(Error::invalid("expected a reason-clear commit"));
        }
        self.force = self.base.derived.is_some();
        Ok(self.base.derived_layer().map_or(0, DerivedLayer::len))
    }
}

impl DerivedLayer {
    /// A demand session uses private ids and never publishes its index.
    pub fn for_demand(facts: DerivedFacts, check: impl Fn() -> Result<()>) -> Result<Self> {
        Self::build(
            Image {
                dataset: uuid::Uuid::nil(),
                branch: uuid::Uuid::nil(),
                generation: String::new(),
                commit: 0,
                graph: Id::DEFAULT_GRAPH.0,
                facts,
            },
            check,
        )
    }

    /// Bind all constants before expansion, including seeds supplied by a join.
    pub fn visit_pattern(
        &self,
        pattern: [Option<u64>; 3],
        check: impl Fn() -> Result<()>,
        mut visit: impl FnMut([u64; 3]) -> Result<()>,
    ) -> Result<()> {
        let perm = match pattern.map(|v| v.is_some()) {
            [true, false, true] => Perm::Sop,
            [false, true, true] => Perm::Pos,
            [false, false, true] => Perm::Osp,
            [false, true, false] => Perm::Pso,
            _ => Perm::Spo,
        };
        let bound = |fill| {
            let [s, p, o] = pattern.map(|x| Id(x.unwrap_or(fill)));
            perm.to_key(&[s, p, o, Id(fill)])
        };
        let mut lo = bound(0);
        let hi = bound(u64::MAX);
        let control = crate::budgeted::FnControl(check);
        while let Some(key) = self.seek(perm, lo, hi, &control)? {
            let [s, p, o, _] = perm.to_quad(&key);
            visit([s.0, p.0, o.0])?;
            let Some(next) = successor(key) else { break };
            lo = next;
        }
        Ok(())
    }
}
