//! Bounded per-format escaped representation cache for `SELECT` serialization.
//!
//! Within a single `SELECT` response, stable internal term IDs (`Vocab`, `Delta`, and
//! inline literals) map immutably to one RDF term. Caching each ID's already-escaped wire
//! bytes for the active format (JSON, XML, TSV, or CSV) avoids both decoding the term and
//! re-escaping its text when the same ID repeats across rows.
//!
//! Query-local IDs (`Tag::Local`), blank nodes (`Tag::BNode`), unbound/special IDs, and
//! any triple term containing a blank node are never cached.
//!
//! Memory is strictly bounded by both explicit per-cache caps and optional query `Ctx`
//! admission: the cache starts at zero bytes, grows lazily in bounded steps, leaves at
//! least three quarters of remaining query memory room for row decoding, and falls back
//! cleanly to uncached formatting without failing or poisoning the query on refusal.

use crate::id::{Id, Tag};
use crate::sparql::charged::table_bound;
use crate::sparql::ctx::{Charge, Ctx, OwnedCharge};
use hashbrown::HashMap;
use oxrdf::{NamedOrBlankNodeRef, TermRef};
use rustc_hash::FxBuildHasher;
use std::io::{self, Write};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};

/// Byte slice within a [`FormatCache`]'s arena.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CachedSpan {
    pub(super) start: u32,
    pub(super) len: u32,
}

/// Default cap on pre-escaped representation bytes stored in one cache (256 KiB).
pub(super) const DEFAULT_MAX_ARENA_BYTES: usize = 256 << 10;
/// Default cap on distinct cached term IDs per serialization response.
pub(super) const DEFAULT_MAX_ENTRIES: usize = 4096;
/// Default cap on total physical heap memory (hash table + arena) per cache (512 KiB).
pub(super) const DEFAULT_MAX_TOTAL_BYTES: usize = 512 << 10;
/// Maximum formatted byte length of a single cached term (4 KiB).
pub(super) const DEFAULT_MAX_ENTRY_BYTES: usize = 4 << 10;

/// Initial arena capacity allocated on the first cached term (4 KiB).
const INIT_ARENA_BYTES: usize = 4 << 10;
/// Initial hash table entry count (64 buckets at 7/8 load factor -> ~1.1 KiB).
const INIT_ENTRIES: usize = 56;

/// Limits governing a [`FormatCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CacheLimits {
    pub(super) max_arena_bytes: usize,
    pub(super) max_entries: usize,
    pub(super) max_total_bytes: usize,
    pub(super) max_entry_bytes: usize,
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_arena_bytes: DEFAULT_MAX_ARENA_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_entry_bytes: DEFAULT_MAX_ENTRY_BYTES,
        }
    }
}

/// Format-specific term encoder used by [`FormatCache::write_term`] so cache population
/// and direct uncached fallback execute the exact same formatting and escaping code with
/// static dispatch.
pub(super) trait TermFormatter {
    fn write_term(out: &mut impl Write, term: TermRef<'_>) -> io::Result<()>;
}

/// Whether `id` belongs to a snapshot-immutable vocabulary or inline representation safe
/// to cache within a single response. Never caches `Undef`, `Special`, `BNode`, or `Local`.
#[inline]
pub(super) fn is_cacheable_id(id: Id) -> bool {
    matches!(
        id.tag(),
        Tag::Vocab
            | Tag::Delta
            | Tag::Bool
            | Tag::Int
            | Tag::Double
            | Tag::Decimal
            | Tag::DateTime
            | Tag::Date
    )
}

/// Returns `true` if `term` is a blank node or a triple term containing a blank node at
/// any nesting depth. Uses a flat loop so deep triple terms never consume extra stack.
#[inline]
pub(super) fn term_contains_bnode(mut term: TermRef<'_>) -> bool {
    loop {
        match term {
            TermRef::NamedNode(_) | TermRef::Literal(_) => return false,
            TermRef::BlankNode(_) => return true,
            TermRef::Triple(triple) => {
                if matches!(triple.subject.as_ref(), NamedOrBlankNodeRef::BlankNode(_)) {
                    return true;
                }
                term = triple.object.as_ref();
            }
        }
    }
}

/// Cheap O(depth) lower bound on the formatted byte length of `term`, used to skip
/// oversized terms before touching the cache arena.
#[inline]
fn term_min_bytes(mut term: TermRef<'_>) -> usize {
    let mut total = 0usize;
    loop {
        match term {
            TermRef::NamedNode(n) => return total.saturating_add(n.as_str().len()),
            TermRef::BlankNode(b) => return total.saturating_add(b.as_str().len()),
            TermRef::Literal(l) => return total.saturating_add(l.value().len()),
            TermRef::Triple(t) => {
                let subj = match t.subject.as_ref() {
                    NamedOrBlankNodeRef::NamedNode(n) => n.as_str().len(),
                    NamedOrBlankNodeRef::BlankNode(b) => b.as_str().len(),
                };
                total = total
                    .saturating_add(subj)
                    .saturating_add(t.predicate.as_str().len());
                term = t.object.as_ref();
            }
        }
    }
}

enum CacheCharge<'a> {
    /// No query context (unit tests without a `Ctx`). Still bounded by [`CacheLimits`].
    Uncharged,
    /// Borrowed query context: takes a lazy [`Charge`] on first growth, keeping an eager
    /// query on its fast memory account without creating a ledger.
    Borrowed {
        ctx: &'a Ctx,
        charge: Option<Charge<'a>>,
    },
    /// Owned query context for `'static` resumable writers (`SelectWriter`).
    Owned {
        ctx: Arc<Ctx>,
        charge: Option<OwnedCharge>,
    },
}

impl CacheCharge<'_> {
    fn try_resize(&mut self, current: u64, target: u64) -> bool {
        if target <= current {
            // Shrinking only releases already-admitted bytes and always succeeds.
            match self {
                CacheCharge::Uncharged => true,
                CacheCharge::Borrowed {
                    charge: Some(c), ..
                } => c.try_resize_optional(target),
                CacheCharge::Owned {
                    charge: Some(c), ..
                } => c.try_resize_optional(target),
                CacheCharge::Borrowed { charge: None, .. }
                | CacheCharge::Owned { charge: None, .. } => {
                    debug_assert_eq!(target, 0);
                    true
                }
            }
        } else {
            let delta = target - current;
            match self {
                CacheCharge::Uncharged => true,
                CacheCharge::Borrowed { ctx, charge } => {
                    // Never take more than a quarter of remaining query room so optional
                    // caching never starves subsequent row decoding.
                    if delta > ctx.memory_room() / 4 {
                        return false;
                    }
                    match charge {
                        Some(c) => c.try_resize_optional(target),
                        None => match ctx.try_charge_optional(target) {
                            Some(c) => {
                                *charge = Some(c);
                                true
                            }
                            None => false,
                        },
                    }
                }
                CacheCharge::Owned { ctx, charge } => {
                    if delta > ctx.memory_room() / 4 {
                        return false;
                    }
                    match charge {
                        Some(c) => c.try_resize_optional(target),
                        None => match OwnedCharge::try_new_optional(ctx, target) {
                            Some(c) => {
                                *charge = Some(c);
                                true
                            }
                            None => false,
                        },
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CacheStats {
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) entries: usize,
    pub(super) arena_bytes: usize,
    pub(super) charged_bytes: u64,
    pub(super) peak_charged_bytes: u64,
}

/// Bounded per-format escaped representation cache keyed by internal [`Id`].
pub(super) struct FormatCache<'a> {
    // Rust drops fields in declaration order: free the map and arena before releasing
    // their query memory charge.
    map: HashMap<Id, CachedSpan, FxBuildHasher>,
    arena: Vec<u8>,
    limits: CacheLimits,
    charged: u64,
    #[cfg(test)]
    peak_charged: u64,
    map_sealed: bool,
    arena_sealed: bool,
    charge: CacheCharge<'a>,
    #[cfg(test)]
    hits: AtomicU64,
    #[cfg(test)]
    misses: AtomicU64,
}

impl<'a> FormatCache<'a> {
    /// A lazily-allocated cache charged optionally to `ctx` (borrowed lifetime). Takes
    /// zero bytes and zero allocations until the first cacheable term is inserted.
    pub(super) fn new_borrowed(ctx: Option<&'a Ctx>) -> Self {
        Self::with_limits_borrowed(ctx, CacheLimits::default())
    }

    /// A lazily-allocated `'static` cache charged optionally to `ctx`. Takes zero bytes
    /// and zero allocations until the first cacheable term is inserted.
    pub(super) fn new_owned(ctx: &Arc<Ctx>) -> FormatCache<'static> {
        FormatCache::with_limits_owned(ctx, CacheLimits::default())
    }

    /// A disabled cache that never allocates or caches entries (used for 0/1-row answers
    /// and differential tests).
    pub(super) fn disabled() -> Self {
        Self {
            map: HashMap::with_hasher(FxBuildHasher),
            arena: Vec::new(),
            limits: CacheLimits {
                max_arena_bytes: 0,
                max_entries: 0,
                max_total_bytes: 0,
                max_entry_bytes: 0,
            },
            charged: 0,
            #[cfg(test)]
            peak_charged: 0,
            map_sealed: true,
            arena_sealed: true,
            charge: CacheCharge::Uncharged,
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    pub(super) fn with_limits_borrowed(ctx: Option<&'a Ctx>, mut limits: CacheLimits) -> Self {
        limits.max_arena_bytes = limits.max_arena_bytes.min(u32::MAX as usize);
        let empty =
            limits.max_entries == 0 || limits.max_arena_bytes == 0 || limits.max_total_bytes == 0;
        Self {
            map: HashMap::with_hasher(FxBuildHasher),
            arena: Vec::new(),
            limits,
            charged: 0,
            #[cfg(test)]
            peak_charged: 0,
            map_sealed: empty,
            arena_sealed: empty,
            charge: match ctx {
                Some(ctx) => CacheCharge::Borrowed { ctx, charge: None },
                None => CacheCharge::Uncharged,
            },
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    pub(super) fn with_limits_owned(
        ctx: &Arc<Ctx>,
        mut limits: CacheLimits,
    ) -> FormatCache<'static> {
        limits.max_arena_bytes = limits.max_arena_bytes.min(u32::MAX as usize);
        let empty =
            limits.max_entries == 0 || limits.max_arena_bytes == 0 || limits.max_total_bytes == 0;
        FormatCache {
            map: HashMap::with_hasher(FxBuildHasher),
            arena: Vec::new(),
            limits,
            charged: 0,
            #[cfg(test)]
            peak_charged: 0,
            map_sealed: empty,
            arena_sealed: empty,
            charge: CacheCharge::Owned {
                ctx: ctx.clone(),
                charge: None,
            },
            #[cfg(test)]
            hits: AtomicU64::new(0),
            #[cfg(test)]
            misses: AtomicU64::new(0),
        }
    }

    /// Look up `id` in the cache. Returns `None` without hashing when the cache is empty
    /// or `id` is not a cacheable tag.
    #[inline]
    pub(super) fn get_span(&self, id: Id) -> Option<CachedSpan> {
        if self.map.is_empty() || !is_cacheable_id(id) {
            return None;
        }
        let span = self.map.get(&id).copied();
        #[cfg(test)]
        if span.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        span
    }

    /// Borrow the pre-escaped bytes for `span`.
    #[inline]
    pub(super) fn slice(&self, span: CachedSpan) -> &[u8] {
        let start = span.start as usize;
        let end = start + span.len as usize;
        &self.arena[start..end]
    }

    /// Write `term` (identified by `id`) to `out` in format `F`, populating the cache if
    /// eligible and within budget, or streaming directly to `out` otherwise.
    #[inline]
    pub(super) fn write_term<F: TermFormatter>(
        &mut self,
        out: &mut impl Write,
        id: Id,
        term: TermRef<'_>,
    ) -> io::Result<()> {
        if !is_cacheable_id(id) {
            return F::write_term(out, term);
        }
        // Handle duplicate Id within the same row (inserted by an earlier column).
        if let Some(&span) = self.map.get(&id) {
            #[cfg(test)]
            self.hits.fetch_add(1, Ordering::Relaxed);
            return out.write_all(self.slice(span));
        }
        #[cfg(test)]
        self.misses.fetch_add(1, Ordering::Relaxed);
        if self.map_sealed || term_contains_bnode(term) {
            return F::write_term(out, term);
        }
        let min_len = term_min_bytes(term);
        if min_len > self.limits.max_entry_bytes {
            return F::write_term(out, term);
        }
        if let Some(span) = self.insert_encoded::<F>(id, term, min_len) {
            out.write_all(self.slice(span))
        } else {
            F::write_term(out, term)
        }
    }

    /// Write already-formatted, bnode-free wire bytes for `id` to `out`, populating the
    /// cache if eligible and within budget without re-encoding.
    #[inline]
    pub(super) fn write_preformatted(
        &mut self,
        out: &mut impl Write,
        id: Id,
        bytes: &[u8],
    ) -> io::Result<()> {
        if !is_cacheable_id(id) {
            return out.write_all(bytes);
        }
        if let Some(&span) = self.map.get(&id) {
            #[cfg(test)]
            self.hits.fetch_add(1, Ordering::Relaxed);
            return out.write_all(self.slice(span));
        }
        #[cfg(test)]
        self.misses.fetch_add(1, Ordering::Relaxed);
        if self.map_sealed || bytes.len() > self.limits.max_entry_bytes {
            return out.write_all(bytes);
        }
        self.insert_preformatted(id, bytes);
        out.write_all(bytes)
    }

    /// Format a checked [`crate::id::TextKey`] vocabulary byte slice directly into `out`
    /// (and the cache when eligible) without allocating an owned `Term`.
    #[inline]
    pub(super) fn write_raw_key<F: TermFormatter>(
        &mut self,
        out: &mut impl Write,
        id: Id,
        key: &[u8],
    ) -> io::Result<()> {
        let Some(term) = super::encode::text_key_as_term_ref(key) else {
            return Ok(());
        };
        self.write_term::<F>(out, id, term)
    }

    /// Format an inline literal or blank-node [`Id`] directly into `out` (and the cache
    /// when eligible) using a stack buffer without allocating an owned `Term`.
    #[inline]
    pub(super) fn write_inline<F: TermFormatter>(
        &mut self,
        out: &mut impl Write,
        id: Id,
    ) -> io::Result<()> {
        match super::encode::with_inline_term_ref(id, |term| self.write_term::<F>(out, id, term)) {
            Some(res) => res,
            None => Ok(()),
        }
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            entries: self.map.len(),
            arena_bytes: self.arena.len(),
            charged_bytes: self.charged,
            peak_charged_bytes: self.peak_charged,
        }
    }

    /// Whether this cache currently holds any admitted query memory charge.
    #[inline]
    pub(super) fn has_charge(&self) -> bool {
        self.charged > 0
    }

    /// Free all cached storage, release its entire query memory charge, and disable
    /// further caching. Returns `true` if any charged bytes were released.
    #[cold]
    #[inline(never)]
    pub(super) fn release_and_disable(&mut self) -> bool {
        let had_charge = self.charged > 0;
        self.map = HashMap::with_hasher(FxBuildHasher);
        self.arena = Vec::new();
        self.map_sealed = true;
        self.arena_sealed = true;
        if had_charge {
            self.settle_charge(0);
        }
        debug_assert_eq!(self.heap_bytes(), 0);
        debug_assert_eq!(self.charged, 0);
        had_charge
    }

    #[cfg(test)]
    pub(super) fn contains_id(&self, id: Id) -> bool {
        self.map.contains_key(&id)
    }

    /// Exact heap bytes charged by a default [`FormatCache`] after inserting one short
    /// entry (one initial hash table + one initial arena block), for exact unwind tests.
    #[cfg(test)]
    pub(super) fn single_entry_charged_bytes() -> u64 {
        struct DummyFmt;
        impl TermFormatter for DummyFmt {
            fn write_term(out: &mut impl Write, _term: TermRef<'_>) -> io::Result<()> {
                out.write_all(b"\"small\"")
            }
        }
        let mut cache = FormatCache::new_borrowed(None);
        let mut sink = Vec::new();
        let term = oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal("small"));
        cache
            .write_term::<DummyFmt>(&mut sink, Id::vocab(0), term.as_ref())
            .expect("dummy write");
        cache.stats().charged_bytes
    }

    #[inline]
    fn heap_bytes(&self) -> u64 {
        (self.map.allocation_size() + self.arena.capacity()) as u64
    }

    fn try_resize_charge(&mut self, target: u64) -> bool {
        if self.charge.try_resize(self.charged, target) {
            self.charged = target;
            #[cfg(test)]
            {
                self.peak_charged = self.peak_charged.max(target);
            }
            true
        } else {
            false
        }
    }

    fn settle_charge(&mut self, now: u64) {
        let ok = self.charge.try_resize(self.charged, now);
        debug_assert!(
            ok,
            "settling charge to {now} (from {}) failed",
            self.charged
        );
        if ok {
            self.charged = now;
        }
    }

    /// Ensure `self.map` has space for at least one more entry without exceeding
    /// `max_entries`, `max_total_bytes`, or the query's optional memory budget.
    fn ensure_map_room(&mut self) -> bool {
        if self.map.len() >= self.limits.max_entries {
            self.map_sealed = true;
            return false;
        }
        if self.map.len() < self.map.capacity() {
            return true;
        }
        if self.map_sealed {
            return false;
        }
        let old_cap = self.map.capacity();
        let mut next_cap = if old_cap == 0 {
            INIT_ENTRIES.min(self.limits.max_entries)
        } else {
            old_cap.saturating_mul(2).min(self.limits.max_entries)
        };
        if next_cap <= self.map.len() {
            self.map_sealed = true;
            return false;
        }
        let old_total = self.heap_bytes();
        debug_assert_eq!(self.charged, old_total);
        let bound_for = |cap: usize| {
            let target = cap.max(old_cap.saturating_add(1));
            table_bound(target, std::mem::size_of::<(Id, CachedSpan)>())
        };
        let mut new_table_bound = bound_for(next_cap);
        if old_total.saturating_add(new_table_bound) > self.limits.max_total_bytes as u64 {
            let minimal = self.map.len().saturating_add(1);
            if minimal < next_cap {
                next_cap = minimal;
                new_table_bound = bound_for(next_cap);
            }
            if old_total.saturating_add(new_table_bound) > self.limits.max_total_bytes as u64 {
                self.map_sealed = true;
                return false;
            }
        }
        let additional = next_cap - self.map.len();
        let peak = old_total.saturating_add(new_table_bound);
        debug_assert!(peak <= self.limits.max_total_bytes as u64);
        if !self.try_resize_charge(peak) {
            self.map_sealed = true;
            return false;
        }
        let reserved = self.map.try_reserve(additional).is_ok();
        let now = self.heap_bytes();
        debug_assert!(
            now <= peak,
            "hashbrown allocation {now} exceeded bound {peak}"
        );
        self.settle_charge(now);
        if !reserved || self.map.len() >= self.map.capacity() {
            self.map_sealed = true;
            return false;
        }
        true
    }

    /// Try to grow `self.arena` so that at least `min_spare` free bytes are available,
    /// staying strictly within `max_arena_bytes`, `max_total_bytes` (including transient
    /// old + new arena overlap during reallocation), and query headroom.
    fn grow_arena(&mut self, min_spare: usize) {
        if self.arena_sealed || self.arena.capacity() - self.arena.len() >= min_spare {
            return;
        }
        let old_total = self.heap_bytes();
        debug_assert_eq!(self.charged, old_total);
        let peak_room = self
            .limits
            .max_total_bytes
            .saturating_sub(old_total as usize);
        let max_allowed = self.limits.max_arena_bytes.min(peak_room);
        if self.arena.capacity() >= max_allowed {
            self.arena_sealed = true;
            return;
        }
        let min_needed = self.arena.len().saturating_add(min_spare);
        let doubled = if self.arena.capacity() == 0 {
            INIT_ARENA_BYTES
        } else {
            self.arena.capacity().saturating_mul(2)
        };
        let target_cap = doubled.max(min_needed).min(max_allowed);
        if target_cap <= self.arena.capacity() {
            self.arena_sealed = true;
            return;
        }
        let peak = old_total.saturating_add(target_cap as u64);
        debug_assert!(peak <= self.limits.max_total_bytes as u64);
        if !self.try_resize_charge(peak) {
            self.arena_sealed = true;
            return;
        }
        let mut next = Vec::new();
        if next.try_reserve_exact(target_cap).is_ok() {
            next.extend_from_slice(&self.arena);
            self.arena = next;
        } else {
            self.arena_sealed = true;
        }
        let now = self.heap_bytes();
        debug_assert!(now <= peak);
        self.settle_charge(now);
    }

    #[cold]
    #[inline(never)]
    fn insert_encoded<F: TermFormatter>(
        &mut self,
        id: Id,
        term: TermRef<'_>,
        min_len: usize,
    ) -> Option<CachedSpan> {
        if !self.ensure_map_room() {
            return None;
        }
        let est = min_len.saturating_add(64).min(self.limits.max_entry_bytes);
        if self.arena.capacity() - self.arena.len() < est {
            self.grow_arena(est);
        }
        let start = self.arena.len();
        let spare = self.arena.capacity() - start;
        if spare == 0 {
            return None;
        }
        let limit = spare.min(self.limits.max_entry_bytes);
        let mut writer = ArenaSliceWriter {
            arena: &mut self.arena,
            max_end: start + limit,
        };
        if F::write_term(&mut writer, term).is_err() {
            self.arena.truncate(start);
            if !self.arena_sealed && spare < self.limits.max_entry_bytes {
                self.grow_arena(self.limits.max_entry_bytes);
                let new_spare = self.arena.capacity() - start;
                if new_spare > spare {
                    let new_limit = new_spare.min(self.limits.max_entry_bytes);
                    let mut retry = ArenaSliceWriter {
                        arena: &mut self.arena,
                        max_end: start + new_limit,
                    };
                    if F::write_term(&mut retry, term).is_ok() {
                        let end = self.arena.len();
                        let span = CachedSpan {
                            start: start as u32,
                            len: (end - start) as u32,
                        };
                        self.map.insert(id, span);
                        return Some(span);
                    }
                    self.arena.truncate(start);
                }
            }
            return None;
        }
        let end = self.arena.len();
        let span = CachedSpan {
            start: start as u32,
            len: (end - start) as u32,
        };
        self.map.insert(id, span);
        Some(span)
    }

    #[cold]
    #[inline(never)]
    fn insert_preformatted(&mut self, id: Id, bytes: &[u8]) {
        if !self.ensure_map_room() {
            return;
        }
        if self.arena.capacity() - self.arena.len() < bytes.len() {
            self.grow_arena(bytes.len());
        }
        let start = self.arena.len();
        if self.arena.capacity() - start < bytes.len() {
            return;
        }
        self.arena.extend_from_slice(bytes);
        let span = CachedSpan {
            start: start as u32,
            len: bytes.len() as u32,
        };
        self.map.insert(id, span);
    }
}

/// Bounded `Write` adapter appending into a pre-admitted slice of a [`FormatCache`]
/// arena. Never reallocates; returns `WriteZero` if the formatted term would pass
/// `max_end`.
struct ArenaSliceWriter<'a> {
    arena: &'a mut Vec<u8>,
    max_end: usize,
}

impl Write for ArenaSliceWriter<'_> {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    #[inline]
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let Some(end) = self.arena.len().checked_add(buf.len()) else {
            return Err(io::ErrorKind::WriteZero.into());
        };
        if end > self.max_end {
            return Err(io::ErrorKind::WriteZero.into());
        }
        self.arena.extend_from_slice(buf);
        Ok(())
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
