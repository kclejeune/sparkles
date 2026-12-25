//! Three real stores behind a scripted network (spec F10 §13.8).
//!
//! A primary P and two followers A and B exchange pages through a queue that delays,
//! duplicates, reorders and loses them. Every seed fixes one schedule of writes, settings
//! records, deliveries, partitions and restarts, then stops P, promotes A, offers B the
//! writes that P made afterwards, and lets B converge on A. An independent reference holds
//! the quads after each commit, and every step compares each node with it.
//!
//! Format 1 records move the stores. The same events travel as format 2 records through
//! the ordered cut of each node, and the events that are no commit go through a real family
//! journal. A store does not persist format 2 stamps yet, so the simulation supplies the
//! stamped commits to the family recovery itself.
//!
//! A restart here closes a store and opens it again. Lost and torn writes are the subject
//! of the power-loss suite.

use oxrdf::{GraphName, NamedNode, Quad};
use sha2::{Digest, Sha256};
use sparkles_core::access::Preparation;
use sparkles_core::error::Error;
use sparkles_core::history::At;
use sparkles_core::patch::PatchWriter;
use sparkles_core::replication::v2::{
    Body, DataCommit, EnvelopeV2, EventV2, IdentityMap, RecordPage, SettingsUpdate, StreamCut,
    TermStart, read_records, write_envelope_v2,
};
use sparkles_core::replication::{
    PrimaryRef, ReplicatedCommit, ReplicationEnvelope, Role, compute_changes_hash, write_envelope,
};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::family_log::{FAMILY_LOG_FILE, FamilyLog, Found, read_journal, recover};
use sparkles_core::store::{DiffOp, DiffOptions, Store, StoreOptions};
use sparkles_core::task::Control;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;
use uuid::Uuid;

const SEEDS: u64 = 32;

/// SplitMix64, so that a seed names the same schedule on every platform.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

fn dump(store: &Store) -> BTreeSet<String> {
    let mut buf = Vec::new();
    store.dump_nquads(&mut buf).unwrap();
    String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn capture(src: &Store, dst: &Path) {
    for f in &src.replication_capture("simulation").unwrap().files {
        let path = dst.join(&f.path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut buf = vec![0; f.len as usize];
        let mut at = 0;
        while at < buf.len() {
            let n = f.read_at(at as u64, &mut buf[at..]).unwrap();
            assert_ne!(n, 0, "a captured file ends early");
            at += n;
        }
        std::fs::write(path, buf).unwrap();
    }
}

fn quad(n: usize) -> Quad {
    let node = |s: String| NamedNode::new(format!("http://example.org/{s}")).unwrap();
    Quad::new(
        node(format!("s{n}")),
        node("p".into()),
        node(format!("o{}", n % 3)),
        if n.is_multiple_of(2) {
            GraphName::DefaultGraph
        } else {
            GraphName::NamedNode(node("g".into()))
        },
    )
}

fn line(q: &Quad) -> String {
    match &q.graph_name {
        GraphName::DefaultGraph => format!("{} {} {} .", q.subject, q.predicate, q.object),
        g => format!("{} {} {} {g} .", q.subject, q.predicate, q.object),
    }
}

/// One node: its store, closed while it is down, and its place in both streams.
struct Node {
    name: &'static str,
    dir: PathBuf,
    store: Option<Store>,
    /// the format 2 cut that follows the store's cursor
    cut: StreamCut,
}

impl Node {
    fn store(&self) -> &Store {
        self.store.as_ref().expect("a running node")
    }

    fn restart(&mut self) {
        let before = self.store.take().map(|s| (s.head_commit(), dump(&s)));
        let store = Store::open(&self.dir, StoreOptions::default()).unwrap();
        if let Some(before) = before {
            assert_eq!((store.head_commit(), dump(&store)), before, "{}", self.name);
        }
        self.store = Some(store);
    }
}

/// The stream of the node that accepts writes, in both formats.
struct Stream {
    v1: Vec<ReplicationEnvelope>,
    v2: Vec<EnvelopeV2>,
    /// the cut after each format 2 record, starting with the empty one
    cuts: Vec<StreamCut>,
    /// the reference: the quads after each commit of the current history
    states: Vec<BTreeSet<String>>,
    journal: FamilyLog,
    journal_path: PathBuf,
}

impl Stream {
    fn last_v1(&self) -> [u8; 32] {
        self.v1.last().map_or([0; 32], |e| e.record_hash)
    }

    fn push(&mut self, v1: Option<ReplicationEnvelope>, event: EventV2, body: Body) {
        let cut = self.cuts.last().unwrap();
        let env = EnvelopeV2::new(cut.next_header().unwrap(), event, body).unwrap();
        self.push_record(v1, env);
    }

    fn push_record(&mut self, v1: Option<ReplicationEnvelope>, env: EnvelopeV2) {
        let next = self.cuts.last().unwrap().follow(&env).unwrap();
        if !matches!(env.event, EventV2::DataCommit(_)) {
            self.journal.append(&env).unwrap();
        }
        self.cuts.push(next);
        self.v2.push(env);
        self.v1.extend(v1);
    }

    /// Toggle one quad on `store` and record the commit.
    fn write(&mut self, store: &Store, n: usize) {
        let q = quad(n);
        let mut state = self.states.last().unwrap().clone();
        let present = !state.insert(line(&q));
        if present {
            state.remove(&line(&q));
        }
        let mut pattern = format!("{} {} {}", q.subject, q.predicate, q.object);
        if let GraphName::NamedNode(g) = &q.graph_name {
            pattern = format!("GRAPH {g} {{ {pattern} }}");
        }
        let verb = if present { "DELETE" } else { "INSERT" };
        update(
            store,
            &format!("{verb} DATA {{ {pattern} }}"),
            &QueryOptions::default(),
        )
        .unwrap();

        let seq = store.head_commit().seq;
        assert_eq!(seq as usize, self.states.len(), "commits have no gap");
        self.states.push(state);
        let changes: Vec<(DiffOp, Quad)> = store
            .diff(
                &At::Commit(seq - 1),
                &At::Commit(seq),
                &DiffOptions::default(),
            )
            .unwrap()
            .iter()
            .collect();
        let annotation = store.annotation(seq);
        let rc = ReplicatedCommit {
            commit: store.commit(seq).unwrap(),
            next_bnode: store.commit_next_bnode(seq).unwrap(),
            message: annotation.as_ref().and_then(|a| a.message.clone()),
            digest: annotation.as_ref().and_then(|a| a.digest),
            changes,
        };
        let event = EventV2::DataCommit(DataCommit {
            branch_id: store.dataset_id(),
            commit: rc.commit,
            next_bnode: rc.next_bnode,
            message: rc.message.clone(),
            digest: rc.digest,
            merged_from: None,
            bnode_map: None,
            configuration: None,
            control: None,
            changes: compute_changes_hash(&rc.changes),
        });
        let body = Body::Changes(rc.changes.clone());
        let v1 = ReplicationEnvelope::data_commit(
            store.origin_dataset_id(seq),
            self.v1.len() as u64 + 1,
            self.last_v1(),
            rc,
        );
        self.push(Some(v1), event, body);
    }

    fn settings(&mut self, dataset: Uuid, n: usize) {
        let previous = self.cuts.last().unwrap().settings_tag.clone();
        let tag = format!("tag-{}-{n}", self.v1.len());
        let v1 = ReplicationEnvelope::settings_update(
            dataset,
            self.v1.len() as u64 + 1,
            self.last_v1(),
            tag.clone(),
            vec!["queries.json".into()],
        );
        let event = EventV2::SettingsUpdate(SettingsUpdate {
            previous_tag: previous.unwrap_or_default(),
            tag,
            files: BTreeMap::from([("queries.json".into(), Some(vec![n as u8]))]),
            prefixes: BTreeMap::new(),
            managed: None,
            evidence: None,
        });
        self.push(Some(v1), event, Body::None);
    }

    /// Rebuild the order from the journal and the stamped commits, as an open would.
    fn check_recovery(&self) {
        let commit = |e: &EnvelopeV2| match &e.event {
            EventV2::DataCommit(c) => Some(Found::Commit {
                stamp: e.stamp(),
                branch_id: c.branch_id,
                seq: c.commit.seq,
                payload_digest: Sha256::digest(e.event.payload().unwrap()).into(),
            }),
            _ => None,
        };
        let control = Preparation::new(Control::none(), 64 << 20).unwrap();
        let recover = |from: &StreamCut, sources: &[Vec<Found>], required| {
            recover(from, sources, required, &control)
        };
        let image = read_journal(&self.journal_path, &control).unwrap();
        assert_eq!(image.valid_len, image.file_len);
        let from = &image.checkpoint;
        let sources = [
            self.v2.iter().filter_map(commit).collect::<Vec<_>>(),
            image
                .events
                .iter()
                .map(|(e, _)| Found::Event(Arc::clone(e)))
                .collect(),
        ];
        let last = self.cuts.last().unwrap();
        let r = recover(from, &sources, last.stream_pos).unwrap();
        assert_eq!(
            (r.stream_pos, r.record_hash),
            (last.stream_pos, last.record_hash)
        );
        // Losing the newest commit alone is a shorter prefix, and damage once it was seen.
        if let Some(EventV2::DataCommit(_)) = self.v2.last().map(|e| &e.event) {
            let mut short = sources;
            short[0].pop();
            let r = recover(from, &short, 0).unwrap();
            assert_eq!(r.stream_pos, last.stream_pos - 1);
            assert!(recover(from, &short, last.stream_pos).is_err());
        }
    }

    /// The records after `pos` as the bytes of one page in each format.
    fn page(&self, v1_from: usize, v2_from: usize, len: usize, binary: bool) -> Page {
        let v1 = &self.v1[v1_from..self.v1.len().min(v1_from + len)];
        let v2 = &self.v2[v2_from..self.v2.len().min(v2_from + len)];
        let mut w = PatchWriter::new(Vec::new(), binary);
        for e in v1 {
            write_envelope(&mut w, e).unwrap();
        }
        w.flush().unwrap();
        let mut w2 = PatchWriter::new(Vec::new(), binary);
        for e in v2 {
            write_envelope_v2(&mut w2, e).unwrap();
        }
        w2.flush().unwrap();
        Page {
            binary,
            v1: w.into_inner(),
            v2: w2.into_inner(),
        }
    }
}

#[derive(Clone)]
struct Page {
    binary: bool,
    v1: Vec<u8>,
    v2: Vec<u8>,
}

/// Whether a node at `applied` accepts records that start at `first`: they leave no gap,
/// and all of them are records of the stream.
fn acceptable(first: Option<u64>, applied: u64, all_known: bool) -> bool {
    first.is_none_or(|first| first <= applied + 1) && all_known
}

/// Deliver `page`, and require that each format on its own either applies it as a unit,
/// skips what it has, or refuses it and changes nothing. Which one it must be follows from
/// the reference and not from the other format. Returns whether each format applied it.
fn deliver(node: &mut Node, page: &Page, stream: &Stream) -> [bool; 2] {
    let id = node.store().dataset_id();
    let RecordPage::V1(v1) = read_records(&page.v1, page.binary, id).unwrap() else {
        panic!("a format 1 page");
    };
    let store = node.store();
    let before = (store.head_commit(), store.replication_file());
    let applied = before.1.applied_stream_pos;
    let expected = acceptable(
        v1.first().map(|e| e.stream_pos),
        applied,
        v1.iter().all(|e| {
            let at = stream.v1.get(e.stream_pos as usize - 1);
            at.is_some_and(|known| known.record_hash == e.record_hash)
        }),
    );
    let outcome = store.apply_replicated_envelopes(&v1);
    assert_eq!(
        outcome.is_ok(),
        expected,
        "{}: format 1 at {applied}: {outcome:?}",
        node.name
    );
    let after = match outcome {
        Ok(_) => v1.last().map_or(applied, |e| e.stream_pos.max(applied)),
        Err(Error::Conflict(_) | Error::Diverged(_)) => {
            assert_eq!((store.head_commit(), store.replication_file()), before);
            applied
        }
        Err(e) => panic!("{}: {e}", node.name),
    };
    assert_eq!(store.replication_file().applied_stream_pos, after);
    let v1_applied = expected;

    let v2 = match read_records(&page.v2, page.binary, id).unwrap() {
        RecordPage::V2(v) => v,
        RecordPage::V1(v) => {
            assert!(v.is_empty());
            Vec::new()
        }
    };
    let applied = node.cut.stream_pos;
    // The hash is the identity of a record. The records themselves also differ in fields
    // that are local to a node.
    let known = |e: &EnvelopeV2| {
        let at = stream.v2.get(e.header.stream_pos as usize - 1);
        at.is_some_and(|known| known.record_hash == e.record_hash)
    };
    let expected = acceptable(
        v2.first().map(|e| e.header.stream_pos),
        applied,
        v2.iter().all(known),
    );
    // A retry repeats records that the cut already covers, which must be the same ones.
    let fresh = v2
        .iter()
        .position(|e| e.header.stream_pos > applied)
        .unwrap_or(v2.len());
    let outcome = if v2[..fresh].iter().all(known) {
        node.cut.follow_page(&v2[fresh..])
    } else {
        Err(Error::Diverged("another record at a known position".into()))
    };
    assert_eq!(
        outcome.is_ok(),
        expected,
        "{}: format 2 at {applied}: {outcome:?}",
        node.name
    );
    match outcome {
        Ok(cut) => {
            let last = v2.last().map_or(applied, |e| e.header.stream_pos);
            assert_eq!(cut.stream_pos, last.max(applied));
            node.cut = cut;
        }
        Err(Error::Conflict(_) | Error::Diverged(_)) => {}
        Err(e) => panic!("{}: {e}", node.name),
    }
    [v1_applied, expected]
}

/// What must hold of a follower at every step.
fn check(node: &Node, stream: &Stream) {
    let store = node.store();
    let seq = store.head_commit().seq as usize;
    assert_eq!(dump(store), stream.states[seq], "{} at {seq}", node.name);
    let file = store.replication_file();
    let pos = file.applied_stream_pos as usize;
    if let Some(hash) = file.last_hash_bytes().unwrap() {
        assert_eq!(hash, stream.v1[pos - 1].record_hash, "{}", node.name);
    }
    let mut commits = stream.v1[..pos].iter().filter_map(|e| e.commit_seq());
    assert_eq!(
        commits.next_back().unwrap_or(0) as usize,
        seq,
        "{}",
        node.name
    );
    assert_eq!(node.cut, stream.cuts[node.cut.stream_pos as usize]);
}

fn follow(store: &Store, url: &str) {
    store
        .set_role(Role::Replica {
            primary: PrimaryRef {
                url: format!("https://{url}.example"),
                dataset: "ds".into(),
            },
        })
        .unwrap();
}

fn simulate(seed: u64) {
    let mut rng = Rng(seed);
    let root = TempDir::new().unwrap();
    let p_dir = root.path().join("p");
    let store = Store::open(&p_dir, StoreOptions::default()).unwrap();
    let old_id = store.dataset_id();
    let genesis = StreamCut::genesis(Uuid::from_u128(0x57 + u128::from(seed)), old_id).unwrap();
    let mut nodes: Vec<Node> = ["a", "b"]
        .into_iter()
        .map(|name| {
            let dir = root.path().join(name);
            capture(&store, &dir);
            let store = Store::open(&dir, StoreOptions::default()).unwrap();
            follow(&store, "p");
            Node {
                name,
                dir,
                store: Some(store),
                cut: genesis.clone(),
            }
        })
        .collect();
    let mut primary = Node {
        name: "p",
        dir: p_dir,
        store: Some(store),
        cut: genesis.clone(),
    };
    let journal_path = root.path().join(FAMILY_LOG_FILE);
    let mut stream = Stream {
        v1: Vec::new(),
        v2: Vec::new(),
        cuts: vec![genesis.clone()],
        states: vec![BTreeSet::new()],
        journal: FamilyLog::install(&journal_path, &genesis, &[]).unwrap(),
        journal_path,
    };
    // the pages in flight, each addressed to a follower
    let mut network: Vec<(usize, Page)> = Vec::new();
    let mut partitioned = false;
    let mut refused = [0; 2];

    for step in 0..60 {
        match rng.below(10) {
            0..=2 => stream.write(primary.store(), rng.below(8)),
            3 => stream.settings(old_id, step),
            4 | 5 => {
                let to = rng.below(2);
                let v1 = nodes[to].store().replication_file().applied_stream_pos as usize;
                let v2 = nodes[to].cut.stream_pos as usize;
                // A follower that lost a reply asks again from an older position.
                let back = rng.below(3);
                let len = 1 + rng.below(5);
                let binary = rng.chance(50);
                let page = stream.page(
                    v1.saturating_sub(back),
                    v2.saturating_sub(back),
                    len,
                    binary,
                );
                network.push((to, page.clone()));
                if rng.chance(20) {
                    network.push((to, page));
                }
            }
            6 | 7 if !network.is_empty() => {
                // any page may arrive next
                let (to, page) = network.swap_remove(rng.below(network.len()));
                let lost = rng.chance(15) || (to == 1 && partitioned);
                if !lost {
                    let applied = deliver(&mut nodes[to], &page, &stream);
                    for (count, applied) in refused.iter_mut().zip(applied) {
                        *count += u32::from(!applied);
                    }
                }
            }
            8 => {
                let n = rng.below(3);
                if n == 2 {
                    primary.restart();
                    stream.check_recovery();
                } else {
                    nodes[n].restart();
                }
            }
            _ => partitioned = !partitioned,
        }
        for n in &nodes {
            check(n, &stream);
        }
    }

    // P stops after A has everything. B stays wherever the schedule left it.
    for _ in 0..2 {
        stream.write(primary.store(), rng.below(8));
    }
    let a = &nodes[0];
    let page = stream.page(
        a.store().replication_file().applied_stream_pos as usize,
        a.cut.stream_pos as usize,
        usize::MAX >> 1,
        true,
    );
    assert_eq!(deliver(&mut nodes[0], &page, &stream), [true; 2]);
    check(&nodes[0], &stream);
    assert_eq!(&nodes[0].cut, stream.cuts.last().unwrap());
    let fork = stream.states.len() as u64 - 1;
    let fork_records = (stream.v1.len(), stream.v2.len());

    // P comes back alone and commits a record that nobody has.
    primary.restart();
    let mut stale = Stream {
        v1: stream.v1.clone(),
        v2: stream.v2.clone(),
        cuts: stream.cuts.clone(),
        states: stream.states.clone(),
        journal: FamilyLog::install(&root.path().join("stale.log"), &genesis, &[]).unwrap(),
        journal_path: root.path().join("stale.log"),
    };
    stale.write(primary.store(), 100);
    let unshipped = stale.page(fork_records.0, fork_records.1, 1, false);

    // A becomes the primary under a new identity, which its first record announces.
    let (new_id, entry) = nodes[0].store().promote().unwrap();
    assert_eq!((entry.id, entry.end), (old_id, fork));
    let cut = stream.cuts.last().unwrap().clone();
    let identities = IdentityMap::genesis(old_id)
        .promoted(new_id, fork, cut.stream_pos)
        .unwrap();
    let mut header = cut.next_header().unwrap();
    header.dataset_id = new_id;
    header.lineage = identities.digest().unwrap();
    let term = EventV2::TermStart(TermStart {
        previous_dataset_id: old_id,
        fork_pos: cut.stream_pos,
        fork_hash: cut.record_hash,
        decision: TermStart::local_decision(
            cut.stream_id,
            old_id,
            cut.stream_pos,
            cut.record_hash,
            header.lineage,
        ),
        identities,
    });
    stream.push_record(None, EnvelopeV2::new(header, term, Body::None).unwrap());
    for _ in 0..3 {
        stream.write(nodes[0].store(), rng.below(8));
    }
    stream.settings(new_id, 61);
    nodes[0].restart();
    stream.check_recovery();

    // B takes the rest of the old history from A, learns the new lineage, refuses P's own
    // suffix, and converges on A. A format 1 settings record names the current dataset, so
    // the old ones come before the lineage. Format 2 orders this with the term start.
    let mut adopted = false;
    let mut converged = false;
    // Every page moves at least one of the two positions, so this many are enough.
    for _ in 0..=stream.v1.len() + stream.v2.len() {
        let lineage = nodes[0].store().lineage();
        let b = &mut nodes[1];
        let at = b.store().replication_file().applied_stream_pos as usize;
        let at2 = b.cut.stream_pos as usize;
        let mut len = 1 + rng.below(4);
        if at < fork_records.0 {
            len = len.min(fork_records.0 - at);
        } else if !adopted {
            b.store().adopt_lineage(new_id, &lineage).unwrap();
            follow(b.store(), "a");
            adopted = true;
        }
        if at2 > fork_records.1 {
            // P's unshipped commit has a position that B holds under another identity.
            let head = b.store().head_commit();
            assert_eq!(deliver(b, &unshipped, &stream), [false; 2]);
            assert_eq!(b.store().head_commit(), head);
        }
        if at == stream.v1.len() && at2 == stream.v2.len() {
            converged = true;
            break;
        }
        let page = stream.page(at, at2, len, rng.chance(50));
        assert_eq!(deliver(b, &page, &stream), [true; 2]);
        let moved = b.store().replication_file().applied_stream_pos as usize > at
            || b.cut.stream_pos as usize > at2;
        assert!(moved, "a page moved neither format");
        check(b, &stream);
        if rng.chance(30) {
            b.restart();
        }
    }
    assert!(converged, "B did not converge on A");
    let (a, b) = (nodes[0].store(), nodes[1].store());
    assert_eq!(dump(a), dump(b));
    assert_eq!(a.dataset_id(), b.dataset_id());
    assert_eq!(a.lineage(), b.lineage());
    let logical = |s: &Store, seq| {
        let c = s.commit(seq).unwrap();
        (c.timestamp_ms, c.kind, c.inserted, c.deleted, c.quads)
    };
    for seq in 1..=a.head_commit().seq {
        assert_eq!(logical(a, seq), logical(b, seq), "commit {seq}");
    }
    assert_eq!(nodes[1].cut, *stream.cuts.last().unwrap());
    // B never accepted a write of its own
    assert!(
        update(
            b,
            "INSERT DATA { <http://e/x> <http://e/p> <http://e/o> }",
            &QueryOptions::default()
        )
        .is_err()
    );
    println!(
        "seed {seed}: {} records, {refused:?} refused pages",
        stream.v2.len()
    );
}

#[test]
fn three_node_ordered_restart() {
    for seed in 0..SEEDS {
        let run = std::panic::catch_unwind(|| simulate(seed));
        assert!(
            run.is_ok(),
            "seed {seed} failed; its schedule is fixed by the seed"
        );
    }
}
