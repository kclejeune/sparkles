//! `serve --bolt-bind` (spec F29 §2.1): the flags, the start and the end of the listener.
//! `sparkles-http` tests what it answers.

use crate::common;

use sparkles_bolt::message::message;
use sparkles_bolt::packstream::{Structure, Value, decode_message};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

/// The address that the log names after `Bolt at`.
fn address(log: &Path, scheme: &str) -> String {
    let log = std::fs::read_to_string(log).unwrap();
    let start = format!("Bolt at {scheme}://");
    let (_, rest) = log.split_once(&start).unwrap_or_else(|| panic!("{log}"));
    rest.split_whitespace().next().unwrap().into()
}

fn dict(entries: &[(&str, Value)]) -> Value {
    let entries = entries.iter().map(|(k, v)| ((*k).into(), v.clone()));
    Value::Dictionary(entries.collect())
}

struct Client(TcpStream);

impl Client {
    fn login(address: &str) -> Client {
        let mut c = TcpStream::connect(address).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        c.write_all(&[0x60, 0x60, 0xB0, 0x17, 0, 8, 8, 5]).unwrap();
        c.write_all(&[0; 12]).unwrap();
        let mut version = [0; 4];
        c.read_exact(&mut version).unwrap();
        assert_eq!(version, [0, 0, 8, 5]);
        let mut c = Client(c);
        let agent = dict(&[("product", Value::string("test/1"))]);
        let hello = dict(&[
            ("user_agent", Value::string("test/1")),
            ("bolt_agent", agent),
        ]);
        assert_eq!(c.ask(0x01, vec![hello]).tag, 0x70);
        let none = dict(&[("scheme", Value::string("none"))]);
        assert_eq!(c.ask(0x6A, vec![none]).tag, 0x70);
        c
    }

    fn ask(&mut self, tag: u8, fields: Vec<Value>) -> Structure {
        self.0
            .write_all(&message(&Structure { tag, fields }))
            .unwrap();
        self.reply().expect("an answer")
    }

    /// The next message, or `None` when the server has closed the connection.
    fn reply(&mut self) -> Option<Structure> {
        let mut body = Vec::new();
        loop {
            let mut len = [0; 2];
            self.0.read_exact(&mut len).ok()?;
            let len = usize::from(u16::from_be_bytes(len));
            if len == 0 && !body.is_empty() {
                return Some(decode_message(&body, &mut |_| true).unwrap());
            }
            let at = body.len();
            body.resize(at + len, 0);
            self.0.read_exact(&mut body[at..]).ok()?;
        }
    }

    fn run(&mut self, query: &str) -> Structure {
        let fields = vec![Value::string(query), dict(&[]), dict(&[])];
        self.ask(0x10, fields)
    }
}

/// B1: no port without the flag, and the exposure rules of the HTTP listener.
#[test]
fn the_listener_is_off_and_guarded_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let (server, port) = common::ServerProcess::start(
        common::serve()
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env_remove("SPARKLES_AUTH_CONFIG"),
        &log,
    );
    common::wait_ready(port);
    assert!(!std::fs::read_to_string(&log).unwrap().contains("Bolt at"));
    drop(server);

    let start = |args: &[&str]| {
        let mut c = common::serve();
        c.arg("--data-dir").arg(dir.path().join("data"));
        c.args(args).env_remove("SPARKLES_AUTH_CONFIG");
        c.output().unwrap()
    };
    for (args, want) in [
        (&["--bolt-bind", "0.0.0.0:0"][..], "--allow-open-network"),
        (
            &["--bolt-bind", "0.0.0.0:0", "--dry-run"],
            "--allow-open-network",
        ),
        (&["--bolt-bind", "7687"], "expected HOST:PORT"),
        (&["--bolt-default-dataset", "t"], "--bolt-bind"),
        (
            &[
                "--bolt-bind",
                "127.0.0.1:0",
                "--bolt-advertised-address",
                "a b",
            ],
            "--bolt-advertised-address",
        ),
    ] {
        let o = start(args);
        assert!(!o.status.success(), "{args:?}");
        assert!(common::stderr(&o).contains(want), "{args:?}: {o:?}");
    }
    // a port in use stops the start
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let used = held.local_addr().unwrap().to_string();
    let o = start(&["--bolt-bind", &used]);
    assert!(common::stderr(&o).contains("binding --bolt-bind"), "{o:?}");
}

#[test]
fn a_driver_queries_a_dataset_until_the_server_stops() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let (server, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "t", "--shutdown-grace", "1"])
            .args(["--bolt-bind", "127.0.0.1:0"])
            .args(["--bolt-default-dataset", "t"])
            .args(["--bolt-advertised-address", "db.example.org:7687"])
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env_remove("SPARKLES_AUTH_CONFIG"),
        &log,
    );
    common::wait_ready(port);
    let at = address(&log, "bolt");
    let mut c = Client::login(&at);
    assert_eq!(c.run("UNWIND [1, 2] AS x RETURN x").tag, 0x70);
    let row = c.ask(0x3F, vec![dict(&[("n", Value::Integer(1))])]);
    assert_eq!(row.fields, [Value::List(vec![Value::Integer(1)])]);
    assert_eq!(c.reply().unwrap().tag, 0x70);
    assert_eq!(c.ask(0x0F, vec![]).tag, 0x70);
    let route = c.ask(0x66, vec![dict(&[]), Value::List(vec![]), dict(&[])]);
    assert!(format!("{route:?}").contains("db.example.org:7687"));

    // an idle connection ends with the server, and an endless query after its grace
    let mut busy = Client::login(&at);
    let endless = "UNWIND range(1, 100000) AS a UNWIND range(1, 100000) AS b \
        UNWIND range(1, 100000) AS c RETURN count(*)";
    assert_eq!(busy.run(endless).tag, 0x70);
    let pull = Structure {
        tag: 0x3F,
        fields: vec![dict(&[("n", Value::Integer(-1))])],
    };
    busy.0.write_all(&message(&pull)).unwrap();
    #[cfg(unix)]
    {
        let id = server.id().to_string();
        let killed = std::process::Command::new("kill")
            .args(["-TERM", &id])
            .status();
        assert!(killed.unwrap().success());
        assert!(c.reply().is_none());
        let status = server.wait_for_exit(Duration::from_secs(30), &log);
        assert!(status.success(), "{status}");
    }
}

/// B18 at the server: the certificate of HTTPS serves Bolt.
#[cfg(feature = "tls")]
#[test]
fn tls_applies_to_both_listeners() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("server.log");
    let data = |name: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../sparkles-tls/testdata")
            .join(name)
    };
    let (_server, _) = common::ServerProcess::start(
        common::serve()
            .args(["--bolt-bind", "127.0.0.1:0", "--tls-cert"])
            .arg(data("server.pem"))
            .arg("--tls-key")
            .arg(data("server-key.pem"))
            .arg("--data-dir")
            .arg(dir.path().join("data"))
            .env_remove("SPARKLES_AUTH_CONFIG"),
        &log,
    );
    // a client without TLS gets no Bolt version
    let mut plain = TcpStream::connect(address(&log, "bolt+s")).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut hello = vec![0x60, 0x60, 0xB0, 0x17, 0, 0, 8, 5];
    hello.extend([0; 12]);
    plain.write_all(&hello).unwrap();
    let mut answer = Vec::new();
    let _ = plain.read_to_end(&mut answer);
    assert!(!answer.starts_with(&[0, 0, 8, 5]));
}
