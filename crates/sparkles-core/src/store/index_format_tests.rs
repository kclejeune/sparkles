//! The index format of a new dataset, and the datasets that keep another one.

use super::*;
use crate::builder::{BuildOptions, IndexFormat};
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
fn a_new_dataset_builds_format6_by_bulk_load_and_by_compaction() {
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

#[test]
fn a_format6_dataset_survives_losing_every_quad() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), bulk(Some(IndexFormat::Partitioned))).unwrap();
    s.load(&[source(DATA)]).unwrap();
    update(&s, "CLEAR ALL", &QueryOptions::default()).unwrap();
    s.compact().unwrap();
    assert_eq!(s.snapshot().len(), 0);
    insert(&s, "urn:again");
    s.compact().unwrap();
    let expected = dump(&s);
    assert_eq!(expected.len(), 1);
    drop(s);
    sound(dir.path(), &expected);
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
    // an explicit conversion does, and a later Format 5 selection does not undo it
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

/// A compaction limited below the smallest partitioned build plan streams a Format 5
/// generation, as it did before Format 6 became the default.
#[test]
fn a_small_memory_limit_keeps_the_flat_build() {
    if !default_writer() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path(), bulk(None)).unwrap();
    insert(&s, "urn:first");
    s.compact_with(&CompactOptions {
        max_memory_bytes: Some(64 << 20),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(format(&s), 5);
    assert_eq!(s.snapshot().len(), 1);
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
        ("six", bulk(None), 6),
        ("five", bulk(Some(IndexFormat::Flat)), 5),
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
