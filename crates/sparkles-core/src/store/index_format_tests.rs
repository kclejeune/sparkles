//! The index format of a new dataset, and the datasets that keep another one.

use super::compaction::in_writer_profile;
use super::*;
use crate::builder::{BuildOptions, FEATURE_FSST_VOCAB, IndexFormat, MIN_PLAN_BYTES, VocabCodec};
use crate::io::{RdfFormat, Source};
use crate::sparql::QueryOptions;
use crate::sparql::update::update;

const DATA: &str = "<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> \"x\" <urn:g> .\n";

/// The process-wide writer switches and `SPARKLES_INDEX_FORMAT` select another layout.
fn default_writer() -> bool {
    *crate::format6::DEFAULT_GSPO == crate::format6::DefaultGspo::New
        && !*crate::format6::runs::WRITE
        && IndexFormat::process_default() == IndexFormat::Partitioned
}

/// Whether this process writes the default profile, without packed columns, which need a
/// later reader. When it does not, the current test has run in a child process that does.
fn in_default_profile() -> bool {
    const CHILD: &str = "SPARKLES_TEST_DEFAULT_PROFILE";
    const PACKED: &str = "SPARKLES_FORMAT6_BP128";
    if default_writer() && std::env::var_os(PACKED).as_deref() != Some("1".as_ref()) {
        return true;
    }
    // A child that did not get its profile would start another one without end.
    assert!(
        std::env::var_os(CHILD).is_none(),
        "the default profile did not take effect"
    );
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(CHILD, "1")
        .env_remove(PACKED)
        .env_remove("SPARKLES_FORMAT6_DEFAULT_GSPO")
        .env_remove("SPARKLES_FORMAT7_LSM")
        .env_remove("SPARKLES_INDEX_FORMAT")
        .status()
        .unwrap();
    assert!(status.success());
    false
}

fn bulk(format: Option<IndexFormat>) -> StoreOptions {
    StoreOptions {
        bulk_threshold: 0,
        build: BuildOptions {
            index_format: format,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn source(data: &str) -> Source {
    Source::from_bytes(data.as_bytes().to_vec(), RdfFormat::NQuads, None)
}

fn insert(s: &Store, subject: &str) {
    update(
        s,
        &format!("INSERT DATA {{ <{subject}> <urn:p> <urn:new> }}"),
        &QueryOptions::default(),
    )
    .unwrap();
}

fn format(s: &Store) -> u32 {
    s.snapshot().generation.meta.format_version
}

fn reader(root: &Path) -> u32 {
    commit::read_dataset_versions(root)
        .unwrap()
        .unwrap()
        .minimum_reader
}

fn dump(s: &Store) -> Vec<String> {
    let mut out = Vec::new();
    s.dump_nquads(&mut out).unwrap();
    let mut rows: Vec<String> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    rows.sort();
    rows
}

/// A full check finds nothing, and a reopened store holds `expected`.
fn sound(root: &Path, expected: &[String]) {
    let report = crate::check::check(root, &crate::check::CheckOptions { quick: false }).unwrap();
    assert_eq!(report.errors, 0, "{report:?}");
    assert_eq!(dump(&Store::open(root, bulk(None)).unwrap()), expected);
}

#[test]
fn formats_are_selected_by_name_or_by_the_number_they_record() {
    use IndexFormat::{Flat, Lsm, Partitioned};
    for (format, name, number) in [
        (Flat, "flat", 5),
        (Partitioned, "partitioned", 6),
        (Lsm, "lsm", 7),
    ] {
        assert_eq!(IndexFormat::parse(name), Some(format));
        assert_eq!(IndexFormat::parse(&number.to_string()), Some(format));
        assert_eq!(format.name(), name);
        assert_eq!(format.to_string(), name);
        assert_eq!(format.format_version(), number);
    }
    for other in ["", "4", "8", "06", "Flat", "format6"] {
        assert_eq!(IndexFormat::parse(other), None, "{other}");
    }
    assert_eq!(IndexFormat::default(), Partitioned);
}

/// The `lsm` writer is a process-wide choice, so one store cannot ask for it.
#[test]
fn one_store_cannot_select_lsm() {
    if *crate::format6::runs::WRITE {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let refused = Store::open(&root, bulk(Some(IndexFormat::Lsm)));
    assert!(matches!(refused, Err(Error::Unsupported(_))));
    assert!(!root.exists(), "the refusal created a dataset");
}

#[test]
fn a_new_dataset_is_partitioned_by_bulk_load_and_by_compaction() {
    if !default_writer() {
        return;
    }
    for by_load in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), bulk(None)).unwrap();
        // the empty first generation is flat and leaves the reader floor alone
        assert_eq!(format(&s), crate::builder::FORMAT_VERSION);
        assert!(reader(dir.path()) < 15);
        if by_load {
            s.load(&[source(DATA)]).unwrap();
        } else {
            insert(&s, "urn:first");
            s.compact().unwrap();
        }
        assert_eq!(format(&s), 6, "by_load={by_load}");
        // the loaded data holds a named graph and the inserted triple does not
        assert_eq!(s.snapshot().generation.meta.virtual_gspo(), !by_load);
        assert!(reader(dir.path()) >= 15);
        // later loads and compactions keep the layout
        s.load(&[source("<urn:c> <urn:p> <urn:d> .\n")]).unwrap();
        assert_eq!(format(&s), 6);
        insert(&s, "urn:later");
        s.compact().unwrap();
        assert_eq!(format(&s), 6);
        assert!(s.snapshot().delta.is_empty());
        let expected = dump(&s);
        drop(s);
        sound(dir.path(), &expected);
    }
}

/// The first partitioned build of a new dataset without named graphs leaves GSPO to SPO,
/// by a load, a compaction and an import. A partial compaction keeps that, the first named
/// graph writes GSPO, and a dataset that has it keeps it.
#[test]
fn a_default_graph_dataset_omits_gspo_until_it_holds_a_named_graph() {
    if !default_writer() {
        return;
    }
    let only_default = "<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> \"x\" .\n";
    let virtual_gspo = |s: &Store| s.snapshot().generation.meta.virtual_gspo();
    let gspo_files = |s: &Store| {
        std::fs::read_dir(s.snapshot().generation.dir.as_ref().unwrap())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_str().unwrap().starts_with("gspo")
            })
            .count()
    };
    for by in ["load", "compact", "import"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let mut s = Store::open(&root, bulk(None)).unwrap();
        match by {
            "compact" => {
                insert(&s, "urn:first");
                s.compact().unwrap();
            }
            _ => {
                s.load(&[source(only_default)]).unwrap();
            }
        }
        if by == "import" {
            let mut bytes = Vec::new();
            s.export_archive(&mut bytes, &Default::default()).unwrap();
            let import = dir.path().join("import");
            Store::import_archive(bytes.as_slice(), &import, &bulk(None), &Default::default())
                .unwrap();
            s = Store::open(&import, bulk(None)).unwrap();
        }
        let root = s.root().unwrap().to_path_buf();
        assert_eq!((format(&s), virtual_gspo(&s)), (6, true), "{by}");
        assert_eq!(gspo_files(&s), 0, "{by}");
        assert_eq!(reader(&root), crate::format6::DEFAULT_GSPO_READER, "{by}");
        let g = s.snapshot().generation.clone();
        assert_eq!(
            g.rebuilt_bytes(),
            g.disk_bytes() + g.perm(Perm::Spo).disk_bytes()
        );
        drop(g);

        insert(&s, "urn:later");
        assert_eq!(s.compact_with(&always()).unwrap().mode, "partial", "{by}");
        assert!(virtual_gspo(&s), "{by}");
        let expected = dump(&s);
        drop(s);
        sound(&root, &expected);

        let s = Store::open(&root, bulk(None)).unwrap();
        update(
            &s,
            "INSERT DATA { GRAPH <urn:g> { <urn:c> <urn:p> <urn:d> } }",
            &QueryOptions::default(),
        )
        .unwrap();
        assert_eq!(s.compact_with(&always()).unwrap().mode, "full", "{by}");
        assert!(!virtual_gspo(&s), "{by}");
        assert!(gspo_files(&s) > 0, "{by}");
        update(&s, "DROP GRAPH <urn:g>", &QueryOptions::default()).unwrap();
        for partial in [PartialMode::Always, PartialMode::Off] {
            insert(&s, &format!("urn:last-{partial:?}"));
            s.compact_with(&CompactOptions {
                partial: Some(partial),
                ..Default::default()
            })
            .unwrap();
            assert!(!virtual_gspo(&s), "{by}: a build keeps physical GSPO");
        }
        let expected = dump(&s);
        drop(s);
        sound(&root, &expected);
    }
}

/// A partitioned base written with physical GSPO, as every release before virtual GSPO
/// became the default wrote it, keeps that order and its reader floor.
#[test]
fn a_physical_gspo_base_is_not_converted() {
    const ROOT: &str = "SPARKLES_TEST_PHYSICAL_GSPO_ROOT";
    if let Some(root) = std::env::var_os(ROOT) {
        let s = Store::open(Path::new(&root), bulk(None)).unwrap();
        s.load(&[source("<urn:a> <urn:p> <urn:b> .\n")]).unwrap();
        assert!(!s.snapshot().generation.meta.virtual_gspo());
        return;
    }
    if !default_writer() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap()])
        .env(ROOT, &root)
        .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "0")
        .status()
        .unwrap();
    assert!(status.success());
    let floor = reader(&root);
    assert!(floor < crate::format6::DEFAULT_GSPO_READER);
    let s = Store::open(&root, bulk(None)).unwrap();
    for partial in [PartialMode::Always, PartialMode::Off] {
        insert(&s, &format!("urn:{partial:?}"));
        s.compact_with(&CompactOptions {
            partial: Some(partial),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(format(&s), 6);
        assert!(!s.snapshot().generation.meta.virtual_gspo(), "{partial:?}");
    }
    s.load(&[source("<urn:c> <urn:p> <urn:d> .\n")]).unwrap();
    assert!(!s.snapshot().generation.meta.virtual_gspo());
    assert_eq!(reader(&root), floor);
    let expected = dump(&s);
    drop(s);
    sound(&root, &expected);
}

/// A flat dataset that needs reader 17 still needs no later one once it is converted.
#[test]
fn a_converted_flat_dataset_keeps_its_reader_floor() {
    if !in_default_profile() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), bulk(Some(IndexFormat::Flat))).unwrap();
    s.load(&[source("<urn:a> <urn:p> <urn:b> .\n")]).unwrap();
    assert_eq!(reader(dir.path()), crate::builder::binary::READER);
    s.compact_with(&CompactOptions::new().with_format6(true))
        .unwrap();
    assert_eq!(format(&s), 6);
    assert!(!s.snapshot().generation.meta.virtual_gspo());
    assert_eq!(reader(dir.path()), crate::builder::binary::READER);
    let expected = dump(&s);
    drop(s);
    sound(dir.path(), &expected);
}

/// A branch can stay linked to the empty flat generation of a dataset whose main line an
/// earlier writer built with physical GSPO. The first build of the branch keeps the
/// readers of that family, and only the conversion switch raises them.
#[test]
fn a_branch_of_an_empty_base_keeps_the_reader_floor_of_its_family() {
    const ROOT: &str = "SPARKLES_TEST_PHYSICAL_FAMILY_ROOT";
    const PHASE: &str = "SPARKLES_TEST_PHYSICAL_FAMILY_PHASE";
    let physical = crate::builder::binary::READER;
    let branches = ["compacted", "loaded", "converted"];
    if let Some(root) = std::env::var_os(ROOT) {
        let root = Path::new(&root);
        let s = Store::open(root, bulk(None)).unwrap();
        if std::env::var(PHASE).unwrap() == "build" {
            for name in branches {
                s.create_branch(name, &Default::default()).unwrap();
            }
            s.load(&[source("<urn:a> <urn:p> <urn:b> .\n")]).unwrap();
            assert_eq!(format(&s), 6);
            assert!(!s.snapshot().generation.meta.virtual_gspo());
        } else {
            let b = s.branch("converted").unwrap();
            insert(&b, "urn:converted");
            b.compact().unwrap();
            assert!(b.snapshot().generation.meta.virtual_gspo());
        }
        return;
    }
    if !in_default_profile() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let child = |phase: &str, setting: &str| {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(ROOT, &root)
            .env(PHASE, phase)
            .env("SPARKLES_FORMAT6_DEFAULT_GSPO", setting)
            .status()
            .unwrap();
        assert!(status.success(), "{phase}");
    };
    child("build", "0");
    assert_eq!(reader(&root), physical);
    let s = Store::open(&root, bulk(None)).unwrap();
    for name in &branches[..2] {
        let b = s.branch(name).unwrap();
        let base = b.snapshot().generation.meta.clone();
        assert!(base.directory.is_none() && base.quads == 0, "{name}");
        // the branch's own file does not show what its family needs
        assert!(reader(b.root().unwrap()) < crate::format6::READER, "{name}");
        if *name == "loaded" {
            b.load(&[source("<urn:c> <urn:p> <urn:d> .\n")]).unwrap();
        } else {
            insert(&b, "urn:first");
            b.compact().unwrap();
        }
        assert_eq!(format(&b), 6, "{name}");
        assert!(!b.snapshot().generation.meta.virtual_gspo(), "{name}");
        assert_eq!(b.snapshot().len(), 1, "{name}");
        // later builds of the branch keep it too
        insert(&b, "urn:later");
        b.compact().unwrap();
        assert!(!b.snapshot().generation.meta.virtual_gspo(), "{name}");
        assert_eq!(reader(b.root().unwrap()), physical, "{name}");
        assert_eq!(reader(&root), physical, "{name}");
    }
    let expected = dump(&s);
    drop(s);
    child("convert", "1");
    assert_eq!(reader(&root), crate::format6::DEFAULT_GSPO_READER);
    sound(&root, &expected);
}

/// The streaming flat build of a memory-limited compaction reads GSPO through SPO.
#[test]
fn a_memory_limit_builds_flat_from_a_base_with_virtual_gspo() {
    if !default_writer() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), bulk(None)).unwrap();
    // more than one 32,768-row block of each order
    let data: String = (0..40_000)
        .map(|n| {
            format!(
                "<urn:s{}> <urn:p{}> \"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
                n % 997,
                n % 5
            )
        })
        .collect();
    s.load(&[source(&data)]).unwrap();
    assert!(s.snapshot().generation.meta.virtual_gspo());
    insert(&s, "urn:first");
    let expected = dump(&s);
    s.compact_with(&CompactOptions {
        max_memory_bytes: Some(64 << 20),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(format(&s), 5);
    drop(s);
    sound(dir.path(), &expected);
}

/// A partitioned dataset that lost all its quads and terms rebuilds partitioned, also
/// when it is opened with options that start new datasets flat.
#[test]
fn an_emptied_partitioned_dataset_stays_partitioned() {
    for reopened in [None, Some(IndexFormat::Flat)] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), bulk(Some(IndexFormat::Partitioned))).unwrap();
        s.load(&[source(DATA)]).unwrap();
        drop(s);
        let s = Store::open(dir.path(), bulk(reopened)).unwrap();
        update(&s, "CLEAR ALL", &QueryOptions::default()).unwrap();
        // a full build drops the unused terms, which a partial one keeps
        s.compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
        let meta = s.snapshot().generation.meta.clone();
        assert_eq!((meta.quads, meta.terms), (0, 0));
        assert!(meta.directory.is_some(), "{reopened:?}");
        insert(&s, "urn:again");
        s.compact().unwrap();
        assert!(s.snapshot().generation.meta.directory.is_some());
        s.load(&[source(DATA)]).unwrap();
        assert!(s.snapshot().generation.meta.directory.is_some());
        let expected = dump(&s);
        assert_eq!(expected.len(), 3);
        drop(s);
        sound(dir.path(), &expected);
    }
}

/// An emptied partitioned dataset keeps its vocabulary codec, which its next build
/// inherits. The feature list still describes the files, so an older reader opens it.
#[test]
fn an_emptied_partitioned_dataset_keeps_its_vocabulary_codec() {
    for codec in [VocabCodec::Fsst, VocabCodec::Front] {
        let dir = tempfile::tempdir().unwrap();
        let mut options = bulk(Some(IndexFormat::Partitioned));
        options.build.vocab_codec = Some(codec);
        let s = Store::open(dir.path(), options).unwrap();
        s.load(&[source(DATA)]).unwrap();
        assert_eq!(s.snapshot().generation.vocab_codec(), codec);
        update(&s, "CLEAR ALL", &QueryOptions::default()).unwrap();
        let full = CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        };
        s.compact_with(&full).unwrap();
        drop(s);

        // no option names a codec from here on
        let s = Store::open(dir.path(), bulk(None)).unwrap();
        let generation = s.snapshot().generation.clone();
        let meta = &generation.meta;
        assert_eq!((meta.quads, meta.terms), (0, 0));
        assert!(meta.directory.as_ref().unwrap().partitions.is_empty());
        assert_eq!(generation.vocab_codec(), codec);
        assert!(!meta.has_feature(FEATURE_FSST_VOCAB));

        let parse = |wire: &serde_json::Value| {
            crate::builder::parse_index_meta(&serde_json::to_vec(wire).unwrap(), "test", None)
        };
        let mut wire = serde_json::to_value(meta).unwrap();
        let recorded = wire.as_object_mut().unwrap().remove("empty_vocab_codec");
        assert_eq!(
            recorded,
            (codec == VocabCodec::Fsst).then(|| serde_json::json!("fsst"))
        );
        // a generation written before the member existed
        let legacy = parse(&wire).unwrap().directory.unwrap();
        assert_eq!(legacy.vocab_codec(), VocabCodec::Front);
        // a member that is present names a codec
        for name in [VocabCodec::Front, VocabCodec::Fsst] {
            wire["empty_vocab_codec"] = name.name().into();
            let named = parse(&wire).unwrap().directory.unwrap();
            assert_eq!(named.vocab_codec(), name);
        }
        let malformed = [
            serde_json::json!(null),
            serde_json::json!({"fsst": null}),
            serde_json::json!("zstd"),
        ];
        for value in &malformed {
            wire["empty_vocab_codec"] = value.clone();
            let refused = parse(&wire);
            assert!(matches!(refused, Err(Error::Corrupt(_))), "{value}");
        }

        // a second empty build, then one with terms
        s.compact_with(&full).unwrap();
        assert_eq!(s.snapshot().generation.vocab_codec(), codec);
        insert(&s, "urn:again");
        s.compact().unwrap();
        let generation = s.snapshot().generation.clone();
        assert_eq!(generation.vocab_codec(), codec);
        assert_eq!(generation.vocab.is_fsst(), codec == VocabCodec::Fsst);
        let mut wire = serde_json::to_value(&generation.meta).unwrap();
        assert!(wire.get("empty_vocab_codec").is_none());
        // with partitions, no value is accepted, whether it names a codec or not
        let named = ["front", "fsst"].map(serde_json::Value::from);
        for value in named.iter().chain(&malformed) {
            wire["empty_vocab_codec"] = value.clone();
            let refused = parse(&wire);
            assert!(matches!(refused, Err(Error::Corrupt(_))), "{value}");
        }
        let expected = dump(&s);
        drop((generation, s));
        sound(dir.path(), &expected);
    }
}

/// An emptied flat dataset is like a new one, which takes the format of its options.
#[test]
fn an_emptied_flat_dataset_takes_the_selected_format() {
    if !default_writer() {
        return;
    }
    for (selected, expected_format) in [(None, 6), (Some(IndexFormat::Flat), 5)] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path(), bulk(Some(IndexFormat::Flat))).unwrap();
        s.load(&[source(DATA)]).unwrap();
        update(&s, "CLEAR ALL", &QueryOptions::default()).unwrap();
        s.compact_with(&CompactOptions {
            partial: Some(PartialMode::Off),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(s.snapshot().generation.meta.terms, 0);
        drop(s);
        let s = Store::open(dir.path(), bulk(selected)).unwrap();
        s.load(&[source(DATA)]).unwrap();
        assert_eq!(format(&s), expected_format);
        let expected = dump(&s);
        drop(s);
        sound(dir.path(), &expected);
    }
}

#[test]
fn a_dataset_keeps_the_format_it_was_built_with() {
    if !default_writer() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), bulk(Some(IndexFormat::Flat))).unwrap();
    s.load(&[source(DATA)]).unwrap();
    assert_eq!(format(&s), 5);
    drop(s);
    // the default of a new dataset does not convert this one
    let s = Store::open(dir.path(), bulk(None)).unwrap();
    insert(&s, "urn:later");
    s.compact().unwrap();
    assert_eq!(format(&s), 5);
    // an explicit conversion does, and a later selection of flat does not undo it
    s.compact_with(&CompactOptions::new().with_format6(true))
        .unwrap();
    assert_eq!(format(&s), 6);
    let expected = dump(&s);
    drop(s);
    let s = Store::open(dir.path(), bulk(Some(IndexFormat::Flat))).unwrap();
    insert(&s, "urn:after");
    s.compact().unwrap();
    assert_eq!(format(&s), 6);
    assert_eq!(dump(&s).len(), expected.len() + 1);
}

/// A compaction limited below the smallest partitioned build plan streams a flat
/// generation, whether the dataset is new or partitioned already. A limit that holds the
/// plan keeps the layout.
#[test]
fn a_memory_limit_below_the_smallest_partitioned_plan_builds_flat() {
    if !default_writer() {
        return;
    }
    for populated in [false, true] {
        for (limit, expected_format) in [(64 << 20, 5), (MIN_PLAN_BYTES, 6)] {
            let dir = tempfile::tempdir().unwrap();
            let s = Store::open(dir.path(), bulk(None)).unwrap();
            if populated {
                s.load(&[source(DATA)]).unwrap();
                assert_eq!(format(&s), 6);
            }
            insert(&s, "urn:first");
            let expected = dump(&s);
            let report = s
                .compact_with(&CompactOptions {
                    max_memory_bytes: Some(limit),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(report.mode, "full", "{report:?}");
            assert_eq!(
                format(&s),
                expected_format,
                "populated={populated} limit={limit}"
            );
            assert_eq!(dump(&s), expected);
            // the flat generation is an ordinary one, which later commits keep
            insert(&s, "urn:second");
            s.compact().unwrap();
            assert_eq!(format(&s), expected_format);
            let expected = dump(&s);
            drop(s);
            sound(dir.path(), &expected);
        }
    }
}

#[test]
fn in_memory_stores_stay_flat() {
    if !default_writer() {
        return;
    }
    let s = Store::in_memory(bulk(None));
    s.load(&[source(DATA)]).unwrap();
    s.compact().unwrap();
    assert_eq!(format(&s), 5);
}

#[test]
fn rebuilt_clones_and_archive_imports_choose_their_format() {
    if !default_writer() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let rebuild = CloneOptions {
        mode: CloneMode::Rebuild,
        ..Default::default()
    };
    for (kind, options, expected_format) in [
        ("partitioned", bulk(None), 6),
        ("flat", bulk(Some(IndexFormat::Flat)), 5),
    ] {
        let s = Store::open(&dir.path().join(kind), options.clone()).unwrap();
        s.load(&[source(DATA)]).unwrap();
        let expected = dump(&s);
        // a rebuild keeps the layout of its source
        let clone = dir.path().join(format!("{kind}-clone"));
        s.clone_to(&clone, &rebuild).unwrap();
        assert_eq!(
            format(&Store::open(&clone, options.clone()).unwrap()),
            expected_format
        );
        sound(&clone, &expected);
        // an import follows the importing options
        let mut bytes = Vec::new();
        s.export_archive(&mut bytes, &Default::default()).unwrap();
        let import = dir.path().join(format!("{kind}-import"));
        Store::import_archive(bytes.as_slice(), &import, &options, &Default::default()).unwrap();
        assert_eq!(
            format(&Store::open(&import, options.clone()).unwrap()),
            expected_format
        );
        sound(&import, &expected);
        // and so does a persistent clone of an in-memory store
        let memory = Store::in_memory(options.clone());
        memory.load(&[source(DATA)]).unwrap();
        let saved = dir.path().join(format!("{kind}-saved"));
        memory.clone_to(&saved, &rebuild).unwrap();
        assert_eq!(
            format(&Store::open(&saved, options).unwrap()),
            expected_format
        );
        sound(&saved, &expected);
    }
}

/// A partitioned dataset of `n` subjects in one compacted generation.
fn partitioned(root: &Path, n: usize, build: BuildOptions) -> Store {
    let s = Store::open(
        root,
        StoreOptions {
            bulk_threshold: u64::MAX,
            build: build.with_index_format(IndexFormat::Partitioned),
            ..Default::default()
        },
    )
    .unwrap();
    let mut data = String::new();
    for i in 0..n {
        data.push_str(&format!(
            "<urn:s{i:05}> <urn:p> \"value {i}\" .\n<urn:s{i:05}> <urn:q> \"{}\"^^<http://www.w3.org/2001/XMLSchema#integer> <urn:g> .\n",
            i % 9
        ));
    }
    s.load_base(&[source(&data)]).unwrap();
    assert!(s.snapshot().generation.meta.directory.is_some());
    s
}

fn always() -> CompactOptions {
    CompactOptions {
        partial: Some(PartialMode::Always),
        ..Default::default()
    }
}

/// The current generation has the members its directory lists and no others.
fn no_stray_members(s: &Store) {
    let snap = s.snapshot();
    let directory = snap.generation.meta.directory.as_ref().unwrap();
    let listed = directory.partitions.len()
        + Perm::ALL
            .iter()
            .map(|p| directory.permutations.get(*p).len())
            .sum::<usize>();
    let found = std::fs::read_dir(snap.generation.dir.as_ref().unwrap())
        .unwrap()
        .filter(|e| {
            let path = e.as_ref().unwrap().path();
            path.extension().is_some_and(|x| x == "dat")
        })
        .count();
    assert_eq!(found, listed);
}

/// A server's bulk pool, or an embedder's build budget, limits a partial compaction of a
/// partitioned generation instead of ruling it out.
#[test]
fn a_partitioned_partial_compaction_runs_within_a_memory_limit() {
    if !default_writer() {
        return;
    }
    let reifies = crate::reifiers::RDF_REIFIES;
    // the smallest build plan, by the pool's share and by the option, and a larger pool
    for (pool, budget) in [
        (Some(256 << 20), None),
        (Some(2 << 30), None),
        (None, Some(MIN_PLAN_BYTES)),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = partitioned(
            dir.path(),
            3000,
            BuildOptions {
                memory_budget: budget,
                ..Default::default()
            },
        );
        let pool = pool.map(crate::sparql::pool::QueryPool::new);
        if let Some(pool) = &pool {
            s.bind_bulk_pool(pool);
        }
        for round in 0..3 {
            // New terms, a reifier, deletions and changes to the statistics. Each new term
            // follows those of the earlier rounds in a gap that ends at a label of the
            // first build, so the labels of a gap cannot run out.
            update(
                &s,
                &format!(
                    "INSERT DATA {{ <urn:s00001x{round}> <urn:p> \"value 2999{round}\" ; <urn:r{round}> 1 . \
                     <urn:e{round}> <{reifies}> <<( <urn:s00001> <urn:p> \"value 1\" )>> }} ; \
                     DELETE DATA {{ <urn:s0000{round}> <urn:p> \"value {round}\" }}"
                ),
                &QueryOptions::default(),
            )
            .unwrap();
            let expected = dump(&s);
            let report = s.compact_with(&always()).unwrap();
            assert_eq!(report.mode, "partial", "{report:?}");
            assert!(s.snapshot().delta.is_empty());
            assert_eq!(dump(&s), expected);
            assert!(s.snapshot().generation.reifiers.file.is_some());
            assert!(s.snapshot().generation.patterns.file.is_some());
            no_stray_members(&s);
            if let Some(pool) = &pool {
                assert_eq!(pool.granted(), 0, "the compaction returned its grant");
            }
        }
        let expected = dump(&s);
        drop(s);
        sound(dir.path(), &expected);
    }
}

/// A delta whose working set exceeds the limit is compacted by the full build, which
/// spills, and a small delta after it by the partial one again.
#[test]
fn a_partial_compaction_too_large_for_its_limit_falls_back_to_a_full_build() {
    if !default_writer() {
        return;
    }
    // Many new terms exceed the limit before any member is written. A subject with more
    // predicates than the statistics update may tally exceeds its part of the limit
    // after the vocabulary and the permutations are written.
    let many_terms: String = (0..60_000)
        .map(|i| format!("<urn:n{i}> <urn:p> \"new value {i}\" .\n"))
        .collect();
    let hub: String = (0..33_000)
        .map(|i| format!("<urn:hub> <urn:wide{i}> <urn:s00001> .\n"))
        .collect();
    for (case, delta) in [("terms", many_terms), ("hub", hub)] {
        let dir = tempfile::tempdir().unwrap();
        let s = partitioned(dir.path(), 100, BuildOptions::default());
        let pool = crate::sparql::pool::QueryPool::new(256 << 20);
        s.bind_bulk_pool(&pool);
        s.load(&[source(&delta)]).unwrap();
        assert!(!s.snapshot().delta.is_empty(), "{case}");
        let expected = dump(&s);
        let report = s.compact_with(&always()).unwrap();
        assert_eq!(report.mode, "full", "{case}: {report:?}");
        assert!(
            report
                .full_reason
                .as_deref()
                .unwrap()
                .contains("more memory than its limit allows"),
            "{case}: {report:?}"
        );
        assert_eq!(format(&s), 6, "{case}");
        assert_eq!(dump(&s), expected, "{case}");
        no_stray_members(&s);
        assert_eq!(pool.granted(), 0, "{case}");
        insert(&s, "urn:small");
        let report = s.compact_with(&always()).unwrap();
        assert_eq!(report.mode, "partial", "{case}: {report:?}");
        let expected = dump(&s);
        drop(s);
        sound(dir.path(), &expected);
    }
}

/// A test that needs the default writer gets it in its own process when the suite runs
/// with `lsm` selected by name.
#[test]
fn a_writer_profile_overrides_an_inherited_named_format() {
    const INHERITED: &str = "SPARKLES_TEST_INHERITED_FORMAT";
    if std::env::var_os(INHERITED).is_some() {
        if in_writer_profile(false) {
            assert!(!*crate::format6::runs::WRITE);
            assert_eq!(IndexFormat::process_default(), IndexFormat::Partitioned);
        }
        return;
    }
    for name in ["lsm", "7"] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(INHERITED, "1")
            .env("SPARKLES_INDEX_FORMAT", name)
            .env_remove("SPARKLES_FORMAT7_LSM")
            .env_remove("SPARKLES_TEST_WRITER_PROFILE")
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
    }
}

/// `SPARKLES_INDEX_FORMAT=lsm` alone selects the run writer, whose flushes run within a
/// build-memory limit.
#[cfg(unix)]
#[test]
fn a_named_lsm_dataset_flushes_runs_within_a_memory_limit() {
    if !in_writer_profile(true) {
        return;
    }
    for (pool, budget) in [(Some(256 << 20), None), (None, Some(MIN_PLAN_BYTES))] {
        let dir = tempfile::tempdir().unwrap();
        let s = partitioned(
            dir.path(),
            3000,
            BuildOptions {
                memory_budget: budget,
                ..Default::default()
            },
        );
        assert_eq!(format(&s), 7);
        let pool = pool.map(crate::sparql::pool::QueryPool::new);
        if let Some(pool) = &pool {
            s.bind_bulk_pool(pool);
        }
        for round in 1..=3 {
            insert(&s, &format!("urn:new{round}"));
            let expected = dump(&s);
            let report = s.compact_with(&always()).unwrap();
            assert_eq!(report.mode, "partial", "{report:?}");
            let snap = s.snapshot();
            assert!(snap.delta.is_empty());
            let directory = snap.generation.meta.directory.as_ref().unwrap();
            assert_eq!(directory.layout.as_ref().unwrap().runs.len(), round);
            assert_eq!(dump(&s), expected);
            if let Some(pool) = &pool {
                assert_eq!(pool.granted(), 0, "the flush returned its grant");
            }
        }
        let expected = dump(&s);
        drop(s);
        sound(dir.path(), &expected);
    }
}

/// Reopen a dataset without a limit on its prefixes.
fn any_prefixes(root: &Path, budget: Option<u64>) -> Store {
    let options = StoreOptions {
        bulk_threshold: u64::MAX,
        max_prefixes: 0,
        build: BuildOptions {
            memory_budget: budget,
            ..Default::default()
        },
        ..Default::default()
    };
    Store::open(root, options).unwrap()
}

/// The prefix map has no size of its own in the build plan, and `max_prefixes: 0` lifts
/// its limit. A partial compaction charges its copy and the encoded metadata before they
/// are allocated. The full build charges the copy and streams the encoding, so it fits.
#[test]
fn a_large_prefix_map_cannot_exceed_the_grant_of_a_partial_compaction() {
    if !default_writer() {
        return;
    }
    const PREFIXES: usize = 200_000;
    let dir = tempfile::tempdir().unwrap();
    drop(partitioned(dir.path(), 3000, BuildOptions::default()));
    let s = any_prefixes(dir.path(), Some(MIN_PLAN_BYTES));
    insert(&s, "urn:before");
    assert_eq!(s.compact_with(&always()).unwrap().mode, "partial");

    // The copy fits in 128 MiB and so does the encoding, below the 64 MiB file limit,
    // but the two together do not.
    s.add_prefixes(
        (0..PREFIXES)
            .map(|i| (format!("p{i:06}"), format!("urn:{i:0>289}")))
            .collect(),
    )
    .unwrap();
    let mut copy = 0;
    let prefixes = s
        .prefixes_admitted(|bytes| {
            copy = bytes;
            Ok(())
        })
        .unwrap();
    assert_eq!(prefixes.len(), PREFIXES);
    let encoded = serde_json::to_vec(&prefixes).unwrap().len() as u64;
    drop(prefixes);
    assert!(copy < MIN_PLAN_BYTES && encoded < crate::format6::LIMIT);
    assert!(copy + encoded > MIN_PLAN_BYTES, "{copy} + {encoded}");
    let refused = s.prefixes_admitted(|_| Err(Error::invalid("refused")));
    assert!(refused.is_err());

    insert(&s, "urn:after");
    let expected = dump(&s);
    let report = s.compact_with(&always()).unwrap();
    assert_eq!(report.mode, "full", "{report:?}");
    let reason = report.full_reason.unwrap();
    assert!(reason.contains("needs more memory"), "{reason}");
    let snap = s.snapshot();
    assert!(snap.delta.is_empty());
    assert_eq!(snap.generation.meta.prefixes.len(), PREFIXES);
    assert_eq!(dump(&s), expected);
    no_stray_members(&s);
    drop(snap);
    drop(s);
    sound(dir.path(), &expected);
}

/// A prefix map whose copy alone exceeds the grant is refused by the full build as well,
/// before the copy is made. The dataset stays as it was and compacts under a larger limit.
#[test]
fn a_prefix_map_above_the_grant_is_refused_by_the_full_build() {
    if !default_writer() {
        return;
    }
    // Above 128 MiB with the smaller map nodes of a 32-bit target as well, while the
    // encoded metadata stays below its 64 MiB limit.
    const PREFIXES: usize = 1_200_000;
    let dir = tempfile::tempdir().unwrap();
    drop(partitioned(dir.path(), 3000, BuildOptions::default()));
    let s = any_prefixes(dir.path(), None);
    let pool = crate::sparql::pool::QueryPool::new(2 * MIN_PLAN_BYTES);
    s.bind_bulk_pool(&pool);
    s.add_prefixes(
        (0..PREFIXES)
            .map(|i| (format!("p{i:07}"), format!("urn:{}", "x".repeat(29))))
            .collect(),
    )
    .unwrap();
    let mut copy = 0;
    let refused = s.prefixes_admitted(|bytes| {
        copy = bytes;
        Err(Error::invalid("refused"))
    });
    assert!(refused.is_err());
    assert!(copy > MIN_PLAN_BYTES, "{copy}");

    insert(&s, "urn:after");
    let expected = dump(&s);
    let generation = s.snapshot().generation.dir.clone();
    match s.compact_with(&always()) {
        Err(Error::BudgetExceeded(budget)) => {
            assert_eq!(budget.kind, crate::error::BudgetKind::Memory);
            assert_eq!(budget.limit, MIN_PLAN_BYTES);
            assert!(budget.requested >= copy, "{budget:?}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(pool.granted(), 0, "the refused compaction kept its grant");
    assert_eq!(s.snapshot().generation.dir, generation);
    assert!(!s.snapshot().delta.is_empty());
    assert_eq!(dump(&s), expected);
    drop(s);

    let s = any_prefixes(dir.path(), Some(4 * MIN_PLAN_BYTES));
    assert_eq!(dump(&s), expected);
    s.compact_with(&always()).unwrap();
    let snap = s.snapshot();
    assert!(snap.delta.is_empty());
    assert_eq!(snap.generation.meta.prefixes.len(), PREFIXES);
    assert_eq!(dump(&s), expected);
}
