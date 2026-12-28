//! Exercise rollback and publication boundaries through the real CLI.
use super::common::{self, stderr};
use sparkles::codec::Codec;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

const OLD: &str = "<urn:old> <urn:p> <urn:o> .\n";
const NEW: &str = "<urn:new> <urn:p> <urn:o> .\n";

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = common::cli();
    isolate(&mut cmd, dir);
    cmd.args(args);
    cmd
}

fn isolate(cmd: &mut Command, dir: &Path) {
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join(".config"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("TMPDIR", dir)
        .env("RUST_BACKTRACE", "1")
        .env("RUST_LIB_BACKTRACE", "0")
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .env_remove("RUST_LOG")
        .env_remove("SPARKLES_BACKUP_CONFIG")
        .env_remove("SPARKLES_SERVER");
}

fn output(cmd: &mut Command, input: Option<&[u8]>) -> Output {
    match input {
        Some(bytes) => common::run_with_stdin_allow_broken_pipe(cmd, bytes),
        None => cmd.output().unwrap(),
    }
}

#[track_caller]
fn run(dir: &Path, args: &[&str], input: Option<&[u8]>, code: i32) -> Output {
    let out = output(&mut command(dir, args), input);
    check(&out, args, code);
    out
}

#[track_caller]
fn check(out: &Output, args: &[&str], code: i32) {
    let err = stderr(out);
    assert!(!err.contains("panicked at"), "{args:?}: {err}");
    common::assert_exit_code(out, code, args);
    if code != 0 {
        assert!(!err.is_empty() || !out.stdout.is_empty(), "{args:?}");
    }
}

fn database(data: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("seed.nt"), data).unwrap();
    run(
        dir.path(),
        &["load", "--create", "--store", "db", "seed.nt"],
        None,
        0,
    );
    dir
}

fn head(dir: &Path) -> sparkles::commit::CommitInfo {
    sparkles::store::Store::open_existing(&dir.join("db"), Default::default(), None)
        .unwrap()
        .head_commit()
}

#[track_caller]
fn failed_load(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Output {
    let before = head(dir);
    let stage = tempfile::tempdir_in(dir).unwrap();
    let mut cmd = command(dir, args);
    cmd.env("TMPDIR", stage.path())
        .env("TMP", stage.path())
        .env("TEMP", stage.path());
    let out = output(&mut cmd, input);
    check(&out, args, 1);
    assert!(out.stdout.is_empty(), "unexpected receipt for {args:?}");
    assert_eq!(fs::read_dir(stage.path()).unwrap().count(), 0, "{args:?}");
    assert_eq!(head(dir), before, "{args:?}");
    out
}

#[track_caller]
fn assert_original(dir: &Path) {
    let out = run(dir, &["dump", "--store", "db"], None, 0);
    assert_eq!(common::stdout(&out), OLD);
}

#[track_caller]
fn only_file(dir: &Path, name: &str, bytes: &[u8]) {
    assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
    assert_eq!(
        fs::read_dir(dir).unwrap().count(),
        1,
        "leftovers in {dir:?}"
    );
}

#[test]
fn broken_compressed_loads_do_not_commit_or_issue_receipts() {
    let tmp = database(OLD);
    let dir = tmp.path();
    for codec in [Codec::Gzip, Codec::Zstd, Codec::Bzip2] {
        let mut bytes = Vec::new();
        let mut writer = codec.writer(&mut bytes, None, 1).unwrap();
        writer.write_all(NEW.as_bytes()).unwrap();
        writer.finish().unwrap();
        let name = format!("new.nt{}", codec.extension());
        fs::write(dir.join(&name), &bytes[..bytes.len() - 1]).unwrap();
        failed_load(
            dir,
            &["load", "--store", "db", "--receipt", "json", &name],
            None,
        );

        // The first member yields a complete triple before the decoder sees
        // the corrupt magic in the second member on stdin.
        let second = bytes.len();
        bytes.extend_from_within(..);
        bytes[second] ^= 1;
        failed_load(
            dir,
            &[
                "load",
                "--store",
                "db",
                "--receipt",
                "json",
                "--input-format",
                "nt",
                "-",
            ],
            Some(&bytes),
        );
        assert_original(dir);
    }
}

#[test]
fn empty_input_and_failed_pipes_preserve_the_previous_commit_contents() {
    let tmp = database(OLD);
    let dir = tmp.path();
    fs::write(dir.join("empty.nt"), []).unwrap();
    run(dir, &["load", "--store", "db", "empty.nt"], None, 0);
    let args = ["load", "--store", "db", "--input-format", "nt", "-"];
    run(dir, &args, Some(b""), 0);
    let bad = format!("{NEW}<urn:bad> <urn:p> .\n");
    failed_load(dir, &args, Some(bad.as_bytes()));
    let limited = [&args[..], &["--check", "--max-stage-bytes", "8"]].concat();
    let out = failed_load(dir, &limited, Some(NEW.as_bytes()));
    assert!(
        stderr(&out).contains("--max-stage-bytes"),
        "{}",
        stderr(&out)
    );
    assert_original(dir);
}

#[test]
fn dump_never_publishes_a_prefix_or_replaces_an_existing_file_on_error() {
    // Enough distinct lines to flush the 64 KiB buffer before crossing the cap.
    use std::fmt::Write;
    let mut data = String::new();
    for i in 0..4000 {
        writeln!(data, "<urn:s{i}> <urn:p> <urn:o> .").unwrap();
    }
    let tmp = database(&data);
    let dir = tmp.path();
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    fs::write(out.join("old.nq"), OLD).unwrap();
    for dest in ["out/old.nq", "out/new.nq"] {
        let result = run(
            dir,
            &[
                "dump",
                "--store",
                "db",
                "--output",
                dest,
                "--max-bytes",
                "65536",
            ],
            None,
            1,
        );
        assert!(
            stderr(&result).contains("--max-bytes"),
            "{}",
            stderr(&result)
        );
        only_file(&out, "old.nq", OLD.as_bytes());
    }
}

#[test]
fn missing_and_unusable_directories_are_reported_without_clobbering_files() {
    let tmp = database(OLD);
    let dir = tmp.path();
    fs::write(dir.join("blocked"), OLD).unwrap();
    // A regular file in the parent path fails even for a privileged test runner.
    for args in [
        &["dump", "--store", "db", "--output", "missing/data.nq"][..],
        &["dump", "--store", "db", "--output", "blocked/data.nq"],
        &["dump", "--store", "db", "--output-dir", "blocked/backups"],
        &["dataset", "clone", "--store", "db", "--to", "blocked/copy"],
    ] {
        run(dir, args, None, 1);
        assert_eq!(fs::read(dir.join("blocked")).unwrap(), OLD.as_bytes());
    }
    run(dir, &["dataset", "compact", "--store", "missing"], None, 1);
    assert!(!dir.join("missing").exists());
    assert_original(dir);
}

#[cfg(unix)]
#[test]
fn dump_cannot_replace_a_file_in_a_read_only_directory() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = database(OLD);
    let dir = tmp.path();
    let dest = dir.join("out");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("keep.nq"), NEW).unwrap();
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o555)).unwrap();
    // Privileged runners can still create files here.
    let args = ["dump", "--store", "db", "--output", "out/keep.nq"];
    let result = fs::File::create_new(dest.join("probe"))
        .err()
        .map(|_| command(dir, &args).output());
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o700)).unwrap();
    if let Some(output) = result {
        check(&output.unwrap(), &args, 1);
        only_file(&dest, "keep.nq", NEW.as_bytes());
    }
}

#[cfg(feature = "fmt")]
#[test]
fn format_in_place_preserves_the_input_on_late_parse_and_memory_errors() {
    for (name, text, limit) in [
        (
            "bad.nt",
            format!("{}<urn:s> <urn:p> \"unfinished", NEW.repeat(4096)),
            "1KiB",
        ),
        ("large.rq", "SELECT * WHERE { ?s ?p ?o }".to_owned(), "16"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join(name), &text).unwrap();
        let out = run(
            dir,
            &["tools", "fmt", "--write", "--max-bytes", limit, name],
            None,
            2,
        );
        assert!(stderr(&out).contains(name), "{}", stderr(&out));
        if name == "large.rq" {
            assert!(stderr(&out).contains("--max-bytes"), "{}", stderr(&out));
        }
        only_file(dir, name, text.as_bytes());
    }
}

#[test]
fn clone_rejects_a_bad_trailer_before_publication_and_protects_nonempty_targets() {
    let tmp = database(OLD);
    let dir = tmp.path();
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    run(
        dir,
        &[
            "dataset",
            "archive",
            "export",
            "--store",
            "db",
            "--output",
            "copy.spkx",
        ],
        None,
        0,
    );
    let path = dir.join("copy.spkx");
    let mut archive = fs::read(&path).unwrap();
    *archive.last_mut().unwrap() ^= 1;
    fs::write(path, archive).unwrap();
    let clone = [
        "dataset",
        "archive",
        "import",
        "--input",
        "copy.spkx",
        "--to",
        "out/copy",
    ];
    let result = run(dir, &clone, None, 1);
    assert!(stderr(&result).contains("digest"), "{}", stderr(&result));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);

    fs::write(dir.join("copy.spkx"), []).unwrap();
    run(dir, &clone, None, 1);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);

    fs::write(out.join("keep"), OLD).unwrap();
    run(
        dir,
        &["dataset", "clone", "--store", "db", "--to", "out"],
        None,
        1,
    );
    only_file(&out, "keep", OLD.as_bytes());
}

#[cfg(feature = "backup")]
#[test]
fn missing_backup_blob_reports_json_and_prevents_restore_even_with_replace() {
    let tmp = database(OLD);
    let dir = tmp.path();
    let repo = dir.join("repo");
    let url = url::Url::from_directory_path(&repo).unwrap();
    let repo_url = url.as_str();
    run(
        dir,
        &[
            "backup", "create", "--repo", repo_url, "--name", "copy", "--store", "db",
        ],
        None,
        0,
    );
    fs::remove_file(super::cli_backup::first_file(&repo.join("blobs"))).unwrap();
    let out = run(
        dir,
        &[
            "backup", "verify", "--repo", repo_url, "copy", "--format", "json",
        ],
        None,
        1,
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["status"], "error");
    let backup = &report["backups"][0];
    assert_eq!(backup["name"], "copy");
    assert_eq!(backup["status"], "error");
    assert_eq!(backup["missing"].as_array().unwrap().len(), 1);

    let dest = dir.join("out");
    fs::create_dir(&dest).unwrap();
    let restore = [
        "backup", "restore", "--yes", "--repo", repo_url, "copy", "--to", "out/db", "--format",
        "json",
    ];
    let failed = run(dir, &restore, None, 1);
    assert!(failed.stdout.is_empty());
    assert!(stderr(&failed).contains("blob"), "{}", stderr(&failed));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);

    run(
        &dest,
        &[
            "load",
            "--create",
            "--store",
            "db",
            "--input-format",
            "nt",
            "-",
        ],
        Some(NEW.as_bytes()),
        0,
    );
    let current = fs::read(dest.join("db/CURRENT")).unwrap();
    let replace = [&restore[..], &["--replace"]].concat();
    let failed = run(dir, &replace, None, 1);
    assert!(failed.stdout.is_empty());
    assert!(stderr(&failed).contains("blob"), "{}", stderr(&failed));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
    assert_eq!(fs::read(dest.join("db/CURRENT")).unwrap(), current);
    assert_eq!(
        run(&dest, &["dump", "--store", "db"], None, 0).stdout,
        NEW.as_bytes()
    );
    let locks = run(dir, &["backup", "repo", "locks", repo_url], None, 0);
    assert_eq!(common::stdout(&locks).trim(), "no locks");
}

#[cfg(target_os = "linux")]
#[test]
fn backup_discards_the_stage_after_a_short_write() {
    // Ignore SIGXFSZ only in the child so writes past its file size limit return EFBIG.
    let tmp = database(&format!("<urn:s> <urn:p> \"{}\" .\n", "x".repeat(8192)));
    let dir = tmp.path();
    let dest = dir.join("backups");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("previous.nq"), OLD).unwrap();
    let args = [
        "dump",
        "--store",
        "db",
        "--output-dir",
        "backups",
        "--compress",
        "none",
    ];
    let mut shell = Command::new("sh");
    isolate(&mut shell, dir);
    shell
        .args([
            "-c",
            r#"trap '' XFSZ && ulimit -f 1 && exec "$@""#,
            "sh",
            common::BIN,
        ])
        .args(args);
    let result = shell.output().unwrap();
    check(&result, &args, 1);
    let err = stderr(&result);
    assert!(err.contains("File too large"), "{err}");
    only_file(&dest, "previous.nq", OLD.as_bytes());
}

#[cfg(unix)]
#[test]
fn interrupted_load_releases_the_lock_and_leaves_the_old_generation_readable() {
    use rustix::process::{Pid, Signal, kill_process};
    use std::os::unix::process::ExitStatusExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let tmp = database(OLD);
    let dir = tmp.path();
    let current = fs::read(dir.join("db/CURRENT")).unwrap();
    let before = head(dir);
    let log = dir.join("load.log");
    let mut cmd = command(dir, &["load", "--store", "db", "--input-format", "nt", "-"]);
    cmd.stdin(Stdio::piped());
    // The guard kills and reaps the child on any assertion failure. Keep the
    // pipe open until after wait so the load cannot reach EOF and commit.
    let mut child = common::ServerProcess::spawn(&mut cmd, fs::File::create(&log).unwrap());
    let mut input = child.stdin.take().unwrap();
    input.write_all(NEW.as_bytes()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let progress = fs::read_to_string(&log).unwrap();
        if progress.contains("parsing") {
            break;
        }
        assert!(
            child.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "{progress}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let args = [
        "dataset",
        "compact",
        "--store",
        "db",
        "--cache-mb",
        "1",
        "--pattern-memory-mb",
        "0",
    ];
    // A blocking compact would otherwise wait for the load while we wait
    // for compact. The guard kills and reaps the probe on timeout.
    let probe_log = dir.join("compact.log");
    let probe = common::ServerProcess::spawn(
        &mut command(dir, &args),
        fs::File::create(&probe_log).unwrap(),
    );
    let status = probe.wait_for_exit(Duration::from_secs(10), &probe_log);
    let busy = fs::read_to_string(probe_log).unwrap();
    assert_eq!(status.code(), Some(1), "{busy}");
    assert!(!busy.contains("panicked at"), "{busy}");
    assert!(busy.contains("in use"), "{busy}");
    kill_process(Pid::from_child(&child), Signal::INT).unwrap();
    let status = child.wait_for_exit(Duration::from_secs(10), &log);
    let err = fs::read_to_string(log).unwrap();
    assert_eq!(status.signal(), Some(Signal::INT.as_raw()), "{err}");
    assert!(!err.contains("panicked at"), "{err}");
    assert_eq!(fs::read(dir.join("db/CURRENT")).unwrap(), current);
    assert_eq!(head(dir), before);
    run(dir, &args, None, 0);
    assert_original(dir);
}
