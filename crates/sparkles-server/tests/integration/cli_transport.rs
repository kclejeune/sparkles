//! The connection limits of `serve`: a slow request head, a peer over its cap, and the
//! metrics that tell them apart from refused requests.

use crate::common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

fn metric(port: u16, name: &str) -> f64 {
    let text = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://127.0.0.1:{port}/$/metrics"))
        .send()
        .unwrap()
        .text()
        .unwrap();
    text.lines()
        .find_map(|l| l.strip_prefix(name)?.trim().parse().ok())
        .unwrap_or_else(|| panic!("{name} is missing:\n{text}"))
}

/// Read until the server closes the connection.
fn closed(mut s: TcpStream) -> Vec<u8> {
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut out = Vec::new();
    if let Err(e) = s.read_to_end(&mut out) {
        assert_eq!(e.kind(), std::io::ErrorKind::ConnectionReset, "{e}");
    }
    out
}

#[test]
fn serve_limits_connections() {
    let dir = tempfile::tempdir().unwrap();
    let (_child, port) = common::ServerProcess::start(
        common::serve()
            .arg("--data")
            .arg(dir.path().join("data"))
            .args(["--http-header-timeout", "2"])
            .args(["--max-connections-per-peer", "3"]),
        &dir.path().join("serve.log"),
    );
    let connect = || TcpStream::connect(("127.0.0.1", port)).unwrap();
    let t0 = Instant::now();
    let mut slow = connect();
    slow.write_all(b"GET /$/ping HTTP/1.1\r\nHost:").unwrap();
    closed(slow);
    assert!(t0.elapsed() >= Duration::from_secs(1));
    let timed_out = "sparkles_http_connections_closed_total{reason=\"header_timeout\"}";
    assert!(metric(port, timed_out) >= 1.0);

    let held: Vec<TcpStream> = (0..3).map(|_| connect()).collect();
    assert_eq!(closed(connect()), b"");
    drop(held);
    // the refusal is a connection's, not a request's
    let t0 = Instant::now();
    let refused = loop {
        // the dropped connections may still count for a moment
        let r = std::panic::catch_unwind(|| {
            metric(
                port,
                "sparkles_http_connections_refused_total{limit=\"peer\"}",
            )
        });
        match r {
            Ok(n) => break n,
            Err(_) => assert!(t0.elapsed() < Duration::from_secs(20), "never answered"),
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(refused >= 1.0);
}
