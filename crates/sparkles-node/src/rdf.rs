//! Standalone RDF streams. Workers own Rust values only; bounded channels apply
//! backpressure in both directions, including while JavaScript is not polling.
use super::*;
use napi::bindgen_prelude::{Buffer, PromiseRaw};
use oxrdfio::{RdfParser, RdfSerializer};
use std::io::{Read, Write};
use tokio::sync::mpsc;

const CHUNK: usize = 64 << 10;
const MAX_ROW: usize = 16 << 20;

// Poll Tokio channels on the dedicated RDF thread without borrowing the
// N-API runtime during environment shutdown. A permit sent before park
// is remembered, and a timeout only checks flag-only cancellation.
struct WorkerWake(std::thread::Thread);
impl std::task::Wake for WorkerWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}
thread_local! {
    static WORKER_WAKE: std::task::Waker = Arc::new(WorkerWake(std::thread::current())).into();
}

#[derive(Clone)]
struct Control {
    flag: Arc<AtomicBool>,
    deadline: Option<Instant>,
}
impl Control {
    fn new(v: &Value, cancel: &Cancellation) -> sparkles::Result<Self> {
        let deadline = match v.get("timeout") {
            None | Some(Value::Null) => None,
            Some(ms) => Some(
                Instant::now()
                    .checked_add(Duration::from_millis(
                        ms.as_u64().filter(|m| *m > 0).ok_or_else(|| {
                            EngineError::invalid("timeout must be a positive integer")
                        })?,
                    ))
                    .ok_or_else(|| EngineError::invalid("timeout is too large"))?,
            ),
        };
        let control = Self {
            flag: cancel.flag.clone(),
            deadline,
        };
        control.check()?;
        Ok(control)
    }
    fn check(&self) -> sparkles::Result<()> {
        if self.flag.load(Ordering::Relaxed) {
            return Err(EngineError::Cancelled);
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            return Err(EngineError::Timeout);
        }
        Ok(())
    }
    // These calls run only on the RDF worker threads. A channel transition
    // wakes the worker immediately. The timer covers flag-only cancellation
    // (including environment cleanup) while the other end is stalled.
    fn wait<T>(&self, request: impl std::future::Future<Output = T>) -> sparkles::Result<T> {
        WORKER_WAKE.with(|wake| {
            let mut cx = std::task::Context::from_waker(wake);
            let mut request = std::pin::pin!(request);
            loop {
                self.check()?;
                if let std::task::Poll::Ready(result) = request.as_mut().poll(&mut cx) {
                    return Ok(result);
                }
                std::thread::park_timeout(Duration::from_millis(5));
            }
        })
    }

    fn send<T>(&self, tx: &mpsc::Sender<T>, value: T) -> sparkles::Result<()> {
        self.check()?;
        match tx.try_send(value) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(value)) => self
                .wait(tx.send(value))?
                .map_err(|_| EngineError::Cancelled),
            Err(_) => Err(EngineError::Cancelled),
        }
    }
    fn recv<T>(&self, rx: &mut mpsc::Receiver<T>) -> sparkles::Result<Option<T>> {
        self.check()?;
        match rx.try_recv() {
            Ok(value) => Ok(Some(value)),
            Err(mpsc::error::TryRecvError::Disconnected) => Ok(None),
            Err(mpsc::error::TryRecvError::Empty) => self.wait(rx.recv()),
        }
    }
}
fn io_error(e: EngineError) -> std::io::Error {
    std::io::Error::other(e.to_string())
}
const ROWS: usize = 256;

// The reader and the callback run on the same worker. Flush before a
// potentially blocking read, at EOF and before reporting a syntax error.
struct Parsed {
    tx: mpsc::Sender<sparkles::Result<Vec<String>>>,
    rows: Vec<String>,
    bytes: usize,
}
impl Parsed {
    fn flush(&mut self, ctl: &Control) -> sparkles::Result<()> {
        if self.rows.is_empty() {
            return Ok(());
        }
        self.bytes = 0;
        ctl.send(&self.tx, Ok(std::mem::take(&mut self.rows)))
    }
    fn append(&mut self, ctl: &Control, row: String) -> sparkles::Result<()> {
        if self.bytes + row.len() > CHUNK {
            self.flush(ctl)?;
        }
        self.bytes += row.len();
        self.rows.push(row);
        if self.bytes >= CHUNK || self.rows.len() == ROWS {
            self.flush(ctl)?;
        }
        Ok(())
    }
}

struct Input {
    parsed: Arc<Mutex<Parsed>>,
    rx: mpsc::Receiver<Vec<u8>>,
    bytes: std::io::Cursor<Vec<u8>>,
    control: Control,
}
impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        self.control.check().map_err(io_error)?;
        loop {
            let n = self.bytes.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            self.parsed.lock().flush(&self.control).map_err(io_error)?;
            match self.control.recv(&mut self.rx).map_err(io_error)? {
                Some(bytes) => self.bytes = std::io::Cursor::new(bytes),
                None => return Ok(0),
            }
        }
    }
}
struct Output {
    tx: mpsc::Sender<sparkles::Result<Vec<u8>>>,
    control: Control,
    buffer: Arc<Mutex<Vec<u8>>>,
}
impl Output {
    fn flush_buffer(&self) -> std::io::Result<()> {
        let bytes = {
            let mut buffer = self.buffer.lock();
            if buffer.is_empty() {
                return Ok(());
            }
            std::mem::replace(&mut *buffer, Vec::with_capacity(CHUNK))
        };
        self.control.send(&self.tx, Ok(bytes)).map_err(io_error)
    }
}
impl Write for Output {
    fn write(&mut self, mut bytes: &[u8]) -> std::io::Result<usize> {
        let total = bytes.len();
        while !bytes.is_empty() {
            let full = {
                let mut buffer = self.buffer.lock();
                let take = bytes.len().min(CHUNK - buffer.len());
                buffer.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                buffer.len() == CHUNK
            };
            if full {
                self.flush_buffer()?;
            }
        }
        Ok(total)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.control.check().map_err(io_error)?;
        self.flush_buffer()
    }
}
async fn push<T: Send>(
    sender: &Mutex<Option<mpsc::Sender<T>>>,
    value: T,
    ctl: &Control,
) -> napi::Result<()> {
    ctl.check().map_err(err)?;
    let sender = sender
        .lock()
        .clone()
        .ok_or_else(|| invalid("RDF input ended"))?;
    let request = sender.send(value);
    tokio::pin!(request);
    loop {
        ctl.check().map_err(err)?;
        tokio::select! {
            result = &mut request => return result.map_err(|_| invalid("RDF worker ended")),
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }
}
async fn next<T>(
    receiver: &tokio::sync::Mutex<mpsc::Receiver<sparkles::Result<T>>>,
    ctl: &Control,
) -> napi::Result<Option<T>> {
    let mut receiver = receiver.lock().await;
    loop {
        if let Err(e) = ctl.check() {
            receiver.close();
            return Err(err(e));
        }
        if let Ok(value) = tokio::time::timeout(Duration::from_millis(5), receiver.recv()).await {
            // A worker reaching its deadline drops the output channel; that EOF
            // must retain the timeout rather than look like successful completion.
            ctl.check().map_err(err)?;
            return value.transpose().map_err(err);
        }
    }
}

#[napi]
pub struct NativeRdfParser {
    sender: Arc<Mutex<Option<mpsc::Sender<Vec<u8>>>>>,
    receiver: Arc<tokio::sync::Mutex<mpsc::Receiver<sparkles::Result<Vec<String>>>>>,
    control: Control,
}
#[napi]
impl NativeRdfParser {
    #[napi(constructor)]
    pub fn new(options: String, cancel: &Cancellation) -> napi::Result<Self> {
        let v = parse(&options)?;
        let control = Control::new(&v, cancel).map_err(err)?;
        let fmt = streams::syntax(&v).map_err(err)?;
        let codec = streams::codec(&v).map_err(err)?;
        let base = v["baseIri"].as_str().map(str::to_owned);
        if let Some(base) = &base {
            oxrdf::NamedNode::new(base).map_err(|e| invalid(e.to_string()))?;
            // a base that the parser would refuse fails here, before the worker starts
            if let Some(f) = fmt.rdf() {
                let _ = RdfParser::from_format(f)
                    .with_base_iri(base)
                    .map_err(|e| invalid(e.to_string()))?;
            }
        }
        let lenient = v["lenient"].as_bool() == Some(true);
        let (sender, rx) = mpsc::channel(2);
        let (tx, receiver) = mpsc::channel(2);
        let ctl = control.clone();
        std::thread::Builder::new()
            .name("sparkles-node-rdf-parse".into())
            .spawn(move || {
                let parsed = Arc::new(Mutex::new(Parsed {
                    tx: tx.clone(),
                    rows: vec![],
                    bytes: 0,
                }));
                let result = (|| {
                    let input = Input {
                        parsed: parsed.clone(),
                        rx,
                        bytes: std::io::Cursor::new(Vec::new()),
                        control: ctl.clone(),
                    };
                    let reader = codec.reader(input, None)?;
                    // Send each bounded batch immediately: a consumer can observe a
                    // quad before an upstream producer finishes its next chunk.
                    streams::read_quads(fmt, reader, base.as_deref(), lenient, |quad| {
                        ctl.check()?;
                        let row = terms::encode_quad(&quad).to_string();
                        if row.len() > MAX_ROW {
                            return Err(EngineError::invalid(
                                "RDF quad exceeds 16 MiB transfer limit",
                            ));
                        }
                        parsed.lock().append(&ctl, row)
                    })
                })();
                if parsed.lock().flush(&ctl).is_err() {
                    return;
                }
                if let Err(e) = result {
                    let _ = ctl.send(&tx, Err(ctl.check().err().unwrap_or(e)));
                }
            })
            .map_err(|e| err(e.into()))?;
        Ok(Self {
            sender: Arc::new(Mutex::new(Some(sender))),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
            control,
        })
    }
    #[napi]
    pub fn push<'env>(
        &self,
        env: &'env napi::Env,
        bytes: Buffer,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        if bytes.len() > CHUNK {
            return Err(invalid("RDF input chunk exceeds 64 KiB"));
        }
        let bytes = bytes.to_vec();
        let sender = self.sender.clone();
        let control = self.control.clone();
        env.spawn_future(async move { push(&sender, bytes, &control).await })
    }
    #[napi]
    pub fn end(&self) {
        self.sender.lock().take();
    }
    #[napi]
    pub fn next_quads<'env>(
        &self,
        env: &'env napi::Env,
    ) -> napi::Result<PromiseRaw<'env, Option<Vec<String>>>> {
        let receiver = self.receiver.clone();
        let control = self.control.clone();
        env.spawn_future(async move { next(&receiver, &control).await })
    }
    #[napi]
    pub fn close(&self) {
        self.control.flag.store(true, Ordering::Relaxed);
        self.sender.lock().take();
    }
}
impl Drop for NativeRdfParser {
    fn drop(&mut self) {
        self.close();
    }
}

#[napi]
pub struct NativeRdfSerializer {
    sender: Arc<Mutex<Option<mpsc::Sender<Vec<oxrdf::Quad>>>>>,
    receiver: Arc<tokio::sync::Mutex<mpsc::Receiver<sparkles::Result<Vec<u8>>>>>,
    control: Control,
}
#[napi]
impl NativeRdfSerializer {
    #[napi(constructor)]
    pub fn new(options: String, cancel: &Cancellation) -> napi::Result<Self> {
        let v = parse(&options)?;
        let control = Control::new(&v, cancel).map_err(err)?;
        let fmt = streams::syntax(&v).map_err(err)?;
        if fmt == sparkles::io::RdfSyntax::OwlFunctional {
            return Err(invalid(
                "the OWL functional-style syntax is read, not written",
            ));
        }
        let codec = streams::codec(&v).map_err(err)?;
        let (sender, mut rx) = mpsc::channel::<Vec<oxrdf::Quad>>(2);
        let (tx, receiver) = mpsc::channel(2);
        let ctl = control.clone();
        std::thread::Builder::new()
            .name("sparkles-node-rdf-serialize".into())
            .spawn(move || {
                let result = (|| {
                    let sink = Output {
                        tx: tx.clone(),
                        control: ctl.clone(),
                        buffer: Arc::new(Mutex::new(Vec::with_capacity(CHUNK))),
                    };
                    let writer = codec.writer(
                        Output {
                            tx: tx.clone(),
                            control: ctl.clone(),
                            buffer: sink.buffer.clone(),
                        },
                        None,
                        1,
                    )?;
                    let writer = match fmt {
                        sparkles::io::RdfSyntax::Rdf(f) => {
                            let mut writer = RdfSerializer::from_format(f).for_writer(writer);
                            while let Some(batch) = ctl.recv(&mut rx)? {
                                for quad in batch {
                                    ctl.check()?;
                                    writer.serialize_quad(&quad)?;
                                }
                                // Coalesce the serializer's small per-term writes, while
                                // still making a completed quad available before EOF.
                                sink.flush_buffer()?;
                            }
                            writer.finish()?
                        }
                        sparkles::io::RdfSyntax::OwlFunctional => {
                            return Err(EngineError::Unsupported(
                                "the OWL functional-style syntax is read, not written".into(),
                            ));
                        }
                        sparkles::io::RdfSyntax::Jena(j) => {
                            let mut writer = sparkles::jena_formats::RdfWriter::new(j, writer);
                            while let Some(batch) = ctl.recv(&mut rx)? {
                                for quad in batch {
                                    ctl.check()?;
                                    writer.quad(&quad)?;
                                }
                                sink.flush_buffer()?;
                            }
                            writer.finish()?
                        }
                    };
                    writer.finish()?;
                    sink.flush_buffer()?;
                    Ok(())
                })();
                if let Err(e) = result {
                    let _ = ctl.send(&tx, Err(ctl.check().err().unwrap_or(e)));
                }
            })
            .map_err(|e| err(e.into()))?;
        Ok(Self {
            sender: Arc::new(Mutex::new(Some(sender))),
            receiver: Arc::new(tokio::sync::Mutex::new(receiver)),
            control,
        })
    }
    #[napi]
    pub fn push<'env>(
        &self,
        env: &'env napi::Env,
        rows: Vec<String>,
    ) -> napi::Result<PromiseRaw<'env, ()>> {
        if rows.len() > ROWS
            || (rows.len() > 1 && rows.iter().map(String::len).sum::<usize>() > CHUNK)
        {
            return Err(invalid("RDF batch exceeds transfer limit"));
        }
        let quad = rows
            .iter()
            .map(|row| {
                if row.len() > MAX_ROW {
                    return Err(invalid("RDF quad exceeds 16 MiB transfer limit"));
                }
                terms::quad(&parse(row)?).map_err(err)
            })
            .collect::<napi::Result<Vec<_>>>()?;
        let sender = self.sender.clone();
        let control = self.control.clone();
        env.spawn_future(async move { push(&sender, quad, &control).await })
    }
    #[napi]
    pub fn end(&self) {
        self.sender.lock().take();
    }
    #[napi]
    pub fn next_bytes<'env>(
        &self,
        env: &'env napi::Env,
    ) -> napi::Result<PromiseRaw<'env, Option<Buffer>>> {
        let receiver = self.receiver.clone();
        let control = self.control.clone();
        env.spawn_future(
            async move { next(&receiver, &control).await.map(|v| v.map(Buffer::from)) },
        )
    }
    #[napi]
    pub fn close(&self) {
        self.control.flag.store(true, Ordering::Relaxed);
        self.sender.lock().take();
    }
}
impl Drop for NativeRdfSerializer {
    fn drop(&mut self) {
        self.close();
    }
}
