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
