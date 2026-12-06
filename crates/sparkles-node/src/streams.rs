use super::*;
use napi::{
    Env,
    bindgen_prelude::{Buffer, PromiseRaw, Uint8ArraySlice},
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
struct Chunks {
    rx: mpsc::Receiver<Vec<u8>>,
    bytes: std::io::Cursor<Vec<u8>>,
    flag: Arc<AtomicBool>,
}
impl Read for Chunks {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.flag.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "cancelled",
            ));
        }
        loop {
            let n = self.bytes.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.blocking_recv() {
                Some(bytes) => self.bytes = std::io::Cursor::new(bytes),
                None => return Ok(0),
            }
        }
    }
}
#[napi]
pub struct NativeUpload {
    sender: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    answer: Arc<tokio::sync::Mutex<Option<oneshot::Receiver<sparkles::Result<String>>>>>,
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
            let workerflag = flag.clone();
            std::thread::Builder::new()
                .name("sparkles-node-load".into())
                .spawn(move || {
                    let _permit = permit;
                    let result = (|| {
                        let opts = write_options(&v, workerflag.clone())?;
                        let syntax = syntax(&v)?;
                        progress.report(0.0, "starting load");
                        let reader = Chunks {
                            rx: receiver,
                            bytes: std::io::Cursor::new(Vec::new()),
                            flag: workerflag.clone(),
                        };
                        let reader = codec(&v)?.reader(reader, None)?;
                        let base = v["baseIri"].as_str().map(str::to_owned);
                        let lenient = v["lenient"].as_bool() == Some(true);
                        let graph = v["toGraph"]
                            .as_str()
                            .map(oxrdf::NamedNode::new)
                            .transpose()
                            .map_err(|e| EngineError::invalid(e.to_string()))?;
                        let p = progress.clone();
                        let (inserted, r) =
                            shared
                                .ds
                                .transaction_receipt_with(opts.clone(), move |tx| {
                                    let mut inserted = 0u64;
                                    let mut seen = 0u64;
                                    read_quads(
                                        syntax,
                                        reader,
                                        base.as_deref(),
                                        lenient,
                                        |mut q| {
                                            opts.check()?;
                                            if q.graph_name.is_default_graph()
                                                && let Some(g) = &graph
                                            {
                                                q.graph_name = g.clone().into();
                                            }
                                            inserted += tx.insert(q.as_ref())? as u64;
                                            seen += 1;
                                            if seen.is_multiple_of(4096) {
                                                // Monotonic bounded asymptote during unbounded stream reads
                                                let f = 0.9
                                                    * (1.0
                                                        - 1.0 / (1.0 + (seen as f32) / 50_000.0));
                                                p.report(
                                                    f.max(0.05),
                                                    &format!("loaded {seen} quads"),
                                                );
                                            }
                                            Ok(())
                                        },
                                    )?;
                                    p.report(0.95, "committing");
                                    Ok(inserted)
                                })?;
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
                    let _ = answer.send(result);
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
                flag,
                progress_slot,
                _cleanup_marker: marker,
            })
        })
    }
    /// Load RDF text or bytes that JavaScript holds whole, as one source, through the
    /// store's loader as `load_paths` loads files, so that a large input can take the
    /// bulk path. The input is copied before the call returns.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn load_buffer<'env>(
        &self,
        env: &'env Env,
        input: Either<String, Uint8ArraySlice<'_>>,
        options: String,
        cancel: &Cancellation,
        on_progress: Option<Function<'env, FnArgs<(f64, String)>, ()>>,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let shared = self.get(true)?;
        let v = parse(&options)?;
        let bytes = match input {
            Either::A(text) => text.into_bytes(),
            Either::B(bytes) => bytes.to_vec(),
        };
        let flag = cancel.flag.clone();
        crate::progress::spawn(env, on_progress, move |progress| async move {
            let _permit = permit(shared.writers.clone(), &v, &flag).await?;
            blocking(move || {
                let opts = write_options(&v, flag)?;
                opts.check()?;
                progress.report(0.0, "starting load");
                let graph = v["toGraph"]
                    .as_str()
                    .map(oxrdf::NamedNode::new)
                    .transpose()
                    .map_err(|e| EngineError::invalid(e.to_string()))?;
                let mut source = sparkles::io::Source::from_bytes(bytes, syntax(&v)?, graph);
                source.compression = Some(codec(&v)?);
                source.base = v["baseIri"].as_str().map(str::to_owned);
                source.lenient = v["lenient"].as_bool() == Some(true);
                source.name = "<input>".into();
                let r = shared.ds.store().load_with(
                    std::slice::from_ref(&source),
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
