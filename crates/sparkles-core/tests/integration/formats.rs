//! The on-disk format fixtures of `testsuite/formats/` (X12 §4.6) at the engine level:
//! every fixture inside the window opens in this build without an upgrade, `check`
//! finds no errors, its quad counts match what the release that wrote it recorded (at
//! the head and at past commits), and a write, a compaction and a second open succeed.
//! Every pre-release fixture is refused with the dump-and-reload message, and the
//! refusal changes no file. The server test `cli_formats.rs` covers the catalog, the
//! queries and the backups.

use sparkles_core::check::{CheckOptions, Status, check};
use sparkles_core::history::{At, HistoryOptions};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The `format` of the dataset's `dataset.json` that a fixture's `facts.txt` records,
/// absent in the pre-release fixtures, whose datasets are format 1.
fn dataset_format(fixture: &Path) -> u32 {
    std::fs::read_to_string(fixture.join("facts.txt"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("dataset-format "))
        .map_or(1, |v| v.trim().parse().unwrap())
}

/// Every fixture, in label order, with whether this build reads its dataset format.
fn all_fixtures() -> Vec<(PathBuf, bool)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testsuite/formats");
    let mut out: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("fixture.tar.gz").exists())
        .collect();
    out.sort();
    assert!(!out.is_empty(), "no fixtures in {}", dir.display());
    out.into_iter()
        .map(|p| {
            let inside = dataset_format(&p) == sparkles_core::commit::DATASET_FORMAT;
            (p, inside)
        })
        .collect()
}

/// The fixtures inside the window, which open and answer as recorded.
fn fixtures() -> Vec<PathBuf> {
    let out: Vec<PathBuf> = all_fixtures()
        .into_iter()
        .filter_map(|(p, inside)| inside.then_some(p))
        .collect();
    assert!(!out.is_empty(), "no fixture inside the window");
    out
}

/// The pre-release fixtures, outside the window, whose refusal the tests check.
fn refused_fixtures() -> Vec<PathBuf> {
    let out: Vec<PathBuf> = all_fixtures()
        .into_iter()
        .filter_map(|(p, inside)| (!inside).then_some(p))
        .collect();
    assert!(!out.is_empty(), "no fixture outside the window");
    out
}

fn unpack(fixture: &Path, into: &Path) {
    let s = Command::new("tar")
        .arg("-xzf")
        .arg(fixture.join("fixture.tar.gz"))
        .arg("-C")
        .arg(into)
        .status()
        .unwrap();
    assert!(s.success());
}

/// The recorded count of all quads (`expected/<case>.json` of the `count` query).
fn recorded_count(fixture: &Path, case: &str) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(fixture.join("expected").join(format!("{case}.json"))).unwrap(),
    )
    .unwrap();
    v["results"]["bindings"][0]["n"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

fn assert_clean(db: &Path) {
    let r = check(db, &CheckOptions { quick: false }).unwrap();
    assert_ne!(r.status, Status::Error, "{}", r.to_text());
}

#[test]
fn publication_requires_the_reader_for_binary_sets_and_packed_ranges() {
    for format6 in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let store = Store::open(root, crate::flat_options()).unwrap();
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
        store
            .compact_with(&sparkles_core::store::CompactOptions {
                format6,
                ..Default::default()
            })
            .unwrap();
        let name = &store.snapshot().generation.name;
        assert!(root.join(name).join("stats.bin").is_file());
        let versions = sparkles_core::commit::read_dataset_versions(root)
            .unwrap()
            .unwrap();
        let packed = format6 && packed_writer();
        assert_eq!(packed_generation(&store), packed);
        // The dataset holds only the default graph, so a new `partitioned` base omits GSPO
        // unless the writer setting turns that off.
        let virtual_base = format6
            && std::env::var_os("SPARKLES_FORMAT6_DEFAULT_GSPO").as_deref()
                != Some(std::ffi::OsStr::new("0"));
        assert_eq!(virtual_gspo(&store), virtual_base);
        let expected = if virtual_base {
            19
        } else if packed {
            18
        } else {
            17
        };
        assert_eq!(versions.minimum_reader, expected);
        drop(store);
        assert_eq!(
            Store::open(root, crate::flat_options())
                .unwrap()
                .snapshot()
                .len(),
            1
        );
    }
}

fn packed_generation(store: &Store) -> bool {
    store
        .snapshot()
        .generation
        .meta
        .has_feature("bp128-columns")
}

fn virtual_gspo(store: &Store) -> bool {
    store
        .snapshot()
        .generation
        .meta
        .has_feature("default-gspo-v1")
}

fn packed_writer() -> bool {
    std::env::var_os("SPARKLES_FORMAT6_BP128").as_deref() == Some(std::ffi::OsStr::new("1"))
}

#[test]
fn format6_codec_transition_across_partial_compaction() {
    use sparkles_core::store::{CompactOptions, PartialMode};
    const TEST: &str = "formats::format6_codec_transition_across_partial_compaction";
    const CHILD_ROOT: &str = "SPARKLES_TEST_FORMAT6_TRANSITION_ROOT";
    const CASE: &str = "SPARKLES_TEST_FORMAT6_TRANSITION_READER";
    let options = CompactOptions {
        format6: true,
        partial: Some(PartialMode::Always),
        ..Default::default()
    };
    // The writer choice is process-wide. Reopen in a fresh process without
    // changing the environment of other tests in this harness.
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let store = Store::open(Path::new(&root), crate::flat_options()).unwrap();
        assert_eq!(store.snapshot().len(), 1);
        assert_ne!(packed_generation(&store), packed_writer());
        update(
            &store,
            "INSERT DATA { <urn:s> <urn:p> 2 }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert_eq!(store.compact_with(&options).unwrap().mode, "partial");
        return;
    }
    // Physical GSPO shows the floor that the packed columns alone need, which the higher
    // one of virtual GSPO covers. Each case starts with and without packed columns.
    let Some(expected_reader) = std::env::var_os(CASE) else {
        for (default_gspo, reader) in [("0", "18"), ("1", "19")] {
            for packed in ["0", "1"] {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", TEST])
                    .env(CASE, reader)
                    .env("SPARKLES_FORMAT6_DEFAULT_GSPO", default_gspo)
                    .env("SPARKLES_FORMAT6_BP128", packed)
                    .env_remove("SPARKLES_FORMAT7_LSM")
                    .env_remove("SPARKLES_INDEX_FORMAT")
                    .status()
                    .unwrap();
                assert!(status.success(), "gspo={default_gspo} packed={packed}");
            }
        }
        return;
    };
    let expected_reader: u32 = expected_reader.to_str().unwrap().parse().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let store = Store::open(root, crate::flat_options()).unwrap();
    update(
        &store,
        "INSERT DATA { <urn:s> <urn:p> 1 }",
        &QueryOptions::default(),
    )
    .unwrap();
    store.compact_with(&options).unwrap();
    assert_eq!(packed_generation(&store), packed_writer());
    drop(store);
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST])
        .env(CHILD_ROOT, root)
        .env(
            "SPARKLES_FORMAT6_BP128",
            if packed_writer() { "0" } else { "1" },
        )
        .status()
        .unwrap();
    assert!(status.success());
    assert_clean(root);
    let store = Store::open(root, crate::flat_options()).unwrap();
    assert_eq!(store.snapshot().len(), 2);
    assert_ne!(packed_generation(&store), packed_writer());
    assert_eq!(virtual_gspo(&store), expected_reader == 19);
    // The dataset still protects any retained generation in the older history.
    assert_eq!(
        sparkles_core::commit::read_dataset_versions(root)
            .unwrap()
            .unwrap()
            .minimum_reader,
        expected_reader
    );
}

#[test]
fn every_fixture_opens_in_place() {
    for fixture in fixtures() {
        let tmp = tempfile::tempdir().unwrap();
        unpack(&fixture, tmp.path());
        let db = tmp.path().join("data/databases/books");
        assert_clean(&db);
        let plan = sparkles_core::migrate::plan(&db).unwrap();
        assert!(plan.in_window(), "{:?}", plan.refused);

        let s = Store::open(&db, crate::flat_options()).unwrap();
        let head = s.snapshot();
        assert_eq!(head.len(), recorded_count(&fixture, "count"));
        // a generation without predicate patterns answers predicate listings from the
        // permutations, and one with them from the patterns, alike
        same_predicate_listing(&head);
        // a past state in a retained generation, kept by the named snapshot
        let (then, _) = s
            .snapshot_at(
                &At::Snapshot("release-1".into()),
                &HistoryOptions::default(),
            )
            .unwrap();
        assert_eq!(then.len(), recorded_count(&fixture, "count-at-snapshot"));
        drop((head, then));

        update(
            &s,
            "INSERT DATA { <http://ex.org/new> <http://ex.org/p> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
        s.compact().unwrap();
        let n = s.snapshot().len();
        drop(s);
        assert_clean(&db);
        let s = Store::open(&db, crate::flat_options()).unwrap();
        assert_eq!(s.snapshot().len(), n);
        assert_eq!(n, recorded_count(&fixture, "count") + 1);
        // the compaction wrote the patterns this build reads
        assert!(s.snapshot().generation.patterns.file.is_some());
        same_predicate_listing(&s.snapshot());
    }
}

/// Every file under `root` with its content, in path order.
fn files_under(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

/// A pre-release fixture is refused by its `dataset.json`, which is `format` 1, with the
/// release that wrote it and the dump-and-reload path named, by the open, by `check` and
/// by the migration plan, and the refusal changes no file. The cutoff of spec X16
/// Phase 1 keeps no reader of the pre-release forms, so there is no upgrade step.
#[test]
fn every_pre_release_fixture_is_refused_with_dump_and_reload() {
    for fixture in refused_fixtures() {
        let tmp = tempfile::tempdir().unwrap();
        unpack(&fixture, tmp.path());
        let db = tmp.path().join("data/databases/books");
        let before = files_under(&db);
        let written_by = sparkles_core::commit::read_written_by(&db);
        let e = Store::open(&db, crate::flat_options()).err().unwrap();
        let message = e.to_string();
        assert!(
            matches!(e, sparkles_core::Error::Unsupported(_)),
            "{message}"
        );
        assert!(message.contains("dataset.json"), "{message}");
        assert!(message.contains("has format 1"), "{message}");
        assert!(message.contains("sparkles dump"), "{message}");
        assert!(message.contains("sparkles load"), "{message}");
        match written_by {
            Some(v) => assert!(message.contains(&format!("Sparkles {v}")), "{message}"),
            None => assert!(message.contains("the release that wrote it"), "{message}"),
        }
        let plan = sparkles_core::migrate::plan(&db).unwrap();
        assert!(!plan.in_window(), "{}", fixture.display());
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        assert!(
            plan.refused.iter().any(|r| r.contains("sparkles dump")),
            "{:?}",
            plan.refused
        );
        let r = check(&db, &CheckOptions { quick: false }).unwrap();
        assert_eq!(r.status, Status::Error, "{}", r.to_text());
        assert!(r.to_text().contains("sparkles dump"), "{}", r.to_text());
        assert_eq!(files_under(&db), before, "the refusal changed a file");
    }
}

/// The removed forms, each refused from a minimal hand-written file so that the refusal
/// does not depend on a fixture: a `format` 1 dataset, a dataset that requires a reader
/// below 5, a format 4 generation, a format 5 generation without `vocab.idx`, a delta
/// vocabulary of the entries alone and a headerless log.
#[test]
fn each_removed_form_is_refused_from_a_minimal_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    {
        // a commit, so that the log holds records after its header
        let s = Store::open(&root, crate::flat_options()).unwrap();
        update(
            &s,
            "INSERT DATA { <http://ex.org/s> <http://ex.org/p> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
    }
    let dataset = root.join("dataset.json");
    let original = std::fs::read(&dataset).unwrap();
    let refusal = |root: &Path| {
        Store::open(root, crate::flat_options())
            .err()
            .expect("the removed form opened")
    };
    let edit_dataset = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut v: serde_json::Value = serde_json::from_slice(&original).unwrap();
        f(&mut v);
        std::fs::write(&dataset, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
    };
    // the pre-release dataset file, with and without the version members
    edit_dataset(&|v| v["format"] = 1.into());
    let e = refusal(&root).to_string();
    assert!(
        e.contains("has format 1") && e.contains("sparkles dump"),
        "{e}"
    );
    edit_dataset(&|v| {
        v.as_object_mut().unwrap().remove("format");
        v.as_object_mut().unwrap().remove("minimumReader");
    });
    let e = refusal(&root).to_string();
    assert!(e.contains("has format 1 and requires reader 1"), "{e}");
    assert!(e.contains("sparkles dump"), "{e}");
    // a dataset that requires a pre-release reader
    edit_dataset(&|v| v["minimumReader"] = 4.into());
    let e = refusal(&root).to_string();
    assert!(
        e.contains("requires reader 4") && e.contains("sparkles dump"),
        "{e}"
    );
    // a newer dataset is refused as newer, not with dump and reload
    edit_dataset(&|v| v["format"] = 3.into());
    let e = refusal(&root).to_string();
    assert!(
        e.contains("has format 3") && e.contains("newer release"),
        "{e}"
    );
    assert!(!e.contains("sparkles dump"), "{e}");
    std::fs::write(&dataset, &original).unwrap();
    drop(Store::open(&root, crate::flat_options()).unwrap());

    // the pre-release index formats, and a format 5 generation without its vocab.idx
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let gen_dir = root.join(current.trim());
    let meta = gen_dir.join("meta.json");
    let original_meta = std::fs::read(&meta).unwrap();
    let mut m: serde_json::Value = serde_json::from_slice(&original_meta).unwrap();
    assert_eq!(m["format_version"], 5);
    assert_eq!(m["features"], serde_json::json!(["vocab-idx-digest"]));
    for format in [2, 3, 4] {
        m["format_version"] = format.into();
        std::fs::write(&meta, serde_json::to_vec(&m).unwrap()).unwrap();
        let e = refusal(&root).to_string();
        assert!(e.contains(&format!("index version {format}")), "{e}");
        assert!(
            e.contains("reads versions 5, 6 and 7") && e.contains("sparkles dump"),
            "{e}"
        );
    }
    m["format_version"] = 5.into();
    m.as_object_mut().unwrap().remove("features");
    std::fs::write(&meta, serde_json::to_vec(&m).unwrap()).unwrap();
    let e = refusal(&root);
    assert!(matches!(e, sparkles_core::Error::Corrupt(_)), "{e}");
    assert!(e.to_string().contains("features is missing"), "{e}");
    std::fs::write(&meta, &original_meta).unwrap();
    let idx = gen_dir.join("vocab.idx");
    let original_idx = std::fs::read(&idx).unwrap();
    std::fs::remove_file(&idx).unwrap();
    let e = refusal(&root);
    assert!(matches!(e, sparkles_core::Error::Corrupt(_)), "{e}");
    assert!(
        e.to_string()
            .contains("requires the sparse vocabulary index"),
        "{e}"
    );
    std::fs::write(&idx, &original_idx).unwrap();
    drop(Store::open(&root, crate::flat_options()).unwrap());

    // a delta vocabulary of the entries alone, without the framed header
    let delta = gen_dir.join("delta.vocab");
    let original_delta = std::fs::read(&delta).unwrap();
    std::fs::write(&delta, [&7u32.to_le_bytes()[..], b"<urn:a>"].concat()).unwrap();
    let e = refusal(&root).to_string();
    assert!(
        e.contains("delta-vocab version 1") && e.contains("sparkles dump"),
        "{e}"
    );
    std::fs::write(&delta, &original_delta).unwrap();
    drop(Store::open(&root, crate::flat_options()).unwrap());

    // a headerless log: the records of a committed transaction without the header record
    let wal = gen_dir.join("wal.log");
    let original_wal = std::fs::read(&wal).unwrap();
    assert!(
        original_wal.len() > 33,
        "the log holds records after its header"
    );
    std::fs::write(&wal, &original_wal[33..]).unwrap();
    let e = refusal(&root).to_string();
    assert!(
        e.contains("wal version 0") && e.contains("sparkles dump"),
        "{e}"
    );
    std::fs::write(&wal, &original_wal).unwrap();
    drop(Store::open(&root, crate::flat_options()).unwrap());
}

/// A header record that a crash at the log's creation tore, an empty file, zeros or a
/// few bytes of the header, reads as an empty log that the open creates again, and the
/// next commit survives a reopen. A zeroed header with records after it is damage, not a
/// torn creation, and is refused as corrupt. A headerless log with records is the
/// pre-release form, which the migration plan refuses with dump and reload.
#[test]
fn a_torn_log_header_is_recreated_and_a_zeroed_one_with_records_is_corrupt() {
    for torn in [&[][..], &[0u8; 33][..], &b"\x89SPKWAL\n\x01"[..]] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("db");
        drop(Store::open(&root, StoreOptions::default()).unwrap());
        let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
        let wal = root.join(current.trim()).join("wal.log");
        std::fs::write(&wal, torn).unwrap();
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(s.head_commit().seq, 0);
        update(
            &s,
            "INSERT DATA { <http://ex.org/s> <http://ex.org/p> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
        drop(s);
        let bytes = std::fs::read(&wal).unwrap();
        assert_eq!(
            &bytes[..8],
            b"\x89SPKWAL\n",
            "the log starts with its header again"
        );
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        assert_eq!(s.head_commit().seq, 1);
        assert_eq!(s.snapshot().len(), 1);
        drop(s);
        assert_clean(&root);
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    {
        let s = Store::open(&root, StoreOptions::default()).unwrap();
        update(
            &s,
            "INSERT DATA { <http://ex.org/s> <http://ex.org/p> 1 }",
            &QueryOptions::default(),
        )
        .unwrap();
    }
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    let wal = root.join(current.trim()).join("wal.log");
    let good = std::fs::read(&wal).unwrap();
    let mut zeroed = good.clone();
    zeroed[..33].fill(0);
    std::fs::write(&wal, &zeroed).unwrap();
    let e = Store::open(&root, StoreOptions::default()).err().unwrap();
    assert!(matches!(e, sparkles_core::Error::Corrupt(_)), "{e}");
    assert!(e.to_string().contains("header record is zeros"), "{e}");
    assert_eq!(
        std::fs::read(&wal).unwrap(),
        zeroed,
        "the refusal changed the log"
    );
    std::fs::write(&wal, &good[33..]).unwrap();
    let plan = sparkles_core::migrate::plan(&root).unwrap();
    assert!(!plan.in_window(), "{plan:?}");
    assert!(
        plan.refused
            .iter()
            .any(|r| r.contains("wal version 0") && r.contains("sparkles dump")),
        "{:?}",
        plan.refused
    );
    assert!(plan.steps.is_empty());
    std::fs::write(&wal, &good).unwrap();
    assert_eq!(
        Store::open(&root, StoreOptions::default())
            .unwrap()
            .head_commit()
            .seq,
        1
    );
}

const LISTING: &str = "SELECT ?p (COUNT(DISTINCT ?s) AS ?n) WHERE { ?s ?p ?o } GROUP BY ?p";

fn listing(
    snap: &std::sync::Arc<sparkles_core::store::Snapshot>,
    opt: sparkles_core::sparql::ctx::Optimizations,
) -> (Vec<String>, bool) {
    let r = sparkles_core::sparql::query(
        snap.clone(),
        LISTING,
        &QueryOptions {
            optimizations: Some(opt),
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    fn uses(p: &sparkles_core::sparql::exec::PlanInfo) -> bool {
        p.operator == "PatternCount" || p.children.iter().any(uses)
    }
    let mut rows: Vec<String> = r
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| format!("{r:?}"))
        .collect();
    rows.sort();
    (rows, uses(r.plan()))
}

fn same_predicate_listing(snap: &std::sync::Arc<sparkles_core::store::Snapshot>) {
    use sparkles_core::sparql::ctx::Optimizations;
    let (fast, used) = listing(snap, Optimizations::ALL);
    let (slow, _) = listing(snap, Optimizations::NONE);
    assert_eq!(fast, slow);
    assert_eq!(used, snap.generation.patterns.file.is_some());
}

/// A pattern file of a newer version is not used: the database opens, queries read the
/// permutations, `check` warns, and the next full compaction writes the current version.
/// The dataset is `flat`, since a `partitioned` directory records the digest of the file
/// and a full check reports the edited bytes as damage.
#[test]
fn a_newer_pattern_file_is_not_used() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    two_generation_database(&root, crate::flat_options());
    let s = Store::open(&root, crate::flat_options()).unwrap();
    s.compact().unwrap();
    let gen_dir = s.snapshot().generation.dir.clone().unwrap();
    drop(s);
    let path = gen_dir.join(sparkles_core::patterns::FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let r = check(&root, &CheckOptions { quick: false }).unwrap();
    let c = r.get("patterns").unwrap();
    assert_eq!(c.status, Status::Warning, "{}", r.to_text());
    assert!(r.to_text().contains("version 99"), "{}", r.to_text());
    let s = Store::open(&root, crate::flat_options()).unwrap();
    let snap = s.snapshot();
    assert!(snap.generation.patterns.file.is_none());
    assert!(
        snap.generation
            .patterns
            .missing
            .as_deref()
            .unwrap()
            .contains("version 99")
    );
    same_predicate_listing(&snap);
    drop(snap);
    s.compact().unwrap();
    assert!(s.snapshot().generation.patterns.file.is_some());
    same_predicate_listing(&s.snapshot());
}

/// A reifier index of a newer version is not used: the database opens, claim lookups fall
/// back to scanning, `check` warns, and the next compaction writes the current version.
#[test]
fn a_newer_reifier_file_is_not_used() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let s = Store::open(&root, crate::flat_options()).unwrap();
    let reifies = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
    sparkles_core::sparql::update::update(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:g> {{ <urn:c1> <{reifies}> <<( <urn:e> <urn:p> <urn:o> )>> }} }}"),
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    s.compact().unwrap();
    assert!(s.snapshot().generation.reifiers.file.is_some());
    let gen_dir = s.snapshot().generation.dir.clone().unwrap();
    drop(s);

    // Full check passes on a valid reifier index
    let r = check(&root, &CheckOptions { quick: false }).unwrap();
    let c = r.get("reifiers").unwrap();
    assert_eq!(c.status, Status::Ok, "{}", r.to_text());

    // Rewrite version to 99: check warns, open leaves it unused and falls back cleanly
    let path = gen_dir.join(sparkles_core::reifiers::FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&path, &bytes).unwrap();
    let r = check(&root, &CheckOptions { quick: false }).unwrap();
    let c = r.get("reifiers").unwrap();
    assert_eq!(c.status, Status::Warning, "{}", r.to_text());
    assert!(r.to_text().contains("version 99"), "{}", r.to_text());

    let s = Store::open(&root, crate::flat_options()).unwrap();
    let snap = s.snapshot();
    assert!(snap.generation.reifiers.file.is_none());
    assert!(!snap.generation.reifiers.is_indexed());
    assert!(
        snap.generation
            .reifiers
            .missing
            .as_deref()
            .unwrap()
            .contains("version 99")
    );
    let prep =
        sparkles_core::access::Preparation::new(sparkles_core::task::Control::none(), 16 << 20)
            .unwrap();
    let mut reads = sparkles_core::evidence::write::Reads::new(&prep, &snap);
    let mut held = prep.reserve(0).unwrap();
    let wanted: std::collections::BTreeSet<String> = ["urn:e".to_string()].into();
    let (rows, more) = reads
        .reifiers_about(reifies, "urn:g", &wanted, 100, &mut held)
        .unwrap();
    assert!(!more);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].as_str(), "urn:c1");
    drop(reads);
    drop(held);
    drop(snap);

    // Next compaction rebuilds version 1
    s.compact().unwrap();
    assert!(s.snapshot().generation.reifiers.file.is_some());
    assert!(s.snapshot().generation.reifiers.is_indexed());
}

/// A payload-corrupted `reifiers.bin` with valid header/footer framing and entry count
/// cannot attach an unrelated claim; runtime open verifies integrity and falls back to
/// scanning, and `sparkles check` reports metadata mismatches in both quick and full modes.
#[test]
fn damaged_reifier_payload_and_metadata_mismatch_fall_back_and_fail_check() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let s = Store::open(&root, crate::flat_options()).unwrap();
    let reifies = "http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies";
    sparkles_core::sparql::update::update(
        &s,
        &format!(
            "INSERT DATA {{ GRAPH <urn:g> {{\
             <urn:c1> <{reifies}> <<( <urn:e1> <urn:p> <urn:o1> )>> .\
             <urn:c2> <{reifies}> <<( <urn:e2> <urn:p> <urn:o2> )>> . }} }}"
        ),
        &sparkles_core::sparql::QueryOptions::default(),
    )
    .unwrap();
    s.compact().unwrap();
    let gen_dir = s.snapshot().generation.dir.clone().unwrap();
    let c1_id = s.snapshot().lookup_iri("urn:c1").unwrap().0;
    let c2_id = s.snapshot().lookup_iri("urn:c2").unwrap().0;
    drop(s);

    let reif_path = gen_dir.join(sparkles_core::reifiers::FILE);
    let orig_reif = std::fs::read(&reif_path).unwrap();
    let meta_path = gen_dir.join("meta.json");
    let orig_meta = std::fs::read(&meta_path).unwrap();

    // 1. Shape-preserving payload tamper: replace c1's reifier ID with c2's while keeping
    // header, footer framing, and entry count valid.
    let mut tampered = orig_reif.clone();
    let mut replaced = 0usize;
    let entries = u64::from_le_bytes(tampered[16..24].try_into().unwrap()) as usize;
    for i in 0..entries {
        let off = 32 + i * 32;
        let reifier = u64::from_le_bytes(tampered[off + 16..off + 24].try_into().unwrap());
        if reifier == c1_id {
            tampered[off + 16..off + 24].copy_from_slice(&c2_id.to_le_bytes());
            replaced += 1;
        }
    }
    assert!(replaced > 0);
    std::fs::write(&reif_path, &tampered).unwrap();

    // Full check reports checksum damage.
    let r = check(&root, &CheckOptions { quick: false }).unwrap();
    assert_eq!(
        r.get("reifiers").unwrap().status,
        Status::Error,
        "{}",
        r.to_text()
    );

    // Runtime open rejects the damaged sidecar, falls back to scanning, and returns only c1.
    let s = Store::open(&root, crate::flat_options()).unwrap();
    let snap = s.snapshot();
    assert!(snap.generation.reifiers.file.is_none());
    assert!(!snap.generation.reifiers.is_indexed());
    assert!(
        snap.generation
            .reifiers
            .missing
            .as_deref()
            .unwrap()
            .contains("checksum")
    );
    let prep =
        sparkles_core::access::Preparation::new(sparkles_core::task::Control::none(), 16 << 20)
            .unwrap();
    let mut reads = sparkles_core::evidence::write::Reads::new(&prep, &snap);
    let mut held = prep.reserve(0).unwrap();
    let wanted: std::collections::BTreeSet<String> = ["urn:e1".to_string()].into();
    let (rows, more) = reads
        .reifiers_about(reifies, "urn:g", &wanted, 100, &mut held)
        .unwrap();
    assert!(!more);
    assert_eq!(
        rows.iter().map(|n| n.as_str()).collect::<Vec<_>>(),
        vec!["urn:c1"]
    );
    drop(reads);
    drop(held);
    drop(snap);
    drop(s);

    // 2. Restore valid reifiers.bin, tamper meta.json reifiers.entries independently.
    std::fs::write(&reif_path, &orig_reif).unwrap();
    let mut meta: serde_json::Value = serde_json::from_slice(&orig_meta).unwrap();
    meta["reifiers"]["entries"] = serde_json::json!(entries as u64 + 1);
    std::fs::write(&meta_path, serde_json::to_vec_pretty(&meta).unwrap()).unwrap();

    // Both quick and full checks report the metadata mismatch.
    for quick in [true, false] {
        let r = check(&root, &CheckOptions { quick }).unwrap();
        assert_eq!(
            r.get("reifiers").unwrap().status,
            Status::Error,
            "quick={quick}: {}",
            r.to_text()
        );
    }
    let s = Store::open(&root, crate::flat_options()).unwrap();
    assert!(s.snapshot().generation.reifiers.file.is_none());
    assert!(!s.snapshot().generation.reifiers.is_indexed());
    assert!(s.snapshot().generation.reifiers.missing.is_some());
    drop(s);

    // 3. Missing recorded sidecar: check warns and runtime falls back.
    std::fs::write(&meta_path, &orig_meta).unwrap();
    std::fs::remove_file(&reif_path).unwrap();
    let r = check(&root, &CheckOptions { quick: true }).unwrap();
    assert_eq!(
        r.get("reifiers").unwrap().status,
        Status::Warning,
        "{}",
        r.to_text()
    );
    let s = Store::open(&root, crate::flat_options()).unwrap();
    assert!(!s.snapshot().generation.reifiers.is_indexed());
    assert!(s.snapshot().generation.reifiers.missing.is_some());
    drop(s);

    // 3b. Missing sidecar with contradictory format-zero metadata and nonzero counts:
    // checker still warns and runtime still reports the missing file.
    let mut zero_fmt: serde_json::Value = serde_json::from_slice(&orig_meta).unwrap();
    zero_fmt["reifiers"] = serde_json::json!({"format": 0, "entries": 4, "bytes": 184});
    std::fs::write(&meta_path, serde_json::to_vec_pretty(&zero_fmt).unwrap()).unwrap();
    let r = check(&root, &CheckOptions { quick: true }).unwrap();
    assert_eq!(
        r.get("reifiers").unwrap().status,
        Status::Warning,
        "{}",
        r.to_text()
    );
    let s = Store::open(&root, crate::flat_options()).unwrap();
    assert!(!s.snapshot().generation.reifiers.is_indexed());
    assert!(s.snapshot().generation.reifiers.missing.is_some());
    drop(s);

    // 4. Legacy pre-index metadata (no `reifiers` field, no sidecar): opens with fallback and no warning.
    let mut legacy: serde_json::Value = serde_json::from_slice(&orig_meta).unwrap();
    legacy.as_object_mut().unwrap().remove("reifiers");
    std::fs::write(&meta_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let r = check(&root, &CheckOptions { quick: true }).unwrap();
    assert_eq!(
        r.get("reifiers").unwrap().status,
        Status::Ok,
        "{}",
        r.to_text()
    );
    let s = Store::open(&root, crate::flat_options()).unwrap();
    assert!(!s.snapshot().generation.reifiers.is_indexed());
    assert!(s.snapshot().generation.reifiers.missing.is_none());
}

// ---------------------------------------------------------- refused datasets ------

/// A closed database whose `dataset.json` another release of this format wrote, without
/// a `writtenBy`. A write-open by this build would change it.
fn old_stamped_database(root: &Path) {
    drop(Store::open(root, StoreOptions::default()).unwrap());
    let path = root.join("dataset.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    v.as_object_mut().unwrap().remove("writtenBy");
    std::fs::write(&path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
}

#[test]
fn a_refused_open_changes_no_files() {
    let newer = [
        "compaction.json",
        "describe.json",
        "history.json",
        "quota.json",
        "branches.json",
        "rdfs.json",
        "reasoning.json",
        "query-reasoning.json",
    ]
    .map(|name| {
        let setting = sparkles_core::formats::settings_file(name).unwrap();
        let mut content = serde_json::json!({(setting.member): setting.writes + 1});
        if name == "rdfs.json" {
            content["graph"] = "default".into();
        }
        (name, content)
    });
    let mut failures = Vec::new();
    // History format 2 also requires a dataset with configuration history enabled.
    let unactivated = ("history.json", serde_json::json!({"format": 2}));
    for (name, content) in newer.iter().chain([&unactivated]) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("db");
        old_stamped_database(&root);
        let before = std::fs::read(root.join("dataset.json")).unwrap();
        std::fs::write(root.join(name), serde_json::to_vec(content).unwrap()).unwrap();
        match Store::open(&root, StoreOptions::default()) {
            Err(sparkles_core::error::Error::Unsupported(_)) => {}
            Err(e) => failures.push(format!("{name}: {e:?} is not Unsupported")),
            Ok(_) => failures.push(format!("{name}: the open succeeded")),
        }
        if std::fs::read(root.join("dataset.json")).unwrap() != before {
            failures.push(format!("{name}: dataset.json changed"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn a_newer_informational_file_does_not_refuse() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    old_stamped_database(&root);
    for (name, body) in [
        ("origin.json", r#"{"originFormat": 9}"#),
        ("restore.json", r#"{"restoreFormat": 9}"#),
    ] {
        std::fs::write(root.join(name), body).unwrap();
        drop(Store::open(&root, StoreOptions::default()).unwrap());
    }
}

fn find_files(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p)
            } else if p.file_name().unwrap() == name {
                out.push(p)
            }
        }
    }
    out
}

/// A database with a sealed generation and a current one, each with a headered log.
fn two_generation_database(root: &Path, options: StoreOptions) {
    let s = Store::open(root, options).unwrap();
    update(
        &s,
        "INSERT DATA { <http://e/a> <http://e/p> 1 }",
        &QueryOptions::default(),
    )
    .unwrap();
    s.compact().unwrap();
    update(
        &s,
        "INSERT DATA { <http://e/a> <http://e/p> 2 }",
        &QueryOptions::default(),
    )
    .unwrap();
}

fn open_err(root: &Path) -> String {
    match Store::open(root, StoreOptions::default()) {
        Ok(_) => "opened".into(),
        Err(sparkles_core::error::Error::Unsupported(m)) => format!("Unsupported({m})"),
        Err(e) => format!("other: {e:?}"),
    }
}

/// A newer log header may use the bytes after its version: the version is read first,
/// so the log is refused as newer, not reported as damaged.
#[test]
fn a_newer_wal_header_with_a_used_tail_is_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    two_generation_database(&root, StoreOptions::default());
    let wals: Vec<_> = find_files(&root, "wal.log")
        .into_iter()
        .filter(|p| std::fs::read(p).unwrap().first() == Some(&0x89))
        .collect();
    assert!(!wals.is_empty(), "no headered log");
    for p in &wals {
        let mut b = std::fs::read(p).unwrap();
        b[8..12].copy_from_slice(&2u32.to_le_bytes());
        b[12] = 1; // a flag a version 2 header might define
        std::fs::write(p, b).unwrap();
    }
    let r = open_err(&root);
    let plan = sparkles_core::migrate::plan(&root);
    assert!(r.starts_with("Unsupported"), "open: {r}; plan: {plan:?}");
    let plan = plan.expect("migrate --check plan failed");
    assert!(!plan.refused.is_empty(), "plan refuses nothing");
}

/// A newer `meta.json` may drop members this build needs: the version is read first, so
/// the generation is refused as newer, not reported as damaged.
#[test]
fn a_newer_index_meta_in_a_new_shape_is_unsupported() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    two_generation_database(&root, StoreOptions::default());
    for p in &find_files(&root, "meta.json") {
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
        v["format_version"] = 8.into();
        v.as_object_mut().unwrap().remove("created");
        v.as_object_mut().unwrap().remove("quads");
        std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
    }
    let r = open_err(&root);
    let plan = sparkles_core::migrate::plan(&root);
    assert!(r.starts_with("Unsupported"), "open: {r}; plan: {plan:?}");
    let plan = plan.expect("migrate --check plan failed");
    assert!(!plan.refused.is_empty(), "plan refuses nothing");
}

/// A `meta.json` without a usable version is damaged, and `migrate --check` reports it
/// as a refusal instead of failing.
#[test]
fn an_index_meta_without_a_version_is_corrupt() {
    for bad in [
        serde_json::json!("2"),
        serde_json::json!(-1),
        serde_json::Value::Null,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("db");
        two_generation_database(&root, StoreOptions::default());
        for p in &find_files(&root, "meta.json") {
            let mut v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
            if bad.is_null() {
                v.as_object_mut().unwrap().remove("format_version");
            } else {
                v["format_version"] = bad.clone();
            }
            std::fs::write(p, serde_json::to_vec(&v).unwrap()).unwrap();
        }
        match Store::open(&root, StoreOptions::default()) {
            Err(sparkles_core::error::Error::Corrupt(_)) => {}
            Err(e) => panic!("{bad}: {e:?}"),
            Ok(_) => panic!("{bad}: opened"),
        }
        let plan = sparkles_core::migrate::plan(&root).expect("plan failed");
        assert!(!plan.refused.is_empty(), "{bad}: plan refuses nothing");
    }
}

/// A managed-graph registry this build cannot enforce does not refuse the open: the
/// dataset stays readable, and every write fails closed (spec C25 §7).
#[test]
fn a_newer_managed_registry_refuses_writes_not_the_open() {
    use sparkles_core::managed::{OwnerEntry, OwnerKind};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("db");
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    let settings = br#"{"format":1,"profile":1}"#;
    s.enable_managed(
        OwnerKind::Evidence,
        OwnerEntry::for_settings(1, vec!["urn:m".into()], settings),
        settings,
    )
    .unwrap();
    drop(s);
    let v = sparkles_core::commit::read_dataset_versions(&root)
        .unwrap()
        .unwrap();
    assert_eq!(v.minimum_reader, 6);
    std::fs::write(
        root.join("managed.json"),
        r#"{"format": 3, "revision": 9, "owners": {}}"#,
    )
    .unwrap();
    assert!(sparkles_core::formats::check_dataset_dir(&root).is_ok());
    let s = Store::open(&root, StoreOptions::default()).unwrap();
    sparkles_core::sparql::query(s.snapshot(), "ASK { ?s ?p ?o }", &QueryOptions::default())
        .unwrap();
    match update(
        &s,
        "INSERT DATA { <urn:a> <urn:p> 1 }",
        &QueryOptions::default(),
    ) {
        Err(sparkles_core::error::Error::Managed(m)) => assert_eq!(m.code, "managed-unavailable"),
        r => panic!("{r:?}"),
    }
}

#[test]
fn every_permutation_decodes_the_same_generation_after_reopen() {
    use sparkles_core::index::Perm;
    use sparkles_core::store::{CompactOptions, PartialMode};
    use sparkles_core::vocab::VocabRank;

    // `partitioned` rotates labels and can insert between grid points. Compare the
    // decoded rows, and check ranks against their own generation only.
    let rows = |store: &Store, perm: Perm| {
        let snap = store.snapshot();
        let keys = snap.scan_keys(perm, &[]).unwrap();
        assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        let mut rows = keys
            .iter()
            .map(|k| snap.quad_to_terms(&perm.to_quad(k)).unwrap().to_string())
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };
    let initial = r#"PREFIX ex: <urn:>
        INSERT DATA { ex:s ex:p 42, "042"^^<http://www.w3.org/2001/XMLSchema#integer> .
        ex:r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( ex:s ex:p 42 )>> .
        GRAPH ex:g { ex:z ex:p ex:s } }"#;
    let delta = "INSERT DATA { GRAPH <urn:g> { <urn:zz> <urn:p> <urn:s> } }";
    let memory = Store::in_memory(StoreOptions::default());
    for command in [initial, delta] {
        update(&memory, command, &QueryOptions::default()).unwrap();
    }
    let expected = rows(&memory, Perm::Spo);
    assert_eq!(expected.len(), 5);
    for format6 in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let open = || Store::open(dir.path(), crate::flat_options()).unwrap();
        let store = open();
        for (command, partial) in [(initial, PartialMode::Off), (delta, PartialMode::Always)] {
            update(&store, command, &QueryOptions::default()).unwrap();
            let report = store
                .compact_with(&CompactOptions {
                    format6,
                    partial: Some(partial),
                    ..Default::default()
                })
                .unwrap();
            if partial == PartialMode::Always {
                assert_eq!(report.mode, "partial", "format6={format6}: {report:?}");
            }
        }
        let verify = |store: &Store| {
            let snap = store.snapshot();
            let g = &snap.generation;
            assert_eq!(g.meta.directory.is_some(), format6);
            assert_eq!(g.stats.quads, expected.len() as u64);
            assert_eq!(g.meta.terms, g.vocab.len());
            for rank in (0..g.meta.terms).map(VocabRank) {
                let id = g.vocab.id_at(rank).unwrap();
                assert_eq!(g.vocab.rank(id), Some(rank));
                assert_eq!(g.vocab.find_id(&g.vocab.get(rank).unwrap()), Some(id));
            }
            for perm in Perm::ALL {
                assert_eq!(rows(store, perm), expected, "{perm:?}, format6={format6}");
            }
        };
        verify(&store);
        drop(store);
        verify(&open());
        assert_clean(dir.path());
    }
}
