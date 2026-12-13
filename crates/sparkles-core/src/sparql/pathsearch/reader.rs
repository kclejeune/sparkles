//! Resumable streaming `Reader` and row emission for `SERVICE path:search`.

use super::{
    ActiveJob, Algorithm, AllPathsJob, BidiUnweightedJob, BidiWeightedOutcome, BoundedShortestJob,
    ChargedPatternEdges, Edge, Found, HbMap, HbSet, PathSearchSpec, PrefixCost, SearchContext,
    TreePathIter, TreeStreamJob, VIRT, YenJob, bad, insert_hb_map, insert_hb_set, map_bytes,
    push_hb_map_vec, set_bytes, sort_checked_by_key, sort_dedup_u64_checked, vec_bytes,
};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::ctx::Ctx;
use crate::sparql::plan::PathEnd;
use crate::sparql::table::{Table, VarId};
use crate::sparql::value::Value;
use oxrdf::Term;

struct ForwardJob {
    source: u64,
    any: bool,
    targets: Vec<u64>,
}

/// Charged group input rows and their lookup indices (item 1123).
struct InputState {
    table: Table,
    _table_charge: super::super::ctx::OwnedCharge,
    in_cols: Vec<Option<usize>>,
    rows_by_pair: HbMap<(u64, u64), Vec<u32>>,
    rows_by_source: HbMap<u64, Vec<u32>>,
    rows_by_target: HbMap<u64, Vec<u32>>,
    row_vec_bytes: u64,
}

impl InputState {
    fn index_bytes(&self) -> u64 {
        map_bytes(&self.rows_by_pair)
            .saturating_add(map_bytes(&self.rows_by_source))
            .saturating_add(map_bytes(&self.rows_by_target))
            .saturating_add(self.row_vec_bytes)
            .saturating_add(vec_bytes::<Option<usize>>(self.in_cols.capacity()))
    }
}

struct RowCols {
    src_c: Option<usize>,
    tgt_c: Option<usize>,
    pi_c: Option<usize>,
    ei_c: Option<usize>,
    es_c: Option<usize>,
    ep_c: Option<usize>,
    eo_c: Option<usize>,
    edge_c: Option<usize>,
    len_c: Option<usize>,
    cost_c: Option<usize>,
}

impl RowCols {
    fn new(spec: &PathSearchSpec, vars: &[VarId]) -> Self {
        let pos = |v: Option<VarId>| v.and_then(|v| vars.iter().position(|x| *x == v));
        Self {
            src_c: match spec.source {
                PathEnd::Var(v) => pos(Some(v)),
                _ => None,
            },
            tgt_c: match spec.target {
                PathEnd::Var(v) => pos(Some(v)),
                _ => None,
            },
            pi_c: pos(spec.path_index),
            ei_c: pos(spec.edge_index),
            es_c: pos(spec.edge_s),
            ep_c: pos(spec.edge_p),
            eo_c: pos(spec.edge_o),
            edge_c: pos(spec.edge),
            len_c: pos(spec.length),
            cost_c: pos(spec.cost),
        }
    }
}

struct CurrentEmission {
    pid: u32,
    found: Found,
    is_forward: bool,
    /// For group inputs: 0 = `rows_by_pair`, 1 = `rows_by_source` (or `rows_by_target` when backward).
    phase: u8,
    row_pos: usize,
    edge_at: usize,
}

impl CurrentEmission {
    fn retained_bytes(&self) -> u64 {
        vec_bytes::<Edge>(self.found.edges.capacity())
    }
}

/// Owned, `Send` resumable reader for every `SERVICE path:search` without `path:limit`
/// (items 829, 1122 and 1123).
pub(crate) struct Reader {
    cols: RowCols,
    search: SearchContext,
    input: Option<InputState>,
    forward: Vec<ForwardJob>,
    forward_target_bytes: u64,
    backward: Vec<u64>,
    fwd_idx: usize,
    fwd_target_idx: usize,
    bwd_idx: usize,
    active: ActiveJob,
    active_is_forward: bool,
    current: Option<CurrentEmission>,
    next_path_id: u32,
    terms: HbMap<(u64, u64, u64), Id>,
    path_row: Vec<Id>,
    in_row: Vec<Id>,
    row_buf: Vec<Id>,
    charge: super::super::ctx::OwnedCharge,
}

pub(super) fn fill_undef_checked(buf: &mut [Id], ctx: &Ctx, ticks: &mut usize) -> Result<()> {
    let len = buf.len();
    if *ticks + len < 4096 {
        buf.fill(Id::UNDEF);
        *ticks += len;
        return Ok(());
    }
    let mut pos = 0usize;
    while pos < len {
        let chunk = (len - pos).min(4096 - *ticks);
        buf[pos..pos + chunk].fill(Id::UNDEF);
        *ticks += chunk;
        if *ticks >= 4096 {
            *ticks = 0;
            ctx.check()?;
        }
        pos += chunk;
    }
    Ok(())
}

pub(super) fn copy_slice_checked(
    dst: &mut [Id],
    src: &[Id],
    ctx: &Ctx,
    ticks: &mut usize,
) -> Result<()> {
    debug_assert_eq!(dst.len(), src.len());
    let len = dst.len();
    if *ticks + len < 4096 {
        dst.copy_from_slice(src);
        *ticks += len;
        return Ok(());
    }
    let mut pos = 0usize;
    while pos < len {
        let chunk = (len - pos).min(4096 - *ticks);
        dst[pos..pos + chunk].copy_from_slice(&src[pos..pos + chunk]);
        *ticks += chunk;
        if *ticks >= 4096 {
            *ticks = 0;
            ctx.check()?;
        }
        pos += chunk;
    }
    Ok(())
}

pub(super) fn push_row_checked(
    out: &mut Table,
    row: &[Id],
    ctx: &Ctx,
    ticks: &mut usize,
) -> Result<()> {
    debug_assert_eq!(out.cols.len(), row.len());
    let prev_len = out.len;
    if *ticks + row.len() < 4096 {
        out.push_row(row);
        *ticks += row.len();
        return Ok(());
    }
    for (c, &v) in row.iter().enumerate() {
        *ticks += 1;
        if *ticks >= 4096 {
            *ticks = 0;
            if let Err(e) = ctx.check() {
                for col in &mut out.cols[..c] {
                    col.truncate(prev_len);
                }
                return Err(e);
            }
        }
        out.cols[c].push(v);
    }
    out.len = prev_len + 1;
    Ok(())
}

impl Reader {
    pub(crate) fn open(
        ctx: &std::sync::Arc<Ctx>,
        spec: &PathSearchSpec,
        vars: &[VarId],
        input: Option<(Table, super::super::ctx::OwnedCharge)>,
        pattern: ChargedPatternEdges,
        mut charge: super::super::ctx::OwnedCharge,
    ) -> Result<Box<Self>> {
        let cols = RowCols::new(spec, vars);
        let search = SearchContext::open(ctx, spec, pattern, &mut charge)?;
        let mut forward: Vec<ForwardJob> = Vec::new();
        let mut forward_target_bytes = 0u64;
        let mut backward: Vec<u64> = Vec::new();
        let input_state = if let Some((table, table_charge)) = input {
            crate::sparql::table::row_end(table.len)?;
            let col = |e: &PathEnd| match e {
                PathEnd::Var(v) => table.col_of(*v),
                PathEnd::Const(_) => None,
            };
            let (sc, tc) = (col(&spec.source), col(&spec.target));
            let end_of = |t: &Table, e: &PathEnd, c: Option<usize>, i: usize| -> Option<u64> {
                match (e, c) {
                    (PathEnd::Const(id), _) => Some(id.0),
                    (PathEnd::Var(_), Some(c)) => {
                        let x = t.cols[c][i];
                        (!x.is_undef()).then_some(x.0)
                    }
                    (PathEnd::Var(_), None) => None,
                }
            };
            let in_cols_bytes = vec_bytes::<Option<usize>>(vars.len());
            charge.resize(search.retained_bytes().saturating_add(in_cols_bytes))?;
            let mut in_cols = Vec::with_capacity(vars.len());
            for (j, v) in vars.iter().enumerate() {
                if j.is_multiple_of(4096) {
                    ctx.check()?;
                }
                in_cols.push(table.col_of(*v));
            }
            let mut state = InputState {
                table,
                _table_charge: table_charge,
                in_cols,
                rows_by_pair: HbMap::default(),
                rows_by_source: HbMap::default(),
                rows_by_target: HbMap::default(),
                row_vec_bytes: 0,
            };
            let mut fwd_any: HbSet<u64> = HbSet::default();
            let mut fwd_targets: HbMap<u64, Vec<u64>> = HbMap::default();
            let mut fwd_t_vec_bytes = 0u64;
            let mut bwd_set: HbSet<u64> = HbSet::default();
            let mut base = search.retained_bytes().saturating_add(state.index_bytes());
            charge.resize(base)?;
            for i in 0..state.table.len() {
                if i.is_multiple_of(4096) {
                    ctx.check()?;
                }
                let src = end_of(&state.table, &spec.source, sc, i);
                let tgt = end_of(&state.table, &spec.target, tc, i);
                let row_id = i as u32;
                match (src, tgt) {
                    (Some(s), Some(t)) => {
                        base = push_hb_map_vec(
                            &mut state.rows_by_pair,
                            &mut state.row_vec_bytes,
                            (s, t),
                            row_id,
                            &mut charge,
                            base,
                        )?;
                        base = push_hb_map_vec(
                            &mut fwd_targets,
                            &mut fwd_t_vec_bytes,
                            s,
                            t,
                            &mut charge,
                            base,
                        )?;
                    }
                    (Some(s), None) => {
                        base = push_hb_map_vec(
                            &mut state.rows_by_source,
                            &mut state.row_vec_bytes,
                            s,
                            row_id,
                            &mut charge,
                            base,
                        )?;
                        (_, base) = insert_hb_set(&mut fwd_any, s, &mut charge, base)?;
                    }
                    (None, Some(t)) => {
                        base = push_hb_map_vec(
                            &mut state.rows_by_target,
                            &mut state.row_vec_bytes,
                            t,
                            row_id,
                            &mut charge,
                            base,
                        )?;
                        (_, base) = insert_hb_set(&mut bwd_set, t, &mut charge, base)?;
                    }
                    (None, None) => {
                        return Err(bad(
                            "a row binds neither the source nor the target; bind one of them",
                        ));
                    }
                }
            }
            // Collect all distinct forward sources (union of `fwd_any` and `fwd_targets`).
            for (idx, &s) in fwd_any.iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                if !fwd_targets.contains_key(&s) {
                    (_, base) = insert_hb_map(&mut fwd_targets, s, Vec::new(), &mut charge, base)?;
                }
            }
            let fwd_len = fwd_targets.len();
            charge.resize(base.saturating_add(vec_bytes::<ForwardJob>(fwd_len)))?;
            forward.reserve_exact(fwd_len);
            let mut ticks = 0usize;
            for (s, mut ts) in fwd_targets {
                ticks += ts.len().max(1);
                if ticks >= 4096 {
                    ticks = 0;
                    ctx.check()?;
                }
                sort_dedup_u64_checked(&mut ts, ctx)?;
                forward_target_bytes =
                    forward_target_bytes.saturating_add(vec_bytes::<u64>(ts.capacity()));
                forward.push(ForwardJob {
                    source: s,
                    any: fwd_any.contains(&s),
                    targets: ts,
                });
            }
            drop(fwd_any);
            let bwd_base = search
                .retained_bytes()
                .saturating_add(state.index_bytes())
                .saturating_add(vec_bytes::<ForwardJob>(forward.capacity()))
                .saturating_add(forward_target_bytes)
                .saturating_add(set_bytes(&bwd_set));
            charge.resize(bwd_base)?;
            sort_checked_by_key(&mut forward, ctx, |j| j.source)?;
            let bwd_len = bwd_set.len();
            charge.resize(bwd_base.saturating_add(vec_bytes::<u64>(bwd_len)))?;
            backward.reserve_exact(bwd_len);
            for (idx, t) in bwd_set.into_iter().enumerate() {
                if idx.is_multiple_of(4096) {
                    ctx.check()?;
                }
                backward.push(t);
            }
            let post_bwd = search
                .retained_bytes()
                .saturating_add(state.index_bytes())
                .saturating_add(vec_bytes::<ForwardJob>(forward.capacity()))
                .saturating_add(forward_target_bytes)
                .saturating_add(vec_bytes::<u64>(backward.capacity()));
            charge.resize(post_bwd)?;
            sort_checked_by_key(&mut backward, ctx, |&t| t)?;
            Some(state)
        } else {
            let base = search.retained_bytes();
            match (&spec.source, &spec.target) {
                (PathEnd::Const(s), PathEnd::Const(t)) => {
                    let add = vec_bytes::<ForwardJob>(1).saturating_add(vec_bytes::<u64>(1));
                    charge.resize(base.saturating_add(add))?;
                    let ts = vec![t.0];
                    forward_target_bytes = vec_bytes::<u64>(ts.capacity());
                    forward.reserve_exact(1);
                    forward.push(ForwardJob {
                        source: s.0,
                        any: false,
                        targets: ts,
                    });
                }
                (PathEnd::Const(s), PathEnd::Var(_)) => {
                    charge.resize(base.saturating_add(vec_bytes::<ForwardJob>(1)))?;
                    forward.reserve_exact(1);
                    forward.push(ForwardJob {
                        source: s.0,
                        any: true,
                        targets: Vec::new(),
                    });
                }
                (PathEnd::Var(_), PathEnd::Const(t)) => {
                    charge.resize(base.saturating_add(vec_bytes::<u64>(1)))?;
                    backward.reserve_exact(1);
                    backward.push(t.0);
                }
                (PathEnd::Var(_), PathEnd::Var(_)) => {
                    return Err(bad(
                        "a row binds neither the source nor the target; bind one of them",
                    ));
                }
            }
            None
        };
        let width = vars.len();
        let pre_scratch = search
            .retained_bytes()
            .saturating_add(input_state.as_ref().map_or(0, InputState::index_bytes))
            .saturating_add(vec_bytes::<ForwardJob>(forward.capacity()))
            .saturating_add(forward_target_bytes)
            .saturating_add(vec_bytes::<u64>(backward.capacity()));
        let scratch_bytes = vec_bytes::<Id>(width).saturating_mul(3);
        charge.resize(pre_scratch.saturating_add(scratch_bytes))?;
        let mut path_row = Vec::with_capacity(width);
        path_row.resize(width, Id::UNDEF);
        let mut in_row = Vec::with_capacity(width);
        in_row.resize(width, Id::UNDEF);
        let mut row_buf = Vec::with_capacity(width);
        row_buf.resize(width, Id::UNDEF);
        let mut reader = Self {
            cols,
            search,
            input: input_state,
            forward,
            forward_target_bytes,
            backward,
            fwd_idx: 0,
            fwd_target_idx: 0,
            bwd_idx: 0,
            active: ActiveJob::None,
            active_is_forward: true,
            current: None,
            next_path_id: 0,
            terms: HbMap::default(),
            path_row,
            in_row,
            row_buf,
            charge,
        };
        reader.update_charge()?;
        Ok(Box::new(reader))
    }

    pub(crate) fn counters(
        &self,
        spec: &PathSearchSpec,
    ) -> serde_json::Map<String, serde_json::Value> {
        self.search.counters(spec)
    }

    fn terms_bytes(&self) -> u64 {
        map_bytes(&self.terms)
    }

    fn current_bytes(&self) -> u64 {
        self.current
            .as_ref()
            .map_or(0, CurrentEmission::retained_bytes)
    }

    fn jobs_bytes(&self) -> u64 {
        vec_bytes::<ForwardJob>(self.forward.capacity())
            .saturating_add(self.forward_target_bytes)
            .saturating_add(vec_bytes::<u64>(self.backward.capacity()))
    }

    fn row_scratch_bytes(&self) -> u64 {
        vec_bytes::<Id>(self.path_row.capacity())
            .saturating_add(vec_bytes::<Id>(self.in_row.capacity()))
            .saturating_add(vec_bytes::<Id>(self.row_buf.capacity()))
    }

    /// Bytes on `self.charge` excluding `self.search` and `self.active`.
    fn fixed_bytes_excluding_active(&self) -> u64 {
        (size_of::<Self>() as u64)
            .saturating_add(self.input.as_ref().map_or(0, InputState::index_bytes))
            .saturating_add(self.jobs_bytes())
            .saturating_add(self.current_bytes())
            .saturating_add(self.terms_bytes())
            .saturating_add(self.row_scratch_bytes())
    }

    fn total_bytes(&self) -> u64 {
        self.search
            .retained_bytes()
            .saturating_add(self.fixed_bytes_excluding_active())
            .saturating_add(self.active.retained_bytes())
    }

    fn update_charge(&mut self) -> Result<()> {
        let total = self.total_bytes();
        self.charge.resize(total)
    }

    /// Open the next scheduled job into `self.active`, returning `false` when all jobs
    /// are exhausted.
    fn open_next_job(&mut self, ctx: &Ctx, spec: &PathSearchSpec) -> Result<bool> {
        self.active = ActiveJob::None;
        let outer = self.fixed_bytes_excluding_active();
        self.charge
            .resize(self.search.retained_bytes().saturating_add(outer))?;
        let weighted = spec.weighted();
        let all = matches!(spec.algorithm, Algorithm::AllShortest);
        let need_edges = spec.per_edge() || weighted;
        let bounded_weighted_shortest =
            weighted && spec.max_len.is_some() && matches!(spec.algorithm, Algorithm::Shortest);
        let yen_all_shortest =
            weighted && spec.max_len.is_some() && matches!(spec.algorithm, Algorithm::AllShortest);
        if self.fwd_idx < self.forward.len() {
            self.active_is_forward = true;
            let s = self.forward[self.fwd_idx].source;
            let any = self.forward[self.fwd_idx].any;
            match spec.algorithm {
                Algorithm::Shortest if bounded_weighted_shortest => {
                    let max = spec.max_len.unwrap();
                    if any {
                        let old = std::mem::take(&mut self.forward[self.fwd_idx].targets);
                        self.forward_target_bytes = self
                            .forward_target_bytes
                            .saturating_sub(vec_bytes::<u64>(old.capacity()));
                        drop(old);
                        self.fwd_idx += 1;
                        self.fwd_target_idx = 0;
                        let outer = self.fixed_bytes_excluding_active();
                        self.charge
                            .resize(self.search.retained_bytes().saturating_add(outer))?;
                        let job = BoundedShortestJob::open(
                            ctx,
                            spec,
                            &mut self.search,
                            s,
                            true,
                            max,
                            &mut self.charge,
                            outer,
                        )?;
                        self.charge.resize(
                            self.search
                                .retained_bytes()
                                .saturating_add(outer)
                                .saturating_add(job.retained_bytes())
                                .saturating_add(size_of::<BoundedShortestJob>() as u64),
                        )?;
                        self.active = ActiveJob::BoundedShortest(Box::new(job));
                    } else {
                        let t = self.forward[self.fwd_idx].targets[self.fwd_target_idx];
                        self.fwd_target_idx += 1;
                        if self.fwd_target_idx >= self.forward[self.fwd_idx].targets.len() {
                            let old = std::mem::take(&mut self.forward[self.fwd_idx].targets);
                            self.forward_target_bytes = self
                                .forward_target_bytes
                                .saturating_sub(vec_bytes::<u64>(old.capacity()));
                            drop(old);
                            self.fwd_idx += 1;
                            self.fwd_target_idx = 0;
                        }
                        let outer = self.fixed_bytes_excluding_active();
                        self.charge
                            .resize(self.search.retained_bytes().saturating_add(outer))?;
                        self.search.begin();
                        if spec.min_len == 0 && s == t {
                            self.search.paths_found += 1;
                            self.active = ActiveJob::One(Some(Found {
                                start: s,
                                end: t,
                                edges: Vec::new(),
                                len: 0,
                                cost: 0.0,
                            }));
                        } else {
                            let tt = if s == t { VIRT } else { t };
                            let real = |x: u64| if x == VIRT { s } else { x };
                            if let Some(mut edges) = self.search.run_dijkstra_pair_bounded(
                                ctx,
                                spec,
                                s,
                                tt,
                                s,
                                None,
                                None,
                                max,
                                PrefixCost::zero(max),
                                &mut self.charge,
                                outer,
                            )? {
                                for (idx, edge) in edges.iter_mut().enumerate() {
                                    if idx.is_multiple_of(4096) {
                                        ctx.check()?;
                                    }
                                    *edge = edge.map(real);
                                }
                                let cost = self.search.path_cost(
                                    ctx,
                                    spec,
                                    &edges,
                                    &mut self.charge,
                                    outer.saturating_add(vec_bytes::<Edge>(edges.capacity())),
                                )?;
                                let len = edges.len();
                                let edges = if need_edges { edges } else { Vec::new() };
                                self.search.paths_found += 1;
                                self.active = ActiveJob::One(Some(Found {
                                    start: s,
                                    end: t,
                                    edges,
                                    len,
                                    cost,
                                }));
                            }
                        }
                    }
                }
                Algorithm::AllShortest if yen_all_shortest => {
                    if any {
                        return Err(bad(
                            "path:maxLength with path:weight needs a bound target in path:allShortest",
                        ));
                    }
                    let t = self.forward[self.fwd_idx].targets[self.fwd_target_idx];
                    self.fwd_target_idx += 1;
                    if self.fwd_target_idx >= self.forward[self.fwd_idx].targets.len() {
                        let old = std::mem::take(&mut self.forward[self.fwd_idx].targets);
                        self.forward_target_bytes = self
                            .forward_target_bytes
                            .saturating_sub(vec_bytes::<u64>(old.capacity()));
                        drop(old);
                        self.fwd_idx += 1;
                        self.fwd_target_idx = 0;
                    }
                    let outer = self.fixed_bytes_excluding_active();
                    self.charge.resize(
                        self.search
                            .retained_bytes()
                            .saturating_add(outer)
                            .saturating_add(size_of::<YenJob>() as u64),
                    )?;
                    self.active =
                        ActiveJob::Yen(Box::new(YenJob::open(spec, &mut self.search, s, t)));
                }
                Algorithm::Shortest | Algorithm::AllShortest => {
                    let cur_idx = self.fwd_idx;
                    let single = !any && self.forward[cur_idx].targets.len() == 1;
                    let t0 = self.forward[cur_idx].targets.first().copied();
                    let moved_targets = std::mem::take(&mut self.forward[cur_idx].targets);
                    let moved_bytes = vec_bytes::<u64>(moved_targets.capacity());
                    let targets_opt: Option<Vec<u64>> = if any {
                        drop(moved_targets);
                        self.forward_target_bytes =
                            self.forward_target_bytes.saturating_sub(moved_bytes);
                        None
                    } else {
                        Some(moved_targets)
                    };
                    self.fwd_idx += 1;
                    self.fwd_target_idx = 0;
                    let mut outer = self.fixed_bytes_excluding_active();
                    if any {
                        self.charge
                            .resize(self.search.retained_bytes().saturating_add(outer))?;
                    }
                    if single && !weighted {
                        drop(targets_opt);
                        self.forward_target_bytes =
                            self.forward_target_bytes.saturating_sub(moved_bytes);
                        outer = self.fixed_bytes_excluding_active();
                        self.charge
                            .resize(self.search.retained_bytes().saturating_add(outer))?;
                        let t = t0.unwrap();
                        self.search.begin();
                        if spec.min_len == 0 && s == t {
                            self.search.paths_found += 1;
                            self.active = ActiveJob::One(Some(Found {
                                start: s,
                                end: t,
                                edges: Vec::new(),
                                len: 0,
                                cost: 0.0,
                            }));
                        } else {
                            let tt = if s == t { VIRT } else { t };
                            let Some((f, b, meet)) = self.search.run_bidi(
                                ctx,
                                spec,
                                s,
                                tt,
                                s,
                                all,
                                None,
                                spec.max_len,
                                &mut self.charge,
                                outer,
                            )?
                            else {
                                self.active = ActiveJob::None;
                                return Ok(true);
                            };
                            if !all {
                                let m = meet[0];
                                drop(meet);
                                let base_t = self
                                    .search
                                    .retained_bytes()
                                    .saturating_add(outer)
                                    .saturating_add(f.retained_bytes())
                                    .saturating_add(b.retained_bytes());
                                self.charge.resize(base_t)?;
                                let a = match TreePathIter::open(
                                    &f,
                                    m,
                                    false,
                                    None,
                                    &mut self.charge,
                                    base_t,
                                )? {
                                    Some(mut it) => {
                                        let p = it.next_path(
                                            ctx,
                                            &f,
                                            None,
                                            None,
                                            &|_| false,
                                            &mut self.charge,
                                            base_t,
                                        )?;
                                        drop(it);
                                        p
                                    }
                                    None => None,
                                };
                                let a_bytes =
                                    a.as_ref().map_or(0, |v| vec_bytes::<Edge>(v.capacity()));
                                let base_a = base_t.saturating_add(a_bytes);
                                self.charge.resize(base_a)?;
                                let z = match TreePathIter::open(
                                    &b,
                                    m,
                                    false,
                                    None,
                                    &mut self.charge,
                                    base_a,
                                )? {
                                    Some(mut it) => {
                                        let p = it.next_path(
                                            ctx,
                                            &b,
                                            None,
                                            None,
                                            &|_| false,
                                            &mut self.charge,
                                            base_a,
                                        )?;
                                        drop(it);
                                        p
                                    }
                                    None => None,
                                };
                                drop(f);
                                drop(b);
                                if let (Some(a), Some(z)) = (a, z) {
                                    let len = a.len().saturating_add(z.len());
                                    let real = |x: u64| if x == VIRT { s } else { x };
                                    let edges = if need_edges {
                                        let base_p =
                                            self.search.retained_bytes().saturating_add(outer);
                                        self.charge.resize(
                                            base_p
                                                .saturating_add(a_bytes)
                                                .saturating_add(vec_bytes::<Edge>(z.capacity()))
                                                .saturating_add(vec_bytes::<Edge>(len)),
                                        )?;
                                        let mut p = Vec::with_capacity(len);
                                        for (idx, edge) in a.into_iter().chain(z).enumerate() {
                                            if idx.is_multiple_of(4096) {
                                                ctx.check()?;
                                            }
                                            p.push(edge.map(real));
                                        }
                                        p
                                    } else {
                                        Vec::new()
                                    };
                                    self.search.paths_found += 1;
                                    self.active = ActiveJob::One(Some(Found {
                                        start: s,
                                        end: t,
                                        edges,
                                        len,
                                        cost: len as f64,
                                    }));
                                }
                            } else {
                                let job = BidiUnweightedJob {
                                    s,
                                    t,
                                    f,
                                    b,
                                    meet,
                                    meet_idx: 0,
                                    need_edges,
                                    front_iter: None,
                                    cur_front: None,
                                    back_iter: None,
                                };
                                self.charge.resize(
                                    self.search
                                        .retained_bytes()
                                        .saturating_add(outer)
                                        .saturating_add(job.retained_bytes())
                                        .saturating_add(size_of::<BidiUnweightedJob>() as u64),
                                )?;
                                self.active = ActiveJob::BidiUnweighted(Box::new(job));
                            }
                        }
                    } else {
                        let both_ends = single && weighted && (all || t0 == Some(s));
                        let mut fallback_from_both = false;
                        if both_ends {
                            let t = t0.unwrap();
                            self.search.begin();
                            if spec.min_len == 0 && s == t {
                                self.search.paths_found += 1;
                                self.active = ActiveJob::One(Some(Found {
                                    start: s,
                                    end: t,
                                    edges: Vec::new(),
                                    len: 0,
                                    cost: 0.0,
                                }));
                            } else {
                                match self.search.run_dijkstra_pair_all(
                                    ctx,
                                    spec,
                                    s,
                                    t,
                                    all,
                                    need_edges,
                                    &mut self.charge,
                                    outer,
                                )? {
                                    BidiWeightedOutcome::Empty => {
                                        self.active = ActiveJob::None;
                                    }
                                    BidiWeightedOutcome::One(f) => {
                                        self.active = ActiveJob::One(Some(f));
                                    }
                                    BidiWeightedOutcome::Stream(job) => {
                                        self.active = ActiveJob::BidiWeightedAll(job);
                                    }
                                    BidiWeightedOutcome::FallbackSingleSource => {
                                        fallback_from_both = true;
                                    }
                                }
                            }
                        }
                        if single && weighted && !both_ends {
                            drop(targets_opt);
                            self.forward_target_bytes =
                                self.forward_target_bytes.saturating_sub(moved_bytes);
                            outer = self.fixed_bytes_excluding_active();
                            self.charge
                                .resize(self.search.retained_bytes().saturating_add(outer))?;
                            let t = t0.unwrap();
                            self.search.begin();
                            if let Some((edges, cost)) = self.search.run_dijkstra_pair(
                                ctx,
                                spec,
                                s,
                                t,
                                None,
                                None,
                                &mut self.charge,
                                outer,
                            )? {
                                let len = edges.len();
                                let edges = if need_edges { edges } else { Vec::new() };
                                self.search.paths_found += 1;
                                self.active = ActiveJob::One(Some(Found {
                                    start: s,
                                    end: t,
                                    edges,
                                    len,
                                    cost,
                                }));
                            }
                        } else if !both_ends || fallback_from_both {
                            let close = any
                                || targets_opt
                                    .as_ref()
                                    .is_some_and(|ts| ts.binary_search(&s).is_ok());
                            let job = TreeStreamJob::open(
                                ctx,
                                spec,
                                &mut self.search,
                                s,
                                true,
                                targets_opt.as_deref(),
                                all,
                                close,
                                !both_ends,
                                &mut self.charge,
                                outer,
                            )?;
                            if targets_opt.is_some() {
                                drop(targets_opt);
                                self.forward_target_bytes =
                                    self.forward_target_bytes.saturating_sub(moved_bytes);
                            }
                            let post_outer = self.fixed_bytes_excluding_active();
                            self.charge.resize(
                                self.search
                                    .retained_bytes()
                                    .saturating_add(post_outer)
                                    .saturating_add(job.retained_bytes())
                                    .saturating_add(size_of::<TreeStreamJob>() as u64),
                            )?;
                            self.active = ActiveJob::Tree(Box::new(job));
                        } else if targets_opt.is_some() {
                            drop(targets_opt);
                            self.forward_target_bytes =
                                self.forward_target_bytes.saturating_sub(moved_bytes);
                        }
                    }
                }
                Algorithm::KShortest => {
                    if any {
                        return Err(bad("path:kShortest needs a bound target"));
                    }
                    let t = self.forward[self.fwd_idx].targets[self.fwd_target_idx];
                    self.fwd_target_idx += 1;
                    if self.fwd_target_idx >= self.forward[self.fwd_idx].targets.len() {
                        let old = std::mem::take(&mut self.forward[self.fwd_idx].targets);
                        self.forward_target_bytes = self
                            .forward_target_bytes
                            .saturating_sub(vec_bytes::<u64>(old.capacity()));
                        drop(old);
                        self.fwd_idx += 1;
                        self.fwd_target_idx = 0;
                    }
                    let outer = self.fixed_bytes_excluding_active();
                    self.charge.resize(
                        self.search
                            .retained_bytes()
                            .saturating_add(outer)
                            .saturating_add(size_of::<YenJob>() as u64),
                    )?;
                    self.active =
                        ActiveJob::Yen(Box::new(YenJob::open(spec, &mut self.search, s, t)));
                }
                Algorithm::All => {
                    let cur_idx = self.fwd_idx;
                    let moved_targets = std::mem::take(&mut self.forward[cur_idx].targets);
                    let moved_bytes = vec_bytes::<u64>(moved_targets.capacity());
                    let targets_opt: Option<Vec<u64>> = if any {
                        drop(moved_targets);
                        self.forward_target_bytes =
                            self.forward_target_bytes.saturating_sub(moved_bytes);
                        None
                    } else {
                        Some(moved_targets)
                    };
                    self.fwd_idx += 1;
                    self.fwd_target_idx = 0;
                    let outer = self.fixed_bytes_excluding_active();
                    if any {
                        self.charge
                            .resize(self.search.retained_bytes().saturating_add(outer))?;
                    }
                    let job = AllPathsJob::open(
                        ctx,
                        spec,
                        &mut self.search,
                        s,
                        true,
                        targets_opt.as_deref(),
                        &mut self.charge,
                        outer,
                    )?;
                    if targets_opt.is_some() {
                        drop(targets_opt);
                        self.forward_target_bytes =
                            self.forward_target_bytes.saturating_sub(moved_bytes);
                    }
                    let post_outer = self.fixed_bytes_excluding_active();
                    self.charge.resize(
                        self.search
                            .retained_bytes()
                            .saturating_add(post_outer)
                            .saturating_add(job.retained_bytes())
                            .saturating_add(size_of::<AllPathsJob>() as u64),
                    )?;
                    self.active = ActiveJob::All(Box::new(job));
                }
            }
            self.update_charge()?;
            return Ok(true);
        }
        if self.bwd_idx < self.backward.len() {
            self.active_is_forward = false;
            let t = self.backward[self.bwd_idx];
            self.bwd_idx += 1;
            match spec.algorithm {
                Algorithm::KShortest => {
                    return Err(bad("path:kShortest needs a bound source"));
                }
                Algorithm::Shortest | Algorithm::AllShortest => {
                    if yen_all_shortest {
                        return Err(bad(
                            "path:maxLength with path:weight needs a bound source in path:allShortest",
                        ));
                    }
                    if bounded_weighted_shortest {
                        let job = BoundedShortestJob::open(
                            ctx,
                            spec,
                            &mut self.search,
                            t,
                            false,
                            spec.max_len.unwrap(),
                            &mut self.charge,
                            outer,
                        )?;
                        self.charge.resize(
                            self.search
                                .retained_bytes()
                                .saturating_add(outer)
                                .saturating_add(job.retained_bytes())
                                .saturating_add(size_of::<BoundedShortestJob>() as u64),
                        )?;
                        self.active = ActiveJob::BoundedShortest(Box::new(job));
                        self.update_charge()?;
                        return Ok(true);
                    }
                    let job = TreeStreamJob::open(
                        ctx,
                        spec,
                        &mut self.search,
                        t,
                        false,
                        None,
                        all,
                        true,
                        true,
                        &mut self.charge,
                        outer,
                    )?;
                    self.charge.resize(
                        self.search
                            .retained_bytes()
                            .saturating_add(outer)
                            .saturating_add(job.retained_bytes())
                            .saturating_add(size_of::<TreeStreamJob>() as u64),
                    )?;
                    self.active = ActiveJob::Tree(Box::new(job));
                }
                Algorithm::All => {
                    let job = AllPathsJob::open(
                        ctx,
                        spec,
                        &mut self.search,
                        t,
                        false,
                        None,
                        &mut self.charge,
                        outer,
                    )?;
                    self.charge.resize(
                        self.search
                            .retained_bytes()
                            .saturating_add(outer)
                            .saturating_add(job.retained_bytes())
                            .saturating_add(size_of::<AllPathsJob>() as u64),
                    )?;
                    self.active = ActiveJob::All(Box::new(job));
                }
            }
            self.update_charge()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn pull_next_path(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
    ) -> Result<Option<(Found, bool)>> {
        loop {
            ctx.check()?;
            let outer = self.fixed_bytes_excluding_active();
            if let Some(found) =
                self.active
                    .next_path(ctx, spec, &mut self.search, &mut self.charge, outer)?
            {
                return Ok(Some((found, self.active_is_forward)));
            }
            if !self.open_next_job(ctx, spec)? {
                return Ok(None);
            }
        }
    }

    /// Fill `out` with up to `cap` rows. Returns `true` when the search is exhausted.
    pub(crate) fn next(
        &mut self,
        ctx: &Ctx,
        spec: &PathSearchSpec,
        vars: &[VarId],
        out: &mut Table,
        cap: usize,
    ) -> Result<bool> {
        let per_edge = spec.per_edge();
        let weighted = spec.weighted();
        let width = vars.len();
        let int = |n: usize| Id::from_i64(n as i64).unwrap_or(Id::UNDEF);
        let set = |c: Option<usize>, id: Id, row: &mut [Id]| {
            if let Some(c) = c {
                row[c] = id;
            }
        };
        let mut ticks = 0usize;
        while out.len() < cap {
            ctx.check()?;
            if self.current.is_none() {
                let Some((found, is_forward)) = self.pull_next_path(ctx, spec)? else {
                    self.active = ActiveJob::None;
                    self.input = None;
                    self.forward.clear();
                    self.forward.shrink_to_fit();
                    self.forward_target_bytes = 0;
                    self.backward.clear();
                    self.backward.shrink_to_fit();
                    self.terms = HbMap::default();
                    self.update_charge()?;
                    return Ok(true);
                };
                let pid = self.next_path_id;
                self.next_path_id = self.next_path_id.saturating_add(1);
                self.current = Some(CurrentEmission {
                    pid,
                    found,
                    is_forward,
                    phase: 0,
                    row_pos: 0,
                    edge_at: 0,
                });
                self.update_charge()?;
            }
            let cur = self.current.as_ref().expect("current emission");
            let pid = cur.pid;
            let start = cur.found.start;
            let end = cur.found.end;
            let plen = cur.found.len;
            let cost = cur.found.cost;
            let is_forward = cur.is_forward;
            let n_rows = if per_edge {
                cur.found.edges.len().max(1)
            } else {
                1
            };
            let cost_id = if weighted {
                Id::from_f64(cost).unwrap_or_else(|| ctx.intern_value(&Value::Double(cost.into())))
            } else {
                int(plen)
            };
            fill_undef_checked(&mut self.path_row, ctx, &mut ticks)?;
            set(self.cols.src_c, Id(start), &mut self.path_row);
            set(self.cols.tgt_c, Id(end), &mut self.path_row);
            set(self.cols.pi_c, int(pid as usize), &mut self.path_row);
            set(self.cols.len_c, int(plen), &mut self.path_row);
            set(self.cols.cost_c, cost_id, &mut self.path_row);
            let mut finished_current = false;
            'emit: while out.len() < cap {
                ticks += 1;
                if ticks >= 4096 {
                    ticks = 0;
                    ctx.check()?;
                }
                let input_row_idx: Option<usize> = if let Some(inp) = &self.input {
                    let cur = self.current.as_mut().expect("current emission");
                    let next_row = loop {
                        let slice: Option<&[u32]> = if is_forward {
                            match cur.phase {
                                0 => inp.rows_by_pair.get(&(start, end)).map(Vec::as_slice),
                                1 => inp.rows_by_source.get(&start).map(Vec::as_slice),
                                _ => break None,
                            }
                        } else {
                            match cur.phase {
                                0 => inp.rows_by_target.get(&end).map(Vec::as_slice),
                                _ => break None,
                            }
                        };
                        if let Some(s) = slice
                            && cur.row_pos < s.len()
                        {
                            break Some(s[cur.row_pos] as usize);
                        }
                        cur.phase += 1;
                        cur.row_pos = 0;
                        cur.edge_at = 0;
                    };
                    match next_row {
                        Some(idx) => Some(idx),
                        None => {
                            finished_current = true;
                            break 'emit;
                        }
                    }
                } else {
                    None
                };
                if let (Some(inp), Some(idx)) = (&self.input, input_row_idx) {
                    for (j, c) in inp.in_cols.iter().enumerate() {
                        ticks += 1;
                        if ticks >= 4096 {
                            ticks = 0;
                            ctx.check()?;
                        }
                        self.in_row[j] = c.map_or(Id::UNDEF, |c| inp.table.cols[c][idx]);
                    }
                }
                while out.len() < cap {
                    ticks += 1;
                    if ticks >= 4096 {
                        ticks = 0;
                        ctx.check()?;
                    }
                    let edge_k = {
                        let cur = self.current.as_mut().expect("current emission");
                        if cur.edge_at >= n_rows {
                            break;
                        }
                        let k = cur.edge_at;
                        cur.edge_at += 1;
                        k
                    };
                    copy_slice_checked(&mut self.row_buf, &self.path_row, ctx, &mut ticks)?;
                    if per_edge {
                        let edge_opt = self
                            .current
                            .as_ref()
                            .and_then(|c| c.found.edges.get(edge_k).copied());
                        if let Some(e) = edge_opt {
                            let (s, p, o) = e.triple();
                            set(self.cols.ei_c, int(edge_k), &mut self.row_buf);
                            set(self.cols.es_c, Id(s), &mut self.row_buf);
                            set(self.cols.ep_c, Id(p), &mut self.row_buf);
                            set(self.cols.eo_c, Id(o), &mut self.row_buf);
                            if self.cols.edge_c.is_some() {
                                let tid = if let Some(&existing) = self.terms.get(&(s, p, o)) {
                                    existing
                                } else {
                                    let computed = {
                                        let parts =
                                            (ctx.term(Id(s)), ctx.term(Id(p)), ctx.term(Id(o)));
                                        if let (Some(s), Some(Term::NamedNode(p)), Some(o)) = parts
                                        {
                                            match s {
                                                Term::NamedNode(n) => ctx.intern_term(
                                                    &Term::Triple(Box::new(oxrdf::Triple::new(
                                                        oxrdf::NamedOrBlankNode::NamedNode(n),
                                                        p,
                                                        o,
                                                    ))),
                                                ),
                                                Term::BlankNode(b) => ctx.intern_term(
                                                    &Term::Triple(Box::new(oxrdf::Triple::new(
                                                        oxrdf::NamedOrBlankNode::BlankNode(b),
                                                        p,
                                                        o,
                                                    ))),
                                                ),
                                                _ => Id::UNDEF,
                                            }
                                        } else {
                                            Id::UNDEF
                                        }
                                    };
                                    let total = self.total_bytes();
                                    let _ = insert_hb_map(
                                        &mut self.terms,
                                        (s, p, o),
                                        computed,
                                        &mut self.charge,
                                        total,
                                    )?;
                                    computed
                                };
                                ctx.check()?;
                                set(self.cols.edge_c, tid, &mut self.row_buf);
                            }
                        }
                    }
                    if input_row_idx.is_some() {
                        let mut ok = true;
                        for j in 0..width {
                            ticks += 1;
                            if ticks >= 4096 {
                                ticks = 0;
                                ctx.check()?;
                            }
                            match (self.in_row[j].is_undef(), self.row_buf[j].is_undef()) {
                                (_, true) => self.row_buf[j] = self.in_row[j],
                                (true, false) => {}
                                (false, false) => ok &= self.in_row[j] == self.row_buf[j],
                            }
                        }
                        if ok {
                            push_row_checked(out, &self.row_buf, ctx, &mut ticks)?;
                        }
                    } else {
                        push_row_checked(out, &self.row_buf, ctx, &mut ticks)?;
                    }
                }
                let done_edges = self.current.as_ref().is_none_or(|c| c.edge_at >= n_rows);
                if done_edges {
                    if self.input.is_some() {
                        let cur = self.current.as_mut().expect("current emission");
                        cur.row_pos += 1;
                        cur.edge_at = 0;
                    } else {
                        finished_current = true;
                        break 'emit;
                    }
                }
            }
            if finished_current {
                self.current = None;
                self.update_charge()?;
            }
        }
        Ok(false)
    }
}
