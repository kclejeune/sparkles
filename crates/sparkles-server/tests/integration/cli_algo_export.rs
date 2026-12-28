//! `sparkles algo export` run as the real binary: the two files it writes, what it prints
//! and what it refuses.

use crate::common::{run_in as sparkles, stderr as err};

const DATA: &str = r#"@prefix ex: <http://ex.org/> .
ex:a ex:p ex:b . ex:b ex:p ex:c .
ex:g { ex:x ex:p ex:y . }
"#;

/// The end of an Arrow IPC stream.
const END: [u8; 8] = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

#[test]
fn export_writes_both_tables() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    std::fs::write(dir.join("data.trig"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.trig"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let export = |args: &[&str]| {
        let mut all = vec![
            "graph",
            "algo",
            "export",
            "--store",
            "db",
            "--output",
            "out/graph",
        ];
        all.extend(args);
        sparkles(dir, &all)
    };
    let read = |name: &str| std::fs::read(dir.join("out/graph").join(name)).unwrap();
    let o = export(&[
        "--predicate",
        "http://ex.org/p",
        "--direction",
        "undirected",
    ]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let info: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(info["nodes"], 3, "{info}");
    assert_eq!(info["edges"], 4, "{info}");
    assert_eq!(info["direction"], "undirected");
    assert_eq!(info["symmetric"], true);
    assert_eq!(info["weighted"], false);
    let (nodes, edges) = (read("nodes.arrows"), read("edges.arrows"));
    for table in [&nodes, &edges] {
        assert_eq!(table[..4], END[..4]);
        assert!(table.ends_with(&END));
    }
    assert!(contains(&nodes, "http://ex.org/a"));
    assert!(!contains(&nodes, "http://ex.org/x"));

    // another export replaces the files
    let o = export(&["--graph", "http://ex.org/g"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let info: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(info["edges"], 1, "{info}");
    assert_eq!(info["graph"], "http://ex.org/g");
    assert!(contains(&read("nodes.arrows"), "http://ex.org/x"));

    for (args, message) in [
        (&["--projection", "missing"][..], "no named projection"),
        (&["--direction", "sideways"], "direction"),
        (&["--default-weight", "2"], "--weight"),
    ] {
        let o = export(args);
        assert_ne!(o.status.code(), Some(0), "{args:?}");
        assert!(err(&o).contains(message), "{args:?}: {}", err(&o));
    }
    // a refused export leaves the files of the last one
    assert!(contains(&read("nodes.arrows"), "http://ex.org/x"));
}

/// A database in `dir` with one commit.
fn load(dir: &std::path::Path) {
    std::fs::write(dir.join("data.trig"), DATA).unwrap();
    let o = sparkles(dir, &["load", "--create", "--store", "db", "data.trig"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
}

#[test]
fn export_keeps_the_other_files_of_its_directory() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    load(dir);
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    for name in ["nodes.tmp", "edges.tmp", "nodes.arrows.tmp"] {
        std::fs::write(out.join(name), "mine").unwrap();
    }
    let export = || {
        sparkles(
            dir,
            &[
                "graph", "algo", "export", "--store", "db", "--output", "out",
            ],
        )
    };
    let names = || {
        let mut names: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };
    let o = export();
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let all = [
        "edges.arrows",
        "edges.tmp",
        "nodes.arrows",
        "nodes.arrows.tmp",
        "nodes.tmp",
    ];
    assert_eq!(names(), all);
    for name in ["nodes.tmp", "edges.tmp", "nodes.arrows.tmp"] {
        assert_eq!(std::fs::read(out.join(name)).unwrap(), b"mine");
    }
    // both tables name the export that the command printed
    let info: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    let id = info["export"].as_str().unwrap();
    for name in ["nodes.arrows", "edges.arrows"] {
        assert!(contains(&std::fs::read(out.join(name)).unwrap(), id));
    }

    // when the edges cannot be written the nodes stay those of the last export
    let nodes = std::fs::read(out.join("nodes.arrows")).unwrap();
    std::fs::remove_file(out.join("edges.arrows")).unwrap();
    std::fs::create_dir(out.join("edges.arrows")).unwrap();
    let o = export();
    assert_ne!(o.status.code(), Some(0));
    assert!(err(&o).contains("not a regular file"), "{}", err(&o));
    assert_eq!(std::fs::read(out.join("nodes.arrows")).unwrap(), nodes);
    assert_eq!(names(), all);
}

#[test]
fn export_refuses_a_timeout_that_is_no_duration() {
    let d = tempfile::tempdir().unwrap();
    let dir = d.path();
    load(dir);
    // a commit after the one that is read as a past state
    let insert = "INSERT DATA { <http://ex.org/c> <http://ex.org/p> <http://ex.org/d> }";
    let o = sparkles(dir, &["update", "--store", "db", insert]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let run = |command: &[&str], timeout: &str| {
        let timeout = format!("--timeout={timeout}");
        let mut args = vec!["graph", "algo"];
        args.extend(command);
        args.extend(["--store", "db", &timeout]);
        sparkles(dir, &args)
    };
    let export = ["export", "--output", "out"];
    for timeout in ["nan", "inf", "-1", "1e300", "1e19", "soon"] {
        for command in [&export[..], &["run", "wcc"]] {
            let o = run(command, timeout);
            assert_eq!(o.status.code(), Some(2), "{timeout}: {}", err(&o));
            assert!(err(&o).contains("nonnegative seconds"), "{}", err(&o));
        }
    }
    // the timeout covers the head and the reading of a past state
    for at in [
        &["export", "--output", "out"][..],
        &["export", "--output", "out", "--at", "1"],
    ] {
        let o = run(at, "0");
        assert_ne!(o.status.code(), Some(0));
        assert!(!err(&o).contains("panicked"), "{}", err(&o));
        assert!(!dir.join("out").exists(), "nothing is written");
        let o = run(at, "60");
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        let info: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(info["edges"], if at.len() == 3 { 3 } else { 2 }, "{info}");
        std::fs::remove_dir_all(dir.join("out")).unwrap();
    }
}
