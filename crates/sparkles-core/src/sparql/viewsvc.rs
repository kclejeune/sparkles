//! `SERVICE view:read`: the rows of a `table` view (spec F13 §2.2).
//!
//! ```sparql
//! PREFIX view: <urn:x-sparkles:view#>
//! SELECT ?team ?members WHERE {
//!   SERVICE view:read { [] view:name "team-sizes" ; view:bind ?team, ?members . }
//! }
//! ```
//!
//! `view:bind` lists variables, each a column of the view by name. The rows come with
//! their multiplicities. `view:commit ?c` binds the commit the rows reflect, and
//! `view:allowStale true` reads the latest state without waiting for the view to reach
//! the query's commit. The views themselves come from the query options
//! ([`QueryOptions::views`](super::QueryOptions::views)).

use super::ctx::Ctx;
use super::plan::{Kind, Node, Planner};
use super::table::{Materialized, Table, VarId};
use crate::access::GraphAccess;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::view_contract::inference::Inference;
use crate::view_contract::terms::ViewTerms;
use oxrdf::Term;
use rustc_hash::FxHashMap;
use spargebra::Query;
use spargebra::algebra::GraphPattern;
use spargebra::term::{NamedNodePattern, TermPattern};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// The view vocabulary.
pub const NS: &str = "urn:x-sparkles:view#";
/// The IRI of the service.
pub const READ: &str = "urn:x-sparkles:view#read";

pub const WHY: &str = "urn:x-sparkles:view#why";

pub fn is_read(name: &NamedNodePattern) -> bool {
    matches!(name, NamedNodePattern::NamedNode(n) if matches!(n.as_str(), READ | WHY))
}

/// Lazy supplier for a reading query's upstream memory parent, invoked only when
/// fallback evaluation (`read_back` / `evaluate_under`) actually runs.
pub type MemoryParentFn<'a> = &'a dyn Fn() -> Result<sparkles_budget::ParentHandle>;

/// A read of a view.
pub struct ViewRead<'a> {
    pub name: &'a str,
    /// the commit of the query's snapshot
    pub at: u64,
    /// the query's snapshot, to evaluate the view at when it has moved past `at` and
    /// its history does not reach back
    pub snap: Option<&'a Arc<crate::store::Snapshot>>,
    pub allow_stale: bool,
    /// the reader's view of the dataset (`None`: every graph)
    pub caller: Option<&'a Arc<GraphAccess>>,
    pub deadline: Option<Instant>,
    /// the reader's reading of errors in aggregates (`None`: the view's). Under another
    /// reading than the view's, the view's query is evaluated at the reader's snapshot
    /// and the view's state is neither read nor changed.
    pub aggregate_errors: Option<super::AggregateErrors>,
    /// lazy upstream memory parent for fallback evaluation (`read_back` /
    /// `evaluate_under`), binding any temporary circuit to the reading query's budget
    /// and pool without promoting `Ctx` on the common ready-cache hit path
    pub memory_parent: Option<MemoryParentFn<'a>>,
    /// query pool backing `memory_parent`, when the reading query runs under a pool
    pub memory_pool: Option<&'a Arc<super::pool::QueryPool>>,
    /// local memory ceiling for fallback evaluation (`None`: inherit the view's limit)
    pub max_memory_bytes: Option<u64>,
}

/// The rows of a view.
pub struct ViewRows {
    pub columns: Vec<String>,
    /// each row's terms in the order of `columns`, with its multiplicity
    pub rows: Vec<(Vec<Option<Term>>, i64)>,
    /// the commit the rows reflect
    pub commit: u64,
    /// the reading of errors in aggregates the rows were evaluated under, when it is
    /// the reader's and not the view's, so that the rows come from the view's query
    /// and not its state
    pub evaluated_under: Option<super::AggregateErrors>,
    /// optional reservation covering `rows` from fallback evaluation (`read_back` /
    /// `evaluate_under`), declared last so `rows` drops strictly before credit returns
    pub lease: Option<sparkles_budget::MemoryLease>,
}

/// A single charge shared by every version that uses the same allocation.
#[doc(hidden)]
#[derive(Debug)]
pub struct PublishedBytes {
    total: Arc<AtomicU64>,
    bytes: u64,
    memory: Option<sparkles_budget::MemoryLease>,
}

impl PublishedBytes {
    pub fn new(
        total: &Arc<AtomicU64>,
        bytes: u64,
        memory: Option<sparkles_budget::MemoryLease>,
    ) -> Self {
        total.fetch_add(bytes, Ordering::Relaxed);
        Self {
            total: total.clone(),
            bytes,
            memory,
        }
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

impl Drop for PublishedBytes {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, Ordering::Relaxed);
        if let Some(memory) = self.memory.take() {
            crate::view_contract::operation::Operation::release_publication(memory);
        }
    }
}

/// The most rows one page of a published [`ViewTable`] holds.
pub const VIEW_PAGE_ROWS: usize = 1024;

/// The bytes an `Arc` adds in front of its value (strong and weak counts).
const ARC_HEADER: usize = 16;

/// A page of an immutable view table: the ids and multiplicities of up to
/// [`VIEW_PAGE_ROWS`] consecutive rows. Versions share unchanged pages through `Arc`,
/// so a page's charge returns only when the last version that holds it drops.
#[derive(Debug, Default)]
pub struct ViewPage {
    ids: Box<[Id]>,
    weights: Box<[i64]>,
    /// Sum of the page's positive weights, saturating.
    total_rows: u64,
    #[doc(hidden)]
    pub published: Option<PublishedBytes>,
}

/// The rows of a [`ViewPage`] while they are written.
#[derive(Debug, Default)]
pub struct ViewPageBuilder {
    ids: Vec<Id>,
    weights: Vec<i64>,
    total_rows: u64,
}

impl ViewPageBuilder {
    /// An empty page with room for exactly `rows` rows of `width` ids.
    pub fn with_capacity(width: usize, rows: usize) -> Self {
        Self {
            ids: Vec::with_capacity(rows * width),
            weights: Vec::with_capacity(rows),
            total_rows: 0,
        }
    }

    pub fn push(&mut self, ids: &[Id], weight: i64) {
        self.ids.extend_from_slice(ids);
        self.weights.push(weight);
        if weight > 0 {
            self.total_rows = self.total_rows.saturating_add(weight as u64);
        }
    }

    pub fn len(&self) -> usize {
        self.weights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.weights.is_empty()
    }

    /// The finished page. A builder filled to its capacity keeps its allocations.
    pub fn finish(self) -> ViewPage {
        ViewPage {
            ids: self.ids.into_boxed_slice(),
            weights: self.weights.into_boxed_slice(),
            total_rows: self.total_rows,
            published: None,
        }
    }
}

impl ViewPage {
    pub fn len(&self) -> usize {
        self.weights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.weights.is_empty()
    }

    /// The ids and multiplicity of row `index` of the page, `width` ids wide.
    pub fn row(&self, width: usize, index: usize) -> (&[Id], i64) {
        let start = index * width;
        (&self.ids[start..start + width], self.weights[index])
    }

    /// The copies of the page's rows.
    pub fn copies(&self) -> u64 {
        self.total_rows
    }

    /// The bytes a page of `rows` rows of `width` ids retains once shared, including
    /// its `Arc` header.
    pub fn bytes_for(width: usize, rows: usize) -> u64 {
        (ARC_HEADER
            + std::mem::size_of::<Self>()
            + rows * width * std::mem::size_of::<Id>()
            + rows * std::mem::size_of::<i64>()) as u64
    }

    /// The bytes the shared page retains, including its `Arc` header.
    pub fn retained_bytes(&self) -> u64 {
        (ARC_HEADER
            + std::mem::size_of::<Self>()
            + std::mem::size_of_val::<[Id]>(&self.ids)
            + std::mem::size_of_val::<[i64]>(&self.weights)) as u64
    }

    fn published_bytes(&self) -> u64 {
        self.published.as_ref().map_or(0, PublishedBytes::bytes)
    }
}

/// A sequential reader's place in a [`ViewTable`]: a page and a row of that page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewPos {
    page: usize,
    at: usize,
}

/// The row ids and multiplicities of one immutable view version, as a sequence of
/// shared pages. A version made from another copies only the pages a change touches and
/// shares the rest, so a small change to a large view copies a bounded number of rows
/// and the page list.
#[derive(Debug, Default)]
pub struct ViewTable {
    pub width: usize,
    pages: Vec<Arc<ViewPage>>,
    /// The first row of each page when some page other than the last holds fewer than
    /// [`VIEW_PAGE_ROWS`] rows, and empty when every page is full except the last.
    starts: Box<[usize]>,
    len: usize,
    /// Sum of positive weights across all rows.
    pub total_rows: u64,
    /// Bytes the pages retain, summed when the table is made.
    page_bytes: u64,
    /// Charges of the pages, summed when the table is made.
    page_published: u64,
    /// The charge of the table itself and its page list. Each page carries its own.
    #[doc(hidden)]
    pub published: Option<PublishedBytes>,
}

impl ViewTable {
    /// A table of `width` ids per row over `pages`, which are non-empty. The page list
    /// keeps its capacity, so a caller that sized it exactly has the bytes of
    /// [`Self::spine_bytes_for`].
    pub fn from_pages(width: usize, pages: Vec<Arc<ViewPage>>) -> Self {
        let mut len = 0usize;
        let mut total_rows = 0u64;
        let mut page_bytes = 0u64;
        let mut page_published = 0u64;
        let mut uniform = true;
        let last = pages.len().saturating_sub(1);
        for (i, page) in pages.iter().enumerate() {
            debug_assert!(!page.is_empty(), "a view table page is never empty");
            if i < last && page.len() != VIEW_PAGE_ROWS {
                uniform = false;
            }
            len += page.len();
            total_rows = total_rows.saturating_add(page.total_rows);
            page_bytes = page_bytes.saturating_add(page.retained_bytes());
            page_published = page_published.saturating_add(page.published_bytes());
        }
        let starts = if uniform {
            Box::default()
        } else {
            let mut at = 0usize;
            pages
                .iter()
                .map(|page| {
                    let start = at;
                    at += page.len();
                    start
                })
                .collect()
        };
        Self {
            width,
            pages,
            starts,
            len,
            total_rows,
            page_bytes,
            page_published,
            published: None,
        }
    }

    /// Whether a table over pages of these lengths keeps the first row of each page.
    pub fn needs_starts(page_lens: impl IntoIterator<Item = usize>) -> bool {
        let mut lens = page_lens.into_iter().peekable();
        while let Some(len) = lens.next() {
            if lens.peek().is_some() && len != VIEW_PAGE_ROWS {
                return true;
            }
        }
        false
    }

    /// The bytes of a table's own allocation and its page lists for `pages` pages, the
    /// pages themselves excluded.
    pub fn spine_bytes_for(pages: usize, starts: bool) -> u64 {
        (std::mem::size_of::<Self>()
            + pages * std::mem::size_of::<Arc<ViewPage>>()
            + if starts {
                pages * std::mem::size_of::<usize>()
            } else {
                0
            }) as u64
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn pages(&self) -> &[Arc<ViewPage>] {
        &self.pages
    }

    /// The first row of page `page`.
    pub fn page_start(&self, page: usize) -> usize {
        if self.starts.is_empty() {
            page * VIEW_PAGE_ROWS
        } else {
            self.starts[page]
        }
    }

    /// The page holding row `index` and the row's place in it.
    pub fn locate(&self, index: usize) -> (usize, usize) {
        if self.starts.is_empty() {
            (index / VIEW_PAGE_ROWS, index % VIEW_PAGE_ROWS)
        } else {
            let page = self.starts.partition_point(|&s| s <= index) - 1;
            (page, index - self.starts[page])
        }
    }

    pub fn row(&self, index: usize) -> (&[Id], i64) {
        assert!(index < self.len, "view table row {index} out of bounds");
        let (page, at) = self.locate(index);
        self.pages[page].row(self.width, at)
    }

    /// The row at `pos` with its multiplicity, advancing `pos` to the next row, or
    /// `None` once every row is read. A sequential read stays on a page until its last
    /// row, so it never searches the page starts.
    pub fn next_row(&self, pos: &mut ViewPos) -> Option<(&[Id], i64)> {
        let page = self.pages.get(pos.page)?;
        let row = page.row(self.width, pos.at);
        pos.at += 1;
        if pos.at == page.len() {
            pos.page += 1;
            pos.at = 0;
        }
        Some(row)
    }

    /// The row at `pos` with its multiplicity, which a call leaves where it is.
    fn peek_row(&self, pos: ViewPos) -> Option<(&[Id], i64)> {
        let page = self.pages.get(pos.page)?;
        Some(page.row(self.width, pos.at))
    }

    /// Whether a read at `pos` has passed the last row.
    pub fn read_all(&self, pos: ViewPos) -> bool {
        pos.page >= self.pages.len()
    }

    /// The rows in order with their multiplicities.
    pub fn iter(&self) -> impl Iterator<Item = (&[Id], i64)> + '_ {
        let width = self.width;
        self.pages
            .iter()
            .flat_map(move |page| (0..page.len()).map(move |i| page.row(width, i)))
    }

    /// Bytes of the table's own allocation and page lists, the pages excluded.
    pub fn spine_bytes(&self) -> u64 {
        (std::mem::size_of::<Self>()
            + self.pages.capacity() * std::mem::size_of::<Arc<ViewPage>>()
            + std::mem::size_of_val::<[usize]>(&self.starts)) as u64
    }

    /// Bytes the table retains with every page, shared pages included.
    pub fn retained_bytes(&self) -> u64 {
        self.spine_bytes().saturating_add(self.page_bytes)
    }

    /// The charges of the table and of every page it holds, shared pages included.
    pub fn published_bytes(&self) -> u64 {
        self.published
            .as_ref()
            .map_or(0, PublishedBytes::bytes)
            .saturating_add(self.page_published)
    }
}

/// An immutable, shared result of a view at one commit, with its frozen term table and
/// snapshot so streaming cursors read it batch by batch without holding the view's lock
/// or copying its rows.
#[derive(Clone)]
pub struct ViewVersion {
    pub columns: Arc<[String]>,
    pub commit: u64,
    pub snap: Arc<crate::store::Snapshot>,
    pub terms: Arc<ViewTerms>,
    pub table: Arc<ViewTable>,
    pub evaluated_under: Option<super::AggregateErrors>,
    #[doc(hidden)]
    pub published: Option<Arc<PublishedBytes>>,
    #[doc(hidden)]
    pub published_columns: Option<Arc<PublishedBytes>>,
}

impl std::fmt::Debug for ViewVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewVersion")
            .field("columns", &self.columns)
            .field("commit", &self.commit)
            .field("rows", &self.table.len())
            .field("evaluated_under", &self.evaluated_under)
            .finish()
    }
}

impl ViewVersion {
    #[doc(hidden)]
    pub fn published_bytes(&self) -> u64 {
        self.published.as_deref().map_or(0, PublishedBytes::bytes)
            + self
                .published_columns
                .as_deref()
                .map_or(0, PublishedBytes::bytes)
            + self.table.published_bytes()
            + self.terms.published_bytes()
    }

    /// Decode a caller-owned copy of all rows. The runtime's checked read
    /// path admits its own decoded copy separately from this shared version.
    pub fn to_view_rows(&self) -> ViewRows {
        let mut rows = Vec::with_capacity(self.table.len());
        for (ids, w) in self.table.iter() {
            let terms = ids
                .iter()
                .map(|&id| self.terms.term(&self.snap, id))
                .collect();
            rows.push((terms, w));
        }
        ViewRows {
            columns: self.columns.to_vec(),
            rows,
            commit: self.commit,
            evaluated_under: self.evaluated_under,
            lease: None,
        }
    }

    /// Size of a published version, including Arc headers. Frozen term tables may
    /// share individual keys with other tables and the circuit.
    pub fn retained_bytes(&self) -> u64 {
        let published = self.published_bytes();
        if published != 0 {
            return published;
        }
        let cols = self.columns.len() * std::mem::size_of::<String>()
            + self.columns.iter().map(String::capacity).sum::<usize>();
        (std::mem::size_of::<Self>() + cols + 64) as u64
            + self.terms.retained_bytes()
            + self.table.retained_bytes()
    }
}

/// A shared view version at a newer commit paired with the admitted net changes since
/// `commit`, streamed without copying the version's rows.
pub struct RewoundView {
    pub version: Arc<ViewVersion>,
    pub commit: u64,
    /// Rows added since `commit` (positive net delta), subtracted while scanning `version`.
    pub added: FxHashMap<Vec<Option<Term>>, i64>,
    /// Rows removed since `commit` (stored with positive weights), emitted after `version`.
    pub removed: Vec<(Vec<Option<Term>>, i64)>,
    /// How an ordered view's rows at `commit` stand among those of `version`. `added` and
    /// `removed` are empty beside it.
    pub order: Option<OrderedRewind>,
}

/// The rows of an ordered view at an earlier commit against a newer version's: the
/// copies of the version that the commit does not have, and those it has besides them.
/// The copies both have keep their relative order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderedRewind {
    /// the first position in the version and the number of copies, in ascending order
    pub dropped: Vec<(u64, u64)>,
    /// the first position at the commit, the number of copies and the row, in ascending
    /// order
    pub restored: Vec<(u64, u64, Vec<Option<Term>>)>,
}

/// Where a read of an ordered view at an earlier commit stands.
#[derive(Clone, Copy, Debug, Default)]
pub struct RewindPos {
    table: ViewPos,
    /// the copies of the version's current row already passed
    used: u64,
    /// the copies of the version already passed
    version_at: u64,
    /// the copies already read
    read: u64,
    dropped: usize,
    restored: usize,
}

/// A run of equal rows of an ordered view at an earlier commit.
pub enum RewindRow<'a> {
    Stored(&'a [Id], u64),
    Restored(&'a [Option<Term>], u64),
}

impl OrderedRewind {
    /// The next run of rows in the order of the commit.
    pub fn next<'a>(&'a self, table: &'a ViewTable, pos: &mut RewindPos) -> Option<RewindRow<'a>> {
        loop {
            let restored = self.restored.get(pos.restored);
            let stored = table.peek_row(pos.table);
            if let Some((at, n, row)) = restored
                && (*at <= pos.read || stored.is_none())
            {
                pos.restored += 1;
                pos.read += n;
                return Some(RewindRow::Restored(row, *n));
            }
            let (ids, weight) = stored?;
            let mut n = (weight.max(0) as u64).saturating_sub(pos.used);
            let mut keep = true;
            if let Some(&(at, count)) = self.dropped.get(pos.dropped) {
                if at <= pos.version_at {
                    let left = (at + count).saturating_sub(pos.version_at);
                    keep = false;
                    n = n.min(left);
                    if n == left {
                        pos.dropped += 1;
                    }
                } else {
                    n = n.min(at - pos.version_at);
                }
            }
            if let Some((at, _, _)) = restored
                && keep
            {
                n = n.min(at - pos.read);
            }
            pos.used += n;
            pos.version_at += n;
            if pos.used >= weight.max(0) as u64 {
                table.next_row(&mut pos.table);
                pos.used = 0;
            }
            if keep && n > 0 {
                pos.read += n;
                return Some(RewindRow::Stored(ids, n));
            }
        }
    }

    /// Whether a read at `pos` has given every row.
    pub fn read_all(&self, table: &ViewTable, pos: &RewindPos) -> bool {
        table.read_all(pos.table) && pos.restored >= self.restored.len()
    }

    /// The most runs a read gives over a version of `rows` rows.
    pub fn most_runs(&self, rows: usize) -> usize {
        rows.saturating_add(self.dropped.len())
            .saturating_add(self.restored.len().saturating_mul(2))
    }

    /// The retained heap bytes of the two lists.
    pub fn retained_bytes(&self) -> u64 {
        let slots = self.dropped.capacity() * std::mem::size_of::<(u64, u64)>()
            + self.restored.capacity() * std::mem::size_of::<(u64, u64, Vec<Option<Term>>)>();
        let rows: u64 = self
            .restored
            .iter()
            .map(|(_, _, r)| row_retained_bytes(r))
            .sum();
        (slots as u64).saturating_add(rows)
    }
}

impl RewoundView {
    /// The rows of `version` as the view's rows at `commit`.
    pub fn unchanged(version: Arc<ViewVersion>, commit: u64) -> RewoundView {
        RewoundView {
            version,
            commit,
            added: FxHashMap::default(),
            removed: Vec::new(),
            order: None,
        }
    }

    /// Retained heap bytes of `added`, `removed` and `order` (the shared `version` is not
    /// owned by the query).
    pub fn retained_bytes(&self) -> u64 {
        let order = self.order.as_ref().map_or(0, OrderedRewind::retained_bytes);
        self.added_retained_bytes()
            .saturating_add(self.removed_retained_bytes())
            .saturating_add(order)
    }

    pub fn added_retained_bytes(&self) -> u64 {
        if self.added.capacity() == 0 {
            return 0;
        }
        let table = sparkles_budget::sizes::table_bytes(
            self.added.capacity(),
            std::mem::size_of::<(Vec<Option<Term>>, i64)>(),
        ) as u64;
        let rows: u64 = self.added.keys().map(row_retained_bytes).sum();
        table.saturating_add(rows)
    }

    pub fn removed_retained_bytes(&self) -> u64 {
        let slots = self.removed.capacity() * std::mem::size_of::<(Vec<Option<Term>>, i64)>();
        let rows: u64 = self
            .removed
            .iter()
            .map(|(r, _)| row_retained_bytes(r))
            .sum();
        (slots as u64).saturating_add(rows)
    }
}

/// The variables of `gp` in the order of its projection, or else in the order in which
/// its patterns bind them. A view's `LIMIT` without `ORDER BY` over `gp` compares its
/// rows column by column in this order.
pub fn limit_columns(gp: &GraphPattern) -> Vec<String> {
    match gp {
        GraphPattern::Project { variables, .. } => {
            variables.iter().map(|v| v.as_str().to_string()).collect()
        }
        GraphPattern::Distinct { inner }
        | GraphPattern::Reduced { inner }
        | GraphPattern::Slice { inner, .. }
        | GraphPattern::OrderBy { inner, .. } => limit_columns(inner),
        _ => {
            let mut out: Vec<String> = Vec::new();
            gp.on_in_scope_variable(|v| {
                if !out.iter().any(|x| x == v.as_str()) {
                    out.push(v.as_str().to_string());
                }
            });
            out
        }
    }
}

/// REDUCED, VALUES and LIMIT occurrences in the saved view query that the view's circuit
/// evaluates in its own way, which an evaluation of the query by the engine follows. The
/// keys identify nodes in that query's allocation and are never dereferenced.
#[derive(Clone, Debug, Default)]
pub struct ViewPatterns {
    #[doc(hidden)]
    pub native: rustc_hash::FxHashSet<usize>,
}

impl ViewPatterns {
    pub(crate) fn contains(&self, pattern: &GraphPattern) -> bool {
        self.native
            .contains(&(std::ptr::from_ref(pattern) as usize))
    }

    fn allocation_bytes(count: usize) -> u64 {
        let cap = sparkles_budget::sizes::table_grown(0, 0, count);
        (sparkles_budget::sizes::table_bytes(cap, std::mem::size_of::<usize>()) as u64)
            .saturating_add(std::mem::size_of::<Self>() as u64 + 128)
    }

    /// Remap recorded occurrences from `source` onto a structurally identical heap-pinned
    /// clone `cloned`, charging the projected hash set through `ctx` before allocating it.
    pub(super) fn project_retained(
        &self,
        source: &GraphPattern,
        cloned: &GraphPattern,
        ctx: &super::ctx::Ctx,
        admission: Option<&super::ctx::Charge<'_>>,
    ) -> Result<Option<(Self, u64, Option<super::ctx::RetainedCharge>)>> {
        if self.native.is_empty() {
            return Ok(None);
        }
        let mut count = 0usize;
        walk_gp_pair(source, cloned, &mut |s, _| {
            ctx.check()?;
            if self.contains(s) {
                count = count.saturating_add(1);
            }
            Ok(())
        })?;
        if count == 0 {
            return Ok(None);
        }
        let bytes = Self::allocation_bytes(count);
        let charge = ctx.retained_charge(bytes)?;
        if charge.is_none()
            && let Some(held) = admission
        {
            held.add(bytes)?;
        }
        let mut native = rustc_hash::FxHashSet::default();
        native
            .try_reserve(count)
            .map_err(|_| ctx.memory_exceeded(bytes))?;
        walk_gp_pair(source, cloned, &mut |s, c| {
            ctx.check()?;
            if self.contains(s) {
                native.insert(std::ptr::from_ref(c) as usize);
            }
            Ok(())
        })?;
        Ok(Some((Self { native }, bytes, charge)))
    }

    /// Checked variant of [`Self::project_retained`] that polls `preparation` and admits
    /// the projected set's storage before allocating it.
    pub(crate) fn project_checked(
        &self,
        source: &GraphPattern,
        cloned: &GraphPattern,
        preparation: &crate::access::Preparation,
    ) -> Result<Option<(Self, crate::access::Reservation)>> {
        if self.native.is_empty() {
            return Ok(None);
        }
        let mut count = 0usize;
        walk_gp_pair(source, cloned, &mut |s, _| {
            preparation.check()?;
            if self.contains(s) {
                count = count.saturating_add(1);
            }
            Ok(())
        })?;
        if count == 0 {
            return Ok(None);
        }
        let bytes = Self::allocation_bytes(count);
        let held = preparation.reserve(bytes)?;
        let mut native = rustc_hash::FxHashSet::default();
        native
            .try_reserve(count)
            .map_err(|_| preparation.exhausted())?;
        walk_gp_pair(source, cloned, &mut |s, c| {
            preparation.check()?;
            if self.contains(s) {
                native.insert(std::ptr::from_ref(c) as usize);
            }
            Ok(())
        })?;
        Ok(Some((Self { native }, held)))
    }
}

fn walk_gp_pair(
    source: &GraphPattern,
    cloned: &GraphPattern,
    visit: &mut impl FnMut(&GraphPattern, &GraphPattern) -> Result<()>,
) -> Result<()> {
    use spargebra::algebra::{AggregateExpression as A, GraphPattern as G, OrderExpression as O};
    visit(source, cloned)?;
    match (source, cloned) {
        (G::Bgp { .. }, G::Bgp { .. })
        | (G::Path { .. }, G::Path { .. })
        | (G::Values { .. }, G::Values { .. }) => Ok(()),
        (
            G::Join {
                left: sl,
                right: sr,
            },
            G::Join {
                left: cl,
                right: cr,
            },
        )
        | (
            G::Lateral {
                left: sl,
                right: sr,
            },
            G::Lateral {
                left: cl,
                right: cr,
            },
        )
        | (
            G::Union {
                left: sl,
                right: sr,
            },
            G::Union {
                left: cl,
                right: cr,
            },
        )
        | (
            G::Minus {
                left: sl,
                right: sr,
            },
            G::Minus {
                left: cl,
                right: cr,
            },
        )
        | (
            G::SemiJoin {
                left: sl,
                right: sr,
            },
            G::SemiJoin {
                left: cl,
                right: cr,
            },
        )
        | (
            G::AntiJoin {
                left: sl,
                right: sr,
            },
            G::AntiJoin {
                left: cl,
                right: cr,
            },
        ) => {
            walk_gp_pair(sl, cl, visit)?;
            walk_gp_pair(sr, cr, visit)
        }
        (
            G::LeftJoin {
                left: sl,
                right: sr,
                expression: se,
            },
            G::LeftJoin {
                left: cl,
                right: cr,
                expression: ce,
            },
        ) => {
            walk_gp_pair(sl, cl, visit)?;
            walk_gp_pair(sr, cr, visit)?;
            if let (Some(se), Some(ce)) = (se, ce) {
                walk_expr_pair(se, ce, visit)?;
            }
            Ok(())
        }
        (
            G::Filter {
                expr: se,
                inner: si,
            },
            G::Filter {
                expr: ce,
                inner: ci,
            },
        ) => {
            walk_gp_pair(si, ci, visit)?;
            walk_expr_pair(se, ce, visit)
        }
        (G::Graph { inner: si, .. }, G::Graph { inner: ci, .. })
        | (G::Project { inner: si, .. }, G::Project { inner: ci, .. })
        | (G::Distinct { inner: si }, G::Distinct { inner: ci })
        | (G::Reduced { inner: si }, G::Reduced { inner: ci })
        | (G::Slice { inner: si, .. }, G::Slice { inner: ci, .. })
        | (G::Service { inner: si, .. }, G::Service { inner: ci, .. }) => {
            walk_gp_pair(si, ci, visit)
        }
        (
            G::Extend {
                inner: si,
                expression: se,
                ..
            },
            G::Extend {
                inner: ci,
                expression: ce,
                ..
            },
        )
        | (
            G::Assign {
                inner: si,
                expression: se,
                ..
            },
            G::Assign {
                inner: ci,
                expression: ce,
                ..
            },
        )
        | (
            G::Unfold {
                inner: si,
                expression: se,
                ..
            },
            G::Unfold {
                inner: ci,
                expression: ce,
                ..
            },
        ) => {
            walk_gp_pair(si, ci, visit)?;
            walk_expr_pair(se, ce, visit)
        }
        (
            G::OrderBy {
                inner: si,
                expression: se,
            },
            G::OrderBy {
                inner: ci,
                expression: ce,
            },
        ) => {
            walk_gp_pair(si, ci, visit)?;
            for (so, co) in se.iter().zip(ce) {
                let (O::Asc(se) | O::Desc(se), O::Asc(ce) | O::Desc(ce)) = (so, co);
                walk_expr_pair(se, ce, visit)?;
            }
            Ok(())
        }
        (
            G::Group {
                inner: si,
                aggregates: sa,
                ..
            },
            G::Group {
                inner: ci,
                aggregates: ca,
                ..
            },
        ) => {
            walk_gp_pair(si, ci, visit)?;
            for ((_, sa), (_, ca)) in sa.iter().zip(ca) {
                match (sa, ca) {
                    (A::CountSolutions { .. }, A::CountSolutions { .. }) => {}
                    (A::FunctionCall { expr: se, .. }, A::FunctionCall { expr: ce, .. }) => {
                        walk_expr_pair(se, ce, visit)?;
                    }
                    (A::Call { args: sa, .. }, A::Call { args: ca, .. }) => {
                        for (se, ce) in sa.iter().zip(ca) {
                            walk_expr_pair(se, ce, visit)?;
                        }
                    }
                    (
                        A::Fold {
                            expr: se,
                            value: sv,
                            order: so,
                            ..
                        },
                        A::Fold {
                            expr: ce,
                            value: cv,
                            order: co,
                            ..
                        },
                    ) => {
                        walk_expr_pair(se, ce, visit)?;
                        if let (Some(sv), Some(cv)) = (sv, cv) {
                            walk_expr_pair(sv, cv, visit)?;
                        }
                        for (so, co) in so.iter().zip(co) {
                            let (O::Asc(se) | O::Desc(se), O::Asc(ce) | O::Desc(ce)) = (so, co);
                            walk_expr_pair(se, ce, visit)?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn walk_expr_pair(
    source: &spargebra::algebra::Expression,
    cloned: &spargebra::algebra::Expression,
    visit: &mut impl FnMut(&GraphPattern, &GraphPattern) -> Result<()>,
) -> Result<()> {
    use spargebra::algebra::Expression as E;
    match (source, cloned) {
        (E::Exists(sp), E::Exists(cp)) => walk_gp_pair(sp, cp, visit),
        (E::Or(sa, sb), E::Or(ca, cb))
        | (E::And(sa, sb), E::And(ca, cb))
        | (E::Equal(sa, sb), E::Equal(ca, cb))
        | (E::SameTerm(sa, sb), E::SameTerm(ca, cb))
        | (E::Greater(sa, sb), E::Greater(ca, cb))
        | (E::GreaterOrEqual(sa, sb), E::GreaterOrEqual(ca, cb))
        | (E::Less(sa, sb), E::Less(ca, cb))
        | (E::LessOrEqual(sa, sb), E::LessOrEqual(ca, cb))
        | (E::Add(sa, sb), E::Add(ca, cb))
        | (E::Subtract(sa, sb), E::Subtract(ca, cb))
        | (E::Multiply(sa, sb), E::Multiply(ca, cb))
        | (E::Divide(sa, sb), E::Divide(ca, cb)) => {
            walk_expr_pair(sa, ca, visit)?;
            walk_expr_pair(sb, cb, visit)
        }
        (E::UnaryPlus(sa), E::UnaryPlus(ca))
        | (E::UnaryMinus(sa), E::UnaryMinus(ca))
        | (E::Not(sa), E::Not(ca)) => walk_expr_pair(sa, ca, visit),
        (E::In(sa, sl), E::In(ca, cl)) => {
            walk_expr_pair(sa, ca, visit)?;
            for (se, ce) in sl.iter().zip(cl) {
                walk_expr_pair(se, ce, visit)?;
            }
            Ok(())
        }
        (E::If(sa, sb, sc), E::If(ca, cb, cc)) => {
            walk_expr_pair(sa, ca, visit)?;
            walk_expr_pair(sb, cb, visit)?;
            walk_expr_pair(sc, cc, visit)
        }
        (E::Coalesce(sl), E::Coalesce(cl)) | (E::FunctionCall(_, sl), E::FunctionCall(_, cl)) => {
            for (se, ce) in sl.iter().zip(cl) {
                walk_expr_pair(se, ce, visit)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// A view that must be evaluated directly at the query's snapshot (expired
/// history or another `AggregateErrors` reading), streamed as a child cursor charged to
/// the caller's query memory budget.
pub struct ViewRebuild {
    pub columns: Arc<[String]>,
    pub query: Arc<Query>,
    pub snap: Arc<crate::store::Snapshot>,
    pub access: Option<Arc<GraphAccess>>,
    pub deadline: Option<Instant>,
    pub max_memory_bytes: Option<u64>,
    pub union_default_graph: bool,
    pub patterns: Option<Arc<ViewPatterns>>,
    /// The solution column order used by the maintained CONSTRUCT template hash.
    pub template_columns: Option<Arc<[String]>>,
    pub inference: Option<Arc<Inference>>,
    pub aggregate_errors: super::AggregateErrors,
    pub commit: u64,
    pub evaluated_under: Option<super::AggregateErrors>,
    /// The view runtime's shared [`QueryPool`], so an unpooled caller running a
    /// streaming fallback rebuild still charges the runtime's pool.
    pub fallback_pool: Option<Arc<super::pool::QueryPool>>,
}

impl ViewRebuild {
    #[doc(hidden)]
    pub fn snapshot_bytes(&self) -> u64 {
        if self.union_default_graph == self.snap.union_default_graph {
            0
        } else {
            (std::mem::size_of::<crate::store::Snapshot>() + 16) as u64
        }
    }
}

/// The opened state of a streaming view read, held by the cursor with no view lock.
pub enum OpenedView {
    /// An immutable shared version owned by the view's circuit (current or stale read).
    Shared(Arc<ViewVersion>),
    /// An unshared version built specifically for this query, whose bytes were admitted.
    Owned(Arc<ViewVersion>),
    /// A shared version rewound to an earlier commit using admitted history deltas.
    Rewound(RewoundView),
    /// A view evaluated directly at the query's snapshot as a child cursor.
    Rebuild(Box<ViewRebuild>),
    /// Predecoded rows admitted by a streaming source before allocation.
    Rows(ViewRows),
}

/// Parameters for opening a streaming view read.
pub struct ViewOpen<'a> {
    pub read: ViewRead<'a>,
}

fn term_heap_bytes(t: &Term) -> usize {
    match t {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => {
            let mut bytes = l.value().len();
            if let Some(lang) = l.language() {
                bytes += lang.len();
            } else if l.datatype() != oxrdf::vocab::xsd::STRING {
                bytes += l.datatype().as_str().len();
            }
            bytes
        }
        Term::Triple(t) => {
            let subj = match &t.subject {
                oxrdf::NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                oxrdf::NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
            };
            std::mem::size_of::<oxrdf::Triple>()
                + subj
                + t.predicate.as_str().len()
                + term_heap_bytes(&t.object)
        }
    }
}

/// Retained heap bytes of one decoded view row: its backing `Option<Term>` slice plus
/// out-of-line heap bytes owned by its terms.
#[allow(clippy::ptr_arg, reason = "the capacity of the row is what it keeps")]
pub fn row_retained_bytes(row: &Vec<Option<Term>>) -> u64 {
    let slots = row.capacity() * std::mem::size_of::<Option<Term>>();
    let terms: usize = row.iter().flatten().map(term_heap_bytes).sum();
    (slots + terms) as u64
}

/// Retained heap bytes of a [`ViewRows`] payload.
pub fn view_rows_retained_bytes(rows: &ViewRows) -> u64 {
    let cols = rows.columns.capacity() * std::mem::size_of::<String>()
        + rows.columns.iter().map(String::capacity).sum::<usize>();
    let entries = rows.rows.capacity() * std::mem::size_of::<(Vec<Option<Term>>, i64)>();
    let cells: u64 = rows.rows.iter().map(|(r, _)| row_retained_bytes(r)).sum();
    (std::mem::size_of::<ViewRows>() + cols + entries) as u64 + cells
}

/// What answers `SERVICE view:read`: a dataset's views.
pub trait ViewSource: Send + Sync + std::fmt::Debug {
    /// Return support only after checking access to the underlying facts.
    fn support_rows(
        &self,
        _open: &ViewOpen<'_>,
        _triple: Option<&oxrdf::Triple>,
        _check: &dyn Fn() -> Result<()>,
        _admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<ViewRows> {
        Err(bad("this source does not provide witnesses"))
    }
    fn read_view(&self, r: &ViewRead<'_>) -> Result<ViewRows>;

    /// Like [`read_view`](Self::read_view), polling `check` cooperatively while waiting
    /// so eager queries honor cancellation alongside deadlines. A fallback that runs
    /// nested SPARQL can obtain the caller's cancellation flags from `cancellation`.
    fn read_view_with_check(
        &self,
        r: &ViewRead<'_>,
        _check: &dyn Fn() -> Result<()>,
        _cancellation: &dyn Fn() -> crate::task::Cancellation,
    ) -> Result<ViewRows> {
        self.read_view(r)
    }

    /// Whether this source implements preadmitted streaming opens for cursors.
    fn streams_views(&self) -> bool {
        false
    }
    /// Open a view for streaming batch-by-batch reads without holding the view's lock
    /// or decoding its whole result upfront.
    ///
    /// `check` polls query cancellation, deadlines and memory failures while waiting,
    /// rewinding history or rebuilding. `admit` reserves query memory for any state
    /// allocated for this read before allocation.
    fn open_view(
        &self,
        _open: &ViewOpen<'_>,
        _check: &dyn Fn() -> Result<()>,
        _admit: &mut dyn FnMut(u64) -> Result<()>,
    ) -> Result<OpenedView> {
        Err(Error::Unsupported(
            "this view source only supports eager reads".into(),
        ))
    }
    /// The reading of errors in aggregates that view `name` keeps, `None` when the
    /// source does not say or has no such view. Planning reads it to note, also under
    /// EXPLAIN, a read that evaluates the view's query instead of its state. A source
    /// answers by `deadline`, the query's, or not at all.
    fn view_reading(
        &self,
        _name: &str,
        _deadline: Option<std::time::Instant>,
    ) -> Option<super::AggregateErrors> {
        None
    }
}

/// The warning of a read of view `name` under the reader's reading `m`, which is not
/// the view's.
pub(super) fn evaluated(name: &str, m: super::AggregateErrors) -> super::ctx::PlanWarning {
    super::ctx::PlanWarning {
        code: "view-evaluated",
        message: format!(
            "the view {name:?} keeps another reading of aggregate errors, so its query is evaluated under {m}"
        ),
    }
}

#[derive(Clone, Debug)]
pub struct ViewSpec {
    pub support: bool,
    pub triple: Option<oxrdf::Triple>,
    pub name: String,
    /// each bound variable and the view column it reads
    pub bind: Vec<(String, VarId)>,
    pub commit: Option<VarId>,
    pub allow_stale: bool,
}

pub(super) fn bad(msg: impl Into<String>) -> Error {
    Error::invalid(format!("SERVICE view:read: {}", msg.into()))
}

/// Plan `SERVICE view:read { … }`.
pub(super) fn view_leaf(
    p: &Planner<'_>,
    service: &NamedNodePattern,
    inner: &GraphPattern,
) -> Result<Node> {
    let GraphPattern::Bgp { patterns } = inner else {
        return Err(bad("the block holds view: properties of one subject"));
    };
    let why = matches!(service, NamedNodePattern::NamedNode(n) if n.as_str()==WHY);
    let mut spec = ViewSpec {
        support: why,
        triple: None,
        name: String::new(),
        bind: Vec::new(),
        commit: None,
        allow_stale: false,
    };
    let mut subject: Option<&TermPattern> = None;
    for t in patterns {
        if subject.is_some_and(|s| s != &t.subject) {
            return Err(bad("every property belongs to one subject"));
        }
        subject = Some(&t.subject);
        let NamedNodePattern::NamedNode(pred) = &t.predicate else {
            return Err(bad("a property cannot be a variable"));
        };
        let Some(local) = pred.as_str().strip_prefix(NS) else {
            return Err(bad(format!("unknown property {pred}")));
        };
        match local {
            "name" => match &t.object {
                TermPattern::Literal(l) => spec.name = l.value().to_string(),
                _ => return Err(bad("view:name takes a string")),
            },
            "triple" if why && spec.triple.is_none() => {
                let TermPattern::Triple(triple) = &t.object else {
                    return Err(bad("view:triple takes a ground triple term"));
                };
                spec.triple = Some(
                    oxrdf::Triple::try_from(*triple.clone())
                        .map_err(|_| bad("view:triple takes a ground triple term"))?,
                );
            }
            "witness" | "supportSubject" | "supportPredicate" | "supportObject"
            | "supportGraph" | "support" | "witnessesTruncated" | "count" => {
                let TermPattern::Variable(v) = &t.object else {
                    return Err(bad("support properties take variables"));
                };
                spec.support = true;
                spec.bind.push((format!("@{local}"), p.ctx.var(v.as_str())));
            }
            "bind" => match &t.object {
                TermPattern::Variable(v) => spec
                    .bind
                    .push((v.as_str().to_string(), p.ctx.var(v.as_str()))),
                _ => return Err(bad("view:bind takes variables")),
            },
            "commit" => match &t.object {
                TermPattern::Variable(v) => spec.commit = Some(p.ctx.var(v.as_str())),
                _ => return Err(bad("view:commit takes a variable")),
            },
            "allowStale" => match &t.object {
                TermPattern::Literal(l) => {
                    spec.allow_stale = l.value() == "true" || l.value() == "1"
                }
                _ => return Err(bad("view:allowStale takes a boolean")),
            },
            other => return Err(bad(format!("unknown property view:{other}"))),
        }
    }
    if why && spec.triple.is_none() {
        return Err(bad("view:why requires view:triple"));
    }
    if spec.name.is_empty() {
        return Err(bad("view:name is required"));
    }
    let mut vars: Vec<VarId> = spec.bind.iter().map(|b| b.1).collect();
    if let Some(c) = spec.commit {
        vars.push(c);
    }
    if spec.support && vars.iter().enumerate().any(|(i, v)| vars[..i].contains(v)) {
        return Err(bad("support properties need distinct variables"));
    }
    vars.dedup();
    // a read under another reading than the view's evaluates the view's query
    let reading = p.ctx.aggregate_errors;
    if let Some(views) = &p.ctx.views
        && views
            .view_reading(&spec.name, p.ctx.current_deadline())
            .is_some_and(|m| m != reading)
    {
        p.ctx.warn(evaluated(&spec.name, reading));
    }
    let desc = format!("view {:?}", spec.name);
    let mut n = Node::leaf(Kind::ViewRead(Box::new(spec)), vars, 1000.0, desc);
    // a view's columns can be unbound
    n.certain.clear();
    Ok(n)
}

/// Return the dataset's view source or the standard `view-not-found` error.
pub(super) fn require_source<'a>(ctx: &'a Ctx, spec: &ViewSpec) -> Result<&'a Arc<dyn ViewSource>> {
    ctx.views.as_ref().ok_or_else(|| {
        crate::view_contract::error(
            "view-not-found",
            format!("no view {:?}: views are not available here", spec.name),
        )
    })
}

/// Build a [`ViewRead`] request from the active query context and view specification.
pub(super) fn build_read<'a>(
    ctx: &'a Ctx,
    spec: &'a ViewSpec,
    memory_parent: MemoryParentFn<'a>,
) -> ViewRead<'a> {
    ViewRead {
        name: &spec.name,
        at: ctx.snap.commit,
        snap: Some(&ctx.snap),
        allow_stale: spec.allow_stale,
        caller: ctx.graphs.as_ref(),
        deadline: ctx.current_deadline(),
        aggregate_errors: Some(ctx.aggregate_errors),
        memory_parent: Some(memory_parent),
        memory_pool: ctx.grant().map(|g| g.pool()),
        max_memory_bytes: (ctx.mem_limit != u64::MAX).then_some(ctx.mem_limit),
    }
}

/// Verify that every column named in `spec.bind` exists in `view_columns` and return the
/// view column index for each output variable in `vars`.
pub(super) fn validate_and_map_columns(
    spec: &ViewSpec,
    vars: &[VarId],
    view_columns: &[String],
) -> Result<Vec<Option<usize>>> {
    for (name, _) in &spec.bind {
        if !view_columns.iter().any(|c| c == name) {
            return Err(bad(format!(
                "the view {:?} has no column ?{name} (its columns: {})",
                spec.name,
                view_columns
                    .iter()
                    .map(|c| format!("?{c}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            )));
        }
    }
    Ok(vars
        .iter()
        .map(|v| {
            spec.bind
                .iter()
                .find(|b| b.1 == *v)
                .and_then(|b| view_columns.iter().position(|c| *c == b.0))
        })
        .collect())
}

/// Encode a view's commit number as an inline integer ID.
#[inline]
pub(super) fn commit_id(commit: u64) -> Id {
    Id::from_i64(commit as i64).unwrap_or(Id::UNDEF)
}

/// Intern one decoded view row's terms into `dst`, filling `commit_var` with `commit_id`.
#[inline]
pub(super) fn fill_row_from_terms(
    ctx: &Ctx,
    vars: &[VarId],
    cols: &[Option<usize>],
    commit_var: Option<VarId>,
    commit_id: Id,
    terms: &[Option<Term>],
    dst: &mut [Id],
) {
    for ((out, v), col) in dst.iter_mut().zip(vars).zip(cols) {
        *out = match col {
            Some(i) => terms[*i].as_ref().map_or(Id::UNDEF, |t| ctx.intern_term(t)),
            None if Some(*v) == commit_var => commit_id,
            None => Id::UNDEF,
        };
    }
}

/// A provider read counts once in addition to the executor node. A
/// rebuild already counted its work in the child query.
pub(super) fn record_read(ctx: &Ctx, rows: usize, rebuilt: bool) -> Result<()> {
    if !rebuilt {
        ctx.produced(rows)?;
    }
    Ok(())
}

/// Expand only the copies admitted by the caller, polling even when a
/// provider represents the entire answer with one weighted row.
pub(super) fn repeat_row(
    ctx: &Ctx,
    table: &mut Table,
    ids: &[Id],
    mut copies: usize,
) -> Result<()> {
    while copies != 0 {
        ctx.check()?;
        let n = copies.min(256);
        for _ in 0..n {
            table.push_row(ids);
        }
        copies -= n;
    }
    Ok(())
}

/// Read the view's rows into a paid table of `vars`.
pub(super) fn run<'a>(
    ctx: &'a Ctx,
    spec: &ViewSpec,
    vars: &[VarId],
    sorted: &[VarId],
) -> Result<Materialized<'a>> {
    if ctx
        .read_source
        .as_ref()
        .is_some_and(crate::store::BoundReadSource::is_txn)
    {
        return Err(Error::Unsupported(
            "view providers are not supported on a scoped transaction view".into(),
        ));
    }
    let source = require_source(ctx, spec)?;
    let get_parent = || ctx.memory_parent();
    let cancellation = || {
        let primary = crate::task::Cancellation::from_flags([ctx.cancel.clone()]);
        match &ctx.cancellation {
            Some(other) => primary.combine(other),
            None => primary,
        }
    };
    let read = build_read(ctx, spec, &get_parent);
    let charge = ctx.charge(0)?;
    let rows = if spec.support {
        source.support_rows(
            &ViewOpen { read },
            spec.triple.as_ref(),
            &|| ctx.check(),
            &mut |bytes| charge.resize(bytes),
        )?
    } else {
        source.read_view_with_check(&read, &|| ctx.check(), &cancellation)?
    };
    if let Some(m) = rows.evaluated_under {
        ctx.warn(evaluated(&spec.name, m));
    }
    let cols = validate_and_map_columns(spec, vars, &rows.columns)?;
    let commit = commit_id(rows.commit);
    let mut t = Materialized::empty_fast(ctx, vars, sorted)?;
    let mut ids = vec![Id::UNDEF; vars.len()];
    for (row, n) in &rows.rows {
        ctx.check()?;
        fill_row_from_terms(ctx, vars, &cols, spec.commit, commit, row, &mut ids);
        let copies = usize::try_from((*n).max(0))
            .map_err(|_| Error::invalid("view multiplicity overflow"))?;
        let total = t
            .table
            .len
            .checked_add(copies)
            .ok_or_else(|| Error::invalid("view row count overflow"))?;
        ctx.check_rows(total)?;
        t.reserve_rows(ctx, total)?;
        repeat_row(ctx, &mut t.table, &ids, copies)?;
    }
    record_read(ctx, t.table.len, false)?;
    Ok(t)
}
