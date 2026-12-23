//! Optional checkpoint of grounded OR-of-AND supports. The closure is authoritative.
//! All integers are little endian. The header binds the dataset, branch, commit,
//! program, graph set, generation and cap. Only store IDs survive a restart, so
//! decline internal relations and unresolved local terms. A new generation
//! (including compaction) always takes the ordinary build path.
//!
//! A sorted key dictionary precedes the live nodes. Each record holds a triple,
//! flags, an optional assertion key, and a count of length-prefixed AND edges.
//! Rebuild both indexes privately and publish only after checking the entire file.
use super::*;
use crate::inputs::GraphRef;
use crate::maintain::Changes;
use anyhow::{Result, ensure};
use sparkles_core::formats::REASONING_WITNESSES;
use sparkles_core::id::Tag;
use sparkles_core::jobs::Sha256Stream;
use sparkles_core::store::{Snapshot, Store};
use sparkles_incremental::prov::Key128;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

pub(crate) const FILE: &str = REASONING_WITNESSES.files;
const MAGIC: &[u8; 8] = b"SPKPROOF";
const LIMIT: usize = 256 << 20;
const HEADER: usize = 8 + 4 + 64 + 8 + 1 + 4 * 4;
const RECORD: usize = 24 + 1 + 4;
const TRAILER: usize = 64;

pub(crate) struct Scope<'a> {
    pub store: &'a Store,
    pub snap: &'a Snapshot,
    pub commit: u64,
    pub rules: u64,
    pub inputs: &'a [GraphRef],
}

impl Scope<'_> {
    fn identity(&self, max: usize) -> Result<String> {
        let mut hash = Sha256Stream::new();
        hash.update(self.store.dataset_id().as_bytes());
        hash.update(self.store.branch_id().as_bytes());
        hash.update(&self.commit.to_le_bytes());
        let head = self
            .store
            .commit(self.commit)
            .ok_or_else(|| anyhow::anyhow!("unknown proof commit"))?;
        hash.update(&head.timestamp_ms.to_le_bytes());
        hash.update(&head.quads.to_le_bytes());
        hash.update(&head.generation.to_le_bytes());
        hash.update(&self.rules.to_le_bytes());
        hash.update(&(max as u64).to_le_bytes());
        hash.update(&[self.snap.union_default_graph as u8]);
        for s in std::iter::once(self.snap.generation.name.as_str())
            .chain(self.inputs.iter().map(GraphRef::as_str))
        {
            hash.update(&(s.len() as u64).to_le_bytes());
            hash.update(s.as_bytes());
        }
        Ok(hash.finalize_hex())
    }

    // Admit both paths, formatting scratch and the small digest strings.
    fn scratch(&self, root: &Path, budget: &Arc<Budget>) -> Result<Held> {
        Ok(Held::try_new_exact(
            budget,
            root.as_os_str()
                .len()
                .saturating_mul(4)
                .saturating_add(4096),
        )?)
    }

    pub(crate) fn save(&self, root: &Path, w: &Witnesses) -> Result<()> {
        if w.loaded_commit == Some(self.commit) && w.report.evaluated == 0 {
            return Ok(());
        }
        let _scratch = self.scratch(root, w.held.budget())?;
        let packed = w
            .proofs
            .as_ref()
            .filter(|_| w.nodes.iter().all(|n| n.w.is_empty()));
        let nk = packed.map_or(w.rev.len(), |p| p.keys.len());
        let nn = w.index.len();
        let mut assertions = 0usize;
        let mut nw = w.packed_words;
        for n in w.nodes.iter().filter(|n| n.live) {
            assertions += usize::from(n.key.is_some());
            ensure!(
                !crate::ir::lower::is_key(n.t[1])
                    && n.t.iter().all(|&id| Id(id).tag() != Tag::Local)
            );
            for edge in &n.w {
                nw = nw
                    .checked_add(1 + edge.len())
                    .ok_or_else(|| anyhow::anyhow!("proof size"))?;
            }
        }
        let bytes = size(nk, nn, nw, assertions)?;
        let _buf = Held::try_new_exact(
            w.held.budget(),
            bytes + if packed.is_none() { nk * 16 } else { 0 },
        )?;
        let mut out = Vec::with_capacity(bytes);
        out.extend_from_slice(MAGIC);
        out.extend(REASONING_WITNESSES.writes.to_le_bytes());
        out.extend_from_slice(self.identity(w.max)?.as_bytes());
        out.extend(self.snap.dvocab_len.to_le_bytes());
        out.push(w.opaque as u8);
        for count in [nk, nn, nw, assertions] {
            out.extend((count as u32).to_le_bytes());
        }
        let mut sorted = Vec::new();
        let keys = if let Some(p) = packed {
            &p.keys
        } else {
            sorted.reserve_exact(nk);
            sorted.extend(w.rev.keys().copied());
            sorted.sort_unstable();
            &sorted
        };
        for key in keys {
            out.extend(key.as_u128().to_le_bytes());
        }
        let rank = |key: &FactKey| {
            keys.binary_search(key)
                .map(|i| i as u32)
                .map_err(|_| anyhow::anyhow!("unindexed witness key"))
        };
        for n in w.nodes.iter().filter(|n| n.live) {
            for id in n.t {
                out.extend(id.to_le_bytes());
            }
            out.push(n.local as u8 | (n.trunc as u8) << 1 | (n.key.is_some() as u8) << 2);
            if let Some(key) = n.key {
                out.extend(key.as_u128().to_le_bytes());
            }
            out.extend((n.span[2] + n.w.len() as u32).to_le_bytes());
            for ids in n.packed(&w.proofs) {
                out.extend((ids.len() as u32).to_le_bytes());
                for &i in ids {
                    let id = if packed.is_some() {
                        i
                    } else {
                        rank(&w.proofs.as_ref().unwrap().keys[i as usize])?
                    };
                    out.extend(id.to_le_bytes());
                }
            }
            for edge in &n.w {
                out.extend((edge.len() as u32).to_le_bytes());
                for atom in edge.atoms() {
                    let Atom::Fact(k) = atom else {
                        anyhow::bail!("non-fact witness")
                    };
                    out.extend(rank(k)?.to_le_bytes());
                }
            }
        }
        ensure!(out.len() == bytes - TRAILER);
        let mut hash = Sha256Stream::new();
        hash.update(&out);
        out.extend_from_slice(hash.finalize_hex().as_bytes());
        let tmp = root.join(format!(".{FILE}.{}", uuid::Uuid::new_v4()));
        let mut f = File::create_new(&tmp)?;
        let result = (|| {
            f.write_all(&out)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, root.join(FILE))?;
            File::open(root)?.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        Ok(result?)
    }

    pub(crate) fn load(
        &self,
        root: &Path,
        max: usize,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
        closure: &Closure,
        changes: &Changes,
    ) -> Result<Witnesses> {
        let w = self.decode(root, max, budget, cancel)?;
        verify_assertions(&w, closure, changes, cancel)?;
        Ok(w)
    }

    fn decode(
        &self,
        root: &Path,
        max: usize,
        budget: &Arc<Budget>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Witnesses> {
        Witnesses::check_max(max)?;
        let _scratch = self.scratch(root, budget)?;
        let mut f = File::open(root.join(FILE))?;
        let len = usize::try_from(f.metadata()?.len())?;
        ensure!((HEADER + TRAILER..=LIMIT).contains(&len));
        let mut header = [0; HEADER];
        f.read_exact(&mut header)?;
        let mut h = &header[..];
        ensure!(&take::<8>(&mut h)? == MAGIC);
        REASONING_WITNESSES.check(FILE, number(&mut h)?, None)?;
        ensure!(take::<64>(&mut h)? == self.identity(max)?.as_bytes());
        let delta = u64::from_le_bytes(take(&mut h)?);
        ensure!(delta <= self.snap.dvocab_len);
        let [opaque] = take(&mut h)?;
        let nk = number(&mut h)? as usize;
        let nn = number(&mut h)? as usize;
        let nw = number(&mut h)? as usize;
        let assertions = number(&mut h)? as usize;
        ensure!(opaque <= 1 && assertions <= nn && size(nk, nn, nw, assertions)? == len);
        let _buf = Held::try_new_exact(budget, len - HEADER)?;
        let mut body = vec![0; len - HEADER];
        let mut hash = Sha256Stream::new();
        hash.update(&header);
        let (payload, trailer) = body.split_at_mut(len - HEADER - TRAILER);
        let check = || -> Result<()> {
            ensure!(!cancel.is_some_and(|c| c.load(Ordering::Relaxed)));
            Ok(())
        };
        for chunk in payload.chunks_mut(65536) {
            check()?;
            f.read_exact(chunk)?;
            hash.update(chunk);
        }
        f.read_exact(trailer)?;
        ensure!(hash.finalize_hex().as_bytes() == trailer && f.read(&mut [0])? == 0);
        let mut src = &payload[..];
        let mut w = Witnesses::empty(max, budget);
        w.opaque = opaque != 0;
        w.held.try_grow(
            size_of::<Proofs>()
                + 2 * size_of::<usize>()
                + nk * 16
                + nw * 4
                + nn * size_of::<Node>(),
        )?;
        let mut keys = Vec::with_capacity(nk);
        for i in 0..nk {
            if i.is_multiple_of(4096) {
                check()?;
            }
            let key = read_key(&mut src)?;
            ensure!(keys.last().is_none_or(|prev| *prev < key));
            keys.push(key);
        }
        let mut words = Vec::with_capacity(nw);
        w.nodes.reserve_exact(nn);
        let excess = Pushes::default().reserve(&mut w.index, nn, &mut w.held)?;
        w.held.shrink(excess);
        let excess = Pushes::default().reserve(&mut w.rev, nk, &mut w.held)?;
        w.held.shrink(excess);
        for i in 0..nn {
            if i.is_multiple_of(1024) {
                check()?;
            }
            let mut t = [0; 3];
            for id in &mut t {
                *id = u64::from_le_bytes(take(&mut src)?);
                ensure!(match Id(*id).tag() {
                    Tag::Delta => Id(*id).payload() < delta,
                    Tag::Vocab => self.snap.generation.vocab.rank(Id(*id)).is_some(),
                    Tag::Undef | Tag::Local | Tag::Special => false,
                    _ => true,
                });
            }
            ensure!(w.index.insert(t, i as u32).is_none());
            let [flags] = take(&mut src)?;
            let key = (flags & 4 != 0).then(|| read_key(&mut src)).transpose()?;
            let count = number(&mut src)?;
            ensure!(flags <= 7 && count as usize <= max);
            let start = words.len();
            for _ in 0..count {
                let len = number(&mut src)? as usize;
                ensure!(len < nw - words.len() && len <= nk);
                words.push(len as u32);
                let mut last = None;
                for j in 0..len {
                    if j.is_multiple_of(4096) {
                        check()?;
                    }
                    let id = number(&mut src)?;
                    ensure!((id as usize) < nk && last.is_none_or(|prev| prev < id));
                    last = Some(id);
                    words.push(id);
                    let users = w.rev.entry(keys[id as usize]).or_default();
                    if users.last() != Some(&(i as u32)) {
                        let old = users.capacity();
                        push_charged(users, i as u32, &mut w.held)?;
                        w.rev_cap += users.capacity() - old;
                        w.rev_entries += 1;
                    }
                }
            }
            let n = Node {
                t,
                key,
                w: Vec::new(),
                span: [start as u32, (words.len() - start) as u32, count],
                local: flags & 1 != 0,
                trunc: flags & 2 != 0,
                live: true,
            };
            w.totals.replace(Totals::default(), &n);
            w.nodes.push(n);
        }
        ensure!(src.is_empty() && words.len() == nw);
        w.node_bytes = nn * size_of::<Node>();
        w.packed_words = nw;
        w.loaded_commit = Some(self.commit);
        w.proofs = Some(Arc::new(Proofs {
            keys,
            words,
            logical_words: nw,
        }));
        debug_assert_eq!(w.heap_bytes_now(), w.held.bytes());
        Ok(w)
    }
}

/// The closure holds the previous derived rows but reads the current base.
/// Undo the input delta for membership checks. A union delta has lost the
/// prior graph representatives for removals and moves, so rebuild in that case.
/// Never let a hidden assertion deny a different key from its grounded leaf.
fn verify_assertions(
    w: &Witnesses,
    c: &Closure,
    changes: &Changes,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let base = c
        .graph
        .base()
        .ok_or_else(|| anyhow::anyhow!("missing proof base"))?;
    ensure!(base.one_graph() || (changes.base_removed.is_empty() && changes.base_moved.is_empty()));
    let budget = w.held.budget();
    let check = || -> Result<()> {
        ensure!(!cancel.is_some_and(|c| c.load(Ordering::Relaxed)));
        Ok(())
    };
    let keys = &w.proofs.as_ref().unwrap().keys;
    let mut held = Held::try_new_exact(budget, keys.len())?;
    let mut verified = vec![false; keys.len()];
    ensure!(
        changes
            .base_added
            .len()
            .saturating_add(changes.base_removed.len())
            <= LIMIT / size_of::<Triple>()
    );
    for t in &changes.base_added {
        check()?;
        ensure!(w.asserted_key(t).is_none());
    }
    let mut removed = Vec::new();
    if !changes.base_removed.is_empty() {
        held.try_grow(w.nodes.len())?;
        removed = vec![false; w.nodes.len()];
        for t in &changes.base_removed {
            check()?;
            if let Some(i) = w.node(t) {
                removed[i as usize] = true;
            }
        }
    }
    // A small file can refer to many graphs or reuse very long terms.
    // Bound both point reads and cumulative key hashing independently.
    let mut probes = LIMIT / size_of::<Triple>();
    let mut bytes = LIMIT;
    for (index, n) in w.nodes.iter().enumerate() {
        check()?;
        ensure!(n.key.is_some() == (kind(c, &n.t) == Kind::Base));
        let Some(key) = n.key else { continue };
        let mut terms = Held::new(budget);
        let [s, p, o] = n.t.map(Id);
        let sk = witness_key(&c.terms, s.0, &mut terms)?;
        let pk = witness_key(&c.terms, p.0, &mut terms)?;
        let ok = witness_key(&c.terms, o.0, &mut terms)?;
        let mut smallest = None;
        for g in base.iter_graph_ids() {
            check()?;
            ensure!(probes > 0);
            probes -= 1;
            if !removed.get(index).copied().unwrap_or(false)
                && !base.snap.contains(&[s, p, o, g])?
            {
                continue;
            }
            let mut graph = Held::new(budget);
            let gk = (g != Id::DEFAULT_GRAPH)
                .then(|| witness_key(&c.terms, g.0, &mut graph))
                .transpose()?;
            let cost = terms.bytes().saturating_add(graph.bytes());
            ensure!(cost <= bytes);
            bytes -= cost;
            let leaf = FactKey::of_keys(&sk, &pk, &ok, gk.as_deref());
            smallest = Some(smallest.map_or(leaf, |old: FactKey| old.min(leaf)));
        }
        ensure!(smallest == Some(key));
        // A truncated assertion can have lost its own singleton support.
        if let Ok(i) = keys.binary_search(&key) {
            ensure!(!verified[i]);
            verified[i] = true;
        }
    }
    // Stale dictionary slots are harmless. Every referenced slot must
    // have an assertion so the visibility walk can reach all its users.
    for (i, key) in keys.iter().enumerate() {
        if i.is_multiple_of(4096) {
            check()?;
        }
        ensure!(verified[i] || !w.rev.contains_key(key));
    }
    Ok(())
}

fn size(keys: usize, nodes: usize, words: usize, assertions: usize) -> Result<usize> {
    let bytes = (HEADER + TRAILER)
        .saturating_add(keys.saturating_mul(16))
        .saturating_add(assertions.saturating_mul(16))
        .saturating_add(nodes.saturating_mul(RECORD))
        .saturating_add(words.saturating_mul(4));
    ensure!(bytes <= LIMIT);
    Ok(bytes)
}

fn take<const N: usize>(src: &mut &[u8]) -> Result<[u8; N]> {
    let Some((value, rest)) = src.split_first_chunk() else {
        anyhow::bail!("short proof checkpoint")
    };
    *src = rest;
    Ok(*value)
}

fn number(src: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(src)?))
}

fn read_key(src: &mut &[u8]) -> Result<FactKey> {
    Ok(FactKey(Key128::from_u128(u128::from_le_bytes(take(src)?))))
}

#[cfg(test)]
#[test]
fn checkpoint_scope_bounds_and_private_decode() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path(), Default::default()).unwrap();
    sparkles_core::sparql::update::update(
        &store,
        "INSERT DATA { <urn:a> <urn:p> <urn:b> }",
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let t = ["urn:a", "urn:p", "urn:b"].map(|s| snap.lookup_iri(s).unwrap().0);
    let mut scope = Scope {
        store: &store,
        snap: &snap,
        commit: snap.commit,
        rules: 7,
        inputs: &[GraphRef::Default],
    };
    let budget = Budget::unlimited();
    let mut w = Witnesses::empty(2, &budget);
    let key = FactKey(Key128::from_u128(123));
    let index = w.add_node(t, Some(key)).unwrap();
    w.set_base_support(index, key, false, false).unwrap();
    scope.save(dir.path(), &w).unwrap();
    drop(w);
    let path = dir.path().join(FILE);
    let pristine = fs::read(&path).unwrap();
    let load = |scope: &Scope<'_>, budget: &Arc<Budget>| scope.decode(dir.path(), 2, budget, None);
    let w = load(&scope, &budget).unwrap();
    assert_eq!(w.asserted_key(&t), Some(key));
    assert_eq!(w.dependents(&key), [t]);
    drop(w);
    assert_eq!(budget.used(), 0);
    let limited = Budget::new(Some(
        4096 + 4 * dir.path().as_os_str().len() + pristine.len() - HEADER,
    ));
    assert!(load(&scope, &limited).is_err());
    assert_eq!(limited.used(), 0);
    assert!(
        scope
            .decode(dir.path(), 2, &budget, Some(&AtomicBool::new(true)))
            .is_err()
    );
    scope.rules += 1;
    assert!(load(&scope, &budget).is_err());
    scope.rules -= 1;
    scope.inputs = &[];
    assert!(load(&scope, &budget).is_err());
    scope.inputs = &[GraphRef::Default];
    assert_eq!(fs::read(&path).unwrap(), pristine);

    // A correctly checksummed body must still have valid dictionary IDs.
    let mut bytes = pristine;
    let end = bytes.len() - TRAILER;
    bytes[end - 4..end].copy_from_slice(&1u32.to_le_bytes());
    let mut hash = Sha256Stream::new();
    hash.update(&bytes[..end]);
    bytes[end..].copy_from_slice(hash.finalize_hex().as_bytes());
    fs::write(&path, bytes).unwrap();
    assert!(load(&scope, &budget).is_err());
    assert_eq!(budget.used(), 0);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(LIMIT as u64 + 1)
        .unwrap();
    assert!(load(&scope, &budget).is_err());
    assert_eq!(budget.used(), 0);
}

#[cfg(test)]
#[test]
fn o4_checkpoint_uses_registered_format() {
    let kind = sparkles_core::formats::kind("reasoning-witnesses").unwrap();
    assert_eq!(kind.class, sparkles_core::formats::Class::Derived);
    assert_eq!(kind.files, FILE);
    assert_eq!(kind.writes, 1);
    kind.check(FILE, kind.writes, None).unwrap();
    assert!(kind.check(FILE, kind.writes + 1, None).is_err());
}

#[cfg(test)]
#[test]
fn o4_r2_swapped_supports_cannot_authorize_a_hidden_conclusion() {
    use crate::{
        Cache, Extras, Incremental, Inputs, Profile, ReasonOptions, materialize_incremental,
    };
    use sparkles_core::access::{GraphAccess, Graphs};
    use sparkles_core::sparql::update::update;
    let dir = tempfile::tempdir().unwrap();
    let open = || Store::open(dir.path(), Default::default()).unwrap();
    let store = open();
    update(
        &store,
        "INSERT DATA {
        <urn:A> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:B> .
        <urn:public> a <urn:A> .
        GRAPH <urn:hidden> { <urn:secret> a <urn:A> }
    }",
        &Default::default(),
    )
    .unwrap();
    let run = |store: &Store, cache: &Cache, since| {
        let r = materialize_incremental(
            store,
            &Profile::RdfsSimple,
            &Extras::default(),
            Incremental {
                since,
                cache: Some(cache),
            },
            &ReasonOptions {
                witnesses: Some(8),
                inputs: Inputs {
                    data_graphs: vec![GraphRef::Default, GraphRef::Named("urn:hidden".into())],
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        (r.receipt.unwrap().commit.seq, r.witnesses.unwrap().built)
    };
    let policy = GraphAccess::graphs(
        Graphs::All.without_iri("urn:hidden").supported(),
        Graphs::none(),
    );
    let cache = Cache::default();
    let (since, built) = run(&store, &cache, None);
    assert!(built);
    let snap = store.snapshot();
    let id = |s| snap.lookup_iri(s).unwrap();
    let conclusion = |s| {
        [
            id(s),
            id(oxrdf::vocab::rdf::TYPE.as_str()),
            id("urn:B"),
            id(crate::INFERRED_GRAPH),
        ]
    };
    let public = conclusion("urn:public");
    let secret = conclusion("urn:secret");
    let visible = |snap: &Snapshot| [public, secret].map(|q| snap.contains(&q).unwrap());
    assert_eq!(visible(&policy.masked(&snap).unwrap()), [true, false]);
    drop((cache, snap, store));

    // Both heads have one two-leaf support. Exchange the lists while
    // leaving the dictionary, assertion keys and record lengths intact.
    let path = dir.path().join(FILE);
    let mut bytes = fs::read(&path).unwrap();
    let support = |[s, p, o, _]: [Id; 4]| {
        let head = [s, p, o].map(|id| id.0.to_le_bytes()).concat();
        let pos = bytes.windows(24).position(|t| t == head).unwrap();
        assert_eq!(bytes[pos + 24] & 4, 0);
        let mut record = &bytes[pos + 25..];
        assert_eq!(number(&mut record).unwrap(), 1);
        assert_eq!(number(&mut record).unwrap(), 2);
        pos + RECORD + 4
    };
    let (a, b) = (support(public), support(secret));
    assert_ne!(bytes[a..a + 8], bytes[b..b + 8]);
    for i in 0..8 {
        bytes.swap(a + i, b + i);
    }
    let end = bytes.len() - TRAILER;
    let mut hash = Sha256Stream::new();
    hash.update(&bytes[..end]);
    bytes[end..].copy_from_slice(hash.finalize_hex().as_bytes());
    fs::write(&path, bytes).unwrap();

    let store = open();
    let cache = Cache::default();
    let (since, built) = run(&store, &cache, Some(since));
    assert!(!built, "unrestricted maintenance can reuse the checkpoint");
    let check = || {
        let snap = store.snapshot();
        assert_eq!(visible(&snap), [true, true]);
        assert!(!policy.masked(&snap).unwrap().contains(&secret).unwrap());
    };
    check();
    // An incremental update can carry forward the same untouched supports.
    update(
        &store,
        "INSERT DATA { <urn:another> a <urn:A> }",
        &Default::default(),
    )
    .unwrap();
    assert!(!run(&store, &cache, Some(since)).1);
    check();
    // Freshly grounded proofs may authorize the public conclusion again.
    assert!(run(&store, &cache, None).1);
    assert_eq!(
        visible(&policy.masked(&store.snapshot()).unwrap()),
        [true, false]
    );
}
