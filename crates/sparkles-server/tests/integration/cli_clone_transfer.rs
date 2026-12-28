//! A branch cloned from one `sparkles serve` process into another, compared with the
//! archive that `sparkles export` writes from the server and from the files.

use crate::common;
use reqwest::blocking::Client;
use serde_json::{Value, json};
use sparkles::store::Store;
use std::path::Path;
use std::time::{Duration, Instant};

fn update(store: &Store, text: &str) {
    sparkles::sparql::update::update(store, text, &Default::default()).unwrap();
}

/// The quads with their stored blank node labels, the prefixes and the lineage.
fn contents(store: &Store) -> (Vec<String>, Value) {
    let snapshot = store.snapshot();
    let mut quads = Vec::new();
    snapshot
        .for_each_quad(|q| {
            quads.push(sparkles::annotations::nquads_line(
                &snapshot.quad_to_terms(q).unwrap(),
            ));
            Ok(())
        })
        .unwrap();
    quads.sort();
    let forked = store.forked_from().map(|f| (f.id, f.seq));
    (
        quads,
        json!({ "prefixes": store.prefixes(), "forkedFrom": forked }),
    )
}

fn open(dir: &Path) -> Store {
    Store::open(dir, Default::default()).unwrap()
}

fn serve(root: &Path, more: &[&str]) -> (common::ServerProcess, String) {
    std::fs::create_dir_all(root).unwrap();
    let mut command = common::serve();
    command
        .arg("--data-dir")
        .arg(root)
        .arg("--outbound-allow-private")
        .args(more);
    let (server, port) = common::ServerProcess::start(&mut command, &root.join("server.log"));
    common::wait_ready(port);
    (server, format!("http://127.0.0.1:{port}"))
}

fn ok(dir: &Path, args: &[&str]) {
    let output = common::run_local(dir, args);
    common::assert_success(&output, args);
}

#[test]
fn a_clone_between_servers_matches_the_exported_archives() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let source = open(&dir.join("db"));
    update(
        &source,
        "INSERT DATA { _:a <urn:p> 1 . <urn:s> <urn:p> _:a }",
    );
    source.set_prefix("ex", "http://example.org/").unwrap();
    source.create_branch("dev", &Default::default()).unwrap();
    let dev = source.branch("dev").unwrap();
    update(&dev, "INSERT DATA { GRAPH <urn:g> { _:b <urn:p> 2 } }");
    let cut = dev.snapshot().commit;
    let (quads, _) = contents(&dev);
    update(&dev, "INSERT DATA { <urn:later> <urn:p> 3 }");
    let owner = source.dataset_id();
    drop(dev);
    drop(source);

    let at = format!("commit:{cut}");
    let (a, a_url) = serve(
        &dir.join("a"),
        &["--mount", &format!("prod={}", dir.join("db").display())],
    );
    let (b, b_url) = serve(&dir.join("b"), &[]);
    let http = Client::new();
    let get = |url: &str| -> Value {
        serde_json::from_str(&http.get(url).send().unwrap().text().unwrap()).unwrap()
    };
    let request = json!({
        "name": "copy",
        "remote": { "url": format!("{a_url}/prod"), "branch": "dev", "at": at },
    });
    let accepted = http
        .post(format!("{b_url}/api/v1/datasets/prod/clone"))
        .header("content-type", "application/json")
        .body(request.to_string())
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    let task: Value = serde_json::from_str(&accepted.text().unwrap()).unwrap();
    let url = format!(
        "{b_url}/api/v1/server/tasks/{}",
        task["id"].as_str().unwrap()
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    let task = loop {
        let task = get(&url);
        if task["finishedAt"].is_string() {
            break task;
        }
        assert!(Instant::now() < deadline, "{task}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(task["state"], "done", "{task}");
    let tasks = get(&format!("{a_url}/api/v1/server/tasks"));
    let export = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["kind"] == "export")
        .unwrap();
    assert_eq!(export["success"], true, "{export}");

    #[cfg(feature = "auth")]
    ok(
        dir,
        &[
            "dataset",
            "archive",
            "export",
            "--server",
            &a_url,
            "--dataset",
            "prod",
            "--branch",
            "dev",
            "--at",
            &at,
            "-o",
            "server.spkx",
        ],
    );
    drop((a, b));
    ok(
        dir,
        &[
            "dataset",
            "archive",
            "export",
            "--store",
            "db",
            "--branch",
            "dev",
            "--at",
            &at,
            "-o",
            "files.spkx",
        ],
    );
    let wire = std::fs::read(dir.join("files.spkx")).unwrap();
    ok(
        dir,
        &[
            "dataset",
            "archive",
            "import",
            "--input",
            "files.spkx",
            "--to",
            "offline",
        ],
    );
    let offline = contents(&open(&dir.join("offline")));
    assert_eq!(offline.0, quads);
    assert_eq!(offline.1["forkedFrom"], json!([owner, cut]));
    assert_eq!(contents(&open(&dir.join("b/databases/copy"))), offline);
    // archives carry the time of their export, so their imports are compared
    #[cfg(feature = "auth")]
    {
        ok(
            dir,
            &[
                "dataset",
                "archive",
                "import",
                "--input",
                "server.spkx",
                "--to",
                "served",
            ],
        );
        assert_eq!(contents(&open(&dir.join("served"))), offline);
    }

    // a cut archive makes no database
    std::fs::write(dir.join("cut.spkx"), &wire[..wire.len() - 1]).unwrap();
    let args = [
        "dataset", "archive", "import", "--input", "cut.spkx", "--to", "nothing",
    ];
    assert!(!common::run_local(dir, &args).status.success());
    assert!(!dir.join("nothing").exists());
}
