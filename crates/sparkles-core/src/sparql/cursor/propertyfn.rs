//! Resumable streaming reader for leaf ARQ property functions (`Kind::PropertyFn` with
//! no plan input children, item 829).
//!
//! Store-backed property functions (`list:member`, `list:index`, `list:length`,
//! `apf:container`/`bag`/`seq`/`alt`, `rdfs:member`) stream index ranges and collection
//! walks a batch at a time under the query's memory budget, and `apf:strSplit` streams
//! tokens without materializing the split vector. Scalar constant functions (`apf:concat`,
//! `apf:str`, `apf:splitIRI`, `apf:assign`, `apf:bnode`, `apf:versionARQ`) emit their
//! 0-or-1 row on first pull.
//!
//! Nothing runs before the first pull, because operators are also built only to test
//! whether an EXISTS pattern streams.
use super::{Buffer, pull_growing_batch};
use crate::error::Result;
use crate::sparql::arqpf::LeafReader;
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::{Kind, Node};
use std::sync::Arc;

/// Whether a plan node runs as a native leaf property-function reader.
pub(super) fn eligible(node: &Node) -> bool {
    matches!(node.kind, Kind::PropertyFn(_)) && node.children.is_empty()
}

pub(super) struct PropertyFn {
    node: Node,
    opened: bool,
    reader: Option<LeafReader>,
}

impl PropertyFn {
    pub(super) fn new(node: Node) -> Self {
        Self {
            node,
            opened: false,
            reader: None,
        }
    }

    pub(super) fn release(&mut self) {
        self.opened = true;
        self.reader = None;
    }

    pub(super) fn done(&self) -> bool {
        self.opened && self.reader.is_none()
    }

    pub(super) fn next(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        let r = self.pull(ctx, cap);
        if r.is_err() {
            self.release();
        }
        r
    }

    fn pull(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        if !self.opened {
            self.opened = true;
            let Kind::PropertyFn(spec) = &self.node.kind else {
                unreachable!("a PropertyFn node")
            };
            let reader = LeafReader::open(ctx, spec, &self.node.vars)?;
            self.reader = Some(reader);
        }
        let Some(reader) = &mut self.reader else {
            return Ok(None);
        };
        let (mut b, ended) =
            pull_growing_batch(ctx, &self.node.vars, cap, false, |table, target| {
                reader.next(ctx, table, target)
            })?;
        if ended {
            self.reader = None;
        }
        b.reconcile()?;
        Ok((b.table.len > 0).then_some(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::arqpf::{PfKind, PfSpec};
    use crate::sparql::ctx::OwnedCharge;
    use crate::sparql::plan::{GraphFilter, PathEnd};
    use crate::store::{Store, StoreOptions};
    use std::sync::atomic::Ordering;

    /// A zero-column (`vars = []`) pull that returns > 64 rows grows its output buffer
    /// charge only at final `b.reconcile()`. Releasing `self.reader` before `b.reconcile()`
    /// prevents overlapping the exhausted reader's retained charge (such as `LeafReader`'s
    /// predicate-number cache) with the final reconciled buffer.
    #[test]
    fn zero_column_property_fn_releases_reader_before_final_reconcile() {
        const FIRST_PULL: usize = 450;
        const SECOND_PULL: usize = 440;
        const ITEMS: usize = FIRST_PULL + SECOND_PULL;

        let store = Store::in_memory(StoreOptions::default());
        let mut ttl =
            String::from("<urn:bag> a <http://www.w3.org/1999/02/22-rdf-syntax-ns#Bag> .\n");
        for i in 1..=ITEMS {
            ttl.push_str(&format!(
                "<urn:bag> <http://www.w3.org/1999/02/22-rdf-syntax-ns#_{i}> 42 .\n"
            ));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                ttl.into_bytes(),
                oxrdfio::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let bag = snap.lookup_iri("urn:bag").unwrap();
        let member = snap
            .lookup_term(&oxrdf::Term::Literal(oxrdf::Literal::from(42i64)))
            .unwrap();

        let make_ctx = || -> Arc<Ctx> {
            let mut raw = Ctx::new(snap.clone());
            raw.mem_limit = 16 << 20;
            raw.enable_cursor_accounting().unwrap();
            let ctx = Arc::new(raw);
            ctx.attach_owner();
            ctx
        };

        let make_node = || {
            let spec = PfSpec {
                kind: PfKind::Container(None),
                slots: vec![PathEnd::Const(bag), PathEnd::Const(member)],
                inputs: Default::default(),
                graph: GraphFilter::Default,
            };
            Node::leaf(
                Kind::PropertyFn(Box::new(spec)),
                Vec::new(),
                1.0,
                "pf".into(),
            )
        };

        let ctx = make_ctx();
        let mut pf = PropertyFn::new(make_node());

        // First pull populates `LeafReader::numbers` past 448 entries (resizing to its
        // final 1024-bucket capacity) so the second pull incurs no hash-map growth.
        let first = pf
            .next(&ctx, FIRST_PULL)
            .unwrap()
            .expect("first zero-column pull emits rows");
        assert_eq!(first.table.len, FIRST_PULL);
        assert_eq!(first.table.width(), 0);
        assert!(!pf.done());
        drop(first);

        let reader_and_baseline = ctx.memory().live.load(Ordering::Relaxed);
        // Leave 1_200 B of headroom: enough for initial Buffer::new(ctx, &[], 64) (640 B)
        // plus one transient predicate decode (~488 B), and even after the 2_048 B scan
        // chunk shrinks at EOF (leaving ~2_608 B), strictly less than the additional
        // (440 * 8 + 128 - 640 = 3_008 B) that final `b.reconcile()` requires unless
        // `self.reader = None` releases `LeafReader`'s retained predicate map first.
        let hold = OwnedCharge::new(&ctx, ctx.memory_remaining().saturating_sub(1_200)).unwrap();
        let second = pf
            .next(&ctx, 1024)
            .unwrap()
            .expect("second zero-column pull succeeds after releasing reader before reconcile");
        assert_eq!(second.table.len, SECOND_PULL);
        assert_eq!(second.table.width(), 0);
        assert!(pf.done());

        let live_with_second = ctx.memory().live.load(Ordering::Relaxed);
        drop(second);
        let live_after_second = ctx.memory().live.load(Ordering::Relaxed);
        drop(hold);
        let baseline_after_drop = ctx.memory().live.load(Ordering::Relaxed);

        let final_buf_bytes = live_with_second.saturating_sub(live_after_second);
        let reader_bytes = reader_and_baseline.saturating_sub(baseline_after_drop);
        assert_eq!(final_buf_bytes, (SECOND_PULL as u64) * 8 + 128);
        assert!(
            reader_bytes > final_buf_bytes,
            "reader charge ({reader_bytes}) must exceed final buffer ({final_buf_bytes})"
        );
    }
}
