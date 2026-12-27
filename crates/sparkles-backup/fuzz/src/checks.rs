//! What the readers of a backup repository promise on any input, shared by the fuzz targets
//! and by `tests/decoder_corpus.rs`, which includes this file.
//!
//! Each check returns the reason of a refusal and panics when a promise is broken.

use sparkles_backup::blob::{self, HEADER_LEN};
use sparkles_backup::layout::{Marker, PIECE_BYTES, valid_backup_path};
use sparkles_backup::{BackupError, manifest};
use sparkles_core::formats;

pub type Checked = Result<(), String>;

fn text(e: BackupError) -> String {
    e.to_string()
}

/// The manifest of a backup or of a run, as JSON or in pages, with the checks that a restore
/// makes before it writes anything.
pub fn manifest(data: &[u8]) -> Checked {
    let m = manifest::parse(data).map_err(text)?;
    if !m.is_run() {
        assert!(formats::BACKUP_MANIFEST.reads(m.format));
    }
    manifest::validate(&m, PIECE_BYTES, formats::INDEX.reads).map_err(text)?;
    let datasets = if m.is_run() {
        &m.members[..]
    } else {
        std::slice::from_ref(&m)
    };
    for m in datasets {
        assert!(formats::INDEX.reads(m.index_format));
        for f in manifest::restored_files(m) {
            assert!(valid_backup_path(&f.path), "{:?} is accepted", f.path);
        }
        manifest::logical_size(m);
    }
    Ok(())
}

/// A stored blob, after the 32 bytes of its id. The length that a manifest would give is the
/// one the header claims, up to 1 MiB.
pub fn blob(data: &[u8]) -> Checked {
    const MAX_LEN: u64 = 1 << 20;
    let (id, stored) = data.split_first_chunk::<32>().ok_or("no blob id")?;
    let id = blob::hex(id);
    let header = blob::parse_header(stored, &id).map_err(|e| e.to_string())?;
    assert!(stored.len() >= HEADER_LEN);
    assert_eq!(stored[4], blob::FORMAT);
    let len = header.plain_len.min(MAX_LEN);
    let plain = blob::decode(stored, &id, len).map_err(|e| e.to_string())?;
    assert_eq!(plain.len() as u64, header.plain_len);
    assert_eq!(blob::blob_id(&plain), id);
    Ok(())
}

/// The marker of a repository, `sparkles-repo.json`.
pub fn marker(data: &[u8]) -> Checked {
    let marker = Marker::parse(data).map_err(text)?;
    assert!(formats::BACKUP_LAYOUT.reads(marker.format));
    let again = Marker::parse(&marker.to_bytes()).expect("a written marker parses");
    assert_eq!(marker, again);
    Ok(())
}
