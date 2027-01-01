//! The OpenAPI 3.1 description of the HTTP API (spec X03), served at `/api/v1/openapi.json`
//! and `/api/v1/openapi.yaml` and printed by `sparkles openapi`.
//!
//! The document is built from Rust: `paths` lists the operations of each route template
//! of `auth::ROUTES`, `schemas` the bodies. Each operation's security and
//! `x-sparkles-permission` come from `auth::need`, so they follow the
//! authorization layer. A test compares the paths with the route table, and the
//! document with its checked-in copy, `docs/openapi.json`.

pub(crate) mod builders;
mod paths;
mod schemas;
mod yaml;

use builders::{
    SchemaExt, any_obj, boolean, hdr, headers, int, int_range, int0, int1, json_media, num, props,
    string, string_enum, strings,
};

use http::Method;
use serde_json::{Map, Value as J, json};

const QUERY_REASONING_MODES: &[&str] = &["true", "false", "materialized", "demand", "auto"];
const QUERY_REASONING_DESCRIPTION: &str = "Omission inherits the current dataset policy, including on historical reads. `true` or `materialized` reads materialized inferences. `demand` derives facts from rules. `auto` chooses per pattern between materialization and derivation, independently of profile selection and ontology classification. `false` disables materialized inferences and RDFS on read.";

/// Authorization requirement for an OpenAPI route, decoupled from the server's auth types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteNeed {
    Public,
    Caller,
    Authed,
    Interactive,
    Dataset(&'static str),
    Server(&'static str),
}

/// Static notification-settings schema metadata supplied by the server.
#[derive(Clone, Copy, Debug)]
pub struct NotifySpec {
    pub ntfy_sh: &'static str,
    pub members: &'static [&'static str],
    pub watch_members: &'static [&'static str],
    /// the most channels, recipients of an email channel and tags of an ntfy channel
    pub max_channels: usize,
    pub max_recipients: usize,
    pub max_tags: usize,
}

/// Server-provided metadata needed to build the OpenAPI document.
pub struct DocumentInputs<'a> {
    pub version: &'a str,
    pub setting_kinds: &'a [&'static str],
    pub notify: NotifySpec,
    pub max_handoff_recipients: usize,
    pub principal_id_pattern: &'static str,
    pub default_server_admin: &'static str,
    pub need_of: fn(&str, &Method) -> Option<RouteNeed>,
}

/// Where `externalDocs` point: the API reference in the repository.
pub const DOCS: &str = "https://github.com/kclejeune/sparkles/blob/main/docs/API.md";

/// Typed evidence payloads shared with MCP, without building the full API document.
pub fn evidence_schemas() -> Map<String, J> {
    schemas::evidence_schemas()
}

pub(crate) fn api_doc(anchor: &str) -> String {
    format!("{DOCS}#{anchor}")
}

pub fn sref(name: &str) -> J {
    json!({ "$ref": format!("#/components/schemas/{name}") })
}

fn param_ref(name: &str) -> J {
    json!({ "$ref": format!("#/components/parameters/{name}") })
}

fn response_ref(name: &str) -> J {
    json!({ "$ref": format!("#/components/responses/{name}") })
}

/// The OpenAPI path of a route template: `{*graph}` becomes `{graph}`.
pub fn openapi_path(route: &str) -> String {
    route.replace("{*", "{")
}

// ------------------------------------------------------------------ operations ----

/// One operation, built by [`op`] and its methods, and added to the document by
/// [`Paths::add`].
pub(crate) struct Op {
    route: &'static str,
    method: Method,
    obj: Map<String, J>,
    params: Vec<J>,
    responses: Map<String, J>,
}

/// An operation on `route` (a template of `auth::ROUTES`), with its id, tag and summary.
pub(crate) fn op(method: Method, route: &'static str, id: &str, tag: &str, summary: &str) -> Op {
    let mut obj = Map::new();
    obj.insert("operationId".into(), id.into());
    obj.insert("tags".into(), json!([tag]));
    obj.insert("summary".into(), summary.into());
    Op {
        route,
        method,
        obj,
        params: Vec::new(),
        responses: Map::new(),
    }
}

impl Op {
    /// The operation's description (CommonMark).
    pub fn doc(mut self, text: &str) -> Self {
        self.obj.insert("description".into(), text.into());
        self
    }

    /// A link to a section of `docs/API.md`.
    pub fn see(mut self, anchor: &str) -> Self {
        self.obj
            .insert("externalDocs".into(), json!({ "url": api_doc(anchor) }));
        self
    }

    /// A reusable parameter of `components.parameters`.
    pub fn param(mut self, name: &str) -> Self {
        self.params.push(param_ref(name));
        self
    }

    /// Several reusable parameters.
    pub fn params(mut self, names: &[&str]) -> Self {
        for n in names {
            self.params.push(param_ref(n));
        }
        self
    }

    /// An optional query parameter.
    pub fn query(mut self, name: &str, schema: J, description: &str) -> Self {
        self.params.push(json!({
            "name": name, "in": "query", "schema": schema, "description": description,
        }));
        self
    }

    /// An optional query parameter in place of an earlier one of the same name, for an
    /// operation that takes more values than the parameters it shares with others.
    pub fn requery(mut self, name: &str, schema: J, description: &str) -> Self {
        self.params
            .retain(|p| !(p["in"] == "query" && p["name"] == name));
        self.query(name, schema, description)
    }

    /// A required query parameter.
    pub fn query_req(mut self, name: &str, schema: J, description: &str) -> Self {
        self.params.push(json!({
            "name": name, "in": "query", "required": true, "schema": schema,
            "description": description,
        }));
        self
    }

    /// A request header.
    pub fn header(mut self, name: &str, schema: J, description: &str) -> Self {
        self.params.push(json!({
            "name": name, "in": "header", "schema": schema, "description": description,
        }));
        self
    }

    /// A required request header.
    pub fn header_req(mut self, name: &str, schema: J, description: &str) -> Self {
        self.params.push(json!({
            "name": name, "in": "header", "required": true, "schema": schema,
            "description": description,
        }));
        self
    }

    /// Apply a transform closure to this operation.
    pub fn pipe(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }

    /// An optional string query parameter.
    pub fn q_str(self, name: &str, description: &str) -> Self {
        self.query(name, string(), description)
    }

    /// A required string query parameter.
    pub fn q_req_str(self, name: &str, description: &str) -> Self {
        self.query_req(name, string(), description)
    }

    /// An optional integer query parameter.
    pub fn q_int(self, name: &str, description: &str) -> Self {
        self.query(name, int(), description)
    }

    /// An optional boolean query parameter.
    pub fn q_bool(self, name: &str, description: &str) -> Self {
        self.query(name, boolean(), description)
    }

    /// An optional string-enum query parameter.
    pub fn q_enum(self, name: &str, values: &[&str], description: &str) -> Self {
        self.query(name, string_enum(values), description)
    }

    /// An optional string header parameter.
    pub fn hdr_str(self, name: &str, description: &str) -> Self {
        self.header(name, string(), description)
    }

    /// The request body: `content` maps media types to media type objects.
    pub fn body(mut self, required: bool, description: &str, content: J) -> Self {
        self.obj.insert(
            "requestBody".into(),
            json!({ "required": required, "description": description, "content": content }),
        );
        self
    }

    /// A JSON request body of a named schema.
    pub fn json_body(self, required: bool, schema: &str) -> Self {
        self.body(required, "", json_media(sref(schema)))
    }

    /// A required JSON request body of a named schema.
    pub fn json_req(self, schema: &str) -> Self {
        self.json_body(true, schema)
    }

    /// An optional JSON request body of a named schema.
    pub fn json_opt(self, schema: &str) -> Self {
        self.json_body(false, schema)
    }

    /// A JSON request body of a named schema with a description.
    pub fn json_body_desc(self, required: bool, description: &str, schema: &str) -> Self {
        self.body(required, description, json_media(sref(schema)))
    }

    /// A JSON request body with an inline schema.
    pub fn json_inline_body(self, required: bool, description: &str, schema: J) -> Self {
        self.body(required, description, json_media(schema))
    }

    /// A response with `content` (media types to media type objects), or none.
    pub fn resp(mut self, status: &str, description: &str, content: Option<J>) -> Self {
        let mut r = json!({ "description": description });
        if let Some(c) = content {
            r["content"] = c;
        }
        self.responses.insert(status.into(), r);
        self
    }

    /// A response with `headers` too.
    pub fn resp_h(
        mut self,
        status: &str,
        description: &str,
        content: Option<J>,
        headers: J,
    ) -> Self {
        self = self.resp(status, description, content);
        self.responses.get_mut(status).unwrap()["headers"] = headers;
        self
    }

    /// A shared response of `components.responses`.
    pub fn resp_ref(mut self, status: &str, name: &str) -> Self {
        self.responses.insert(status.into(), response_ref(name));
        self
    }

    /// A shared request body of `components.requestBodies`.
    pub fn body_ref(mut self, name: &str) -> Self {
        self.obj.insert(
            "requestBody".into(),
            json!({ "$ref": format!("#/components/requestBodies/{name}") }),
        );
        self
    }

    /// A JSON response of a named schema.
    pub fn json(self, status: &str, description: &str, schema: &str) -> Self {
        self.resp(status, description, Some(json_media(sref(schema))))
    }

    /// A `200` JSON response of a named schema.
    pub fn ok(self, description: &str, schema: &str) -> Self {
        self.json("200", description, schema)
    }

    /// A `201` JSON response of a named schema.
    pub fn created(self, description: &str, schema: &str) -> Self {
        self.json("201", description, schema)
    }

    /// A `202` JSON response of a named schema.
    pub fn accepted(self, description: &str, schema: &str) -> Self {
        self.json("202", description, schema)
    }

    /// A JSON response of a named schema with headers.
    pub fn json_h(self, status: &str, description: &str, schema: &str, headers: J) -> Self {
        self.resp_h(status, description, Some(json_media(sref(schema))), headers)
    }

    /// A JSON response of an inline schema.
    pub fn json_inline(self, status: &str, description: &str, schema: J) -> Self {
        self.resp(status, description, Some(json_media(schema)))
    }

    /// A `200` JSON response of an inline schema.
    pub fn ok_inline(self, description: &str, schema: J) -> Self {
        self.json_inline("200", description, schema)
    }

    /// A `200` JSON response of a free-form `{ "type": "object" }` schema.
    pub fn ok_obj(self, description: &str) -> Self {
        self.json_inline("200", description, any_obj())
    }

    /// A JSON response of an inline schema with headers.
    pub fn json_inline_h(self, status: &str, description: &str, schema: J, headers: J) -> Self {
        self.resp_h(status, description, Some(json_media(schema)), headers)
    }

    /// `202` with the `Task` that does the work.
    pub fn task(self) -> Self {
        self.resp_ref("202", "TaskStarted")
    }

    /// `204` with no body.
    pub fn no_content(self, description: &str) -> Self {
        self.resp("204", description, None)
    }

    /// The named error responses of `components.responses` for these statuses.
    pub fn errors(mut self, statuses: &[u16]) -> Self {
        for s in statuses {
            self.responses
                .insert(s.to_string(), response_ref(error_response(*s)));
        }
        self
    }

    /// A vendor extension (`x-…`).
    pub fn ext(mut self, key: &str, value: J) -> Self {
        self.obj.insert(key.into(), value);
        self
    }

    /// The named schemas of a response whose body depends on query parameters, as
    /// `x-sparkles-variants` of the response. A released response schema cannot gain
    /// a union member or lose a required one, so it cannot state these exactly.
    pub fn variants(mut self, status: &str, variants: &[(&[(&str, &str)], &str)]) -> Self {
        self.responses.get_mut(status).unwrap()["x-sparkles-variants"] = variants
            .iter()
            .map(|(parameters, schema)| {
                let parameters: Map<String, J> = parameters
                    .iter()
                    .map(|(name, value)| ((*name).into(), (*value).into()))
                    .collect();
                json!({
                    "parameters": parameters,
                    "schema": format!("#/components/schemas/{schema}"),
                })
            })
            .collect();
        self
    }

    /// Pagination of the listing, as `x-sparkles-pagination`.
    pub fn paginated(self, style: &str, request: &[&str], next: &str) -> Self {
        self.ext(
            "x-sparkles-pagination",
            json!({ "style": style, "parameters": request, "next": next }),
        )
    }
}

/// The name in `components.responses` of the error response for `status`.
fn error_response(status: u16) -> &'static str {
    match status {
        400 => "BadRequest",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "NotFound",
        405 => "MethodNotAllowed",
        408 => "Timeout",
        409 => "Conflict",
        410 => "Gone",
        412 => "PreconditionFailed",
        413 => "PayloadTooLarge",
        415 => "UnsupportedMediaType",
        422 => "Unprocessable",
        428 => "PreconditionRequired",
        429 => "TooManyRequests",
        501 => "NotImplemented",
        502 => "BadGateway",
        503 => "Unavailable",
        504 => "GatewayTimeout",
        507 => "InsufficientStorage",
        _ => panic!("no error response for {status}"),
    }
}

// --------------------------------------------------------------------- security ----

/// `x-sparkles-permission` for a need.
fn permission(route: &str, need: Option<RouteNeed>, default_server_admin: &'static str) -> String {
    if route == "/{ds}" || route == "/$/algo/{ds}/run" {
        return "read or write, by operation".into();
    }
    match need {
        Some(RouteNeed::Public) => "public".into(),
        Some(RouteNeed::Caller) => "any caller".into(),
        Some(RouteNeed::Authed) => "signed in".into(),
        Some(RouteNeed::Interactive) => "web session".into(),
        Some(RouteNeed::Dataset(l)) => l.into(),
        Some(RouteNeed::Server(p)) => p.into(),
        None => default_server_admin.into(),
    }
}

/// The security requirements of an operation with this need.
pub fn security(need: Option<RouteNeed>, method: &Method) -> J {
    let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    let session = if unsafe_method {
        json!({ "sessionCookie": [], "csrfToken": [] })
    } else {
        json!({ "sessionCookie": [] })
    };
    let all = [
        json!({ "basicAuth": [] }),
        json!({ "apiToken": [] }),
        json!({ "oidcAccessToken": [] }),
        session.clone(),
        json!({ "cloudflareAccess": [] }),
    ];
    match need {
        Some(RouteNeed::Public | RouteNeed::Caller) => {
            let mut v = vec![json!({})];
            v.extend(all);
            J::Array(v)
        }
        Some(RouteNeed::Interactive) => json!([session, { "cloudflareAccess": [] }]),
        _ => J::Array(all.to_vec()),
    }
}

/// The document's `security`: every scheme, for an operation that needs a permission
/// and is safe (GET, HEAD).
fn default_security() -> J {
    security(Some(RouteNeed::Authed), &Method::GET)
}

// ------------------------------------------------------------------------ paths ----

/// The operations, keyed by OpenAPI path and lowercase method.
pub(crate) struct Paths {
    entries: Map<String, J>,
    need_of: fn(&str, &Method) -> Option<RouteNeed>,
    default_server_admin: &'static str,
}

impl Paths {
    fn new(
        need_of: fn(&str, &Method) -> Option<RouteNeed>,
        default_server_admin: &'static str,
    ) -> Self {
        Self {
            entries: Map::new(),
            need_of,
            default_server_admin,
        }
    }

    pub fn add(&mut self, o: Op) {
        let Op {
            route,
            method,
            mut obj,
            mut params,
            mut responses,
        } = o;
        if route
            .split('/')
            .any(|part| matches!(part, "change-requests" | "merge-requests"))
        {
            obj.insert("x-sparkles-experimental".into(), true.into());
        }
        let need = (self.need_of)(route, &method);
        // the path's parameters come first, in template order
        let mut path_params: Vec<J> = route
            .split('{')
            .skip(1)
            .map(|s| param_ref(s.split('}').next().unwrap().trim_start_matches('*')))
            .collect();
        path_params.append(&mut params);
        // a parameter added twice (by two helpers) is listed once
        let mut seen = Vec::new();
        path_params.retain(|p| {
            let dup = seen.contains(p);
            seen.push(p.clone());
            !dup
        });
        if !path_params.is_empty() {
            obj.insert("parameters".into(), J::Array(path_params));
        }
        let mut add = |status: u16| {
            responses
                .entry(status.to_string())
                .or_insert_with(|| response_ref(error_response(status)));
        };
        if !matches!(need, Some(RouteNeed::Public)) {
            add(401);
            add(403);
        }
        if matches!(need, Some(RouteNeed::Dataset(_))) || route.contains("{ds}") {
            add(404);
        }
        responses.insert("default".into(), response_ref("Error"));
        obj.insert("responses".into(), J::Object(responses));
        // the document's `security` applies unless the operation's differs
        let sec = security(need, &method);
        if sec != default_security() {
            obj.insert("security".into(), sec);
        }
        obj.insert(
            "x-sparkles-permission".into(),
            permission(route, need, self.default_server_admin).into(),
        );
        let path = self
            .entries
            .entry(openapi_path(route))
            .or_insert_with(|| json!({}));
        let m = method.as_str().to_ascii_lowercase();
        assert!(
            path.get(&m).is_none(),
            "{route} {method} is described twice"
        );
        path[m] = J::Object(obj);
    }
}

// --------------------------------------------------------------------- document ----

fn error_responses() -> Map<String, J> {
    let err = |d: &str| {
        props! {
            "description": d.into(),
            "content": json_media(sref("Error")),
        }
    };
    let retry = headers! {
        "Retry-After": hdr("Seconds to wait before trying again.", int()),
    };
    let mut m = Map::new();
    for (name, desc) in [
        (
            "BadRequest",
            "A parse error, a bad parameter or a malformed body.",
        ),
        (
            "Forbidden",
            "The caller lacks the permission, a cross-origin request was refused, or the CSRF token is missing.",
        ),
        (
            "NotFound",
            "An unknown dataset or resource. A dataset the caller may not read answers the same way.",
        ),
        (
            "BadGateway",
            "A server the request contacts on the caller's behalf failed or was refused, such as a notification channel.",
        ),
        (
            "GatewayTimeout",
            "The request's outbound time budget ran out while it was contacting another server on the caller's behalf (`outbound-time-budget`).",
        ),
        (
            "MethodNotAllowed",
            "The method is not allowed here, such as an update sent with GET.",
        ),
        (
            "Timeout",
            "The request ran out of time. `timeoutSeconds` names the timeout that applied.",
        ),
        ("Conflict", "The request conflicts with the current state."),
        (
            "Gone",
            "The commit or state is no longer kept (`history-gone`). An unresolved pruned time omits `commit` and includes its canonical `at` selector.",
        ),
        (
            "PreconditionFailed",
            "`If-Match` or `If-None-Match` failed (`code: precondition-failed`).",
        ),
        (
            "PreconditionRequired",
            "The change must name the revision it starts from in `If-Match` (`code: precondition-required`).",
        ),
        ("PayloadTooLarge", "The body is over its ceiling."),
        (
            "UnsupportedMediaType",
            "An unsupported `Content-Type` or `Content-Encoding`.",
        ),
        (
            "Unprocessable",
            "The write-time validation guard rejected the write, or the formatter refused its output.",
        ),
        ("NotImplemented", "The build lacks the feature."),
        ("Error", "An error. Every error has this body."),
    ] {
        m.insert(name.into(), err(desc));
    }
    m.insert("Unauthorized".into(), err("Missing or invalid credentials.").extra(
        "headers",
        headers! {
            "WWW-Authenticate" => "The challenge: `Bearer realm=\"sparkles\"`, and `Basic` for browsers or when users are configured.",
        },
    ));
    m.insert(
        "TooManyRequests".into(),
        err("Over a rate limit.").extra("headers", retry.clone()),
    );
    m.insert(
        "Unavailable".into(),
        err("Cancelled, over a concurrency limit, offline, being restored, the identity provider is unreachable, or authentication kept overlapping an authority change (`authority-changed`), which is safe to retry and is not a failed credential.")
            .extra("headers", retry),
    );
    m.insert("InsufficientStorage".into(), props! {
        "description": "Over a budget (`budget`), a storage quota or the free-disk reserve.".into(),
        "content": json_media(sref("BudgetError")),
    });
    m
}

fn parameters(setting_kinds: &[&str]) -> Map<String, J> {
    let param = |loc: &str, name: &str, required: bool, schema: J, d: &str| {
        let mut p = props! {
            "name": name.into(),
            "in": loc.into(),
            "schema": schema,
            "description": d.into(),
        };
        if required {
            p = p.extra("required", true);
        }
        p
    };
    let mut m = Map::new();
    for (name, schema, desc) in [
        (
            "ds",
            string().pattern("^[A-Za-z0-9_.-]+$"),
            "The dataset name.",
        ),
        (
            "name",
            string(),
            "The name of the stored query, snapshot, vector index, branch, ingest profile or model secret.",
        ),
        (
            "kind",
            string_enum(setting_kinds),
            "The dataset or server-wide settings kind.",
        ),
        (
            "id",
            string(),
            "The id of the task, token, lock or catalog resource.",
        ),
        ("channel", string(), "The name of a notification channel."),
        ("task", string(), "The id of the ingestion task."),
        ("version", string(), "A version of the resource."),
        ("commit", int0(), "The commit sequence of the source load."),
        ("prefix", string(), "A hosted vocabulary namespace prefix."),
        (
            "local",
            string(),
            "The local path appended to the hosted namespace IRI.",
        ),
        (
            "iri",
            string(),
            "The absolute term IRI, percent-encoded twice.",
        ),
        (
            "relation",
            string_enum(&["parents", "children", "ancestors", "descendants"]),
            "The asserted hierarchy traversal.",
        ),
        ("repo", string(), "The backup repository."),
        ("remote", string(), "The configured git sync remote name."),
        ("backup", string(), "The backup's id."),
        ("policy", string(), "The backup policy."),
        (
            "reference",
            string(),
            "A commit: `42`, `commit:42` or `head`.",
        ),
        (
            "user_code",
            string(),
            "The user code of a device login, such as `WDJB-MJHT`.",
        ),
        (
            "graph",
            string(),
            "The rest of the path, which may hold slashes. The graph is the one whose IRI is the request URL without its query.",
        ),
        (
            "path",
            string(),
            "The relative file path inside a replication capture, which may contain slashes.",
        ),
    ] {
        m.insert(name.into(), param("path", name, true, schema, desc));
    }
    for (key, name, schema, desc) in [
        (
            "minCommit",
            "minCommit",
            int0(),
            "Minimum commit sequence a dataset read must observe (read-your-writes).",
        ),
        (
            "minCommitWait",
            "minCommitWait",
            int_range(0, 60),
            "Maximum seconds to wait for `minCommit` before returning 503.",
        ),
        (
            "at",
            "at",
            string(),
            "The state to read: `head`, `42`, `commit:42`, `time:<RFC 3339>` or `snapshot:NAME`.",
        ),
        (
            "branch",
            "branch",
            string(),
            "The branch to work on (default `main`). The path form `/{ds}@{branch}/…` chooses one too; the two must agree.",
        ),
        (
            "timeout",
            "timeout",
            num(),
            "Seconds. Capped at the server's `--max-timeout`.",
        ),
        (
            "format",
            "format",
            string(),
            "The response format, in place of `Accept`. Fuseki's `output` and `results` are the same parameter.",
        ),
        (
            "reasoning",
            "reasoning",
            boolean(),
            "Include materialized inferences. The default is true when the dataset has any. False also turns RDFS on read off.",
        ),
        (
            "queryReasoning",
            "reasoning",
            string_enum(QUERY_REASONING_MODES),
            QUERY_REASONING_DESCRIPTION,
        ),
        // Explain and stored queries originally advertised a boolean. Keep
        // accepting both boolean values alongside the named query modes.
        (
            "queryReasoningCompat",
            "reasoning",
            builders::one_of([boolean(), string_enum(QUERY_REASONING_MODES)]),
            QUERY_REASONING_DESCRIPTION,
        ),
        (
            "reasoningProfile",
            "reasoningProfile",
            string_enum(&["auto", "rdfs", "rdfs-simple", "owl-rl", "owl-ql"]),
            "The rule profile for demand or auto reasoning. Omission inherits the dataset setting, then the last materialization. The profile `auto` selects rules from the visible schema.",
        ),
        (
            "maxDerived",
            "maxDerived",
            int1(),
            "A positive fact limit for demand or auto reasoning, capped at the server's `--reason-max-derived`. Omission inherits the configured budget.",
        ),
        (
            "graphSel",
            "graph",
            string(),
            "`default`, `union` or a graph IRI. `urn:x-arq:DefaultGraph` and `urn:x-arq:UnionGraph` work too.",
        ),
        ("limit", "limit", int1(), "The page size."),
        (
            "cursor",
            "cursor",
            string(),
            "The `next` of the previous page. Send the same selection with it.",
        ),
        (
            "dryRun",
            "dryRun",
            boolean(),
            "Run the write as a preview and roll it back. `dryRun` with no value means true.",
        ),
        (
            "changes",
            "changes",
            int_range(0, 10000),
            "With `dryRun`: list up to this many changed quads.",
        ),
        (
            "receipt",
            "receipt",
            boolean(),
            "A write adds its commit receipt to the body. A SPARQL query or a Graph Store read adds a `ReadReceiptV1`, which names the commit, the evidence, the reasoning in effect and whether the answer is whole. The Sparkles JSON format carries it as `meta.readReceipt`, and every other format as the `Sparkles-Read-Receipt` header.",
        ),
        (
            "validate",
            "validate",
            boolean(),
            "`false` skips write-time validation when the server allows it (`--allow-unvalidated-writes`).",
        ),
        (
            "defaultGraphUri",
            "default-graph-uri",
            strings(),
            "The graphs of the default graph (SPARQL Protocol).",
        ),
        (
            "namedGraphUri",
            "named-graph-uri",
            strings(),
            "The named graphs (SPARQL Protocol).",
        ),
        (
            "execution",
            "execution",
            string_enum(&["auto", "streaming"]).default_val("auto"),
            "Query execution mode. Both `auto` (the default) and `streaming` execute through the cursor executor with bounded batches and visible, budgeted materialization barriers, including queries with initial bindings; ASK stops after a qualifying solution. `auto` buffers small responses up to the response threshold before committing HTTP headers so pre-commit errors return an error status, and switches to streaming once the answer grows past that threshold. `streaming` commits headers and begins streaming immediately. A streamed answer's query deadline counts computation and excludes waiting for its reader. Finite HTTP bodies separately enforce `--stream-idle-timeout`, defaulting to 60 seconds while application output or its final end is ready but unread, plus an optional absolute `--stream-transfer-timeout`. These limits observe downstream application progress rather than remote socket receipt. A failure after the response has started aborts the body, so only a transfer that completes is a complete answer.",
        ),
        (
            "profile",
            "profile",
            string_enum(&["io"]),
            "`io` adds an `io` object to the metadata of the `application/x-sparkles+json` result, with what the query read from the index and vocabulary files and the time spent doing so. The counters are process-wide, so concurrent queries add to them. Overlapping profiles share at most 65,536 first-admitted pages; pagesTruncated reports cap omissions, not completeness. Page counts describe the retained sample, and broughtIn is its diagnostic nonnegative resident-count delta rather than physical I/O. Numeric mapped loads are observed independently of advice, including hints-off and previously hinted reads. The counters cover the whole process, so the parameter needs the `metrics` permission and answers `403` without it. Any other value answers `400`.",
        ),
        (
            "send",
            "send",
            int(),
            "The most rows serialized. For graph answers only Sparkles JSON honors this limit. Eager metadata reports the full total. Streaming reports a null total if it stops before exhaustion.",
        ),
        (
            "nocache",
            "nocache",
            boolean(),
            "Bypass the query result cache.",
        ),
        (
            "memoryMb",
            "memory-mb",
            int1(),
            "A lower memory budget, in MiB.",
        ),
        (
            "spillMb",
            "spill-mb",
            int1(),
            "A lower budget of the disk this query's spill files may reserve, in MiB.",
        ),
        (
            "maxRows",
            "max-rows",
            int1(),
            "A lower budget of intermediate rows.",
        ),
        (
            "maxRowsProduced",
            "max-rows-produced",
            int1(),
            "A budget of the rows all operators produce.",
        ),
        (
            "maxResultMb",
            "max-result-mb",
            int1(),
            "A lower budget of the serialized result, in MiB.",
        ),
        (
            "aggregateErrors",
            "aggregate-errors",
            string_enum(&["jena", "sparkles", "spec"]),
            "How the MIN, MAX, AVG and GROUP_CONCAT of this query, or of this update's WHERE clauses, treat errors, over the dataset's setting.",
        ),
        (
            "describe",
            "describe",
            string(),
            "The DESCRIBE mode of this query, over the dataset's setting.",
        ),
        (
            "describeLabels",
            "describe-labels",
            boolean(),
            "Add the labels of the IRIs a DESCRIBE result links to.",
        ),
        (
            "describeReifiers",
            "describe-reifiers",
            boolean(),
            "Include the reifiers of described triples.",
        ),
        (
            "describeMaxTriples",
            "describe-max-triples",
            int1(),
            "A lower limit on the triples of a DESCRIBE result.",
        ),
        (
            "describeMaxDepth",
            "describe-max-depth",
            int1(),
            "A lower limit on the levels a DESCRIBE follows.",
        ),
        (
            "jsonld",
            "jsonld",
            string_enum(&["expand", "compact", "flatten", "frame"]),
            "The form of a JSON-LD response, which this parameter also selects as the syntax. The `profile` parameter of `application/ld+json` in `Accept` names a form too.",
        ),
        (
            "jsonldContext",
            "jsonld-context",
            string(),
            "The context of `jsonld=compact` or `jsonld=flatten`: JSON, or the IRI of a document registered with `serve --jsonld-context`.",
        ),
        (
            "jsonldFrame",
            "jsonld-frame",
            string(),
            "The frame of `jsonld=frame`: JSON, or the IRI of a document registered with `serve --jsonld-context`.",
        ),
        (
            "gspDefault",
            "default",
            boolean(),
            "Name the default graph (`?default`, no value needed).",
        ),
        (
            "gspGraph",
            "graph",
            string(),
            "The graph IRI. `default` and `union` name the default graph and the union of the named graphs.",
        ),
    ] {
        m.insert(key.into(), param("query", name, false, schema, desc));
    }
    for (key, name, schema, desc) in [
        (
            "sparklesMinCommit",
            "Sparkles-Min-Commit",
            int0(),
            "Header form of `minCommit`: minimum commit sequence a read must observe.",
        ),
        (
            "sparklesMinCommitWait",
            "Sparkles-Min-Commit-Wait",
            int_range(0, 60),
            "Header form of `minCommitWait`: maximum seconds to wait for `Sparkles-Min-Commit`.",
        ),
        (
            "sparklesDatasetId",
            "Sparkles-Dataset-Id",
            string(),
            "Expected dataset UUID (checked against current identity and lineage on `minCommit` or replication polls).",
        ),
        (
            "licensePolicy",
            "Sparkles-License-Policy",
            string_enum(&["enforce"]),
            "Request enforcement on a Graph Store read. The header cannot relax the server's policy.",
        ),
        (
            "ifMatch",
            "If-Match",
            string(),
            "Entity tags. A write needs a tag that names the current head.",
        ),
        (
            "ifNoneMatch",
            "If-None-Match",
            string(),
            "Entity tags, or `*`.",
        ),
        (
            "commitMessage",
            "Sparkles-Commit-Message",
            string(),
            "The commit message of the write, at most 1024 bytes of UTF-8. RFC 8187 extended values are accepted.",
        ),
        (
            "dryRunHeader",
            "Sparkles-Dry-Run",
            boolean(),
            "`true` runs the write as a preview.",
        ),
        (
            "acceptDatetime",
            "Accept-Datetime",
            string(),
            "An HTTP date. Read the last commit at or before it (RFC 7089).",
        ),
    ] {
        m.insert(key.into(), param("header", name, false, schema, desc));
    }
    m
}

fn security_schemes() -> J {
    json!({
        "basicAuth": {
            "type": "http", "scheme": "basic",
            "description": "A configured user and password. An API token is accepted as the password, with any user name.",
        },
        "apiToken": {
            "type": "http", "scheme": "bearer", "bearerFormat": "spk_…",
            "description": "An API token minted at `/api/v1/auth/tokens`, or a static token of the configuration.",
        },
        "oidcAccessToken": {
            "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
            "description": "An access token of the OIDC provider, accepted when `oidc.api_audience` is set.",
        },
        "sessionCookie": {
            "type": "apiKey", "in": "cookie", "name": "sparkles_session",
            "description": "The web UI's session, set by `/api/v1/auth/login` or the OIDC callback. Over https the cookie is `__Host-sparkles_session`.",
        },
        "csrfToken": {
            "type": "apiKey", "in": "header", "name": "X-Sparkles-CSRF",
            "description": "The `csrfToken` of `/api/v1/auth/me`. Session, proxy and certificate principals send it on unsafe requests.",
        },
        "cloudflareAccess": {
            "type": "apiKey", "in": "header", "name": "Cf-Access-Jwt-Assertion",
            "description": "The assertion Cloudflare Access adds to the requests it lets through, with `[cloudflare_access]` configured.",
        },
    })
}

const INFO: &str = "\
The HTTP API of Sparkles, a SPARQL server compatible with Apache Jena Fuseki. \
`docs/API.md` is the reference, and each operation links to its section.

**Authentication.** Without `sparkles serve --auth-config` the server needs no \
credentials, and every caller may do everything. With it, each operation lists the \
schemes it accepts, and `x-sparkles-permission` names the permission it needs: `public`, \
`any caller`, `signed in`, `web session`, a dataset level (`read`, `write`, `admin`) or a \
server permission (`metrics`, `federate`, `dashboard:write`, `server-admin`). A caller without a level on a \
dataset gets `404`, as for a missing dataset. Session, proxy and certificate principals send \
`X-Sparkles-CSRF` on unsafe requests. Trusted proxy headers are honored only from \
configured proxies and are not listed as schemes.

**Errors.** Every non-2xx response has the `Error` body, with the `requestId` of the \
response's `X-Request-Id`. A budget error (`507`) adds `budget`, `limit` and `requested`.

**Pagination.** Listings that page say so in `x-sparkles-pagination`. Schema listings \
take `limit` and an opaque `cursor` and answer `{items, total, next}`. Commit listings \
take `limit` with `before` or `after`. Backup listings take `limit` and `before`. A null \
`next` ends the listing.

**Variants.** A response whose body depends on query parameters lists the schema of each \
selection in `x-sparkles-variants`. The first entry whose `parameters` the request matches \
describes the body, and `*` stands for any value. Without a match the response schema does.

**Conditional requests.** Graph Store reads carry a weak `ETag` naming the commit read. \
`If-Match` and `If-None-Match` make writes conditional, and a failed condition answers \
`412`. Responses of queries and writes carry `Sparkles-Commit` and `Sparkles-Dataset-Id`.

**Coverage.** Every route of the server is described with its methods, parameters and \
media types. Every named schema is described member by member. Members the reference \
calls free-form, such as SHACL results and GeoJSON geometries, are open objects inside \
them, and a few answers, such as class profiles and MCP messages, are plain objects.";

fn tags() -> J {
    const TAGS: &[(&str, &str, &str)] = &[
        (
            "Server",
            "Liveness, readiness, metrics and server information.",
            "server",
        ),
        (
            "Datasets",
            "Creating, listing, cloning and administering datasets.",
            "datasets-admin",
        ),
        (
            "SPARQL",
            "The SPARQL 1.1 Query and Update protocols, explain and stored query runs.",
            "per-dataset-sparql-protocol-fuseki-compatible",
        ),
        (
            "Graph Store",
            "The SPARQL 1.1 Graph Store HTTP Protocol and uploads.",
            "per-dataset-sparql-protocol-fuseki-compatible",
        ),
        (
            "Schema",
            "Classes, predicates, constraints and drafted shapes of a dataset.",
            "schema-discovery",
        ),
        (
            "Ontology",
            "The OWL 2 axioms of a dataset's graphs, their profile checks and edits.",
            "ontology",
        ),
        (
            "Stored queries",
            "Named, parameterized queries of a dataset.",
            "stored-queries",
        ),
        (
            "Stored mappings",
            "R2RML, RML, YARRRML, CSVW and template mappings kept with a dataset, and their runs.",
            "stored-mappings",
        ),
        (
            "Dashboards",
            "Saved and provisioned dashboards with viewer-authorized panel queries.",
            "incremental-views",
        ),
        (
            "Views",
            "Incremental views kept current after every commit, and live queries.",
            "incremental-views",
        ),
        (
            "Graph algorithms",
            "PageRank, communities, similarity and embeddings on projections of a dataset.",
            "graph-algorithms",
        ),
        (
            "GraphQL",
            "GraphQL over a dataset, and its mapping schema.",
            "graphql",
        ),
        (
            "Cypher",
            "Read-only openCypher over a dataset, and its settings.",
            "cypher",
        ),
        (
            "Branches",
            "Branches of a dataset and merges between them.",
            "branches-and-merges",
        ),
        (
            "History",
            "Commits, diffs, the change feed, snapshots and retention.",
            "commits",
        ),
        (
            "Search",
            "Full-text, vector and spatial indexes and searches.",
            "full-text-search",
        ),
        (
            "Reasoning",
            "Materialized inferences and RDFS on read.",
            "reasoning-status-and-diagnostics",
        ),
        (
            "Validation",
            "SHACL and ShEx validation, write-time validation and editing forms generated from shapes.",
            "write-time-validation",
        ),
        ("Tasks", "Background tasks.", "datasets-admin"),
        (
            "Catalog",
            "The resource catalog of sources, vocabularies and datasets, with licences.",
            "resource-catalog",
        ),
        (
            "Backups",
            "Backups of a dataset, in N-Quads files or backup repositories.",
            "backup-repositories",
        ),
        (
            "Replication",
            "Asynchronous primary-replica streaming, consistent captures, followed settings and failover.",
            "replication",
        ),
        (
            "Backup repositories",
            "Repositories on a file system or S3.",
            "backup-repositories",
        ),
        (
            "Backup policies",
            "Scheduled backups and their retention.",
            "lifecycle-policies",
        ),
        (
            "Formatting",
            "The formatter for SPARQL and RDF.",
            "formatting",
        ),
        (
            "Authentication",
            "Signing in, sessions, CLI logins and the caller's permissions.",
            "authentication-and-access-control",
        ),
        ("Tokens", "API tokens.", "api-tokens"),
        (
            "Fuseki",
            "Fuseki's admin routes: statistics, validators and backup files.",
            "validators",
        ),
        (
            "MCP",
            "The Model Context Protocol endpoint.",
            "http-endpoint-mcp",
        ),
        (
            "Models",
            "Model providers and the role lists of the question pipeline.",
            "model-providers",
        ),
        (
            "Assistant",
            "Asking a dataset questions in plain language, the history of asked questions and feedback.",
            "asking-in-the-server",
        ),
        ("OpenAPI", "This description.", "openapi-description"),
    ];
    J::Array(
        TAGS.iter()
            .map(|(name, d, anchor)| {
                props! {
                    "name": (*name).into(),
                    "description": (*d).into(),
                    "externalDocs": props! { "url": api_doc(anchor).into() },
                }
            })
            .collect(),
    )
}

/// The whole document, with `inputs.version` as `info.version`.
pub fn build(inputs: &DocumentInputs<'_>) -> J {
    let mut paths = Paths::new(inputs.need_of, inputs.default_server_admin);
    paths::add_all(&mut paths);
    let mut schemas = schemas::schemas(inputs);
    // Only schemas private to the two review workflows inherit their stability.
    // MergeRequest itself is the body of a direct branch merge.
    for name in [
        "ChangeRequest",
        "ChangeRequestApprovals",
        "ChangeRequestCreate",
        "ChangeRequestEvent",
        "ChangeRequestList",
        "ChangeRequestMerge",
        "ChangeRequestPatch",
        "ChangeRequestReview",
        "MergePreview",
        "MergeProposal",
        "MergeProposalCreate",
        "MergeProposalList",
        "MergeProposalPublish",
        "MergeProposalReview",
        "MergeProposalUpdate",
    ] {
        schemas.get_mut(name).expect("review schema")["x-sparkles-experimental"] = true.into();
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Sparkles HTTP API",
            "version": inputs.version,
            "description": INFO,
            "license": { "name": "Apache-2.0", "identifier": "Apache-2.0" },
        },
        "externalDocs": { "description": "API reference", "url": DOCS },
        "servers": [{ "url": "/", "description": "The server that serves this document." }],
        "tags": tags(),
        "security": default_security(),
        "paths": J::Object(paths.entries),
        "components": {
            "schemas": J::Object(schemas),
            "parameters": J::Object(parameters(inputs.setting_kinds)),
            "responses": J::Object({
                let mut r = error_responses();
                r.extend(paths::shared_responses());
                r
            }),
            "requestBodies": J::Object(paths::shared_bodies()),
            "securitySchemes": security_schemes(),
        },
    })
}

/// `v` with the keys of every object in sorted order, whichever map type serde_json has.
pub fn sorted(v: &J) -> J {
    match v {
        J::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            J::Object(
                keys.into_iter()
                    .map(|k| (k.clone(), sorted(&m[k])))
                    .collect(),
            )
        }
        J::Array(a) => J::Array(a.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The document as pretty-printed JSON with sorted keys and a final newline.
pub fn to_json(doc: &J) -> String {
    let mut s = serde_json::to_string_pretty(&sorted(doc)).expect("serializable");
    s.push('\n');
    s
}

/// The document as YAML with sorted keys.
pub fn to_yaml(doc: &J) -> String {
    yaml::to_string(&sorted(doc))
}

/// The pattern of a UUID in its canonical form, lowercase with hyphens.
pub(crate) const CANONICAL_UUID: &str =
    "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$";

fn canonical_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// Why `v` does not match `schema` (`$ref`s resolve in `doc`), if it does not.
pub fn mismatch(doc: &J, schema: &J, v: &J, at: &str) -> Option<String> {
    let fail = |m: String| Some(format!("{at}: {m}"));
    if let Some(r) = schema.get("$ref").and_then(J::as_str) {
        let name = r.trim_start_matches("#/components/schemas/");
        let target = &doc["components"]["schemas"][name];
        assert!(!target.is_null(), "unresolved {r}");
        return mismatch(doc, target, v, at);
    }
    if let Some(c) = schema.get("const")
        && c != v
    {
        return fail(format!("{v} is not {c}"));
    }
    if let Some(e) = schema.get("enum").and_then(J::as_array)
        && !e.contains(v)
    {
        return fail(format!("{v} is not one of {e:?}"));
    }
    if let Some(t) = schema.get("type") {
        let types: Vec<&str> = match t {
            J::String(s) => vec![s.as_str()],
            J::Array(a) => a.iter().filter_map(J::as_str).collect(),
            _ => Vec::new(),
        };
        let ok = types.iter().any(|t| match *t {
            "null" => v.is_null(),
            "boolean" => v.is_boolean(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "string" => v.is_string(),
            "array" => v.is_array(),
            "object" => v.is_object(),
            _ => false,
        });
        if !ok {
            return fail(format!("{v} is not of type {t}"));
        }
    }
    if let (Some(min), Some(n)) = (schema.get("minimum").and_then(J::as_f64), v.as_f64())
        && n < min
    {
        return fail(format!("{v} is below {min}"));
    }
    if let (Some(max), Some(n)) = (schema.get("maximum").and_then(J::as_f64), v.as_f64())
        && n > max
    {
        return fail(format!("{v} is above {max}"));
    }
    // `format: uuid` alone takes any case. A schema asks for the lowercase form by its pattern.
    if schema.get("pattern").and_then(J::as_str) == Some(CANONICAL_UUID)
        && v.as_str().is_some_and(|s| !canonical_uuid(s))
    {
        return fail(format!("{v} is not a lowercase hyphenated UUID"));
    }
    // JSON Schema cannot compare two members, so the document names them in order.
    if let Some(keys) = schema
        .get("x-sparkles-increasing")
        .and_then(J::as_array)
        .filter(|_| v.is_object())
    {
        let values: Vec<i64> = keys
            .iter()
            .filter_map(|k| v.get(k.as_str()?)?.as_i64())
            .collect();
        if !values.is_sorted_by(|a, b| a < b) {
            return fail(format!("{keys:?} do not increase"));
        }
    }
    for s in schema
        .get("allOf")
        .and_then(J::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(m) = mismatch(doc, s, v, at) {
            return Some(m);
        }
    }
    if let Some(any) = schema.get("anyOf").and_then(J::as_array) {
        let misses: Vec<String> = any.iter().filter_map(|s| mismatch(doc, s, v, at)).collect();
        if misses.len() == any.len() {
            return fail(format!("no anyOf branch matches: {misses:?}"));
        }
    }
    if let Some(one) = schema.get("oneOf").and_then(J::as_array) {
        let n = one
            .iter()
            .filter(|s| mismatch(doc, s, v, at).is_none())
            .count();
        if n != 1 {
            return fail(format!("{n} oneOf branches match {v}"));
        }
    }
    if let Some(o) = v.as_object() {
        for r in schema
            .get("required")
            .and_then(J::as_array)
            .into_iter()
            .flatten()
        {
            let r = r.as_str().unwrap();
            if !o.contains_key(r) {
                return fail(format!("the required member {r} is missing"));
            }
        }
        let props = schema.get("properties").and_then(J::as_object);
        for (k, x) in o {
            let at = format!("{at}.{k}");
            match props.and_then(|p| p.get(k)) {
                Some(s) => {
                    if let Some(m) = mismatch(doc, s, x, &at) {
                        return Some(m);
                    }
                }
                None => match schema.get("additionalProperties") {
                    Some(J::Bool(false)) => return fail(format!("{k} is not described")),
                    Some(s @ J::Object(_)) => {
                        if let Some(m) = mismatch(doc, s, x, &at) {
                            return Some(m);
                        }
                    }
                    _ => {}
                },
            }
        }
    }
    if let (Some(items), Some(a)) = (schema.get("items"), v.as_array()) {
        for (i, x) in a.iter().enumerate() {
            if let Some(m) = mismatch(doc, items, x, &format!("{at}[{i}]")) {
                return Some(m);
            }
        }
    }
    None
}
