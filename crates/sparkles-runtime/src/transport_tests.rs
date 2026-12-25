use super::*;
use std::net::SocketAddr;
use std::time::Instant as Clock;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

/// Limits that count loopback peers and whose deadlines are out of a test's way.
fn limits() -> Limits {
    Limits {
        count_loopback: true,
        header_timeout: Some(Duration::from_secs(60)),
        idle_timeout: Some(Duration::from_secs(60)),
        ..Limits::default()
    }
}

struct Server {
    addr: SocketAddr,
    stats: Arc<Stats>,
    stop: Option<oneshot::Sender<()>>,
    done: tokio::task::JoinHandle<io::Result<()>>,
}

/// `/` answers at once with the peer's address, `/slow` after 600 ms.
async fn start_exempting(limits: Limits, exempt: Exempt) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::<Stats>::default();
    let app = Router::new()
        .route(
            "/",
            axum::routing::get(|ConnectInfo(p): ConnectInfo<Peer>| async move {
                p.tcp_addr().unwrap().ip().to_string()
            }),
        )
        .route(
            "/slow",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_millis(600)).await;
                "slow"
            }),
        );
    let l = Plain::new(listener, Admission::new(&limits, stats.clone(), exempt));
    let (stop, stopped) = oneshot::channel::<()>();
    let counts = stats.clone();
    let done = tokio::spawn(async move {
        let shutdown = async move {
            let _ = stopped.await;
        };
        serve(l, app, limits, counts, shutdown).await
    });
    Server {
        addr,
        stats,
        stop: Some(stop),
        done,
    }
}

async fn start(limits: Limits) -> Server {
    start_exempting(limits, Box::new(|_| false)).await
}

impl Server {
    async fn connect(&self) -> TcpStream {
        TcpStream::connect(self.addr).await.unwrap()
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// Wait until `n` connections are open.
    async fn wait_open(&self, n: usize) {
        let t0 = Clock::now();
        while self.stats.open() != n {
            assert!(
                t0.elapsed() < Duration::from_secs(10),
                "{} connections open instead of {n}",
                self.stats.open()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

const GET: &[u8] = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";

/// Send a request on a kept-alive connection and read its answer.
async fn ask(s: &mut TcpStream) -> String {
    s.write_all(GET).await.unwrap();
    let mut out = Vec::new();
    while !out.ends_with(b"127.0.0.1") {
        let mut buf = [0; 1024];
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0, "closed after {:?}", String::from_utf8_lossy(&out));
        out.extend_from_slice(&buf[..n]);
    }
    String::from_utf8(out).unwrap()
}

/// Everything the server sends until it closes the connection (a reset counts).
async fn until_closed(s: &mut TcpStream) -> String {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(20), s.read_to_end(&mut out))
        .await
        .expect("the server left the connection open");
    String::from_utf8(out).unwrap()
}

#[tokio::test]
async fn a_slow_request_head_is_cut_off() {
    let s = start(Limits {
        header_timeout: Some(Duration::from_millis(300)),
        ..limits()
    })
    .await;
    // one connection sends nothing, one a part of a head, and one the start of the
    // HTTP/2 preface, which is read before a protocol is chosen
    for sent in [&b""[..], b"GET / HTTP/1.1\r\nHost: a\r\nX-", b"PRI * HTTP"] {
        let mut c = s.connect().await;
        c.write_all(sent).await.unwrap();
        let t0 = Clock::now();
        until_closed(&mut c).await;
        assert!(t0.elapsed() >= Duration::from_millis(200), "{sent:?}");
    }
    assert_eq!(s.stats.closed(Closed::Header), 3);
    s.wait_open(0).await;
    // a header at a time does not extend the deadline
    let mut c = s.connect().await;
    c.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    let t0 = Clock::now();
    while c.write_all(b"X-A: b\r\n").await.is_ok() {
        assert!(t0.elapsed() < Duration::from_secs(10), "never cut off");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // a request that takes longer than the deadline is answered
    let r = reqwest::get(s.url("/slow")).await.unwrap();
    assert_eq!(r.text().await.unwrap(), "slow");
}

/// Before its first request a connection has both deadlines. The shorter one closes it and
/// is the reason that is counted.
#[tokio::test]
async fn the_shorter_deadline_closes_a_new_connection() {
    let (short, long) = (Duration::from_millis(300), Duration::from_secs(60));
    for (header_timeout, idle_timeout, why) in [
        (Some(short), Some(long), Closed::Header),
        (Some(long), Some(short), Closed::Idle),
        (Some(short), Some(short), Closed::Header),
        (Some(short), None, Closed::Header),
        (None, Some(short), Closed::Idle),
    ] {
        let case = format!("header {header_timeout:?}, idle {idle_timeout:?}");
        let limits = Limits {
            header_timeout,
            idle_timeout,
            ..limits()
        };
        // the deadline that `connection` schedules is the one that the check enforces
        let activity = Activity::new();
        let at = |d: Duration| activity.check(&limits, activity.opened + d);
        let due = Check::Wait(activity.opened + short);
        assert_eq!(first_deadline(&limits), (Some(short), why), "{case}");
        assert_eq!(at(Duration::ZERO), due, "{case}");
        assert_eq!(at(short), Check::Expired(why), "{case}");

        let s = start(limits).await;
        for sent in [&b""[..], b"GET / HTTP/1.1\r\nHost: a\r\nX-"] {
            let mut c = s.connect().await;
            c.write_all(sent).await.unwrap();
            let t0 = Clock::now();
            until_closed(&mut c).await;
            assert!(t0.elapsed() >= Duration::from_millis(200), "{case}");
        }
        s.wait_open(0).await;
        for reason in [Closed::Header, Closed::Idle, Closed::Ping] {
            let n = if reason == why { 2 } else { 0 };
            assert_eq!(s.stats.closed(reason), n, "{case}: {reason:?}");
        }
    }
}

#[tokio::test]
async fn without_deadlines_a_silent_connection_stays_open() {
    let s = start(Limits {
        header_timeout: None,
        idle_timeout: None,
        ..limits()
    })
    .await;
    let mut c = s.connect().await;
    let wait = Duration::from_millis(500);
    let read = tokio::time::timeout(wait, c.read_u8()).await;
    assert!(read.is_err(), "{read:?}");
    ask(&mut c).await;
    let read = tokio::time::timeout(wait, c.read_u8()).await;
    assert!(read.is_err(), "{read:?}");
    ask(&mut c).await;
    assert_eq!(s.stats.closed(Closed::Header), 0);
    assert_eq!(s.stats.closed(Closed::Idle), 0);
}

/// The head of a later request on the connection has Hyper's deadline.
#[tokio::test]
async fn hyper_times_the_next_head() {
    let s = start(Limits {
        header_timeout: Some(Duration::from_millis(300)),
        ..limits()
    })
    .await;
    let mut c = s.connect().await;
    ask(&mut c).await;
    c.write_all(b"GET / HTTP/1.1\r\nHost:").await.unwrap();
    until_closed(&mut c).await;
    assert_eq!(s.stats.closed(Closed::Header), 1);
    // between requests, it is the connection that was idle
    let mut c = s.connect().await;
    ask(&mut c).await;
    until_closed(&mut c).await;
    assert_eq!(s.stats.closed(Closed::Header), 1);
    assert_eq!(s.stats.closed(Closed::Idle), 1);
}

#[tokio::test]
async fn an_idle_connection_closes_and_a_busy_one_does_not() {
    let s = start(Limits {
        idle_timeout: Some(Duration::from_millis(300)),
        ..limits()
    })
    .await;
    let mut c = s.connect().await;
    // requests that keep coming keep it open past the limit
    for _ in 0..5 {
        assert!(ask(&mut c).await.starts_with("HTTP/1.1 200"));
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    until_closed(&mut c).await;
    // a request in flight is not idle, over either version
    for client in [
        reqwest::Client::builder().http1_only(),
        reqwest::Client::builder().http2_prior_knowledge(),
    ] {
        let client = client.build().unwrap();
        let r = client.get(s.url("/slow")).send().await.unwrap();
        assert_eq!(r.text().await.unwrap(), "slow");
        // the client keeps the connection in its pool, and the server closes it
        s.wait_open(0).await;
    }
    assert_eq!(s.stats.closed(Closed::Idle), 3);
    assert_eq!(s.stats.closed(Closed::Header), 0);
}

#[tokio::test]
async fn connections_over_the_cap_are_refused() {
    let s = start(Limits {
        max_connections: Some(2),
        max_per_peer: None,
        ..limits()
    })
    .await;
    let (mut a, mut b) = (s.connect().await, s.connect().await);
    ask(&mut a).await;
    ask(&mut b).await;
    assert_eq!(until_closed(&mut s.connect().await).await, "");
    assert_eq!(s.stats.refused(Refused::Total), 1);
    assert_eq!(s.stats.refused(Refused::Peer), 0);
    // the others go on, and a closed one makes room
    ask(&mut a).await;
    drop(b);
    s.wait_open(1).await;
    ask(&mut s.connect().await).await;
    assert_eq!(s.stats.accepted(), 3);
}

#[tokio::test]
async fn a_peer_over_its_cap_is_refused() {
    let two = Limits {
        max_per_peer: Some(2),
        ..limits()
    };
    let s = start(two.clone()).await;
    let (mut a, mut b) = (s.connect().await, s.connect().await);
    ask(&mut a).await;
    ask(&mut b).await;
    assert_eq!(until_closed(&mut s.connect().await).await, "");
    assert_eq!(s.stats.refused(Refused::Peer), 1);
    assert_eq!(s.stats.refused(Refused::Total), 0);
    drop(a);
    s.wait_open(1).await;
    ask(&mut s.connect().await).await;
    // neither a trusted proxy nor, by default, a loopback peer is limited
    let default = Limits {
        count_loopback: false,
        ..two.clone()
    };
    for s in [
        start_exempting(two, Box::new(|ip| ip.is_loopback())).await,
        start(default).await,
    ] {
        let mut open = Vec::new();
        for _ in 0..4 {
            let mut c = s.connect().await;
            ask(&mut c).await;
            open.push(c);
        }
        assert_eq!(s.stats.open(), 4);
        assert_eq!(s.stats.refused(Refused::Peer), 0);
    }
}

#[test]
fn peers_are_counted_by_network() {
    let stats = Arc::<Stats>::default();
    let one = Limits {
        max_per_peer: Some(1),
        ..limits()
    };
    let a = Admission::new(&one, stats.clone(), Box::new(|_| false));
    let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
    let v4 = a.admit(ip("192.0.2.1")).unwrap();
    // the same address, mapped into IPv6
    assert!(a.admit(ip("::ffff:192.0.2.1")).is_none());
    let _other = a.admit(ip("192.0.2.2")).unwrap();
    let _v6 = a.admit(ip("2001:db8:0:1::1")).unwrap();
    assert!(a.admit(ip("2001:db8:0:1::2")).is_none());
    let _net = a.admit(ip("2001:db8:0:2::1")).unwrap();
    // the Unix socket has no address
    let _unix = (a.admit(None).unwrap(), a.admit(None).unwrap());
    assert_eq!(a.0.peers.lock().len(), 4);
    drop(v4);
    // nothing is kept for a peer without connections
    assert_eq!(a.0.peers.lock().len(), 3);
    assert!(a.admit(ip("192.0.2.1")).is_some());
    assert_eq!(stats.open(), 5);
}

#[tokio::test]
async fn large_heads_are_refused() {
    let s = start(Limits {
        max_headers: 4,
        max_header_bytes: 8 << 10,
        ..limits()
    })
    .await;
    let many = "X-A: b\r\n".repeat(5);
    let long = format!("X-A: {}\r\n", "b".repeat(9 << 10));
    for headers in [many, long] {
        let mut c = s.connect().await;
        let head = format!("GET / HTTP/1.1\r\nHost: a\r\n{headers}\r\n");
        c.write_all(head.as_bytes()).await.unwrap();
        let mut answer = [0; 12];
        c.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 431");
    }
    ask(&mut s.connect().await).await;
}

#[tokio::test]
async fn http2_shares_a_connection() {
    let s = start(limits()).await;
    let client = reqwest::Client::builder()
        .http2_prior_knowledge()
        .build()
        .unwrap();
    let r = client.get(s.url("/")).send().await.unwrap();
    assert_eq!(r.version(), reqwest::Version::HTTP_2);
    assert_eq!(r.text().await.unwrap(), "127.0.0.1");
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..20 {
        let r = client.get(s.url("/slow")).send();
        all.spawn(async move { r.await.unwrap().text().await.unwrap() });
    }
    while let Some(r) = all.join_next().await {
        assert_eq!(r.unwrap(), "slow");
    }
    assert_eq!(s.stats.accepted(), 1);
}

/// The response that opens a WebSocket over HTTP/2 ends at once, and Hyper does not say
/// when the stream it opened ends.
#[tokio::test]
async fn an_http2_tunnel_has_no_idle_limit() {
    let limits = Limits {
        idle_timeout: Some(Duration::from_millis(10)),
        ..limits()
    };
    let later = Instant::now() + Duration::from_secs(1);
    let activity = Arc::new(Activity::new());
    let request = activity.begin(hyper::Version::HTTP_2);
    assert!(matches!(activity.check(&limits, later), Check::Wait(_)));
    drop(request);
    let expired = Check::Expired(Closed::Idle);
    assert_eq!(activity.check(&limits, later), expired);
    activity.tunnel.store(true, Ordering::Release);
    assert_eq!(activity.check(&limits, later), Check::Off);
}

/// A response that Hyper has taken whole, with a client that reads it for longer than the
/// idle limit, arrives complete.
#[tokio::test]
async fn a_slow_reader_is_not_idle() {
    const SIZE: usize = 24 << 20;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::<Stats>::default();
    let limits = Limits {
        idle_timeout: Some(Duration::from_millis(500)),
        ..limits()
    };
    let app = Router::new().route("/", axum::routing::get(|| async { vec![b'x'; SIZE] }));
    let admission = Admission::new(&limits, stats.clone(), Box::new(|_| false));
    let l = Plain::new(listener, admission);
    tokio::spawn(serve(l, app, limits, stats, std::future::pending()));
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_all(GET).await.unwrap();
    let (mut got, mut buf) = (0, vec![0; 1 << 20]);
    let t0 = Clock::now();
    while got < SIZE {
        let n = c.read(&mut buf).await.unwrap();
        assert!(n > 0, "cut off after {got} bytes");
        got += n;
        // about two seconds in all, whatever the size of a read
        let due = Duration::from_secs(2).mul_f64(got as f64 / SIZE as f64);
        tokio::time::sleep(due.saturating_sub(t0.elapsed())).await;
    }
}

#[tokio::test]
async fn shutdown_finishes_requests_and_closes_idle_connections() {
    let mut s = start(limits()).await;
    let mut idle = s.connect().await;
    ask(&mut idle).await;
    let _silent = s.connect().await;
    let url = s.url("/slow");
    let slow = tokio::spawn(async move { reqwest::get(url).await.unwrap().text().await.unwrap() });
    s.wait_open(3).await;
    // the request is in its handler
    tokio::time::sleep(Duration::from_millis(200)).await;
    s.stop.take().unwrap().send(()).unwrap();
    assert_eq!(slow.await.unwrap(), "slow");
    until_closed(&mut idle).await;
    tokio::time::timeout(Duration::from_secs(10), s.done)
        .await
        .expect("a connection held the shutdown up")
        .unwrap()
        .unwrap();
    assert!(TcpStream::connect(s.addr).await.is_err());
}

#[test]
fn metrics_name_the_limit() {
    let stats = Stats::default();
    stats.refused[Refused::Peer as usize].store(3, Ordering::Relaxed);
    stats.count_closed(Closed::Idle);
    let mut o = String::new();
    stats.render_metrics(&mut o);
    for line in [
        "sparkles_http_connections 0",
        "sparkles_http_connections_accepted_total 0",
        "sparkles_http_connections_refused_total{limit=\"total\"} 0",
        "sparkles_http_connections_refused_total{limit=\"peer\"} 3",
        "sparkles_http_connections_closed_total{reason=\"header_timeout\"} 0",
        "sparkles_http_connections_closed_total{reason=\"idle\"} 1",
        "sparkles_http_connections_closed_total{reason=\"ping_timeout\"} 0",
    ] {
        assert!(o.lines().any(|l| l == line), "{line}\n{o}");
    }
}

#[test]
fn flags_and_defaults_agree() {
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        transport: TransportArgs,
    }
    let parse = |args: &[&str]| {
        Cli::try_parse_from([&["serve"][..], args].concat()).map(|c| c.transport.limits())
    };
    let default = format!("{:?}", Limits::default());
    assert_eq!(format!("{:?}", parse(&[]).unwrap()), default);
    let off = parse(&[
        "--max-connections=0",
        "--max-connections-per-peer=0",
        "--http-header-timeout=0",
        "--http-idle-timeout=0",
        "--http2-ping-interval=0",
    ])
    .unwrap();
    assert_eq!(off.max_connections, None);
    assert_eq!(off.max_per_peer, None);
    assert_eq!(off.header_timeout, None);
    assert_eq!(off.idle_timeout, None);
    assert_eq!(off.h2_ping_interval, None);
    // a cap that was asked for holds for loopback peers too
    assert!(
        parse(&["--max-connections-per-peer=9"])
            .unwrap()
            .count_loopback
    );
    for bad in [
        "--http-header-timeout=-1",
        "--http-header-timeout=NaN",
        "--http-header-timeout=1e-9",
        "--http-idle-timeout=1e99",
        "--http-max-headers=0",
        "--http-max-header-kb=7",
        "--http2-max-streams=0",
    ] {
        assert!(parse(&[bad]).is_err(), "{bad}");
    }
}
