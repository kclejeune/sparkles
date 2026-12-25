//! Every way of loading reports its phases in order, with a fraction that never goes back.
use sparkles_core::commit::CommitKind;
use sparkles_core::guard::WriteOptions;
use sparkles_core::io::{ParseMode, RdfFormat, Source};
use sparkles_core::store::{ReplaceTarget, Store, StoreOptions};
use sparkles_core::task::{
    Control, LoadFileState, LoadObserver, LoadPhase, LoadProgress, Progress,
};
use sparkles_core::{Error, Result};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<LoadProgress>>>;

fn observed() -> (WriteOptions, Seen) {
    let seen = Seen::default();
    let to = seen.clone();
    let opts = WriteOptions {
        load_progress: Some(LoadObserver::new(move |p| {
            to.lock().unwrap().push(p.clone());
        })),
        ..Default::default()
    };
    (opts, seen)
}

/// A store whose loads are all bulk loads, or none.
fn store(bulk: bool) -> Store {
    Store::in_memory(StoreOptions {
        bulk_threshold: if bulk { 0 } else { u64::MAX },
        ..Default::default()
    })
}

fn triples(from: usize, n: usize) -> Vec<u8> {
    (from..from + n)
        .map(|i| format!("<urn:s{i}> <urn:p{}> \"value {i}\" .\n", i % 7))
        .collect::<String>()
        .into_bytes()
}

fn source(data: Vec<u8>) -> Source {
    Source::from_bytes(data, RdfFormat::NTriples, None)
}

/// The phases in order, after the checks that hold for every load.
fn phases(seen: &Seen) -> Vec<LoadPhase> {
    let seen = seen.lock().unwrap();
    assert!(
        seen.windows(2).all(|w| w[0].fraction <= w[1].fraction),
        "{seen:#?}"
    );
    assert!(seen.windows(2).all(|w| w[0].elapsed <= w[1].elapsed));
    let (last, before) = seen.split_last().unwrap();
    assert_eq!((last.phase, last.fraction), (LoadPhase::Done, 1.0));
    assert!(before.iter().all(|p| p.fraction < 1.0), "{seen:#?}");
    for p in seen.iter() {
        assert!((0.0..=1.0).contains(&p.fraction));
        assert!(p.total_bytes.is_none_or(|n| p.bytes <= n), "{p:?}");
        if p.elapsed.as_secs() < 1 || p.total_bytes.is_none() {
            assert_eq!(p.estimated_remaining, None, "{p:?}");
        }
    }
    let mut phases: Vec<_> = seen.iter().map(|p| p.phase).collect();
    phases.dedup();
    phases
}

const BULK: [LoadPhase; 6] = [
    LoadPhase::Parsing,
    LoadPhase::Vocabulary,
    LoadPhase::Sorting,
    LoadPhase::Indexing,
    LoadPhase::Writing,
    LoadPhase::Done,
];

const TRANSACTION: [LoadPhase; 3] = [LoadPhase::Parsing, LoadPhase::Writing, LoadPhase::Done];

#[test]
fn a_bulk_load_goes_through_every_phase() {
    let store = store(true);
    let (opts, seen) = observed();
    let data = triples(0, 5000);
    let len = data.len() as u64;
    store
        .load_with(&[source(data)], CommitKind::Load, &opts)
        .unwrap();
    assert_eq!(phases(&seen), BULK);
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!((last.bytes, last.total_bytes), (len, Some(len)));
    assert_eq!(last.quads, 5000);
    assert_eq!(last.message(), "done · 5.0k quads");

    // The options can serve another load, which starts from zero.
    seen.lock().unwrap().clear();
    store
        .load_with(&[source(triples(5000, 100))], CommitKind::Load, &opts)
        .unwrap();
    phases(&seen);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].fraction, 0.0);
    assert_eq!(seen.last().unwrap().quads, 100);
}

#[test]
fn every_parser_counts_its_input_once() {
    let nt = triples(0, 3000);
    let dir = tempfile::tempdir().unwrap();
    let mut gz = Vec::new();
    let codec = sparkles_core::codec::Codec::Gzip;
    let mut w = codec.writer(&mut gz, None, 1).unwrap();
    std::io::Write::write_all(&mut w, &nt).unwrap();
    w.finish().unwrap();
    for (name, data) in [("a.nt", &nt), ("a.ttl", &nt), ("a.nt.gz", &gz)] {
        let path = dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        for mode in [ParseMode::Auto, ParseMode::Streaming, ParseMode::Buffered] {
            for bulk in [true, false] {
                let mut src = Source::from_path(&path, None).unwrap();
                src.parse_mode = mode;
                let (opts, seen) = observed();
                let store = store(bulk);
                store.load_with(&[src], CommitKind::Load, &opts).unwrap();
                assert_eq!(store.snapshot().len(), 3000);
                phases(&seen);
                let last = seen.lock().unwrap().last().unwrap().clone();
                assert_eq!(last.bytes, data.len() as u64, "{name} {mode:?} {bulk}");
                assert_eq!(last.quads, 3000, "{name} {mode:?} {bulk}");
            }
        }
    }
}

/// Hands out at most three bytes at a time.
struct Trickle(std::io::Cursor<Vec<u8>>);

impl std::io::Read for Trickle {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(3);
        self.0.read(&mut buf[..n])
    }
}

#[test]
fn a_stream_counts_the_bytes_it_was_stored_in() {
    let nt = triples(0, 3000);
    let mut gz = Vec::new();
    let codec = sparkles_core::codec::Codec::Gzip;
    let mut w = codec.writer(&mut gz, None, 1).unwrap();
    std::io::Write::write_all(&mut w, &nt).unwrap();
    w.finish().unwrap();
    assert!(gz.len() < nt.len() / 2);
    for (what, data) in [("plain", &nt), ("gzip", &gz)] {
        for format in [RdfFormat::NTriples, RdfFormat::Turtle] {
            for bulk in [true, false] {
                for replace in [true, false] {
                    let store = store(bulk);
                    // With data in the store, a zero threshold sends every stream to a
                    // rebuild, which first reads ahead to size it.
                    store.load(&[source(triples(5000, 10))]).unwrap();
                    let (opts, seen) = observed();
                    let stream = Trickle(std::io::Cursor::new(data.clone()));
                    let sources = [Source::from_reader(stream, format, None)];
                    if replace {
                        store
                            .replace_with(ReplaceTarget::All, &sources, CommitKind::GspPut, &opts)
                            .unwrap();
                    } else {
                        store.load_with(&sources, CommitKind::Load, &opts).unwrap();
                    }
                    let what = format!("{what} {format:?} bulk={bulk} replace={replace}");
                    phases(&seen);
                    let last = seen.lock().unwrap().last().unwrap().clone();
                    assert_eq!(last.bytes, data.len() as u64, "{what}");
                    assert_eq!((last.quads, last.total_bytes), (3000, None), "{what}");
                }
            }
        }
    }
}

/// A stream that pauses past its middle, for longer than the time between two reports.
struct Pausing {
    data: std::io::Cursor<Vec<u8>>,
    paused: bool,
}

impl std::io::Read for Pausing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.paused && self.data.position() > self.data.get_ref().len() as u64 / 2 {
            self.paused = true;
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        self.data.read(buf)
    }
}

#[test]
fn an_observer_can_ask_a_stream_for_its_codec() {
    // A load into an empty store reads up to 8 MiB of its stream ahead to choose a path.
    let data = triples(0, 100_000);
    assert!((3 << 20..8 << 20).contains(&data.len()));
    // A deadlock leaves the thread behind, and the test fails instead of hanging.
    let (send, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for format in [RdfFormat::NTriples, RdfFormat::Turtle] {
            let store = store(true);
            let stream = Pausing {
                data: std::io::Cursor::new(data.clone()),
                paused: false,
            };
            let sources = Arc::new([Source::from_reader(stream, format, None)]);
            let observed = Arc::downgrade(&sources);
            let ahead = Arc::new(Mutex::new(0));
            let count = ahead.clone();
            let opts = WriteOptions {
                load_progress: Some(LoadObserver::new(move |p| {
                    let codec = observed.upgrade().unwrap()[0].codec();
                    assert!(matches!(codec, Ok(sparkles_core::codec::Codec::None)));
                    // Bytes without quads are read ahead of the parser.
                    if p.bytes > 0 && p.quads == 0 {
                        *count.lock().unwrap() += 1;
                    }
                })),
                ..Default::default()
            };
            store
                .load_with(&sources[..], CommitKind::Load, &opts)
                .unwrap();
            assert!(*ahead.lock().unwrap() > 0, "{format:?}");
        }
        send.send(()).unwrap();
    });
    done.recv_timeout(std::time::Duration::from_secs(120))
        .expect("the observer runs without a lock of its source");
}

#[test]
fn a_transactional_load_only_parses_and_writes() {
    let store = store(false);
    let (opts, seen) = observed();
    // A load into data stays in a transaction below the threshold.
    store.load(&[source(triples(0, 10))]).unwrap();
    store
        .load_with(
            &[source(triples(10, 10)), source(triples(20, 10))],
            CommitKind::Load,
            &opts,
        )
        .unwrap();
    assert_eq!(phases(&seen), TRANSACTION);
    assert_eq!(seen.lock().unwrap().last().unwrap().quads, 20);
}

/// Three sources that differ in size, of which two share a name.
fn three_files() -> [Source; 3] {
    [("a.nt", 0, 3000), ("b.nt", 3000, 10), ("a.nt", 4000, 500)].map(|(name, from, n)| {
        let mut src = source(triples(from, n));
        src.name = name.into();
        src
    })
}

#[test]
fn every_way_of_loading_reports_each_file() {
    let sizes = three_files().map(|s| match s.data {
        sparkles_core::io::SourceData::Bytes(b) => b.len() as u64,
        _ => unreachable!(),
    });
    for bulk in [true, false] {
        for filled in [true, false] {
            for replace in [true, false] {
                let what = format!("bulk={bulk} filled={filled} replace={replace}");
                let store = store(bulk);
                if filled {
                    store.load(&[source(triples(9000, 50))]).unwrap();
                }
                let (opts, seen) = observed();
                let sources = three_files();
                if replace {
                    store
                        .replace_with(ReplaceTarget::All, &sources, CommitKind::GspPut, &opts)
                        .unwrap();
                } else {
                    store.load_with(&sources, CommitKind::Load, &opts).unwrap();
                }
                phases(&seen);
                let seen = seen.lock().unwrap();
                assert!(
                    seen[0]
                        .files
                        .iter()
                        .all(|f| f.state == LoadFileState::Pending)
                );
                for p in seen.iter() {
                    let names: Vec<_> = p.files.iter().map(|f| &*f.name).collect();
                    assert_eq!(names, ["a.nt", "b.nt", "a.nt"], "{what}");
                    if p.phase > LoadPhase::Parsing {
                        assert_eq!(p.count_files(LoadFileState::Done), 3, "{what}");
                    }
                }
                let last = &seen.last().unwrap().files;
                assert_eq!([0, 1, 2].map(|i| last[i].quads), [3000, 10, 500], "{what}");
                assert_eq!([0, 1, 2].map(|i| last[i].bytes), sizes, "{what}");
                assert_eq!([0, 1, 2].map(|i| last[i].total_bytes), sizes.map(Some));
                assert!(last.iter().all(|f| f.estimated_remaining.is_none()));
            }
        }
    }
}

#[test]
fn a_file_that_fails_is_named_by_the_last_report() {
    for bulk in [true, false] {
        let mut sources = three_files();
        sources[1].data = sparkles_core::io::SourceData::Bytes(b"<urn:s> <urn:p> .\n".to_vec());
        let (opts, seen) = observed();
        store(bulk)
            .load_with(&sources, CommitKind::Load, &opts)
            .unwrap_err();
        let seen = seen.lock().unwrap();
        let last = seen.last().unwrap();
        assert_ne!(last.phase, LoadPhase::Done);
        assert_eq!(last.files[1].state, LoadFileState::Failed, "bulk={bulk}");
        assert_eq!(last.count_files(LoadFileState::Failed), 1);
    }
}

/// Hands out `data` and then fails, or stops the load through `cancel` and goes on.
struct Broken {
    data: std::io::Cursor<Vec<u8>>,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl std::io::Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // Small steps, so that the load checks its controls again before the end.
        let n = buf.len().min(4096);
        let n = self.data.read(&mut buf[..n])?;
        if let Some(cancel) = &self.cancel {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        } else if n == 0 {
            return Err(std::io::Error::other("the connection was lost"));
        }
        Ok(n)
    }
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut gz = Vec::new();
    let mut w = sparkles_core::codec::Codec::Gzip
        .writer(&mut gz, None, 1)
        .unwrap();
    std::io::Write::write_all(&mut w, data).unwrap();
    w.finish().unwrap();
    gz
}

/// Load or replace with a good file and then `stream`, and give the error and the reports.
fn load_stream(
    stream: impl std::io::Read + Send + 'static,
    bulk: bool,
    replace: bool,
    opts: &WriteOptions,
) -> Error {
    let mut bad = Source::from_reader(stream, RdfFormat::NTriples, None);
    bad.name = "bad.nt".into();
    let mut good = source(triples(0, 10));
    good.name = "good.nt".into();
    let sources = [good, bad];
    let store = store(bulk);
    let result = if replace {
        store
            .replace_with(ReplaceTarget::All, &sources, CommitKind::GspPut, opts)
            .map(|_| ())
    } else {
        store
            .load_with(&sources, CommitKind::Load, opts)
            .map(|_| ())
    };
    assert!(store.snapshot().is_empty());
    result.unwrap_err()
}

#[test]
fn a_stream_that_fails_before_it_is_parsed_is_named_by_the_last_report() {
    let nt = triples(100, 3000);
    let mut corrupt = gzip(&nt);
    corrupt.truncate(12);
    corrupt.extend_from_slice(&[0xff; 64]);
    for (what, data) in [
        // before the bytes that tell the codec
        ("start", Vec::new()),
        // while the stream is parsed, since a mixed load probes no size
        ("plain", nt.clone()),
        ("gzip", gzip(&nt)[..200].to_vec()),
        ("corrupt gzip", corrupt),
    ] {
        for bulk in [true, false] {
            for replace in [true, false] {
                let what = format!("{what} bulk={bulk} replace={replace}");
                let (opts, seen) = observed();
                let stream = Broken {
                    data: std::io::Cursor::new(data.clone()),
                    cancel: None,
                };
                load_stream(stream, bulk, replace, &opts);
                let seen = seen.lock().unwrap();
                let last = seen.last().unwrap();
                assert_ne!(last.phase, LoadPhase::Done, "{what}");
                assert_eq!(last.files[1].state, LoadFileState::Failed, "{what}");
                assert_eq!(last.count_files(LoadFileState::Failed), 1, "{what}");
            }
        }
    }
}

/// Two streams, whose size a load probes before it parses either of them. The second one
/// holds `data` and then fails, or stops the load through `cancel`.
fn probe_streams(
    data: &[u8],
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    replace: bool,
    opts: &WriteOptions,
) -> Error {
    let good = std::io::Cursor::new(triples(0, 10));
    let bad = Broken {
        data: std::io::Cursor::new(data.to_vec()),
        cancel,
    };
    let sources = [
        Source::from_reader(good, RdfFormat::NTriples, None),
        Source::from_reader(bad, RdfFormat::NTriples, None),
    ];
    // A load into an empty store always probes streams. A replace does so when the
    // threshold is neither zero nor too large to count in bytes.
    let store = Store::in_memory(StoreOptions {
        bulk_threshold: 1_000_000,
        ..Default::default()
    });
    if replace {
        store
            .replace_with(ReplaceTarget::All, &sources, CommitKind::GspPut, opts)
            .unwrap_err()
    } else {
        store
            .load_with(&sources, CommitKind::Load, opts)
            .unwrap_err()
    }
}

#[test]
fn a_stream_that_fails_while_its_size_is_probed_is_named() {
    let nt = triples(100, 3000);
    for (what, data) in [("plain", nt.clone()), ("gzip", gzip(&nt)[..200].to_vec())] {
        for replace in [true, false] {
            let what = format!("{what} replace={replace}");
            let (opts, seen) = observed();
            // The codec is known before the stream fails.
            assert!(data.len() > sparkles_core::codec::Codec::MAGIC_LEN);
            let e = probe_streams(&data, None, replace, &opts);
            assert!(e.to_string().contains("connection was lost"), "{what}: {e}");
            let seen = seen.lock().unwrap();
            let states = |p: &LoadProgress| [p.files[0].state, p.files[1].state];
            // The good stream comes first, so it would be done if the parsing had begun.
            assert_eq!(
                states(seen.last().unwrap()),
                [LoadFileState::Pending, LoadFileState::Failed],
                "{what}"
            );
            for p in seen.iter() {
                assert_eq!(p.count_files(LoadFileState::Parsing), 0, "{what}");
                assert_eq!(p.quads, 0, "{what}");
            }
        }
    }
}

#[test]
fn a_load_stopped_while_a_size_is_probed_blames_no_stream() {
    let nt = triples(100, 3000);
    for data in [nt.clone(), gzip(&nt)] {
        for replace in [true, false] {
            let (mut opts, seen) = observed();
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            opts.cancel = Some(cancel.clone());
            let e = probe_streams(&data, Some(cancel), replace, &opts);
            assert!(matches!(e, Error::Cancelled), "{e}");
            for p in seen.lock().unwrap().iter() {
                assert_eq!(p.count_files(LoadFileState::Pending), 2);
            }
        }
    }
}

#[test]
fn a_stopped_load_blames_no_stream() {
    let nt = triples(100, 3000);
    for data in [nt.clone(), gzip(&nt)] {
        for bulk in [true, false] {
            for replace in [true, false] {
                let none_failed = |seen: &Seen| {
                    let seen = seen.lock().unwrap();
                    seen.iter()
                        .all(|p| p.count_files(LoadFileState::Failed) == 0)
                };
                let (mut opts, seen) = observed();
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                opts.cancel = Some(cancel.clone());
                let stream = Broken {
                    data: std::io::Cursor::new(data.clone()),
                    cancel: Some(cancel),
                };
                let e = load_stream(stream, bulk, replace, &opts);
                assert!(matches!(e, Error::Cancelled), "{e}");
                assert!(none_failed(&seen));

                let (mut opts, seen) = observed();
                let wait = std::time::Duration::from_millis(100);
                opts.deadline = Some(std::time::Instant::now() + wait);
                let e = load_stream(Slow(data.clone()), bulk, replace, &opts);
                assert!(matches!(e, Error::Timeout), "{e}");
                assert!(none_failed(&seen));
            }
        }
    }
}

/// Repeats its data, at most four bytes every 20 ms.
struct Slow(Vec<u8>);

impl std::io::Read for Slow {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        std::thread::sleep(std::time::Duration::from_millis(20));
        let n = buf.len().min(4);
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0.rotate_left(n);
        Ok(n)
    }
}

#[test]
fn a_replace_reports_like_a_load() {
    for bulk in [true, false] {
        let store = store(bulk);
        store.load(&[source(triples(0, 1000))]).unwrap();
        let (opts, seen) = observed();
        store
            .replace_with(
                ReplaceTarget::All,
                &[source(triples(0, 500))],
                CommitKind::GspPut,
                &opts,
            )
            .unwrap();
        assert_eq!(store.snapshot().len(), 500);
        let expected: &[_] = if bulk { &BULK } else { &TRANSACTION };
        assert_eq!(phases(&seen), expected);
        assert_eq!(seen.lock().unwrap().last().unwrap().quads, 500);
    }
}

#[test]
fn an_empty_input_ends_at_one() {
    for bulk in [true, false] {
        let (opts, seen) = observed();
        store(bulk)
            .load_with(&[source(Vec::new())], CommitKind::Load, &opts)
            .unwrap();
        phases(&seen);
        let last = seen.lock().unwrap().last().unwrap().clone();
        assert_eq!((last.bytes, last.total_bytes, last.quads), (0, Some(0), 0));
        assert_eq!(last.message(), "done");
    }
}

#[test]
fn a_stream_has_no_fraction_while_it_is_parsed() {
    let (opts, seen) = observed();
    // A stream below 8 MiB is loaded in a transaction.
    let src = Source::from_reader(
        std::io::Cursor::new(triples(0, 300_000)),
        RdfFormat::NTriples,
        None,
    );
    store(true)
        .load_with(&[src], CommitKind::Load, &opts)
        .unwrap();
    assert_eq!(phases(&seen), BULK);
    for p in seen.lock().unwrap().iter() {
        assert_eq!(p.total_bytes, None);
        assert_eq!(p.estimated_remaining_ms(), None);
        if p.phase == LoadPhase::Parsing {
            assert_eq!(p.fraction, 0.0);
        }
    }
}

#[test]
fn a_mapped_load_reports_without_a_size() {
    let (opts, seen) = observed();
    store(true)
        .load_mapped_with(None, &opts, |emit| {
            for i in 0..3000 {
                emit(oxrdf::Quad::new(
                    oxrdf::NamedNode::new_unchecked(format!("urn:s{i}")),
                    oxrdf::NamedNode::new_unchecked("urn:p"),
                    oxrdf::Literal::from(i),
                    oxrdf::GraphName::DefaultGraph,
                ))?;
            }
            Ok(())
        })
        .unwrap();
    phases(&seen);
    let last = seen.lock().unwrap().last().unwrap().clone();
    assert_eq!((last.quads, last.total_bytes), (3000, None));
    assert!(last.files.is_empty());
}

#[test]
fn a_failed_load_never_reports_the_end() {
    for bulk in [true, false] {
        let (opts, seen) = observed();
        let mut data = triples(0, 1000);
        data.extend_from_slice(b"<urn:s> <urn:p> .\n");
        store(bulk)
            .load_with(&[source(data)], CommitKind::Load, &opts)
            .unwrap_err();
        let seen = seen.lock().unwrap();
        assert!(!seen.is_empty());
        assert!(seen.iter().all(|p| p.phase != LoadPhase::Done));
        assert!(seen.iter().all(|p| p.fraction < 1.0));
    }
}

#[test]
fn a_control_cancels_a_load_from_its_own_progress() {
    let store = store(true);
    let mut ctl = Control::none();
    let cancel = ctl.cancel.clone();
    let messages = Arc::new(Mutex::new(Vec::new()));
    let to = messages.clone();
    ctl.progress = Progress::new(move |fraction, message: &str| {
        to.lock().unwrap().push((fraction, message.to_owned()));
        if message.starts_with("indexing") {
            cancel.cancel();
        }
    });
    let load = |ctl: &Control| -> Result<_> {
        store.load_with_control(
            &[source(triples(0, 5000))],
            CommitKind::Load,
            &Default::default(),
            ctl,
        )
    };
    assert!(matches!(load(&ctl), Err(Error::Cancelled)));
    assert!(store.snapshot().is_empty());
    let messages = messages.lock().unwrap();
    assert_eq!(messages[0], (0.0, "parsing".to_owned()));
    assert!(messages.last().unwrap().1.starts_with("indexing"));

    let late = Control {
        deadline: Some(std::time::Instant::now()),
        ..Control::none()
    };
    assert!(matches!(load(&late), Err(Error::Timeout)));
    assert!(load(&Control::none()).unwrap().committed);
}
