//! Transitive paths without inputs, walked one start node at a time. The reached
//! nodes of one start are charged state that later pulls resume, and the start nodes
//! of the graph being walked are charged while they are kept. Compiled closures
//! resume inside a step. Paths requiring an algebra child retain its edge relation.
use super::{Buffer, CursorOptions, Operator, PendingBuffer, exec};
use crate::error::Result;
use crate::sparql::ctx::{Ctx, OwnedCharge};
use crate::sparql::plan::{Kind, Node};
use crate::sparql::table::VarId;
use std::sync::Arc;

pub(super) fn eligible(node: &Node) -> bool {
    match &node.kind {
        Kind::Path {
            bound_from_left: false,
            spec,
        } => match node.children.len() {
            0 => true,
            1 => spec.edge_vars.is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// Read every batch of an edge plan into a charged edge relation. The charge grows
/// before each batch is added and is kept with the relation.
pub(super) fn read_edges(
    ctx: &Arc<Ctx>,
    spec: &crate::sparql::plan::PathSpec,
    child: &mut Operator,
    options: &CursorOptions,
) -> Result<(exec::PathEdges, OwnedCharge)> {
    let mut edges = exec::PathEdges::default();
    let mut charge = OwnedCharge::new(ctx, edges.bytes_with(0))?;
    while let Some(batch) = child.next(ctx, options, options.batch_rows)? {
        charge.resize(edges.bytes_with(batch.table.len))?;
        edges.add(ctx, spec, &batch.table)?;
        charge.resize(edges.bytes_with(0))?;
    }
    Ok((edges, charge))
}

/// The variable a walk's output is in order of, if any.
pub(super) fn order(node: &Node) -> Vec<VarId> {
    match &node.kind {
        Kind::Path { spec, .. } => exec::PathWalk::ordered_on(spec).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// A compiled walk over either one input batch or the path alone.
pub(super) struct Compound {
    walk: crate::sparql::compound::Walk<OwnedCharge>,
    input: Option<Buffer>,
}

impl Compound {
    pub(super) fn new(
        ctx: &Arc<Ctx>,
        spec: &crate::sparql::plan::PathSpec,
        input: Option<Buffer>,
    ) -> Result<Box<Self>> {
        let walk = crate::sparql::compound::Walk::new(ctx, spec, || OwnedCharge::new(ctx, 0))?;
        Ok(Box::new(Self { walk, input }))
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        spec: &crate::sparql::plan::PathSpec,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        let input = self.input.as_ref().map(|b| &b.table);
        let mut output = None;
        while let Some(pair) = self.walk.next(ctx, spec, input)? {
            let batch = match &mut output {
                Some(b) => b,
                None => output.insert(Buffer::new(ctx, vars, cap)?),
            };
            pair.append(spec, input, &mut batch.table);
            if batch.table.len == cap {
                break;
            }
        }
        Ok(output)
    }
}

pub(super) struct Walk {
    compound: Option<Box<Compound>>,
    walk: exec::PathWalk,
    seeded: Option<super::seeded::Seeds>,
    pending: PendingBuffer,
    finished: bool,
    starts: Option<OwnedCharge>,
    /// The edge relation's charge, once its edge plan has been read.
    edges: Option<OwnedCharge>,
    spec: crate::sparql::plan::PathSpec,
}

impl Walk {
    pub(super) fn new(ctx: &Ctx, node: &Node) -> Result<Self> {
        let Kind::Path { spec, .. } = &node.kind else {
            unreachable!("a walk is a path")
        };
        Ok(Self {
            compound: None,
            seeded: super::seeded::Seeds::constant(spec),
            walk: exec::PathWalk::new(ctx, spec, &node.vars)?,
            pending: PendingBuffer::default(),
            finished: false,
            starts: None,
            edges: None,
            spec: (**spec).clone(),
        })
    }

    pub(super) fn count_input(&self, ctx: &Ctx) -> Result<Option<u64>> {
        self.walk.count_input(ctx)
    }

    pub(super) fn done(&self) -> bool {
        self.finished && self.pending.is_empty()
    }

    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [Operator],
        options: &CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        if self.spec.compound.is_some() {
            let walk = match &mut self.compound {
                Some(w) => w,
                None => self.compound.insert(Compound::new(ctx, &self.spec, None)?),
            };
            let batch = walk.next(ctx, &self.spec, vars, cap)?;
            self.finished = batch.is_none();
            return Ok(batch);
        }
        if let Some(seeds) = &mut self.seeded {
            let batch = seeds.next(ctx, &self.spec, vars, cap)?;
            self.finished = batch.is_none();
            return Ok(batch);
        }
        if let [child] = children
            && self.edges.is_none()
        {
            let (edges, charge) = read_edges(ctx, &self.spec, child, options)?;
            self.walk.set_edges(edges);
            self.edges = Some(charge);
        }
        loop {
            ctx.check()?;
            if !self.pending.is_empty() {
                return self.pending.take_batch(ctx, cap);
            }
            if self.finished {
                return Ok(None);
            }
            let next = self.walk.next(ctx, &mut self.starts)?;
            let Some(table) = next else {
                self.finished = true;
                return Ok(None);
            };
            let mut output = Buffer {
                charge: OwnedCharge::new(ctx, super::capacity_bytes(&table))?,
                table,
            };
            output.project(vars)?;
            self.pending.set(output);
        }
    }
}
