//! Process tests use an isolated home, fake OS openers and a real loopback listener.
use crate::common::{self, ServerProcess};
use std::{
    fs,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

fn cli(home: &Path) -> Command {
    let mut cmd = common::cli_isolated_in(home);
    cmd.env_remove("SPARKLES_CONFIG")
        .env_remove("SPARKLES_SERVER")
        .env("XDG_DATA_HOME", home.join("data"))
        .env("BROWSER", "true");
    cmd
}

fn opener(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn wait_for(path: &Path, pattern: &str) -> String {
    let start = Instant::now();
    loop {
        let text = fs::read_to_string(path).unwrap_or_default();
        if text.contains(pattern) {
            return text;
        }
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "no {pattern} in {text}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn ui_browser_targets_and_desktop_handoff() {
    if std::env::var_os("SPARKLES_TEST_RECEIVER").is_some() {
        return desktop_receiver();
    }
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let browser = dir.join("browser");
    opener(
        &browser,
        r#"test -z "${SPARKLES_TOKEN:-}"
echo "$1" > "$HOME/browser-url""#,
    );
    fs::write(dir.join("instances.json"),r#"{"version":1,"startupInstance":"qa","instances":{"qa":{"kind":"remote","url":"https://example.org/graphs","environment":"staging"}}}"#).unwrap();
    // This path starts out absent and later names the only allowed wakeup
    // executable, even with a bundled app or a sibling binary installed.
    let desktop = dir.join("fake-wakeup");
    let run = |args: &[&str]| {
        cli(dir)
            .env("PATH", dir)
            .env("SPARKLES_DESKTOP_BIN", &desktop)
            .env("BROWSER", &browser)
            .env("SPARKLES_TOKEN", "not-for-shell")
            .args(["--config", "instances.json"])
            .args(args)
            .output()
            .unwrap()
    };
    let r = run(&["ui"]);
    assert!(r.status.success(), "{}", common::stderr(&r));
    assert_eq!(
        wait_for(&dir.join("browser-url"), "/ui/").trim(),
        "https://example.org/graphs/ui/"
    );
    for args in [
        &["ui", "--desktop"][..],
        &["ui", "--desktop", "--browser"],
        &["ui", "--store", "missing"],
        &["ui", "--catalog", "catalog"],
        &["ui", "--profile", "unknown"],
        &["ui", "--server", "https://user:secret@example.org"],
    ] {
        let out = run(args);
        assert!(!out.status.success(), "{args:?}");
        assert!(!common::stderr(&out).contains("secret"));
    }
    opener(&browser, "echo 'no display available' >&2; exit 17");
    let r = run(&["ui", "--browser"]);
    assert!(!r.status.success());
    let error = common::stderr(&r);
    assert!(
        error.contains("no display available") && error.contains("17"),
        "{error}"
    );

    // The executable launched by the CLI only wakes the existing process,
    // just as the single-instance plugin does. It never reads or acks IPC.
    opener(
        &desktop,
        r#"
test "$#" = 0
test -z "${SPARKLES_TOKEN:-}"
echo wake > "$HOME/wake"
"#,
    );
    let log = dir.join("receiver.log");
    let mut receiver = Command::new(std::env::current_exe().unwrap());
    receiver
        .current_dir(dir)
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join(".config"))
        .env("SPARKLES_TEST_RECEIVER", "1")
        .args([
            "--exact",
            "cli_ui::ui_browser_targets_and_desktop_handoff",
            "--nocapture",
        ]);
    let child = ServerProcess::spawn(&mut receiver, fs::File::create(&log).unwrap());
    wait_for(&dir.join("ready"), "ready");
    let r = run(&["ui", "--desktop", "--server", "@qa"]);
    assert!(
        child.wait_for_exit(Duration::from_secs(15), &log).success(),
        "{}",
        fs::read_to_string(log).unwrap()
    );
    assert!(r.status.success(), "{}", common::stderr(&r));
}

fn desktop_receiver() {
    use sparkles_runtime::config::launch::{Target, ipc};
    assert!(ipc::receive().unwrap().is_none());
    fs::write("ready", "ready").unwrap();
    wait_for(Path::new("wake"), "wake");
    let pending = ipc::receive().unwrap().unwrap();
    assert_eq!(pending.request.selected.name, "qa");
    assert_eq!(
        pending.request.selected.target,
        Target::Remote("https://example.org/graphs".into())
    );
    assert!(
        !serde_json::to_string(&pending.request)
            .unwrap()
            .contains("not-for-shell")
    );
    assert!(ipc::receive().unwrap().is_none());
    pending.finish(true).unwrap();
}

#[test]
fn ui_pairing_single_use_lock_contention_and_shutdown() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let init = cli(dir)
        .args(["dataset", "create", "--data-dir", "catalog", "books"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{}", common::stderr(&init));
    let store = dir.join("catalog/databases/books");
    let log = dir.join("ui.log");
    let launch = || {
        let mut cmd = cli(dir);
        cmd.args(["ui", "--browser", "--store"]).arg(&store);
        cmd
    };
    let child = ServerProcess::spawn(&mut launch(), fs::File::create(&log).unwrap());
    let text = wait_for(&log, "Ctrl-C");
    let capture = regex::Regex::new(r"pairing code ([0-9a-f]+) at (http://127.0.0.1:\d+)/pair")
        .unwrap()
        .captures(&text)
        .unwrap();
    let (code, base) = (&capture[1], &capture[2]);
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let pair = |s: &str, origin: &str| {
        client
            .post(format!("{base}/pair"))
            .header("origin", origin)
            .body(format!("code={s}"))
            .send()
            .unwrap()
    };
    assert_eq!(pair("wrong", base).status(), 403);
    assert_eq!(pair(code, "https://invalid.example").status(), 403);
    let session = pair(code, base);
    assert_eq!(session.status(), 303);
    let cookie = session.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(pair(code, base).status(), 403);
    let list = format!("{base}/api/v1/datasets");
    assert_eq!(client.get(&list).send().unwrap().status(), 401);
    assert_eq!(
        client
            .get(&list)
            .header("host", "foreign.invalid")
            .header("cookie", cookie)
            .send()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        client
            .post(&list)
            .header("cookie", cookie)
            .send()
            .unwrap()
            .status(),
        403
    );
    assert!(
        client
            .get(&list)
            .header("cookie", cookie)
            .send()
            .unwrap()
            .text()
            .unwrap()
            .contains("main")
    );
    assert_eq!(
        client
            .get(format!("{base}/_desktop/v1/instances"))
            .header("cookie", cookie)
            .send()
            .unwrap()
            .status(),
        403
    );
    let busy = launch().output().unwrap();
    assert!(!busy.status.success());
    assert!(
        Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(child.wait_for_exit(Duration::from_secs(15), &log).success());
    assert!(!store.join("databases").exists());
    let reopened = cli(dir)
        .args(["query", "--store"])
        .arg(store)
        .arg("ASK {}")
        .output()
        .unwrap();
    assert!(reopened.status.success(), "{}", common::stderr(&reopened));
}
