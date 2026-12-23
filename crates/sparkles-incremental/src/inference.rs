//! Inference footprint helpers extending [`sparkles_core::view_contract::inference::Inference`].

pub use sparkles_core::view_contract::inference::Inference;

use crate::compile::pattern_footprint;
use crate::footprint::{Entry, FGraph, Footprint};
use oxrdf::vocab::rdfs;
use oxrdf::{NamedNode, Term};
use spargebra::algebra::GraphPattern;
use sparkles_core::error::Result;
use sparkles_core::sparql::rdfs::{SchemaSource, rewrite};
use sparkles_core::store::Snapshot;
use std::borrow::Cow;

pub(crate) trait InferenceFootprint {
    fn schema_footprint(&self) -> Footprint;
    fn data_footprint(
        &self,
        pattern: &GraphPattern,
        whole: bool,
        snap: &Snapshot,
    ) -> Result<Footprint>;
}

impl InferenceFootprint for Inference {
    /// The entries a change of the schema matches: the schema predicates in the graph a
    /// schema graph source reads. A fixed schema changes only with the setting.
    fn schema_footprint(&self) -> Footprint {
        let mut fp = Footprint::default();
        let Some(SchemaSource::Graph(g)) = self.rdfs.as_ref().map(|r| &r.source) else {
            return fp;
        };
        let graph = match g {
            None => FGraph::Default,
            Some(iri) => FGraph::Graph(Term::NamedNode(NamedNode::new_unchecked(iri.clone()))),
        };
        for p in [
            rdfs::SUB_CLASS_OF,
            rdfs::SUB_PROPERTY_OF,
            rdfs::DOMAIN,
            rdfs::RANGE,
        ] {
            fp.add(Entry {
                g: graph.clone(),
                s: None,
                p: Some(Term::NamedNode(p.into_owned())),
                o: None,
            });
        }
        fp
    }

    /// The footprint of `pattern` read with these settings at `snap`, whose schema must
    /// be the one before the changes it is checked against. When `whole` is set (a query
    /// with a dataset clause), every quad matches.
    fn data_footprint(
        &self,
        pattern: &GraphPattern,
        whole: bool,
        snap: &Snapshot,
    ) -> Result<Footprint> {
        if whole {
            return Ok(Footprint::all());
        }
        let gp = match &self.rdfs {
            Some(r) => Cow::Owned(rewrite(pattern, &*r.schema(snap)?)),
            None => Cow::Borrowed(pattern),
        };
        let mut fp = pattern_footprint(&gp);
        let defaults: Vec<Entry> = fp
            .entries
            .iter()
            .filter(|e| e.g == FGraph::Default)
            .cloned()
            .collect();
        for g in &self.default_graph_extra {
            let t = Term::NamedNode(NamedNode::new_unchecked(g.clone()));
            for e in &defaults {
                fp.add(Entry {
                    g: FGraph::Graph(t.clone()),
                    ..e.clone()
                });
            }
        }
        Ok(fp)
    }
}

/// Expand each default triple pattern separately. The RDF merge is a set
/// before projection or joining, even when both graphs contain the triple.
/// Named GRAPH subtrees keep their own active graph.
fn merge_defaults(gp: &mut GraphPattern, extra: &[String]) -> bool {
    use spargebra::{algebra::GraphPattern as G, term::TermPattern};
    match gp {
        G::Bgp { patterns } => {
            if patterns.is_empty() {
                return true;
            }
            if patterns.iter().any(|t| {
                matches!(t.subject, TermPattern::BlankNode(_))
                    || matches!(t.object, TermPattern::BlankNode(_))
            }) {
                return false;
            }
            let merged = std::mem::take(patterns)
                .into_iter()
                .map(|t| {
                    let scan = G::Bgp { patterns: vec![t] };
                    let union = extra.iter().fold(scan.clone(), |left, iri| G::Union {
                        left: Box::new(left),
                        right: Box::new(G::Graph {
                            name: NamedNode::new_unchecked(iri.clone()).into(),
                            inner: Box::new(scan.clone()),
                        }),
                    });
                    G::Distinct {
                        inner: Box::new(union),
                    }
                })
                .reduce(|left, right| G::Join {
                    left: Box::new(left),
                    right: Box::new(right),
                });
            *gp = merged.unwrap();
            true
        }
        G::Graph { .. } | G::Values { .. } => true,
        G::Join { left, right } | G::Union { left, right } | G::Minus { left, right } => {
            merge_defaults(left, extra) && merge_defaults(right, extra)
        }
        G::LeftJoin {
            left,
            right,
            expression,
        } => {
            !expression.as_ref().is_some_and(crate::compile::has_exists)
                && merge_defaults(left, extra)
                && merge_defaults(right, extra)
        }
        G::Filter { inner, expr } => {
            !crate::compile::has_exists(expr) && merge_defaults(inner, extra)
        }
        G::Extend {
            inner, expression, ..
        } => !crate::compile::has_exists(expression) && merge_defaults(inner, extra),
        G::Project { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Slice { inner, .. }
        | G::Group { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner } => merge_defaults(inner, extra),
        _ => false,
    }
}

// A default BGP and its linear wrappers use no arrangements. Keep explicit
// datasets, graph scopes, hidden blank slots and correlated probes on their
// existing paths. The pass resolves the extra graph IDs again on each edit.
fn default_bgp(pattern: &GraphPattern) -> bool {
    use spargebra::{algebra::GraphPattern as G, term::TermPattern};
    match pattern {
        G::Project { inner, .. } => default_bgp(inner),
        G::Filter { inner, expr } => !crate::compile::has_exists(expr) && default_bgp(inner),
        G::Bgp { patterns } => {
            !patterns.is_empty()
                && patterns.iter().all(|t| {
                    !matches!(t.subject, TermPattern::BlankNode(_))
                        && !matches!(t.object, TermPattern::BlankNode(_))
                })
        }
        _ => false,
    }
}

pub(crate) const MERGE_LIMIT: usize = 8;

/// The same RDFS algebra as an ordinary read, compiled against the snapshot
/// that initializes the circuit. Unsupported leaves keep the exact engine path.
pub(crate) fn inferred_plan(
    query: &spargebra::Query,
    inf: &Inference,
    snap: &Snapshot,
    control: &sparkles_core::task::Control,
    unannotated: bool,
) -> Result<Option<(crate::Compiled, bool)>> {
    use spargebra::Query;
    if snap.union_default_graph || query.dataset().is_some() {
        return Ok(None);
    }
    let mut q = query.clone();
    let pattern = match &mut q {
        Query::Select { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Ask { pattern, .. } => pattern,
        Query::Describe { .. } => return Ok(None),
    };
    if unannotated
        && inf.rdfs.is_none()
        && (1..=MERGE_LIMIT).contains(&inf.default_graph_extra.len())
        && default_bgp(pattern)
        && let Ok(mut plan) = crate::compile(query, None)
        && plan.root.is_stateless()
    {
        control.check()?;
        plan.footprint = inf.data_footprint(pattern, false, snap)?;
        return Ok(Some((plan, true)));
    }
    if let Some(rdfs) = &inf.rdfs {
        let schema = rdfs.schema_controlled(snap, &mut || control.check())?;
        *pattern = rewrite(pattern, &schema);
    }
    if !inf.default_graph_extra.is_empty() && !merge_defaults(pattern, &inf.default_graph_extra) {
        return Ok(None);
    }
    control.check()?;
    let Ok(plan) = crate::compile(&q, None) else {
        return Ok(None);
    };
    Ok((!plan.root.has_recompute()).then_some((plan, false)))
}
