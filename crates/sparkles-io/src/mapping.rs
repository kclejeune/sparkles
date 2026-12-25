//! The one place that maps a file into memory.

use memmap2::Mmap;
use std::fs::File;

/// Map the whole of `file` read-only.
///
/// # Safety
///
/// Nothing may write to, truncate or extend the file while the mapping lives. Neither the
/// compiler nor this function can check that, so each caller states beside the call why
/// its file meets this contract:
///
/// - This process does not change the mapped inode through any descriptor. A file that
///   Sparkles owns is written under a temporary name, renamed into place and never
///   changed afterwards. A later version is a new inode, and unlinking the old one leaves
///   its mapping valid.
/// - No other process changes the file. Sparkles cannot enforce this for a file that a
///   user supplies, such as an RDF input, and relies on the user for it.
///
/// Reading a page past a truncated end raises `SIGBUS` on Unix, which ends the process. A
/// rewrite changes bytes behind a shared borrow, which is undefined behaviour. An
/// appendable file, such as a write-ahead log, must therefore be read and not mapped.
pub unsafe fn map_published(file: &File) -> std::io::Result<Mmap> {
    // SAFETY: the caller keeps the file unchanged while the mapping lives.
    unsafe { Mmap::map(file) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn maps_the_whole_file_and_outlives_its_name() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        // SAFETY: the mapping is dropped in this statement, before the file is written.
        assert!(unsafe { map_published(file.as_file()) }.unwrap().is_empty());
        file.write_all(b"published").unwrap();
        file.flush().unwrap();
        // SAFETY: a private temporary file that is not written again.
        let map = unsafe { map_published(file.as_file()) }.unwrap();
        drop(file);
        assert_eq!(&map[..], b"published");
    }
}
