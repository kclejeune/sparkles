//! Seeded execution: a column of node ids that one query of a request read, joined into
//! a later query of the same request on the same snapshot, without writing the nodes as
//! terms and looking them up again.
//!
//! The later query names the column as a placeholder, a `VALUES ?v {}` with no rows over
//! the seed's variable ([`Seed::placeholder`]). The planner puts the ids where it
//! stands. A query without [`QueryOptions::seed`](super::QueryOptions::seed) plans the
//! same pattern as the empty table that it is in SPARQL.

use super::ctx::Ctx;
use super::plan::{Kind, Node};
use super::table::Table;
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::store::Snapshot;
use oxrdf::Variable;
use spargebra::algebra::GraphPattern;
use std::sync::Arc;

/// Distinct node ids of one snapshot, bound to one variable of a query.
#[derive(Clone)]
pub struct Seed {
    var: String,
    /// sorted and distinct
    ids: Arc<[Id]>,
    generation: Arc<crate::store::Generation>,
    commit: u64,
}

impl std::fmt::Debug for Seed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Seed")
            .field("var", &self.var)
            .field("ids", &self.ids.len())
            .field("commit", &self.commit)
            .finish()
    }
}

/// Whether `id` names a stored IRI or blank node, so that it means the same node in
/// every query of its snapshot. An id that one query minted does not.
fn persistent(id: Id) -> bool {
    match id.tag() {
        Tag::Vocab | Tag::Delta => true,
        Tag::BNode => id.payload() & Id::LOCAL_BNODE_BIT == 0,
        _ => false,
    }
}

impl Seed {
    /// The ids of results of queries on `snap`, bound to `var`. `None` when one of them
    /// has a meaning only inside the query that returned it, or is no dictionary term;
    /// the caller then passes the nodes as terms.
    pub fn new(snap: &Snapshot, var: &str, ids: impl IntoIterator<Item = Id>) -> Option<Seed> {
        let mut ids: Vec<Id> = ids.into_iter().collect();
        if !ids.iter().all(|id| persistent(*id)) {
            return None;
        }
        ids.sort_unstable();
        ids.dedup();
        Some(Seed {
            var: var.to_string(),
            ids: ids.into(),
            generation: snap.generation.clone(),
            commit: snap.commit,
        })
    }

    /// The pattern that stands for the seed in a query.
    pub fn placeholder(var: Variable) -> GraphPattern {
        GraphPattern::Values {
            variables: vec![var],
            bindings: Vec::new(),
        }
    }

    /// How many nodes the seed holds.
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Refuse a snapshot whose ids are not the seed's.
    pub(super) fn check(&self, snap: &Snapshot) -> Result<()> {
        if Arc::ptr_eq(&self.generation, &snap.generation) && self.commit == snap.commit {
            Ok(())
        } else {
            Err(Error::invalid(
                "the seed of the query was read on another snapshot",
            ))
        }
    }

    /// The plan of a `VALUES` over `variables` without rows, when it is this seed's
    /// placeholder.
    pub(super) fn leaf(&self, ctx: &Ctx, variables: &[Variable]) -> Result<Option<Node>> {
        let [variable] = variables else {
            return Ok(None);
        };
        if variable.as_str() != self.var {
            return Ok(None);
        }
        ctx.check_output(self.ids.len(), 1)?;
        let var = ctx.var(&self.var);
        let mut table = Table::new(vec![var]);
        table.cols[0] = self.ids.to_vec();
        table.len = self.ids.len();
        table.sorted = vec![var];
        let est = table.len() as f64;
        let mut node = Node::leaf(
            Kind::SharedValues(Arc::new(table)),
            vec![var],
            est,
            format!("{est} seeded rows"),
        );
        node.certain = vec![var];
        node.sorted = vec![var];
        node.cost = est * 0.25;
        Ok(Some(node))
    }
}

#[cfg(test)]
#[path = "seed_tests.rs"]
mod tests;
