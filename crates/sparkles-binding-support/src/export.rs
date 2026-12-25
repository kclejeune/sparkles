//! Atomic publication and bounded collection for the Python, JVM, and Node bindings.

use sparkles::{Budget, BudgetKind, Error, Result, codec::Codec};
use std::cell::Cell;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub const DEFAULT_LIMIT: usize = 64 << 20;

pub struct Collected {
    pub bytes: Vec<u8>,
    limit: usize,
}

impl Collected {
    pub fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl Write for Collected {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::Error::other(format!(
                "collected output exceeds {} bytes, use a path or stream",
                self.limit
            )));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Check<'a> = dyn Fn() -> Result<()> + 'a;

pub fn publish(
    path: &Path,
    codec: Codec,
    check: &Check<'_>,
    write: impl FnOnce(&mut dyn Write) -> Result<u64>,
) -> Result<u64> {
    publish_within(path, codec, None, check, write)
}

/// [`publish`] of at most `limit` encoded bytes. A larger dump fails with the result size
/// budget and leaves the destination as it was.
pub fn publish_within(
    path: &Path,
    codec: Codec,
    limit: Option<u64>,
    check: &Check<'_>,
    write: impl FnOnce(&mut dyn Write) -> Result<u64>,
) -> Result<u64> {
    check()?;
    stage(path, check, close, |file| {
        let Some(limit) = limit else {
            return encode(file, codec, check, write);
        };
        let exceeded = Cell::new(None);
        let sink = Within {
            inner: file,
            left: limit,
            limit,
            exceeded: &exceeded,
        };
        let result = encode(sink, codec, check, write);
        match exceeded.get() {
            // a codec can bury the sink's error in one of its own
            Some(requested) if !matches!(result, Err(Error::Cancelled | Error::Timeout)) => {
                Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::ResultBytes,
                    limit,
                    requested,
                }))
            }
            _ => result,
        }
    })
}

/// A sink that refuses the write which would take it past `limit` bytes.
struct Within<'a, W> {
    inner: W,
    left: u64,
    limit: u64,
    exceeded: &'a Cell<Option<u64>>,
}

impl<W: Write> Write for Within<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len() as u64;
        if n > self.left {
            let requested = (self.limit - self.left).saturating_add(n);
            self.exceeded.set(Some(requested));
            return Err(io::Error::other("dump exceeds its byte limit"));
        }
        self.inner.write_all(bytes)?;
        self.left -= n;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn stage(
    path: &Path,
    check: &Check<'_>,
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
    check()?;
    if let Some(meta) = existing {
        restore_access(tmp.as_file(), &meta)?;
    }
    tmp.as_file().sync_all()?;
    let (file, staged) = tmp.into_parts();
    close_file(file)?;
    check()?;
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

/// Close `file` once, reporting close errors without retrying `EINTR`.
#[cfg(unix)]
pub fn close(file: File) -> io::Result<()> {
    nix::unistd::close(file).map_err(io::Error::from)
}

/// Close `file` on non-Unix platforms.
#[cfg(not(unix))]
pub fn close(file: File) -> io::Result<()> {
    drop(file);
    Ok(())
}

pub fn encode(
    sink: impl Write,
    codec: Codec,
    check: &Check<'_>,
    dump: impl FnOnce(&mut dyn Write) -> Result<u64>,
) -> Result<u64> {
    // Poll on both sides. Compressors can absorb many writes before sending
    // output and can still write a footer after the serializer returns.
    let mut sink = Checked::new(sink, check);
    let result: Result<u64> = (|| {
        let mut encoder = codec.writer(&mut sink, None, 1)?;
        let count = dump(&mut Checked::new(&mut encoder, check))?;
        check()?;
        encoder.finish()?;
        Ok(count)
    })();
    check()?;
    let count = result?;
    sink.check_io()?;
    Ok(count)
}

struct Checked<'a, W> {
    inner: W,
    check: &'a Check<'a>,
    failed: bool,
}

impl<'a, W: Write> Checked<'a, W> {
    fn new(inner: W, check: &'a Check<'a>) -> Self {
        Self {
            inner,
            check,
            failed: false,
        }
    }

    fn check_io(&self) -> io::Result<()> {
        if (self.check)().is_err() {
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

/// GSPO groups each graph by subject and predicate. For an explicit union
/// default graph, SPO also makes duplicate triples in named graphs adjacent.
/// Both scans retain only the preceding key and the current RDF terms.
pub fn rdf_json(
    snap: &sparkles::store::Snapshot,
    graph: Option<&oxrdf::GraphName>,
    union_default: bool,
    out: &mut dyn Write,
    check: &Check<'_>,
) -> Result<u64> {
    use oxrdf::{GraphName, NamedOrBlankNode, Term};
    use sparkles::{id::Id, index::Perm, store::Chunk};
    check()?;
    let graph_id = match graph {
        None | Some(GraphName::DefaultGraph) => Some(Id::DEFAULT_GRAPH),
        Some(GraphName::NamedNode(name)) => sparkles::embed::term_id_in(snap, name.as_ref().into()),
        Some(GraphName::BlankNode(name)) => sparkles::store::parse_bnode_label(name.as_str()),
    };
    let Some(graph_id) = graph_id else {
        out.write_all(b"{}")?;
        return Ok(0);
    };
    let union = union_default && graph_id == Id::DEFAULT_GRAPH;
    let perm = if union { Perm::Spo } else { Perm::Gspo };
    let prefix = [graph_id.0];
    let mut last = None::<[Id; 3]>;
    let mut count = 0;
    out.write_all(b"{")?;
    let mut emit = |key: sparkles::index::Key| -> Result<()> {
        check()?;
        let ids = perm.to_quad(&key);
        let [s, p, o, g] = ids;
        if union && (g == Id::DEFAULT_GRAPH || last == Some([s, p, o])) {
            return Ok(());
        }
        let q = snap
            .quad_to_terms(&ids)
            .ok_or_else(|| Error::Corrupt("cannot decode RDF/JSON quad".into()))?;
        let new_subject = last.is_none_or(|prev| prev[0] != s);
        let new_predicate = new_subject || last.is_none_or(|prev| prev[1] != p);
        if last.is_some() {
            if new_subject {
                out.write_all(b"]},")?;
            } else if new_predicate {
                out.write_all(b"],")?;
            } else {
                out.write_all(b",")?;
            }
        }
        if new_subject {
            match &q.subject {
                NamedOrBlankNode::NamedNode(n) => json_value(out, n.as_str())?,
                NamedOrBlankNode::BlankNode(b) => json_value(out, &format!("_:{}", b.as_str()))?,
            }
            out.write_all(b":{")?;
        }
        if new_predicate {
            json_value(out, q.predicate.as_str())?;
            out.write_all(b":[")?;
        }
        match &q.object {
            Term::NamedNode(n) => {
                json_value(out, &serde_json::json!({"type":"uri","value":n.as_str()}))?
            }
            Term::BlankNode(b) => json_value(
                out,
                &serde_json::json!({"type":"bnode","value":format!("_:{}",b.as_str())}),
            )?,
            Term::Literal(l) => {
                let mut object = serde_json::json!({"type":"literal","value":l.value()});
                if let Some(lang) = l.language() {
                    object["lang"] = lang.into();
                    if let Some(direction) = l.direction() {
                        object["direction"] = match direction {
                            oxrdf::BaseDirection::Ltr => "ltr",
                            oxrdf::BaseDirection::Rtl => "rtl",
                        }
                        .into();
                    }
                } else {
                    object["datatype"] = l.datatype().as_str().into();
                }
                json_value(out, &object)?;
            }
            Term::Triple(_) => {
                return Err(io::Error::other("RDF/JSON cannot hold a triple term").into());
            }
        }
        last = Some([s, p, o]);
        count += 1;
        Ok(())
    };
    snap.scan_checked(perm, if union { &[] } else { &prefix }, check, |chunk| {
        match chunk {
            Chunk::Block(block, start, end) => {
                for i in start..end {
                    emit(block.key(i))?;
                }
            }
            Chunk::Row(key) => emit(key)?,
        }
        Ok(true)
    })?;
    if last.is_some() {
        out.write_all(b"]}")?;
    }
    out.write_all(b"}")?;
    Ok(count)
}

fn json_value(out: &mut dyn Write, value: &(impl serde::Serialize + ?Sized)) -> io::Result<()> {
    serde_json::to_writer(out, value).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn check(flag: &AtomicBool) -> Result<()> {
        if flag.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }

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
    fn rdf_json_checks_the_sink_and_cancellation_during_the_scan() {
        use std::cell::Cell;
        let ds = sparkles::Dataset::memory();
        use std::fmt::Write as _;
        let mut data = String::new();
        for i in 0..256 {
            writeln!(data, "<urn:s> <urn:p> {i} .").unwrap();
        }
        ds.load_str(&data, oxrdfio::RdfFormat::Turtle).unwrap();
        let snapshot = ds.snapshot();
        let polls = Cell::new(0);
        let check = || {
            polls.set(polls.get() + 1);
            if polls.get() == 32 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        // Even with one subject and predicate the array must start streaming
        // before the scan reaches the cancellation point.
        let mut limited = Collected::new(2);
        let err = rdf_json(&snapshot, None, false, &mut limited, &check).unwrap_err();
        assert!(matches!(err, Error::Io(_)));
        assert!(polls.get() < 32);
        polls.set(0);
        let mut partial = Vec::new();
        let err = rdf_json(&snapshot, None, false, &mut partial, &check).unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        let emitted = String::from_utf8(partial)
            .unwrap()
            .matches("literal")
            .count();
        assert!((1..32).contains(&emitted));
    }

    #[test]
    fn late_serialization_and_close_errors_discard_the_stage() {
        preserves_old_file(|path, flag| {
            stage(path, &|| check(flag), close, |file| {
                file.write_all(b"partial")?;
                Err(Error::invalid("late serializer error"))
            })
        });
        preserves_old_file(|path, flag| {
            stage(
                path,
                &|| check(flag),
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
            stage(path, &|| check(flag), close, |file| {
                encode(file, Codec::Gzip, &|| check(flag), |writer| {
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
                &|| check(flag),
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
            stage(path, &|| check(flag), close, |file| {
                let sink = FailLate {
                    file,
                    flushed: false,
                    cancel: None,
                };
                encode(sink, Codec::None, &|| check(flag), |writer| {
                    writer.write_all(b"partial")?;
                    writer.flush()?;
                    writer.write_all(b"more")?;
                    Ok(1)
                })
            })
        });
        assert!(matches!(error, Error::Io(_)));
    }

    #[test]
    fn a_dump_past_its_byte_limit_leaves_old_bytes() {
        for codec in [Codec::None, Codec::Gzip, Codec::Brotli] {
            let error = preserves_old_file(|path, flag| {
                publish_within(path, codec, Some(3), &|| check(flag), |writer| {
                    writer.write_all(b"longer than the limit")?;
                    Ok(1)
                })
            });
            assert!(
                matches!(error, Error::BudgetExceeded(b)
                    if b.kind == BudgetKind::ResultBytes && b.limit == 3 && b.requested > 3),
                "{}: {error}",
                codec.name()
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.nq");
        publish_within(&path, Codec::None, Some(3), &|| Ok(()), |writer| {
            writer.write_all(b"abc")?;
            Ok(1)
        })
        .unwrap();
        assert_eq!(fs::read(path).unwrap(), b"abc");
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
                stage(path, &|| check(flag), close, |file| {
                    let sink = FailLate {
                        file,
                        flushed: false,
                        cancel: cancel.then_some(flag),
                    };
                    encode(sink, Codec::Brotli, &|| check(flag), |writer| {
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
        let error = stage(&path, &|| Ok(()), close, |_| unreachable!()).unwrap_err();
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
        let result = stage(&path, &|| Ok(()), close, |file| {
            file.write_all(b"complete")?;
            fs::create_dir(&path)?;
            Ok(1)
        });
        assert!(matches!(result, Err(Error::Io(_))));
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
