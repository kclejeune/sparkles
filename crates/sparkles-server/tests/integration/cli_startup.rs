//! `serve` with a dataset that does not open (spec C01 §4.1): the server binds, serves
//! the other datasets and reports itself degraded, `--ready-ignore-failed` reports it
//! ready, `--require-all-datasets` stops it, and SIGTERM stops it cleanly.

use crate::common;

use serde_json::Value as J;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

struct Server {
    child: common::ServerProcess,
    base: String,
}

fn start(data: &Path, extra: &[&str], log: &Path) -> Server {
    let (child, port) = common::ServerProcess::start(
        common::serve()
            .arg("--data-dir")
            .arg(data)
            .args(extra)
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG")
            .env("RUST_LOG", "info"),
        log,
    );
    Server {
        child,
        base: format!("http://127.0.0.1:{port}"),
    }
}

fn get(url: &str) -> Option<(u16, J)> {
    let r = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .ok()?
        .get(url)
        .send()
        .ok()?;
    let status = r.status().as_u16();
    Some((
        status,
        serde_json::from_slice(&r.bytes().ok()?).unwrap_or(J::Null),
    ))
}

/// Wait until `/api/v1/server/ready` reports a status other than `starting`.
fn settled(s: &mut Server) -> (u16, J) {
    let t0 = Instant::now();
    loop {
        assert!(s.child.try_wait().unwrap().is_none(), "the server exited");
        if let Some((code, r)) = get(&format!("{}/api/v1/server/ready", s.base))
            && r["status"] != "starting"
        {
            assert!(s.child.try_wait().unwrap().is_none(), "the server exited");
            return (code, r);
        }
        assert!(t0.elapsed() < Duration::from_secs(60), "never settled");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A data directory with the datasets `a`, which holds a triple, and `bad`, whose
/// `dataset.json` is not JSON.
fn data_with_a_bad_dataset(dir: &Path) -> std::path::PathBuf {
    let data = dir.join("data");
    let mut s = start(&data, &[], &dir.join("setup.log"));
    let (code, _) = settled(&mut s);
    assert_eq!(code, 200);
    let c = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();
    for n in ["a", "bad"] {
        let r = c
            .post(format!("{}/api/v1/datasets?dbName={n}&dbType=tdb2", s.base))
            .send()
            .unwrap();
        assert!(r.status().is_success(), "{}", r.text().unwrap());
    }
    let r = c
        .post(format!("{}/a/update", s.base))
        .header("content-type", "application/sparql-update")
        .body("INSERT DATA { <urn:a> <urn:p> 1 }")
        .send()
        .unwrap();
    assert!(r.status().is_success());
    drop(s);
    std::fs::write(data.join("databases/bad/dataset.json"), b"not json").unwrap();
    data
}

fn sigterm(s: &mut Server) -> std::process::ExitStatus {
    let pid = s.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let t0 = Instant::now();
    loop {
        if let Some(st) = s.child.try_wait().unwrap() {
            return st;
        }
        assert!(
            t0.elapsed() < Duration::from_secs(60),
            "no exit after SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_dataset_that_does_not_open_leaves_the_others_serving() {
    let dir = tempfile::tempdir().unwrap();
    let data = data_with_a_bad_dataset(dir.path());

    let mut s = start(&data, &[], &dir.path().join("degraded.log"));
    let (code, r) = settled(&mut s);
    assert_eq!(code, 503, "{r}");
    assert_eq!(r["status"], "degraded", "{r}");
    let (code, r) = get(&format!(
        "{}/a/sparql?query=ASK%7B%3Fs%20%3Fp%20%3Fo%7D",
        s.base
    ))
    .unwrap();
    assert_eq!((code, &r["boolean"]), (200, &J::Bool(true)), "{r}");
    let (code, r) = get(&format!("{}/bad/sparql?query=ASK%7B%7D", s.base)).unwrap();
    assert_eq!(code, 503, "{r}");
    assert_eq!(r["code"], "dataset-failed", "{r}");
    assert!(sigterm(&mut s).success());

    let mut s = start(
        &data,
        &["--ready-ignore-failed"],
        &dir.path().join("ignore.log"),
    );
    let (code, r) = settled(&mut s);
    assert_eq!((code, r["status"].as_str()), (200, Some("degraded")), "{r}");
    drop(s);

    let log = dir.path().join("require.log");
    let status = common::ServerProcess::spawn(
        common::serve()
            .arg("--data-dir")
            .arg(&data)
            .arg("--require-all-datasets")
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        std::fs::File::create(&log).unwrap(),
    )
    .wait_for_exit(Duration::from_secs(60), &log);
    assert!(!status.success());
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("--require-all-datasets"), "{text}");

    // the registry still names both datasets
    let reg = std::fs::read_to_string(data.join("config.json")).unwrap();
    assert!(reg.contains("\"a\"") && reg.contains("\"bad\""), "{reg}");
}

#[test]
fn port_zero_reports_each_servers_own_listener() {
    let dir = tempfile::tempdir().unwrap();
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied = holder.local_addr().unwrap();
    let first_log = dir.path().join("first.log");
    // A previous launch in an appended log must not supply the new child's address.
    std::fs::write(
        &first_log,
        format!(
            "2026-01-01T00:00:00Z  INFO sparkles: Sparkles test listening on http://{occupied}/ (UI at /ui/), opening 0 datasets\n"
        ),
    )
    .unwrap();
    let mut first = start(&dir.path().join("first"), &["--mem", "first"], &first_log);
    let mut second = start(
        &dir.path().join("second"),
        &["--mem", "second"],
        &dir.path().join("second.log"),
    );

    assert_ne!(first.base, format!("http://{occupied}"));
    assert_ne!(second.base, format!("http://{occupied}"));
    assert_ne!(first.base, second.base);
    assert_eq!(settled(&mut first).0, 200);
    assert_eq!(settled(&mut second).0, 200);
    assert_eq!(
        get(&format!("{}/api/v1/datasets/first", first.base))
            .unwrap()
            .0,
        200
    );
    assert_eq!(
        get(&format!("{}/api/v1/datasets/first", second.base))
            .unwrap()
            .0,
        404
    );
    assert_eq!(
        get(&format!("{}/api/v1/datasets/second", second.base))
            .unwrap()
            .0,
        200
    );
}

#[test]
fn an_explicit_port_in_use_fails_to_bind() {
    let dir = tempfile::tempdir().unwrap();
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = holder.local_addr().unwrap();
    let log = dir.path().join("collision.log");
    let status = common::ServerProcess::spawn(
        Command::new(BIN)
            .args([
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                &addr.port().to_string(),
            ])
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        std::fs::File::create(&log).unwrap(),
    )
    .wait_for_exit(Duration::from_secs(30), &log);
    let err = std::fs::read_to_string(&log).unwrap();
    assert!(!status.success(), "{err}");
    assert!(err.contains(&format!("binding {addr}")), "{err}");
}

#[test]
fn ignores_unrelated_startup_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = holder.local_addr().unwrap();
    let (child, port) = common::ServerProcess::start(
        Command::new("sh")
            .args(["-c", "printf '%s\\n' \"$1\" >&2; shift; exec \"$@\"", "sh"])
            .arg(format!("2026-01-01T00:00:00Z  INFO wrapper: Sparkles test listening on http://{addr}/ (UI at /ui/), opening 0 datasets"))
            .args([BIN, "serve", "--host", "127.0.0.1", "--port", "0"])
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env("RUST_LOG", "info")
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        &dir.path().join("server.log"),
    );
    assert_ne!(port, addr.port());
    let mut server = Server {
        child,
        base: format!("http://127.0.0.1:{port}"),
    };
    assert_eq!(settled(&mut server).0, 200);
}

#[test]
fn port_zero_works_on_ipv6_loopback() {
    match std::net::TcpListener::bind("[::1]:0") {
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) =>
        {
            return;
        }
        Err(e) => panic!("cannot probe IPv6 loopback support: {e}"),
    }
    let dir = tempfile::tempdir().unwrap();
    for (index, host) in ["::1", "[::1]"].into_iter().enumerate() {
        let (child, port) = common::ServerProcess::start(
            Command::new(BIN)
                .args(["serve", "--host", host, "--port", "0"])
                .arg("--data-dir")
                .arg(dir.path().join(index.to_string()))
                .env("RUST_LOG", "info")
                .env_remove("SPARKLES_AUTH_CONFIG")
                .env_remove("SPARKLES_BACKUP_CONFIG"),
            &dir.path().join("server.log"),
        );
        let mut server = Server {
            child,
            base: format!("http://[::1]:{port}"),
        };
        assert_eq!(settled(&mut server).0, 200);
    }
}

#[test]
fn metrics_logs_the_assigned_port() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let mut server = start(
        &dir.path().join("data"),
        &["--metrics-addr", "127.0.0.1:0"],
        &log,
    );
    assert_eq!(settled(&mut server).0, 200);
    let text = std::fs::read_to_string(log).unwrap();
    let metrics = text
        .lines()
        .find_map(|line| line.split_once("metrics at ").map(|(_, url)| url))
        .expect("expected a metrics URL in the server log");
    assert!(
        !metrics.contains(":0/"),
        "metrics reported an unassigned port: {metrics}"
    );
    assert_eq!(get(metrics).unwrap().0, 200);
}

#[test]
fn waiting_for_an_expected_exit_times_out_and_reaps_a_live_child() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let child = common::ServerProcess::spawn(
        Command::new("sleep").arg("30"),
        std::fs::File::create(&log).unwrap(),
    );
    let pid = child.id();
    let timeout = std::panic::catch_unwind(|| child.wait_for_exit(Duration::from_millis(50), &log));
    assert!(timeout.is_err());
    assert!(
        !Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success(),
        "the child survived the timeout"
    );
}

#[test]
fn listener_startup_failure_includes_a_diagnostic_written_just_before_exit() {
    use std::io::Write;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let mut writer = std::fs::File::create(&log).unwrap();
    let reader = std::fs::File::open(&log).unwrap();

    let failure = std::panic::catch_unwind(move || {
        common::wait_for_listener(reader, || {
            // The first read has reached EOF, and the child then logs its error and exits.
            writeln!(writer, "last diagnostic").unwrap();
            Ok(Some(ExitStatus::from_raw(23 << 8)))
        })
    })
    .expect_err("the failed child should stop listener discovery");
    let message = failure.downcast_ref::<String>().unwrap();
    assert!(message.contains("23") && message.contains("last diagnostic"));
}

#[test]
fn startup_readiness_event_keeps_sparkles_startup_json_target() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("startup.json.log");
    let mut child = common::ServerProcess::spawn(
        Command::new(BIN)
            .args([
                "--log-format",
                "json",
                "serve",
                "--host",
                "127.0.0.1",
                "--port",
                "0",
            ])
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env("RUST_LOG", "warn,sparkles::startup=info")
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG"),
        std::fs::File::create(&log).unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let readiness = loop {
        let text = std::fs::read_to_string(&log).unwrap();
        let records: Vec<J> = text
            .lines()
            .filter_map(|line| serde_json::from_str::<J>(line).ok())
            .collect();
        if let Some(record) = records.into_iter().find(|record| {
            record["fields"]["message"]
                .as_str()
                .is_some_and(|msg| msg.starts_with("datasets opened in "))
        }) {
            break record;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "sparkles serve exited before logging dataset readiness:\n{text}"
        );
        assert!(
            Instant::now() < deadline,
            "timed out waiting for dataset readiness event:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(readiness["target"], "sparkles::startup", "{readiness}");
    assert_eq!(readiness["level"], "INFO", "{readiness}");
    drop(child);
}

#[test]
#[cfg(unix)]
fn deployment_reopens_after_drain_and_excludes_a_second_writer() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let file = dir.path().join("deployment.json");
    let settings = dir.path().join("settings.json");
    std::fs::write(&settings, "{}").unwrap();
    let args = ["--deployment", file.to_str().unwrap()];
    for watch in [true, false] {
        std::fs::write(
            &file,
            serde_json::json!({
                "version": 1, "server": {
                    "data": data, "settings": settings, "watchConfig": watch,
                    "readiness": "requireAll", "shutdownGrace": 1
                },
                "datasets": [{"name":"demo","storage":{"persistent":dir.path().join("demo")}}]
            })
            .to_string(),
        )
        .unwrap();
        let dry = common::serve()
            .args(args)
            .arg("--dry-run")
            .output()
            .unwrap();
        assert!(
            dry.status.success(),
            "{}",
            String::from_utf8_lossy(&dry.stderr)
        );
        let plan: J = serde_json::from_slice(&dry.stdout).unwrap();
        assert_eq!(plan["server"]["watchConfig"], watch);
        assert_eq!(plan["server"]["port"], 0);
        assert_eq!(plan["server"]["shutdownGrace"], 1.0);
        if watch {
            assert!(!data.exists());
            assert!(!dir.path().join("demo").exists());
        }
        let log = dir.path().join(format!("server-{watch}.log"));
        let mut server = start(&data, &args, &log);
        assert_eq!(settled(&mut server).0, 200);
        assert_eq!(
            get(&format!("{}/api/v1/server/live", server.base))
                .unwrap()
                .0,
            200
        );
        let mut other = common::ServerProcess::spawn(
            common::serve().args(args),
            std::fs::File::create(dir.path().join("second.log")).unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(exit) = other.try_wait().unwrap() {
                assert!(!exit.success());
                break;
            }
            assert!(Instant::now() < deadline, "second writer was admitted");
            std::thread::sleep(Duration::from_millis(50));
        }
        let began = Instant::now();
        assert!(sigterm(&mut server).success());
        assert!(began.elapsed() < Duration::from_secs(16));
        assert_eq!(
            std::fs::read_to_string(log).unwrap().contains("watching "),
            watch
        );
    }
}

#[test]
fn deployment_prefix_limits_match_dry_run_and_startup() {
    for (limit, count, allowed) in [(2000, 1001, true), (1, 2, false)] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let settings = dir.path().join("settings.json");
        let file = dir.path().join("deployment.json");
        let log = dir.path().join("serve.log");
        let prefixes: serde_json::Map<_, _> = (0..count)
            .map(|i| {
                (
                    format!("custom{i}"),
                    J::from(format!("https://example.org/{i}/")),
                )
            })
            .collect();
        std::fs::write(
            &settings,
            serde_json::json!({"defaults":{"prefixes":prefixes}}).to_string(),
        )
        .unwrap();
        std::fs::write(
            &file,
            serde_json::json!({
                "version":1, "server":{"data":data, "settings":settings, "maxPrefixes":limit},
                "datasets":[{"name":"test", "storage":"memory"}]
            })
            .to_string(),
        )
        .unwrap();
        let args = ["--deployment", file.to_str().unwrap()];
        let dry = common::serve()
            .args(args)
            .arg("--dry-run")
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&dry.stderr);
        assert_eq!(dry.status.success(), allowed, "{limit}: {message}");
        assert!(!data.exists());
        if allowed {
            let plan: J = serde_json::from_slice(&dry.stdout).unwrap();
            assert_eq!(plan["server"]["maxPrefixes"], limit);
            let mut s = start(&data, &args, &log);
            assert_eq!(settled(&mut s).0, 200);
        } else {
            assert!(message.contains("invalid settings"), "{message}");
            let child = common::ServerProcess::spawn(
                common::serve().args(args),
                std::fs::File::create(&log).unwrap(),
            );
            assert!(!child.wait_for_exit(Duration::from_secs(10), &log).success());
            let message = std::fs::read_to_string(&log).unwrap();
            assert!(message.contains("invalid settings"), "{message}");
            assert!(!data.exists());
        }
    }
}

#[test]
fn deployment_limits_reach_the_running_server() {
    use std::io::{BufRead, BufReader, Read, Write};

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("deployment.json");
    std::fs::write(
        &file,
        r#"{
        "version":1,
        "server":{"maxRows":123,"maxUpdateBodyMb":1,"cacheMb":9,"totalQueryMemoryMb":64},
        "datasets":[{"name":"test","storage":"memory"}],
        "locked":["maxUpdateBodyMb"]
    }"#,
    )
    .unwrap();
    let mut s = start(
        &dir.path().join("data"),
        &["--deployment", file.to_str().unwrap(), "--max-rows", "456"],
        &dir.path().join("serve.log"),
    );
    assert_eq!(settled(&mut s).0, 200);
    let (_, status) = get(&format!("{}/api/v1/server", s.base)).unwrap();
    assert_eq!(status["limits"]["maxRows"], 456, "{status}");
    assert_eq!(status["limits"]["maxUpdateBodyBytes"], 1 << 20);
    let (_, memory) = get(&format!("{}/api/v1/server/memory", s.base)).unwrap();
    assert_eq!(memory["pool"]["capacityBytes"], 64 << 20);
    assert_eq!(memory["caches"]["block"]["capacityBytes"], 9 << 20);

    // The server rejects a declared oversize before reading any bytes. Wait for
    // that decision instead of racing the response with a large HTTP/1.1 write.
    let len = (1 << 20) + 1;
    let host = s.base.strip_prefix("http://").unwrap();
    let mut stream = std::net::TcpStream::connect(host).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "POST /test/update HTTP/1.1\r\nHost: {host}\r\n\
         Content-Type: application/sparql-update\r\nContent-Length: {len}\r\n\
         Expect: 100-continue\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 413 "), "{status:?}");

    // With no declared length the server must count the full limit plus one.
    let oversized = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/test/update", s.base))
        .header("content-type", "application/sparql-update")
        .body(reqwest::blocking::Body::new(
            std::io::repeat(b' ').take(len),
        ))
        .send()
        .unwrap();
    assert_eq!(oversized.status(), 413);
}

#[cfg(feature = "auth")]
#[test]
fn serve_and_ping_without_system_roots() {
    let dir = tempfile::tempdir().unwrap();
    let mut serve = common::serve();
    serve
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
    #[cfg(feature = "otel")]
    serve
        .args(["--otel", "--otel-logs"])
        .env("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:1")
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
        .env("OTEL_EXPORTER_OTLP_TIMEOUT", "100");
    let (_child, port) = common::ServerProcess::start(&mut serve, &dir.path().join("serve.log"));
    common::wait_ready(port);
    let ping = || {
        let mut cmd = common::cli();
        cmd.args([
            "server",
            "ready",
            "--server",
            &format!("http://127.0.0.1:{port}"),
        ])
        .env_remove("SSL_CERT_FILE")
        .env_remove("SSL_CERT_DIR");
        cmd
    };
    let ready = ping().output().unwrap();
    assert!(ready.status.success(), "{ready:?}");
    #[cfg(target_os = "linux")]
    for empty in [false, true] {
        let file = dir.path().join("private.pem");
        if empty {
            std::fs::write(&file, []).unwrap();
        }
        let failed = ping().env("SSL_CERT_FILE", &file).output().unwrap();
        assert!(!failed.status.success(), "{failed:?}");
    }
}

/// The segment tier opens at startup without a request to its bucket, and a file that
/// does not parse stops the server.
#[cfg(feature = "backup")]
#[test]
fn a_segment_tier_opens_with_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("keys.json");
    std::fs::write(
        &keys,
        r#"{"accessKeyId":"test-access","secretAccessKey":"test-secret"}"#,
    )
    .unwrap();
    let id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10";
    let config = dir.path().join("tier.toml");
    std::fs::write(
        &config,
        format!(
            "version = 1\ncache_mb = 64\n[backend]\ntype = \"s3\"\nid = \"{id}\"\n\
             bucket = \"segments\"\nendpoint = \"http://127.0.0.1:1\"\nallow_http = true\n\
             credentials = {{ source = \"file\", path = {:?} }}\n",
            keys.display().to_string()
        ),
    )
    .unwrap();
    let data = dir.path().join("data");
    let flag = ["--segment-tier-config", config.to_str().unwrap()];
    let mut s = start(&data, &flag, &dir.path().join("serve.log"));
    assert_eq!(settled(&mut s).0, 200);
    let r = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}/api/v1/datasets?dbName=m&dbType=mem", s.base))
        .send()
        .unwrap();
    assert!(r.status().is_success(), "{r:?}");
    let (code, j) = get(&format!("{}/api/v1/datasets/m/tiering", s.base)).unwrap();
    assert_eq!(code, 200, "{j}");
    assert_eq!(j["blocker"], "memory", "{j}");
    assert_eq!(j["cache"]["backend"], id, "{j}");
    assert!(data.join("segment-cache/cache.json").is_file());
    drop(s);

    std::fs::write(&config, "version = 1\n").unwrap();
    let out = common::serve()
        .arg("--data-dir")
        .arg(&data)
        .args(flag)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("tier.toml"), "{err}");
}

/// A source import root must not expose the server's own files (spec C30, Phase 3A).
#[cfg(unix)]
#[test]
fn unsafe_source_roots_stop_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let data = base.join("data");
    let attached = base.join("attached");
    let inside = data.join("imports");
    std::fs::create_dir_all(&inside).unwrap();
    std::fs::create_dir(&attached).unwrap();
    for root in [Path::new("/"), &base, &data, &inside, &attached] {
        let out = Command::new(BIN)
            .args(["serve", "--port", "0", "--data-dir"])
            .arg(&data)
            .arg("--mount")
            .arg(format!("ds={}", attached.join("db").display()))
            .arg("--source-file-root")
            .arg(root)
            .env_remove("SPARKLES_AUTH_CONFIG")
            .env_remove("SPARKLES_BACKUP_CONFIG")
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{root:?} was accepted");
        assert!(error.contains("source-file-root"), "{root:?}: {error}");
    }
}

#[test]
fn deployment_legacy_locks_are_pins_and_cannot_mix_spellings() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("legacy.json");
    let legacy = r#"{"version":1,"server":{"maxRows":12},"locked":["maxRows"]}"#;
    std::fs::write(&file, legacy).unwrap();
    let check = |args: &[&str]| {
        common::serve()
            .arg("--dry-run")
            .arg("--deployment")
            .arg(&file)
            .args(args)
            .output()
            .unwrap()
    };
    let result = check(&[]);
    assert!(result.status.success(), "{}", common::stderr(&result));
    let plan: J = serde_json::from_slice(&result.stdout).unwrap();
    assert!(plan.get("locked").is_none());
    assert_eq!(plan["pinned"], serde_json::json!(["maxRows"]));
    assert_eq!(
        plan["provenance"]["pinned"],
        format!("config:{}", file.display())
    );
    assert!(!check(&["--max-rows", "4"]).status.success());
    let pins = dir.path().join("pins.json");
    std::fs::write(&pins, r#"{"version":1,"pinned":[]}"#).unwrap();
    let mixed = check(&["--config", pins.to_str().unwrap()]);
    assert!(!mixed.status.success());
    let error = common::stderr(&mixed);
    assert!(error.contains("legacy.json") && error.contains("pins.json"));
    std::fs::write(&file, r#"{"version":1,"locked":[],"pinned":[]}"#).unwrap();
    assert!(!check(&[]).status.success());
}
