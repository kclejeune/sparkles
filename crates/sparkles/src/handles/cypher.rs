//! Read-only openCypher queries and the dataset's Cypher settings (`cypher.json`,
//! feature `cypher`).

use crate::Dataset;
use crate::error::Result;
use crate::history::{At, HistoryOptions};
use crate::store::Snapshot;
use serde_json::{Map, Value};
pub use sparkles_cypher::settings::{NameMap, check_language, check_namespace};
pub use sparkles_cypher::{
    Answer, Code, CypherError, Diagnostic, Document, Explained, Format, Mode, MultiValued,
    Notification, Options, Prepared, QueryResultsFormat, Settings,
};
use std::sync::Arc;
use std::time::Instant;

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
    /// [`Dataset::query_with`].
    pub fn prepare(
        &self,
        text: &str,
        parameters: &Map<String, Value>,
        at: Option<&At>,
        opts: &Options,
    ) -> std::result::Result<Prepared, CypherError> {
        let store = self.ds.store();
        let snap = match at {
            None => store.snapshot(),
            Some(at) => {
                let history = HistoryOptions {
                    cancel: opts.query.cancel.clone(),
                    // the earlier of the caller's deadline and its timeout from now
                    deadline: opts
                        .query
                        .timeout
                        .and_then(|t| Instant::now().checked_add(t))
                        .into_iter()
                        .chain(opts.query.deadline)
                        .min(),
                };
                store.snapshot_at(at, &history)?.0
            }
        };
        self.prepare_on(snap, text, parameters, opts)
    }

    /// [`prepare`](Self::prepare) against a snapshot the caller holds. The dataset's
    /// prefixes apply when `opts` has none.
    pub fn prepare_on(
        &self,
        snap: Arc<Snapshot>,
        text: &str,
        parameters: &Map<String, Value>,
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
}
