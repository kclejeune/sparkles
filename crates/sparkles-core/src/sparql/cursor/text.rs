//! Constant text searches resolve the index on first pull. A limit above the
//! configured maximum uses the same overflow checks as an unlimited search.
//! Both bounded and unlimited scans decode their ranked hits one page at a time.
use super::Buffer;
use crate::error::Result;
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::{Kind, Node};
use std::sync::Arc;

/// Whether a plan node runs as a text reader: a constant search that reads no
/// input, in a build with full-text search.
pub(super) fn eligible(node: &Node) -> bool {
    cfg!(feature = "text")
        && matches!(&node.kind, Kind::TextSearch(spec) if !spec.needs_input())
        && node.children.is_empty()
}

/// What handing out a batch charges for its header, with room to spare (192 bytes on a
/// 64-bit target).
#[cfg_attr(not(feature = "text"), allow(dead_code))]
const PUBLISH: usize = 256;

pub(super) struct Text {
    #[cfg_attr(not(feature = "text"), allow(dead_code))]
    node: Node,
    opened: bool,
    #[cfg(feature = "text")]
    subjects: Option<(Vec<crate::id::Id>, crate::sparql::ctx::OwnedCharge)>,
    #[cfg(feature = "text")]
    reader: Option<(crate::text::Reader, crate::sparql::ctx::OwnedCharge)>,
}

impl Text {
    pub(super) fn new(node: Node) -> Self {
        Self {
            node,
            opened: false,
            #[cfg(feature = "text")]
            subjects: None,
            #[cfg(feature = "text")]
            reader: None,
        }
    }

    /// Drop the hit list and its charge, once nothing reads it any more.
    pub(super) fn release(&mut self) {
        self.opened = true;
        #[cfg(feature = "text")]
        {
            self.reader = None;
            self.subjects = None;
        }
    }

    /// Whether the hits have been read to their end.
    pub(super) fn done(&self) -> bool {
        #[cfg(feature = "text")]
        {
            self.opened && self.reader.is_none()
        }
        #[cfg(not(feature = "text"))]
        {
            self.opened
        }
    }

    /// Only a complete input can restrict the global search. In particular
    /// a page of the probe side would change which hits later pages see.
    #[cfg(feature = "text")]
    pub(super) fn restrict(
        &mut self,
        ctx: &Arc<Ctx>,
        input: &crate::sparql::table::Table,
    ) -> Result<Option<usize>> {
        use crate::sparql::ctx::OwnedCharge;
        use crate::sparql::exec::{TEXT_PUSHDOWN_SUBJECTS, distinct_bound};
        let Kind::TextSearch(spec) = &self.node.kind else {
            return Ok(None);
        };
        if self.opened || input.is_empty() || !ctx.opt.text_subject_pushdown {
            return Ok(None);
        }
        let Some(col) = spec.subjects_pushable().and_then(|v| input.col_of(v)) else {
            return Ok(None);
        };
        // Cover the set, including rehash overlap, and the ordered ID vector.
        let cap = input.len.min(TEXT_PUSHDOWN_SUBJECTS + 1) as u64;
        let Some(mut charge) = OwnedCharge::try_new_optional(ctx, cap * 64 + 256) else {
            return Ok(None);
        };
        let Some(ids) =
            distinct_bound(ctx, input, col, &mut (0..input.len), TEXT_PUSHDOWN_SUBJECTS)?
        else {
            return Ok(None);
        };
        let count = ids.len();
        charge.resize(ids.capacity() as u64 * 8)?;
        self.subjects = Some((ids, charge));
        Ok(Some(count))
    }

    #[cfg(feature = "text")]
    pub(super) fn count_input(&self, ctx: &Ctx) -> Result<Option<u64>> {
        let Kind::TextSearch(spec) = &self.node.kind else {
            unreachable!("a text search node")
        };
        if self.opened || self.subjects.is_some() {
            return Ok(None);
        }
        crate::text::count_documents(ctx, spec)
    }

    /// The next batch of at most `cap` rows, or `None` once the hits have ended.
    #[cfg(feature = "text")]
    pub(super) fn next(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        use crate::sparql::ctx::OwnedCharge;
        let Kind::TextSearch(spec) = &self.node.kind else {
            unreachable!("a text search node")
        };
        if !self.opened {
            self.opened = true;
            let mut charge = OwnedCharge::new(ctx, 0)?;
            let reader = if let Some((subjects, _held)) = self.subjects.take() {
                crate::text::Reader::open_in(
                    ctx,
                    spec,
                    &self.node.vars,
                    Some(&subjects),
                    false,
                    &mut |b| charge.resize(b),
                )?
            } else {
                crate::text::Reader::open(ctx, spec, &self.node.vars, &mut |b| charge.resize(b))?
            };
            self.reader = reader.map(|r| (r, charge));
        }
        let Some((reader, _)) = &mut self.reader else {
            return Ok(None);
        };
        // The hits left bound the batch, and none left ends the answer before a batch.
        // Every hit left goes in a last batch when its buffer fits in what the hit list
        // leaves of the budget, since the hit list is released before the batch is
        // handed out. Any other batch also leaves room for the header it is handed out
        // in, and is not cut when it fits; a larger one is cut to half of what fits, so
        // that an operator above may hold a copy of it.
        let row = self.node.vars.len().max(1) * 8;
        // what `Buffer::new` charges beside its rows
        let buffer = self.node.vars.len() * 40 + 128 + reader.decode_bytes();
        let within = ctx.rows_within_budget(self.node.vars.len());
        let remaining = reader.remaining();
        let rows = if remaining <= cap && remaining <= within.saturating_sub(buffer.div_ceil(row)) {
            remaining
        } else {
            let fit = within.saturating_sub((buffer + PUBLISH).div_ceil(row));
            let want = cap.min(remaining);
            if want <= fit {
                want
            } else {
                want.min((fit / 2).max(1))
            }
        };
        if rows == 0 {
            self.reader = None;
            return Ok(None);
        }
        let mut b = Buffer::new(ctx, &self.node.vars, rows)?;
        let ended = match reader.next(ctx, rows, &mut b.table) {
            Ok(ended) => ended,
            Err(e) => {
                self.reader = None;
                return Err(e);
            }
        };
        if ended {
            self.reader = None;
        }
        b.reconcile()?;
        Ok((b.table.len > 0).then_some(b))
    }

    #[cfg(not(feature = "text"))]
    pub(super) fn next(&mut self, _: &Arc<Ctx>, _: usize) -> Result<Option<Buffer>> {
        unreachable!("a text reader needs the text feature")
    }
}
