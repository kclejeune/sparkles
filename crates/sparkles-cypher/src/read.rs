//! The queries of one request. They read one snapshot through the caller's view and
//! charge one account, whatever they read for: the names of the data, the rows of the
//! answer, or the properties of the entities in them.

use crate::compile::{alg, select};
use crate::error::Result;
use oxrdf::{Term, Variable};
use spargebra::Query;
use sparkles_core::sparql::output::OutputBudget;
use sparkles_core::sparql::{
    CursorOptions, QueryCursor, QueryOptions, QueryTelemetry, request_cursor,
};
use sparkles_core::store::Snapshot;
use std::sync::Arc;

/// A snapshot with the options and the account of a request.
pub(crate) struct Reader {
    pub snap: Arc<Snapshot>,
    /// the view, the absolute deadline and the grant that every query shares
    pub options: QueryOptions,
    pub budget: OutputBudget,
    /// what the answer alone reports to, so its row count is not that of a lookup
    telemetry: Option<Arc<QueryTelemetry>>,
}

impl Reader {
    /// `options` must hold a deadline and no timeout, which each query would start anew.
    pub fn new(snap: Arc<Snapshot>, mut options: QueryOptions) -> Result<Reader> {
        options.pin_grant();
        let telemetry = options.telemetry.take();
        let budget = OutputBudget::for_request(snap.clone(), &options)?;
        Ok(Reader {
            snap,
            options,
            budget,
            telemetry,
        })
    }

    /// Open a query whose rows are the answer.
    pub fn answer(
        &self,
        query: &Query,
        seeds: &[(String, Term)],
        parse_ms: f64,
    ) -> Result<QueryCursor> {
        let mut o = self.options.clone();
        o.initial_bindings = seeds.to_vec();
        o.telemetry = self.telemetry.clone();
        self.open(query, &o, parse_ms)
    }

    fn open(&self, query: &Query, o: &QueryOptions, parse_ms: f64) -> Result<QueryCursor> {
        Ok(request_cursor(
            self.snap.clone(),
            query,
            o,
            &CursorOptions::default(),
            &self.budget,
            parse_ms,
        )?)
    }

    /// Call `f` with each row of a query that completes the answer. The row limit is for
    /// the answer alone.
    pub fn each(
        &self,
        query: &Query,
        seeds: Vec<(String, Term)>,
        f: &mut dyn FnMut(&[Option<Term>]) -> Result<()>,
    ) -> Result<()> {
        let mut o = self.options.clone();
        o.initial_bindings = seeds;
        o.max_rows = None;
        o.no_plan_patterns = true;
        self.rows(query, &o, f)
    }

    /// Like [`Reader::each`] for a table of names or of what values there are, which is
    /// kept for later requests. No cap on an answer applies to it, and the memory limit,
    /// the deadline and the cancellation do.
    pub fn facts(
        &self,
        query: &Query,
        f: &mut dyn FnMut(&[Option<Term>]) -> Result<()>,
    ) -> Result<()> {
        let mut o = self.options.clone();
        o.initial_bindings = Vec::new();
        o.max_rows = None;
        o.max_rows_produced = None;
        o.work = None;
        o.no_plan_patterns = true;
        self.rows(query, &o, f)
    }

    /// Whether a pattern that binds `column` has a solution, read as a fact.
    pub fn any(&self, pattern: alg::P, column: &Variable) -> Result<bool> {
        let mut found = false;
        let first = alg::P::Slice {
            inner: Box::new(alg::project(pattern, vec![column.clone()])),
            start: 0,
            length: Some(1),
        };
        self.facts(&select(first), &mut |_| {
            found = true;
            Ok(())
        })?;
        Ok(found)
    }

    fn rows(
        &self,
        query: &Query,
        o: &QueryOptions,
        f: &mut dyn FnMut(&[Option<Term>]) -> Result<()>,
    ) -> Result<()> {
        let mut cursor = self.open(query, o, 0.0)?;
        while let Some(batch) = cursor.next_batch()? {
            for i in 0..batch.len() {
                f(batch.row(i)?.values())?;
            }
        }
        Ok(())
    }
}
