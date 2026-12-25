//! An in-memory clone brings its source's write-time validation and stored queries, and
//! shares neither with it.

use serde_json::{Value, json};
use sparkles::catalog::{Catalog, CatalogOptions, CloneRequest, CreateDataset, DatasetKind};
use sparkles::sparql::QueryOptions;
use sparkles::stored::{Change, Definition, Viewer};
use sparkles::{Dataset, Error};
use std::collections::BTreeMap;

const SHAPES: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> . \
    <urn:S> a sh:NodeShape ; sh:targetClass <urn:P> ; \
    sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .";
const GOOD: &str = "INSERT DATA { <urn:b> a <urn:P> ; <urn:name> \"b\" }";
const BAD: &str = "INSERT DATA { <urn:bad> a <urn:P> }";
const ALL: &str = "SELECT ?s { ?s a <urn:P> }";

fn shacl() -> Value {
    json!({"language":"shacl", "mode":"reject", "shapes":{"inline":SHAPES}})
}

fn shex() -> Value {
    json!({"language":"shex", "mode":"reject",
        "schema":{"inline":"<urn:S> { <urn:name> . }", "format":"shexc"},
        "shapeMap":"{FOCUS a <urn:P>}@<urn:S>"})
}

fn set(ds: &Dataset, language: &str) {
    let guard = ds.validation().guard();
    let no = &sparkles_shex::NoImports;
    match language {
        "shacl" => guard.set_shacl(serde_json::from_value(shacl()).unwrap()),
        "shex" => guard.set_shex(serde_json::from_value(shex()).unwrap(), no),
        _ => guard.set_guards(
            sparkles::write_guard::parse_configs(json!({"format":4, "guards":[shacl(), shex()]}))
                .unwrap(),
            no,
        ),
    }
    .unwrap();
}

fn definition(v: Value) -> Definition {
    serde_json::from_value(v).unwrap()
}

/// A dataset with one conforming person and a query with two versions, beside a private
/// query.
fn fill(ds: &Dataset) {
    ds.update("INSERT DATA { <urn:a> a <urn:P> ; <urn:name> \"a\" }")
        .unwrap();
    let queries = ds.queries();
    for text in [
        "SELECT ?s { ?s a ?class }",
        "SELECT ?s { ?s a ?class } LIMIT 5",
    ] {
        queries
            .put(
                "people",
                definition(json!({"query":text, "parameters":{"class":{"type":"iri"}}})),
                Change::default(),
            )
            .unwrap();
    }
    queries
        .put(
            "mine",
            definition(json!({"query":ALL, "visibility":"private", "owner":"ann"})),
            Change::default(),
        )
        .unwrap();
}

fn people(ds: &Dataset) -> usize {
    let class = BTreeMap::from([("class".to_string(), json!("urn:P"))]);
    ds.queries()
        .run("people", &class, &QueryOptions::default())
        .unwrap()
        .len()
}

fn clone(catalog: &Catalog, src: &str, dst: &str) -> Dataset {
    let req = CloneRequest {
        kind: Some(DatasetKind::Memory),
        ..Default::default()
    };
    catalog
        .clone_dataset(src, dst, &req, &Default::default())
        .unwrap()
}

/// The clone enforces and runs what the source does, and a change of either stays there.
fn check(src: &Dataset, dst: &Dataset, language: &str) {
    assert!(dst.store().root().is_none());
    assert_eq!(dst.guard_error(), None);
    let guard = dst.write_guard().unwrap();
    assert_eq!(guard.language().name(), language);
    // the clone is editable on its own: its sources are in the configuration
    assert_eq!(
        guard.json()["config"].to_string().matches("inline").count(),
        { if language == "combined" { 2 } else { 1 } }
    );
    let head = src.head_commit();

    assert!(matches!(dst.update(BAD), Err(Error::Rejected(_))));
    assert_eq!(people(dst), 1);
    dst.update(GOOD).unwrap();
    assert_eq!((people(dst), people(src)), (2, 1));

    // every version comes along, and a private query stays with its owner
    assert_eq!(dst.queries().versions("people").unwrap().len(), 2);
    assert!(dst.queries().get("mine", None).is_none());
    let ann = Viewer::user("ann");
    assert!(dst.queries().get_visible("mine", None, ann).is_some());

    assert!(dst.queries().delete("people", None).unwrap());
    dst.validation().guard().reset().unwrap();
    dst.update(BAD).unwrap();
    assert_eq!(people(src), 1);
    assert_eq!(src.head_commit(), head);
    assert!(matches!(src.update(BAD), Err(Error::Rejected(_))));
}

#[test]
fn memory_clones_carry_validation_and_stored_queries() {
    for language in ["shacl", "shex", "combined"] {
        let dir = tempfile::tempdir().unwrap();
        let catalog = Catalog::open(dir.path(), CatalogOptions::default()).unwrap();
        let disk = catalog.create("disk", &CreateDataset::default()).unwrap();
        fill(&disk);
        set(&disk, language);
        // from a directory, and from the settings a memory dataset only holds in memory
        let first = clone(&catalog, "disk", "first");
        let second = clone(&catalog, "first", "second");
        check(&first, &second, language);
        check(&disk, &first, language);
    }
}

#[test]
fn a_shapes_graph_is_read_from_the_clone() {
    let ds = Dataset::memory();
    fill(&ds);
    ds.update(
        "PREFIX sh: <http://www.w3.org/ns/shacl#> INSERT DATA { GRAPH <urn:shapes> { \
         <urn:S> a sh:NodeShape ; sh:targetClass <urn:P> ; sh:property <urn:prop> . \
         <urn:prop> sh:path <urn:name> ; sh:minCount 1 } }",
    )
    .unwrap();
    let cfg = json!({"mode":"reject", "shapes":{"graphs":["urn:shapes"]}});
    ds.validation()
        .guard()
        .set_shacl(serde_json::from_value(cfg).unwrap())
        .unwrap();
    let c = ds
        .clone_to_memory_with("c", &Default::default(), &Default::default())
        .unwrap();
    let c = Dataset::from_store(c.store);
    assert!(matches!(c.update(BAD), Err(Error::Rejected(_))));
    // the clone's shapes are its own
    c.update("CLEAR GRAPH <urn:shapes>").unwrap();
    c.update(BAD).unwrap();
    assert!(matches!(ds.update(BAD), Err(Error::Rejected(_))));
}

/// Validation that cannot be installed never turns into none.
#[test]
fn a_clone_without_its_guard_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    {
        let ds = Dataset::open(dir.path()).unwrap();
        fill(&ds);
        set(&ds, "shacl");
    }
    let config = dir.path().join("validation.json");
    let bytes = std::fs::read(&config).unwrap();
    std::fs::remove_file(dir.path().join("validation-shapes.ttl")).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let memory = |ds: &Dataset| {
        let c = ds
            .clone_to_memory_with("c", &Default::default(), &Default::default())
            .unwrap();
        Dataset::from_store(c.store)
    };
    let first = memory(&ds);
    let second = memory(&first);
    for c in [&first, &second] {
        assert!(c.guard_error().is_some());
        assert!(matches!(c.update(GOOD), Err(Error::GuardMissing(_))));
        assert_eq!(people(c), 1);
    }
    // a new configuration repairs the clone alone
    set(&second, "shacl");
    second.update(GOOD).unwrap();
    assert!(matches!(first.update(GOOD), Err(Error::GuardMissing(_))));

    // validation that is off stays off
    let mut off: Value = serde_json::from_slice(&bytes).unwrap();
    off["mode"] = json!("off");
    drop(ds);
    std::fs::write(&config, off.to_string()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let c = memory(&ds);
    c.update(BAD).unwrap();
}

/// A `guards` list has no top-level mode. A file that turns it off with one is malformed,
/// and neither the dataset nor its clones become writable.
#[test]
fn a_combined_configuration_cannot_be_turned_off_as_a_whole() {
    let dir = tempfile::tempdir().unwrap();
    fill(&Dataset::open(dir.path()).unwrap());
    let config = json!({"format":4, "mode":"off", "guards":[shacl(), shex()]});
    std::fs::write(dir.path().join("validation.json"), config.to_string()).unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let memory = |ds: &Dataset| {
        let c = ds
            .clone_to_memory_with("c", &Default::default(), &Default::default())
            .unwrap();
        assert!(c.store.guard_required());
        Dataset::from_store(c.store)
    };
    let first = memory(&ds);
    let second = memory(&first);
    for ds in [&ds, &first, &second] {
        assert!(ds.guard_error().is_some());
        assert!(matches!(ds.update(GOOD), Err(Error::GuardMissing(_))));
    }
}

/// The settings of an in-memory source belong to the captured state, whatever changes
/// while its quads are copied.
#[cfg(feature = "failpoints")]
#[test]
fn a_memory_clone_keeps_the_settings_of_its_cut() {
    use std::sync::Arc;
    for language in ["shacl", "shex", "combined"] {
        let ds = Dataset::memory();
        fill(&ds);
        set(&ds, language);
        let other = ds.clone();
        ds.store().set_failpoint(
            "clone-captured",
            Some(Arc::new(move |_| {
                other.validation().guard().reset().unwrap();
                other.queries().delete("people", None).unwrap();
                other.update(BAD).unwrap();
            })),
        );
        let c = ds.clone_to_memory_with("c", &Default::default(), &Default::default());
        ds.store().set_failpoint("clone-captured", None);
        let c = Dataset::from_store(c.unwrap().store);
        assert!(ds.write_guard().is_none());
        assert!(ds.queries().get("people", None).is_none());
        assert_eq!(c.write_guard().unwrap().language().name(), language);
        // the bad person is not in the copy, which its guard therefore accepts
        assert_eq!(people(&c), 1);
        assert!(matches!(c.update(BAD), Err(Error::Rejected(_))));
        c.update(GOOD).unwrap();

        // and a guard that is installed during the copy is not the clone's
        let other = ds.clone();
        ds.update("DELETE DATA { <urn:bad> a <urn:P> }").unwrap();
        ds.store().set_failpoint(
            "clone-captured",
            Some(Arc::new(move |_| set(&other, language))),
        );
        let c = ds.clone_to_memory_with("c", &Default::default(), &Default::default());
        ds.store().set_failpoint("clone-captured", None);
        let c = Dataset::from_store(c.unwrap().store);
        assert!(ds.write_guard().is_some());
        assert!(c.write_guard().is_none() && c.guard_error().is_none());
        c.update(BAD).unwrap();
    }
}

/// An in-memory clone has no file that could be repaired, so unreadable stored queries
/// refuse it.
#[test]
fn unreadable_stored_queries_refuse_a_memory_clone() {
    let dir = tempfile::tempdir().unwrap();
    drop(Dataset::open(dir.path()).unwrap());
    std::fs::write(dir.path().join("queries.json"), "{").unwrap();
    let ds = Dataset::open(dir.path()).unwrap();
    let e = ds
        .clone_to_memory_with("c", &Default::default(), &Default::default())
        .err()
        .unwrap();
    assert!(e.to_string().contains("queries.json"), "{e}");
}
