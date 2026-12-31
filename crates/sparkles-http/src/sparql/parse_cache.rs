//! Bounded immutable parsed-algebra cache for HTTP SPARQL query entry.
//!
//! Caches only immutable, depth-checked [`sparkles::sparql::ParsedQuery`] instances keyed
//! by every parse-affecting input (exact query text, base IRI, configured prefixes, and
//! syntax flags). All per-request execution semantics (initial/list bindings, protocol
//! dataset graphs, graph access control, extensions, reasoning, snapshot, timeouts, and
//! memory admission) stay strictly outside the cache.

use parking_lot::Mutex;
#[cfg(test)]
use sparkles::sparql::QueryResult;
use sparkles::sparql::{
    CursorOptions, ExecutionMode, Failed, ParsedQuery, QueryExecution, QueryOptions,
};
use sparkles::store::Snapshot;
use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

/// Maximum cached parsed queries before LRU eviction.
pub(crate) const MAX_ENTRIES: usize = 1024;

/// Maximum accounted bytes across all cached keys and estimated ASTs (8 MiB).
pub(crate) const MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Maximum UTF-8 query text length eligible for caching (64 KiB).
pub(crate) const MAX_QUERY_BYTES: usize = 64 * 1024;

/// Default syntax/dialect flag value for standard HTTP SPARQL queries.
pub(crate) const DEFAULT_SYNTAX_FLAGS: u32 = 0;

/// Global bounded parsed-algebra cache shared by HTTP SPARQL query entry points.
pub(crate) static PARSE_CACHE: LazyLock<ParseCache> =
    LazyLock::new(|| ParseCache::new(MAX_ENTRIES, MAX_TOTAL_BYTES, MAX_QUERY_BYTES));

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParseCacheKey {
    query: String,
    base_iri: Option<String>,
    prefixes: Vec<(String, String)>,
    syntax_flags: u32,
}

impl ParseCacheKey {
    fn matches(
        &self,
        query: &str,
        base_iri: Option<&str>,
        prefixes: &[(String, String)],
        syntax_flags: u32,
    ) -> bool {
        self.syntax_flags == syntax_flags
            && self.query == query
            && self.base_iri.as_deref() == base_iri
            && self.prefixes.as_slice() == prefixes
    }

    fn estimated_bytes(&self) -> usize {
        let mut bytes = std::mem::size_of::<Self>()
            .saturating_add(self.query.len())
            .saturating_add(self.base_iri.as_ref().map_or(0, String::len))
            .saturating_add(
                self.prefixes
                    .len()
                    .saturating_mul(std::mem::size_of::<(String, String)>()),
            );
        for (prefix, iri) in &self.prefixes {
            bytes = bytes.saturating_add(prefix.len()).saturating_add(iri.len());
        }
        bytes
    }
}

enum SlotBucket {
    One(usize),
    Many(Vec<usize>),
}

impl SlotBucket {
    fn push(&mut self, idx: usize) {
        match self {
            Self::One(existing) => {
                let first = *existing;
                *self = Self::Many(vec![first, idx]);
            }
            Self::Many(list) => list.push(idx),
        }
    }

    /// Remove `idx` from the bucket. Returns `true` if the bucket is now empty.
    fn remove(&mut self, idx: usize) -> bool {
        match self {
            Self::One(existing) => *existing == idx,
            Self::Many(list) => {
                if let Some(pos) = list.iter().position(|&x| x == idx) {
                    list.swap_remove(pos);
                }
                if list.len() == 1 {
                    let only = list[0];
                    *self = Self::One(only);
                    false
                } else {
                    list.is_empty()
                }
            }
        }
    }
}

struct Slot {
    hash: u64,
    key: ParseCacheKey,
    parsed: Arc<ParsedQuery>,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheStats {
    pub entries: usize,
    pub total_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub bypasses: u64,
    pub evictions: u64,
}

#[derive(Default)]
struct Inner {
    slots: Vec<Option<Slot>>,
    free: Vec<usize>,
    index: HashMap<u64, SlotBucket>,
    head: Option<usize>,
    tail: Option<usize>,
    len: usize,
    total_bytes: usize,
    hits: u64,
    misses: u64,
    bypasses: u64,
    evictions: u64,
}

impl Inner {
    fn find(
        &self,
        hash: u64,
        query: &str,
        base_iri: Option<&str>,
        prefixes: &[(String, String)],
        syntax_flags: u32,
    ) -> Option<usize> {
        let bucket = self.index.get(&hash)?;
        match bucket {
            SlotBucket::One(idx) => self
                .slots
                .get(*idx)
                .and_then(|s| s.as_ref())
                .filter(|s| s.key.matches(query, base_iri, prefixes, syntax_flags))
                .map(|_| *idx),
            SlotBucket::Many(list) => list.iter().copied().find(|&idx| {
                self.slots
                    .get(idx)
                    .and_then(|s| s.as_ref())
                    .is_some_and(|s| s.key.matches(query, base_iri, prefixes, syntax_flags))
            }),
        }
    }

    fn unlink(&mut self, idx: usize) {
        let (prev, next) = {
            let slot = self.slots[idx].as_mut().expect("linked slot present");
            let prev = slot.prev.take();
            let next = slot.next.take();
            (prev, next)
        };
        if let Some(p) = prev {
            self.slots[p].as_mut().expect("prev slot present").next = next;
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            self.slots[n].as_mut().expect("next slot present").prev = prev;
        } else {
            self.tail = prev;
        }
    }

    fn push_front(&mut self, idx: usize) {
        let old_head = self.head;
        {
            let slot = self.slots[idx].as_mut().expect("slot present");
            slot.prev = None;
            slot.next = old_head;
        }
        if let Some(h) = old_head {
            self.slots[h].as_mut().expect("head slot present").prev = Some(idx);
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        self.unlink(idx);
        self.push_front(idx);
    }

    fn evict_lru(&mut self) -> Option<Slot> {
        let idx = self.tail?;
        self.unlink(idx);
        let slot = self.slots[idx].take().expect("tail slot present");
        self.free.push(idx);
        self.len -= 1;
        self.total_bytes = self.total_bytes.saturating_sub(slot.bytes);
        self.evictions += 1;
        if let Some(bucket) = self.index.get_mut(&slot.hash)
            && bucket.remove(idx)
        {
            self.index.remove(&slot.hash);
        }
        Some(slot)
    }

    fn insert_new(
        &mut self,
        hash: u64,
        key: ParseCacheKey,
        parsed: Arc<ParsedQuery>,
        bytes: usize,
        max_entries: usize,
        max_total_bytes: usize,
    ) -> Vec<Slot> {
        let mut evicted = Vec::new();
        while self.len >= max_entries || self.total_bytes.saturating_add(bytes) > max_total_bytes {
            let Some(dropped) = self.evict_lru() else {
                break;
            };
            evicted.push(dropped);
        }
        let slot = Slot {
            hash,
            key,
            parsed,
            bytes,
            prev: None,
            next: None,
        };
        let idx = if let Some(free_idx) = self.free.pop() {
            self.slots[free_idx] = Some(slot);
            free_idx
        } else {
            let idx = self.slots.len();
            self.slots.push(Some(slot));
            idx
        };
        self.len += 1;
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.push_front(idx);
        match self.index.get_mut(&hash) {
            Some(bucket) => bucket.push(idx),
            None => {
                self.index.insert(hash, SlotBucket::One(idx));
            }
        }
        evicted
    }
}

/// Bounded LRU cache of immutable parsed SPARQL algebras.
pub(crate) struct ParseCache {
    max_entries: usize,
    max_total_bytes: usize,
    max_query_bytes: usize,
    hasher: RandomState,
    inner: Mutex<Inner>,
}

impl ParseCache {
    pub(crate) fn new(max_entries: usize, max_total_bytes: usize, max_query_bytes: usize) -> Self {
        Self {
            max_entries,
            max_total_bytes,
            max_query_bytes,
            hasher: RandomState::new(),
            inner: Mutex::new(Inner::default()),
        }
    }

    fn hash_parts(
        &self,
        query: &str,
        base_iri: Option<&str>,
        prefixes: &[(String, String)],
        syntax_flags: u32,
    ) -> u64 {
        let mut h = self.hasher.build_hasher();
        syntax_flags.hash(&mut h);
        query.hash(&mut h);
        base_iri.hash(&mut h);
        prefixes.len().hash(&mut h);
        for (k, v) in prefixes {
            k.hash(&mut h);
            v.hash(&mut h);
        }
        h.finish()
    }

    pub(crate) fn get_or_parse(
        &self,
        query: &str,
        base_iri: Option<&str>,
        prefixes: &[(String, String)],
        syntax_flags: u32,
    ) -> sparkles::Result<Arc<ParsedQuery>> {
        self.get_or_parse_with(query, base_iri, prefixes, syntax_flags, || {
            ParsedQuery::parse(query, base_iri, prefixes)
        })
    }

    pub(crate) fn get_or_parse_with<F>(
        &self,
        query: &str,
        base_iri: Option<&str>,
        prefixes: &[(String, String)],
        syntax_flags: u32,
        parse_fn: F,
    ) -> sparkles::Result<Arc<ParsedQuery>>
    where
        F: FnOnce() -> sparkles::Result<ParsedQuery>,
    {
        if self.max_entries == 0 || self.max_total_bytes == 0 || query.len() > self.max_query_bytes
        {
            self.inner.lock().bypasses += 1;
            return parse_fn().map(Arc::new);
        }

        let hash = self.hash_parts(query, base_iri, prefixes, syntax_flags);

        {
            let mut inner = self.inner.lock();
            if let Some(idx) = inner.find(hash, query, base_iri, prefixes, syntax_flags) {
                inner.move_to_front(idx);
                inner.hits += 1;
                let parsed = inner.slots[idx]
                    .as_ref()
                    .expect("hit slot present")
                    .parsed
                    .clone();
                return Ok(parsed);
            }
            inner.misses += 1;
        }

        // Parse outside the lock so concurrent requests never serialize on parsing.
        // Parse errors are never cached so exact diagnostics are always returned.
        let parsed = Arc::new(parse_fn()?);

        let key = ParseCacheKey {
            query: query.to_string(),
            base_iri: base_iri.map(str::to_string),
            prefixes: prefixes.to_vec(),
            syntax_flags,
        };
        let entry_bytes = key
            .estimated_bytes()
            .saturating_add(parsed.estimated_bytes())
            .saturating_add(std::mem::size_of::<Slot>());

        if entry_bytes > self.max_total_bytes {
            return Ok(parsed);
        }

        // Drop any evicted entries outside the lock.
        let (result, evicted) = {
            let mut inner = self.inner.lock();
            if let Some(idx) = inner.find(hash, query, base_iri, prefixes, syntax_flags) {
                inner.move_to_front(idx);
                let existing = inner.slots[idx]
                    .as_ref()
                    .expect("dedup slot present")
                    .parsed
                    .clone();
                (existing, Vec::new())
            } else {
                let evicted = inner.insert_new(
                    hash,
                    key,
                    parsed.clone(),
                    entry_bytes,
                    self.max_entries,
                    self.max_total_bytes,
                );
                (parsed, evicted)
            }
        };
        drop(evicted);
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn stats(&self) -> CacheStats {
        let inner = self.inner.lock();
        CacheStats {
            entries: inner.len,
            total_bytes: inner.total_bytes,
            hits: inner.hits,
            misses: inner.misses,
            bypasses: inner.bypasses,
            evictions: inner.evictions,
        }
    }
}

/// Parse `query` for `opts` through [`PARSE_CACHE`] when eligible (no `list_bindings`).
/// Returns `Ok(None)` when `list_bindings` are present, so the caller falls back to the
/// uncached text entry point that applies list bindings during parsing.
fn get_or_parse_for_http(
    query: &str,
    opts: &QueryOptions,
) -> sparkles::Result<Option<(Arc<ParsedQuery>, f64)>> {
    if !opts.list_bindings.is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let parsed = PARSE_CACHE.get_or_parse(
        query,
        opts.base_iri.as_deref(),
        &opts.prefixes,
        DEFAULT_SYNTAX_FLAGS,
    )?;
    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(Some((parsed, parse_ms)))
}

/// The algebra of `query` for `opts`, which a request's own parse then finds in the
/// cache. It leaves the list bindings out.
pub(crate) fn parsed(query: &str, opts: &QueryOptions) -> sparkles::Result<Arc<ParsedQuery>> {
    PARSE_CACHE.get_or_parse(
        query,
        opts.base_iri.as_deref(),
        &opts.prefixes,
        DEFAULT_SYNTAX_FLAGS,
    )
}

/// [`sparkles::sparql::query_with_plan`] using the bounded HTTP parsed-algebra cache.
#[cfg(test)]
pub(crate) fn query_with_plan_cached(
    snap: Arc<Snapshot>,
    query: &str,
    opts: &QueryOptions,
) -> std::result::Result<QueryResult, Box<Failed>> {
    match get_or_parse_for_http(query, opts)? {
        Some((parsed, parse_ms)) => {
            sparkles::sparql::query_parsed_with_plan(snap, &parsed, query, opts, parse_ms)
        }
        None => sparkles::sparql::query_with_plan(snap, query, opts),
    }
}

/// [`sparkles::sparql::query_execution_with_plan`] using the bounded HTTP parsed-algebra
/// cache.
pub(crate) fn query_execution_with_plan_cached(
    snap: Arc<Snapshot>,
    query: &str,
    opts: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
) -> std::result::Result<QueryExecution, Box<Failed>> {
    let started = Instant::now();
    match get_or_parse_for_http(query, opts)? {
        Some((parsed, parse_ms)) => sparkles::sparql::query_execution_parsed_with_plan(
            snap, &parsed, query, opts, cursor, mode, started, parse_ms,
        ),
        None => sparkles::sparql::query_execution_with_plan(snap, query, opts, cursor, mode),
    }
}

/// [`sparkles::sparql::query_execution`] using the bounded HTTP parsed-algebra cache.
pub(crate) fn query_execution_cached(
    snap: Arc<Snapshot>,
    query: &str,
    opts: &QueryOptions,
    cursor: &CursorOptions,
    mode: ExecutionMode,
) -> sparkles::Result<QueryExecution> {
    query_execution_with_plan_cached(snap, query, opts, cursor, mode).map_err(|f| f.error)
}

#[cfg(test)]
#[path = "parse_cache_tests.rs"]
mod tests;
