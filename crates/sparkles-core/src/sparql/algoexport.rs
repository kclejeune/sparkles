//! Projections as Arrow tables, for analytics outside the engine (spec F14).
//!
//! An export is the graph that `SERVICE algo:…` would run an algorithm on: the edges of a
//! [`ProjectionDef`] in one snapshot, as far as the caller may read them. It is written as
//! two Arrow IPC streams that share the numbering of the nodes.
//!
//! | table | columns |
//! |---|---|
//! | `nodes` | `index: uint32`, `node: utf8` |
//! | `edges` | `src: uint32`, `dst: uint32`, and `weight: float32` in a weighted projection |
//!
//! `index` counts from 0 without gaps, and `src` and `dst` are values of it. `node` is an
//! IRI, or `_:` and the label of a blank node. The edges are sorted by `src` and `dst`.
//! The schema of each table names in its metadata, whose keys start with `sparkles.`, the
//! commit, the direction, the aggregation and the weights of the projection, and
//! `sparkles.definition` is its definition in JSON.
//!
//! The numbering belongs to one export. A later one can number the same nodes otherwise,
//! even at the same commit, because a compaction reorders the terms of the store. Both
//! tables of an export have the same `sparkles.export`, so a reader can tell that two
//! tables belong together.
//!
//! The projection itself comes from the projection cache or is built there, and it is
//! charged to the query's memory like that of an algorithm. The tables are never held:
//! each record batch is charged, made and written before the next one.

use super::algorun::{ProjectionRef, expand_definition, expand_iri, invalid, projection_triples};
use super::algosvc::{self, AlgoSpec};
use super::arrowipc::{self, Column, Type};
use super::ctx::Ctx;
use super::plan::{Kind, Node};
use super::{QueryOptions, depth, parse_query_for, prepare_query};
use crate::algo::catalog::ProjectionDef;
use crate::algo::graph::RawEdges;
use crate::algo::memory::{Reservation, allocate};
use crate::algo::{Aggregate, Control, Graph, Par};
use crate::error::Result;
use crate::id::{self, Id, Tag};
use crate::store::Snapshot;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Instant;
use uuid::Uuid;

/// The version of the tables and of their metadata, in `sparkles.version`.
pub const VERSION: u32 = 1;
/// The media type of an Arrow IPC stream.
pub const MEDIA_TYPE: &str = "application/vnd.apache.arrow.stream";
/// The most rows of a record batch.
const BATCH_ROWS: usize = 1 << 16;
/// A batch of nodes ends after the name that reaches this many bytes of names.
const BATCH_TEXT: usize = 4 << 20;
/// Rows, or nodes without rows, between two checks of the deadline and the cancel flag.
const CHECK_ROWS: usize = 1 << 12;
/// The most entries of the metadata of a table.
const METADATA_ENTRIES: usize = 16;
/// The most memory of the metadata of a table besides the texts that a request decides
/// the length of. Its largest entry is the default weight, whose 330 digits a growing
/// string holds three times at most.
const METADATA_BYTES: usize = 4096;

/// What to export.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportRequest {
    /// a named projection or a definition; none: every predicate between resources
    /// except `rdf:type`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection: Option<ProjectionRef>,
    /// the named graph whose triples are read; none: the default graph
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
}

impl ExportRequest {
    /// A request from JSON, where the predicates of an inline projection may be bare
    /// strings.
    pub fn from_json(mut v: Value) -> Result<ExportRequest> {
        if let Some(p) = v.get_mut("projection").filter(|p| p.is_object()) {
            ProjectionDef::bare_predicates(p);
        }
        serde_json::from_value(v).map_err(|e| invalid(format!("invalid request: {e}")))
    }
}

/// One of the two tables of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportTable {
    Nodes,
    Edges,
}

impl ExportTable {
    pub const ALL: [ExportTable; 2] = [ExportTable::Nodes, ExportTable::Edges];

    pub fn name(self) -> &'static str {
        match self {
            ExportTable::Nodes => "nodes",
            ExportTable::Edges => "edges",
        }
    }
}

/// What an export holds.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportInfo {
    /// a random UUID that both tables of this export carry, and no table of another one
    pub export: String,
    /// the commit the projection was read at
    pub commit: u64,
    pub nodes: u64,
    pub edges: u64,
    /// the direction of the predicates that the definition gives none of their own:
    /// `forward` from subject to object, `backward`, or `undirected`, which has a row for
    /// each of the two directions of an edge
    pub direction: String,
    /// whether every edge is present in both directions
    pub symmetric: bool,
    /// what became of parallel edges: `none` keeps a row for each, and `sum`, `max` and
    /// `count` made one row of them
    pub aggregate: String,
    /// whether the edges have a `weight` column
    pub weighted: bool,
    /// the property of an edge's reifier that its weight was read from
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight: Option<String>,
    /// the weight of an edge without that property
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_weight: Option<f64>,
    /// the named graph that was read
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<String>,
    /// the name of the projection, if the request named one
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projection: Option<String>,
    /// the definition, with its IRIs written out in full
    pub definition: ProjectionDef,
}

/// A message of an Arrow IPC stream. Its bytes are charged to the memory of the query
/// until it is dropped.
pub struct IpcMessage {
    // Fields drop in declaration order, so the bytes die before their charge.
    bytes: Vec<u8>,
    _charge: Reservation,
}

impl AsRef<[u8]> for IpcMessage {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

/// Where the next record batch of a table starts, in the export that made the cursor (see
/// [`ProjectionExport::cursor`]).
#[derive(Clone, Copy, Debug)]
pub struct BatchCursor {
    export: Uuid,
    table: ExportTable,
    row: usize,
    /// the node whose edges the row is one of
    node: usize,
}

/// A projection ready to be written. It holds the snapshot, and the projection's memory
/// stays charged to the query until it is dropped.
pub struct ProjectionExport {
    // The projection dies before its charge, and the charge before the query.
    graph: Arc<Graph>,
    _charge: Control,
    ctx: Arc<Ctx>,
    id: Uuid,
    info: ExportInfo,
    /// the query that the projection was planned with
    query: String,
}

impl ProjectionExport {
    /// Read the projection of `req` from `snapshot` with the access, the dataset, the
    /// budgets and the named projections of `opts`, as an algorithm call would.
    pub fn open(
        snapshot: Arc<Snapshot>,
        req: &ExportRequest,
        prefixes: &[(String, String)],
        opts: &QueryOptions,
    ) -> Result<ProjectionExport> {
        let started = Instant::now();
        let commit = snapshot.commit;
        // The catalog is read once, so that the metadata describes what is exported.
        let (name, definition) = match &req.projection {
            None => (None, ProjectionDef::default()),
            Some(ProjectionRef::Named(name)) => {
                let def = opts
                    .algo_projections
                    .as_ref()
                    .and_then(|c| c.get(name))
                    .ok_or_else(|| {
                        invalid(format!("no named projection '{name}' on this dataset"))
                    })?;
                (Some(name.clone()), def)
            }
            Some(ProjectionRef::Inline(def)) => {
                def.check()?;
                (None, expand_definition(def.clone(), prefixes)?)
            }
        };
        let graph = req
            .graph
            .as_deref()
            .map(|g| expand_iri(g, prefixes))
            .transpose()?;
        let text = plan_text(&definition, graph.as_deref())?;
        let (parsed, unlisted) = parse_query_for(&text, opts)?;
        let levels = depth::check_query(&parsed)?;
        // The plan is made for its projection and is not run. Planning applies the
        // caller's graphs, masks and dataset, and gives the key of the projection cache.
        let (ctx, spec) = depth::with_stack(levels, || -> Result<_> {
            let prepared = prepare_query(snapshot, &parsed, &unlisted, Some(started))?;
            let spec = call_of(&prepared.node)?.cloned();
            Ok((prepared.ctx.clone(), spec))
        })?;
        let ctl = Control::for_query(&ctx, u64::MAX)?;
        let par = Par::acquire(0, &ctl)?;
        let projection = match &spec {
            Some(spec) => algosvc::exported_projection(&ctx, spec, &par, &ctl)?,
            // the caller sees no graph that the dataset of the request names
            None => Arc::new(no_graph(&definition, &par, &ctl)?),
        };
        drop(par);
        let id = Uuid::new_v4();
        let info = ExportInfo {
            export: id.to_string(),
            commit,
            nodes: projection.n() as u64,
            edges: projection.m() as u64,
            direction: definition
                .direction
                .clone()
                .unwrap_or_else(|| "forward".into()),
            symmetric: projection.symmetric,
            aggregate: definition
                .aggregate
                .clone()
                .unwrap_or_else(|| "none".into()),
            weighted: projection.weighted(),
            weight: definition.weight.clone(),
            default_weight: definition
                .weight
                .is_some()
                .then(|| definition.default_weight.unwrap_or(1.0)),
            graph,
            projection: name,
            definition,
        };
        Ok(ProjectionExport {
            graph: projection,
            _charge: ctl,
            ctx,
            id,
            info,
            query: text,
        })
    }

    pub fn info(&self) -> &ExportInfo {
        &self.info
    }

    /// What query-time reasoning derived for the projection (spec F17).
    pub fn reasoning(&self) -> Option<Arc<super::reasoning::Applied>> {
        self.ctx.reasoning.clone()
    }

    /// What the caller sees of the materialized inferences.
    #[doc(hidden)]
    pub fn reading(&self) -> super::evidence::Reading<'_> {
        super::evidence::Reading(&self.ctx)
    }

    /// The query whose algorithm call reads the projection.
    #[doc(hidden)]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Set to stop the export at its next check.
    pub fn cancellation_token(&self) -> Arc<AtomicBool> {
        self.ctx.cancel.clone()
    }

    /// When the export fails with [`Error::Timeout`](crate::error::Error::Timeout), before
    /// the time of [`deadline_pause`](Self::deadline_pause) is added.
    pub fn deadline(&self) -> Option<Instant> {
        self.ctx.deadline
    }

    /// Nanoseconds that a writer spent waiting for its reader, which the deadline leaves
    /// out.
    pub fn deadline_pause(&self) -> Arc<AtomicU64> {
        self.ctx.deadline_pause.clone()
    }

    fn columns(&self, table: ExportTable) -> &'static [Column] {
        const fn column(name: &'static str, ty: Type) -> Column {
            Column { name, ty }
        }
        const NODES: &[Column] = &[column("index", Type::UInt32), column("node", Type::Utf8)];
        const EDGES: &[Column] = &[
            column("src", Type::UInt32),
            column("dst", Type::UInt32),
            column("weight", Type::Float32),
        ];
        match table {
            ExportTable::Nodes => NODES,
            ExportTable::Edges if self.info.weighted => EDGES,
            ExportTable::Edges => &EDGES[..2],
        }
    }

    /// The size of the definition in JSON.
    fn definition_bytes(&self) -> Result<usize> {
        struct Count(usize);
        impl Write for Count {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 += bytes.len();
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count(0);
        serde_json::to_writer(&mut count, &self.info.definition).map_err(unwritable)?;
        Ok(count.0)
    }

    /// The most memory that [`metadata`](Self::metadata) allocates, with a definition of
    /// `definition` bytes.
    fn metadata_bytes(&self, definition: usize) -> Result<usize> {
        let info = &self.info;
        [&info.weight, &info.graph, &info.projection]
            .into_iter()
            .flatten()
            .chain([&info.direction, &info.aggregate, &info.export])
            .map(String::len)
            .try_fold(METADATA_BYTES, usize::checked_add)
            .and_then(|sum| sum.checked_add(definition))
            .ok_or_else(|| invalid("the size of the metadata overflows"))
    }

    /// The metadata in the schema of `table`. The caller has charged its memory.
    fn metadata(
        &self,
        table: ExportTable,
        definition: usize,
    ) -> Result<Vec<(&'static str, String)>> {
        let info = &self.info;
        let mut m = Vec::with_capacity(METADATA_ENTRIES);
        m.extend([
            ("sparkles.format", "projection".to_string()),
            ("sparkles.version", VERSION.to_string()),
            ("sparkles.table", table.name().to_string()),
            ("sparkles.export", info.export.clone()),
            ("sparkles.commit", info.commit.to_string()),
            ("sparkles.nodes", info.nodes.to_string()),
            ("sparkles.edges", info.edges.to_string()),
            ("sparkles.direction", info.direction.clone()),
            ("sparkles.symmetric", info.symmetric.to_string()),
            ("sparkles.aggregate", info.aggregate.clone()),
            ("sparkles.weighted", info.weighted.to_string()),
        ]);
        m.extend(info.weight.clone().map(|w| ("sparkles.weight", w)));
        m.extend(
            info.default_weight
                .map(|w| ("sparkles.defaultWeight", w.to_string())),
        );
        m.extend(info.graph.clone().map(|g| ("sparkles.graph", g)));
        m.extend(info.projection.clone().map(|p| ("sparkles.projection", p)));
        let mut json = Vec::with_capacity(definition);
        serde_json::to_writer(&mut json, &info.definition).map_err(unwritable)?;
        let json = String::from_utf8(json).map_err(unwritable)?;
        m.push(("sparkles.definition", json));
        debug_assert!(m.len() <= METADATA_ENTRIES);
        Ok(m)
    }

    /// The memory of one message. It is a call of its own because a call keeps the
    /// deadline it started with, and the deadline moves while a reader is waited for.
    fn message_memory(&self) -> Result<Control> {
        self.ctx.check()?;
        Control::for_query(&self.ctx, u64::MAX)
    }

    /// The message that starts the stream of `table`.
    pub fn schema(&self, table: ExportTable) -> Result<IpcMessage> {
        self.schema_in(table, &self.message_memory()?)
    }

    fn schema_in(&self, table: ExportTable, ctl: &Control) -> Result<IpcMessage> {
        let columns = self.columns(table);
        let definition = self.definition_bytes()?;
        // held until the message has its own copy of the metadata, which dies first
        let _held = Reservation::new(ctl, self.metadata_bytes(definition)? as u64)?;
        let metadata = self.metadata(table, definition)?;
        let texts = metadata.iter().map(|(key, value)| key.len() + value.len());
        let mut message = Bytes::new(arrowipc::schema_bytes(columns.len(), texts)?, ctl)?;
        arrowipc::schema(&mut message.data, columns, &metadata)?;
        Ok(IpcMessage {
            bytes: message.data,
            _charge: message.charge,
        })
    }

    /// The bytes that end a stream.
    pub fn end() -> &'static [u8] {
        &arrowipc::END
    }

    /// The start of `table`.
    pub fn cursor(&self, table: ExportTable) -> BatchCursor {
        BatchCursor {
            export: self.id,
            table,
            row: 0,
            node: 0,
        }
    }

    /// The record batch at `cursor`, which moves past it; `None` after the last one. A
    /// cursor of another export is refused, because its position means nothing here.
    pub fn next_batch(&self, cursor: &mut BatchCursor) -> Result<Option<IpcMessage>> {
        if cursor.export != self.id {
            return Err(invalid("the cursor belongs to another projection export"));
        }
        let ctl = self.message_memory()?;
        match cursor.table {
            ExportTable::Nodes => self.node_batch(cursor, &ctl),
            ExportTable::Edges => self.edge_batch(cursor, &ctl),
        }
    }

    fn node_batch(&self, cursor: &mut BatchCursor, ctl: &Control) -> Result<Option<IpcMessage>> {
        let ids = &self.graph.ids[cursor.row..];
        if ids.is_empty() {
            return Ok(None);
        }
        let most = ids.len().min(BATCH_ROWS);
        let mut ends = Bytes::new(4 * most, ctl)?;
        let mut text = Bytes::new(64 * most, ctl)?;
        let mut rows = 0usize;
        for &node in &ids[..most] {
            if rows.is_multiple_of(CHECK_ROWS) {
                self.ctx.check()?;
            }
            self.name(Id(node), &mut text, ctl)?;
            let end = i32::try_from(text.data.len())
                .map_err(|_| invalid("the names of the nodes pass 2 GiB in one batch"))?;
            ends.data.extend_from_slice(&end.to_le_bytes());
            rows += 1;
            if text.data.len() >= BATCH_TEXT {
                break;
            }
        }
        let first = cursor.row;
        let mut message = Message::new(
            rows,
            &[&[4 * rows], &[4 * (rows + 1), text.data.len()]],
            ctl,
        )?;
        message.numbers(
            (first..first + rows).map(|i| (i as u32).to_le_bytes()),
            &self.ctx,
        )?;
        // the offsets of the names start with 0
        message.data.extend_from_slice(&[0; 4]);
        message.buffer(&ends.data);
        message.buffer(&text.data);
        cursor.row += rows;
        Ok(Some(message.finish()))
    }

    /// Append the name of a node to `text`.
    fn name(&self, node: Id, text: &mut Bytes, ctl: &Control) -> Result<()> {
        if node.tag() == Tag::BNode {
            text.push(b"_:", ctl)?;
            return text.push(id::bnode_label(node.payload()).as_bytes(), ctl);
        }
        self.ctx
            .with_algo_key(node, ctl, |key| match key.split_first() {
                Some((b'<', iri)) => text.push(iri, ctl),
                _ => Err(invalid("a node of the projection is not a resource")),
            })?
            .ok_or_else(|| invalid("a node of the projection has no term"))
    }

    fn edge_batch(&self, cursor: &mut BatchCursor, ctl: &Control) -> Result<Option<IpcMessage>> {
        let csr = &self.graph.out;
        let first = cursor.row;
        let rows = (csr.adj.len() - first).min(BATCH_ROWS);
        if rows == 0 {
            return Ok(None);
        }
        let bytes = [4 * rows];
        let columns = [&bytes[..]; 3];
        let columns = &columns[..self.columns(ExportTable::Edges).len()];
        let mut message = Message::new(rows, columns, ctl)?;
        let end = first + rows;
        let node = sources(
            &csr.off,
            first..end,
            cursor.node,
            || self.ctx.check(),
            |node, run| {
                let source = (node as u32).to_le_bytes();
                message.numbers_unpadded(std::iter::repeat_n(source, run));
            },
        )?;
        arrowipc::pad(&mut message.data);
        let targets = csr.adj[first..end].iter().map(|v| v.to_le_bytes());
        message.numbers(targets, &self.ctx)?;
        if let Some(w) = &csr.w {
            let weights = w[first..end].iter().map(|v| v.to_le_bytes());
            message.numbers(weights, &self.ctx)?;
        }
        cursor.row = end;
        cursor.node = node;
        Ok(Some(message.finish()))
    }

    /// Write `table` as an Arrow IPC stream, and return its size in bytes.
    pub fn write_ipc(&self, table: ExportTable, out: &mut dyn Write) -> Result<u64> {
        let schema = self.schema(table)?;
        out.write_all(schema.as_ref())?;
        let mut size = schema.as_ref().len();
        drop(schema);
        let mut cursor = self.cursor(table);
        while let Some(batch) = self.next_batch(&mut cursor)? {
            out.write_all(batch.as_ref())?;
            size += batch.as_ref().len();
        }
        out.write_all(Self::end())?;
        Ok((size + Self::end().len()) as u64)
    }
}

/// Give `emit` the sources of the edges `rows` as runs of one node, in order. `off` has the
/// first edge of each node and the number of edges, and `node` is at or before the source
/// of the first row. Returns the source of the last row. `check` runs before the rows and
/// the nodes passed since the last call are more than `CHECK_ROWS`: one node can have all
/// the rows, and a class filter can leave long runs of nodes without any.
fn sources(
    off: &[u64],
    rows: Range<usize>,
    mut node: usize,
    check: impl Fn() -> Result<()>,
    mut emit: impl FnMut(usize, usize),
) -> Result<usize> {
    let (mut row, mut unchecked) = (rows.start, 0);
    while row < rows.end {
        if unchecked == CHECK_ROWS {
            check()?;
            unchecked = 0;
        }
        let end = (off[node + 1] as usize).min(rows.end);
        if end <= row {
            node += 1;
            unchecked += 1;
            continue;
        }
        let run = (end - row).min(CHECK_ROWS - unchecked);
        emit(node, run);
        row += run;
        unchecked += run;
    }
    Ok(node)
}

/// Bytes that are charged before they are allocated.
struct Bytes {
    data: Vec<u8>,
    charge: Reservation,
}

impl Bytes {
    fn new(capacity: usize, ctl: &Control) -> Result<Bytes> {
        let charge = Reservation::new(ctl, capacity as u64)?;
        let data = allocate("projection-export", capacity, ctl)?;
        Ok(Bytes { data, charge })
    }

    fn push(&mut self, bytes: &[u8], ctl: &Control) -> Result<()> {
        let need = self
            .data
            .len()
            .checked_add(bytes.len())
            .ok_or_else(|| invalid("the names of the nodes overflow"))?;
        if need > self.data.capacity() {
            let capacity = need.max(self.data.capacity().saturating_mul(2));
            let mut next = Bytes::new(capacity, ctl)?;
            next.data.extend_from_slice(&self.data);
            *self = next;
        }
        self.data.extend_from_slice(bytes);
        Ok(())
    }
}

/// A record batch message whose buffers are written in order into the space that was
/// charged for all of them.
struct Message {
    data: Vec<u8>,
    charge: Reservation,
    len: usize,
}

impl Message {
    fn new(rows: usize, columns: &[&[usize]], ctl: &Control) -> Result<Message> {
        let Bytes { mut data, charge } = Bytes::new(arrowipc::batch_bytes(columns)?, ctl)?;
        let len = arrowipc::batch(&mut data, rows, columns)?;
        Ok(Message { data, charge, len })
    }

    fn buffer(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        arrowipc::pad(&mut self.data);
    }

    fn numbers_unpadded(&mut self, values: impl ExactSizeIterator<Item = [u8; 4]>) {
        let start = self.data.len();
        self.data.resize(start + 4 * values.len(), 0);
        let (slots, _) = self.data[start..].as_chunks_mut::<4>();
        for (slot, value) in slots.iter_mut().zip(values) {
            *slot = value;
        }
    }

    fn numbers(
        &mut self,
        mut values: impl ExactSizeIterator<Item = [u8; 4]>,
        ctx: &Ctx,
    ) -> Result<()> {
        while values.len() != 0 {
            ctx.check()?;
            let rows = values.len().min(CHECK_ROWS);
            self.numbers_unpadded(values.by_ref().take(rows));
        }
        arrowipc::pad(&mut self.data);
        Ok(())
    }

    fn finish(self) -> IpcMessage {
        debug_assert_eq!(self.data.len(), self.len);
        IpcMessage {
            bytes: self.data,
            _charge: self.charge,
        }
    }
}

fn unwritable(e: impl std::fmt::Display) -> crate::error::Error {
    invalid(format!("the definition cannot be written: {e}"))
}

/// A query with one algorithm call on the projection. PageRank reads the edges of a
/// definition without a direction forward, which is the direction of an export.
fn plan_text(def: &ProjectionDef, graph: Option<&str>) -> Result<String> {
    // the IRIs of the definition are written out already
    let mut triples = projection_triples(def, &[])?;
    triples.push("algo:node ?node".into());
    let call = format!("SERVICE algo:pageRank {{ [] {} }}", triples.join(" ; "));
    let pattern = match graph {
        Some(g) => format!("GRAPH <{g}> {{ {call} }}"),
        None => call,
    };
    Ok(format!(
        "PREFIX algo: <{}> SELECT ?node WHERE {{ {pattern} }}",
        algosvc::NS
    ))
}

/// The algorithm call of a plan; `None` when the plan is empty because the caller sees
/// none of the graphs.
fn call_of(node: &Node) -> Result<Option<&AlgoSpec>> {
    fn find<'a>(node: &'a Node, empty: &mut bool) -> Option<&'a AlgoSpec> {
        match &node.kind {
            Kind::AlgoCall(spec) => return Some(spec),
            Kind::Empty => *empty = true,
            _ => {}
        }
        node.children.iter().find_map(|n| find(n, empty))
    }
    let mut empty = false;
    match find(node, &mut empty) {
        Some(spec) => Ok(Some(spec)),
        None if empty => Ok(None),
        None => Err(invalid("the projection has no plan")),
    }
}

/// The projection of `def` in no graph.
fn no_graph(def: &ProjectionDef, par: &Par, ctl: &Control) -> Result<Graph> {
    let undirected = |d: Option<&str>| d == Some("undirected");
    let symmetric = undirected(def.direction.as_deref())
        && def
            .predicates
            .iter()
            .flatten()
            .all(|p| p.direction().is_none_or(|d| undirected(Some(d))));
    let raw = RawEdges {
        nodes: Vec::new(),
        src: Vec::new(),
        dst: Vec::new(),
        w: def.weight.is_some().then(Vec::new),
        symmetric,
    };
    let aggregate = match def.aggregate.as_deref() {
        Some("sum") => Aggregate::Sum,
        Some("max") => Aggregate::Max,
        Some("count") => Aggregate::Count,
        _ => Aggregate::None,
    };
    Graph::build(raw, aggregate, par, ctl)
}

#[cfg(test)]
mod tests;
