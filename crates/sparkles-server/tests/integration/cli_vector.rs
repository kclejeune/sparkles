//! `sparkles vector`: create, list, status, rebuild and drop vector indexes, run as the
//! real binary against a local database and against a server.

use crate::common::{self, BIN};

use serde_json::Value as J;
use std::path::Path;
use std::process::{Command, Output};

#[track_caller]
fn expect(args: &[&str], code: i32) -> Output {
    common::expect_exit(
        common::cli()
            .args(args)
            .env_remove("SPARKLES_SERVER")
            .env_remove("SPARKLES_TOKEN"),
        code,
        args,
    )
}

fn fixture(n: usize) -> String {
    let mut s = String::new();
    for i in 0..n {
        let x = i as f32 / 7.0;
        s += &format!(
            "<urn:v{i}> <urn:emb> \"[{}, {}, 0.5]\"^^<urn:x-sparkles:vector> .\n",
            x.sin(),
            x.cos()
        );
    }
    s += "<urn:w> <urn:emb> \"[1, 2]\"^^<urn:x-sparkles:vector> .\n";
    s
}

#[test]
fn vector_index_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.nt");
    std::fs::write(&data, fixture(500)).unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let o = expect(&["index", "vector", "list", "--store", &db], 0);
    assert!(String::from_utf8_lossy(&o.stderr).contains("no vector indexes"));
    let o = expect(
        &[
            "index",
            "vector",
            "create",
            "--store",
            &db,
            "--name",
            "emb",
            "--predicate",
            "urn:emb",
            "--dim",
            "3",
            "--m",
            "8",
            "--quantization",
            "f16",
            "--ef-search",
            "40",
        ],
        0,
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("created") && err.contains("500 rows"), "{err}");
    let config = std::fs::read_to_string(Path::new(&db).join("vector.json")).unwrap();
    assert!(config.contains("\"f16\""), "{config}");
    // a fresh process maps the index from its file
    let o = expect(
        &["index", "vector", "status", "--store", &db, "--name", "emb"],
        0,
    );
    let s: J = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["state"], "ready");
    assert_eq!(s["rows"], 500);
    assert_eq!(s["skipped"]["wrongDimension"], 1);
    assert_eq!(s["files"]["opened"], true);
    assert_eq!(s["hnsw"]["efSearch"], 40);
    let o = expect(&["index", "vector", "list", "--store", &db], 0);
    let table = String::from_utf8_lossy(&o.stdout);
    assert!(table.contains("emb") && table.contains("M=8"), "{table}");
    // errors: an unknown index, a bad metric, a second index on the predicate
    expect(
        &[
            "index", "vector", "rebuild", "--store", &db, "--name", "nope",
        ],
        1,
    );
    let o = expect(
        &[
            "index",
            "vector",
            "create",
            "--store",
            &db,
            "--name",
            "x",
            "--predicate",
            "urn:emb",
            "--dim",
            "3",
            "--metric",
            "hamming",
        ],
        1,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("--metric hamming"));
    let o = expect(
        &[
            "index",
            "vector",
            "create",
            "--store",
            &db,
            "--name",
            "x",
            "--predicate",
            "urn:emb",
            "--dim",
            "3",
        ],
        1,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("already indexed"));
    let o = expect(
        &[
            "index", "vector", "rebuild", "--store", &db, "--name", "emb",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("rebuilt"));
    // queries use it
    let o = expect(
        &[
            "query",
            "--store",
            &db,
            "--format",
            "tsv",
            "SELECT ?s { ?s <urn:x-sparkles:vectorSearch> (<urn:emb> <urn:v3> 1) }",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&o.stdout).contains("<urn:v3>"));
    // check validates vector.json and the index file
    let check = |code: i32| {
        let o = expect(
            &["dataset", "verify", "--store", &db, "--format", "json"],
            code,
        );
        let report: J = serde_json::from_slice(&o.stdout).unwrap();
        report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "vector")
            .cloned()
            .unwrap_or_else(|| panic!("{report}"))
    };
    assert_eq!(check(0)["status"], "ok");
    let cfg = Path::new(&db).join("vector.json");
    let saved = std::fs::read(&cfg).unwrap();
    std::fs::write(
        &cfg,
        br#"{"indexes":{"x":{"predicate":"urn:emb","dimension":0}}}"#,
    )
    .unwrap();
    assert!(check(1).to_string().contains("dimension"));
    std::fs::write(&cfg, saved).unwrap();
    // clone copies the configuration
    let copy = dir.path().join("copy");
    expect(
        &[
            "dataset",
            "clone",
            "--store",
            &db,
            "--to",
            copy.to_str().unwrap(),
        ],
        0,
    );
    assert!(copy.join("vector.json").exists());
    expect(
        &[
            "index", "vector", "drop", "--yes", "--store", &db, "--name", "emb",
        ],
        0,
    );
    assert!(!Path::new(&db).join("vector.json").exists());
    let o = expect(&["index", "vector", "status", "--store", &db], 0);
    assert_eq!(
        serde_json::from_slice::<J>(&o.stdout).unwrap(),
        serde_json::json!([])
    );
}

/// `vector create` without `--dim` takes the dimension of the vectors the predicate
/// holds, as `PUT /api/v1/datasets/{ds}/indexes/vector/{name}` does, and refuses a predicate without vectors
/// and a database that does not exist.
#[test]
fn vector_create_infers_the_dimension() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.nt");
    std::fs::write(&data, fixture(50)).unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let create = |loc: &str, name: &str, predicate: &str, code: i32| {
        expect(
            &[
                "index",
                "vector",
                "create",
                "--store",
                loc,
                "--name",
                name,
                "--predicate",
                predicate,
                "--quantization",
                "i8",
            ],
            code,
        )
    };
    let o = create(&db, "emb", "urn:emb", 0);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("created") && err.contains("50 rows"), "{err}");
    let o = expect(
        &["index", "vector", "status", "--store", &db, "--name", "emb"],
        0,
    );
    let s: J = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["dimension"], 3, "{s}");
    assert_eq!(s["skipped"]["wrongDimension"], 1);
    // a predicate without vectors needs --dim
    let o = create(&db, "none", "urn:nothing", 1);
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("--dim is missing"), "{err}");
    // without --dim there is nothing to read the dimension from, so no database is made
    let missing = dir.path().join("missing");
    create(missing.to_str().unwrap(), "emb", "urn:emb", 1);
    assert!(!missing.exists());
}

#[cfg(feature = "auth")]
#[test]
fn vector_index_on_a_server() {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let (_server, port) = common::ServerProcess::start(
        common::serve()
            .args(["--mem", "ds", "--data-dir"])
            .arg(dir.path().join("data"))
            .env_remove("SPARKLES_SERVER"),
        &dir.path().join("server.log"),
    );
    let url = format!("http://127.0.0.1:{port}");
    let t0 = Instant::now();
    while reqwest::blocking::get(format!("{url}/api/v1/server/ready"))
        .map_or(true, |r| !r.status().is_success())
    {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "server did not start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let remote = |args: &[&str], code: i32| {
        let mut a: Vec<&str> = args.to_vec();
        a.extend(["--server", &url, "--dataset", "ds"]);
        expect(&a, code)
    };
    expect(
        &[
            "update",
            "--server",
            &url,
            "--dataset",
            "ds",
            "INSERT DATA { <urn:a> <urn:emb> \"[1, 0, 0]\"^^<urn:x-sparkles:vector> . <urn:b> <urn:emb> \"[0, 1, 0]\"^^<urn:x-sparkles:vector> }",
        ],
        0,
    );
    let o = remote(
        &[
            "index",
            "vector",
            "create",
            "--name",
            "emb",
            "--predicate",
            "urn:emb",
            "--dim",
            "3",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("created"));
    let o = remote(&["index", "vector", "status", "--name", "emb"], 0);
    let s: J = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["state"], "ready");
    // the inserted vectors are served from the overlay
    assert_eq!(s["overlay"]["inserts"], 2);
    let o = remote(&["index", "vector", "list"], 0);
    assert!(String::from_utf8_lossy(&o.stdout).contains("urn:emb"));
    remote(&["index", "vector", "rebuild", "--name", "emb"], 0);
    remote(&["index", "vector", "drop", "--yes", "--name", "emb"], 0);
    remote(&["index", "vector", "drop", "--yes", "--name", "emb"], 1);
    let o = remote(&["index", "vector", "status"], 0);
    assert_eq!(
        serde_json::from_slice::<J>(&o.stdout).unwrap(),
        serde_json::json!([])
    );
    // without --dim the server infers the dimension from the predicate's vectors
    let o = remote(
        &[
            "index",
            "vector",
            "create",
            "--name",
            "inferred",
            "--predicate",
            "urn:emb",
        ],
        0,
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("created"));
    let o = remote(&["index", "vector", "status", "--name", "inferred"], 0);
    let s: J = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(s["dimension"], 3, "{s}");
    let o = remote(
        &[
            "index",
            "vector",
            "create",
            "--name",
            "none",
            "--predicate",
            "urn:nothing",
        ],
        1,
    );
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("cannot be inferred"), "{err}");
}

/// `vector create --embed-*`, `vector embed` and `vector reembed` against a mock
/// embeddings endpoint, with the API key from an environment variable.
#[test]
fn embeddings_from_the_command_line() {
    use sparkles::vector::embed::mock::MockProvider;
    let mock = MockProvider::start(8);
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data.nt");
    std::fs::write(
        &data,
        "<urn:a> <http://www.w3.org/2000/01/rdf-schema#label> \"alpha\" .\n\
         <urn:b> <http://www.w3.org/2000/01/rdf-schema#label> \"beta\"@en .\n",
    )
    .unwrap();
    let db = dir.path().join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--store", &db, data.to_str().unwrap()],
        0,
    );
    let url = mock.url();
    let run = |args: &[&str], code: i32| {
        let o = Command::new(BIN)
            .args(args)
            .env("MOCK_KEY", "sk-cli")
            .env_remove("SPARKLES_SERVER")
            .env_remove("RUST_LOG")
            .output()
            .unwrap();
        assert_eq!(
            o.status.code(),
            Some(code),
            "{args:?}\nstderr: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stderr).into_owned()
    };
    run(
        &[
            "index",
            "vector",
            "create",
            "--store",
            &db,
            "--name",
            "names",
            "--predicate",
            "urn:emb",
            "--dim",
            "8",
            "--embed-url",
            &url,
            "--embed-model",
            "mock-model",
            "--embed-from",
            "http://www.w3.org/2000/01/rdf-schema#label",
            "--embed-api-key-env",
            "MOCK_KEY",
        ],
        0,
    );
    // creating an index sends nothing; `vector embed` does
    assert_eq!(mock.state().requests, 0);
    let err = run(&["index", "vector", "embed", "--store", &db], 0);
    assert!(
        err.contains("2 vectors written, 0 failed, 0 waiting"),
        "{err}"
    );
    assert_eq!(
        mock.state().auth.last().unwrap().as_deref(),
        Some("Bearer sk-cli")
    );
    let o = expect(&["index", "vector", "list", "--store", &db], 0);
    let out = String::from_utf8_lossy(&o.stdout);
    // a store opened without a worker owes a pass: the list says nobody embeds here
    assert!(out.contains("paused (0 waiting)"), "{out}");
    let o = expect(
        &[
            "index", "vector", "status", "--store", &db, "--name", "names",
        ],
        0,
    );
    let j: J = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(j["embedding"]["model"], "mock-model");
    assert_eq!(j["overlay"]["inserts"], 2, "{j}");
    // again: nothing is sent
    run(&["index", "vector", "embed", "--store", &db], 0);
    assert_eq!(mock.state().inputs.len(), 2);
    let err = run(
        &[
            "index", "vector", "reembed", "--store", &db, "--name", "names",
        ],
        0,
    );
    assert!(err.contains("vector index names:"), "{err}");
    assert_eq!(mock.state().inputs.len(), 4);
    // a provider that fails ends the run with an error and keeps the work
    mock.state().fail = Some(503);
    let err = run(
        &[
            "index",
            "vector",
            "reembed",
            "--store",
            &db,
            "--name",
            "names",
            "--embed-timeout",
            "2",
        ],
        1,
    );
    assert!(err.contains("503"), "{err}");
    assert!(!err.contains("the mock is failing"), "{err}");
    // neither the status nor the default log names a key file that cannot be read
    mock.state().fail = None;
    let key = dir.path().join("marker-secret");
    run(
        &[
            "index",
            "vector",
            "create",
            "--store",
            &db,
            "--name",
            "filed",
            "--predicate",
            "urn:emb2",
            "--dim",
            "8",
            "--embed-url",
            &url,
            "--embed-model",
            "mock-model",
            "--embed-from",
            "http://www.w3.org/2000/01/rdf-schema#label",
            "--embed-api-key-file",
            key.to_str().unwrap(),
        ],
        0,
    );
    let err = run(
        &[
            "index",
            "vector",
            "embed",
            "--store",
            &db,
            "--name",
            "filed",
            "--embed-timeout",
            "2",
        ],
        1,
    );
    assert!(err.contains("the API key file cannot be read"), "{err}");
    assert!(!err.contains("marker-secret"), "{err}");
    assert!(!err.contains("os error"), "{err}");
}
