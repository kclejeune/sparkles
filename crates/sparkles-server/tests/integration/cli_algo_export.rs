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
    let o = sparkles(dir, &["load", "--create", "--loc", "db", "data.trig"]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));

    let export = |args: &[&str]| {
        let mut all = vec!["algo", "export", "--loc", "db", "--out", "out/graph"];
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
