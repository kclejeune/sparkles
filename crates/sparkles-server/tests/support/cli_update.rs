use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::Duration;

pub fn run(dir: &Path, ambient: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sparkles"));
    command
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("RUST_LOG", "off")
        .env("NO_PROXY", "*")
        .env("no_proxy", "*")
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .args(args);
    if let Some(server) = ambient {
        command.env("SPARKLES_SERVER", server);
    }
    command.output().unwrap()
}

pub fn expect(output: &Output, status: i32) -> &str {
    let stderr = std::str::from_utf8(&output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(status), "{stderr}");
    stderr
}

pub struct HttpProbe {
    pub url: String,
    done: mpsc::Sender<()>,
    worker: std::thread::JoinHandle<Vec<Request>>,
}

#[derive(Debug)]
pub struct Request {
    pub line: String,
    pub headers: Vec<String>,
    pub body: Vec<u8>,
}

impl HttpProbe {
    pub fn new(response: Option<(&'static str, &'static str)>) -> Self {
        Self::with_content_type(response, "application/json")
    }

    pub fn with_content_type(
        response: Option<(&'static str, &'static str)>,
        content_type: &'static str,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (done, stop) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut requests = Vec::new();
            loop {
                match listener.accept() {
                    Ok((stream, _)) => requests.push(record(stream, response, content_type)),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if stop.recv_timeout(Duration::from_millis(5))
                            != Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            while let Ok((stream, _)) = listener.accept() {
                                requests.push(record(stream, response, content_type));
                            }
                            return requests;
                        }
                    }
                    Err(error) => panic!("HTTP probe accept: {error}"),
                }
            }
        });
        Self { url, done, worker }
    }

    pub fn finish(self) -> Vec<Request> {
        drop(self.done);
        self.worker.join().unwrap()
    }
}

fn record(mut stream: TcpStream, response: Option<(&str, &str)>, content_type: &str) -> Request {
    let mut request = Request {
        line: String::new(),
        headers: Vec::new(),
        body: Vec::new(),
    };
    // In a refusal test, count any connection, including one without a request.
    let Some((status, body)) = response else {
        return request;
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    reader.read_line(&mut request.line).unwrap();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
            break;
        }
        request.headers.push(header.trim_end().to_ascii_lowercase());
    }
    if let Some(length) = request
        .headers
        .iter()
        .find_map(|line| line.strip_prefix("content-length: "))
    {
        request.body.resize(length.parse().unwrap(), 0);
        reader.read_exact(&mut request.body).unwrap();
    }
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).unwrap();
    request
}
