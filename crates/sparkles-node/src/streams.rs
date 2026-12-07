use super::*;
use napi::{
    Env,
    bindgen_prelude::{Buffer, FromNapiValue, PromiseRaw, TypeName, ValidateNapiValue},
};
use oxrdfio::RdfParser;
use std::io::{Read, Write};
use tokio::sync::{mpsc, oneshot};

const CHUNK: usize = 64 << 10;
enum StreamResult {
    Eager(Box<QueryResult>),
    Streaming(sparkles::sparql::QueryExecution),
}
/// The W3C syntax named by `format`, for the places that read no other (SHACL shapes).
#[cfg(feature = "shacl")]
pub(crate) fn format(v: &Value) -> sparkles::Result<sparkles::io::RdfFormat> {
    sparkles::sparql::results::rdf_format_from_name(v["format"].as_str().unwrap_or("nq"))
        .ok_or_else(|| EngineError::invalid("unsupported RDF format"))
}
/// The RDF syntax named by `format`, a W3C syntax or one of Jena's (TriX, RDF Thrift,
/// RDF Protobuf and RDF/JSON), by name, extension or media type.
pub(crate) fn syntax(v: &Value) -> sparkles::Result<sparkles::io::RdfSyntax> {
    let name = v["format"].as_str().unwrap_or("nq");
    sparkles::io::RdfSyntax::from_name(name)
        .or_else(|| sparkles::io::RdfSyntax::from_extension(name))
        .ok_or_else(|| EngineError::invalid("unsupported RDF format"))
}
/// Read `reader` in `syntax` and pass each quad to `sink` as it decodes, with relative
/// IRIs resolved against `base` where the syntax has them.
pub(crate) fn read_quads(
    syntax: sparkles::io::RdfSyntax,
    reader: impl Read,
    base: Option<&str>,
    lenient: bool,
    mut sink: impl FnMut(oxrdf::Quad) -> sparkles::Result<()>,
) -> sparkles::Result<()> {
    use sparkles::io::RdfSyntax;
    match syntax {
        RdfSyntax::Jena(j) => sparkles::jena_formats::read_into(j, reader, base, "<input>", sink),
        RdfSyntax::OwlFunctional => {
            // a functional-style document is read whole, then axiom by axiom
            let mut bytes = Vec::new();
            let mut reader = reader;
            reader
                .read_to_end(&mut bytes)
                .map_err(sparkles::codec::io_error)?;
            let mut src = sparkles::io::Source::from_bytes(bytes, syntax, None);
            src.name = "<input>".into();
            sparkles::io::parse_source_into(&src, sink).map(|_| ())
        }
        RdfSyntax::Rdf(f) => {
            let mut parser = RdfParser::from_format(f);
            if let Some(base) = base {
                parser = parser
                    .with_base_iri(base)
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
            }
            if lenient {
                parser = parser.lenient();
            }
            // the guard the store's loader reads a document through, which refuses one
            // that nests deeper than the parser's recursion can take
            let reader = sparkles::nesting::Guarded::rdf(reader, f, "<input>");
            for q in parser.for_reader(reader) {
                match q {
                    Ok(q) => sink(q)?,
                    Err(oxrdfio::RdfParseError::Io(e)) => return Err(sparkles::codec::io_error(e)),
                    Err(e) => return Err(EngineError::RdfParse(e.to_string())),
                }
            }
            Ok(())
        }
    }
}
pub(crate) fn codec(v: &Value) -> sparkles::Result<sparkles::codec::Codec> {
    sparkles::codec::Codec::parse(v["compression"].as_str().unwrap_or("none"))
}
/// A load's source in `v`'s syntax, with its compression, base IRI, leniency and target
/// graph.
fn load_source(
    mut source: sparkles::io::Source,
    v: &Value,
) -> sparkles::Result<sparkles::io::Source> {
    source.compression = Some(codec(v)?);
    source.base = v["baseIri"].as_str().map(str::to_owned);
    source.lenient = v["lenient"].as_bool() == Some(true);
    source.name = "<input>".into();
    Ok(source)
}
/// The graph that `v` loads the default graph's triples into.
fn to_graph(v: &Value) -> sparkles::Result<Option<oxrdf::NamedNode>> {
    v["toGraph"]
        .as_str()
        .map(oxrdf::NamedNode::new)
        .transpose()
        .map_err(|e| EngineError::invalid(e.to_string()))
}
/// Insert the quads of `source` in one transaction recorded as a load; the number that
/// were not there and the receipt. The source is parsed by the store's reader, with the
/// nesting guard and the options that the loader applies. This is the path of a streamed
/// load and of a buffered load that the loader would not rebuild the dataset for. It
/// records no prefixes of the document.
fn load_transaction(
    ds: &sparkles::Dataset,
    source: &sparkles::io::Source,
    opts: WriteOptions,
    progress: &sparkles::task::Progress,
) -> sparkles::Result<(u64, sparkles::commit::Receipt)> {
    let p = progress.clone();
    ds.transaction_receipt_as(
        sparkles::commit::CommitKind::Load,
        opts.clone(),
        move |tx| {
            let mut inserted = 0u64;
            let mut seen = 0u64;
            sparkles::io::parse_source_into(source, |q| {
                opts.check()?;
                inserted += tx.insert(q.as_ref())? as u64;
                seen += 1;
                if seen.is_multiple_of(4096) {
                    // Monotonic bounded asymptote during unbounded stream reads
                    let f = 0.9 * (1.0 - 1.0 / (1.0 + (seen as f32) / 50_000.0));
                    p.report(f.max(0.05), &format!("loaded {seen} quads"));
                }
                Ok(())
            })?;
            p.report(0.95, "committing");
            Ok(inserted)
        },
    )
}
/// Load `source` by the store's loader, which rebuilds the dataset for it; the number of
/// quads that were not there and the receipt.
fn load_rebuild(
    store: &sparkles::store::Store,
    source: &sparkles::io::Source,
    opts: &WriteOptions,
) -> sparkles::Result<(u64, sparkles::commit::Receipt)> {
    let r = store.load_with(
        std::slice::from_ref(source),
        sparkles::commit::CommitKind::Load,
        opts,
    )?;
    // a load that changed nothing has the receipt of the earlier head
    Ok((if r.committed { r.commit.inserted } else { 0 }, r))
}
/// The bytes of a `Uint8Array`, copied while the call that receives them runs. A view
/// of a `SharedArrayBuffer` is refused, since another thread may write its memory while
/// it is copied, so the addon never reads shared memory. JavaScript copies such a view
/// into memory of its own before it calls.
pub struct PrivateBytes(Vec<u8>);

impl TypeName for PrivateBytes {
    fn type_name() -> &'static str {
        "Uint8Array"
    }
    fn value_type() -> napi::ValueType {
        napi::ValueType::Object
    }
}

impl ValidateNapiValue for PrivateBytes {
    unsafe fn validate(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> napi::Result<napi::sys::napi_value> {
        let mut is = false;
        // SAFETY: `env` and `value` are valid handles of the current call.
        napi::check_status!(
            unsafe { napi::sys::napi_is_typedarray(env, value, &mut is) },
            "failed to inspect a load input"
        )?;
        if !is {
            return Err(napi::Error::new(
                napi::Status::InvalidArg,
                "expected a string or a Uint8Array",
            ));
        }
        Ok(std::ptr::null_mut())
    }
}

impl FromNapiValue for PrivateBytes {
    unsafe fn from_napi_value(
        env: napi::sys::napi_env,
        value: napi::sys::napi_value,
    ) -> napi::Result<Self> {
        let mut kind = 0;
        let mut len = 0usize;
        let mut data = std::ptr::null_mut();
        let mut buffer = std::ptr::null_mut();
        let mut offset = 0usize;
        // SAFETY: `env` and `value` are valid handles of the current call, and every
        // out-pointer is a valid local.
        napi::check_status!(
            unsafe {
                napi::sys::napi_get_typedarray_info(
                    env,
                    value,
                    &mut kind,
                    &mut len,
                    &mut data,
                    &mut buffer,
                    &mut offset,
                )
            },
            "expected a Uint8Array"
        )?;
        if kind != napi::sys::TypedarrayType::uint8_array {
            return Err(napi::Error::new(
                napi::Status::InvalidArg,
                "expected a Uint8Array",
            ));
        }
        // `napi_is_arraybuffer` is false for a `SharedArrayBuffer`.
        let mut private = false;
        // SAFETY: `buffer` is the backing store handle `napi_get_typedarray_info` gave.
        napi::check_status!(
            unsafe { napi::sys::napi_is_arraybuffer(env, buffer, &mut private) },
            "failed to inspect a load input"
        )?;
        if !private {
            return Err(napi::Error::new(
                napi::Status::InvalidArg,
                "a Uint8Array over shared memory must be copied before it is loaded",
            ));
        }
        if len == 0 || data.is_null() {
            return Ok(PrivateBytes(Vec::new()));
        }
        // SAFETY: the view's `len` bytes at `data` belong to an `ArrayBuffer` that no
        // other thread can reach, and JavaScript cannot run while this call copies them.
        Ok(PrivateBytes(
            unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }.to_vec(),
        ))
    }
}
struct Chunks {
    rx: mpsc::Receiver<Vec<u8>>,
    bytes: std::io::Cursor<Vec<u8>>,
    flag: Arc<AtomicBool>,
}
/// The error a cancelled upload's reads give. It is not `Interrupted`, which readers
/// retry, and the loader's reading of I/O errors gives back the `Cancelled` inside it.
fn upload_cancelled() -> std::io::Error {
    std::io::Error::other(EngineError::Cancelled)
}
impl Read for Chunks {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.flag.load(Ordering::Relaxed) {
            return Err(upload_cancelled());
        }
        loop {
            let n = self.bytes.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.blocking_recv() {
                Some(bytes) => self.bytes = std::io::Cursor::new(bytes),
                // an abort closes the channel too, and is not the end of the input
                None if self.flag.load(Ordering::Relaxed) => return Err(upload_cancelled()),
                None => return Ok(0),
            }
        }
    }
}
#[napi]
pub struct NativeUpload {
    sender: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    answer: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<sparkles::Result<String>>>>>,
    /// closed once the worker has stopped and sent its answer
    stopped: tokio::sync::watch::Receiver<()>,
    flag: Arc<AtomicBool>,
    progress_slot: Option<Arc<Mutex<crate::progress::Slot>>>,
    _cleanup_marker: Arc<()>,
}
#[napi]
impl NativeUpload {
    #[napi]
    pub fn push<'env>(&self, env: &'env Env, bytes: Buffer) -> napi::Result<PromiseRaw<'env, ()>> {
        if bytes.len() > CHUNK {
            return Err(invalid("upload chunk exceeds 64 KiB"));
        }
        let bytes = bytes.to_vec();
        let sender = self
            .sender
            .lock()
            .clone()
            .ok_or_else(|| invalid("upload ended"))?;
        env.spawn_future(async move {
            sender
                .send(bytes)
                .await
                .map_err(|_| invalid("upload parser ended"))
        })
    }
    #[napi]
    pub fn finish<'env>(
        &self,
        env: &'env Env,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        self.sender.lock().take();
        let answer = self.answer.clone();
        let slot = self.progress_slot.clone();
        let cb_ref = match on_progress {
            Some(cb) => Some(cb.create_ref()?),
            None => None,
        };
        env.spawn_future_with_callback(
            async move {
                let answer = answer
                    .lock()
                    .await
                    .take()
                    .ok_or_else(|| invalid("upload ended"))?;
                answer
                    .await
                    .map_err(|_| invalid("upload worker ended"))?
                    .map_err(err)
            },
            move |env, val| {
                crate::progress::flush_on_js(env, slot.as_ref(), cb_ref.as_ref());
                Ok(val)
            },
        )
    }
    /// Resolves once the load's worker has stopped, whether it finished or failed,
    /// without ending the upload. A load that races its input reads and pushes against
    /// this hears of a parser failure while its producer stalls, and `finish` then gives
    /// the worker's result.
    #[napi]
    pub fn stopped<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, ()>> {
        let mut stopped = self.stopped.clone();
        env.spawn_future(async move {
            while stopped.changed().await.is_ok() {}
            Ok(())
        })
    }
    #[napi]
    pub fn abort(&self) {
        self.flag.store(true, Ordering::Relaxed);
        self.sender.lock().take();
        if let Some(slot) = &self.progress_slot {
            slot.lock().discard();
        }
    }
}
impl Drop for NativeUpload {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Relaxed);
        self.sender.lock().take();
        if let Some(slot) = &self.progress_slot {
            slot.lock().discard();
        }
    }
}

/// The reader permit of a result stream, given back while the stream waits for
/// JavaScript to read, so that an unread stream does not block other queries.
struct ReaderSlot {
    permit: Option<ReaderPermit>,
    flag: Arc<AtomicBool>,
}
impl ReaderSlot {
    fn reacquire(&mut self) -> std::io::Result<()> {
        loop {
            if self.flag.load(Ordering::Relaxed) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Interrupted,
                    "cancelled",
                ));
            }
            if let Some(p) = try_reader() {
                self.permit = Some(p);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
struct Sink {
    sender: mpsc::Sender<sparkles::Result<Vec<u8>>>,
    buffer: Vec<u8>,
    reader: Option<ReaderSlot>,
    /// the deadline pause of the query written to this sink, which a wait for JavaScript
    /// to read adds to
    pause: Option<Arc<std::sync::atomic::AtomicU64>>,
}
impl Sink {
    fn new(sender: mpsc::Sender<sparkles::Result<Vec<u8>>>, reader: Option<ReaderSlot>) -> Self {
        Sink {
            sender,
            buffer: Vec::with_capacity(CHUNK),
            reader,
            pause: None,
        }
    }
    fn flush_chunk(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let closed = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stream closed");
        let bytes = std::mem::replace(&mut self.buffer, Vec::with_capacity(CHUNK));
        let bytes = match self.sender.try_send(Ok(bytes)) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(closed()),
            Err(mpsc::error::TrySendError::Full(bytes)) => bytes,
        };
        // The reader has not caught up. Give the permit back while waiting for it.
        if let Some(reader) = &mut self.reader {
            reader.permit.take();
        }
        // the wait for JavaScript to read, and for a permit again, is not the query's own
        // time, so the query's timeout does not count it
        let waited = Instant::now();
        let sent = self.sender.blocking_send(bytes).map_err(|_| closed());
        let reacquired = match (&sent, &mut self.reader) {
            (Ok(()), Some(reader)) => reader.reacquire(),
            _ => Ok(()),
        };
        if let Some(pause) = &self.pause {
            let ns = waited.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            let _ = pause.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_add(ns))
            });
        }
        sent?;
        reacquired
    }
}
impl Write for Sink {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let n = bytes.len();
        while !bytes.is_empty() {
            let take = bytes.len().min(CHUNK - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == CHUNK {
                self.flush_chunk()?
            }
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_chunk()
    }
}
#[napi]
pub struct NativeByteStream {
    receiver: Arc<tokio::sync::Mutex<mpsc::Receiver<sparkles::Result<Vec<u8>>>>>,
    flag: Arc<AtomicBool>,
}
#[napi]
impl NativeByteStream {
    #[napi]
    pub fn next<'env>(&self, env: &'env Env) -> napi::Result<PromiseRaw<'env, Option<Buffer>>> {
        let receiver = self.receiver.clone();
        let flag = self.flag.clone();
        env.spawn_future(async move {
            let mut receiver = receiver.lock().await;
            loop {
                if flag.load(Ordering::Relaxed) {
                    receiver.close();
                    return Err(err(EngineError::Cancelled));
                }
                if let Ok(value) =
                    tokio::time::timeout(Duration::from_millis(10), receiver.recv()).await
                {
                    return value.transpose().map(|v| v.map(Buffer::from)).map_err(err);
                }
            }
        })
    }
    #[napi]
    pub fn close(&self) {
        self.flag.store(true, Ordering::Relaxed);
        if let Ok(mut receiver) = self.receiver.try_lock() {
            receiver.close();
        }
    }
}
impl Drop for NativeByteStream {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Relaxed);
        if let Ok(mut receiver) = self.receiver.try_lock() {
            receiver.close();
        }
    }
}

#[napi]
impl NativeDataset {
    #[napi]
    pub fn load_start<'env>(
        &self,
        env: &'env Env,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, NativeUpload>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let resources = cancel.resources.clone();
        let (progress, guard, progress_slot) =
            crate::progress::bridge_with_slot(on_progress.as_ref())?;
        env.spawn_future(async move {
            let permit = permit(shared.writers.clone(), &v, &flag).await?;
            let (sender, receiver) = mpsc::channel(8);
            let (answer, reply) = oneshot::channel();
            // closed when the worker stops, which `NativeUpload::stopped` waits for
            let (stopping, stopped) = tokio::sync::watch::channel(());
            let workerflag = flag.clone();
            std::thread::Builder::new()
                .name("sparkles-node-load".into())
                .spawn(move || {
                    let result = (|| {
                        let opts = write_options(&v, workerflag.clone())?;
                        progress.report(0.0, "starting load");
                        let reader = Chunks {
                            rx: receiver,
                            bytes: std::io::Cursor::new(Vec::new()),
                            flag: workerflag.clone(),
                        };
                        let source = load_source(
                            sparkles::io::Source::from_reader(reader, syntax(&v)?, to_graph(&v)?),
                            &v,
                        )?;
                        let (inserted, r) = load_transaction(&shared.ds, &source, opts, &progress)?;
                        progress.report(1.0, "loaded");
                        Ok(json!({
                            "inserted": inserted.to_string(),
                            "receipt": receipt(&r),
                        })
                        .to_string())
                    })();
                    if result.is_ok() {
                        guard.succeed();
                    } else {
                        drop(guard);
                    }
                    // the writer is free before JavaScript hears the result
                    drop(permit);
                    let _ = answer.send(result);
                    drop(stopping);
                })
                .map_err(|e| err(e.into()))?;
            let sender = Arc::new(Mutex::new(Some(sender)));
            let weak = Arc::downgrade(&sender);
            let marker = Arc::new(());
            resources.cleanup(&marker, move || {
                if let Some(sender) = weak.upgrade() {
                    sender.lock().take();
                }
            });
            Ok(NativeUpload {
                sender,
                answer: Arc::new(tokio::sync::Mutex::new(Some(reply))),
                stopped,
                flag,
                progress_slot,
                _cleanup_marker: marker,
            })
        })
    }
    /// Load RDF text or bytes that JavaScript holds whole, copied before the call
    /// returns. The store's load plan decides the path. Into an empty dataset the input is
    /// sized as a stream is, by its decoded bytes. Uncompressed bytes are sized by their
    /// length, which is their decoded length, without being read ahead, and compressed
    /// bytes are read ahead through their decoder. Into any other dataset the input is
    /// sized by its length and its codec's expansion estimate, as the loader sizes bytes
    /// it holds. An input the
    /// loader would rebuild the dataset for goes to the loader as one source, as
    /// `load_paths` loads a file, and its document prefixes are recorded with the rebuild
    /// that publishes its quads. A smaller input is inserted in a transaction, as a
    /// streamed load is, and records no prefixes. Both paths record a load.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn load_buffer<'env>(
        &self,
        env: &'env Env,
        #[napi(ts_arg_type = "string | Uint8Array")] input: Either<String, PrivateBytes>,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let bytes = match input {
            Either::A(text) => text.into_bytes(),
            Either::B(bytes) => bytes.0,
        };
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = permit(shared.writers.clone(), &v, &flag).await?;
            blocking(move || {
                let opts = write_options(&v, flag)?;
                opts.check()?;
                progress.report(0.0, "starting load");
                let store = shared.ds.store();
                let syntax = syntax(&v)?;
                let graph = to_graph(&v)?;
                let source = |data: Vec<u8>| {
                    load_source(
                        sparkles::io::Source::from_bytes(data, syntax, graph.clone()),
                        &v,
                    )
                };
                // The writer permit is held, so no other write of this dataset changes
                // whether it is empty before the plan reads it.
                let compressed = codec(&v)? != sparkles::codec::Codec::None;
                let (inserted, r) = if shared.ds.is_empty() && compressed {
                    // Compressed bytes are offered as a stream, since only their decoded
                    // bytes tell their size. The bytes the plan reads ahead stay in the
                    // stream for the parse that follows.
                    let stream = load_source(
                        sparkles::io::Source::from_reader(
                            std::io::Cursor::new(bytes),
                            syntax,
                            graph.clone(),
                        ),
                        &v,
                    )?;
                    if store.load_rebuilds(std::slice::from_ref(&stream), &opts)? {
                        load_rebuild(store, &stream, &opts)?
                    } else {
                        load_transaction(&shared.ds, &stream, opts, &progress)?
                    }
                } else {
                    // Uncompressed bytes into an empty dataset are sized by their length,
                    // which is their decoded length, as a stream of that length would be.
                    // Into any other dataset the plan applies the codec's expansion
                    // estimate to their length. A rebuild of uncompressed bytes parses
                    // them in parallel chunks.
                    let source = source(bytes)?;
                    if store.load_rebuilds_held(std::slice::from_ref(&source), &opts)? {
                        load_rebuild(store, &source, &opts)?
                    } else {
                        load_transaction(&shared.ds, &source, opts, &progress)?
                    }
                };
                progress.report(1.0, "loaded");
                Ok(json!({
                    "inserted": inserted.to_string(),
                    "receipt": receipt(&r),
                })
                .to_string())
            })
            .await
        })
    }
    #[napi]
    pub fn load_paths<'env>(
        &self,
        env: &'env Env,
        paths: Vec<String>,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = permit(shared.writers.clone(), &v, &flag).await?;
            blocking(move || {
                let opts = write_options(&v, flag)?;
                opts.check()?;
                progress.report(0.0, "preparing load");
                let graph = v["toGraph"]
                    .as_str()
                    .map(oxrdf::NamedNode::new)
                    .transpose()
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
                let mut sources = Vec::new();
                for path in paths {
                    opts.check()?;
                    let mut source =
                        sparkles::io::Source::from_path(Path::new(&path), graph.clone())?;
                    if v["format"].is_string() {
                        source.format = syntax(&v)?
                    }
                    source.lenient = v["lenient"].as_bool().unwrap_or(false);
                    sources.push(source)
                }
                progress.report(0.1, &format!("loading {} file(s)", sources.len()));
                let r = shared.ds.store().load_with(
                    &sources,
                    sparkles::commit::CommitKind::Load,
                    &opts,
                )?;
                progress.report(1.0, "loaded");
                Ok(json!({
                    "inserted": r.commit.inserted.to_string(),
                    "receipt": receipt(&r),
                })
                .to_string())
            })
            .await
        })
    }
    #[napi]
    pub fn dump_stream(
        &self,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeByteStream> {
        let shared = self.get(false)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let workerflag = flag.clone();
        let (sender, receiver) = mpsc::channel(2);
        // The dump runs on the runtime's blocking pool, which bounds and reuses threads.
        napi::bindgen_prelude::spawn_blocking(move || {
            let errors = sender.clone();
            let result = (|| {
                let sink = Sink::new(sender, None);
                let mut writer = codec(&v)?.writer(sink, None, 1)?;
                let fmt = syntax(&v)?;
                if let Some(graph) = v["fromGraph"].as_str() {
                    shared.ds.dump_graph(
                        oxrdf::NamedNode::new(graph)
                            .map_err(|e| EngineError::invalid(e.to_string()))?
                            .as_ref()
                            .into(),
                        &mut writer,
                        fmt,
                    )?;
                } else {
                    shared.ds.dump(&mut writer, fmt)?;
                }
                if workerflag.load(Ordering::Relaxed) {
                    return Err(EngineError::Cancelled);
                }
                writer.finish()?;
                Ok(())
            })();
            if let Err(e) = result {
                let _ = errors.blocking_send(Err(e));
            }
        });
        Ok(NativeByteStream {
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
            flag,
        })
    }
    #[napi]
    pub async fn dump_file(
        &self,
        path: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        let shared = self.get(false)?;
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        blocking(move || {
            let mut v = v;
            if v["format"].is_null() {
                let f = sparkles::io::RdfSyntax::from_path(Path::new(&path))
                    .ok_or_else(|| EngineError::invalid("cannot infer dump format"))?;
                v["format"] = f.media_type().into();
                if v["compression"].is_null() {
                    v["compression"] = sparkles::codec::Codec::from_extension(Path::new(&path))
                        .unwrap_or(sparkles::codec::Codec::None)
                        .name()
                        .into()
                }
            }
            let f = std::fs::File::create(&path)?;
            let mut writer = codec(&v)?.writer(f, None, 1)?;
            let fmt = syntax(&v)?;
            let n = if let Some(graph) = v["fromGraph"].as_str() {
                let graph = oxrdf::NamedNode::new(graph)
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
                shared
                    .ds
                    .dump_graph(graph.as_ref().into(), &mut writer, fmt)?
            } else {
                shared.ds.dump(&mut writer, fmt)?
            };
            if flag.load(Ordering::Relaxed) {
                return Err(EngineError::Cancelled);
            }
            writer.finish()?;
            Ok(n.to_string())
        })
        .await
    }
    #[napi]
    pub async fn query_stream(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeByteStream> {
        let shared = self.get(false)?;
        let v = parse(&options)?;
        let mode = execution(&v, false)?;
        let flag = cancel.flag.clone();
        let stream_permit = query_permit(&v, &flag).await?;
        let result = blocking({
            let shared = shared.clone();
            let flag = flag.clone();
            let v = v.clone();
            move || match mode {
                sparkles::sparql::ExecutionMode::Eager => shared
                    .ds
                    .query_with(&text, &query_options(&v, flag)?)
                    .map(|r| StreamResult::Eager(Box::new(r))),
                mode => open_query_cursor(&shared.ds, &text, &v, flag, mode)
                    .map(StreamResult::Streaming),
            }
        })
        .await?;
        let (sender, receiver) = mpsc::channel(2);
        let workerflag = flag.clone();
        let slot = ReaderSlot {
            permit: Some(stream_permit),
            flag: flag.clone(),
        };
        napi::bindgen_prelude::spawn_blocking(move || {
            let errors = sender.clone();
            let result = (|| {
                let mut sink = Sink::new(sender, Some(slot));
                let accept = v["accept"]
                    .as_str()
                    .unwrap_or("application/sparql-results+json");
                match result {
                    StreamResult::Streaming(mut execution) => {
                        use sparkles::sparql::{QueryExecution, results};
                        sink.pause = Some(execution.deadline_pause());
                        match &mut execution {
                            QueryExecution::Eager(result) => {
                                let result = result.result();
                                if matches!(result.kind, QueryKind::Select | QueryKind::Ask) {
                                    let fmt = results::SolutionsFormat::from_name(accept)
                                        .ok_or_else(|| {
                                            EngineError::invalid("invalid result format")
                                        })?;
                                    results::write_solutions(result, fmt, &mut sink, None)?;
                                } else {
                                    let fmt =
                                        results::rdf_format_from_name(accept).ok_or_else(|| {
                                            EngineError::invalid("invalid RDF result format")
                                        })?;
                                    results::write_graph(
                                        result,
                                        fmt,
                                        &shared.ds.prefixes(),
                                        &mut sink,
                                    )?;
                                }
                            }
                            QueryExecution::Select(cursor) => {
                                let fmt = results::SolutionsFormat::from_name(accept)
                                    .ok_or_else(|| EngineError::invalid("invalid result format"))?;
                                results::write_cursor_solutions(cursor, fmt, &mut sink, None)?;
                            }
                            QueryExecution::Ask(result) => {
                                let fmt = results::SolutionsFormat::from_name(accept)
                                    .ok_or_else(|| EngineError::invalid("invalid result format"))?;
                                results::write_solutions(result.result(), fmt, &mut sink, None)?;
                            }
                            QueryExecution::Graph(cursor)
                                if accept == results::SolutionsFormat::Sparkles.media_type() =>
                            {
                                results::write_cursor_graph_native_json(
                                    cursor, &mut sink, None, None,
                                )?;
                            }
                            QueryExecution::Graph(cursor) => {
                                let fmt =
                                    results::rdf_format_from_name(accept).ok_or_else(|| {
                                        EngineError::invalid("invalid RDF result format")
                                    })?;
                                let prefixes = shared.ds.prefixes().into_iter().collect::<Vec<_>>();
                                sparkles::sparql::cursor::graph::write_cursor_graph(
                                    cursor, fmt, &mut sink, None, &prefixes,
                                )?;
                            }
                        }
                    }
                    StreamResult::Eager(result) => {
                        if result.kind == QueryKind::Select || result.kind == QueryKind::Ask {
                            let fmt = sparkles::sparql::results::SolutionsFormat::from_name(accept)
                                .ok_or_else(|| EngineError::invalid("invalid result format"))?;
                            sparkles::sparql::results::write_solutions(
                                &result, fmt, &mut sink, None,
                            )?;
                        } else {
                            let fmt = sparkles::sparql::results::rdf_format_from_name(accept)
                                .ok_or_else(|| EngineError::invalid("invalid RDF result format"))?;
                            sparkles::sparql::results::write_graph(
                                &result,
                                fmt,
                                &shared.ds.prefixes(),
                                &mut sink,
                            )?;
                        }
                    }
                }
                if workerflag.load(Ordering::Relaxed) {
                    return Err(EngineError::Cancelled);
                }
                sink.flush()?;
                Ok(())
            })();
            if let Err(e) = result {
                let _ = errors.blocking_send(Err(e));
            }
        });
        Ok(NativeByteStream {
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
            flag,
        })
    }
}
