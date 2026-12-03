//! The OpenAPI 3.1 description of the HTTP API (spec X03), served at `/$/openapi.json`
//! and `/$/openapi.yaml` and printed by `sparkles openapi`.
//!
//! The document is built from Rust: `paths` lists the operations of each route template
//! of `auth::ROUTES`, `schemas` the bodies. Each operation's security and
//! `x-sparkles-permission` come from `auth::need`, so they follow the
//! authorization layer. A test compares the paths with the route table, and the
//! document with its checked-in copy, `docs/openapi.json`.

mod paths;
mod schemas;
mod yaml;

use http::Method;
use serde_json::{Map, Value as J, json};

/// Authorization requirement for an OpenAPI route, decoupled from the server's auth types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteNeed {
    Public,
    Caller,
    Authed,
    Interactive,
    Dataset(&'static str),
    DatasetAndServer(&'static str, &'static str),
    Server(&'static str),
}

/// Static notification-settings schema metadata supplied by the server.
#[derive(Clone, Copy, Debug)]
pub struct NotifySpec {
    pub ntfy_sh: &'static str,
    pub members: &'static [&'static str],
    pub watch_members: &'static [&'static str],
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
        let content = json!({ "application/json": { "schema": sref(schema) } });
        self.body(required, "", content)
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
        self.resp(
            status,
            description,
            Some(json!({ "application/json": { "schema": sref(schema) } })),
        )
    }

    /// A JSON response of an inline schema.
    pub fn json_inline(self, status: &str, description: &str, schema: J) -> Self {
        self.resp(
            status,
            description,
            Some(json!({ "application/json": { "schema": schema } })),
        )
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
        Some(RouteNeed::DatasetAndServer(l, p)) => format!("{l} and {p}"),
        Some(RouteNeed::Server(p)) => p.into(),
        None => default_server_admin.into(),
    }
}

/// The security requirements of an operation with this need.
fn security(need: Option<RouteNeed>, method: &Method) -> J {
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
        json!({
            "description": d,
            "content": { "application/json": { "schema": sref("Error") } },
        })
    };
    let retry = json!({
        "Retry-After": { "description": "Seconds to wait before trying again.", "schema": { "type": "integer" } },
    });
    let mut m = Map::new();
    let mut put = |k: &str, v: J| {
        m.insert(k.into(), v);
    };
    put(
        "BadRequest",
        err("A parse error, a bad parameter or a malformed body."),
    );
    let mut unauth = err("Missing or invalid credentials.");
    unauth["headers"] = json!({
        "WWW-Authenticate": { "description": "The challenge: `Bearer realm=\"sparkles\"`, and `Basic` for browsers or when users are configured.", "schema": { "type": "string" } },
    });
    put("Unauthorized", unauth);
    put(
        "Forbidden",
        err(
            "The caller lacks the permission, a cross-origin request was refused, or the CSRF token is missing.",
        ),
    );
    put(
        "NotFound",
        err(
            "An unknown dataset or resource. A dataset the caller may not read answers the same way.",
        ),
    );
    put(
        "BadGateway",
        err(
            "A server the request contacts on the caller's behalf failed or was refused, such as a notification channel.",
        ),
    );
    put(
        "MethodNotAllowed",
        err("The method is not allowed here, such as an update sent with GET."),
    );
    put(
        "Timeout",
        err("The request ran out of time. `timeoutSeconds` names the timeout that applied."),
    );
    put(
        "Conflict",
        err("The request conflicts with the current state."),
    );
    put(
        "Gone",
        err(
            "The commit or state is no longer kept (`history-gone`). An unresolved pruned time omits `commit` and includes its canonical `at` selector.",
        ),
    );
    put(
        "PreconditionFailed",
        err("`If-Match` or `If-None-Match` failed (`code: precondition-failed`)."),
    );
    put(
        "PreconditionRequired",
        err(
            "The change must name the revision it starts from in `If-Match` (`code: precondition-required`).",
        ),
    );
    put("PayloadTooLarge", err("The body is over its ceiling."));
    put(
        "UnsupportedMediaType",
        err("An unsupported `Content-Type` or `Content-Encoding`."),
    );
    put(
        "Unprocessable",
        err(
            "The write-time validation guard rejected the write, or the formatter refused its output.",
        ),
    );
    let mut many = err("Over a rate limit.");
    many["headers"] = retry.clone();
    put("TooManyRequests", many);
    put("NotImplemented", err("The build lacks the feature."));
    let mut unavailable = err(
        "Cancelled, over a concurrency limit, offline, being restored, the identity provider is unreachable, or authentication kept overlapping an authority change (`authority-changed`), which is safe to retry and is not a failed credential.",
    );
    unavailable["headers"] = retry;
    put("Unavailable", unavailable);
    put(
        "InsufficientStorage",
        json!({
            "description": "Over a budget (`budget`), a storage quota or the free-disk reserve.",
            "content": { "application/json": { "schema": sref("BudgetError") } },
        }),
    );
    put("Error", err("An error. Every error has this body."));
    m
}

fn parameters(setting_kinds: &[&str]) -> Map<String, J> {
    let path = |name: &str, d: &str| json!({ "name": name, "in": "path", "required": true, "schema": { "type": "string" }, "description": d });
    let q = |name: &str, schema: J, d: &str| json!({ "name": name, "in": "query", "schema": schema, "description": d });
    let h = |name: &str, schema: J, d: &str| json!({ "name": name, "in": "header", "schema": schema, "description": d });
    let s = || json!({ "type": "string" });
    let mut m = Map::new();
    let mut put = |k: &str, v: J| {
        m.insert(k.into(), v);
    };
    let mut ds = path("ds", "The dataset name.");
    ds["schema"]["pattern"] = "^[A-Za-z0-9_.-]+$".into();
    put("ds", ds);
    put(
        "name",
        path(
            "name",
            "The name of the stored query, snapshot, vector index, branch, ingest profile or model secret.",
        ),
    );
    let mut kind = path("kind", "The dataset or server-wide settings kind.");
    kind["schema"]["enum"] = json!(setting_kinds);
    put("kind", kind);
    put(
        "id",
        path("id", "The id of the task, token, lock or catalog resource."),
    );
    put(
        "channel",
        path("channel", "The name of a notification channel."),
    );
    put("task", path("task", "The id of the ingestion task."));
    put("version", path("version", "A version of the resource."));
    let mut commit = path("commit", "The commit sequence of the source load.");
    commit["schema"] = json!({ "type": "integer", "minimum": 0 });
    put("commit", commit);
    put(
        "prefix",
        path("prefix", "A hosted vocabulary namespace prefix."),
    );
    put(
        "local",
        path(
            "local",
            "The local path appended to the hosted namespace IRI.",
        ),
    );
    put(
        "iri",
        path("iri", "The absolute term IRI, percent-encoded twice."),
    );
    let mut relation = path("relation", "The asserted hierarchy traversal.");
    relation["schema"]["enum"] = json!(["parents", "children", "ancestors", "descendants"]);
    put("relation", relation);
    put("repo", path("repo", "The backup repository."));
    put(
        "remote",
        path("remote", "The configured git sync remote name."),
    );
    put("backup", path("backup", "The backup's id."));
    put("policy", path("policy", "The backup policy."));
    put(
        "reference",
        path("reference", "A commit: `42`, `commit:42` or `head`."),
    );
    put(
        "user_code",
        path(
            "user_code",
            "The user code of a device login, such as `WDJB-MJHT`.",
        ),
    );
    put(
        "graph",
        path(
            "graph",
            "The rest of the path, which may hold slashes. The graph is the one whose IRI is the request URL without its query.",
        ),
    );
    put(
        "path",
        path(
            "path",
            "The relative file path inside a replication capture, which may contain slashes.",
        ),
    );
    put(
        "minCommit",
        q(
            "minCommit",
            json!({ "type": "integer", "minimum": 0 }),
            "Minimum commit sequence a dataset read must observe (read-your-writes).",
        ),
    );
    put(
        "minCommitWait",
        q(
            "minCommitWait",
            json!({ "type": "integer", "minimum": 0, "maximum": 60 }),
            "Maximum seconds to wait for `minCommit` before returning 503.",
        ),
    );
    put(
        "sparklesMinCommit",
        h(
            "Sparkles-Min-Commit",
            json!({ "type": "integer", "minimum": 0 }),
            "Header form of `minCommit`: minimum commit sequence a read must observe.",
        ),
    );
    put(
        "sparklesMinCommitWait",
        h(
            "Sparkles-Min-Commit-Wait",
            json!({ "type": "integer", "minimum": 0, "maximum": 60 }),
            "Header form of `minCommitWait`: maximum seconds to wait for `Sparkles-Min-Commit`.",
        ),
    );
    put(
        "sparklesDatasetId",
        h(
            "Sparkles-Dataset-Id",
            s(),
            "Expected dataset UUID (checked against current identity and lineage on `minCommit` or replication polls).",
        ),
    );
    put(
        "at",
        q(
            "at",
            s(),
            "The state to read: `head`, `42`, `commit:42`, `time:<RFC 3339>` or `snapshot:NAME`.",
        ),
    );
    put(
        "branch",
        q(
            "branch",
            s(),
            "The branch to work on (default `main`). The path form `/{ds}@{branch}/…` chooses one too; the two must agree.",
        ),
    );
    put(
        "timeout",
        q(
            "timeout",
            json!({ "type": "number" }),
            "Seconds. Capped at the server's `--max-timeout`.",
        ),
    );
    put(
        "format",
        q(
            "format",
            s(),
            "The response format, in place of `Accept`. Fuseki's `output` and `results` are the same parameter.",
        ),
    );
    put(
        "reasoning",
        q(
            "reasoning",
            json!({ "type": "boolean" }),
            "Include materialized inferences. The default is true when the dataset has any. False also turns RDFS on read off.",
        ),
    );
    put(
        "queryReasoning",
        q(
            "reasoning",
            json!({ "type": "string", "enum": ["true", "false", "materialized", "demand"] }),
            "`true` or `materialized` reads materialized inferences, the default when the dataset has any. `demand` derives the facts the query needs from the dataset's rules as it runs, without the inferred graph (spec F17). `false` reads the asserted data alone and also turns RDFS on read off.",
        ),
    );
    put(
        "reasoningProfile",
        q(
            "reasoningProfile",
            json!({ "type": "string", "enum": ["rdfs", "rdfs-simple", "owl-rl"] }),
            "The rules of `reasoning=demand`. The default is the profile of the last materialization.",
        ),
    );
    put(
        "maxDerived",
        q(
            "maxDerived",
            json!({ "type": "integer", "minimum": 1 }),
            "The most facts `reasoning=demand` may derive for the query, magic facts aside. It never exceeds the server's `--reason-max-derived`.",
        ),
    );
    put(
        "graphSel",
        q(
            "graph",
            s(),
            "`default`, `union` or a graph IRI. `urn:x-arq:DefaultGraph` and `urn:x-arq:UnionGraph` work too.",
        ),
    );
    put(
        "limit",
        q(
            "limit",
            json!({ "type": "integer", "minimum": 1 }),
            "The page size.",
        ),
    );
    put(
        "cursor",
        q(
            "cursor",
            s(),
            "The `next` of the previous page. Send the same selection with it.",
        ),
    );
    put(
        "dryRun",
        q(
            "dryRun",
            json!({ "type": "boolean" }),
            "Run the write as a preview and roll it back. `dryRun` with no value means true.",
        ),
    );
    put(
        "changes",
        q(
            "changes",
            json!({ "type": "integer", "minimum": 0, "maximum": 10000 }),
            "With `dryRun`: list up to this many changed quads.",
        ),
    );
    put(
        "receipt",
        q(
            "receipt",
            json!({ "type": "boolean" }),
            "Add a commit receipt to the body.",
        ),
    );
    put(
        "validate",
        q(
            "validate",
            json!({ "type": "boolean" }),
            "`false` skips write-time validation when the server allows it (`--allow-unvalidated-writes`).",
        ),
    );
    put(
        "defaultGraphUri",
        q(
            "default-graph-uri",
            json!({ "type": "array", "items": { "type": "string" } }),
            "The graphs of the default graph (SPARQL Protocol).",
        ),
    );
    put(
        "namedGraphUri",
        q(
            "named-graph-uri",
            json!({ "type": "array", "items": { "type": "string" } }),
            "The named graphs (SPARQL Protocol).",
        ),
    );
    put(
        "execution",
        q(
            "execution",
            json!({ "type": "string", "enum": ["eager", "streaming", "auto"], "default": "auto" }),
            "Query execution mode. Streaming consumes bounded SELECT or graph batches with visible, budgeted materialization barriers; ASK stops after a qualifying solution. Auto, the default unless the server runs with `--default-execution eager`, streams immutable SELECT scans expected to return at least a thousand rows and runs every other plan eagerly. Auto runs eagerly for initial bindings. A streamed answer's query deadline counts computation and excludes waiting for its reader. Finite HTTP bodies separately enforce `--stream-idle-timeout`, defaulting to 60 seconds while application output or its final end is ready but unread, plus an optional absolute `--stream-transfer-timeout`. These limits observe downstream application progress rather than remote socket receipt. A failure after the response has started aborts the body, so only a transfer that completes is a complete answer. `eager` opts out of cursor execution; finite-body limits still apply when its response streams.",
        ),
    );
    put(
        "profile",
        q(
            "profile",
            json!({ "type": "string", "enum": ["io"] }),
            "`io` adds an `io` object to the metadata of the `application/x-sparkles+json` result, with what the query read from the index and vocabulary files and the time spent doing so. The counters are process-wide, so concurrent queries add to them. Overlapping profiles share at most 65,536 first-admitted pages; pagesTruncated reports cap omissions, not completeness. Page counts describe the retained sample, and broughtIn is its diagnostic nonnegative resident-count delta rather than physical I/O. Numeric mapped loads are observed independently of advice, including hints-off and previously hinted reads. The counters cover the whole process, so the parameter needs the `metrics` permission and answers `403` without it. Any other value answers `400`.",
        ),
    );
    put(
        "send",
        q(
            "send",
            json!({ "type": "integer" }),
            "The most rows serialized. Eager native metadata reports the full total; streaming stops production at the prefix and reports a null total unless exhausted.",
        ),
    );
    put(
        "nocache",
        q(
            "nocache",
            json!({ "type": "boolean" }),
            "Bypass the query result cache.",
        ),
    );
    put(
        "memoryMb",
        q(
            "memory-mb",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower memory budget, in MiB.",
        ),
    );
    put(
        "spillMb",
        q(
            "spill-mb",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower budget of the disk this query's spill files may reserve, in MiB.",
        ),
    );
    put(
        "maxRows",
        q(
            "max-rows",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower budget of intermediate rows.",
        ),
    );
    put(
        "maxRowsProduced",
        q(
            "max-rows-produced",
            json!({ "type": "integer", "minimum": 1 }),
            "A budget of the rows all operators produce.",
        ),
    );
    put(
        "maxResultMb",
        q(
            "max-result-mb",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower budget of the serialized result, in MiB.",
        ),
    );
    put(
        "aggregateErrors",
        q(
            "aggregate-errors",
            json!({ "type": "string", "enum": ["jena", "sparkles", "spec"] }),
            "How the MIN, MAX, AVG and GROUP_CONCAT of this query, or of this update's WHERE clauses, treat errors, over the dataset's setting.",
        ),
    );
    put(
        "describe",
        q(
            "describe",
            json!({ "type": "string", "enum": ["cbd", "scbd", "outgoing"] }),
            "The DESCRIBE mode of this query, over the dataset's setting.",
        ),
    );
    put(
        "describeLabels",
        q(
            "describe-labels",
            json!({ "type": "boolean" }),
            "Add the labels of the IRIs a DESCRIBE result links to.",
        ),
    );
    put(
        "describeReifiers",
        q(
            "describe-reifiers",
            json!({ "type": "boolean" }),
            "Include the reifiers of described triples.",
        ),
    );
    put(
        "describeMaxTriples",
        q(
            "describe-max-triples",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower limit on the triples of a DESCRIBE result.",
        ),
    );
    put(
        "describeMaxDepth",
        q(
            "describe-max-depth",
            json!({ "type": "integer", "minimum": 1 }),
            "A lower limit on the levels a DESCRIBE follows.",
        ),
    );
    put(
        "gspDefault",
        q(
            "default",
            json!({ "type": "boolean" }),
            "Name the default graph (`?default`, no value needed).",
        ),
    );
    put(
        "gspGraph",
        q(
            "graph",
            s(),
            "The graph IRI. `default` and `union` name the default graph and the union of the named graphs.",
        ),
    );
    put(
        "licensePolicy",
        h(
            "Sparkles-License-Policy",
            json!({ "type": "string", "enum": ["enforce"] }),
            "Request enforcement on a Graph Store read. The header cannot relax the server's policy.",
        ),
    );
    put(
        "ifMatch",
        h(
            "If-Match",
            s(),
            "Entity tags. A write needs a tag that names the current head.",
        ),
    );
    put(
        "ifNoneMatch",
        h("If-None-Match", s(), "Entity tags, or `*`."),
    );
    put(
        "commitMessage",
        h(
            "Sparkles-Commit-Message",
            s(),
            "The commit message of the write, at most 1024 bytes of UTF-8. RFC 8187 extended values are accepted.",
        ),
    );
    put(
        "dryRunHeader",
        h(
            "Sparkles-Dry-Run",
            json!({ "type": "boolean" }),
            "`true` runs the write as a preview.",
        ),
    );
    put(
        "acceptDatetime",
        h(
            "Accept-Datetime",
            s(),
            "An HTTP date. Read the last commit at or before it (RFC 7089).",
        ),
    );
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
            "description": "An API token minted at `/$/auth/tokens`, or a static token of the configuration.",
        },
        "oidcAccessToken": {
            "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
            "description": "An access token of the OIDC provider, accepted when `oidc.api_audience` is set.",
        },
        "sessionCookie": {
            "type": "apiKey", "in": "cookie", "name": "sparkles_session",
            "description": "The web UI's session, set by `/$/auth/login` or the OIDC callback. Over https the cookie is `__Host-sparkles_session`.",
        },
        "csrfToken": {
            "type": "apiKey", "in": "header", "name": "X-Sparkles-CSRF",
            "description": "The `csrfToken` of `/$/whoami`. Session and proxy principals send it on unsafe requests.",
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
server permission (`metrics`, `federate`, `server-admin`). A caller without a level on a \
dataset gets `404`, as for a missing dataset. Session and proxy principals send \
`X-Sparkles-CSRF` on unsafe requests. Trusted proxy headers are honored only from \
configured proxies and are not listed as schemes.

**Errors.** Every non-2xx response has the `Error` body, with the `requestId` of the \
response's `X-Request-Id`. A budget error (`507`) adds `budget`, `limit` and `requested`.

**Pagination.** Listings that page say so in `x-sparkles-pagination`. Schema listings \
take `limit` and an opaque `cursor` and answer `{items, total, next}`. Commit listings \
take `limit` with `before` or `after`. Backup listings take `limit` and `before`. A null \
`next` ends the listing.

**Conditional requests.** Graph Store reads carry a weak `ETag` naming the commit read. \
`If-Match` and `If-None-Match` make writes conditional, and a failed condition answers \
`412`. Responses of queries and writes carry `Sparkles-Commit` and `Sparkles-Dataset-Id`.

**Coverage.** Every route of the server is described with its methods, parameters and \
media types. Every named schema is described member by member. Members the reference \
calls free-form, such as SHACL results and GeoJSON geometries, are open objects inside \
them, and a few answers, such as class profiles and MCP messages, are plain objects.";

fn tags() -> J {
    let t = |name: &str, d: &str, anchor: &str| json!({ "name": name, "description": d, "externalDocs": { "url": api_doc(anchor) } });
    json!([
        t(
            "Server",
            "Liveness, readiness, metrics and server information.",
            "server"
        ),
        t(
            "Datasets",
            "Creating, listing, cloning and administering datasets.",
            "datasets-admin"
        ),
        t(
            "SPARQL",
            "The SPARQL 1.1 Query and Update protocols, explain and stored query runs.",
            "per-dataset-sparql-protocol-fuseki-compatible"
        ),
        t(
            "Graph Store",
            "The SPARQL 1.1 Graph Store HTTP Protocol and uploads.",
            "per-dataset-sparql-protocol-fuseki-compatible"
        ),
        t(
            "Schema",
            "Classes, predicates, constraints and drafted shapes of a dataset.",
            "schema-discovery"
        ),
        t(
            "Ontology",
            "The OWL 2 axioms of a dataset's graphs, their profile checks and edits.",
            "ontology"
        ),
        t(
            "Stored queries",
            "Named, parameterized queries of a dataset.",
            "stored-queries"
        ),
        t(
            "Stored mappings",
            "R2RML, RML, YARRRML, CSVW and template mappings kept with a dataset, and their runs.",
            "stored-mappings"
        ),
        t(
            "Views",
            "Incremental views kept current after every commit, and live queries.",
            "incremental-views"
        ),
        t(
            "Graph algorithms",
            "PageRank, communities, similarity and embeddings on projections of a dataset.",
            "graph-algorithms"
        ),
        t(
            "GraphQL",
            "Read-only GraphQL over a dataset, and its mapping schema.",
            "graphql"
        ),
        t(
            "Branches",
            "Branches of a dataset and merges between them.",
            "branches-and-merges"
        ),
        t(
            "History",
            "Commits, diffs, the change feed, snapshots and retention.",
            "commits"
        ),
        t(
            "Search",
            "Full-text, vector and spatial indexes and searches.",
            "full-text-search"
        ),
        t(
            "Reasoning",
            "Materialized inferences and RDFS on read.",
            "reasoning-status-and-diagnostics"
        ),
        t(
            "Validation",
            "SHACL and ShEx validation, write-time validation and editing forms generated from shapes.",
            "write-time-validation"
        ),
        t("Tasks", "Background tasks.", "datasets-admin"),
        t(
            "Catalog",
            "The resource catalog of sources, vocabularies and datasets, with licences.",
            "resource-catalog"
        ),
        t(
            "Backups",
            "Backups of a dataset, in N-Quads files or backup repositories.",
            "backup-repositories"
        ),
        t(
            "Replication",
            "Asynchronous primary-replica streaming, consistent captures, followed settings and failover.",
            "replication"
        ),
        t(
            "Backup repositories",
            "Repositories on a file system or S3.",
            "backup-repositories"
        ),
        t(
            "Backup policies",
            "Scheduled backups and their retention.",
            "lifecycle-policies"
        ),
        t(
            "Formatting",
            "The formatter for SPARQL and RDF.",
            "formatting"
        ),
        t(
            "Authentication",
            "Signing in, sessions, CLI logins and the caller's permissions.",
            "authentication-and-access-control"
        ),
        t("Tokens", "API tokens.", "api-tokens"),
        t(
            "Fuseki",
            "Fuseki's admin routes: statistics, validators and backup files.",
            "validators"
        ),
        t(
            "MCP",
            "The Model Context Protocol endpoint.",
            "http-endpoint-mcp"
        ),
        t(
            "Models",
            "Model providers and the role lists of the question pipeline.",
            "model-providers"
        ),
        t(
            "Assistant",
            "Asking a dataset questions in plain language, the history of asked questions and feedback.",
            "asking-in-the-server"
        ),
        t("OpenAPI", "This description.", "openapi-description"),
    ])
}

/// The whole document, with `inputs.version` as `info.version`.
pub fn build(inputs: &DocumentInputs<'_>) -> J {
    let mut paths = Paths::new(inputs.need_of, inputs.default_server_admin);
    paths::add_all(&mut paths);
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
            "schemas": J::Object(schemas::schemas(inputs)),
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
