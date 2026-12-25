//! Loading Jena's syntaxes creates no temporary file. The process's temporary directory
//! is made a path that cannot hold one, so any attempt to write a copy fails the load.
//! The loads run in a child process, which starts with a temporary directory of its own
//! and removes it before the first load.

use oxrdf::{GraphName, NamedNode, Quad};
use sparkles::Dataset;
use sparkles::codec::{Codec, Level};
use sparkles::jena_formats::{JenaFormat, RdfWriter};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::Write;
use std::path::PathBuf;

const ALL: [JenaFormat; 4] = [
    JenaFormat::TriX,
    JenaFormat::Thrift,
    JenaFormat::Protobuf,
    JenaFormat::RdfJson,
];

fn n(s: &str) -> NamedNode {
    NamedNode::new(format!("http://ex.org/{s}")).unwrap()
}

fn encode(format: JenaFormat) -> Vec<u8> {
    let mut w = RdfWriter::new(format, Vec::new());
    for (i, graph) in [GraphName::DefaultGraph, GraphName::DefaultGraph]
        .into_iter()
        .enumerate()
    {
        let graph = if format.quads() && i == 1 {
            GraphName::NamedNode(n("g"))
        } else {
            graph
        };
        w.quad(&Quad::new(n("s"), n("p"), n(&format!("o{i}")), graph))
            .unwrap();
    }
    w.finish().unwrap()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = Codec::Gzip.writer(&mut out, Some(Level(1)), 1).unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap();
    out
}

#[test]
fn no_entry_point_writes_a_copy_of_a_jena_file() {
    const CHILD: &str = "SPARKLES_TEST_NO_TEMP_FILES_DIR";
    // The parent writes a random value to this file and to the variable, which shows the
    // child that the directory it removes files from is the parent's fixture.
    const MARKER: &str = "no-temp-files-fixture";
    const OWNER: &str = "SPARKLES_TEST_NO_TEMP_FILES_NONCE";
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else {
        let dir = tempfile::tempdir().unwrap();
        let temp = dir.path().join("temp");
        std::fs::create_dir(&temp).unwrap();
        let nonce = format!("{:016x}", RandomState::new().build_hasher().finish());
        std::fs::write(dir.path().join(MARKER), &nonce).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "no_entry_point_writes_a_copy_of_a_jena_file",
                "--nocapture",
            ])
            .env(CHILD, dir.path())
            .env(OWNER, &nonce)
            .env("TMPDIR", &temp)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let nonce = std::env::var(OWNER).expect("the parent test names its fixture");
    assert!(!nonce.is_empty());
    assert_eq!(std::fs::read_to_string(dir.join(MARKER)).unwrap(), nonce);
    let temp = dir.join("temp");
    assert_eq!(
        std::env::var_os("TMPDIR").as_deref(),
        Some(temp.as_os_str())
    );
    // an in-memory dataset builds its bulk loads in the temporary directory, so the
    // datasets are on disk, and they exist before the temporary directory becomes unusable
    let mut datasets: Vec<Dataset> = (0..ALL.len() * 5)
        .map(|i| Dataset::open(dir.join(format!("db{i}"))).unwrap())
        .collect();
    let mut files = Vec::new();
    for format in ALL {
        let bytes = encode(format);
        let plain = dir.join(format!("d.{}", format.file_extension()));
        let zipped = dir.join(format!("d.{}.gz", format.file_extension()));
        std::fs::write(&plain, &bytes).unwrap();
        std::fs::write(&zipped, gzip(&bytes)).unwrap();
        files.push((format, bytes, plain, zipped));
    }
    std::fs::remove_dir_all(&temp).unwrap();
    assert!(
        tempfile::NamedTempFile::new().is_err(),
        "the temporary directory is unusable"
    );

    let want = 2;
    for (format, bytes, plain, zipped) in files {
        let mut next = || datasets.pop().unwrap();
        assert_eq!(
            next().load_file(&plain).unwrap(),
            want,
            "{format:?} load_file"
        );
        assert_eq!(
            next().load_files([&plain, &zipped]).unwrap(),
            want,
            "{format:?} load_files"
        );
        let ds = next();
        ds.load_file_into(&zipped, "http://ex.org/t").unwrap();
        assert_eq!(ds.len(), want, "{format:?} load_file_into");
        assert_eq!(
            next().load_bytes(&bytes, format, None, None).unwrap(),
            want,
            "{format:?} load_bytes"
        );
        let stats = next()
            .update(&format!("LOAD <file://{}>", zipped.display()))
            .unwrap();
        assert_eq!(stats.inserted, want, "{format:?} LOAD");
    }
}
