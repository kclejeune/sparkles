//! Observations for formal/CommitRecovery.tla. Only the integration test logs
//! events. A normal build has neither the hooks nor a trace sink.

use super::*;
use serde_json::{Value, json};
use sparkles_core::commit::read_catalog;
use std::fs;

fn catalog(root: &Path) -> Vec<u64> {
    let (_, records) = read_catalog(&root.join("commits.bin")).unwrap().unwrap();
    records.iter().skip(1).map(|c| c.seq).collect()
}

pub(super) fn seals(root: &Path) -> Vec<u64> {
    let bytes = fs::read(current_gen_dir(root).join("wal.log")).unwrap();
    parse_wal_commits(&bytes).iter().map(|c| c.2).collect()
}

fn prefix(head: u64) -> Vec<u64> {
    (1..=head).collect()
}

#[test]
fn live_commit_recovery() {
    let root = TempDir::new().unwrap();
    let images = TempDir::new().unwrap();
    let options = || StoreOptions {
        wal_prealloc_bytes: 0,
        ..store_opts(true, true)
    };
    let store = Store::open(root.path(), options()).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    for (hook, action) in [
        ("buffered-wal-before-sync", "Write"),
        ("group-written", "Sync"), // both the WAL and annotation writer have returned
        ("commit-before-snapshot", "Record"),
        ("commit-published", "Publish"),
    ] {
        let events = events.clone();
        let root = root.path().to_owned();
        let image = images.path().join(action);
        store.set_failpoint(
            hook,
            Some(Arc::new(move |s| {
                let state = match action {
                    "Write" => json!({"seals": seals(&root)}),
                    "Sync" => json!({"fenced": seals(&root).len()}),
                    "Record" => json!({"catalog": catalog(&root)}),
                    "Publish" => json!({"visible": prefix(s.snapshot().commit)}),
                    _ => unreachable!(),
                };
                let mut log = events.lock().unwrap();
                // Capture the second commit at each boundary, before any later
                // action can affect its image. Annotations can still be in flight
                // at Write, so capture only the WAL there.
                if log.len() >= 5 {
                    if action == "Write" {
                        fs::copy(current_gen_dir(&root).join("wal.log"), &image).unwrap();
                    } else {
                        copy_dir_recursive(&root, &image);
                    }
                }
                log.push(json!({"action": action, "state": state}));
            })),
        );
    }

    let mut expected = BTreeMap::new();
    for i in 1..=2 {
        let quads = [
            make_quad(&format!("urn:txn:{i}"), "urn:p", "first"),
            make_quad(&format!("urn:txn:{i}"), "urn:p", "second"),
        ];
        let seq = commit_quads(&store, &quads, "traced");
        assert_eq!(seq, i);
        expected.insert(seq, quads.iter().map(nquad_line).collect::<Vec<_>>());
        events
            .lock()
            .unwrap()
            .push(json!({"action": "Ack", "state": {"acked": prefix(seq)}}));
    }
    copy_dir_recursive(root.path(), &images.path().join("Ack"));
    drop(store);
    let log = events.lock().unwrap();
    // Check the exact action names, order and projections even without everystate.
    assert_eq!(log.len(), 10);
    for (i, steps) in log.as_chunks::<5>().0.iter().enumerate() {
        let n = i as u64 + 1;
        assert_eq!(
            steps,
            &[
                json!({"action": "Write", "state": {"seals": prefix(n)}}),
                json!({"action": "Sync", "state": {"fenced": n}}),
                json!({"action": "Record", "state": {"catalog": prefix(n)}}),
                json!({"action": "Publish", "state": {"visible": prefix(n)}}),
                json!({"action": "Ack", "state": {"acked": prefix(n)}}),
            ]
        );
    }

    // Let the side files win the race. Keep the pre-sync WAL with and
    // without the final byte of the marker. Both images retain all the data.
    let wal = fs::read(images.path().join("Write")).unwrap();
    let frames = parse_wal_commits(&wal);
    let end = frames[1].1 + WAL_REC;
    for (cut, len) in [("Torn", end - 1), ("Dirty", end)] {
        let image = images.path().join(cut);
        copy_dir_recursive(&images.path().join("Sync"), &image);
        fs::write(current_gen_dir(&image).join("wal.log"), &wal[..len]).unwrap();
    }

    // Each trace ends the original execution at the captured boundary.
    for (cut, steps, recorded, head) in [
        ("Torn", 6, 1, 1),
        ("Dirty", 6, 1, 2),
        ("Sync", 7, 1, 2),
        ("Record", 8, 2, 2),
        ("Publish", 9, 2, 2),
        ("Ack", 10, 2, 2),
    ] {
        let image = images.path().join(cut);
        let mut trace = log[..steps].to_vec();
        // Identify payloads by their actual data bytes, even when the
        // corresponding marker is incomplete.
        let bytes = fs::read(current_gen_dir(&image).join("wal.log")).unwrap();
        let payloads: Vec<_> = frames
            .iter()
            .filter(|(data, _, _)| bytes.get(data.clone()) == Some(&wal[data.clone()]))
            .map(|(_, _, seq)| *seq)
            .collect();
        trace.push(json!({"action": "Crash", "state": {
            "wal": payloads, "seals": seals(&image), "catalog": catalog(&image)
        }}));

        let reopened = Store::open(&image, options()).unwrap();
        assert_eq!(verify_monotonic_and_f06_chain(&reopened, &expected), head);
        let snapshot = reopened.snapshot();
        let mut lines: Vec<_> = expected
            .range(..=head)
            .flat_map(|(_, v)| v.iter().cloned())
            .collect();
        lines.sort();
        assert_eq!(sorted_dump(&snapshot), lines);
        assert_eq!(snapshot.commit, head);
        trace.push(json!({"action": "Recover", "state": {
            "visible": prefix(snapshot.commit), "catalog": catalog(&image), "seals": seals(&image)
        }}));

        let mut jsonl = String::new();
        for event in &trace {
            jsonl.push_str(&event.to_string());
            jsonl.push('\n');
        }
        let decoded: Vec<Value> = jsonl
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(decoded[..steps], log[..steps]);
        assert_eq!(
            decoded[steps..],
            [
                json!({"action": "Crash", "state": {
                    "wal": [1, 2], "seals": prefix(head), "catalog": prefix(recorded)
                }}),
                json!({"action": "Recover", "state": {
                    "visible": prefix(head), "catalog": prefix(head), "seals": prefix(head)
                }}),
            ],
            "crash at {cut}"
        );
        if let Some(dir) = std::env::var_os("SPARKLES_TLA_TRACE_DIR") {
            fs::write(Path::new(&dir).join(format!("{cut}.jsonl")), jsonl).unwrap();
        }
    }
}
