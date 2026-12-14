//! The explicit index paths share the legacy CLI's reports, statuses, and store changes.

use crate::common;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn cli(args: &[&str]) -> Command {
    let mut cmd = common::cli();
    cmd.args(args)
        .env_remove("SPARKLES_SERVER")
        .env_remove("SPARKLES_TOKEN")
        .env_remove("SPARKLES_TEXT_DICTS")
        .env_remove("SPARKLES_GEO_CRS")
        .env_remove("RUST_BACKTRACE")
        .env_remove("RUST_LIB_BACKTRACE")
        .env("RUST_LOG", "off");
    cmd
}

#[track_caller]
fn expect(args: &[&str], code: i32) -> Output {
    common::expect_exit(&mut cli(args), code, args)
}

#[track_caller]
fn same_output(legacy: &[&str], preferred: &[&str], code: i32) -> Output {
    let old = expect(legacy, code);
    let new = expect(preferred, code);
    assert_eq!(new.stdout, old.stdout, "{preferred:?}");
    assert_eq!(new.stderr, old.stderr, "{preferred:?}");
    new
}

fn load(root: &Path, fixture: &str) -> String {
    let data = root.join("data.nt");
    fs::write(&data, fixture).unwrap();
    let db = root.join("db").to_str().unwrap().to_string();
    expect(
        &["load", "--create", "--loc", &db, data.to_str().unwrap()],
        0,
    );
    db
}

fn json(out: Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap()
}

#[track_caller]
fn same_status(legacy: &[&str], preferred: &[&str]) -> Value {
    let (old, new) = (expect(legacy, 0), expect(preferred, 0));
    assert_eq!(new.stderr, old.stderr, "{preferred:?}");
    let mut old = json(old);
    let mut new = json(new);
    // A store open can attach a different build timestamp and duration to the status.
    for status in [&mut old, &mut new] {
        if let Some(build) = status.get_mut("lastBuild").and_then(Value::as_object_mut) {
            assert!(build.remove("at").is_some());
            assert!(build.remove("ms").is_some());
        }
    }
    assert_eq!(new, old, "{preferred:?}");
    new
}

#[track_caller]
fn receipt(args: &[&str], message: &str) {
    let out = expect(args, 0);
    assert!(out.stdout.is_empty(), "{args:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(message), "{args:?}: {stderr}");
}

#[cfg(any(feature = "text", feature = "geo"))]
#[track_caller]
fn rejects_config(args: &[&str], message: &str) {
    let out = expect(args, 1);
    assert!(out.stdout.is_empty(), "{args:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains(message), "{args:?}: {stderr}");
}

#[track_caller]
fn status_help(out: Output) {
    let help = String::from_utf8(out.stdout).unwrap();
    let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for detail in [
        "database that does not exist is an error",
        "recovers index state",
        "promote pending text settings",
    ] {
        assert!(words.contains(detail), "{detail}: {help}");
    }
}

#[test]
fn index_paths_are_discoverable() {
    let root = expect(&["--help"], 0);
    let help = String::from_utf8(root.stdout).unwrap();
    let (_, section) = help
        .split_once("Search, reasoning, and validation:\n")
        .unwrap();
    let names = section.split("\n\n").next().unwrap();
    assert!(
        names.split([' ', ',', '\n']).any(|name| name == "index"),
        "{names}"
    );
    assert!(!help.contains("Other commands:"), "{help}");

    let index = expect(&["index", "--help"], 0);
    let help = String::from_utf8(index.stdout).unwrap();
    assert_eq!(
        help.lines().any(|line| line.starts_with("  dict ")),
        cfg!(feature = "text-cjk-dict")
    );
    let dir = tempfile::tempdir().unwrap();
    expect(&["man", "--dir", dir.path().to_str().unwrap()], 0);
    let completion = expect(&["completions", "bash"], 0);
    let completion = String::from_utf8(completion.stdout).unwrap();
    let mut paths = vec![
        ("text", &["build", "rebuild", "status", "disable"][..]),
        ("geo", &["build", "rebuild", "status", "disable"][..]),
        (
            "vector",
            &[
                "create", "drop", "rebuild", "list", "status", "embed", "reembed",
            ][..],
        ),
    ];
    if cfg!(feature = "text-cjk-dict") {
        paths.push(("dict", &["fetch", "install", "list"]));
    } else {
        expect(&["index", "dict", "--help"], 2);
        expect(&["text-dict", "--help"], 2);
        assert!(!dir.path().join("sparkles-index-dict.1").exists());
        assert!(!completion.contains("sparkles__subcmd__index__subcmd__dict"));
    }
    for (family, operations) in paths {
        expect(&["help", "index", family], 0);
        let local_index = matches!(family, "text" | "geo");
        if local_index {
            status_help(expect(&[&format!("{family}-index"), "--help"], 0));
        }
        for operation in operations {
            let help = expect(&["index", family, operation, "--help"], 0);
            if local_index && *operation == "status" {
                status_help(help);
            }
            let page = dir
                .path()
                .join(format!("sparkles-index-{family}-{operation}.1"));
            assert!(page.is_file(), "{}", page.display());
            assert!(completion.contains(&format!(
                "sparkles__subcmd__index__subcmd__{family}__subcmd__{operation}"
            )));
        }
    }
}

#[test]
fn read_only_index_commands_leave_missing_db_uncreated() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("typo");
    let loc = db.to_str().unwrap();
    let mut routes: Vec<Vec<&str>> = vec![
        vec!["index", "vector", "status", "--loc", loc],
        vec!["index", "vector", "list", "--loc", loc],
    ];
    if cfg!(feature = "text") {
        routes.push(vec!["index", "text", "status", "--loc", loc]);
        routes.push(vec!["index", "text", "disable", "--loc", loc]);
        routes.push(vec!["text-index", "--loc", loc, "--status"]);
    }
    if cfg!(feature = "geo") {
        routes.push(vec!["index", "geo", "status", "--loc", loc]);
        routes.push(vec!["index", "geo", "disable", "--loc", loc]);
    }
    for args in routes {
        let out = expect(&args, 1);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("is not a database directory"),
            "{args:?}: {stderr}"
        );
        assert!(!db.exists(), "{args:?} created the database");
    }
}

#[cfg(feature = "text")]
#[test]
fn invalid_text_language_leaves_missing_db_uncreated() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("unopened");
    let loc = db.to_str().unwrap();
    let option = ["--loc", loc, "--language", "en=bogus"];
    for route in [
        &["text-index"][..],
        &["text-index", "--rebuild"],
        &["index", "text", "build"],
        &["index", "text", "rebuild"],
    ] {
        let args = [route, &option].concat();
        rejects_config(&args, "languages: unknown analyzer \"bogus\"");
        assert!(!db.exists(), "{args:?} created the database");
    }
}

#[cfg(feature = "text")]
#[test]
fn text_spellings_share_the_index_and_legacy_mode_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let db = load(dir.path(), "<urn:a> <urn:label> \"testing\"@en .\n");
    let settings = Path::new(&db).join("text.json");
    let files = Path::new(&db).join("text");

    let status = || {
        json(same_output(
            &["text-index", "--loc", &db, "--status"],
            &["index", "text", "status", "--loc", &db],
            0,
        ))
    };
    assert_eq!(status()["enabled"], false);
    assert!(!settings.exists());

    receipt(
        &[
            "index",
            "text",
            "build",
            "--loc",
            &db,
            "--predicate",
            "urn:label",
            "--language",
            "en",
        ],
        "text index: 1 docs (1 predicates)",
    );
    let saved = fs::read(&settings).unwrap();
    assert!(files.is_dir());

    // The index is published, but promotion of its settings was interrupted.
    let config: sparkles::text::TextConfig =
        sparkles::formats::settings_from_slice("text.json", &saved).unwrap();
    let intent = serde_json::json!({ "base": null, "config": config });
    let pending = Path::new(&db).join("text.pending.json");
    let pending_bytes = sparkles::formats::settings_to_vec("text.pending.json", &intent).unwrap();
    fs::write(&pending, &pending_bytes).unwrap();
    fs::remove_file(&settings).unwrap();
    rejects_config(
        &[
            "index",
            "text",
            "build",
            "--loc",
            &db,
            "--language",
            "en=bogus",
        ],
        "languages: unknown analyzer \"bogus\"",
    );
    assert_eq!(fs::read(&pending).unwrap(), pending_bytes);
    assert!(!settings.exists());

    let before = json(same_output(
        &[
            "text-index",
            "--loc",
            &db,
            "--status",
            "--rebuild",
            "--language",
            "en=bogus",
        ],
        &["index", "text", "status", "--loc", &db],
        0,
    ));
    assert_eq!(before["docs"], 1);
    assert!(!pending.exists());
    assert_eq!(fs::read(&settings).unwrap(), saved);
    assert_eq!(status(), before);

    receipt(
        &["index", "text", "rebuild", "--loc", &db],
        "text index: 1 docs (1 predicates)",
    );
    assert_eq!(fs::read(&settings).unwrap(), saved);
    let rebuilt = status();
    assert_eq!(rebuilt["docs"], 1);
    assert!(rebuilt["epoch"].as_u64().unwrap() > before["epoch"].as_u64().unwrap());

    let old = expect(
        &[
            "text-index",
            "--loc",
            &db,
            "--rebuild",
            "--status",
            "--disable",
            "--language",
            "en=bogus",
        ],
        0,
    );
    assert!(!settings.exists());
    assert!(!files.exists());
    receipt(
        &["text-index", "--loc", &db],
        "text index: 1 docs (all predicates)",
    );
    let new = expect(&["index", "text", "disable", "--loc", &db], 0);
    assert_eq!((new.stdout, new.stderr), (old.stdout, old.stderr));
    assert!(!settings.exists());
    assert!(!files.exists());
    assert_eq!(status()["enabled"], false);
}

#[cfg(feature = "geo")]
#[test]
fn invalid_geo_distance_leaves_missing_db_uncreated() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("unopened");
    let loc = db.to_str().unwrap();
    let option = ["--loc", loc, "--distance", "bogus"];
    for route in [
        &["geo-index"][..],
        &["geo-index", "--rebuild"],
        &["index", "geo", "build"],
        &["index", "geo", "rebuild"],
    ] {
        let args = [route, &option].concat();
        rejects_config(&args, "--distance bogus: geodesic or haversine");
        assert!(!db.exists(), "{args:?} created the database");
    }
}

#[cfg(feature = "geo")]
#[test]
fn geo_spellings_share_settings_and_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = load(
        dir.path(),
        "<urn:a> <http://www.opengis.net/ont/geosparql#asWKT> \"POINT(2 2)\"^^<http://www.opengis.net/ont/geosparql#wktLiteral> .\n",
    );
    let settings = Path::new(&db).join("geo.json");
    let status = || {
        same_status(
            &["geo-index", "--loc", &db, "--status", "--distance", "bogus"],
            &["index", "geo", "status", "--loc", &db],
        )
    };
    assert_eq!(status()["enabled"], false);
    assert!(!settings.exists());
    receipt(
        &[
            "index",
            "geo",
            "build",
            "--loc",
            &db,
            "--distance",
            "haversine",
        ],
        "spatial index: 1 rows",
    );
    let saved = fs::read(&settings).unwrap();
    let s = status();
    assert_eq!(s["config"]["distance"], "haversine");
    let files = Path::new(&db)
        .join(s["generation"].as_str().unwrap())
        .join("geo");
    let packed = files.join("rtree.spkg");
    // Mark the healthy packed tree without changing its contents. An ordinary
    // open can reuse it, while a forced rebuild publishes a fresh file.
    fs::OpenOptions::new()
        .write(true)
        .open(&packed)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let modified = || fs::metadata(&packed).unwrap().modified().unwrap();
    let marker = modified();
    receipt(
        &["index", "geo", "build", "--loc", &db],
        "spatial index: 1 rows",
    );
    assert_eq!(modified(), marker);
    receipt(
        &["index", "geo", "rebuild", "--loc", &db],
        "spatial index: 1 rows",
    );
    assert_ne!(modified(), marker);

    fs::remove_file(&packed).unwrap();
    rejects_config(
        &[
            "index",
            "geo",
            "rebuild",
            "--loc",
            &db,
            "--distance",
            "bogus",
        ],
        "--distance bogus: geodesic or haversine",
    );
    assert!(!packed.exists());
    let recovered = json(expect(&["index", "geo", "status", "--loc", &db], 0));
    assert_eq!(recovered["config"]["distance"], "haversine");
    assert_eq!(recovered["files"]["opened"], false);
    assert!(packed.is_file());
    let conflict = expect(&["geo-index", "--loc", &db, "--status", "--disable"], 2);
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("cannot be used with"));
    assert_eq!(fs::read(&settings).unwrap(), saved);
    let new = expect(&["index", "geo", "disable", "--loc", &db], 0);
    assert!(!settings.exists());
    assert!(!files.exists());
    receipt(&["geo-index", "--loc", &db], "spatial index: 1 rows");
    let old = expect(
        &[
            "geo-index",
            "--loc",
            &db,
            "--disable",
            "--distance",
            "bogus",
        ],
        0,
    );
    assert_eq!((new.stdout, new.stderr), (old.stdout, old.stderr));
    assert!(!settings.exists());
    assert!(!files.exists());
    assert_eq!(status()["enabled"], false);
}

#[test]
fn vector_spellings_share_the_named_index_and_target_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let db = load(
        dir.path(),
        "<urn:a> <urn:emb> \"[1, 2]\"^^<urn:x-sparkles:vector> .\n",
    );
    let settings = Path::new(&db).join("vector.json");
    receipt(
        &[
            "index",
            "vector",
            "create",
            "--loc",
            &db,
            "--name",
            "emb",
            "--predicate",
            "urn:emb",
            "--dim",
            "2",
        ],
        "vector index emb created: 1 rows",
    );
    assert!(settings.is_file());
    let s = same_status(
        &["vector", "status", "--loc", &db, "--name", "emb"],
        &[
            "--cache-mb",
            "64",
            "index",
            "vector",
            "--result-cache-mb",
            "0",
            "status",
            "--loc",
            &db,
            "--name",
            "emb",
            "--service-cache-mb",
            "0",
        ],
    );
    assert_eq!(s["rows"], 1);
    let old = expect(&["vector", "list", "--loc", &db], 0);
    let new = cli(&["index", "vector", "list", "--loc", &db])
        .env("SPARKLES_SERVER", "http://127.0.0.1:1")
        .output()
        .unwrap();
    assert_eq!(new.status.code(), Some(0));
    // Each local open snapshots its own asynchronous vector startup.
    for out in [old, new] {
        assert!(out.stderr.is_empty());
        let stdout = String::from_utf8(out.stdout).unwrap();
        let mut lines = stdout.lines();
        assert_eq!(
            lines.next().unwrap().split_whitespace().collect::<Vec<_>>(),
            [
                "NAME",
                "STATE",
                "DIM",
                "METRIC",
                "ROWS",
                "HNSW",
                "EMBEDDING",
                "PREDICATE"
            ],
        );
        let row: Vec<_> = lines.next().unwrap().split_whitespace().collect();
        assert!(
            matches!(
                row.as_slice(),
                [
                    "emb",
                    "building",
                    "2",
                    "cosine",
                    "0" | "1",
                    "M=16",
                    "ef=128",
                    "-",
                    "urn:emb"
                ] | [
                    "emb", "ready", "2", "cosine", "1", "M=16", "ef=128", "-", "urn:emb"
                ]
            ),
            "{stdout}"
        );
        assert!(lines.next().is_none(), "{stdout}");
    }
    same_output(
        &["vector", "status", "--loc", &db, "--name", "unknown"],
        &[
            "index", "vector", "status", "--loc", &db, "--name", "unknown",
        ],
        1,
    );
    receipt(
        &["index", "vector", "rebuild", "--loc", &db, "--name", "emb"],
        "vector index emb rebuilt: 1 rows",
    );
    receipt(
        &["index", "vector", "drop", "--loc", &db, "--name", "emb"],
        "vector index emb dropped",
    );
    assert!(!settings.exists());
    assert_eq!(
        json(same_output(
            &["vector", "status", "--loc", &db],
            &["index", "vector", "status", "--loc", &db],
            0,
        )),
        serde_json::json!([]),
    );
}

#[cfg(feature = "text-cjk-dict")]
#[test]
fn dict_spellings_share_the_installed_dictionary() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("words.txt");
    let license = dir.path().join("LICENSE");
    let dicts = dir.path().join("dicts");
    fs::write(&source, "研究 2000 vn\n生命 1500 n\n").unwrap();
    fs::write(&license, "test license\n").unwrap();
    receipt(
        &[
            "index",
            "dict",
            "install",
            "zh-dict",
            "--from",
            source.to_str().unwrap(),
            "--license",
            license.to_str().unwrap(),
            "--dir",
            dicts.to_str().unwrap(),
        ],
        "installed zh-dict: 2 words",
    );
    let rows = json(same_output(
        &[
            "text-dict",
            "list",
            "--json",
            "--dir",
            dicts.to_str().unwrap(),
        ],
        &[
            "index",
            "dict",
            "list",
            "--json",
            "--dir",
            dicts.to_str().unwrap(),
        ],
        0,
    ));
    assert_eq!(rows[0]["words"], 2);
    assert!(dicts.join("zh-dict.sdict").is_file());
    assert_eq!(
        fs::read(dicts.join("zh-dict.license.txt")).unwrap(),
        b"test license\n"
    );
    same_output(
        &[
            "text-dict",
            "fetch",
            "invalid",
            "--dir",
            dicts.to_str().unwrap(),
        ],
        &[
            "index",
            "dict",
            "fetch",
            "invalid",
            "--dir",
            dicts.to_str().unwrap(),
        ],
        1,
    );
}

#[test]
fn unavailable_features_keep_their_guards() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("unopened");
    let loc = db.to_str().unwrap();
    for (feature, family, legacy, message, invalid_option) in [
        (
            cfg!(feature = "text"),
            "text",
            "text-index",
            "built without full-text search",
            ["--language", "en=bogus"],
        ),
        (
            cfg!(feature = "geo"),
            "geo",
            "geo-index",
            "built without GeoSPARQL",
            ["--distance", "bogus"],
        ),
    ] {
        if !feature {
            for (mode, flag) in [
                ("status", "--status"),
                ("rebuild", "--rebuild"),
                ("disable", "--disable"),
                ("build", ""),
            ] {
                let mut old = vec![legacy, "--loc", loc];
                if !flag.is_empty() {
                    old.push(flag);
                }
                let mut new = vec!["index", family, mode, "--loc", loc];
                old.extend(invalid_option);
                if matches!(mode, "build" | "rebuild") {
                    new.extend(invalid_option);
                }
                let out = same_output(&old, &new, 2);
                assert!(out.stdout.is_empty());
                assert!(String::from_utf8_lossy(&out.stderr).contains(message));
            }
        }
    }
    if !cfg!(feature = "auth") {
        let target = ["--server", "http://127.0.0.1:1", "--dataset", "test"];
        let mut old = vec!["vector", "status"];
        old.extend(target);
        let mut new = vec!["index", "vector", "status"];
        new.extend(target);
        let out = same_output(&old, &new, 1);
        assert!(String::from_utf8_lossy(&out.stderr).contains("built without the remote client"));
    }
    assert!(!db.exists());
}
