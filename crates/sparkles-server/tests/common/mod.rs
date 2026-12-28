//! Launch a CLI test server and learn the port from this child's own startup log.

use regex::Regex;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::ops::{Deref, DerefMut};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

#[allow(dead_code)]
pub const BIN: &str = env!("CARGO_BIN_EXE_sparkles");

/// Start a `Command` targeting the compiled `sparkles` binary.
#[allow(dead_code)]
pub fn cli() -> Command {
    Command::new(BIN)
}

/// Start a `Command` targeting `sparkles` with its working directory set to `dir`.
#[allow(dead_code)]
pub fn cli_in(dir: &Path) -> Command {
    let mut cmd = cli();
    cmd.current_dir(dir);
    cmd
}

/// Start a `Command` targeting `sparkles` in `dir`, with `HOME` and `XDG_CONFIG_HOME` isolated
/// inside `dir`.
#[allow(dead_code)]
pub fn cli_isolated_in(dir: &Path) -> Command {
    let mut cmd = cli_in(dir);
    cmd.env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join(".config"));
    cmd
}

/// Run `sparkles` in `dir` with `args` and return its captured output.
#[allow(dead_code)]
pub fn run_in(dir: &Path, args: &[&str]) -> Output {
    cli_in(dir).args(args).output().unwrap()
}

/// Run `sparkles` in `dir` with `args` and `SPARKLES_SERVER` cleared from the environment.
#[allow(dead_code)]
pub fn run_local(dir: &Path, args: &[&str]) -> Output {
    cli_in(dir)
        .args(args)
        .env_remove("SPARKLES_SERVER")
        .output()
        .unwrap()
}

/// Spawn `cmd` with piped stdin/stdout/stderr, strictly assert all `stdin` bytes are written,
/// and collect its [`Output`].
#[allow(dead_code)]
pub fn run_with_stdin(cmd: &mut Command, stdin: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin).expect("write stdin");
    drop(input);
    child.wait_with_output().unwrap()
}

/// Spawn `cmd` with piped stdin/stdout/stderr, tolerating early stdin close by children that
/// do not read stdin (e.g. streaming formatter runs on file paths or early-exit errors).
#[allow(dead_code)]
pub fn run_with_stdin_allow_broken_pipe(cmd: &mut Command, stdin: &[u8]) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // A run that does not read stdin may close it early.
    let _ = input.write_all(stdin);
    drop(input);
    child.wait_with_output().unwrap()
}

/// Run `sparkles` in `dir` with `args` and `stdin` bytes piped to standard input.
#[allow(dead_code)]
pub fn run_stdin_in(dir: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut cmd = cli_in(dir);
    cmd.args(args);
    run_with_stdin(&mut cmd, stdin)
}

/// Run `sparkles fmt <args>` in `dir` with isolated `HOME`/`XDG_CONFIG_HOME`, optional `stdin`,
/// and extra environment variables `env`.
#[allow(dead_code)]
pub fn run_fmt_env<V: AsRef<OsStr>>(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, V)],
) -> Output {
    let mut cmd = cli_isolated_in(dir);
    cmd.args(["tools", "fmt"]).args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    run_with_stdin(&mut cmd, stdin.unwrap_or("").as_bytes())
}

/// Like [`run_fmt_env`], but tolerates early stdin close when the formatter exits before
/// draining stdin.
#[allow(dead_code)]
pub fn run_fmt_env_allow_broken_pipe<V: AsRef<OsStr>>(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, V)],
) -> Output {
    let mut cmd = cli_isolated_in(dir);
    cmd.args(["tools", "fmt"]).args(args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    run_with_stdin_allow_broken_pipe(&mut cmd, stdin.unwrap_or("").as_bytes())
}

/// Run `sparkles fmt <args>` in `dir` with isolated `HOME`/`XDG_CONFIG_HOME` and optional `stdin`.
#[allow(dead_code)]
pub fn run_fmt(dir: &Path, args: &[&str], stdin: Option<&str>) -> Output {
    run_fmt_env::<&str>(dir, args, stdin, &[])
}

/// Decode `o.stdout` as lossy UTF-8.
#[allow(dead_code)]
pub fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Decode `o.stderr` as lossy UTF-8.
#[allow(dead_code)]
pub fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Concatenate lossy UTF-8 stdout and stderr for diagnostics assertions.
#[allow(dead_code)]
pub fn combined_output(o: &Output) -> String {
    format!("{}{}", stdout(o), stderr(o))
}

/// Assert that `o` exited with status `code`, reporting `context`, stdout, and stderr on failure.
#[allow(dead_code)]
#[track_caller]
pub fn assert_exit_code(o: &Output, code: i32, context: &[&str]) {
    assert_eq!(
        o.status.code(),
        Some(code),
        "{context:?}\nstdout: {}\nstderr: {}",
        stdout(o),
        stderr(o)
    );
}

/// Assert that `o` exited successfully, reporting `context`, stdout, and stderr on failure.
#[allow(dead_code)]
#[track_caller]
pub fn assert_success(o: &Output, context: &[&str]) {
    assert!(
        o.status.success(),
        "{context:?}\nstdout: {}\nstderr: {}",
        stdout(o),
        stderr(o)
    );
}

/// Execute `cmd`, assert exit status `code`, and return its [`Output`].
#[allow(dead_code)]
#[track_caller]
pub fn expect_exit(cmd: &mut Command, code: i32, context: &[&str]) -> Output {
    let o = cmd.output().unwrap();
    assert_exit_code(&o, code, context);
    o
}

/// Execute `cmd`, assert exit success, and return its [`Output`].
#[allow(dead_code)]
#[track_caller]
pub fn expect_ok(cmd: &mut Command, context: &[&str]) -> Output {
    let o = cmd.output().unwrap();
    assert_success(&o, context);
    o
}

/// Run `sparkles fmt <args>` with `env`, assert exit status `code`, and return its [`Output`].
#[allow(dead_code)]
#[track_caller]
pub fn expect_fmt_env<V: AsRef<OsStr>>(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, V)],
    code: i32,
) -> Output {
    let o = run_fmt_env(dir, args, stdin, env);
    assert_exit_code(&o, code, args);
    o
}

/// Run `sparkles fmt <args>`, assert exit status `code`, and return its [`Output`].
#[allow(dead_code)]
#[track_caller]
pub fn expect_fmt(dir: &Path, args: &[&str], stdin: Option<&str>, code: i32) -> Output {
    let o = run_fmt(dir, args, stdin);
    assert_exit_code(&o, code, args);
    o
}

/// Like [`expect_fmt_env`], tolerating early stdin close.
#[allow(dead_code)]
#[track_caller]
pub fn expect_fmt_env_allow_broken_pipe<V: AsRef<OsStr>>(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    env: &[(&str, V)],
    code: i32,
) -> Output {
    let o = run_fmt_env_allow_broken_pipe(dir, args, stdin, env);
    assert_exit_code(&o, code, args);
    o
}

/// Like [`expect_fmt`], tolerating early stdin close.
#[allow(dead_code)]
#[track_caller]
pub fn expect_fmt_allow_broken_pipe(
    dir: &Path,
    args: &[&str],
    stdin: Option<&str>,
    code: i32,
) -> Output {
    expect_fmt_env_allow_broken_pipe::<&str>(dir, args, stdin, &[], code)
}

/// Write `text` to `dir.join(rel)`, creating parent directories as needed.
#[allow(dead_code)]
pub fn write_file(dir: &Path, rel: &str, text: &str) {
    let p = dir.join(rel);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(p, text).unwrap();
}

/// Read `dir.join(rel)` as a UTF-8 string.
#[allow(dead_code)]
pub fn read_file(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap()
}

pub fn serve() -> Command {
    let mut command = cli();
    command
        .args(["serve", "--host", "127.0.0.1", "--port", "0"])
        .env(
            "RUST_LOG",
            "sparkles=info,sparkles_server=info,tower_http=warn",
        );
    command
}

pub struct ServerProcess(Child);

impl ServerProcess {
    pub fn spawn(command: &mut Command, stderr: File) -> Self {
        Self(
            command
                .env("NO_COLOR", "1")
                .stdout(Stdio::null())
                .stderr(stderr)
                .spawn()
                .unwrap(),
        )
    }

    #[allow(dead_code)] // Used only by suites that expect the server to exit.
    pub fn wait_for_exit(mut self, timeout: Duration, log: &Path) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "sparkles serve did not exit within {timeout:?}; see {log:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait for the bind, which can precede dataset readiness.
    pub fn start(command: &mut Command, log: &Path) -> (Self, u16) {
        let stderr = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        let mut reader = File::open(log).unwrap();
        // A restart may reuse the log. Read only what the new process writes.
        reader.seek(SeekFrom::End(0)).unwrap();
        let mut server = Self::spawn(command, stderr);
        let port = wait_for_listener(reader, || server.try_wait());
        (server, port)
    }
}

/// Wait until the server on `port` answers `GET /api/v1/server/ready` with `200`: it listens before
/// its datasets open.
#[allow(dead_code)]
pub fn wait_ready(port: u16) {
    use std::io::Write as _;
    let t0 = Instant::now();
    loop {
        if let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = write!(
                c,
                "GET /api/v1/server/ready HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n"
            );
            let mut buf = String::new();
            let _ = c.read_to_string(&mut buf);
            if buf.starts_with("HTTP/1.0 200") || buf.starts_with("HTTP/1.1 200") {
                return;
            }
        }
        assert!(
            t0.elapsed() < Duration::from_secs(60),
            "the server never became ready"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn wait_for_listener(
    mut reader: impl Read,
    mut try_wait: impl FnMut() -> std::io::Result<Option<ExitStatus>>,
) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut bytes = Vec::new();
    loop {
        reader.read_to_end(&mut bytes).unwrap();
        if let Some(status) = try_wait().unwrap() {
            reader.read_to_end(&mut bytes).unwrap();
            panic!(
                "sparkles serve exited with {status} before reporting its listener:\n{}",
                String::from_utf8_lossy(&bytes)
            );
        }
        let text = String::from_utf8_lossy(&bytes);
        if let Some(port) = listener_port(&text) {
            return port;
        }
        assert!(
            Instant::now() < deadline,
            "sparkles serve did not report its listener:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn listener_port(output: &str) -> Option<u16> {
    static RECORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?m)^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z +INFO sparkles: Sparkles \S+",
            r" listening on https?://(\S+)/ \(UI at /ui/\), opening [0-9]+ datasets\r?\n"
        ))
        .unwrap()
    });
    RECORD
        .captures_iter(output)
        .filter_map(|record| record[1].parse::<SocketAddr>().ok())
        .find(|addr| addr.ip().is_loopback() && addr.port() != 0)
        .map(|addr| addr.port())
}

impl Deref for ServerProcess {
    type Target = Child;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for ServerProcess {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}
