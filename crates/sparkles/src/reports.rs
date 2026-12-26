//! Typed views of the same graph overview, plan and ontology answers as the
//! existing handles, with the commit of the read attached.
use crate::history::At;
use crate::overview::{FacetsRequest, GroupsRequest, facets_at, groups_at};
use crate::{Error, QueryRequest, ReadSnapshot, Result, sparql};
use serde::Deserialize;

#[derive(Debug)]
pub struct PlanReport {
    pub commit: u64,
    pub algebra: String,
    pub plan: sparql::PlanInfo,
}

#[cfg(feature = "ontology")]
pub struct OntologyReport {
    pub commit: u64,
    pub summary: crate::OntologySummary,
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct GraphReport {
    pub commit: u64,
    pub within: Scope,
    pub grouping: Grouping,
    pub communities: bool,
    pub groups: Vec<Group>,
    #[serde(default)]
    pub members: Vec<Member>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
    pub note: Option<String>,
    #[serde(default)]
    pub levels: Vec<ReportLevel>,
    pub available: Option<bool>,
    pub unavailable: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ReportLevel {
    pub level: u32,
    pub communities: u64,
}

#[derive(Debug, Deserialize)]
pub struct ReportScope {
    /// `None` when the reports are not available to the caller.
    pub graph: Option<String>,
    pub level: u32,
}

#[derive(Debug, Deserialize)]
pub struct Scope {
    pub reports: Option<ReportScope>,
    #[serde(default)]
    pub folded: bool,
    pub class: Option<String>,
    pub group: Option<String>,
    pub size: u64,
    pub community: Option<String>,
    pub title: Option<String>,
    pub level: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Grouping {
    pub kind: String,
    pub predicate: Option<String>,
    pub level: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Group {
    pub id: String,
    pub label: String,
    pub size: u64,
    pub top: Vec<Member>,
    pub community: Option<String>,
    pub level: Option<u32>,
    #[serde(default)]
    pub folded: bool,
    pub children: Option<u64>,
    pub report: Option<CommunityReport>,
}

#[derive(Debug, Deserialize)]
pub struct CommunityReport {
    pub iri: String,
    pub title: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Member {
    pub iri: String,
    pub label: Option<String>,
    pub class: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Edge {
    pub source: String,
    pub target: String,
    pub predicate: Option<String>,
    pub count: u64,
}

#[derive(Debug, Deserialize)]
pub struct FacetsReport {
    pub commit: u64,
    pub size: u64,
    pub matching: u64,
    pub facets: Vec<Facet>,
    pub truncated: bool,
    #[serde(default)]
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Deserialize)]
pub struct Candidate {
    pub property: String,
    pub share: f64,
    pub kind: String,
}

#[derive(Debug, Deserialize)]
pub struct Facet {
    pub property: String,
    pub kind: Option<String>,
    pub missing: Option<u64>,
    pub other: Option<u64>,
    #[serde(default)]
    pub bins: Vec<Bin>,
    #[serde(default)]
    pub values: Vec<Bar>,
    pub error: Option<FacetError>,
}

#[derive(Debug, Deserialize)]
pub struct FacetError {
    pub budget: String,
    pub message: String,
}

#[derive(Debug, Deserialize)]
pub struct Bin {
    pub from: f64,
    pub to: f64,
    pub count: u64,
}

#[derive(Debug, Deserialize)]
pub struct Bar {
    #[serde(deserialize_with = "term")]
    pub value: oxrdf::Term,
    pub count: u64,
    pub label: Option<String>,
}

fn term<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<oxrdf::Term, D::Error> {
    let json = serde_json::Value::deserialize(deserializer)?;
    crate::overview::rdf_term_from_json(&json, "facet value").map_err(serde::de::Error::custom)
}

fn decode<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|error| Error::invalid(format!("invalid graph report: {error}")))
}

impl crate::handles::Graph {
    pub fn groups_typed(&self, req: &GroupsRequest, request: &QueryRequest) -> Result<GraphReport> {
        decode(self.groups(req, request.options())?)
    }

    pub fn facets_typed(
        &self,
        req: &FacetsRequest,
        request: &QueryRequest,
    ) -> Result<FacetsReport> {
        decode(self.facets(req, request.options())?)
    }
}

impl ReadSnapshot {
    fn check_at(&self, at: &Option<At>) -> Result<()> {
        if at
            .as_ref()
            .is_some_and(|at| *at != At::Commit(self.commit()))
        {
            return Err(Error::invalid(
                "the report selector differs from the pinned commit",
            ));
        }
        Ok(())
    }

    pub fn graph_report(&self, req: &GroupsRequest, request: &QueryRequest) -> Result<GraphReport> {
        self.check_at(&req.at)?;
        req.check_branch(&self.ds.store().branch_name())?;
        decode(groups_at(
            self.snap.clone(),
            req,
            &self.ds.with_query_defaults(request.options()),
        )?)
    }

    pub fn facets_report(
        &self,
        req: &FacetsRequest,
        request: &QueryRequest,
    ) -> Result<FacetsReport> {
        self.check_at(&req.at)?;
        decode(facets_at(
            self.snap.clone(),
            req,
            &self.ds.with_query_defaults(request.options()),
        )?)
    }

    pub fn explain(&self, query: &str, request: &QueryRequest) -> Result<PlanReport> {
        let (algebra, plan) = sparql::explain(
            self.snap.clone(),
            query,
            &self.ds.with_query_defaults(request.options()),
        )?;
        Ok(PlanReport {
            commit: self.commit(),
            algebra,
            plan,
        })
    }

    #[cfg(feature = "ontology")]
    pub fn ontology_report(
        &self,
        req: &crate::OntologyRequest,
        request: &QueryRequest,
    ) -> Result<OntologyReport> {
        let opened = self
            .ds
            .ontology()
            .at_snapshot(self.snap.clone())
            .open(req, request.options())?;
        Ok(OntologyReport {
            commit: self.commit(),
            summary: opened.summary(),
            warnings: opened.warnings,
        })
    }
}
