//! `graphql_query`: a read-only GraphQL query against a dataset's GraphQL API (C03). The
//! tool is listed only while a dataset the caller may query through GraphQL has a mapping
//! schema installed. A call runs like `GET /api/v1/datasets/{ds}/graphql` for the caller: with its graph
//! view, the protections of triples, the budgets of MCP calls, and no mutations. Without
//! `query` the tool returns the API schema (SDL) to write queries against. A stored
//! GraphQL query runs the same way through its own tool ([`super::stored`]), whose
//! arguments are the operation's variables.

use super::McpServer;
use super::Outcome;
use super::errors::ToolError;
use super::stored::StoredTool;
use super::tools::{Tools, bounded, dataset_prefixes, parse};
use crate::auth::{Endpoint, Level, Principal};
use crate::state::Dataset;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sparkles::history::At;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GraphqlArgs {
    dataset: Option<String>,
    query: Option<String>,
    variables: Option<Map<String, Value>>,
    operation_name: Option<String>,
    max_bytes: Option<u64>,
    timeout_seconds: Option<f64>,
    reasoning: Option<bool>,
    at_commit: Option<u64>,
    at: Option<Value>,
}

/// The longest GraphQL document, in characters.
const MAX_QUERY_CHARS: usize = 65536;

/// Whether `p` may run GraphQL on `ds` and `ds` has a mapping schema installed.
pub fn graphql_on(p: &Principal, ds: &Dataset) -> bool {
    p.can_at(&ds.name, Endpoint::Graphql, Level::Read)
        && ds.dataset.graphql().compiled().ok().flatten().is_some()
}

/// The arguments of a stored GraphQL query's tool that are not variables. A variable of
/// the same name takes the argument.
const CONTROLS: &[&str] = &["maxBytes", "timeoutSeconds", "reasoning", "atCommit", "at"];

/// Whether `p` may run the stored GraphQL query `stored` of `ds` as a tool: it may use the
/// GraphQL endpoint, the definition fits the installed schema, and a schema that sets
/// `persistedOnly` admits it.
pub(super) fn offers_stored(
    p: &Principal,
    ds: &Dataset,
    stored: &sparkles::stored::Stored,
) -> bool {
    graphql_on(p, ds)
        && ds
            .dataset
            .graphql()
            .compiled()
            .ok()
            .flatten()
            .is_some_and(|c| {
                c.stored_input_schema(&stored.definition).is_ok()
                    && (!c.config.persisted_only
                        || stored.definition.visibility.is_dataset()
                        || p.can(&ds.name, Level::Admin))
            })
}

/// The input schema of a stored GraphQL query's tool: the operation's variables and the
/// read arguments of `graphql_query`.
pub(super) fn stored_input(tool: &StoredTool, max_bytes: usize, timeout: (Value, Value)) -> Value {
    let mut schema = tool
        .dataset
        .dataset
        .graphql()
        .compiled()
        .ok()
        .flatten()
        .and_then(|c| c.stored_input_schema(&tool.stored.definition).ok())
        .unwrap_or_else(|| json!({"type":"object","additionalProperties":false,"properties":{}}));
    let default_bytes = 65536.min(max_bytes);
    if let Some(props) = schema["properties"].as_object_mut() {
        for (k, v) in [
            (
                "maxBytes",
                json!({"type":"integer","minimum":1024,"maximum":max_bytes,"default":default_bytes}),
            ),
            (
                "timeoutSeconds",
                json!({"type":"number","exclusiveMinimum":0,"maximum":timeout.0,"default":timeout.1}),
            ),
            (
                "reasoning",
                json!({"type":"boolean","description":"Include the materialized inferences, when the schema leaves the choice open."}),
            ),
            (
                "atCommit",
                json!({"type":"integer","minimum":0,"description":"Read the snapshot of this commit (the `commit` of an earlier result)."}),
            ),
            ("at", super::schemas::at_sel()),
        ] {
            props.entry(k.to_string()).or_insert(v);
        }
        if !props.contains_key("branch") {
            super::branches::stored_branch_property(props);
        }
    }
    schema
}

/// The variables of a stored GraphQL query as lines of a prompt.
pub(super) fn stored_variables(tool: &StoredTool) -> String {
    let Some(schema) = tool
        .dataset
        .dataset
        .graphql()
        .compiled()
        .ok()
        .flatten()
        .and_then(|c| c.stored_input_schema(&tool.stored.definition).ok())
    else {
        return String::new();
    };
    let required = |name: &str| {
        schema["required"]
            .as_array()
            .is_some_and(|r| r.iter().any(|n| n == name))
    };
    schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, s)| {
            format!(
                "- {name} ({}): {}\n",
                if required(name) {
                    "required"
                } else {
                    "optional"
                },
                s["description"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

impl McpServer {
    /// Whether `p` may run GraphQL on some dataset it sees that has a mapping schema.
    pub fn graphql_available(&self, p: &Principal) -> bool {
        self.visible(p).iter().any(|ds| graphql_on(p, ds))
    }
}

impl Tools<'_> {
    pub(super) fn graphql_query(&self, args: Map<String, Value>) -> Result<Outcome, ToolError> {
        self.run_graphql(parse(args)?, None)
    }

    /// `tool`, which is listed from the catalog of `main`, as the branch of the call defines
    /// it. Each branch has a catalog and a schema of its own, so a definition and its
    /// visibility on `main` say nothing about another branch.
    pub(super) fn on_called_branch(&self, tool: &StoredTool) -> Result<StoredTool, ToolError> {
        let ds = self.dataset(Some(&tool.dataset.name))?;
        if Arc::ptr_eq(&ds, &tool.dataset) {
            return Ok(tool.clone());
        }
        let p = &self.call.principal;
        // the caller's own view of the names, as the listing of the tools has it
        let stored = ds
            .dataset
            .queries()
            .list_own(p.identity())
            .into_iter()
            .find(|(name, s)| *name == tool.query && s.definition.is_graphql() && s.definition.mcp)
            .map(|(_, s)| s)
            .ok_or_else(|| {
                ToolError::new(
                    "unknown-query",
                    404,
                    format!(
                        "branch {} of dataset {} has no stored GraphQL query {}",
                        p.branch.as_deref().unwrap_or(sparkles::branch::MAIN),
                        ds.name,
                        tool.query
                    ),
                )
            })?;
        Ok(StoredTool {
            dataset: ds,
            stored,
            ..tool.clone()
        })
    }

    /// Run the stored GraphQL query of `tool`, as the branch of the call defines it, with
    /// the variables in `args`.
    pub(super) fn stored_graphql(
        &self,
        tool: &StoredTool,
        args: Map<String, Value>,
    ) -> Result<Outcome, ToolError> {
        self.resolved_graphql(&self.on_called_branch(tool)?, args)
    }

    /// Run the definition of `tool` on its own dataset. The name of the branch is not
    /// resolved again, since another branch may have taken it in the meantime.
    pub(super) fn resolved_graphql(
        &self,
        tool: &StoredTool,
        mut args: Map<String, Value>,
    ) -> Result<Outcome, ToolError> {
        let schema = tool
            .dataset
            .dataset
            .graphql()
            .compiled()
            .ok()
            .flatten()
            .and_then(|c| c.stored_input_schema(&tool.stored.definition).ok());
        let is_variable = |k: &str| {
            schema
                .as_ref()
                .is_some_and(|s| s["properties"].get(k).is_some())
        };
        let mut rest = Map::new();
        for k in CONTROLS {
            if !is_variable(k)
                && let Some(v) = args.remove(*k)
            {
                rest.insert(k.to_string(), v);
            }
        }
        rest.insert("dataset".into(), tool.dataset.name.clone().into());
        rest.insert("query".into(), tool.stored.definition.query.clone().into());
        rest.insert("variables".into(), Value::Object(args));
        self.run_graphql(parse(rest)?, Some(tool))
    }

    fn run_graphql(
        &self,
        a: GraphqlArgs,
        stored: Option<&StoredTool>,
    ) -> Result<Outcome, ToolError> {
        let cfg = self.cfg();
        let max_bytes = bounded(
            "maxBytes",
            a.max_bytes,
            65536.min(cfg.max_bytes as u64),
            1024,
            cfg.max_bytes as u64,
        )?;
        let timeout = self.timeout(a.timeout_seconds)?;
        let ds = match stored {
            Some(t) => t.dataset.clone(),
            None => self.dataset(a.dataset.as_deref())?,
        };
        let compiled = ds
            .dataset
            .graphql()
            .compiled()
            .map_err(|e| {
                tracing::error!(target: "sparkles::mcp::graphql", "GraphQL schema of /{}: {e}", ds.name);
                ToolError::internal(&self.call.request_id)
            })?
            .ok_or_else(|| {
                ToolError::new(
                    "graphql-not-installed",
                    404,
                    format!("dataset {} has no GraphQL schema installed", ds.name),
                )
                .hint("use sparql_query, or a dataset that list_datasets marks with graphql=true")
            })?;
        let prefix_map = dataset_prefixes(&ds);
        let ctx = self.ctx(&[], timeout.as_secs_f64());
        let deadline = self.call.arrived + timeout;
        let reasoning = Self::reasoning(&ds, a.reasoning);
        let opts = self
            .dataset_query_options(&ds, Endpoint::Graphql, reasoning, deadline, &prefix_map)
            .map_err(|e| ctx.engine(e))?;
        let Some(query) = a.query else {
            return Ok(Outcome::Text(compiled.api_sdl.clone()));
        };
        if query.trim().is_empty() || query.chars().count() > MAX_QUERY_CHARS {
            return Err(ToolError::bad_argument(format!(
                "query must be a GraphQL document of 1 to {MAX_QUERY_CHARS} characters"
            )));
        }
        let snap = self.snapshot(&ds, a.at_commit, a.at.as_ref(), deadline)?;
        let variables = a.variables.unwrap_or_default();
        let req = match stored {
            Some(t) => compiled
                .stored_request(&t.query, &t.stored.definition, variables)
                .map_err(|e| {
                    let status = if e.code == sparkles_graphql::Code::StoredQueryInvalid {
                        409
                    } else {
                        400
                    };
                    ToolError::new("graphql-error", status, e.message)
                })?,
            None => sparkles_graphql::Request {
                query,
                operation_name: a.operation_name,
                variables,
            },
        };
        let gopts = sparkles_graphql::Options {
            limits: self.server.state.graphql_limits,
            admin: self.call.principal.can(&ds.name, Level::Admin),
            stored: stored.is_some_and(|t| t.stored.definition.visibility.is_dataset()),
            explain: false,
            // as a GET: queries only, a mutation is refused
            get: true,
            at: None,
            max_result_bytes: Some(max_bytes),
            query: opts,
        };
        // the call's state, and the commits that cursors name
        let resolve = |at: Option<&At>| -> sparkles::Result<Arc<sparkles::store::Snapshot>> {
            match at {
                None => Ok(snap.clone()),
                Some(at) => Ok(ds
                    .store
                    .snapshot_at(
                        at,
                        &sparkles::history::HistoryOptions {
                            cancel: Some(self.call.cancel.clone()),
                            deadline: Some(deadline),
                        },
                    )?
                    .0),
            }
        };
        let r = ds
            .dataset
            .graphql()
            .execute_with(&req, &gopts, &resolve)
            .map_err(|e| ctx.engine(e))?;
        use sparkles_graphql::Outcome as O;
        let fail = |code: &'static str, status: u16| {
            let msg = r.body["errors"][0]["message"]
                .as_str()
                .unwrap_or("the GraphQL request failed")
                .to_string();
            ToolError::new(code, status, msg)
        };
        match r.outcome {
            O::Executed => {}
            O::Timeout => {
                return Err(ctx.engine(sparkles::Error::Timeout));
            }
            O::Budget => {
                return Err(fail("budget", 507)
                    .hint("ask for fewer fields or a smaller first:, or raise maxBytes"));
            }
            O::Cancelled => return Err(ctx.engine(sparkles::Error::Cancelled)),
            O::MethodNotAllowed => {
                return Err(fail("graphql-error", 405)
                    .hint("mutations are not available through MCP; graphql_query only reads"));
            }
            _ if r.body["errors"][0]["extensions"]["code"]
                == sparkles_graphql::Code::PersistedQueryRequired.as_str() =>
            {
                return Err(fail("graphql-error", 403).hint(
                    "this dataset runs stored GraphQL queries only; call one of its stored-query tools",
                ));
            }
            O::Internal => return Err(ToolError::internal(&self.call.request_id)),
            _ => {
                return Err(fail("graphql-error", 400).hint(
                    "check the document against the API schema (call graphql_query without query)",
                ));
            }
        }
        let mut out = json!({
            "dataset": ds.name,
            "commit": r.commit.unwrap_or(snap.commit),
        });
        if let Some(o) = r.body.as_object() {
            for (k, v) in o {
                out[k.as_str()] = v.clone();
            }
        }
        Ok(Outcome::Text(out.to_string()))
    }
}
