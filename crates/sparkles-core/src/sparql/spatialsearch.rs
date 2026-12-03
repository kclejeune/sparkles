//! QLever's `SERVICE spatialSearch:` syntax translated into Sparkles's GeoSPARQL
//! FILTER / SpatialJoin and LATERAL / per-row k-NN join forms.
//!
//! ```sparql
//! PREFIX spatialSearch: <https://qlever.cs.uni-freiburg.de/spatialSearch/>
//! SELECT ?station ?restaurant ?dist WHERE {
//!   ?station a ex:Station ; geo:asWKT ?ws .
//!   SERVICE spatialSearch: {
//!     _:config spatialSearch:left ?ws ;
//!              spatialSearch:right ?wr ;
//!              spatialSearch:numNearestNeighbors 5 ;
//!              spatialSearch:maxDistance 10000 ;
//!              spatialSearch:bindDistance ?dist ;
//!              spatialSearch:payload ?restaurant .
//!     { ?restaurant a ex:Restaurant ; geo:asWKT ?wr . }
//!   }
//! }
//! ```
//!
//! Recognized before remote `SERVICE` planning so outbound network policies do not
//! apply. Unknown or unsupported options return `400` (`Error::invalid`) naming them.

use crate::error::Result;
use spargebra::algebra::GraphPattern;
use spargebra::term::NamedNodePattern;

/// The namespace and SERVICE IRI of QLever's spatial search extension.
pub const NS: &str = "https://qlever.cs.uni-freiburg.de/spatialSearch/";

/// Whether a SERVICE name is QLever's `spatialSearch:`.
pub fn is_spatial_search(name: &NamedNodePattern) -> bool {
    matches!(name, NamedNodePattern::NamedNode(n) if n.as_str() == NS)
}

/// Whether `gp` is a `SERVICE spatialSearch: { ... }` pattern.
pub fn is_spatial_search_gp(gp: &GraphPattern) -> bool {
    matches!(gp, GraphPattern::Service { name, .. } if is_spatial_search(name))
}

/// Translate `left . SERVICE spatialSearch: { inner }` into standard GeoSPARQL algebra.
pub fn translate_join(left: &GraphPattern, inner: &GraphPattern) -> Result<GraphPattern> {
    translate_impl(Some(left), inner)
}

/// Translate a standalone `SERVICE spatialSearch: { inner }` into standard GeoSPARQL
/// algebra.
pub fn translate_standalone(inner: &GraphPattern) -> Result<GraphPattern> {
    translate_impl(None, inner)
}

fn translate_impl(left_gp: Option<&GraphPattern>, inner: &GraphPattern) -> Result<GraphPattern> {
    #[cfg(not(feature = "geo"))]
    {
        let _ = (left_gp, inner);
        Err(crate::geo::not_built())
    }
    #[cfg(feature = "geo")]
    on::translate_impl(left_gp, inner)
}

#[cfg(feature = "geo")]
mod on {
    use super::NS;
    use crate::error::{Error, Result};
    use crate::geo::vocab::GEOF;
    use oxrdf::vocab::xsd;
    use oxrdf::{Literal, NamedNode};
    use spargebra::algebra::{Expression, Function, GraphPattern, OrderExpression};
    use spargebra::term::{NamedNodePattern, TermPattern, Variable};
    use std::collections::BTreeSet;

    /// Internal distance variable name used when `numNearestNeighbors` is set without
    /// `spatialSearch:bindDistance` (never projected out of the subquery).
    const INTERNAL_DIST_VAR: &str = "__sparkles_spatial_search_dist";

    fn bad(msg: impl std::fmt::Display) -> Error {
        Error::invalid(format!("spatialSearch: {msg}"))
    }

    /// Supported QLever `spatialSearch:joinType` values mapped to GeoSPARQL `geof:` local names.
    fn join_type_geof(local: &str) -> Option<&'static str> {
        Some(match local {
            "intersects" => "sfIntersects",
            "contains" => "sfContains",
            "covers" => "ehCovers",
            "touches" => "sfTouches",
            "equals" => "sfEquals",
            "overlaps" => "sfOverlaps",
            "crosses" => "sfCrosses",
            "within" => "sfWithin",
            "coveredBy" => "ehCoveredBy",
            _ => return None,
        })
    }

    /// Supported QLever `spatialSearch:algorithm` values.
    fn is_known_algorithm(local: &str) -> bool {
        matches!(
            local,
            "s2" | "libspatialjoin" | "boundingBox" | "baseline" | "s2pointPolyline"
        )
    }

    fn parse_usize_literal(term: &TermPattern, opt: &str) -> Result<usize> {
        let TermPattern::Literal(l) = term else {
            return Err(bad(format!("{opt} expects a positive integer literal")));
        };
        let n: i64 = l
            .value()
            .trim()
            .parse()
            .map_err(|_| bad(format!("{opt} expects an integer literal, got {l}")))?;
        if n <= 0 {
            return Err(bad(format!("{opt} must be at least 1, got {n}")));
        }
        usize::try_from(n).map_err(|_| bad(format!("{opt} out of range: {n}")))
    }

    fn parse_f64_literal(term: &TermPattern, opt: &str) -> Result<f64> {
        let TermPattern::Literal(l) = term else {
            return Err(bad(format!("{opt} expects a numeric literal")));
        };
        let v: f64 = l
            .value()
            .trim()
            .parse()
            .map_err(|_| bad(format!("{opt} expects a numeric literal, got {l}")))?;
        if !v.is_finite() || v < 0.0 {
            return Err(bad(format!(
                "{opt} must be a finite non-negative number, got {l}"
            )));
        }
        Ok(v)
    }

    fn geof_call(local: &str, args: Vec<Expression>) -> Expression {
        Expression::FunctionCall(
            Function::Custom(NamedNode::new_unchecked(format!("{GEOF}{local}"))),
            args,
        )
    }

    fn double_lit(v: f64) -> Expression {
        Expression::Literal(Literal::new_typed_literal(
            oxsdatatypes::Double::from(v).to_string(),
            xsd::DOUBLE,
        ))
    }

    pub(super) fn translate_impl(
        left_gp: Option<&GraphPattern>,
        inner: &GraphPattern,
    ) -> Result<GraphPattern> {
        let (config, right_opt) =
            super::super::pathsearch::split_block(inner, NS, "spatialSearch")?;
        let right_gp = right_opt.ok_or_else(|| {
            bad("expected a nested graph pattern `{ ... }` for the right side of the spatial search")
        })?;
        if config.is_empty() {
            return Err(bad("missing spatialSearch: configuration triples"));
        }

        let mut left: Option<TermPattern> = None;
        let mut right: Option<Variable> = None;
        let mut num_nn: Option<usize> = None;
        let mut max_dist: Option<f64> = None;
        let mut bind_dist: Option<Variable> = None;
        let mut join_type: Option<&'static str> = None;
        let mut payload_all = false;
        let mut payload_vars: Vec<Variable> = Vec::new();
        let mut algorithm_seen = false;

        for tp in config {
            let NamedNodePattern::NamedNode(p) = &tp.predicate else {
                return Err(bad("configuration predicates must be IRIs"));
            };
            let local = p
                .as_str()
                .strip_prefix(NS)
                .ok_or_else(|| bad(format!("unexpected predicate {p}")))?;
            match local {
                "left" => {
                    if left.is_some() {
                        return Err(bad("duplicate spatialSearch:left"));
                    }
                    match &tp.object {
                        TermPattern::Variable(_) | TermPattern::Literal(_) => {
                            left = Some(tp.object);
                        }
                        other => {
                            return Err(bad(format!(
                                "spatialSearch:left expects a variable or geometry literal, got {other}"
                            )));
                        }
                    }
                }
                "right" => {
                    if right.is_some() {
                        return Err(bad("duplicate spatialSearch:right"));
                    }
                    let TermPattern::Variable(v) = tp.object else {
                        return Err(bad("spatialSearch:right expects a variable"));
                    };
                    right = Some(v);
                }
                "numNearestNeighbors" => {
                    if num_nn.is_some() {
                        return Err(bad("duplicate spatialSearch:numNearestNeighbors"));
                    }
                    num_nn = Some(parse_usize_literal(
                        &tp.object,
                        "spatialSearch:numNearestNeighbors",
                    )?);
                }
                "maxDistance" => {
                    if max_dist.is_some() {
                        return Err(bad("duplicate spatialSearch:maxDistance"));
                    }
                    max_dist = Some(parse_f64_literal(&tp.object, "spatialSearch:maxDistance")?);
                }
                "bindDistance" => {
                    if bind_dist.is_some() {
                        return Err(bad("duplicate spatialSearch:bindDistance"));
                    }
                    let TermPattern::Variable(v) = tp.object else {
                        return Err(bad("spatialSearch:bindDistance expects a variable"));
                    };
                    bind_dist = Some(v);
                }
                "joinType" => {
                    if join_type.is_some() {
                        return Err(bad("duplicate spatialSearch:joinType"));
                    }
                    let TermPattern::NamedNode(n) = &tp.object else {
                        return Err(bad("spatialSearch:joinType expects a spatialSearch: IRI"));
                    };
                    let jt = n
                        .as_str()
                        .strip_prefix(NS)
                        .and_then(join_type_geof)
                        .ok_or_else(|| bad(format!("unsupported spatialSearch:joinType {n}")))?;
                    join_type = Some(jt);
                }
                "payload" => match &tp.object {
                    TermPattern::Variable(v) => {
                        if !payload_vars.contains(v) {
                            payload_vars.push(v.clone());
                        }
                    }
                    TermPattern::NamedNode(n) if n.as_str() == format!("{NS}all") => {
                        payload_all = true;
                    }
                    other => {
                        return Err(bad(format!(
                            "spatialSearch:payload expects variable(s) or spatialSearch:all, got {other}"
                        )));
                    }
                },
                "algorithm" => {
                    if algorithm_seen {
                        return Err(bad("duplicate spatialSearch:algorithm"));
                    }
                    let TermPattern::NamedNode(n) = &tp.object else {
                        return Err(bad("spatialSearch:algorithm expects a spatialSearch: IRI"));
                    };
                    let ok = n.as_str().strip_prefix(NS).is_some_and(is_known_algorithm);
                    if !ok {
                        return Err(bad(format!("unsupported spatialSearch:algorithm {n}")));
                    }
                    algorithm_seen = true;
                }
                other => {
                    return Err(bad(format!("unsupported option spatialSearch:{other}")));
                }
            }
        }

        let left = left.ok_or_else(|| bad("missing required option spatialSearch:left"))?;
        let right_var = right.ok_or_else(|| bad("missing required option spatialSearch:right"))?;
        if num_nn.is_none() && max_dist.is_none() && join_type.is_none() {
            return Err(bad(
                "specify at least one of spatialSearch:numNearestNeighbors, spatialSearch:maxDistance, or spatialSearch:joinType",
            ));
        }

        let (left_expr, left_var) = match left {
            TermPattern::Variable(v) => (Expression::Variable(v.clone()), Some(v)),
            TermPattern::Literal(l) => (Expression::Literal(l), None),
            _ => unreachable!(),
        };
        let right_expr = Expression::Variable(right_var.clone());

        // Collect all in-scope variables of the right pattern (preserving deterministic order).
        let mut right_scope_set = BTreeSet::new();
        let mut right_scope = Vec::new();
        right_gp.on_in_scope_variable(|v| {
            if right_scope_set.insert(v.as_str().to_string()) {
                right_scope.push(v.clone());
            }
        });
        if !right_scope.contains(&right_var) {
            return Err(bad(format!(
                "spatialSearch:right variable ?{} is not bound in the nested group",
                right_var.as_str()
            )));
        }

        let explicit_payload = !payload_all && !payload_vars.is_empty();

        if let Some(k) = num_nn {
            // Mode 2: k-NN (`numNearestNeighbors`) -> OrderBy + Slice + Project
            // (paired with LATERAL when `left` is a variable).
            let mut gp = right_gp;
            if let Some(rel_fn) = join_type {
                gp = GraphPattern::Filter {
                    expr: geof_call(rel_fn, vec![left_expr.clone(), right_expr.clone()]),
                    inner: Box::new(gp),
                };
            }
            let dist_var = bind_dist
                .clone()
                .unwrap_or_else(|| Variable::new_unchecked(INTERNAL_DIST_VAR));
            let dist_expr = geof_call("metricDistance", vec![left_expr, right_expr]);
            gp = GraphPattern::Extend {
                inner: Box::new(gp),
                variable: dist_var.clone(),
                expression: dist_expr,
            };
            gp = GraphPattern::Filter {
                expr: Expression::Bound(dist_var.clone()),
                inner: Box::new(gp),
            };
            if let Some(max_m) = max_dist {
                gp = GraphPattern::Filter {
                    expr: Expression::LessOrEqual(
                        Box::new(Expression::Variable(dist_var.clone())),
                        Box::new(double_lit(max_m)),
                    ),
                    inner: Box::new(gp),
                };
            }
            gp = GraphPattern::OrderBy {
                inner: Box::new(gp),
                expression: vec![OrderExpression::Asc(Expression::Variable(dist_var))],
            };
            let mut proj = Vec::new();
            // Project `left_var` so SEP-0006 LATERAL substitutes it into the subquery.
            if let Some(lv) = &left_var {
                proj.push(lv.clone());
            }
            if explicit_payload {
                if !proj.contains(&right_var) {
                    proj.push(right_var);
                }
                for v in payload_vars {
                    if !proj.contains(&v) {
                        proj.push(v);
                    }
                }
            } else {
                for v in right_scope {
                    if !proj.contains(&v) {
                        proj.push(v);
                    }
                }
            }
            if let Some(dv) = bind_dist
                && !proj.contains(&dv)
            {
                proj.push(dv);
            }
            gp = GraphPattern::Project {
                inner: Box::new(gp),
                variables: proj,
            };
            gp = GraphPattern::Slice {
                inner: Box::new(gp),
                start: 0,
                length: Some(k),
            };
            Ok(match (left_gp, left_var) {
                (Some(lgp), Some(_)) => GraphPattern::Lateral {
                    left: Box::new(lgp.clone()),
                    right: Box::new(gp),
                },
                (Some(lgp), None) => GraphPattern::Join {
                    left: Box::new(lgp.clone()),
                    right: Box::new(gp),
                },
                (None, _) => gp,
            })
        } else {
            // Mode 1: range (`maxDistance`) and/or topological (`joinType`) join.
            // Keep explicit `payload` projection on the right side only, then join with
            // `left_gp` and place the spatial FILTER(s) directly above the join so
            // `geojoin::spatial_joins` compiles it into a SpatialJoin (or `geopf` into a
            // SpatialScan when `left` is a constant).
            let mut right_side = right_gp;
            if explicit_payload {
                let mut proj = vec![right_var.clone()];
                for v in payload_vars {
                    if !proj.contains(&v) {
                        proj.push(v);
                    }
                }
                right_side = GraphPattern::Project {
                    inner: Box::new(right_side),
                    variables: proj,
                };
            }
            let mut gp = match left_gp {
                Some(lgp) => GraphPattern::Join {
                    left: Box::new(lgp.clone()),
                    right: Box::new(right_side),
                },
                None => right_side,
            };
            if let Some(rel_fn) = join_type {
                gp = GraphPattern::Filter {
                    expr: geof_call(rel_fn, vec![left_expr.clone(), right_expr.clone()]),
                    inner: Box::new(gp),
                };
            }
            if let Some(max_m) = max_dist {
                gp = GraphPattern::Filter {
                    expr: Expression::LessOrEqual(
                        Box::new(geof_call(
                            "metricDistance",
                            vec![left_expr.clone(), right_expr.clone()],
                        )),
                        Box::new(double_lit(max_m)),
                    ),
                    inner: Box::new(gp),
                };
            }
            if let Some(dv) = bind_dist {
                gp = GraphPattern::Extend {
                    inner: Box::new(gp),
                    variable: dv,
                    expression: geof_call("metricDistance", vec![left_expr, right_expr]),
                };
            }
            Ok(gp)
        }
    }
}
