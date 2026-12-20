//! View definitions captured with the data by backups and clones (roadmap item 220,
//! spec F05 "Recovery of managed definitions").

use super::runtime::{OpenHost, Runtime, RuntimeOptions};
use super::views::{ViewDef, ViewState};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::definitions::{self, DefinitionSource};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;

fn query(i: u64) -> String {
    format!("SELECT ?s WHERE {{ ?s <urn:p> ?o FILTER(?o != {i}) }}")
}

/// The `i` of a captured definition of [`query`].
fn step_of(bytes: &[u8]) -> u64 {
    let v: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    let q = v["query"].as_str().unwrap();
    let tail = q.rsplit("!= ").next().unwrap();
    tail.trim_end_matches(") }").trim().parse().unwrap()
}

fn open(dir: &std::path::Path) -> (Arc<Store>, Arc<Runtime>) {
    let s = Arc::new(Store::open(dir, StoreOptions::default()).unwrap());
    let rt = Runtime::open(
        Some(dir.to_path_buf()),
        s.dataset_id(),
        RuntimeOptions::default(),
    );
    rt.set_host(Arc::new(OpenHost));
    let source: Arc<dyn DefinitionSource> = rt.clone();
    s.register_definitions(Arc::downgrade(&source));
    (s, rt)
}

fn upd(s: &Store, u: &str) {
    update(s, u, &QueryOptions::default()).unwrap();
}

/// The capture reads the definitions while it holds the writer lock. A definition
/// changed while that lock is held, or after it, is not the captured one, and a change
/// of the definitions never waits for the writer lock, so neither side deadlocks.
#[test]
fn the_capture_records_the_definitions_of_its_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, rt) = open(tmp.path());
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 }");
    rt.put(&s, "v", ViewDef::table(query(1))).unwrap();
    let racer = rt.clone();
    s.set_failpoint(
        "backup-capture-locked",
        Some(Arc::new(move |s: &Store| {
            racer.put(s, "v", ViewDef::table(query(2))).unwrap();
        })),
    );
    let racer = rt.clone();
    s.set_failpoint(
        "backup-capture-unlocked",
        Some(Arc::new(move |s: &Store| {
            racer.put(s, "w", ViewDef::table(query(3))).unwrap();
        })),
    );
    let cap = s.backup_capture("b").unwrap();
    s.set_failpoint("backup-capture-locked", None);
    s.set_failpoint("backup-capture-unlocked", None);
    assert_eq!(cap.definitions.len(), 1, "{:?}", cap.definitions);
    let d = &cap.definitions[0];
    assert_eq!(
        (d.kind, d.path.as_str(), d.format),
        ("view", "views/v/view.json", 1)
    );
    assert_eq!(step_of(&d.bytes), 1);
    // the bytes are those a definition file holds
    assert_eq!(
        definitions::check(
            sparkles_core::formats::definition_kind("view").unwrap(),
            &d.path,
            &d.bytes
        )
        .unwrap(),
        1
    );
    // the changes made during the capture are the runtime's current definitions
    let now = rt.capture_definitions().unwrap();
    assert_eq!(now.len(), 2);
    assert_eq!(step_of(&now[0].bytes), 2);
    // a copy of the capture holds the captured definition as a file
    drop(cap);
    let cap = s.backup_capture("c").unwrap();
    let copy = tmp.path().join("copy");
    cap.write_to(&copy).unwrap();
    let kind = sparkles_core::formats::definition_kind("view").unwrap();
    assert_eq!(definitions::read_dir(&copy, kind).unwrap(), now);
}

/// A definition change racing many captures: each capture holds either the definition
/// that was current when its commit was made or the one that followed it, never one
/// from after a later commit.
#[test]
fn racing_definition_changes_stay_consistent_with_the_captured_data() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, rt) = open(tmp.path());
    rt.put(&s, "v", ViewDef::table(query(0))).unwrap();
    upd(&s, "INSERT DATA { <urn:step> <urn:n> 0 }");
    let start = s.head_commit().seq;
    const STEPS: u64 = 150;
    let writer = {
        let (s, rt) = (s.clone(), rt.clone());
        std::thread::spawn(move || {
            let mut seqs = vec![(start, 0u64)];
            for i in 1..=STEPS {
                // the definition of step i, then the data of step i
                rt.put(&s, "v", ViewDef::table(query(i))).unwrap();
                upd(
                    &s,
                    &format!(
                        "DELETE WHERE {{ <urn:step> <urn:n> ?x }} ; INSERT DATA {{ <urn:step> <urn:n> {i} }}"
                    ),
                );
                seqs.push((s.head_commit().seq, i));
            }
            seqs
        })
    };
    let mut seen = Vec::new();
    while !writer.is_finished() {
        let cap = s.backup_capture("race").unwrap();
        let def = step_of(&cap.definitions[0].bytes);
        seen.push((cap.commit.seq, def));
    }
    let seqs = writer.join().unwrap();
    assert!(!seen.is_empty());
    for (seq, def) in seen {
        let step = seqs
            .iter()
            .filter(|(c, _)| *c <= seq)
            .map(|(_, i)| *i)
            .max()
            .unwrap();
        assert!(
            def == step || def == step + 1,
            "commit {seq} holds the data of step {step}, but the definition of step {def}"
        );
    }
}

/// Without a live source, such as a stopped database opened for an offline backup, the
/// capture reads the definitions from the directory. Unreadable definitions refuse the
/// capture rather than leaving them out.
#[test]
fn directory_and_live_captures_retain_unknown_versions_as_failed() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let (s, rt) = open(tmp.path());
        rt.put(&s, "v", ViewDef::table(query(7))).unwrap();
    }
    let s = Store::open(tmp.path(), StoreOptions::default()).unwrap();
    let cap = s.backup_capture("b").unwrap();
    assert_eq!(cap.definitions.len(), 1);
    assert_eq!(step_of(&cap.definitions[0].bytes), 7);
    drop(cap);
    drop(s);
    std::fs::write(
        tmp.path().join("views/v/view.json"),
        br#"{"format": 9, "query": "ASK {}"}"#,
    )
    .unwrap();
    let s = Store::open(tmp.path(), StoreOptions::default()).unwrap();
    let failed = s.backup_capture("b").unwrap().definitions;
    assert_eq!(failed[0].kind, "failed-view");
    drop(s);
    // The live registry keeps future formats opaque and never executes them.
    let (s, _rt) = open(tmp.path());
    let cap = s.backup_capture("b").unwrap();
    assert_eq!(cap.definitions[0].kind, "failed-view");
    assert_eq!(
        &*cap.definitions[0].bytes,
        br#"{"format": 9, "query": "ASK {}"}"#
    );
}

/// A clone carries the definitions paused, and a paused view attaches only once it is
/// resumed, which clears the marker.
#[test]
fn a_clone_carries_paused_definitions_until_resumed() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, rt) = open(&tmp.path().join("src"));
    upd(&s, "INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 2 }");
    rt.put(&s, "v", ViewDef::table(query(1))).unwrap();
    let dst = tmp.path().join("clone");
    s.clone_to(&dst, &Default::default()).unwrap();
    let kind = sparkles_core::formats::definition_kind("view").unwrap();
    assert_eq!(
        definitions::read_dir(&dst, kind).unwrap(),
        rt.capture_definitions().unwrap()
    );
    let paused = |dir: &std::path::Path| {
        super::views::read_all(dir).unwrap()[0]
            .2
            .clone()
            .map(|p| p.reason)
    };
    assert_eq!(paused(&dst).as_deref(), Some("cloned"));
    let (c, crt) = open(&dst);
    crt.round(&c);
    let v = crt.get(&c, "v").unwrap();
    assert_eq!(
        v.state,
        ViewState::Suspended {
            reason: "cloned".into()
        }
    );
    assert!(v.plan.is_none(), "a paused view has no circuit");
    let Err(e) = crt.read(&sparkles_core::sparql::viewsvc::ViewRead {
        name: "v",
        at: c.snapshot().commit,
        snap: None,
        allow_stale: false,
        caller: None,
        deadline: None,
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    }) else {
        panic!("a paused view is read")
    };
    assert!(e.to_string().contains("suspended (cloned)"), "{e}");
    // the clone's capture records its own definitions, still paused on restore
    assert_eq!(c.backup_capture("b").unwrap().definitions.len(), 1);
    crt.rebuild("v").unwrap();
    assert_eq!(paused(&dst), None);
    crt.round(&c);
    let v = crt
        .wait_built("v", std::time::Duration::from_secs(10))
        .unwrap();
    assert_eq!(v.rows, 1, "{v:?}");
}

/// A definition larger than a restore accepts is refused when it is defined, so every
/// definition a backup captures can be restored (review of item 220, P1).
#[test]
fn an_oversized_definition_is_refused_when_defined() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, rt) = open(tmp.path());
    let q = format!(
        "SELECT ?s WHERE {{ ?s <urn:p> ?o }} #{}",
        "x".repeat(sparkles_core::formats::MAX_DEFINITION_BYTES as usize)
    );
    let e = rt.put(&s, "v", ViewDef::table(q)).unwrap_err();
    assert!(e.to_string().contains("larger than"), "{e}");
    assert!(rt.definitions().is_empty());
    assert!(!tmp.path().join("views/v").exists());
}

/// A clone whose definition capture fails releases the history lease it took, so the
/// source generation is not pinned until the store closes (review of item 220).
#[test]
fn a_failed_definition_capture_releases_the_clone_lease() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    {
        let s = Store::open(&src, StoreOptions::default()).unwrap();
        s.load(&[sparkles_core::io::Source::from_bytes(
            b"<urn:a> <urn:p> \"1\" .".to_vec(),
            sparkles_core::io::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    }
    std::fs::create_dir_all(src.join("views/v")).unwrap();
    std::fs::create_dir(src.join("views/v/view.json")).unwrap();
    let s = Store::open(&src, StoreOptions::default()).unwrap();
    assert!(
        s.clone_to(&tmp.path().join("c"), &Default::default())
            .is_err()
    );
    let held: Vec<String> = s
        .history()
        .generations
        .iter()
        .flat_map(|g| g.held_by.iter().map(|h| h.to_string()))
        .collect();
    assert!(!held.iter().any(|h| h.starts_with("clone")), "{held:?}");
}

/// A paused definition is a `view.json` of format 2, which releases from before
/// item 220 refuse, so they never attach a restored or cloned view that waits for its
/// checks. Resuming writes format 1 again (review of item 220, P2).
#[test]
fn paused_definitions_fence_older_readers() {
    let tmp = tempfile::tempdir().unwrap();
    let (s, rt) = open(&tmp.path().join("src"));
    rt.put(&s, "v", ViewDef::table(query(1))).unwrap();
    let dst = tmp.path().join("clone");
    s.clone_to(&dst, &Default::default()).unwrap();
    let file = dst.join("views/v/view.json");
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["format"], 2, "{v}");
    assert_eq!(v["paused"]["reason"], "cloned", "{v}");
    assert!(!dst.join("views/v/paused.json").exists());
    let (c, crt) = open(&dst);
    crt.rebuild("v").unwrap();
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(v["format"], 1, "{v}");
    assert!(v.get("paused").is_none(), "{v}");
    drop((c, crt));
    let (c, crt) = open(&dst);
    crt.round(&c);
    assert_ne!(
        crt.get(&c, "v").unwrap().state,
        ViewState::Suspended {
            reason: "cloned".into()
        }
    );
}

/// A definition whose contents do not match its kind's schema is refused before a
/// restore publishes it (review of item 220).
#[test]
fn definitions_are_checked_against_their_schema() {
    let kind = sparkles_core::formats::definition_kind("view").unwrap();
    let p = "views/v/view.json";
    for bad in [
        &br#"{"format":1,"query":123}"#[..],
        br#"{"format":1,"query":"ASK {}","extra":true}"#,
        br#"{"format":1}"#,
        br#"{"format":1,"query":"SELECT * {}","provenance":"why"}"#,
    ] {
        assert!(
            definitions::check(kind, p, bad).is_err(),
            "{}",
            String::from_utf8_lossy(bad)
        );
    }
    definitions::check(kind, p, br#"{"format":1,"query":"SELECT * { ?s ?p ?o }"}"#).unwrap();
}

#[test]
fn malformed_and_unsupported_views_keep_their_exact_live_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("source");
    let malformed = b"\xffnot JSON\n";
    let unsupported = br#"{ "format":1, "mode":"graph", "query":"SELECT * { ?s ?p ?o }" }
"#;
    for (name, bytes) in [
        ("bad", malformed.as_slice()),
        ("graph", unsupported.as_slice()),
    ] {
        let dir = root.join("views").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("view.json"), bytes).unwrap();
    }
    let (store, rt) = open(&root);
    rt.put(&store, "good", ViewDef::table(query(3))).unwrap();
    rt.round(&store);
    for name in ["bad", "graph"] {
        assert!(matches!(
            rt.get(&store, name).unwrap().state,
            ViewState::Failed { .. }
        ));
    }
    assert_eq!(rt.stats(&store).circuits, 1);
    let writer = rt.clone();
    store.set_failpoint(
        "backup-capture-unlocked",
        Some(Arc::new(move |s| {
            writer.put(s, "bad", ViewDef::table(query(4))).unwrap();
            writer.delete("graph").unwrap();
        })),
    );
    let cap = store.backup_capture("live").unwrap();
    store.set_failpoint("backup-capture-unlocked", None);
    assert_eq!(cap.definitions.len(), 3);
    assert_eq!(&*cap.definitions[0].bytes, malformed);
    assert_eq!(&*cap.definitions[2].bytes, unsupported);
    assert_eq!(cap.definitions[0].kind, "failed-view");
    assert_eq!(cap.definitions[2].kind, "failed-view");
    let next = store.backup_capture("edited").unwrap();
    assert_eq!(next.definitions.len(), 2);
    assert_eq!(step_of(&next.definitions[0].bytes), 4);
}

#[test]
fn failed_paused_view_uses_only_its_own_sidecar_and_never_resumes_the_placeholder() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("views/bad");
    std::fs::create_dir_all(&dir).unwrap();
    let pause = definitions::Paused::now("restored");
    let original = b"\xff{";
    definitions::pause_failed_view(tmp.path(), "views/bad/view.json", original).unwrap();
    let paused = std::fs::read(dir.join("view.json")).unwrap();
    {
        let (store, rt) = open(tmp.path());
        let cap = store.backup_capture("restored").unwrap();
        assert_eq!(&*cap.definitions[0].bytes, original);
        assert!(rt.rebuild("bad").is_err());
        assert!(matches!(
            rt.get(&store, "bad").unwrap().state,
            ViewState::Suspended { .. }
        ));
        assert_eq!(std::fs::read(dir.join("view.json")).unwrap(), paused);
    }
    let mut edited = ViewDef::table(query(10));
    edited.maintenance = super::views::Maintenance::Commit;
    let edited = super::views::to_bytes(&edited, Some(&pause)).unwrap();
    std::fs::write(dir.join("view.json"), &edited).unwrap();
    let (store, rt) = open(tmp.path());
    let cap = store.backup_capture("edited").unwrap();
    assert_eq!(&*cap.definitions[0].bytes, &edited);
    rt.put(&store, "bad", ViewDef::table(query(12))).unwrap();
    let cap = store.backup_capture("repaired").unwrap();
    assert_eq!(cap.definitions[0].kind, "view");
    assert_eq!(step_of(&cap.definitions[0].bytes), 12);
}

#[test]
fn reopening_a_clone_requires_the_referenced_original_for_capture_and_clone() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("source");
    let dst = tmp.path().join("clone");
    std::fs::create_dir(&src).unwrap();
    definitions::pause_failed_view(&src, "views/bad/view.json", b"bad").unwrap();
    {
        let (s, _rt) = open(&src);
        s.clone_to(&dst, &Default::default()).unwrap();
    }
    let original = dst.join("views/bad/view.failed.json");
    std::fs::remove_file(&original).unwrap();
    for damage in ["missing", "substituted"] {
        if damage == "substituted" {
            std::fs::write(&original, b"BAD").unwrap();
        }
        let (s, rt) = open(&dst);
        assert!(rt.put(&s, "bad", ViewDef::table(query(1))).is_err());
        assert!(s.backup_capture("live").is_err());
        assert!(
            s.clone_to(&tmp.path().join(damage), &Default::default())
                .is_err()
        );
        drop(rt);
        assert!(s.backup_capture("offline").is_err());
        assert!(
            s.clone_to(
                &tmp.path().join(format!("offline-{damage}")),
                &Default::default()
            )
            .is_err()
        );
    }
}

#[test]
fn future_view_stays_write_fenced_through_restore_and_persistent_clones() {
    let tmp = tempfile::tempdir().unwrap();
    let mut root = tmp.path().join("restored");
    std::fs::create_dir(&root).unwrap();
    let original = br#"{"format":9,"query":"ASK {}"}"#;
    definitions::pause_failed_view(&root, "views/newer/view.json", original).unwrap();
    for generation in 0..=2 {
        let (s, rt) = open(&root);
        assert_eq!(
            &*s.backup_capture("live").unwrap().definitions[0].bytes,
            original
        );
        assert!(matches!(
            rt.put(&s, "other", ViewDef::table(query(1))),
            Err(sparkles_core::Error::Unsupported(_))
        ));
        assert!(rt.delete("newer").is_err());
        assert!(rt.rebuild("newer").is_err());
        let next = tmp.path().join(format!("clone-{generation}"));
        if generation == 0 {
            s.clone_to(&next, &Default::default()).unwrap();
        }
        drop(rt);
        assert_eq!(
            &*s.backup_capture("offline").unwrap().definitions[0].bytes,
            original
        );
        if generation == 1 {
            s.clone_to(&next, &Default::default()).unwrap();
        }
        root = next;
    }
}

#[test]
fn live_registry_refuses_unreadable_and_oversized_definitions() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("views/bad");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("view.json");
    std::fs::create_dir(&file).unwrap();
    {
        let (s, _rt) = open(tmp.path());
        assert!(s.backup_capture("unreadable").is_err());
    }
    std::fs::remove_dir(&file).unwrap();
    let size = sparkles_core::formats::MAX_DEFINITION_BYTES as usize + 1;
    std::fs::write(file, vec![0; size]).unwrap();
    let (s, _rt) = open(tmp.path());
    assert!(s.backup_capture("oversized").is_err());
}

#[test]
fn persistent_clones_pause_every_view_and_retain_failed_bytes_with_and_without_a_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    let bad = b"\xff{";
    let unsupported = br#"{ "format":1, "mode":"graph", "query":"SELECT * { ?s ?p ?o }" }"#;
    let broken = [("bad", bad.as_slice()), ("graph", unsupported.as_slice())];
    {
        let (s, rt) = open(&src);
        rt.put(&s, "good", ViewDef::table(query(1))).unwrap();
    }
    for (name, bytes) in broken {
        let dir = src.join("views").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("view.json"), bytes).unwrap();
    }
    for live in [false, true] {
        let (s, rt) = open(&src);
        let _keep = live.then_some(rt);
        let dst = tmp.path().join(format!("clone-{live}"));
        s.clone_to(&dst, &Default::default()).unwrap();
        let (copy, registry) = open(&dst);
        let again = copy.backup_capture("again").unwrap();
        assert_eq!(again.definitions.len(), 3);
        for name in ["good", "bad", "graph"] {
            assert!(matches!(registry.get(&copy, name).unwrap().state,
                ViewState::Suspended { reason } if reason == "cloned"));
        }
        for (name, bytes) in broken {
            let path = format!("views/{name}/view.json");
            assert_eq!(
                std::fs::read(dst.join(format!("views/{name}/view.failed.json"))).unwrap(),
                bytes
            );
            let file = again.definitions.iter().find(|f| f.path == path).unwrap();
            assert_eq!(file.kind, "failed-view");
            assert_eq!(&*file.bytes, bytes);
        }
    }
}

#[test]
fn extended_definition_captures_and_clones_keep_the_running_version() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("src");
    let (s, rt) = open(&root);
    let mut def = ViewDef::table(query(2));
    def.keep_commits = 5;
    rt.put(&s, "recent", def.clone()).unwrap();
    rt.put(&s, "legacy", ViewDef::table(query(1))).unwrap();
    let kind = sparkles_core::formats::definition_kind("view").unwrap();
    let capture = s.backup_capture("b").unwrap();
    let files = &capture.definitions;
    assert_eq!(files.iter().map(|f| f.format).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(
        definitions::read_dir(&root, kind).unwrap(),
        files.as_slice()
    );
    definitions::check_all(files).unwrap();
    let mut wrong = files.to_vec();
    wrong[1].format = 1;
    assert!(definitions::check_all(&wrong).is_err());
    let cloned = tmp.path().join("dst");
    s.clone_to(&cloned, &Default::default()).unwrap();
    let bytes = std::fs::read(cloned.join("views/recent/view.json")).unwrap();
    let (read, paused) = super::views::parse("view.json", &bytes).unwrap();
    assert_eq!(read, def);
    assert!(paused.is_some());
    assert_eq!(
        definitions::read_dir(&cloned, kind).unwrap(),
        files.as_slice()
    );
    let mut wrong = files.to_vec();
    wrong[1].bytes = bytes.into();
    assert!(definitions::check_all(&wrong).is_err());
}
