use super::*;
use napi::{
    Env, JsValue,
    bindgen_prelude::{
        Buffer, BufferSlice, FromNapiValue, PromiseRaw, TypeName, ValidateNapiValue,
    },
};
use oxrdfio::RdfParser;
use sparkles::sparql::{QueryExecution, results};
use std::io::{Read, Write};
use tokio::sync::{mpsc, oneshot};

mod dump_file;

const CHUNK: usize = 64 << 10;
/// The size that the chunks of a dump grow to. A dump of any length then crosses into
/// JavaScript a quarter as often, for up to 768 KiB in its queue and its writer in place
/// of 192 KiB. The chunks of a query are charged to its memory budget and stay at
/// [`CHUNK`] unless the caller asks for more.
const DUMP_CHUNK: usize = 256 << 10;
const MAX_CHUNK: u64 = 4 << 20;

/// The largest chunk of a stream, from its `chunkBytes` option.
fn chunk_limit(v: &Value, default: usize) -> sparkles::Result<usize> {
    Ok(checked_unit(v, "chunkBytes", MAX_CHUNK)?.map_or(default, |n| n as usize))
}
enum StreamResult {
    Eager(Box<QueryResult>),
    Streaming(OpenCursor),
}
impl StreamResult {
    fn kind(&self) -> QueryKind {
        match self {
            Self::Eager(result) => result.kind,
            Self::Streaming(execution) => execution.kind(),
        }
    }

    fn budget(&self) -> Budget {
        match self {
            Self::Eager(result) => Budget::Query(result.output_budget()),
            Self::Streaming(execution) => Budget::for_execution(execution),
        }
    }

    fn source(&mut self) -> results::Source<'_> {
        match self {
            Self::Eager(result) => results::Source::Result(result),
            Self::Streaming(execution) => match execution {
                QueryExecution::Eager(r) => results::Source::Result(r.result()),
                QueryExecution::Ask(r) => results::Source::Result(r.result()),
                QueryExecution::Select(c) => results::Source::Select(c),
                QueryExecution::Graph(c) => results::Source::Graph(c),
            },
        }
    }
}

fn query_format(options: &Value, kind: QueryKind) -> napi::Result<results::Format> {
    let string = |key: &str| match &options[key] {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.trim())),
        _ => Err(invalid(format!("{key} must be a string"))),
    };
    let accept = string("accept")?;
    // The Node API also accepts the historical single short name in accept.
    // A media range (including a single q=0) must always go through ranking.
    let name = string("format")?.or_else(|| {
        accept.filter(|s| {
            !s.contains([',', ';']) && (!s.contains('/') || s.eq_ignore_ascii_case("rdf/json"))
        })
    });
    results::ResultFormats::new(name, accept)
        .for_kind(kind)
        .ok_or_else(|| invalid("no acceptable result format for this query form"))
}

fn dump_graph(
    options: &Value,
    format: sparkles::io::RdfSyntax,
) -> sparkles::Result<Option<oxrdf::GraphName>> {
    match options.get("fromGraph") {
        Some(Value::Null) => Ok(Some(oxrdf::GraphName::DefaultGraph)),
        Some(Value::String(iri)) => oxrdf::NamedNode::new(iri.as_str())
            .map(|node| Some(node.into()))
            .map_err(|e| EngineError::invalid(e.to_string())),
        Some(_) => Err(EngineError::invalid("expected a named or default graph")),
        None if format.supports_datasets() => Ok(None),
        None => Err(EngineError::invalid(
            "a triple syntax requires an explicit fromGraph",
        )),
    }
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
/// Whole inputs keep their rebuild and prefix semantics even when JavaScript
/// hands them across in bounded pieces to let the event loop run.
fn load_held(
    ds: &Dataset,
    v: &Value,
    bytes: Vec<u8>,
    opts: WriteOptions,
    progress: &sparkles::task::Progress,
) -> sparkles::Result<(u64, sparkles::commit::Receipt)> {
    let store = ds.store();
    let syntax = syntax(v)?;
    let graph = to_graph(v)?;
    let source = |data: Vec<u8>| {
        load_source(
            sparkles::io::Source::from_bytes(data, syntax, graph.clone()),
            v,
        )
    };
    // The writer permit is held, so no other write of this dataset changes
    // whether it is empty before the plan reads it.
    let compressed = codec(v)? != sparkles::codec::Codec::None;
    let (inserted, r) = if ds.is_empty() && compressed {
        // Compressed bytes are offered as a stream, since only their decoded
        // bytes tell their size. The bytes the plan reads ahead stay in the
        // stream for the parse that follows.
        let stream = load_source(
            sparkles::io::Source::from_reader(std::io::Cursor::new(bytes), syntax, graph.clone()),
            v,
        )?;
        if store.load_rebuilds(std::slice::from_ref(&stream), &opts)? {
            load_rebuild(store, &stream, &opts)?
        } else {
            load_transaction(ds, &stream, opts, progress)?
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
            load_transaction(ds, &source, opts, progress)?
        }
    };
    Ok((inserted, r))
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
        napi::check_status!(
            // SAFETY: `env` and `value` are valid handles of the current call.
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
        napi::check_status!(
            // SAFETY: `env` and `value` are valid handles of the current call, and every
            // out-pointer is a valid local.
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
        napi::check_status!(
            // SAFETY: `buffer` is the backing store handle `napi_get_typedarray_info` gave.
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
        let view = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) };
        Ok(PrivateBytes(view.to_vec()))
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
    deadline: Option<Instant>,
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
            if self.deadline.is_some_and(|d| d <= Instant::now()) {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            if let Some(p) = try_reader() {
                self.permit = Some(p);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
// Only the producer's successful final flush means EOF. Dropping the channel
// without a terminal message must never turn a partial document into success.
type Chunk = sparkles::Result<Option<OutputChunk>>;

pub struct OutputChunk {
    bytes: Vec<u8>,
    /// held until the bytes are copied into the runtime
    _credit: credit::Credit,
}

impl ToNapiValue for OutputChunk {
    unsafe fn to_napi_value(
        env: napi::sys::napi_env,
        val: Self,
    ) -> napi::Result<napi::sys::napi_value> {
        // A runtime-owned copy retires query credit promptly, even if V8 keeps
        // the JS Buffer for many more pulls without running its collector. JavaScript
        // hands its memory to the consumer without a second copy, which it could not do
        // with external memory, since no consumer could transfer that.
        let buffer = BufferSlice::copy_from(&Env::from_raw(env), &val.bytes)
            .map_err(|e| napi::Error::new(e.status, "failed to copy result chunk"))?;
        Ok(buffer.raw())
    }
}

struct Sink {
    sender: mpsc::Sender<Chunk>,
    buffer: Vec<u8>,
    credit: credit::Credit,
    budget: Budget,
    refused: Option<EngineError>,
    reader: Option<ReaderSlot>,
    /// the deadline pause of the query written to this sink, which a wait for JavaScript
    /// to read adds to
    pause: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// the size of the next chunk, which doubles up to `limit` from chunk to chunk, so
    /// that the first bytes of a stream do not wait for a large one
    chunk: usize,
    limit: usize,
}
impl Sink {
    fn new(
        sender: mpsc::Sender<Chunk>,
        reader: Option<ReaderSlot>,
        budget: Budget,
        limit: usize,
    ) -> Self {
        Sink {
            chunk: limit.min(CHUNK),
            limit,
            sender,
            buffer: Vec::new(),
            credit: credit::Credit::Scan,
            budget,
            refused: None,
            reader,
            pause: None,
        }
    }
    /// Allocate the next chunk, whose size the budget admits first.
    fn begin_chunk(&mut self) -> std::io::Result<()> {
        let mut credit = self.budget.reserve(self.chunk);
        if self.chunk > CHUNK && matches!(credit, Err(EngineError::BudgetExceeded(_))) {
            // The larger chunks are an economy that a tight budget does without.
            self.chunk = CHUNK;
            self.limit = CHUNK;
            credit = self.budget.reserve(CHUNK);
        }
        self.credit = credit.map_err(|e| {
            self.refused = Some(e);
            std::io::Error::other("query output allocation refused")
        })?;
        self.buffer = Vec::with_capacity(self.chunk);
        Ok(())
    }
    fn flush_chunk(&mut self) -> std::io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let closed = || std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stream closed");
        let bytes = OutputChunk {
            bytes: std::mem::take(&mut self.buffer),
            _credit: std::mem::replace(&mut self.credit, credit::Credit::Scan),
        };
        let bytes = match self.sender.try_send(Ok(Some(bytes))) {
            Ok(()) => return Ok(()),
            Err(mpsc::error::TrySendError::Closed(_)) => return Err(closed()),
            Err(mpsc::error::TrySendError::Full(bytes)) => bytes,
        };
        // The reader has not caught up. Give the permit back while waiting for it.
        if let Some(reader) = &mut self.reader {
            reader.permit.take();
        }
        let waited = Instant::now();
        self.sender.blocking_send(bytes).map_err(|_| closed())?;
        let elapsed = waited.elapsed();
        if let Some(pause) = &self.pause {
            let ns = elapsed.as_nanos().min(u128::from(u64::MAX)) as u64;
            let _ = pause.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_add(ns))
            });
        }
        if let Some(reader) = &mut self.reader {
            reader.deadline = reader.deadline.map(|d| d.checked_add(elapsed).unwrap_or(d));
            reader.reacquire()?;
        }
        Ok(())
    }
}
impl Write for Sink {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let n = bytes.len();
        while !bytes.is_empty() {
            if self.buffer.capacity() == 0 {
                self.begin_chunk()?;
            }
            let take = bytes.len().min(self.chunk - self.buffer.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == self.chunk {
                self.flush_chunk()?;
                self.chunk = self.chunk.saturating_mul(2).min(self.limit);
            }
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.flush_chunk()
    }
}
// Opening a query determines its form and content type. An unread stream
// holds its snapshot, but takes no reader permit until its first pull.
struct PendingQuery {
    options: Value,
    opened: Instant,
    deadline: Option<Instant>,
    pause: Arc<std::sync::atomic::AtomicU64>,
    write: Box<dyn FnOnce(ReaderPermit, Option<Instant>) + Send>,
}
#[napi]
pub struct NativeByteStream {
    pending: Mutex<Option<PendingQuery>>,
    receiver: Arc<tokio::sync::Mutex<mpsc::Receiver<Chunk>>>,
    content_type: &'static str,
    flag: Arc<AtomicBool>,
}
#[napi]
impl NativeByteStream {
    #[napi(getter)]
    pub fn content_type(&self) -> String {
        self.content_type.to_owned()
    }

    #[napi(ts_return_type = "Promise<Buffer | null>")]
    pub fn next<'env>(
        &self,
        env: &'env Env,
    ) -> napi::Result<PromiseRaw<'env, Option<OutputChunk>>> {
        let receiver = self.receiver.clone();
        let flag = self.flag.clone();
        let pending = self.pending.lock().take();
        env.spawn_future(async move {
            if let Some(query) = pending {
                let deadline = resume_deadline(query.deadline, &query.pause, Some(query.opened));
                let permit = query_permit(&query.options, &flag, deadline).await?;
                napi::bindgen_prelude::spawn_blocking(move || (query.write)(permit, deadline));
            }
            let mut receiver = receiver.lock().await;
            loop {
                if flag.load(Ordering::Relaxed) {
                    receiver.close();
                    while receiver.try_recv().is_ok() {}
                    return Err(err(EngineError::Cancelled));
                }
                if let Ok(value) =
                    tokio::time::timeout(Duration::from_millis(10), receiver.recv()).await
                {
                    return value
                        .ok_or_else(|| internal("stream producer stopped before completion"))?
                        .map_err(err);
                }
            }
        })
    }
    #[napi]
    pub fn close(&self) {
        self.flag.store(true, Ordering::Relaxed);
        self.pending.lock().take();
        if let Ok(mut receiver) = self.receiver.try_lock() {
            receiver.close();
            while receiver.try_recv().is_ok() {}
        }
    }
}
impl Drop for NativeByteStream {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Relaxed);
        if let Ok(mut receiver) = self.receiver.try_lock() {
            receiver.close();
            while receiver.try_recv().is_ok() {}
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
        held: Option<bool>,
    ) -> napi::Result<PromiseRaw<'env, NativeUpload>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        let resources = cancel.resources.clone();
        let (progress, guard, progress_slot) =
            crate::progress::bridge_with_slot(on_progress.as_ref())?;
        env.spawn_future(async move {
            let permit = writer_permit(&shared, &v, &flag, deadline).await?;
            let (sender, receiver) = mpsc::channel(8);
            let (answer, reply) = oneshot::channel();
            // closed when the worker stops, which `NativeUpload::stopped` waits for
            let (stopping, stopped) = tokio::sync::watch::channel(());
            let workerflag = flag.clone();
            std::thread::Builder::new()
                .name("sparkles-node-load".into())
                .spawn(move || {
                    let result = (|| {
                        let opts = write_options_until(&v, workerflag.clone(), deadline)?;
                        progress.report(0.0, "starting load");
                        let mut reader = Chunks {
                            rx: receiver,
                            bytes: std::io::Cursor::new(Vec::new()),
                            flag: workerflag.clone(),
                        };
                        let (inserted, r) = if held == Some(true) {
                            let mut bytes = Vec::new();
                            reader.read_to_end(&mut bytes)?;
                            opts.check()?;
                            load_held(&shared.ds, &v, bytes, opts, &progress)?
                        } else {
                            let source = load_source(
                                sparkles::io::Source::from_reader(
                                    reader,
                                    syntax(&v)?,
                                    to_graph(&v)?,
                                ),
                                &v,
                            )?;
                            load_transaction(&shared.ds, &source, opts, &progress)?
                        };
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
        let deadline = operation_deadline(&v).map_err(err)?;
        let bytes = match input {
            Either::A(text) => text.into_bytes(),
            Either::B(bytes) => bytes.0,
        };
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = writer_permit(&shared, &v, &flag, deadline).await?;
            blocking(move || {
                let opts = write_options_until(&v, flag, deadline)?;
                opts.check()?;
                progress.report(0.0, "starting load");
                let (inserted, r) = load_held(&shared.ds, &v, bytes, opts, &progress)?;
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
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = writer_permit(&shared, &v, &flag, deadline).await?;
            blocking(move || {
                let opts = write_options_until(&v, flag, deadline)?;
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
                    let path_ref = Path::new(&path);
                    let mut source = sparkles::io::Source::from_path(path_ref, graph.clone())?;
                    if let Some(base) = v["baseIri"].as_str() {
                        source.base = Some(base.to_owned());
                    } else if let Some(base) = file_url_from_path(path_ref) {
                        source.base = Some(base);
                    }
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
        let fmt = syntax(&v).map_err(err)?;
        let compression = codec(&v).map_err(err)?;
        use sparkles::jena_formats::JenaFormat;
        if v["textOnly"] == true
            && (compression != sparkles::codec::Codec::None
                || matches!(fmt.jena(), Some(JenaFormat::Thrift | JenaFormat::Protobuf)))
        {
            return Err(invalid("dumpToString requires uncompressed text output"));
        }
        let graph = dump_graph(&v, fmt).map_err(err)?;
        let limit = chunk_limit(&v, DUMP_CHUNK).map_err(err)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        let workerflag = flag.clone();
        let (sender, receiver) = mpsc::channel(2);
        // The dump runs on the runtime's blocking pool, which bounds and reuses threads.
        napi::bindgen_prelude::spawn_blocking(move || {
            let completion = sender.clone();
            let sink = Sink::new(sender, None, Budget::Scan, limit);
            // A cancelled dump stops at its next write, also while a codec absorbs its
            // output or a graph's scan runs with no consumer waiting.
            let result = sparkles_binding_support::export::encode(
                sink,
                compression,
                &|| dump_file::check(&workerflag, deadline),
                |writer| dump_file::serialize(&shared.ds, graph.as_ref(), fmt, writer),
            );
            let _ = completion.blocking_send(result.map(|_| None));
        });
        Ok(NativeByteStream {
            pending: Mutex::new(None),
            content_type: fmt.media_type(),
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
        let deadline = operation_deadline(&v).map_err(err)?;
        let flag = cancel.flag.clone();
        blocking(move || {
            dump_file::run(&shared.ds, Path::new(&path), &v, &flag, deadline).map(|n| n.to_string())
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
        let limit = chunk_limit(&v, CHUNK).map_err(err)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let stream_permit = query_permit(&v, &flag, deadline).await?;
        let mut result = blocking({
            let shared = shared.clone();
            let flag = flag.clone();
            let v = v.clone();
            move || match mode {
                sparkles::sparql::ExecutionMode::Eager => {
                    eager_query(&shared.ds, &text, &v, flag, deadline)
                        .map(|r| StreamResult::Eager(Box::new(r)))
                }
                mode => open_query_cursor(deadline, &shared.ds, &text, &v, flag, mode)
                    .map(StreamResult::Streaming),
            }
        })
        .await?;
        drop(stream_permit);
        let fmt = query_format(&v, result.kind())?;
        let (sender, receiver) = mpsc::channel(2);
        let workerflag = flag.clone();
        let opened = Instant::now();
        let (deadline, pause) = match &result {
            StreamResult::Streaming(execution) => {
                (execution.deadline(), execution.deadline_pause())
            }
            StreamResult::Eager(_) => (deadline, Default::default()),
        };
        let write = Box::new(move |permit, deadline| {
            let slot = ReaderSlot {
                deadline,
                permit: Some(permit),
                flag: workerflag.clone(),
            };
            let completion = sender.clone();
            let result = (|| {
                let mut sink = Sink::new(sender, Some(slot), result.budget(), limit);
                if let StreamResult::Streaming(execution) = &result {
                    sink.pause = Some(execution.deadline_pause());
                }
                let prefixes = if matches!(fmt, results::Format::Rdf(_)) {
                    shared.ds.prefixes().into_iter().collect::<Vec<_>>()
                } else {
                    Vec::new()
                };
                let rows = results::RowCount::new();
                let mut options = results::WriteOptions::new(fmt, &rows);
                options.prefixes = &prefixes;
                let written = results::write(result.source(), options, &mut sink);
                if let Some(error) = sink.refused {
                    return Err(error);
                }
                written?;
                if workerflag.load(Ordering::Relaxed) {
                    return Err(EngineError::Cancelled);
                }
                sink.flush()?;
                Ok(())
            })();
            let result = match result {
                Err(EngineError::Io(e)) if e.kind() == std::io::ErrorKind::TimedOut => {
                    Err(EngineError::Timeout)
                }
                other => other,
            };
            let _ = completion.blocking_send(result.map(|()| None));
        });
        Ok(NativeByteStream {
            pending: Mutex::new(Some(PendingQuery {
                options: v,
                opened,
                deadline,
                pause,
                write,
            })),
            content_type: fmt.media_type(),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
            flag,
        })
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn queued_and_received_chunks_repay_only_when_freed() {
        let ds = Dataset::memory();
        let r = ds.query("SELECT ?x { VALUES ?x { 1 } }").unwrap();
        let before = r.live_memory_bytes();
        let (sender, mut receiver) = mpsc::channel(2);
        let mut sink = Sink::new(sender, None, Budget::Query(r.output_budget()), CHUNK);
        sink.write_all(&vec![1; CHUNK + 1]).unwrap();
        assert_eq!(r.live_memory_bytes(), before + 2 * CHUNK as u64);
        let chunk = receiver.try_recv().unwrap().unwrap().unwrap();
        assert_eq!(chunk.bytes.len(), CHUNK);
        drop(sink);
        assert_eq!(r.live_memory_bytes(), before + CHUNK as u64);
        drop(chunk);
        assert_eq!(r.live_memory_bytes(), before);
    }

    #[test]
    fn chunks_grow_to_their_limit_and_stay_small_under_a_tight_budget() {
        let sizes = |budget: Budget, limit: usize, bytes: usize| {
            let (sender, mut receiver) = mpsc::channel(64);
            let mut sink = Sink::new(sender, None, budget, limit);
            sink.write_all(&vec![1; bytes]).unwrap();
            sink.flush().unwrap();
            drop(sink);
            let mut sizes = Vec::new();
            while let Ok(chunk) = receiver.try_recv() {
                sizes.push(chunk.unwrap().unwrap().bytes.len());
            }
            sizes
        };
        assert_eq!(
            sizes(Budget::Scan, 4 * CHUNK, 12 * CHUNK),
            [CHUNK, 2 * CHUNK, 4 * CHUNK, 4 * CHUNK, CHUNK]
        );
        assert_eq!(sizes(Budget::Scan, 1000, 2500), [1000, 1000, 500]);
        // The queue holds every chunk here. The budget admits the first and refuses one
        // of twice its size.
        let ds = Dataset::memory();
        let options = sparkles::sparql::QueryOptions {
            max_memory_bytes: Some(CHUNK as u64 * 5 / 2),
            ..Default::default()
        };
        let r = ds
            .query_with("SELECT ?x { VALUES ?x { 1 } }", &options)
            .unwrap();
        assert_eq!(
            sizes(Budget::Query(r.output_budget()), 4 * CHUNK, 2 * CHUNK),
            [CHUNK, CHUNK]
        );
    }
}
