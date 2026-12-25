//! The sources a query's text can reach besides its dataset's stored statements, which a
//! read receipt names (spec C35 §2.1). The algebra decides, so the answer is known before
//! the query runs, and a source that no row reaches still counts.

use super::ctx::UNION_GRAPH_IRI;
use super::walk::{Algebra, Visit, visit_algebra_controlled};
use super::{ParsedQuery, QueryOptions};
use crate::INFERRED_GRAPH;
use oxrdf::NamedNode;
use spargebra::algebra::GraphPattern as GP;
use spargebra::term::NamedNodePattern;

/// What [`sources`] found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    /// a `SERVICE` over data that the dataset's commit does not pin
    pub outside: bool,
    /// one of those calls is `SILENT`, so its failure leaves the answer partial
    pub silent: bool,
    /// the graph of materialized inferences, through `GRAPH`, a dataset clause or a
    /// default graph that is the union of the named graphs. The overlay that
    /// [`QueryOptions::default_graph_extra`] adds is not counted.
    pub inferred_graph: bool,
}

/// The sources that `parsed` reaches under `opts`. `store_union` is the store's setting
/// for a default graph that is the union of the named graphs.
pub fn sources(parsed: &ParsedQuery, opts: &QueryOptions, store_union: bool) -> Sources {
    let (pattern, dataset, _) = super::split(parsed.query());
    // the protocol's dataset replaces the query's, and either replaces the store's
    let protocol = !opts.default_graph_uris.is_empty() || !opts.named_graph_uris.is_empty();
    let (default, named) = if protocol {
        let has = |iris: &[String], iri: &str| iris.iter().any(|i| i == iri);
        (
            has(&opts.default_graph_uris, INFERRED_GRAPH)
                || has(&opts.default_graph_uris, UNION_GRAPH_IRI),
            has(&opts.named_graph_uris, INFERRED_GRAPH),
        )
    } else if let Some(d) = dataset {
        let has = |iris: &[NamedNode]| iris.iter().any(|i| i.as_str() == INFERRED_GRAPH);
        (has(&d.default), d.named.as_deref().is_some_and(has))
    } else {
        let union = opts.union_default_graph.unwrap_or(store_union);
        (union && !opts.exclude_inferred_from_union, true)
    };
    let mut found = Sources {
        inferred_graph: default,
        ..Default::default()
    };
    let walked = visit_algebra_controlled(Algebra::Pattern(pattern), |item| {
        match item {
            Algebra::Pattern(GP::Graph { name, .. }) => {
                found.inferred_graph |= match name {
                    NamedNodePattern::Variable(_) => named,
                    NamedNodePattern::NamedNode(n) => match n.as_str() {
                        INFERRED_GRAPH => named,
                        UNION_GRAPH_IRI => true,
                        _ => false,
                    },
                };
            }
            Algebra::Pattern(GP::Service {
                name,
                inner,
                silent,
            }) if !answers_here(name) => {
                use super::enhancer::{Target, effective};
                let silent = match effective(name, inner, *silent) {
                    Ok(Some(e)) if e.target == Target::SelfDataset => return Ok(Visit::Continue),
                    Ok(Some(e)) => e.silent,
                    _ => *silent,
                };
                found.outside = true;
                found.silent |= silent;
                // the endpoint reads its own graphs
                return Ok(Visit::SkipChildren);
            }
            _ => {}
        }
        Ok::<_, std::convert::Infallible>(Visit::Continue)
    });
    match walked {
        Ok(()) => found,
        Err(never) => match never {},
    }
}

/// Whether the engine answers a `SERVICE` of this name itself, from the dataset's commit.
fn answers_here(name: &NamedNodePattern) -> bool {
    super::viewsvc::is_read(name)
        || super::history_svc::is_changes(name)
        || super::algosvc::is_algo(name)
        || super::pathsearch::is_search(name)
        || super::spatialsearch::is_spatial_search(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of_with(query: &str, opts: &QueryOptions, union: bool) -> (bool, bool, bool) {
        let parsed = ParsedQuery::parse(query, None, &[]).unwrap();
        let s = sources(&parsed, opts, union);
        (s.outside, s.silent, s.inferred_graph)
    }

    fn of(query: &str) -> (bool, bool, bool) {
        of_with(query, &QueryOptions::default(), false)
    }

    #[test]
    fn stored_statements_alone() {
        assert_eq!(of("SELECT * { ?s ?p ?o }"), (false, false, false));
        assert_eq!(
            of("SELECT * { GRAPH <http://e/g> { ?s ?p ?o } }"),
            (false, false, false)
        );
    }

    #[test]
    fn service_calls() {
        let outside = "SERVICE <http://e/s> { GRAPH ?g { ?s ?p ?o } }";
        assert_eq!(
            of(&format!("SELECT * {{ {outside} }}")),
            (true, false, false)
        );
        assert_eq!(
            of("SELECT * { SERVICE SILENT <http://e/s> { ?s ?p ?o } }"),
            (true, true, false)
        );
        assert_eq!(
            of("SELECT * { ?s ?p ?e SERVICE ?e { ?s ?p ?o } }"),
            (true, false, false)
        );
        assert_eq!(
            of("SELECT * { ?s ?p ?o FILTER EXISTS { SERVICE <http://e/s> { ?s ?p ?o } } }"),
            (true, false, false)
        );
        assert_eq!(
            of("SELECT * { SERVICE <loop:http://e/s> { ?s ?p ?o } }"),
            (true, false, false)
        );
        // the dataset itself, and what is inside it
        assert_eq!(
            of("SELECT * { SERVICE <urn:x-arq:self> { ?s ?p ?o } }"),
            (false, false, false)
        );
        assert_eq!(
            of(
                "SELECT * { SERVICE <urn:x-arq:self> { SERVICE SILENT <http://e/s> { ?s ?p ?o } } }"
            ),
            (true, true, false)
        );
    }

    #[test]
    fn the_inferred_graph() {
        for q in [
            "SELECT * { GRAPH ?g { ?s ?p ?o } }",
            "SELECT * { GRAPH <urn:x-sparkles:inferred> { ?s ?p ?o } }",
            "SELECT * FROM <urn:x-sparkles:inferred> { ?s ?p ?o }",
            "SELECT * FROM NAMED <urn:x-sparkles:inferred> { GRAPH ?g { ?s ?p ?o } }",
        ] {
            assert_eq!(of(q), (false, false, true), "{q}");
        }
        for q in [
            "SELECT * FROM <http://e/g> { ?s ?p ?o }",
            "SELECT * FROM NAMED <http://e/g> { GRAPH ?g { ?s ?p ?o } }",
        ] {
            assert_eq!(of(q), (false, false, false), "{q}");
        }
    }

    #[test]
    fn unions_and_protocol_datasets() {
        let plain = "SELECT * { ?s ?p ?o }";
        let opts = QueryOptions::default();
        assert!(of_with(plain, &opts, true).2);
        let asserted = QueryOptions {
            exclude_inferred_from_union: true,
            ..Default::default()
        };
        assert!(!of_with(plain, &asserted, true).2);
        let off = QueryOptions {
            union_default_graph: Some(false),
            ..Default::default()
        };
        assert!(!of_with(plain, &off, true).2);
        // the protocol's dataset replaces the query's
        let protocol = QueryOptions {
            default_graph_uris: vec!["http://e/g".into()],
            ..Default::default()
        };
        let from = "SELECT * FROM <urn:x-sparkles:inferred> { ?s ?p ?o }";
        assert!(!of_with(from, &protocol, true).2);
        let union = QueryOptions {
            default_graph_uris: vec![UNION_GRAPH_IRI.into()],
            ..Default::default()
        };
        assert!(of_with(plain, &union, false).2);
    }
}
