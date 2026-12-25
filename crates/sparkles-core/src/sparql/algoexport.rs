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
//! The schema of each table names in its metadata the commit, the direction, the
//! aggregation and the weights of the projection (see [`ProjectionExport::metadata`]).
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
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::Instant;

/// The version of the tables and of their metadata, in `sparkles.version`.
pub const VERSION: u32 = 1;
/// The media type of an Arrow IPC stream.
pub const MEDIA_TYPE: &str = "application/vnd.apache.arrow.stream";
/// The most rows of a record batch.
const BATCH_ROWS: usize = 1 << 16;
/// A batch of nodes ends after the name that reaches this many bytes of names.
const BATCH_TEXT: usize = 4 << 20;
/// Nodes between two checks of the deadline and the cancel flag.
const CHECK_NODES: usize = 1 << 12;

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

    /// The table named `name`.
    pub fn from_name(name: &str) -> Result<ExportTable> {
        Self::ALL
            .into_iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| invalid(format!("the table '{name}' is nodes or edges")))
    }
}

/// What an export holds.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportInfo {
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

/// Where the next record batch of a table starts.
#[derive(Clone, Copy, Debug)]
pub struct BatchCursor {
    table: ExportTable,
    row: usize,
    /// the node whose edges the row is one of
    node: usize,
}

impl BatchCursor {
    /// The start of `table`.
    pub fn new(table: ExportTable) -> BatchCursor {
        BatchCursor {
            table,
            row: 0,
            node: 0,
        }
    }
}

/// A projection ready to be written. It holds the snapshot, and the projection's memory
/// stays charged to the query until it is dropped.
pub struct ProjectionExport {
    // The projection dies before its charge, and the charge before the query.
    graph: Arc<Graph>,
    _charge: Control,
    ctx: Arc<Ctx>,
    info: ExportInfo,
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
        let info = ExportInfo {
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
            info,
        })
    }

    pub fn info(&self) -> &ExportInfo {
        &self.info
    }

    /// What query-time reasoning derived for the projection (spec F17).
    pub fn reasoning(&self) -> Option<Arc<super::reasoning::Applied>> {
        self.ctx.reasoning.clone()
    }

    /// The warning about the materialized inferences that the projection read.
    #[doc(hidden)]
    pub fn read_warning(&self) -> Option<super::reasoning::ReadWarning> {
        self.ctx.read_warning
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

    /// The metadata in the schema of `table`. Every key starts with `sparkles.`, and
    /// `sparkles.definition` is the definition in JSON.
    pub fn metadata(&self, table: ExportTable) -> Result<Vec<(&'static str, String)>> {
        let info = &self.info;
        let mut m = vec![
            ("sparkles.format", "projection".to_string()),
            ("sparkles.version", VERSION.to_string()),
            ("sparkles.table", table.name().to_string()),
            ("sparkles.commit", info.commit.to_string()),
            ("sparkles.nodes", info.nodes.to_string()),
            ("sparkles.edges", info.edges.to_string()),
            ("sparkles.direction", info.direction.clone()),
            ("sparkles.symmetric", info.symmetric.to_string()),
            ("sparkles.aggregate", info.aggregate.clone()),
            ("sparkles.weighted", info.weighted.to_string()),
        ];
        m.extend(info.weight.clone().map(|w| ("sparkles.weight", w)));
        m.extend(
            info.default_weight
                .map(|w| ("sparkles.defaultWeight", w.to_string())),
        );
        m.extend(info.graph.clone().map(|g| ("sparkles.graph", g)));
        m.extend(info.projection.clone().map(|p| ("sparkles.projection", p)));
        let definition = serde_json::to_string(&info.definition)
            .map_err(|e| invalid(format!("the definition cannot be written: {e}")))?;
        m.push(("sparkles.definition", definition));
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
        let ctl = self.message_memory()?;
        let columns = self.columns(table);
        let metadata = self.metadata(table)?;
        let charge = Reservation::new(&ctl, arrowipc::schema_bytes(columns, &metadata) as u64)?;
        Ok(IpcMessage {
            bytes: arrowipc::schema(columns, &metadata),
            _charge: charge,
        })
    }

    /// The bytes that end a stream.
    pub fn end() -> &'static [u8] {
        &arrowipc::END
    }

    /// The record batch at `cursor`, which moves past it; `None` after the last one.
    pub fn next_batch(&self, cursor: &mut BatchCursor) -> Result<Option<IpcMessage>> {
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
            if rows.is_multiple_of(CHECK_NODES) {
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
        message.numbers((first..first + rows).map(|i| (i as u32).to_le_bytes()));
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
        let (mut row, mut node, mut passed) = (first, cursor.node, 0usize);
        while row < end {
            let node_end = csr.off[node + 1] as usize;
            if node_end <= row {
                node += 1;
                passed += 1;
                // a class filter can leave long runs of nodes without edges
                if passed.is_multiple_of(CHECK_NODES) {
                    self.ctx.check()?;
                }
                continue;
            }
            let run = node_end.min(end) - row;
            let source = (node as u32).to_le_bytes();
            message.numbers_unpadded(std::iter::repeat_n(source, run));
            row += run;
        }
        arrowipc::pad(&mut message.data);
        message.numbers(csr.adj[first..end].iter().map(|v| v.to_le_bytes()));
        if let Some(w) = &csr.w {
            message.numbers(w[first..end].iter().map(|v| v.to_le_bytes()));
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
        let mut cursor = BatchCursor::new(table);
        while let Some(batch) = self.next_batch(&mut cursor)? {
            out.write_all(batch.as_ref())?;
            size += batch.as_ref().len();
        }
        out.write_all(Self::end())?;
        Ok((size + Self::end().len()) as u64)
    }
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
        let need = self.data.len() + bytes.len();
        if need > self.data.capacity() {
            let mut next = Bytes::new(need.max(2 * self.data.capacity()), ctl)?;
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
        let mut charge = Reservation::new(ctl, arrowipc::BATCH_HEADER_BYTES as u64)?;
        let batch = arrowipc::batch(rows, columns)?;
        let len = batch.header.len() + batch.body;
        charge.grow_to((arrowipc::BATCH_HEADER_BYTES + len) as u64)?;
        let mut data = allocate("projection-export", len, ctl)?;
        data.extend_from_slice(&batch.header);
        Ok(Message { data, charge, len })
    }

    fn buffer(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        arrowipc::pad(&mut self.data);
    }

    fn numbers_unpadded(&mut self, values: impl ExactSizeIterator<Item = [u8; 4]>) {
        let start = self.data.len();
        self.data.resize(start + 4 * values.len(), 0);
        for (slot, value) in self.data[start..].chunks_exact_mut(4).zip(values) {
            slot.copy_from_slice(&value);
        }
    }

    fn numbers(&mut self, values: impl ExactSizeIterator<Item = [u8; 4]>) {
        self.numbers_unpadded(values);
        arrowipc::pad(&mut self.data);
    }

    fn finish(self) -> IpcMessage {
        debug_assert_eq!(self.data.len(), self.len);
        IpcMessage {
            bytes: self.data,
            _charge: self.charge,
        }
    }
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
