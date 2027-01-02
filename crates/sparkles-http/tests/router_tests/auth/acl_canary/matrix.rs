//! Who may call each route, and requests that would show hidden data on it.

use super::*;
use crate::auth_test_support::enc;

pub(super) const JSON: &str = "application/json";
pub(super) const SPARQL_UPDATE: &str = "application/sparql-update";
const SPARQL_QUERY: &str = "application/sparql-query";
const FORM: &str = "application/x-www-form-urlencoded";
const TURTLE: &str = "text/turtle";
const RDF_PATCH: &str = "application/rdf-patch";

/// The access of a route, as the statuses of its probes show it. Whatever the class, no
/// answer to a caller may contain or depend on data hidden from that caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Acl {
    /// Callers without credentials may call it.
    Open,
    /// Reads the data that the caller may see. Limited readers get an answer, and the
    /// administrator's answer shows the hidden data.
    View,
    /// Answers limited readers with settings, names or figures without a canary in them.
    Plain,
    /// The handler refuses the probe itself, for a missing object or a body that names
    /// none, so only its errors are checked.
    Unmet,
    /// Covers the whole dataset, so a caller limited to some graphs or triples gets `403`
    /// where the administrator does not, even for an object that does not exist.
    Whole,
    /// Needs `write`, which the callers who only read do not have.
    Write,
    /// Needs more than `write` on the dataset, or a permission on the server.
    Above,
    /// Mounted by the server, MCP or assistant crate and not by the router under test.
    Elsewhere,
    /// Another crate mounts this method on a path served here for other methods.
    MethodElsewhere,
}

impl Acl {
    /// Whether the administrator sends a probe too, as a control.
    pub(super) fn controlled(self, method: &str) -> bool {
        match self {
            Acl::View | Acl::Elsewhere | Acl::MethodElsewhere => true,
            Acl::Whole => method == "GET",
            _ => false,
        }
    }

    /// Whether the refusal of a caller without access is the handler's own.
    pub(super) fn asks_anyone(self) -> bool {
        matches!(self, Acl::Unmet | Acl::Plain | Acl::View)
    }
}

/// One request.
#[derive(Clone)]
pub(super) struct Probe {
    pub(super) method: &'static str,
    pub(super) uri: String,
    pub(super) content_type: &'static str,
    pub(super) body: String,
    /// The status that each caller gets, where the class of the row does not say enough.
    /// Those not in [`CALLERS`], such as the administrators, send the probe after them, in
    /// this order.
    pub(super) statuses: &'static [(&'static str, u16)],
}

impl Probe {
    pub(super) fn new(
        method: &'static str,
        uri: impl Into<String>,
        content_type: &'static str,
        body: impl Into<String>,
    ) -> Probe {
        Probe {
            method,
            uri: uri.into(),
            content_type,
            body: body.into(),
            statuses: &[],
        }
    }
}

pub(super) struct Row {
    pub(super) route: &'static str,
    /// Separated by spaces.
    pub(super) methods: &'static str,
    pub(super) acl: Acl,
    /// What the documentation says every reader of the dataset sees, as a pattern of the
    /// answer and the spec that decides it.
    pub(super) published: &'static [(&'static str, &'static str)],
    /// Answers with query plans. C12 §1 leaves the shape of a plan out of the guarantee, and
    /// §7.3 removes the estimates from it.
    pub(super) plans: bool,
    probes: Vec<Probe>,
}

fn on(route: &'static str, methods: &'static str, acl: Acl) -> Row {
    Row {
        route,
        methods,
        acl,
        published: &[],
        plans: false,
        probes: Vec::new(),
    }
}

impl Row {
    fn get<S: Into<String>>(mut self, uris: impl IntoIterator<Item = S>) -> Row {
        self.probes
            .extend(uris.into_iter().map(|u| Probe::new("GET", u, "", "")));
        self
    }

    fn send(
        mut self,
        method: &'static str,
        uri: &str,
        content_type: &'static str,
        body: &str,
    ) -> Row {
        self.probes
            .push(Probe::new(method, uri, content_type, body));
        self
    }

    /// States the status of the last probe for each caller.
    fn answers(mut self, statuses: &'static [(&'static str, u16)]) -> Row {
        self.probes.last_mut().unwrap().statuses = statuses;
        self
    }

    fn json(self, uri: &str, body: J) -> Row {
        self.send("POST", uri, JSON, &body.to_string())
    }

    /// Queries in the URL, whose path may already have parameters.
    fn queries(self, uri: &str, queries: &[&str]) -> Row {
        let and = if uri.contains('?') { '&' } else { '?' };
        self.get(
            queries
                .iter()
                .map(|q| format!("{uri}{and}query={}", enc(q))),
        )
    }

    /// The targets of a dashboard's panels: each query, the stored query and the view.
    fn dashboard_targets(mut self, queries: &[&str]) -> Row {
        let named = |kind: &str, name: &str| json!({"refId": "A", "kind": kind, "name": name});
        let mut targets = vec![named("storedQuery", "q1"), named("view", "v1")];
        targets.extend(
            queries
                .iter()
                .map(|q| json!({"refId": "A", "kind": "sparql", "query": q})),
        );
        for target in targets {
            self = self.json(
                "/api/v1/datasets/canary/dashboard-query",
                json!({"target": target}),
            );
        }
        self
    }

    /// A `POST` over the default graph, the union of the named graphs and the hidden graph.
    fn over_graphs(self, uri: &str, body: J) -> Row {
        self.json(uri, body.clone())
            .json(
                &format!("{uri}?default-graph-uri=urn:x-arq:UnionGraph"),
                body.clone(),
            )
            .json(&format!("{uri}?default-graph-uri={SECRET}"), body)
    }

    /// A `POST` to an ontology route over each graph selection.
    fn ontology(mut self, name: &str, body: J) -> Row {
        for graph in [None, Some(PUBLIC), Some(SECRET)] {
            let mut body = body.clone();
            if let Some(g) = graph {
                body["graph"] = g.into();
            }
            self = self.json(&format!("/api/v1/datasets/canary/ontology/{name}"), body);
        }
        self
    }

    fn publishes(mut self, published: &'static [(&'static str, &'static str)]) -> Row {
        self.published = published;
        self
    }

    fn plans(mut self) -> Row {
        self.plans = true;
        self
    }

    /// The probes, with one of the bare route for each method that has none.
    pub(super) fn probes(&self) -> Vec<Probe> {
        let mut out = self.probes.clone();
        for method in self.methods.split(' ') {
            if !out.iter().any(|p| p.method == method) {
                let (content_type, body) = match method {
                    "GET" | "HEAD" => ("", ""),
                    _ => (JSON, "{}"),
                };
                out.push(Probe::new(method, bare(self.route), content_type, body));
            }
        }
        out
    }
}

/// The path of a route with its dataset and names that nothing has.
fn bare(route: &str) -> String {
    static PARAMETER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\*?(\w+)\}").unwrap());
    PARAMETER
        .replace_all(route, |c: &regex::Captures<'_>| match &c[1] {
            "ds" => "canary",
            "id" | "version" | "commit" | "reference" | "task" => "1",
            _ => "none",
        })
        .into()
}

const QUERIES: [&str; 18] = [
    "SELECT * { ?s ?p ?o }",
    "SELECT * { GRAPH ?g { ?s ?p ?o } }",
    "SELECT * { GRAPH <urn:x-arq:UnionGraph> { ?s ?p ?o } }",
    "SELECT (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } }",
    "SELECT ?p (COUNT(*) AS ?n) { GRAPH ?g { ?s ?p ?o } } GROUP BY ?p ORDER BY ?p",
    "SELECT ?c (COUNT(?s) AS ?n) { GRAPH ?g { ?s a ?c } } GROUP BY ?c ORDER BY ?c",
    "SELECT ?g { GRAPH ?g { } }",
    "SELECT * FROM <urn:secret:graph> { ?s ?p ?o }",
    "SELECT * FROM NAMED <urn:secret:graph> { GRAPH ?g { ?s ?p ?o } }",
    "ASK { GRAPH <urn:secret:graph> { ?s ?p ?o } }",
    "ASK { GRAPH ?g { ?s <urn:protected:salary> ?o } }",
    "DESCRIBE <https://canary.example/doc1>",
    "CONSTRUCT { ?s ?p ?o } { GRAPH ?g { ?s ?p ?o } }",
    "SELECT ?o { GRAPH ?g { <https://canary.example/doc1> <https://canary.example/knows>+ ?o } }",
    "SELECT ?s { GRAPH ?g { ?s <http://jena.apache.org/text#query> \"fox\" } }",
    "SELECT (MAX(STR(?o)) AS ?m) (COUNT(DISTINCT ?s) AS ?n) { GRAPH ?g { ?s ?p ?o } }",
    "SELECT * { GRAPH ?g { ?s ?p ?o FILTER EXISTS { GRAPH <urn:secret:graph> { ?s ?x ?y } } } }",
    "SELECT * { SERVICE <urn:x-sparkles:history#periods> \
     { << ?s ?p ?o >> <urn:x-sparkles:history#graph> ?g } }",
];

/// Copies every label the caller can read into the graph it writes, where the reads of the
/// later rows would show it.
const COPY: &str = "INSERT { GRAPH <urn:public:graph> { ?s <urn:copied> ?o } } \
    WHERE { GRAPH ?g { ?s <http://www.w3.org/2000/01/rdf-schema#label> ?o } }";

const ERASE: &str = "DELETE WHERE { GRAPH <urn:secret:graph> { ?s ?p ?o } }";

const INSERT: &str = "INSERT DATA { GRAPH <urn:secret:graph> { <urn:a> <urn:b> 1 } }";

const PATCH: &str = "TX .\nA <urn:a> <urn:b> <urn:c> <urn:secret:graph> .\nTC .\n";

const BOTH_GRAPHS: [&str; 2] = ["urn:public:graph", "urn:secret:graph"];

const GRAPHQL: &str = "{ allDoc { totalCount nodes { id label knows { id } } } }";

const DEFINITION: &[(&str, &str)] = &[(
    r#""query":"[^"]*""#,
    "F13 §6: a caller who cannot read a view still sees its definition",
)];

const DISK_BYTES: &[(&str, &str)] = &[(
    r#""ownBytes":\d+"#,
    "C12 §1: the size of the dataset on disk is not hidden",
)];

/// The catalog's vocabularies: of the public graph, of the hidden one and of both.
const CATALOG: [&str; 4] = ["pubres", "hidres", "mixres", "dsres"];

fn schema(report: &str) -> Vec<String> {
    [
        "",
        "?graph=union",
        "?graph=urn:public:graph",
        "?graph=urn:secret:graph",
    ]
    .map(|q| format!("/api/v1/datasets/canary/schema{report}{q}"))
    .into()
}

fn ontology(read: &str) -> Vec<String> {
    let and = if read.contains('?') { '&' } else { '?' };
    let mut uris = vec![format!("/api/v1/datasets/canary/ontology{read}")];
    uris.extend(
        [PUBLIC, SECRET].map(|g| format!("/api/v1/datasets/canary/ontology{read}{and}graph={g}")),
    );
    uris
}

fn graph_store(path: &str) -> Vec<String> {
    [
        "",
        "?default",
        "?graph=urn:public:graph",
        "?graph=urn:secret:graph",
        "?graph=urn:x-arq:UnionGraph",
    ]
    .map(|q| format!("{path}{q}"))
    .into()
}

/// An explanation of a triple that the public data and the hidden data both entail.
fn explained(source: &str) -> J {
    let iri = |v: String| json!({ "type": "uri", "value": v });
    json!({
        "triple": {
            "s": iri(format!("{NS}doc1")),
            "p": iri("http://www.w3.org/1999/02/22-rdf-syntax-ns#type".into()),
            "o": iri(DOC.into()),
        },
        "maxTrees": 5,
        "source": source,
    })
}

/// A dashboard with one panel, whose text names no graph.
pub(super) fn dashboard(id: &str, scope: &str, visibility: &str) -> J {
    let mut board = json!({
        "version": 1, "id": id, "title": id, "scope": scope, "visibility": visibility,
        "panels": [{
            "id": "text", "title": "Notes", "kind": "text",
            "grid": { "x": 0, "y": 0, "w": 12, "h": 4 }, "options": { "content": "notes" },
        }],
    });
    if scope == "dataset" {
        board["defaultDataset"] = "canary".into();
    }
    board
}

/// The statuses of a `PUT` and a `DELETE` of one dashboard for each caller. A dataset that a
/// caller has no access to answers `404`, as one that does not exist does.
type Changes = [&'static [(&'static str, u16)]; 2];

/// `board1` has an alert route, which a shared write keeps and only the administrator of the
/// server may remove. The administrator of the server sends no `PUT`, which would remove it.
const SERVER_ALERT: Changes = [
    &[
        ("", 401),
        ("cpublic", 403),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 403),
        ("cadmin", 403),
        ("cboards", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 403),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 403),
        ("cadmin", 403),
        ("cboards", 403),
        ("alice", 204),
    ],
];

const DATASET_ALERT: Changes = [
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 200),
        ("cboards", 404),
        ("cadmin", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 403),
        ("cboards", 404),
        ("cadmin", 403),
        ("alice", 204),
    ],
];

/// A shared dashboard without an alert needs `dashboard:write` on the server or `write` on
/// the dataset. The first caller who may delete it does, and the next ones find none.
const SERVER_SHARED: Changes = [
    &[
        ("", 401),
        ("cpublic", 403),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 403),
        ("cadmin", 403),
        ("cboards", 200),
        ("alice", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 403),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 403),
        ("cadmin", 403),
        ("cboards", 204),
        ("alice", 404),
    ],
];

const DATASET_SHARED: Changes = [
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 200),
        ("cboards", 404),
        ("cadmin", 200),
        ("alice", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 403),
        ("ctriple", 403),
        ("cwriter", 204),
        ("cboards", 404),
        ("cadmin", 404),
        ("alice", 404),
    ],
];

/// Everyone who reads the list saves and deletes their own private dashboards.
const SERVER_PRIVATE: Changes = [
    &[
        ("", 401),
        ("cpublic", 200),
        ("cgraph", 200),
        ("ctriple", 200),
        ("cwriter", 200),
        ("cadmin", 200),
        ("cboards", 200),
        ("alice", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 204),
        ("cgraph", 204),
        ("ctriple", 204),
        ("cwriter", 204),
        ("cadmin", 204),
        ("cboards", 204),
        ("alice", 204),
    ],
];

const DATASET_PRIVATE: Changes = [
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 200),
        ("ctriple", 200),
        ("cwriter", 200),
        ("cboards", 404),
        ("cadmin", 200),
        ("alice", 200),
    ],
    &[
        ("", 401),
        ("cpublic", 404),
        ("cgraph", 204),
        ("ctriple", 204),
        ("cwriter", 204),
        ("cboards", 404),
        ("cadmin", 204),
        ("alice", 204),
    ],
];

/// The rows of the dashboards under `base`, with the statuses of the changes to the one with
/// an alert, to a shared one without and to a private one.
fn dashboards(
    routes: [&'static str; 3],
    base: &str,
    scope: &str,
    [alert, shared, private]: [Changes; 3],
) -> [Row; 4] {
    let [list, one, versions] = routes;
    let change = |row: Row, id: &str, visibility: &str, [put, delete]: Changes| {
        let body = dashboard(id, scope, visibility).to_string();
        let uri = format!("{base}/{id}");
        row.send("PUT", &uri, JSON, &body)
            .answers(put)
            .send("DELETE", &uri, "", "")
            .answers(delete)
    };
    let changes = on(one, "PUT DELETE", Acl::Plain);
    let changes = change(changes, "board1", scope, alert);
    let changes = change(changes, "shared", scope, shared);
    [
        on(list, "GET", Acl::Plain).get([base]),
        // the administrator of the server sees where the alerts go
        on(one, "GET", Acl::View).get([format!("{base}/board1")]),
        on(versions, "GET", Acl::Plain).get([format!("{base}/board1/versions")]),
        change(changes, "own", "private", private),
    ]
}

/// The rows cover [`ROUTES`]. A route whose methods differ in access has a row
/// for each class.
pub(super) fn matrix() -> Vec<Row> {
    use Acl::*;
    let (doc, doc1) = (enc(DOC), enc(&format!("{NS}doc1")));
    let ols = enc(&doc);
    let term = format!("/ols4/api/ontologies/pubres/terms/{ols}");
    let knows = format!("{NS}knows");
    let by_friend = json!({"within": {"class": DOC}, "by": {"property": knows}});
    let by_members = json!({"within": {"class": DOC}, "by": "members"});
    let facets = json!({
        "within": {"class": DOC},
        "facets": [{"property": knows}, {"property": SALARY}],
        "candidates": true,
    });
    let projection = json!({"projection": {"predicates": [knows]}});
    let wcc = json!({"algorithm": "wcc", "projection": {"predicates": [knows]}});
    let mut rows = vec![
        on("/", "GET", Elsewhere),
        on("/ui", "GET", Elsewhere),
        on("/ui/", "GET", Elsewhere),
        on("/ui/{*path}", "GET", Elsewhere),
        on("/$/ping", "GET POST", Open),
        on("/api/v1/server/live", "GET", Open),
        on("/api/v1/auth/me", "GET", Open),
        on("/.well-known/oauth-protected-resource", "GET", Unmet),
        on("/.well-known/oauth-protected-resource/mcp", "GET", Unmet),
        on("/api/v1/openapi.json", "GET", Open),
        on("/api/v1/openapi.yaml", "GET", Open),
        on("/api/v1/tools/skos/shapes", "GET", Open),
        on("/$/server", "GET POST", Open),
        on("/$/status", "GET", Open),
        on("/api/v1/server", "GET", Open),
        on("/api/v1/server/instances", "GET", Open),
        on("/$/metrics", "GET", Above),
        on("/api/v1/server/metrics", "GET", Above),
        on("/api/v1/server/memory", "GET", Above),
        on("/api/v1/server/ready", "GET", Open),
        on("/api/v1/datasets/{ds}/ready", "GET", Plain),
        on("/api/v1/server/health/primary", "GET", Open),
        on("/api/v1/server/health/replica", "GET", Open),
        on("/api/v1/server/health/read", "GET", Open),
        on("/api/v1/datasets/{ds}/replication", "GET", Whole),
        on("/api/v1/datasets/{ds}/replication/commits", "GET", Whole),
        on("/api/v1/datasets/{ds}/replication/captures", "POST", Whole),
        on(
            "/api/v1/datasets/{ds}/replication/captures/{id}",
            "GET DELETE",
            Whole,
        ),
        on(
            "/api/v1/datasets/{ds}/replication/captures/{id}/files/{*path}",
            "GET",
            Whole,
        ),
        on("/api/v1/datasets/{ds}/replication/promote", "POST", Above),
        on("/api/v1/datasets/{ds}/replication/demote", "POST", Above),
        on("/api/v1/datasets/{ds}/replication/follow", "POST", Above),
        on("/api/v1/datasets/{ds}/replication/pause", "POST", Above),
        on("/api/v1/datasets/{ds}/replication/resume", "POST", Above),
        on("/api/v1/datasets/{ds}/replication/reseed", "POST", Above),
        on("/$/datasets", "GET", Open),
        on("/api/v1/datasets", "GET", Open),
        on("/$/datasets", "POST", Above),
        on("/api/v1/datasets", "POST", Above),
        on("/$/datasets/{ds}", "GET", Plain),
        on("/api/v1/datasets/{ds}", "GET", Plain),
        on("/$/datasets/{ds}", "POST DELETE", Above),
        on("/api/v1/datasets/{ds}", "DELETE", Above),
        on("/api/v1/datasets/{ds}/clone", "POST", Above),
        on("/api/v1/datasets/{ds}/archive", "GET", Above),
        on("/api/v1/datasets/{ds}", "PATCH", Above),
        on("/$/stats/{ds}", "GET POST", Whole),
        on("/api/v1/datasets/{ds}/stats", "GET", Whole),
        on("/$/stats", "GET POST", Open),
        on("/api/v1/server/stats", "GET", Open),
        on("/$/backups-list", "GET POST", Open),
        on("/api/v1/server/dumps", "GET", Open),
        on("/$/validate/query", "GET POST", Open).get(["/$/validate/query?query=ASK%7B%7D"]),
        on("/api/v1/tools/validate/query", "GET POST", Open)
            .get(["/api/v1/tools/validate/query?query=ASK%7B%7D"]),
        on("/$/validate/update", "GET POST", Open).get(["/$/validate/update?update=CLEAR%20ALL"]),
        on("/api/v1/tools/validate/update", "GET POST", Open)
            .get(["/api/v1/tools/validate/update?update=CLEAR%20ALL"]),
        on("/$/validate/iri", "GET POST", Open).get(["/$/validate/iri?iri=urn:x"]),
        on("/api/v1/tools/validate/iri", "GET POST", Open)
            .get(["/api/v1/tools/validate/iri?iri=urn:x"]),
        on("/$/validate/data", "GET POST", Open)
            .get(["/$/validate/data?data=%3Curn:a%3E%20%3Curn:b%3E%201%20."]),
        on("/api/v1/tools/validate/data", "GET POST", Open)
            .get(["/api/v1/tools/validate/data?data=%3Curn:a%3E%20%3Curn:b%3E%201%20."]),
        on("/$/validate/langtag", "GET POST", Open).get(["/$/validate/langtag?lang=en"]),
        on("/api/v1/tools/validate/langtag", "GET POST", Open)
            .get(["/api/v1/tools/validate/langtag?lang=en"]),
        on("/api/v1/datasets/{ds}/schema", "GET", View).get(schema("")),
        on("/api/v1/datasets/{ds}/schema/classes", "GET", View).get(schema("/classes")),
        on("/api/v1/datasets/{ds}/schema/predicates", "GET", View).get(schema("/predicates")),
        on("/api/v1/datasets/{ds}/schema/shapes", "GET", View).get(schema("/shapes")),
        on("/api/v1/datasets/{ds}/schema/constraints", "GET", Plain).get(schema("/constraints")),
        on("/api/v1/datasets/{ds}/schema/profiles", "GET", View).get(schema("/profiles")),
        on("/api/v1/datasets/{ds}/schema/diff", "GET", View).get(
            ["", "&graph=union"].map(|g| format!("/api/v1/datasets/canary/schema/diff?from=1{g}")),
        ),
        on("/api/v1/datasets/{ds}/ontology", "GET", Plain).get(ontology("")),
        on("/api/v1/datasets/{ds}/ontology/axioms", "GET", View).get(ontology("/axioms")),
        on("/api/v1/datasets/{ds}/ontology/axioms", "POST", Write),
        on("/api/v1/datasets/{ds}/ontology/entities", "GET", View).get(ontology("/entities")),
        on("/api/v1/datasets/{ds}/ontology/entity", "GET", Plain)
            .get(ontology(&format!("/entity?iri={doc}")))
            .get(ontology(&format!("/entity?iri={doc1}"))),
        on("/api/v1/datasets/{ds}/ontology/entity", "DELETE", Write),
        on("/api/v1/datasets/{ds}/ontology/check", "POST", View).ontology("check", json!({})),
        on("/api/v1/datasets/{ds}/ontology/classify", "POST", Plain)
            .ontology("classify", json!({})),
        on("/api/v1/datasets/{ds}/ontology/guards", "POST", View).ontology("guards", json!({})),
        on("/api/v1/datasets/{ds}/ontology/module", "POST", Plain)
            .ontology("module", json!({"seed": [DOC]})),
        on("/api/v1/datasets/{ds}/ontology/parse", "POST", Plain)
            .ontology(
                "parse",
                json!({"text": "Doc and Report", "as": "classExpression"}),
            )
            .ontology(
                "parse",
                json!({"text": "'fox ZQGRAPHA class'", "as": "classExpression"}),
            ),
        on("/api/v1/datasets/{ds}/ontology/dl-query", "POST", Plain)
            .ontology("dl-query", json!({"expression": format!("<{DOC}>")})),
        on("/api/v1/datasets/{ds}/ontology/diff", "GET", View).get(ontology("/diff?from=1")),
        on("/api/v1/datasets/{ds}/ontology/iri-policy", "GET", Plain).get(ontology("/iri-policy")),
        on("/api/v1/datasets/{ds}/ontology/search", "GET", View).get(ontology("/search?q=fox")),
        on("/api/v1/datasets/{ds}/ontology/hierarchy", "GET", Plain)
            .get(ontology("/hierarchy"))
            .get(ontology(&format!("/hierarchy?iri={doc}")))
            .get(ontology(&format!("/hierarchy?about={doc}"))),
        on("/api/v1/datasets/{ds}/ontology/individuals", "GET", View)
            .get(ontology("/individuals"))
            .get(ontology(&format!("/individuals?class={doc}"))),
        on(
            "/api/v1/datasets/{ds}/ontology/classification",
            "GET",
            Plain,
        )
        .get(ontology("/classification")),
        on("/api/v1/datasets/{ds}/ontology/term", "GET", View)
            .get(ontology(&format!("/term?iri={doc}")))
            .get(ontology(&format!("/term?iri={doc1}"))),
        on("/api/v1/datasets/{ds}/ontology/imports", "GET", Plain).get(ontology("/imports")),
        on("/api/v1/datasets/{ds}/ontology/imports", "PATCH", Above),
        on(
            "/api/v1/datasets/{ds}/ontology/imports/catalog",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/ontology/imports/fetch",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/ontology/patterns/preview",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/ontology/patterns/apply",
            "POST",
            Write,
        ),
        on(
            "/api/v1/datasets/{ds}/ontology/coedit/presence",
            "GET",
            Plain,
        )
        .get([format!(
            "/api/v1/datasets/canary/ontology/coedit/presence?entity={doc}"
        )]),
        on(
            "/api/v1/datasets/{ds}/ontology/coedit/presence",
            "POST DELETE",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/ontology/coedit/stream", "GET", Plain).get([format!(
            "/api/v1/datasets/canary/ontology/coedit/stream?entity={doc}"
        )]),
        on("/api/v1/datasets/{ds}/graph/groups", "POST", View)
            .over_graphs("/api/v1/datasets/canary/graph/groups", by_friend)
            .over_graphs("/api/v1/datasets/canary/graph/groups", by_members),
        on("/api/v1/datasets/{ds}/graph/facets", "POST", View)
            .over_graphs("/api/v1/datasets/canary/graph/facets", facets),
        on("/api/v1/datasets/{ds}/forms", "GET", Plain).get([
            format!("/api/v1/datasets/canary/forms?focus={doc1}"),
            format!("/api/v1/datasets/canary/forms?class={doc}"),
        ]),
        on("/api/v1/datasets/{ds}/forms/check", "POST", Unmet),
        on("/api/v1/datasets/{ds}/forms/save", "POST", Unmet),
        on("/$/compact/{ds}", "POST", Above),
        on("/api/v1/datasets/{ds}/compact", "POST", Above),
        on("/$/backup/{ds}", "POST", Above),
        on("/$/backups/{ds}", "POST", Above),
        on("/api/v1/datasets/{ds}/dumps", "POST", Above),
        on("/api/v1/datasets/{ds}/reasoning", "GET", Whole),
        on("/api/v1/datasets/{ds}/reasoning", "POST DELETE", Above),
        on("/api/v1/datasets/{ds}/reasoning/diagnostics", "GET", Whole),
        on("/api/v1/datasets/{ds}/reasoning/explain", "POST", View)
            .json(
                "/api/v1/datasets/canary/reasoning/explain",
                explained("materialized"),
            )
            .json(
                "/api/v1/datasets/canary/reasoning/explain",
                explained("demand"),
            ),
        on("/api/v1/datasets/{ds}/reasoning/diff", "GET", View)
            .get(["/api/v1/datasets/canary/reasoning/diff?from=1"]),
        on("/api/v1/datasets/{ds}/reasoning/justify", "POST", Plain)
            .json(
                "/api/v1/datasets/canary/reasoning/justify",
                json!({"class": DOC, "profile": "owl-rl"}),
            )
            .json(
                "/api/v1/datasets/canary/reasoning/justify",
                json!({"classes": "all", "profile": "owl-rl"}),
            ),
        on("/api/v1/server/queries", "GET", Open),
        on("/api/v1/server/queries/{id}", "GET DELETE", Unmet),
        on("/$/tasks", "GET", Open),
        on("/api/v1/server/tasks", "GET", Open),
        on("/$/tasks/{id}", "GET", Unmet),
        on("/api/v1/server/tasks/{id}", "GET", Unmet),
        on("/api/v1/server/tasks/{id}/cancel", "POST", Unmet),
        on("/api/v1/datasets/{ds}/cache/evictions", "POST", Above),
        on("/api/v1/datasets/{ds}/indexes/text", "GET", Whole),
        on("/api/v1/datasets/{ds}/indexes/text", "PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/indexes/text/rebuild", "POST", Above),
        on("/api/v1/datasets/{ds}/indexes/geo", "GET", Whole),
        on("/api/v1/datasets/{ds}/indexes/geo", "PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/indexes/geo/rebuild", "POST", Above),
        on("/api/v1/tools/geo/convert", "POST", Open),
        on("/api/v1/datasets/{ds}/evidence/detach", "POST", Above),
        on(
            "/api/v1/datasets/{ds}/evidence/identities/rebuild",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/evidence/reauthenticate",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/evidence/projections/reconcile",
            "POST",
            Above,
        ),
        on("/api/v1/datasets/{ds}/evidence/holds", "GET POST", Above),
        on("/api/v1/datasets/{ds}/evidence/holds/{id}", "DELETE", Above),
        on("/api/v1/datasets/{ds}/jobs", "GET", Plain),
        on("/api/v1/datasets/{ds}/jobs", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/claim", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/recover", "POST", Above),
        on("/api/v1/datasets/{ds}/jobs/deliveries", "GET", Above),
        on("/api/v1/datasets/{ds}/jobs/deliveries/{id}", "POST", Above),
        on("/api/v1/datasets/{ds}/jobs/recurring", "GET", Above),
        on(
            "/api/v1/datasets/{ds}/jobs/recurring/{name}",
            "PUT POST DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/jobs/{id}", "GET", Unmet),
        on("/api/v1/datasets/{ds}/jobs/{id}/renew", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/{id}/publish", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/{id}/fail", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/{id}/cancel", "POST", Write),
        on("/api/v1/datasets/{ds}/jobs/{id}/retry", "POST", Write),
        on(
            "/api/v1/datasets/{ds}/git-sync/remotes/{remote}/sync",
            "POST",
            Write,
        ),
        on(
            "/api/v1/datasets/{ds}/git-sync/remotes/{remote}/runs/{id}",
            "GET",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/git-sync/webhook/{remote}",
            "POST",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/stored-queries", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/query-suggestions",
            "GET DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/query-suggestions", "POST", Unmet),
        on("/api/v1/datasets/{ds}/memory/inbox", "GET", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/memory/review/{name}",
            "GET",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/memory/promote", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/reject", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/relink", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/edit", "POST", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/memory/consolidate",
            "POST",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/memory/retention", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/maintenance", "GET", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/ai/ingestions/profiles",
            "GET",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/ingestions/profiles/{name}",
            "GET PUT DELETE",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/ai/ingestions", "GET POST", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/ai/ingestions/{task}",
            "GET DELETE",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/ingestions/{task}/confirm",
            "POST",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/ingestions/{task}/approve",
            "POST",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/ai/graphrag", "GET", Elsewhere),
        on("/api/v1/datasets/{ds}/ai/graphrag/build", "POST", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/refresh",
            "POST",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/confirm",
            "POST",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/communities",
            "GET",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/community",
            "GET",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/memberships",
            "POST",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/review",
            "POST",
            Elsewhere,
        ),
        on(
            "/api/v1/datasets/{ds}/ai/graphrag/migrate",
            "POST",
            Elsewhere,
        ),
        on("/api/v1/server/settings", "GET", Above),
        on("/api/v1/datasets/{ds}/settings", "GET", Plain),
        on("/api/v1/datasets/{ds}/settings/history", "GET", Above),
        on(
            "/api/v1/datasets/{ds}/settings/aggregate-errors",
            "GET",
            Plain,
        ),
        on(
            "/api/v1/datasets/{ds}/settings/aggregate-errors",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/assistant", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/assistant",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/backup", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/backup",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/compaction", "GET", Whole),
        on(
            "/api/v1/datasets/{ds}/settings/compaction",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/cypher", "GET", Plain),
        on("/api/v1/datasets/{ds}/settings/cypher", "PUT", Above),
        on("/api/v1/datasets/{ds}/settings/describe", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/describe",
            "PUT DELETE",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/settings/evidence",
            "GET PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/forms", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/forms",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/gate", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/gate",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/git-sync", "GET PUT", Above),
        on("/api/v1/datasets/{ds}/settings/graphrag", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/graphrag",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/index", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/index",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/ingest", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/ingest",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/jobs", "GET PUT", Above),
        on("/api/v1/datasets/{ds}/settings/memory", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/memory",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/ontology-auto", "GET", Plain).get(
            ["", "?graph=urn:public:graph", "?graph=urn:secret:graph"]
                .map(|q| format!("/api/v1/datasets/canary/settings/ontology-auto{q}")),
        ),
        on(
            "/api/v1/datasets/{ds}/settings/ontology-auto",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/paths", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/paths",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/prefixes", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/prefixes",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/quota", "GET", Whole),
        on("/api/v1/datasets/{ds}/settings/quota", "PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/settings/rdfs", "GET", Whole),
        on("/api/v1/datasets/{ds}/settings/rdfs", "PUT DELETE", Above),
        on(
            "/api/v1/datasets/{ds}/settings/reason-auto",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/reason-query", "GET", Whole),
        on(
            "/api/v1/datasets/{ds}/settings/reason-query",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/replication", "GET", Whole),
        on("/api/v1/datasets/{ds}/settings/retention", "GET", Whole),
        on("/api/v1/datasets/{ds}/settings/retention", "PUT", Above),
        on(
            "/api/v1/datasets/{ds}/settings/service-cache",
            "GET PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/temporal", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/temporal",
            "PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/settings/validation", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/settings/validation",
            "PUT DELETE",
            Above,
        ),
        on(
            "/api/v1/server/settings/{kind}",
            "GET PUT PATCH DELETE",
            Above,
        ),
        on("/api/v1/server/secrets", "GET", Above),
        on("/api/v1/server/secrets/rotate", "POST PUT DELETE", Above),
        on("/api/v1/server/secrets/{name}", "PUT DELETE", Above),
        on("/api/v1/server/notifications", "GET", Above),
        on("/api/v1/server/notifications/test/{channel}", "POST", Above),
        on("/api/v1/server/watches", "GET POST", Plain)
            .json(
                "/api/v1/server/watches",
                json!({"dataset": "canary", "graph": PUBLIC, "entity": DOC}),
            )
            .json(
                "/api/v1/server/watches",
                json!({"dataset": "canary", "graph": SECRET, "entity": DOC}),
            ),
        on("/api/v1/server/watches/{id}", "DELETE", Unmet),
        on("/api/v1/server/watches/{id}/matches", "GET", Unmet),
        on("/api/v1/server/watches/{id}/seen", "POST", Unmet),
        on("/api/v1/server/catalog/resources", "GET", View).get([
            "/api/v1/server/catalog/resources",
            "/api/v1/server/catalog/resources?format=turtle",
        ]),
        on("/api/v1/server/catalog/resources", "POST", Open),
        on("/api/v1/server/catalog/resources/{id}", "GET", View)
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}")))
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}?format=turtle"))),
        on("/api/v1/server/catalog/resources/{id}", "PUT DELETE", Unmet),
        on(
            "/api/v1/server/catalog/resources/{id}/versions",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}",
            "DELETE",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/acceptance",
            "POST DELETE",
            Unmet,
        ),
        on("/api/v1/server/catalog/resources/{id}/license", "GET", View)
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}/license"))),
        on("/api/v1/server/catalog/resources/{id}/notice", "GET", View)
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}/notice"))),
        on("/api/v1/server/catalog/resources/{id}/header", "GET", View)
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}/header"))),
        on(
            "/api/v1/server/catalog/resources/{id}/recipes",
            "GET",
            Plain,
        )
        .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}/recipes"))),
        on(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/install",
            "POST",
            Above,
        ),
        on("/api/v1/server/catalog/grants", "GET PUT", Above),
        on("/api/v1/server/catalog/resources/{id}/usage", "GET", Plain)
            .get(CATALOG.map(|r| format!("/api/v1/server/catalog/resources/{r}/usage"))),
        on("/api/v1/server/catalog/resources/{id}/check", "POST", Unmet),
        on(
            "/api/v1/server/catalog/resources/{id}/schedule",
            "GET PUT",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/fetch",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/pin",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/mirror",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/retire",
            "POST",
            Unmet,
        ),
        on("/api/v1/server/catalog/sources", "GET", Plain),
        on("/api/v1/server/catalog/sources/storage", "GET", Above),
        on("/api/v1/server/catalog/sources/plan", "POST", Unmet),
        on("/api/v1/server/catalog/sources/harvest", "POST", Above),
        on("/api/v1/server/catalog/sources/probe", "POST", Above),
        on("/api/v1/server/catalog/registries", "GET", Plain)
            .get(["/api/v1/server/catalog/registries"]),
        on("/api/v1/datasets/{ds}/catalog/load", "POST", Write),
        on(
            "/api/v1/datasets/{ds}/catalog/manifests/{commit}",
            "GET",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/catalog/manifests/{commit}/reload",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/recipe",
            "GET",
            Unmet,
        ),
        on(
            "/api/v1/server/catalog/resources/{id}/versions/{version}/lock",
            "GET POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/versions/{version}/bundle",
            "POST",
            Write,
        ),
        on(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/versions/{version}/lock/propose",
            "POST",
            Write,
        ),
        on(
            "/api/v1/datasets/{ds}/catalog/resources/{id}/mint",
            "POST",
            Above,
        ),
        on("/ld", "GET", Plain).get([format!("/ld?iri={doc}")]),
        on("/ld/doc", "GET", View)
            .get([format!("/ld/doc?iri={doc}"), format!("/ld/doc?iri={doc1}")]),
        on("/ld/search", "GET", Open).get(["/ld/search?q=fox"]),
        on("/ld/resources/{id}/doc", "GET", View)
            .get(CATALOG.map(|r| format!("/ld/resources/{r}/doc"))),
        on("/api/v1/datasets/{ds}/ontology/doc", "GET", View).get(ontology("/doc")),
        on("/ols4/api", "GET", Plain),
        on("/ols4/api/search", "GET", View).get(["/ols4/api/search?q=fox"]),
        on("/ols4/api/select", "GET", View).get(["/ols4/api/select?q=fox"]),
        on("/ols4/api/suggest", "GET", View).get(["/ols4/api/suggest?q=fox"]),
        on("/ols4/api/ontologies", "GET", Plain),
        on("/ols4/api/ontologies/{id}", "GET", Plain)
            .get(CATALOG.map(|r| format!("/ols4/api/ontologies/{r}"))),
        on("/ols4/api/ontologies/{id}/terms", "GET", View)
            .get(CATALOG.map(|r| format!("/ols4/api/ontologies/{r}/terms"))),
        on("/ols4/api/ontologies/{id}/terms/{iri}", "GET", Plain)
            .get(CATALOG.map(|r| format!("/ols4/api/ontologies/{r}/terms/{ols}"))),
        on(
            "/ols4/api/ontologies/{id}/terms/{iri}/{relation}",
            "GET",
            View,
        )
        .get(["children", "descendants", "parents"].map(|x| format!("{term}/{x}")))
        .get(CATALOG.map(|r| format!("/ols4/api/ontologies/{r}/terms/{ols}/children"))),
        on("/ld/ns/{prefix}", "GET", Unmet).get(["/ld/ns/ex", "/ld/ns/hid"]),
        on("/ld/ns/{prefix}/", "GET", Unmet),
        on("/ld/ns/{prefix}/{*local}", "GET", Plain).get([
            "/ld/ns/ex/Doc",
            "/ld/ns/ex/doc1",
            "/ld/ns/hid/Doc",
        ]),
        on("/api/v1/datasets/{ds}/ai/asks", "GET DELETE", Plain),
        on("/api/v1/datasets/{ds}/ai/asks", "POST", MethodElsewhere),
        on("/api/v1/datasets/{ds}/ai/asks/{id}/feedback", "POST", Unmet),
        on("/api/v1/datasets/{ds}/stored-queries/{name}", "GET", Plain)
            .get(["/api/v1/datasets/canary/stored-queries/q1"]),
        on(
            "/api/v1/datasets/{ds}/stored-queries/{name}",
            "PUT DELETE",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/stored-queries/{name}/versions",
            "GET",
            Plain,
        )
        .get(["/api/v1/datasets/canary/stored-queries/q1/versions"]),
        on(
            "/api/v1/datasets/{ds}/stored-queries/{name}/run",
            "GET",
            View,
        )
        .get(["/api/v1/datasets/canary/stored-queries/q1/run"]),
        on(
            "/api/v1/datasets/{ds}/stored-queries/{name}/run",
            "POST",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/mappings", "GET", Plain),
        on("/api/v1/datasets/{ds}/mappings/{name}", "GET", Unmet),
        on("/api/v1/datasets/{ds}/mappings/{name}", "PUT DELETE", Above),
        on(
            "/api/v1/datasets/{ds}/mappings/{name}/versions",
            "GET",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/mappings/{name}/run", "POST", Write),
        on("/api/v1/datasets/{ds}/views", "GET", View).publishes(DEFINITION),
        on("/api/v1/datasets/{ds}/views/{name}", "GET", View)
            .get(["/api/v1/datasets/canary/views/v1"])
            .publishes(DEFINITION),
        on("/api/v1/datasets/{ds}/views/{name}", "PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/view-explain", "POST", Plain)
            .json(
                "/api/v1/datasets/canary/view-explain",
                json!({"query": QUERIES[1]}),
            )
            .json(
                "/api/v1/datasets/canary/view-explain",
                json!({"query": QUERIES[7]}),
            )
            .json(
                "/api/v1/datasets/canary/view-explain",
                json!({"storedQuery": "q1"}),
            ),
        on("/api/v1/datasets/{ds}/dashboard-query", "POST", View).dashboard_targets(&QUERIES[..4]),
        on("/api/v1/dashboards/validate", "POST", Plain).json(
            "/api/v1/dashboards/validate",
            dashboard("board1", "server", "server"),
        ),
        on("/api/v1/datasets/{ds}/views/{name}/rebuild", "POST", Above),
        on("/api/v1/datasets/{ds}/view-graphs", "GET", Above),
        on(
            "/api/v1/datasets/{ds}/view-graphs/declassify",
            "POST",
            Above,
        ),
        on("/api/v1/datasets/{ds}/live", "GET", View)
            .get(["/api/v1/datasets/canary/live?view=v1"])
            .queries("/api/v1/datasets/canary/live", &QUERIES[..2]),
        on("/api/v1/datasets/{ds}/live/ws", "GET", Unmet),
        on("/api/v1/datasets/{ds}/algorithms/runs", "POST", View)
            .over_graphs("/api/v1/datasets/canary/algorithms/runs", wcc),
        on("/api/v1/datasets/{ds}/algorithms/export", "POST", View)
            .over_graphs("/api/v1/datasets/canary/algorithms/export", projection),
        on("/api/v1/datasets/{ds}/algorithms/projections", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/algorithms/projections/{name}",
            "GET",
            Plain,
        )
        .get(["/api/v1/datasets/canary/algorithms/projections/p1"]),
        on(
            "/api/v1/datasets/{ds}/algorithms/projections/{name}",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/commits", "GET", Plain),
        on("/api/v1/datasets/{ds}/commits/timeline", "GET", Plain),
        on("/api/v1/datasets/{ds}/commits/{reference}", "GET", Plain)
            .get(["2", "3", "4", "head"].map(|c| format!("/api/v1/datasets/canary/commits/{c}"))),
        on("/api/v1/datasets/{ds}/branches", "GET", Plain).publishes(DISK_BYTES),
        on("/api/v1/datasets/{ds}/branches", "POST", Unmet),
        on("/api/v1/datasets/{ds}/branches", "PATCH", Above),
        on("/api/v1/datasets/{ds}/branches/{name}", "GET", Plain)
            .get([
                "/api/v1/datasets/canary/branches/main",
                "/api/v1/datasets/canary/branches/b1",
            ])
            .publishes(DISK_BYTES),
        on("/api/v1/datasets/{ds}/branches/{name}", "PATCH", Write),
        on("/api/v1/datasets/{ds}/branches/{name}", "DELETE", Above),
        on(
            "/api/v1/datasets/{ds}/branches/{name}/relink",
            "POST",
            Above,
        ),
        on("/api/v1/datasets/{ds}/branches/{name}/gate", "GET", Whole),
        on("/api/v1/datasets/{ds}/branches/{name}/gate", "PUT", Above),
        on(
            "/api/v1/datasets/{ds}/branches/{name}/gate/runs",
            "GET",
            Whole,
        ),
        on("/api/v1/datasets/{ds}/vocabularies", "GET", Plain),
        on(
            "/api/v1/datasets/{ds}/vocabularies/{id}",
            "GET PUT DELETE",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/merge-requests", "GET", Plain),
        on("/api/v1/datasets/{ds}/merge-requests", "POST", Unmet),
        on("/api/v1/datasets/{ds}/change-requests", "GET", Plain),
        on("/api/v1/datasets/{ds}/change-requests", "POST", Unmet),
        on(
            "/api/v1/datasets/{ds}/merge-requests/{id}",
            "GET PATCH",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/change-requests/{id}",
            "GET PATCH",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/merge-requests/{id}/reviews",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/change-requests/{id}/reviews",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/merge-requests/{id}/merge",
            "POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/change-requests/{id}/merge",
            "POST",
            Unmet,
        ),
        on("/api/v1/datasets/{ds}/merge", "POST", Unmet),
        on("/api/v1/datasets/{ds}/revert", "POST", Unmet),
        on("/api/v1/datasets/{ds}/cherry-pick", "POST", Unmet),
        on("/api/v1/datasets/{ds}/commit-graph", "GET", Plain),
        on("/api/v1/datasets/{ds}/indexes/vector", "GET", Whole),
        on("/api/v1/datasets/{ds}/indexes/vector/{name}", "GET", Whole),
        on(
            "/api/v1/datasets/{ds}/indexes/vector/{name}",
            "PUT DELETE",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/rebuild",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/reembed",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/recall",
            "POST",
            Whole,
        ),
        on(
            "/api/v1/datasets/{ds}/indexes/vector/{name}/projection",
            "GET POST",
            Unmet,
        ),
        on(
            "/api/v1/datasets/{ds}/indexes/vector-projections",
            "GET",
            Plain,
        ),
        on("/api/v1/datasets/{ds}/snapshots", "GET", Plain),
        on("/api/v1/datasets/{ds}/snapshots", "POST", Above),
        on("/api/v1/datasets/{ds}/snapshots/{name}", "GET", Plain)
            .get(["/api/v1/datasets/canary/snapshots/s1"]),
        on("/api/v1/datasets/{ds}/snapshots/{name}", "DELETE", Above),
        on(
            "/api/v1/datasets/{ds}/snapshots/{name}/rebase",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/snapshots/{name}/text",
            "PUT DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/validation/timeline", "GET", Whole),
        on(
            "/api/v1/datasets/{ds}/validation/results",
            "GET POST",
            Whole,
        ),
        on("/api/v1/datasets/{ds}/validation/backfill", "POST", Above),
        on("/api/v1/datasets/{ds}/validation/introduced", "POST", Whole),
        on("/api/v1/datasets/{ds}/tiering", "GET", Whole),
        on("/api/v1/tools/format", "POST", Open),
        on("/api/v1/tools/lint", "POST", Open),
        on("/mcp", "GET POST DELETE", Elsewhere),
        on("/api/v1/server/models", "GET", Above),
        on("/api/v1/server/models/{name}/test", "POST", Above),
        on("/api/v1/server/models/usage", "GET", Above),
        on("/api/v1/server/backups/repositories", "GET", Open),
        on("/api/v1/server/backups/repositories", "POST", Above),
        on(
            "/api/v1/server/backups/repositories/{repo}",
            "GET PUT DELETE",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/protected/{backup}",
            "GET",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/protected/{backup}/check",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/protected/{backup}/restore",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/test",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/verify",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/backups",
            "GET POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/copy",
            "POST",
            Above,
        ),
        on("/api/v1/server/backups", "POST", Above),
        on(
            "/api/v1/server/backups/repositories/{repo}/gc",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/locks",
            "GET",
            Above,
        ),
        on(
            "/api/v1/server/backups/repositories/{repo}/locks/{id}",
            "DELETE",
            Above,
        ),
        on("/api/v1/datasets/{ds}/backups", "GET", Whole),
        on("/api/v1/datasets/{ds}/backups", "POST", Above),
        on(
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}",
            "GET",
            Whole,
        ),
        on(
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}",
            "DELETE",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/restore",
            "POST",
            Above,
        ),
        on(
            "/api/v1/datasets/{ds}/backups/{repo}/{backup}/verify",
            "POST",
            Above,
        ),
        on("/api/v1/server/backups/policies", "GET POST", Above),
        on("/api/v1/server/backups/policies/preview", "POST", Above),
        on(
            "/api/v1/server/backups/policies/{policy}",
            "GET PUT DELETE",
            Above,
        ),
        on(
            "/api/v1/server/backups/policies/{policy}/run",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/policies/{policy}/retention",
            "POST",
            Above,
        ),
        on(
            "/api/v1/server/backups/policies/{policy}/runs",
            "GET",
            Above,
        ),
        on("/api/v1/auth/config", "GET", Open),
        on("/api/v1/auth/login", "POST", Open),
        on("/api/v1/auth/logout", "POST", Open),
        on("/api/v1/auth/oidc/login", "GET", Unmet),
        on("/api/v1/auth/oidc/callback", "GET", Unmet),
        on("/api/v1/auth/oidc/backchannel-logout", "POST", Unmet),
        on("/api/v1/auth/oidc/frontchannel-logout", "GET", Unmet),
        on("/api/v1/auth/tokens", "GET POST", Plain),
        on("/api/v1/auth/tokens", "DELETE", Above),
        on("/api/v1/auth/tokens/{id}", "DELETE", Unmet),
        on("/api/v1/auth/device", "POST", Open),
        on("/api/v1/auth/device/{user_code}", "GET", Above),
        on("/api/v1/auth/device/{user_code}/approve", "POST", Above),
        on("/api/v1/auth/device/{user_code}/deny", "POST", Above),
        on("/api/v1/auth/cli/authorize", "POST", Above),
        on("/api/v1/auth/token", "POST", Open),
        on("/{ds}", "GET", View)
            .queries("/canary", &QUERIES[..4])
            .get(["/canary"]),
        on("/{ds}", "HEAD", Plain),
        on("/{ds}", "POST", Write),
        on("/{ds}", "PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/sparql", "GET POST", View)
            .queries("/api/v1/datasets/canary/sparql", &QUERIES)
            .get([
                "/api/v1/datasets/canary/sparql",
                "/api/v1/datasets/canary/sparql?query=SELECT%20*%20%7B%20%3Fs",
            ])
            .get([format!(
                "/api/v1/datasets/canary/sparql?at=4&query={}",
                enc(QUERIES[1])
            )])
            .send(
                "POST",
                "/api/v1/datasets/canary/sparql",
                SPARQL_QUERY,
                QUERIES[1],
            ),
        on("/{ds}/sparql", "GET POST", View)
            .queries("/canary/sparql", &QUERIES)
            .get([
                "/canary/sparql",
                "/canary/sparql?query=SELECT%20*%20%7B%20%3Fs",
            ])
            .get([format!("/canary/sparql?at=4&query={}", enc(QUERIES[1]))])
            .send("POST", "/canary/sparql", SPARQL_QUERY, QUERIES[1]),
        on("/{ds}/query", "GET POST", View)
            .queries("/canary/query", &QUERIES[..4])
            .send(
                "POST",
                "/canary/query",
                FORM,
                &format!("query={}", enc(QUERIES[1])),
            ),
        on("/api/v1/datasets/{ds}/update", "POST", Write)
            .send(
                "POST",
                "/api/v1/datasets/canary/update",
                SPARQL_UPDATE,
                COPY,
            )
            .send(
                "POST",
                "/api/v1/datasets/canary/update",
                SPARQL_UPDATE,
                ERASE,
            )
            .send(
                "POST",
                "/api/v1/datasets/canary/update",
                SPARQL_UPDATE,
                INSERT,
            )
            .send(
                "POST",
                "/api/v1/datasets/canary/update",
                SPARQL_UPDATE,
                "CLEAR GRAPH <urn:secret:graph>",
            ),
        on("/{ds}/update", "POST", Write)
            .send("POST", "/canary/update", SPARQL_UPDATE, COPY)
            .send("POST", "/canary/update", SPARQL_UPDATE, ERASE)
            .send("POST", "/canary/update", SPARQL_UPDATE, INSERT)
            .send(
                "POST",
                "/canary/update",
                SPARQL_UPDATE,
                "CLEAR GRAPH <urn:secret:graph>",
            ),
        on("/api/v1/datasets/{ds}/data", "GET", View)
            .get(graph_store("/api/v1/datasets/canary/data")),
        on("/api/v1/datasets/{ds}/data", "HEAD", Plain),
        on("/{ds}/data", "GET", View).get(graph_store("/canary/data")),
        on("/{ds}/data", "HEAD", Plain),
        on("/api/v1/datasets/{ds}/data", "POST", Write)
            .send(
                "POST",
                "/api/v1/datasets/canary/data?graph=urn:secret:graph",
                TURTLE,
                "<urn:a> <urn:b> 1 .",
            )
            .send(
                "POST",
                "/api/v1/datasets/canary/data?graph=urn:public:graph",
                TURTLE,
                "<urn:a> <urn:b> 1 .",
            ),
        on("/{ds}/data", "POST", Write)
            .send(
                "POST",
                "/canary/data?graph=urn:secret:graph",
                TURTLE,
                "<urn:a> <urn:b> 1 .",
            )
            .send(
                "POST",
                "/canary/data?graph=urn:public:graph",
                TURTLE,
                "<urn:a> <urn:b> 1 .",
            ),
        on("/api/v1/datasets/{ds}/data", "PUT DELETE", Above),
        on("/{ds}/data", "PUT DELETE", Above),
        on("/{ds}/get", "GET", View).get(graph_store("/canary/get")),
        on("/{ds}/get", "HEAD", Plain)
            .send("HEAD", "/canary/get?graph=urn:secret:graph", "", "")
            .send("HEAD", "/canary/get", "", ""),
        on("/api/v1/datasets/{ds}/upload", "POST", Write),
        on("/{ds}/upload", "POST", Write),
        on("/api/v1/datasets/{ds}/patch", "POST PATCH", Write)
            .send("POST", "/api/v1/datasets/canary/patch", RDF_PATCH, PATCH)
            .send("PATCH", "/api/v1/datasets/canary/patch", RDF_PATCH, PATCH),
        on("/{ds}/patch", "POST PATCH", Write)
            .send("POST", "/canary/patch", RDF_PATCH, PATCH)
            .send("PATCH", "/canary/patch", RDF_PATCH, PATCH),
        on("/api/v1/datasets/{ds}/sparql/plan", "GET POST", Plain)
            .queries("/api/v1/datasets/canary/sparql/plan", &QUERIES)
            .queries("/api/v1/datasets/canary/sparql/plan?analyze=true", &QUERIES)
            .send(
                "POST",
                "/api/v1/datasets/canary/sparql/plan",
                SPARQL_QUERY,
                QUERIES[1],
            )
            .plans(),
        on("/api/v1/datasets/{ds}/sparql/check", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/recall", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/link", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/template", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/timeline", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/episode", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/sparql/diff", "POST", View).json(
            "/api/v1/datasets/canary/sparql/diff",
            json!({"query": QUERIES[1], "from": 1, "to": 6}),
        ),
        on("/api/v1/datasets/{ds}/sparql/diagnose", "POST", Elsewhere),
        on(
            "/api/v1/datasets/{ds}/ai/query-explanations",
            "POST",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/memory/facts", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/memory/brief", "POST", Elsewhere),
        on("/api/v1/datasets/{ds}/claims/resolve", "POST", Unmet),
        on("/api/v1/datasets/{ds}/temporal/select", "POST", Unmet),
        on("/api/v1/datasets/{ds}/claims", "POST", Write),
        on("/api/v1/datasets/{ds}/claims/review", "POST", Write),
        on("/api/v1/datasets/{ds}/claims/withdraw", "POST", Write),
        on("/api/v1/datasets/{ds}/claims/identities", "POST", Unmet),
        on("/api/v1/datasets/{ds}/claims/dependents", "POST", Unmet),
        on(
            "/api/v1/datasets/{ds}/memory/sources",
            "GET POST",
            Elsewhere,
        ),
        on("/api/v1/datasets/{ds}/search/text", "GET POST", View)
            .get(
                ["", "&facets=true"]
                    .map(|x| format!("/api/v1/datasets/canary/search/text?q=fox{x}")),
            )
            .get(
                BOTH_GRAPHS.map(|g| format!("/api/v1/datasets/canary/search/text?q=fox&graph={g}")),
            )
            .send("POST", "/api/v1/datasets/canary/search/text", FORM, "q=fox"),
        on("/api/v1/datasets/{ds}/diff", "GET", View)
            .get(["/api/v1/datasets/canary/diff?quads=true"])
            .get(
                ["quads=true", "format=patch"]
                    .map(|x| format!("/api/v1/datasets/canary/diff?from=1&{x}")),
            ),
        on("/api/v1/datasets/{ds}/change-feed", "GET", Above)
            .get(["/api/v1/datasets/canary/change-feed?after=0"]),
        on("/api/v1/datasets/{ds}/changes", "GET", Above).get([
            "/api/v1/datasets/canary/changes".to_string(),
            format!("/api/v1/datasets/canary/changes?iri={doc1}"),
        ]),
        on("/api/v1/datasets/{ds}/validation/shacl", "POST", Whole),
        on("/{ds}/shacl", "POST", Whole),
        on("/api/v1/datasets/{ds}/validation/shex", "POST", Whole),
        on("/api/v1/datasets/{ds}/search/geo", "GET", View)
            .get(["/api/v1/datasets/canary/search/geo?bbox=0,0,2,2"])
            .get(
                BOTH_GRAPHS
                    .map(|g| format!("/api/v1/datasets/canary/search/geo?bbox=0,0,2,2&graph={g}")),
            ),
        on("/api/v1/datasets/{ds}/prefixes", "GET", Plain),
        on("/{ds}/prefixes", "GET", Plain),
        on("/api/v1/datasets/{ds}/prefixes", "POST PUT DELETE", Above),
        on("/{ds}/prefixes", "POST PUT DELETE", Above),
        on("/api/v1/datasets/{ds}/graphql", "GET POST", View)
            .get([format!(
                "/api/v1/datasets/canary/graphql?query={}",
                enc(GRAPHQL)
            )])
            .json("/api/v1/datasets/canary/graphql", json!({"query": GRAPHQL})),
        on("/api/v1/datasets/{ds}/graphql/schema", "GET", Plain),
        on("/api/v1/datasets/{ds}/graphql/config", "GET", Plain),
        on("/api/v1/datasets/{ds}/graphql/config", "PUT DELETE", Above),
        on(
            "/api/v1/datasets/{ds}/graphql/config/versions",
            "GET",
            Plain,
        ),
        on("/api/v1/datasets/{ds}/graphql/config/draft", "GET", Plain),
        on("/api/v1/datasets/{ds}/cypher", "GET POST", View)
            .get([format!(
                "/api/v1/datasets/canary/cypher?query={}",
                enc("MATCH (n) RETURN n")
            )])
            .json(
                "/api/v1/datasets/canary/cypher",
                json!({"statement": "MATCH (n)-[r]->(m) RETURN n, r, m"}),
            ),
        on("/{ds}/{*graph}", "GET", Unmet).get(["/canary/urn:secret:graph"]),
        on("/{ds}/{*graph}", "HEAD", Unmet),
        on("/{ds}/{*graph}", "POST PUT DELETE", Write),
    ];
    rows.extend(dashboards(
        [
            "/api/v1/dashboards",
            "/api/v1/dashboards/{id}",
            "/api/v1/dashboards/{id}/versions",
        ],
        "/api/v1/dashboards",
        "server",
        [SERVER_ALERT, SERVER_SHARED, SERVER_PRIVATE],
    ));
    rows.extend(dashboards(
        [
            "/api/v1/datasets/{ds}/dashboards",
            "/api/v1/datasets/{ds}/dashboards/{id}",
            "/api/v1/datasets/{ds}/dashboards/{id}/versions",
        ],
        "/api/v1/datasets/canary/dashboards",
        "dataset",
        [DATASET_ALERT, DATASET_SHARED, DATASET_PRIVATE],
    ));
    rows
}

/// These read-only previews now share a POST binding with the write. Check their
/// whole-dataset permission separately from the malformed write probes.
pub(super) fn previews() -> [Row; 3] {
    [
        on("/api/v1/datasets/{ds}/merge", "POST", Acl::Whole).json(
            "/api/v1/datasets/canary/merge",
            json!({"source":"b1","target":"main","dryRun":true}),
        ),
        on("/api/v1/datasets/{ds}/revert", "POST", Acl::Whole).json(
            "/api/v1/datasets/canary/revert?commit=4",
            json!({"dryRun":true}),
        ),
        on("/api/v1/datasets/{ds}/cherry-pick", "POST", Acl::Whole).json(
            "/api/v1/datasets/canary/cherry-pick?source=b1&commit=4",
            json!({"dryRun":true}),
        ),
    ]
}
