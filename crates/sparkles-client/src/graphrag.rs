//! Typed GraphRAG: the community reports of a dataset, their builds and their reviews.
//!
//! A dataset with named report configurations answers for its default one unless
//! [`GraphragOptions::config`] selects another.

use crate::admin_types::GraphragConfiguration;
use crate::client::{CallOptions, Req, call_options, read_bytes};
use crate::error::Result;
use crate::operations::json_body;
use crate::routes::Op;
use crate::{AdminOptions, Dataset, Task, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The report configuration and the call controls of the GraphRAG operations.
#[derive(Clone, Debug, Default)]
pub struct GraphragOptions {
    config: Option<String>,
    call: CallOptions,
}

impl GraphragOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// A named report configuration, in place of the dataset's default one.
    pub fn config(mut self, name: impl Into<String>) -> Self {
        self.config = Some(name.into());
        self
    }
}
call_options!(GraphragOptions);

/// The state of a dataset's community reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragStatus {
    pub dataset: String,
    pub enabled: bool,
    /// Whether the caller may read the reports graph. Otherwise nothing here is derived
    /// from the reports.
    pub available: bool,
    /// Empty when the configuration is hidden from the caller or does not exist.
    pub reports_graph: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// `manual` or `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
    /// The current reports by status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports: Option<BTreeMap<String, u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub levels: Option<Vec<GraphragLevel>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_build: Option<GraphragBuild>,
    /// The configuration the answer is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfiguration>,
    /// The named configurations whose reports the caller may read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configurations: Option<Vec<GraphragConfiguration>>,
    /// For a dataset admin only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<GraphragBudget>,
    /// Accounting anomalies, for a dataset admin only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anomalies: Option<Vec<Map<String, Value>>>,
    /// The parts that could not be read and are left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The communities of one level.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphragLevel {
    pub level: u64,
    pub communities: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The last build of the reports.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragBuild {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// The communities the run left for a later one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The dataset's model token budget. Every configuration shares the daily cap.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_build: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_day: Option<u64>,
    /// Absent when the token ledger cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_today: Option<u64>,
    /// The named configuration's own cap and use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfigurationBudget>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The daily cap and use of one configuration.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragConfigurationBudget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_day: Option<u64>,
    /// Absent when the token ledger cannot be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_today: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The communities of the reports graph, by level and then by rating.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragCommunities {
    pub available: bool,
    pub communities: Vec<CommunitySummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_graph: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfiguration>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A community in a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunitySummary {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ReportSummary>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A community's report in a list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportSummary {
    pub iri: String,
    /// `unreviewed`, `reviewed`, `rejected`, `stale` or `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A community with its members, children and report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragCommunity {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// At most 500 members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<CommunityMember>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<CommunityChild>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<CommunityReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfiguration>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A node of a community.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommunityMember {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A community of the level below.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommunityChild {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The report of a community with its findings and citations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommunityReport {
    pub iri: String,
    /// `unreviewed`, `reviewed`, `rejected`, `stale` or `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<Vec<ReportFinding>>,
    /// Why the report could not be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_citations: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped_unsupported: Option<u64>,
    /// The report that this one supersedes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<u64>,
    /// The review policy the report was read under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_policy: Option<ReportReviewPolicy>,
    /// The model call that wrote the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<ReportActivity>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One finding of a report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportFinding {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<Vec<String>>,
    /// Facts as N-Triples triple terms, reifiers and findings of child communities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cites: Option<Vec<String>>,
    /// Under a review policy, the accepted claims behind the cited facts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claims: Option<Vec<String>>,
    /// Under a review policy, the current decisions of those claims.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmatched_names: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The review policy of a report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportReviewPolicy {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The model call that wrote a report.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportActivity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The communities that hold the requested nodes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphragMemberships {
    /// False on a branch, and for a caller who may not read the reports graph.
    pub available: bool,
    pub memberships: Vec<CommunityMembership>,
    /// The communities that the memberships name.
    pub communities: Vec<MembershipCommunity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_graph: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfiguration>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One node in one community.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommunityMembership {
    pub node: String,
    pub community: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A community that holds a requested node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MembershipCommunity {
    pub iri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The named configurations after a migration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphragMigration {
    pub dataset: String,
    /// False when the configurations were named already.
    pub migrated: bool,
    pub configurations: Vec<GraphragConfiguration>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A review of a community report. A new title or summary makes a new report with the
/// status `reviewed` that supersedes this one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ReportReview {
    /// The report's IRI.
    pub report: String,
    /// `reviewed` or `rejected`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl ReportReview {
    pub fn new(report: impl Into<String>) -> Self {
        Self {
            report: report.into(),
            status: None,
            title: None,
            summary: None,
        }
    }
}

/// The report after a review.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReportReviewed {
    /// The report's IRI, which is a new one after an edit.
    pub report: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<GraphragConfiguration>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Serialize)]
struct Build {
    confirm: bool,
}

#[derive(Serialize)]
struct Confirm<'a> {
    task: &'a str,
    confirm: bool,
}

#[derive(Serialize)]
struct Nodes<'a> {
    nodes: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    level: Option<u32>,
}

impl Dataset {
    fn graphrag_request(&self, op: &'static Op, options: &GraphragOptions) -> Result<Req> {
        let mut request = self.admin(op, &[], &options.call)?;
        if let Some(config) = &options.config {
            request.param("config", config.clone());
        }
        Ok(request)
    }

    /// The state of the community reports (`GET /api/v1/datasets/{ds}/ai/graphrag`).
    pub async fn graphrag(&self, options: &GraphragOptions) -> Result<GraphragStatus> {
        let request = self.graphrag_request(&routes::GET_GRAPHRAG, options)?;
        self.admin_send(request).await
    }

    /// Start a task that writes a report for every community, which calls models. Without
    /// `confirm` the task records its estimate in `detail` and waits for
    /// [`Self::confirm_graphrag`].
    pub async fn build_graphrag(&self, confirm: bool, options: &GraphragOptions) -> Result<Task> {
        let mut request = self.graphrag_request(&routes::BUILD_GRAPHRAG, options)?;
        request.body(json_body(&Build { confirm })?);
        self.admin_send(request).await
    }

    /// Start a task that rewrites the reports of the communities that changed. `confirm`
    /// is as for [`Self::build_graphrag`].
    pub async fn refresh_graphrag(&self, confirm: bool, options: &GraphragOptions) -> Result<Task> {
        let mut request = self.graphrag_request(&routes::REFRESH_GRAPHRAG, options)?;
        request.body(json_body(&Build { confirm })?);
        self.admin_send(request).await
    }

    /// Start the run of a task that waits with its estimate, or end the task without
    /// calling a model. A selected configuration must be the task's own.
    pub async fn confirm_graphrag(
        &self,
        task: &str,
        confirm: bool,
        options: &GraphragOptions,
    ) -> Result<()> {
        let mut request = self.graphrag_request(&routes::CONFIRM_GRAPHRAG, options)?;
        request.body(json_body(&Confirm { task, confirm })?);
        read_bytes(self.client.send(request).await?).await?;
        Ok(())
    }

    /// Turn the dataset's GraphRAG settings into named configurations, with the present
    /// one as `default`.
    pub async fn migrate_graphrag(&self, options: &AdminOptions) -> Result<GraphragMigration> {
        self.admin_call(&routes::MIGRATE_GRAPHRAG, &[], &options.call)
            .await
    }

    /// The communities with the titles, statuses and ratings of their reports.
    pub async fn graphrag_communities(
        &self,
        options: &GraphragOptions,
    ) -> Result<GraphragCommunities> {
        let request = self.graphrag_request(&routes::LIST_COMMUNITIES, options)?;
        self.admin_send(request).await
    }

    /// One community with its members and its report.
    pub async fn graphrag_community(
        &self,
        iri: &str,
        options: &GraphragOptions,
    ) -> Result<GraphragCommunity> {
        let mut request = self.graphrag_request(&routes::GET_COMMUNITY, options)?;
        request.param("iri", iri);
        self.admin_send(request).await
    }

    /// The communities that hold each node, at one level or at every level. It is a read.
    pub async fn graphrag_memberships(
        &self,
        nodes: &[String],
        level: Option<u32>,
        options: &GraphragOptions,
    ) -> Result<GraphragMemberships> {
        let mut request = self.graphrag_request(&routes::COMMUNITY_MEMBERSHIPS, options)?;
        request.safe = true;
        request.body(json_body(&Nodes { nodes, level })?);
        self.admin_send(request).await
    }

    /// Accept, reject or edit a community report.
    pub async fn review_graphrag_report(
        &self,
        body: &ReportReview,
        options: &GraphragOptions,
    ) -> Result<ReportReviewed> {
        let mut request = self.graphrag_request(&routes::REVIEW_COMMUNITY_REPORT, options)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }
}
