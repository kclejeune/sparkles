use super::*;
use crate::{FileResolver, Status};
use oxrdf::{Literal, NamedNode, Term};
use proptest::prelude::{Strategy as Gen, *};
use sparkles_core::Error;
use sparkles_core::guard::Strategy;
use sparkles_core::guard::config::{STATUS_FILE, TYPING_FILE};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::{UpdateStats, update};
use sparkles_core::store::StoreOptions;
use std::time::Duration;

const P: &str = "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/> ";

/// The acceptance example's schema.
const SCHEMA: &str = "PREFIX ex: <http://ex.org/> PREFIX foaf: <http://xmlns.com/foaf/0.1/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
start = @ex:Person
ex:Person EXTRA a { a [ex:Person] ; foaf:name xsd:string ;
  foaf:age xsd:integer MAXINCLUSIVE 150 ? ; foaf:knows @ex:Person * }
ex:Org CLOSED { a [ex:Org] ; foaf:name . ; ex:city [\"Paris\" \"Kyoto\"] }";

const DATA: &str = "@prefix ex: <http://ex.org/> . @prefix foaf: <http://xmlns.com/foaf/0.1/> .
ex:alice a ex:Person ; foaf:name \"Alice\" ; foaf:age 30 ; foaf:knows ex:bob .
ex:bob a ex:Person ; foaf:name \"Bob\" ; foaf:knows ex:alice .
ex:carol a ex:Person ; foaf:age 200 .
ex:acme a ex:Org ; foaf:name \"ACME\" ; ex:city \"Paris\" ; ex:mayor ex:bob .";

const MAP: &str = "{FOCUS a ex:Person}@ex:Person";

fn config(j: serde_json::Value) -> Result<ShexValidationConfig> {
    let c: ShexValidationConfig = serde_json::from_value(j)?;
    c.check()?;
    Ok(c)
}

fn cfg(mode: &str, schema: &str, map: &str) -> ShexValidationConfig {
    config(serde_json::json!({"language": "shex", "mode": mode,
        "schema": {"inline": schema, "format": "shexc"}, "shapeMap": map}))
    .unwrap()
}

fn upd(s: &Store, u: &str) -> sparkles_core::Result<UpdateStats> {
    update(s, &format!("{P}{u}"), &QueryOptions::default())
}

fn summary(st: &UpdateStats) -> ValidationSummary {
    st.commit
        .as_ref()
        .and_then(|c| c.validation.as_deref())
        .cloned()
        .expect("a validated commit")
}

fn open(root: &Path) -> Store {
    Store::open(root, StoreOptions::default()).unwrap()
}

fn loaded(root: &Path) -> Store {
    let s = open(root);
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn installed(o: SetOutcome) -> (Arc<ShexGuard>, ValidationSummary) {
    match o {
        SetOutcome::Installed(g, s) => (g, s),
        SetOutcome::NotConforming(s) => panic!("not conforming: {:?}", s.results),
        SetOutcome::Removed => panic!("removed"),
    }
}

fn exists(root: &Path, f: &str) -> bool {
    root.join(f).exists()
}

fn stored_config(root: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(root.join(CONFIG_FILE)).unwrap()).unwrap()
}

#[test]
fn install_uses_held_writer_head_metadata() {
    const CHILD_ROOT: &str = "SPARKLES_SHEX_INSTALL_WRITER_CHILD_ROOT";
    if let Some(root) = std::env::var_os(CHILD_ROOT) {
        let root = PathBuf::from(root).join("db");
        let store = loaded(&root);
        installed(set_config(&store, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
        let expected_head = store.head_commit().seq;
        drop(store);
        let reopened = open(&root);
        let guard = install(&reopened).unwrap().unwrap();
        assert_eq!(guard.config().mode, GuardMode::Warn);
        assert_eq!(guard.status().baseline.unwrap().commit, expected_head);
        assert_eq!(reopened.head_commit().seq, expected_head);
        return;
    }

    // A broken install must fail this control promptly rather than hang the
    // whole suite. The parent owns cleanup even when it must kill its child.
    let directory = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "guard::tests::install_uses_held_writer_head_metadata",
            "--test-threads=1",
        ])
        .env(CHILD_ROOT, directory.path())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "ShEx install child failed: {status}");
            return;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("ShEx install timed out while the transaction held its writer");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn configuration_fields() {
    let c = config(serde_json::json!({
        "format": 2, "language": "shex", "mode": "reject",
        "schema": {"file": "validation-schema.shex", "format": "shexc",
                   "source": "/abs/s.shex", "sha256": "00"},
        "shapeMap": "{FOCUS a <http://ex.org/Person>}@<http://ex.org/Person>",
    }))
    .unwrap();
    assert_eq!(c.data_graph, DataGraphSel::default());
    assert_eq!((c.timeout_seconds, c.report_limit), (10.0, 100));
    let back = serde_json::to_value(&c).unwrap();
    assert_eq!(back["language"], "shex");
    assert_eq!(back["schema"]["file"], "validation-schema.shex");
    assert!(back.get("updated").is_none());
    assert!(back["schema"].get("prefixes").is_none());
    // JSON shape maps
    let c = config(serde_json::json!({
        "language": "shex", "mode": "warn", "schema": {"inline": "<http://ex.org/S> {}"},
        "shapeMap": [{"node": "<http://ex.org/a>", "shape": "<http://ex.org/S>"}],
    }))
    .unwrap();
    assert_eq!(c.format, CONFIG_FORMAT);
    assert!(matches!(c.shape_map, MapSource::Json(_)));
    // the inline schema is not written back
    assert!(
        serde_json::to_value(&c).unwrap()["schema"]
            .get("inline")
            .is_none()
    );
}

#[test]
fn rejected_configurations() {
    let base = || {
        serde_json::json!({"format": 2, "language": "shex", "mode": "reject",
            "schema": {"inline": "<http://ex.org/S> {}"}, "shapeMap": "<http://ex.org/a>@START"})
    };
    let with = |k: &str, v: serde_json::Value| {
        let mut j = base();
        j[k] = v;
        config(j)
    };
    assert!(config(base()).is_ok());
    assert!(with("format", 1.into()).is_err());
    assert!(with("language", "shacl".into()).is_err());
    // no severities in ShEx
    assert!(with("threshold", "warning".into()).is_err());
    assert!(with("reportLimit", 0.into()).is_err());
    assert!(with("timeoutSeconds", 0.into()).is_err());
    assert!(with("dataGraph", "other".into()).is_err());
    assert!(with("schema", serde_json::json!({})).is_err());
}

/// Schemas and maps that cannot be used are refused when the configuration is set,
/// and nothing is installed.
#[test]
fn unusable_schemas_and_maps_are_refused() {
    let store = Store::in_memory(StoreOptions::default());
    let refused = |schema: &str, map: &str| {
        let e = set_config(&store, Some(cfg("reject", schema, map)), &NoImports)
            .err()
            .unwrap_or_else(|| panic!("accepted: {schema} / {map}"));
        format!("{e:#}")
    };
    let ok = "PREFIX ex: <http://ex.org/> ex:S { ex:p . }";
    assert!(refused("ex:S {", "<urn:a>@START").starts_with("schema: line 1"));
    assert!(refused(ok, "{FOCUS a ex:C}@ex:Other").contains("does not define"));
    assert!(refused(ok, "<urn:a>@START").contains("START"));
    assert!(refused(ok, "SPARQL '''SELECT ?focus {}'''@ex:S").contains("SPARQL"));
    assert!(refused(ok, "").starts_with("shapeMap"));
    // EXTERNAL without a definition, imports nothing resolves
    assert!(
        refused("PREFIX ex: <http://ex.org/> ex:S EXTERNAL", "<urn:a>@ex:S").contains("schema")
    );
    assert!(
        refused(
            "PREFIX ex: <http://ex.org/> IMPORT <http://ex.org/other> ex:S { ex:p . }",
            "<urn:a>@ex:S"
        )
        .contains("import")
    );
    let mut c = cfg("reject", ok, "<urn:a>@ex:S");
    c.schema.format = Some("turtle".into());
    assert!(set_config(&store, Some(c), &NoImports).is_err());
    assert!(store.guard().is_none() && !store.guard_required());
}

/// The acceptance example: `reject` is refused while carol does not conform; once she
/// is fixed the guard rejects a person without a name, and skips writes it cannot be
/// affected by.
#[test]
fn reject_mode_over_the_acceptance_example() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let o = set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap();
    let SetOutcome::NotConforming(sum) = o else {
        panic!("carol does not conform")
    };
    assert_eq!((sum.blocking, sum.total), (1, 3));
    assert_eq!(sum.results[0]["node"]["value"], "http://ex.org/carol");
    assert!(!exists(&root, CONFIG_FILE) && s.guard().is_none());

    upd(
        &s,
        "DELETE DATA { ex:carol foaf:age 200 } ; INSERT DATA { ex:carol foaf:name \"Carol\" }",
    )
    .unwrap();
    let (g, sum) = installed(set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap());
    assert!(sum.conforms && sum.blocking == 0 && sum.total == 3);
    assert_eq!(sum.language, GuardLanguage::Shex);
    // the copy and the configuration
    assert_eq!(
        std::fs::read_to_string(root.join(SHEX_SCHEMA_SHEXC_FILE)).unwrap(),
        SCHEMA
    );
    let j = stored_config(&root);
    assert_eq!(
        (j["format"].as_u64(), j["language"].as_str()),
        (Some(u64::from(CONFIG_FORMAT)), Some("shex"))
    );
    assert_eq!(j["schema"]["file"], SHEX_SCHEMA_SHEXC_FILE);
    assert_eq!(j["schema"]["format"], "shexc");
    assert_eq!(j["schema"]["sha256"], sha256_hex(SCHEMA.as_bytes()));
    assert_eq!(j["schema"]["copySha256"], sha256_hex(SCHEMA.as_bytes()));
    assert!(j["schema"].get("inline").is_none() && j.get("updated").is_some());
    let st = g.status();
    assert_eq!((st.shape_count, st.associations), (2, Some(3)));
    assert_eq!(st.baseline.as_ref().unwrap().conforms, Some(true));

    // a person without a name
    let Err(Error::Rejected(r)) = upd(&s, "INSERT DATA { ex:dave a ex:Person }") else {
        panic!("dave was accepted")
    };
    let v = &r.summary;
    assert_eq!(
        (v.language, v.status),
        (GuardLanguage::Shex, GuardStatus::Rejected)
    );
    assert_eq!((v.blocking, v.total, v.by_severity.violation), (1, 4, 1));
    assert_eq!(v.results.len(), 1);
    assert_eq!(v.results[0]["status"], "nonconformant");
    assert_eq!(v.results[0]["node"]["value"], "http://ex.org/dave");
    assert_eq!(v.results[0]["shape"]["value"], "http://ex.org/Person");
    assert!(
        v.results[0]["reason"]
            .as_str()
            .is_some_and(|r| !r.is_empty())
    );
    assert!(
        v.header().contains("lang=shex, blocking=1"),
        "{}",
        v.header()
    );
    assert!(
        r.to_string()
            .starts_with("ShEx validation failed: 1 nonconformant association;")
    );
    // a conforming write is validated, on the associations it affects
    let sum = summary(
        &upd(
            &s,
            "INSERT DATA { ex:dave a ex:Person ; foaf:name \"Dave\" }",
        )
        .unwrap(),
    );
    assert_eq!(
        (sum.status, sum.strategy, sum.total),
        (GuardStatus::Passed, Strategy::Incremental, 4)
    );
    // a named graph outside the data graph: skipped
    let sum = summary(&upd(&s, "INSERT DATA { GRAPH ex:g { ex:erin a ex:Person } }").unwrap());
    assert_eq!(
        (sum.status, sum.strategy),
        (GuardStatus::Skipped, Strategy::None)
    );
    assert!(sum.header().contains("strategy=none, lang=shex"));
    // a predicate no triple constraint mentions: validated all the same, since ex:Org is
    // CLOSED (its nodes may not have it)
    let sum = summary(&upd(&s, "INSERT DATA { ex:dave ex:nickname \"D\" }").unwrap());
    assert_eq!(sum.status, GuardStatus::Passed);
    // the inferred graph is not part of the data graph unless asked
    let sum = summary(
        &upd(
            &s,
            "INSERT DATA { GRAPH <urn:x-sparkles:inferred> { ex:erin a ex:Person } }",
        )
        .unwrap(),
    );
    assert_eq!(sum.status, GuardStatus::Skipped);
    let st = g.status();
    assert_eq!(
        (
            st.counters.rejected,
            st.counters.passed,
            st.counters.skipped
        ),
        (1, 2, 2)
    );
    assert_eq!(st.baseline.unwrap().commit, s.head_commit().seq);
}

#[test]
fn warn_mode_and_bulk_loads() {
    let dir = tempfile::tempdir().unwrap();
    let s = loaded(&dir.path().join("db"));
    // the head does not conform: warn is accepted
    let (g, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!((sum.status, sum.blocking), (GuardStatus::Warned, 1));
    let sum = summary(&upd(&s, "INSERT DATA { ex:dave a ex:Person }").unwrap());
    assert_eq!((sum.status, sum.blocking), (GuardStatus::Warned, 2));
    assert_eq!(g.status().baseline.unwrap().conforms, Some(false));
    // a bulk load is validated too (anything may have changed)
    let r = s
        .load_as(
            &[Source::from_bytes(
                b"<http://ex.org/fay> a <http://ex.org/Person> .".to_vec(),
                RdfFormat::Turtle,
                None,
            )],
            CommitKind::Load,
        )
        .unwrap();
    assert_eq!(r.validation.unwrap().blocking, 3);
    // the report limit cuts the results, not the counts
    let mut c = cfg("warn", SCHEMA, MAP);
    c.report_limit = 1;
    let (_, sum) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert_eq!(
        (sum.blocking, sum.results.len(), sum.truncated),
        (3, 1, true)
    );
}

#[test]
fn reject_mode_rejects_bulk_loads() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(&dir.path().join("db"));
    installed(set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap());
    let e = s.load(&[Source::from_bytes(
        b"<http://ex.org/fay> a <http://ex.org/Person> .".to_vec(),
        RdfFormat::Turtle,
        None,
    )]);
    assert!(matches!(e, Err(Error::Rejected(_))), "{e:?}");
    assert_eq!(s.snapshot().len(), 0);
}

/// Reopened, the guard is installed from the copy, without resolving anything: an
/// import resolved when the configuration was set is merged into a ShExJ copy, which
/// keeps the schema's prefixes for the shape map.
#[test]
fn imports_are_resolved_once_and_the_copy_reinstalls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    upd(&s, "INSERT DATA { ex:carol foaf:name \"Carol\" }").unwrap();
    upd(&s, "DELETE DATA { ex:carol foaf:age 200 }").unwrap();
    let common = crate::parse_schema(
        "PREFIX foaf: <http://xmlns.com/foaf/0.1/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
         <http://ex.org/Named> { foaf:name xsd:string }",
        None,
        None,
    )
    .unwrap();
    let resolver = FileResolver {
        inline: [("http://ex.org/common".to_string(), common)].into(),
        ..Default::default()
    };
    let schema = "PREFIX ex: <http://ex.org/> IMPORT <http://ex.org/common>
        ex:Person @ex:Named AND EXTRA a { a [ex:Person] }";
    // the map uses the schema's prefixes
    let (_, sum) = installed(set_config(&s, Some(cfg("reject", schema, MAP)), &resolver).unwrap());
    assert_eq!(sum.total, 3);
    assert!(!exists(&root, SHEX_SCHEMA_SHEXC_FILE) && exists(&root, SHEX_SCHEMA_SHEXJ_FILE));
    let j = stored_config(&root);
    assert_eq!(j["schema"]["file"], SHEX_SCHEMA_SHEXJ_FILE);
    assert_eq!(j["schema"]["format"], "shexj");
    assert_eq!(j["schema"]["prefixes"]["ex"], "http://ex.org/");
    assert_eq!(j["schema"]["sha256"], sha256_hex(schema.as_bytes()));
    let copy = std::fs::read_to_string(root.join(SHEX_SCHEMA_SHEXJ_FILE)).unwrap();
    assert!(copy.contains("http://ex.org/Named") && !copy.contains("imports"));
    assert_eq!(j["schema"]["copySha256"], sha256_hex(copy.as_bytes()));
    assert_ne!(j["schema"]["copySha256"], j["schema"]["sha256"]);
    drop(s);

    let s = open(&root);
    assert!(s.guard_required());
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:x a ex:Person }"),
        Err(Error::GuardMissing(_))
    ));
    let g = install(&s).unwrap().unwrap();
    assert_eq!(g.status().shape_count, 2);
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:x a ex:Person }"),
        Err(Error::Rejected(_))
    ));
    upd(&s, "INSERT DATA { ex:x a ex:Person ; foaf:name \"X\" }").unwrap();
    // no shape is CLOSED: a predicate no triple constraint mentions is not validated
    let sum = summary(&upd(&s, "INSERT DATA { ex:x ex:nickname \"X\" }").unwrap());
    assert_eq!(
        (sum.status, sum.strategy),
        (GuardStatus::Skipped, Strategy::None)
    );
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:x foaf:name \"Y\" }"),
        Err(Error::Rejected(_))
    ));
    // the configuration given back without the text keeps the copy
    let mut c: ShexValidationConfig = serde_json::from_value(stored_config(&root)).unwrap();
    c.mode = GuardMode::Warn;
    let (g, _) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert_eq!(g.config().schema.prefixes["ex"], "http://ex.org/");
    assert_eq!(stored_config(&root)["mode"], "warn");
    // a file outside the copies is never read
    let mut c = g.config().clone();
    c.schema.file = Some("../secret.shex".into());
    assert!(set_config(&s, Some(c), &NoImports).is_err());

    // a clone keeps the configuration and the copy
    let copy = dir.path().join("clone");
    s.clone_to(&copy, &Default::default()).unwrap();
    assert!(exists(&copy, SHEX_SCHEMA_SHEXJ_FILE));
    let c = open(&copy);
    assert_eq!(install(&c).unwrap().unwrap().config().mode, GuardMode::Warn);
    drop(c);
    // Older imported-schema configurations keep the original source hash too.
    let mut legacy = stored_config(&copy);
    legacy["format"] = 2.into();
    legacy["schema"]
        .as_object_mut()
        .unwrap()
        .remove("copySha256");
    std::fs::write(copy.join(CONFIG_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
    let c = open(&copy);
    let guard = install(&c).unwrap().unwrap();
    assert!(guard.status().last_full_millis.is_some());
    assert_eq!(guard.status().baseline.unwrap().blocking, 0);
    assert_eq!(guard.config().schema.prefixes["ex"], "http://ex.org/");
}

#[test]
fn shexj_schemas_are_copied_verbatim() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let shexj = r#"{"@context": "http://www.w3.org/ns/shex.jsonld", "type": "Schema",
      "shapes": [{"id": "http://ex.org/Org", "type": "Shape",
        "expression": {"type": "TripleConstraint", "predicate": "http://ex.org/city"}}]}"#;
    let c = config(serde_json::json!({"language": "shex", "mode": "reject",
        "schema": {"inline": shexj}, "shapeMap": [{"node": "{FOCUS a <http://ex.org/Org>}",
        "shape": "<http://ex.org/Org>"}]}))
    .unwrap();
    let (g, sum) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert_eq!(sum.total, 1);
    assert_eq!(
        std::fs::read_to_string(root.join(SHEX_SCHEMA_SHEXJ_FILE)).unwrap(),
        shexj
    );
    assert_eq!(g.config().schema.format.as_deref(), Some("shexj"));
    assert!(g.config().schema.prefixes.is_empty());
    assert_eq!(
        g.config().schema.copy_sha256.as_deref(),
        Some(sha256_hex(shexj.as_bytes()).as_str())
    );
    drop(s);
    let s = open(&root);
    install(&s).unwrap().unwrap();
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:acme2 a ex:Org }"),
        Err(Error::Rejected(_))
    ));
}

/// Setting a ShEx configuration removes a SHACL one's files; turning validation off
/// removes every file, and a reopened store has no guard.
#[test]
fn switching_languages_and_turning_off() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    std::fs::write(
        root.join(sparkles_core::guard::config::SHACL_SHAPES_FILE),
        "",
    )
    .unwrap();
    std::fs::write(
        root.join(CONFIG_FILE),
        r#"{"format":1,"mode":"warn","shapes":{"file":"validation-shapes.ttl"}}"#,
    )
    .unwrap();
    installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert!(!exists(
        &root,
        sparkles_core::guard::config::SHACL_SHAPES_FILE
    ));
    assert!(exists(&root, SHEX_SCHEMA_SHEXC_FILE));
    assert_eq!(
        sparkles_core::guard::config::config_language(&root).unwrap(),
        Some(GuardLanguage::Shex)
    );
    assert!(matches!(
        set_config(&s, None, &NoImports).unwrap(),
        SetOutcome::Removed
    ));
    for f in sparkles_core::guard::config::FILES {
        assert!(!exists(&root, f), "{f}");
    }
    assert!(s.guard().is_none() && !s.guard_required());
    drop(s);
    let s = open(&root);
    assert!(install(&s).unwrap().is_none());
    assert!(!s.guard_required());
    upd(&s, "INSERT DATA { ex:dave a ex:Person }").unwrap();
}

#[test]
fn in_memory_stores_keep_no_files() {
    let s = Store::in_memory(StoreOptions::default());
    let (g, sum) = installed(set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!(sum.total, 0);
    assert!(
        g.status()
            .warnings
            .iter()
            .any(|w| w.contains("selects no nodes"))
    );
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:dave a ex:Person }"),
        Err(Error::Rejected(_))
    ));
    // the copy of an earlier configuration exists only on disk
    let mut c = g.config().clone();
    c.mode = GuardMode::Warn;
    assert!(set_config(&s, Some(c), &NoImports).is_err());
}

fn read_predicates(ir: &crate::ir::Ir, map: &ShapeMap) -> Option<Vec<String>> {
    let plan = incremental::Plan::new(ir, map, &WriteOptions::default()).unwrap();
    let mut names: Vec<_> = plan.reads()?.cloned().collect();
    names.sort_unstable();
    names.dedup();
    Some(names)
}

#[test]
fn closed_shapes_read_every_predicate() {
    let schema = crate::compile(
        &crate::parse_schema(SCHEMA, None, None).unwrap(),
        &NoImports,
    )
    .unwrap();
    let map = parse_map(&MapSource::Compact(MAP.into()), &schema).unwrap();
    // ex:Org is CLOSED
    assert_eq!(read_predicates(schema.ir(), &map), None);
    let open = crate::compile(
        &crate::parse_schema(
            "PREFIX ex: <http://ex.org/> ex:S { ex:p @ex:T ; ^ex:q . } ex:T { ex:r . }",
            None,
            None,
        )
        .unwrap(),
        &NoImports,
    )
    .unwrap();
    let map = parse_map(
        &MapSource::Compact("{FOCUS ex:s _}@ex:S, <http://ex.org/a>@ex:T".into()),
        &open,
    )
    .unwrap();
    let ex = |l: &str| format!("http://ex.org/{l}");
    assert_eq!(
        read_predicates(open.ir(), &map),
        Some(vec![ex("p"), ex("q"), ex("r"), ex("s")])
    );
}

/// A shape that extends another reads every outgoing arc of its nodes (its parts and
/// its remainder), so no write is skipped for its predicate and a write to a parent's
/// arcs is validated.
#[test]
fn extending_shapes_are_revalidated_on_every_write() {
    let schema = "PREFIX ex: <http://ex.org/>
        ex:P { ex:name . } ex:S EXTENDS @ex:P { ex:school . }";
    let compiled = crate::compile(
        &crate::parse_schema(schema, None, None).unwrap(),
        &NoImports,
    )
    .unwrap();
    let map = parse_map(
        &MapSource::Compact("{FOCUS ex:school _}@ex:S".into()),
        &compiled,
    )
    .unwrap();
    assert_eq!(read_predicates(compiled.ir(), &map), None);
    let dir = tempfile::tempdir().unwrap();
    let s = open(&dir.path().join("db"));
    s.load(&[Source::from_bytes(
        b"@prefix ex: <http://ex.org/> . ex:a ex:name \"A\" ; ex:school 1 .".to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let c = cfg("warn", schema, "{FOCUS ex:school _}@ex:S");
    let (_, sum) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.total), (0, 1));
    let v = summary(&upd(&s, "DELETE DATA { ex:a ex:name \"A\" }").unwrap());
    assert_eq!((v.blocking, v.total), (1, 1));
}

// ---------------------------------------------------- the predicate skip ---------

const EX: &str = "http://ex.org/";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

/// A schema with recursion, negation, inverse constraints, value sets and a node that
/// is never in the base data (`ex:n9`); its triple constraints read `ex:p`, `ex:q` and
/// `rdf:type`, the map's selectors `rdf:type`, `ex:q` and `ex:s`.
const SKIP_SCHEMA: &str =
    "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
ex:S { ex:p @ex:T * ; ^ex:q . ? ; a [ex:C] ? }
ex:T { ex:p [ex:n1 ex:n2 ex:n9] ? ; ex:q xsd:integer * }
ex:U NOT @ex:S
ex:V [ex:n0 ex:n3 ex:n9]";
const SKIP_MAP: &str = "{FOCUS a ex:C}@ex:S, ex:n0@ex:T, ex:n9@ex:V, ex:n9@ex:U, \
     {FOCUS ex:q _}@ex:U, {FOCUS ex:s _}@ex:U, {ex:n1 ex:s FOCUS}@ex:T, ex:n4@ex:S";

/// Nodes `n0`…`n4` and `n9`; predicates `p`, `q`, `rdf:type`, `s` (read) and `r` (not
/// read); objects are nodes, integers, or `ex:C`.
fn node(i: u8) -> Term {
    let n = if i == 5 { 9 } else { i };
    NamedNode::new_unchecked(format!("{EX}n{n}")).into()
}

fn pred(i: u8) -> NamedNode {
    match i {
        0 => NamedNode::new_unchecked(format!("{EX}p")),
        1 => NamedNode::new_unchecked(format!("{EX}q")),
        2 => NamedNode::new_unchecked(RDF_TYPE),
        3 => NamedNode::new_unchecked(format!("{EX}s")),
        _ => NamedNode::new_unchecked(format!("{EX}r")),
    }
}

fn object(i: u8) -> Term {
    match i {
        0..=5 => node(i),
        6 => NamedNode::new_unchecked(format!("{EX}C")).into(),
        _ => Literal::from(i64::from(i) - 7).into(),
    }
}

type Triple = (u8, u8, u8);

fn triple() -> impl Gen<Value = Triple> {
    (0u8..6, 0u8..5, 0u8..10)
}

/// A change: insert or delete, mostly with a predicate the schema does not read.
fn change() -> impl Gen<Value = (bool, Triple)> {
    let pred = prop_oneof![3 => Just(4u8), 2 => 0u8..4];
    (any::<bool>(), (0u8..6, pred, 0u8..10))
}

fn write(
    s: &Store,
    changes: &[(bool, Triple)],
) -> sparkles_core::Result<sparkles_core::commit::Receipt> {
    let mut t = s.write();
    for &(ins, (a, b, c)) in changes {
        let q = [
            t.intern(&node(a))?,
            t.intern(&pred(b).into())?,
            t.intern(&object(c))?,
            Id::DEFAULT_GRAPH,
        ];
        if ins {
            t.insert(q)?;
        } else {
            t.delete(q)?;
        }
    }
    t.commit()
}

/// (node, shape, status) of every association.
fn verdicts(g: &ShexGuard, snap: &Arc<Snapshot>) -> Vec<(Term, crate::ShapeLabel, Status)> {
    let m = g.model();
    crate::validate(snap, &m.schema, &m.map, &ValidateOptions::default())
        .unwrap()
        .results
        .into_iter()
        // This test oracle deliberately makes an independent application model copy.
        .map(|r| (r.node.as_term().clone(), r.shape, r.status))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// A write the guard skips because no changed predicate is read never changes a
    /// verdict, and a write of only unread predicates is always skipped.
    #[test]
    fn the_predicate_skip_never_changes_a_verdict(
        base in proptest::collection::vec(triple(), 0..24),
        changes in proptest::collection::vec(change(), 1..6),
    ) {
        let s = Store::in_memory(StoreOptions::default());
        write(&s, &base.iter().map(|t| (true, *t)).collect::<Vec<_>>()).unwrap();
        let (g, _) = installed(
            set_config(&s, Some(cfg("warn", SKIP_SCHEMA, SKIP_MAP)), &NoImports).unwrap(),
        );
        prop_assert!(g.model().plan.reads().is_some());
        let before = verdicts(&g, &s.snapshot());
        let r = write(&s, &changes).unwrap();
        let Some(v) = r.validation else {
            // no net change: nothing to validate
            return Ok(());
        };
        let unread = changes.iter().all(|(_, (_, p, _))| *p == 4);
        if unread {
            prop_assert_eq!(v.status, GuardStatus::Skipped);
        }
        if v.status == GuardStatus::Skipped {
            prop_assert_eq!(verdicts(&g, &s.snapshot()), before);
        }
    }
}

/// A ShExR schema is copied as ShExJ, with the Turtle's prefixes kept for the shape map,
/// and the copy reinstalls.
#[test]
fn shexr_schemas_are_copied_as_shexj() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    upd(
        &s,
        "DELETE DATA { ex:carol foaf:age 200 } ; INSERT DATA { ex:carol foaf:name \"Carol\" }",
    )
    .unwrap();
    let turtle = crate::Schema::parse_shexc(SCHEMA, None)
        .unwrap()
        .to_shexr_turtle();
    assert!(turtle.contains("PREFIX ex: <http://ex.org/>"), "{turtle}");
    let c = config(serde_json::json!({"language": "shex", "mode": "reject",
        "schema": {"inline": turtle, "format": "shexr"}, "shapeMap": MAP}))
    .unwrap();
    // the map's ex: is the Turtle's
    let (g, sum) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert!(sum.conforms && sum.total == 3, "{:?}", sum.results);
    assert!(!exists(&root, SHEX_SCHEMA_SHEXC_FILE) && exists(&root, SHEX_SCHEMA_SHEXJ_FILE));
    let j = stored_config(&root);
    assert_eq!(j["schema"]["format"], "shexj");
    assert_eq!(j["schema"]["prefixes"]["ex"], "http://ex.org/");
    assert_eq!(
        j["schema"]["prefixes"]["foaf"],
        "http://xmlns.com/foaf/0.1/"
    );
    assert_eq!(j["schema"]["sha256"], sha256_hex(turtle.as_bytes()));
    assert_eq!(g.status().shape_count, 2);
    // the copy is the schema
    let copy = std::fs::read_to_string(root.join(SHEX_SCHEMA_SHEXJ_FILE)).unwrap();
    assert_eq!(j["schema"]["copySha256"], sha256_hex(copy.as_bytes()));
    assert_ne!(j["schema"]["copySha256"], j["schema"]["sha256"]);
    let from_c = crate::Schema::parse_shexc(SCHEMA, None).unwrap();
    assert_eq!(
        crate::Schema::from_shexj(&copy)
            .unwrap()
            .to_shexj()
            .unwrap(),
        from_c.to_shexj().unwrap()
    );
    drop(s);

    let s = open(&root);
    install(&s).unwrap().unwrap();
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:dave a ex:Person }"),
        Err(Error::Rejected(_))
    ));
    upd(
        &s,
        "INSERT DATA { ex:dave a ex:Person ; foaf:name \"Dave\" }",
    )
    .unwrap();
    // a ShExR text that is not a schema is refused, and nothing changes
    let c = config(serde_json::json!({"language": "shex", "mode": "reject",
        "schema": {"inline": "<http://ex.org/a> <http://ex.org/b> 1 .", "format": "shexr"},
        "shapeMap": MAP}))
    .unwrap();
    let e = set_config(&s, Some(c), &NoImports).err().unwrap();
    assert!(format!("{e:#}").contains("sx:Schema"), "{e:#}");
    assert_eq!(stored_config(&root)["schema"]["format"], "shexj");
    drop(s);
    // Legacy ShExR copies must not compare their ShExJ bytes with the Turtle hash.
    let mut legacy = stored_config(&root);
    legacy["format"] = 2.into();
    legacy["schema"]
        .as_object_mut()
        .unwrap()
        .remove("copySha256");
    std::fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
    let s = open(&root);
    let guard = install(&s).unwrap().unwrap();
    assert!(guard.status().last_full_millis.is_some());
    assert_eq!(guard.status().baseline.unwrap().blocking, 0);
    assert_eq!(guard.config().schema.prefixes["ex"], "http://ex.org/");
}

/// SPARQL selectors, which every validated write would run, are refused when the
/// configuration is set (compact or JSON maps, whatever the query), and nothing is
/// installed or written.
#[test]
fn sparql_selectors_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let selector = "SPARQL '''SELECT ?focus { ?focus a <http://ex.org/Person> }'''";
    for map in [
        serde_json::json!(format!("{selector}@ex:Person")),
        serde_json::json!(format!("ex:alice@ex:Person, {selector}@ex:Person")),
        serde_json::json!([{"node": selector, "shape": "http://ex.org/Person"}]),
    ] {
        let c = config(serde_json::json!({"language": "shex", "mode": "warn",
            "schema": {"inline": SCHEMA, "format": "shexc"}, "shapeMap": map}))
        .unwrap();
        let e = set_config(&s, Some(c), &NoImports).err().unwrap();
        let e = format!("{e:#}");
        assert!(
            e.contains("SPARQL node selectors are not allowed in write-time validation"),
            "{map}: {e}"
        );
    }
    // a selector that is not a SELECT query is a syntax error of the map
    let e = set_config(
        &s,
        Some(cfg("warn", SCHEMA, "SPARQL 'ASK {}'@ex:Person")),
        &NoImports,
    )
    .err()
    .unwrap();
    assert!(format!("{e:#}").starts_with("shapeMap: line 1"), "{e:#}");
    assert!(s.guard().is_none() && !s.guard_required());
    assert!(!exists(&root, CONFIG_FILE));
}

// ------------------------------------------------- incremental validation --------

/// Recursion through `ex:s` and an inverse reference, negation, value sets, and a node
/// that is never in the base data (`ex:n9`).
const INC_SCHEMA: &str =
    "PREFIX ex: <http://ex.org/> PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
ex:S { ex:p @ex:T * ; ^ex:q @ex:S ? ; a [ex:C] ? }
ex:T { ex:p [ex:n1 ex:n2 ex:n9] ? ; ex:q xsd:integer * ; ex:s @ex:S ? }
ex:U NOT @ex:S
ex:V [ex:n0 ex:n3 ex:n9]";

fn label_key(l: &crate::ShapeLabel) -> String {
    match l {
        crate::ShapeLabel::Iri(s) | crate::ShapeLabel::BNode(s) => s.clone(),
        crate::ShapeLabel::Start => "null".into(),
    }
}

fn term_key(t: &Term) -> String {
    match t {
        Term::NamedNode(n) => n.as_str().to_string(),
        Term::BlankNode(b) => b.as_str().to_string(),
        Term::Literal(l) => l.value().to_string(),
        Term::Triple(t) => t.to_string(),
    }
}

/// The nonconformant associations of a state, as `node|shape`.
fn nonconformant(v: &[(Term, crate::ShapeLabel, Status)]) -> Vec<String> {
    let mut out: Vec<String> = v
        .iter()
        .filter(|(_, _, s)| *s == Status::Nonconformant)
        .map(|(n, l, _)| format!("{}|{}", term_key(n), label_key(l)))
        .collect();
    out.sort();
    out
}

proptest! {
    // `SPARKLES_SHEX_CASES=n` runs n cases
    #![proptest_config(ProptestConfig::with_cases(
        std::env::var("SPARKLES_SHEX_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(128)
    ))]

    /// Every write's counts are those of a full validation, and every association the
    /// write makes nonconformant is listed, whether the guard validated incrementally
    /// or in full. In grandfather `reject` mode a write is rejected exactly when it
    /// introduces a nonconformant association, and `introduced` counts them.
    #[test]
    fn incremental_counts_equal_full_validation(
        base in proptest::collection::vec(triple(), 0..24),
        writes in proptest::collection::vec(proptest::collection::vec(change(), 1..5), 1..8),
        closed in any::<bool>(),
        grandfather in any::<bool>(),
        in_graph in any::<bool>(),
    ) {
        let s = Store::in_memory(StoreOptions::default());
        write(&s, &base.iter().map(|t| (true, *t)).collect::<Vec<_>>()).unwrap();
        // a CLOSED shape makes every predicate read
        let schema = if closed {
            format!("{INC_SCHEMA}\nex:W CLOSED {{ ex:p . * }}")
        } else {
            INC_SCHEMA.to_string()
        };
        let map = format!("{SKIP_MAP}, ex:n2@ex:W");
        let map = if closed { map.as_str() } else { SKIP_MAP };
        let mut c = cfg(if grandfather { "reject" } else { "warn" }, &schema, map);
        if grandfather {
            c.baseline = BaselinePolicy::Grandfather;
        }
        // the same schema in a ShExR graph of the dataset
        if in_graph {
            put_shexr(&s, &schema, SCHEMA_GRAPH);
            c.schema = SchemaSource {
                graphs: Some(vec![SCHEMA_GRAPH.into()]),
                prefixes: [("ex".to_string(), EX.to_string())].into(),
                ..Default::default()
            };
        }
        let (g, _) = installed(set_config(&s, Some(c), &NoImports).unwrap());
        for w in &writes {
            let before = verdicts(&g, &s.snapshot());
            let head = s.head_commit().seq;
            let r = write(&s, w);
            let after = verdicts(&g, &s.snapshot());
            let (nb, na) = (nonconformant(&before), nonconformant(&after));
            let r = match r {
                Err(Error::Rejected(rej)) => {
                    prop_assert!(grandfather);
                    prop_assert_eq!(s.head_commit().seq, head);
                    prop_assert_eq!(&after, &before);
                    let v = rej.summary;
                    prop_assert!(v.introduced.unwrap() > 0);
                    // the first result listed is new
                    let first = &v.results[0];
                    let x = format!(
                        "{}|{}",
                        first["node"]["value"].as_str().unwrap_or_default(),
                        first["shape"]["value"].as_str().unwrap_or("null")
                    );
                    prop_assert!(!nb.contains(&x), "{} was not new", x);
                    continue;
                }
                r => r.unwrap(),
            };
            // the quality record has the state after every write
            let head = s.head_commit().seq;
            let recorded = g.quality().unwrap().head(head, |_| true).unwrap();
            prop_assert!(recorded.is_some(), "commit {} is not recorded", head);
            let mut recorded: Vec<String> = recorded
                .unwrap()
                .results
                .unwrap()
                .iter()
                .map(|(_, t)| {
                    let r: serde_json::Value = serde_json::from_str(t.json()).unwrap();
                    format!(
                        "{}|{}",
                        r["node"]["value"].as_str().unwrap_or_default(),
                        r["shape"]["value"].as_str().unwrap_or("null")
                    )
                })
                .collect();
            recorded.sort();
            prop_assert_eq!(&recorded, &na);
            let Some(v) = r.validation else { continue };
            if v.status == GuardStatus::Skipped {
                prop_assert_eq!(&after, &before);
                continue;
            }
            prop_assert_eq!(v.blocking as usize, na.len());
            prop_assert_eq!(v.total as usize, after.len());
            prop_assert_eq!(g.status().baseline.unwrap().blocking as usize, na.len());
            if grandfather {
                prop_assert_eq!(v.introduced, Some(0));
                let new: Vec<&String> = na.iter().filter(|x| !nb.contains(x)).collect();
                prop_assert!(new.is_empty(), "committed with new {:?}", new);
            }
            let listed: Vec<String> = v
                .results
                .iter()
                .map(|r| {
                    format!(
                        "{}|{}",
                        r["node"]["value"].as_str().unwrap_or_default(),
                        r["shape"]["value"].as_str().unwrap_or("null")
                    )
                })
                .collect();
            for x in &listed {
                prop_assert!(na.contains(x), "listed {} is not nonconformant", x);
            }
            for x in na.iter().filter(|x| !nb.contains(x)) {
                prop_assert!(listed.contains(x), "new {} not listed ({:?})", x, v.strategy);
            }
        }
    }
}

/// The record of a ShEx guard names the commit that introduced each nonconformant
/// association, across a restart, and follows its failures.
#[test]
fn the_quality_record_names_introducing_commits() {
    let dir = tempfile::tempdir().unwrap();
    let since = |g: &ShexGuard, commit: u64| -> Vec<(String, Option<u64>, String)> {
        let r = g.quality().unwrap().head(commit, |_| true).unwrap();
        let mut v: Vec<_> = r
            .unwrap()
            .results
            .unwrap()
            .into_iter()
            .map(|(_, t)| (t.focus.to_string(), t.since, t.group.component.clone()))
            .collect();
        v.sort();
        v
    };
    let schema = "PREFIX ex: <http://ex.org/>\nex:S { ex:p [1 2] }";
    let (a, b) = {
        let s = open(dir.path());
        upd(&s, "INSERT DATA { ex:a a ex:T }").unwrap();
        installed(
            set_config(
                &s,
                Some(cfg("warn", schema, "{FOCUS a ex:T}@ex:S")),
                &NoImports,
            )
            .unwrap(),
        );
        upd(&s, "INSERT DATA { ex:b a ex:T }").unwrap();
        let b = s.head_commit().seq;
        (b - 1, b)
    };
    assert!(exists(dir.path(), sparkles_core::guard::quality::SHEX_FILE));
    let s = open(dir.path());
    let g = install(&s).unwrap().unwrap();
    let kind = "cardinality".to_string();
    let iri = |n: &str| format!("<http://ex.org/{n}>");
    assert_eq!(
        since(&g, b),
        [
            (iri("a"), None, kind.clone()),
            (iri("b"), Some(b), kind.clone())
        ]
    );
    // another failure of the same association keeps its commit
    upd(&s, "INSERT DATA { ex:b ex:p 9 }").unwrap();
    let now = since(&g, b + 1);
    assert_eq!((now[1].1, now[1].2 != kind), (Some(b), true), "{now:?}");
    upd(
        &s,
        "DELETE DATA { ex:b ex:p 9 } ; INSERT DATA { ex:b ex:p 1 }",
    )
    .unwrap();
    assert_eq!(since(&g, b + 2), [(iri("a"), None, kind)]);
    // the full validation of a past state gives the same keys
    let snap = s
        .snapshot_at(&sparkles_core::history::At::Commit(a), &Default::default())
        .unwrap()
        .0;
    let (all, t) = g
        .quality_results(&g.quality_model(), &snap, None, &WriteOptions::default())
        .unwrap();
    let all = all.results().unwrap();
    assert_eq!((all.len(), t.violation), (1, 1));
    let node = Term::NamedNode(NamedNode::new_unchecked("http://ex.org/a"));
    let (one, _) = g
        .quality_results(
            &g.quality_model(),
            &snap,
            Some(&[node]),
            &WriteOptions::default(),
        )
        .unwrap();
    assert_eq!(one.results().unwrap()[0].key, all[0].key);
    // turning the record off removes it, and turning it on again starts a new one
    let mut c = cfg("warn", schema, "{FOCUS a ex:T}@ex:S");
    c.record = false;
    let set = |c| installed(set_config(&s, Some(c), &NoImports).unwrap());
    set(c.clone());
    let file = sparkles_core::guard::quality::SHEX_FILE;
    assert!(!exists(dir.path(), file));
    c.record = true;
    set(c);
    assert!(exists(dir.path(), file));
}

/// A record that cannot be removed never makes the configuration on disk and the guard
/// that runs differ.
#[test]
fn a_record_that_cannot_be_removed_leaves_no_half_installed_guard() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    let schema = "PREFIX ex: <http://ex.org/>\nex:S { ex:p [1 2] }";
    let mut c = cfg("warn", schema, "{FOCUS a ex:T}@ex:S");
    let set = |c| set_config(&s, Some(c), &NoImports);
    let (g, _) = installed(set(c.clone()).unwrap());
    let old = g.quality().unwrap().clone();
    let same =
        |g: &Arc<ShexGuard>| std::ptr::addr_eq(Arc::as_ptr(&s.guard().unwrap()), Arc::as_ptr(g));
    let log = dir.path().join(sparkles_core::guard::quality::SHEX_FILE);
    // a directory in its place cannot be removed as a file
    std::fs::remove_file(&log).unwrap();
    std::fs::create_dir(&log).unwrap();
    c.record = false;
    let (g, _) = installed(set(c.clone()).unwrap());
    assert!(same(&g) && g.quality().is_none());
    assert!(old.reader().is_err(), "the old record has ended");
    assert_eq!(stored_config(dir.path())["record"], false);
    // turning it on is refused as long as the old one is there
    c.record = true;
    assert!(set(c.clone()).is_err());
    assert!(same(&g));
    assert_eq!(stored_config(dir.path())["record"], false);
    std::fs::remove_dir(&log).unwrap();
    let (g, _) = installed(set(c).unwrap());
    assert!(same(&g) && log.is_file());
}

/// Grandfather mode: `reject` is enabled while carol does not conform, writes that
/// leave her as she is pass, a write that adds a nonconformant person is rejected, and
/// the setting survives a restart.
#[test]
fn grandfather_mode_blocks_only_new_associations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let mut c = cfg("reject", SCHEMA, MAP);
    c.baseline = BaselinePolicy::Grandfather;
    let (_, sum) = installed(set_config(&s, Some(c), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.introduced), (1, Some(0)));
    assert_eq!(stored_config(&root)["baseline"], "grandfather");
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:dave a ex:Person ; foaf:name \"Dave\" }",
        )
        .unwrap(),
    );
    assert_eq!(
        (v.status, v.strategy, v.blocking, v.introduced),
        (GuardStatus::Passed, Strategy::Incremental, 1, Some(0))
    );
    // carol's own write keeps her nonconformant: nothing new
    let v = summary(&upd(&s, "INSERT DATA { ex:carol foaf:knows ex:dave }").unwrap());
    assert_eq!((v.status, v.introduced), (GuardStatus::Passed, Some(0)));
    let Err(Error::Rejected(r)) = upd(&s, "INSERT DATA { ex:erin a ex:Person }") else {
        panic!("erin has no name")
    };
    assert_eq!((r.summary.blocking, r.summary.introduced), (2, Some(1)));
    assert_eq!(r.summary.results[0]["node"]["value"], "http://ex.org/erin");
    assert!(
        r.to_string().contains("1 new nonconformant association;"),
        "{r}"
    );
    drop(s);
    let s = open(&root);
    install(&s).unwrap().unwrap();
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:erin a ex:Person }"),
        Err(Error::Rejected(_))
    ));
    // a full validation (the state unknown) compares with the state before the write
    s.guard().unwrap().bypassed(s.snapshot().commit + 1);
    let v = summary(&upd(&s, "INSERT DATA { ex:fay a ex:Person ; foaf:name \"F\" }").unwrap());
    assert_eq!(
        (v.strategy, v.fallback.as_deref(), v.introduced),
        (Strategy::Full, Some("baseline"), Some(0))
    );
}

/// A recursive reference over a connected graph (a ring of people who know the next
/// one): a write that changes no typing validates only the node it touches, and one
/// that does validates the nodes the change reaches.
#[test]
fn typing_changes_propagate_along_references() {
    let s = Store::in_memory(StoreOptions::default());
    let n = 300;
    let mut data = String::from(
        "@prefix ex: <http://ex.org/> . @prefix foaf: <http://xmlns.com/foaf/0.1/> .\n",
    );
    for i in 0..n {
        data.push_str(&format!(
            "ex:p{i} a ex:Person ; foaf:name \"P{i}\" ; foaf:knows ex:p{} .\n",
            (i + 1) % n
        ));
    }
    s.load(&[Source::from_bytes(
        data.into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let (_, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.total), (0, n));
    // every person reaches p0, but p0's typing does not change
    let v = summary(&upd(&s, "INSERT DATA { ex:p0 foaf:knows ex:p7 }").unwrap());
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking),
        (Strategy::Incremental, Some(1), 0)
    );
    // a nameless person p3 knows: everyone reaches p3, and no one conforms
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:bad a ex:Person . ex:p3 foaf:knows ex:bad }",
        )
        .unwrap(),
    );
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking, v.total),
        (Strategy::Incremental, Some(n + 1), n + 1, n + 1)
    );
    // a write between nonconformant people changes nothing either
    let v = summary(&upd(&s, "INSERT DATA { ex:p9 foaf:knows ex:p20 }").unwrap());
    assert_eq!((v.focus_nodes, v.blocking), (Some(1), n + 1));
    // naming bad fixes everyone
    let v = summary(&upd(&s, "INSERT DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking),
        (Strategy::Incremental, Some(n + 1), 0)
    );
}

/// A change that propagates over several rounds of typing decodes and associates each
/// member of the region once, not once per round, and gives the counts a full
/// validation gives.
#[test]
fn propagation_rounds_reuse_decoded_region_members() {
    let s = Store::in_memory(StoreOptions::default());
    let n = 200;
    s.load(&[Source::from_bytes(
        ring(n).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let (g, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.total), (0, n));
    incremental::take_decoded();
    // p3 knows a nameless person: p3's typing changes in the first round, and every
    // person, who reaches p3, joins for a second one
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:bad a ex:Person . ex:p3 foaf:knows ex:bad }",
        )
        .unwrap(),
    );
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking, v.total),
        (Strategy::Incremental, Some(n + 1), n + 1, n + 1)
    );
    let (decoded, rounds) = incremental::take_decoded();
    assert!(rounds >= 2, "{rounds} rounds");
    assert_eq!(decoded, n as usize + 1, "each member decoded once");
    // the counts are a full validation's
    let snap = s.snapshot();
    let full = nonconformant(&verdicts(&g, &snap));
    assert_eq!(full.len() as u64, v.blocking);
    // naming bad fixes everyone, again over two rounds
    let v = summary(&upd(&s, "INSERT DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking),
        (Strategy::Incremental, Some(n + 1), 0)
    );
    let (decoded, rounds) = incremental::take_decoded();
    assert!(rounds >= 2, "{rounds} rounds");
    assert_eq!(decoded, n as usize + 1, "each member decoded once");
}

/// Many FOCUS selectors that select the same people for the same shape: the region
/// keeps one association per distinct pair of each member, not one per selector that
/// matches it, and the counts are a full validation's.
#[test]
fn overlapping_focus_selectors_cache_each_pair_once() {
    let s = Store::in_memory(StoreOptions::default());
    let n = 200;
    s.load(&[Source::from_bytes(
        ring(n).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let repeats = 25;
    let mut selectors = Vec::new();
    for _ in 0..repeats {
        for sel in [
            "{FOCUS a ex:Person}",
            "{FOCUS a _}",
            "{FOCUS foaf:name _}",
            "{FOCUS foaf:knows _}",
        ] {
            selectors.push(format!("{sel}@ex:Person"));
        }
    }
    let map = selectors.join(", ");
    let (g, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, &map)), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.total), (0, n));
    incremental::take_decoded();
    incremental::take_cached();
    // every person joins the region over two rounds of typing
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:bad a ex:Person . ex:p3 foaf:knows ex:bad }",
        )
        .unwrap(),
    );
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking, v.total),
        (Strategy::Incremental, Some(n + 1), n + 1, n + 1)
    );
    let (decoded, _) = incremental::take_decoded();
    assert_eq!(decoded, n as usize + 1);
    // one pair per member, against 4 * repeats selectors matching each person
    assert_eq!(incremental::take_cached(), n as usize + 1);
    let snap = s.snapshot();
    let full = nonconformant(&verdicts(&g, &snap));
    assert_eq!(full.len() as u64, v.blocking);
    let v = summary(&upd(&s, "INSERT DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking),
        (Strategy::Incremental, Some(n + 1), 0)
    );
    assert_eq!(incremental::take_cached(), n as usize + 1);
}

/// A ring of `n` people, each knowing the next, as Turtle.
fn ring(n: u64) -> String {
    let mut data = String::from(
        "@prefix ex: <http://ex.org/> . @prefix foaf: <http://xmlns.com/foaf/0.1/> .\n",
    );
    for i in 0..n {
        data.push_str(&format!(
            "ex:p{i} a ex:Person ; foaf:name \"P{i}\" ; foaf:knows ex:p{} .\n",
            (i + 1) % n
        ));
    }
    data
}

fn typing_commit(g: &ShexGuard) -> Option<u64> {
    g.typing().lock().as_ref().map(|t| t.commit)
}

/// The typing of the head is written when the store closes and read when the guard is
/// installed, so the first write after a restart propagates as every other one. The
/// first commit removes the file, a file that is not the head's is never trusted, and a
/// compaction renumbers the typing in memory.
#[test]
fn the_typing_survives_a_restart() {
    let n = 200;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = open(&root);
    s.load(&[Source::from_bytes(
        ring(n).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let (g, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!(sum.total, n);
    assert!(
        !exists(&root, TYPING_FILE),
        "nothing is written before a close"
    );
    upd(&s, "INSERT DATA { ex:p0 foaf:knows ex:p7 }").unwrap();
    let head = s.head_commit().seq;
    assert_eq!(typing_commit(&g), Some(head));
    drop(g);
    drop(s);
    assert!(exists(&root, TYPING_FILE));

    // the next open has the typing of the head
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(typing_commit(&g), Some(head));
    assert!(
        g.status().last_full_millis.is_none(),
        "a verified current copy keeps its cached state"
    );
    assert!(exists(&root, TYPING_FILE), "reading leaves the file");
    // a write after the restart is judged as in a store that never closed
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:bad a ex:Person . ex:p3 foaf:knows ex:bad }",
        )
        .unwrap(),
    );
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking, v.total),
        (Strategy::Incremental, Some(n + 1), n + 1, n + 1)
    );
    assert!(!exists(&root, TYPING_FILE), "the first commit removes it");
    assert_eq!(typing_commit(&g), Some(head + 1));
    let v = summary(&upd(&s, "INSERT DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!((v.focus_nodes, v.blocking), (Some(n + 1), 0));

    // a compaction renumbers the terms: the typing follows
    s.compact().unwrap();
    let head = s.head_commit().seq;
    assert_eq!(typing_commit(&g), Some(head));
    assert_eq!(
        g.typing().lock().as_ref().map(|t| t.generation),
        Some(s.snapshot().generation.uid),
        "the typing uses the new generation's ids"
    );
    let v = summary(&upd(&s, "DELETE DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!(
        (v.strategy, v.focus_nodes, v.blocking),
        (Strategy::Incremental, Some(n + 1), n + 1)
    );
    drop(g);
    drop(s);
    assert!(exists(&root, TYPING_FILE));

    // a changed file is not trusted, and goes
    let path = root.join(TYPING_FILE);
    let good = std::fs::read(&path).unwrap();
    let mut bytes = good.clone();
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x55;
    std::fs::write(&path, &bytes).unwrap();
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(typing_commit(&g), None);
    assert!(!exists(&root, TYPING_FILE));
    let v = summary(&upd(&s, "INSERT DATA { ex:bad foaf:name \"B\" }").unwrap());
    assert_eq!(v.blocking, 0);
    drop(g);
    drop(s);

    // another head, another configuration: the file is for neither
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    upd(&s, "INSERT DATA { ex:p1 foaf:knows ex:p9 }").unwrap();
    drop(g);
    drop(s);
    std::fs::write(&path, &good).unwrap();
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(typing_commit(&g), None, "the file is of an older commit");
    drop(g);
    drop(s);
    let s = open(&root);
    let (g, _) = installed(set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap());
    assert!(
        !exists(&root, TYPING_FILE),
        "a new configuration removes it"
    );
    drop(g);
    drop(s);
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert!(typing_commit(&g).is_some());
    assert!(matches!(
        set_config(&s, None, &NoImports).unwrap(),
        SetOutcome::Removed
    ));
    assert!(!exists(&root, TYPING_FILE));
}

/// Writes after enabling are incremental; the state survives a restart; a bulk load
/// and an unknown state fall back to a full validation.
#[test]
fn writes_are_validated_incrementally() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let (_, sum) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    assert_eq!((sum.blocking, sum.total), (1, 3));
    let v = summary(&upd(&s, "INSERT DATA { ex:dave a ex:Person }").unwrap());
    assert_eq!(
        (v.strategy, v.blocking, v.total, v.focus_nodes),
        (Strategy::Incremental, 2, 4, Some(1))
    );
    // bob knows dave, who does not conform: bob, and alice who knows bob, are revalidated
    let v = summary(&upd(&s, "INSERT DATA { ex:bob foaf:knows ex:dave }").unwrap());
    assert_eq!((v.strategy, v.blocking), (Strategy::Incremental, 4));
    assert!(v.focus_nodes.unwrap() >= 2, "{v:?}");
    drop(s);
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(g.status().baseline.unwrap().blocking, 4);
    let v = summary(&upd(&s, "INSERT DATA { ex:dave foaf:name \"Dave\" }").unwrap());
    assert_eq!((v.strategy, v.blocking), (Strategy::Incremental, 1));
    // an unknown state: the next write is validated in full
    g.bypassed(s.snapshot().commit + 1);
    let v = summary(&upd(&s, "INSERT DATA { ex:erin a ex:Person ; foaf:name \"E\" }").unwrap());
    assert_eq!(
        (v.strategy, v.fallback.as_deref(), v.blocking),
        (Strategy::Full, Some("baseline"), 1)
    );
}

/// Write previews (dry runs) report the summary the write gets and leave the guard as it
/// was: a store that previews each write first ends where a store that only makes the
/// writes ends, with the same summaries and the same typing on the way. Writes the guard
/// skips follow previews too, which would apply a preview's state if the guard kept it.
#[test]
fn dry_runs_report_the_write_and_leave_the_guard_alone() {
    use sparkles_core::preview::{self, DryRun};
    fn strip(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                for k in ["millis", "lastFullMillis", "time", "ms"] {
                    m.remove(k);
                }
                m.values_mut().for_each(strip);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let status = |g: &ShexGuard| {
        let mut v = serde_json::to_value(g.status()).unwrap();
        strip(&mut v);
        v
    };
    let outcome = |r: sparkles_core::Result<UpdateStats>| {
        let (rejected, s) = match r {
            Ok(st) => (false, st.commit.unwrap().validation.map(|v| (*v).clone())),
            Err(Error::Rejected(r)) => (true, Some(r.summary)),
            Err(e) => panic!("{e}"),
        };
        let mut v = serde_json::to_value(s).unwrap();
        strip(&mut v);
        (rejected, v)
    };
    let dry = |s: &Store, u: &str| {
        let opts = QueryOptions {
            write: sparkles_core::guard::WriteOptions {
                dry_run: Some(DryRun::default()),
                ..Default::default()
            },
            ..Default::default()
        };
        preview::catch(update(s, &format!("{P}{u}"), &opts)).unwrap()
    };
    let writes = [
        "INSERT DATA { ex:dave a ex:Person ; foaf:name \"Dave\" }",
        "INSERT DATA { ex:erin a ex:Person }",
        "INSERT DATA { ex:x ex:unrelated 1 }",
        "DELETE DATA { ex:bob foaf:name \"Bob\" }",
        "INSERT DATA { ex:y ex:unrelated 2 }",
        "INSERT DATA { ex:bob foaf:name \"Bob\" ; foaf:knows ex:dave }",
        "DELETE WHERE { ex:carol ?p ?o }",
        "INSERT DATA { ex:dave foaf:knows ex:erin }",
    ];
    for (mode, grandfather, carol) in [
        ("reject", false, false),
        ("warn", false, true),
        ("reject", true, true),
    ] {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let mut stores = Vec::new();
        let mut guards = Vec::new();
        for d in &dirs {
            let s = loaded(d.path());
            if !carol {
                upd(&s, "DELETE WHERE { ex:carol ?p ?o }").unwrap();
            }
            let mut c = cfg(mode, SCHEMA, MAP);
            if grandfather {
                c.baseline = sparkles_core::guard::config::BaselinePolicy::Grandfather;
            }
            let (g, _) = installed(set_config(&s, Some(c), &NoImports).unwrap());
            stores.push(s);
            guards.push(g);
        }
        for (i, w) in writes.iter().enumerate() {
            let before = status(&guards[0]);
            let p = dry(&stores[0], w);
            dry(&stores[0], writes[(i + 1) % writes.len()]);
            assert_eq!(status(&guards[0]), before, "{mode} {w}");
            let a = outcome(upd(&stores[0], w));
            let b = outcome(upd(&stores[1], w));
            assert_eq!(a, b, "{mode} {w}");
            let mut pv = serde_json::to_value(p.validation.as_deref()).unwrap();
            strip(&mut pv);
            assert_eq!((p.rejected(), pv), a, "{mode} {w}");
            assert_eq!(status(&guards[0]), status(&guards[1]), "{mode} {w}");
        }
    }
}

const SCHEMA_GRAPH: &str = "urn:x-test:schema";

/// Write `schema` (ShExC) as ShExR into graph `g`.
fn put_shexr(s: &Store, schema: &str, g: &str) {
    let parsed = crate::parse_schema(schema, None, Some(SchemaFormat::ShExC)).unwrap();
    let graph = parsed.to_shexr();
    let mut t = s.write();
    let mut labels = std::collections::HashMap::new();
    for tr in graph.iter() {
        let q = oxrdf::Quad::new(
            tr.subject.into_owned(),
            tr.predicate.into_owned(),
            tr.object.into_owned(),
            NamedNode::new_unchecked(g),
        );
        let ids = t.encode_quad(&q, &mut labels).unwrap();
        t.insert(ids).unwrap();
    }
    t.commit().unwrap();
}

fn graph_cfg(mode: &str, graphs: &[&str]) -> ShexValidationConfig {
    config(serde_json::json!({"language": "shex", "mode": mode,
        "schema": {"graphs": graphs, "prefixes": {"ex": "http://ex.org/"}},
        "shapeMap": MAP}))
    .unwrap()
}

/// A schema kept in a ShExR graph: read from the dataset, kept out of the data graph,
/// read again when a write changes it, and refused when a write breaks it.
#[test]
fn schemas_in_graphs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    put_shexr(&s, SCHEMA, SCHEMA_GRAPH);
    let (g, sum) =
        installed(set_config(&s, Some(graph_cfg("warn", &[SCHEMA_GRAPH])), &NoImports).unwrap());
    // carol has no name; the schema graph's triples are not data
    assert_eq!((sum.total, sum.blocking), (3, 1));
    assert_eq!(g.status().shape_count, 2);
    assert!(!exists(&root, SHEX_SCHEMA_SHEXC_FILE) && !exists(&root, SHEX_SCHEMA_SHEXJ_FILE));
    let stored = stored_config(&root);
    assert_eq!(
        stored["schema"]["graphs"],
        serde_json::json!([SCHEMA_GRAPH])
    );
    assert!(stored["schema"].get("file").is_none(), "{stored}");

    // a data write is validated incrementally
    let st = upd(
        &s,
        "INSERT DATA { ex:dave a ex:Person ; foaf:name \"Dave\" }",
    )
    .unwrap();
    let v = summary(&st);
    assert_eq!(v.strategy, Strategy::Incremental);
    assert_eq!((v.total, v.blocking), (4, 1));

    // a write to the schema: people may be up to 250 years old
    let raise = format!(
        "PREFIX sx: <http://www.w3.org/ns/shex#>
         DELETE {{ GRAPH <{SCHEMA_GRAPH}> {{ ?x sx:maxinclusive ?m }} }}
         INSERT {{ GRAPH <{SCHEMA_GRAPH}> {{ ?x sx:maxinclusive 250 }} }}
         WHERE {{ GRAPH <{SCHEMA_GRAPH}> {{ ?x sx:maxinclusive ?m }} }}"
    );
    let v = summary(&upd(&s, &raise).unwrap());
    assert_eq!(v.fallback.as_deref(), Some("schema"));
    assert_eq!((v.total, v.blocking), (4, 1));
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:erin a ex:Person ; foaf:name \"Erin\" ; foaf:age 220 }",
        )
        .unwrap(),
    );
    assert_eq!(v.strategy, Strategy::Incremental);
    assert_eq!((v.total, v.blocking), (5, 1));

    // a write that leaves no schema, or one without the map's shapes, is refused
    let head = s.head_commit().seq;
    let r = upd(&s, &format!("DROP GRAPH <{SCHEMA_GRAPH}>"));
    match r {
        Err(Error::Rejected(rej)) => {
            let e = rej.summary.shapes_error.unwrap();
            assert!(e.contains("hold no triples"), "{e}");
        }
        r => panic!("not rejected: {:?}", r.map(|_| ())),
    }
    let rename = format!(
        "DELETE {{ GRAPH <{SCHEMA_GRAPH}> {{ ex:Person ?p ?o }} }}
         INSERT {{ GRAPH <{SCHEMA_GRAPH}> {{ ex:Human ?p ?o }} }}
         WHERE {{ GRAPH <{SCHEMA_GRAPH}> {{ ex:Person ?p ?o }} }}"
    );
    assert!(matches!(upd(&s, &rename), Err(Error::Rejected(_))));
    assert_eq!(s.head_commit().seq, head);

    // a restart reads the schema from the graph as it is now
    drop((g, s));
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(g.status().shape_count, 2);
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:fay a ex:Person ; foaf:name \"Fay\" ; foaf:age 240 }",
        )
        .unwrap(),
    );
    assert_eq!(v.blocking, 1);
    let v = summary(
        &upd(
            &s,
            "INSERT DATA { ex:gus a ex:Person ; foaf:name \"Gus\" ; foaf:age 260 }",
        )
        .unwrap(),
    );
    assert_eq!(v.blocking, 2);
}

/// Configurations of schemas in graphs that cannot be used are refused.
#[test]
fn unusable_schema_graphs_are_refused() {
    for j in [
        serde_json::json!({"language": "shex", "mode": "warn",
            "schema": {"graphs": []}, "shapeMap": MAP}),
        serde_json::json!({"language": "shex", "mode": "warn",
            "schema": {"graphs": [SCHEMA_GRAPH], "inline": SCHEMA, "file": SHEX_SCHEMA_SHEXC_FILE}, "shapeMap": MAP}),
        serde_json::json!({"language": "shex", "mode": "warn",
            "schema": {"graphs": ["not an iri"]}, "shapeMap": MAP}),
        serde_json::json!({"language": "shex", "mode": "warn",
            "schema": {"graphs": [SCHEMA_GRAPH]}, "dataGraph": [SCHEMA_GRAPH], "shapeMap": MAP}),
    ] {
        assert!(config(j.clone()).is_err(), "{j}");
    }
    let s = Store::in_memory(StoreOptions::default());
    // no such graph, and a map whose shapes the graph does not define
    let e = set_config(&s, Some(graph_cfg("warn", &[SCHEMA_GRAPH])), &NoImports)
        .err()
        .unwrap();
    assert!(format!("{e:#}").contains("hold no triples"), "{e:#}");
    put_shexr(&s, SKIP_SCHEMA, SCHEMA_GRAPH);
    let e = set_config(&s, Some(graph_cfg("warn", &[SCHEMA_GRAPH])), &NoImports)
        .err()
        .unwrap();
    assert!(format!("{e:#}").contains("shapeMap"), "{e:#}");
}

/// A changed copy is refused before its old baseline or typing can be installed.
#[test]
fn changed_schema_copy_refuses_install_and_keeps_writes_closed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = loaded(&root);
    let (g, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    drop(g);
    drop(s);
    assert!(exists(&root, STATUS_FILE) && exists(&root, TYPING_FILE));
    let config = std::fs::read(root.join(CONFIG_FILE)).unwrap();
    let status = std::fs::read(root.join(STATUS_FILE)).unwrap();
    let typing = std::fs::read(root.join(TYPING_FILE)).unwrap();
    std::fs::write(
        root.join(SHEX_SCHEMA_SHEXC_FILE),
        SCHEMA.replace("xsd:string", "xsd:boolean"),
    )
    .unwrap();
    let s = open(&root);
    let error = install(&s)
        .err()
        .expect("a changed copy must refuse installation");
    assert!(
        format!("{error:#}").contains("schema.copySha256"),
        "{error:#}"
    );
    assert!(s.guard().is_none() && s.guard_required());
    assert!(matches!(
        upd(&s, "INSERT DATA { ex:x a ex:Person }"),
        Err(Error::GuardMissing(_))
    ));
    assert_eq!(std::fs::read(root.join(CONFIG_FILE)).unwrap(), config);
    assert_eq!(std::fs::read(root.join(STATUS_FILE)).unwrap(), status);
    assert_eq!(std::fs::read(root.join(TYPING_FILE)).unwrap(), typing);
}

#[test]
fn schema_copy_digest_is_required_and_cannot_be_bypassed_by_settings_edits() {
    for expected in [None, Some("not a digest".to_string()), Some("0".repeat(64))] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = loaded(&root);
        let (g, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
        let mut config = g.config().clone();
        config.schema.copy_sha256 = expected;
        // A settings change verifies the copy against the stored digest and records
        // that digest again, whatever digest the caller sent.
        let (g, _) = installed(set_config(&s, Some(config.clone()), &NoImports).unwrap());
        let digest = sha256_hex(&std::fs::read(root.join(SHEX_SCHEMA_SHEXC_FILE)).unwrap());
        assert_eq!(
            g.config().schema.copy_sha256.as_deref(),
            Some(digest.as_str())
        );
        assert_eq!(stored_config(&root)["schema"]["copySha256"], digest);
        // Reopening a malformed configuration is refused with no installed guard.
        drop(g);
        drop(s);
        std::fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
        let s = open(&root);
        assert!(install(&s).is_err());
        assert!(s.guard().is_none() && s.guard_required());
    }
}

#[test]
fn inline_schema_replacement_recomputes_copy_digest_and_keeps_relative_base() {
    for persistent in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = if persistent {
            open(&root)
        } else {
            Store::in_memory(StoreOptions::default())
        };
        upd(&s, "INSERT DATA { ex:a ex:p \"value\" }").unwrap();
        let schema = "PREFIX ex: <http://ex.org/> <S> { <p> . }";
        let mut config = cfg("reject", schema, "ex:a@ex:S");
        config.schema.base = Some("http://ex.org/".into());
        config.schema.copy_sha256 = Some("the caller's old copy digest".into());
        let (g, _) = installed(set_config(&s, Some(config), &NoImports).unwrap());
        assert_eq!(
            g.config().schema.copy_sha256.as_deref(),
            Some(sha256_hex(schema.as_bytes()).as_str())
        );
        assert_eq!(g.config().schema.base.as_deref(), Some("http://ex.org/"));
        if persistent {
            drop(g);
            drop(s);
            let s = open(&root);
            let g = install(&s).unwrap().unwrap();
            assert_eq!(g.config().schema.base.as_deref(), Some("http://ex.org/"));
            assert!(matches!(
                upd(&s, "DELETE DATA { ex:a ex:p \"value\" }"),
                Err(Error::Rejected(_))
            ));
        } else {
            let (_, copy) = g.schema_copy().unwrap();
            assert_eq!(
                g.config().schema.copy_sha256.as_deref(),
                Some(sha256_hex(copy.as_bytes()).as_str())
            );
        }
    }
}

/// Legacy parse errors and an exhausted validation budget fail closed without
/// changing the saved configuration, status or typing.
#[test]
fn legacy_schema_copy_install_errors_preserve_saved_files() {
    for malformed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = loaded(&root);
        let (g, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
        drop(g);
        drop(s);
        let mut config = stored_config(&root);
        config["format"] = 2.into();
        config["schema"]
            .as_object_mut()
            .unwrap()
            .remove("copySha256");
        if malformed {
            std::fs::write(root.join(SHEX_SCHEMA_SHEXC_FILE), "not a schema").unwrap();
        } else {
            config["timeoutSeconds"] = 1e-300.into();
        }
        std::fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&config).unwrap()).unwrap();
        let files = [
            CONFIG_FILE,
            STATUS_FILE,
            TYPING_FILE,
            SHEX_SCHEMA_SHEXC_FILE,
        ];
        let before: Vec<_> = files
            .iter()
            .map(|file| std::fs::read(root.join(file)).unwrap())
            .collect();
        let s = open(&root);
        let error = install(&s).err().expect("legacy install must fail");
        if !malformed {
            assert!(
                matches!(error.downcast_ref::<Error>(), Some(Error::Timeout)),
                "{error:#}"
            );
        }
        assert!(s.guard().is_none() && s.guard_required());
        for (file, bytes) in files.iter().zip(before) {
            assert_eq!(std::fs::read(root.join(file)).unwrap(), bytes, "{file}");
        }
    }
}

/// Legacy copies have no digest of their stored bytes. Even a status file whose
/// configuration hash matches must not supply their baseline or cached typing.
#[test]
fn legacy_schema_copy_rebuilds_baseline_and_typing_before_install() {
    let n = 20;
    for (mode, policy) in [
        ("warn", BaselinePolicy::Strict),
        ("reject", BaselinePolicy::Strict),
        ("reject", BaselinePolicy::Grandfather),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = open(&root);
        s.load(&[Source::from_bytes(
            ring(n).into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
        let mut config = cfg(mode, SCHEMA, MAP);
        config.baseline = policy;
        let (g, _) = installed(set_config(&s, Some(config), &NoImports).unwrap());
        let old_baseline = g.status().baseline.unwrap();
        assert_eq!(old_baseline.blocking, 0);
        let head = s.head_commit().seq;
        drop(g);
        drop(s);
        assert!(exists(&root, TYPING_FILE));
        let mut config = stored_config(&root);
        config["format"] = 2.into();
        config["schema"]
            .as_object_mut()
            .unwrap()
            .remove("copySha256");
        let config = serde_json::to_vec_pretty(&config).unwrap();
        std::fs::write(root.join(CONFIG_FILE), &config).unwrap();
        StatusFile::of(&old_baseline, &sha256_hex(&config))
            .write(&root)
            .unwrap();
        // Pair numbering is unchanged, but every string name now fails.
        std::fs::write(
            root.join(SHEX_SCHEMA_SHEXC_FILE),
            SCHEMA.replace("xsd:string", "xsd:boolean"),
        )
        .unwrap();
        let s = open(&root);
        let g = install(&s).unwrap().unwrap();
        let baseline = g.status().baseline.unwrap();
        assert_eq!(
            (baseline.commit, baseline.blocking, baseline.total),
            (head, n, n)
        );
        assert_eq!(typing_commit(&g), Some(head));
        assert!(g.status().last_full_millis.is_some());
        let model = g.model();
        assert_eq!(nonconformant(&verdicts(&g, &s.snapshot())).len() as u64, n);
        assert!(
            g.typing()
                .lock()
                .as_ref()
                .unwrap()
                .by_node
                .values()
                .flatten()
                .any(|(pair, verdict)| {
                    model.schema.ir().pairs[pair.index()].label.is_some() && !verdict.holds()
                })
        );
        // An invalid existing association remains in strict mode, while grandfather
        // mode and warn mode allow a write that introduces no new failure.
        let result = upd(&s, "INSERT DATA { ex:p0 foaf:age 20 }");
        if mode == "reject" && policy == BaselinePolicy::Strict {
            assert!(matches!(result, Err(Error::Rejected(_))), "{result:?}");
        } else {
            assert_eq!(summary(&result.unwrap()).blocking, n);
        }
        assert_eq!(stored_config(&root)["format"], 2);
        // Saving a legacy configuration fully validates and upgrades it, preserving
        // source provenance even though the copy has changed.
        let mut config = g.config().clone();
        config.mode = GuardMode::Warn;
        let (g, sum) = installed(set_config(&s, Some(config), &NoImports).unwrap());
        assert_eq!(sum.blocking, n);
        assert_eq!(g.config().format, CONFIG_FORMAT);
        assert_eq!(
            g.config().schema.sha256.as_deref(),
            Some(sha256_hex(SCHEMA.as_bytes()).as_str())
        );
        assert_ne!(g.config().schema.copy_sha256, g.config().schema.sha256);
    }
}

/// A typing file of a version this build does not read is discarded, and the typing is
/// rebuilt, even when the file is intact.
#[test]
fn typing_of_another_version_is_discarded() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let s = open(&root);
    s.load(&[Source::from_bytes(
        ring(20).into_bytes(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let (g, _) = installed(set_config(&s, Some(cfg("reject", SCHEMA, MAP)), &NoImports).unwrap());
    upd(&s, "INSERT DATA { ex:p0 foaf:knows ex:p7 }").unwrap();
    drop(g);
    drop(s);
    let path = root.join(TYPING_FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 32);
    bytes[8..12].copy_from_slice(&2u32.to_le_bytes());
    let digest = Sha256::digest(&bytes);
    bytes.extend_from_slice(&digest);
    std::fs::write(&path, &bytes).unwrap();
    let s = open(&root);
    let g = install(&s).unwrap().unwrap();
    assert_eq!(typing_commit(&g), None);
    assert!(!exists(&root, TYPING_FILE));
}

#[test]
fn operation_controls_survive_guard_adapter_and_runtime() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    let (guard, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    let snap = s.snapshot();
    let model = guard.model();
    let flag = Arc::new(AtomicBool::new(false));
    let primary = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(30);
    let opts = WriteOptions {
        deadline: Some(deadline),
        cancel: Some(primary.clone()),
        cancellation: Some(sparkles_core::task::Cancellation::from_flags(
            [flag.clone()],
        )),
        ..Default::default()
    };
    for source in 0..4 {
        flag.store(false, Ordering::Relaxed);
        primary.store(false, Ordering::Relaxed);
        let mut opts = opts.clone();
        if source == 2 {
            opts.deadline = Some(Instant::now());
        }
        let mut vo = guard
            .inner
            .engine()
            .options(&snap, &opts, deadline)
            .unwrap();
        assert_eq!(vo.deadline, opts.deadline);
        assert!(vo.timeout.is_none());
        assert!(vo.cancellation.as_ref().unwrap().check().is_ok());
        if source == 0 {
            flag.store(true, Ordering::Relaxed);
        }
        if source == 1 {
            primary.store(true, Ordering::Relaxed);
        }
        if source == 3 {
            vo.deadline = None;
            vo.timeout = Some(Duration::ZERO);
        }
        let error = crate::engine::validate_typed(&snap, &model.schema, &model.map, &vo, None, &[])
            .unwrap_err();
        assert!(
            if source < 2 {
                matches!(error.downcast_ref::<Error>(), Some(Error::Cancelled))
            } else {
                matches!(error.downcast_ref::<Error>(), Some(Error::Timeout))
            },
            "{error}"
        );
    }
}

#[test]
fn replay_preview_uses_each_simulated_graph_schema_without_publishing_it() {
    let dir = tempfile::tempdir().unwrap();
    let main = open(&dir.path().join("replay-schema"));
    put_shexr(&main, SCHEMA, SCHEMA_GRAPH);
    main.create_branch("dev", &Default::default()).unwrap();
    let dev = main.branch("dev").unwrap();
    // Replace in one source commit, without an invalid empty-schema intermediate step.
    let tighter = crate::parse_schema(
        &SCHEMA.replace("150", "50"),
        None,
        Some(SchemaFormat::ShExC),
    )
    .unwrap();
    let mut txn = dev.write();
    let view = txn.view();
    let graph_id = view.lookup_iri(SCHEMA_GRAPH).unwrap();
    let mut removed = Vec::new();
    view.for_each_quad(|quad| {
        if quad[3] == graph_id {
            removed.push(*quad);
        }
        Ok(())
    })
    .unwrap();
    for quad in removed {
        txn.delete(quad).unwrap();
    }
    let mut labels = std::collections::HashMap::new();
    for triple in tighter.to_shexr().iter() {
        let quad = oxrdf::Quad::new(
            triple.subject.into_owned(),
            triple.predicate.into_owned(),
            triple.object.into_owned(),
            NamedNode::new_unchecked(SCHEMA_GRAPH),
        );
        let ids = txn.encode_quad(&quad, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
    upd(
        &dev,
        "INSERT DATA {ex:late a ex:Person; foaf:name \"Late\"; foaf:age 100}",
    )
    .unwrap();
    let (guard, _) = installed(
        set_config(
            &main,
            Some(graph_cfg("reject", &[SCHEMA_GRAPH])),
            &NoImports,
        )
        .unwrap(),
    );
    let head = main.snapshot().commit;
    let status_before = serde_json::to_value(guard.status()).unwrap();
    let options = sparkles_core::branch::MergeOptions {
        replay: true,
        write: sparkles_core::guard::WriteOptions {
            dry_run: Some(sparkles_core::preview::DryRun {
                retain_states: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };
    let preview = match main.merge("dev", "main", &options) {
        Err(Error::DryRun(preview)) => preview,
        other => panic!("expected preview: {other:?}"),
    };
    assert_eq!(preview.outcome(), sparkles_core::preview::Outcome::Rejected);
    assert_eq!(main.snapshot().commit, head);
    assert_eq!(serde_json::to_value(guard.status()).unwrap(), status_before);
    assert!(matches!(
        main.merge(
            "dev",
            "main",
            &sparkles_core::branch::MergeOptions {
                replay: true,
                ..Default::default()
            }
        ),
        Err(Error::Rejected(_))
    ));
    assert_eq!(main.snapshot().commit, head + 1);
}

#[test]
fn bulk_schema_preview_preserves_the_committed_grandfather_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let main = Store::open(
        &dir.path().join("bulk-schema"),
        StoreOptions {
            bulk_threshold: 0,
            ..Default::default()
        },
    )
    .unwrap();
    put_shexr(&main, SCHEMA, SCHEMA_GRAPH);
    upd(
        &main,
        "INSERT DATA {ex:old a ex:Person; foaf:name \"Old\"; foaf:age 100}",
    )
    .unwrap();
    let mut config = graph_cfg("reject", &[SCHEMA_GRAPH]);
    config.baseline = BaselinePolicy::Grandfather;
    let (guard, _) = installed(set_config(&main, Some(config), &NoImports).unwrap());
    let head = main.snapshot().commit;
    let before = serde_json::to_value(guard.status()).unwrap();
    for preview in [true, false] {
        let opts = sparkles_core::guard::WriteOptions {
            dry_run: preview.then(sparkles_core::preview::DryRun::default),
            ..Default::default()
        };
        let mut txn = main.write_with(CommitKind::Transaction, opts);
        let view = txn.view();
        let graph = view.lookup_iri(SCHEMA_GRAPH).unwrap();
        let mut removed = Vec::new();
        view.for_each_quad(|quad| {
            if quad[3] == graph {
                removed.push(*quad);
            }
            Ok(())
        })
        .unwrap();
        for quad in removed {
            txn.delete(quad).unwrap();
        }
        let tighter = crate::parse_schema(
            &SCHEMA.replace("150", "50"),
            None,
            Some(SchemaFormat::ShExC),
        )
        .unwrap();
        let mut labels = std::collections::HashMap::new();
        for triple in tighter.to_shexr().iter() {
            let quad = oxrdf::Quad::new(
                triple.subject.into_owned(),
                triple.predicate.into_owned(),
                triple.object.into_owned(),
                NamedNode::new_unchecked(SCHEMA_GRAPH),
            );
            let ids = txn.encode_quad(&quad, &mut labels).unwrap();
            txn.insert(ids).unwrap();
        }
        let unrelated = oxrdf::Quad::new(
            NamedNode::new_unchecked("urn:unrelated"),
            NamedNode::new_unchecked("urn:p"),
            Literal::from(1),
            oxrdf::GraphName::DefaultGraph,
        );
        let ids = txn.encode_quad(&unrelated, &mut labels).unwrap();
        txn.insert_bulk(vec![ids]).unwrap();
        match txn.commit() {
            Err(Error::DryRun(report)) if preview => {
                assert_eq!(report.outcome(), sparkles_core::preview::Outcome::Rejected)
            }
            Err(Error::Rejected(_)) if !preview => {}
            other => panic!("expected grandfather rejection, preview={preview}: {other:?}"),
        }
        assert_eq!(main.snapshot().commit, head);
        if preview {
            assert_eq!(serde_json::to_value(guard.status()).unwrap(), before);
        }
    }
}

/// Rewrite a stored copied-schema configuration as format 2 without a copy digest.
fn make_legacy(root: &Path) {
    let mut legacy = stored_config(root);
    legacy["format"] = 2.into();
    legacy["schema"]
        .as_object_mut()
        .unwrap()
        .remove("copySha256");
    std::fs::write(root.join(CONFIG_FILE), serde_json::to_vec(&legacy).unwrap()).unwrap();
}

/// The settings a client sends back to keep the stored source: the stored
/// configuration, a changed report limit, and `format` as the caller chose it. `None`
/// gives the current format, as the HTTP handler fills it.
fn kept(g: &ShexGuard, format: Option<u32>) -> ShexValidationConfig {
    let mut j = serde_json::to_value(g.config()).unwrap();
    j["reportLimit"] = 50.into();
    j["format"] = format.unwrap_or(CONFIG_FORMAT).into();
    serde_json::from_value(j).unwrap()
}

/// A legacy configuration can be saved again by keeping its source, with or
/// without `format`, and is then written as format 3 with a verified copy digest.
#[test]
fn legacy_schema_copy_is_upgraded_when_its_source_is_kept() {
    for format in [None, Some(2)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = loaded(&root);
        let (g, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
        drop(g);
        drop(s);
        make_legacy(&root);
        let s = open(&root);
        let g = install(&s).unwrap().unwrap();
        let (g, _) = installed(set_config(&s, Some(kept(&g, format)), &NoImports).unwrap());
        let stored = stored_config(&root);
        assert_eq!(stored["format"], CONFIG_FORMAT, "{format:?}");
        assert_eq!(stored["reportLimit"], 50);
        let copy = std::fs::read(root.join(SHEX_SCHEMA_SHEXC_FILE)).unwrap();
        assert_eq!(stored["schema"]["copySha256"], sha256_hex(&copy));
        assert_eq!(
            g.config().schema.copy_sha256.as_deref(),
            Some(sha256_hex(&copy).as_str())
        );
        drop(g);
        drop(s);
        let s = open(&root);
        install(&s).unwrap().unwrap();
    }
}

/// A reused copy is checked against the stored configuration. A caller cannot
/// pass a tampered copy by supplying its digest or by claiming format 2.
#[test]
fn reused_schema_copy_is_verified_against_the_stored_configuration() {
    for bypass in ["tampered digest", "format 2"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = loaded(&root);
        let (g, _) = installed(set_config(&s, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
        let tampered = SCHEMA.replace("xsd:string", "xsd:boolean");
        std::fs::write(root.join(SHEX_SCHEMA_SHEXC_FILE), &tampered).unwrap();
        let mut c = kept(&g, None);
        match bypass {
            "tampered digest" => c.schema.copy_sha256 = Some(sha256_hex(tampered.as_bytes())),
            _ => {
                c.format = 2;
                c.schema.copy_sha256 = None;
            }
        }
        let before = std::fs::read(root.join(CONFIG_FILE)).unwrap();
        let error = set_config(&s, Some(c), &NoImports).err().expect(bypass);
        assert!(
            format!("{error:#}").contains("schema.copySha256"),
            "{bypass}: {error:#}"
        );
        assert_eq!(std::fs::read(root.join(CONFIG_FILE)).unwrap(), before);
        assert!(Arc::ptr_eq(
            &s.guard().unwrap(),
            &(g.clone() as Arc<dyn CommitGuard>)
        ));
    }
}

#[test]
fn graph_and_file_schema_resolve_both_directions_and_keep_the_import_copy() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let store = open(&root);
    upd(
        &store,
        "INSERT DATA {
        <urn:x> <urn:p> <urn:y> .
        GRAPH <urn:schema> {
            [] a <http://www.w3.org/ns/shex#Schema> ;
                <http://www.w3.org/ns/shex#shapes> <urn:G> .
            <urn:G> a <http://www.w3.org/ns/shex#ShapeDecl> ;
                <http://www.w3.org/ns/shex#shapeExpr> <urn:Imported> .
        }
    }",
    )
    .unwrap();
    let mut config = cfg(
        "reject",
        "PREFIX ex: <urn:> IMPORT <urn:common> START = @ex:F ex:F { ex:p @ex:G }",
        "<urn:x>@START",
    );
    config.schema.graphs = Some(vec!["urn:schema".into()]);
    let imported = Schema::parse_shexc("<urn:Imported> IRI", None).unwrap();
    let resolver = FileResolver {
        inline: [("urn:common".to_string(), imported)].into(),
        ..Default::default()
    };
    installed(set_config(&store, Some(config.clone()), &resolver).unwrap());
    let file = stored_config(&root);
    assert_eq!(file["format"], 4);
    let copy = std::fs::read_to_string(root.join(SHEX_SCHEMA_SHEXJ_FILE)).unwrap();
    assert!(copy.contains("urn:Imported") && !copy.contains("imports"));
    assert!(!copy.contains(r#""id":"urn:G""#));
    drop(store);

    let store = open(&root);
    let reopened = install(&store).unwrap().unwrap();
    assert_eq!(reopened.status().shape_count, 3);
    let head = store.snapshot().commit;
    for (extra, error) in [
        ("[] <http://www.w3.org/ns/shex#unused> <urn:x> .", None),
        (
            "<urn:G> <http://www.w3.org/ns/shex#shapeExpr> <urn:Missing> .",
            Some("more than one sx:shapeExpr"),
        ),
    ] {
        let update = format!("INSERT DATA {{ GRAPH <urn:schema> {{ {extra} }} }}");
        match error {
            Some(error) => {
                let Error::Rejected(e) = upd(&store, &update).unwrap_err() else {
                    panic!()
                };
                assert!(e.summary.shapes_error.unwrap().contains(error));
            }
            None => {
                assert_eq!(
                    summary(&upd(&store, &update).unwrap()).strategy,
                    Strategy::Full
                );
            }
        }
    }
    let duplicate = "PREFIX sx: <http://www.w3.org/ns/shex#>
        INSERT { GRAPH <urn:schema> { ?schema sx:shapes <urn:F> . <urn:F> a sx:Shape . } }
        WHERE { GRAPH <urn:schema> { ?schema a sx:Schema } }";
    let Error::Rejected(e) = upd(&store, duplicate).unwrap_err() else {
        panic!()
    };
    assert!(
        e.summary
            .shapes_error
            .unwrap()
            .contains("duplicate shape label")
    );
    let graph_import = "PREFIX sx: <http://www.w3.org/ns/shex#>
        INSERT { GRAPH <urn:schema> { ?schema sx:imports <urn:common> } }
        WHERE { GRAPH <urn:schema> { ?schema a sx:Schema } }";
    let Error::Rejected(e) = upd(&store, graph_import).unwrap_err() else {
        panic!()
    };
    assert!(e.summary.shapes_error.unwrap().contains("cannot import"));
    let second_start = "PREFIX sx: <http://www.w3.org/ns/shex#>
        INSERT { GRAPH <urn:schema> { ?schema sx:start <urn:G> } }
        WHERE { GRAPH <urn:schema> { ?schema a sx:Schema } }";
    let Error::Rejected(e) = upd(&store, second_start).unwrap_err() else {
        panic!()
    };
    assert!(
        e.summary
            .shapes_error
            .unwrap()
            .contains("both define START")
    );
    assert_eq!(store.snapshot().commit, head + 1);

    // Reusing the sealed copy needs neither the original file nor the resolver.
    config.schema.inline = None;
    config.schema.file = Some(SHEX_SCHEMA_SHEXJ_FILE.into());
    installed(set_config(&store, Some(config), &NoImports).unwrap());
    let change = "PREFIX sx: <http://www.w3.org/ns/shex#>
        DELETE DATA { GRAPH <urn:schema> { <urn:G> sx:shapeExpr <urn:Imported> } };
        INSERT DATA { GRAPH <urn:schema> { <urn:G> sx:shapeExpr [ a sx:NodeConstraint; sx:nodeKind sx:literal ] } }";
    assert!(matches!(upd(&store, change), Err(Error::Rejected(_))));
    let bypass = QueryOptions {
        write: WriteOptions {
            bypass_validation: true,
            ..Default::default()
        },
        ..Default::default()
    };
    update(&store, change, &bypass).unwrap();
    // The formerly conforming state is now invalid under the newly stored schema.
    assert!(matches!(
        upd(&store, "INSERT DATA { <urn:other> <urn:other> 1 }"),
        Err(Error::Rejected(_))
    ));
}

#[test]
fn composed_schema_file_is_bounded_before_parsing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.shex");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(MAX_SCHEMA_BYTES as u64 + 1)
        .unwrap();
    assert!(
        read_schema_file(&path)
            .unwrap_err()
            .to_string()
            .contains("schema text exceeds")
    );
    let mut config = cfg("warn", &" ".repeat(MAX_SCHEMA_BYTES + 1), MAP);
    config.schema.graphs = Some(vec!["urn:schema".into()]);
    let store = Store::in_memory(StoreOptions::default());
    let error = set_config(&store, Some(config), &NoImports).err().unwrap();
    assert!(error.to_string().contains("schema text exceeds"));
    assert!(store.guard().is_none());
}

#[test]
fn read_config_preserves_io_error_type() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(CONFIG_FILE)).unwrap();
    let err = read_config(dir.path()).unwrap_err();
    let io = err
        .downcast_ref::<std::io::Error>()
        .expect("unreadable validation.json should preserve std::io::Error");
    assert_ne!(io.kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn i15_guard_hub_refusal_falls_back_to_full_validation() {
    use std::fmt::Write as _;

    let store = Store::in_memory(StoreOptions::default());
    let mut data = String::from("@prefix ex: <http://ex.org/> .\nex:hub ex:ok 1 .\n");
    for i in 0..MAX_FOCUS {
        writeln!(data, "ex:n{i} ex:link ex:hub .").unwrap();
    }
    store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let mut config = cfg(
        "warn",
        &format!("{P} ex:Root {{ ex:link @ex:Leaf }} ex:Leaf {{ ex:ok [1] }}"),
        "ex:n0@ex:Root",
    );
    config.timeout_seconds = 60.0;
    let (guard, initial) = installed(set_config(&store, Some(config), &NoImports).unwrap());
    assert_eq!((initial.blocking, initial.total), (0, 1));

    let deleted = summary(&upd(&store, "DELETE DATA { ex:hub ex:ok 1 }").unwrap());
    assert_eq!(
        (
            deleted.strategy,
            deleted.fallback.as_deref(),
            deleted.blocking,
            deleted.total
        ),
        (Strategy::Full, Some("budget"), 1, 1)
    );
    assert_eq!(
        verdicts(&guard, &store.snapshot())[0].2,
        Status::Nonconformant
    );

    // Force conservative discovery with the exact counts still known.
    *guard.typing().lock() = None;
    let restored = summary(&upd(&store, "INSERT DATA { ex:hub ex:ok 1 }").unwrap());
    assert_eq!(
        (
            restored.strategy,
            restored.fallback.as_deref(),
            restored.blocking,
            restored.total
        ),
        (Strategy::Full, Some("budget"), 0, 1)
    );
    assert_eq!(verdicts(&guard, &store.snapshot())[0].2, Status::Conformant);
}

#[test]
fn i15_pinned_typing_survives_publication_and_stale_generation_is_discarded() {
    let store = Store::in_memory(StoreOptions::default());
    let (guard, _) =
        installed(set_config(&store, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    let engine = guard.inner.engine();
    let pair = (Id(17), PairKind(0));
    *engine.typing.lock() = Some(Arc::new(
        HeadTyping::try_new(&engine.typing_memory, 5, 31, vec![(pair, Verdict::True)]).unwrap(),
    ));
    let pinned = engine.typing.lock().clone().unwrap();
    engine.on_committed(
        6,
        TypingUpdate::Delta {
            generation: 31,
            values: vec![(pair, Verdict::False)],
        },
        false,
        None,
    );
    assert_eq!(pinned.commit, 5);
    assert_eq!(pinned.get(pair), Some(Verdict::True));
    let current = engine.typing.lock().clone().unwrap();
    assert_eq!(current.commit, 6);
    assert_eq!(current.get(pair), Some(Verdict::False));

    engine.on_committed(
        7,
        TypingUpdate::Delta {
            generation: 30,
            values: vec![(pair, Verdict::True)],
        },
        false,
        None,
    );
    assert!(engine.typing.lock().is_none());
    assert_eq!(current.get(pair), Some(Verdict::False));
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ValidationCheckpoint {
    Before,
    Finish,
    Publish,
}

thread_local! {
    static VALIDATION_STOP: std::cell::Cell<Option<(ValidationCheckpoint, bool)>> = const {
        std::cell::Cell::new(None)
    };
    static PAIR_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static WALK_LIMIT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

pub(super) fn pair_limit(default: usize) -> usize {
    PAIR_LIMIT.with(|limit| limit.take().unwrap_or(default))
}

pub(super) fn walk_focus_limit(default: usize) -> usize {
    WALK_LIMIT.with(|limit| limit.take().unwrap_or(default))
}

pub(super) fn validation_checkpoint(
    mut opts: WriteOptions,
    checkpoint: ValidationCheckpoint,
) -> WriteOptions {
    VALIDATION_STOP.with(|stop| {
        if let Some((_, cancel)) = stop.get().filter(|(at, _)| *at == checkpoint) {
            stop.set(None);
            if cancel {
                opts.cancel = Some(Arc::new(AtomicBool::new(true)));
            } else {
                opts.deadline = Some(Instant::now());
            }
        }
    });
    opts
}

#[test]
fn i15_r2_stopped_full_fallback_does_not_publish() {
    for (mode, baseline, checkpoint, cancel) in [
        (
            "warn",
            BaselinePolicy::Strict,
            ValidationCheckpoint::Finish,
            false,
        ),
        (
            "reject",
            BaselinePolicy::Grandfather,
            ValidationCheckpoint::Finish,
            false,
        ),
        (
            "reject",
            BaselinePolicy::Grandfather,
            ValidationCheckpoint::Before,
            true,
        ),
    ] {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> . ex:root ex:link ex:leaf . ex:leaf ex:ok 1 ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut config = cfg(
            mode,
            &format!("{P} ex:Root {{ ex:link @ex:Leaf }} ex:Leaf {{ ex:ok [1] }}"),
            "ex:root@ex:Root",
        );
        config.baseline = baseline;
        let (guard, _) = installed(set_config(&store, Some(config), &NoImports).unwrap());
        let head = store.snapshot().commit;
        let pinned = guard.typing().lock().clone().unwrap();
        let write = "INSERT DATA { ex:a ex:ok 1 . ex:b ex:ok 1 }";
        VALIDATION_STOP.with(|stop| stop.set(Some((checkpoint, cancel))));
        WALK_LIMIT.with(|limit| limit.set(Some(1)));
        let error = upd(&store, write).err().unwrap();
        assert!(VALIDATION_STOP.with(|stop| stop.get().is_none()));
        assert!(if cancel {
            matches!(error, Error::Cancelled)
        } else {
            matches!(error, Error::Timeout)
        });
        assert_eq!(store.snapshot().commit, head);
        assert!(Arc::ptr_eq(
            guard.typing().lock().as_ref().unwrap(),
            &pinned
        ));

        WALK_LIMIT.with(|limit| limit.set(Some(1)));
        let retried = summary(&upd(&store, write).unwrap());
        assert_eq!(retried.strategy, Strategy::Full);
        assert_eq!(retried.fallback.as_deref(), Some("budget"));
        assert_eq!((retried.blocking, retried.total), (0, 1));
        assert_eq!(store.snapshot().commit, head + 1);
        assert_eq!(guard.typing().lock().as_ref().unwrap().commit, head + 1);
    }
}

#[test]
fn i15_r3_terminal_stop_preserves_guard_diagnostics() {
    for (full, cancel) in [(false, false), (true, true)] {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                b"@prefix ex: <http://ex.org/> . ex:root ex:link ex:leaf . ex:leaf ex:ok 1 ."
                    .to_vec(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let config = cfg(
            "warn",
            &format!("{P} ex:Root {{ ex:link @ex:Leaf }} ex:Leaf {{ ex:ok [1] }}"),
            "{FOCUS ex:link _}@ex:Root",
        );
        let (guard, _) = installed(set_config(&store, Some(config), &NoImports).unwrap());
        let head = store.snapshot().commit;
        let pinned = guard.typing().lock().clone().unwrap();
        guard.inner.record_full_millis(42);
        let warnings = vec!["previous validation warning".to_string()];
        *guard.inner.engine().warnings.lock() = warnings.clone();
        assert_eq!(guard.status().associations, Some(1));

        let write = "INSERT DATA { ex:a ex:link ex:leaf . ex:b ex:link ex:leaf }";
        if full {
            WALK_LIMIT.with(|limit| limit.set(Some(1)));
        }
        VALIDATION_STOP.with(|stop| stop.set(Some((ValidationCheckpoint::Publish, cancel))));
        let error = upd(&store, write).err().unwrap();
        assert!(VALIDATION_STOP.with(|stop| stop.get().is_none()));
        assert!(if cancel {
            matches!(error, Error::Cancelled)
        } else {
            matches!(error, Error::Timeout)
        });
        let stopped = guard.status();
        assert_eq!(stopped.associations, Some(1));
        assert_eq!(stopped.last_full_millis, Some(42));
        assert_eq!(stopped.warnings, warnings);
        assert_eq!(stopped.baseline.unwrap().commit, head);
        assert_eq!(store.snapshot().commit, head);
        assert!(Arc::ptr_eq(
            guard.typing().lock().as_ref().unwrap(),
            &pinned
        ));

        if full {
            WALK_LIMIT.with(|limit| limit.set(Some(1)));
        }
        let retried = summary(&upd(&store, write).unwrap());
        let status = guard.status();
        assert_eq!(
            retried.strategy,
            if full {
                Strategy::Full
            } else {
                Strategy::Incremental
            }
        );
        assert_eq!(retried.total, 3);
        assert_eq!(status.associations, Some(3));
        if full {
            assert_eq!(retried.fallback.as_deref(), Some("budget"));
            assert_eq!(status.last_full_millis, Some(retried.millis));
            assert!(!status.warnings.contains(&warnings[0]));
        } else {
            assert_eq!(status.last_full_millis, Some(42));
            assert_eq!(status.warnings, warnings);
        }
        assert_eq!(store.snapshot().commit, head + 1);
        assert_eq!(guard.typing().lock().as_ref().unwrap().commit, head + 1);
    }
}

#[test]
fn negative_inverse_and_selector_changes_match_fresh_typing() {
    let store = Store::in_memory(Default::default());
    upd(
        &store,
        "INSERT DATA {
        ex:list ex:select ex:a, ex:prior . ex:a ex:active true .
        ex:x ex:owner ex:a . ex:y ex:owner ex:b .
    }",
    )
    .unwrap();
    let schema = format!(
        "{P}
        ex:Root {{ ^ex:owner @ex:Allowed }}
        ex:Allowed NOT @ex:Blocked
        ex:Blocked {{ ex:block . }}"
    );
    let map = "{ex:list ex:select FOCUS}@ex:Root, {FOCUS ex:active true}@ex:Root";
    let (guard, initial) =
        installed(set_config(&store, Some(cfg("warn", &schema, map)), &NoImports).unwrap());
    assert_eq!((initial.blocking, initial.total), (1, 2));
    for (write, expected) in [
        ("INSERT DATA { ex:x ex:block true }", (2, 2)),
        ("DELETE DATA { ex:list ex:select ex:a }", (2, 2)),
        ("DELETE DATA { ex:a ex:active true }", (1, 1)),
        ("DELETE DATA { ex:x ex:block true }", (1, 1)),
        ("INSERT DATA { ex:list ex:select ex:a, ex:b }", (1, 3)),
        (
            "DELETE DATA { ex:x ex:owner ex:a } ; INSERT DATA { ex:x ex:owner ex:b }",
            (3, 3),
        ),
        (
            "DELETE DATA { ex:y ex:owner ex:b } ; INSERT DATA { ex:y ex:owner ex:a }",
            (1, 3),
        ),
        ("INSERT DATA { ex:y ex:block false }", (2, 3)),
        ("DELETE DATA { ex:y ex:block false }", (1, 3)),
        // Change selection, ownership and a negative match together. The
        // unselected node must still have a fresh verdict on reselection.
        (
            "DELETE DATA { ex:list ex:select ex:a . ex:y ex:owner ex:a } ;
             INSERT DATA { ex:y ex:owner ex:c ; ex:block true . ex:list ex:select ex:c }",
            (2, 3),
        ),
        (
            "DELETE DATA { ex:y ex:block true } ; INSERT DATA { ex:list ex:select ex:a }",
            (2, 4),
        ),
    ] {
        let report = summary(&upd(&store, write).unwrap());
        let fresh = verdicts(&guard, &store.snapshot());
        let violations = nonconformant(&fresh);
        assert_eq!((report.blocking, report.total), expected, "{write}");
        assert_eq!(
            (violations.len() as u64, fresh.len() as u64),
            expected,
            "{write}"
        );
        assert_eq!(report.strategy, Strategy::Incremental, "{write}");
        assert_eq!(typing_commit(&guard), Some(store.snapshot().commit));
        for row in report.results {
            assert!(violations.contains(&format!(
                "{}|{}Root",
                row["node"]["value"].as_str().unwrap(),
                EX
            )));
        }
    }
}

#[test]
fn missing_reader_and_negative_closures_use_explicit_budget_fallback() {
    for leaf in [
        "ex:Leaf { ex:required . }",
        "ex:Leaf NOT @ex:Bad ex:Bad { ex:required . }",
    ] {
        let store = Store::in_memory(Default::default());
        upd(
            &store,
            "INSERT DATA { ex:a ex:link ex:x . ex:b ex:link ex:x }",
        )
        .unwrap();
        let schema = format!("{P} ex:Root {{ ex:link @ex:Leaf }} {leaf}");
        let (guard, _) = installed(
            set_config(
                &store,
                Some(cfg("warn", &schema, "ex:a@ex:Root")),
                &NoImports,
            )
            .unwrap(),
        );
        // A missing old pair must not prevent propagation to a cached reader.
        let id = store.snapshot().lookup_iri(&format!("{EX}x")).unwrap();
        {
            let mut head = guard.typing().lock();
            let typing = Arc::get_mut(head.as_mut().unwrap()).unwrap();
            typing.by_node.remove(&id);
        }
        for write in [
            "INSERT DATA { ex:x ex:required 1 }",
            "DELETE DATA { ex:x ex:required 1 }",
        ] {
            WALK_LIMIT.with(|limit| limit.set(Some(1)));
            let report = summary(&upd(&store, write).unwrap());
            assert_eq!(
                (report.strategy, report.fallback.as_deref()),
                (Strategy::Full, Some("budget"))
            );
            let fresh = verdicts(&guard, &store.snapshot());
            assert_eq!(report.blocking as usize, nonconformant(&fresh).len());
            assert_eq!(report.total as usize, fresh.len());
        }
    }
}

#[test]
fn absent_term_selectors_never_reuse_call_local_ids() {
    let store = Store::in_memory(Default::default());
    let schema = format!("{P} ex:Root {{ ex:link @ex:Leaf }} ex:Leaf {{ ex:ok . }}");
    let (guard, initial) = installed(
        set_config(
            &store,
            Some(cfg("warn", &schema, "ex:a@ex:Root, ex:b@ex:Root")),
            &NoImports,
        )
        .unwrap(),
    );
    assert_eq!(initial.blocking, 2);
    assert!(guard.typing().lock().as_ref().unwrap().by_node.is_empty());
    for write in [
        "INSERT DATA { ex:b ex:link ex:x . ex:x ex:ok 1 }",
        "INSERT DATA { ex:a ex:link ex:x }",
        "DELETE DATA { ex:x ex:ok 1 }",
    ] {
        let report = summary(&upd(&store, write).unwrap());
        let fresh = verdicts(&guard, &store.snapshot());
        assert_eq!(report.blocking as usize, nonconformant(&fresh).len());
        assert_eq!(report.total, 2);
    }
}

#[test]
fn branch_merge_invalidates_the_target_typing_only_on_publication() {
    use sparkles_core::branch::MergeOutcome;
    let dir = tempfile::tempdir().unwrap();
    let main = open(&dir.path().join("typing-branches"));
    upd(
        &main,
        "INSERT DATA { ex:root ex:link ex:x . ex:list ex:select ex:root }",
    )
    .unwrap();
    main.create_branch("edits", &Default::default()).unwrap();
    let edits = main.branch("edits").unwrap();
    let schema = format!(
        "{P} ex:Root {{ ex:link @ex:Allowed }} ex:Allowed NOT @ex:Blocked ex:Blocked {{ ex:block . }}"
    );
    let (guard, initial) = installed(
        set_config(
            &main,
            Some(cfg("warn", &schema, "{ex:list ex:select FOCUS}@ex:Root")),
            &NoImports,
        )
        .unwrap(),
    );
    assert_eq!(initial.blocking, 0);
    let head = typing_commit(&guard);
    upd(&edits, "INSERT DATA { ex:x ex:block true }").unwrap();
    assert_eq!(typing_commit(&guard), head);
    assert!(nonconformant(&verdicts(&guard, &main.snapshot())).is_empty());
    let MergeOutcome::Merged(report) = main.merge("edits", "main", &Default::default()).unwrap()
    else {
        panic!("expected merge of disjoint data");
    };
    let validation = report.commit.unwrap().validation.unwrap();
    assert_eq!(validation.blocking, 1);
    assert_eq!(nonconformant(&verdicts(&guard, &main.snapshot())).len(), 1);
    let restored = summary(&upd(&main, "DELETE DATA { ex:x ex:block true }").unwrap());
    assert_eq!(restored.blocking, 0);
    assert!(nonconformant(&verdicts(&guard, &main.snapshot())).is_empty());
}

#[test]
fn dependency_limit_rebuilds_typing_from_a_full_validation() {
    let store = Store::in_memory(Default::default());
    upd(&store, "INSERT DATA { ex:r ex:child ex:x . ex:x ex:ok 1 }").unwrap();
    let schema = format!("{P} ex:S {{ ex:child @ex:T }} ex:T {{ ex:ok . }}");
    let (guard, _) =
        installed(set_config(&store, Some(cfg("warn", &schema, "ex:r@ex:S")), &NoImports).unwrap());
    PAIR_LIMIT.with(|limit| limit.set(Some(0)));
    let report = summary(&upd(&store, "DELETE DATA { ex:x ex:ok 1 }").unwrap());
    assert_eq!(
        (report.strategy, report.fallback.as_deref()),
        (Strategy::Full, Some("budget"))
    );
    assert_eq!(report.blocking, 1);
    assert_eq!(
        report.blocking as usize,
        nonconformant(&verdicts(&guard, &store.snapshot())).len()
    );
    assert_eq!(typing_commit(&guard), Some(store.snapshot().commit));
    let fixed = summary(&upd(&store, "INSERT DATA { ex:x ex:ok 2 }").unwrap());
    assert_eq!((fixed.strategy, fixed.blocking), (Strategy::Incremental, 0));
}

#[test]
fn dependency_fix_first_named_graph_runs_term_selectors() {
    let store = Store::in_memory(Default::default());
    let mut config = cfg(
        "reject",
        &format!("{P} ex:S {{ ex:required . }}"),
        "ex:a@ex:S",
    );
    config.data_graph = DataGraphSel::Graphs(vec!["urn:watched".into()]);
    installed(set_config(&store, Some(config), &NoImports).unwrap());
    let Err(Error::Rejected(r)) = upd(
        &store,
        "INSERT DATA { GRAPH <urn:watched> { ex:x ex:unread 1 } }",
    ) else {
        panic!("activation must validate the fixed selector");
    };
    assert_eq!(r.summary.strategy, Strategy::Full);
    assert_eq!(r.summary.blocking, 1);
}

#[test]
fn dependency_fix_partial_typing_keeps_other_kind() {
    let store = Store::in_memory(Default::default());
    upd(
        &store,
        "INSERT DATA { ex:a ex:link ex:x . ex:x ex:required 1 ; ex:other 2 }",
    )
    .unwrap();
    let schema = format!(
        "{P} ex:Root {{ ex:link @ex:Leaf }} ex:Leaf {{ ex:required . }} ex:Other {{ ex:other . }}"
    );
    let (guard, initial) = installed(
        set_config(
            &store,
            Some(cfg("warn", &schema, "ex:a@ex:Root, ex:x@ex:Other")),
            &NoImports,
        )
        .unwrap(),
    );
    assert_eq!(initial.blocking, 0);
    let x = store.snapshot().lookup_iri(&format!("{EX}x")).unwrap();
    let model = guard.model();
    let leaf = model.schema.label(&format!("{EX}Leaf")).unwrap();
    let other = model.schema.label(&format!("{EX}Other")).unwrap();
    {
        let mut head = guard.typing().lock();
        let t = Arc::get_mut(head.as_mut().unwrap()).unwrap();
        assert!(t.get((x, leaf)).is_some());
        t.by_node.get_mut(&x).unwrap().retain(|pair| pair.0 != leaf);
        assert!(t.get((x, other)).is_some());
    }
    for (write, count) in [
        ("DELETE DATA { ex:x ex:required 1 }", 1),
        ("INSERT DATA { ex:x ex:required 1 }", 0),
    ] {
        let report = summary(&upd(&store, write).unwrap());
        assert_eq!(report.blocking, count);
        assert_eq!(report.total, 2);
        assert_eq!(report.strategy, Strategy::Incremental);
        assert_eq!(
            nonconformant(&verdicts(&guard, &store.snapshot())).len() as u64,
            count
        );
    }
}

// Measure remaining credit on the same 128 KiB root across success and error.
pub(super) fn available_kib(budget: &sparkles_core::sparql::output::OutputBudget) -> usize {
    let mut held = Vec::new();
    for _ in 0..=128 {
        let Ok(credit) = budget.reserve(1024) else {
            return held.len();
        };
        held.push(credit);
    }
    panic!("test root did not enforce its memory cap");
}

#[test]
fn dependency_fix_extra_seed_buffer_pre_admits_and_releases() {
    let store = Store::in_memory(Default::default());
    upd(&store, "INSERT DATA { ex:x ex:p 1 }").unwrap();
    let snap = store.snapshot();
    let schema = crate::compile(
        &Schema::parse_shexc(&format!("{P} ex:S IRI"), None).unwrap(),
        &NoImports,
    )
    .unwrap();
    let x = snap.lookup_iri(&format!("{EX}x")).unwrap();
    let kind = schema.label(&format!("{EX}S")).unwrap();
    let opts = ValidateOptions {
        selector_query: Some(QueryOptions {
            max_memory_bytes: Some(128 * 1024),
            ..Default::default()
        }),
        ..Default::default()
    };
    let output = crate::shapemap::output_root(&snap, &opts, None).unwrap();
    let before = available_kib(output.budget());
    assert!(before > 32);
    let extra = vec![(x, kind); 16384];
    let result = crate::engine::validate_typed_with_output(
        &snap,
        &schema,
        &ShapeMap::default(),
        &opts,
        None,
        &extra,
        Some(&output),
    );
    assert!(
        matches!(result.err().as_ref().and_then(|e| e.downcast_ref::<Error>()), Some(Error::BudgetExceeded(b)) if b.kind == sparkles_core::error::BudgetKind::Memory)
    );
    assert_eq!(available_kib(output.budget()), before);
}

#[test]
fn head_typing_preserves_full_pair_kind_and_all_three_verdicts() {
    let node = Id::from_i64(13).unwrap();
    let kinds = [PairKind(0), PairKind(1 << 30), PairKind(u32::MAX)];
    let mut t = HeadTyping::try_new(
        &typing_memory().unwrap(),
        1,
        2,
        vec![
            ((node, kinds[2]), Verdict::AlwaysFalse),
            ((node, kinds[1]), Verdict::True),
            ((node, kinds[0]), Verdict::False),
            ((Id::local(0), kinds[1]), Verdict::True),
        ],
    )
    .unwrap();
    assert_eq!(t.by_node.len(), 1);
    assert_eq!(t.get((node, kinds[0])), Some(Verdict::False));
    assert_eq!(t.get((node, kinds[1])), Some(Verdict::True));
    assert_eq!(t.get((node, kinds[2])), Some(Verdict::AlwaysFalse));
    t.insert(node, kinds[1], Verdict::False).unwrap();
    assert_eq!(t.by_node[&node].len(), 3);
    assert!(t.by_node[&node].iter().map(|x| x.0).eq(kinds));
    assert_eq!(t.get((node, kinds[1])), Some(Verdict::False));
}

#[test]
fn refused_cache_delta_preserves_readers_and_drops_the_private_copy() {
    let store = Store::in_memory(StoreOptions::default());
    let (guard, _) =
        installed(set_config(&store, Some(cfg("warn", SCHEMA, MAP)), &NoImports).unwrap());
    let engine = guard.inner.engine();
    let memory = &engine.typing_memory;
    *engine.typing.lock() = None;
    let baseline = memory.used();
    let n = Id::from_i64(9).unwrap();
    let pairs = (0..2).map(|k| ((n, PairKind(k)), Verdict::True)).collect();
    let old = Arc::new(HeadTyping::try_new(memory, 1, 1, pairs).unwrap());
    *engine.typing.lock() = Some(old.clone());
    // Admit the private copy and refuse the first spilled pair array.
    let block = memory
        .reserve(memory.available_bytes() - old.charge.bytes())
        .unwrap();
    engine.on_committed(
        2,
        TypingUpdate::Delta {
            generation: 1,
            values: vec![
                ((n, PairKind(0)), Verdict::False),
                ((n, PairKind(2)), Verdict::True),
            ],
        },
        false,
        None,
    );
    assert!(engine.typing.lock().is_none());
    assert_eq!(old.get((n, PairKind(0))), Some(Verdict::True));
    assert_eq!(old.commit, 1);
    drop((block, old));
    assert_eq!(memory.used(), baseline);
}

#[test]
fn rehash_and_pair_spills_admit_the_replacement_before_retirement() {
    let memory = typing_memory().unwrap();
    let mut t = HeadTyping::try_new(&memory, 1, 1, Vec::new()).unwrap();
    for i in 0..3 {
        t.insert(Id::from_i64(i).unwrap(), PairKind(0), Verdict::False)
            .unwrap();
    }
    let before = memory.used();
    let block = memory
        .reserve(memory.available_bytes() - HeadTyping::table_bytes(4).unwrap() + 1)
        .unwrap();
    let n = Id::from_i64(4).unwrap();
    assert!(t.insert(n, PairKind(0), Verdict::True).is_none());
    drop(block);
    assert_eq!(memory.used(), before);
    for k in 0..4 {
        t.insert(n, PairKind(k), Verdict::True).unwrap();
    }
    let before = memory.used();
    let block = memory
        .reserve(memory.available_bytes() - (8 * size_of::<(PairKind, Verdict)>()) as u64 + 1)
        .unwrap();
    assert!(t.insert(n, PairKind(4), Verdict::True).is_none());
    drop(block);
    assert_eq!(memory.used(), before);
    assert_eq!(t.by_node[&n].len(), 4);
}

/// A bound that no JSON number holds is the same after a restart, when the guard reads its
/// own copy of a schema with imports or of a ShExR schema.
#[test]
fn copies_keep_exact_numeric_bounds() {
    let common = "PREFIX ex: <http://ex.org/> ex:Big { ex:n MININCLUSIVE 100000000000000000001 }
        ex:Fine { ex:f MAXINCLUSIVE 0.1000000000000000000000001 }
        ex:Rounded { ex:r MAXINCLUSIVE 1.5e3 }";
    let resolver = FileResolver {
        inline: [(
            "http://ex.org/common".to_string(),
            crate::Schema::parse_shexc(common, None).unwrap(),
        )]
        .into(),
        ..Default::default()
    };
    let importing =
        "PREFIX ex: <http://ex.org/> IMPORT <http://ex.org/common> ex:Top { ex:t . }".to_string();
    let shexr = crate::Schema::parse_shexc(common, None)
        .unwrap()
        .to_shexr_turtle();
    for (inline, format) in [(importing, "shexc"), (shexr, "shexr")] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("db");
        let s = loaded(&root);
        let c = config(serde_json::json!({"language": "shex", "mode": "reject",
            "schema": {"inline": inline, "format": format},
            "shapeMap": "{FOCUS ex:n _}@ex:Big,{FOCUS ex:f _}@ex:Fine,{FOCUS ex:r _}@ex:Rounded"}))
        .unwrap();
        installed(set_config(&s, Some(c), &resolver).unwrap());
        assert!(exists(&root, SHEX_SCHEMA_SHEXC_FILE) && !exists(&root, SHEX_SCHEMA_SHEXJ_FILE));
        assert_eq!(stored_config(&root)["schema"]["format"], "shexc");
        let check = |s: &Store| {
            for (triple, conforms) in [
                ("ex:x ex:n 100000000000000000000", false),
                ("ex:x ex:n 100000000000000000001", true),
                ("ex:y ex:f 0.1000000000000000000000002", false),
                ("ex:y ex:f 0.1000000000000000000000001", true),
                ("ex:z ex:r 1501.0", false),
                // a double bound compares as doubles; ShExR writes a whole double as an
                // integer, which compares exactly
                ("ex:z ex:r 1500.00000000000000000001", format == "shexc"),
            ] {
                let r = upd(s, &format!("INSERT DATA {{ {triple} }}"));
                assert_eq!(r.is_ok(), conforms, "{format}: {triple}: {r:?}");
                if conforms {
                    upd(s, &format!("DELETE DATA {{ {triple} }}")).unwrap();
                }
            }
        };
        check(&s);
        drop(s);
        let s = open(&root);
        install(&s).unwrap().unwrap();
        check(&s);
    }
}
