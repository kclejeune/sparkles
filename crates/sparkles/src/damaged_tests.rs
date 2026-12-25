//! Datasets on disk with unreadable indexes, for the tests of failed reads.

// The gate is here and not on the declaration, since `scripts/api-compat.py` accepts only
// feature gates in the crate's root.
#![cfg(all(test, unix))]

use crate::io::{RdfFormat, Source};
use crate::store::{Store, StoreOptions};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

/// The dataset `trig` on disk, with the first block of each of `indexes` unreadable.
pub(crate) fn damaged(trig: &str, indexes: &[&str]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("db");
    let bulk = StoreOptions {
        // zero asks for the index builder. With any other threshold a short text goes to
        // the write-ahead log, and no read touches the index files.
        bulk_threshold: 0,
        // the damage below names the files of the flat layout
        build: crate::builder::BuildOptions::default()
            .with_index_format(crate::builder::IndexFormat::Format5),
        ..StoreOptions::default()
    };
    let s = Store::open(&root, bulk).unwrap();
    s.load(&[Source::from_bytes(
        trig.as_bytes().to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    drop(s);
    let current = std::fs::read_to_string(root.join("CURRENT")).unwrap();
    for index in indexes {
        let path = root.join(current.trim()).join(format!("{index}.dat"));
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        assert!(f.metadata().unwrap().len() > 4, "{index} holds no block");
        f.write_all_at(&[255; 4], 0).unwrap();
    }
    (dir, root)
}

/// Every index of a dataset.
pub(crate) const EVERY: [&str; 7] = ["spo", "sop", "pso", "pos", "osp", "ops", "gspo"];
