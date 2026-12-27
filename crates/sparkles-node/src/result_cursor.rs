use super::*;

pub(crate) type SavedJson = Box<dyn Fn() -> String + Send + Sync>;

pub(crate) fn save_plan(
    plan: &sparkles::sparql::CursorPlan,
    serialize: impl FnOnce() -> sparkles::Result<String>,
) -> sparkles::Result<SavedJson> {
    fn small(p: &sparkles::sparql::CursorPlan, left: &mut usize) -> bool {
        if *left == 0
            || !p.operator.children.is_empty()
            || p.operator.prepared_diagnostics.is_some()
        {
            return false;
        }
        *left -= 1;
        p.children.iter().all(|child| small(child, left))
    }
    if small(plan, &mut 16) {
        let owned = plan.clone();
        Ok(Box::new(move || {
            serde_json::to_string(&owned).expect("serializable plan")
        }))
    } else {
        let json = serialize()?;
        Ok(Box::new(move || json.clone()))
    }
}

fn cursor_stats_json(stats: &sparkles::sparql::CursorStats, plan: &str, sent: usize) -> String {
    format!(
        "{{\"stats\":{},\"plan\":{plan},\"sentRows\":{sent}}}",
        serde_json::to_string(stats).unwrap(),
    )
}

/// A wire failure can follow a successful final engine batch. Record the
/// binding's failure even if the engine already considers the cursor complete.
pub(crate) fn close_cursor_for_wire_error(
    lock: &mut Option<Cursor>,
    statistics: &Mutex<Option<SavedJson>>,
    error: &EngineError,
) {
    let Some(mut cursor) = lock.take() else {
        return;
    };
    let (mut stats, plan) = match &mut cursor.rows {
        Rows::Streaming(state) => {
            state.cursor.close();
            (state.cursor.stats(), state.cursor.plan_json())
        }
        Rows::Graph(state) => {
            state.cursor.close();
            (state.cursor.stats(), state.cursor.plan_json())
        }
        _ => return,
    };
    stats.status = sparkles::sparql::CursorStatus::Failed;
    stats.error = Some(error.to_string());
    let json = cursor_stats_json(&stats, plan.as_deref().unwrap_or("null"), cursor.pos);
    *statistics.lock() = Some(Box::new(move || json.clone()));
}

/// One batch of a result in the binary form of `wire`, or `None` once it is drained.
/// The batch holds each distinct term once, and each row is a list of indexes into those
/// terms (0 for unbound). A quad is a row of four cells, subject, predicate, object and
/// graph, so a term that many quads share is sent and decoded once per batch.
/// A batch that drains a materialized result or a scan says it is done, and the rows
/// are freed in the same call, so that JavaScript neither asks for another batch nor has
/// anything to close.
pub(crate) fn pull(
    cursor: &Mutex<Option<Cursor>>,
    statistics: &Mutex<Option<SavedJson>>,
    cancel: &Option<Arc<AtomicBool>>,
    close_requested: &AtomicBool,
    max_rows: u32,
    max_bytes: u32,
) -> sparkles::Result<Option<WireBatch>> {
    let mut lock = cursor.lock();
    let result = encode_batch(
        &mut lock,
        statistics,
        cancel,
        close_requested,
        max_rows,
        max_bytes,
    );
    // A refused batch can have advanced the engine cursor. Never resume it
    // past rows the caller did not receive. Explicit close finalizes cancellation.
    if let Err(error) = &result
        && !matches!(error, EngineError::Cancelled)
    {
        close_cursor_for_wire_error(&mut lock, statistics, error);
    }
    result
}

pub(crate) fn encode_batch(
    lock: &mut Option<Cursor>,
    statistics: &Mutex<Option<SavedJson>>,
    cancel: &Option<Arc<AtomicBool>>,
    close_requested: &AtomicBool,
    max_rows: u32,
    max_bytes: u32,
) -> sparkles::Result<Option<WireBatch>> {
    let Some(c) = lock.as_mut() else {
        return Ok(None);
    };
    let max_rows = max_rows.clamp(1, 65536) as usize;
    let previous = match &mut c.rows {
        Rows::Streaming(state) => state.dictionary.take(),
        _ => None,
    };
    let mut table = match previous {
        Some(table) => table,
        None => TermTable::new(c.rows.budget())?,
    };
    let mut cells: Vec<u32> = Vec::new();
    let mut rows = 0usize;
    let mut width = 0usize;
    let mut drained = false;
    let max_bytes = max_bytes.clamp(1, 16 << 20) as usize;
    let mut mark = table.mark();
    let mut scanned = None;
    let mut above = RowAbove::default();
    loop {
        // A row is indivisible. Allow one oversized row for progress, otherwise
        // retry the last row against a fresh dictionary on the next pull.
        let bytes = table.bytes(cells.len());
        if rows > 1 && bytes > max_bytes {
            table.trim_last(mark);
            cells.truncate(cells.len() - width);
            rows -= 1;
            match &mut c.rows {
                Rows::Scan(_, pending) => *pending = scanned,
                Rows::Streaming(state) => state.row -= 1,
                Rows::Graph(state) => state.row -= 1,
                _ => {} // eager reads use c.pos + rows
            }
            break;
        }
        if rows == max_rows || (rows != 0 && bytes >= max_bytes) {
            break;
        }
        mark = table.mark();
        if cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(EngineError::Cancelled);
        }
        if let Rows::Scan(scan, pending) = &mut c.rows {
            // a scan's quads are decoded id by id, each distinct id once per batch
            scanned = pending
                .take()
                .map(Ok)
                .or_else(|| scan.next_ids())
                .transpose()?;
            let Some(q) = scanned else {
                drained = true;
                break;
            };
            if let Some(ids) = table.quad_ids(scan.snapshot(), q)? {
                cells.extend_from_slice(&ids);
                width = 4;
                rows += 1;
            }
            continue;
        }
        if let Rows::Streaming(state) = &mut c.rows {
            if state
                .batch
                .as_ref()
                .is_none_or(|batch| state.row == batch.len())
            {
                state.batch = None;
                state.row = 0;
                state.batch = cursor_batch(
                    state.cursor.next_batch(),
                    &mut state.closed_by_cancel,
                    close_requested,
                    cancel,
                )?;
                table.next_query_batch();
                above.clear();
            }
            let Some(batch) = &state.batch else {
                drained = true;
                break;
            };
            // Keep the source owner through encoding. The wire dictionary
            // reserves its own storage before copying any bytes.
            width = batch.width();
            table.reserve_row(&mut cells, width)?;
            for (column, last) in table.above(&mut above, width)?.iter_mut().enumerate() {
                cells.push(match batch.key(state.row, column)? {
                    Some(key) => table.repeated(last, key, || batch.term(state.row, column))?,
                    None => 0,
                });
            }
            state.row += 1;
            rows += 1;
            continue;
        }
        // An eager SELECT result is a table of ids: each distinct id of a wire batch is
        // decoded once, under the result's memory budget, and every other cell of it is
        // the entry the table already has.
        let eager_select = match &c.rows {
            Rows::Query(r) if r.kind == QueryKind::Select => Some(&**r),
            Rows::Collected(r) if r.result().kind == QueryKind::Select => Some(r.result()),
            _ => None,
        };
        if let Some(r) = eager_select {
            let view = r.table();
            let pos = c.pos + rows;
            if pos >= view.len() {
                drained = true;
                break;
            }
            // The query's controls, such as its deadline, are checked when the pull
            // starts and every few rows after, as reading each row checked them, since a
            // row whose cells are unbound or already sent decodes nothing.
            if rows.is_multiple_of(EAGER_CHECK) {
                r.output_budget().check()?;
            }
            width = view.width();
            table.reserve_row(&mut cells, width)?;
            for (column, last) in table.above(&mut above, width)?.iter_mut().enumerate() {
                let id = view.get(pos, column)?;
                cells.push(if id.is_undef() {
                    0
                } else {
                    table.repeated(last, id.0, || r.term(id))?
                });
            }
            rows += 1;
            continue;
        }
        let row = match &mut c.rows {
            Rows::Streaming(_) => unreachable!("streamed rows are read above"),
            Rows::Graph(state) => {
                if state.batch.as_ref().is_none_or(|b| state.row == b.len()) {
                    state.batch = None;
                    state.row = 0;
                    state.batch = cursor_batch(
                        state.cursor.next_batch(),
                        &mut state.closed_by_cancel,
                        close_requested,
                        cancel,
                    )?;
                }
                state.batch.as_ref().map(|batch| {
                    let row = batch.quads()[state.row].as_ref();
                    state.row += 1;
                    row
                })
            }
            Rows::Ask(result) => {
                debug_assert_eq!(result.result().kind, QueryKind::Ask);
                None
            }
            Rows::Scan(..) => unreachable!("scans are read above"),
            Rows::Query(r) => graph_row(r, c.pos + rows),
            Rows::Collected(r) => graph_row(r.result(), c.pos + rows),
        };
        let Some(row) = row else {
            drained = true;
            break;
        };
        width = 4;
        table.reserve_row(&mut cells, width)?;
        let graph = match row.graph_name {
            oxrdf::GraphNameRef::DefaultGraph => None,
            oxrdf::GraphNameRef::NamedNode(n) => Some(n.into()),
            oxrdf::GraphNameRef::BlankNode(n) => Some(n.into()),
        };
        for cell in [
            Some(row.subject.into()),
            Some(row.predicate.into()),
            Some(row.object),
            graph,
        ] {
            cells.push(table.cell(cell)?);
        }
        rows += 1;
    }
    if rows == 0 {
        match &c.rows {
            Rows::Streaming(state) => *statistics.lock() = Some(state.save_stats(c.pos, false)?),
            Rows::Graph(state) => *statistics.lock() = Some(state.save_stats(c.pos, false)?),
            _ => {}
        }
        lock.take();
        return Ok(None);
    }
    // Commit `c.pos` only once the batch is complete and ready to publish, so a cancelled
    // or failed in-flight pull never overcounts `sentRows`.
    // Materialized results and scans know they are drained once a row is missing. A
    // materialized result also knows it when the last row has been sent.
    if !drained {
        drained = match &c.rows {
            Rows::Query(r) => c.pos + rows >= query_result_len(r),
            Rows::Collected(r) => c.pos + rows >= query_result_len(r.result()),
            _ => false,
        };
    }
    let retain = match &mut c.rows {
        Rows::Streaming(state) if state.continued && !drained => Some(&mut state.dictionary),
        _ => None,
    };
    // its memory goes back to the budget before the published words ask for theirs
    drop(above);
    let batch = table.publish(cells, rows, width, drained, retain)?;
    if drained {
        match &c.rows {
            Rows::Streaming(state) => {
                *statistics.lock() = Some(state.save_stats(c.pos + rows, false)?)
            }
            Rows::Graph(state) => *statistics.lock() = Some(state.save_stats(c.pos + rows, false)?),
            _ => {}
        }
        lock.take();
    } else {
        c.pos += rows;
        // stamped once the batch is built, which is the query's own time
        c.returned = Some(Instant::now());
    }
    Ok(Some(batch))
}

// Only a typed cancellation observed during an explicit close is a clean stop. A
// failure already recorded by an earlier pull must remain a failure after close.
fn cursor_batch<T>(
    result: sparkles::Result<T>,
    closed_by_cancel: &mut bool,
    close_requested: &AtomicBool,
    cancel: &Option<Arc<AtomicBool>>,
) -> sparkles::Result<T> {
    if matches!(&result, Err(EngineError::Cancelled))
        // Acquire the close request published before close sets the shared token.
        && cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
        && close_requested.load(Ordering::Acquire)
    {
        *closed_by_cancel = true;
    }
    result
}

pub(crate) struct SelectCursor {
    pub(crate) continued: bool,
    pub(crate) dictionary: Option<TermTable>,
    pub(crate) cursor: sparkles::sparql::QueryCursor,
    pub(crate) batch: Option<sparkles::sparql::QueryBatch>,
    pub(crate) row: usize,
    pub(crate) closed_by_cancel: bool,
}
impl SelectCursor {
    pub(crate) fn save_stats(&self, sent: usize, closing: bool) -> sparkles::Result<SavedJson> {
        let mut stats = self.cursor.stats();
        if self.closed_by_cancel && stats.status == sparkles::sparql::CursorStatus::Failed {
            stats.status = sparkles::sparql::CursorStatus::Stopped;
            stats.error = None;
        }
        if (self.batch.as_ref().is_some_and(|b| self.row < b.len())
            || (sent as u64) < stats.emitted_rows)
            && stats.status == sparkles::sparql::CursorStatus::Complete
        {
            stats.status = if closing {
                sparkles::sparql::CursorStatus::Stopped
            } else {
                sparkles::sparql::CursorStatus::Open
            };
        }
        let plan = save_plan(self.cursor.plan(), || self.cursor.plan_json())?;
        Ok(Box::new(move || cursor_stats_json(&stats, &plan(), sent)))
    }
}
pub(crate) struct GraphStream {
    cursor: sparkles::sparql::GraphCursor,
    batch: Option<sparkles::sparql::GraphBatch>,
    row: usize,
    closed_by_cancel: bool,
}
impl GraphStream {
    fn save_stats(&self, sent: usize, closing: bool) -> sparkles::Result<SavedJson> {
        let mut stats = self.cursor.stats();
        if self.closed_by_cancel && stats.status == sparkles::sparql::CursorStatus::Failed {
            stats.status = sparkles::sparql::CursorStatus::Stopped;
            stats.error = None;
        }
        if (self.batch.as_ref().is_some_and(|b| self.row < b.len())
            || (sent as u64) < stats.emitted_rows)
            && stats.status == sparkles::sparql::CursorStatus::Complete
        {
            stats.status = if closing {
                sparkles::sparql::CursorStatus::Stopped
            } else {
                sparkles::sparql::CursorStatus::Open
            };
        }
        let plan = save_plan(self.cursor.plan(), || self.cursor.plan_json())?;
        Ok(Box::new(move || cursor_stats_json(&stats, &plan(), sent)))
    }
}
pub(crate) enum Rows {
    Streaming(Box<SelectCursor>),
    Graph(Box<GraphStream>),
    Ask(Box<sparkles::sparql::AskResult>),
    Query(Box<QueryResult>),
    Collected(Box<sparkles::sparql::MaterializedResult>),
    Scan(Box<sparkles::QuadIter>, Option<[sparkles::id::Id; 4]>),
}
impl Rows {
    fn budget(&self) -> Budget {
        match self {
            Self::Streaming(state) => Budget::Query(state.cursor.output_budget()),
            Self::Graph(state) => Budget::Query(state.cursor.output_budget()),
            Self::Query(result) => Budget::Query(result.output_budget()),
            Self::Collected(result) | Self::Ask(result) => {
                Budget::Query(result.result().output_budget())
            }
            Self::Scan(..) => Budget::Scan,
        }
    }
}
pub(crate) struct Cursor {
    pub(crate) rows: Rows,
    pub(crate) pos: usize,
    /// when the last batch was handed to JavaScript, until the next pull
    pub(crate) returned: Option<Instant>,
}
/// Only the consumer's time is paused. Admission and worker scheduling count
/// against the same deadline as execution, including on the first pull.
pub(crate) fn resume_deadline(
    deadline: Option<Instant>,
    pause: &std::sync::atomic::AtomicU64,
    returned: Option<Instant>,
) -> Option<Instant> {
    if let Some(returned) = returned {
        let ns = returned.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        let _ = pause.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            Some(n.saturating_add(ns))
        });
    }
    deadline.map(|d| {
        d.checked_add(Duration::from_nanos(pause.load(Ordering::Relaxed)))
            .unwrap_or(d)
    })
}

impl Cursor {
    fn resume(&mut self) -> Option<Instant> {
        let (deadline, pause) = match &self.rows {
            Rows::Streaming(state) => (state.cursor.deadline(), state.cursor.deadline_pause()),
            Rows::Graph(state) => (state.cursor.deadline(), state.cursor.deadline_pause()),
            _ => return None,
        };
        resume_deadline(deadline, &pause, self.returned.take())
    }
}

/// A query result that JavaScript pulls in batches. A streaming cursor keeps its snapshot
/// until it is drained, closed or collected, but it holds a reader permit only while a
/// batch is being computed.
#[napi]
pub struct NativeResult {
    pub(crate) cursor: Arc<Mutex<Option<Cursor>>>,
    metadata: String,
    plan: Option<SavedJson>,
    pub(crate) statistics: Arc<Mutex<Option<SavedJson>>>,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    pub(crate) close_requested: Arc<AtomicBool>,
    /// the first batch, computed in the call that made the result (see `with_first`)
    pub(crate) first: Mutex<Option<WireBatch>>,
    pub(crate) first_error: Mutex<Option<EngineError>>,
}
impl NativeResult {
    pub(crate) fn is_select(&self) -> bool {
        self.cursor
            .lock()
            .as_ref()
            .is_some_and(|c| matches!(c.rows, Rows::Streaming(_)))
    }
    pub(crate) fn query(result: QueryResult) -> Self {
        let kind = match result.kind {
            QueryKind::Select => "bindings",
            QueryKind::Ask => "boolean",
            _ => "quads",
        };
        let metadata = json!({
            "type": kind,
            "variables": result.variables(),
            "size": result.len(),
            "value": result.boolean,
            "timing": result.timing,
            "plan": result.plan(),
            "memoryPeakBytes": result.mem_peak_bytes.to_string(),
            "rowsProduced": result.rows_produced.to_string(),
        })
        .to_string();
        Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows: Rows::Query(Box::new(result)),
                pos: 0,
                returned: None,
            }))),
            metadata,
            plan: None,
            statistics: Default::default(),
            cancel: None,
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        }
    }
    pub(crate) fn streaming(
        execution: OpenCursor,
        cancel: Arc<AtomicBool>,
    ) -> sparkles::Result<Self> {
        use sparkles::sparql::QueryExecution;
        let (kind, variables, value) = match &execution {
            QueryExecution::Eager(r) => {
                let r = r.result();
                (
                    if r.kind == QueryKind::Select {
                        "bindings"
                    } else if r.kind == QueryKind::Ask {
                        "boolean"
                    } else {
                        "quads"
                    },
                    r.variables().to_vec(),
                    (r.kind == QueryKind::Ask).then_some(r.boolean),
                )
            }
            QueryExecution::Select(c) => ("bindings", c.variables().to_vec(), None),
            QueryExecution::Graph(_) => ("quads", Vec::new(), None),
            QueryExecution::Ask(r) => ("boolean", Vec::new(), Some(r.value())),
        };
        let chosen = if matches!(execution, QueryExecution::Eager(_)) {
            "eager"
        } else {
            "streaming"
        };
        let size = match &execution {
            QueryExecution::Eager(r) => format!(",\"size\":{}", r.result().len()),
            _ => String::new(),
        };
        let plan: SavedJson = match &execution {
            QueryExecution::Select(c) => save_plan(c.plan(), || c.plan_json())?,
            QueryExecution::Graph(c) => save_plan(c.plan(), || c.plan_json())?,
            _ => {
                let json = execution.plan_json()?;
                Box::new(move || json.clone())
            }
        };
        let metadata = format!(
            r#"{{"type":{kind:?},"variables":{},"value":{},"execution":{chosen:?}{size},"timing":{}}}"#,
            serde_json::to_string(&variables).unwrap(),
            serde_json::to_string(&value).unwrap(),
            serde_json::to_string(&execution.stats().timing).unwrap()
        );
        let rows = match execution {
            QueryExecution::Eager(r) => Rows::Collected(r),
            QueryExecution::Select(cursor) => Rows::Streaming(Box::new(SelectCursor {
                continued: false,
                dictionary: None,
                cursor: *cursor,
                batch: None,
                row: 0,
                closed_by_cancel: false,
            })),
            QueryExecution::Graph(cursor) => Rows::Graph(Box::new(GraphStream {
                cursor: *cursor,
                batch: None,
                row: 0,
                closed_by_cancel: false,
            })),
            QueryExecution::Ask(result) => Rows::Ask(result),
        };
        Ok(Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows,
                pos: 0,
                // the time until the first pull is the caller's too
                returned: Some(Instant::now()),
            }))),
            metadata,
            plan: Some(plan),
            statistics: Default::default(),
            cancel: Some(cancel),
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        })
    }
    /// Compute the first batch now, in the native task that made the result, so that
    /// JavaScript gets it without another round trip through the thread pool. Only
    /// materialized results and scans take it: a streaming cursor computes each batch
    /// under a reader permit.
    pub(crate) fn with_first(self, first: Option<(u32, u32)>) -> sparkles::Result<Self> {
        if let Some((rows, bytes)) = first {
            // A drained result still sends an empty batch that says so, so that
            // JavaScript does not ask the pool for a batch that cannot come.
            let budget = self
                .cursor
                .lock()
                .as_ref()
                .map(|c| c.rows.budget())
                .unwrap_or(Budget::Scan);
            let batch = pull(
                &self.cursor,
                &self.statistics,
                &self.cancel,
                &self.close_requested,
                rows,
                bytes,
            )?;
            *self.first.lock() = Some(match batch {
                Some(batch) => batch,
                None => TermTable::new(budget)?.finish(Vec::new(), 0, 0, true)?,
            });
        }
        Ok(self)
    }
    pub(crate) fn scan(scan: sparkles::QuadIter) -> Self {
        Self {
            cursor: Arc::new(Mutex::new(Some(Cursor {
                rows: Rows::Scan(Box::new(scan), None),
                pos: 0,
                returned: None,
            }))),
            metadata: r#"{"type":"quads"}"#.into(),
            plan: None,
            statistics: Default::default(),
            cancel: None,
            close_requested: Default::default(),
            first: Mutex::new(None),
            first_error: Default::default(),
        }
    }
}
impl Drop for NativeResult {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}
#[napi]
impl NativeResult {
    #[napi]
    pub fn info(&self) -> String {
        match &self.plan {
            Some(plan) => format!(
                r#"{},"plan":{}}}"#,
                self.metadata.strip_suffix('}').unwrap(),
                plan()
            ),
            None => self.metadata.clone(),
        }
    }
    #[napi]
    pub fn summary(&self) -> String {
        self.metadata.clone()
    }
    #[napi]
    pub fn plan(&self) -> Option<String> {
        self.plan.as_ref().map(|plan| plan())
    }
    #[napi]
    pub async fn close(&self) -> napi::Result<()> {
        self.first.lock().take();
        self.close_requested.store(true, Ordering::Release);
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Release);
        }
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        blocking(move || {
            if let Some(mut cursor) = cursor.lock().take() {
                match &mut cursor.rows {
                    Rows::Streaming(state) => {
                        state.cursor.close();
                        *statistics.lock() = Some(state.save_stats(cursor.pos, true)?);
                    }
                    Rows::Graph(state) => {
                        state.cursor.close();
                        *statistics.lock() = Some(state.save_stats(cursor.pos, true)?);
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .await
    }
    #[napi]
    pub async fn stats(&self) -> napi::Result<String> {
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        let metadata = self.info();
        blocking(move || {
            if let Some(cursor) = cursor.lock().as_ref() {
                match &cursor.rows {
                    Rows::Streaming(state) => return Ok(state.save_stats(cursor.pos, false)?()),
                    Rows::Graph(state) => return Ok(state.save_stats(cursor.pos, false)?()),
                    _ => {}
                }
            }
            Ok(statistics.lock().as_ref().map_or(metadata, |save| save()))
        })
        .await
    }
    /// The first batch, when the call that made this result computed it. It is handed
    /// out once.
    #[napi]
    pub fn take_first(&self) -> Option<WireBatch> {
        self.first.lock().take()
    }
    #[napi]
    pub async fn next_batch(
        &self,
        max_rows: u32,
        max_bytes: u32,
    ) -> napi::Result<Option<WireBatch>> {
        if let Some(e) = self.first_error.lock().take() {
            return Err(err(e));
        }
        let cursor = self.cursor.clone();
        let statistics = self.statistics.clone();
        let cancel = self.cancel.clone();
        let close_requested = self.close_requested.clone();
        // A streaming cursor computes its batch under a reader permit, which it gives back
        // when the batch is done. Waiting for the permit stops when the cursor is closed.
        let _permit = match &cancel {
            Some(flag) => {
                let available = cursor
                    .try_lock()
                    .map(|mut c| c.as_mut().and_then(Cursor::resume));
                let deadline = match available {
                    Some(deadline) => deadline,
                    None => {
                        let cursor = cursor.clone();
                        blocking(move || Ok(cursor.lock().as_mut().and_then(Cursor::resume)))
                            .await?
                    }
                };
                Some(query_permit(&Value::Null, flag, deadline).await?)
            }
            None => None,
        };
        blocking(move || {
            pull(
                &cursor,
                &statistics,
                &cancel,
                &close_requested,
                max_rows,
                max_bytes,
            )
        })
        .await
    }
}
