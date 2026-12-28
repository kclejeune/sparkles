//! Loopback HTTP scenarios for the standard CLI and builds without the remote client.

use super::{
    ASK_ABSENT, FALSE_JSON, Fixture, SELECT, UPDATE, assert_channel, assert_diagnostic,
    assert_status,
};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::Output;
use std::sync::{Mutex, mpsc};
use std::time::Duration;

struct Request {
    line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

#[derive(Default)]
struct ActiveSocket {
    cancelled: bool,
    socket: Option<TcpStream>,
}

struct CancelSocket<'a>(&'a Mutex<ActiveSocket>);

impl Drop for CancelSocket<'_> {
    fn drop(&mut self) {
        let mut active = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        active.cancelled = true;
        if let Some(socket) = active.socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

struct RegisteredSocket<'a>(&'a Mutex<ActiveSocket>);

impl Drop for RegisteredSocket<'_> {
    fn drop(&mut self) {
        let mut active = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        active.socket = None;
    }
}

#[track_caller]
fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut values = headers.iter().filter(|(key, _)| key == name);
    let first = values.next().map(|(_, value)| value.as_str());
    assert!(values.next().is_none(), "duplicate {name}: {headers:?}");
    first
}

impl Request {
    #[track_caller]
    fn expect(&self, line: &str, accept: &str, body: &str) {
        assert_eq!(self.line, line);
        self.header("accept", accept);
        assert_eq!(self.body, body.as_bytes());
        assert!(header_value(&self.headers, "authorization").is_none());
    }

    #[track_caller]
    fn header(&self, name: &str, value: &str) {
        assert_eq!(header_value(&self.headers, name), Some(value), "{name}");
    }
}

/// A one-response loopback server. Inspect the complete request and detect retries or
/// traffic from a feature-reduced CLI. Close the listener once the child exits.
fn remote(f: &Fixture, args: &[&str], response: &str) -> (Output, Option<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let active = &Mutex::new(ActiveSocket::default());
    std::thread::scope(|scope| {
        let (finished, stop) = mpsc::channel::<()>();
        let (worker_alive, worker_ended) = mpsc::channel::<()>();
        let _cancel_socket = CancelSocket(active);
        let worker = scope.spawn(move || {
            let _alive = worker_alive;
            let mut request = None;
            loop {
                match listener.accept() {
                    Ok((socket, _)) => {
                        assert!(request.is_none(), "unexpected second request");
                        {
                            let mut current = active.lock().unwrap();
                            if current.cancelled {
                                return request;
                            }
                            current.socket = Some(socket.try_clone().unwrap());
                        }
                        let _registration = RegisteredSocket(active);
                        request = Some(respond(socket, response));
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => panic!("accept: {e}"),
                }
                if stop.recv_timeout(Duration::from_millis(5))
                    == Err(mpsc::RecvTimeoutError::Disconnected)
                {
                    assert_eq!(
                        listener.accept().unwrap_err().kind(),
                        ErrorKind::WouldBlock,
                        "unexpected late request"
                    );
                    return request;
                }
            }
        });
        let mut args = args.to_vec();
        args.extend(["--server", &server, "--dataset", "fixture"]);
        let output = f.run(&args);
        drop(finished);
        assert_eq!(
            worker_ended.recv_timeout(Duration::from_secs(6)),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "loopback worker failed to exit after the CLI: {args:?}"
        );
        (output, worker.join().unwrap())
    })
}

fn respond(mut socket: TcpStream, response: &str) -> Request {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    let (line, headers) = {
        let mut header_reader = reader.by_ref().take(16 * 1024);
        let mut line = String::new();
        assert_ne!(header_reader.read_line(&mut line).unwrap(), 0);
        assert!(line.ends_with("\r\n"));
        let mut headers = Vec::new();
        loop {
            let mut header = String::new();
            assert_ne!(header_reader.read_line(&mut header).unwrap(), 0);
            let header = header.strip_suffix("\r\n").unwrap();
            if header.is_empty() {
                break;
            }
            let (name, value) = header.split_once(':').unwrap();
            headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
        }
        (line, headers)
    };
    assert!(
        header_value(&headers, "transfer-encoding").is_none(),
        "the loopback fixture expects a fixed-length request"
    );
    let len = header_value(&headers, "content-length").map_or(0, |n| n.parse().unwrap());
    assert!(len <= 64 * 1024, "unexpected request size: {len}");
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    reader.get_mut().write_all(response.as_bytes()).unwrap();
    reader.get_mut().shutdown(Shutdown::Write).unwrap();
    assert_eq!(
        reader.read(&mut [0]).unwrap(),
        0,
        "bytes past Content-Length"
    );
    Request {
        line: line.trim_end().into(),
        headers,
        body,
    }
}

fn response(status: &str, media: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: {media}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn remote_query_preserves_data_then_reports_stream_failures() {
    let f = Fixture::new();
    let args = ["query", "--results", "json", ASK_ABSENT];
    let (o, request) = remote(
        &f,
        &args,
        &response("200 OK", "application/sparql-results+json", FALSE_JSON),
    );
    if !cfg!(feature = "auth") {
        assert!(request.is_none());
        assert_status(&o, 1, &args);
        assert_channel(&o.stdout, "", &args);
        assert_diagnostic(&o, "built without the remote client");
        return;
    }
    let request = request.unwrap();
    request.expect(
        "POST /api/v1/datasets/fixture/sparql HTTP/1.1",
        "application/sparql-results+json, application/ld+json;q=0.9",
        ASK_ABSENT,
    );
    request.header("content-type", "application/sparql-query");
    assert_status(&o, 0, &args);
    assert_channel(&o.stdout, FALSE_JSON, &args);
    assert_channel(&o.stderr, "", &args);

    let partial = "?s\t?o\n<urn:a>\t1\n";
    let wire = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/tab-separated-values\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{partial}\r\n",
        partial.len()
    );
    let args = ["query", "--results", "tsv", SELECT];
    let (o, request) = remote(&f, &args, &wire);
    let request = request.unwrap();
    request.expect(
        "POST /api/v1/datasets/fixture/sparql HTTP/1.1",
        "text/tab-separated-values",
        SELECT,
    );
    request.header("content-type", "application/sparql-query");
    assert_status(&o, 1, &args);
    assert_channel(&o.stdout, partial, &args);
    assert!(!o.stderr.is_empty(), "{args:?}");
}

#[cfg(feature = "auth")]
#[test]
fn live_query_emits_json_lines_before_a_terminal_error() {
    let f = Fixture::new();
    let events = concat!(
        "event: snapshot\ndata: {\"commit\":5,\"value\":false}\n\n",
        "event: error\ndata: {\"error\":\"fixture stream ended\"}\n\n"
    );
    let args = ["query", "--live", "--results", "json", ASK_ABSENT];
    let (o, request) = remote(&f, &args, &response("200 OK", "text/event-stream", events));
    request.unwrap().expect(
        "GET /api/v1/datasets/fixture/live?query=ASK+%7B+%3Curn%3Aabsent%3E+%3Curn%3Ap%3E+%3Fo+%7D HTTP/1.1",
        "text/event-stream",
        "",
    );
    assert_status(&o, 1, &args);
    assert_channel(
        &o.stdout,
        concat!(
            "{\"commit\":5,\"event\":\"snapshot\",\"value\":false}\n",
            "{\"error\":\"fixture stream ended\",\"event\":\"error\"}\n"
        ),
        &args,
    );
    assert_diagnostic(&o, "fixture stream ended");
}

#[test]
fn remote_update_keeps_raw_receipt_and_refusal_on_separate_channels() {
    let f = Fixture::new();
    let args = ["update", "--message", "fixture update", UPDATE];
    let receipt = r#"{ "inserted": 1, "deleted": 0 }"#;
    let (o, request) = remote(&f, &args, &response("200 OK", "application/json", receipt));
    if !cfg!(feature = "auth") {
        assert!(request.is_none());
        assert_status(&o, 1, &args);
        assert_channel(&o.stdout, "", &args);
        assert_diagnostic(&o, "built without the remote client");
        return;
    }
    let expect_update = |request: Request| {
        request.expect(
            "POST /api/v1/datasets/fixture/update HTTP/1.1",
            "application/json",
            UPDATE,
        );
        request.header("content-type", "application/sparql-update");
        request.header("sparkles-commit-message", "fixture update");
    };
    let request = request.unwrap();
    let host = header_value(&request.headers, "host").unwrap();
    assert_channel(
        &o.stderr,
        &format!("http://{host} /fixture @ main\n"),
        &args,
    );
    expect_update(request);
    assert_status(&o, 0, &args);
    assert_channel(&o.stdout, &format!("{receipt}\n"), &args);

    let refused = response(
        "422 Unprocessable Entity",
        "application/json",
        r#"{"error":"fixture write rejected"}"#,
    );
    let (o, request) = remote(&f, &args, &refused);
    expect_update(request.unwrap());
    assert_status(&o, 1, &args);
    assert_channel(&o.stdout, "", &args);
    assert_diagnostic(&o, "fixture write rejected");
}

#[test]
fn remote_map_apply_and_run_share_the_machine_receipt() {
    let f = Fixture::new();
    let wire = response(
        "200 OK",
        "application/json",
        r#"{"rows":1,"quads":1,"mode":"add"}"#,
    );
    for verb in ["apply", "run"] {
        let args = ["map", verb, "people"];
        let (o, request) = remote(&f, &args, &wire);
        if cfg!(feature = "auth") {
            request.unwrap().expect(
                "POST /api/v1/datasets/fixture/mappings/people/run?mode=add HTTP/1.1",
                "application/json",
                "",
            );
            assert_status(&o, 0, &args);
            assert_channel(
                &o.stdout,
                "{\n  \"mode\": \"add\",\n  \"quads\": 1,\n  \"rows\": 1\n}\n",
                &args,
            );
            assert_channel(&o.stderr, "", &args);
        } else {
            assert!(request.is_none());
            assert_status(&o, 1, &args);
            assert_channel(&o.stdout, "", &args);
            assert_diagnostic(&o, "this build has no remote client");
        }
    }
}
