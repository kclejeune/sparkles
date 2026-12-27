//! Replays the seeds of the fuzz targets in `fuzz/` (see its README.md), damages every file
//! of a small database, and checks how a version that this build does not read is refused.

#[path = "../fuzz/src/checks.rs"]
mod checks;
#[path = "../../sparkles-io/tests/support/corpus.rs"]
mod corpus;

use corpus::{on_small_stack, replay, write_seed};
use serde_json::{Value, json};
use sparkles_core::builder::{BuildOptions, IndexFormat, parse_index_meta};
use sparkles_core::id::Id;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::vocab::fsst::{Encoder, Tables};
use sparkles_core::vocab::parse_delta;
use sparkles_core::{Error, commit, control, formats, fuzzing};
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
fn index_corpus() {
    replay(&seeds("core_index"), checks::index, 256);
}

#[test]
fn meta_corpus() {
    replay(&seeds("core_meta"), checks::meta, 128);
}

#[test]
fn wal_corpus() {
    replay(&seeds("core_wal"), checks::wal, 128);
}

#[test]
fn records_corpus() {
    replay(&seeds("core_records"), checks::records, 128);
}

#[test]
fn database_corpus() {
    replay(&seeds("core_database"), checks::database, 4);
}

/// `sparkles check` reports on a database whatever happened to one of its files.
fn damage_every_file(layout: usize) {
    on_small_stack(move || {
        for (name, original) in checks::template(layout) {
            let step = original.len().div_ceil(3).max(1);
            for at in (0..original.len()).step_by(step) {
                let _ = checks::check_with(layout, name, &original[..at]);
                let mut bytes = original.clone();
                bytes[at] ^= 0x81;
                let _ = checks::check_with(layout, name, &bytes);
            }
        }
    });
}

#[test]
fn every_file_of_a_flat_database_can_be_damaged() {
    damage_every_file(0);
}

#[test]
fn every_file_of_a_partitioned_database_can_be_damaged() {
    damage_every_file(1);
}

#[test]
fn unknown_index_versions_are_unsupported() {
    for format in formats::INDEX.reads {
        let valid = seed("core_meta", &format!("valid-format-{format}"));
        let mut meta: Value = serde_json::from_slice(&valid).unwrap();
        assert_eq!(meta["format_version"], json!(format));
        for version in [0, 1, 4, 8, 99, u32::MAX] {
            assert!(!formats::INDEX.reads(version));
            meta["format_version"] = json!(version);
            // a later version may change everything beside its number
            for bytes in [
                serde_json::to_vec(&meta).unwrap(),
                format!("{{\"format_version\":{version},\"quads\":\"?\"}}").into_bytes(),
            ] {
                let e = parse_index_meta(&bytes, "gen-0001", None).unwrap_err();
                assert!(matches!(e, Error::Unsupported(_)), "version {version}: {e}");
                assert!(e.to_string().contains(&version.to_string()), "{e}");
            }
        }
    }
}

#[test]
fn unknown_block_and_vocabulary_header_versions_are_refused() {
    let header = seed("core_index", "valid-segments");
    let mut header = header[2..].to_vec();
    header[12..16].copy_from_slice(b"BP01");
    assert!(fuzzing::segment_header(&header, false).is_err());
    assert!(fuzzing::segment_header(&header, true).unwrap().1);
    for version in [*b"BP02", [1, 0, 0, 0], [0xff; 4]] {
        header[12..16].copy_from_slice(&version);
        for range in [false, true] {
            let e = fuzzing::segment_header(&header, range).unwrap_err();
            assert!(e.to_string().contains("codec version"), "{e}");
        }
    }

    let sparse = seed("core_index", "valid-sparse-index");
    let blocks = u16::from_le_bytes([sparse[1], sparse[2]]).into();
    let mut sparse = sparse[3..].to_vec();
    assert!(fuzzing::sparse_index(&sparse, blocks, 1 << 32).is_some());
    for digit in b"03456789" {
        sparse[7] = *digit;
        assert!(fuzzing::sparse_index(&sparse, blocks, 1 << 32).is_none());
    }

    let mut tables = seed("core_index", "valid-fsst")[1..].to_vec();
    for version in [0u32, 2, u32::MAX] {
        tables[8..12].copy_from_slice(&version.to_le_bytes());
        assert!(matches!(
            Tables::decode(&tables),
            Err(Error::Unsupported(_))
        ));
    }
}

#[test]
fn unknown_log_and_record_versions_are_unsupported() {
    let mut log = seed("core_wal", "valid-control")[1..].to_vec();
    for version in [0u32, 4, 99, u32::MAX] {
        assert!(!formats::WAL.reads(version));
        log[8..12].copy_from_slice(&version.to_le_bytes());
        assert!(matches!(
            fuzzing::wal_version(&log),
            Err(Error::Unsupported(_))
        ));
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, &log).unwrap();
        let read = fuzzing::read_wal(file.reopen().unwrap(), 0);
        assert!(matches!(read, Err(Error::Unsupported(_))), "{read:?}");
    }

    let mut frame = seed("core_records", "valid-frame")[1..].to_vec();
    frame[0] = 2;
    assert!(matches!(
        control::Frame::decode(&frame),
        Err(Error::Unsupported(_))
    ));
    for version in [0u32, 2, u32::MAX] {
        let changed = |name: &str| {
            let mut bytes = seed("core_records", name)[1..].to_vec();
            bytes[8..12].copy_from_slice(&version.to_le_bytes());
            bytes
        };
        let checkpoint = control::decode_checkpoint(&changed("valid-checkpoint"));
        assert!(matches!(checkpoint, Err(Error::Unsupported(_))));
        let log = control::read_log(&changed("valid-log"));
        assert!(matches!(log, Err(Error::Unsupported(_))));
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), changed("valid-catalog")).unwrap();
        match commit::read_catalog(file.path()) {
            // a header that a crash left as zeros is rebuilt from the log
            Ok(None) if version == 0 => {}
            Err(Error::Unsupported(_)) => {}
            other => panic!("catalog version {version}: {other:?}"),
        }
    }
}

/// A database whose files name unknown versions does not open and does not pass a check.
#[test]
fn a_database_with_an_unknown_version_does_not_open() {
    for layout in 0..2 {
        for (name, original) in checks::template(layout) {
            let mut bytes = original.clone();
            let file = name.file_name().unwrap().to_str().unwrap();
            match (file, name.extension().and_then(|e| e.to_str())) {
                ("meta.json", _) => {
                    let mut meta: Value = serde_json::from_slice(&bytes).unwrap();
                    meta["format_version"] = json!(99);
                    bytes = serde_json::to_vec(&meta).unwrap();
                }
                ("wal.log" | "commits.bin" | "delta.vocab", _) => bytes[8] = 99,
                (_, Some("idx")) => bytes[7] = b'9',
                (_, Some("seg")) => bytes[12] = 99,
                _ => continue,
            }
            let refusal = checks::check_with(layout, name, &bytes).unwrap_err();
            let root = tempfile::tempdir().unwrap();
            checks::write_template(layout, root.path());
            std::fs::write(root.path().join(name), &bytes).unwrap();
            let e = Store::open(root.path(), StoreOptions::default())
                .err()
                .unwrap_or_else(|| panic!("{} opens", name.display()));
            assert!(
                matches!(e, Error::Unsupported(_) | Error::Corrupt(_)),
                "{}: {e}, and the check says {refusal}",
                name.display()
            );
        }
    }
}

/// Writes the seeds. Run it by name after changing an encoder:
/// `mbx test -p sparkles-core --test decoder_corpus -- --ignored write_seeds`. The seed of
/// format 7 is written instead of those of 5 and 6 with `SPARKLES_INDEX_FORMAT=lsm`.
#[test]
#[ignore = "rewrites the tracked seeds"]
fn write_seeds() {
    index_seeds();
    meta_seeds();
    let frame = |seq| control::Frame {
        seq,
        follows: seq - 1,
        time_ms: 1_700_000_000_000,
        ops: vec![
            control::Op::Put(b"core/a"[..].into(), b"one"[..].into()),
            control::Op::Delete(b"core/b"[..].into()),
        ],
    };
    wal_seeds(&frame(2).encode().unwrap());
    record_seeds(&[frame(1), frame(2)]);

    let dir = seeds("core_database");
    for (layout, format) in ["flat", "partitioned"].iter().enumerate() {
        write_seed(&dir, &format!("valid-{format}"), &[layout as u8, 1]);
        // the first file is `CURRENT`, cut to nothing
        assert_eq!(checks::template(layout)[0].0, Path::new("CURRENT"));
        write_seed(
            &dir,
            &format!("refused-{format}-current"),
            &[layout as u8, 0, 1, 0, 0, 0],
        );
    }
}

fn index_seeds() {
    let dir = seeds("core_index");
    let write = |name: &str, head: &[u8], body: &[u8]| {
        write_seed(&dir, name, &[head, body].concat());
    };
    let mut header = b"SPKSEG01".to_vec();
    header.extend(1024u32.to_le_bytes());
    header.extend([0; 4]);
    write("valid-segments", &[0, 0], &header);
    let mut packed = header.clone();
    packed[12..].copy_from_slice(b"BP01");
    write("valid-segments-packed", &[0, 1], &packed);
    write("refused-segments-packed-flat", &[0, 0], &packed);
    header[12] = 9;
    write("refused-segments-version", &[0, 1], &header);

    let values: Vec<u64> = (0..200).map(|i| (3 << 60) + i * i).collect();
    let column = fuzzing::encode_column(&values);
    write("valid-column", &[1, 200, 0], &column);
    write("refused-column-rows", &[1, 201, 0], &column);
    write("refused-column-length", &[1, 200, 0], &[0xff; 12]);
    // the packed codec: 128 times the value 7, then 72 rows in two runs
    let mut frame = b"BP1\xff\0".to_vec();
    frame.extend(7u64.to_le_bytes());
    frame.extend([1, 2, 70]);
    frame.extend(8u64.to_le_bytes());
    frame.push(2);
    frame.extend(9u64.to_le_bytes());
    write("valid-column-packed", &[1, 200, 0], &frame);
    frame[13 + 2] = 71;
    write("refused-column-runs", &[1, 200, 0], &frame);
    // 128 values of 5 bits from a base, then the same as differences
    for (name, mode) in [("valid-column-for", 2u8), ("valid-column-delta", 3)] {
        let mut frame = b"BP1\xff".to_vec();
        frame.extend([mode, 5]);
        frame.extend(1000u64.to_le_bytes());
        frame.extend((0..80).map(|i| i as u8 * 3));
        write(name, &[1, 128, 0], &frame);
    }

    // the index of a vocabulary with 200 blocks has two groups
    let mut entries = Vec::new();
    for (offset, key) in [(0u64, &b"Ihttp://a"[..]), (4096, b"Ihttp://b")] {
        entries.extend(offset.to_le_bytes());
        entries.extend((key.len() as u32).to_le_bytes());
        entries.extend(key);
    }
    let sparse = |magic: &[u8; 8], digest: &[u8], count: u64| {
        let mut out = magic.to_vec();
        out.extend(128u32.to_le_bytes());
        out.extend(0u32.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(digest);
        out.extend(&entries);
        out
    };
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(&entries);
    let head = [2, 200, 0];
    write(
        "valid-sparse-index",
        &head,
        &sparse(b"SPKVIDX2", &digest, 2),
    );
    write("valid-sparse-index-1", &head, &sparse(b"SPKVIDX1", &[], 2));
    write(
        "refused-sparse-index-version",
        &head,
        &sparse(b"SPKVIDX3", &digest, 2),
    );
    write(
        "refused-sparse-index-digest",
        &head,
        &sparse(b"SPKVIDX2", &[0; 32], 2),
    );
    write(
        "refused-sparse-index-count",
        &head,
        &sparse(b"SPKVIDX1", &[], u64::MAX),
    );

    let words: Vec<String> = (0..500).map(|i| format!("example.org/item/{i}")).collect();
    let sample: Vec<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
    let tables = Encoder::train([&sample, &[]]).tables(1 << 20).encode();
    write("valid-fsst", &[3], &tables);
    write("refused-fsst-truncated", &[3], &tables[..tables.len() - 9]);
    let mut version = tables.clone();
    version[8] = 9;
    write("refused-fsst-version", &[3], &version);
}

/// The metadata of the databases that this build writes. Only a whole process in the `lsm`
/// format writes a generation of format 7, and it writes no other.
fn meta_seeds() {
    let dir = seeds("core_meta");
    if std::env::var("SPARKLES_INDEX_FORMAT").as_deref() == Ok("lsm") {
        let root = tempfile::tempdir().unwrap();
        let options = StoreOptions {
            build: BuildOptions::default().with_index_format(IndexFormat::Lsm),
            ..Default::default()
        };
        let store = Store::open(root.path(), options).unwrap();
        let source = sparkles_core::io::Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> .".to_vec(),
            sparkles_core::io::RdfFormat::Turtle,
            None,
        );
        store.load(&[source]).unwrap();
        store.compact().unwrap();
        drop(store);
        let generation = std::fs::read_to_string(root.path().join("CURRENT")).unwrap();
        let meta = root.path().join(generation.trim()).join("meta.json");
        write_seed(&dir, "valid-format-7", &std::fs::read(meta).unwrap());
        return;
    }
    for (layout, format) in [(0, 5), (1, 6)] {
        let meta = checks::file(layout, "meta.json");
        write_seed(&dir, &format!("valid-format-{format}"), meta);
        write_seed(
            &dir,
            &format!("refused-format-{format}-truncated"),
            &meta[..meta.len() / 2],
        );
        let mut value: Value = serde_json::from_slice(meta).unwrap();
        value["format_version"] = json!(99);
        write_seed(
            &dir,
            &format!("refused-format-{format}-version"),
            &serde_json::to_vec(&value).unwrap(),
        );
    }
}

fn wal_seeds(frame: &[u8]) {
    let dir = seeds("core_wal");
    let quad = |n: u64| {
        [
            Id(0),
            Id((1 << 60) + n),
            Id((1 << 60) + 1),
            Id((1 << 60) + 2),
        ]
    };
    let first = [(true, quad(3)), (true, quad(4))];
    let second = [(false, quad(3))];
    let txns = |frame| {
        [
            fuzzing::WalTxn {
                quads: &first,
                frame: &[],
            },
            fuzzing::WalTxn {
                quads: &second,
                frame,
            },
        ]
    };
    let log = fuzzing::encode_wal(1, &txns(&[])).unwrap();
    let write = |name: &str, base: u8, log: &[u8]| {
        write_seed(&dir, name, &[&[base], log].concat());
    };
    write("valid-plain", 0, &log);
    write("valid-torn", 0, &log[..log.len() - 20]);
    write(
        "valid-control",
        0,
        &fuzzing::encode_wal(3, &txns(frame)).unwrap(),
    );
    write("refused-commit-number", 5, &log);
    let mut damaged = log.clone();
    damaged[40] ^= 1;
    write("refused-checksum", 0, &damaged);
    write("refused-headerless", 0, &log[33..]);
    let mut version = log.clone();
    version[8] = 99;
    write("refused-version", 0, &version);
    let mut unknown = log;
    unknown[33] = 0x44;
    write("refused-record-type", 0, &unknown);
}

fn record_seeds(frames: &[control::Frame; 2]) {
    let dir = seeds("core_records");
    let write = |name: &str, kind: u8, bytes: &[u8]| {
        write_seed(&dir, name, &[&[kind], bytes].concat());
    };
    let frame = frames[0].encode().unwrap();
    write("valid-frame", 0, &frame);
    write("refused-frame-truncated", 0, &frame[..frame.len() - 1]);
    let mut count = frame.clone();
    count[29..33].copy_from_slice(&u32::MAX.to_le_bytes());
    write("refused-frame-count", 0, &count);

    let state = control::ControlState::default().apply(&frames[0]).unwrap();
    let checkpoint = control::encode_checkpoint(&state);
    write("valid-checkpoint", 1, &checkpoint);
    let mut version = checkpoint.clone();
    version[8] = 9;
    write("refused-checkpoint-version", 1, &version);
    write("refused-checkpoint-truncated", 1, &checkpoint[..60]);

    let mut log = control::log_header().to_vec();
    for f in frames {
        log.extend(control::log_record(&f.encode().unwrap()));
    }
    write("valid-log", 2, &log);
    write("valid-log-torn", 2, &log[..log.len() - 5]);
    let mut damaged = log.clone();
    damaged[30] ^= 1;
    write("refused-log-damaged", 2, &damaged);
    log[8] = 9;
    write("refused-log-version", 2, &log);

    let catalog = checks::file(0, "commits.bin");
    write("valid-catalog", 3, catalog);
    write("refused-catalog-truncated", 3, &catalog[..40]);
    let mut version = catalog.to_vec();
    version[8] = 9;
    write("refused-catalog-version", 3, &version);

    let delta = checks::file(0, "delta.vocab");
    let delta = &delta[..parse_delta(delta).unwrap().end];
    write("valid-delta-vocabulary", 4, delta);
    write("crash-delta-vocabulary-header", 4, &delta[..14]);
    let mut version = delta.to_vec();
    version[8] = 9;
    write("refused-delta-vocabulary-version", 4, &version);
}
