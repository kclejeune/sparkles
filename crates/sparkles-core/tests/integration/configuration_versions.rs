//! The file versions a store writes depend on whether its configuration history is
//! activated. Binary statistics raise the reader independently of the versions
//! of the WAL, generation commit and managed registry.

use sparkles_core::access::Preparation;
use sparkles_core::formats::{DATASET, FileKind, WAL};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;
use std::path::{Path, PathBuf};

/// The versions of the release before configuration history, which an ordinary store
/// must keep writing.
const PLAIN_WAL: u32 = 1;
const PLAIN_READER: u64 = 5;
const PLAIN_GENERATION_COMMIT: u64 = 1;
const PLAIN_MANAGED: u64 = 2;

/// What an older release reads: logs up to version 1 and datasets up to reader 7.
const OLDER_WAL: FileKind = FileKind {
    reads: &[0, 1],
    writes: 1,
    ..WAL
};
const OLDER_DATASET: FileKind = FileKind {
    reads: &[1, 2, 3, 4, 5, 6, 7],
    writes: 7,
    ..DATASET
};

fn insert(store: &Store, n: u32) {
    update(
        store,
        &format!("INSERT DATA {{ <urn:s{n}> <urn:p> {n} }}"),
        &QueryOptions::default(),
    )
    .unwrap();
}

fn json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn current(root: &Path) -> PathBuf {
    root.join(
        std::fs::read_to_string(root.join("CURRENT"))
            .unwrap()
            .trim(),
    )
}

fn wal_version(generation: &Path) -> u32 {
    let bytes = std::fs::read(generation.join("wal.log")).unwrap();
    assert_eq!(&bytes[..8], b"\x89SPKWAL\n");
    u32::from_le_bytes(bytes[8..12].try_into().unwrap())
}

fn reader(root: &Path) -> u64 {
    json(&root.join("dataset.json"))["minimumReader"]
        .as_u64()
        .unwrap()
}

fn commit_format(generation: &Path) -> u64 {
    json(&generation.join("commit.json"))["format"]
        .as_u64()
        .unwrap()
}

fn enable_evidence(store: &Store) {
    let settings = sparkles_core::evidence::Settings::default();
    let canonical = settings.canonical(&Control::none()).unwrap();
    store
        .enable_managed(
            sparkles_core::managed::OwnerKind::Evidence,
            sparkles_core::managed::OwnerEntry::for_settings(
                1,
                settings.managed_graphs(),
                canonical.bytes(),
            ),
            canonical.bytes(),
        )
        .unwrap();
}

/// A store with managed graphs, two commits and a compaction, never activated.
fn ordinary(root: &Path) -> Store {
    let store = Store::open(root, StoreOptions::default()).unwrap();
    enable_evidence(&store);
    // A base with only default-graph quads omits its GSPO files and raises the reader for
    // that. A quad in a named graph keeps them, so that the versions here depend on the
    // configuration history alone.
    update(
        &store,
        "INSERT DATA { <urn:s1> <urn:p> 1 . GRAPH <urn:g> { <urn:s1> <urn:p> 1 } }",
        &QueryOptions::default(),
    )
    .unwrap();
    store.compact().unwrap();
    insert(&store, 2);
    store
}

fn activate(root: &Path) {
    let preparation = Preparation::new(Control::none(), 64 << 20).unwrap();
    sparkles_core::migrate::activate_configuration_history(root, false, &preparation).unwrap();
}

#[test]
fn binary_statistics_do_not_activate_configuration_history() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    let store = ordinary(&root);
    store.compact().unwrap();
    drop(store);
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    insert(&store, 3);
    drop(store);
    let generation = current(&root);
    assert_eq!(wal_version(&generation), PLAIN_WAL);
    assert_eq!(commit_format(&generation), PLAIN_GENERATION_COMMIT);
    assert!(
        json(&generation.join("commit.json"))
            .get("configurationBinding")
            .is_none()
    );
    assert_eq!(reader(&root), 17);
    assert_eq!(
        json(&root.join("dataset.json"))["configurationRequirement"],
        "none"
    );
    let managed = json(&root.join("managed.json"));
    assert_eq!(managed["format"].as_u64(), Some(PLAIN_MANAGED));
    assert!(managed.get("configurationHistory").is_none());
    assert!(!root.join("evidence-history").exists());
    // The log alone is still readable by an older release.
    OLDER_WAL
        .check("wal", wal_version(&generation), None)
        .unwrap();
    assert!(matches!(
        OLDER_DATASET.check("dataset", reader(&root) as u32, None),
        Err(sparkles_core::Error::Unsupported(_))
    ));
}

#[test]
fn a_new_store_without_managed_graphs_records_the_older_reader() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    insert(&store, 1);
    drop(store);
    assert_eq!(reader(&root), PLAIN_READER);
    assert_eq!(wal_version(&current(&root)), PLAIN_WAL);
}

#[test]
fn activation_records_newer_versions_that_an_older_reader_refuses() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    drop(ordinary(&root));
    activate(&root);
    assert!(reader(&root) >= 8, "{}", reader(&root));
    // the current log was upgraded in place, and later generations keep the version
    assert_eq!(
        wal_version(&current(&root)),
        sparkles_core::formats::WAL_VERSION
    );
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    insert(&store, 3);
    store.compact().unwrap();
    insert(&store, 4);
    drop(store);
    let generation = current(&root);
    assert_eq!(
        wal_version(&generation),
        sparkles_core::formats::WAL_VERSION
    );
    assert_eq!(commit_format(&generation), 2);
    assert!(
        json(&generation.join("commit.json"))
            .get("configurationBinding")
            .is_some()
    );
    let managed = json(&root.join("managed.json"));
    assert_eq!(managed["format"].as_u64(), Some(3));
    assert!(managed.get("configurationHistory").is_some());
    // an older release refuses the dataset by its reader, before it reads anything else
    for refused in [
        OLDER_DATASET.check("dataset", reader(&root) as u32, None),
        OLDER_WAL.check("wal", wal_version(&generation), None),
    ] {
        assert!(
            matches!(refused, Err(sparkles_core::Error::Unsupported(_))),
            "{refused:?}"
        );
    }
}

#[test]
fn an_activated_store_without_its_registry_root_refuses_to_open() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    drop(ordinary(&root));
    activate(&root);
    drop(Store::open(&root, StoreOptions::default()).unwrap());
    let managed = std::fs::read(root.join("managed.json")).unwrap();
    let dataset = std::fs::read(root.join("dataset.json")).unwrap();
    // a missing registry, and a registry that no longer names the history root
    let mut legacy = json(&root.join("managed.json"));
    legacy
        .as_object_mut()
        .unwrap()
        .remove("configurationHistory");
    legacy["format"] = PLAIN_MANAGED.into();
    // and a registry this build cannot read at all, which names no root either
    for replacement in [
        None,
        Some(serde_json::to_vec_pretty(&legacy).unwrap()),
        Some(b"{}".to_vec()),
    ] {
        match &replacement {
            None => std::fs::remove_file(root.join("managed.json")).unwrap(),
            Some(bytes) => std::fs::write(root.join("managed.json"), bytes).unwrap(),
        }
        let refused = Store::open(&root, StoreOptions::default());
        let error = refused
            .err()
            .expect("an activated store must not open as legacy");
        assert_eq!(error.code(), "evidence-unavailable", "{error}");
        // the refusal writes nothing
        assert_eq!(std::fs::read(root.join("dataset.json")).unwrap(), dataset);
        std::fs::write(root.join("managed.json"), &managed).unwrap();
    }
    // with its reader lowered, the store still refuses: its version 2 files are not
    // admitted, and its history directory records activation
    let mut versions = json(&root.join("dataset.json"));
    versions["minimumReader"] = PLAIN_READER.into();
    versions
        .as_object_mut()
        .unwrap()
        .remove("configurationRequirement");
    std::fs::write(
        root.join("dataset.json"),
        serde_json::to_vec_pretty(&versions).unwrap(),
    )
    .unwrap();
    std::fs::remove_file(root.join("managed.json")).unwrap();
    let error = Store::open(&root, StoreOptions::default())
        .err()
        .expect("a lowered reader must not open the store as legacy");
    assert!(
        matches!(error.code(), "evidence-unavailable" | "unsupported"),
        "{error}"
    );
    std::fs::write(root.join("dataset.json"), &dataset).unwrap();
    std::fs::write(root.join("managed.json"), &managed).unwrap();
    drop(Store::open(&root, StoreOptions::default()).unwrap());
}

#[test]
fn an_ordinary_store_without_a_registry_still_opens() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    insert(&store, 1);
    drop(store);
    assert!(!root.join("managed.json").exists());
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    insert(&store, 2);
}

/// Rewrite the version of every headed log under `root` to `version`, leaving the
/// bytes after it zero, as a version 2 log of an activated store has them.
fn set_wal_versions(root: &Path, version: u32) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|name| name == "wal.log") {
                let mut bytes = std::fs::read(&path).unwrap();
                if bytes.len() >= 33 && bytes[..8] == *b"\x89SPKWAL\n" {
                    bytes[8..12].copy_from_slice(&version.to_le_bytes());
                    std::fs::write(&path, bytes).unwrap();
                }
            }
        }
    }
}

#[test]
fn migration_and_activation_refuse_a_version_the_reader_does_not_admit() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    drop(ordinary(&root));
    set_wal_versions(&root, 2);
    let plan = sparkles_core::migrate::plan(&root).unwrap();
    assert!(
        plan.refused
            .iter()
            .any(|refusal| refusal.contains("wal.log")),
        "{plan:?}"
    );
    let preparation = Preparation::new(Control::none(), 64 << 20).unwrap();
    let refused =
        sparkles_core::migrate::activate_configuration_history(&root, false, &preparation);
    assert!(
        matches!(refused, Err(sparkles_core::Error::Unsupported(_))),
        "{refused:?}"
    );
    assert_eq!(
        json(&root.join("dataset.json"))["configurationRequirement"],
        "none"
    );
    assert!(!root.join("evidence-history").exists());
}

#[cfg(unix)]
#[test]
fn a_symlinked_generation_is_checked_as_the_generation_it_names() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    drop(ordinary(&root));
    let generation = current(&root);
    let payload = root.join("payload");
    std::fs::rename(&generation, &payload).unwrap();
    std::os::unix::fs::symlink(&payload, &generation).unwrap();
    set_wal_versions(&payload, 2);
    let refused = Store::open(&root, StoreOptions::default());
    assert!(
        matches!(refused, Err(sparkles_core::Error::Unsupported(_))),
        "{:?}",
        refused.map(|_| ())
    );
}

/// Cloning an activated store establishes a fresh destination configuration-history
/// lineage with a format 2 `evidence-history/origin.json` provenance closure and
/// records the imported requirement independently of the statistics reader.
#[test]
fn cloning_an_activated_store_establishes_destination_root_and_provenance() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    drop(ordinary(&root));
    activate(&root);
    let store = Store::open(&root, StoreOptions::default()).unwrap();
    let before = std::fs::read(root.join("managed.json")).unwrap();
    let preparation = Preparation::new(Control::none(), 64 << 20).unwrap();
    let src_view = store
        .evidence_view(&sparkles_core::history::At::Head, &preparation)
        .unwrap();
    let absent = temporary.path().join("absent");
    let empty = temporary.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    for destination in [&absent, &empty] {
        let report = store.clone_to(destination, &Default::default()).unwrap();
        assert_eq!(reader(destination), 17);
        assert_eq!(
            json(&destination.join("dataset.json"))["configurationRequirement"],
            "imported"
        );
        assert!(destination.join("evidence-history/origin.json").is_file());
        let origin = json(&destination.join("evidence-history/origin.json"));
        assert_eq!(origin["format"].as_u64(), Some(2));
        assert_eq!(origin["datasetId"], report.dataset_id.to_string());
        assert!(origin["destination"]["creationCommit"].is_string());
        assert_eq!(origin["sources"].as_array().unwrap().len(), 1);
        let check = sparkles_core::check::check(
            destination,
            &sparkles_core::check::CheckOptions { quick: false },
        )
        .unwrap();
        assert_eq!(check.errors, 0, "{check:?}");
        let cloned = Store::open(destination, StoreOptions::default()).unwrap();
        let head = cloned
            .evidence_view(&sparkles_core::history::At::Head, &preparation)
            .unwrap();
        let at0 = cloned
            .evidence_view(&sparkles_core::history::At::Commit(0), &preparation)
            .unwrap();
        assert_eq!(head.configuration(), at0.configuration());
        assert_eq!(head.configuration().dataset_id(), cloned.dataset_id());
        assert_ne!(head.configuration(), src_view.configuration());
        insert(&cloned, 100);
        let at1 = cloned
            .evidence_view(&sparkles_core::history::At::Commit(1), &preparation)
            .unwrap();
        assert_eq!(at1.configuration(), head.configuration());
    }
    let (memory, mem_report) = store
        .clone_to_memory(&Default::default(), StoreOptions::default())
        .unwrap();
    let mem_head = memory
        .evidence_view(&sparkles_core::history::At::Head, &preparation)
        .unwrap();
    assert_eq!(mem_head.configuration().dataset_id(), mem_report.dataset_id);
    assert_ne!(mem_head.configuration(), src_view.configuration());
    insert(&memory, 200);
    assert_eq!(
        memory
            .evidence_view(&sparkles_core::history::At::Commit(1), &preparation)
            .unwrap()
            .configuration(),
        mem_head.configuration()
    );
    // the source is unchanged and still writable
    assert_eq!(std::fs::read(root.join("managed.json")).unwrap(), before);
    insert(&store, 9);
}

#[test]
fn cloning_an_ordinary_store_still_works() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("db");
    let store = ordinary(&root);
    let destination = temporary.path().join("clone");
    store.clone_to(&destination, &Default::default()).unwrap();
    drop(Store::open(&destination, StoreOptions::default()).unwrap());
}

/// The files of a dataset directory with their contents.
fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                out.insert(path, bytes);
            }
        }
    }
    out
}

/// A dataset or a log of an ordered family belongs to a later release, and no release wrote
/// version 0 in a marker. A log without a header is the pre-release form. Opening any of them
/// is refused before any file is created, repaired or removed, whether or not the dataset
/// records configuration history. That holds for the lock file too, whether another process
/// held it last or it does not exist.
#[test]
fn family_preflight_is_read_only() {
    for activated in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("db");
        drop(ordinary(&root));
        if activated {
            activate(&root);
            drop(Store::open(&root, StoreOptions::default()).unwrap());
        }
        // an interrupted copy, which an open that goes ahead removes
        let seed = root.join(".seed-interrupted");
        std::fs::create_dir(&seed).unwrap();
        std::fs::write(seed.join("part"), b"part").unwrap();

        let wal = current(&root).join("wal.log");
        let commit = current(&root).join("commit.json");
        let dataset = root.join("dataset.json");
        let lock = root.join("sparkles.lock");
        let log_of = |version: u32| {
            let mut log = std::fs::read(&wal).unwrap();
            log[8..12].copy_from_slice(&version.to_le_bytes());
            log
        };
        let commit_of = |format: u32| {
            let mut base = json(&commit);
            base["format"] = format.into();
            serde_json::to_vec(&base).unwrap()
        };
        let replication = root.join("replication.json");
        let mut newer = json(&dataset);
        newer["minimumReader"] = sparkles_core::formats::FAMILY_READER.into();
        for (path, bytes) in [
            (&wal, log_of(sparkles_core::formats::WAL_FAMILY_VERSION)),
            (&wal, log_of(0)),
            (&wal, vec![1; 66]),
            (&commit, commit_of(3)),
            (&commit, commit_of(0)),
            (&dataset, serde_json::to_vec(&newer).unwrap()),
            (&replication, br#"{"format":3}"#.to_vec()),
        ] {
            let original = std::fs::read(path).ok();
            std::fs::write(path, bytes).unwrap();
            for holder in [Some("999999999\n"), None] {
                match holder {
                    Some(pid) => std::fs::write(&lock, pid).unwrap(),
                    None => std::fs::remove_file(&lock).unwrap(),
                }
                let before = tree(&root);
                assert_eq!(before.contains_key(&lock), holder.is_some());
                let refused = Store::open(&root, StoreOptions::default()).err();
                assert!(
                    matches!(refused, Some(sparkles_core::Error::Unsupported(_))),
                    "activated {activated}, holder {holder:?}, {}: {refused:?}",
                    path.display()
                );
                let after = tree(&root);
                assert_eq!(
                    before.keys().collect::<Vec<_>>(),
                    after.keys().collect::<Vec<_>>()
                );
                assert!(before == after, "a refused open changed a file");
            }
            match original {
                Some(bytes) => std::fs::write(path, bytes).unwrap(),
                None => std::fs::remove_file(path).unwrap(),
            }
        }
        // an open that goes ahead records its process in the lock file
        let store = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&lock).unwrap().trim(),
            std::process::id().to_string()
        );
        drop(store);
        assert!(!seed.exists());
    }
}
