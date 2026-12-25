//! The one place that maps a file into memory.

use memmap2::Mmap;
use std::fs::File;

/// Map the whole of `file` read-only.
///
/// # The no-truncation contract
///
/// This function is safe to call, but the bytes it returns are sound to read only while
/// nothing truncates or rewrites the file. The compiler cannot check that, so each caller
/// takes on this contract for as long as the mapping lives:
///
/// - This process does not write to, truncate or extend the mapped inode. A file that
///   Sparkles owns is written under a temporary name, renamed into place and never
///   changed afterwards. A later version is a new inode, and unlinking the old one leaves
///   its mapping valid.
/// - No other process truncates or rewrites the file. Sparkles cannot enforce this for a
///   file that a user supplies, such as an RDF input, and relies on the user for it.
///
/// Reading a page past a truncated end raises `SIGBUS` on Unix, which ends the process. A
/// rewrite changes bytes behind a shared borrow, which is undefined behaviour. An
/// appendable file, such as a write-ahead log, must therefore be read and not mapped.
///
/// A new caller states beside the call why its file meets the contract.
pub fn map_published(file: &File) -> std::io::Result<Mmap> {
    // SAFETY: the mapping is read-only, and the contract above makes every caller
    // responsible for the file staying unchanged while the mapping lives.
    unsafe { Mmap::map(file) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn maps_the_whole_file_and_outlives_its_name() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        assert!(map_published(file.as_file()).unwrap().is_empty());
        file.write_all(b"published").unwrap();
        file.flush().unwrap();
        let map = map_published(file.as_file()).unwrap();
        drop(file);
        assert_eq!(&map[..], b"published");
    }
}
