//! Whole-input demand for cursor operators. Borrow the plan while collecting so
//! scans can size their columns once and joins can probe in Rayon pieces. A
//! prefix, including the child of a LIMIT, still uses resumable pulls.
use super::{Ctx, Node, PlanInfo, Result, VarId, exec};
use crate::sparql::table::{Materialized, RetainedTable};
use std::time::Instant;

/// Collect an application plan and retain the columns' credit until the table drops.
pub fn collect_table(ctx: &std::sync::Arc<Ctx>, n: &Node) -> Result<(RetainedTable, PlanInfo)> {
    if ctx.shared().is_none() {
        ctx.attach_owner();
    }
    let (output, info) = collect_plan(ctx, n)?;
    Ok((output.into_retained(ctx)?, info))
}

pub(in crate::sparql) fn collect_owned(
    ctx: &Ctx,
    n: &Node,
) -> Result<(Materialized<'static>, PlanInfo)> {
    // The caller already chose a materializing leaf or fallback. Do not
    // construct another resumable operator for that same node.
    let (output, info) = collect_with_header(ctx, n, Header::Barrier)?;
    Ok((output.into_lease_owned(ctx)?, info))
}

pub(crate) fn collect_plan<'ctx>(
    ctx: &'ctx Ctx,
    n: &Node,
) -> Result<(Materialized<'ctx>, PlanInfo)> {
    let (rows, plan, _) = super::pull_planned(ctx, n, None, true)?;
    Ok((rows, plan))
}

/// Consume a resumable source up to the requested prefix or to exhaustion.
/// A whole result can adopt its first batch. A prefix must copy only the
/// requested rows and check the output limit before growing its destination.
pub(super) fn drain(
    ctx: &std::sync::Arc<Ctx>,
    vars: &[VarId],
    limit: usize,
    mut next: impl FnMut(usize) -> Result<Option<super::Buffer>>,
) -> Result<super::Buffer> {
    let mut out = if limit == usize::MAX {
        match next(limit)? {
            Some(batch) => batch,
            None => return super::Buffer::new(ctx, vars, 0),
        }
    } else {
        super::Buffer::new(ctx, vars, 0)?
    };
    while out.table.len < limit {
        let Some(batch) = next(limit - out.table.len)? else {
            break;
        };
        if limit != usize::MAX {
            ctx.check_output(out.table.len + batch.table.len, out.table.width())?;
        }
        super::merge::append(ctx, &mut out, &batch.table, 0..batch.table.len)?;
    }
    Ok(out)
}

/// Who supplies the successful node's plan header. Failures always record
/// their own diagnostics, including when a cursor owns the successful plan.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::sparql) enum Header {
    Full,
    Barrier,
    Checked,
    Cursor,
}

pub(in crate::sparql) fn collect_with_header<'ctx>(
    ctx: &'ctx Ctx,
    n: &Node,
    header: Header,
) -> Result<(Materialized<'ctx>, PlanInfo)> {
    if let Some(branch) = n.graph_singleton() {
        return collect_with_header(ctx, branch, Header::Checked).inspect_err(|_| {
            if let Some(info) = ctx.take_failed(branch) {
                ctx.set_failed(n, info);
            }
        });
    }
    ctx.check()
        .inspect_err(|_| exec::fail(ctx, n, Instant::now(), Vec::new()))?;
    let results = &ctx.snap.results;
    let cacheable =
        ctx.snap.cacheable && ctx.use_cache && results.enabled() && exec::caches(&n.kind);
    let key = if cacheable {
        crate::sparql::cache::key(n, ctx)
    } else {
        None
    };
    // the subtree beside its key, whose footprint a reuse proof and the insertion share
    let plan = crate::sparql::cache::KeyPlan::new(n);
    if let Some(k) = &key {
        let start = Instant::now();
        let hit = results.get_owned(k, &plan, ctx)?;
        if let Some(t) = hit {
            ctx.produced(t.table.len())?;
            let mut info = if header == Header::Cursor {
                PlanInfo::default()
            } else if header == Header::Checked {
                let preparation = ctx.source_preparation.as_ref().expect("checked GRAPH");
                exec::graph_diagnostics::tree(ctx, n, preparation)?
            } else {
                exec::describe(ctx, n)
            };
            info.actual_rows = t.table.len() as i64;
            info.time_ms = start.elapsed().as_secs_f64() * 1000.0;
            info.cached = true;
            // the subtree it was computed from, which did not run this time
            info.children = std::mem::take(&mut info.children)
                .into_iter()
                .map(|c| c.skip("the result of a parent was read from the result cache"))
                .collect();
            return Ok((t, info));
        }
    }
    // External sorting and DISTINCT must see the input as it arrives.
    // Choose their reader before consuming any child. Whole joins and
    // grouping already hand their paid inputs to the partitioner on
    // pressure, without reading a SERVICE or a volatile expression twice.
    let spillable = ctx.spill.is_some()
        && header == Header::Full
        && (super::extsort::eligible(n) || matches!(n.kind, super::Kind::Distinct))
        && ctx.shared().is_some();
    let correlated = header == Header::Full
        && crate::sparql::lateral_batch::stream_outer(ctx, n)?
        && ctx.shared().is_some();
    let (t, mut info) = if spillable || correlated {
        let (table, info, _) = super::pull(ctx, n, usize::MAX)?;
        (table, info)
    } else {
        whole(ctx, n, header, None)?
    };
    if let Some(k) = key {
        info.fidelity_mut().cache_miss = true;
        // only worth caching when recomputation is not trivially cheap
        if info.time_ms >= results.min_ms {
            results.put_with_plan(k, plan, &t.table, ctx);
        }
    }
    Ok((t, info))
}

/// Only the parent may push a residual equality into a cross. Do not probe or
/// populate the unfiltered cross's cache entry for the resulting subset.
fn whole<'ctx>(
    ctx: &'ctx Ctx,
    node: &Node,
    header: Header,
    equality: Option<(VarId, VarId)>,
) -> Result<(Materialized<'ctx>, PlanInfo)> {
    let filtered = exec::string_cross_hint(node);
    let mut read = |index: usize| {
        let child = &node.children[index];
        if index == 0 && filtered.is_some() {
            whole(ctx, child, header, filtered)
        } else {
            collect_with_header(
                ctx,
                child,
                if header == Header::Checked {
                    Header::Checked
                } else {
                    Header::Full
                },
            )
        }
    };
    exec::apply_kernel(
        ctx,
        node,
        exec::Inputs {
            whole: true,
            template: None,
            read: &mut read,
            prior_rows: 0,
        },
        equality,
        header,
    )
}
