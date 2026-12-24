//! Durability of acknowledged commits under lost writes and failed synchronizations, with
//! and without group commit (spec X09 sections 4.3 and 10).
//!
//! Process exit leaves written pages in the page cache, so it cannot show a lost write.
//! These tests run a writer process under `tests/support/iofault.c`, an `LD_PRELOAD` shim
//! that records every write, truncation and synchronization of the store's files in the
//! order the process issued them, and that can fail chosen calls with `EIO`. Two kinds of
//! test use it.
//!
//!  * `crash_images_keep_every_acknowledged_commit_*` replay the log to the files as a power
//!    loss after any call would have left them. A write that no synchronization covered yet
//!    may be lost, kept, or kept in part (any subset of its 4 KiB pages), and a
//!    synchronization or a write-through (`O_DSYNC`) write that had not returned may have
//!    covered nothing. Every image must open, hold a prefix of the commits that includes
//!    every commit acknowledged before the crash, pass `sparkles check`, and take a new
//!    write at the next sequence number. The shim also records the creation, renaming and
//!    unlinking of files. Such an operation is durable once a synchronization of its
//!    directory has returned, and of those that are not, an image keeps a prefix, as a
//!    file system that journals its metadata in order would. Every commit carries a
//!    message, and besides evenly spaced crash points the images are taken after each
//!    write to `annotations.bin` and after each log write that returns while an annotation
//!    write is in flight, so that a crash between a fence's annotation write and its log
//!    write is checked.
//!    `crash_images_of_a_dataset_with_full_text_search_*` runs the same images on a dataset
//!    with full-text search, whose index replaces its metadata file by a rename, and checks
//!    that the index never names a commit above the recovered log and that its results
//!    match the recovered data (X09 section 17.8). A separate background-checkpoint
//!    case requires acknowledged publication during actual text-file synchronization;
//!    a bounded fixture handshake starts a designated transaction after sync entry.
//!  * `failed_synchronizations_*` fail one call and check that every commit that was not
//!    acknowledged fails, that nothing past the last acknowledged commit is published, and
//!    that the store reopens to a prefix that holds every acknowledged commit.
//!
//! The model of directory operations has limits, so it covers the reorderings that the
//! store's own files meet, not every one a file system allows. The shim records a file's
//! creation after its `open` returns, and decides that a file is new by a check before
//! the open, so a concurrent first write to the new file can be logged before its
//! creation. A lost move redirects later writes under the destination back to the
//! source. Hard links share data and sync coverage. Writes after unlink can
//! still be logged under a deleted name. Pending directory operations survive as
//! an in-order prefix, as in the metadata journals of ext4 and XFS.
//!
//! `SPARKLES_POWER_LOSS_POINTS` sets the number of crash points per configuration (default
//! 60) and `SPARKLES_POWER_LOSS_SEED` the seed of the random choices. Setting
//! `SPARKLES_POWER_LOSS_KEEP` retains successful image runs and their raw I/O logs
//! under the test target directory for inspection; failed runs are always retained.
#![cfg(target_os = "linux")]

use oxrdf::{GraphName, Literal, NamedNode, Quad};
use sparkles_core::check::{CheckOptions, Status, check};
use sparkles_core::commit::CommitKind;
use sparkles_core::store::{Store, StoreOptions};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

const CHILD: &str = "SPARKLES_PL_CHILD";
const BACKGROUND: &str = "SPARKLES_PL_BACKGROUND_TEXT";

fn work_root() -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join("power-loss");
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn shim() -> &'static Path {
    static SHIM: OnceLock<PathBuf> = OnceLock::new();
    SHIM.get_or_init(|| {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/iofault.c");
        let src_bytes = std::fs::read(&src).expect("the I/O fault shim source exists");
        let hash = fnv1a64(&src_bytes);
        let root = work_root();
        let out = root.join(format!("libiofault-{hash:016x}.so"));
        if out.exists() {
            return out;
        }
        let tmp = root.join(format!(
            "libiofault-{hash:016x}-{}.tmp.so",
            std::process::id()
        ));
        let status = Command::new("cc")
            .args(["-shared", "-fPIC", "-O1", "-o"])
            .arg(&tmp)
            .arg(&src)
            .arg("-ldl")
            .status()
            .expect("a C compiler (cc) builds the I/O fault shim");
        assert!(status.success(), "the I/O fault shim did not build");
        if let Err(err) = std::fs::rename(&tmp, &out) {
            let _ = std::fs::remove_file(&tmp);
            assert!(out.exists(), "publishing the I/O fault shim failed: {err}");
        }
        out
    })
}

fn subject(t: u32, k: u32) -> String {
    format!("urn:s-{t}-{k}")
}

fn quad(t: u32, k: u32) -> Quad {
    Quad::new(
        NamedNode::new(subject(t, k)).unwrap(),
        NamedNode::new("urn:p").unwrap(),
        Literal::new_simple_literal(format!("value {t} {k}")),
        GraphName::DefaultGraph,
    )
}

fn message(t: u32, k: u32) -> String {
    format!("commit {t} {k}")
}

/// Whether `s` holds the commit that thread `t` made as its `k`th.
fn holds(s: &Store, t: u32, k: u32) -> bool {
    let snap = s.snapshot();
    let q = quad(t, k);
    let (Some(a), Some(b), Some(c)) = (
        snap.lookup_iri(&subject(t, k)),
        snap.lookup_iri("urn:p"),
        snap.lookup_term(&q.object),
    ) else {
        return false;
    };
    snap.contains(&[a, b, c, sparkles_core::id::Id::DEFAULT_GRAPH])
        .unwrap()
}

fn base_commit(s: &Store, n: u32) {
    for k in 0..n {
        let mut t = s.write_as(CommitKind::Update);
        let ids = t.encode_quad(&quad(0, k), &mut Default::default()).unwrap();
        assert!(t.insert(ids).unwrap());
        t.commit().unwrap();
    }
}

#[derive(Clone, Copy)]
struct Config {
    group: bool,
    direct: bool,
    threads: u32,
    commits: u32,
}

impl Config {
    fn options(&self) -> StoreOptions {
        StoreOptions {
            group_commit: self.group,
            wal_direct_writes: self.direct,
            ..Default::default()
        }
    }
}

/// Publish one transaction and record its receipt for replay against every crash image.
fn child_commit(
    s: &Store,
    ack: &Mutex<std::fs::File>,
    out: &Mutex<Vec<String>>,
    begin: Option<&Mutex<std::fs::File>>,
    t: u32,
    k: u32,
) -> bool {
    if let Some(begin) = begin {
        let mut rec = [0u8; 8];
        rec[..4].copy_from_slice(&t.to_le_bytes());
        rec[4..].copy_from_slice(&k.to_le_bytes());
        begin.lock().unwrap().write_all(&rec).unwrap();
    }
    // every commit has a message, so the annotation of each acknowledged
    // commit is checked after the crash
    let mut w = s.write_with(
        CommitKind::Update,
        sparkles_core::guard::WriteOptions {
            message: Some(message(t, k).into()),
            ..Default::default()
        },
    );
    // a transaction that begins on a poisoned store may already fail here
    let staged = w
        .encode_quad(&quad(t, k), &mut Default::default())
        .and_then(|ids| w.insert(ids));
    match staged.and_then(|_| w.commit()) {
        Ok(r) => {
            let mut rec = [0u8; 16];
            rec[..8].copy_from_slice(&r.commit.seq.to_le_bytes());
            rec[8..12].copy_from_slice(&t.to_le_bytes());
            rec[12..].copy_from_slice(&k.to_le_bytes());
            ack.lock().unwrap().write_all(&rec).unwrap();
            out.lock()
                .unwrap()
                .push(format!("ok {t} {k} {}", r.commit.seq));
        }
        Err(e) => {
            out.lock().unwrap().push(format!("err {t} {k} {e}"));
            return false;
        }
    }
    true
}

/// The writer process: `threads` threads make `commits` commits each. A thread writes an
/// acknowledgement record to the ack file after each receipt, and stops at the first
/// error. Prints one line per commit (`ok THREAD K SEQ` or `err THREAD K MESSAGE`) and the
/// published head at the end.
#[test]
fn child_writer() {
    let Ok(spec) = std::env::var(CHILD) else {
        return;
    };
    let f: Vec<&str> = spec.split(',').collect();
    assert_eq!(f.len(), 4, "group, WAL direct, threads, commits");
    let cfg = Config {
        group: f[0] == "1",
        direct: f[1] == "1",
        threads: f[2].parse().unwrap(),
        commits: f[3].parse().unwrap(),
    };
    let db = PathBuf::from(std::env::var("SPARKLES_PL_DB").unwrap());
    let ack = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(std::env::var("SPARKLES_PL_ACK").unwrap())
        .unwrap();
    let ack = Arc::new(Mutex::new(ack));
    let s = Arc::new(Store::open(&db, cfg.options()).unwrap());
    let background = cfg!(feature = "text") && std::env::var_os(BACKGROUND).is_some();
    // This trace event precedes write_with, so a matching receipt inside the same
    // sync interval proves a fresh transaction could publish during checkpoint I/O.
    let begin = background.then(|| {
        Arc::new(Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(
                    PathBuf::from(std::env::var("SPARKLES_PL_ACK").unwrap())
                        .with_file_name("begin.log"),
                )
                .unwrap(),
        ))
    });
    // faults count the calls after the store has opened
    if let Ok(arm) = std::env::var("SPARKLES_IO_ARM") {
        std::fs::write(arm, b"armed").unwrap();
    }
    // The fixed workload exercises concurrent publication during sync. A separate
    // bounded phase below forces the raced passes and a locked marker removal. Stop
    // merges and the timer so only the fixture drives that phase.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    if background {
        // the index opens in the background, and a writer replaced later would merge
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while s.text_status().is_none_or(|st| st.state != "ready") {
            assert!(
                std::time::Instant::now() < until,
                "the full-text index never opened"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        s.stop_text_merges_for_test();
        s.set_text_ticks(false);
        // Drain an already admitted tick before starting any fixture transactions,
        // so it cannot later clear the seed work of the forced checkpoint phase.
        s.set_text_checkpoint_hook_for_test(None);
    }
    let out = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut hs = Vec::new();
    for t in 1..=cfg.threads {
        let (s, ack, out, begin) = (s.clone(), ack.clone(), out.clone(), begin.clone());
        hs.push(std::thread::spawn(move || {
            for k in 0..cfg.commits {
                let designated = background && t == 1 && k == 0;
                if designated {
                    let entered = PathBuf::from(std::env::var("SPARKLES_IO_SYNC_ENTERED").unwrap());
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while !entered.is_file() {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "no armed text-file sync entered"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                if !child_commit(&s, &ack, &out, begin.as_deref(), t, k) {
                    return;
                }
                if designated {
                    std::fs::write(std::env::var("SPARKLES_IO_SYNC_RELEASE").unwrap(), b"1")
                        .unwrap();
                    out.lock()
                        .unwrap()
                        .push("background-gate-released 1 0".into());
                }
            }
        }));
    }
    // A side thread drives checkpointing without waiting for the one-second tick.
    // Background mode uses the actual unlocked tick and never calls the explicit
    // checkpoint. The other mode also checkpoints at each group fence before its
    // synchronization, when an index applied before its fence would name commits
    // that a crash can still lose. Both modes check against the recovered log.
    #[cfg(all(feature = "text", feature = "failpoints"))]
    if s.text_enabled() && !background {
        s.set_failpoint(
            "group-sealed",
            Some(Arc::new(|s: &Store| {
                let _ = s.checkpoint_text();
            })),
        );
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(feature = "text")]
    let checkpoints = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    #[cfg(feature = "text")]
    let checkpointer = s.text_enabled().then(|| {
        let (s, done) = (s.clone(), done.clone());
        #[cfg(feature = "failpoints")]
        let checkpoints = checkpoints.clone();
        std::thread::spawn(move || {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if background {
                    #[cfg(feature = "failpoints")]
                    if s.checkpoint_text_background_for_test() {
                        checkpoints.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    #[cfg(not(feature = "failpoints"))]
                    panic!("the background crash fixture needs failpoints");
                } else if s.checkpoint_text().is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        })
    });
    // In background mode a reader searches the index throughout, as the server's readers
    // do. Each search seals the open batch and commits it to the index's files, so
    // commits race the unlocked checkpoint passes, and the tick follows a run of raced
    // passes with a second pass that holds the live writer lock and synchronizes only
    // what the first pass left.
    #[cfg(feature = "text")]
    let reader = background.then(|| {
        let (s, done) = (s.clone(), done.clone());
        std::thread::spawn(move || {
            let q = "PREFIX text:<http://jena.apache.org/text#> \
                     SELECT (COUNT(*) AS ?n) { ?s text:query \"value\" }";
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                if sparkles_core::sparql::query(s.snapshot(), q, &Default::default()).is_err() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        })
    });
    for h in hs {
        h.join().unwrap();
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "text")]
    if let Some(c) = checkpointer {
        c.join().unwrap();
    }
    #[cfg(feature = "text")]
    if let Some(r) = reader {
        r.join().unwrap();
    }
    #[cfg(all(feature = "text", feature = "failpoints"))]
    if background {
        use std::sync::atomic::{AtomicU32, Ordering};
        let query = || {
            sparkles_core::sparql::query(
                s.snapshot(),
                "PREFIX text:<http://jena.apache.org/text#> \
                 SELECT (COUNT(*) AS ?n) { ?s text:query \"value\" }",
                &Default::default(),
            )
            .unwrap();
        };
        // No writer or reader remains. A search commits the last queued additions,
        // and a quiescent background pass clears any earlier raced-pass count.
        query();
        if s.checkpoint_text_background_for_test() {
            checkpoints.fetch_add(1, Ordering::Relaxed);
        }
        let before = s.text_background_checkpoints_for_test();
        let t = cfg.threads + 1;
        assert!(child_commit(&s, &ack, &out, begin.as_deref(), t, 0));
        query();
        let next = Arc::new(AtomicU32::new(1));
        let (hook_store, hook_ack, hook_out, hook_begin, hook_next) = (
            s.clone(),
            ack.clone(),
            out.clone(),
            begin.clone(),
            next.clone(),
        );
        s.set_text_checkpoint_hook_for_test(Some(Arc::new(move || {
            let k = hook_next.fetch_add(1, Ordering::Relaxed);
            assert!(child_commit(
                &hook_store,
                &hook_ack,
                &hook_out,
                hook_begin.as_deref(),
                t,
                k,
            ));
            // add_document queues work on a Tantivy thread. Searching commits it
            // before returning, so no queued worker can race the later locked pass.
            sparkles_core::sparql::query(
                hook_store.snapshot(),
                "PREFIX text:<http://jena.apache.org/text#> \
                 SELECT (COUNT(*) AS ?n) { ?s text:query \"value\" }",
                &Default::default(),
            )
            .unwrap();
        })));
        for _ in 0..4 {
            assert!(s.checkpoint_text_background_for_test());
            checkpoints.fetch_add(1, Ordering::Relaxed);
        }
        s.set_text_checkpoint_hook_for_test(None);
        let after = s.text_background_checkpoints_for_test();
        assert_eq!(after[0] - before[0], 1, "one actual locked pass must run");
        assert_eq!(
            after[1] - before[1],
            1,
            "the locked pass must clear the marker"
        );
        assert_eq!(
            next.load(Ordering::Relaxed),
            9,
            "four raced ticks and four catch-up passes"
        );
        std::fs::write(
            PathBuf::from(std::env::var("SPARKLES_PL_ACK").unwrap())
                .with_file_name("locked-cleared"),
            b"1",
        )
        .unwrap();
        println!("LINE background-forced 8 1");
    }
    #[cfg(feature = "text")]
    if background {
        println!(
            "LINE background-checkpoints {}",
            checkpoints.load(std::sync::atomic::Ordering::Relaxed)
        );
        #[cfg(feature = "failpoints")]
        {
            let [locked, locked_cleared, cleared] = s.text_background_checkpoints_for_test();
            println!("LINE background-locked {locked} {locked_cleared} {cleared}");
        }
    }
    for l in out.lock().unwrap().iter() {
        println!("LINE {l}");
    }
    println!("LINE head {}", s.snapshot().commit);
    // an error poisons the store; it must also refuse a later write
    let mut w = s.write_as(CommitKind::Update);
    let after = w
        .encode_quad(&quad(99, 99), &mut Default::default())
        .and_then(|ids| w.insert(ids))
        .is_ok()
        && w.commit().is_ok();
    println!("LINE after {after}");
    // leave without closing: nothing is trimmed or synced on the way out
    std::process::exit(0);
}

struct Run {
    root: PathBuf,
    lines: Vec<String>,
}

impl Run {
    fn db(&self) -> PathBuf {
        self.root.join("db")
    }
    fn log(&self) -> PathBuf {
        self.root.join("io.log")
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let (a, b) = (e.path(), to.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_dir(&a, &b);
        } else {
            std::fs::copy(&a, &b).unwrap();
        }
    }
}

/// Prepare a store of `base` commits, copy it to `base-db`, and run the writer on the
/// original under the shim, recording its I/O when `record` is set and failing the calls
/// named by `fault`.
fn run_writer(
    name: &str,
    cfg: Config,
    base: u32,
    record: bool,
    fault: &str,
    text: bool,
    background: bool,
) -> Run {
    let root = work_root().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("ack")).unwrap();
    let db = root.join("db");
    {
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        base_commit(&s, base);
        // the writer opens the full-text index from its checkpoint and maintains it
        if text {
            #[cfg(feature = "text")]
            s.enable_text(Default::default()).unwrap();
        }
    }
    copy_dir(&db, &root.join("base-db"));
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "child_writer", "--nocapture"])
        .env(
            CHILD,
            format!(
                "{},{},{},{}",
                u8::from(cfg.group),
                u8::from(cfg.direct),
                cfg.threads,
                cfg.commits,
            ),
        )
        .env("SPARKLES_PL_DB", &db)
        .env("SPARKLES_PL_ACK", root.join("ack/ack.log"))
        .env("SPARKLES_IO_ROOT", &root)
        .env("SPARKLES_IO_ARM", root.join("armed"))
        .env("LD_PRELOAD", shim())
        .env_remove(BACKGROUND)
        .env_remove("SPARKLES_IO_DELAY_US")
        .env_remove("SPARKLES_IO_SYNC_ENTERED")
        .env_remove("SPARKLES_IO_SYNC_RELEASE")
        .env_remove("SPARKLES_IO_HOLD_ANN_UNTIL_WAL");
    if record {
        cmd.env("SPARKLES_IO_LOG", root.join("io.log"));
        if cfg.threads == 1 && !text && fault.is_empty() {
            cmd.env("SPARKLES_IO_HOLD_ANN_UNTIL_WAL", "1");
        }
    }
    if background {
        assert!(text && record && fault.is_empty());
        // The first armed text-file sync waits for writer1's first receipt. That
        // transaction starts after sync entry, so a delayed earlier receipt cannot
        // satisfy the overlap oracle. Both sides have finite timeouts.
        cmd.env(BACKGROUND, "1")
            .env(
                "SPARKLES_IO_SYNC_ENTERED",
                root.join("ack/text-sync-entered"),
            )
            .env(
                "SPARKLES_IO_SYNC_RELEASE",
                root.join("ack/text-sync-release"),
            );
    }
    if !fault.is_empty() {
        cmd.env("SPARKLES_IO_FAULT", fault);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "writer failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lines = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("LINE ").map(str::to_string))
        .collect();
    Run { root, lines }
}

// ----------------------------------------------------------------- the I/O log

enum Rec {
    Write {
        path: String,
        off: u64,
        data: Vec<u8>,
        dsync: bool,
    },
    WriteEnd {
        path: String,
        off: u64,
        written: u64,
        failed: bool,
    },
    Trunc {
        path: String,
        len: u64,
    },
    Sync {
        call: u64,
        path: String,
    },
    SyncEnd {
        call: u64,
        failed: bool,
    },
    Link {
        path: String,
        to: String,
    },
    Mkdir {
        path: String,
    },
    Rename {
        path: String,
        to: String,
    },
    Unlink {
        path: String,
    },
    Create {
        path: String,
    },
}

/// Parse the shim's log. The writer leaves by `exit` while the store's own threads still
/// run, so the last record can be cut short when the process exits. The shim writes
/// each record in one critical section, so only the last one can be incomplete, and
/// it is dropped. The shim logs a
/// write or a `ftruncate` before its call, which then never ran. It logs the end of a
/// call and a directory operation after the call, and since no record follows, no
/// synchronization that returned covers what the cut record describes. Dropping it gives
/// an image the model already allows, one in which the crash lost that operation.
fn parse_log(buf: &[u8]) -> Vec<Rec> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 4 <= buf.len() {
        let (kind, flag) = (buf[p], buf[p + 1]);
        let pl = u16::from_le_bytes([buf[p + 2], buf[p + 3]]) as usize;
        let hdr = 4 + pl + 16;
        if p + hdr > buf.len() {
            break;
        }
        let path = String::from_utf8_lossy(&buf[p + 4..p + 4 + pl]).to_string();
        let off = u64::from_le_bytes(buf[p + 4 + pl..p + 12 + pl].try_into().unwrap());
        let len = u64::from_le_bytes(buf[p + 12 + pl..p + 20 + pl].try_into().unwrap());
        let body = if matches!(kind, 1 | 6 | 9) {
            let Ok(body) = usize::try_from(len) else {
                break;
            };
            body
        } else {
            0
        };
        if body > buf.len() - p - hdr {
            break;
        }
        p += hdr;
        out.push(match kind {
            1 => {
                let data = buf[p..p + len as usize].to_vec();
                p += len as usize;
                Rec::Write {
                    path,
                    off,
                    data,
                    dsync: flag == 1,
                }
            }
            2 => Rec::WriteEnd {
                path,
                off,
                written: len,
                failed: flag == 1,
            },
            3 => Rec::Trunc { path, len },
            4 => Rec::Sync { path, call: off },
            5 => Rec::SyncEnd {
                call: off,
                failed: flag == 1,
            },
            6 | 9 => {
                let to = String::from_utf8_lossy(&buf[p..p + len as usize]).to_string();
                p += len as usize;
                if kind == 9 {
                    Rec::Link { path, to }
                } else {
                    Rec::Rename { path, to }
                }
            }
            7 => Rec::Unlink { path },
            8 => Rec::Create { path },
            10 => Rec::Mkdir { path },
            k => panic!("unknown record kind {k}"),
        });
    }
    out
}

/// Even if scheduling never groups two writers, exercise the same positioned
/// vector call as a multi-commit prefix, including fault numbering and offsets.
#[test]
fn shim_records_and_fails_positioned_vectors() {
    const VECTOR: &str = "SPARKLES_PL_VECTOR";
    if let Some(path) = std::env::var_os(VECTOR) {
        let file = std::fs::File::create(path).unwrap();
        let frames = [std::io::IoSlice::new(b"abc"), std::io::IoSlice::new(b"de")];
        assert_eq!(rustix::io::pwritev(&file, &frames, 7).unwrap(), 5);
        assert_eq!(
            rustix::io::pwritev(&file, &frames, 12),
            Err(rustix::io::Errno::IO)
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let wal = root.path().join("wal.log");
    let log = root.path().join("io.log");
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "shim_records_and_fails_positioned_vectors"])
        .env(VECTOR, &wal)
        .env("LD_PRELOAD", shim())
        .env("SPARKLES_IO_ROOT", root.path())
        .env("SPARKLES_IO_LOG", &log)
        .env("SPARKLES_IO_FAULT", "pwrite:wal.log:2")
        .env_remove("SPARKLES_IO_ARM")
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(&std::fs::read(wal).unwrap()[7..], b"abcde");
    let records = parse_log(&std::fs::read(log).unwrap());
    assert!(matches!(
        records.as_slice(),
        [.., Rec::Write { off: 7, data, .. }, Rec::WriteEnd { off: 7, failed: false, .. },
         Rec::Write { off: 12, data: retry, .. }, Rec::WriteEnd { off: 12, failed: true, .. }]
        if data == b"abcde" && retry == data
    ));
}

/// Force Linux to stop in the second slice. The limit applies only to the
/// child, and the recorder's log stays well below it.
#[test]
fn short_positioned_vectors_replay_only_the_completed_prefix() {
    const CHILD: &str = "SPARKLES_PL_SHORT_VECTOR";
    const LIMIT: u64 = 65536;
    if let Some(db) = std::env::var_os(CHILD) {
        use rustix::process::{Resource, getrlimit, setrlimit};
        use std::os::unix::fs::OpenOptionsExt;
        let mut limit = getrlimit(Resource::Fsize);
        limit.current = Some(LIMIT);
        setrlimit(Resource::Fsize, limit).unwrap();
        for (name, flags) in [("direct", libc::O_DSYNC), ("buffered", 0)] {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(flags)
                .open(Path::new(&db).join(name))
                .unwrap();
            let frames = [std::io::IoSlice::new(b"abc"), std::io::IoSlice::new(b"def")];
            assert_eq!(rustix::io::pwritev(&file, &frames, LIMIT - 4).unwrap(), 4);
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let db = root.path().join("db");
    let out = root.path().join("image");
    let log = root.path().join("io.log");
    std::fs::create_dir(&base).unwrap();
    for name in ["direct", "buffered"] {
        std::fs::write(base.join(name), []).unwrap();
    }
    copy_dir(&base, &db);
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "short_positioned_vectors_replay_only_the_completed_prefix",
        ])
        .env(CHILD, &db)
        .env("LD_PRELOAD", shim())
        .env("SPARKLES_IO_ROOT", root.path())
        .env("SPARKLES_IO_LOG", &log)
        .status()
        .unwrap();
    assert!(status.success());
    let mut model = Model::new();
    for record in parse_log(&std::fs::read(log).unwrap()) {
        model.apply(&record);
    }
    for keep in [false, true] {
        model.image(&base, root.path(), &out, 0, |_, _| keep.then(Vec::new));
        for name in ["direct", "buffered"] {
            let actual = std::fs::read(out.join(name)).unwrap();
            if keep || name == "direct" {
                assert_eq!(actual.len(), LIMIT as usize);
                assert_eq!(&actual[LIMIT as usize - 4..], b"abcd");
            } else {
                assert!(actual.is_empty());
            }
        }
    }
}

/// A log whose last record the writer's exit cut short parses to the records before it,
/// wherever the cut falls.
#[test]
fn a_cut_last_record_is_dropped() {
    fn rec(kind: u8, path: &str, off: u64, len: u64, data: &[u8]) -> Vec<u8> {
        let mut b = vec![kind, 0];
        b.extend((path.len() as u16).to_le_bytes());
        b.extend(path.as_bytes());
        b.extend(off.to_le_bytes());
        b.extend(len.to_le_bytes());
        b.extend(data);
        b
    }
    let mut prefix = rec(4, "/r/db/wal", 0, 0, &[]);
    prefix.extend(rec(5, "/r/db/wal", 0, 0, &[]));
    for kind in 1..=8 {
        let data: &[u8] = match kind {
            1 => &[7; 9000],
            6 => b"/r/db/text/new-segment",
            _ => &[],
        };
        let mut log = prefix.clone();
        log.extend(rec(
            kind,
            "/r/db/text/segment",
            4096,
            data.len() as u64,
            data,
        ));
        for cut in prefix.len()..log.len() {
            let recs = parse_log(&log[..cut]);
            assert_eq!(recs.len(), 2, "record {kind}, cut at {cut}");
            assert!(matches!(recs[1], Rec::SyncEnd { .. }));
        }
        let recs = parse_log(&log);
        assert_eq!(recs.len(), 3, "complete record {kind}");
        if kind == 1 {
            assert!(matches!(&recs[2], Rec::Write { data: parsed, .. } if parsed == data));
        } else if kind == 6 {
            assert!(matches!(&recs[2], Rec::Rename { to, .. } if to.as_bytes() == data));
        }
    }
    let mut log = prefix;
    log.extend(rec(1, "/r/db/text/segment", 0, u64::MAX, &[]));
    assert_eq!(
        parse_log(&log).len(),
        2,
        "an impossible body length is incomplete"
    );
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Pending,
    Durable,
    Dropped,
}

struct Op {
    off: u64,
    /// `None` for a truncation to `off`
    data: Option<Vec<u8>>,
    state: State,
    dsync: bool,
    returned: bool,
}

#[derive(Default)]
struct FileModel {
    ops: Vec<Op>,
}

/// Snapshot taken at sync entry, independent of concurrent calls and renames.
struct SyncCoverage {
    inode: usize,
    writes: Vec<usize>,
    dirs: Vec<usize>,
}

enum DirKind {
    Link(String),
    Mkdir,
    Create,
    Rename(String),
    Unlink,
}

/// A directory operation: durable once a synchronization of its directory that began
/// after it succeeds.
struct DirOp {
    parent: usize,
    kind: DirKind,
    path: String,
    state: State,
}

/// One step of the replay, in the order the process issued it.
enum Ev {
    /// the `n`th operation on a file's data
    Data(String, usize, usize),
    /// the `n`th directory operation
    Dir(usize),
}

/// The files of the store as the writer process left them in the page cache and on the
/// device, rebuilt record by record.
struct Model {
    files: Vec<FileModel>,
    names: BTreeMap<PathBuf, usize>,
    dirs: Vec<DirOp>,
    syncing: BTreeMap<u64, SyncCoverage>,
    events: Vec<Ev>,
}

impl Model {
    fn new() -> Model {
        Model {
            files: Vec::new(),
            names: BTreeMap::new(),
            dirs: Vec::new(),
            syncing: BTreeMap::new(),
            events: Vec::new(),
        }
    }

    fn inode(&mut self, path: &str) -> usize {
        *self.names.entry(path.into()).or_insert_with(|| {
            self.files.push(FileModel::default());
            self.files.len() - 1
        })
    }

    fn push_op(&mut self, path: &str, op: Op) {
        let id = self.inode(path);
        let f = &mut self.files[id];
        f.ops.push(op);
        self.events
            .push(Ev::Data(path.to_string(), id, f.ops.len() - 1));
    }

    fn push_dir(&mut self, kind: DirKind, path: &str) {
        // Sync coverage follows the parent inode across directory moves.
        let destination = match &kind {
            DirKind::Rename(to) | DirKind::Link(to) => to.as_str(),
            _ => path,
        };
        let parent = self.inode(Path::new(destination).parent().unwrap().to_str().unwrap());
        self.dirs.push(DirOp {
            parent,
            kind,
            path: path.to_string(),
            state: State::Pending,
        });
        self.events.push(Ev::Dir(self.dirs.len() - 1));
    }

    fn apply(&mut self, r: &Rec) {
        match r {
            Rec::Write {
                path,
                off,
                data,
                dsync,
            } => self.push_op(
                path,
                Op {
                    off: *off,
                    data: Some(data.clone()),
                    state: State::Pending,
                    dsync: *dsync,
                    returned: false,
                },
            ),
            Rec::WriteEnd {
                path, off, written, ..
            } => {
                let id = self.inode(path);
                let f = &mut self.files[id];
                if let Some(op) = f
                    .ops
                    .iter_mut()
                    .find(|o| !o.returned && o.data.is_some() && o.off == *off)
                {
                    op.returned = true;
                    // A short write completes only its prefix. Older recorders
                    // also set the failure flag on short writes, so the returned
                    // byte count is authoritative for replay.
                    if *written == 0 {
                        op.state = State::Dropped;
                    } else {
                        let data = op.data.as_mut().expect("matched write");
                        assert!(*written <= data.len() as u64);
                        data.truncate(*written as usize);
                        if op.dsync {
                            op.state = State::Durable;
                        }
                    }
                }
            }
            Rec::Trunc { path, len } => self.push_op(
                path,
                Op {
                    off: *len,
                    data: None,
                    state: State::Pending,
                    dsync: false,
                    returned: true,
                },
            ),
            Rec::Sync { path, call } => {
                let inode = self.inode(path);
                let f = &self.files[inode];
                let writes = (0..f.ops.len())
                    .filter(|i| f.ops[*i].returned && f.ops[*i].state == State::Pending)
                    .collect();
                let dirs = (0..self.dirs.len())
                    .filter(|i| {
                        self.dirs[*i].state == State::Pending && self.dirs[*i].parent == inode
                    })
                    .collect();
                assert!(
                    self.syncing
                        .insert(
                            *call,
                            SyncCoverage {
                                inode,
                                writes,
                                dirs
                            }
                        )
                        .is_none()
                );
            }
            Rec::SyncEnd { call, failed } => {
                let covered = self.syncing.remove(call).expect("sync began");
                if !failed {
                    for i in covered.writes {
                        self.files[covered.inode].ops[i].state = State::Durable;
                    }
                    for i in covered.dirs {
                        self.dirs[i].state = State::Durable;
                    }
                }
            }
            Rec::Mkdir { path } => self.push_dir(DirKind::Mkdir, path),
            Rec::Link { path, to } => {
                let id = self.inode(path);
                self.names.insert(to.into(), id);
                self.push_dir(DirKind::Link(to.clone()), path);
            }
            Rec::Rename { path, to } => {
                let moved: Vec<_> = self
                    .names
                    .keys()
                    .filter(|p| p.starts_with(path))
                    .cloned()
                    .collect();
                self.names.retain(|p, _| !p.starts_with(to));
                for p in moved {
                    let id = self.names.remove(&p).unwrap();
                    let suffix = p.strip_prefix(path).unwrap();
                    let dest = if suffix.as_os_str().is_empty() {
                        PathBuf::from(to)
                    } else {
                        Path::new(to).join(suffix)
                    };
                    self.names.insert(dest, id);
                }
                self.push_dir(DirKind::Rename(to.clone()), path);
            }
            Rec::Unlink { path } => {
                self.names.remove(Path::new(path));
                self.push_dir(DirKind::Unlink, path);
            }
            Rec::Create { path } => self.push_dir(DirKind::Create, path),
        }
    }

    /// The number of directory operations not yet durable.
    fn pending_dirs(&self) -> usize {
        self.dirs
            .iter()
            .filter(|d| d.state == State::Pending)
            .count()
    }

    /// The files of the store: the base content, then the durable operations, then the
    /// pending ones that `keep` chooses (or part of them, per 4 KiB page), in the order the
    /// process issued them. Of the directory operations that are not durable, the first
    /// `dir_prefix` survive and the rest are lost, as a file system that journals its
    /// metadata in order keeps a prefix of it. Data written to a file whose creation was
    /// lost is lost with it. Pending page selections are independent per write, a
    /// conservative overapproximation that need not describe a coherent physical page or
    /// sector snapshot.
    fn image(
        &self,
        base: &Path,
        root: &Path,
        out: &Path,
        dir_prefix: usize,
        mut keep: impl FnMut(&str, &Op) -> Option<Vec<bool>>,
    ) {
        let _ = std::fs::remove_dir_all(out);
        copy_dir(base, out);
        let db = root.join("db");
        let rel = |p: &str| -> Option<PathBuf> {
            Path::new(p).strip_prefix(&db).ok().map(Path::to_path_buf)
        };
        // Replay into a private copy so the kernel preserves hard-link identity
        // and moves whole subtrees, including empty directories.
        fn redirect(path: &Path, aliases: &BTreeMap<PathBuf, PathBuf>) -> PathBuf {
            for parent in path.ancestors() {
                if let Some(source) = aliases.get(parent) {
                    return if parent == path {
                        source.clone()
                    } else {
                        source.join(path.strip_prefix(parent).unwrap())
                    };
                }
            }
            path.to_owned()
        }
        let mut pending_dirs = 0usize;
        // names whose rename was lost: the data the process wrote under the new name
        // went to the file that is still under the old one
        let mut alias: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
        // An unsynced scratch name can be lost while the inode survives
        // through a later rename into a synced destination directory. Keep
        // such inodes outside the image until a surviving name reaches them.
        let anonymous = tempfile::tempdir_in(root).unwrap();
        for ev in &self.events {
            match ev {
                Ev::Data(path, id, i) => {
                    let Some(r) = rel(path) else { continue };
                    let op = &self.files[*id].ops[*i];
                    let pages = match op.state {
                        State::Dropped => continue,
                        State::Durable => None,
                        State::Pending => match keep(path, op) {
                            None => continue,
                            some => some,
                        },
                    };
                    let r = redirect(&r, &alias);
                    let file = out.join(&r);
                    if !file.is_file() {
                        continue;
                    }
                    use std::os::unix::fs::FileExt;
                    let file = std::fs::OpenOptions::new().write(true).open(file).unwrap();
                    match &op.data {
                        None => file.set_len(op.off).unwrap(),
                        Some(d) => {
                            let end = op.off as usize + d.len();
                            if file.metadata().unwrap().len() < end as u64 {
                                file.set_len(end as u64).unwrap();
                            }
                            match &pages {
                                None => file.write_all_at(d, op.off).unwrap(),
                                Some(chosen) => {
                                    // chosen[i]: the i'th 4 KiB page the write touches
                                    let first = op.off as usize / 4096;
                                    let n = end.div_ceil(4096) - first;
                                    for i in 0..n {
                                        // an empty list keeps every page
                                        if !chosen.get(i).copied().unwrap_or(chosen.is_empty()) {
                                            continue;
                                        }
                                        let lo = ((first + i) * 4096).max(op.off as usize);
                                        let hi = ((first + i + 1) * 4096).min(end);
                                        file.write_all_at(
                                            &d[lo - op.off as usize..hi - op.off as usize],
                                            lo as u64,
                                        )
                                        .unwrap();
                                    }
                                }
                            }
                        }
                    }
                }
                Ev::Dir(i) => {
                    let d = &self.dirs[*i];
                    let Some(r) = rel(&d.path) else { continue };
                    let kept = match d.state {
                        State::Durable => true,
                        _ => {
                            pending_dirs += 1;
                            pending_dirs <= dir_prefix
                        }
                    };
                    let path = out.join(redirect(&r, &alias));
                    match (&d.kind, kept) {
                        (DirKind::Mkdir | DirKind::Create, _) => {
                            alias.remove(&r);
                            let path = if kept {
                                out.join(redirect(&r, &alias))
                            } else {
                                let hidden = anonymous.path().join(i.to_string());
                                alias.insert(r, hidden.clone());
                                hidden
                            };
                            if path.parent().unwrap().is_dir() && !path.exists() {
                                if matches!(d.kind, DirKind::Mkdir) {
                                    std::fs::create_dir(path).unwrap();
                                } else {
                                    std::fs::File::create(path).unwrap();
                                }
                            }
                        }
                        (DirKind::Unlink, true) => {
                            if path.is_dir() {
                                std::fs::remove_dir_all(path).unwrap();
                            } else if path.exists() {
                                std::fs::remove_file(path).unwrap();
                            }
                        }
                        (DirKind::Unlink, false) => {}
                        (DirKind::Rename(to) | DirKind::Link(to), _) => {
                            let Some(to) = rel(to) else { continue };
                            let src = redirect(&r, &alias);
                            alias.remove(&to);
                            let dest = out.join(redirect(&to, &alias));
                            if !kept || !dest.parent().unwrap().is_dir() {
                                alias.insert(to, src);
                            } else if out.join(&src).exists() {
                                if matches!(d.kind, DirKind::Link(_)) {
                                    std::fs::hard_link(out.join(src), dest).unwrap();
                                } else {
                                    std::fs::rename(out.join(src), dest).unwrap();
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn coin(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

fn env_num(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// The commit the full-text index's metadata names, when it can be read.
#[cfg(feature = "text")]
fn text_payload_seq(db: &Path) -> Option<u64> {
    let meta = std::fs::read(db.join("text/meta.json")).ok()?;
    let meta: serde_json::Value = serde_json::from_slice(&meta).ok()?;
    let payload: serde_json::Value = serde_json::from_str(meta["payload"].as_str()?).ok()?;
    payload["seq"].as_u64()
}

/// Wait for the full-text index of `s` to be ready, then check that a search for the word
/// every value has finds exactly the subjects that hold one.
#[cfg(feature = "text")]
fn check_text(s: &Store, what: &str) {
    use sparkles_core::sparql::query;
    let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let st = s.text_status().expect("full-text search is configured");
        if st.state == "ready" {
            break;
        }
        assert!(
            std::time::Instant::now() < until && st.state == "rebuilding",
            "{what}: the full-text index is {} ({:?})",
            st.state,
            st.message
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let subjects = |q: &str| -> std::collections::BTreeSet<String> {
        query(s.snapshot(), q, &Default::default())
            .unwrap_or_else(|e| panic!("{what}: {q}: {e}"))
            .rows()
            .unwrap()
            .iter()
            .map(|row| row.values().to_vec())
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|r| r[0].as_ref().map(|t| t.to_string()))
            .collect()
    };
    assert_eq!(
        subjects(
            "PREFIX text:<http://jena.apache.org/text#> SELECT ?s { ?s text:query \"value\" }"
        ),
        subjects("SELECT ?s { ?s <urn:p> ?o }"),
        "{what}: full-text search after recovery"
    );
}

/// Check one image against the commits acknowledged before the crash. Returns the
/// commit that the image's full-text checkpoint names, if any.
fn check_image(
    img: &Path,
    base: u32,
    acked: &[(u64, u32, u32)],
    text: bool,
    exact_head: Option<u64>,
    what: &str,
) -> Option<u64> {
    // The full-text index's checkpoint never names a commit above the recovered log, so
    // the index either opens from it and catches up, or is rebuilt when its files were
    // left unsynced. Either way its results match the recovered data.
    #[cfg(feature = "text")]
    let payload = text.then(|| text_payload_seq(img)).flatten();
    #[cfg(not(feature = "text"))]
    let (_, payload) = (text, None::<u64>);
    let s = Store::open(img, StoreOptions::default())
        .unwrap_or_else(|e| panic!("{what}: the image does not open: {e}"));
    #[cfg(feature = "text")]
    if text {
        let head = s.snapshot().commit;
        if let Some(seq) = payload {
            assert!(
                seq <= head,
                "{what}: the text index names {seq}, the log ends at {head}"
            );
        }
        check_text(&s, what);
    }
    let snap = s.snapshot();
    let head = snap.commit;
    let top = acked
        .iter()
        .map(|a| a.0)
        .max()
        .unwrap_or(0)
        .max(u64::from(base));
    if let Some(expected) = exact_head {
        assert_eq!(
            head, expected,
            "{what}: expected exact recovered head {expected}, got {head}"
        );
        assert!(
            s.annotation(expected + 1).is_none(),
            "{what}: dropped commit {} must have no annotation",
            expected + 1
        );
    }
    assert!(
        head >= top,
        "{what}: head {head} is before the last acknowledged commit {top}"
    );
    assert_eq!(
        snap.len(),
        head,
        "{what}: the head {head} is not a prefix of one-quad commits"
    );
    for (seq, t, k) in acked {
        assert!(
            holds(&s, *t, *k),
            "{what}: acknowledged commit {seq} ({t},{k}) is missing"
        );
        assert_eq!(
            s.annotation(*seq).and_then(|a| a.message).as_deref(),
            Some(message(*t, *k).as_str()),
            "{what}: acknowledged commit {seq} ({t},{k}) lost its message"
        );
    }
    drop(snap);
    let report = check(img, &CheckOptions::default()).unwrap();
    assert!(
        report.status != Status::Error,
        "{what}: sparkles check fails:\n{}",
        report.to_text()
    );
    // the store takes a write at the next sequence number
    let mut w = s.write_as(CommitKind::Update);
    let ids = w
        .encode_quad(&quad(98, 98), &mut Default::default())
        .unwrap();
    w.insert(ids).unwrap();
    assert_eq!(w.commit().unwrap().commit.seq, head + 1, "{what}");
    payload
}

/// Require a transaction's begin and receipt in one successfully completed sync.
/// An ack alone can be delayed after publication, and an adjacent sync is not the same
/// interval. Repeated paths reset their admitted pairs conservatively.
fn background_publications(log: &[Rec]) -> usize {
    type Transactions = std::collections::BTreeSet<(u32, u32)>;
    let mut syncing = BTreeMap::<u64, (Transactions, Transactions)>::new();
    let mut published = Transactions::new();
    for rec in log {
        match rec {
            Rec::Sync { path, call }
                if Path::new(path)
                    .parent()
                    .is_some_and(|parent| parent.ends_with("text")) =>
            {
                syncing.insert(*call, Default::default());
            }
            Rec::SyncEnd { call, failed } => {
                if let Some((_, acknowledged)) = syncing.remove(call)
                    && !failed
                {
                    published.extend(acknowledged);
                }
            }
            Rec::Write { path, data, .. } if path.ends_with("begin.log") && data.len() == 8 => {
                let key = (
                    u32::from_le_bytes(data[..4].try_into().unwrap()),
                    u32::from_le_bytes(data[4..].try_into().unwrap()),
                );
                for (begun, _) in syncing.values_mut() {
                    begun.insert(key);
                }
            }
            Rec::Write { path, data, .. } if path.ends_with("ack.log") && data.len() == 16 => {
                let key = (
                    u32::from_le_bytes(data[8..12].try_into().unwrap()),
                    u32::from_le_bytes(data[12..].try_into().unwrap()),
                );
                for (begun, acknowledged) in syncing.values_mut() {
                    if begun.contains(&key) {
                        acknowledged.insert(key);
                    }
                }
            }
            _ => {}
        }
    }
    published.len()
}

#[test]
fn background_oracle_requires_a_fresh_transaction_in_one_successful_sync() {
    let sync = || Rec::Sync {
        call: 1,
        path: "/db/text/a.seg".into(),
    };
    let end = |failed| Rec::SyncEnd { call: 1, failed };
    let begin = |t: u32, k: u32| {
        let mut data = t.to_le_bytes().to_vec();
        data.extend_from_slice(&k.to_le_bytes());
        Rec::Write {
            path: "/ack/begin.log".into(),
            off: 0,
            data,
            dsync: false,
        }
    };
    let ack = |t: u32, k: u32| {
        let mut data = 4u64.to_le_bytes().to_vec();
        data.extend_from_slice(&t.to_le_bytes());
        data.extend_from_slice(&k.to_le_bytes());
        Rec::Write {
            path: "/ack/ack.log".into(),
            off: 0,
            data,
            dsync: false,
        }
    };
    assert_eq!(
        background_publications(&[begin(1, 1), sync(), ack(1, 1), end(false)]),
        0,
        "a receipt delayed after earlier publication is not a fresh transaction"
    );
    assert_eq!(
        background_publications(&[sync(), begin(1, 1), ack(1, 1), end(false)]),
        1
    );
    assert_eq!(
        background_publications(&[
            sync(),
            begin(1, 1),
            end(false),
            sync(),
            ack(1, 1),
            end(false)
        ]),
        0,
        "the begin and receipt must be inside the same sync interval"
    );
    assert_eq!(
        background_publications(&[sync(), begin(1, 1), ack(1, 2), end(false)]),
        0,
        "the receipt must match the transaction that began inside sync"
    );
    assert_eq!(
        background_publications(&[sync(), begin(1, 1), end(false), ack(1, 1)]),
        0
    );
    assert_eq!(
        background_publications(&[sync(), begin(1, 1), ack(1, 1), end(true)]),
        0,
        "a failed sync cannot establish the successful-I/O interleaving"
    );
}

/// Whether files under `dir` take direct I/O as the write-through handles do it: an
/// aligned write and read of one 4 KiB block through `O_DIRECT` and `O_DSYNC`. A file
/// system can accept the flags at open and refuse the I/O, and the engine then falls back
/// to buffered writes.
fn direct_io_available(dir: &Path) -> bool {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    const BLOCK: usize = 4096;
    let probe = dir.join("direct-probe");
    let ok = (|| {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .custom_flags(libc::O_DIRECT | libc::O_DSYNC)
            .open(&probe)
            .ok()?;
        let layout = std::alloc::Layout::from_size_align(BLOCK, BLOCK).unwrap();
        // SAFETY: the layout has a nonzero size, and the block is freed below
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return None;
        }
        // SAFETY: `ptr` holds BLOCK zeroed bytes that nothing else uses
        let buf = unsafe { std::slice::from_raw_parts_mut(ptr, BLOCK) };
        buf[0] = 1;
        let ok = f.write_at(buf, 0).ok() == Some(BLOCK) && f.read_at(buf, 0).ok() == Some(BLOCK);
        // SAFETY: allocated above with the same layout
        unsafe { std::alloc::dealloc(ptr, layout) };
        ok.then_some(())
    })()
    .is_some();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn crash_images(name: &str, cfg: Config, text: bool, background: bool) {
    let base = 3;
    let run = run_writer(name, cfg, base, true, "", text, background);
    let log = parse_log(&std::fs::read(run.log()).unwrap());
    if background {
        let count = run
            .lines
            .iter()
            .find_map(|line| line.strip_prefix("background-checkpoints "))
            .and_then(|count| count.parse::<usize>().ok())
            .expect("the writer must report its background checkpoint attempts");
        assert!(count > 0, "{name}: no background checkpoint ran");
        assert!(
            run.lines.iter().any(|line| line == "background-forced 8 1"),
            "{name}: the bounded phase did not race every unlocked pass and clear a locked pass"
        );
        assert_eq!(
            log.iter().filter(|rec| matches!(rec, Rec::Write { path, .. } if path.ends_with("/locked-cleared"))).count(),
            1,
            "{name}: the crash point immediately after locked marker removal must be recorded"
        );
        assert!(
            run.lines
                .iter()
                .any(|line| line == "background-gate-released 1 0"),
            "{name}: designated transaction did not release the text-file sync"
        );
        let overlaps = background_publications(&log);
        let [locked, locked_cleared, cleared]: [usize; 3] = run
            .lines
            .iter()
            .find_map(|line| line.strip_prefix("background-locked "))
            .map(|l| {
                let n: Vec<usize> = l.split(' ').map(|n| n.parse().unwrap()).collect();
                n.try_into().unwrap()
            })
            .expect("the writer must report its locked checkpoint passes");
        println!(
            "{name}: {count} actual background checkpoints, {locked} locked passes ({locked_cleared} cleared), {cleared} passes that cleared the marker, {overlaps} fresh acknowledged transactions during successful text-file sync"
        );
        // Every pass synchronizes only the files written since a pass last synchronized
        // them, so the images after a pass cleared the marker check that nothing the
        // index refers to was left out. The bounded phase commits and drains one fresh
        // transaction during every unlocked pass, then the locked pass clears the marker.
        assert!(
            locked_cleared > 0 && cleared >= locked_cleared,
            "{name}: {locked} locked passes cleared the marker {locked_cleared} times"
        );
        assert!(
            overlaps > 0,
            "{name}: no fresh transaction began and was acknowledged during one successful text-file synchronization"
        );
    }
    // With every persistent commit fenced and the write-through handles on, the leaders
    // write each fence's records and terms with `O_DSYNC` writes once the log has
    // preallocated space (X09 item 446, X16 Phase 6). The crash images below then check
    // those writes against the receipts.
    if cfg.direct {
        let dsync = |name: &str| {
            log.iter()
                .filter(
                    |r| matches!(r, Rec::Write { path, dsync: true, .. } if path.ends_with(name)),
                )
                .count()
        };
        let buffered_wal = log
            .iter()
            .filter(|r| matches!(r, Rec::Write { path, dsync: false, .. } if path.ends_with("/wal.log")))
            .count();
        let (wal, vocab) = (dsync("/wal.log"), dsync("/delta.vocab"));
        println!(
            "{name}: {wal} write-through log writes, {buffered_wal} buffered, {vocab} write-through vocabulary writes"
        );
        if direct_io_available(&run.root) {
            assert!(
                wal >= 10 && vocab >= 10 && wal > buffered_wal,
                "{name}: fences wrote {wal} records and {vocab} terms through, {buffered_wal} records buffered"
            );
        } else {
            println!("{name}: the file system refuses O_DIRECT, so fences wrote buffered");
        }
    }
    // Every commit carries a message, so each fence and each ordinary commit writes an
    // annotation record. With the write-through handles on, those records go through
    // `annotations.bin`'s own handle once the file has preallocated space, and the file is
    // synchronized only when it grows (X09 item 501).
    if cfg.direct && direct_io_available(&run.root) {
        let ann_dsync = log
            .iter()
            .filter(|r| matches!(r, Rec::Write { path, dsync: true, .. } if path.ends_with("/annotations.bin")))
            .count();
        let ann_syncs = log
            .iter()
            .filter(|r| matches!(r, Rec::Sync { path, .. } if path.ends_with("/annotations.bin")))
            .count();
        println!(
            "{name}: {ann_dsync} write-through annotation writes, {ann_syncs} synchronizations of annotations.bin"
        );
        assert!(
            ann_dsync >= 10 && ann_dsync > 4 * ann_syncs,
            "{name}: {ann_dsync} annotation records written through, annotations.bin synchronized {ann_syncs} times"
        );
    }
    let root = run.root.canonicalize().unwrap();
    // the paths in the log are canonical
    let mut model = Model::new();
    let default_points = if text { 16 } else { 60 };
    let points = env_num("SPARKLES_POWER_LOSS_POINTS", default_points) as usize;
    let stride = (log.len() / points.max(1)).max(1);
    let mut rng = Rng(env_num("SPARKLES_POWER_LOSS_SEED", 0x9e3779b97f4a7c15) | 1);
    let mut acked: Vec<(u64, u32, u32)> = Vec::new();
    let img = run.root.join("image");
    let mut images = 0;
    // the highest commit an image's full-text checkpoint named
    let mut named = 0;
    let base_db = run.root.join("base-db");
    // A crash between a commit's annotation write and its log write: images are taken
    // when each write to annotations.bin starts and returns, and when a log write returns
    // before the annotation write of its commit or fence has, besides the evenly spaced
    // points. Each commit, or each fence, writes one annotation record and its log
    // records, and the next starts only after both returned, so the first of the two
    // writes to return leaves a split point, where one is durable and the other is not,
    // in either order and whether or not the writes overlap.
    let (mut open, mut ann_done, mut wal_done) = (false, false, false);
    let (mut forced, mut split, mut text_rename_forced) = (0usize, 0usize, 0usize);
    let (mut missing_ann_dropped, mut missing_ann_dropped_direct, mut missing_ann_with_prior) =
        (0usize, 0usize, 0usize);
    let (mut last_asymmetric_seq, mut last_asymmetric_direct_seq) = (None::<u64>, None::<u64>);
    let (mut pending_wal_dsync, mut commit_wal_dsync) = (false, false);
    let (mut commit_wal_written, mut commit_vocab_written) = (false, false);
    let hold_ann = cfg.threads == 1 && !text;
    let workload_commits = (cfg.threads * cfg.commits) as usize;
    const FORCED: usize = 48;
    const TEXT_RENAME_FORCED: usize = 4;
    const MAX_ASYMMETRIC: usize = 4;
    let forced_limit = if text { 0 } else { FORCED };
    for (i, rec) in log.iter().enumerate() {
        if let Rec::Write { path, data, .. } = rec
            && path.ends_with("ack.log")
        {
            let seq = u64::from_le_bytes(data[..8].try_into().unwrap());
            let t = u32::from_le_bytes(data[8..12].try_into().unwrap());
            let k = u32::from_le_bytes(data[12..16].try_into().unwrap());
            acked.push((seq, t, k));
            pending_wal_dsync = false;
            commit_wal_dsync = false;
            commit_wal_written = false;
            commit_vocab_written = false;
        }
        model.apply(rec);
        // Always check the clean state just after the forced locked pass, even when
        // the evenly spaced crash points miss this short phase at the end of the run.
        let locked_cleared =
            matches!(rec, Rec::Write { path, .. } if path.ends_with("/locked-cleared"));
        let ann = |path: &str| path.ends_with("/annotations.bin");
        let wal = |path: &str| path.ends_with("/wal.log");
        let vocab = |path: &str| path.ends_with("/delta.vocab");
        match rec {
            Rec::Write { path, dsync, .. } if wal(path) => {
                if *dsync {
                    pending_wal_dsync = true;
                }
            }
            Rec::WriteEnd { path, failed, .. } if wal(path) => {
                if !failed {
                    commit_wal_written = true;
                    if pending_wal_dsync {
                        commit_wal_dsync = true;
                    }
                }
                pending_wal_dsync = false;
            }
            Rec::WriteEnd {
                path,
                failed: false,
                ..
            } if vocab(path) => {
                commit_vocab_written = true;
            }
            _ => {}
        }
        if let Rec::Write { path, .. } = rec
            && (ann(path) || wal(path))
            && !open
        {
            (open, ann_done, wal_done) = (true, false, false);
        }
        let (between, is_split) = match rec {
            Rec::Write { path, .. } if ann(path) => (true, false),
            Rec::WriteEnd { path, .. } if ann(path) && open => {
                ann_done = true;
                open = !wal_done;
                (true, !wal_done)
            }
            Rec::WriteEnd { path, .. } if wal(path) && open => {
                wal_done = true;
                open = !ann_done;
                (!ann_done, !ann_done)
            }
            _ => (false, false),
        };
        // Deterministically construct an asymmetric crash image where a complete WAL
        // transaction and its vocabulary reached disk while its annotation write has
        // not yet reached disk, keeping all prior durable annotations intact, and
        // verify that recovery truncates that exact tail commit.
        let asymmetric_candidate = if text {
            false
        } else if hold_ann {
            acked.len() < workload_commits
                && commit_wal_written
                && commit_vocab_written
                && matches!(
                    rec,
                    Rec::WriteEnd { path, failed: false, .. } if wal(path) || vocab(path)
                )
        } else {
            !background
                && matches!(
                    rec,
                    Rec::Write { path, .. } | Rec::WriteEnd { path, failed: false, .. }
                        if wal(path) || vocab(path)
                )
        };
        if asymmetric_candidate {
            let top = acked
                .iter()
                .map(|a| a.0)
                .max()
                .unwrap_or(0)
                .max(u64::from(base));
            let next = top + 1;
            let need = if commit_wal_dsync {
                missing_ann_dropped_direct < MAX_ASYMMETRIC
                    && last_asymmetric_direct_seq != Some(next)
            } else {
                missing_ann_dropped < MAX_ASYMMETRIC && last_asymmetric_seq != Some(next)
            };
            if need {
                model.image(&base_db, &root, &img, usize::MAX, |path, _| {
                    (!ann(path)).then(Vec::new)
                });
                let pre = check(&img, &CheckOptions::default()).unwrap();
                let needle =
                    format!("the annotation of commit {next} is missing from annotations.bin");
                let matched = pre.status == Status::Warning && pre.to_text().contains(&needle);
                if hold_ann {
                    assert!(
                        matched,
                        "{name}: handshake image after record {i} for commit {next} (dsync={commit_wal_dsync}) did not report missing-annotation warning:\n{}",
                        pre.to_text()
                    );
                }
                if matched {
                    let what = format!(
                        "{name}: crash after record {i} of {}, complete WAL+vocab with missing annotation for commit {next} (dsync={commit_wal_dsync})",
                        log.len()
                    );
                    let p = check_image(&img, base, &acked, text, Some(top), &what);
                    named = named.max(p.unwrap_or(0));
                    images += 1;
                    missing_ann_dropped += 1;
                    if top > u64::from(base) {
                        missing_ann_with_prior += 1;
                    }
                    last_asymmetric_seq = Some(next);
                    if commit_wal_dsync {
                        missing_ann_dropped_direct += 1;
                        last_asymmetric_direct_seq = Some(next);
                    }
                }
            }
        }
        split += usize::from(between && is_split && forced < forced_limit);
        let between = between && forced < forced_limit;
        forced += usize::from(between);
        let text_meta_rename = text
            && text_rename_forced < TEXT_RENAME_FORCED
            && matches!(rec, Rec::Rename { to, .. } if to.ends_with("/meta.json"));
        text_rename_forced += usize::from(text_meta_rename);
        if i % stride != 0 && i + 1 != log.len() && !locked_cleared && !between && !text_meta_rename
        {
            continue;
        }
        let what = format!("{name}: crash after record {i} of {}", log.len());
        // everything still unsynchronized is lost
        model.image(&base_db, &root, &img, 0, |_, _| None);
        let p = check_image(
            &img,
            base,
            &acked,
            text,
            None,
            &format!("{what}, unsynced writes lost"),
        );
        named = named.max(p.unwrap_or(0));
        // everything is kept, as after a process crash
        model.image(&base_db, &root, &img, usize::MAX, |_, _| Some(Vec::new()));
        let p = check_image(
            &img,
            base,
            &acked,
            text,
            None,
            &format!("{what}, nothing lost"),
        );
        named = named.max(p.unwrap_or(0));
        // a random part of what is pending survives, in whole writes or single pages, and
        // a random prefix of the directory operations
        let random_samples = if text { 1 } else { 2 };
        for _ in 0..random_samples {
            let dirs = (rng.next() % (model.pending_dirs() as u64 + 1)) as usize;
            model.image(&base_db, &root, &img, dirs, |_, op| {
                if !rng.coin(50) {
                    return None;
                }
                let n = op.data.as_ref().map_or(1, |d| {
                    (op.off as usize + d.len()).div_ceil(4096) - op.off as usize / 4096
                });
                Some(if rng.coin(60) {
                    vec![true; n]
                } else {
                    (0..n).map(|_| rng.coin(50)).collect()
                })
            });
            let p = check_image(
                &img,
                base,
                &acked,
                text,
                None,
                &format!("{what}, random pages lost"),
            );
            named = named.max(p.unwrap_or(0));
        }
        images += 2 + random_samples;
    }
    println!(
        "{name}: checked {images} crash images from {} I/O records, {} acknowledgements, highest text checkpoint {named}, {forced} points at annotation writes, {split} between an annotation write and a log write, {missing_ann_dropped} asymmetric missing-annotation drops ({missing_ann_dropped_direct} direct)",
        log.len(),
        acked.len()
    );
    if cfg.direct && direct_io_available(&run.root) {
        assert!(
            split > 0,
            "{name}: no crash point fell between a fence's annotation write and its log write"
        );
    }
    if hold_ann {
        assert!(
            missing_ann_dropped >= MAX_ASYMMETRIC,
            "{name}: expected at least {MAX_ASYMMETRIC} asymmetric missing-annotation crash images, got {missing_ann_dropped}"
        );
        assert!(
            missing_ann_with_prior > 0,
            "{name}: no asymmetric missing-annotation crash image kept prior durable annotations"
        );
        if cfg.direct && direct_io_available(&run.root) {
            assert_eq!(
                missing_ann_dropped_direct, MAX_ASYMMETRIC,
                "{name}: expected {MAX_ASYMMETRIC} direct-I/O asymmetric missing-annotation crash images, got {missing_ann_dropped_direct}"
            );
        }
    }
    assert!(images > 0);
    assert!(!acked.is_empty(), "the writer acknowledged no commit");
    if background {
        assert_eq!(
            acked.len(),
            (cfg.threads * cfg.commits + 9) as usize,
            "{name}: the bounded fixture workload changed"
        );
    }
    // The full-text index makes segment files and replaces its metadata by a rename,
    // and the images held checkpoints of the run's own commits, so the bound on the
    // checkpoint was checked against commits that a crash could lose.
    if text {
        assert!(
            named > u64::from(base),
            "{name}: no image held a full-text checkpoint past the setup's commit {base}"
        );
        let renames = model
            .dirs
            .iter()
            .filter(|d| matches!(&d.kind, DirKind::Rename(to) if to.ends_with("meta.json")))
            .count();
        let creates = model
            .dirs
            .iter()
            .filter(|d| matches!(d.kind, DirKind::Create))
            .count();
        assert!(
            renames > 0 && creates > 0,
            "{name}: {renames} renames of meta.json and {creates} creations recorded"
        );
    }
    if std::env::var_os("SPARKLES_POWER_LOSS_KEEP").is_some() {
        println!(
            "{name}: retained raw I/O and crash fixture at {}",
            run.root.display()
        );
    } else {
        let _ = std::fs::remove_dir_all(&run.root);
    }
}

#[test]
fn crash_images_keep_every_acknowledged_commit_group_direct() {
    crash_images(
        "group-direct",
        Config {
            group: true,
            direct: true,
            threads: 4,
            commits: 25,
        },
        false,
        false,
    );
}

#[test]
fn crash_images_keep_every_acknowledged_commit_group_buffered() {
    crash_images(
        "group-buffered",
        Config {
            group: true,
            direct: false,
            threads: 4,
            commits: 25,
        },
        false,
        false,
    );
}

#[test]
fn crash_images_keep_every_acknowledged_commit_group_of_one_direct() {
    crash_images(
        "group-of-one-direct",
        Config {
            group: true,
            direct: true,
            threads: 1,
            commits: 25,
        },
        false,
        false,
    );
}

#[test]
fn crash_images_keep_every_acknowledged_commit_group_of_one_buffered() {
    crash_images(
        "group-of-one-buffered",
        Config {
            group: true,
            direct: false,
            threads: 1,
            commits: 25,
        },
        false,
        false,
    );
}

#[test]
fn crash_images_keep_every_acknowledged_commit_ordinary_direct() {
    crash_images(
        "ordinary-direct",
        Config {
            group: false,
            direct: true,
            threads: 2,
            commits: 25,
        },
        false,
        false,
    );
}

#[test]
fn crash_images_keep_every_acknowledged_commit_ordinary_buffered() {
    crash_images(
        "ordinary-buffered",
        Config {
            group: false,
            direct: false,
            threads: 2,
            commits: 25,
        },
        false,
        false,
    );
}

/// The crash images of a dataset with full-text search (X09 section 17.8). The writer's
/// commits group, and the full-text index applies them only after their fence. Each image
/// checks, besides the commits, that the index's checkpoint names no commit above the
/// recovered log and that full-text search finds exactly the recovered data. The writer
/// checkpoints the index at every fence before its synchronization and from a side
/// thread, so the images hold checkpoints of the run's own commits. Applying text changes
/// before their fence makes this test fail. The checkpoint at each fence needs the
/// `failpoints` feature, which the crate's own tests turn on through its dev-dependency.
/// Without it the images would hold no checkpoint taken between a fence's apply and its
/// synchronization, and the test would pass that mutation, so it is ignored instead.
#[cfg(feature = "text")]
#[cfg_attr(
    not(feature = "failpoints"),
    ignore = "needs the failpoints feature to checkpoint the index at each fence"
)]
#[test]
fn crash_images_of_a_dataset_with_full_text_search_grouped() {
    crash_images(
        "text-group",
        Config {
            group: true,
            direct: false,
            threads: 4,
            commits: 25,
        },
        true,
        false,
    );
}

/// [`crash_images_of_a_dataset_with_full_text_search_grouped`] with ordinary commits. The
/// two configurations are separate tests so that they run in parallel.
#[cfg(feature = "text")]
#[cfg_attr(
    not(feature = "failpoints"),
    ignore = "needs the failpoints feature to checkpoint the index at each fence"
)]
#[test]
fn crash_images_of_a_dataset_with_full_text_search_ordinary() {
    crash_images(
        "text-ordinary",
        Config {
            group: false,
            direct: false,
            threads: 2,
            commits: 15,
        },
        true,
        false,
    );
}

/// Exercise the actual unlocked background path separately from the fence/explicit
/// checkpoint cases above. A bounded shim handshake starts a designated transaction
/// after sync entry and holds that sync until its receipt. The test rejects a run
/// without either a real checkpoint or fresh publication inside one successful sync.
/// Ordinary and grouped commits are separate tests so that they run in parallel.
#[cfg(all(feature = "text", feature = "failpoints"))]
fn background_full_text_checkpoints(group: bool) {
    crash_images(
        if group {
            "background-text-group"
        } else {
            "background-text-ordinary"
        },
        Config {
            group,
            direct: false,
            threads: 4,
            commits: 20,
        },
        true,
        true,
    );
}

#[cfg(all(feature = "text", feature = "failpoints"))]
#[test]
fn crash_images_during_background_full_text_checkpoints_ordinary() {
    background_full_text_checkpoints(false);
}

#[cfg(all(feature = "text", feature = "failpoints"))]
#[test]
fn crash_images_during_background_full_text_checkpoints_grouped() {
    background_full_text_checkpoints(true);
}

// ------------------------------------------------------- a failed first annotation sync

const RETRY: &str = "SPARKLES_PL_RETRY";

/// The writer process of `a_failed_first_annotation_sync_keeps_later_messages`:
/// - `bulk`: a bulk commit calls `Annotations::append` before switching `CURRENT`, so a
///   failed first annotation sync cuts the record back, keeps the header, and lets the
///   second commit succeed in the same store instance.
/// - `ordinary` / `group`: a WAL commit writes its annotation in parallel with its WAL
///   records under the group fence contract (X16 Phase 6), so a failed first annotation
///   sync poisons the store; the second commit in the same store is refused as poisoned,
///   and reopening preserves the header and lets the next message succeed.
#[test]
fn child_annotation_retry() {
    let Ok(spec) = std::env::var(RETRY) else {
        return;
    };
    let db = PathBuf::from(std::env::var("SPARKLES_PL_DB").unwrap());
    let opts = StoreOptions {
        group_commit: spec == "group",
        bulk_threshold: if spec == "bulk" { 0 } else { 250_000 },
        ..Default::default()
    };
    let s = Store::open(&db, opts).unwrap();
    // faults count the calls after the store has opened
    std::fs::write(std::env::var("SPARKLES_IO_ARM").unwrap(), b"armed").unwrap();
    for (name, k) in [("first", 0), ("second", 1)] {
        let mut w = s.write_with(
            CommitKind::Update,
            sparkles_core::guard::WriteOptions {
                message: Some(name.into()),
                ..Default::default()
            },
        );
        let staged = w
            .encode_quad(&quad(1, k), &mut Default::default())
            .and_then(|ids| {
                if spec == "bulk" {
                    w.insert_bulk(vec![ids])
                } else {
                    w.insert(ids).map(|_| ())
                }
            });
        match staged.and_then(|_| w.commit()) {
            Ok(r) => println!("LINE {name} ok {}", r.commit.seq),
            Err(e) => println!("LINE {name} err {e}"),
        }
    }
    std::process::exit(0);
}

/// The first annotation of a database creates `annotations.bin` and its header. When the
/// sync of that first record fails:
/// - for a bulk commit (`Annotations::append`), the record is taken back and the header
///   stays, so the next message lands after the header in the same store and survives reopen;
/// - for a WAL commit (group-of-one fence, X16 Phase 6), the fence poisons the writer
///   while keeping the synced header, so the store refuses later writes until reopen, and
///   after reopen the next message lands after the header and survives another reopen.
fn annotation_retry(name: &str, mode: &str) {
    let root = work_root().join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join("db");
    // a database that has no annotation file yet
    drop(Store::open(&db, StoreOptions::default()).unwrap());
    assert!(!db.join("annotations.bin").exists(), "{name}");
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_annotation_retry", "--nocapture"])
        .env(RETRY, mode)
        .env("SPARKLES_PL_DB", &db)
        .env("SPARKLES_IO_ROOT", &root)
        .env("SPARKLES_IO_ARM", root.join("armed"))
        .env("SPARKLES_IO_FAULT", "fdatasync:annotations.bin:1")
        .env("LD_PRELOAD", shim())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{name}: writer failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("LINE ").map(str::to_string))
        .collect();
    assert!(
        lines.iter().any(|l| l.starts_with("first err ")),
        "{name}: the first message was acknowledged: {lines:?}"
    );
    if mode == "bulk" {
        assert!(
            lines.iter().any(|l| l == "second ok 1"),
            "{name}: the second message did not take sequence 1: {lines:?}"
        );
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(s.snapshot().commit, 1, "{name}");
        assert_eq!(
            s.annotation(1).and_then(|a| a.message).as_deref(),
            Some("second"),
            "{name}: the acknowledged message was lost"
        );
        drop(s);
    } else {
        assert!(
            lines.iter().any(|l| l.starts_with("second err ")),
            "{name}: poisoned writer accepted a second write: {lines:?}"
        );
        let s = Store::open(&db, StoreOptions::default()).unwrap();
        let recovered = s.snapshot().commit;
        assert!(recovered <= 1, "{name}: unexpected commit {recovered}");
        // the header survived; a fresh commit with a message lands cleanly after reopen
        let mut w = s.write_with(
            CommitKind::Update,
            sparkles_core::guard::WriteOptions {
                message: Some("after-reopen".into()),
                ..Default::default()
            },
        );
        let ids = w.encode_quad(&quad(2, 0), &mut Default::default()).unwrap();
        w.insert(ids).unwrap();
        let r = w.commit().unwrap();
        assert_eq!(r.commit.seq, recovered + 1, "{name}");
        drop(s);
        let reopened = Store::open(&db, StoreOptions::default()).unwrap();
        assert_eq!(reopened.snapshot().commit, recovered + 1, "{name}");
        assert_eq!(
            reopened
                .annotation(recovered + 1)
                .and_then(|a| a.message)
                .as_deref(),
            Some("after-reopen"),
            "{name}: message after reopen was lost"
        );
        drop(reopened);
    }
    let report = check(&db, &CheckOptions::default()).unwrap();
    assert!(
        report.status != Status::Error,
        "{name}: sparkles check fails:\n{}",
        report.to_text()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_first_annotation_sync_keeps_later_messages() {
    annotation_retry("ann-retry-bulk", "bulk");
    annotation_retry("ann-retry-ordinary", "ordinary");
    annotation_retry("ann-retry-group", "group");
}

// ------------------------------------------------------------ failed synchronizations

/// Fail the calls named by `fault` in a run of `cfg`, and check the guarantees of spec X09
/// section 4.3.
fn failed_sync(name: &str, cfg: Config, fault: &str) {
    let base = 3;
    let run = run_writer(name, cfg, base, false, fault, false, false);
    let mut acked = Vec::new();
    let (mut head, mut after) = (None, None);
    let mut errors = 0;
    for l in &run.lines {
        let f: Vec<&str> = l.splitn(4, ' ').collect();
        match f[0] {
            "ok" => acked.push((
                f[3].parse::<u64>().unwrap(),
                f[1].parse().unwrap(),
                f[2].parse().unwrap(),
            )),
            "err" => {
                errors += 1;
                assert!(
                    f[3].contains("poison")
                        || f[3].contains("write-ahead log failed")
                        || f[3].contains("I/O")
                        || f[3].contains("Input/output")
                        || f[3].contains("os error 5"),
                    "{name}: unexpected error {l}"
                );
            }
            "head" => head = Some(f[1].parse::<u64>().unwrap()),
            "after" => after = Some(f[1] == "true"),
            _ => panic!("{l}"),
        }
    }
    assert!(
        errors > 0,
        "{name}: the fault {fault} failed no commit:\n{:?}",
        run.lines
    );
    // contiguous acknowledgements, and nothing published beyond the last of them
    let mut seqs: Vec<u64> = acked.iter().map(|a| a.0).collect();
    seqs.sort_unstable();
    let top = seqs.last().copied().unwrap_or(0).max(u64::from(base));
    assert!(
        seqs.windows(2).all(|w| w[1] == w[0] + 1),
        "{name}: acknowledged commits are not contiguous: {seqs:?}"
    );
    assert_eq!(
        head,
        Some(top),
        "{name}: a commit past the last acknowledged one was published"
    );
    assert_eq!(
        after,
        Some(false),
        "{name}: the poisoned store took a write"
    );
    // the files left behind: a prefix that holds every acknowledged commit
    let s = Store::open(&run.db(), StoreOptions::default()).unwrap();
    let snap = s.snapshot();
    assert!(snap.commit >= top, "{name}");
    assert_eq!(snap.len(), snap.commit, "{name}");
    drop(snap);
    for (seq, t, k) in &acked {
        assert!(
            holds(&s, *t, *k),
            "{name}: acknowledged commit {seq} is missing"
        );
        assert_eq!(
            s.annotation(*seq).and_then(|a| a.message).as_deref(),
            Some(message(*t, *k).as_str()),
            "{name}: acknowledged commit {seq} ({t},{k}) lost its message"
        );
    }
    drop(s);
    let _ = std::fs::remove_dir_all(&run.root);
}

const GROUPED_FAULT_CONFIG: Config = Config {
    group: true,
    direct: false,
    threads: 4,
    commits: 12,
};

const ORDINARY_FAULT_CONFIG: Config = Config {
    group: false,
    direct: false,
    threads: 1,
    commits: 12,
};

const DIRECT_FAULT_CONFIG: Config = Config {
    group: false,
    direct: true,
    threads: 1,
    commits: 12,
};

#[test]
fn failed_synchronizations_group_first() {
    failed_sync("g-first", GROUPED_FAULT_CONFIG, "fdatasync:wal.log:1");
}

#[test]
fn failed_synchronizations_group_later() {
    failed_sync("g-later", GROUPED_FAULT_CONFIG, "fdatasync:wal.log:6");
}

#[test]
fn failed_synchronizations_group_vocab() {
    failed_sync("g-vocab", GROUPED_FAULT_CONFIG, "fdatasync:delta.vocab:4");
}

#[test]
fn failed_synchronizations_group_both() {
    failed_sync(
        "g-both",
        GROUPED_FAULT_CONFIG,
        "fdatasync:wal.log:5,fdatasync:delta.vocab:5",
    );
}

#[test]
fn failed_synchronizations_group_wal_from() {
    failed_sync("g-wal-from", GROUPED_FAULT_CONFIG, "fdatasync:wal.log:3+");
}

#[test]
fn failed_synchronizations_ordinary_first() {
    failed_sync("o-first", ORDINARY_FAULT_CONFIG, "fdatasync:wal.log:1");
}

#[test]
fn failed_synchronizations_ordinary_later() {
    failed_sync("o-later", ORDINARY_FAULT_CONFIG, "fdatasync:wal.log:7");
}

#[test]
fn failed_synchronizations_ordinary_vocab() {
    failed_sync("o-vocab", ORDINARY_FAULT_CONFIG, "fdatasync:delta.vocab:5");
}

#[test]
fn failed_synchronizations_direct_write() {
    failed_sync("d-write", DIRECT_FAULT_CONFIG, "pwrite:wal.log:5");
}

#[test]
fn failed_synchronizations_direct_vocab() {
    failed_sync("d-vocab", DIRECT_FAULT_CONFIG, "pwrite:delta.vocab:5");
}

#[test]
fn failed_synchronizations_group_annotation() {
    failed_sync("g-ann", GROUPED_FAULT_CONFIG, "fdatasync:annotations.bin:2");
}

#[test]
fn a_single_writer_annotation_fence_fault_is_poisoning() {
    failed_sync(
        "g-ann-single",
        Config {
            group: true,
            direct: false,
            threads: 1,
            commits: 12,
        },
        "fdatasync:annotations.bin:2",
    );
}

#[test]
fn format7_run_power_loss() {
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "format6_publication_survives_power_loss"])
            .env("SPARKLES_FORMAT7_LSM", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn virtual_format6_power_loss() {
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "format6_publication_survives_power_loss"])
            .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn format6_publication_survives_power_loss() {
    use sparkles_core::store::{CompactOptions, PartialMode};
    const KEY: &str = "SPARKLES_PL_COMPACT";
    let conversion = std::env::var_os("SPARKLES_PL_CONVERT").is_some();
    let runs = std::env::var("SPARKLES_FORMAT7_LSM").as_deref() == Ok("1");
    if let Some(db) = std::env::var_os(KEY) {
        let s = Store::open(Path::new(&db), Default::default()).unwrap();
        let report = s
            .compact_with(&CompactOptions {
                format6: true,
                partial: Some(PartialMode::Always),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(
            report.mode,
            if conversion { "full" } else { "partial" },
            "{report:?}"
        );
        assert_eq!(
            s.snapshot().generation.meta.has_feature("default-gspo-v1"),
            runs || std::env::var_os("SPARKLES_FORMAT6_DEFAULT_GSPO").as_deref()
                == Some(std::ffi::OsStr::new("1"))
        );
        if runs {
            let snap = s.snapshot();
            assert_eq!(snap.generation.meta.format_version, 7);
            assert_eq!(
                snap.generation
                    .meta
                    .directory
                    .as_ref()
                    .unwrap()
                    .files()
                    .iter()
                    .filter(|(name, _)| name.starts_with("run-"))
                    .count(),
                usize::from(!conversion)
            );
        }
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let db = root.path().join("db");
    let base = root.path().join("base");
    let image = root.path().join("image");
    let log = root.path().join("io.log");
    {
        let s = Store::open(&base, Default::default()).unwrap();
        base_commit(&s, 3);
        if !conversion {
            s.compact_with(&CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        }
        let mut w = s.write_as(CommitKind::Update);
        let ids = w.encode_quad(&quad(0, 1), &mut Default::default()).unwrap();
        assert!(w.delete(ids).unwrap());
        w.commit().unwrap();
    }
    copy_dir(&base, &db);
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "format6_publication_survives_power_loss",
            "--nocapture",
        ])
        .env(KEY, &db)
        .env("LD_PRELOAD", shim())
        .env("SPARKLES_IO_ROOT", root.path())
        .env("SPARKLES_IO_LOG", &log)
        .status()
        .unwrap();
    assert!(status.success());
    let records = parse_log(&std::fs::read(log).unwrap());
    if !conversion {
        assert!(records.iter().any(|r| matches!(r, Rec::Link { .. })));
    }
    assert!(records.iter().any(|r| matches!(r, Rec::Mkdir { .. })));
    let mut model = Model::new();
    let mut published = false;
    for (step, r) in records.into_iter().enumerate() {
        model.apply(&r);
        if matches!(&r,Rec::Rename{to,..} if to.ends_with("/CURRENT")) {
            published = true;
        }
        if !matches!(
            r,
            Rec::Mkdir { .. } | Rec::Link { .. } | Rec::Rename { .. } | Rec::SyncEnd { .. }
        ) {
            continue;
        }
        for keep in [false, true] {
            model.image(
                &base,
                root.path(),
                &image,
                if keep { model.pending_dirs() } else { 0 },
                |_, _| keep.then(Vec::new),
            );
            let store = Store::open(&image, Default::default()).unwrap_or_else(|error| {
                panic!(
                    "step {step}, keep={keep}, published={published}, inputs at {}: {error}",
                    root.path().display()
                )
            });
            assert_eq!(store.snapshot().len(), 2);
            assert!(holds(&store, 0, 0) && !holds(&store, 0, 1) && holds(&store, 0, 2));
            drop(store);
            let report = check(&image, &CheckOptions { quick: false }).unwrap();
            assert_ne!(report.status, Status::Error, "{}", report.to_text());
        }
    }
    assert!(published);
    model.image(&base, root.path(), &image, 0, |_, _| None);
    assert_eq!(
        std::fs::read(image.join("CURRENT")).unwrap(),
        std::fs::read(db.join("CURRENT")).unwrap()
    );
    if conversion {
        assert_eq!(
            sparkles_core::commit::read_dataset_versions(&image)
                .unwrap()
                .unwrap()
                .minimum_reader,
            if runs { 20 } else { 19 }
        );
    }
}

#[test]
fn virtual_format6_conversion_power_loss() {
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "format6_publication_survives_power_loss"])
            .env("SPARKLES_FORMAT6_DEFAULT_GSPO", "1")
            .env("SPARKLES_PL_CONVERT", "1")
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn shim_replays_directory_moves_and_linked_writes() {
    const KEY: &str = "SPARKLES_PL_MOVE";
    if let Some(db) = std::env::var_os(KEY) {
        let db = Path::new(&db);
        std::fs::create_dir(db.join("stage")).unwrap();
        std::fs::hard_link(db.join("seed"), db.join("stage/member")).unwrap();
        std::fs::File::open(db.join("stage"))
            .unwrap()
            .sync_all()
            .unwrap();
        std::fs::File::open(db).unwrap().sync_all().unwrap();
        std::fs::rename(db.join("stage"), db.join("installed")).unwrap();
        std::fs::write(db.join("installed/member"), b"new").unwrap();
        std::fs::File::open(db.join("seed"))
            .unwrap()
            .sync_all()
            .unwrap();
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let db = root.path().join("db");
    let image = root.path().join("image");
    let log = root.path().join("io.log");
    std::fs::create_dir(&base).unwrap();
    std::fs::write(base.join("seed"), b"old").unwrap();
    copy_dir(&base, &db);
    assert!(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "shim_replays_directory_moves_and_linked_writes"])
            .env(KEY, &db)
            .env("LD_PRELOAD", shim())
            .env("SPARKLES_IO_ROOT", root.path())
            .env("SPARKLES_IO_LOG", &log)
            .status()
            .unwrap()
            .success()
    );
    let mut model = Model::new();
    for r in parse_log(&std::fs::read(log).unwrap()) {
        model.apply(&r);
    }
    for (prefix, dir) in [(0, "stage"), (1, "installed")] {
        model.image(&base, root.path(), &image, prefix, |_, _| None);
        assert_eq!(std::fs::read(image.join("seed")).unwrap(), b"new");
        assert_eq!(
            std::fs::read(image.join(dir).join("member")).unwrap(),
            b"new"
        );
    }
}

#[test]
fn overlapping_alias_syncs_cover_only_their_own_writes() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("base");
    let image = root.path().join("image");
    std::fs::create_dir(&base).unwrap();
    std::fs::write(base.join("a"), b"old").unwrap();
    let a = root.path().join("db/a").to_str().unwrap().to_owned();
    let b = root.path().join("db/b").to_str().unwrap().to_owned();
    let mut model = Model::new();
    model.apply(&Rec::Link {
        path: a.clone(),
        to: b.clone(),
    });
    model.apply(&Rec::Sync {
        call: 1,
        path: a.clone(),
    });
    model.apply(&Rec::Write {
        path: b.clone(),
        off: 0,
        data: b"new".to_vec(),
        dsync: false,
    });
    model.apply(&Rec::WriteEnd {
        path: b.clone(),
        off: 0,
        written: 3,
        failed: false,
    });
    model.apply(&Rec::Sync {
        call: 2,
        path: b.clone(),
    });
    model.apply(&Rec::SyncEnd {
        call: 1,
        failed: false,
    });
    model.image(&base, root.path(), &image, 0, |_, _| None);
    assert_eq!(std::fs::read(image.join("a")).unwrap(), b"old");
    model.apply(&Rec::SyncEnd {
        call: 2,
        failed: false,
    });
    model.image(&base, root.path(), &image, 0, |_, _| None);
    assert_eq!(std::fs::read(image.join("a")).unwrap(), b"new");
}
