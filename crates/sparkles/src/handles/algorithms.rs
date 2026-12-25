//! Graph algorithms: runs of PageRank, communities, similarity and embeddings on a
//! projection of the dataset, and the named projections (`algo.json`).

use crate::Dataset;
use crate::algo::catalog::{ProjectionDef, Stored};
use crate::error::{Error, Result};
use crate::sparql::algoexport::{ExportRequest, ProjectionExport};
use crate::sparql::algorun::{AlgoRequest, RunReport};
use crate::sparql::{QueryOptions, QueryResult};
use crate::task::Control;
use std::sync::Arc;

/// The dataset's graph algorithms (from [`Dataset::algorithms`]).
#[derive(Clone)]
pub struct Algorithms {
    pub(crate) ds: Dataset,
}

/// The named projections of the dataset (from [`Algorithms::projections`]).
#[derive(Clone)]
pub struct Projections {
    ds: Dataset,
}

impl Algorithms {
    /// The named projections, which `algo:projection "name"` and a request's
    /// `projection` refer to.
    pub fn projections(&self) -> Projections {
        Projections {
            ds: self.ds.clone(),
        }
    }

    /// The standard prefixes and the dataset's, for the prefixed names of a request.
    fn prefixes(&self) -> Vec<(String, String)> {
        let mut p = crate::io::standard_prefixes();
        p.extend(self.ds.store().prefixes());
        p.into_iter().collect()
    }

    /// The SPARQL query that a request without a write part stands for (with only the
    /// summary as its result when `summary_only`), for a caller that runs it itself
    /// with its own budgets and result format.
    pub fn query_text(&self, req: &AlgoRequest, summary_only: bool) -> Result<String> {
        if req.write.is_some() {
            return Err(Error::invalid(
                "the request writes its results; use run_write",
            ));
        }
        crate::sparql::algorun::query_text(req, &self.prefixes(), summary_only).map(|(q, _)| q)
    }

    /// The query of a request without a write part that selects its rows and, as the last
    /// variable `?summary`, the statistics of the run.
    pub fn query_text_with_summary(&self, req: &AlgoRequest) -> Result<String> {
        if req.write.is_some() {
            return Err(Error::invalid(
                "the request writes its results; use run_write",
            ));
        }
        crate::sparql::algorun::query_text_with_summary(req, &self.prefixes()).map(|(q, _)| q)
    }

    /// Run a request and return its rows, one for each node (or node pair, or node and
    /// level), with a column for each output. The query it stands for runs with the
    /// dataset's query defaults and the budgets and access of `opts`.
    pub fn run(&self, req: &AlgoRequest, opts: &QueryOptions) -> Result<QueryResult> {
        if req.write.is_some() {
            return Err(Error::invalid(
                "the request writes its results; use run_write",
            ));
        }
        let (q, _) = crate::sparql::algorun::query_text(req, &self.prefixes(), false)?;
        self.ds.query_with(&q, opts)
    }

    /// Run a request and return its summary (the statistics of the run) as a JSON text.
    pub fn stats(
        &self,
        req: &AlgoRequest,
        opts: &QueryOptions,
    ) -> Result<crate::sparql::output::OwnedText> {
        self.stats_of(self.ds.snapshot(), req, &self.ds.with_query_defaults(opts))
    }

    /// Run against a transaction or historical snapshot with fully resolved
    /// query options. The caller chooses the inference policy for that snapshot.
    pub fn stats_of(
        &self,
        snapshot: Arc<crate::store::Snapshot>,
        req: &AlgoRequest,
        opts: &QueryOptions,
    ) -> Result<crate::sparql::output::OwnedText> {
        let (q, _) = crate::sparql::algorun::query_text(req, &self.prefixes(), true)?;
        let r = crate::sparql::query(snapshot, &q, opts)?;
        if r.is_empty() || r.variables().is_empty() {
            return Err(Error::invalid("the run has no nodes to report on"));
        }
        let value = r
            .term(r.table().get(0, 0)?)?
            .ok_or_else(|| Error::invalid("the run has no nodes to report on"))?;
        r.output_budget().term_text(value.as_term())
    }

    /// The projection of a request at the head commit, ready to be written as Arrow
    /// tables of its nodes and edges (see [`algoexport`](crate::sparql::algoexport)). It
    /// is what an algorithm would run on with the dataset's query defaults and the
    /// budgets and access of `opts`, and it holds its memory until it is dropped.
    pub fn export(&self, req: &ExportRequest, opts: &QueryOptions) -> Result<ProjectionExport> {
        self.export_of(self.ds.snapshot(), req, &self.ds.with_query_defaults(opts))
    }

    /// [`export`](Self::export) from a transaction or historical snapshot with fully
    /// resolved query options, as [`stats_of`](Self::stats_of) takes them.
    pub fn export_of(
        &self,
        snapshot: Arc<crate::store::Snapshot>,
        req: &ExportRequest,
        opts: &QueryOptions,
    ) -> Result<ProjectionExport> {
        ProjectionExport::open(snapshot, req, &self.prefixes(), opts)
    }

    /// Run a request with a `write` part: compute at the head commit and write the rows
    /// to the graph in batched commits, with a run record (see
    /// [`algorun`](crate::sparql::algorun)). `author` is recorded with the commits.
    pub fn run_write(
        &self,
        req: &AlgoRequest,
        opts: &QueryOptions,
        author: Option<Arc<str>>,
        ctl: &Control,
    ) -> Result<RunReport> {
        let opts = self.ds.with_query_defaults(opts);
        crate::sparql::algorun::run_write(
            self.ds.store(),
            req,
            &self.prefixes(),
            &opts,
            author,
            ctl,
        )
    }
}

impl Projections {
    /// Every definition, by name.
    pub fn list(&self) -> Vec<(String, Stored)> {
        self.ds.state().algo.list()
    }

    /// A definition with its revision.
    pub fn get(&self, name: &str) -> Option<Stored> {
        self.ds.state().algo.get_stored(name)
    }

    /// Create or replace a definition, if its revision is `if_revision` when given (0:
    /// it must not exist); the stored definition and whether it is new. Prefixed names
    /// in the definition are written out in full with the standard prefixes and the
    /// dataset's.
    pub fn put(
        &self,
        name: &str,
        def: ProjectionDef,
        author: Option<String>,
        if_revision: Option<u64>,
    ) -> Result<(Stored, bool)> {
        let mut prefixes: Vec<(String, String)> =
            crate::io::standard_prefixes().into_iter().collect();
        prefixes.extend(self.ds.store().prefixes());
        let def = crate::sparql::algorun::expand_definition(def, &prefixes)?;
        self.ds.state().algo.put(name, def, author, if_revision)
    }

    /// Remove a definition (if its revision is `if_revision`, when given); whether it
    /// existed.
    pub fn delete(&self, name: &str, if_revision: Option<u64>) -> Result<bool> {
        self.ds.state().algo.delete(name, if_revision)
    }

    /// Why `algo.json` could not be read, if it could not. The catalog is then empty and
    /// refuses changes, so the file is never overwritten.
    pub fn error(&self) -> Option<String> {
        self.ds.state().algo.broken().map(str::to_string)
    }
}

impl Dataset {
    /// The graph algorithms and the named projections.
    pub fn algorithms(&self) -> Algorithms {
        Algorithms { ds: self.clone() }
    }
}
