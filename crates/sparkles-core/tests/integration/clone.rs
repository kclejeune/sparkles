//! Cloning a store into a new, independent database from one snapshot.

use oxrdf::NamedNode;
use sparkles_core::commit::CommitKind;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::{QueryOptions, query};
use sparkles_core::store::{CloneOptions, Store, StoreOptions};
use std::collections::BTreeSet;

const TRIG: &str = r#"@prefix ex: <http://ex.org/> .
ex:s ex:p _:x . _:x ex:q "v"@en--ltr .
GRAPH ex:g { ex:s ex:r <<( _:x ex:p 1 )>> }
GRAPH _:gb { _:x ex:in _:gb }
"#;

fn dump(s: &Store) -> Vec<String> {
    let mut buf = Vec::new();
    s.dump_nquads(&mut buf).unwrap();
    let mut lines: Vec<String> = String::from_utf8(buf)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    lines.sort();
    lines
}

fn select(s: &Store, q: &str) -> Vec<String> {
    let r = query(s.snapshot(), q, &QueryOptions::default()).unwrap();
    r.rows()
        .unwrap()
        .into_iter()
        .map(|row| {
            row.values()
                .iter()
                .flatten()
                .map(|t| t.to_string())
                .collect()
        })
        .collect()
}

fn ask(s: &Store, q: &str) -> bool {
    query(s.snapshot(), q, &QueryOptions::default())
        .unwrap()
        .boolean
}

fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap();
}

fn source(dir: &std::path::Path) -> Store {
    let s = Store::open(&dir.join("src"), StoreOptions::default()).unwrap();
    s.load(&[Source::from_bytes(
        TRIG.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    // one quad in the delta
    upd(
        &s,
        "INSERT DATA { <http://ex.org/t> <http://ex.org/p> <http://ex.org/u> }",
    );
    assert!(!s.snapshot().delta.is_empty());
    s
}

// Change the SPKX header or insert a block and reseal the trailer, so the
// regression exercises the decoder rather than the digest check.
fn edited_archive(
    original: &[u8],
    edit: impl FnOnce(&mut serde_json::Value),
    extra: &[u8],
) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let end = 12 + u32::from_be_bytes(original[8..12].try_into().unwrap()) as usize;
    let mut header = serde_json::from_slice(&original[12..end]).unwrap();
    edit(&mut header);
    let header = serde_json::to_vec(&header).unwrap();
    let mut bytes = original[..8].to_vec();
    for block in [header.as_slice(), extra] {
        if !block.is_empty() {
            bytes.extend_from_slice(&(block.len() as u32).to_be_bytes());
            bytes.extend_from_slice(block);
        }
    }
    bytes.extend_from_slice(&original[end..original.len() - 32]);
    let digest = Sha256::digest(&bytes);
    bytes.extend_from_slice(&digest);
    bytes
}

#[test]
fn archive_prefix_declarations_are_refused_under_a_tight_pool() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    let mut archive = Vec::new();
    src.export_archive(&mut archive, &Default::default())
        .unwrap();
    // A compact Thrift prefixDecl for each key. These entries would build
    // an independent prefix map even though the archive has its own header.
    let mut prefixes = Vec::new();
    for i in 0..8192 {
        prefixes.extend_from_slice(&[0x1c, 0x18, 4]);
        prefixes.extend_from_slice(format!("{i:04}").as_bytes());
        prefixes.extend_from_slice(b"\x18\x04urn:\0\0");
    }
    let wire = edited_archive(&archive, |_| {}, &prefixes);
    let dst = dir.path().join("copy");
    // Leave only one MiB above the minimum builder grant.
    let pool = sparkles_core::sparql::pool::QueryPool::new(129 << 20);
    let err = Store::import_archive_with(
        wire.as_slice(),
        &dst,
        &Default::default(),
        &Default::default(),
        Some(&pool),
        || Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("prefix declaration"), "{err}");
    assert_eq!(pool.domain_stats().work_reserved, 0);
    assert!(!dst.exists());
}

#[test]
fn archive_blank_node_frontier_cannot_roll_into_another_ordinal() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    src.create_branch("first", &Default::default()).unwrap();
    src.create_branch("second", &Default::default()).unwrap();
    let second = src.branch("second").unwrap();
    upd(&second, "INSERT DATA { <urn:existing> <urn:p> [] }");
    let boundary = 2u64 << 43;
    let existing = "SELECT ?o { <urn:existing> <urn:p> ?o }";
    assert_eq!(select(&second, existing), [format!("_:b{boundary:x}")]);
    let mut archive = Vec::new();
    second
        .export_archive(&mut archive, &Default::default())
        .unwrap();
    let dst = dir.path().join("copy");
    let import = |next: u64| {
        let wire = edited_archive(
            &archive,
            |h| {
                h["nextOrdinal"] = 3.into();
                h["nextBnode"] = next.into();
            },
            &[],
        );
        Store::import_archive(
            wire.as_slice(),
            &dst,
            &Default::default(),
            &Default::default(),
        )
    };
    let err = import(boundary - 1).unwrap_err();
    assert!(err.to_string().contains("blank node"), "{err}");
    assert!(!dst.exists());

    // Even a frontier with one safe increment left must stop at exhaustion.
    import(boundary - 2).unwrap();
    let copy = Store::open(&dst, Default::default()).unwrap();
    upd(&copy, "INSERT DATA { <urn:fresh> <urn:p> [] }");
    drop(copy);
    let copy = Store::open(&dst, Default::default()).unwrap();
    let before = dump(&copy);
    assert!(
        update(
            &copy,
            "INSERT DATA { <urn:overflow> <urn:p> [] }",
            &Default::default()
        )
        .is_err()
    );
    let mut txn = copy.write();
    let id = txn.new_bnode();
    assert!(!txn.bnode_allocated(id));
    let err = txn.commit().unwrap_err();
    assert!(err.to_string().contains("blank node"), "{err}");
    assert_eq!(dump(&copy), before);
    assert_eq!(select(&copy, existing), [format!("_:b{boundary:x}")]);
}

#[test]
fn branch_archive_validates_the_active_blank_node_frontier() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    src.create_branch("dev", &Default::default()).unwrap();
    let dev = src.branch("dev").unwrap();
    upd(&dev, "INSERT DATA { <urn:dev> <urn:p> [] }");
    let old = select(&dev, "SELECT ?o { <urn:dev> <urn:p> ?o }");
    let stored = sparkles_core::store::parse_bnode_label(old[0].strip_prefix("_:").unwrap())
        .unwrap()
        .payload();
    let ordinal = sparkles_core::branch::bnode_ordinal(stored);
    assert_ne!(ordinal, 0);
    let mut archive = Vec::new();
    dev.export_archive(&mut archive, &Default::default())
        .unwrap();
    let dst = dir.path().join("copy");
    let import =
        |bytes: &[u8]| Store::import_archive(bytes, &dst, &Default::default(), &Default::default());
    let collision = edited_archive(
        &archive,
        |h| {
            assert_eq!(h["nextBnode"], stored + 1);
            h["nextBnode"] = stored.into();
        },
        &[],
    );
    let err = import(&collision).unwrap_err();
    assert!(
        err.to_string().contains("outside archive allocation range"),
        "{err}"
    );
    assert!(!dst.exists());
    let unissued = edited_archive(&archive, |h| h["nextOrdinal"] = ordinal.into(), &[]);
    let err = import(&unissued).unwrap_err();
    assert!(
        err.to_string().contains("invalid archive metadata"),
        "{err}"
    );
    assert!(!dst.exists());
    import(&archive).unwrap();
    let copy = Store::open(&dst, Default::default()).unwrap();
    assert_eq!(dump(&dev), dump(&copy));
    upd(&copy, "INSERT DATA { <urn:fresh> <urn:p> [] }");
    let fresh = select(&copy, "SELECT ?o { <urn:fresh> <urn:p> ?o }");
    assert_eq!(select(&copy, "SELECT ?o { <urn:dev> <urn:p> ?o }"), old);
    assert_ne!(old, fresh);
    assert_eq!(fresh[0], format!("_:b{:x}", stored + 1));
}

/// A commit that no generation holds is rebuilt from the change log, and cloned as any
/// other past state.
#[test]
fn an_expired_commit_is_cloned_from_the_change_log() {
    let dir = tempfile::tempdir().unwrap();
    let src = Store::open(&dir.path().join("src"), StoreOptions::default()).unwrap();
    upd(
        &src,
        "INSERT DATA { <urn:a> <urn:p> 1 . GRAPH <urn:g> { <urn:b> <urn:p> \"two\" } }",
    );
    let cut = src.snapshot().commit;
    let expected = dump(&src);
    upd(&src, "DROP ALL ; INSERT DATA { <urn:later> <urn:p> 1 }");
    src.compact().unwrap();
    assert_eq!(
        src.reconstructable_from_log().unwrap().last().unwrap().1,
        cut
    );
    let dst = dir.path().join("copy");
    src.clone_to(
        &dst,
        &CloneOptions {
            at: Some(sparkles_core::history::At::Commit(cut)),
            ..Default::default()
        },
    )
    .unwrap();
    let copy = Store::open(&dst, StoreOptions::default()).unwrap();
    assert_eq!(dump(&copy), expected);
}

#[test]
fn archive_round_trip_keeps_the_cut_and_rejects_damaged_streams() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    src.set_prefix("example", "http://example.org/").unwrap();
    let cut = src.snapshot().commit;
    let expected = dump(&src);
    upd(&src, "INSERT DATA { <urn:later> <urn:p> 1 }");
    let mut archive = Vec::new();
    src.export_archive(
        &mut archive,
        &CloneOptions {
            at: Some(sparkles_core::history::At::Commit(cut)),
            ..Default::default()
        },
    )
    .unwrap();
    let dst = dir.path().join("archive");
    let import =
        |bytes: &[u8]| Store::import_archive(bytes, &dst, &Default::default(), &Default::default());
    assert!(
        import(b"not data")
            .unwrap_err()
            .to_string()
            .contains("missing SPKX")
    );
    assert!(
        import(b"SPKX\0\0\0\x02")
            .unwrap_err()
            .to_string()
            .contains("version 2")
    );
    for offset in [7, archive.len() - 1] {
        archive[offset] ^= 1;
        assert!(import(&archive).is_err());
        assert!(!dst.exists());
        archive[offset] ^= 1;
    }
    assert!(import(&archive[..archive.len() - 4]).is_err());
    assert!(!dst.exists());
    let pool = sparkles_core::sparql::pool::QueryPool::new(1 << 20);
    for wire in [b"SPKX\0\0\0\x01\x04\0\0\0".as_slice(), archive.as_slice()] {
        let err = Store::import_archive_with(
            wire,
            &dst,
            &Default::default(),
            &Default::default(),
            Some(&pool),
            || Ok(()),
        )
        .unwrap_err();
        assert!(
            matches!(err, sparkles_core::Error::BudgetExceeded(_)),
            "{err}"
        );
        assert_eq!(pool.granted(), 0);
        assert!(!dst.exists());
    }
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opts = CloneOptions {
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let result = Store::import_archive_with(
        archive.as_slice(),
        &dst,
        &Default::default(),
        &opts,
        None,
        || {
            assert!(!dst.exists());
            cancel.store(true, std::sync::atomic::Ordering::Release);
            Ok(())
        },
    );
    assert!(matches!(result, Err(sparkles_core::Error::Cancelled)));
    assert!(!dst.exists());
    let report = import(&archive).unwrap();
    assert_eq!(report.forked_from.id, src.dataset_id());
    assert_eq!(report.forked_from.seq, cut);
    let reopened = Store::open(&dst, Default::default()).unwrap();
    assert_eq!(reopened.prefixes(), src.prefixes());
    assert_eq!(dump(&reopened), expected);
    assert_eq!(reopened.forked_from(), Some(report.forked_from));
}

#[test]
fn a_clone_has_the_same_quads_and_blank_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    let dst_dir = dir.path().join("dst");
    let rep = src.clone_to(&dst_dir, &CloneOptions::default()).unwrap();
    assert_eq!(rep.quads, 5);
    assert_eq!(rep.source_quads, 5);
    assert_eq!(rep.graphs, 3);
    assert_eq!(rep.forked_from.id, src.dataset_id());
    assert_eq!(rep.forked_from.seq, src.head_commit().seq);

    let dst = Store::open(&dst_dir, StoreOptions::default()).unwrap();
    // identical N-Quads: same `_:b<hex>` labels, so also the same canonical form
    assert_eq!(dump(&src), dump(&dst));
    let count = "SELECT (COUNT(*) AS ?n) { { ?s ?p ?o } UNION { GRAPH ?g { ?s ?p ?o } } }";
    assert_eq!(select(&src, count), select(&dst, count));
    assert!(ask(&dst, "ASK { GRAPH ?g { ?s ?p <<( ?x ?q ?y )>> } }"));
    let snap = dst.snapshot();
    assert!(snap.delta.is_empty());
    assert_eq!(snap.generation.name, "gen-0001");
    let gens: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    assert_eq!(gens, ["gen-0001"]);
    assert!(dst.prefixes().contains_key("ex"));

    // a new lineage, forked from the source's snapshot
    assert_ne!(dst.dataset_id(), src.dataset_id());
    assert_eq!(dst.dataset_id(), rep.dataset_id);
    let head = dst.head_commit();
    assert_eq!(
        (head.seq, head.kind, head.quads),
        (0, CommitKind::Create, 5)
    );
    assert_eq!(dst.forked_from(), Some(rep.forked_from));
    assert_eq!(src.forked_from(), None);

    // blank-node labels are stable; new blank nodes never collide with copied ones
    let o = "SELECT ?o { <http://ex.org/s> <http://ex.org/p> ?o }";
    let label = select(&src, o);
    assert!(label[0].starts_with("_:b"), "{label:?}");
    assert_eq!(select(&dst, o), label);
    upd(
        &dst,
        "INSERT DATA { <http://ex.org/n> <http://ex.org/p> [] }",
    );
    let src_labels: BTreeSet<String> = dump(&src)
        .iter()
        .flat_map(|l| {
            l.split(' ')
                .filter(|w| w.starts_with("_:"))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    let new = select(&dst, "SELECT ?o { <http://ex.org/n> <http://ex.org/p> ?o }");
    assert!(!src_labels.contains(&new[0]), "{new:?} in {src_labels:?}");
    assert_eq!(dst.head_commit().seq, 1);

    // the clone is independent of the source
    assert_eq!(src.snapshot().len(), 5);
    drop(dst);
    let dst = Store::open(&dst_dir, StoreOptions::default()).unwrap();
    assert_eq!(dst.snapshot().len(), 6);
    assert_eq!(dst.forked_from(), Some(rep.forked_from));
}

#[test]
fn graphs_can_be_left_out_and_memory_stores_cloned() {
    let dir = tempfile::tempdir().unwrap();
    let src = Store::in_memory(StoreOptions::default());
    src.load(&[Source::from_bytes(
        TRIG.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let opts = CloneOptions {
        exclude_graphs: vec![NamedNode::new_unchecked("http://ex.org/g")],
        ..Default::default()
    };
    let rep = src.clone_to(&dir.path().join("dst"), &opts).unwrap();
    assert_eq!((rep.source_quads, rep.quads, rep.graphs), (4, 3, 2));
    let dst = Store::open(&dir.path().join("dst"), StoreOptions::default()).unwrap();
    assert!(!ask(&dst, "ASK { GRAPH <http://ex.org/g> { ?s ?p ?o } }"));
    assert_eq!(dst.snapshot().len(), 3);
}

#[test]
fn the_destination_must_be_absent_or_empty() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(dir.path());
    // an empty directory is fine
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    src.clone_to(&empty, &CloneOptions::default()).unwrap();
    // a non-empty one is refused and left alone
    let err = src.clone_to(&empty, &CloneOptions::default()).unwrap_err();
    assert!(err.to_string().contains("not empty"), "{err}");
    assert!(empty.join("CURRENT").exists());
    // a cancelled clone leaves nothing behind
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let big = Store::in_memory(StoreOptions::default());
    let mut t = String::new();
    for i in 0..70_000 {
        t.push_str(&format!("<urn:s{i}> <urn:p> \"{i}\" .\n"));
    }
    big.load(&[Source::from_bytes(
        t.into_bytes(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    let gone = dir.path().join("gone");
    let r = big.clone_to(
        &gone,
        &CloneOptions {
            cancel: Some(cancel),
            ..Default::default()
        },
    );
    assert!(r.is_err());
    assert!(!gone.exists());
}

#[cfg(feature = "text")]
#[test]
fn clones_keep_full_text_search() {
    use sparkles_core::text::{PredicateSet, TextConfig};
    let tmp = tempfile::tempdir().unwrap();
    let src = Store::open(&tmp.path().join("src"), StoreOptions::default()).unwrap();
    src.load(&[Source::from_bytes(
        b"<urn:a> <urn:label> \"quick brown fox\" .".to_vec(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    let cfg = TextConfig {
        predicates: PredicateSet::Only(vec!["urn:label".into()]),
        ..TextConfig::default()
    };
    src.enable_text(cfg).unwrap();
    let dst = tmp.path().join("dst");
    src.clone_to(&dst, &CloneOptions::default()).unwrap();
    let c = Store::open(&dst, StoreOptions::default()).unwrap();
    assert!(c.text_enabled());
    let q = "SELECT ?s { ?s <http://jena.apache.org/text#query> \"fox\" }";
    assert_eq!(select(&c, q), ["<urn:a>"]);
    let status = c.text_status().unwrap();
    assert_eq!(
        serde_json::to_value(status).unwrap()["config"]["predicates"],
        serde_json::to_value(src.text_status().unwrap()).unwrap()["config"]["predicates"]
    );
}

/// A clone that leaves a graph out is rebuilt with new term numbers, and an in-memory
/// clone has no files. Both answer text queries at once, without the left-out graph.
#[cfg(feature = "text")]
#[test]
fn partial_and_memory_clones_search_text_at_once() {
    use sparkles_core::text::{PredicateSet, TextConfig};
    let tmp = tempfile::tempdir().unwrap();
    let src = Store::open(&tmp.path().join("src"), StoreOptions::default()).unwrap();
    src.load(&[Source::from_bytes(
        b"<urn:a> <urn:label> \"quick brown fox\" .\n\
          <urn:b> <urn:label> \"lazy fox\" <urn:g> .\n"
            .to_vec(),
        RdfFormat::NQuads,
        None,
    )])
    .unwrap();
    src.enable_text(TextConfig {
        predicates: PredicateSet::Only(vec!["urn:label".into()]),
        ..TextConfig::default()
    })
    .unwrap();
    let opts = CloneOptions {
        exclude_graphs: vec![NamedNode::new_unchecked("urn:g")],
        ..Default::default()
    };
    let in_graphs = "SELECT ?s { GRAPH ?g { ?s <http://jena.apache.org/text#query> \"fox\" } }";
    let in_default = "SELECT ?s { ?s <http://jena.apache.org/text#query> \"fox\" }";
    let dst = tmp.path().join("dst");
    src.clone_to(&dst, &opts).unwrap();
    let c = Store::open(&dst, StoreOptions::default()).unwrap();
    assert_eq!(c.text_status().unwrap().state, "ready");
    assert_eq!(select(&c, in_default), ["<urn:a>"]);
    assert!(select(&c, in_graphs).is_empty());
    let (m, _) = src.clone_to_memory(&opts, StoreOptions::default()).unwrap();
    assert_eq!(m.text_status().unwrap().state, "ready");
    assert_eq!(select(&m, in_default), ["<urn:a>"]);
    assert!(select(&m, in_graphs).is_empty());
}

/// A source whose text index is still recovering after open keeps its configuration
/// in the clone, and the clone has its own index at once.
#[cfg(feature = "text")]
#[test]
fn a_clone_of_a_recovering_source_keeps_full_text_search() {
    use sparkles_core::text::TextConfig;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("src");
    {
        let src = Store::open(&root, StoreOptions::default()).unwrap();
        src.load(&[Source::from_bytes(
            b"<urn:a> <urn:label> \"quick brown fox\" .".to_vec(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        src.enable_text(TextConfig::default()).unwrap();
    }
    std::fs::remove_dir_all(root.join("text")).unwrap();
    let src = Store::open(&root, StoreOptions::default()).unwrap();
    let dst = tmp.path().join("dst");
    src.clone_to(&dst, &CloneOptions::default()).unwrap();
    let c = Store::open(&dst, StoreOptions::default()).unwrap();
    assert_eq!(c.text_status().unwrap().state, "ready");
    let q = "SELECT ?s { ?s <http://jena.apache.org/text#query> \"fox\" }";
    assert_eq!(select(&c, q), ["<urn:a>"]);
}

/// Cancelling a clone while it builds the full-text index leaves no clone behind.
#[cfg(feature = "text")]
#[test]
fn a_clone_cancelled_during_its_text_build_leaves_nothing() {
    use sparkles_core::text::TextConfig;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let tmp = tempfile::tempdir().unwrap();
    let src = Store::open(&tmp.path().join("src"), StoreOptions::default()).unwrap();
    src.load(&[Source::from_bytes(
        b"<urn:a> <urn:label> \"quick brown fox\" .".to_vec(),
        RdfFormat::NTriples,
        None,
    )])
    .unwrap();
    src.enable_text(TextConfig::default()).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let opts = CloneOptions {
        cancel: Some(cancel),
        progress: Some(Arc::new(move |_, msg: &str| {
            if msg == "building the full-text index" {
                flag.store(true, Ordering::SeqCst);
            }
        })),
        ..Default::default()
    };
    let dst = tmp.path().join("dst");
    let err = src.clone_to(&dst, &opts).unwrap_err();
    assert!(
        matches!(err, sparkles_core::error::Error::Cancelled),
        "{err}"
    );
    assert!(!dst.exists());
}

/// A clone that shares the source's generation reads its `meta.json` version first, so a
/// newer meta in another shape is refused as newer, not reported as damaged.
#[test]
fn a_shared_generation_with_a_newer_meta_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(
        &dir.path().join("src"),
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    s.load(&[Source::from_bytes(
        TRIG.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    assert!(s.snapshot().delta.is_empty());
    let current = std::fs::read_to_string(dir.path().join("src/CURRENT")).unwrap();
    let meta = dir
        .path()
        .join("src")
        .join(current.trim())
        .join("meta.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
    v["format_version"] = (sparkles_core::formats::INDEX.reads.last().unwrap() + 1).into();
    v.as_object_mut().unwrap().remove("created");
    std::fs::write(&meta, serde_json::to_vec(&v).unwrap()).unwrap();
    match s.clone_to(&dir.path().join("dst"), &CloneOptions::default()) {
        Err(sparkles_core::error::Error::Unsupported(_)) => {}
        other => panic!("{:?}", other.map(|_| ())),
    }
}
