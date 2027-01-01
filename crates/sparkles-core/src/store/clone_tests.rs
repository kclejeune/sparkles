//! Clones by shared files, in memory, and of some graphs only.

use super::*;
use crate::access::GraphRule;
use crate::history::Hold;
use crate::io::{RdfFormat, Source};
use crate::sparql::QueryOptions;
use crate::sparql::update::update;
use parking_lot::Mutex;
use std::sync::atomic::AtomicBool;

const TRIG: &str = r#"@prefix ex: <http://ex.org/> .
ex:s ex:p _:x . _:x ex:q "v"@en--ltr .
GRAPH ex:g { ex:s ex:r <<( _:x ex:p 1 )>> }
GRAPH ex:h { ex:s ex:r 2 . ex:t ex:r 3 }
GRAPH _:gb { _:x ex:in _:gb }
GRAPH <urn:x-sparkles:inferred> { ex:s a ex:C }
"#;

fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap();
}

fn load(s: &Store, trig: &str) {
    s.load_base(&[Source::from_bytes(
        trig.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
}

fn dump(s: &Store) -> Vec<String> {
    let mut out = Vec::new();
    s.dump_nquads(&mut out).unwrap();
    let mut v: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    v.sort();
    v
}

fn objects(s: &Store, subject: &str) -> Vec<String> {
    let q = format!("SELECT ?o {{ <{subject}> <urn:p> ?o }}");
    let r = crate::sparql::query(s.snapshot(), &q, &QueryOptions::default()).unwrap();
    r.test_application_rows()
        .into_iter()
        .map(|row| row.into_iter().flatten().map(|t| t.to_string()).collect())
        .collect()
}

fn gens(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("gen-"))
        .collect();
    v.sort();
    v
}

/// A persistent source whose quads are all in its base generation.
fn source(root: &Path, options: fn() -> StoreOptions) -> Store {
    let s = Store::open(root, options()).unwrap();
    load(&s, TRIG);
    s.set_prefix("ex", "http://ex.org/").unwrap();
    assert!(s.snapshot().delta.is_empty());
    s
}

fn checked(dir: &Path) -> Store {
    let report = crate::check::check(dir, &crate::check::CheckOptions { quick: false }).unwrap();
    assert_eq!(report.errors, 0, "{report:?}");
    Store::open(dir, StoreOptions::default()).unwrap()
}

#[cfg(unix)]
fn inode(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(p).unwrap().ino()
}

/// Shared files and a rebuild give the same database; links share inodes, copies do
/// not.
#[test]
fn shared_files_match_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), crate::store::flat_options);
    std::fs::write(dir.path().join("src/.migrate-checked"), b"remove-old").unwrap();
    let want = dump(&src);
    let mut seen = Vec::new();
    for mode in [CloneMode::Rebuild, CloneMode::Auto, CloneMode::Link] {
        let out = dir.path().join(mode.name());
        let o = CloneOptions {
            mode,
            ..Default::default()
        };
        let rep = src.clone_to(&out, &o).unwrap();
        assert!(!out.join(".migrate-checked").exists());
        assert_eq!((rep.quads, rep.source_quads), (7, 7));
        assert_eq!(rep.graphs, 5, "{mode:?}");
        assert!(rep.bytes > 0);
        match mode {
            CloneMode::Rebuild => {
                assert_eq!(rep.method, CloneMethod::Rebuild);
                assert_eq!(rep.rebuild_reason, Some("a rebuild was asked for"));
            }
            CloneMode::Auto => {
                assert!(
                    matches!(rep.method, CloneMethod::Copy | CloneMethod::Reflink),
                    "{:?}",
                    rep.method
                );
                assert_eq!(rep.rebuild_reason, None);
            }
            CloneMode::Link => assert_eq!(rep.method, CloneMethod::Link),
        }
        let c = checked(&out);
        assert_eq!(dump(&c), want, "{mode:?}");
        assert_eq!(gens(&out), ["gen-0001"]);
        assert!(out.join("gen-0001/stats.bin").is_file());
        assert_eq!(
            crate::commit::read_dataset_versions(&out)
                .unwrap()
                .unwrap()
                .minimum_reader,
            crate::builder::binary::READER
        );
        c.snapshot().generation.stats.verify_sets().unwrap();
        assert_eq!(c.head_commit().seq, 0);
        assert_eq!(c.head_commit().quads, 7);
        assert_eq!(c.forked_from(), Some(rep.forked_from));
        assert_eq!(c.prefixes().get("ex").unwrap(), "http://ex.org/");
        #[cfg(unix)]
        {
            let a = src
                .root()
                .unwrap()
                .join(&src.snapshot().generation.name)
                .join("spo.dat");
            let b = out.join("gen-0001/spo.dat");
            assert_eq!(inode(&a) == inode(&b), mode == CloneMode::Link);
            // the clone's own files are never shared
            for f in ["meta.json", "commit.json", "wal.log"] {
                let a = a.with_file_name(f);
                assert_ne!(inode(&a), inode(&b.with_file_name(f)), "{f}");
            }
        }
        seen.push(c);
    }
    // the source's generation is not leased any more
    let h = src.history();
    assert!(h.generations.iter().all(|g| g.held_by == [Hold::Head]));
}

/// Writes, compactions and the removal of either side never reach the other.
fn clones_by_link_are_independent(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let src = source(&root, options);
    let want = dump(&src);
    let out = dir.path().join("dst");
    let o = CloneOptions {
        mode: CloneMode::Link,
        ..Default::default()
    };
    src.clone_to(&out, &o).unwrap();
    let c = Store::open(&out, options()).unwrap();
    upd(
        &c,
        "INSERT DATA { <urn:a> <urn:p> 1 } ; \
         DELETE DATA { GRAPH <http://ex.org/h> { <http://ex.org/t> <http://ex.org/r> 3 } }",
    );
    c.compact().unwrap();
    upd(&src, "INSERT DATA { <urn:b> <urn:p> 2 }");
    src.compact().unwrap();
    assert_eq!(objects(&src, "urn:a"), Vec::<String>::new());
    assert_eq!(objects(&c, "urn:b"), Vec::<String>::new());
    assert_eq!(objects(&c, "urn:a").len(), 1);
    assert_eq!(dump(&src).len(), want.len() + 1);
    assert_eq!(dump(&c).len(), want.len());
    // the source's directory goes away entirely: the clone opens and reads as before
    let cd = dump(&c);
    drop(src);
    std::fs::remove_dir_all(&root).unwrap();
    drop(c);
    let c = checked(&out);
    assert_eq!(dump(&c), cd);
}

crate::store::for_each_layout!(clones_by_link_are_independent);

/// A bulk commit switches the source's generation while the clone copies the old one:
/// the lease keeps it (shown as `clone:<label>`), the clone holds exactly the captured
/// state, and the old generation is collected once the clone is done.
fn a_generation_switch_during_the_copy(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    // every load is a bulk commit, which switches generations
    let src = Store::open(
        &root,
        StoreOptions {
            bulk_threshold: 2,
            ..options()
        },
    )
    .unwrap();
    load(&src, TRIG);
    let want = dump(&src);
    let before = src.snapshot().generation.name.clone();
    let held = Arc::new(Mutex::new(Vec::new()));
    let h2 = held.clone();
    src.set_failpoint(
        "clone-captured",
        Some(Arc::new(move |s: &Store| {
            let nt: String = (0..20)
                .map(|i| format!("<urn:x{i}> <urn:p> {i} .\n"))
                .collect();
            load(s, &nt);
            let h = s.history();
            let g = h.generations.iter().find(|g| g.name == before).unwrap();
            *h2.lock() = g.held_by.iter().map(|x| x.to_string()).collect();
        })),
    );
    let out = dir.path().join("dst");
    let o = CloneOptions {
        label: "sandbox".into(),
        ..Default::default()
    };
    let rep = src.clone_to(&out, &o).unwrap();
    src.set_failpoint("clone-captured", None);
    assert_ne!(rep.method, CloneMethod::Rebuild);
    assert_eq!(*held.lock(), ["clone:sandbox"]);
    assert_eq!(dump(&checked(&out)), want);
    assert_eq!(dump(&src).len(), want.len() + 20);
    // the lease is gone, and with it the old generation
    assert_eq!(gens(&root).len(), 1);
    assert_ne!(gens(&root)[0], rep.generation);

    // a compaction (C13) during the copy, likewise
    let want = dump(&src);
    src.set_failpoint(
        "clone-captured",
        Some(Arc::new(|s: &Store| {
            upd(s, "INSERT DATA { <urn:late> <urn:p> 1 }");
            s.compact().unwrap();
        })),
    );
    let out = dir.path().join("dst2");
    let rep = src.clone_to(&out, &CloneOptions::default()).unwrap();
    src.set_failpoint("clone-captured", None);
    assert_ne!(rep.method, CloneMethod::Rebuild);
    assert_eq!(dump(&checked(&out)), want);
    assert_eq!(dump(&src).len(), want.len() + 1);
    assert_eq!(gens(&root).len(), 1);
    assert_ne!(gens(&root)[0], rep.generation);
}

crate::store::for_each_layout!(a_generation_switch_during_the_copy);

/// Copies the control keyspace as `values` records of 1 MiB, whatever the source holds.
fn control_copy(values: usize) -> ControlCopy {
    Arc::new(move |capture: &ControlCapture<'_>| {
        let value: Arc<[u8]> = vec![b'x'; 1 << 20].into();
        let entries = (0..values)
            .map(|i| {
                (
                    format!("jobs/test/{i:04}").into_bytes().into(),
                    value.clone(),
                )
            })
            .collect();
        let state = ControlState::from_entries(capture.state.seq, entries, capture.check)?;
        Ok((state, ClonedJobs::default()))
    })
}

/// The records name graphs of the head, so no graph may be left out, and an archive has
/// no place for them.
#[test]
fn control_copies_need_every_graph() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), crate::store::flat_options);
    src.enable_control().unwrap();
    let out = dir.path().join("dst");
    let o = CloneOptions {
        control: Some(control_copy(1)),
        exclude_graphs: vec![NamedNode::new_unchecked("urn:x-sparkles:inferred")],
        ..Default::default()
    };
    assert!(matches!(src.clone_to(&out, &o), Err(Error::Invalid(_))));
    let memory = src.clone_to_memory(&o, StoreOptions::default());
    assert!(matches!(memory.err(), Some(Error::Invalid(_))));

    let mut wire = Vec::new();
    src.export_archive(&mut wire, &Default::default()).unwrap();
    let o = CloneOptions {
        control: Some(control_copy(1)),
        ..Default::default()
    };
    let imported = Store::import_archive(&wire[..], &out, &Default::default(), &o);
    assert!(matches!(imported, Err(Error::Invalid(_))));
    assert!(!out.exists());
    src.clone_to(&out, &o).unwrap();
}

/// A cancellation or a deadline that comes once the records are rewritten leaves nothing.
#[test]
fn a_clone_stopped_after_its_control_copy_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), crate::store::flat_options);
    src.enable_control().unwrap();
    let out = dir.path().join("dst");
    let cancel = Arc::new(AtomicBool::new(false));
    let o = CloneOptions {
        control: Some(control_copy(1)),
        cancel: Some(cancel.clone()),
        ..Default::default()
    };
    let stop = cancel.clone();
    src.set_failpoint(
        "clone-control-copied",
        Some(Arc::new(move |_| stop.store(true, Ordering::SeqCst))),
    );
    assert!(matches!(src.clone_to(&out, &o), Err(Error::Cancelled)));
    assert!(!out.exists());
    cancel.store(false, Ordering::SeqCst);
    let memory = src.clone_to_memory(&o, StoreOptions::default());
    assert!(matches!(memory.err(), Some(Error::Cancelled)));
    src.set_failpoint("clone-control-copied", None);
    cancel.store(false, Ordering::SeqCst);
    src.clone_to(&out, &o).unwrap();
}

/// The checkpoint of the copied records leaves the free space that must stay free.
#[test]
fn a_control_copy_keeps_the_free_space_reserve() {
    const RESERVE: u64 = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), || StoreOptions {
        min_free_disk_bytes: Some(RESERVE),
        ..crate::store::flat_options()
    });
    src.enable_control().unwrap();
    let disk = dir.path().join("disk");
    std::fs::create_dir(&disk).unwrap();
    let _disk = crate::disk::fake::install(&disk, RESERVE + (32 << 20));
    let clone = |name: &str, values| {
        let o = CloneOptions {
            control: Some(control_copy(values)),
            ..Default::default()
        };
        src.clone_to(&disk.join(name), &o)
    };
    clone("small", 1).unwrap();
    let e = clone("large", 40).unwrap_err();
    assert!(matches!(e, Error::StorageFull(_)), "{e}");
    assert!(!disk.join("large").exists());
}

/// Blank nodes made and deleted again since the base was built are never handed out
/// again by the clone.
fn the_blank_node_counter_survives_shared_files(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), options);
    upd(&src, "INSERT DATA { <urn:n> <urn:p> [] }");
    let gone = objects(&src, "urn:n");
    upd(&src, "DELETE WHERE { <urn:n> <urn:p> ?o }");
    assert!(src.snapshot().delta.is_empty());
    let out = dir.path().join("dst");
    let rep = src.clone_to(&out, &CloneOptions::default()).unwrap();
    assert_ne!(rep.method, CloneMethod::Rebuild);
    let c = Store::open(&out, options()).unwrap();
    upd(&c, "INSERT DATA { <urn:m> <urn:p> [] }");
    let new = objects(&c, "urn:m");
    assert_eq!(new.len(), 1);
    assert_ne!(new, gone);
}

crate::store::for_each_layout!(the_blank_node_counter_survives_shared_files);

/// A clone with changes in the delta, of a past state, or of some graphs is rebuilt,
/// and says why.
fn rebuilds_say_why(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), options);
    let some = CloneOptions {
        graphs: Some(Graphs::Only(GraphRule::new(["http://ex.org/g"], &[]))),
        ..Default::default()
    };
    let rep = src.clone_to(&dir.path().join("a"), &some).unwrap();
    assert_eq!(rep.method, CloneMethod::Rebuild);
    assert_eq!(rep.rebuild_reason, Some("some graphs are left out"));
    // an excluded graph without quads keeps the fast path
    let none = CloneOptions {
        exclude_graphs: vec![NamedNode::new_unchecked("urn:nothing")],
        ..Default::default()
    };
    let rep = src.clone_to(&dir.path().join("b"), &none).unwrap();
    assert_ne!(rep.method, CloneMethod::Rebuild);
    upd(&src, "INSERT DATA { <urn:a> <urn:p> 1 }");
    let rep = src
        .clone_to(&dir.path().join("c"), &CloneOptions::default())
        .unwrap();
    assert_eq!(
        rep.rebuild_reason,
        Some("the source has changes since its last compaction")
    );
    let past = CloneOptions {
        at: Some(crate::history::At::Commit(1)),
        ..Default::default()
    };
    let rep = src.clone_to(&dir.path().join("d"), &past).unwrap();
    assert_eq!(rep.rebuild_reason, Some("a past state is cloned"));
    assert_eq!(rep.quads, 7);
}

crate::store::for_each_layout!(rebuilds_say_why);

/// Graph selections: the default graph, IRIs and patterns; patterns never match the
/// inferred graph, and blank-node graphs are never selected.
fn partial_clones_copy_the_selected_graphs(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), options);
    let inferred = "urn:x-sparkles:inferred";
    let cases: [(&[&str], u64, u64); 5] = [
        (&["default"], 2, 1),
        (&["http://ex.org/g", "http://ex.org/h"], 3, 2),
        (&["http://ex.org/*"], 3, 2),
        (&["*"], 3, 2),
        (&["default", inferred], 3, 2),
    ];
    for (i, (names, quads, graphs)) in cases.into_iter().enumerate() {
        let out = dir.path().join(format!("c{i}"));
        let o = CloneOptions {
            graphs: Some(Graphs::Only(GraphRule::new(names, &[inferred]))),
            ..Default::default()
        };
        let rep = src.clone_to(&out, &o).unwrap();
        assert_eq!((rep.quads, rep.graphs), (quads, graphs), "{names:?}");
        let c = checked(&out);
        assert_eq!(c.snapshot().len(), quads);
        // every copied quad is the source's, with its blank-node labels
        let all = dump(&src);
        assert!(dump(&c).iter().all(|l| all.contains(l)), "{names:?}");
    }
    // exclusions apply on top of a selection
    let o = CloneOptions {
        graphs: Some(Graphs::Only(GraphRule::new(["*", "default"], &[]))),
        exclude_graphs: vec![NamedNode::new_unchecked("http://ex.org/h")],
        ..Default::default()
    };
    let rep = src.clone_to(&dir.path().join("x"), &o).unwrap();
    assert_eq!((rep.quads, rep.graphs), (4, 3));
}

crate::store::for_each_layout!(partial_clones_copy_the_selected_graphs);

/// In-memory clones of a persistent store (by shared files) and of an in-memory one
/// (rebuilt): the same data and blank nodes, independent of the source.
fn in_memory_clones(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), options);
    let want = dump(&src);
    let (m, rep) = src
        .clone_to_memory(&CloneOptions::default(), options())
        .unwrap();
    assert_ne!(rep.method, CloneMethod::Rebuild);
    assert!(m.root().is_none());
    assert_eq!(dump(&m), want);
    assert_eq!(m.forked_from(), Some(rep.forked_from));
    assert_eq!(m.dataset_id(), rep.dataset_id);
    assert_eq!(m.head_commit().seq, 0);
    assert_eq!(m.prefixes().get("ex").unwrap(), "http://ex.org/");
    upd(&m, "INSERT DATA { <urn:n> <urn:p> [] }");
    assert_eq!(objects(&src, "urn:n"), Vec::<String>::new());
    let label = objects(&m, "urn:n");
    assert!(
        want.iter()
            .flat_map(|l| l.split(' '))
            .all(|w| w != label[0]),
        "{label:?}"
    );
    // and once more from the in-memory clone, which is rebuilt
    let (m2, rep) = m
        .clone_to_memory(&CloneOptions::default(), options())
        .unwrap();
    assert_eq!(rep.method, CloneMethod::Rebuild);
    assert_eq!(rep.rebuild_reason, Some("the source is in memory"));
    assert_eq!(dump(&m2), dump(&m));
    // an in-memory clone stays within its limit
    let small = StoreOptions {
        max_memory_bytes: Some(1024),
        ..options()
    };
    let e = src
        .clone_to_memory(&CloneOptions::default(), small)
        .err()
        .unwrap();
    assert!(matches!(e, Error::StorageFull(_)), "{e}");
}

crate::store::for_each_layout!(in_memory_clones);

/// Both kinds of clone take the validation and stored query files that were current with
/// the snapshot. A memory clone that needs validation refuses writes until a dataset adopts
/// it.
#[test]
fn clones_take_the_settings_of_the_captured_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let src = source(&root, crate::store::flat_options);
    let config = crate::guard::config::CONFIG_FILE;
    let first: [(&str, &[u8]); 2] = [
        (config, br#"{"mode":"reject"}"#),
        (crate::stored::FILE, br#"{"format":1,"queries":{}}"#),
    ];
    for (file, bytes) in first {
        std::fs::write(root.join(file), bytes).unwrap();
    }
    let change = root.clone();
    src.set_failpoint(
        "clone-captured",
        Some(Arc::new(move |_| {
            std::fs::write(change.join(config), br#"{"mode":"off"}"#).unwrap();
            let _ = std::fs::remove_file(change.join(crate::stored::FILE));
        })),
    );
    let (m, _) = src
        .clone_to_memory(&CloneOptions::default(), StoreOptions::default())
        .unwrap();
    assert!(m.guard_required());
    let e = update(
        &m,
        "INSERT DATA { <urn:n> <urn:p> 1 }",
        &QueryOptions::default(),
    );
    assert!(matches!(e, Err(Error::GuardMissing(_))));
    let taken = m.take_cloned_settings();
    let taken: Vec<(&str, &[u8])> = taken.iter().map(|(f, b)| (f.as_str(), &b[..])).collect();
    assert_eq!(taken, first);
    assert!(m.take_cloned_settings().is_empty(), "adopted once");

    for (file, bytes) in first {
        std::fs::write(root.join(file), bytes).unwrap();
    }
    let out = dir.path().join("dst");
    src.clone_to(&out, &CloneOptions::default()).unwrap();
    src.set_failpoint("clone-captured", None);
    for (file, bytes) in first {
        assert_eq!(std::fs::read(out.join(file)).unwrap(), bytes, "{file}");
    }

    // validation that is off asks for no guard
    std::fs::write(root.join(config), br#"{"mode":"off"}"#).unwrap();
    let (m, _) = src
        .clone_to_memory(&CloneOptions::default(), StoreOptions::default())
        .unwrap();
    assert!(!m.guard_required());
    upd(&m, "INSERT DATA { <urn:n> <urn:p> 1 }");
}

/// A store that refuses writes for want of a guard passes that on, also from one clone to
/// the next while no dataset has adopted them.
#[test]
fn a_missing_guard_passes_through_memory_clones() {
    let src = Store::in_memory(StoreOptions::default());
    src.seed_cloned_settings(vec![(
        crate::stored::FILE.into(),
        br#"{"format":1,"queries":{}}"#.to_vec(),
    )])
    .unwrap();
    src.set_guard_required(true);
    src.set_guard_missing_reason(Some("no validator".into()));
    let copy = |s: &Store| s.clone_to_memory(&Default::default(), Default::default());
    let (first, _) = copy(&src).unwrap();
    let (second, _) = copy(&first).unwrap();
    for clone in [first, second] {
        assert!(clone.guard_required());
        assert_eq!(clone.guard_missing_reason().unwrap(), "no validator");
        assert_eq!(clone.take_cloned_settings().len(), 1);
    }
}

/// An archive takes every settings file from the capture, so a change made while the quads
/// are written is not in it.
#[test]
fn an_archive_takes_the_settings_of_the_captured_state() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let src = Store::open(&root, StoreOptions::default()).unwrap();
    upd(&src, "INSERT DATA { <urn:s> <urn:p> 1 }");
    let files: [(&str, &[u8]); 3] = [
        (
            crate::guard::config::CONFIG_FILE,
            br#"{"mode":"off","note":1}"#,
        ),
        (crate::stored::FILE, br#"{"format":1,"queries":{}}"#),
        ("gate.json", b"{}"),
    ];
    for (file, bytes) in files {
        std::fs::write(root.join(file), bytes).unwrap();
    }
    let change = root.clone();
    src.set_failpoint(
        "clone-captured",
        Some(Arc::new(move |_| {
            for (file, _) in files {
                std::fs::write(change.join(file), "changed").unwrap();
            }
        })),
    );
    let mut wire = Vec::new();
    src.export_archive(&mut wire, &Default::default()).unwrap();
    src.set_failpoint("clone-captured", None);
    let out = dir.path().join("dst");
    Store::import_archive(&wire[..], &out, &Default::default(), &Default::default()).unwrap();
    for (file, bytes) in files {
        assert_eq!(std::fs::read(out.join(file)).unwrap(), bytes, "{file}");
    }
}

/// The same holds for the indexes of an in-memory store, which have no files.
#[test]
fn an_archive_takes_the_index_settings_of_a_captured_memory_store() {
    let src = Store::in_memory(StoreOptions::default());
    upd(&src, "INSERT DATA { <urn:s> <urn:p> 1 }");
    let vector = br#"{"predicate":"urn:v","dimension":2}"#;
    src.create_vector_index("v", serde_json::from_slice(vector).unwrap())
        .unwrap();
    #[cfg(feature = "text")]
    src.enable_text(Default::default()).unwrap();
    #[cfg(feature = "geo")]
    src.enable_geo(Default::default()).unwrap();
    let expected = src.index_config_files().unwrap();
    let indexes = 1 + cfg!(feature = "text") as usize + cfg!(feature = "geo") as usize;
    assert_eq!(expected.len(), indexes);
    src.set_failpoint(
        "clone-captured",
        Some(Arc::new(|s: &Store| {
            s.drop_vector_index("v").unwrap();
            #[cfg(feature = "text")]
            s.disable_text().unwrap();
            #[cfg(feature = "geo")]
            s.disable_geo().unwrap();
        })),
    );
    let mut wire = Vec::new();
    src.export_archive(&mut wire, &Default::default()).unwrap();
    src.set_failpoint("clone-captured", None);
    assert!(src.index_config_files().unwrap().is_empty());
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("dst");
    // Check the verifier's open directly, even on systems that allow renaming
    // the directory while an index builder still holds its files.
    let parent = dir.path().to_owned();
    let indexes: Vec<_> = expected.iter().map(|(file, _)| *file).collect();
    crate::store::lock_tests::set_after_open(move || {
        let mut children = std::fs::read_dir(parent).unwrap();
        let staged = children.next().unwrap().unwrap().path();
        assert!(staged.join("CURRENT").is_file());
        for file in indexes {
            assert!(!staged.join(file).try_exists().unwrap(), "{file}");
        }
    });
    Store::import_archive(&wire[..], &out, &Default::default(), &Default::default()).unwrap();
    for (file, bytes) in expected {
        assert_eq!(std::fs::read(out.join(file)).unwrap(), bytes, "{file}");
    }
}

/// No kind of clone follows a link, or reads more than an archive block can hold.
#[cfg(unix)]
#[test]
fn a_clone_reads_only_bounded_regular_settings_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let src = source(&root, crate::store::flat_options);
    let queries = root.join(crate::stored::FILE);
    let refused = |what: &str| {
        let errors = [
            src.export_archive(std::io::sink(), &Default::default())
                .err(),
            src.clone_to(&dir.path().join("dst"), &Default::default())
                .err(),
            src.clone_to_memory(&Default::default(), Default::default())
                .err(),
        ];
        for e in errors {
            let e = e.expect(what).to_string();
            assert!(e.contains(what) && e.contains(crate::stored::FILE), "{e}");
        }
    };
    let outside = dir.path().join("outside.json");
    std::fs::write(&outside, br#"{"format":1,"queries":{}}"#).unwrap();
    std::os::unix::fs::symlink(&outside, &queries).unwrap();
    refused("not a regular file");
    std::fs::remove_file(&queries).unwrap();
    // sparse, so that it takes no space
    let large = std::fs::File::create(&queries).unwrap();
    large.set_len((64 << 20) + 1).unwrap();
    refused("size limit");
}

/// The clone ceiling of `dashboards.json` is the constant that its writer keeps to.
#[test]
fn a_clone_copies_dashboards_up_to_the_settings_limit() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("src");
    let src = Store::open(&root, StoreOptions::default()).unwrap();
    let limit = crate::formats::MAX_SETTINGS_BYTES;
    let file = std::fs::File::create(root.join("dashboards.json")).unwrap();
    file.set_len(limit).unwrap();
    let out = dir.path().join("largest");
    src.clone_to(&out, &CloneOptions::default()).unwrap();
    let copied = std::fs::metadata(out.join("dashboards.json")).unwrap();
    assert_eq!(copied.len(), limit);
    file.set_len(limit + 1).unwrap();
    let out = dir.path().join("larger");
    let e = src.clone_to(&out, &CloneOptions::default()).unwrap_err();
    assert!(e.to_string().contains("size limit"), "{e}");
    assert!(!out.exists());
}

fn a_cancelled_file_clone_leaves_nothing(options: fn() -> StoreOptions) {
    let dir = tempfile::tempdir().unwrap();
    let src = source(&dir.path().join("src"), options);
    let out = dir.path().join("dst");
    let o = CloneOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(src.clone_to(&out, &o), Err(Error::Cancelled)));
    assert!(!out.exists());
    assert!(
        src.history()
            .generations
            .iter()
            .all(|g| g.held_by == [Hold::Head])
    );
}

crate::store::for_each_layout!(a_cancelled_file_clone_leaves_nothing);

/// A clone's root commit is no earlier than the commit it copies, and it takes its time
/// from the store's clock: a clock behind the copied commit cannot give the clone a
/// state that precedes the copied writes (spec C27 §4.3).
#[test]
fn clone_roots_never_precede_the_copied_commit() {
    // 2100-01-01: later than any wall clock this test runs under
    const LATE: i64 = 4_102_444_800_000;
    let dir = tempfile::tempdir().unwrap();
    let src = Store::open(&dir.path().join("src"), StoreOptions::default()).unwrap();
    src.set_clock(Arc::new(|| LATE));
    upd(&src, "INSERT DATA { <urn:s> <urn:p> 1 }");
    let copied = src.head_commit();
    assert_eq!(copied.timestamp_ms, LATE);
    // the clock runs back behind the copied commit
    src.set_clock(Arc::new(|| 1_000));
    let out = dir.path().join("clone");
    src.clone_to(&out, &CloneOptions::default()).unwrap();
    let c = Store::open(&out, StoreOptions::default()).unwrap();
    assert_eq!(c.head_commit().timestamp_ms, LATE);
    let (m, _) = src
        .clone_to_memory(&CloneOptions::default(), StoreOptions::default())
        .unwrap();
    assert_eq!(m.head_commit().timestamp_ms, LATE);
    // a past state's clone is bounded by the commit it copies, not by the later head
    src.set_clock(Arc::new(|| LATE + 10_000));
    upd(&src, "INSERT DATA { <urn:s> <urn:p> 2 }");
    assert_eq!(src.head_commit().timestamp_ms, LATE + 10_000);
    src.set_clock(Arc::new(|| 1_000));
    let at = CloneOptions {
        at: Some(crate::history::At::Commit(copied.seq)),
        ..Default::default()
    };
    let (m, _) = src.clone_to_memory(&at, StoreOptions::default()).unwrap();
    assert_eq!(m.head_commit().timestamp_ms, LATE);
    // a clock ahead of the copied commit is the root's time
    src.set_clock(Arc::new(|| LATE + 5_000));
    let (m, _) = src.clone_to_memory(&at, StoreOptions::default()).unwrap();
    assert_eq!(m.head_commit().timestamp_ms, LATE + 5_000);
}

#[test]
fn format6_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    let store = source(&root, crate::store::flat_options);
    assert_eq!(store.snapshot().generation.meta.format_version, 5);
    upd(
        &store,
        &format!(
            "INSERT DATA {{ <urn:x> <urn:p> <urn:y> . <urn:y> <urn:p> <urn:z> . <urn:x> <urn:p> <urn:z> . <urn:r> <{}> <<( <urn:x> <urn:p> <urn:y> )>> }}",
            crate::reifiers::RDF_REIFIES
        ),
    );
    store
        .compact_with(&crate::store::CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    upd(&store, "INSERT DATA { <urn:x2> <urn:other> \"new\" }");
    let expected = dump(&store);
    let result = store
        .compact_with(&crate::store::CompactOptions {
            format6: true,
            partial: Some(crate::store::PartialMode::Always),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(result.mode, "partial");
    let snap = store.snapshot();
    assert_eq!(snap.generation.meta.format_version, 6);
    let d = snap.generation.meta.directory.as_ref().unwrap();
    assert!(d.reifiers_file.is_some());
    assert_eq!(dump(&store), expected);
    assert_eq!(objects(&store, "urn:x").len(), 2);
    let q = "SELECT * WHERE { ?x <urn:p> ?y . ?y <urn:p> ?z . ?x <urn:p> ?z }";
    let result = crate::sparql::query(store.snapshot(), q, &QueryOptions::default()).unwrap();
    assert_eq!(result.test_application_rows().len(), 1);
    assert!(store.add_numeric_column().is_err());
    assert_eq!(
        store.commit_next_bnode(snap.commit).unwrap(),
        snap.generation.meta.next_bnode
    );
    let copy = temp.path().join("copy");
    store.clone_to(&copy, &CloneOptions::default()).unwrap();
    let backup = temp.path().join("backup");
    store
        .backup_capture("format6")
        .unwrap()
        .write_to(&backup)
        .unwrap();
    drop(snap);
    drop(store);
    for dir in [root, copy, backup] {
        let reopened = checked(&dir);
        assert_eq!(dump(&reopened), expected);
        assert_eq!(reopened.snapshot().generation.meta.format_version, 6);
        assert!(
            crate::commit::read_dataset_versions(&dir)
                .unwrap()
                .unwrap()
                .minimum_reader
                >= crate::builder::binary::READER
        );
    }
}

#[test]
fn format6_refusals() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    let store = source(&root, crate::store::flat_options);
    store
        .compact_with(&crate::store::CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    let dir = root.join(&store.snapshot().generation.name);
    let path = dir.join("meta.json");
    let bytes = std::fs::read_to_string(&path).unwrap();
    let parse = |s: &str| crate::builder::parse_index_meta(s.as_bytes(), "test", None);
    assert!(parse(&bytes.replacen('{', r#"{"extension":{"ok":1},"#, 1)).is_ok());
    for member in [
        r#""extension":{"x":1,"\u0078":2}"#,
        r#""format_version":6"#,
        r#""quads":0"#,
    ] {
        assert!(parse(&bytes.replacen('{', &format!("{{{member},"), 1)).is_err());
    }
    let mut value: serde_json::Value = serde_json::from_str(&bytes).unwrap();
    value["partitions"][0]["owner"]["extra"] = true.into();
    assert!(parse(&value.to_string()).is_err());
    std::fs::write(&path, br#"{"format_version":777}"#).unwrap();
    assert!(matches!(
        crate::builder::read_index_meta(&dir, None),
        Err(crate::Error::Unsupported(_))
    ));
    assert!(store.backup_capture("bad").is_err());
    assert!(
        store
            .clone_to(&temp.path().join("clone"), &CloneOptions::default())
            .is_err()
    );
    std::fs::write(&path, &bytes).unwrap();
    let files = store.snapshot().generation.meta.directory.clone().unwrap();
    for (name, _) in files.files() {
        let p = dir.join(&name);
        let saved = dir.join("held");
        std::fs::rename(&p, &saved).unwrap();
        assert!(store.backup_capture("missing").is_err(), "{name}");
        assert!(
            store
                .clone_to(&temp.path().join("clone"), &CloneOptions::default())
                .is_err(),
            "{name}"
        );
        if matches!(name.as_str(), "stats.json" | "stats.bin" | "patterns.bin") {
            let sealed = crate::store::Generation::open_sealed(&dir, "fixture");
            assert_eq!(sealed.is_ok(), name == "patterns.bin");
        }
        std::fs::rename(&saved, &p).unwrap();
    }
}

#[test]
fn format6_numeric_fallback() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("db");
    let store = source(&root, crate::store::flat_options);
    upd(
        &store,
        r#"INSERT DATA { <urn:n> <urn:value> "0049"^^<http://www.w3.org/2001/XMLSchema#int> }"#,
    );
    store
        .compact_with(&crate::store::CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    let snap = store.snapshot();
    let dir = root.join(&snap.generation.name);
    let vocab = crate::vocab::Vocab::open_codec(&dir, false).unwrap();
    assert!(vocab.numeric().is_some());
    let d = snap.generation.meta.directory.as_ref().unwrap();
    let num = d
        .files()
        .into_iter()
        .find(|(n, _)| n.ends_with(".num"))
        .unwrap()
        .0;
    drop(vocab);
    drop(snap);
    drop(store);
    let path = dir.join(num);
    let mut raw = std::fs::read(&path).unwrap();
    raw[..8].copy_from_slice(b"SPKVNUM9");
    std::fs::write(path, raw).unwrap();
    let opened = Store::open(&root, crate::store::flat_options()).unwrap();
    assert!(opened.snapshot().generation.vocab.numeric().is_none());
    let q = "SELECT ?v WHERE { <urn:n> <urn:value> ?v FILTER(?v = 49) }";
    let result = crate::sparql::query(opened.snapshot(), q, &QueryOptions::default()).unwrap();
    assert_eq!(result.test_application_rows().len(), 1);
    assert!(opened.backup_capture("bad").is_err());
    assert!(
        opened
            .clone_to(
                &temp.path().join("copy"),
                &CloneOptions {
                    mode: CloneMode::Rebuild,
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert!(crate::vocab::add_numeric_column(&dir).is_err());
}

#[test]
fn format6_empty_and_fsst() {
    for empty in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let opts = StoreOptions {
            build: crate::builder::BuildOptions {
                vocab_codec: Some(crate::builder::VocabCodec::Fsst),
                ..crate::store::flat_options().build
            },
            ..crate::store::flat_options()
        };
        let store = Store::open(temp.path(), opts).unwrap();
        if !empty {
            load(&store, TRIG);
        }
        let expected = dump(&store);
        store
            .compact_with(&crate::store::CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        let snap = store.snapshot();
        let d = snap.generation.meta.directory.as_ref().unwrap();
        assert_eq!(d.partitions.is_empty(), empty);
        assert_eq!(d.shift == 0, empty);
        assert!(d.partitions.iter().all(|p| p.fsst.is_some()));
        drop(snap);
        drop(store);
        let reopened = checked(temp.path());
        assert_eq!(dump(&reopened), expected);
        upd(&reopened, "INSERT DATA { <urn:x> <urn:p> <urn:y> }");
        assert_eq!(objects(&reopened, "urn:x").len(), 1);
    }
}

#[test]
fn check_detects_a_damaged_set_record_without_trusting_its_header() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    let store = source(&root, crate::store::flat_options);
    let path = root
        .join(&store.snapshot().generation.name)
        .join("stats.bin");
    drop(store);
    let mut bytes = std::fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(path, bytes).unwrap();
    let report = crate::check::check(&root, &crate::check::CheckOptions { quick: true }).unwrap();
    assert_eq!(report.exit_code(), 1);
    assert!(
        report.to_text().contains("stats.bin"),
        "{}",
        report.to_text()
    );
}

#[test]
fn format5_copies_require_the_mapped_file_at_its_declared_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    let store = source(&root, crate::store::flat_options);
    let snap = store.snapshot();
    assert_eq!(snap.generation.meta.format_version, 5);
    let dataset: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("dataset.json")).unwrap()).unwrap();
    assert!(matches!(
        crate::commit::check_dataset_value_as(&dataset, 16),
        Err(crate::Error::Unsupported(_))
    ));
    crate::commit::check_dataset_value_as(&dataset, 17).unwrap();
    let path = root.join(&snap.generation.name).join("stats.bin");
    let held = temp.path().join("original");
    std::fs::rename(&path, &held).unwrap();
    // The still-open source has valid rows even with a missing or replaced path.
    snap.generation.stats.verify_sets().unwrap();
    let check = || {
        assert!(store.backup_capture("damaged").is_err());
        assert!(
            store
                .clone_to(&temp.path().join("copy"), &CloneOptions::default())
                .is_err()
        );
    };
    check();
    let mut bytes = std::fs::read(&held).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&path, bytes).unwrap();
    check();
    std::fs::rename(held, path).unwrap();
    assert!(store.backup_capture("ok").is_ok());
}

#[test]
fn format6_default_graph_clone_preserves_grid_and_first_named_write() {
    use crate::index::Perm;
    use crate::store::{CompactOptions, PartialMode};

    let tmp = tempfile::tempdir().unwrap();
    let source = Store::open(&tmp.path().join("source"), crate::store::flat_options()).unwrap();
    // A bulk load would raise the dataset to reader 17, which keeps physical GSPO. The
    // compaction of these writes is the first build of a new dataset.
    upd(
        &source,
        "INSERT DATA { <urn:z> <urn:p> 1 . <urn:a> <urn:q> <urn:z> }",
    );
    let widths = Arc::new(Mutex::new(Vec::new()));
    let log = widths.clone();
    let opts = CompactOptions {
        progress: Some(Arc::new(move |message| {
            if message.starts_with("sorting with ") {
                log.lock().push(message.to_owned());
            }
        })),
        format6: true,
        partial: Some(PartialMode::Off),
        ..Default::default()
    };
    source.compact_with(&opts).unwrap();
    let before = dump(&source);
    let copy = tmp.path().join("copy");
    source.clone_to(&copy, &CloneOptions::default()).unwrap();
    let cloned = checked(&copy);
    let meta = &source.snapshot().generation.meta;
    assert_eq!(
        meta.virtual_gspo(),
        crate::format6::new_base_prefers_virtual_gspo()
    );
    assert_eq!(
        crate::commit::read_dataset_versions(&copy)
            .unwrap()
            .unwrap()
            .minimum_reader,
        meta.required_reader(true)
    );
    for perm in Perm::ALL {
        assert_eq!(
            cloned.snapshot().scan_keys(perm, &[]).unwrap(),
            source.snapshot().scan_keys(perm, &[]).unwrap(),
            "{perm:?}"
        );
    }
    upd(
        &cloned,
        "INSERT DATA { GRAPH <urn:g> { <urn:z> <urn:p> 1 } }",
    );
    let mixed = dump(&cloned);
    assert_eq!(mixed.len(), before.len() + 1);
    assert_eq!(cloned.compact_with(&opts).unwrap().mode, "full");
    assert_eq!(
        *widths.lock(),
        ["sorting with 16-byte keys", "sorting with 16-byte keys"]
    );
    drop(cloned);
    let reopened = checked(&copy);
    assert!(!reopened.snapshot().generation.meta.virtual_gspo());
    assert_eq!(dump(&reopened), mixed);
    assert_eq!(dump(&source), before);
}

#[test]
fn format6_default_gspo_closure_and_named_transition() {
    use crate::index::{BlockCache, Perm};
    use crate::store::{CompactOptions, PartialMode};
    if !*crate::format6::WRITE_DEFAULT_GSPO {
        for packed in ["0", "1"] {
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .arg("format6_default_gspo_closure_and_named_transition")
                    .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
                    .env("SPARKLES_FORMAT6_BP128", packed)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("primary");
    let mut opts = crate::store::flat_options();
    if std::env::var("SPARKLES_FORMAT6_BP128").as_deref() == Ok("1") {
        // Exercise the external merge path as well as the resident build.
        opts.build.batch_quads = Some(2048);
        opts.build.sort_mem_quads = Some(4096);
    }
    let store = Store::open(&root, opts).unwrap();
    let options = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    store.compact_with(&options).unwrap();
    assert!(store.snapshot().generation.meta.virtual_gspo());
    let mut input = String::new();
    for n in 0..32769 {
        use std::fmt::Write;
        writeln!(input, "<urn:s{}> <urn:p{}> {n} .", n % 37, n % 5).unwrap();
    }
    load(&store, &input);
    let snap = store.snapshot();
    let g = &snap.generation;
    assert!(g.meta.virtual_gspo());
    assert_eq!(g.stats.graphs, [(Id::DEFAULT_GRAPH.0, 32769)]);
    let d = g.meta.directory.as_ref().unwrap();
    assert!(d.permutations.gspo.is_empty());
    assert!(!d.files().iter().any(|(n, _)| n.starts_with("gspo-")));
    let mut bad = g.meta.clone();
    bad.features
        .retain(|f| f != crate::builder::FEATURE_DEFAULT_GSPO);
    assert!(
        crate::builder::parse_index_meta(&bad.encoded().unwrap(), "missing feature", None).is_err()
    );
    let mut bad = g.meta.clone();
    bad.directory.as_mut().unwrap().permutations.gspo = d.permutations.spo.clone();
    assert!(
        crate::builder::parse_index_meta(&bad.encoded().unwrap(), "physical GSPO", None).is_err()
    );
    let spo = g.perm(Perm::Spo);
    let idx = g.perm(Perm::Gspo);
    let cache = BlockCache::new(8 << 20);
    let mut keys = Vec::new();
    for b in 0..spo.blocks.len() {
        let block = cache.get(spo, b).unwrap();
        let projected = cache.get(idx, b).unwrap();
        for row in 0..block.len() {
            let mut key = block.key(row);
            key.rotate_right(1);
            assert_eq!(projected.key(row), key);
            keys.push(key);
        }
        for part in 0..idx.segment_count(b).unwrap() {
            let (start, end) = idx.segment_rows(b, part);
            assert_eq!(idx.segment_first(b, part), projected.key(start));
            for c in 0..4 {
                let col = idx.decode_segment(b, c, part, false).unwrap();
                assert_eq!(&col[..], &projected.cols[c][start..end]);
            }
        }
    }
    assert_eq!(keys.len(), 32769);
    for (lo, hi) in [
        (keys[2047], keys[2049]),
        (keys[32767], keys[32768]),
        ([0; 4], keys[0]),
        ([u64::MAX; 4], [u64::MAX; 4]),
    ] {
        let want: Vec<_> = keys.iter().filter(|k| lo <= **k && **k <= hi).collect();
        assert_eq!(
            idx.count_between(&cache, &lo, &hi).unwrap(),
            want.len() as u64
        );
        for mask in 1..16 {
            let mut n = 0;
            idx.for_each_key_range_cols(&BlockCache::new(0), &lo, &hi, mask, |block, a, z| {
                for i in a..z {
                    for (c, col) in block.cols.iter().enumerate() {
                        if mask & (1 << c) != 0 {
                            assert_eq!(col[i], want[n][c]);
                        }
                    }
                    n += 1;
                }
                Ok(true)
            })
            .unwrap();
            assert_eq!(n, want.len());
        }
    }
    drop(snap);
    let expected = dump(&store);
    let copy = tmp.path().join("clone");
    store.clone_to(&copy, &CloneOptions::default()).unwrap();
    let backup = tmp.path().join("backup");
    store
        .backup_capture("virtual")
        .unwrap()
        .write_to(&backup)
        .unwrap();
    let archive = tmp.path().join("archive");
    let mut bytes = Vec::new();
    store
        .export_archive(&mut bytes, &Default::default())
        .unwrap();
    Store::import_archive(
        &bytes[..],
        &archive,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    for path in [&copy, &backup, &archive] {
        let value =
            serde_json::from_slice(&std::fs::read(path.join("dataset.json")).unwrap()).unwrap();
        assert!(matches!(
            crate::commit::check_dataset_value_as(&value, 18),
            Err(crate::Error::Unsupported(_))
        ));
        assert_eq!(
            crate::commit::read_dataset_versions(path)
                .unwrap()
                .unwrap()
                .minimum_reader,
            19
        );
        let reopened = checked(path);
        assert!(reopened.snapshot().generation.meta.virtual_gspo());
        assert_eq!(dump(&reopened), expected);
    }
    store.create_branch("linked", &Default::default()).unwrap();
    let linked = store.branch("linked").unwrap();
    assert_eq!(
        crate::commit::read_dataset_versions(linked.root().unwrap())
            .unwrap()
            .unwrap()
            .minimum_reader,
        19
    );
    assert_eq!(dump(&linked), expected);
    upd(
        &store,
        "INSERT DATA { GRAPH <urn:named> { <urn:s0> <urn:p0> 0 } }",
    );
    assert!(store.snapshot().generation.meta.virtual_gspo());
    let mixed = dump(&store);
    assert_eq!(mixed.len(), expected.len() + 1);
    let report = store.compact_with(&options).unwrap();
    assert_eq!(report.mode, "full");
    assert!(report.full_reason.unwrap().contains("physical GSPO"));
    assert!(!store.snapshot().generation.meta.virtual_gspo());
    assert!(
        !store
            .snapshot()
            .generation
            .meta
            .directory
            .as_ref()
            .unwrap()
            .permutations
            .gspo
            .is_empty()
    );
    assert_eq!(dump(&linked), expected);
    drop(linked);
    drop(store);
    let store = checked(&root);
    assert_eq!(dump(&store), mixed);
    assert_eq!(dump(&store.branch("linked").unwrap()), expected);
}

#[cfg(unix)]
#[test]
fn format7_sealed_runs_and_retention() {
    use crate::store::{CompactOptions, PartialMode};
    if !*crate::format6::runs::WRITE {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format7_sealed_runs_and_retention")
                .env("SPARKLES_FORMAT7_LSM", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("primary");
    let store = Store::open(&root, crate::store::flat_options()).unwrap();
    let opts = CompactOptions {
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    load(&store, "<urn:s> <urn:p> 0,1,2 .");
    let original = store.snapshot();
    let seed = &original.generation;
    assert_eq!(seed.meta.format_version, 7);
    assert!(seed.meta.virtual_gspo());
    let dir = seed.meta.directory.as_ref().unwrap();
    let name = format!("{}.dat", dir.permutations.spo[0].owner.stem("spo"));
    let source = inode(&root.join(&seed.name).join(&name));
    let retention = crate::history::Retention {
        keep_commits: Some(12),
        ..Default::default()
    };
    store.set_retention(retention).unwrap();
    for (i, change) in [
        "DELETE DATA { <urn:s> <urn:p> 1 }",
        "INSERT DATA { <urn:s> <urn:p> 1 }",
        "INSERT DATA { <urn:s> <urn:p> 3 }",
        "DELETE DATA { <urn:s> <urn:p> 0 }",
        "INSERT DATA { <urn:s> <urn:p> 4 }",
    ]
    .iter()
    .enumerate()
    {
        upd(&store, change);
        let before = store.snapshot();
        let report = store.compact_with(&opts).unwrap();
        assert_eq!(report.mode, "partial", "{report:?}");
        let after = store.snapshot();
        assert_eq!(after.delta.inserts() + after.delta.deletes(), 0);
        let g = &after.generation;
        assert_eq!(source, inode(&root.join(&g.name).join(&name)));
        let layout = g.meta.directory.as_ref().unwrap().layout.as_ref().unwrap();
        assert_eq!(layout.runs.len(), [1, 2, 3, 4, 3][i]);
        assert_eq!(after.len(), [2, 3, 4, 3, 4][i]);
        assert_eq!(g.stats.quads, after.len());
        assert_eq!(g.stats.graphs, [(Id::DEFAULT_GRAPH.0, after.len())]);
        for perm in Perm::ALL {
            let want = before.scan_keys(perm, &[]).unwrap();
            assert_eq!(after.scan_keys(perm, &[]).unwrap(), want);
            let index = g.perm(perm);
            let cache = crate::index::BlockCache::new(0);
            for key in &want {
                for n in 0..=4 {
                    assert_eq!(
                        index.count(&cache, &key[..n]).unwrap() as usize,
                        want.iter().filter(|k| k[..n] == key[..n]).count()
                    );
                }
            }
        }
    }
    assert_eq!(original.len(), 3);
    drop(original);
    let h = store.history();
    assert!(h.generations.len() >= 5);
    let retained = store
        .set_retention(crate::history::Retention {
            max_bytes: Some(h.bytes),
            ..retention
        })
        .unwrap();
    assert_eq!(retained.generations.len(), h.generations.len());
    let logical: u64 = h
        .generations
        .iter()
        .filter(|g| !g.current)
        .map(|g| dir_size(&root.join(&g.name)))
        .sum();
    assert!(logical > h.bytes);
    let expected = dump(&store);
    let copy = tmp.path().join("clone");
    store.clone_to(&copy, &Default::default()).unwrap();
    let backup = tmp.path().join("backup");
    store
        .backup_capture("runs")
        .unwrap()
        .write_to(&backup)
        .unwrap();
    drop(store);
    for path in [&root, &copy, &backup] {
        let value =
            serde_json::from_slice(&std::fs::read(path.join("dataset.json")).unwrap()).unwrap();
        assert!(matches!(
            crate::commit::check_dataset_value_as(&value, 19),
            Err(crate::Error::Unsupported(_))
        ));
        let reopened = checked(path);
        assert_eq!(reopened.snapshot().generation.meta.format_version, 7);
        assert_eq!(dump(&reopened), expected);
    }
    // Use the independent backup for refusal cases. Preserve the repairable
    // tail even when the outer version is supported and the run is newer.
    let dir = backup.join(crate::store::validate_current_generation(&backup).unwrap());
    let file = dir.join("meta.json");
    let meta = crate::builder::read_index_meta(&dir, None).unwrap();
    let wal = dir.join("wal.log");
    let mut tail = std::fs::read(&wal).unwrap();
    tail.extend_from_slice(&[1, 2, 3]);
    std::fs::write(&wal, &tail).unwrap();
    let refuse = || {
        assert!(matches!(
            Store::open(&backup, crate::store::flat_options()),
            Err(crate::Error::Unsupported(_))
        ));
        assert_eq!(std::fs::read(&wal).unwrap(), tail);
    };
    let mut bad = meta.clone();
    bad.directory
        .as_mut()
        .unwrap()
        .layout
        .as_mut()
        .unwrap()
        .version = 2;
    std::fs::write(&file, bad.encoded().unwrap()).unwrap();
    refuse();
    std::fs::write(&file, meta.encoded().unwrap()).unwrap();
    let mut d = meta.directory.unwrap();
    let run = &mut d.layout.as_mut().unwrap().runs[0];
    let path = dir.join(run.name());
    let mut bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    bytes[8] = 2;
    std::fs::write(&path, &bytes).unwrap();
    refuse();
    bytes[8] = 1;
    // Recompute the digest after substituting a present seed key for
    // the inserted one. All projections of this one-row run remain sorted.
    let seed_key = checked(&root).snapshot().scan_keys(Perm::Spo, &[]).unwrap()[0];
    for (i, word) in seed_key.into_iter().enumerate() {
        bytes[72 + i * 8..80 + i * 8].copy_from_slice(&word.to_le_bytes());
    }
    std::fs::write(&path, &bytes).unwrap();
    run.file = crate::format6::File::read(&path, || Ok(())).unwrap();
    let result =
        crate::index::PermIndex::open_ranges(&dir, Perm::Spo, &d, &mut crate::budgeted::Unlimited);
    assert!(
        matches!(result,Err(crate::Error::Corrupt(s)) if s.contains("illegal run state transition"))
    );
    let store = checked(&root);
    upd(
        &store,
        "INSERT DATA { GRAPH <urn:named> { <urn:s> <urn:p> 5 } }",
    );
    assert!(store.snapshot().generation.meta.virtual_gspo());
    let mixed = dump(&store);
    let report = store.compact_with(&opts).unwrap();
    assert_eq!(report.mode, "full");
    assert!(report.full_reason.unwrap().contains("physical GSPO"));
    assert!(!store.snapshot().generation.meta.virtual_gspo());
    assert_eq!(dump(&store), mixed);
    let snap = store.snapshot();
    assert!(
        snap.generation
            .meta
            .directory
            .as_ref()
            .unwrap()
            .layout
            .as_ref()
            .unwrap()
            .runs
            .is_empty()
    );
    drop(snap);
    drop(store);
    assert_eq!(dump(&checked(&root)), mixed);
}

#[cfg(unix)]
#[test]
fn format7_segment_and_block_boundaries() {
    if !*crate::format6::runs::WRITE {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .arg("format7_segment_and_block_boundaries")
                .env("SPARKLES_FORMAT7_LSM", "1")
                .env("SPARKLES_FORMAT6_BP128", "1")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    use crate::index::BlockCache;
    use std::fmt::Write;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let store = Store::open(&root, crate::store::flat_options()).unwrap();
    let mut input = String::new();
    for n in 0..32771 {
        writeln!(input, "<urn:s> <urn:p> {} .", n * 2).unwrap();
    }
    load(&store, &input);
    for change in [
        "INSERT DATA { <urn:s> <urn:p> 1, 4095, 65533, 65537, 65543 }",
        "DELETE DATA { <urn:s> <urn:p> 0, 1, 4096, 65534, 65536, 65540 }",
    ] {
        upd(&store, change);
        let before = store.snapshot();
        assert!(before.delta.predicates_consistent());
        assert_eq!(
            store.compact_with(&Default::default()).unwrap().mode,
            "partial"
        );
        let after = store.snapshot();
        assert!(
            !after
                .generation
                .meta
                .directory
                .as_ref()
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
                .runs
                .is_empty()
        );
        for p in Perm::ALL {
            let want = before.scan_keys(p, &[]).unwrap();
            assert_eq!(after.scan_keys(p, &[]).unwrap(), want);
            let index = after.generation.perm(p);
            for b in 0..index.blocks.len() {
                for s in 0..index.segment_count(b).unwrap() {
                    let (a, z) = index.segment_rows(b, s);
                    let start = index.blocks[b].row_start as usize + a;
                    assert_eq!(index.segment_first(b, s), want[start]);
                    for col in 0..4 {
                        let values = index.decode_segment(b, col, s, false).unwrap();
                        assert!(
                            values
                                .iter()
                                .copied()
                                .eq(want[start..start + z - a].iter().map(|k| k[col]))
                        );
                    }
                }
            }
            for start in [2046, 32765] {
                let end = (start + 7).min(want.len());
                let (lo, hi) = (want[start], want[end - 1]);
                let cache = BlockCache::new(0);
                assert_eq!(
                    index.count_between(&cache, &lo, &hi).unwrap() as usize,
                    end - start
                );
                for mask in 1..16 {
                    let mut pos = start;
                    index
                        .for_each_key_range_cols(&cache, &lo, &hi, mask, |block, a, z| {
                            for i in a..z {
                                for (c, col) in block.cols.iter().enumerate() {
                                    if mask & (1 << c) != 0 {
                                        assert_eq!(col[i], want[pos][c]);
                                    }
                                }
                                pos += 1;
                            }
                            Ok(true)
                        })
                        .unwrap();
                    assert_eq!(pos, end);
                }
            }
        }
    }
    drop(store);
    assert_eq!(checked(&root).snapshot().len(), 32770);
}

#[cfg(unix)]
mod format7_regressions {
    use super::*;
    use crate::history::{HistoryOptions, ReadLimit, Retention};
    use crate::index::{BlockCache, PermIndex};
    use crate::store::CompactOptions;

    fn run(test: impl FnOnce(&Path, Store)) {
        run_seed("<urn:s> <urn:p> 0,1,2 .", false, test)
    }

    fn run_seed(seed: &str, lz4: bool, test: impl FnOnce(&Path, Store)) {
        if !*crate::format6::runs::WRITE
            || (lz4
                && std::env::var_os("SPARKLES_FORMAT6_BP128").as_deref()
                    == Some(std::ffi::OsStr::new("1")))
        {
            let thread = std::thread::current();
            let name = thread.name().unwrap();
            assert!(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", name])
                    .env("SPARKLES_FORMAT7_LSM", "1")
                    .env("SPARKLES_FORMAT6_BP128", "0")
                    .status()
                    .unwrap()
                    .success()
            );
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let store = Store::open(root, crate::store::flat_options()).unwrap();
        load(&store, seed);
        upd(&store, "INSERT DATA { <urn:s> <urn:p> 3 }");
        assert_eq!(
            store.compact_with(&Default::default()).unwrap().mode,
            "partial"
        );
        assert!(store.snapshot().generation.meta.virtual_gspo());
        test(root, store);
    }

    #[test]
    fn full_fold_respects_history_byte_cap() {
        run(|root, store| {
            // Keep a second link to each member even after history GC.
            let other = tempfile::tempdir().unwrap();
            let copy = other.path().join("linked-copy");
            store
                .clone_to(
                    &copy,
                    &CloneOptions {
                        mode: CloneMode::Link,
                        ..Default::default()
                    },
                )
                .unwrap();
            upd(
                &store,
                "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 4 } }",
            );
            let dir = root.join(&store.snapshot().generation.name);
            let bytes = dir_size(&dir);
            store
                .set_retention(Retention {
                    keep_commits: Some(2),
                    max_bytes: Some(bytes - 1),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(store.compaction_blocker(false).unwrap().reason, "history");
        });
    }

    #[test]
    fn binding_fold_honors_limit_and_reader_floor() {
        run(|root, store| {
            upd(&store, "DELETE DATA { <urn:s> <urn:p> 1 }");
            let expected = dump(&store);
            let fold = |bytes| {
                store.compact_with(&CompactOptions {
                    max_memory_bytes: Some(bytes),
                    ..Default::default()
                })
            };
            assert!(matches!(fold(1), Err(Error::BudgetExceeded(_))));
            assert_eq!(fold(256 << 20).unwrap().mode, "full");
            assert!(store.snapshot().generation.meta.directory.is_some());
            assert!(
                commit::read_dataset_versions(root)
                    .unwrap()
                    .unwrap()
                    .minimum_reader
                    >= 20
            );
            drop(store);
            assert_eq!(dump(&checked(root)), expected);
        });
    }

    #[test]
    fn linked_floor_precedes_wal_recovery() {
        run(|root, store| {
            store.create_branch("dev", &Default::default()).unwrap();
            let dev = store.branch("dev").unwrap();
            let branch = dev.root().unwrap().to_owned();
            let dir = branch.join(&dev.snapshot().generation.name);
            assert!(!dir.join("meta.json").exists());
            let wal = dir.join("wal.log");
            drop(dev);
            drop(store);
            let dataset = branch.join("dataset.json");
            let mut json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&dataset).unwrap()).unwrap();
            json["minimumReader"] = 19.into();
            std::fs::write(&dataset, serde_json::to_vec(&json).unwrap()).unwrap();
            let mut tail = std::fs::read(&wal).unwrap();
            tail.extend_from_slice(&[1, 2, 3]);
            std::fs::write(&wal, &tail).unwrap();
            let main = Store::open(root, crate::store::flat_options()).unwrap();
            assert!(main.branch("dev").is_err());
            assert_eq!(std::fs::read(wal).unwrap(), tail);
        });
    }

    #[test]
    fn linked_run_header_precedes_writable_open() {
        run(|root, store| {
            store.create_branch("dev", &Default::default()).unwrap();
            let dev = store.branch("dev").unwrap();
            let branch = dev.root().unwrap().to_owned();
            let dir = branch.join(&dev.snapshot().generation.name);
            let snap = store.snapshot();
            let run = &snap
                .generation
                .meta
                .directory
                .as_ref()
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
                .runs[0];
            let path = root.join(&snap.generation.name).join(run.name());
            drop(snap);
            drop(dev);
            store
                .compact_with(&CompactOptions {
                    partial: Some(crate::store::PartialMode::Off),
                    ..Default::default()
                })
                .unwrap();
            drop(store);
            let mut bytes = std::fs::read(&path).unwrap();
            bytes[8] = 2;
            std::fs::write(&path, bytes).unwrap();
            let wal = dir.join("wal.log");
            let mut tail = std::fs::read(&wal).unwrap();
            tail.extend_from_slice(&[1, 2, 3]);
            std::fs::write(&wal, &tail).unwrap();
            let vocab = dir.join("delta.vocab");
            std::fs::remove_file(&vocab).unwrap();
            let main = Store::open(root, crate::store::flat_options()).unwrap();
            assert!(main.branch("dev").is_err());
            assert_eq!(std::fs::read(wal).unwrap(), tail);
            assert!(!vocab.exists());
        });
    }

    fn corrupt_run(pos: usize, id: Id) {
        run(|root, store| {
            let dir = root.join(&store.snapshot().generation.name);
            drop(store);
            let mut meta = crate::builder::read_index_meta(&dir, None).unwrap();
            let run = &mut meta
                .directory
                .as_mut()
                .unwrap()
                .layout
                .as_mut()
                .unwrap()
                .runs[0];
            assert_eq!(run.len(), 1);
            let path = dir.join(run.name());
            let mut bytes = std::fs::read(&path).unwrap();
            let at = 72 + pos * 8;
            bytes[at..at + 8].copy_from_slice(&id.0.to_le_bytes());
            std::fs::write(&path, bytes).unwrap();
            run.file = crate::format6::File::read(&path, || Ok(())).unwrap();
            std::fs::write(dir.join("meta.json"), meta.encoded().unwrap()).unwrap();
            if pos == 3 {
                // Warm the mapping with the less restrictive physical policy.
                let d = meta.directory.as_ref().unwrap();
                let index =
                    PermIndex::open_ranges(&dir, Perm::Spo, d, &mut crate::budgeted::Unlimited)
                        .unwrap();
                let vocab = crate::format6::runs::vocabulary(&dir, d).unwrap();
                index
                    .validate_run_ids(&vocab.ids(), false, Some(&vocab), || Ok(()))
                    .unwrap();
                assert!(
                    index
                        .validate_run_ids(&vocab.ids(), true, Some(&vocab), || Ok(()))
                        .is_err()
                );
            }
            for p in Perm::ALL {
                assert!(
                    matches!(PermIndex::open(&dir, p), Err(Error::Corrupt(_))),
                    "{p:?}"
                );
            }
            assert!(Store::open(root, crate::store::flat_options()).is_err());
            let report = crate::check::check(root, &crate::check::CheckOptions { quick: true });
            assert!(report.is_err() || report.unwrap().errors > 0);
        });
    }

    #[test]
    fn local_blank_nodes_are_never_persistent() {
        corrupt_run(0, Id::bnode(Id::LOCAL_BNODE_BIT | 42));
        for pos in 0..4 {
            let id = Id::bnode(Id::LOCAL_BNODE_BIT | 42);
            assert!(crate::check::id_problem(id, pos, None, None).is_some());
        }
    }

    #[test]
    fn public_permutations_reject_dangling_and_misplaced_ids() {
        corrupt_run(2, Id::new(crate::id::Tag::Vocab, 1));
        corrupt_run(1, Id::bnode(1));
    }

    #[test]
    fn virtual_gspo_rejects_named_edits() {
        corrupt_run(3, Id::bnode(1));
    }

    #[test]
    fn binding_fold_refuses_before_delta_key_copy() {
        run(|_, store| {
            // The 128 MiB plan permits 8 MiB of keys per row. Even a literal
            // that fits alone exceeds that allowance alongside the base keys.
            let mut txn = store.write();
            let s = txn.lookup_key(&crate::id::iri_key("urn:s")).unwrap();
            let p = txn.lookup_key(&crate::id::iri_key("urn:p")).unwrap();
            let mut key = vec![b'x'; 8 << 20];
            key[0] = b'"';
            *key.last_mut().unwrap() = crate::id::KEY_SEP;
            let object = txn.intern_key(&key).unwrap();
            assert_eq!(object.tag(), crate::id::Tag::Delta);
            txn.insert([s, p, object, Id::DEFAULT_GRAPH]).unwrap();
            txn.commit().unwrap();

            // Run the snapshot writer here so the thread-local counter sees
            // the copy. Ordinary compaction dispatches it to a pool worker.
            let tmp = tempfile::tempdir().unwrap();
            let builder = crate::builder::Builder::new(
                tmp.path(),
                crate::builder::BuildOptions::new().with_memory_budget(128 << 20),
            )
            .unwrap();
            let before = crate::vocab::delta::delta_key_copies();
            let result =
                crate::store::write_snapshot(&builder, &store.snapshot(), None, |_| Ok(true), &[]);
            assert!(matches!(result, Err(Error::BudgetExceeded(_))));
            assert_eq!(crate::vocab::delta::delta_key_copies(), before);
            drop(builder);

            let result = store.compact_with(&CompactOptions {
                max_memory_bytes: Some(128 << 20),
                ..Default::default()
            });
            assert!(matches!(result, Err(Error::BudgetExceeded(_))));
        });
    }

    fn seal_run(root: &Path, store: Store) -> (Store, crate::history::At, String) {
        let name = store.snapshot().generation.name.clone();
        let at = crate::history::At::Commit(store.head_commit().seq);
        store
            .set_retention(Retention {
                keep_commits: Some(4),
                ..Default::default()
            })
            .unwrap();
        upd(&store, "INSERT DATA { <urn:s> <urn:p> 4 }");
        // A new seed cannot keep the old generation's weak splice plans alive.
        store
            .compact_with(&CompactOptions {
                partial: Some(crate::store::PartialMode::Off),
                ..Default::default()
            })
            .unwrap();
        drop(store);
        (
            Store::open(root, crate::store::flat_options()).unwrap(),
            at,
            name,
        )
    }

    #[test]
    fn warm_history_charges_directory_fences() {
        let seed = format!(r#"<urn:s> <urn:p> "{}" ."#, "x".repeat(256 << 10));
        run_seed(&seed, false, |root, store| {
            let (store, at, name) = seal_run(root, store);
            let opts = HistoryOptions::default();
            let (warm, _) = store.snapshot_at(&at, &opts).unwrap();
            assert_eq!(warm.generation.name, name);
            let directory = warm.generation.meta.directory.as_ref().unwrap();
            assert_eq!(directory.layout.as_ref().unwrap().runs.len(), 1);
            let fence = directory.partitions[0].first.len() as u64;
            assert!(fence >= 512 << 10);
            let minimum = warm.generation.vocab.resident_bytes() + fence;
            let (_, _, charge) = store
                .snapshot_at_limited_bytes(&at, &opts, 128 << 20)
                .unwrap();
            assert!(charge >= minimum, "{charge} < {minimum}");
            assert!(matches!(
                store.snapshot_at_limited(&at, &opts, minimum - 1),
                Err(Error::BudgetExceeded(_))
            ));
        });
    }

    #[test]
    fn cold_recipe_open_leaves_thread_scratch_empty() {
        run_seed("<urn:s> <urn:p> 0,1,2 .", true, |root, store| {
            let (store, at, name) = seal_run(root, store);
            std::thread::spawn(move || {
                assert_eq!(crate::index::raw_capacity(), 0);
                let (cold, _) = store
                    .snapshot_at_limited(&at, &HistoryOptions::default(), 64 << 20)
                    .unwrap();
                assert_eq!(cold.generation.name, name);
                assert_ne!(cold.generation.cold_bytes, 0);
                let dir = cold.generation.meta.directory.as_ref().unwrap();
                assert_eq!(dir.layout.as_ref().unwrap().runs.len(), 1);
                assert_eq!(dir.permutations.spo[0].codec, crate::format6::Codec::Lz4);
                assert_eq!(crate::index::raw_capacity(), 0);
            })
            .join()
            .unwrap();
        });
    }

    #[test]
    fn warm_history_charges_recipes() {
        run(|root, store| {
            let values = (4..2004)
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(",");
            upd(
                &store,
                &format!("INSERT DATA {{ <urn:s> <urn:p> {values} }}"),
            );
            assert_eq!(
                store.compact_with(&Default::default()).unwrap().mode,
                "partial"
            );
            let name = store.snapshot().generation.name.clone();
            let at = crate::history::At::Commit(store.head_commit().seq);
            store
                .set_retention(Retention {
                    keep_commits: Some(4),
                    ..Default::default()
                })
                .unwrap();
            upd(&store, "INSERT DATA { <urn:s> <urn:p> 2004 }");
            store.compact_with(&Default::default()).unwrap();
            drop(store);
            let store = Store::open(root, crate::store::flat_options()).unwrap();
            let opts = HistoryOptions::default();
            let (warm, _) = store.snapshot_at(&at, &opts).unwrap();
            assert_eq!(warm.generation.name, name);
            assert!(matches!(
                store.snapshot_at_limited(&at, &opts, 1 << 20),
                Err(Error::BudgetExceeded(_))
            ));
            assert!(warm.generation.perm(Perm::Spo).resident_bytes() >= 2001 * 128);
        });
    }

    #[test]
    fn controlled_reads_leave_thread_scratch_empty() {
        run(|_, store| {
            let snap = store.snapshot();
            let index = snap.generation.perm(Perm::Spo);
            let key = index.blocks[0].first;
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let prep =
                            crate::access::Preparation::new(crate::task::Control::none(), 16 << 20)
                                .unwrap();
                        assert!(
                            index
                                .contains_prepared(&BlockCache::new(0), &key, &prep)
                                .unwrap()
                        );
                        assert_eq!(crate::index::raw_capacity(), 0);
                        let opts = HistoryOptions::default();
                        let limit = ReadLimit {
                            options: &opts,
                            memory: Some(16 << 20),
                            held: 0,
                        };
                        assert!(
                            index
                                .contains_with(&BlockCache::new(0), &key, &limit, 0)
                                .unwrap()
                        );
                        assert_eq!(crate::index::raw_capacity(), 0);
                    })
                    .join()
                    .unwrap();
            });
        });
    }
}
