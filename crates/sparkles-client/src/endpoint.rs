//! `Endpoint`: the SPARQL 1.1 Protocol and the Graph Store HTTP Protocol against any
//! server, and against a Sparkles dataset with its parameters and receipts.

use crate::body::RdfBody;
use crate::client::{
    CallOptions, Client, ClientBuilder, Req, ReqBody, Resp, call_options, read_limited,
};
use crate::error::{Error, Result};
use crate::results::{Quads, QueryResults, ResponseMeta, Solutions, Triples};
use crate::routes::{self, Op};
use crate::types::{At, Graph, Receipt, ReceiptBody};
#[cfg(test)]
use reqwest::Method;
use reqwest::Url;
use std::path::Path;
use std::time::Duration;

/// The longest URL sent as a GET; a longer query goes as a POST form.
const MAX_GET_URL: usize = 2000;

/// What a query asks for: SPARQL results first, then graphs. CSV is never asked for,
/// because it cannot be read back into terms.
const QUERY_ACCEPT: &str = "application/sparql-results+json, application/sparql-results+xml;q=0.9, \
     text/tab-separated-values;q=0.8, application/n-triples;q=0.7, text/turtle;q=0.6, \
     application/rdf+xml;q=0.3, application/ld+json;q=0.2";
const QUADS_ACCEPT: &str = "application/n-quads, application/trig;q=0.9";
const GRAPH_ACCEPT: &str = "application/n-triples, text/turtle;q=0.9, application/rdf+xml;q=0.5, \
     application/ld+json;q=0.4";
const DATASET_ACCEPT: &str = "application/n-quads, application/trig;q=0.9";

/// How a query is sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QueryMethod {
    /// GET when the URL stays under 2,000 bytes, else a POST form.
    #[default]
    Auto,
    Get,
    /// A POST form (`application/x-www-form-urlencoded`).
    Post,
}

/// Query Auto chooses how to answer a pattern. It never requests classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceMode {
    Off,
    Materialized,
    Demand,
    Auto,
}

/// A rule profile override, independent of the query mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InferenceProfile {
    Auto,
    Rdfs,
    RdfsSimple,
    OwlRl,
    OwlQl,
}

/// Omitted fields inherit the dataset's current policy, also for a historical read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InferenceOverrides {
    pub mode: Option<InferenceMode>,
    pub profile: Option<InferenceProfile>,
    pub max_derived: Option<std::num::NonZeroU64>,
}

/// The algebra and execution plan returned by Explain.
#[derive(Debug, serde::Deserialize)]
pub struct Explanation {
    pub algebra: String,
    pub plan: serde_json::Map<String, serde_json::Value>,
}

/// Positive per-query ceilings. Omitted values leave the server's limits in place.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueryLimits {
    pub max_rows: Option<std::num::NonZeroU64>,
    pub max_rows_produced: Option<std::num::NonZeroU64>,
    pub memory_mib: Option<std::num::NonZeroU64>,
}

/// Per-query DESCRIBE overrides. Unset fields inherit the dataset setting.
#[derive(Clone, Debug, Default)]
pub struct DescribeOptions {
    pub mode: Option<String>,
    pub labels: Option<bool>,
    pub reifiers: Option<bool>,
    pub max_triples: Option<std::num::NonZeroU64>,
    pub max_depth: Option<std::num::NonZeroU32>,
}

impl From<&str> for DescribeOptions {
    fn from(mode: &str) -> Self {
        Self {
            mode: Some(mode.to_owned()),
            ..Default::default()
        }
    }
}

/// Options of a query.
#[derive(Clone, Debug, Default)]
pub struct QueryOptions {
    pub(crate) at: Option<At>,
    pub(crate) execution: Option<Execution>,
    pub(crate) server_timeout: Option<Duration>,
    pub(crate) reasoning: Option<bool>,
    inference: InferenceOverrides,
    limits: QueryLimits,
    describe: Option<DescribeOptions>,
    no_cache: bool,
    pub(crate) read_receipt: bool,
    max_result_mb: Option<std::num::NonZeroU64>,
    pub(crate) aggregate_errors: Option<AggregateErrors>,
    pub(crate) default_graphs: Vec<String>,
    pub(crate) named_graphs: Vec<String>,
    pub(crate) method: QueryMethod,
    pub(crate) call: CallOptions,
}

impl QueryOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Read a past state (Sparkles only).
    pub fn at(mut self, at: impl Into<At>) -> Self {
        self.at = Some(at.into());
        self
    }
    /// The server's `timeout` parameter: how long the server may work on the query.
    pub fn server_timeout(mut self, d: Duration) -> Self {
        self.server_timeout = Some(d);
        self
    }
    /// How the server runs the query (Sparkles only). Without it the server uses its
    /// default, which is [`Execution::Auto`] unless the server was started otherwise.
    pub fn execution(mut self, mode: Execution) -> Self {
        self.execution = Some(mode);
        self
    }
    /// Include (`true`) or exclude materialized inferences (Sparkles only).
    pub fn reasoning(mut self, on: bool) -> Self {
        self.reasoning = Some(on);
        self
    }
    /// Request lower row and memory ceilings on a Sparkles server.
    pub fn limits(mut self, limits: QueryLimits) -> Self {
        self.limits = limits;
        self
    }
    pub fn describe(mut self, options: impl Into<DescribeOptions>) -> Self {
        self.describe = Some(options.into());
        self
    }
    pub fn no_cache(mut self, enabled: bool) -> Self {
        self.no_cache = enabled;
        self
    }
    /// Ask what the answer was read from (Sparkles only). The receipt is
    /// [`ResponseMeta::read_receipt`].
    pub fn read_receipt(mut self, enabled: bool) -> Self {
        self.read_receipt = enabled;
        self
    }
    pub fn max_rows(mut self, limit: std::num::NonZeroU64) -> Self {
        self.limits.max_rows = Some(limit);
        self
    }
    pub fn max_rows_produced(mut self, limit: std::num::NonZeroU64) -> Self {
        self.limits.max_rows_produced = Some(limit);
        self
    }
    pub fn memory_mb(mut self, limit: std::num::NonZeroU64) -> Self {
        self.limits.memory_mib = Some(limit);
        self
    }
    pub fn max_result_mb(mut self, limit: std::num::NonZeroU64) -> Self {
        self.max_result_mb = Some(limit);
        self
    }
    fn query_params(&self) -> Result<Vec<(&'static str, String)>> {
        let mut params = self.limit_params()?;
        if self.no_cache {
            params.push(("nocache", "true".into()));
        }
        if self.read_receipt {
            params.push(("receipt", "true".into()));
        }
        if let Some(limit) = self.max_result_mb {
            limit
                .get()
                .checked_mul(1 << 20)
                .ok_or_else(|| Error::config("result limit overflows bytes"))?;
            params.push(("max-result-mb", limit.to_string()));
        }
        if let Some(d) = &self.describe {
            if let Some(mode) = &d.mode {
                params.push(("describe", mode.clone()));
            }
            if let Some(x) = d.labels {
                params.push(("describe-labels", x.to_string()));
            }
            if let Some(x) = d.reifiers {
                params.push(("describe-reifiers", x.to_string()));
            }
            if let Some(x) = d.max_triples {
                params.push(("describe-max-triples", x.to_string()));
            }
            if let Some(x) = d.max_depth {
                params.push(("describe-max-depth", x.to_string()));
            }
        }
        Ok(params)
    }
    pub(crate) fn limit_params(&self) -> Result<Vec<(&'static str, String)>> {
        let mut params = Vec::new();
        if let Some(mib) = self.limits.memory_mib {
            mib.get()
                .checked_mul(1 << 20)
                .ok_or_else(|| Error::config("memory limit overflows bytes"))?;
            params.push(("memory-mb", mib.to_string()));
        }
        if let Some(n) = self.limits.max_rows {
            params.push(("max-rows", n.to_string()));
        }
        if let Some(n) = self.limits.max_rows_produced {
            params.push(("max-rows-produced", n.to_string()));
        }
        Ok(params)
    }

    /// Set sparse inference overrides. A mode conflicts with the boolean reasoning option.
    pub fn inference(mut self, overrides: InferenceOverrides) -> Self {
        self.inference = overrides;
        self
    }

    pub(crate) fn inference_params(&self) -> Result<Vec<(&'static str, String)>> {
        let InferenceOverrides {
            mode,
            profile,
            max_derived,
        } = self.inference;
        if mode.is_some() && self.reasoning.is_some() {
            return Err(Error::config("choose either reasoning or inference.mode"));
        }
        if (self.reasoning.is_some()
            || matches!(mode, Some(InferenceMode::Off | InferenceMode::Materialized)))
            && (profile.is_some() || max_derived.is_some())
        {
            return Err(Error::config(
                "profile and maxDerived require demand or auto reasoning",
            ));
        }
        let mut params = Vec::new();
        if let Some(on) = self.reasoning {
            params.push(("reasoning", on.to_string()));
        }
        if let Some(mode) = mode {
            let name = match mode {
                InferenceMode::Off => "false",
                InferenceMode::Materialized => "materialized",
                InferenceMode::Demand => "demand",
                InferenceMode::Auto => "auto",
            };
            params.push(("reasoning", name.into()));
        }
        if let Some(profile) = profile {
            let name = match profile {
                InferenceProfile::Auto => "auto",
                InferenceProfile::Rdfs => "rdfs",
                InferenceProfile::RdfsSimple => "rdfs-simple",
                InferenceProfile::OwlRl => "owl-rl",
                InferenceProfile::OwlQl => "owl-ql",
            };
            params.push(("reasoningProfile", name.into()));
        }
        if let Some(limit) = max_derived {
            params.push(("maxDerived", limit.to_string()));
        }
        Ok(params)
    }

    /// How the query's MIN, MAX, AVG and GROUP_CONCAT treat errors, over the dataset's
    /// setting (Sparkles only, the `aggregate-errors` parameter).
    pub fn aggregate_errors(mut self, reading: AggregateErrors) -> Self {
        self.aggregate_errors = Some(reading);
        self
    }
    /// The protocol's `default-graph-uri` (repeatable).
    pub fn default_graph(mut self, iri: impl Into<String>) -> Self {
        self.default_graphs.push(iri.into());
        self
    }
    /// The protocol's `named-graph-uri` (repeatable).
    pub fn named_graph(mut self, iri: impl Into<String>) -> Self {
        self.named_graphs.push(iri.into());
        self
    }
    pub fn method(mut self, m: QueryMethod) -> Self {
        self.method = m;
        self
    }
}
call_options!(QueryOptions);

/// The `execution` parameter of a Sparkles query. A streamed answer can fail after its
/// response has started. The server then aborts the transfer and reading the results
/// returns an error, so only results read to their end are complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution {
    /// Write the result from a cursor as it is computed, committing headers early.
    Streaming,
    /// Execute through the cursor executor, buffering small responses before committing headers.
    Auto,
}

/// How a Sparkles query's aggregates treat errors, such as an unbound value. `Jena` is
/// the server's default unless it was started otherwise. API.md describes the readings
/// under "Aggregate errors".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AggregateErrors {
    /// MIN and MAX over an error are unbound, as in Apache Jena.
    Jena,
    /// MIN and MAX pass over errors.
    Sparkles,
    /// The text of SPARQL 1.1 and 1.2.
    Spec,
}

impl AggregateErrors {
    fn as_str(self) -> &'static str {
        match self {
            AggregateErrors::Jena => "jena",
            AggregateErrors::Sparkles => "sparkles",
            AggregateErrors::Spec => "spec",
        }
    }
}

impl Execution {
    fn as_str(self) -> &'static str {
        match self {
            Execution::Streaming => "streaming",
            Execution::Auto => "auto",
        }
    }
}

/// Options of an update.
#[derive(Clone, Debug, Default)]
pub struct UpdateOptions {
    pub(crate) using_graphs: Vec<String>,
    pub(crate) using_named_graphs: Vec<String>,
    pub(crate) aggregate_errors: Option<AggregateErrors>,
    pub(crate) write: WriteCommon,
    pub(crate) call: CallOptions,
}

/// The Sparkles parameters of every write.
#[derive(Clone, Debug, Default)]
pub(crate) struct WriteCommon {
    pub message: Option<String>,
    pub dry_run: bool,
    pub validate: Option<bool>,
    pub server_timeout: Option<Duration>,
}

impl UpdateOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// The protocol's `using-graph-uri` (repeatable).
    pub fn using_graph(mut self, iri: impl Into<String>) -> Self {
        self.using_graphs.push(iri.into());
        self
    }
    /// The protocol's `using-named-graph-uri` (repeatable).
    pub fn using_named_graph(mut self, iri: impl Into<String>) -> Self {
        self.using_named_graphs.push(iri.into());
        self
    }
    /// How the aggregates of the update's WHERE clauses treat errors, over the dataset's
    /// setting (Sparkles only, the `aggregate-errors` parameter).
    pub fn aggregate_errors(mut self, reading: AggregateErrors) -> Self {
        self.aggregate_errors = Some(reading);
        self
    }
    /// The commit message (Sparkles only).
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.write.message = Some(m.into());
        self
    }
    /// Run the update as a dry run and report what it would commit (Sparkles only). The
    /// client first reads the server's OpenAPI description and sends nothing to a server
    /// that does not advertise the dry run, since such a server would commit the update.
    pub fn dry_run(mut self) -> Self {
        self.write.dry_run = true;
        self
    }
    /// `validate=false` skips write-time validation where the caller may (Sparkles only).
    pub fn validate(mut self, on: bool) -> Self {
        self.write.validate = Some(on);
        self
    }
    /// The server's `timeout` parameter.
    pub fn server_timeout(mut self, d: Duration) -> Self {
        self.write.server_timeout = Some(d);
        self
    }
}
call_options!(UpdateOptions);

/// Options of a Graph Store write.
#[derive(Clone, Debug, Default)]
pub struct WriteOptions {
    pub(crate) if_match: Option<String>,
    pub(crate) if_none_match: Option<String>,
    pub(crate) write: WriteCommon,
    pub(crate) call: CallOptions,
}

impl WriteOptions {
    /// Stage one-shot readers to disk before sending. The total byte limit
    /// covers all such inputs. Only the normal write retry rules permit replay.
    pub fn stage_for_replay(mut self, max_bytes: u64) -> Self {
        self.call.replay_limit = Some(max_bytes);
        self
    }

    pub fn new() -> Self {
        Self::default()
    }
    /// Write only if the target is at this entity tag (`*`: only if it exists).
    pub fn if_match(mut self, etag: impl Into<String>) -> Self {
        self.if_match = Some(etag.into());
        self
    }
    /// Write only if the target is not at this entity tag (`*`: only if it is absent).
    pub fn if_none_match(mut self, etag: impl Into<String>) -> Self {
        self.if_none_match = Some(etag.into());
        self
    }
    /// The commit message (Sparkles only).
    pub fn message(mut self, m: impl Into<String>) -> Self {
        self.write.message = Some(m.into());
        self
    }
    /// A dry run (Sparkles only). The client first reads the server's OpenAPI description
    /// and sends nothing to a server that does not advertise the dry run, since such a
    /// server would commit the write.
    pub fn dry_run(mut self) -> Self {
        self.write.dry_run = true;
        self
    }
    /// `validate=false` skips write-time validation where the caller may (Sparkles only).
    pub fn validate(mut self, on: bool) -> Self {
        self.write.validate = Some(on);
        self
    }
    /// The server's `timeout` parameter.
    pub fn server_timeout(mut self, d: Duration) -> Self {
        self.write.server_timeout = Some(d);
        self
    }
}
call_options!(WriteOptions);

/// Options of a Graph Store read.
#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    pub(crate) at: Option<At>,
    pub(crate) if_none_match: Option<String>,
    pub(crate) reasoning: Option<bool>,
    pub(crate) read_receipt: bool,
    pub(crate) call: CallOptions,
}

impl ReadOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// Read a past state (Sparkles only).
    pub fn at(mut self, at: impl Into<At>) -> Self {
        self.at = Some(at.into());
        self
    }
    /// Answer `304` with an empty stream when the entity tag still matches.
    pub fn if_none_match(mut self, etag: impl Into<String>) -> Self {
        self.if_none_match = Some(etag.into());
        self
    }
    /// Include or exclude materialized inferences (Sparkles only).
    pub fn reasoning(mut self, on: bool) -> Self {
        self.reasoning = Some(on);
        self
    }
    /// Ask what the graph was read from (Sparkles only). The receipt is
    /// [`ResponseMeta::read_receipt`].
    pub fn read_receipt(mut self, enabled: bool) -> Self {
        self.read_receipt = enabled;
        self
    }
}
call_options!(ReadOptions);

/// A SPARQL endpoint: a query URL, and optionally an update URL and a Graph Store URL.
/// [`Dataset`](crate::Dataset) dereferences to the endpoint of a Sparkles dataset, which
/// also sends Sparkles' own parameters.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub(crate) client: Client,
    pub(crate) query_url: Url,
    pub(crate) update_url: Option<Url>,
    pub(crate) gsp_url: Option<Url>,
    /// The Sparkles dataset's name, when this is a dataset's endpoint.
    pub(crate) dataset: Option<String>,
}

fn parse_url(u: &str) -> Result<Url> {
    let url = Url::parse(u).map_err(|e| Error::config(format!("'{u}' is not a URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(Error::config(format!("'{u}' is not an http(s) URL")));
    }
    Ok(url)
}

impl Endpoint {
    /// A plain SPARQL endpoint with its own default client, such as
    /// `https://query.wikidata.org/sparql`.
    pub fn new(query_url: impl AsRef<str>) -> Result<Endpoint> {
        ClientBuilder::new().build()?.endpoint(query_url)
    }

    /// A Fuseki dataset: `{base}/{name}/sparql`, `/update` and `/data`.
    pub fn fuseki(base: impl AsRef<str>, name: &str) -> Result<Endpoint> {
        let b = base.as_ref().trim_end_matches('/');
        Endpoint::new(format!("{b}/{name}/sparql"))?
            .with_update_url(format!("{b}/{name}/update"))?
            .with_graph_store_url(format!("{b}/{name}/data"))
    }

    /// The URL updates are sent to.
    pub fn with_update_url(mut self, url: impl AsRef<str>) -> Result<Endpoint> {
        let u = parse_url(url.as_ref())?;
        self.client.check_endpoint(&u)?;
        self.update_url = Some(u);
        Ok(self)
    }

    /// The Graph Store Protocol URL (`?default` and `?graph=` are added to it).
    pub fn with_graph_store_url(mut self, url: impl AsRef<str>) -> Result<Endpoint> {
        let u = parse_url(url.as_ref())?;
        self.client.check_endpoint(&u)?;
        self.gsp_url = Some(u);
        Ok(self)
    }

    /// The query URL.
    pub fn query_url(&self) -> &Url {
        &self.query_url
    }

    /// The client the endpoint sends through.
    pub fn client(&self) -> &Client {
        &self.client
    }

    fn sparkles(&self) -> Option<&str> {
        self.dataset.as_deref()
    }

    /// A request to `url`, or for a Sparkles dataset to the operation `op`.
    fn req(&self, op: &'static Op, url: &Url) -> Result<Req> {
        match self.sparkles() {
            Some(ds) => self.client.op_req(op, &[("ds", ds)]),
            None => Ok(Req::new(op.method.clone(), url.clone())),
        }
    }

    fn sparkles_only(&self, what: &str) -> Result<()> {
        if self.sparkles().is_none() {
            return Err(Error::config(format!(
                "{what} is a Sparkles option; {} is a plain SPARQL endpoint",
                self.query_url
            )));
        }
        Ok(())
    }

    // ---------------------------------------------------------------- queries ----

    /// Run a query. The form of the result comes from the response's media type.
    pub async fn query(&self, query: &str) -> Result<QueryResults> {
        self.query_with(query, &QueryOptions::default()).await
    }

    /// Run a query with options.
    pub async fn query_with(&self, query: &str, opts: &QueryOptions) -> Result<QueryResults> {
        let r = self.query_req(query, opts, QUERY_ACCEPT)?;
        let resp = self.client.send(r).await?;
        QueryResults::from_response(resp).await
    }

    /// Run a SELECT query (Jena's `querySelect`).
    pub async fn select(&self, query: &str) -> Result<Solutions> {
        self.query(query).await?.into_solutions()
    }

    /// Run an ASK query (Jena's `queryAsk`).
    pub async fn ask(&self, query: &str) -> Result<bool> {
        self.query(query).await?.into_boolean()
    }

    /// Run a CONSTRUCT or DESCRIBE query (Jena's `queryConstruct`).
    pub async fn construct(&self, query: &str) -> Result<Triples> {
        self.query(query).await?.into_graph()
    }

    /// Run a CONSTRUCT query whose template has `GRAPH` blocks, as quads.
    pub async fn construct_quads(&self, query: &str, opts: &QueryOptions) -> Result<Quads> {
        let r = self.query_req(query, opts, QUADS_ACCEPT)?;
        Quads::from_response(self.client.send(r).await?)
    }

    /// Explain a Sparkles query without executing it.
    pub async fn explain(&self, query: &str, opts: &QueryOptions) -> Result<Explanation> {
        self.sparkles_only("explain")?;
        if !opts.query_params()?.is_empty() {
            return Err(Error::config("Explain does not support query limits"));
        }
        if opts.execution.is_some()
            || !opts.default_graphs.is_empty()
            || !opts.named_graphs.is_empty()
        {
            return Err(Error::config(
                "Explain does not support execution or graph selectors",
            ));
        }
        let mut r = self.req(&routes::EXPLAIN, &self.query_url)?;
        for (key, value) in opts.inference_params()? {
            r.param(key, value);
        }
        if let Some(at) = &opts.at {
            r.param("at", at.to_string());
        }
        if let Some(m) = opts.aggregate_errors {
            r.param("aggregate-errors", m.as_str());
        }
        if let Some(t) = opts.server_timeout {
            r.param("timeout", secs(t)?);
        }
        r.safe = true;
        r.call = opts.call.clone();
        r.accept = Some("application/json");
        r.body(ReqBody::text("application/sparql-query", query));
        crate::client::read_typed(self.client.send(r).await?).await
    }

    fn query_req(&self, query: &str, opts: &QueryOptions, accept: &'static str) -> Result<Req> {
        // the protocol's parameters, and Sparkles' (in the URL either way)
        let mut protocol: Vec<(&str, String)> = vec![("query", query.to_string())];
        protocol.extend(
            opts.default_graphs
                .iter()
                .map(|g| ("default-graph-uri", g.clone())),
        );
        protocol.extend(
            opts.named_graphs
                .iter()
                .map(|g| ("named-graph-uri", g.clone())),
        );
        let mut extra: Vec<(&str, String)> = Vec::new();
        if let Some(at) = &opts.at {
            self.sparkles_only("at")?;
            extra.push(("at", at.to_string()));
        }
        for pair in opts
            .inference_params()?
            .into_iter()
            .chain(opts.query_params()?)
        {
            self.sparkles_only(pair.0)?;
            extra.push(pair);
        }
        if let Some(mode) = opts.execution {
            self.sparkles_only("execution")?;
            extra.push(("execution", mode.as_str().to_string()));
        }
        if let Some(m) = opts.aggregate_errors {
            self.sparkles_only("aggregate-errors")?;
            extra.push(("aggregate-errors", m.as_str().to_string()));
        }
        if let Some(t) = opts.server_timeout {
            extra.push(("timeout", secs(t)?));
        }
        let mut get_url = self.query_url.clone();
        {
            let mut q = get_url.query_pairs_mut();
            for (k, v) in protocol.iter().chain(&extra) {
                q.append_pair(k, v);
            }
        }
        let use_get = match opts.method {
            QueryMethod::Get => true,
            QueryMethod::Post => false,
            QueryMethod::Auto => get_url.as_str().len() <= MAX_GET_URL,
        };
        let mut r = if use_get {
            let mut r = self.req(&routes::SPARQL_GET, &self.query_url)?;
            for (k, v) in protocol.iter().chain(&extra) {
                r.param(k, v.clone());
            }
            r
        } else {
            let mut r = self.req(&routes::SPARQL_POST, &self.query_url)?;
            for (k, v) in &extra {
                r.param(k, v.clone());
            }
            r.body = ReqBody::Form(
                protocol
                    .into_iter()
                    .map(|(k, v)| (k.to_string(), v))
                    .collect(),
            );
            r
        };
        // a query changes nothing, so it may be retried even when sent by POST
        r.safe = true;
        r.accept = Some(accept);
        r.call = opts.call.clone();
        Ok(r)
    }

    // ---------------------------------------------------------------- updates ----

    /// Run an update. On a Sparkles dataset the receipt names the commit.
    pub async fn update(&self, update: &str) -> Result<Receipt> {
        self.update_with(update, &UpdateOptions::default()).await
    }

    /// Run an update with options.
    pub async fn update_with(&self, update: &str, opts: &UpdateOptions) -> Result<Receipt> {
        let url = self
            .update_url
            .as_ref()
            .ok_or_else(|| Error::config(format!("{} has no update URL", self.query_url)))?;
        let mut r = self.req(&routes::UPDATE, url)?;
        for g in &opts.using_graphs {
            r.param("using-graph-uri", g.clone());
        }
        for g in &opts.using_named_graphs {
            r.param("using-named-graph-uri", g.clone());
        }
        if let Some(m) = opts.aggregate_errors {
            self.sparkles_only("aggregate-errors")?;
            r.param("aggregate-errors", m.as_str());
        }
        self.write_params(&mut r, &opts.write)?;
        r.body(ReqBody::text("application/sparql-update", update));
        r.accept = Some("application/json, */*;q=0.5");
        r.call = opts.call.clone();
        receipt(self.client.send_write(r).await?).await
    }

    fn write_params(&self, r: &mut Req, w: &WriteCommon) -> Result<()> {
        if let Some(t) = w.server_timeout {
            r.param("timeout", secs(t)?);
        }
        if self.sparkles().is_some() {
            r.param("receipt", "true");
        }
        if w.dry_run {
            self.sparkles_only("dry_run")?;
            r.param("dryRun", "true");
        }
        if let Some(v) = w.validate {
            self.sparkles_only("validate")?;
            r.param("validate", v.to_string());
        }
        if let Some(m) = &w.message {
            self.sparkles_only("message")?;
            r.header("Sparkles-Commit-Message", message_header(m));
        }
        Ok(())
    }

    // ------------------------------------------------------------ graph store ----

    fn gsp_url(&self) -> Result<&Url> {
        self.gsp_url
            .as_ref()
            .ok_or_else(|| Error::config(format!("{} has no Graph Store URL", self.query_url)))
    }

    fn gsp_req(&self, op: &'static Op, graph: Option<&Graph>) -> Result<Req> {
        let url = self.gsp_url()?.clone();
        let mut r = self.req(op, &url)?;
        if let Some(g) = graph {
            let (k, v) = g.param();
            r.param(k, v);
        }
        Ok(r)
    }

    fn read_req(
        &self,
        graph: Option<&Graph>,
        opts: &ReadOptions,
        accept: &'static str,
    ) -> Result<Req> {
        let mut r = self.gsp_req(&routes::GSP_GET, graph)?;
        if let Some(at) = &opts.at {
            self.sparkles_only("at")?;
            r.param("at", at.to_string());
        }
        if let Some(on) = opts.reasoning {
            self.sparkles_only("reasoning")?;
            r.param("reasoning", on.to_string());
        }
        if opts.read_receipt {
            self.sparkles_only("receipt")?;
            r.param("receipt", "true");
        }
        if let Some(t) = &opts.if_none_match {
            r.header("If-None-Match", t.clone());
        }
        r.accept = Some(accept);
        r.call = opts.call.clone();
        Ok(r)
    }

    /// Read one graph (Jena's `fetch`).
    pub async fn get_graph(&self, graph: impl Into<Graph>) -> Result<Triples> {
        self.get_graph_with(graph, &ReadOptions::default()).await
    }

    /// Read one graph with options.
    pub async fn get_graph_with(
        &self,
        graph: impl Into<Graph>,
        opts: &ReadOptions,
    ) -> Result<Triples> {
        let r = self.read_req(Some(&graph.into()), opts, GRAPH_ACCEPT)?;
        Triples::from_response(self.client.send(r).await?)
    }

    /// Read the whole dataset as quads (Jena's `fetchDataset`).
    pub async fn get_dataset(&self) -> Result<Quads> {
        self.get_dataset_with(&ReadOptions::default()).await
    }

    /// Read the whole dataset with options.
    pub async fn get_dataset_with(&self, opts: &ReadOptions) -> Result<Quads> {
        let r = self.read_req(None, opts, DATASET_ACCEPT)?;
        Quads::from_response(self.client.send(r).await?)
    }

    async fn write(
        &self,
        op: &'static Op,
        graph: Option<&Graph>,
        body: Option<RdfBody>,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        let mut r = self.gsp_req(op, graph)?;
        self.write_params(&mut r, &opts.write)?;
        if let Some(t) = &opts.if_match {
            r.header("If-Match", t.clone());
        }
        if let Some(t) = &opts.if_none_match {
            r.header("If-None-Match", t.clone());
        }
        if let Some(b) = body {
            // A Graph Store may support additional RDF media types.
            r.body = b.into();
        }
        r.accept = Some("application/json, */*;q=0.5");
        r.call = opts.call.clone();
        let response = self.client.send_write(r).await?;
        if let Some(ds) = self.sparkles()
            && op.method == reqwest::Method::POST
        {
            return load_receipt(response, ds, opts.write.dry_run).await;
        }
        receipt(response).await
    }

    /// Replace a graph's content (Jena's `put`).
    pub async fn put_graph(&self, graph: impl Into<Graph>, body: RdfBody) -> Result<Receipt> {
        self.put_graph_with(graph, body, &WriteOptions::default())
            .await
    }

    pub async fn put_graph_with(
        &self,
        graph: impl Into<Graph>,
        body: RdfBody,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.write(&routes::GSP_PUT, Some(&graph.into()), Some(body), opts)
            .await
    }

    /// Add to a graph (Jena's `load` of a graph).
    pub async fn post_graph(&self, graph: impl Into<Graph>, body: RdfBody) -> Result<Receipt> {
        self.post_graph_with(graph, body, &WriteOptions::default())
            .await
    }

    pub async fn post_graph_with(
        &self,
        graph: impl Into<Graph>,
        body: RdfBody,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.write(&routes::GSP_POST, Some(&graph.into()), Some(body), opts)
            .await
    }

    /// Remove a graph (Jena's `delete`).
    pub async fn delete_graph(&self, graph: impl Into<Graph>) -> Result<Receipt> {
        self.delete_graph_with(graph, &WriteOptions::default())
            .await
    }

    pub async fn delete_graph_with(
        &self,
        graph: impl Into<Graph>,
        opts: &WriteOptions,
    ) -> Result<Receipt> {
        self.write(&routes::GSP_DELETE, Some(&graph.into()), None, opts)
            .await
    }

    /// Replace the whole dataset with quads (Jena's `putDataset`).
    pub async fn put_dataset(&self, body: RdfBody, opts: &WriteOptions) -> Result<Receipt> {
        self.write(&routes::GSP_PUT, None, Some(body), opts).await
    }

    /// Add quads to the dataset (Jena's `loadDataset`).
    pub async fn post_dataset(&self, body: RdfBody, opts: &WriteOptions) -> Result<Receipt> {
        self.write(&routes::GSP_POST, None, Some(body), opts).await
    }

    /// Load a file (Jena's `load`): a triple syntax into the default graph, a quad syntax
    /// into the dataset. The syntax and compression come from the file name.
    pub async fn load(&self, path: impl AsRef<Path>) -> Result<Receipt> {
        let body = RdfBody::file(path)?;
        if body.dataset {
            self.post_dataset(body, &WriteOptions::default()).await
        } else {
            self.post_graph(Graph::Default, body).await
        }
    }

    /// Load a file of triples into a named graph.
    pub async fn load_into(
        &self,
        graph: impl Into<Graph>,
        path: impl AsRef<Path>,
    ) -> Result<Receipt> {
        self.post_graph(graph, RdfBody::file(path)?).await
    }
}

impl Client {
    /// A plain SPARQL endpoint that shares this client's connections, credentials and
    /// retry policy.
    pub fn endpoint(&self, query_url: impl AsRef<str>) -> Result<Endpoint> {
        let u = parse_url(query_url.as_ref())?;
        self.check_endpoint(&u)?;
        Ok(Endpoint {
            client: self.clone(),
            query_url: u,
            update_url: None,
            gsp_url: None,
            dataset: None,
        })
    }

    pub(crate) fn check_endpoint(&self, u: &Url) -> Result<()> {
        crate::client::check_insecure(u, &self.inner.auth, self.inner.insecure_http)
    }
}

/// Seconds as the server's `timeout` parameter reads them.
pub(crate) fn secs(d: Duration) -> Result<String> {
    if d.is_zero() || std::time::Instant::now().checked_add(d).is_none() {
        return Err(Error::config(
            "server timeout must be positive and representable",
        ));
    }
    Ok(d.as_secs_f64().to_string())
}

/// The `Sparkles-Commit-Message` value: as it is when it is ASCII, else an RFC 8187
/// extended value (`UTF-8''…`), as the CLI sends it.
pub(crate) fn message_header(m: &str) -> String {
    let ext = m
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("utf-8''"));
    if m.is_ascii() && !ext && !m.contains(['\r', '\n']) {
        m.to_string()
    } else {
        format!(
            "UTF-8''{}",
            percent_encoding::utf8_percent_encode(m, percent_encoding::NON_ALPHANUMERIC)
        )
    }
}

/// A successful load may already have committed. Reject ambiguous receipts
/// after the send loop so a malformed reply never triggers a second write.
async fn load_receipt(resp: Resp, target: &str, preview: bool) -> Result<Receipt> {
    checked_receipt(resp, target, preview).await
}

pub(crate) async fn checked_receipt(resp: Resp, target: &str, preview: bool) -> Result<Receipt> {
    let headers = resp.response.headers().clone();
    let request_id = ResponseMeta::of(&resp.response).request_id;
    let unknown = |reason: &str| Error::UnknownReceipt {
        target: target.to_owned(),
        reason: reason.to_owned(),
        request_id: request_id.clone(),
        source: None,
    };
    let mut result = decode_receipt(resp)
        .await
        .map_err(|error| Error::UnknownReceipt {
            target: target.to_owned(),
            reason: "incomplete reply".into(),
            request_id: request_id.clone(),
            source: Some(Box::new(error)),
        })?;
    let dry_run = if preview { "true" } else { "false" };
    if result.dry_run != preview
        || headers
            .get_all("sparkles-dry-run")
            .iter()
            .any(|v| !v.as_bytes().eq_ignore_ascii_case(dry_run.as_bytes()))
    {
        return Err(unknown("unexpected dry run status"));
    }
    let (dataset, branch) = target.split_once('@').unwrap_or((target, "main"));
    let body = &result.body;
    let seq = body["commit"]["seq"]
        .as_u64()
        .ok_or_else(|| unknown("invalid commit"))?;
    if result.commit.is_none() {
        return Err(unknown("invalid commit"));
    }
    let owner = body["datasetId"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or_else(|| unknown("invalid dataset id"))?;
    if !(body["dataset"] == dataset || body["dataset"] == format!("{dataset}@{branch}"))
        || body.get("branch").is_some_and(|v| v != branch)
        || (branch != "main"
            && body["dataset"] == dataset
            && body.get("branch").is_none()
            && !headers.contains_key("sparkles-branch"))
        || body.get("dryRun").is_some_and(|v| v != preview)
        || body["commit"]
            .get("ref")
            .is_some_and(|v| v != &format!("commit:{seq}"))
        || ["count", "inputCount"]
            .iter()
            .any(|key| body.get(key).is_some_and(|v| !v.is_null() && !v.is_u64()))
    {
        return Err(unknown("inconsistent load receipt"));
    }
    let head = if preview {
        preview_head(
            &result,
            result
                .commit
                .as_ref()
                .ok_or_else(|| unknown("invalid preview commit"))?,
            &headers,
        )
        .ok_or_else(|| unknown("inconsistent load preview"))?
    } else {
        seq
    };
    for (key, expected) in [
        ("sparkles-commit", head.to_string()),
        ("sparkles-branch", branch.to_string()),
        ("sparkles-dataset-id", owner.to_string()),
    ] {
        if headers.get_all(key).iter().any(|v| v != expected.as_str()) {
            return Err(unknown(key));
        }
    }
    result.branch_id =
        branch_identity(body, &headers).ok_or_else(|| unknown("inconsistent branch id"))?;
    result.commit_seq = Some(head);
    result.dataset_id = Some(owner.to_string());
    Ok(result)
}

fn branch_identity(
    body: &serde_json::Value,
    headers: &reqwest::header::HeaderMap,
) -> Option<Option<uuid::Uuid>> {
    let mut branch_id = match body.get("branchId") {
        Some(id) => Some(uuid::Uuid::parse_str(id.as_str()?).ok()?),
        None => None,
    };
    for value in headers.get_all("sparkles-branch-id") {
        let id = uuid::Uuid::parse_str(value.to_str().ok()?).ok()?;
        if *branch_id.get_or_insert(id) != id {
            return None;
        }
    }
    Some(branch_id)
}

/// C15 names the unchanged head in the headers and the candidate commit
/// (or the same head for a no-op) in the preview body.
fn preview_head(
    receipt: &Receipt,
    commit: &crate::types::Commit,
    headers: &reqwest::header::HeaderMap,
) -> Option<u64> {
    let body = &receipt.body;
    let head = body["head"].as_u64()?;
    let would = body["wouldCommit"].as_bool()?;
    let outcome = if would { "commit" } else { "no-change" };
    if receipt.status != 200
        || body["dryRun"] != true
        || body["committed"] != false
        || body["outcome"] != outcome
        || head.checked_add(u64::from(would))? != commit.seq
        || (would && commit.parent != Some(head))
        || !headers.contains_key("sparkles-commit")
        || !headers.contains_key("sparkles-dataset-id")
        || !headers.contains_key("sparkles-dry-run-outcome")
        || headers
            .get_all("sparkles-dry-run-outcome")
            .iter()
            .any(|v| v != outcome)
    {
        return None;
    }
    for graph in body["graphs"].as_array()? {
        let name = graph.get("graph")?;
        if !(name.is_null() || name.is_string()) {
            return None;
        }
        graph["inserted"].as_u64()?;
        graph["deleted"].as_u64()?;
    }
    Some(head)
}

/// The receipt of a write response.
pub(crate) async fn receipt(resp: Resp) -> Result<Receipt> {
    let target = resp.response.url().path().to_owned();
    let request_id = ResponseMeta::of(&resp.response).request_id;
    decode_receipt(resp)
        .await
        .map_err(|source| Error::UnknownReceipt {
            target,
            reason: "incomplete reply".into(),
            request_id,
            source: Some(Box::new(source)),
        })
}

async fn decode_receipt(resp: Resp) -> Result<Receipt> {
    let meta = ResponseMeta::of(&resp.response);
    let dry_run = resp
        .response
        .headers()
        .get("sparkles-dry-run")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"true"));
    let is_json = meta
        .content_type
        .as_deref()
        .is_some_and(|c| c.ends_with("json"));
    let bytes = read_limited(resp, 16 << 20).await?;
    let body: serde_json::Value = if is_json && !bytes.iter().all(u8::is_ascii_whitespace) {
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| Error::parse("JSON", e))?;
        if !body.is_object() {
            return Err(Error::parse("JSON", "expected a write response object"));
        }
        body
    } else {
        serde_json::Value::Null
    };
    let parsed: Option<ReceiptBody> =
        if !dry_run && (body.get("committed").is_some() || body.get("commit").is_some()) {
            Some(serde_json::from_slice(&bytes).map_err(|e| Error::parse("receipt", e))?)
        } else {
            None
        };
    let dry_commit = if dry_run {
        body.get("commit")
            .and_then(|c| serde_json::from_value(c.clone()).ok())
    } else {
        None
    };
    Ok(Receipt {
        status: meta.status,
        request_id: meta.request_id,
        commit_seq: meta.commit,
        dataset_id: meta.dataset_id,
        branch_id: None,
        committed: parsed
            .as_ref()
            .map(|p| p.committed)
            .or(dry_run.then_some(false))
            .or_else(|| body["committed"].as_bool()),
        commit: parsed.map(|p| p.commit).or(dry_commit),
        dry_run,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload_preview(body: String, outcome: &str) -> Resp {
        let response = axum::http::Response::builder()
            .header("content-type", "application/json")
            .header("sparkles-dry-run", "true")
            .header("sparkles-dry-run-outcome", outcome)
            .header(
                "sparkles-dataset-id",
                "12345678-1234-1234-1234-123456789012",
            )
            .header("sparkles-commit", "7")
            .body(body)
            .unwrap()
            .into();
        Resp {
            response,
            cancel: None,
            deadline: None,
            end: None,
            idle: None,
        }
    }

    #[tokio::test]
    async fn load_preview_checks_the_head_candidate_and_all_headers() {
        use serde_json::json;
        let mut doc = json!({
            "dataset": "ds", "branch": "review", "datasetId": "12345678-1234-1234-1234-123456789012",
            "dryRun": true, "committed": false, "wouldCommit": true, "outcome": "commit", "head": 7,
            "commit": {"seq": 8, "parent": 7, "ref": "commit:8", "kind": "upload", "generation": "gen-1", "bulk": true},
            "graphs": [{"graph": null, "inserted": 1, "deleted": 0}]
        });
        let check = |resp| load_receipt(resp, "ds@review", true);
        let valid = check(upload_preview(doc.to_string(), "commit"))
            .await
            .unwrap();
        assert_eq!(valid.commit_seq, Some(7));
        assert_eq!(valid.commit.unwrap().seq, 8);
        assert_eq!(valid.committed, Some(false));
        let mut unqualified = doc.clone();
        unqualified.as_object_mut().unwrap().remove("branch");
        assert!(
            check(upload_preview(unqualified.to_string(), "commit"))
                .await
                .is_err()
        );
        assert!(
            check(upload_preview("broken".into(), "commit"))
                .await
                .is_err()
        );
        for (field, bad) in [
            ("dataset", json!("other")),
            ("branch", json!("other")),
            ("committed", json!(true)),
            ("dryRun", json!(false)),
            ("wouldCommit", json!(false)),
            ("outcome", json!("no-change")),
            ("head", json!(6)),
            ("commit", json!(null)),
            ("graphs", json!([{}])),
        ] {
            let mut invalid = doc.clone();
            invalid[field] = bad;
            let e = check(upload_preview(invalid.to_string(), "commit"))
                .await
                .unwrap_err();
            assert!(e.to_string().contains("receipt unknown"), "{field}: {e}");
        }
        for (key, bad) in [
            ("sparkles-dry-run", "false"),
            ("sparkles-dry-run-outcome", "no-change"),
            ("sparkles-commit", "8"),
            ("sparkles-branch", "other"),
            ("sparkles-branch-id", "invalid"),
            ("sparkles-dataset-id", "other"),
        ] {
            let mut resp = upload_preview(doc.to_string(), "commit");
            resp.response
                .headers_mut()
                .append(key, bad.parse().unwrap());
            assert!(check(resp).await.is_err(), "{key}");
        }
        doc["wouldCommit"] = json!(false);
        doc["outcome"] = json!("no-change");
        doc["commit"]["seq"] = json!(7);
        doc["commit"]["ref"] = json!("commit:7");
        doc["commit"]["parent"] = json!(6);
        doc["graphs"] = json!([]);
        let unchanged = check(upload_preview(doc.to_string(), "no-change"))
            .await
            .unwrap();
        assert_eq!(unchanged.commit_seq, Some(7));
        assert_eq!(unchanged.commit.unwrap().seq, 7);
    }

    #[tokio::test]
    async fn direct_typed_decode_handles_empty_and_duplicate_fields() {
        use crate::client::read_typed;
        let empty: Option<Explanation> = read_typed(upload_preview("  ".into(), "commit"))
            .await
            .unwrap();
        assert!(empty.is_none());
        for text in [
            "",
            "broken",
            r#"{"algebra":"first","algebra":"second","plan":{}}"#,
        ] {
            let mut reply = upload_preview(text.into(), "commit");
            reply
                .response
                .headers_mut()
                .insert("x-request-id", "explain-test".parse().unwrap());
            let error = read_typed::<Explanation>(reply).await.unwrap_err();
            assert!(matches!(error, Error::Parse { .. }));
            assert_eq!(error.request_id(), Some("explain-test"));
        }
        let mut response = upload_preview("malformed".into(), "commit");
        response
            .response
            .headers_mut()
            .insert("x-request-id", "receipt-test".parse().unwrap());
        let error = receipt(response).await.unwrap_err();
        assert_eq!(error.request_id(), Some("receipt-test"));
        assert!(
            matches!(error, Error::UnknownReceipt { source: Some(e), .. } if matches!(*e, Error::Parse { .. }))
        );
    }

    #[tokio::test]
    async fn cancelled_load_reply_has_an_unknown_receipt() {
        let mut resp = upload_preview(String::new(), "commit");
        let token = tokio_util::sync::CancellationToken::new();
        token.cancel();
        resp.cancel = Some(token);
        let err = load_receipt(resp, "ds", false).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("receipt unknown for ds (incomplete reply)")
        );
    }

    #[tokio::test]
    async fn load_reply_timeout_has_an_unknown_receipt() {
        let timeout = std::io::Error::from(std::io::ErrorKind::TimedOut);
        let body =
            reqwest::Body::wrap_stream(futures_util::stream::iter([Err::<bytes::Bytes, _>(
                timeout,
            )]));
        let resp = Resp {
            response: axum::http::Response::new(body).into(),
            cancel: None,
            deadline: Some(Duration::from_secs(1)),
            end: None,
            idle: None,
        };
        let err = load_receipt(resp, "ds", false).await.unwrap_err();
        assert!(
            err.to_string()
                .contains("receipt unknown for ds (incomplete reply)")
        );
    }

    #[test]
    fn non_ascii_messages_travel_as_extended_values() {
        assert_eq!(message_header("fix labels"), "fix labels");
        assert_eq!(message_header("café"), "UTF-8''caf%C3%A9");
        assert_eq!(message_header("utf-8''x"), "UTF-8''utf%2D8%27%27x");
    }

    #[test]
    fn inference_is_sparse_and_independent_of_execution() {
        let ds = Client::new("http://localhost:3030")
            .unwrap()
            .dataset("example");
        let opts = QueryOptions::new().at(4).inference(InferenceOverrides {
            profile: Some(InferenceProfile::OwlQl),
            max_derived: std::num::NonZeroU64::new(17),
            ..Default::default()
        });
        for method in [QueryMethod::Get, QueryMethod::Post] {
            let r = ds
                .query_req("ASK {}", &opts.clone().method(method), QUERY_ACCEPT)
                .unwrap();
            assert!(!r.query.iter().any(|(k, _)| k == "reasoning"));
            for (k, v) in [
                ("at", "commit:4"),
                ("reasoningProfile", "owl-ql"),
                ("maxDerived", "17"),
            ] {
                assert!(r.query.contains(&(k.into(), v.into())));
            }
        }
        assert!(opts.clone().reasoning(false).inference_params().is_err());
        assert!(
            Endpoint::new("https://example.org")
                .unwrap()
                .query_req("ASK {}", &opts, QUERY_ACCEPT)
                .is_err()
        );
        let off = QueryOptions::new().inference(InferenceOverrides {
            mode: Some(InferenceMode::Off),
            ..Default::default()
        });
        assert_eq!(
            off.inference_params().unwrap(),
            [("reasoning", "false".into())]
        );
        assert!(off.reasoning(true).inference_params().is_err());
    }

    #[test]
    fn sparse_query_limits_check_mib_conversion() {
        use std::num::NonZeroU64;
        let opts = |mib| {
            QueryOptions::new().limits(QueryLimits {
                memory_mib: NonZeroU64::new(mib),
                ..Default::default()
            })
        };
        assert_eq!(opts(4).limit_params().unwrap(), [("memory-mb", "4".into())]);
        assert!(opts(u64::MAX >> 20).limit_params().is_ok());
        assert!(opts((u64::MAX >> 20) + 1).limit_params().is_err());
    }

    #[test]
    fn timeouts_in_seconds() {
        assert!(secs(Duration::ZERO).is_err());
        assert!(secs(Duration::MAX).is_err());
        assert_eq!(secs(Duration::from_secs(30)).unwrap(), "30");
        assert_eq!(secs(Duration::from_millis(1500)).unwrap(), "1.5");
    }

    #[test]
    fn sparkles_options_are_refused_on_plain_endpoints() {
        let ep = Endpoint::new("https://query.wikidata.org/sparql").unwrap();
        let e = ep
            .query_req("ASK {}", &QueryOptions::new().at(3), QUERY_ACCEPT)
            .unwrap_err();
        assert!(e.to_string().contains("Sparkles option"), "{e}");
        let r = ep
            .query_req(
                "ASK {}",
                &QueryOptions::new().default_graph("http://g"),
                QUERY_ACCEPT,
            )
            .unwrap();
        assert_eq!(r.method, Method::GET);
        assert!(r.query.iter().any(|(k, _)| k == "default-graph-uri"));
        let long = "#".repeat(3000);
        let r = ep
            .query_req(&long, &QueryOptions::new(), QUERY_ACCEPT)
            .unwrap();
        assert_eq!(r.method, Method::POST);
        assert!(r.query.is_empty());
    }

    #[test]
    fn credentials_never_go_over_plain_http() {
        let c = ClientBuilder::new().bearer_token("t").build().unwrap();
        assert!(c.endpoint("http://example.org/sparql").is_err());
        assert!(c.endpoint("http://localhost:3030/ds/sparql").is_ok());
        assert!(c.endpoint("https://example.org/sparql").is_ok());
        let c = ClientBuilder::new()
            .bearer_token("t")
            .allow_insecure_http()
            .build()
            .unwrap();
        assert!(c.endpoint("http://example.org/sparql").is_ok());
        assert!(
            Client::builder("http://example.org")
                .bearer_token("t")
                .build()
                .is_err()
        );
        assert!(Client::new("http://example.org").is_ok());
    }
}

/// The literals name every field, so an option added later has to be set here, and the
/// route tables must list exactly the parameters they produce.
#[test]
fn a_query_sends_every_listed_parameter_by_get_and_post() {
    use std::collections::BTreeSet;
    let ds = Client::new("http://example.org").unwrap().dataset("ds");
    let n = std::num::NonZeroU64::new(42);
    let options = |method| QueryOptions {
        at: Some(At::Commit(1)),
        execution: Some(Execution::Auto),
        server_timeout: Some(Duration::from_secs(1)),
        reasoning: None,
        inference: InferenceOverrides {
            mode: Some(InferenceMode::Demand),
            profile: Some(InferenceProfile::Rdfs),
            max_derived: n,
        },
        limits: QueryLimits {
            max_rows: n,
            max_rows_produced: n,
            memory_mib: n,
        },
        describe: Some(DescribeOptions {
            mode: Some("scbd".into()),
            labels: Some(true),
            reifiers: Some(true),
            max_triples: n,
            max_depth: std::num::NonZeroU32::new(1),
        }),
        no_cache: true,
        max_result_mb: n,
        aggregate_errors: Some(AggregateErrors::Spec),
        read_receipt: true,
        default_graphs: vec!["http://example.org/g".into()],
        named_graphs: vec!["http://example.org/n".into()],
        method,
        call: CallOptions::default(),
    };
    for (method, op) in [
        (QueryMethod::Get, &routes::SPARQL_GET),
        (QueryMethod::Post, &routes::SPARQL_POST),
    ] {
        let req = ds
            .query_req("DESCRIBE <urn:a>", &options(method), QUERY_ACCEPT)
            .unwrap();
        let mut sent: BTreeSet<&str> = req.query.iter().map(|(k, _)| k.as_str()).collect();
        if let ReqBody::Form(form) = &req.body {
            // a POST may also carry the graph selectors in its URL
            sent.extend(
                form.iter()
                    .map(|(k, _)| k.as_str())
                    .filter(|k| *k != "query"),
            );
        }
        assert_eq!(sent, op.query.iter().copied().collect(), "{}", op.id);
    }
}

#[test]
fn describe_and_budget_params_are_independent() {
    use std::num::NonZeroU64;
    let n = NonZeroU64::new(42).unwrap();
    let opts = QueryOptions::new()
        .max_rows(n)
        .max_rows_produced(n)
        .memory_mb(n)
        .max_result_mb(n)
        .no_cache(true)
        .read_receipt(true)
        .describe(DescribeOptions {
            labels: Some(false),
            reifiers: Some(true),
            max_depth: std::num::NonZeroU32::new(1),
            max_triples: Some(n),
            .."scbd".into()
        });
    let params = opts.query_params().unwrap();
    for (k, v) in [
        ("describe", "scbd"),
        ("describe-labels", "false"),
        ("describe-reifiers", "true"),
        ("describe-max-triples", "42"),
        ("describe-max-depth", "1"),
        ("nocache", "true"),
        ("receipt", "true"),
        ("memory-mb", "42"),
        ("max-result-mb", "42"),
        ("max-rows", "42"),
        ("max-rows-produced", "42"),
    ] {
        assert!(params.contains(&(k, v.to_owned())));
    }
}
