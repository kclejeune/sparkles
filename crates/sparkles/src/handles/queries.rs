//! Stored queries: named, versioned SPARQL queries with typed parameters
//! (`queries.json`).

use crate::Dataset;
use crate::error::{Error, Result};
use crate::sparql::{QueryOptions, QueryResult};
use crate::stored::{Bindings, Change, DefKind, Definition, Saved, Stored, Version, Viewer};
use std::collections::BTreeMap;

/// The dataset's stored queries (from [`Dataset::queries`]).
#[derive(Clone)]
pub struct StoredQueries {
    pub(crate) ds: Dataset,
}

impl StoredQueries {
    /// Every stored query at its latest version, by name.
    pub fn list(&self) -> Vec<(String, Stored)> {
        self.ds.state().queries.list()
    }

    /// Every stored query `v` may see, at its latest version (see
    /// [`Catalog::list_visible`](crate::stored::Catalog::list_visible)).
    pub fn list_visible(&self, v: Viewer<'_>) -> Vec<(String, Stored)> {
        self.ds.state().queries.list_visible(v)
    }

    /// The dataset-visible queries and `name`'s own private ones, one per name.
    pub fn list_own(&self, name: Option<&str>) -> Vec<(String, Stored)> {
        self.ds.state().queries.list_own(name)
    }

    /// The dataset-visible query `name` at `version`, or its latest version.
    pub fn get(&self, name: &str, version: Option<u64>) -> Option<Stored> {
        self.ds.state().queries.get(name, version)
    }

    /// Query `name` as `v` resolves it, at `version` or its latest version, when `v`
    /// may see that version.
    pub fn get_visible(&self, name: &str, version: Option<u64>, v: Viewer<'_>) -> Option<Stored> {
        self.ds.state().queries.get_visible(name, version, v)
    }

    /// The versions of the dataset-visible query `name`, newest first.
    pub fn versions(&self, name: &str) -> Option<Vec<Version>> {
        self.ds.state().queries.versions(name)
    }

    /// The versions of query `name` as `v` resolves it that `v` may see, newest first.
    pub fn versions_visible(&self, name: &str, v: Viewer<'_>) -> Option<Vec<Version>> {
        self.ds.state().queries.versions_visible(name, v)
    }

    /// Create or replace query `name` as a new version. This is the trusted path of an
    /// admin: a private definition is kept under its `owner`.
    pub fn put(&self, name: &str, def: Definition, change: Change) -> Result<Saved> {
        let owner = def.owner.clone();
        let v = Viewer::TRUSTED.with_owner(owner.as_deref());
        self.put_as(name, def, change, v)
    }

    /// Create or replace query `name` as `v`. A GraphQL definition is validated against
    /// the installed schema first, and without a schema it is [`Error::Conflict`].
    pub fn put_as(
        &self,
        name: &str,
        def: Definition,
        change: Change,
        v: Viewer<'_>,
    ) -> Result<Saved> {
        self.checked(&def, |q| q.put(name, def.clone(), change, v))
    }

    /// [`put_as`](Self::put_as) for a caller whose stable identity is `account`. A caller
    /// has one account whichever of its credentials it used, and an independent review
    /// of a metric compares accounts. A GraphQL definition is validated against the
    /// installed schema first, and without a schema it is [`Error::Conflict`].
    pub fn put_by(
        &self,
        name: &str,
        def: Definition,
        change: Change,
        v: Viewer<'_>,
        account: Option<String>,
    ) -> Result<Saved> {
        self.checked(&def, |q| q.put_by(name, def.clone(), change, v, account))
    }

    /// Save a definition with `save`. A GraphQL definition is validated first against the
    /// installed schema, which stays as it is until the definition is saved.
    fn checked(
        &self,
        def: &Definition,
        save: impl FnOnce(&crate::stored::Catalog) -> Result<Saved>,
    ) -> Result<Saved> {
        let queries = &self.ds.state().queries;
        if !def.is_graphql() {
            return save(queries);
        }
        #[cfg(feature = "graphql")]
        {
            let _held = self.ds.state().graphql_definitions.lock();
            let schema = self.ds.graphql().compiled()?.ok_or_else(|| {
                Error::Conflict(
                    "a stored GraphQL query needs an installed GraphQL schema to be checked against"
                        .into(),
                )
            })?;
            schema.check_stored(def)?;
            save(queries)
        }
        #[cfg(not(feature = "graphql"))]
        Err(Error::Unsupported(
            "this build has no GraphQL adapter to check a stored GraphQL query".into(),
        ))
    }

    /// Why `queries.json` could not be read, if it could not. The catalog is then empty
    /// and refuses changes, so the file is never overwritten.
    pub fn error(&self) -> Option<String> {
        self.ds.state().queries.broken().map(str::to_string)
    }

    /// Remove the dataset-visible query `name` (if its latest version is `if_version`,
    /// when given), or the private one of `owner`; whether it existed.
    pub fn delete(&self, name: &str, if_version: Option<u64>) -> Result<bool> {
        self.delete_as(name, if_version, Viewer::TRUSTED)
    }

    /// Remove query `name` as `v` resolves it.
    pub fn delete_as(&self, name: &str, if_version: Option<u64>, v: Viewer<'_>) -> Result<bool> {
        self.ds.state().queries.delete(name, if_version, v)
    }

    /// Run query `name` at its latest version with parameter values `params`: each is
    /// checked against its type, defaults fill the ones not given, and the query runs
    /// with `opts` and the values as initial bindings. The dataset's query defaults fill
    /// the fields `opts` leaves unset, as in [`Dataset::query_with`]. A missing query is
    /// [`Error::NotFound`]; a value that does not fit is [`Error::Invalid`].
    pub fn run(
        &self,
        name: &str,
        params: &BTreeMap<String, serde_json::Value>,
        opts: &QueryOptions,
    ) -> Result<QueryResult> {
        self.run_version(name, None, params, opts)
    }

    /// [`run`](Self::run) at `version` of query `name` while it is kept, or at its
    /// latest version. A missing version is [`Error::NotFound`].
    pub fn run_version(
        &self,
        name: &str,
        version: Option<u64>,
        params: &BTreeMap<String, serde_json::Value>,
        opts: &QueryOptions,
    ) -> Result<QueryResult> {
        let (stored, bindings) = self.bind(name, version, params)?;
        if stored.definition.kind == DefKind::Update {
            return Err(Error::invalid(format!(
                "'{name}' is a stored update: run it with update_version"
            )));
        }
        let mut opts = opts.clone();
        opts.initial_bindings.extend(bindings.initial);
        opts.list_bindings.extend(bindings.lists);
        self.ds.query_with(&stored.definition.query, &opts)
    }

    /// The version of the metric `name` that a run without a version uses, as `v` sees it
    /// (see [`Catalog::approved_metric`](crate::stored::Catalog::approved_metric)).
    pub fn approved_metric(&self, name: &str, v: Viewer<'_>) -> Result<Stored> {
        self.ds.state().queries.approved_metric(name, v)
    }

    /// Run the metric `name` on the head, grouped by the dimensions `by`. Without a
    /// `version` the newest approved version runs. A named version runs whatever its
    /// status, so that a reviewer can check a draft, and the answer names the status.
    pub fn metric(
        &self,
        name: &str,
        version: Option<u64>,
        by: &[String],
        params: &BTreeMap<String, serde_json::Value>,
        opts: &QueryOptions,
    ) -> Result<crate::metric::Answer> {
        let stored = match version {
            None => self.approved_metric(name, Viewer::TRUSTED)?,
            Some(_) => self
                .get(name, version)
                .ok_or_else(|| Error::NotFound(format!("no stored query '{name}'")))?,
        };
        let bindings = self.bind_stored(&stored, params)?;
        crate::metric::evaluate(
            &self.ds,
            &self.ds.store().snapshot(),
            &crate::metric::Run {
                name,
                stored: &stored,
                by,
                bindings: &bindings,
                limit: crate::metric::MAX_ROWS,
            },
            &self.ds.with_query_defaults(opts),
        )
    }

    /// Run the stored update `name` at `version` (or its latest version) with parameter
    /// values `params`, through [`Dataset::update_with`] with `opts`. Its preconditions
    /// and its review policy apply (see [`crate::stored_update`]). A stored query is
    /// [`Error::Invalid`].
    pub fn update_version(
        &self,
        name: &str,
        version: Option<u64>,
        params: &BTreeMap<String, serde_json::Value>,
        opts: &QueryOptions,
    ) -> Result<crate::sparql::update::UpdateStats> {
        let stored = self
            .get(name, version)
            .ok_or_else(|| Error::NotFound(format!("no stored query '{name}'")))?;
        self.update_stored(name, &stored, params, opts)
    }

    /// [`update_version`](Self::update_version) for the definition `stored` that the
    /// caller resolved as `name`.
    pub fn update_stored(
        &self,
        name: &str,
        stored: &Stored,
        params: &BTreeMap<String, serde_json::Value>,
        opts: &QueryOptions,
    ) -> Result<crate::sparql::update::UpdateStats> {
        if stored.definition.kind != DefKind::Update {
            return Err(Error::invalid(format!(
                "'{name}' is a stored query: run it with run_version"
            )));
        }
        let bindings = self.bind_stored(stored, params)?;
        let mut opts = opts.clone();
        if stored.definition.is_governed() && opts.pool.is_none() && opts.grant.is_none() {
            // the preconditions run under the dataset's memory pool, as the update does
            opts.pool = self.ds.query_options().pool;
        }
        let on_main = self.ds.store().branch_name() == crate::branch::MAIN;
        crate::stored_update::govern(name, stored, &bindings, on_main, &mut opts)?;
        opts.initial_bindings.extend(bindings.initial);
        opts.list_bindings.extend(bindings.lists);
        self.ds.update_with(&stored.definition.query, &opts)
    }

    /// The bindings of parameter values `params` for the version `stored` that the
    /// caller resolved, checked and completed as [`run`](Self::run) does.
    pub fn bind_stored(
        &self,
        stored: &Stored,
        params: &BTreeMap<String, serde_json::Value>,
    ) -> Result<Bindings> {
        let mut prefixes = crate::io::standard_prefixes();
        prefixes.extend(self.ds.store().prefixes());
        stored.definition.bind(params, &prefixes)
    }

    /// Query `name` at `version` (or its latest version) and the bindings of parameter
    /// values `params`, checked and completed as [`run`](Self::run) does, for a caller
    /// that runs the query its own way. Prefixed names in the values use the standard
    /// prefixes and the dataset's.
    pub fn bind(
        &self,
        name: &str,
        version: Option<u64>,
        params: &BTreeMap<String, serde_json::Value>,
    ) -> Result<(Stored, Bindings)> {
        let stored = self
            .get(name, version)
            .ok_or_else(|| Error::NotFound(format!("no stored query '{name}'")))?;
        if stored.definition.metric.is_some() {
            return Err(Error::invalid(format!(
                "'{name}' is a metric, and its query gives facts without the metric's rules: run it as a metric"
            )));
        }
        let bindings = self.bind_stored(&stored, params)?;
        Ok((stored, bindings))
    }
}
