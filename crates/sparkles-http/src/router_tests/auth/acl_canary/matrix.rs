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
}

impl Acl {
    /// Whether the administrator sends a probe too, as a control.
    pub(super) fn controlled(self, method: &str) -> bool {
        match self {
            Acl::View | Acl::Elsewhere => true,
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
            self = self.json(&format!("/$/ontology/canary/{name}"), body);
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
    .map(|q| format!("/$/schema/canary{report}{q}"))
    .into()
}

fn ontology(read: &str) -> Vec<String> {
    let and = if read.contains('?') { '&' } else { '?' };
    let mut uris = vec![format!("/$/ontology/canary{read}")];
    uris.extend([PUBLIC, SECRET].map(|g| format!("/$/ontology/canary{read}{and}graph={g}")));
    uris
}

fn graph_store(endpoint: &str) -> Vec<String> {
    [
        "",
        "?default",
        "?graph=urn:public:graph",
        "?graph=urn:secret:graph",
        "?graph=urn:x-arq:UnionGraph",
    ]
    .map(|q| format!("/canary/{endpoint}{q}"))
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

/// The rows in the order of [`ROUTES`]. A route whose methods differ in access has a row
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
    vec![
        on("/", "GET", Elsewhere),
        on("/ui", "GET", Elsewhere),
        on("/ui/", "GET", Elsewhere),
        on("/ui/{*path}", "GET", Elsewhere),
        on("/$/ping", "GET POST", Open),
        on("/$/whoami", "GET", Open),
        on("/.well-known/oauth-protected-resource", "GET", Unmet),
        on("/.well-known/oauth-protected-resource/$/mcp", "GET", Unmet),
        on("/$/openapi.json", "GET", Open),
        on("/$/openapi.yaml", "GET", Open),
        on("/$/skos/shapes", "GET", Open),
        on("/$/server", "GET POST", Open),
        on("/$/metrics", "GET", Above),
        on("/$/server/memory", "GET", Above),
        on("/$/ready", "GET", Open),
        on("/$/ready/{ds}", "GET", Plain),
        on("/$/health/primary", "GET", Open),
        on("/$/health/replica", "GET", Open),
        on("/$/health/read", "GET", Open),
        on("/$/replication/{ds}", "GET", Whole),
        on("/$/replication/{ds}/commits", "GET", Whole),
        on("/$/replication/{ds}/captures", "POST", Whole),
        on("/$/replication/{ds}/captures/{id}", "GET DELETE", Whole),
        on(
            "/$/replication/{ds}/captures/{id}/files/{*path}",
            "GET",
            Whole,
        ),
        on("/$/replication/{ds}/settings", "GET", Whole),
        on("/$/replication/{ds}/promote", "POST", Above),
        on("/$/replication/{ds}/demote", "POST", Above),
        on("/$/replication/{ds}/follow", "POST", Above),
        on("/$/replication/{ds}/pause", "POST", Above),
        on("/$/replication/{ds}/resume", "POST", Above),
        on("/$/replication/{ds}/reseed", "POST", Above),
        on("/$/datasets", "GET", Open),
        on("/$/datasets", "POST", Above),
        on("/$/datasets/{ds}", "GET", Plain),
        on("/$/datasets/{ds}", "POST DELETE", Above),
        on("/$/datasets/{ds}/clone", "POST", Above),
        on("/$/export/{ds}", "GET", Above),
        on("/$/datasets/{ds}/rename", "POST", Above),
        on("/$/stats/{ds}", "GET POST", Whole),
        on("/$/stats", "GET POST", Open),
        on("/$/backups-list", "GET POST", Open),
        on("/$/validate/query", "GET POST", Open).get(["/$/validate/query?query=ASK%7B%7D"]),
        on("/$/validate/update", "GET POST", Open).get(["/$/validate/update?update=CLEAR%20ALL"]),
        on("/$/validate/iri", "GET POST", Open).get(["/$/validate/iri?iri=urn:x"]),
        on("/$/validate/data", "GET POST", Open)
            .get(["/$/validate/data?data=%3Curn:a%3E%20%3Curn:b%3E%201%20."]),
        on("/$/validate/langtag", "GET POST", Open).get(["/$/validate/langtag?lang=en"]),
        on("/$/schema/{ds}", "GET", View).get(schema("")),
        on("/$/schema/{ds}/classes", "GET", View).get(schema("/classes")),
        on("/$/schema/{ds}/predicates", "GET", View).get(schema("/predicates")),
        on("/$/schema/{ds}/shapes", "GET", View).get(schema("/shapes")),
        on("/$/schema/{ds}/constraints", "GET", Plain).get(schema("/constraints")),
        on("/$/schema/{ds}/profiles", "GET", View).get(schema("/profiles")),
        on("/$/schema/{ds}/diff", "GET", View)
            .get(["", "&graph=union"].map(|g| format!("/$/schema/canary/diff?from=1{g}"))),
        on("/$/ontology/{ds}", "GET", Plain).get(ontology("")),
        on("/$/ontology/{ds}/axioms", "GET", View).get(ontology("/axioms")),
        on("/$/ontology/{ds}/axioms", "POST", Write),
        on("/$/ontology/{ds}/entities", "GET", View).get(ontology("/entities")),
        on("/$/ontology/{ds}/entity", "GET", Plain)
            .get(ontology(&format!("/entity?iri={doc}")))
            .get(ontology(&format!("/entity?iri={doc1}"))),
        on("/$/ontology/{ds}/entity", "DELETE", Write),
        on("/$/ontology/{ds}/check", "POST", View).ontology("check", json!({})),
        on("/$/ontology/{ds}/classify", "POST", Plain).ontology("classify", json!({})),
        on("/$/ontology/{ds}/guards", "POST", View).ontology("guards", json!({})),
        on("/$/ontology/{ds}/module", "POST", Plain).ontology("module", json!({"seed": [DOC]})),
        on("/$/ontology/{ds}/parse", "POST", Plain)
            .ontology(
                "parse",
                json!({"text": "Doc and Report", "as": "classExpression"}),
            )
            .ontology(
                "parse",
                json!({"text": "'fox ZQGRAPHA class'", "as": "classExpression"}),
            ),
        on("/$/ontology/{ds}/dl-query", "POST", Plain)
            .ontology("dl-query", json!({"expression": format!("<{DOC}>")})),
        on("/$/ontology/{ds}/diff", "GET", View).get(ontology("/diff?from=1")),
        on("/$/ontology/{ds}/iri-policy", "GET", Plain).get(ontology("/iri-policy")),
        on("/$/ontology/{ds}/search", "GET", View).get(ontology("/search?q=fox")),
        on("/$/ontology/{ds}/hierarchy", "GET", Plain)
            .get(ontology("/hierarchy"))
            .get(ontology(&format!("/hierarchy?iri={doc}")))
            .get(ontology(&format!("/hierarchy?about={doc}"))),
        on("/$/ontology/{ds}/individuals", "GET", View)
            .get(ontology("/individuals"))
            .get(ontology(&format!("/individuals?class={doc}"))),
        on("/$/ontology/{ds}/classification", "GET", Plain).get(ontology("/classification")),
        on("/$/ontology/{ds}/term", "GET", View)
            .get(ontology(&format!("/term?iri={doc}")))
            .get(ontology(&format!("/term?iri={doc1}"))),
        on("/$/ontology/{ds}/auto", "GET", Plain).get(ontology("/auto")),
        on("/$/ontology/{ds}/auto", "PUT DELETE", Above),
        on("/$/ontology/{ds}/imports", "GET", Plain).get(ontology("/imports")),
        on("/$/ontology/{ds}/imports", "PATCH", Above),
        on("/$/ontology/{ds}/imports/catalog", "POST", Above),
        on("/$/ontology/{ds}/imports/fetch", "POST", Above),
        on("/$/ontology/{ds}/patterns/preview", "POST", Unmet),
        on("/$/ontology/{ds}/patterns/apply", "POST", Write),
        on("/$/ontology/{ds}/coedit/presence", "GET", Plain)
            .get([format!("/$/ontology/canary/coedit/presence?entity={doc}")]),
        on("/$/ontology/{ds}/coedit/presence", "POST DELETE", Unmet),
        on("/$/ontology/{ds}/coedit/stream", "GET", Plain)
            .get([format!("/$/ontology/canary/coedit/stream?entity={doc}")]),
        on("/$/graph/{ds}/groups", "POST", View)
            .over_graphs("/$/graph/canary/groups", by_friend)
            .over_graphs("/$/graph/canary/groups", by_members),
        on("/$/graph/{ds}/facets", "POST", View).over_graphs("/$/graph/canary/facets", facets),
        on("/$/forms/{ds}", "GET", Plain).get([
            format!("/$/forms/canary?focus={doc1}"),
            format!("/$/forms/canary?class={doc}"),
        ]),
        on("/$/forms/{ds}/check", "POST", Unmet),
        on("/$/forms/{ds}/save", "POST", Unmet),
        on("/$/compact/{ds}", "POST", Above),
        on("/$/backup/{ds}", "POST", Above),
        on("/$/reason/{ds}", "GET", Whole),
        on("/$/reason/{ds}", "POST DELETE", Above),
        on("/$/reason/{ds}/auto", "PUT DELETE", Above),
        on("/$/reason/{ds}/query", "GET", Whole),
        on("/$/reason/{ds}/query", "PUT DELETE", Above),
        on("/$/reason/{ds}/diagnostics", "GET", Whole),
        on("/$/reason/{ds}/explain", "POST", View)
            .json("/$/reason/canary/explain", explained("materialized"))
            .json("/$/reason/canary/explain", explained("demand")),
        on("/$/reason/{ds}/diff", "GET", View).get(["/$/reason/canary/diff?from=1"]),
        on("/$/reason/{ds}/justify", "POST", Plain)
            .json(
                "/$/reason/canary/justify",
                json!({"class": DOC, "profile": "owl-rl"}),
            )
            .json(
                "/$/reason/canary/justify",
                json!({"classes": "all", "profile": "owl-rl"}),
            ),
        on("/$/running", "GET", Open),
        on("/$/running/{id}", "GET DELETE", Unmet),
        on("/$/tasks", "GET", Open),
        on("/$/tasks/{id}", "GET DELETE", Unmet),
        on("/$/prefixes/{ds}", "GET", Plain),
        on("/$/cache/clear/{ds}", "POST", Above),
        on("/$/text/{ds}", "GET", Whole),
        on("/$/text/{ds}", "PUT DELETE", Above),
        on("/$/text/{ds}/rebuild", "POST", Above),
        on("/$/geo/{ds}", "GET", Whole),
        on("/$/geo/{ds}", "PUT DELETE", Above),
        on("/$/geo/{ds}/rebuild", "POST", Above),
        on("/$/geo/convert", "POST", Open),
        on("/$/evidence/{ds}/settings", "GET", Above),
        on("/$/evidence/{ds}/detach", "POST", Above),
        on("/$/evidence/{ds}/identities/rebuild", "POST", Above),
        on("/$/evidence/{ds}/reauthenticate", "POST", Above),
        on("/$/evidence/{ds}/projections/reconcile", "POST", Above),
        on("/$/evidence/{ds}/holds", "GET POST", Above),
        on("/$/evidence/{ds}/holds/{id}", "DELETE", Above),
        on("/$/jobs/{ds}/settings", "GET PUT", Above),
        on("/$/jobs/{ds}", "GET", Plain),
        on("/$/jobs/{ds}", "POST", Write),
        on("/$/jobs/{ds}/claim", "POST", Write),
        on("/$/jobs/{ds}/recover", "POST", Above),
        on("/$/jobs/{ds}/deliveries", "GET", Above),
        on("/$/jobs/{ds}/deliveries/{id}", "POST", Above),
        on("/$/jobs/{ds}/recurring", "GET", Above),
        on("/$/jobs/{ds}/recurring/{name}", "PUT POST DELETE", Above),
        on("/$/jobs/{ds}/{id}", "GET", Unmet),
        on("/$/jobs/{ds}/{id}/renew", "POST", Write),
        on("/$/jobs/{ds}/{id}/publish", "POST", Write),
        on("/$/jobs/{ds}/{id}/fail", "POST", Write),
        on("/$/jobs/{ds}/{id}/cancel", "POST", Write),
        on("/$/jobs/{ds}/{id}/retry", "POST", Write),
        on("/$/git-sync/{ds}/config", "GET PUT", Above),
        on("/$/git-sync/{ds}/remotes/{remote}/sync", "POST", Write),
        on("/$/git-sync/{ds}/remotes/{remote}/runs/{id}", "GET", Unmet),
        on("/$/git-sync/{ds}/webhook/{remote}", "POST", Unmet),
        on("/$/queries/{ds}", "GET", Plain),
        on("/$/queries/{ds}/suggestions", "GET DELETE", Above),
        on("/$/queries/{ds}/suggestions", "POST", Unmet),
        on("/$/memory/{ds}", "GET", Plain),
        on("/$/memory/{ds}/inbox", "GET", Elsewhere),
        on("/$/memory/{ds}/review/{name}", "GET", Elsewhere),
        on("/$/memory/{ds}/promote", "POST", Elsewhere),
        on("/$/memory/{ds}/reject", "POST", Elsewhere),
        on("/$/memory/{ds}/relink", "POST", Elsewhere),
        on("/$/memory/{ds}/edit", "POST", Elsewhere),
        on("/$/memory/{ds}/consolidate", "POST", Elsewhere),
        on("/$/memory/{ds}/retention", "POST", Elsewhere),
        on("/$/memory/{ds}/maintenance", "GET", Elsewhere),
        on("/$/ingest/{ds}/profiles", "GET", Elsewhere),
        on(
            "/$/ingest/{ds}/profiles/{name}",
            "GET PUT DELETE",
            Elsewhere,
        ),
        on("/$/ingest/{ds}", "GET POST", Elsewhere),
        on("/$/ingest/{ds}/{task}", "GET DELETE", Elsewhere),
        on("/$/ingest/{ds}/{task}/confirm", "POST", Elsewhere),
        on("/$/ingest/{ds}/{task}/approve", "POST", Elsewhere),
        on("/$/assistant/{ds}", "GET", Plain),
        on("/$/graphrag/{ds}", "GET", Elsewhere),
        on("/$/graphrag/{ds}/build", "POST", Elsewhere),
        on("/$/graphrag/{ds}/refresh", "POST", Elsewhere),
        on("/$/graphrag/{ds}/confirm", "POST", Elsewhere),
        on("/$/graphrag/{ds}/communities", "GET", Elsewhere),
        on("/$/graphrag/{ds}/community", "GET", Elsewhere),
        on("/$/graphrag/{ds}/memberships", "POST", Elsewhere),
        on("/$/graphrag/{ds}/review", "POST", Elsewhere),
        on("/$/graphrag/{ds}/migrate", "POST", Elsewhere),
        on("/$/settings", "GET", Above),
        on("/$/settings/{ds}", "GET", Plain),
        on("/$/settings/{ds}/history", "GET", Above),
        on("/$/settings/{ds}/{kind}", "GET", Plain)
            .get(["/$/settings/canary/prefixes", "/$/settings/canary/memory"]),
        on("/$/settings/{ds}/{kind}", "PUT PATCH DELETE", Above),
        on("/$/server/settings/{kind}", "GET PUT PATCH DELETE", Above),
        on("/$/server/secrets", "GET", Above),
        on("/$/server/secrets/rotate", "POST PUT DELETE", Above),
        on("/$/server/secrets/{name}", "PUT DELETE", Above),
        on("/$/notifications", "GET", Above),
        on("/$/notifications/test/{channel}", "POST", Above),
        on("/$/watches", "GET POST", Plain)
            .json(
                "/$/watches",
                json!({"dataset": "canary", "graph": PUBLIC, "entity": DOC}),
            )
            .json(
                "/$/watches",
                json!({"dataset": "canary", "graph": SECRET, "entity": DOC}),
            ),
        on("/$/watches/{id}", "DELETE", Unmet),
        on("/$/watches/{id}/matches", "GET", Unmet),
        on("/$/watches/{id}/seen", "POST", Unmet),
        on("/$/resources", "GET", View).get(["/$/resources", "/$/resources?format=turtle"]),
        on("/$/resources", "POST", Open),
        on("/$/resources/{id}", "GET", View)
            .get(CATALOG.map(|r| format!("/$/resources/{r}")))
            .get(CATALOG.map(|r| format!("/$/resources/{r}?format=turtle"))),
        on("/$/resources/{id}", "PUT DELETE", Unmet),
        on("/$/resources/{id}/versions", "POST", Unmet),
        on("/$/resources/{id}/versions/{version}", "DELETE", Unmet),
        on("/$/resources/{id}/acceptance", "POST DELETE", Unmet),
        on("/$/resources/{id}/license", "GET", View)
            .get(CATALOG.map(|r| format!("/$/resources/{r}/license"))),
        on("/$/resources/{id}/notice", "GET", View)
            .get(CATALOG.map(|r| format!("/$/resources/{r}/notice"))),
        on("/$/resources/{id}/header", "GET", View)
            .get(CATALOG.map(|r| format!("/$/resources/{r}/header"))),
        on("/$/resources/{id}/recipes", "GET", Plain)
            .get(CATALOG.map(|r| format!("/$/resources/{r}/recipes"))),
        on("/$/resources/{id}/install/{ds}", "POST", Above),
        on("/$/source-grants", "GET PUT", Above),
        on("/$/resources/{id}/usage", "GET", Plain)
            .get(CATALOG.map(|r| format!("/$/resources/{r}/usage"))),
        on("/$/resources/{id}/check", "POST", Unmet),
        on("/$/resources/{id}/schedule", "GET PUT", Unmet),
        on("/$/resources/{id}/versions/{version}/fetch", "POST", Unmet),
        on("/$/resources/{id}/versions/{version}/mirror", "POST", Unmet),
        on("/$/resources/{id}/versions/{version}/retire", "POST", Unmet),
        on("/$/sources", "GET", Plain),
        on("/$/sources/storage", "GET", Above),
        on("/$/sources/plan", "POST", Unmet),
        on("/$/sources/harvest", "POST", Above),
        on("/$/sources/{ds}/load", "POST", Write),
        on("/$/sources/{ds}/manifests/{commit}", "GET", Above),
        on("/$/sources/{ds}/manifests/{commit}/reload", "POST", Above),
        on("/$/resources/{id}/versions/{version}/recipe", "GET", Unmet),
        on(
            "/$/resources/{id}/versions/{version}/lock",
            "GET POST",
            Unmet,
        ),
        on(
            "/$/resources/{id}/versions/{version}/bundle/{ds}",
            "POST",
            Write,
        ),
        on(
            "/$/resources/{id}/versions/{version}/lock/propose/{ds}",
            "POST",
            Write,
        ),
        on("/$/resources/{id}/mint/{ds}", "POST", Above),
        on("/$/ld", "GET", Plain).get([format!("/$/ld?iri={doc}")]),
        on("/$/ld/doc", "GET", View).get([
            format!("/$/ld/doc?iri={doc}"),
            format!("/$/ld/doc?iri={doc1}"),
        ]),
        on("/$/ld/search", "GET", Open).get(["/$/ld/search?q=fox"]),
        on("/$/ld/resources/{id}/doc", "GET", View)
            .get(CATALOG.map(|r| format!("/$/ld/resources/{r}/doc"))),
        on("/$/ontology/{ds}/doc", "GET", View).get(ontology("/doc")),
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
        on("/$/ld/ns/{prefix}", "GET", Unmet).get(["/$/ld/ns/ex", "/$/ld/ns/hid"]),
        on("/$/ld/ns/{prefix}/", "GET", Unmet),
        on("/$/ld/ns/{prefix}/{*local}", "GET", Plain).get([
            "/$/ld/ns/ex/Doc",
            "/$/ld/ns/ex/doc1",
            "/$/ld/ns/hid/Doc",
        ]),
        on("/$/asks/{ds}", "GET DELETE", Plain),
        on("/$/asks/{ds}/{id}/feedback", "POST", Unmet),
        on("/$/queries/{ds}/{name}", "GET", Plain).get(["/$/queries/canary/q1"]),
        on("/$/queries/{ds}/{name}", "PUT DELETE", Unmet),
        on("/$/queries/{ds}/{name}/versions", "GET", Plain).get(["/$/queries/canary/q1/versions"]),
        on("/{ds}/queries/{name}", "GET", View).get(["/canary/queries/q1"]),
        on("/{ds}/queries/{name}", "POST", Unmet),
        on("/$/mappings/{ds}", "GET", Plain),
        on("/$/mappings/{ds}/{name}", "GET", Unmet),
        on("/$/mappings/{ds}/{name}", "PUT DELETE", Above),
        on("/$/mappings/{ds}/{name}/versions", "GET", Unmet),
        on("/{ds}/mappings/{name}/run", "POST", Write),
        on("/$/views/{ds}", "GET", View).publishes(DEFINITION),
        on("/$/views/{ds}/{name}", "GET", View)
            .get(["/$/views/canary/v1"])
            .publishes(DEFINITION),
        on("/$/views/{ds}/{name}", "PUT DELETE", Above),
        on("/$/views/{ds}/{name}/rebuild", "POST", Above),
        on("/$/view-graphs/{ds}", "GET", Above),
        on("/$/view-graphs/{ds}/declassify", "POST", Above),
        on("/{ds}/live", "GET", View)
            .get(["/canary/live?view=v1"])
            .queries("/canary/live", &QUERIES[..2]),
        on("/{ds}/live/ws", "GET", Unmet),
        on("/$/algo/{ds}/run", "POST", View).over_graphs("/$/algo/canary/run", wcc),
        on("/$/algo/{ds}/export", "POST", View).over_graphs("/$/algo/canary/export", projection),
        on("/$/algo/{ds}/projections", "GET", Plain),
        on("/$/algo/{ds}/projections/{name}", "GET", Plain).get(["/$/algo/canary/projections/p1"]),
        on("/$/algo/{ds}/projections/{name}", "PUT DELETE", Above),
        on("/$/commits/{ds}", "GET", Plain),
        on("/$/commits/{ds}/timeline", "GET", Plain),
        on("/$/commits/{ds}/{reference}", "GET", Plain)
            .get(["2", "3", "4", "head"].map(|c| format!("/$/commits/canary/{c}"))),
        on("/$/branches/{ds}", "GET", Plain).publishes(DISK_BYTES),
        on("/$/branches/{ds}", "POST", Unmet),
        on("/$/branches/{ds}", "PATCH", Above),
        on("/$/branches/{ds}/{name}", "GET", Plain)
            .get(["/$/branches/canary/main", "/$/branches/canary/b1"])
            .publishes(DISK_BYTES),
        on("/$/branches/{ds}/{name}", "PATCH", Write),
        on("/$/branches/{ds}/{name}", "DELETE", Above),
        on("/$/branches/{ds}/{name}/relink", "POST", Above),
        on("/$/gate/{ds}/{name}", "GET", Whole),
        on("/$/gate/{ds}/{name}", "PUT", Above),
        on("/$/gate/{ds}/{name}/runs", "GET", Whole),
        on("/$/vocabularies/{ds}", "GET", Plain),
        on("/$/vocabularies/{ds}/{id}", "GET PUT DELETE", Unmet),
        on("/$/merge-requests/{ds}", "GET", Plain),
        on("/$/merge-requests/{ds}", "POST", Unmet),
        on("/$/change-requests/{ds}", "GET", Plain),
        on("/$/change-requests/{ds}", "POST", Unmet),
        on("/$/merge-requests/{ds}/{id}", "GET PATCH", Unmet),
        on("/$/change-requests/{ds}/{id}", "GET PATCH", Unmet),
        on("/$/merge-requests/{ds}/{id}/reviews", "POST", Unmet),
        on("/$/change-requests/{ds}/{id}/reviews", "POST", Unmet),
        on("/$/merge-requests/{ds}/{id}/merge", "POST", Unmet),
        on("/$/change-requests/{ds}/{id}/merge", "POST", Unmet),
        on("/$/merge/{ds}", "GET", Whole).get(["/$/merge/canary?source=b1&target=main"]),
        on("/$/merge/{ds}", "POST", Unmet),
        on("/$/revert/{ds}", "GET", Whole).get(["/$/revert/canary?commit=4"]),
        on("/$/revert/{ds}", "POST", Unmet),
        on("/$/cherry-pick/{ds}", "GET POST", Unmet).get(["/$/cherry-pick/canary?commit=4"]),
        on("/$/commit-graph/{ds}", "GET", Plain),
        on("/$/vector/{ds}", "GET", Whole),
        on("/$/vector/{ds}/{name}", "GET", Whole),
        on("/$/vector/{ds}/{name}", "PUT DELETE", Above),
        on("/$/vector/{ds}/{name}/rebuild", "POST", Above),
        on("/$/vector/{ds}/{name}/reembed", "POST", Above),
        on("/$/vector/{ds}/{name}/recall", "POST", Whole),
        on("/$/vector/{ds}/{name}/projection", "GET POST", Unmet),
        on("/$/vector-projections/{ds}", "GET", Plain),
        on("/$/snapshots/{ds}", "GET", Plain),
        on("/$/snapshots/{ds}", "POST", Above),
        on("/$/snapshots/{ds}/{name}", "GET", Plain).get(["/$/snapshots/canary/s1"]),
        on("/$/snapshots/{ds}/{name}", "DELETE", Above),
        on("/$/snapshots/{ds}/{name}/rebase", "POST", Above),
        on("/$/snapshots/{ds}/{name}/text", "PUT DELETE", Above),
        on("/$/history/{ds}", "GET", Whole),
        on("/$/history/{ds}", "PUT", Above),
        on("/$/validation/{ds}", "GET", Plain),
        on("/$/validation/{ds}", "PUT DELETE", Above),
        on("/$/validation/{ds}/timeline", "GET", Whole),
        on("/$/validation/{ds}/results", "GET POST", Whole),
        on("/$/validation/{ds}/backfill", "POST", Above),
        on("/$/validation/{ds}/introduced", "POST", Whole),
        on("/$/rdfs/{ds}", "GET", Whole),
        on("/$/rdfs/{ds}", "PUT DELETE", Above),
        on("/$/service-cache/{ds}", "GET PUT DELETE", Above),
        on("/$/describe/{ds}", "GET", Plain),
        on("/$/describe/{ds}", "PUT DELETE", Above),
        on("/$/aggregate-errors/{ds}", "GET", Plain),
        on("/$/aggregate-errors/{ds}", "PUT DELETE", Above),
        on("/$/quota/{ds}", "GET", Whole),
        on("/$/quota/{ds}", "PUT DELETE", Above),
        on("/$/compaction/{ds}", "GET", Whole),
        on("/$/compaction/{ds}", "PUT DELETE", Above),
        on("/$/tiering/{ds}", "GET", Whole),
        on("/$/format", "POST", Open),
        on("/$/lint", "POST", Open),
        on("/$/mcp", "GET POST PUT DELETE", Elsewhere),
        on("/$/models", "GET", Above),
        on("/$/models/{name}/test", "POST", Above),
        on("/$/models/usage", "GET", Above),
        on("/$/repositories", "GET", Open),
        on("/$/repositories", "POST", Above),
        on("/$/repositories/{repo}", "GET PUT DELETE", Above),
        on("/$/repositories/{repo}/protected/{backup}", "GET", Above),
        on(
            "/$/repositories/{repo}/protected/{backup}/check",
            "POST",
            Above,
        ),
        on(
            "/$/repositories/{repo}/protected/{backup}/restore",
            "POST",
            Above,
        ),
        on("/$/repositories/{repo}/test", "POST", Above),
        on("/$/repositories/{repo}/verify", "POST", Above),
        on("/$/repositories/{repo}/backups", "GET POST", Above),
        on("/$/repositories/{repo}/copy", "POST", Above),
        on("/$/server/backups", "POST", Above),
        on("/$/repositories/{repo}/gc", "POST", Above),
        on("/$/repositories/{repo}/locks", "GET", Above),
        on("/$/repositories/{repo}/locks/{id}", "DELETE", Above),
        on("/$/backups/{ds}", "GET", Whole),
        on("/$/backups/{ds}", "POST", Above),
        on("/$/backups/{ds}/{repo}/{backup}", "GET", Whole),
        on("/$/backups/{ds}/{repo}/{backup}", "DELETE", Above),
        on("/$/backups/{ds}/{repo}/{backup}/restore", "POST", Above),
        on("/$/backups/{ds}/{repo}/{backup}/verify", "POST", Above),
        on("/$/backup-policies", "GET POST", Above),
        on("/$/backup-policies/preview", "POST", Above),
        on("/$/backup-policies/{policy}", "GET PUT DELETE", Above),
        on("/$/backup-policies/{policy}/run", "POST", Above),
        on("/$/backup-policies/{policy}/retention", "POST", Above),
        on("/$/backup-policies/{policy}/runs", "GET", Above),
        on("/$/auth/config", "GET", Open),
        on("/$/auth/login", "POST", Open),
        on("/$/auth/logout", "POST", Open),
        on("/$/auth/oidc/login", "GET", Unmet),
        on("/$/auth/oidc/callback", "GET", Unmet),
        on("/$/auth/oidc/backchannel-logout", "POST", Unmet),
        on("/$/auth/oidc/frontchannel-logout", "GET", Unmet),
        on("/$/auth/tokens", "GET POST", Plain),
        on("/$/auth/tokens", "DELETE", Above),
        on("/$/auth/tokens/{id}", "DELETE", Unmet),
        on("/$/auth/device", "POST", Open),
        on("/$/auth/device/{user_code}", "GET", Above),
        on("/$/auth/device/{user_code}/approve", "POST", Above),
        on("/$/auth/device/{user_code}/deny", "POST", Above),
        on("/$/auth/cli/authorize", "POST", Above),
        on("/$/auth/token", "POST", Open),
        on("/{ds}", "GET", View)
            .queries("/canary", &QUERIES[..4])
            .get(["/canary"]),
        on("/{ds}", "POST", Write),
        on("/{ds}", "PUT DELETE", Above),
        on("/{ds}/sparql", "GET POST", View)
            .queries("/canary/sparql", &QUERIES)
            .get([
                "/canary/sparql",
                "/canary/sparql?query=SELECT%20*%20%7B%20%3Fs",
            ])
            .get([format!("/canary/sparql?at=4&query={}", enc(QUERIES[1]))])
            .send("POST", "/canary/sparql", SPARQL_QUERY, QUERIES[1]),
        on("/{ds}/sparql", "PUT DELETE", Unmet),
        on("/{ds}/query", "GET POST", View)
            .queries("/canary/query", &QUERIES[..4])
            .send(
                "POST",
                "/canary/query",
                FORM,
                &format!("query={}", enc(QUERIES[1])),
            ),
        on("/{ds}/query", "PUT DELETE", Unmet),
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
        on("/{ds}/data", "GET", View).get(graph_store("data")),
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
        on("/{ds}/data", "PUT DELETE", Above),
        on("/{ds}/get", "GET", View).get(graph_store("get")),
        on("/{ds}/get", "HEAD", Plain)
            .send("HEAD", "/canary/get?graph=urn:secret:graph", "", "")
            .send("HEAD", "/canary/get", "", ""),
        on("/{ds}/upload", "POST", Write),
        on("/{ds}/patch", "GET", Unmet),
        on("/{ds}/patch", "POST PUT DELETE", Write).send("POST", "/canary/patch", RDF_PATCH, PATCH),
        on("/{ds}/explain", "GET POST", Plain)
            .queries("/canary/explain", &QUERIES)
            .queries("/canary/explain?analyze=true", &QUERIES)
            .send("POST", "/canary/explain", SPARQL_QUERY, QUERIES[1])
            .plans(),
        on("/{ds}/check", "POST", Elsewhere),
        on("/{ds}/recall", "POST", Elsewhere),
        on("/{ds}/memory/link", "POST", Elsewhere),
        on("/{ds}/memory/template", "POST", Elsewhere),
        on("/{ds}/memory/timeline", "POST", Elsewhere),
        on("/{ds}/memory/episode", "POST", Elsewhere),
        on("/{ds}/sparql/diff", "POST", View).json(
            "/canary/sparql/diff",
            json!({"query": QUERIES[1], "from": 1, "to": 6}),
        ),
        on("/{ds}/sparql/diagnose", "POST", Elsewhere),
        on("/{ds}/sparql/explain", "POST", Elsewhere),
        on("/{ds}/ask", "POST", Elsewhere),
        on("/{ds}/facts", "POST", Elsewhere),
        on("/{ds}/memory/brief", "POST", Elsewhere),
        on("/{ds}/claims/resolve", "POST", Unmet),
        on("/{ds}/temporal/select", "POST", Unmet),
        on("/{ds}/claims", "POST", Write),
        on("/{ds}/claims/review", "POST", Write),
        on("/{ds}/claims/withdraw", "POST", Write),
        on("/{ds}/claims/identities", "POST", Unmet),
        on("/{ds}/claims/dependents", "POST", Unmet),
        on("/{ds}/sources", "GET POST", Elsewhere),
        on("/{ds}/text", "GET POST", View)
            .get(["", "&facets=true"].map(|x| format!("/canary/text?q=fox{x}")))
            .get(BOTH_GRAPHS.map(|g| format!("/canary/text?q=fox&graph={g}")))
            .send("POST", "/canary/text", FORM, "q=fox"),
        on("/{ds}/diff", "GET", View)
            .get(["/canary/diff?quads=true"])
            .get(["quads=true", "format=patch"].map(|x| format!("/canary/diff?from=1&{x}"))),
        on("/{ds}/changes", "GET", Above).get(["/canary/changes?after=0"]),
        on("/{ds}/history", "GET", Above).get([
            "/canary/history".to_string(),
            format!("/canary/history?iri={doc1}"),
        ]),
        on("/{ds}/shacl", "POST", Whole),
        on("/{ds}/shex", "POST", Whole),
        on("/{ds}/geo", "GET", View)
            .get(["/canary/geo?bbox=0,0,2,2"])
            .get(BOTH_GRAPHS.map(|g| format!("/canary/geo?bbox=0,0,2,2&graph={g}"))),
        on("/{ds}/prefixes", "GET", Plain),
        on("/{ds}/prefixes", "POST PUT DELETE", Above),
        on("/{ds}/graphql", "GET POST", View)
            .get([format!("/canary/graphql?query={}", enc(GRAPHQL))])
            .json("/canary/graphql", json!({"query": GRAPHQL})),
        on("/{ds}/graphql/schema", "GET", Plain),
        on("/$/graphql/{ds}", "GET", Plain),
        on("/$/graphql/{ds}", "PUT DELETE", Above),
        on("/$/graphql/{ds}/versions", "GET", Plain),
        on("/$/graphql/{ds}/draft", "GET", Plain),
        on("/{ds}/cypher", "GET POST", View)
            .get([format!(
                "/canary/cypher?query={}",
                enc("MATCH (n) RETURN n")
            )])
            .json(
                "/canary/cypher",
                json!({"statement": "MATCH (n)-[r]->(m) RETURN n, r, m"}),
            ),
        on("/$/cypher/{ds}", "GET", Plain),
        on("/$/cypher/{ds}", "PUT", Above),
        on("/{ds}/{*graph}", "GET", Unmet).get(["/canary/urn:secret:graph"]),
        on("/{ds}/{*graph}", "POST PUT DELETE", Write),
    ]
}
