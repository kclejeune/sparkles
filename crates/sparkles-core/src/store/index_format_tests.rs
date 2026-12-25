//! The index format of a new dataset, and the datasets that keep another one.

use super::*;
use crate::builder::{BuildOptions, IndexFormat, MIN_PLAN_BYTES};
use crate::io::{RdfFormat, Source};
use crate::sparql::QueryOptions;
use crate::sparql::update::update;

const DATA: &str = "<urn:a> <urn:p> <urn:b> .\n<urn:b> <urn:p> \"x\" <urn:g> .\n";

/// The process-wide writer switches and `SPARKLES_INDEX_FORMAT` select another layout.
fn default_writer() -> bool {
    !*crate::format6::WRITE_DEFAULT_GSPO
        && !*crate::format6::runs::WRITE
        && IndexFormat::process_default() == IndexFormat::Partitioned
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
        assert!(!s.snapshot().generation.meta.virtual_gspo());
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
