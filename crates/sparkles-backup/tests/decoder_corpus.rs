//! Replays the seeds of the fuzz targets in `fuzz/` (see its README.md), and checks how a
//! version that this build does not read is refused.

#[path = "../fuzz/src/checks.rs"]
mod checks;
#[path = "../../sparkles-io/tests/support/corpus.rs"]
mod corpus;

use corpus::{replay, write_seed};
use serde_json::{Value, json};
use sparkles_backup::blob::{self, BlobError};
use sparkles_backup::layout::{Marker, PIECE_BYTES};
use sparkles_backup::{Code, manifest};
use sparkles_core::formats;
use std::path::{Path, PathBuf};

#[global_allocator]
static ALLOCATOR: corpus::Measured = corpus::Measured;

fn seeds(target: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("fuzz/seeds")
        .join(target)
}

fn seed(target: &str, name: &str) -> Vec<u8> {
    std::fs::read(seeds(target).join(name)).unwrap()
}

#[test]
fn manifest_corpus() {
    replay(&seeds("backup_manifest"), checks::manifest, 256);
}

#[test]
fn blob_corpus() {
    replay(&seeds("backup_blob"), checks::blob, 128);
}

#[test]
fn marker_corpus() {
    replay(&seeds("backup_marker"), checks::marker, 256);
}

/// A manifest in pages names its version before anything else, and only version 1 is read.
#[test]
fn unknown_manifest_page_versions_are_refused() {
    let paged = seed("backup_manifest", "refused-page-version");
    assert_eq!(paged[..4], *b"SPKM");
    for version in 0..=u8::MAX {
        let mut paged = paged.clone();
        paged[4] = version;
        let code = manifest::parse(&paged).unwrap_err().code();
        if formats::BACKUP_MANIFEST_PAGES.reads(version.into()) {
            assert_eq!(code, Code::InvalidBackup);
        } else {
            assert_eq!(code, Code::IncompatibleFormat, "version {version}");
        }
    }
}

#[test]
fn unknown_manifest_and_index_formats_are_refused() {
    let valid: Value = serde_json::from_slice(&seed("backup_manifest", "valid-backup")).unwrap();
    for format in [0, 3, 99, u32::MAX] {
        assert!(!formats::BACKUP_MANIFEST.reads(format));
        let mut m = valid.clone();
        m["format"] = json!(format);
        let e = manifest::parse(&serde_json::to_vec(&m).unwrap()).unwrap_err();
        assert_eq!(e.code(), Code::InvalidBackup);
        assert_eq!(e.body()["field"], "format");
    }
    for format in [0, 1, 4, 8, 99, u32::MAX] {
        assert!(!formats::INDEX.reads(format));
        let mut m = valid.clone();
        m["indexFormat"] = json!(format);
        let m = manifest::parse(&serde_json::to_vec(&m).unwrap()).unwrap();
        let e = manifest::validate(&m, PIECE_BYTES, formats::INDEX.reads).unwrap_err();
        assert_eq!(e.code(), Code::IncompatibleFormat);
        assert!(e.to_string().contains(&format!("index format {format}")));
    }
}

#[test]
fn unknown_blob_formats_are_refused() {
    let valid = seed("backup_blob", "valid-raw");
    let (id, stored) = valid.split_first_chunk::<32>().unwrap();
    let id = blob::hex(id);
    for format in (0..=u8::MAX).filter(|f| !formats::BACKUP_BLOB.reads((*f).into())) {
        let mut stored = stored.to_vec();
        stored[4] = format;
        let e = blob::parse_header(&stored, &id).unwrap_err();
        assert!(matches!(&e, BlobError::Malformed { reason, .. } if reason.contains("format")));
        assert_eq!(blob::decode(&stored, &id, 0).unwrap_err(), e);
    }
}

#[test]
fn unknown_repository_formats_are_refused() {
    let valid: Value = serde_json::from_slice(&seed("backup_marker", "valid-marker")).unwrap();
    for format in [0, 3, 99, u32::MAX] {
        assert!(!formats::BACKUP_LAYOUT.reads(format));
        let mut m = valid.clone();
        m["format"] = json!(format);
        let e = Marker::parse(&serde_json::to_vec(&m).unwrap()).unwrap_err();
        assert_eq!(e.code(), Code::IncompatibleRepository);
        assert!(e.to_string().contains(&format!("format {format}")));
    }
}

/// Writes the seeds. Run it by name after changing an encoder:
/// `mbx test -p sparkles-backup --test decoder_corpus -- --ignored write_seeds`.
#[test]
#[ignore = "rewrites the tracked seeds"]
fn write_seeds() {
    let dir = seeds("backup_blob");
    let with_id = |plain: &[u8], stored: &[u8]| {
        use sha2::{Digest, Sha256};
        [&Sha256::digest(plain)[..], stored].concat()
    };
    let text = "prefix ex: <http://example.org/> ".repeat(40);
    let raw = blob::encode(b"gen-0001\n", false);
    let lz4 = blob::encode(text.as_bytes(), true);
    assert_eq!(lz4.codec, blob::Codec::Lz4);
    write_seed(&dir, "valid-raw", &with_id(b"gen-0001\n", &raw.bytes));
    write_seed(
        &dir,
        "valid-empty",
        &with_id(b"", &blob::encode(b"", true).bytes),
    );
    write_seed(&dir, "valid-lz4", &with_id(text.as_bytes(), &lz4.bytes));
    let mut wrong = lz4.bytes.to_vec();
    // the frame holds more than the header claims
    wrong[8] = 3;
    wrong[9] = 0;
    write_seed(&dir, "refused-length", &with_id(text.as_bytes(), &wrong));
    let mut zstd = raw.bytes.to_vec();
    zstd[5] = blob::Codec::Zstd as u8;
    write_seed(&dir, "refused-codec", &with_id(b"gen-0001\n", &zstd));
    let mut format = raw.bytes.to_vec();
    format[4] = 9;
    write_seed(&dir, "refused-format", &with_id(b"gen-0001\n", &format));

    let dir = seeds("backup_marker");
    let marker = Marker::new(
        "7d0e5c1a-0000-4000-8000-000000000002".parse().unwrap(),
        "2026-01-02T03:04:05.000Z".into(),
    );
    let mut value: Value = serde_json::from_slice(&marker.to_bytes()).unwrap();
    // the seed does not change with the release
    value["createdBy"] = json!("sparkles 0.1.0");
    let write = |dir: &Path, name: &str, v: &Value| {
        write_seed(dir, name, &serde_json::to_vec_pretty(v).unwrap());
    };
    write(&dir, "valid-marker", &value);
    value["format"] = json!(99);
    write(&dir, "refused-format", &value);
    value["format"] = json!(2);
    write(&dir, "refused-settings", &value);

    let dir = seeds("backup_manifest");
    let file = |path: &str, size: u64| {
        json!({
            "path": path, "kind": "immutable", "size": size, "sha256": "a".repeat(64),
            "blobs": [{"id": "b".repeat(64), "size": size}]
        })
    };
    let valid = json!({
        "format": 1, "kind": "sparkles-backup", "name": "b1",
        "id": "0b6e5c1a-0000-4000-8000-000000000001",
        "repositoryId": "7d0e5c1a-0000-4000-8000-000000000002",
        "dataset": {"name": "ds", "id": "3f1c9a2e-0000-4000-8000-000000000003", "type": "persistent"},
        "commit": {"seq": 4, "parent": 3, "ref": "commit:4", "timestamp": "2026-01-02T03:04:05.000Z",
                   "kind": "update", "inserted": 1, "deleted": 0, "quads": 3,
                   "generation": "gen-0001", "bulk": false, "exact": true},
        "generation": "gen-0001", "indexFormat": 5,
        "created": "2026-01-02T03:04:05.000Z", "completed": "2026-01-02T03:04:06.000Z",
        "millis": 106, "server": {"version": "0.1.0"}, "parent": null,
        "policy": null, "run": null, "note": null,
        "files": [file("CURRENT", 8), file("commits.bin", 64), file("gen-0001/spo.dat", 207),
                  file("gen-0001/wal.log", 0)],
        "stats": {"logicalBytes": 0, "addedBytes": 0, "files": 0, "blobs": 0,
                  "newBlobs": 0, "reusedBlobs": 0},
        "derived": {"text": null}, "encryption": null
    });
    write(&dir, "valid-backup", &valid);
    let changed = |name: &str, change: &dyn Fn(&mut Value)| {
        let mut m = valid.clone();
        change(&mut m);
        write(&dir, name, &m);
    };
    changed("refused-format", &|m| m["format"] = json!(99));
    changed("refused-index-format", &|m| m["indexFormat"] = json!(99));
    changed("refused-path", &|m| {
        m["files"][0]["path"] = json!("../CURRENT")
    });
    changed("refused-size", &|m| {
        m["files"][0]["blobs"] = json!([
            {"id": "b".repeat(64), "size": u64::MAX}, {"id": "b".repeat(64), "size": 9}
        ]);
    });
    let index = [&b"SPKM-index-1\0"[..], blob::blob_id(b"").as_bytes()].concat();
    let paged = |version: u8| {
        let mut out = b"SPKM".to_vec();
        out.push(version);
        out.extend((index.len() as u32).to_le_bytes());
        out.extend(&index);
        out
    };
    write_seed(&dir, "refused-page-version", &paged(2));
    write_seed(&dir, "refused-no-pages", &paged(1));
}
