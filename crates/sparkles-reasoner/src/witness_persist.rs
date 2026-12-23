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
use anyhow::{Result, ensure};
use sparkles_core::id::Tag;
use sparkles_core::jobs::Sha256Stream;
use sparkles_core::store::{Snapshot, Store};
use sparkles_incremental::prov::Key128;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

pub(crate) const FILE: &str = "reasoning-witnesses.bin";
const MAGIC: &[u8; 8] = b"SPKPROOF";
const VERSION: u32 = 1;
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
        out.extend(VERSION.to_le_bytes());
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
    ) -> Result<Witnesses> {
        Witnesses::check_max(max)?;
        let _scratch = self.scratch(root, budget)?;
        let mut f = File::open(root.join(FILE))?;
        let len = usize::try_from(f.metadata()?.len())?;
        ensure!((HEADER + TRAILER..=LIMIT).contains(&len));
        let mut header = [0; HEADER];
        f.read_exact(&mut header)?;
        let mut h = &header[..];
        ensure!(&take::<8>(&mut h)? == MAGIC && number(&mut h)? == VERSION);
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
    let load = |scope: &Scope<'_>, budget: &Arc<Budget>| scope.load(dir.path(), 2, budget, None);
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
            .load(dir.path(), 2, &budget, Some(&AtomicBool::new(true)))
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
