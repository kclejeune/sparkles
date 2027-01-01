//! A client for [Sparkles](https://github.com/kclejeune/sparkles) servers and for any
//! SPARQL 1.1 Protocol endpoint, such as Fuseki, QLever, Oxigraph or Wikidata.
//!
//! The design is in `docs/specs/P02-rust-client.md`. Query results stream as `oxrdf`
//! terms; writes return receipts that name the commit they made.
//!
//! ```no_run
//! use sparkles_client::{Client, Endpoint, QueryOptions, At};
//!
//! # async fn run() -> sparkles_client::Result<()> {
//! let client = Client::builder("http://localhost:3030").build()?;
//! let ds = client.dataset("ds");
//!
//! let receipt = ds.update("INSERT DATA { <urn:a> <urn:p> 1 }").await?;
//! println!("commit {:?}", receipt.commit_seq);
//!
//! let mut solutions = ds.select("SELECT ?s ?o { ?s ?p ?o }").await?;
//! while let Some(s) = solutions.next().await {
//!     let s = s?;
//!     println!("{:?} {:?}", s.get("s"), s.get("o"));
//! }
//!
//! // the same query against the state after the first commit
//! let old = ds
//!     .query_with("SELECT * { ?s ?p ?o }", &QueryOptions::new().at(At::Commit(1)))
//!     .await?;
//!
//! // any SPARQL endpoint
//! let wikidata = Endpoint::new("https://query.wikidata.org/sparql")?;
//! let yes = wikidata.ask("ASK { wd:Q42 ?p ?o }").await?;
//! # Ok(()) }
//! ```
//!
//! # Streaming writes
//!
//! [`Dataset::load_with`] takes a [`Load`] and returns a checked [`Receipt`].
//! [`RdfBody::reader`], [`RdfBody::triple_stream`], [`RdfBody::quad_stream`]
//! and [`PatchBody::reader`] are single-use across clones. Any such input
//! disables retries for the entire request. [`UploadOptions::stage_for_replay`]
//! and [`WriteOptions::stage_for_replay`] opt into temporary storage with a
//! shared byte limit before sending. The normal write retry rules still apply.
//!
//! # Retries
//!
//! The default client returns redirects as HTTP errors. For custom HTTP
//! settings on writes, use [`ClientBuilder::http_client_builder`]. A prebuilt
//! [`ClientBuilder::http_client`] retains its own redirect policy for reads only.
//!
//! The client retries reads on transport failures and on `429`, `502`, `503` and
//! `504`, up to [`RetryPolicy::max_retries`] times. A write, including PUT or
//! DELETE, can retry if the connection was never made. After submission, only
//! a `429` or a `503` with `Retry-After` permits a retry. Both require a complete
//! JSON diagnostic with `writeOutcome: "not-committed"` and `retryable: true`.
//! Cancellation, timeout and unknown or committed outcomes veto replay.
//! [`Dataset::run_stored`] follows the rules of a write, because the name may be that of
//! a stored update. The client reads at most 64 KiB of diagnostics. It waits for
//! `Retry-After`, the reset time of an exhausted `RateLimit` field or exponential
//! backoff with jitter.
//!
//! # Rate limits
//!
//! [`ClientBuilder::rate_limit`] opts into a [`RateLimitPolicy`], which gives `429`
//! replies their own retry count and a cap on the total time one call waits for them. A
//! delay beyond the cap or the deadline returns the error at once. The policy also paces
//! requests: the clones of a client remember the `RateLimit` and `RateLimit-Policy` fields
//! of each route and hold a request until the server would admit it, or fail with
//! [`Error::RateLimited`] when that takes too long. Under the policy a write is repeated
//! after the refusal of Sparkles' own limiter, which answers before it starts a request.
//! Any other `429` to a write, and any to a plain endpoint or [`Client::call_json`], still
//! needs the diagnostic described above.
//!
//! ```no_run
//! use sparkles_client::{Client, RateLimitPolicy};
//! use std::time::Duration;
//!
//! # fn run() -> sparkles_client::Result<()> {
//! let client = Client::builder("http://localhost:3030")
//!     .rate_limit(RateLimitPolicy {
//!         max_wait: Duration::from_secs(20),
//!         ..RateLimitPolicy::default()
//!     })
//!     .build()?;
//! # Ok(()) }
//! ```
//!
//! # Administration
//!
//! [`Dataset`] has typed methods for change feeds, clones, merges, search, reasoning,
//! validation, settings, quotas and compaction, with the models in [`admin_types`].
//! Durable [`jobs`], [`graphrag`], change and merge requests ([`proposals`]) and history
//! [`retention`] have modules with their own models. [`Client::call_json`] reaches the
//! routes without a typed method.
//!
//! [`Dataset::changes`] reads the change feed by page, and [`Dataset::changes_stream`]
//! follows it as commits are made:
//!
//! ```no_run
//! # async fn run(ds: sparkles_client::Dataset) -> sparkles_client::Result<()> {
//! use sparkles_client::{At, ChangesOptions};
//!
//! let mut after = 41;
//! loop {
//!     let options = ChangesOptions::new().after(At::Commit(after));
//!     let mut commits = ds.changes_stream(&options).await?;
//!     while let Some(commit) = commits.next().await {
//!         println!("commit {}", commit?.commit.seq);
//!     }
//!     // the server ends a stream after a few minutes
//!     after = commits.position().unwrap_or(after);
//! }
//! # }
//! ```
//!
//! # Cancellation
//!
//! Dropping a future or a result stream closes the connection, and Sparkles then
//! cancels the query or write. Each options type also takes a deadline and a
//! [`CancellationToken`]. A deadline covers authentication, retries and body
//! consumption. A separate transfer idle timeout limits each wait for more bytes.

#![forbid(unsafe_code)]

mod admin;
mod batch;
mod body;
mod client;
mod cursor;
pub use cursor::{BoundedCursor, CursorError, CursorLimits, CursorStep, Detached};
pub mod credentials;
#[doc(hidden)]
pub use sparkles_tls::{self as tls, ClientTls, fallback_roots};
pub mod catalog;
mod dataset;
mod endpoint;
mod error;
mod feed;
pub mod graphrag;
mod history;
mod input;
pub mod jobs;
mod merge;
pub mod ontology;
mod operations;
mod pace;
mod progress;
pub mod proposals;
pub use progress::{Index, IndexStatus, Observation, WaitOptions, WaitState};
mod reasoning;
mod results;
pub mod retention;
mod retry;
mod routes;
mod search;
mod settings;
mod types;
mod validation;

#[cfg(feature = "blocking")]
pub mod blocking;
#[cfg(feature = "blocking")]
pub use blocking::Client as BlockingClient;

/// Generated request and response models for typed administration calls.
/// Open objects use JSON maps and string enums remain extensible strings.
pub use types::generated as admin_types;

pub use body::{PatchBody, PatchFormat, RdfBody, UploadPart};
pub use client::{CallOptions, Client, ClientBuilder, TokenSource};
pub use dataset::{CommitsOptions, Dataset, Load, UpdateBatch, UploadOptions};
pub use endpoint::{
    AggregateErrors, DescribeOptions, Endpoint, Execution, Explanation, InferenceMode,
    InferenceOverrides, InferenceProfile, QueryLimits, QueryMethod, QueryOptions, ReadOptions,
    UpdateOptions, WriteOptions,
};
pub use error::{Error, Result, StatusCause, StatusError};
pub use feed::{ChangePatches, ChangeStream};
pub use history::{BranchDeleteOptions, DiffOptions, HistoryOptions};
pub use merge::{ChangesOptions, MergePreviewOptions, PickPreviewOptions};
pub use operations::AdminOptions;
pub use pace::RateLimitPolicy;
pub use results::{Quads, QueryResults, ResponseMeta, Solutions, Triples};
pub use retry::{RateLimit, RetryPolicy};
pub use search::TextSearchOptions;
pub use settings::SettingsOptions;
pub use types::{
    At, Commit, CommitList, DatasetInfo, DatasetType, Graph, Principal, Receipt, ServerInfo, Task,
    Whoami,
};
pub use validation::{ShaclReport, ShaclResult, ShexRequest, ValidationOptions};

pub use oxrdf;
pub use oxrdfio::RdfFormat;
pub use reqwest::Method;
pub use sparesults::QuerySolution;
pub use tokio_util::sync::CancellationToken;
