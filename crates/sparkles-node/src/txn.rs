use super::*;

/// How long `write` waits on the JavaScript thread for the answer of the transaction's
/// thread before it returns a promise instead. P05 §1 allows a few microseconds there.
pub(crate) const INLINE_WAIT: Duration = Duration::from_micros(10);

/// The answer of a write that the transaction's thread sends back: not there yet, there,
/// or owed to a promise because the caller stopped waiting for it.
enum Handoff<R> {
    Waiting,
    Ready(sparkles::Result<R>),
    Promised(tokio::sync::oneshot::Sender<sparkles::Result<R>>),
}

impl<R> Handoff<R> {
    fn take_ready(&mut self) -> Option<sparkles::Result<R>> {
        match std::mem::replace(self, Handoff::Waiting) {
            Handoff::Ready(r) => Some(r),
            other => {
                *self = other;
                None
            }
        }
    }
}

/// Sends the answer of a write to its `Handoff`. One dropped without an answer, because
/// the transaction ended or the write panicked, answers that the transaction ended.
struct Reply<R>(Option<Arc<Mutex<Handoff<R>>>>);

impl<R> Reply<R> {
    fn send(mut self, r: sparkles::Result<R>) {
        if let Some(handoff) = self.0.take() {
            deliver(&handoff, r);
        }
    }
}

impl<R> Drop for Reply<R> {
    fn drop(&mut self) {
        if let Some(handoff) = self.0.take() {
            deliver(&handoff, Err(EngineError::invalid("transaction ended")));
        }
    }
}

fn deliver<R>(handoff: &Mutex<Handoff<R>>, r: sparkles::Result<R>) {
    let mut state = handoff.lock();
    match std::mem::replace(&mut *state, Handoff::Waiting) {
        Handoff::Promised(send) => {
            let _ = send.send(r);
        }
        _ => *state = Handoff::Ready(r),
    }
}

#[napi]
pub struct NativeTransaction {
    pub(crate) dataset: Weak<Shared>,
    pub(crate) inner: Arc<Mutex<Option<TxnWorker>>>,
    pub(crate) permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    pub(crate) poisoned: Arc<AtomicBool>,
    pub(crate) _cleanup_marker: Arc<()>,
    /// the dataset's term handles, which requests refer to
    pub(crate) handles: Arc<input::Handles>,
    /// the dataset is in memory, so a write never waits for a device
    pub(crate) memory: bool,
    /// the transaction committed, so the ids its terms got stay valid
    pub(crate) committed: Arc<AtomicBool>,
}

impl Drop for NativeTransaction {
    fn drop(&mut self) {
        if !self.committed.load(Ordering::Relaxed) {
            self.handles.invalidate();
        }
    }
}

#[napi]
impl NativeTransaction {
    /// Use the same worker and write-view inference policy as transaction queries.
    #[napi]
    pub async fn algorithm_stats(
        &self,
        request: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        let dataset = self
            .dataset
            .upgrade()
            .ok_or_else(|| invalid("the dataset is closed"))?;
        let flag = cancel.flag.clone();
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    let opts = read_options(&dataset.ds, &v, flag, true, deadline)?;
                    let req = sparkles::sparql::algorun::AlgoRequest::from_json(
                        serde_json::from_str(&request)
                            .map_err(|e| EngineError::invalid(e.to_string()))?,
                    )?;
                    let text = dataset
                        .ds
                        .algorithms()
                        .stats_of(tx.snapshot(), &req, &opts)?;
                    Ok(text.as_str().to_owned())
                })
        })
        .await
    }

    /// Insert (or remove) the quads of a request in the binary form of `input.rs`, and
    /// answer the number that changed.
    ///
    /// The write runs on the transaction's thread. On a dataset in memory, when no other
    /// request is pending there, this thread waits until the write is done, so nothing is
    /// pending when the call returns, as P05 §5.4 asks. That wait has no bound: it spins
    /// for up to `WORKER_SPIN` and then sleeps, and its usual length is not measured yet.
    /// Otherwise it waits up to `INLINE_WAIT` before it returns a promise.
    #[napi(ts_return_type = "number | Promise<number>")]
    pub fn write<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        text: String,
        data: Uint32ArraySlice<'_>,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        self.write_request(env, insert, request)
    }
    #[napi(ts_return_type = "number | Promise<number>")]
    #[allow(clippy::too_many_arguments)]
    pub fn write_handles<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        s: u32,
        p: u32,
        o: u32,
        g: u32,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::quad_handles(&self.handles, [s, p, o, g]).map_err(err)?;
        self.write_request(env, insert, request)
    }
    #[napi]
    pub async fn query(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<NativeResult> {
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let deadline = operation_deadline(&v).map_err(err)?;
        execution(&v, true)?;
        let dataset = self
            .dataset
            .upgrade()
            .ok_or_else(|| invalid("the dataset is closed"))?;
        let flag = cancel.flag.clone();
        let first = first_batch_option(&v);
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    tx.query_with(&text, &read_options(&dataset.ds, &v, flag, true, deadline)?)
                })
                .and_then(|result| NativeResult::query(result).with_first(first))
        })
        .await
    }
    #[napi]
    pub async fn update(
        &self,
        text: String,
        options: String,
        cancel: &Cancellation,
    ) -> napi::Result<String> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let worker = self.inner.clone();
        let v = parse(&options)?;
        let flag = cancel.flag.clone();
        let deadline = operation_deadline(&v).map_err(err)?;
        let result = blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    let r = tx.update_with(&text, &query_options(&v, flag, deadline)?)?;
                    Ok(json!({
                        "inserted": r.inserted.to_string(),
                        "deleted": r.deleted.to_string(),
                    })
                    .to_string())
                })
        })
        .await;
        if result
            .as_ref()
            .is_err_and(|e| !e.reason.contains("SparqlSyntaxError"))
        {
            self.poisoned.store(true, Ordering::Relaxed)
        }
        result
    }
    #[napi]
    pub async fn matched(
        &self,
        pattern: String,
        first_rows: Option<u32>,
        first_bytes: Option<u32>,
    ) -> napi::Result<NativeResult> {
        let worker = self.inner.clone();
        let v = parse(&pattern)?;
        let first = first_batch(first_rows, first_bytes);
        blocking(move || {
            let worker = worker.lock();
            worker
                .as_ref()
                .ok_or_else(|| EngineError::invalid("transaction ended"))?
                .run(move |tx| {
                    NativeResult::scan(sparkles::embed::quads_in(tx.snapshot(), &quad_pattern(&v)?))
                        .with_first(first)
                })
        })
        .await
    }
    /// `matched` for a pattern in the binary form of `input.rs`, which is read before the
    /// call returns.
    #[napi(ts_return_type = "Promise<NativeResult>")]
    pub fn matched_request<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
        first_rows: u32,
        first_bytes: u32,
    ) -> napi::Result<PromiseRaw<'env, NativeResult>> {
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let pattern = request.pattern(0).map_err(err)?;
        let first = first_batch(Some(first_rows), Some(first_bytes));
        let worker = self.inner.clone();
        env.spawn_future(async move {
            blocking(move || {
                let worker = worker.lock();
                worker
                    .as_ref()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?
                    .run(move |tx| {
                        NativeResult::scan(sparkles::embed::quads_in(tx.snapshot(), &pattern))
                            .with_first(first)
                    })
            })
            .await
        })
    }
    /// Remove every quad that `matched` gives for a pattern in the binary form of
    /// `input.rs`, in one request; the number removed, as decimal text. The request is
    /// read before the call returns. Cancelling stops the removal within one batch of the
    /// scan's keys, whether or not those keys match. A failure, a cancellation included, aborts the transaction, as a failed
    /// write does.
    #[napi(ts_return_type = "Promise<string>")]
    pub fn remove_matching<'env>(
        &self,
        env: &'env napi::Env,
        text: String,
        data: Uint32ArraySlice<'_>,
        cancel: &Cancellation,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        if self.poisoned.load(Ordering::Relaxed) {
            return Err(invalid("transaction was aborted by an earlier failure"));
        }
        let request = input::read(&self.handles, &text, &data).map_err(err)?;
        let pattern = request.pattern(0).map_err(err)?;
        let worker = self.inner.clone();
        let poisoned = self.poisoned.clone();
        let flag = cancel.flag.clone();
        env.spawn_future(async move {
            let r = blocking(move || {
                let worker = worker.lock();
                worker
                    .as_ref()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?
                    .run(move |tx| {
                        remove_matching(tx, &pattern, cancelled(&flag)).map(|n| n.to_string())
                    })
            })
            .await;
            if r.is_err() {
                poisoned.store(true, Ordering::Relaxed);
            }
            r
        })
    }
    #[napi]
    pub fn end<'env>(
        &self,
        env: &'env napi::Env,
        commit: bool,
    ) -> napi::Result<PromiseRaw<'env, String>> {
        let permit = self.permit.clone();
        let worker = self.inner.clone();
        let poisoned = self.poisoned.load(Ordering::Relaxed);
        let handles = self.handles.clone();
        let committed = self.committed.clone();
        env.spawn_future(async move {
            let r = blocking(move || {
                let worker = worker
                    .lock()
                    .take()
                    .ok_or_else(|| EngineError::invalid("transaction ended"))?;
                if commit && !poisoned {
                    let r = worker.commit();
                    // a failed commit takes back the terms it added, and their kept ids
                    if r.is_ok() {
                        committed.store(true, Ordering::Relaxed);
                    } else {
                        handles.invalidate();
                    }
                    r.map(|r| receipt(&r).to_string())
                } else {
                    worker.abort();
                    if commit {
                        Err(EngineError::invalid(
                            "transaction was aborted by an earlier failure",
                        ))
                    } else {
                        Ok("null".into())
                    }
                }
            })
            .await;
            permit.lock().take();
            r
        })
    }
}

impl NativeTransaction {
    fn write_request<'env>(
        &self,
        env: &'env napi::Env,
        insert: bool,
        request: input::Request,
    ) -> napi::Result<Either<u32, PromiseRaw<'env, u32>>> {
        let epoch = self.handles.epoch();
        let op = move |tx: &mut sparkles::Transaction<'_>| {
            if insert {
                request.insert(tx, epoch)
            } else {
                request.remove(tx, epoch)
            }
        };
        let poisoned = self.poisoned.clone();
        let settle = move |r: sparkles::Result<u32>| {
            if r.is_err() {
                poisoned.store(true, Ordering::Relaxed)
            }
            r.map_err(err)
        };
        let worker = self.inner.clone();
        let Some(guard) = worker.try_lock() else {
            // another call holds the worker, so wait for it on the pool
            return env
                .spawn_future(async move {
                    let r = tokio::task::spawn_blocking(move || {
                        worker
                            .lock()
                            .as_ref()
                            .ok_or_else(|| EngineError::invalid("transaction ended"))?
                            .run(op)
                    })
                    .await
                    .unwrap_or_else(|e| Err(EngineError::invalid(e.to_string())));
                    settle(r)
                })
                .map(Either::B);
        };
        let Some(w) = guard.as_ref() else {
            return settle(Err(EngineError::invalid("transaction ended"))).map(Either::A);
        };
        let op = if self.memory {
            match w.try_here(op) {
                Ok(r) => return settle(r).map(Either::A),
                Err(op) => op,
            }
        } else {
            op
        };
        // The request goes straight to the transaction's thread. A small write answers
        // within microseconds, so this thread waits for it for a few microseconds and
        // returns the answer itself, which wakes no other thread. A later answer comes
        // through a promise.
        let handoff = Arc::new(Mutex::new(Handoff::Waiting));
        let reply = Reply(Some(handoff.clone()));
        let submitted = w.submit(op, move |r| reply.send(r));
        drop(guard);
        if let Err(e) = submitted {
            return settle(Err(e)).map(Either::A);
        }
        let start = Instant::now();
        let mut round = 0u32;
        loop {
            if let Some(r) = handoff.lock().take_ready() {
                return settle(r).map(Either::A);
            }
            round = round.wrapping_add(1);
            if round.is_multiple_of(64) && start.elapsed() >= INLINE_WAIT {
                break;
            }
            std::hint::spin_loop();
        }
        let (send, answer) = tokio::sync::oneshot::channel();
        {
            let mut state = handoff.lock();
            if let Some(r) = state.take_ready() {
                return settle(r).map(Either::A);
            }
            *state = Handoff::Promised(send);
        }
        env.spawn_future(async move {
            settle(
                answer
                    .await
                    .unwrap_or_else(|_| Err(EngineError::invalid("transaction ended"))),
            )
        })
        .map(Either::B)
    }
}
