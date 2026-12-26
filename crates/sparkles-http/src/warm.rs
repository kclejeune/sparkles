//! Work a fresh `serve` process does before it reports ready, so that its first request
//! does not pay for it (spec X07, "First request after a start").
//!
//! A new process has none of its code mapped and none of its one-time state built. On
//! forge at 10.5M triples, the first `path-plus` after a restart spent about 2.4 ms in the
//! server, of which parsing, planning, execution and serialization took 0.8 ms. Most of
//! the rest was page faults on the machine code and the first use of state that
//! is built once, such as compiled regular expressions and the CPU limits read from the
//! cgroup files. Three steps move that work before readiness:
//!
//! * [`spawn_code_read_ahead`] asks the kernel to read the executable's code into the page
//!   cache, on a background thread. It does not map the code: a server uses about 11 MiB
//!   of nearly 200 MiB, and mapping all of it kept the rest in the resident set. Requests
//!   map the parts they run, which costs a minor fault and no read.
//! * [`warm_up`] runs one query that reads no data through the query path of the HTTP
//!   API, on a scratch in-memory dataset that no request can reach. It is not logged or
//!   counted, and it reads nothing of the served datasets, so their files stay as cold as
//!   they were. It maps the code that every query runs. `serve --no-warm-up` turns it off.
//! * [`spawn_statistics_check`] checks the mapped planner statistics (`stats.bin`) of the
//!   served datasets on a background thread. It reads that file and nothing else of a
//!   dataset, so quads and terms stay as cold as they were.
//!
//! Only `serve` runs these steps, so the embedded library and the other commands are
//! unaffected.

use sparkles_runtime::state::{AppState, Dataset, DbType};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The query of [`warm_up`]: a SELECT with an aggregate over a VALUES table, so that it
/// uses the parser, the planner, the executor and the JSON writer without reading data.
pub const WARM_UP_QUERY: &str = "SELECT (COUNT(*) AS ?c) WHERE { VALUES ?x { 1 } }";

/// The name of the scratch dataset of [`warm_up`], which is not a valid dataset name, so
/// that it can never be confused with a served one.
const WARM_UP_DATASET: &str = "$warm-up";

/// Read the code of the running executable into the page cache on a background thread.
pub fn spawn_code_read_ahead() {
    let spawned = std::thread::Builder::new()
        .name("read-code".into())
        .spawn(|| {
            let t = Instant::now();
            match read_ahead_code() {
                Some(bytes) => {
                    tracing::debug!(target: "sparkles::warm", "read ahead {bytes} bytes of code in {:?}", t.elapsed())
                }
                None => tracing::debug!(target: "sparkles::warm", "the code was not read ahead"),
            }
        });
    if let Err(e) = spawned {
        tracing::debug!(target: "sparkles::warm", "not reading the code ahead: {e}");
    }
}

/// Check the planner statistics of the open persistent datasets on a background thread.
/// The first query that plans a join otherwise waits while its generation's `stats.bin`
/// is read and hashed. The thread holds only the mapped files, so datasets can close
/// while it runs, and it reads no quads and no terms.
pub fn spawn_statistics_check(st: &AppState) {
    let checks: Vec<_> = st
        .datasets()
        .into_iter()
        .filter(|(_, ds)| ds.kind == DbType::Persistent)
        .filter_map(|(name, ds)| Some((name, ds.store.statistics_check()?)))
        .collect();
    if checks.is_empty() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("check-stats".into())
        .spawn(move || {
            for (name, check) in checks {
                let t = Instant::now();
                let valid = check();
                tracing::debug!(target: "sparkles::warm", "checked the statistics of /{name} in {:?}, valid: {valid}", t.elapsed());
            }
        });
    if let Err(e) = spawned {
        tracing::debug!(target: "sparkles::warm", "not checking the statistics ahead: {e}");
    }
}

/// Request the pages of the executable's code mappings, the ones `/proc/self/maps` lists
/// as executable with the path of `/proc/self/exe`. Returns the bytes requested, or `None`
/// on other systems and when the kernel refuses.
#[cfg(target_os = "linux")]
pub fn read_ahead_code() -> Option<usize> {
    let exe = std::fs::read_link("/proc/self/exe").ok()?;
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let mut bytes = 0;
    for (start, len) in code_ranges(&maps, &exe) {
        // SAFETY: the range is a mapping of this process that stays for its lifetime
        if !unsafe { read_ahead(start, len) } {
            return (bytes > 0).then_some(bytes);
        }
        bytes += len;
    }
    (bytes > 0).then_some(bytes)
}

/// Ask the kernel to read the file pages behind `len` mapped bytes at `start`, without
/// mapping them. Linux drops what a request asks for beyond the device's read-ahead
/// limit, so the range is requested in windows.
///
/// # Safety
///
/// The range must be a page-aligned file mapping of this process that no other thread
/// unmaps during the call.
#[cfg(target_os = "linux")]
unsafe fn read_ahead(start: usize, len: usize) -> bool {
    const WINDOW: usize = 256 << 10;
    (0..len).step_by(WINDOW).all(|at| {
        let window = WINDOW.min(len - at);
        // SAFETY: the window lies in the caller's mapping, and the advice only starts
        // reads into the page cache, so it changes no memory
        unsafe {
            libc::madvise(
                (start + at) as *mut libc::c_void,
                window,
                libc::MADV_WILLNEED,
            ) == 0
        }
    })
}

#[cfg(not(target_os = "linux"))]
pub fn read_ahead_code() -> Option<usize> {
    None
}

/// The start and length of each executable mapping of `exe` in `maps`, the text of
/// `/proc/self/maps`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn code_ranges(maps: &str, exe: &std::path::Path) -> Vec<(usize, usize)> {
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let range = fields.next()?;
            let perms = fields.next()?;
            // offset, device and inode come before the path, which may contain spaces
            let path = line.splitn(6, char::is_whitespace).nth(5)?.trim_start();
            if perms.as_bytes().get(2) != Some(&b'x') || std::path::Path::new(path) != exe {
                return None;
            }
            let (a, b) = range.split_once('-')?;
            let a = usize::from_str_radix(a, 16).ok()?;
            let b = usize::from_str_radix(b, 16).ok()?;
            (b > a).then_some((a, b - a))
        })
        .collect()
}

/// Run [`WARM_UP_QUERY`] through the query path of `/{ds}/sparql` on a scratch
/// in-memory dataset, on a worker of `rt` as a request would run. Returns how long the
/// query took or why it failed, which only the debug log reports, since the server serves
/// either way. The caller blocks until it ends, so it must not be a runtime thread.
pub fn warm_up(st: &Arc<AppState>, rt: &tokio::runtime::Handle) -> Result<Duration, String> {
    let t = Instant::now();
    let st = st.clone();
    let ran = rt
        .block_on(async move { tokio::spawn(run_warm_up(st)).await })
        .map_err(|e| e.to_string())
        .and_then(|r| r)
        .map(|()| t.elapsed());
    match &ran {
        Ok(elapsed) => {
            tracing::debug!(target: "sparkles::warm", "warmed the query path in {elapsed:?}")
        }
        Err(e) => tracing::debug!(target: "sparkles::warm", "the warm-up query failed: {e}"),
    }
    ran
}

/// The warm-up's request, without the HTTP layers: the access log, the metrics and the
/// rate limits never see it.
async fn run_warm_up(st: Arc<AppState>) -> Result<(), String> {
    let ds = Arc::new(Dataset {
        name: WARM_UP_DATASET.into(),
        kind: DbType::Memory,
        branch: None,
        branches: Default::default(),
        ephemeral: true,
        validation_metrics: Arc::new(sparkles_runtime::obs::ValidationMetrics::new(
            WARM_UP_DATASET,
        )),
        offline: AtomicBool::new(false),
        dataset: sparkles::Dataset::memory(),
    });
    let uri: axum::http::Uri = "/warm-up/sparql".parse().map_err(|e| format!("{e}"))?;
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::ACCEPT,
        axum::http::HeaderValue::from_static("application/sparql-results+json"),
    );
    let response = crate::warm_up_query(st, ds, uri, headers, WARM_UP_QUERY.to_string())
        .await
        .map_err(|e| format!("status {}", e.status()))?;
    axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_ranges_are_the_executable_mappings_of_the_binary() {
        let maps = "\
55d0c0000000-55d0c1000000 r--p 00000000 fe:01 123 /opt/sparkles/bin/sparkles
55d0c1000000-55d0c7000000 r-xp 01000000 fe:01 123 /opt/sparkles/bin/sparkles
55d0c7000000-55d0c7400000 rw-p 07000000 fe:01 123 /opt/sparkles/bin/sparkles
7f0000000000-7f0000200000 r-xp 00000000 fe:01 456 /usr/lib/libc.so.6
7f0000400000-7f0000500000 r-xp 00000000 fe:01 789 /opt/sparkles/bin/sparkles (deleted)
7f0000600000-7f0000700000 r-xp 00000000 fe:01 790 /opt/my data/sparkles
7ffd00000000-7ffd00021000 rw-p 00000000 00:00 0 [stack]
";
        let exe = std::path::Path::new("/opt/sparkles/bin/sparkles");
        assert_eq!(
            code_ranges(maps, exe),
            vec![(0x55d0c1000000, 0x6000000)],
            "only the executable mapping of the binary itself"
        );
        let spaced = std::path::Path::new("/opt/my data/sparkles");
        assert_eq!(
            code_ranges(maps, spaced),
            vec![(0x7f0000600000, 0x100000)],
            "a path with a space"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_test_binary_reads_its_own_code_ahead() {
        let exe = std::fs::read_link("/proc/self/exe").unwrap();
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let code: usize = code_ranges(&maps, &exe).iter().map(|r| r.1).sum();
        assert!(code > 0);
        assert_eq!(read_ahead_code(), Some(code));
    }

    /// Mapping the code ahead kept all of it in the resident set of a server that runs a
    /// small part of it.
    #[cfg(target_os = "linux")]
    #[test]
    fn reading_ahead_maps_no_page() {
        use std::os::fd::AsRawFd;
        // larger than a window, and not a multiple of it
        let len = (1 << 20) + (64 << 10);
        let mut file = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut file, &vec![7u8; len]).unwrap();
        // SAFETY: a new private read-only mapping of the whole file, unmapped below
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(map, libc::MAP_FAILED);
        // SAFETY: the mapping above, which only this test knows
        assert!(unsafe { read_ahead(map as usize, len) });
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let resident = smaps
            .lines()
            .skip_while(|l| !l.starts_with(&format!("{:x}-", map as usize)))
            .find_map(|l| l.strip_prefix("Rss:"))
            .expect("the mapping is listed");
        assert_eq!(resident.trim(), "0 kB");
        // SAFETY: the mapping above, not used again
        assert_eq!(unsafe { libc::munmap(map, len) }, 0);
    }

    #[test]
    fn the_warm_up_answers_without_a_trace_in_the_served_datasets() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap(),
        );
        st.attach("ds", DbType::Mem, None).unwrap();
        // the request series, which the gauges of memory and time would make differ
        let requests = |st: &AppState| -> Vec<String> {
            sparkles_runtime::obs::render_prometheus(st)
                .lines()
                .filter(|l| l.starts_with("sparkles_requests"))
                .map(str::to_string)
                .collect()
        };
        let before = requests(&st);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let ran = warm_up(&st, rt.handle());
        assert!(ran.is_ok(), "{ran:?}");
        assert_eq!(
            st.datasets().keys().cloned().collect::<Vec<_>>(),
            ["ds"],
            "the scratch dataset is not registered"
        );
        assert!(!sparkles_runtime::obs::render_prometheus(&st).contains(WARM_UP_DATASET));
        assert_eq!(before, requests(&st), "the warm-up is not counted");
    }

    #[test]
    fn the_statistics_of_served_datasets_are_checked_without_a_query() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("in.nt");
        let quads: String = (0..200)
            .map(|i| format!("<urn:s{i}> <urn:p{}> <urn:o{}> .\n", i % 7, i % 13))
            .collect();
        std::fs::write(&data, quads).unwrap();
        let open = || {
            let st = AppState::new(dir.path(), Default::default(), Duration::from_secs(30));
            let st = st.unwrap();
            let ds = st.attach("ds", DbType::Persistent, None).unwrap();
            (st, ds)
        };
        let (st, ds) = open();
        ds.dataset.load_file(&data).unwrap();
        ds.store.compact().unwrap();
        drop((ds, st));
        let (st, ds) = open();
        assert!(
            ds.store.statistics_check().is_some(),
            "opening checks nothing"
        );
        spawn_statistics_check(&st);
        let t = Instant::now();
        while ds.store.statistics_check().is_some() {
            assert!(t.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
