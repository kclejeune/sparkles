//! Pause the first publisher and admit two more writers to a single fence.
use super::commit_recovery::seals;
use super::*;
use serde_json::{Value, json};
use std::sync::mpsc;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<Value>>>);

impl Trace {
    fn observe(&self, action: &str, state: Value) {
        self.0
            .lock()
            .unwrap()
            .push(json!({"action":action,"state":state}));
    }

    fn save(&self, name: &str) {
        if let Some(dir) = std::env::var_os("SPARKLES_TLA_TRACE_DIR") {
            let mut jsonl = String::new();
            for step in self.0.lock().unwrap().iter() {
                jsonl.push_str(&step.to_string());
                jsonl.push('\n');
            }
            std::fs::write(Path::new(&dir).join(format!("{name}.jsonl")), jsonl).unwrap();
        }
    }
}

fn submit(store: &Store, quad: &Quad) -> Result<u64, Error> {
    let mut w = store.write_with(CommitKind::Update, WriteOptions::default());
    let ids = w.encode_quad(quad, &mut Default::default())?;
    w.insert(ids)?;
    Ok(w.commit()?.commit.seq)
}

#[test]
fn live_group_commit() {
    for (name, injection, complete) in [
        ("Overlap", None, 3),
        ("Short", Some("buffered-wal-short-write"), 2),
        ("FailedSync", Some("buffered-wal-sync-error"), 3),
        ("LostSync", Some("buffered-wal-sync-error"), 3),
    ] {
        let root = TempDir::new().unwrap();
        let images = TempDir::new().unwrap();
        let options = || StoreOptions {
            wal_prealloc_bytes: 0,
            ..store_opts(true, true)
        };
        let store = Store::open(root.path(), options()).unwrap();
        let trace = Trace::default();
        let (ready, events) = mpsc::channel();
        let (release, publisher) = mpsc::channel();
        let publisher = Mutex::new(publisher);
        let (start, followers) = mpsc::channel();
        let followers = Mutex::new(followers);
        let queued = Arc::new(AtomicUsize::new(0));
        let wal = root.path().to_owned();
        let log = trace.clone();
        let count = queued.clone();
        let signal = ready.clone();
        store.set_failpoint(
            "group-appended",
            Some(Arc::new(move |_| {
                let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                log.observe("Enqueue", json!({"queued":n}));
                if n > 1 {
                    signal.send("queued").unwrap();
                    followers.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                }
            })),
        );
        let log = trace.clone();
        store.set_failpoint(
            "group-sealed",
            Some(Arc::new(move |_| {
                log.observe("Seal", json!({"sealed":queued.load(Ordering::SeqCst)}));
            })),
        );
        let log = trace.clone();
        let signal = ready.clone();
        store.set_failpoint(
            "commit-before-snapshot",
            Some(Arc::new(move |s| {
                // Only the first commit of each batch takes the publication slot.
                let prior = s.snapshot().commit;
                if prior < 2 {
                    log.observe("Handoff", json!({"publishing":seals(&wal).len()}));
                }
                if prior == 0 {
                    signal.send("publishing").unwrap();
                    publisher.lock().unwrap().recv_timeout(TIMEOUT).unwrap();
                }
            })),
        );
        for (point, action) in [
            ("buffered-wal-before-sync", "Write"),
            ("group-written", "Sync"),
            ("commit-published", "Publish"),
            ("group-published", "Ack"),
        ] {
            let log = trace.clone();
            let root = root.path().to_owned();
            let signal = ready.clone();
            store.set_failpoint(
                point,
                Some(Arc::new(move |s| {
                    let n = s.snapshot().commit;
                    let state = match action {
                        "Write" => json!({"wal":seals(&root)}),
                        "Sync" => json!({"durable":seals(&root).len()}),
                        "Publish" => json!({"visible":(1..=n).collect::<Vec<_>>()}),
                        "Ack" => json!({"acked":(1..=n).collect::<Vec<_>>()}),
                        _ => unreachable!(),
                    };
                    let done = state.get("durable") == Some(&json!(3));
                    log.observe(action, state);
                    if done {
                        signal.send("synced").unwrap();
                    }
                })),
            );
        }
        let quads = [1, 2, 3].map(|i| make_quad(&format!("urn:ticket:{i}"), "urn:p", "value"));
        let expected = BTreeMap::from_iter(
            quads
                .iter()
                .enumerate()
                .map(|(i, q)| (i as u64 + 1, vec![nquad_line(q)])),
        );
        std::thread::scope(|scope| {
            let first = scope.spawn(|| submit(&store, &quads[0]));
            assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "publishing");
            if let Some(point) = injection {
                let signal = ready.clone();
                store.set_failpoint(
                    point,
                    Some(Arc::new(move |_| signal.send("injected").unwrap())),
                );
            }
            let second = scope.spawn(|| submit(&store, &quads[1]));
            assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "queued");
            let third = scope.spawn(|| submit(&store, &quads[2]));
            assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "queued");
            start.send(()).unwrap();
            start.send(()).unwrap();
            if injection.is_some() {
                assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "injected");
                for result in [second.join().unwrap(), third.join().unwrap()] {
                    assert!(matches!(result, Err(Error::Poisoned)), "{result:?}");
                }
                assert_eq!(store.snapshot().commit, 0);
                trace.observe(
                    if complete == 2 {
                        "PartialWrite"
                    } else {
                        "SyncError"
                    },
                    json!({"refused":[2,3],"wal":seals(root.path()),"visible":[]}),
                );
                release.send(()).unwrap();
            } else {
                assert_eq!(events.recv_timeout(TIMEOUT).unwrap(), "synced");
                assert_eq!(store.snapshot().commit, 0);
                release.send(()).unwrap();
                assert_eq!(second.join().unwrap().unwrap(), 2);
                assert_eq!(third.join().unwrap().unwrap(), 3);
            }
            assert_eq!(first.join().unwrap().unwrap(), 1);
        });
        let acked = if injection.is_some() { 1 } else { 3 };
        assert_eq!(store.snapshot().commit, acked);
        assert_eq!(seals(root.path()), (1..=complete).collect::<Vec<_>>());
        // Capture before orderly shutdown. A failed sync can still leave
        // complete frames, so also exercise loss of the entire dirty suffix.
        let image = images.path().join(name);
        copy_dir_recursive(root.path(), &image);
        drop(store);
        let recovered = if name == "LostSync" {
            let path = current_gen_dir(&image).join("wal.log");
            let bytes = std::fs::read(&path).unwrap();
            let frames = parse_wal_commits(&bytes);
            std::fs::write(path, &bytes[..frames[0].1 + WAL_REC]).unwrap();
            acked
        } else {
            complete
        };
        trace.observe("Crash", json!({"wal":seals(&image)}));
        let reopened = Store::open(&image, options()).unwrap();
        assert_eq!(
            verify_monotonic_and_f06_chain(&reopened, &expected),
            recovered
        );
        let mut lines: Vec<_> = expected
            .range(..=recovered)
            .flat_map(|(_, v)| v.clone())
            .collect();
        lines.sort();
        assert_eq!(sorted_dump(&reopened.snapshot()), lines);
        let head = reopened.snapshot().commit;
        trace.observe("Recover", json!({"visible":(1..=head).collect::<Vec<_>>()}));
        trace.save(name);
    }
}
