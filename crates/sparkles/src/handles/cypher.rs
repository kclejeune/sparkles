//! Read-only openCypher queries and the dataset's Cypher settings (`cypher.json`,
//! feature `cypher`).

use crate::Dataset;
use crate::access::Preparation;
use crate::error::Result;
use crate::history::At;
use crate::store::Snapshot;
use serde_json::{Map, Value};
pub use sparkles_cypher::settings::{NameMap, check_language, check_namespace};
pub use sparkles_cypher::{
    Answer, Batch, Code, Cursor, CypherError, Diagnostic, Explained, Format, Mode, MultiValued,
    Node, Notification, Options, Parameter, Parameters, Path, Prepared, QueryResultsFormat,
    Relationship, Scalar, Settings, Value as CypherValue,
};
use std::sync::Arc;

/// openCypher over the dataset (from [`Dataset::cypher`]).
#[derive(Clone)]
pub struct Cypher {
    pub(crate) ds: Dataset,
}

impl Cypher {
    /// The settings in effect: the namespace of bare names, the names mapped to IRIs, the
    /// languages preferred and the reading of properties with several values.
    pub fn settings(&self) -> Arc<Settings> {
        self.ds.state().cypher.get()
    }

    /// Replace the settings. They are configuration and make no commit.
    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        self.ds.state().cypher.set(settings)
    }

    /// Compile a query against the head, or against the state `at` names. The dataset's
    /// query defaults fill the fields of `opts.query` that it leaves unset, as in
    /// [`Dataset::query_with`]. The timeout counts from this call, and reading a past
    /// state spends the same time and memory limits as the query.
    pub fn prepare(
        &self,
        text: &str,
        parameters: &Map<String, Value>,
        at: Option<&At>,
        opts: &Options,
    ) -> std::result::Result<Prepared, CypherError> {
        let store = self.ds.store();
        let Some(at) = at else {
            return self.prepare_on(store.snapshot(), text, parameters, opts);
        };
        let defaults = self.ds.with_query_defaults(&opts.query);
        let mut query = crate::overview::one_deadline(&defaults)?.into_owned();
        query.pin_grant();
        let replay = Preparation::for_request(&query)?;
        let snap = store.snapshot_at_controlled(at, &replay)?;
        // the snapshot keeps what its replay holds, so the query gets the rest
        query.max_memory_bytes = query
            .max_memory_bytes
            .map(|limit| limit.saturating_sub(replay.used()));
        let opts = Options {
            query,
            ..opts.clone()
        };
        self.prepare_on(snap, text, parameters, &opts)
    }

    /// [`prepare`](Self::prepare) against a snapshot the caller holds. The dataset's
    /// prefixes apply when `opts` has none.
    pub fn prepare_on<'p>(
        &self,
        snap: Arc<Snapshot>,
        text: &str,
        parameters: impl Into<Parameters<'p>>,
        opts: &Options,
    ) -> std::result::Result<Prepared, CypherError> {
        let state = self.ds.state();
        let query = self.ds.with_query_defaults(&opts.query).into_owned();
        let mut opts = Options {
            query,
            ..opts.clone()
        };
        if opts.prefixes.is_empty() {
            opts.prefixes = self.ds.store().prefixes().into_iter().collect();
        }
        sparkles_cypher::prepare(
            snap,
            &state.cypher_facts,
            state.cypher.get(),
            text,
            parameters,
            &opts,
        )
    }

    /// Run a query at the head and read the labels and properties of the nodes and
    /// relationships it returns.
    pub fn query(
        &self,
        text: &str,
        parameters: &Map<String, Value>,
        opts: &Options,
    ) -> std::result::Result<Answer, CypherError> {
        self.prepare(text, parameters, None, opts)?.run(true)
    }

    /// Open a query at the head as a cursor of typed rows, which reads the rows and the
    /// nodes and relationships in them as they are pulled.
    pub fn cursor(
        &self,
        text: &str,
        parameters: &Map<String, Value>,
        opts: &Options,
    ) -> std::result::Result<Cursor, CypherError> {
        self.prepare(text, parameters, None, opts)?.open()
    }
}
