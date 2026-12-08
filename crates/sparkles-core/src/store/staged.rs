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
use oxrdf::{GraphNameRef, NamedNode, NamedOrBlankNode, Quad, Term};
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
    /// How many quads [`StagedQuads::prepare_classified`] prepared on this thread.
    pub(crate) static PREPARED_FOR_TEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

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

/// How staging keeps an object term, decided from the borrowed term
/// alone. Sizing and preparation share it, so a quad is sized as it will be prepared.
enum ObjectClass {
    /// interned under the lock with the write's blank node labels
    Scoped,
    /// an inline value
    Inline(Id),
    /// a vocabulary key: an IRI or a literal that is not inline
    Key,
    /// interned under the lock without labels
    Plain,
}

fn object_class(t: &Term) -> ObjectClass {
    match t {
        Term::BlankNode(_) | Term::Triple(_) => ObjectClass::Scoped,
        Term::Literal(l) if crate::sparql::cdt::may_name_bnodes(l) => ObjectClass::Scoped,
        t => match id::inline_id(t) {
            Some(id) => ObjectClass::Inline(id),
            // `intern` keys these as `term_key` does: no blank node can occur
            None if matches!(t, Term::NamedNode(_) | Term::Literal(_)) => ObjectClass::Key,
            None => ObjectClass::Plain,
        },
    }
}

/// The length of the vocabulary key of an IRI: `<` and the IRI.
fn iri_key_len(iri: &str) -> usize {
    iri.len() + 1
}

/// The bytes the prepared object of class `class` holds, from the borrowed term.
fn object_bytes(t: &Term, class: &ObjectClass) -> usize {
    match (class, t) {
        (ObjectClass::Inline(_), _) => 0,
        (ObjectClass::Key, Term::NamedNode(n)) => iri_key_len(n.as_str()),
        (ObjectClass::Key, Term::Literal(l)) => id::literal_key_len(l.as_ref()),
        _ => term_size(t),
    }
}

/// Both RDF sources and parsed INSERT DATA expose these terms by reference.
struct QuadParts<'a> {
    subject: &'a NamedOrBlankNode,
    predicate: &'a NamedNode,
    object: &'a Term,
    graph_name: GraphNameRef<'a>,
}

impl<'a> From<&'a Quad> for QuadParts<'a> {
    fn from(q: &'a Quad) -> Self {
        Self {
            subject: &q.subject,
            predicate: &q.predicate,
            object: &q.object,
            graph_name: q.graph_name.as_ref(),
        }
    }
}

/// The bytes [`quad_bytes`] counts for `q` once prepared, from its borrowed terms and
/// without copying them: the keys' lengths, their datatype IRIs and language tags
/// included, and nothing for an inline object. A key's allocation may round up, so
/// this is a lower bound. A quad whose size would take a batch past
/// [`MAX_STAGED_BYTES`] is never prepared, so one large term is not copied outside the
/// writer lock only to be refused there.
#[cfg(test)]
pub(crate) fn quad_bytes_at_least(q: &Quad) -> usize {
    quad_bytes_classified(&q.into(), &object_class(&q.object))
}

fn quad_bytes_classified(q: &QuadParts<'_>, object: &ObjectClass) -> usize {
    let s = match q.subject {
        NamedOrBlankNode::NamedNode(n) => iri_key_len(n.as_str()),
        NamedOrBlankNode::BlankNode(b) => b.as_str().len(),
    };
    let p = iri_key_len(q.predicate.as_str());
    let o = object_bytes(q.object, object);
    let g = match q.graph_name {
        GraphNameRef::DefaultGraph => 0,
        GraphNameRef::NamedNode(n) => iri_key_len(n.as_str()),
        GraphNameRef::BlankNode(b) => b.as_str().len(),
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
    pub(crate) bytes: usize,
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

    pub(crate) fn len(&self) -> usize {
        self.quads.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.quads.is_empty()
    }

    /// Prepare `q` and keep it.
    #[cfg(test)]
    pub(crate) fn push(&mut self, q: &Quad) {
        let staged = self.prepare(q);
        self.push_prepared(staged);
    }

    /// Keep a quad whose terms have been prepared.
    pub(crate) fn push_prepared(&mut self, q: [StagedTerm; 4]) {
        self.bytes += quad_bytes(&q);
        self.quads.push(q);
        #[cfg(test)]
        let _ = PEAK_BYTES_FOR_TEST.try_with(|p| p.set(p.get().max(self.bytes)));
    }

    /// Forget the prepared quads, once they were encoded under the lock.
    pub(crate) fn clear(&mut self) {
        self.quads.clear();
        self.bytes = 0;
    }

    /// The prepared form of `q`, term by term as [`WriteTxn::encode_quad`] reads it.
    #[cfg(test)]
    pub(crate) fn prepare(&self, q: &Quad) -> [StagedTerm; 4] {
        self.prepare_classified(&q.into(), object_class(&q.object))
    }

    /// The prepared form of `q` when this batch's prepared terms stay within
    /// [`MAX_STAGED_BYTES`] with it, sized before anything is copied. `None`, with
    /// nothing allocated for its terms, when they would not.
    pub(crate) fn prepare_within_cap(&self, q: &Quad) -> Option<[StagedTerm; 4]> {
        self.prepare_capped(&q.into(), MAX_STAGED_BYTES)
    }

    /// Prepare directly from borrowed parser terms, charging the remaining request
    /// budget before allocating any vocabulary key or cloning a scoped term.
    pub(crate) fn push_insert_data(&mut self, q: &spargebra::term::Quad, cap: usize) -> bool {
        let parts = QuadParts {
            subject: &q.subject,
            predicate: &q.predicate,
            object: &q.object,
            graph_name: match &q.graph_name {
                spargebra::term::GraphName::DefaultGraph => GraphNameRef::DefaultGraph,
                spargebra::term::GraphName::NamedNode(n) => GraphNameRef::NamedNode(n.as_ref()),
            },
        };
        if let Some(prepared) = self.prepare_capped(&parts, cap) {
            self.push_prepared(prepared);
            true
        } else {
            false
        }
    }

    fn prepare_capped(&self, q: &QuadParts<'_>, cap: usize) -> Option<[StagedTerm; 4]> {
        let class = object_class(q.object);
        if self.bytes + quad_bytes_classified(q, &class) > cap {
            return None;
        }
        Some(self.prepare_classified(q, class)).filter(|p| self.bytes + quad_bytes(p) <= cap)
    }

    fn prepare_classified(&self, q: &QuadParts<'_>, object: ObjectClass) -> [StagedTerm; 4] {
        #[cfg(test)]
        let _ = PREPARED_FOR_TEST.try_with(|c| c.set(c.get() + 1));
        let s = match q.subject {
            NamedOrBlankNode::NamedNode(n) => self.key(id::iri_key(n.as_str())),
            NamedOrBlankNode::BlankNode(b) => StagedTerm::Scoped(Term::BlankNode(b.clone())),
        };
        let p = self.key(id::iri_key(q.predicate.as_str()));
        let o = match object {
            ObjectClass::Scoped => StagedTerm::Scoped(q.object.clone()),
            ObjectClass::Inline(id) => StagedTerm::Id(id),
            ObjectClass::Key => self.key(id::term_key(q.object)),
            ObjectClass::Plain => StagedTerm::Plain(q.object.clone()),
        };
        let g = match q.graph_name {
            GraphNameRef::DefaultGraph => StagedTerm::Id(Id::DEFAULT_GRAPH),
            GraphNameRef::NamedNode(n) => self.key(id::iri_key(n.as_str())),
            GraphNameRef::BlankNode(b) => StagedTerm::Scoped(Term::BlankNode(b.into_owned())),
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
    use oxrdf::{BlankNode, GraphName, Literal, NamedNode};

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

    /// A literal is sized whole, its datatype IRI and language tag included, before its
    /// key is made: a short literal whose datatype IRI alone passes the byte cap is never
    /// prepared, and an inline double with a long canonical form counts nothing.
    #[test]
    fn a_literal_is_sized_whole_before_its_key_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path(), Default::default()).unwrap();
        let staged = StagedQuads::new(&store);
        let iri = |s: &str| NamedNode::new(s).unwrap();
        let quad = |o: Literal| Quad::new(iri("urn:a"), iri("urn:p"), o, GraphName::DefaultGraph);
        let datatype = format!("urn:{}", "d".repeat(MAX_STAGED_BYTES));
        let typed = quad(Literal::new_typed_literal("x", iri(&datatype)));
        assert!(quad_bytes_at_least(&typed) > MAX_STAGED_BYTES);
        PREPARED_FOR_TEST.with(|c| c.set(0));
        assert!(staged.prepare_within_cap(&typed).is_none());
        assert_eq!(
            PREPARED_FOR_TEST.with(|c| c.get()),
            0,
            "the oversized key was never made"
        );
        let tag = format!("en-{}", "abcdefgh-".repeat(64))
            .trim_end_matches('-')
            .to_string();
        if let Ok(tagged) = Literal::new_language_tagged_literal("x", tag.as_str()) {
            let tagged = quad(tagged);
            assert!(quad_bytes_at_least(&tagged) >= tag.len());
            assert!(quad_bytes_at_least(&tagged) <= quad_bytes(&staged.prepare(&tagged)));
        }
        // a canonical double longer than any heuristic limit is still inline
        let lex = 2f64.powi(256).to_string();
        assert!(lex.len() > 64, "{lex}");
        let double = Literal::new_typed_literal(
            lex.as_str(),
            iri("http://www.w3.org/2001/XMLSchema#double"),
        );
        assert!(
            id::inline_id(&Term::Literal(double.clone())).is_some(),
            "{lex}"
        );
        let double = quad(double);
        let prepared = staged.prepare(&double);
        assert!(matches!(prepared[2], StagedTerm::Id(_)));
        assert!(quad_bytes_at_least(&double) <= quad_bytes(&prepared));
        assert!(staged.prepare_within_cap(&double).is_some());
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
