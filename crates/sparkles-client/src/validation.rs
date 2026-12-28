//! Typed SHACL and ShEx validation and the write-time guard.

use crate::admin_types::{
    CombinedValidationConfig, RdfTerm, ShexReport, ValidationConfig, ValidationConfigRequest,
    ValidationStatus,
};
use crate::client::{CallOptions, Req, call_options};
use crate::endpoint::secs;
use crate::error::{Error, Result};
use crate::operations::json_body;
use crate::{AdminOptions, At, Dataset, Graph, RdfBody, routes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Selectors and controls of a validation.
#[derive(Clone, Debug, Default)]
pub struct ValidationOptions {
    graph: Option<Graph>,
    targets: Vec<String>,
    reasoning: Option<bool>,
    at: Option<At>,
    server_timeout: Option<Duration>,
    call: CallOptions,
}

impl ValidationOptions {
    pub fn new() -> Self {
        Self::default()
    }
    /// The data graph to validate.
    pub fn graph(mut self, graph: impl Into<Graph>) -> Self {
        self.graph = Some(graph.into());
        self
    }
    /// Add a node to validate: an IRI, a prefixed name or a blank node label. SHACL then
    /// checks only these nodes. ShEx names its nodes in the shape map and refuses targets.
    pub fn target(mut self, node: impl Into<String>) -> Self {
        self.targets.push(node.into());
        self
    }
    /// Include or exclude inferences.
    pub fn reasoning(mut self, on: bool) -> Self {
        self.reasoning = Some(on);
        self
    }
    /// Validate a past state.
    pub fn at(mut self, at: impl Into<At>) -> Self {
        self.at = Some(at.into());
        self
    }
    /// The server's time limit for the validation.
    pub fn server_timeout(mut self, limit: Duration) -> Self {
        self.server_timeout = Some(limit);
        self
    }

    fn apply(&self, request: &mut Req) -> Result<()> {
        // A validation reads the data, so the client retries it as a read.
        request.safe = true;
        request.param("format", "json");
        if let Some(graph) = &self.graph {
            request.param(
                "graph",
                match graph {
                    Graph::Default => "default",
                    Graph::Named(name) => name.as_str(),
                    Graph::Union => "union",
                },
            );
        }
        if let Some(on) = self.reasoning {
            request.param("reasoning", on.to_string());
        }
        if let Some(at) = &self.at {
            request.param("at", at.to_string());
        }
        if let Some(limit) = self.server_timeout {
            request.param("timeout", secs(limit)?);
        }
        Ok(())
    }
}
call_options!(ValidationOptions);

/// A SHACL validation report, in the server's compact JSON form.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShaclReport {
    pub conforms: bool,
    pub results: Vec<ShaclResult>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One result of a [`ShaclReport`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShaclResult {
    pub focus_node: RdfTerm,
    /// A predicate, or a term of the type `path` whose value is a SPARQL property path.
    #[serde(default)]
    pub result_path: Option<RdfTerm>,
    #[serde(default)]
    pub value: Option<RdfTerm>,
    pub source_shape: RdfTerm,
    pub source_constraint_component: RdfTerm,
    pub severity: RdfTerm,
    #[serde(default)]
    pub messages: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_constraint: Option<RdfTerm>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<ShaclResult>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A ShEx schema with its shape map.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShexRequest {
    /// The schema text.
    pub schema: String,
    /// `shexc`, `shexj` or `shexr`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_format: Option<String>,
    /// A compact shape map as a string, or a JSON shape map.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub map: Option<Value>,
    /// The definitions of the schema's `EXTERNAL` shapes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub externs: Option<String>,
    /// The bodies of imported schemas, by IRI.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl ShexRequest {
    /// A schema and a compact shape map, such as `<urn:a>@<urn:Shape>`.
    pub fn new(schema: impl Into<String>, map: impl Into<String>) -> Self {
        Self {
            schema: schema.into(),
            map: Some(Value::String(map.into())),
            ..Default::default()
        }
    }
}

impl Dataset {
    fn shacl_request(&self, options: &ValidationOptions) -> Result<Req> {
        let mut request = self.admin(&routes::SHACL, &[], &options.call)?;
        options.apply(&mut request)?;
        for target in &options.targets {
            request.param("target", target.clone());
        }
        Ok(request)
    }

    /// Validate a data graph against the shapes in the body (`POST /api/v1/datasets/{ds}/validation/shacl`). Data that
    /// does not conform is a report and not an error. Shapes in a syntax the endpoint does
    /// not take, such as N3, are refused with [`Error::Config`].
    pub async fn shacl(&self, shapes: RdfBody, options: &ValidationOptions) -> Result<ShaclReport> {
        if !routes::SHACL.body.contains(&shapes.media) {
            return Err(Error::config(format!(
                "SHACL shapes cannot be sent as {}. Use {}",
                shapes.media,
                routes::SHACL.body.join(", ")
            )));
        }
        let mut request = self.shacl_request(options)?;
        request.body(shapes.into());
        self.admin_send(request).await
    }

    /// Validate against shapes the server holds: `guard` for the write-time guard's shapes,
    /// or the IRI of a shapes graph of the dataset.
    pub async fn shacl_stored(
        &self,
        shapes: &str,
        options: &ValidationOptions,
    ) -> Result<ShaclReport> {
        let mut request = self.shacl_request(options)?;
        request.param("shapes", shapes);
        self.admin_send(request).await
    }

    fn shex_request(&self, options: &ValidationOptions) -> Result<Req> {
        if !options.targets.is_empty() {
            return Err(Error::config(
                "ShEx takes its nodes from the shape map and not from targets",
            ));
        }
        let mut request = self.admin(&routes::SHEX, &[], &options.call)?;
        options.apply(&mut request)?;
        Ok(request)
    }

    /// Validate nodes against a ShEx schema (`POST /api/v1/datasets/{ds}/validation/shex`).
    pub async fn shex(
        &self,
        body: &ShexRequest,
        options: &ValidationOptions,
    ) -> Result<ShexReport> {
        let mut request = self.shex_request(options)?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Validate the nodes of a compact shape map against the write-time guard's schema.
    pub async fn shex_guard(&self, map: &str, options: &ValidationOptions) -> Result<ShexReport> {
        let mut request = self.shex_request(options)?;
        request.param("schema", "guard");
        request.param("map", map);
        self.admin_send(request).await
    }

    /// The write-time guard and its recent refusals (`GET /api/v1/datasets/{ds}/settings/validation`).
    pub async fn write_validation(&self, options: &AdminOptions) -> Result<ValidationStatus> {
        self.admin_call(
            &routes::GET_SETTINGS,
            &[("kind", "validation")],
            &options.call,
        )
        .await
    }

    /// Validate every write from now on. [`ValidationConfig`] and
    /// [`CombinedValidationConfig`] both convert into the request.
    pub async fn set_write_validation(
        &self,
        body: &ValidationConfigRequest,
        options: &AdminOptions,
    ) -> Result<ValidationStatus> {
        let mut request = self.admin(
            &routes::PUT_SETTINGS,
            &[("kind", "validation")],
            &options.call,
        )?;
        request.body(json_body(body)?);
        self.admin_send(request).await
    }

    /// Remove the write-time guard.
    pub async fn clear_write_validation(&self, options: &AdminOptions) -> Result<()> {
        self.admin_empty(
            &routes::RESET_SETTINGS,
            &[("kind", "validation")],
            &options.call,
        )
        .await
    }
}

impl From<ValidationConfig> for ValidationConfigRequest {
    fn from(config: ValidationConfig) -> Self {
        Self::Alternative1(config)
    }
}

impl From<CombinedValidationConfig> for ValidationConfigRequest {
    fn from(config: CombinedValidationConfig) -> Self {
        Self::Alternative2(config)
    }
}
