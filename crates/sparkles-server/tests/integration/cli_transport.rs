//! The connection limits of `serve` and the metrics that distinguish them from refused requests.

use crate::common;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn metrics(url: &str) -> impl Fn(&str) -> u64 + '_ {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    move |name| {
        let text = client.get(url).send().unwrap().text().unwrap();
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.trim().parse().ok())
            .unwrap_or_else(|| panic!("{name} is missing:\n{text}"))
    }
}

fn connect(port: u16) -> TcpStream {
    let s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s
}

/// HEAD leaves no body to read before the next request on this socket.
fn ping(mut s: &TcpStream) {
    s.write_all(b"HEAD /$/ping HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();
    let mut reader = BufReader::new(s);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut head).unwrap(), 0, "{head}");
    }
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
}

#[test]
fn serve_times_out_dripping_headers_while_answering_other_clients() {
    let dir = tempfile::tempdir().unwrap();
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .arg("--data")
            .arg(dir.path().join("data"))
            .args(["--http-header-timeout", "0.5", "--http-idle-timeout", "0"]),
        &dir.path().join("serve.log"),
    );
    common::wait_ready(port);
    let url = format!("http://127.0.0.1:{port}/$/metrics");
    let metric = metrics(&url);
    let timed_out = "sparkles_http_connections_closed_total{reason=\"header_timeout\"}";
    // The first request also has a transport deadline. On a reused connection
    // only Hyper's HTTP/1 header timer can close the unfinished request.
    for reused in [false, true] {
        let before = metric(timed_out);
        let mut slow = connect(port);
        if reused {
            ping(&slow);
        }
        let start = Instant::now();
        slow.write_all(b"GET /$/ping HTTP/1.1\r\nHost: localhost\r\nX-Test: ")
            .unwrap();
        slow.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut drips = 0;
        loop {
            match slow.read(&mut [0]) {
                Ok(0) => break,
                Err(e) if e.kind() == ErrorKind::ConnectionReset => break,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                other => panic!("unexpected response to incomplete headers: {other:?}"),
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "headers never timed out"
            );
            if let Err(e) = slow.write_all(b"x") {
                assert!(matches!(
                    e.kind(),
                    ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                ));
                break;
            }
            drips += 1;
            if drips == 1 {
                ping(&connect(port));
            }
        }
        let elapsed = start.elapsed();
        assert!(
            drips >= 2 && elapsed >= Duration::from_millis(400),
            "reused={reused}, {drips} writes in {elapsed:?}"
        );
        assert_eq!(metric(timed_out), before + 1);
        ping(&connect(port));
    }
}

fn check_connection_cap(flag: &str, limit: &str) {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("serve.log");
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .arg("--data")
            .arg(dir.path().join("data"))
            .args(["--metrics-addr", "127.0.0.1:0", flag, "2"]),
        &log,
    );
    common::wait_ready(port);
    // The metrics listener has its own allowance, even when the main one is full.
    let text = std::fs::read_to_string(log).unwrap();
    let url = text
        .lines()
        .find_map(|line| line.split_once("metrics at ").map(|(_, url)| url))
        .expect("expected a metrics URL in the server log");
    let metric = metrics(url);
    let wait_open = |expected| {
        let start = Instant::now();
        while metric("sparkles_http_connections") != expected {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "expected {expected} open connections"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_open(0);
    let a = connect(port);
    let b = connect(port);
    ping(&a);
    ping(&b);
    wait_open(2);
    let refused = format!("sparkles_http_connections_refused_total{{limit=\"{limit}\"}}");
    let before = metric(&refused);
    match connect(port).read(&mut [0]) {
        Ok(0) => {}
        Err(e) if e.kind() == ErrorKind::ConnectionReset => {}
        other => panic!("expected an immediate close over {flag}: {other:?}"),
    }
    assert_eq!(metric(&refused), before + 1);
    ping(&a);
    drop(b);
    wait_open(1);
    let replacement = connect(port);
    ping(&replacement);
    wait_open(2);
}

#[test]
fn serve_limits_total_connections() {
    check_connection_cap("--max-connections", "total");
}

#[test]
fn serve_limits_connections_per_peer() {
    check_connection_cap("--max-connections-per-peer", "peer");
}
