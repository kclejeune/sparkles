//! Builder files with concurrent reads at explicit offsets. The spill ledger
//! also holds weak handles for metadata, but never uses the file cursor.

use std::borrow::Borrow;
use std::fs::File;
use std::io;
#[cfg(not(any(unix, windows)))]
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

pub(super) struct Positioned<F = File> {
    file: F,
    // Windows positional I/O changes the shared cursor. Keep the seek and
    // every short transfer under the same lock, independent of other files.
    #[cfg(not(unix))]
    cursor: parking_lot::Mutex<()>,
}

impl<F: Borrow<File>> Positioned<F> {
    pub(super) fn new(file: F) -> Self {
        Self {
            file,
            #[cfg(not(unix))]
            cursor: parking_lot::Mutex::new(()),
        }
    }

    pub(super) fn get_ref(&self) -> &File {
        self.file.borrow()
    }

    pub(super) fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        #[cfg(not(unix))]
        let _guard = self.cursor.lock();
        #[cfg(unix)]
        {
            self.get_ref().read_exact_at(buf, offset)
        }
        #[cfg(windows)]
        {
            transfer(
                buf.len(),
                offset,
                io::ErrorKind::UnexpectedEof,
                |done, at| self.get_ref().seek_read(&mut buf[done..], at),
            )
        }
        #[cfg(not(any(unix, windows)))]
        {
            let mut file = self.get_ref();
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(buf)
        }
    }

    pub(super) fn write_all_at(&self, buf: &[u8], offset: u64) -> io::Result<()> {
        #[cfg(not(unix))]
        let _guard = self.cursor.lock();
        #[cfg(unix)]
        {
            self.get_ref().write_all_at(buf, offset)
        }
        #[cfg(windows)]
        {
            transfer(buf.len(), offset, io::ErrorKind::WriteZero, |done, at| {
                self.get_ref().seek_write(&buf[done..], at)
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let mut file = self.get_ref();
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(buf)
        }
    }
}

#[cfg(any(windows, test))]
fn transfer(
    len: usize,
    offset: u64,
    stalled: io::ErrorKind,
    mut step: impl FnMut(usize, u64) -> io::Result<usize>,
) -> io::Result<()> {
    let mut done = 0;
    while done < len {
        let at = offset
            .checked_add(done as u64)
            .ok_or(io::ErrorKind::InvalidInput)?;
        match step(done, at) {
            Ok(0) => return Err(stalled.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[test]
fn short_transfers_retry_at_the_first_unfinished_byte() {
    use io::ErrorKind::{Interrupted, WriteZero};
    let mut calls = Vec::new();
    transfer(5, 10, WriteZero, |done, at| {
        calls.push((done, at));
        match calls.len() {
            1 => Ok(2),
            2 => Err(Interrupted.into()),
            _ => Ok(3),
        }
    })
    .unwrap();
    assert_eq!(calls, [(0, 10), (2, 12), (2, 12)]);
    assert_eq!(
        transfer(1, 0, WriteZero, |_, _| Ok(0)).unwrap_err().kind(),
        WriteZero
    );
}

#[test]
fn shared_offsets_and_short_reads() {
    let file = Positioned::new(tempfile::tempfile().unwrap());
    std::thread::scope(|scope| {
        for i in 0..4u8 {
            let file = &file;
            scope.spawn(move || {
                let offset = u64::from(i) * 128;
                for n in 0..64 {
                    let data = [i * 64 + n; 128];
                    file.write_all_at(&data, offset).unwrap();
                    let mut read = [0; 128];
                    file.read_exact_at(&mut read, offset).unwrap();
                    assert_eq!(read, data);
                }
            });
        }
    });
    let error = file.read_exact_at(&mut [0; 2], 511).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}
