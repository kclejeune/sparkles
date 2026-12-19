//! The GeoSPARQL Query Rewrite Extension and Jena's `spatial:equals` in the planner.
//!
//! With `queryRewrite` on in the dataset's `geo.json` (and not switched off for the
//! server), a triple pattern whose predicate is one of the 24 topological properties
//! matches the asserted triples and the derived ones: `so1 geo:R so2` holds when some
//! geometry literal of `so1` and some of `so2` satisfy `geof:R`, where a feature's
//! literals are those of its `geo:hasDefaultGeometry`, a geometry's are its
//! serializations, and a literal is itself.
//!
//! ```sparql
//! ?x geo:sfContains ex:g1        # asserted ∪ derived, one solution per ?x
//! ex:A spatial:equals ?y         # sfEquals between features or geometries
//! ```
//!
//! `spatial:equals` is never data: it is always taken, with or without query rewrite,
//! and matches the derived `sfEquals` triples only. A predicate variable matches the
//! asserted triples only, as before.

use super::ctx::Ctx;
use super::plan::{ActiveGraph, GraphFilter, Node, Planner};
use super::table::VarId;
use crate::error::Result;
use crate::geo::{GeomRef, MetricProperty, Relation};
use crate::id::Id;
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern};

/// Which GeoSPARQL property a [`SpatialRelateSpec`] rewrites: one of the 24 topological
/// relations (or `spatial:equals`) or one of the four metric properties.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RewriteOp {
    Relation(Relation),
    Metric(MetricProperty),
}

impl RewriteOp {
    pub fn local(self) -> &'static str {
        match self {
            RewriteOp::Relation(r) => r.local(),
            RewriteOp::Metric(m) => m.local(),
        }
    }

    pub fn relation(self) -> Option<Relation> {
        match self {
            RewriteOp::Relation(r) => Some(r),
            RewriteOp::Metric(_) => None,
        }
    }

    pub fn metric(self) -> Option<MetricProperty> {
        match self {
            RewriteOp::Metric(m) => Some(m),
            RewriteOp::Relation(_) => None,
        }
    }
}

/// A topological or metric triple (or `spatial:equals`) taken out of a basic graph pattern.
#[derive(Clone, Debug)]
pub struct RewriteCall {
    pub op: RewriteOp,
    pub subject: TermPattern,
    pub object: TermPattern,
    /// the predicate is a data property whose asserted triples count too (false for
    /// `spatial:equals`, which is never data)
    pub asserted: bool,
}

/// One end of a [`SpatialRelateSpec`].
#[derive(Clone)]
pub enum RelateEnd {
    Var(VarId),
    /// an IRI or blank node of the data (a feature or a geometry); also a literal that
    /// is not a geometry, which only asserted triples (or metric-property derived values)
    /// can hold
    Node(Id),
    /// a geometry literal written in the query
    Geometry(Id, GeomRef),
    /// a constant the data does not hold: it relates to nothing
    Absent,
}

/// A topological or metric property (or `spatial:equals`) planned as a leaf: the
/// asserted triples of `property` and the derived ones, as a set (for metric properties,
/// an asserted value on a spatial object suppresses the derived value for that object).
#[derive(Clone)]
pub struct SpatialRelateSpec {
    pub op: RewriteOp,
    pub subject: RelateEnd,
    pub object: RelateEnd,
    /// the property's id when asserted triples count and the data holds it
    pub property: Option<Id>,
    /// graph scope of the active graph
    pub graph: GraphFilter,
    /// `GRAPH ?g { … }` around the pattern: bound from each match's graph
    pub graph_var: Option<VarId>,
    /// one solution per pair across graphs (merged default graph)
    pub dedup: bool,
    /// result-cache key of the relation/metric property and the constant ends
    pub key: u64,
}

/// `spatial:equals`.
pub const SPATIAL_EQUALS: &str = "http://jena.apache.org/spatial#equals";

/// Whether the predicate `iri` names a spatial relation or measure that the query engine
/// computes instead of reading stored triples. `spatial:equals` and the `spatial:` property
/// functions are always computed. The GeoSPARQL topological relations (`geo:sf*`, `geo:eh*`,
/// `geo:rcc8*`) and metric properties (`geo:hasMetricLength` and the others) are computed when
/// `rewrite` is set, which is the case when the dataset rewrites GeoSPARQL properties.
pub fn computed_predicate(iri: &str, rewrite: bool) -> bool {
    iri == SPATIAL_EQUALS
        || crate::geo::SpatialPfKind::from_iri(iri).is_some()
        || (rewrite
            && (Relation::from_property(iri).is_some()
                || MetricProperty::from_property(iri).is_some()))
}

/// Route potential rewrites through the planner even when the setting is
/// unreadable. Treating that case as disabled would silently read asserted
/// triples only, including in shortcuts for EXISTS and lateral joins.
pub fn rewrite_enabled(ctx: &Ctx) -> bool {
    ctx.snap
        .index_failure(crate::store::AuxiliaryIndex::Geo)
        .is_some()
        || (cfg!(feature = "geo")
            && ctx
                .snap
                .geo
                .as_ref()
                .is_some_and(|v| v.config.query_rewrite))
}

/// Take the topological triples (when the dataset rewrites them) and `spatial:equals`
/// triples out of `patterns`; returns them and the remaining patterns.
pub fn take_rewrite_triples(
    patterns: Vec<TriplePattern>,
    ctx: &Ctx,
) -> Result<(Vec<RewriteCall>, Vec<TriplePattern>)> {
    let rewrite = rewrite_enabled(ctx);
    let mut calls = Vec::new();
    let mut rest = Vec::with_capacity(patterns.len());
    for tp in patterns {
        let NamedNodePattern::NamedNode(p) = &tp.predicate else {
            rest.push(tp);
            continue;
        };
        let (op, asserted) = if p.as_str() == SPATIAL_EQUALS {
            (RewriteOp::Relation(Relation::SfEquals), false)
        } else if rewrite {
            if let Some(r) = Relation::from_property(p.as_str()) {
                (RewriteOp::Relation(r), true)
            } else if let Some(m) = MetricProperty::from_property(p.as_str()) {
                (RewriteOp::Metric(m), true)
            } else {
                rest.push(tp);
                continue;
            }
        } else {
            rest.push(tp);
            continue;
        };
        calls.push(RewriteCall {
            op,
            subject: tp.subject,
            object: tp.object,
            asserted,
        });
    }
    Ok((calls, rest))
}

/// A taken triple as a leaf.
pub(super) fn rewrite_leaf(p: &Planner<'_>, c: RewriteCall, g: &ActiveGraph) -> Result<Node> {
    #[cfg(not(feature = "geo"))]
    {
        let _ = (p, g, &c);
        Err(crate::geo::not_built())
    }
    #[cfg(feature = "geo")]
    on::rewrite_leaf(p, c, g)
}

#[cfg(feature = "geo")]
mod on {
    use super::super::plan::{Kind, PT, short};
    use super::super::value::Value;
    use super::*;
    use crate::geo::exec::{config, summary};
    use crate::geo::{Fnv, IndexState, vocab};
    use crate::id::Tag;
    use crate::index::Perm;
    use std::sync::Arc;

    /// The end of a triple: a variable, a node of the data, or a geometry literal.
    fn end(p: &Planner<'_>, t: &TermPattern, allow_local: bool) -> Result<RelateEnd> {
        let id = match p.term_pattern(t) {
            PT::V(v) => return Ok(RelateEnd::Var(v)),
            PT::C(id) => id,
        };
        let cfg = config(p.ctx);
        if let Some(Value::Other { lex, dt }) = p.ctx.value_checked(id)?
            && vocab::is_geometry_datatype(&dt)
            && let Ok(g) = crate::geo::parse_limited(&lex, &dt, cfg.max_vertices)
        {
            return Ok(RelateEnd::Geometry(id, Arc::new(g)));
        }
        // an ill-typed geometry literal is a term like any other (it relates to nothing)
        Ok(if !allow_local && id.tag() == Tag::Local {
            RelateEnd::Absent
        } else {
            RelateEnd::Node(id)
        })
    }

    fn text(p: &Planner<'_>, e: &RelateEnd) -> String {
        let ctx = p.ctx;
        match e {
            RelateEnd::Var(v) => format!("?{}", ctx.var_name(*v)),
            RelateEnd::Geometry(_, g) => summary(g),
            RelateEnd::Node(id) => ctx.plan_term(*id).map_or_else(|| "?".into(), |t| short(&t)),
            RelateEnd::Absent => "(absent)".into(),
        }
    }

    /// The predicate as written: `geo:sfContains`, `geo:hasMetricArea`, `spatial:equals`.
    fn predicate_name(c: &RewriteCall) -> String {
        if c.asserted {
            format!("geo:{}", c.op.local())
        } else {
            "spatial:equals".into()
        }
    }

    pub(super) fn rewrite_leaf(p: &Planner<'_>, c: RewriteCall, g: &ActiveGraph) -> Result<Node> {
        let ctx = p.ctx;
        let is_metric = c.op.metric().is_some();
        let subject = end(p, &c.subject, false)?;
        // A metric property can derive a literal (xsd:double) not present in the store's
        // dictionary, so a Tag::Local object constant may still match a derived value.
        let object = end(p, &c.object, is_metric)?;
        let mut vars = Vec::new();
        for e in [&subject, &object] {
            if let RelateEnd::Var(v) = e
                && !vars.contains(v)
            {
                vars.push(*v);
            }
        }
        let Some((graph, graph_var)) = p.graph_filter(g)? else {
            return Ok(Node::empty(vars));
        };
        if let Some(gv) = graph_var
            && !vars.contains(&gv)
        {
            vars.push(gv);
        }
        if matches!(subject, RelateEnd::Absent) || matches!(object, RelateEnd::Absent) {
            return Ok(Node::empty(vars));
        }
        let property = if c.asserted {
            ctx.snap
                .lookup_iri(&format!("{}{}", vocab::GEO, c.op.local()))
        } else {
            None
        };
        let dedup = graph_var.is_none() && graph.multi();
        let cfg = config(ctx);
        // estimate: geometry rows, the asserted triples, features per geometry
        let rows: f64 = cfg
            .predicates
            .iter()
            .filter_map(|p| ctx.snap.lookup_iri(p))
            .map(|p| ctx.snap.estimate(Perm::Pso, &[p.0]) as f64)
            .sum::<f64>()
            .max(1.0);
        let asserted = property.map_or(0.0, |p| ctx.snap.estimate(Perm::Pso, &[p.0]) as f64);
        let is_var = |e: &RelateEnd| matches!(e, RelateEnd::Var(_));
        let ready = ctx
            .snap
            .geo
            .as_ref()
            .is_some_and(|v| v.state() == IndexState::Ready);
        let (est, cost) = match c.op {
            RewriteOp::Metric(_) => match is_var(&subject) {
                false => (1.0, 8.0),
                true => (rows + asserted, rows * 2.0 + asserted),
            },
            RewriteOp::Relation(rel) => match (is_var(&subject), is_var(&object)) {
                (false, false) => (1.0, 16.0),
                (true, true) => {
                    let pairs = if rel.index_usable() {
                        2.0 * rows
                    } else {
                        rows * rows
                    };
                    (
                        pairs + asserted,
                        rows * rows.log2().max(1.0) * 4.0 + pairs + asserted,
                    )
                }
                _ => {
                    let found = (rows * 0.01).max(1.0) * 2.0;
                    let read = if ready && rel.index_usable() {
                        found * 4.0
                    } else {
                        rows * 2.0
                    };
                    (found + asserted.min(rows).sqrt(), read + found)
                }
            },
        };
        let desc = format!(
            "{} {} {} [{}]",
            text(p, &subject),
            predicate_name(&c),
            text(p, &object),
            if c.asserted {
                "asserted ∪ derived"
            } else {
                "derived"
            }
        );
        let mut h = Fnv::new();
        h.field(predicate_name(&c).as_bytes());
        for t in [&c.subject, &c.object] {
            match t {
                TermPattern::Variable(v) => h.field(format!("?{}", v.as_str()).as_bytes()),
                t => h.field(t.to_string().as_bytes()),
            }
        }
        let spec = SpatialRelateSpec {
            op: c.op,
            subject,
            object,
            property,
            graph,
            graph_var,
            dedup,
            key: h.finish(),
        };
        let sorted = vars.clone();
        let mut n = Node::leaf(Kind::SpatialRelate(Box::new(spec)), vars, est, desc);
        n.cost = cost;
        n.sorted = sorted;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_equals_is_always_taken_and_properties_only_with_rewrite() {
        let q = "PREFIX geo: <http://www.opengis.net/ont/geosparql#>
            PREFIX spatial: <http://jena.apache.org/spatial#>
            SELECT * { ?a geo:sfWithin ?b . ?a spatial:equals ?c . ?a ?p ?b . ?a geo:asWKT ?w }";
        let q = spargebra::SparqlParser::new().parse_query(q).unwrap();
        let spargebra::Query::Select { pattern, .. } = q else {
            unreachable!()
        };
        fn bgp(p: &spargebra::algebra::GraphPattern) -> Vec<TriplePattern> {
            use spargebra::algebra::GraphPattern as GP;
            match p {
                GP::Bgp { patterns } => patterns.clone(),
                GP::Project { inner, .. } => bgp(inner),
                _ => unreachable!(),
            }
        }
        let store = crate::store::Store::in_memory(crate::store::StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        assert!(!rewrite_enabled(&ctx));
        let (calls, rest) = take_rewrite_triples(bgp(&pattern), &ctx).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].op, RewriteOp::Relation(Relation::SfEquals));
        assert!(!calls[0].asserted);
        assert_eq!(rest.len(), 3);
    }
}
