use crate::Result;
use crate::guard::{GuardMode, GuardStatus, Severity};
use crate::sparql::update::update;
use crate::store::tier::{SegmentBackend, SegmentTier};
use crate::store::{CompactOptions, Store, StoreOptions};
use parking_lot::Mutex;
use sparkles_shacl::guard::{self, DataGraphSel, SetOutcome, ShapesSource, ValidationConfig};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Weak};
use uuid::Uuid;

#[derive(Default)]
struct Backend {
    store: Mutex<Weak<Store>>,
    data: Mutex<HashMap<String, Vec<u8>>>,
    gets: AtomicUsize,
    locked: AtomicUsize,
}

impl SegmentBackend for Backend {
    fn id(&self) -> Uuid {
        Uuid::from_u128(42)
    }
    fn create(&self, key: &str, _: u64, input: &mut dyn Read) -> Result<String> {
        let mut bytes = Vec::new();
        input.read_to_end(&mut bytes)?;
        self.data.lock().entry(key.to_owned()).or_insert(bytes);
        Ok("v1".into())
    }
    fn get(&self, key: &str, _: &str) -> Result<Box<dyn Read + Send>> {
        if let Some(store) = self.store.lock().upgrade() {
            self.gets.fetch_add(1, SeqCst);
            if store.try_pin_published_writer().is_none() {
                self.locked.fetch_add(1, SeqCst);
            }
        }
        let bytes = self
            .data
            .lock()
            .get(key)
            .cloned()
            .ok_or(crate::Error::Cancelled)?;
        Ok(Box::new(Cursor::new(bytes)))
    }
}

fn config() -> ValidationConfig {
    ValidationConfig {
        format: 1,
        language: None,
        mode: GuardMode::Reject,
        shapes: ShapesSource {
            graphs: Some(vec!["urn:shapes".into()]),
            ..Default::default()
        },
        data_graph: DataGraphSel::Named("default".into()),
        include_inferences: false,
        threshold: Severity::Violation,
        baseline: Default::default(),
        timeout_seconds: 60.0,
        report_limit: 100,
        record: true,
        updated: None,
    }
}

fn cold_store(root: &std::path::Path) -> (Arc<Store>, Arc<Backend>) {
    let backend = Arc::new(Backend::default());
    let tier = SegmentTier::open(&root.join("cache"), backend.clone(), 1 << 20).unwrap();
    let options = StoreOptions {
        segment_tier: Some(tier.clone()),
        cache_bytes: 0,
        ..Default::default()
    };
    let store = Arc::new(Store::open(&root.join("db"), options).unwrap());
    update(
        &store,
        "PREFIX sh: <http://www.w3.org/ns/shacl#> INSERT DATA {
            <urn:s> <urn:p> <urn:o> .
            GRAPH <urn:shapes> { <urn:shape> a sh:NodeShape ; sh:targetSubjectsOf <urn:p> }
        }",
        &Default::default(),
    )
    .unwrap();
    store
        .compact_with(&CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    tier.evict().unwrap();
    *backend.store.lock() = Arc::downgrade(&store);
    (store, backend)
}

#[cfg(feature = "shex")]
#[test]
fn inactive_shex_install_skips_cold_ranges() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = cold_store(tmp.path());
    backend.data.lock().clear();
    assert!(sparkles_shex::guard::install(&store).unwrap().is_none());
    std::fs::write(
        store.root().unwrap().join("validation.json"),
        r#"{"format":3,"language":"shex","mode":"off","schema":{},"shapeMap":""}"#,
    )
    .unwrap();
    store.set_guard_required(true);
    assert!(sparkles_shex::guard::install(&store).unwrap().is_none());
    assert!(!store.guard_required());
    assert_eq!(backend.gets.load(SeqCst), 0);
}

#[test]
fn install_guard_after_tier_eviction() {
    let tmp = tempfile::tempdir().unwrap();
    let (store, backend) = cold_store(tmp.path());
    let SetOutcome::Installed(_, summary) = guard::set_config(&store, Some(config())).unwrap()
    else {
        panic!("the conforming dataset should accept the guard");
    };
    assert_eq!(summary.status, GuardStatus::Passed);
    assert_eq!(summary.focus_nodes, Some(1));
    assert!(backend.gets.load(SeqCst) > 0);
    assert_eq!(backend.locked.load(SeqCst), 0);
}

#[test]
fn guarded_data_changes_fetch_before_the_writer_and_validate_all_focus_nodes() {
    // Evicting cache names leaves live maps usable. Start each operation
    // with its own generation so both admissions must fetch cold ranges.
    for op in ["INSERT", "DELETE"] {
        guarded_change(op);
    }
}

fn guarded_change(op: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let backend = Arc::new(Backend::default());
    let tier = SegmentTier::open(&tmp.path().join("cache"), backend.clone(), 1 << 20).unwrap();
    let options = StoreOptions {
        segment_tier: Some(tier.clone()),
        cache_bytes: 0,
        ..Default::default()
    };
    let store = Arc::new(Store::open(&tmp.path().join("db"), options).unwrap());
    let data = (0..2050)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> . "))
        .collect::<String>();
    update(
        &store,
        &format!("INSERT DATA {{ {data} }}"),
        &Default::default(),
    )
    .unwrap();
    let shape = "GRAPH <urn:shapes> { <urn:shape> a sh:NodeShape ; sh:targetSubjectsOf <urn:p> ; sh:property [ sh:path <urn:p> ; sh:minCount 1 ] }";
    let prefix = "PREFIX sh: <http://www.w3.org/ns/shacl#>";
    update(
        &store,
        &format!("{prefix} INSERT DATA {{ {shape} }}"),
        &Default::default(),
    )
    .unwrap();
    let change = r#"GRAPH <urn:shapes> { <urn:shape> sh:name "test" }"#;
    if op == "DELETE" {
        update(
            &store,
            &format!("{prefix} INSERT DATA {{ {change} }}"),
            &Default::default(),
        )
        .unwrap();
    }
    assert!(matches!(
        guard::set_config(&store, Some(config())).unwrap(),
        SetOutcome::Installed(..)
    ));
    store
        .compact_with(&CompactOptions {
            format6: true,
            ..Default::default()
        })
        .unwrap();
    *backend.store.lock() = Arc::downgrade(&store);
    // Editing the shapes graph forces full validation even for a one-triple change.
    tier.evict().unwrap();
    let request = format!("{prefix} {op} DATA {{ {change} }}");
    let result = update(&store, &request, &Default::default());
    assert_eq!(backend.locked.load(SeqCst), 0, "{op}");
    let summary = result.unwrap().commit.unwrap().validation.unwrap();
    assert_eq!(summary.status, GuardStatus::Passed);
    assert_eq!(summary.focus_nodes, Some(2050));
    assert!(backend.gets.load(SeqCst) > 0, "{op}");
}
