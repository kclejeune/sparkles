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
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use oxrdf::{NamedNode, Term};
    use serde_json::Value as J;
    use sparkles::access::{GraphAccess, GraphRule, Graphs};
    use sparkles::io::Source;
    use sparkles::store::{Store, StoreOptions};
    use sparkles_runtime::state::{AppState, DbType};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tower::ServiceExt;

    #[test]
    fn cache_hit_skips_reparsing() {
        let cache = ParseCache::new(16, 1024 * 1024, 64 * 1024);
        let parses = AtomicUsize::new(0);
        let q = "SELECT ?s ?p ?o WHERE { ?s ?p ?o }";

        let first = cache
            .get_or_parse_with(q, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(q, None, &[])
            })
            .unwrap();
        let second = cache
            .get_or_parse_with(q, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(q, None, &[])
            })
            .unwrap();

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(parses.load(Ordering::SeqCst), 1);
        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.hits, 1);
        assert!(stats.total_bytes > q.len());
    }

    #[test]
    fn key_isolates_base_iri_prefixes_and_syntax_flags() {
        let cache = ParseCache::new(32, 1024 * 1024, 64 * 1024);
        let parses = AtomicUsize::new(0);

        // 1. Differing base IRI on identical relative query text must never alias.
        let rel_q = "SELECT * WHERE { <item> ?p ?o }";
        let a = cache
            .get_or_parse_with(rel_q, Some("http://a.example/"), &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(rel_q, Some("http://a.example/"), &[])
            })
            .unwrap();
        let b = cache
            .get_or_parse_with(rel_q, Some("http://b.example/"), &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(rel_q, Some("http://b.example/"), &[])
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(a.query().to_string().contains("http://a.example/item"));
        assert!(b.query().to_string().contains("http://b.example/item"));

        // 2. Differing configured prefixes must never alias.
        let pref_q = "SELECT * WHERE { ex:item ?p ?o }";
        let p1 = vec![("ex".to_string(), "http://p1.example/".to_string())];
        let p2 = vec![("ex".to_string(), "http://p2.example/".to_string())];
        let c = cache
            .get_or_parse_with(pref_q, None, &p1, 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(pref_q, None, &p1)
            })
            .unwrap();
        let d = cache
            .get_or_parse_with(pref_q, None, &p2, 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(pref_q, None, &p2)
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&c, &d));
        assert!(c.query().to_string().contains("http://p1.example/item"));
        assert!(d.query().to_string().contains("http://p2.example/item"));

        // 3. Differing syntax flags must never alias.
        let e = cache
            .get_or_parse_with(pref_q, None, &p1, 1, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(pref_q, None, &p1)
            })
            .unwrap();
        assert!(!Arc::ptr_eq(&c, &e));
        assert_eq!(parses.load(Ordering::SeqCst), 5);
        assert_eq!(cache.stats().entries, 5);
    }

    #[test]
    fn oversized_query_bypasses_cache() {
        let cache = ParseCache::new(16, 1024 * 1024, 64);
        let parses = AtomicUsize::new(0);
        let padding = " ".repeat(80);
        let q = format!("SELECT ?s WHERE {{ {padding} ?s <http://example.org/p> ?o }}");
        assert!(q.len() > 64);

        let first = cache
            .get_or_parse_with(&q, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(&q, None, &[])
            })
            .unwrap();
        let second = cache
            .get_or_parse_with(&q, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(&q, None, &[])
            })
            .unwrap();

        assert!(!Arc::ptr_eq(&first, &second));
        assert_eq!(parses.load(Ordering::SeqCst), 2);
        let stats = cache.stats();
        assert_eq!(stats.entries, 0);
        assert_eq!(stats.total_bytes, 0);
        assert_eq!(stats.bypasses, 2);
    }

    #[test]
    fn bounded_eviction_enforces_entry_and_byte_caps() {
        // Entry-count cap with LRU ordering.
        let entry_cache = ParseCache::new(3, 1024 * 1024, 64 * 1024);
        let q1 = "SELECT * WHERE { ?s <http://example.org/p1> ?o }";
        let q2 = "SELECT * WHERE { ?s <http://example.org/p2> ?o }";
        let q3 = "SELECT * WHERE { ?s <http://example.org/p3> ?o }";
        let q4 = "SELECT * WHERE { ?s <http://example.org/p4> ?o }";

        let a1 = entry_cache.get_or_parse(q1, None, &[], 0).unwrap();
        let _a2 = entry_cache.get_or_parse(q2, None, &[], 0).unwrap();
        let _a3 = entry_cache.get_or_parse(q3, None, &[], 0).unwrap();
        // Touch q1 so q2 becomes the LRU victim.
        let a1_hit = entry_cache.get_or_parse(q1, None, &[], 0).unwrap();
        assert!(Arc::ptr_eq(&a1, &a1_hit));

        let _a4 = entry_cache.get_or_parse(q4, None, &[], 0).unwrap();
        let stats = entry_cache.stats();
        assert_eq!(stats.entries, 3);
        assert_eq!(stats.evictions, 1);

        // q1 is still cached; q2 was evicted and must miss.
        let a1_still = entry_cache.get_or_parse(q1, None, &[], 0).unwrap();
        assert!(Arc::ptr_eq(&a1, &a1_still));
        let misses_before = entry_cache.stats().misses;
        let _a2_again = entry_cache.get_or_parse(q2, None, &[], 0).unwrap();
        assert_eq!(entry_cache.stats().misses, misses_before + 1);

        // Byte cap enforcement.
        let single_bytes = entry_cache.stats().total_bytes / 3;
        let byte_cap = single_bytes.saturating_mul(2).saturating_add(64);
        let byte_cache = ParseCache::new(64, byte_cap, 64 * 1024);
        for i in 0..10 {
            let q = format!("SELECT * WHERE {{ ?s <http://example.org/p{i}> ?o }}");
            byte_cache.get_or_parse(&q, None, &[], 0).unwrap();
            let s = byte_cache.stats();
            assert!(
                s.total_bytes <= byte_cap,
                "total_bytes {} exceeded cap {}",
                s.total_bytes,
                byte_cap
            );
        }
        assert!(byte_cache.stats().evictions >= 1);
    }

    #[test]
    fn construct_template_expansion_respects_cache_byte_cap() {
        // A short CONSTRUCT query whose prefix expands to a long IRI in every template
        // term must account for the expanded template payload bytes, not just inline slots.
        let long_ns = format!("http://example.org/{}/", "a".repeat(256));
        let mut triples = String::new();
        for i in 0..20 {
            triples.push_str(&format!("p:s{i} p:p{i} p:o{i} . "));
        }
        let query = format!("PREFIX p: <{long_ns}> CONSTRUCT {{ {triples} }} WHERE {{ ?s ?p ?o }}");
        assert!(query.len() < 4096);

        let parsed = ParsedQuery::parse(&query, None, &[]).unwrap();
        // 20 triples * 3 expanded IRIs * >= 256 bytes = >= 15,360 bytes of owned IRI payload.
        assert!(
            parsed.estimated_bytes() >= 20 * 3 * 256,
            "expected CONSTRUCT estimated_bytes ({}) to include expanded template IRIs",
            parsed.estimated_bytes()
        );

        // Cache whose byte cap is larger than the raw query text but smaller than the
        // expanded CONSTRUCT template must not admit the entry.
        let tight_cap = query.len() * 2;
        assert!(tight_cap < parsed.estimated_bytes());
        let tight_cache = ParseCache::new(64, tight_cap, 64 * 1024);
        let _ = tight_cache.get_or_parse(&query, None, &[], 0).unwrap();
        assert_eq!(tight_cache.stats().entries, 0);
        assert_eq!(tight_cache.stats().total_bytes, 0);

        // Cache that fits one expanded CONSTRUCT entry but not two must evict to stay
        // within the byte cap.
        let one_entry_cap = parsed.estimated_bytes() + query.len() + 1024;
        let cap_cache = ParseCache::new(64, one_entry_cap, 64 * 1024);
        let q2 = format!("PREFIX p: <{long_ns}> CONSTRUCT {{ {triples} }} WHERE {{ ?x ?y ?z }}");
        cap_cache.get_or_parse(&query, None, &[], 0).unwrap();
        assert_eq!(cap_cache.stats().entries, 1);
        cap_cache.get_or_parse(&q2, None, &[], 0).unwrap();
        let stats = cap_cache.stats();
        assert!(stats.total_bytes <= one_entry_cap);
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.evictions, 1);
    }

    #[test]
    fn construct_relative_iri_with_long_base_compacts_and_stays_bounded() {
        // Path-relative IRI resolution against a BASE with a 4 KiB final segment copies
        // the base before truncating the final segment. Shrinking the resolved buffer in
        // spargebra's resolver guarantees retained capacity is bounded across dataset,
        // CONSTRUCT template, literal datatype, and WHERE algebra terms.
        let long_base = format!("http://example.org/dir/{}", "a".repeat(4096));
        let query = format!(
            "BASE <{long_base}> CONSTRUCT {{ <x> <p> \"v\"^^<dt> }} FROM <g> WHERE {{ <x> <p> ?o }}"
        );
        assert!(query.len() < MAX_QUERY_BYTES);

        // Verify directly on the owned parsed AST that every resolved NamedNode's
        // retained String capacity is bounded (not retaining the 4 KiB base segment).
        let owned = sparkles::sparql::parse_query(&query, None, &[]).unwrap();
        let spargebra::Query::Construct {
            template,
            dataset,
            pattern,
            ..
        } = owned
        else {
            panic!("expected CONSTRUCT query");
        };
        let assert_compact = |node: NamedNode, expected: &str| {
            let s = node.into_string();
            assert_eq!(s, expected);
            assert!(
                s.capacity() <= s.len() + 64,
                "retained capacity {} too large for len {} ({})",
                s.capacity(),
                s.len(),
                s
            );
        };
        let ds = dataset.expect("FROM dataset");
        assert_eq!(ds.default.len(), 1);
        assert_compact(
            ds.default.into_iter().next().unwrap(),
            "http://example.org/dir/g",
        );

        assert_eq!(template.len(), 1);
        let tp = template.into_iter().next().unwrap();
        let spargebra::term::TermPattern::NamedNode(subj) = tp.subject else {
            panic!("expected template subject NamedNode");
        };
        assert_compact(subj, "http://example.org/dir/x");
        let spargebra::term::NamedNodePattern::NamedNode(pred) = tp.predicate else {
            panic!("expected template predicate NamedNode");
        };
        assert_compact(pred, "http://example.org/dir/p");
        let spargebra::term::TermPattern::Literal(lit) = tp.object else {
            panic!("expected template object Literal");
        };
        let (_, dt, _, _) = lit.destruct();
        assert_compact(dt.expect("custom datatype"), "http://example.org/dir/dt");

        let mut cur = pattern;
        let patterns = loop {
            match cur {
                spargebra::algebra::GraphPattern::Bgp { patterns } => break patterns,
                spargebra::algebra::GraphPattern::Project { inner, .. } => cur = *inner,
                other => panic!("expected WHERE BGP, got {other:?}"),
            }
        };
        assert_eq!(patterns.len(), 1);
        let where_tp = patterns.into_iter().next().unwrap();
        let spargebra::term::TermPattern::NamedNode(where_subj) = where_tp.subject else {
            panic!("expected WHERE subject NamedNode");
        };
        assert_compact(where_subj, "http://example.org/dir/x");

        // Verify ParsedQuery byte estimate and cache admission stay within cap.
        let parsed = ParsedQuery::parse(&query, None, &[]).unwrap();
        assert!(parsed.estimated_bytes() < 16 * 1024);

        let cap = parsed.estimated_bytes() + query.len() + 2048;
        let cache = ParseCache::new(64, cap, MAX_QUERY_BYTES);
        let cached = cache.get_or_parse(&query, None, &[], 0).unwrap();
        let cached_again = cache.get_or_parse(&query, None, &[], 0).unwrap();
        assert!(Arc::ptr_eq(&cached, &cached_again));
        let stats = cache.stats();
        assert_eq!(stats.entries, 1);
        assert_eq!(stats.hits, 1);
        assert!(stats.total_bytes <= cap);
    }

    #[test]
    fn parse_errors_are_never_cached() {
        let cache = ParseCache::new(16, 1024 * 1024, 64 * 1024);
        let parses = AtomicUsize::new(0);
        let bad = "SELECT ?s WHERE { ?s ?p";

        let e1 = cache
            .get_or_parse_with(bad, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(bad, None, &[])
            })
            .unwrap_err();
        let e2 = cache
            .get_or_parse_with(bad, None, &[], 0, || {
                parses.fetch_add(1, Ordering::SeqCst);
                ParsedQuery::parse(bad, None, &[])
            })
            .unwrap_err();

        assert_eq!(e1.to_string(), e2.to_string());
        assert_eq!(parses.load(Ordering::SeqCst), 2);
        let stats = cache.stats();
        assert_eq!(stats.entries, 0);
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 2);
    }

    #[test]
    fn core_parsed_entry_points_isolate_per_request_semantics() {
        let store = Store::in_memory(Default::default());
        let trig = r#"
            @prefix ex: <http://example.org/> .
            ex:def ex:val "default" .
            GRAPH ex:g1 { ex:s1 ex:val "g1" . }
            GRAPH ex:g2 { ex:s2 ex:val "g2" . }
        "#;
        store
            .load(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();

        let q = "SELECT ?s ?v WHERE { ?s <http://example.org/val> ?v } ORDER BY ?v";
        let parsed = ParsedQuery::parse(q, None, &[]).unwrap();

        // 1. Dataset isolation via default_graph_uris on the same ParsedQuery.
        let opts_g1 = QueryOptions {
            default_graph_uris: vec!["http://example.org/g1".into()],
            ..Default::default()
        };
        let opts_g2 = QueryOptions {
            default_graph_uris: vec!["http://example.org/g2".into()],
            ..Default::default()
        };
        let r1 = sparkles::sparql::query_parsed_with_plan(snap.clone(), &parsed, q, &opts_g1, 0.0)
            .unwrap();
        let r2 = sparkles::sparql::query_parsed_with_plan(snap.clone(), &parsed, q, &opts_g2, 0.0)
            .unwrap();
        assert_eq!(r1.len(), 1);
        assert_eq!(r2.len(), 1);
        assert_ne!(
            r1.rows().unwrap().into_iter().next().unwrap().values(),
            r2.rows().unwrap().into_iter().next().unwrap().values()
        );

        // 2. Initial bindings isolation on the same ParsedQuery.
        let opts_bind_s1 = QueryOptions {
            default_graph_uris: vec![
                "http://example.org/g1".into(),
                "http://example.org/g2".into(),
            ],
            initial_bindings: vec![(
                "s".into(),
                Term::NamedNode(NamedNode::new_unchecked("http://example.org/s1")),
            )],
            ..Default::default()
        };
        let opts_bind_s2 = QueryOptions {
            default_graph_uris: vec![
                "http://example.org/g1".into(),
                "http://example.org/g2".into(),
            ],
            initial_bindings: vec![(
                "s".into(),
                Term::NamedNode(NamedNode::new_unchecked("http://example.org/s2")),
            )],
            ..Default::default()
        };
        let b1 =
            sparkles::sparql::query_parsed_with_plan(snap.clone(), &parsed, q, &opts_bind_s1, 0.0)
                .unwrap();
        let b2 =
            sparkles::sparql::query_parsed_with_plan(snap.clone(), &parsed, q, &opts_bind_s2, 0.0)
                .unwrap();
        assert_eq!(b1.len(), 1);
        assert_eq!(b2.len(), 1);
        assert_ne!(
            b1.rows().unwrap().into_iter().next().unwrap().values(),
            b2.rows().unwrap().into_iter().next().unwrap().values()
        );

        // 3. Graph visibility (access control) isolation on the same ParsedQuery.
        let q_named = "SELECT ?v WHERE { GRAPH ?g { ?s <http://example.org/val> ?v } }";
        let parsed_named = ParsedQuery::parse(q_named, None, &[]).unwrap();
        let allow_g1 = QueryOptions {
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule {
                    iris: vec!["http://example.org/g1".into()],
                    ..Default::default()
                }),
                Graphs::none(),
            ))),
            ..Default::default()
        };
        let allow_g2 = QueryOptions {
            graphs: Some(Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule {
                    iris: vec!["http://example.org/g2".into()],
                    ..Default::default()
                }),
                Graphs::none(),
            ))),
            ..Default::default()
        };
        let v1 = sparkles::sparql::query_parsed_with_plan(
            snap.clone(),
            &parsed_named,
            q_named,
            &allow_g1,
            0.0,
        )
        .unwrap();
        let v2 = sparkles::sparql::query_parsed_with_plan(
            snap.clone(),
            &parsed_named,
            q_named,
            &allow_g2,
            0.0,
        )
        .unwrap();
        assert_eq!(v1.len(), 1);
        assert_eq!(v2.len(), 1);
        assert_ne!(
            v1.rows().unwrap().into_iter().next().unwrap().values(),
            v2.rows().unwrap().into_iter().next().unwrap().values()
        );

        // 4. List bindings bypass the cache and remain isolated per request.
        let list_opts_1 = QueryOptions {
            default_graph_uris: vec![
                "http://example.org/g1".into(),
                "http://example.org/g2".into(),
            ],
            list_bindings: vec![(
                "s".into(),
                vec![Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/s1",
                ))],
            )],
            ..Default::default()
        };
        let list_opts_2 = QueryOptions {
            default_graph_uris: vec![
                "http://example.org/g1".into(),
                "http://example.org/g2".into(),
            ],
            list_bindings: vec![(
                "s".into(),
                vec![Term::NamedNode(NamedNode::new_unchecked(
                    "http://example.org/s2",
                ))],
            )],
            ..Default::default()
        };
        let l1 = query_with_plan_cached(snap.clone(), q, &list_opts_1).unwrap();
        let l2 = query_with_plan_cached(snap.clone(), q, &list_opts_2).unwrap();
        assert_eq!(l1.len(), 1);
        assert_eq!(l2.len(), 1);
        assert_ne!(
            l1.rows().unwrap().into_iter().next().unwrap().values(),
            l2.rows().unwrap().into_iter().next().unwrap().values()
        );

        // 5. Streaming execution via query_execution_parsed_with_plan also isolates datasets.
        let exec1 = sparkles::sparql::query_execution_parsed_with_plan(
            snap.clone(),
            &parsed,
            q,
            &opts_g1,
            &CursorOptions::default(),
            ExecutionMode::Streaming,
            Instant::now(),
            0.0,
        )
        .unwrap();
        let exec2 = sparkles::sparql::query_execution_parsed_with_plan(
            snap,
            &parsed,
            q,
            &opts_g2,
            &CursorOptions::default(),
            ExecutionMode::Streaming,
            Instant::now(),
            0.0,
        )
        .unwrap();
        let QueryExecution::Select(mut c1) = exec1 else {
            panic!("expected SELECT cursor");
        };
        let QueryExecution::Select(mut c2) = exec2 else {
            panic!("expected SELECT cursor");
        };
        let batch1 = c1.next_batch().unwrap().unwrap();
        let batch2 = c2.next_batch().unwrap().unwrap();
        assert_eq!(batch1.len(), 1);
        assert_eq!(batch2.len(), 1);
        assert_ne!(
            batch1.row(0).unwrap().values(),
            batch2.row(0).unwrap().values()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_repeated_queries_hit_cache_and_isolate_dataset() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = state.attach("ds", DbType::Mem, None).unwrap();
        let trig = r#"
            @prefix ex: <http://example.org/> .
            GRAPH ex:g1 { ex:s1 ex:tag "alpha" . }
            GRAPH ex:g2 { ex:s2 ex:tag "beta" . }
        "#;
        ds.store
            .load(&[Source::from_bytes(
                trig.as_bytes().to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        let app = crate::router(state);

        // Unique comment keeps this query text isolated from parallel tests sharing PARSE_CACHE.
        let query = "SELECT ?t WHERE { ?s <http://example.org/tag> ?t } # http-parse-cache-test";
        let encoded: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();

        let send_json = |uri: String| {
            let app = app.clone();
            async move {
                let req = Request::builder()
                    .uri(uri)
                    .header("accept", "application/sparql-results+json")
                    .body(Body::empty())
                    .unwrap();
                let resp = app.oneshot(req).await.unwrap();
                let status = resp.status();
                let body = resp.into_body().collect().await.unwrap().to_bytes();
                (status, body)
            }
        };

        let hits_before = PARSE_CACHE.stats().hits;

        // First request (auto) populates the cache and selects from g1.
        let (s1, b1) = send_json(format!(
            "/ds/sparql?query={encoded}&execution=auto&default-graph-uri=http://example.org/g1"
        ))
        .await;
        assert_eq!(s1, StatusCode::OK);
        let j1: J = serde_json::from_slice(&b1).unwrap();
        assert_eq!(j1["results"]["bindings"][0]["t"]["value"], "alpha");

        // Second request (streaming) with the exact same query text hits the cache
        // while selecting from g2 — dataset isolation must hold.
        let (s2, b2) = send_json(format!(
            "/ds/sparql?query={encoded}&execution=streaming&default-graph-uri=http://example.org/g2"
        ))
        .await;
        assert_eq!(s2, StatusCode::OK);
        let j2: J = serde_json::from_slice(&b2).unwrap();
        assert_eq!(j2["results"]["bindings"][0]["t"]["value"], "beta");

        // Third request (auto) hits the cache again.
        let (s3, b3) = send_json(format!(
            "/ds/sparql?query={encoded}&execution=auto&default-graph-uri=http://example.org/g1"
        ))
        .await;
        assert_eq!(s3, StatusCode::OK);
        let j3: J = serde_json::from_slice(&b3).unwrap();
        assert_eq!(j3["results"]["bindings"][0]["t"]["value"], "alpha");

        assert!(
            PARSE_CACHE.stats().hits >= hits_before + 2,
            "expected at least 2 cache hits across eager/streaming/auto requests"
        );

        // Parse errors are never cached and return 400 consistently.
        let bad_encoded: String =
            form_urlencoded::byte_serialize(b"SELECT ?t WHERE { ?s ?p").collect();
        let (e1, _) = send_json(format!("/ds/sparql?query={bad_encoded}")).await;
        let (e2, _) = send_json(format!("/ds/sparql?query={bad_encoded}")).await;
        assert_eq!(e1, StatusCode::BAD_REQUEST);
        assert_eq!(e2, StatusCode::BAD_REQUEST);
    }
}
