//! A path dump publishes one complete file. A stream dump has no such boundary.

use serde_json::Value;
use sparkles::{Dataset, Error, Result, codec::Codec, io::RdfSyntax};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn run(ds: &Dataset, path: &Path, options: &Value, flag: &AtomicBool) -> Result<u64> {
    check(flag)?;
    let format = match &options["format"] {
        Value::Null => {
            RdfSyntax::from_path(path).ok_or_else(|| Error::invalid("cannot infer dump format"))?
        }
        Value::String(_) => super::syntax(options)?,
        _ => return Err(Error::invalid("unsupported RDF format")),
    };
    if format == RdfSyntax::OwlFunctional {
        return Err(Error::Unsupported(
            "the OWL functional-style syntax is read, not written: the ontology handle writes axioms".into(),
        ));
    }
    let codec = match &options["compression"] {
        Value::Null => Codec::from_extension(path).unwrap_or_default(),
        Value::String(_) => super::codec(options)?,
        _ => return Err(Error::invalid("compression must be a string")),
    };
    if !codec.supported() {
        return Err(Error::Unsupported(format!(
            "built without {}",
            codec.name()
        )));
    }
    let graph = match &options["fromGraph"] {
        Value::Null => None,
        Value::String(iri) => {
            Some(oxrdf::NamedNode::new(iri.as_str()).map_err(|e| Error::invalid(e.to_string()))?)
        }
        _ => return Err(Error::invalid("fromGraph must be a named node")),
    };
    stage(path, flag, close, |file| {
        encode(file, codec, flag, |writer| match graph {
            Some(graph) => ds.dump_graph(graph.as_ref().into(), writer, format),
            None => ds.dump(writer, format),
        })
    })
}

fn check(flag: &AtomicBool) -> Result<()> {
    if flag.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn stage(
    path: &Path,
    flag: &AtomicBool,
    close_file: impl FnOnce(File) -> io::Result<()>,
    write: impl FnOnce(&mut File) -> Result<u64>,
) -> Result<u64> {
    // Resolve existing links as File::create did. A dangling link cannot be
    // replaced safely by renaming over the link itself.
    let mut builder = tempfile::Builder::new();
    builder.prefix(".sparkles-out-").suffix(".tmp");
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let (target, existing) = match path.symlink_metadata() {
        Ok(_) => {
            let target = path.canonicalize()?;
            let meta = target.metadata()?;
            if !meta.is_file() {
                return Err(
                    io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file").into(),
                );
            }
            // Directory write permission alone must not grant an overwrite.
            File::options().write(true).open(&target)?;
            (target, Some(meta))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (path, None),
        Err(e) => return Err(e.into()),
    };
    let dir = target
        .parent()
        .ok_or_else(|| Error::invalid("missing dump directory"))?;
    // tempfile_in wraps open errors in a path error that drops raw_os_error()
    // and exposes the random sibling name. Keep the original OS error instead.
    let mut open = File::options();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(if existing.is_some() { 0o600 } else { 0o666 });
    }
    let mut tmp = builder.make_in(dir, |name| open.open(name))?;
    let count = write(tmp.as_file_mut())?;
    check(flag)?;
    if let Some(meta) = existing {
        restore_access(tmp.as_file(), &meta)?;
    }
    tmp.as_file().sync_all()?;
    let (file, staged) = tmp.into_parts();
    close_file(file)?;
    check(flag)?;
    // No fallible work after this point may turn a published dump into an error.
    staged.persist(target).map_err(|e| e.error)?;
    Ok(count)
}

#[cfg(unix)]
fn restore_access(file: &File, target: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};

    // Restore the principals before applying the bits that grant them access.
    let staged = file.metadata()?;
    let uid = (staged.uid() != target.uid()).then_some(target.uid());
    let gid = (staged.gid() != target.gid()).then_some(target.gid());
    if uid.is_some() || gid.is_some() {
        fchown(file, uid, gid)?;
    }
    let mode = target.mode() & 0o777;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    let actual = file.metadata()?;
    if actual.uid() != target.uid() || actual.gid() != target.gid() || actual.mode() & 0o777 != mode
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot retain the dump destination's owner, group and access bits",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn restore_access(file: &File, target: &std::fs::Metadata) -> io::Result<()> {
    file.set_permissions(target.permissions())
}

#[cfg(unix)]
fn close(file: File) -> io::Result<()> {
    nix::unistd::close(file).map_err(io::Error::from)
}

#[cfg(not(unix))]
fn close(file: File) -> io::Result<()> {
    drop(file);
    Ok(())
}

fn encode(
    sink: impl Write,
    codec: Codec,
    flag: &AtomicBool,
    dump: impl FnOnce(&mut dyn Write) -> Result<u64>,
) -> Result<u64> {
    // Poll on both sides. Compressors can absorb many writes before sending
    // output and can still write a footer after the serializer returns.
    let mut sink = Checked::new(sink, flag);
    let result: Result<u64> = (|| {
        let mut encoder = codec.writer(&mut sink, None, 1)?;
        let count = dump(&mut Checked::new(&mut encoder, flag))?;
        check(flag)?;
        encoder.finish()?;
        Ok(count)
    })();
    check(flag)?;
    let count = result?;
    sink.check_io()?;
    Ok(count)
}

struct Checked<'a, W> {
    inner: W,
    flag: &'a AtomicBool,
    failed: bool,
}

impl<'a, W: Write> Checked<'a, W> {
    fn new(inner: W, flag: &'a AtomicBool) -> Self {
        Self {
            inner,
            flag,
            failed: false,
        }
    }

    fn check_io(&self) -> io::Result<()> {
        if self.flag.load(Ordering::Relaxed) {
            // Write::write_all retries Interrupted.
            return Err(io::Error::other("dump cancelled"));
        }
        // Brotli's into_inner discards the final block's write error. Keep
        // that error visible even if the codec goes on to flush successfully.
        if self.failed {
            return Err(io::Error::other("dump output failed"));
        }
        Ok(())
    }
}

impl<W: Write> Write for Checked<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check_io()?;
        let result = self.inner.write_all(bytes);
        self.failed = result.is_err();
        result.map(|()| bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check_io()?;
        let result = self.inner.flush();
        self.failed = result.is_err();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn preserves_old_file(fail: impl FnOnce(&Path, &AtomicBool) -> Result<u64>) -> Error {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.nq");
        fs::write(&path, b"old").unwrap();
        let error = fail(&path, &AtomicBool::new(false)).unwrap_err();
        assert_eq!(fs::read(path).unwrap(), b"old");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        error
    }

    #[test]
    fn late_serialization_and_close_errors_discard_the_stage() {
        preserves_old_file(|path, flag| {
            stage(path, flag, close, |file| {
                file.write_all(b"partial")?;
                Err(Error::invalid("late serializer error"))
            })
        });
        preserves_old_file(|path, flag| {
            stage(
                path,
                flag,
                |file| {
                    close(file)?;
                    Err(io::Error::other("late close error"))
                },
                |file| {
                    file.write_all(b"complete")?;
                    Ok(1)
                },
            )
        });
    }

    #[test]
    fn cancellation_stops_serialization_and_is_checked_after_close() {
        let error = preserves_old_file(|path, flag| {
            stage(path, flag, close, |file| {
                encode(file, Codec::Gzip, flag, |writer| {
                    writer.write_all(b"first")?;
                    flag.store(true, Ordering::Relaxed);
                    assert!(writer.write_all(b"second").is_err());
                    Ok(1)
                })
            })
        });
        assert!(matches!(error, Error::Cancelled));
        let error = preserves_old_file(|path, flag| {
            stage(
                path,
                flag,
                |file| {
                    close(file)?;
                    flag.store(true, Ordering::Relaxed);
                    Ok(())
                },
                |file| {
                    file.write_all(b"complete")?;
                    Ok(1)
                },
            )
        });
        assert!(matches!(error, Error::Cancelled));
    }

    #[test]
    fn a_write_failure_after_a_partial_file_leaves_old_bytes() {
        let error = preserves_old_file(|path, flag| {
            stage(path, flag, close, |file| {
                let sink = FailLate {
                    file,
                    flushed: false,
                    cancel: None,
                };
                encode(sink, Codec::None, flag, |writer| {
                    writer.write_all(b"partial")?;
                    writer.flush()?;
                    writer.write_all(b"more")?;
                    Ok(1)
                })
            })
        });
        assert!(matches!(error, Error::Io(_)));
    }

    struct FailLate<'a> {
        file: &'a mut File,
        flushed: bool,
        cancel: Option<&'a AtomicBool>,
    }

    impl Write for FailLate<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            // Brotli flushes once before writing the final block. Its
            // into_inner ignores errors on that last write.
            if self.flushed {
                return Err(io::Error::other("footer write failed"));
            }
            self.file.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed = true;
            if let Some(flag) = self.cancel {
                flag.store(true, Ordering::Relaxed);
            }
            self.file.flush()
        }
    }

    #[test]
    fn failed_footer_and_abort_during_finish_discard_the_stage() {
        for cancel in [false, true] {
            let error = preserves_old_file(|path, flag| {
                stage(path, flag, close, |file| {
                    let sink = FailLate {
                        file,
                        flushed: false,
                        cancel: cancel.then_some(flag),
                    };
                    encode(sink, Codec::Brotli, flag, |writer| {
                        writer.write_all(b"first")?;
                        Ok(1)
                    })
                })
            });
            if cancel {
                assert!(matches!(error, Error::Cancelled));
            } else {
                assert!(matches!(error, Error::Io(_)));
            }
        }
    }

    #[test]
    fn a_missing_parent_retains_the_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing/out.nq");
        let expected = File::create(&path).unwrap_err();
        let error = stage(&path, &AtomicBool::new(false), close, |_| unreachable!()).unwrap_err();
        let Error::Io(error) = error else {
            panic!("expected an I/O error")
        };
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(error.raw_os_error(), expected.raw_os_error());
        assert!(!error.to_string().contains(".sparkles-out-"));
    }

    #[test]
    fn a_failed_rename_preserves_the_directory_and_removes_the_stage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.nq");
        let result = stage(&path, &AtomicBool::new(false), close, |file| {
            file.write_all(b"complete")?;
            fs::create_dir(&path)?;
            Ok(1)
        });
        assert!(matches!(result, Err(Error::Io(_))));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
