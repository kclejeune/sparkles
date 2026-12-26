//! Applying an RDF Patch to a store ([`Store::apply_patch`]), as Fuseki's `patch`
//! operation applies one: the whole patch is one write transaction, and one commit of
//! kind `patch`.
//!
//! * `TX`, `TC` and `Z` are markers. `TA` anywhere aborts the whole patch, and nothing is
//!   applied.
//! * `A` and `D` rows apply in order through the transaction, so an add followed by a
//!   delete of the same quad leaves it absent.
//! * `PA` and `PD` change the dataset's prefix map together with the commit of the data,
//!   under the same publication checks. A graph term on them does not narrow the change,
//!   since a dataset has one prefix map.
//! * `H prev` naming a commit of this dataset is a precondition: the patch applies only
//!   when that commit is the head. The other headers are read and ignored, except
//!   `message`, which gives the commit a message when the write has none.
//! * A blank node label is local to the patch, as in `INSERT DATA`, unless the patch's
//!   leading headers name a commit of this dataset in `prev`. Then a label in the stored
//!   form `b<hex>` names the stored node with that number when the dataset has
//!   allocated it, which is the case of a patch read from this dataset's own diff or
//!   change feed.

use super::{MAX_PREFIX_IRI_BYTES, MAX_PREFIX_NAME_BYTES};
use super::{PreparedPrefixes, Store, WriteTxn, bnode_for, parse_bnode_label, valid_prefix_name};
use crate::builder::{ObjectClass, encode_quad_slots, literal_key};
use crate::commit::{CommitKind, Receipt};
use crate::error::{Error, Result};
use crate::guard::{Precondition, WriteOptions};
use crate::id::{self, Id};
use crate::patch::{PatchError, PatchErrorKind, PatchReader, PatchRow};
use crate::sparql::cdt;
use oxrdf::{GraphName, NamedOrBlankNode, Quad, Term, Triple};
use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// How to apply a patch.
#[derive(Clone, Debug, Default)]
pub struct PatchOptions {
    /// the write's options: validation, message, deadline, graphs, dry run
    pub write: WriteOptions,
    /// the binary (RDF Thrift) form instead of the text form
    pub binary: bool,
}

/// What applying a patch did.
#[derive(Clone, Debug)]
pub struct PatchOutcome {
    /// the commit, or the unchanged head when the patch changed no data or aborted
    pub receipt: Receipt,
    /// the rows read (up to a `TA` that aborted the patch)
    pub rows: u64,
    /// `A` rows that added a quad
    pub inserted: u64,
    /// `D` rows that removed a quad
    pub deleted: u64,
    /// a `TA` row aborted the patch: nothing was applied
    pub aborted: bool,
    /// an own-dataset `prev` was successfully checked against the transaction head
    pub prev_checked: bool,
    /// `PA` rows that changed the prefix map
    pub prefixes_set: u64,
    /// `PD` rows that removed a prefix
    pub prefixes_removed: u64,
}

/// A prefix change of a `PA` or `PD` row.
enum PrefixOp {
    Set(String, String),
    Remove(String),
}

/// The `PA` and `PD` rows of a patch in order, published with its commit.
pub(super) struct PrefixEdits {
    ops: Vec<PrefixOp>,
    /// the prefixes set and removed, once they are prepared for publication
    applied: parking_lot::Mutex<(u64, u64)>,
}

/// The prefix filter's answers for [`PrefixEdits`], and the filter that gave them.
pub(super) struct PrefixEditEval {
    filter_gen: u64,
    /// names that the edits must leave alone
    kept: BTreeSet<String>,
}

/// The commit `n` of dataset `id` that a commit IRI (`urn:uuid:<id>#commit:<n>`) names.
pub fn parse_commit_iri(iri: &str) -> Option<(uuid::Uuid, u64)> {
    let rest = iri.strip_prefix("urn:uuid:")?;
    let (id, seq) = rest.split_once("#commit:")?;
    Some((uuid::Uuid::parse_str(id).ok()?, seq.parse().ok()?))
}

/// The blank nodes a patch names.
struct Labels {
    /// stored labels (`b<hex>`) name stored nodes
    stored: bool,
    local: HashMap<String, Id>,
}

impl Labels {
    fn get(&self, txn: &WriteTxn<'_>, label: &str) -> Option<Id> {
        if self.stored
            && let Some(id) = parse_bnode_label(label)
            && txn.bnode_allocated(id)
        {
            return Some(id);
        }
        self.local.get(label).copied()
    }

    fn get_or_new(&mut self, txn: &mut WriteTxn<'_>, label: &str) -> Id {
        if let Some(id) = self.get(txn, label) {
            return id;
        }
        let id = txn.new_bnode();
        self.local.insert(label.to_string(), id);
        id
    }
}

/// `t` with each blank node replaced by the stored label of the node `f` gives it, or
/// `None` when `f` gives none.
fn relabel(t: &Term, f: &mut impl FnMut(&str) -> Option<Id>) -> Option<Term> {
    Some(match t {
        Term::BlankNode(b) => Term::BlankNode(bnode_for(f(b.as_str())?)),
        Term::Triple(tr) => {
            let s = match &tr.subject {
                NamedOrBlankNode::BlankNode(b) => {
                    NamedOrBlankNode::BlankNode(bnode_for(f(b.as_str())?))
                }
                s => s.clone(),
            };
            let o = relabel(&tr.object, f)?;
            Term::Triple(Box::new(Triple::new(s, tr.predicate.clone(), o)))
        }
        Term::Literal(l) if cdt::may_name_bnodes(l) => {
            let mut ok = true;
            let l = cdt::relabel_literal(l, &mut |b| match f(b) {
                Some(id) => id::bnode_label(id.payload()),
                None => {
                    ok = false;
                    b.to_string()
                }
            });
            match l {
                Some(l) if ok => Term::Literal(l),
                Some(_) => return None,
                None => t.clone(),
            }
        }
        t => t.clone(),
    })
}

fn graph_term(g: &GraphName) -> Option<Term> {
    match g {
        GraphName::DefaultGraph => None,
        GraphName::NamedNode(n) => Some(Term::NamedNode(n.clone())),
        GraphName::BlankNode(b) => Some(Term::BlankNode(b.clone())),
    }
}

/// The ids of an `A` row's quad, making new blank nodes for new labels.
fn encode_add(txn: &mut WriteTxn<'_>, labels: &mut Labels, q: &Quad) -> Result<[Id; 4]> {
    encode_quad_slots(q, |_, term| match term {
        ObjectClass::Blank(label) => Ok(labels.get_or_new(txn, label)),
        ObjectClass::Inline(id) => Ok(id),
        ObjectClass::Nested(t) => {
            let before = labels.local.len();
            let resolved =
                relabel(t, &mut |b| Some(labels.get_or_new(txn, b))).expect("allocating resolver");
            // With an own-dataset prev, a later allocation in this term can
            // make an earlier b<hex> label refer to a stored node. Resolve
            // against the completed scope, as a subsequent delete will.
            if labels.stored && labels.local.len() != before {
                drop(resolved);
                let stored = relabel(t, &mut |b| labels.get(txn, b)).expect("labels allocated");
                txn.intern(&stored)
            } else {
                txn.intern(&resolved)
            }
        }
        ObjectClass::Iri(iri) => txn.intern_key(&id::iri_key(iri)),
        ObjectClass::Literal(l) => txn.intern_key(&literal_key(l)),
    })
}

/// Deletes only look up existing labels and keys. A missing component
/// invalidates the whole triple or CDT value without consuming a blank ID.
fn encode_delete(txn: &WriteTxn<'_>, labels: &Labels, q: &Quad) -> Result<[Id; 4]> {
    encode_quad_slots(q, |_, term| {
        let found = match term {
            ObjectClass::Blank(label) => labels.get(txn, label),
            ObjectClass::Inline(id) => Some(id),
            ObjectClass::Nested(t) => relabel(t, &mut |b| labels.get(txn, b))
                .and_then(|t| txn.lookup_key(&id::term_key(&t))),
            ObjectClass::Iri(iri) => txn.lookup_key(&id::iri_key(iri)),
            ObjectClass::Literal(l) => txn.lookup_key(&literal_key(l)),
        };
        Ok(found.unwrap_or(Id::UNDEF))
    })
}

/// A term error of row `row`: an engine error raised while a row's terms were stored.
fn row_error(e: Error, row: u64) -> Error {
    match e {
        Error::Invalid(msg) => {
            let mut p = PatchError::new(PatchErrorKind::Term, msg);
            p.row = Some(row);
            Error::Patch(Box::new(p))
        }
        e => e,
    }
}

impl Store {
    /// Apply an RDF Patch, in the text or the binary form, as one write transaction, as
    /// Fuseki applies one. A patch that changes data makes one commit of kind `patch`.
    /// A failed patch applies nothing: a syntax or term error is [`Error::Patch`], and so
    /// is a `prev` header that names a commit of this dataset other than the head.
    pub fn apply_patch(&self, r: impl Read, o: &PatchOptions) -> Result<PatchOutcome> {
        self.check_writable_role()?;
        let mut reader = PatchReader::new(r, o.binary);
        let mut opts = o.write.clone();
        // the leading headers decide the precondition, the message and the blank nodes
        let mut first = None;
        let mut prev_requested = false;
        let mut stored = false;
        while let Some(row) = reader.next_row()? {
            let PatchRow::Header(name, value) = &row else {
                first = Some(row);
                break;
            };
            match name.as_str() {
                "prev" => {
                    if let Some(n) = self.own_commit(value) {
                        prev_requested = true;
                        stored = true;
                        opts.precondition = Some(prev_precondition(
                            opts.precondition.take(),
                            value_iri(value),
                            n,
                        ));
                    }
                }
                "message" => header_message(&mut opts, value)?,
                _ => {}
            }
        }
        let mut txn = self.try_write_with(CommitKind::Patch, opts)?;
        let mut head_check_ran = txn.opts.dry_run.is_none() && txn.opts.precondition.is_some();
        let mut prev_checked = prev_requested && head_check_ran;
        let mut labels = Labels {
            stored,
            local: HashMap::new(),
        };
        let mut rows = reader.rows();
        let (mut inserted, mut deleted) = (0u64, 0u64);
        let mut prefixes = Vec::new();
        // adds are held while no delete has come, so that a patch of adds only can
        // take the bulk path
        let mut adds: Vec<[Id; 4]> = Vec::new();
        let mut deleting = false;
        let mut aborted = false;
        let mut next = first;
        loop {
            let row = match next.take() {
                Some(r) => r,
                None => match reader.next_row()? {
                    Some(r) => {
                        rows = reader.rows();
                        r
                    }
                    None => break,
                },
            };
            if rows.is_multiple_of(4096) {
                txn.opts.check()?;
            }
            match row {
                PatchRow::Header(name, value) => match name.as_str() {
                    "prev" => {
                        if let Some(n) = self.own_commit(&value) {
                            let head = txn.guard.head.seq;
                            if n != head {
                                return Err(self.after_refusal(
                                    PatchError::prev_mismatch(&value_iri(&value), n, head).into(),
                                    Some(&txn.opts),
                                ));
                            }
                            prev_checked = true;
                            head_check_ran = true;
                        }
                    }
                    "message" if txn.opts.message.is_none() => {
                        header_message(&mut txn.opts, &value)?
                    }
                    _ => {}
                },
                PatchRow::Begin | PatchRow::Commit | PatchRow::Segment => {}
                PatchRow::Abort => {
                    aborted = true;
                    break;
                }
                PatchRow::Add(q) => {
                    check_graph(&txn, &q)?;
                    let ids =
                        encode_add(&mut txn, &mut labels, &q).map_err(|e| row_error(e, rows))?;
                    if deleting {
                        inserted += txn.insert(ids)? as u64;
                    } else {
                        adds.push(ids);
                    }
                }
                PatchRow::Delete(q) => {
                    check_graph(&txn, &q)?;
                    if !deleting {
                        deleting = true;
                        for ids in std::mem::take(&mut adds) {
                            inserted += txn.insert(ids)? as u64;
                        }
                    }
                    let ids = encode_delete(&txn, &labels, &q)?;
                    if ids.contains(&Id::UNDEF) {
                        // a quad of terms the store lacks deletes nothing, but protections
                        // are checked all the same, as for DELETE DATA
                        let graph = graph_term(&q.graph_name);
                        txn.check_requested(ids, q.predicate.as_str(), graph.as_ref())?;
                    } else {
                        deleted += txn.delete(ids)? as u64;
                    }
                }
                PatchRow::PrefixSet(p, iri) => {
                    self.check_prefix_row(&txn, &p, Some(&iri))
                        .map_err(|e| row_error(e, rows))?;
                    prefixes.push(PrefixOp::Set(p, iri));
                }
                PatchRow::PrefixRemove(p) => {
                    self.check_prefix_row(&txn, &p, None)
                        .map_err(|e| row_error(e, rows))?;
                    prefixes.push(PrefixOp::Remove(p));
                }
            }
        }
        if aborted && txn.opts.dry_run.is_some() {
            // An aborted patch is a write without a change. Its commit below ends the dry
            // run with that preview, which also reports the precondition.
            txn.discard_patch_rows();
            adds.clear();
            prefixes.clear();
        } else if aborted {
            if head_check_ran && self.current.load().commit < txn.guard.head.seq {
                self.drain_group(&mut txn.guard, Some(&txn.opts))?;
            }
            let receipt = txn.published_abort_receipt()?;
            drop(txn);
            return Ok(PatchOutcome {
                receipt,
                rows,
                inserted: 0,
                deleted: 0,
                aborted: true,
                prev_checked,
                prefixes_set: 0,
                prefixes_removed: 0,
            });
        }
        let edits = (!prefixes.is_empty()).then(|| {
            Arc::new(PrefixEdits {
                ops: prefixes,
                applied: Default::default(),
            })
        });
        // the prefix map the patch leaves must fit, before anything is written
        if let Some(edits) = &edits {
            self.check_prefix_edits(edits)?;
        }
        let bulk = txn.bulk_plan(super::load_plan::Entry::Patch, adds.len(), deleting)
            == super::load_plan::LoadPlan::Bulk;
        if bulk {
            txn.insert_bulk(std::mem::take(&mut adds))?;
        } else {
            for ids in std::mem::take(&mut adds) {
                inserted += txn.insert(ids)? as u64;
            }
        }
        txn.prefix_edits = edits.clone();
        let receipt = txn.commit()?;
        if bulk && receipt.committed {
            inserted = receipt.commit.inserted;
        }
        let (prefixes_set, prefixes_removed) = edits.map_or((0, 0), |e| *e.applied.lock());
        Ok(PatchOutcome {
            receipt,
            rows,
            inserted,
            deleted,
            aborted: false,
            prev_checked,
            prefixes_set,
            prefixes_removed,
        })
    }

    /// The commit of this dataset (or an ancestor in its promotion lineage) that a `prev`
    /// value names, if it names one (spec F10 §2.2, §4.7).
    fn own_commit(&self, value: &Term) -> Option<u64> {
        let Term::NamedNode(n) = value else {
            return None;
        };
        parse_commit_iri(n.as_str())
            .filter(|(id, seq)| {
                matches!(
                    self.check_lineage(*id, *seq),
                    crate::replication::LineageCheck::Current
                        | crate::replication::LineageCheck::AncestorCovered(_)
                )
            })
            .map(|(_, n)| n)
    }

    /// A `PA` or `PD` row: refused to a write limited to some graphs (which cannot
    /// change the prefixes), and checked as [`Store::set_prefix`] checks a prefix.
    fn check_prefix_row(&self, txn: &WriteTxn<'_>, prefix: &str, iri: Option<&str>) -> Result<()> {
        if txn.opts.graphs.is_some() {
            return Err(Error::NotPermitted(
                "a patch with prefix rows (PA, PD) needs write access to the whole dataset".into(),
            ));
        }
        if prefix.len() > MAX_PREFIX_NAME_BYTES || !valid_prefix_name(prefix) {
            return Err(Error::invalid(format!("invalid prefix name {prefix:?}")));
        }
        if let Some(iri) = iri {
            if iri.len() > MAX_PREFIX_IRI_BYTES {
                return Err(Error::invalid(format!(
                    "prefix IRI longer than {MAX_PREFIX_IRI_BYTES} bytes"
                )));
            }
            oxrdf::NamedNode::new(iri)
                .map_err(|e| Error::invalid(format!("invalid IRI {iri:?}: {e}")))?;
        }
        Ok(())
    }

    /// Refuse a patch whose prefix map would not fit within
    /// [`StoreOptions::max_prefixes`](super::StoreOptions), before anything is written.
    fn check_prefix_edits(&self, edits: &PrefixEdits) -> Result<()> {
        let eval = self.evaluate_edits(edits);
        let prepared = self.prepare_prefix_edits(edits, &eval)?;
        if prepared.skipped > 0 {
            return Err(Error::invalid(format!(
                "the patch would give the dataset more than {} prefixes",
                self.opts.max_prefixes
            )));
        }
        Ok(())
    }

    /// Run the prefix filter for the names the edits set. It is user code, so it runs
    /// before any publication gate or prefix lock is held.
    pub(super) fn evaluate_edits(&self, edits: &PrefixEdits) -> PrefixEditEval {
        let filter_gen = self.prefix_filter.lock().0;
        // a name the settings keep, or one the runtime layer removes, is left alone, as
        // for the prefixes of loaded data (spec C20 §3.4)
        let kept = edits
            .ops
            .iter()
            .filter_map(|op| match op {
                PrefixOp::Set(p, _) if !self.data_may_bind(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        PrefixEditEval { filter_gen, kept }
    }

    /// Apply the edits in order to a copy of the prefix map, and return it with the locks
    /// that keep it current until it is installed. A new prefix that another request's
    /// change has left no room for is skipped. So is every name set when the filter
    /// changed after `eval`, since its answer is then unknown.
    pub(super) fn prepare_prefix_edits(
        &self,
        edits: &PrefixEdits,
        eval: &PrefixEditEval,
    ) -> Result<PreparedPrefixes<'_>> {
        let removed_names = self.removed_prefixes.lock();
        let cur = self.prefixes.lock();
        if self.prefixes_poisoned.load(Ordering::Acquire) {
            return Err(Error::Poisoned);
        }
        let unchecked = {
            let slot = self.prefix_filter.lock();
            slot.1.is_some() && slot.0 != eval.filter_gen
        };
        let mut next = cur.clone();
        let (mut set, mut removed, mut skipped) = (0, 0, 0);
        for op in &edits.ops {
            match op {
                PrefixOp::Set(p, iri) => {
                    if next.get(p) == Some(iri)
                        || unchecked
                        || eval.kept.contains(p)
                        || removed_names.contains(p)
                    {
                        continue;
                    }
                    if !next.contains_key(p) && self.prefixes_full(next.len()) {
                        skipped += 1;
                        continue;
                    }
                    next.insert(p.clone(), iri.clone());
                    set += 1;
                }
                PrefixOp::Remove(p) => {
                    if next.remove(p).is_some() {
                        removed += 1;
                    }
                }
            }
        }
        *edits.applied.lock() = (set, removed);
        let next = (next != *cur).then_some(next);
        Ok(PreparedPrefixes {
            staged_fence: None,
            _removed: removed_names,
            cur,
            next,
            skipped,
        })
    }

    /// Install the edits of a patch that changes no data. The caller holds the
    /// publication gate, and the branch stays live until the map is saved. A protected
    /// branch refuses edits that would change the map, as it refuses changes of data.
    pub(super) fn apply_prefix_edits(
        &self,
        edits: &PrefixEdits,
        eval: &PrefixEditEval,
        kind: CommitKind,
    ) -> Result<()> {
        crate::sparql::extensions::check_family(self.owner_dataset_id())?;
        let _fence = self.lock_branch_publish_fence()?;
        let mut prepared = self.prepare_prefix_edits(edits, eval)?;
        if let Some(next) = prepared.next.take() {
            self.check_protected(kind)?;
            self.save_prefixes(&next)?;
            *prepared.cur = next;
            self.bump_query_config_revision();
        }
        let skipped = prepared.skipped;
        drop(prepared);
        self.warn_skipped_prefixes(skipped);
        Ok(())
    }
}

impl WriteTxn<'_> {
    /// Forget the quads that the rows of an aborted patch changed. The rows hold no bulk
    /// batch and stage no prefixes before the patch ends, and a dry run removes the terms
    /// they added when it drops the transaction.
    fn discard_patch_rows(&mut self) {
        self.delta = self.base.delta.clone();
        self.log.clear();
        self.net_ins = 0;
        self.net_del = 0;
        // the rows of an aborted patch ask for no write
        self.requested = None;
    }

    /// Capture one published identity while this transaction still owns the writer.
    /// Publication appends metadata before swapping current; catalog newest can be ahead.
    fn published_abort_receipt(&self) -> Result<Receipt> {
        let catalog = self.store.catalog.lock();
        let seq = self.store.current.load().commit;
        let commit = catalog.get(seq).ok_or_else(|| {
            Error::Corrupt(format!(
                "published commit {seq} is missing from the commit catalog"
            ))
        })?;
        // The writer excludes pruning and new annotation appends during this capture.
        let annotation = self
            .store
            .annotations
            .lock()
            .get(seq)
            .cloned()
            .unwrap_or_default();
        Ok(Receipt {
            dataset_id: self.store.owner_dataset_id(),
            committed: false,
            commit,
            validation: None,
            annotation,
        })
    }
}

/// A write limited to some graphs may change a row's graph: checked before the row's
/// terms are looked up, so that the answer never depends on the data.
fn check_graph(txn: &WriteTxn<'_>, q: &Quad) -> Result<()> {
    let Some(access) = &txn.opts.graphs else {
        return Ok(());
    };
    let g = graph_term(&q.graph_name);
    if access.writable(g.as_ref()) {
        Ok(())
    } else {
        Err(crate::access::GraphAccess::refused(g.as_ref()))
    }
}

fn value_iri(v: &Term) -> String {
    match v {
        Term::NamedNode(n) => n.as_str().to_string(),
        t => t.to_string(),
    }
}

/// The write's precondition and the check that commit `n` is the head.
fn prev_precondition(before: Option<Precondition>, prev: String, n: u64) -> Precondition {
    Precondition::new(move |head| {
        if let Some(b) = &before {
            b.check(head)?;
        }
        if head.commit == n {
            Ok(())
        } else {
            Err(PatchError::prev_mismatch(&prev, n, head.commit).into())
        }
    })
}

/// A `message` header with a string value gives the commit its message.
fn header_message(opts: &mut WriteOptions, value: &Term) -> Result<()> {
    if opts.message.is_some() {
        return Ok(());
    }
    if let Term::Literal(l) = value
        && l.datatype() == oxrdf::vocab::xsd::STRING
    {
        opts.message = crate::annotations::validate_user_message(l.value())?;
    }
    Ok(())
}
