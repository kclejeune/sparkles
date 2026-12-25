//! The sources a query's text can reach besides its dataset's stored statements, which a
//! read receipt names (spec C35 §2.1). The algebra decides, so the answer is known before
//! the query runs, and a source that no row reaches still counts.

use super::ctx::{Ctx, UNION_GRAPH_IRI};
use super::reasoning::{EmptyRun, ReadWarning};
use super::walk::{Algebra, Visit, visit_algebra_controlled};
use super::{ParsedQuery, QueryOptions};
use crate::INFERRED_GRAPH;
use crate::error::Result;
use crate::index::Perm;
use crate::store::{Chunk, Snapshot};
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
    /// the default graph is the store's, which [`QueryOptions::default_graph_extra`]
    /// joins. A dataset clause or a protocol dataset replaces it.
    pub store_default: bool,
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
            // the union replaces the other graphs named beside it
            if has(&opts.default_graph_uris, UNION_GRAPH_IRI) {
                !opts.exclude_inferred_from_union
            } else {
                has(&opts.default_graph_uris, INFERRED_GRAPH)
            },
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
        store_default: !protocol && dataset.is_none(),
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

/// Whether the graph of materialized inferences has a quad in `snap`. The vocabulary keeps
/// the graph's IRI after the graph is cleared, and a triple can mention it, so the IRI alone
/// says nothing.
pub fn holds_inferences(snap: &Snapshot) -> Result<bool> {
    let Some(graph) = snap.lookup_iri(INFERRED_GRAPH) else {
        return Ok(false);
    };
    let mut any = false;
    snap.scan(Perm::Gspo, &[graph.0], |chunk| {
        any = match chunk {
            Chunk::Block(_, start, end) => start < end,
            Chunk::Row(_) => true,
        };
        Ok(!any)
    })?;
    Ok(any)
}

/// What the caller of an opened read sees of the materialized inferences. The read is a
/// query or the export of a projection.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Reading<'a>(pub(super) &'a Ctx);

impl Reading<'_> {
    /// The warning selected with the materialization that the read decided on.
    pub fn read_warning(&self) -> Option<ReadWarning> {
        self.0.read_warning
    }

    /// Set when the reasoner's decision was about a materialization whose run inferred
    /// nothing. The read keeps this as it keeps [`read_warning`](Self::read_warning).
    pub fn read_empty_run(&self) -> Option<EmptyRun> {
        self.0.read_empty_run
    }

    /// Whether the caller may read the graph of materialized inferences. The policy of the
    /// read decides, whose guards are bound to the snapshot it reads.
    pub fn may_read_inferences(&self) -> bool {
        let policy = self.0.graphs.as_ref();
        policy.is_none_or(|a| a.read.allows_named_iri(INFERRED_GRAPH))
    }

    /// Whether the materialized inferences that the caller sees have a quad. The policy
    /// decides on the graph, and the snapshot lacks the quads that the caller's
    /// protections hide.
    pub fn holds_inferences(&self) -> Result<bool> {
        if !self.may_read_inferences() {
            return Ok(false);
        }
        holds_inferences(&self.0.snap)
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
        let asserted_union = QueryOptions {
            exclude_inferred_from_union: true,
            ..union
        };
        assert!(!of_with(plain, &asserted_union, true).2);
    }

    #[test]
    fn a_dataset_replaces_the_stores_default_graph() {
        let joins = |query: &str, opts: &QueryOptions| {
            let parsed = ParsedQuery::parse(query, None, &[]).unwrap();
            sources(&parsed, opts, false).store_default
        };
        let plain = "SELECT * { ?s ?p ?o }";
        let opts = QueryOptions::default();
        assert!(joins(plain, &opts));
        assert!(!joins("SELECT * FROM <http://e/g> { ?s ?p ?o }", &opts));
        assert!(!joins(
            "SELECT * FROM NAMED <http://e/g> { ?s ?p ?o }",
            &opts
        ));
        for opts in [
            QueryOptions {
                default_graph_uris: vec!["http://e/g".into()],
                ..Default::default()
            },
            QueryOptions {
                named_graph_uris: vec!["http://e/g".into()],
                ..Default::default()
            },
        ] {
            assert!(!joins(plain, &opts));
        }
    }

    #[test]
    fn an_execution_applies_its_graph_policy() {
        use crate::access::{GraphAccess, Graphs};
        use crate::sparql::cursor::query_execution;
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let data = "INSERT DATA { GRAPH <urn:x-sparkles:inferred> { <urn:s> <urn:p> <urn:o> } }";
        crate::sparql::update::update(&store, data, &QueryOptions::default()).unwrap();
        let hidden = Graphs::All.without_iri(INFERRED_GRAPH);
        for (read, seen) in [
            (None, true),
            (Some(Graphs::All), true),
            (Some(hidden), false),
        ] {
            let opts = QueryOptions {
                graphs: read.map(|g| std::sync::Arc::new(GraphAccess::graphs(g, Graphs::none()))),
                ..Default::default()
            };
            for query in [
                "SELECT * { ?s ?p ?o }",
                "ASK { ?s ?p ?o }",
                "CONSTRUCT WHERE { ?s ?p ?o }",
            ] {
                let execution = query_execution(
                    store.snapshot(),
                    query,
                    &opts,
                    &Default::default(),
                    super::super::ExecutionMode::Auto,
                )
                .unwrap();
                let reading = execution.reading();
                assert_eq!(reading.may_read_inferences(), seen, "{query}");
                assert_eq!(reading.holds_inferences().unwrap(), seen, "{query}");
            }
        }
    }

    #[test]
    fn inferences_are_quads_and_not_a_mention() {
        use crate::store::{Store, StoreOptions};
        let store = Store::in_memory(StoreOptions::default());
        let holds = || holds_inferences(&store.snapshot()).unwrap();
        let update = |text: &str| {
            crate::sparql::update::update(&store, text, &QueryOptions::default()).unwrap();
        };
        assert!(!holds());
        update("INSERT DATA { <urn:s> <urn:p> <urn:x-sparkles:inferred> }");
        assert!(!holds());
        update("INSERT DATA { GRAPH <urn:x-sparkles:inferred> { <urn:s> <urn:p> <urn:o> } }");
        assert!(holds());
        update("DELETE DATA { GRAPH <urn:x-sparkles:inferred> { <urn:s> <urn:p> <urn:o> } }");
        assert!(!holds());
    }
}
