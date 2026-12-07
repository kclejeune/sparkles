//! Quads prepared outside the writer lock.
//!
//! A small write spends much of its time turning parsed terms into the keys the
//! vocabulary orders and looking those keys up. None of that needs the writer lock: the
//! keys depend on the terms alone, and the base vocabulary of a generation never changes.
//! [`StagedQuads`] holds quads whose terms are prepared that way against the generation
//! that was published when the preparation ran. Under the lock,
//! [`WriteTxn::encode_staged`] turns them into ids. A base-vocabulary id found earlier is
//! used as it is when the transaction reads the same generation, and any other term is
//! interned as [`WriteTxn::encode_quad`] interns it, so the ids are the ones the
//! unstaged path gives. Blank nodes, triple terms and composite literals that may name
//! blank nodes are kept as terms, since their ids depend on the transaction's labels and
//! blank node counter.

use super::{Generation, Store, WriteTxn};
use crate::error::Result;
use crate::id::{self, Id};
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term};
use std::sync::Arc;

/// The most quads one write prepares outside the writer lock. A larger write prepares
/// this many and handles the rest under the lock, as the unstaged path does, so the
/// staging buffer stays bounded whatever the request's size.
pub(crate) const MAX_STAGED_QUADS: usize = 1 << 16;

/// The most bytes of prepared terms one write holds outside the writer lock. Each quad
/// keeps its own copy of its keys and terms until the lock is taken, where the unstaged
/// path interns a repeated term once, so a write whose quads repeat large literals
/// stops preparing before this many bytes and handles the rest under the lock.
pub(crate) const MAX_STAGED_BYTES: usize = 16 << 20;

#[cfg(test)]
thread_local! {
    /// The most bytes a batch on this thread held (see [`StagedQuads::bytes`]).
    pub(crate) static PEAK_BYTES_FOR_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How many quads [`StagedQuads::prepare`] prepared on this thread.
    pub(crate) static PREPARED_FOR_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The longest lexical form an inline literal can have. Numbers, booleans and dates are
/// inlined only in their canonical form, which is far shorter, so a literal whose lexical
/// form is longer always keeps its lexical form when prepared.
const MAX_INLINE_LEXICAL: usize = 64;

/// The bytes a prepared term holds, beyond its slot in the quad.
fn term_bytes(t: &StagedTerm) -> usize {
    match t {
        StagedTerm::Id(_) => 0,
        StagedTerm::Key { key, .. } => key.capacity(),
        StagedTerm::Scoped(t) | StagedTerm::Plain(t) => term_size(t),
    }
}

/// An estimate of the heap bytes of `t`: its strings, and those of a triple term's parts.
fn term_size(t: &Term) -> usize {
    match t {
        Term::NamedNode(n) => n.as_str().len(),
        Term::BlankNode(b) => b.as_str().len(),
        Term::Literal(l) => {
            l.value().len() + l.datatype().as_str().len() + l.language().map_or(0, str::len)
        }
        Term::Triple(t) => {
            std::mem::size_of::<oxrdf::Triple>()
                + match &t.subject {
                    NamedOrBlankNode::NamedNode(n) => n.as_str().len(),
                    NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
                }
                + t.predicate.as_str().len()
                + term_size(&t.object)
        }
    }
}

/// The bytes a prepared quad holds, its slot included.
pub(crate) fn quad_bytes(q: &[StagedTerm; 4]) -> usize {
    std::mem::size_of::<[StagedTerm; 4]>() + q.iter().map(term_bytes).sum::<usize>()
}

/// At most the bytes [`quad_bytes`] counts for `q` once prepared, from its borrowed terms
/// and without copying them. A quad whose lower bound would take a batch past
/// [`MAX_STAGED_BYTES`] is never prepared, so one large literal is not copied outside the
/// writer lock only to be refused there.
pub(crate) fn quad_bytes_at_least(q: &Quad) -> usize {
    // a vocabulary key holds `<` and the IRI
    let named = |iri: &str| iri.len() + 1;
    let s = match &q.subject {
        NamedOrBlankNode::NamedNode(n) => named(n.as_str()),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let p = named(q.predicate.as_str());
    let o = match &q.object {
        Term::NamedNode(n) => named(n.as_str()),
        // as a key or a term, the lexical form is held whole
        Term::Literal(l) if l.value().len() > MAX_INLINE_LEXICAL => l.value().len(),
        Term::Literal(_) => 0,
        t => term_size(t),
    };
    let g = match &q.graph_name {
        GraphName::DefaultGraph => 0,
        GraphName::NamedNode(n) => named(n.as_str()),
        GraphName::BlankNode(b) => b.as_str().len(),
    };
    std::mem::size_of::<[StagedTerm; 4]>() + s + p + o + g
}

/// A term prepared outside the writer lock.
#[derive(Clone, Debug)]
pub(crate) enum StagedTerm {
    /// An id that depends on the term alone: an inline value or the default graph.
    Id(Id),
    /// A vocabulary key, with its id in the base vocabulary of the generation the
    /// preparation read when the key is there.
    Key { key: Vec<u8>, base: Option<u64> },
    /// A term interned under the lock with the write's blank node labels.
    Scoped(Term),
    /// A term interned under the lock without labels ([`WriteTxn::intern`]).
    Plain(Term),
}

/// Quads prepared against one generation.
pub(crate) struct StagedQuads {
    /// the generation whose base vocabulary the preparation read
    generation: Arc<Generation>,
    pub(crate) quads: Vec<[StagedTerm; 4]>,
    /// the bytes the prepared quads hold (see [`quad_bytes`])
    bytes: usize,
}

impl StagedQuads {
    /// An empty batch against the generation `store` publishes now.
    pub(crate) fn new(store: &Store) -> Self {
        StagedQuads {
            generation: store.snapshot().generation.clone(),
            quads: Vec::new(),
            bytes: 0,
        }
    }

    /// The bytes the prepared quads hold.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(crate) fn len(&self) -> usize {
        self.quads.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// Prepare `q` and keep it.
    pub(crate) fn push(&mut self, q: &Quad) {
        let staged = self.prepare(q);
        self.push_prepared(staged);
    }

    /// Keep a quad [`prepare`](Self::prepare) gave.
    pub(crate) fn push_prepared(&mut self, q: [StagedTerm; 4]) {
        self.bytes += quad_bytes(&q);
        self.quads.push(q);
        #[cfg(test)]
        PEAK_BYTES_FOR_TEST.with(|p| p.set(p.get().max(self.bytes)));
    }

    /// Forget the prepared quads, once they were encoded under the lock.
    pub(crate) fn clear(&mut self) {
        self.quads.clear();
        self.bytes = 0;
    }

    /// The prepared form of `q`, term by term as [`WriteTxn::encode_quad`] reads it.
    pub(crate) fn prepare(&self, q: &Quad) -> [StagedTerm; 4] {
        #[cfg(test)]
        PREPARED_FOR_TEST.with(|c| c.set(c.get() + 1));
        let s = match &q.subject {
            NamedOrBlankNode::NamedNode(n) => self.key(id::iri_key(n.as_str())),
            NamedOrBlankNode::BlankNode(b) => StagedTerm::Scoped(Term::BlankNode(b.clone())),
        };
        let p = self.key(id::iri_key(q.predicate.as_str()));
        let o = match &q.object {
            t @ (Term::BlankNode(_) | Term::Triple(_)) => StagedTerm::Scoped(t.clone()),
            Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => {
                StagedTerm::Scoped(q.object.clone())
            }
            t => match id::inline_id(t) {
                Some(id) => StagedTerm::Id(id),
                None => match t {
                    // `intern` keys these as `term_key` does: no blank node can occur
                    Term::NamedNode(_) | Term::Literal(_) => self.key(id::term_key(t)),
                    _ => StagedTerm::Plain(t.clone()),
                },
            },
        };
        let g = match &q.graph_name {
            GraphName::DefaultGraph => StagedTerm::Id(Id::DEFAULT_GRAPH),
            GraphName::NamedNode(n) => self.key(id::iri_key(n.as_str())),
            GraphName::BlankNode(b) => StagedTerm::Scoped(Term::BlankNode(b.clone())),
        };
        [s, p, o, g]
    }

    fn key(&self, key: Vec<u8>) -> StagedTerm {
        let base = self.generation.vocab.find(&key).ok();
        StagedTerm::Key { key, base }
    }

    /// Whether ids found in this batch's base vocabulary hold in `generation`.
    pub(crate) fn same_generation(&self, generation: &Generation) -> bool {
        self.generation.uid == generation.uid
    }
}

impl WriteTxn<'_> {
    /// Encode a quad prepared by [`StagedQuads`]; blank node labels are scoped by
    /// `labels`, as in [`encode_quad`](Self::encode_quad). `same_generation` says whether
    /// the base-vocabulary ids of the preparation hold in this transaction's generation.
    pub(crate) fn encode_staged(
        &mut self,
        q: &[StagedTerm; 4],
        same_generation: bool,
        labels: &mut std::collections::HashMap<String, Id>,
    ) -> Result<[Id; 4]> {
        let mut out = [Id::UNDEF; 4];
        for (slot, term) in out.iter_mut().zip(q) {
            *slot = match term {
                StagedTerm::Id(id) => *id,
                StagedTerm::Key { key, base } => match base {
                    Some(i) if same_generation => {
                        // the checks `intern_key` makes before its base lookup
                        self.store.check_branch_writable()?;
                        if self.guard.poisoned {
                            return Err(crate::error::Error::Poisoned);
                        }
                        Id::vocab(*i)
                    }
                    _ => self.intern_key(key)?,
                },
                StagedTerm::Scoped(t) => self.intern_scoped(t, labels)?,
                StagedTerm::Plain(t) => self.intern(t)?,
            };
        }
        Ok(out)
    }

    /// Encode and insert every quad of `staged`. Returns how many were new.
    pub(crate) fn insert_staged(
        &mut self,
        staged: &StagedQuads,
        labels: &mut std::collections::HashMap<String, Id>,
        mut check: impl FnMut(usize) -> Result<()>,
    ) -> Result<u64> {
        let same = staged.same_generation(&self.base.generation);
        let mut inserted = 0;
        for (i, q) in staged.quads.iter().enumerate() {
            check(i)?;
            let ids = self.encode_staged(q, same, labels)?;
            if self.insert(ids)? {
                inserted += 1;
            }
        }
        Ok(inserted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commit::CommitKind;
    use oxrdf::{BlankNode, Literal, NamedNode};

    fn quads() -> Vec<Quad> {
        let iri = |s: &str| NamedNode::new(s).unwrap();
        vec![
            Quad::new(
                iri("urn:a"),
                iri("urn:p"),
                iri("urn:b"),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                iri("urn:a"),
                iri("urn:p"),
                Literal::new_simple_literal("text"),
                GraphName::NamedNode(iri("urn:g")),
            ),
            Quad::new(
                iri("urn:a"),
                iri("urn:n"),
                Literal::new_typed_literal("42", iri("http://www.w3.org/2001/XMLSchema#integer")),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                BlankNode::new("x").unwrap(),
                iri("urn:p"),
                BlankNode::new("x").unwrap(),
                GraphName::DefaultGraph,
            ),
            Quad::new(
                BlankNode::new("y").unwrap(),
                iri("urn:new"),
                Literal::new_language_tagged_literal("hi", "en").unwrap(),
                GraphName::BlankNode(BlankNode::new("x").unwrap()),
            ),
        ]
    }

    /// The lower bound never passes what a prepared quad holds, so it refuses only quads
    /// that preparing would refuse.
    #[test]
    fn the_lower_bound_of_a_prepared_quad_stays_below_its_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let staged = StagedQuads::new(&store);
        let iri = |s: &str| NamedNode::new(s).unwrap();
        let mut all = quads();
        all.push(Quad::new(
            iri("urn:a"),
            iri("urn:p"),
            Literal::new_simple_literal("x".repeat(1000)),
            GraphName::DefaultGraph,
        ));
        all.push(Quad::new(
            iri("urn:a"),
            iri("urn:p"),
            Literal::new_typed_literal(
                "1".repeat(100),
                iri("http://www.w3.org/2001/XMLSchema#integer"),
            ),
            GraphName::DefaultGraph,
        ));
        for q in &all {
            assert!(
                quad_bytes_at_least(q) <= quad_bytes(&staged.prepare(q)),
                "{q}"
            );
        }
    }

    /// Staged encoding gives the ids that direct encoding gives, before and after the
    /// terms reach the base vocabulary, and when the generation changes in between.
    #[test]
    fn staged_quads_encode_as_parsed_quads_do() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        store
            .load(&[crate::io::Source::from_bytes(
                b"<urn:a> <urn:p> <urn:b> .\n".to_vec(),
                crate::io::RdfFormat::NQuads,
                None,
            )])
            .unwrap();
        for rebuild in [false, true] {
            let mut staged = StagedQuads::new(&store);
            for q in quads() {
                staged.push(&q);
            }
            if rebuild {
                // the staged base ids no longer hold once the generation changes
                store.compact().unwrap();
            }
            let mut txn = store.write_with(CommitKind::Update, Default::default());
            let same = staged.same_generation(&txn.base.generation);
            assert_eq!(same, !rebuild);
            let start = txn.guard.next_bnode;
            let mut labels = Default::default();
            let got: Vec<[Id; 4]> = staged
                .quads
                .iter()
                .map(|q| txn.encode_staged(q, same, &mut labels).unwrap())
                .collect();
            txn.discard_terms().unwrap();
            drop(txn);
            let mut txn = store.write_with(CommitKind::Update, Default::default());
            assert_eq!(txn.guard.next_bnode, start);
            let mut labels = Default::default();
            let want: Vec<[Id; 4]> = quads()
                .iter()
                .map(|q| txn.encode_quad(q, &mut labels).unwrap())
                .collect();
            txn.discard_terms().unwrap();
            assert_eq!(got, want);
        }
    }
}
