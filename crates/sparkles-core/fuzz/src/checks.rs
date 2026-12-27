//! What the storage decoders of `sparkles-core` promise on any input, shared by the fuzz
//! targets and by `tests/decoder_corpus.rs`, which includes this file.
//!
//! Each check returns the reason of a refusal and panics when a promise is broken. One
//! promise holds for every versioned file: a version that this build does not read is
//! refused, however well the rest of the file reads.

use sparkles_core::builder::{BuildOptions, IndexFormat, index_meta_version, parse_index_meta};
use sparkles_core::check::{CheckOptions, Status, check};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::vocab::fsst::Tables;
use sparkles_core::vocab::parse_delta;
use sparkles_core::{commit, control, formats, fuzzing};
use std::cell::OnceCell;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tempfile::TempDir;

pub type Checked = Result<(), String>;

fn text(e: sparkles_core::Error) -> String {
    e.to_string()
}

/// The block and vocabulary headers of an index. The first byte picks the decoder:
///
/// - 0, a segment directory header, after a byte whose low bit selects `partitioned`;
/// - 1, a column frame, after the number of rows as two bytes;
/// - 2, a sparse vocabulary index, after the number of blocks as two bytes;
/// - 3, the FSST tables of a vocabulary.
pub fn index(data: &[u8]) -> Checked {
    let Some((kind, data)) = data.split_first() else {
        return Err("no header".into());
    };
    let number = |b: &[u8; 2]| usize::from(u16::from_le_bytes(*b));
    match kind % 4 {
        0 => {
            let (range, header) = data.split_first().ok_or("no header")?;
            let range = range & 1 == 1;
            let (rows, packed) = fuzzing::segment_header(header, range).map_err(text)?;
            assert!(rows > 0);
            assert!(range || !packed, "`flat` has no packed frames");
        }
        1 => {
            let (rows, frame) = data.split_first_chunk().ok_or("no header")?;
            let rows = number(rows);
            let col = fuzzing::column(frame, rows).map_err(text)?;
            assert_eq!(col.len(), rows);
            let again = fuzzing::column(&fuzzing::encode_column(&col), rows).map_err(text)?;
            assert_eq!(col, again);
        }
        2 => {
            let (blocks, bytes) = data.split_first_chunk().ok_or("no header")?;
            let blocks = number(blocks);
            let groups = fuzzing::sparse_index(bytes, blocks, 1 << 32)
                .ok_or("not a sparse index of this vocabulary")?;
            assert!(groups <= blocks);
            assert!(matches!(&bytes[..8], b"SPKVIDX1" | b"SPKVIDX2"));
        }
        _ => {
            let tables = Tables::decode(data).map_err(text)?;
            assert_eq!(tables.encode(), data, "the tables have one encoding");
            // every code decodes, whichever symbols the tables hold
            let codes: Vec<u8> = (0..=255).chain(data.iter().copied()).collect();
            for id in [0, u64::MAX] {
                let table = tables.table(id);
                let mut out = Vec::new();
                table.decode_exact(&codes, &mut out);
                assert_eq!(out.len(), table.decoded_len(&codes));
            }
        }
    }
    Ok(())
}

/// The `meta.json` of a generation in the index formats 5, 6 and 7.
pub fn meta(data: &[u8]) -> Checked {
    let version = index_meta_version(data, "meta.json");
    let parsed = parse_index_meta(data, "meta.json", None);
    match (&version, &parsed) {
        (Ok(v), Err(e)) if !formats::INDEX.reads(*v) => assert!(
            fuzzing::is_unsupported(e),
            "version {v} is refused as something else: {e}"
        ),
        (Ok(v), Ok(meta)) => {
            assert!(formats::INDEX.reads(*v), "version {v} is accepted");
            assert_eq!(*v, meta.format_version);
        }
        (Err(e), Ok(_)) => panic!("accepted without a version: {e}"),
        (_, Err(_)) => {}
    }
    parsed.map(drop).map_err(text)
}

/// A write-ahead log, after a byte with the commit its generation starts at.
pub fn wal(data: &[u8]) -> Checked {
    const RECORD: usize = 33;
    let Some((base, log)) = data.split_first() else {
        return Err("no header".into());
    };
    let base = u64::from(*base);
    let version = fuzzing::wal_version(log);
    let mut file = tempfile::tempfile().expect("a temporary file");
    file.write_all(log).expect("a temporary file");
    file.rewind().expect("a temporary file");
    let read = fuzzing::read_wal(file, base);
    if let Ok(read) = &read {
        assert!(read.end <= log.len() as u64);
        for ((seq, records), expected) in read.commits.iter().zip(base + 1..) {
            assert_eq!(*seq, expected, "commits are numbered in order");
            assert_eq!(records.len() % RECORD, 0);
        }
        if let Ok(v) = version {
            assert!(formats::WAL.reads(v));
        }
    }
    // the scan that decides whether damage is a torn tail reads the log as it is
    let records = log.len() / RECORD;
    for at in [0, 1, records / 2, records.saturating_sub(1)] {
        if at < records {
            fuzzing::wal_torn_from(log, at, base + 1);
        }
    }
    let version = version.map_err(text)?;
    let read = read.map_err(text)?;
    assert!(version != 1 || read.frames.is_empty());
    Ok(())
}

/// The records beside the log. The first byte picks a control frame, a control checkpoint, a
/// control log, the commit catalog or the terms that updates added.
pub fn records(data: &[u8]) -> Checked {
    let Some((kind, data)) = data.split_first() else {
        return Err("no header".into());
    };
    match kind % 5 {
        0 => {
            let frame = control::Frame::decode(data).map_err(text)?;
            assert_eq!(frame.encode().expect("a decoded frame encodes"), data);
        }
        1 => {
            let state = control::decode_checkpoint(data).map_err(text)?;
            let again = control::decode_checkpoint(&control::encode_checkpoint(&state))
                .expect("the encoding of a checkpoint decodes");
            assert_eq!((state.seq, state.len()), (again.seq, again.len()));
        }
        2 => {
            let log = control::read_log(data).map_err(text)?;
            assert!(log.good <= data.len() as u64);
            assert_eq!(log.torn, log.good < data.len() as u64);
            let good = control::read_log(&data[..log.good as usize]).expect("the good part reads");
            assert_eq!(good.frames.len(), log.frames.len());
        }
        3 => {
            let mut file = tempfile::NamedTempFile::new().expect("a temporary file");
            file.write_all(data).expect("a temporary file");
            let (_, commits) = commit::read_catalog(file.path())
                .map_err(text)?
                .ok_or("not a commit catalog")?;
            assert!((commits.len() + 1) * 64 <= data.len());
        }
        _ => {
            let delta = parse_delta(data).map_err(text)?;
            assert!(delta.end <= data.len());
            let whole = parse_delta(&data[..delta.end]).expect("the complete chunks read");
            assert_eq!(whole.keys, delta.keys);
        }
    }
    Ok(())
}

/// The files of a closed database, with their paths below its root, in order.
pub type Files = Vec<(PathBuf, Vec<u8>)>;

/// The files of a small database of layout 0 (`flat`) or 1 (`partitioned`), made once in a
/// process. A generation of the `partitioned` format gives its files new names each time.
pub fn template(layout: usize) -> &'static Files {
    static BUILT: [OnceLock<Files>; 2] = [const { OnceLock::new() }; 2];
    BUILT[layout].get_or_init(|| build([IndexFormat::Flat, IndexFormat::Partitioned][layout]))
}

/// The first file of the template of `layout` that is called `name`.
pub fn file(layout: usize, name: &str) -> &'static [u8] {
    let found = template(layout)
        .iter()
        .find(|(path, _)| path.ends_with(name));
    &found.expect("a file of the template").1
}

/// Write the template of `layout` below `root`.
pub fn write_template(layout: usize, root: &Path) {
    for (path, bytes) in template(layout) {
        let to = root.join(path);
        std::fs::create_dir_all(to.parent().expect("a parent")).expect("a directory");
        std::fs::write(to, bytes).expect("a file");
    }
}

/// A database in `format` with an index, an insert and a delete.
fn build(format: IndexFormat) -> Files {
    let root = tempfile::tempdir().expect("a temporary directory");
    let options = StoreOptions {
        build: BuildOptions::default().with_index_format(format),
        ..Default::default()
    };
    let store = Store::open(root.path(), options).expect("a new store");
    let mut data = String::from("@prefix ex: <http://ex.org/> .\n");
    for i in 0..300 {
        data.push_str(&match i % 4 {
            0 => format!("ex:s{i} ex:label \"item number {i}\"@en .\n"),
            1 => format!("GRAPH ex:g{} {{ ex:s{i} ex:p _:b{i} }}\n", i % 3),
            2 => format!("ex:s{i} ex:q \"{i}.5\"^^ex:unit .\n"),
            _ => format!("ex:s{i} ex:n {i} .\n"),
        });
    }
    data.push_str("ex:a ex:says <<( ex:b ex:p \"x\" )>> .\n");
    store
        .load(&[Source::from_bytes(data.into_bytes(), RdfFormat::TriG, None)])
        .expect("a load");
    // a small load stays in the log until a compaction writes the index
    store.compact().expect("a compaction");
    for request in [
        "INSERT DATA { <http://ex.org/new> <http://ex.org/label> \"a new label\" }",
        "DELETE DATA { <http://ex.org/s0> <http://ex.org/label> \"item number 0\"@en }",
    ] {
        update(&store, request, &QueryOptions::default()).expect("an update");
    }
    drop(store);

    fn walk(dir: &Path, root: &Path, out: &mut Files) {
        for entry in std::fs::read_dir(dir).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let bytes = std::fs::read(&path).expect("a file");
                out.push((path.strip_prefix(root).expect("inside").into(), bytes));
            }
        }
    }
    let mut out = Vec::new();
    walk(root.path(), root.path(), &mut out);
    out.sort();
    out
}

/// `sparkles check` of a small database with one damaged file. The first byte picks the
/// index format (`flat` or `partitioned`), the second the file, and each four bytes after
/// them are an edit: an operation, a position as two bytes and a value. An edit sets a byte,
/// cuts the file short or appends bytes.
pub fn database(data: &[u8]) -> Checked {
    let [layout, file, edits @ ..] = data else {
        return Err("no header".into());
    };
    let layout = usize::from(layout % 2);
    let files = template(layout);
    let (name, original) = &files[usize::from(*file) % files.len()];
    let mut bytes = original.clone();
    for [op, high, low, value] in edits.as_chunks().0 {
        let at = usize::from(u16::from_be_bytes([*high, *low]));
        match op % 3 {
            0 if !bytes.is_empty() => {
                let at = at % bytes.len();
                bytes[at] = *value;
            }
            1 => bytes.truncate(at),
            2 => bytes.extend(std::iter::repeat_n(*value, usize::from(*low) + 1)),
            _ => {}
        }
    }
    check_with(layout, name, &bytes)
}

/// `sparkles check` of the template of `layout` with `bytes` as the content of `name`.
pub fn check_with(layout: usize, name: &Path, bytes: &[u8]) -> Checked {
    thread_local! {
        /// A copy of each template to damage, one for each thread.
        static COPIES: [OnceCell<TempDir>; 2] = const { [OnceCell::new(), OnceCell::new()] };
    }
    let (_, original) = template(layout)
        .iter()
        .find(|(path, _)| path == name)
        .expect("a file of the template");
    COPIES.with(|copies| {
        let root = copies[layout].get_or_init(|| {
            let root = tempfile::tempdir().expect("a temporary directory");
            write_template(layout, root.path());
            root
        });
        let damaged = root.path().join(name);
        std::fs::write(&damaged, bytes).expect("the damaged file");
        let report = check(root.path(), &CheckOptions { quick: false });
        std::fs::write(&damaged, original).expect("the original again");
        let report = report.map_err(text)?;
        if report.status == Status::Error {
            let first = report.checks.iter().flat_map(|c| &c.issues).next();
            return Err(first.map_or("an error".into(), |i| i.message.clone()));
        }
        Ok(())
    })
}
