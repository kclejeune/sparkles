//! What a caller without access can learn from any endpoint. Every route of
//! [`ROUTES`] has a row in [`matrix`], so a new endpoint fails
//! [`every_route_is_classified`] until its access is stated and probed.
//!
//! The probes run against servers that differ only in data hidden from the caller. A
//! canary token in an answer is a leak, and so is any other difference between the
//! servers, which also finds counts, estimates, scores and error messages that depend on
//! hidden data without naming it. The administrator's answers must contain a canary on
//! the routes that read data, so that a probe that reads nothing fails.

use super::*;
use futures_util::StreamExt;
use regex::Regex;
use serde_json::json;
use sparkles_runtime::auth::ROUTES;
use sparkles_runtime::http::catalog::{CATALOG, SETTINGS};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

mod matrix;
use matrix::{Acl, Probe, matrix};

const PUBLIC: &str = "urn:public:graph";
const SECRET: &str = "urn:secret:graph";
const NS: &str = "https://canary.example/";
const DOC: &str = "https://canary.example/Doc";
const SALARY: &str = "urn:protected:salary";

#[test]
fn every_route_is_classified() {
    let mut classified: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for row in matrix() {
        classified
            .entry(row.route)
            .or_default()
            .extend(row.methods.split(' '));
    }
    let mut wrong = Vec::new();
    // The settings route resolves each kind separately, with its own permissions.
    let mut check = |route: &str, mut want: Vec<&str>| {
        let mut have = classified.remove(route).unwrap_or_default();
        have.sort_unstable();
        want.sort_unstable();
        if have != want {
            wrong.push(format!("{route}: serves {want:?}, classified {have:?}"));
        }
    };
    for (route, methods) in ROUTES.iter() {
        if *route == SETTINGS {
            for (kind, setting) in &CATALOG.dataset_settings {
                check(
                    &route.replace("{kind}", kind),
                    setting.methods.keys().map(String::as_str).collect(),
                );
            }
        } else {
            check(route, methods.clone());
        }
    }
    wrong.extend(
        classified
            .keys()
            .map(|r| format!("{r}: classified, but not a route")),
    );
    assert!(
        wrong.is_empty(),
        "state who may call each route in acl_canary/matrix.rs, with probes that read its \
         data:\n{}",
        wrong.join("\n")
    );
}

/// The data that some callers may not see, which is all that differs between two servers.
#[derive(Clone, Copy)]
struct Hidden {
    graph: &'static str,
    graph_mark: &'static str,
    graph_items: usize,
    /// The licence of the source that the hidden graph was built from.
    graph_license: &'static str,
    triple_mark: &'static str,
    triple_items: usize,
}

const BASE: Hidden = Hidden {
    graph: SECRET,
    graph_mark: "zqgrapha",
    graph_items: 2,
    graph_license: "ODbL-1.0",
    triple_mark: "zqtriplea",
    triple_items: 2,
};

/// Differs from [`BASE`] in the hidden graph and the protected triples.
const OTHER_GRAPH: Hidden = Hidden {
    graph: "urn:secret:other",
    graph_mark: "zqgraphb",
    graph_items: 5,
    graph_license: "CC-BY-NC-4.0",
    triple_mark: "zqtripleb",
    triple_items: 4,
};

/// Differs from [`BASE`] in the protected triples only, for a caller who reads every graph.
const OTHER_TRIPLES: Hidden = Hidden {
    triple_mark: "zqtriplec",
    triple_items: 4,
    ..BASE
};

/// Every canary starts with one of these.
const GRAPH_CANARIES: &[&str] = &["zqgraph", "urn:secret:", "zqtriple"];
const TRIPLE_CANARIES: &[&str] = &["zqtriple"];

struct Caller {
    name: Option<&'static str>,
    canaries: &'static [&'static str],
    /// The server that differs from [`BASE`] only in what this caller may not see.
    twin: usize,
}

const CALLERS: &[Caller] = &[
    // without credentials
    Caller {
        name: None,
        canaries: GRAPH_CANARIES,
        twin: 1,
    },
    // reads the public dataset of the fixture and not this one
    Caller {
        name: Some("cpublic"),
        canaries: GRAPH_CANARIES,
        twin: 1,
    },
    // reads one graph
    Caller {
        name: Some("cgraph"),
        canaries: GRAPH_CANARIES,
        twin: 1,
    },
    // reads every graph, without the protected triples
    Caller {
        name: Some("ctriple"),
        canaries: TRIPLE_CANARIES,
        twin: 2,
    },
    // writes one graph
    Caller {
        name: Some("cwriter"),
        canaries: GRAPH_CANARIES,
        twin: 1,
    },
];

fn users() -> String {
    let user = |name: &str, grants: &str| {
        let password = user_pw(name);
        format!("[[users]]\nname = \"{name}\"\npassword = \"{password}\"\n{grants}\n")
    };
    let one_graph = |level: &str| {
        format!(
            "[[users.grants]]\ndataset = \"canary\"\nlevel = \"{level}\"\ngraphs = [\"{PUBLIC}\"]"
        )
    };
    [
        format!(
            "[[protections]]\nname = \"zqtriple-salary\"\ndataset = \"canary\"\n\
             predicates = [\"{SALARY}\"]\n\n\
             [[protections]]\nname = \"zqtriple-patient\"\ndataset = \"canary\"\n\
             classes = [\"urn:protected:Patient\"]\n"
        ),
        user("cadmin", "datasets = { canary = \"admin\" }"),
        // authors shared server dashboards, and reads no dataset
        user("cboards", "server = [\"dashboard:write\"]"),
        user("cpublic", "datasets = { public = \"read\" }"),
        user("cgraph", &one_graph("read")),
        user("ctriple", "datasets = { canary = \"read\" }"),
        user("cwriter", &one_graph("write")),
    ]
    .join("\n")
}

const PREFIXES: &str = "PREFIX ex: <https://canary.example/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX sh: <http://www.w3.org/ns/shacl#>
";

const PUBLIC_DATA: &str = r#"
ex:Doc a owl:Class ; rdfs:label "public fox class"@en .
ex:Report a owl:Class ; rdfs:subClassOf ex:Doc ; rdfs:label "public fox report"@en .
ex:knows a owl:ObjectProperty ; rdfs:domain ex:Doc .
ex:onto a owl:Ontology .
ex:doc1 a ex:Report ; rdfs:label "public fox one" ; ex:knows ex:doc2 ;
  geo:asWKT "POINT(1 1)"^^geo:wktLiteral .
ex:doc2 a ex:Doc ; rdfs:label "public fox two" ; ex:knows ex:doc3 .
ex:doc3 a ex:Doc .
ex:scheme a skos:ConceptScheme .
ex:concept a skos:Concept ; skos:inScheme ex:scheme ; skos:prefLabel "public fox concept"@en .
"#;

impl Hidden {
    /// The hidden graph: classes, shapes, instances, places and concepts that extend the
    /// public ones, so that every report over the public data would change with them.
    fn graph_data(&self) -> String {
        let m = self.graph_mark;
        let mut data = format!(
            r#"ex:C{m} a owl:Class ; rdfs:subClassOf ex:Doc ; rdfs:label "fox {m} class"@en .
            ex:P{m} a owl:DatatypeProperty .
            ex:doc1 a ex:C{m} ; ex:knows ex:end{m} . ex:end{m} ex:knows ex:doc3 .
            ex:S{m} a sh:NodeShape ; sh:targetClass ex:C{m}, ex:Doc ; sh:property ex:SP{m} .
            ex:SP{m} sh:path ex:P{m} ; sh:minCount 1 .
            "#
        );
        for i in 0..self.graph_items {
            data += &format!(
                r#"ex:n{i}{m} a ex:C{m}, ex:Doc ; rdfs:label "fox {m} {i}" ; ex:knows ex:doc1 ;
                  ex:P{m} "value {m} {i}" ; geo:asWKT "POINT(1 1.00{i})"^^geo:wktLiteral .
                ex:k{i}{m} a skos:Concept ; skos:inScheme ex:scheme ; skos:broader ex:concept ;
                  skos:prefLabel "fox {m} concept {i}"@en .
                "#
            );
        }
        data
    }

    /// Triples that the protections hide in the graphs everyone reads.
    fn protected_data(&self) -> String {
        let m = self.triple_mark;
        (0..self.triple_items)
            .map(|i| {
                format!(
                    r#"ex:doc1 <{SALARY}> "fox {m} {i}" .
                    ex:p{i}{m} a <urn:protected:Patient> ; rdfs:label "fox {m} patient {i}" ;
                      ex:knows ex:doc1 .
                    "#
                )
            })
            .collect()
    }
}

/// Send a request. An event stream is read until it is idle, since it does not end.
async fn send(app: &Router, user: Option<&str>, p: &Probe) -> R {
    let at = format!("{} {} as {user:?}", p.method, p.uri);
    let mut req = Request::builder()
        .method(p.method)
        .uri(&p.uri)
        .extension(ConnectInfo(default_peer()));
    if let Some(u) = user {
        req = req.header("authorization", b(u));
    }
    if !p.content_type.is_empty() {
        req = req.header("content-type", p.content_type);
    }
    let req = req.body(Body::from(p.body.clone())).unwrap();
    let limit = Duration::from_secs(60);
    let res = tokio::time::timeout(limit, app.clone().oneshot(req))
        .await
        .unwrap_or_else(|_| panic!("{at} does not answer"))
        .unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let events = headers
        .get("content-type")
        .is_some_and(|c| c.as_bytes().starts_with(b"text/event-stream"));
    let idle = if events {
        Duration::from_millis(400)
    } else {
        limit
    };
    let mut body = Vec::new();
    let mut chunks = res.into_body().into_data_stream();
    loop {
        match tokio::time::timeout(idle, chunks.next()).await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk.unwrap()),
            Ok(None) => break,
            Err(_) if events => break,
            Err(_) => panic!("{at} does not end"),
        }
    }
    R {
        status,
        headers,
        body,
    }
}

/// A server with the dataset `canary`, its indexes and everything that is derived from its
/// data or names its graphs. The servers have the same commits in the same order.
async fn server(h: Hidden) -> AuthServer {
    let s = build_with_dataset(
        users(),
        "canary",
        DbType::Persistent,
        "<urn:x:a> <urn:x:b> <urn:x:c> .",
        oxrdfio::RdfFormat::TriG,
    );
    let set_up = async |method: &'static str, uri: &str, content_type, body: String| {
        let p = Probe::new(method, uri, content_type, body);
        let r = send(&s.app, Some("alice"), &p).await;
        assert!(r.status.is_success(), "{method} {uri}: {}", r.text());
        // indexes and runs are built as tasks
        let start = std::time::Instant::now();
        while s.state.tasks.lock().iter().any(|t| t.active()) {
            assert!(start.elapsed() < Duration::from_secs(60), "{method} {uri}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let (g, m) = (h.graph, h.graph_mark);
    let (hidden, protected) = (h.graph_data(), h.protected_data());
    let late = format!(
        "DATA {{ GRAPH <{PUBLIC}> {{ ex:late a ex:Doc }} GRAPH <{g}> {{ ex:l{m} a ex:Doc }} }}"
    );
    for update in [
        format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ {PUBLIC_DATA} }} {PUBLIC_DATA} }}"),
        format!("INSERT DATA {{ GRAPH <{g}> {{ {hidden} }} }}"),
        format!("INSERT DATA {{ GRAPH <{PUBLIC}> {{ {protected} }} {protected} }}"),
        format!("INSERT {late}"),
        format!("DELETE {late}"),
    ] {
        let update = format!("{PREFIXES}{update}");
        set_up(
            "POST",
            "/api/v1/datasets/canary/update",
            matrix::SPARQL_UPDATE,
            update,
        )
        .await;
    }
    let vocabulary = |id: &str, prefix: &str, ns: String, graphs: &[&str]| {
        let graphs: Vec<J> = graphs
            .iter()
            .map(|g| json!({ "dataset": "canary", "graph": g }))
            .collect();
        json!({ "id": id, "kind": "vocabulary", "title": id, "license": "CC0-1.0",
                "namespaces": [{ "prefix": prefix, "iri": ns }], "graphs": graphs })
    };
    let hidden_ns = format!("https://hid{m}.example/");
    let mixed_ns = "https://mix.example/".to_string();
    let grants: Vec<J> = ["cgraph", "ctriple", "cwriter"]
        .iter()
        .flat_map(|u| {
            ["pubres", "mixres", "dsres"]
                .map(|r| json!({ "subject": format!("user:{u}"), "scope": r, "tier": "read-only" }))
        })
        .collect();
    let source = |id: &str, license: &str| {
        json!({ "id": id, "kind": "source", "title": format!("Title of {id}"),
                "license": license, "versions": [{ "version": "1" }] })
    };
    // built from one source for each graph, whose licences then apply to the graphs
    let hidden_source = format!("{m}src");
    let built = json!({ "id": "dsres", "kind": "dataset", "title": "dsres", "license": "CC0-1.0",
        "dataset": "canary", "versions": [{ "version": "1", "graphs": [
            { "graph": PUBLIC, "sources": [{ "resource": "pubsrc", "version": "1" }] },
            { "graph": g, "sources": [{ "resource": hidden_source, "version": "1" }] },
        ] }] });
    // only administrators of the server read where an alert is sent
    let dashboard = |scope: &str| {
        let mut board = matrix::dashboard("board1", scope, scope);
        board["panels"][0]["alerts"] =
            json!({ "notificationRoute": format!("route-{}", h.triple_mark) });
        board
    };
    let view = format!("SELECT ?s ?o WHERE {{ GRAPH <{g}> {{ ?s <{NS}knows> ?o }} }}");
    for (method, uri, body) in [
        ("PUT", "/api/v1/datasets/canary/indexes/text", json!({})),
        ("PUT", "/api/v1/datasets/canary/indexes/geo", json!({})),
        ("PUT", "/api/v1/datasets/canary/settings/cypher", json!({})),
        (
            "POST",
            "/api/v1/datasets/canary/reasoning",
            json!({ "profile": "rdfs", "dataGraphs": [PUBLIC, g], "ontologyGraphs": [PUBLIC, g] }),
        ),
        (
            "PUT",
            "/api/v1/datasets/canary/views/v1",
            json!({ "query": view, "principal": "cadmin" }),
        ),
        (
            "PUT",
            "/api/v1/datasets/canary/stored-queries/q1",
            json!({ "query": "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }" }),
        ),
        ("PUT", "/api/v1/dashboards/board1", dashboard("server")),
        (
            "PUT",
            "/api/v1/datasets/canary/dashboards/board1",
            dashboard("dataset"),
        ),
        (
            "PUT",
            "/api/v1/datasets/canary/algorithms/projections/p1",
            json!({ "predicates": [format!("{NS}knows")] }),
        ),
        (
            "POST",
            "/api/v1/datasets/canary/snapshots",
            json!({ "name": "s1" }),
        ),
        (
            "POST",
            "/api/v1/datasets/canary/branches",
            json!({ "name": "b1" }),
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            vocabulary("pubres", "ex", NS.into(), &[PUBLIC]),
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            vocabulary("hidres", "hid", hidden_ns, &[g]),
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            vocabulary("mixres", "mix", mixed_ns, &[PUBLIC, g]),
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            source("pubsrc", "CC-BY-4.0"),
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            source(&hidden_source, h.graph_license),
        ),
        ("POST", "/api/v1/server/catalog/resources", built),
        (
            "PUT",
            "/api/v1/server/catalog/grants",
            json!({ "grants": grants }),
        ),
    ] {
        set_up(method, uri, matrix::JSON, body.to_string()).await;
    }
    let sdl = format!(
        "extend schema @rdf(vocab: \"{NS}\") @prefix(name: \"rdfs\", iri: \
         \"http://www.w3.org/2000/01/rdf-schema#\")\n\
         type Doc {{ label: [String!]! @rdf(iri: \"rdfs:label\") knows: [Doc!]! }}\n"
    );
    set_up(
        "PUT",
        "/api/v1/datasets/canary/graphql/config",
        "application/graphql",
        sdl,
    )
    .await;
    s
}

/// What two servers with the same visible data may answer differently: times, and the
/// identifiers, digests and secrets that each server makes for itself. Entity tags and
/// digests cover whole records and are opaque to the caller.
fn normalized(r: &R, published: &[(&str, &str)]) -> String {
    const NOISE: &[(&str, &str)] = &[
        (
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "UUID",
        ),
        (r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d+)?(Z|\+00:00)", "TIME"),
        (
            r#""([A-Za-z]*(Ms|Millis|Seconds|Secs|ms|Nanos|Us))":\s*[0-9.e-]+"#,
            r#""$1":0"#,
        ),
        (r#""uptime":\s*\d+"#, r#""uptime":0"#),
        (r"\b[0-9a-f]{8}-[0-9a-f]{12}\b", "REQUEST"),
        (r"\b[0-9a-f]{24,64}\b", "HEX"),
        (r"\b(tok|spk)_[A-Za-z0-9_-]+", "TOKEN"),
        (r"\b[0-9A-Z]{4}-[0-9A-Z]{4}\b", "CODE"),
    ];
    static PATTERNS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        NOISE
            .iter()
            .map(|(re, to)| (Regex::new(re).unwrap(), *to))
            .collect()
    });
    let mut out = format!("{}\n", r.status);
    for (name, value) in &r.headers {
        if !matches!(
            name.as_str(),
            "date"
                | "etag"
                | "content-length"
                | "traceresponse"
                | "x-request-id"
                | "sparkles-ontology-etag"
                | "sparkles-ontology-generation"
        ) {
            out += &format!("{name}: {}\n", String::from_utf8_lossy(value.as_bytes()));
        }
    }
    out += &r.text();
    for (re, _) in published {
        out = Regex::new(re)
            .unwrap()
            .replace_all(&out, "PUBLISHED")
            .into();
    }
    for (re, to) in PATTERNS.iter() {
        out = re.replace_all(&out, *to).into();
    }
    out
}

/// The canaries in an answer, headers included. The caller already knows what its own
/// request says.
fn found<'a>(answer: &str, canaries: &[&'a str], p: &Probe) -> Vec<&'a str> {
    let uri = percent_encoding::percent_decode_str(&p.uri).decode_utf8_lossy();
    let asked = format!("{uri} {}", p.body);
    canaries
        .iter()
        .filter(|c| answer.contains(**c) && !asked.contains(**c))
        .copied()
        .collect()
}

/// The part of two answers around their first difference.
fn difference(a: &str, b: &str) -> String {
    let at = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let part = |s: &str| {
        let bytes = &s.as_bytes()[at.saturating_sub(60)..(at + 100).min(s.len())];
        String::from_utf8_lossy(bytes).into_owned()
    };
    format!("{:?} against {:?}", part(a), part(b))
}

/// The estimates that the plans in an answer give, which come from every graph.
fn estimates(answer: &str) -> Vec<&str> {
    static ESTIMATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""estimated\w*":\s*([^,}\s]+)"#).unwrap());
    ESTIMATE
        .captures_iter(answer)
        .map(|c| c.get(1).unwrap().as_str())
        .filter(|n| n.parse() != Ok(-1.0))
        .collect()
}

/// What is wrong with the statuses that the callers got from one row's probes.
fn unexpected(acl: Acl, statuses: &BTreeMap<&str, Vec<u16>>) -> Option<&'static str> {
    let of =
        |names: &[&str]| -> Vec<u16> { names.iter().flat_map(|n| statuses[n].clone()).collect() };
    let refused = |s: &[u16]| s.iter().all(|s| [401, 403, 404].contains(s));
    let answered = |s: &[u16]| s.iter().any(|s| (200..400).contains(s));
    let (outside, readers) = (of(&["", "cpublic"]), of(&["cgraph", "ctriple"]));
    let writer = of(&["cwriter"]);
    let admin = of(&["alice"]);
    let wrong = match acl {
        Acl::Open => {
            let s = of(&[""]);
            (s.iter().any(|s| [401, 403].contains(s))).then_some("an open route refuses a caller")
        }
        Acl::View | Acl::Plain if !answered(&readers) => Some("no probe answers a limited reader"),
        Acl::View | Acl::Plain | Acl::Unmet => None,
        Acl::Whole if [&readers[..], &writer].concat().iter().any(|s| *s != 403) => {
            Some("a limited caller is not refused")
        }
        Acl::Whole if admin.iter().any(|s| [401, 403].contains(s)) => {
            Some("the administrator is refused")
        }
        Acl::Whole => None,
        Acl::Above if !refused(&[&readers[..], &writer].concat()) => {
            Some("a caller below the needed level is not refused")
        }
        Acl::Above => None,
        Acl::Write => (!refused(&readers)).then_some("a reader is not refused"),
        Acl::Elsewhere => admin
            .iter()
            .any(|s| *s != 404)
            .then_some("the route is served by this crate"),
        Acl::MethodElsewhere => admin
            .iter()
            .any(|s| *s != 405)
            .then_some("expected a local route with this method absent"),
    };
    // the catalog and linked data have public parts, whose rows say `Open`
    wrong.or(
        (acl != Acl::Open && !acl.asks_anyone() && !refused(&outside))
            .then_some("a caller without access to the dataset is not refused"),
    )
}

/// What is wrong with the answers of the servers to a probe that states its statuses.
fn misanswered(p: &Probe, name: &str, answers: &[R]) -> Option<String> {
    if p.statuses.is_empty() {
        return None;
    }
    let want = p.statuses.iter().find(|(n, _)| *n == name).map(|(_, s)| *s);
    let got: Vec<u16> = answers.iter().map(|r| r.status.as_u16()).collect();
    got.iter().any(|s| Some(*s) != want).then(|| {
        format!(
            "{} {} as {name:?}: answers {got:?}, not {want:?}",
            p.method, p.uri
        )
    })
}

#[cfg(all(
    feature = "backup",
    feature = "cypher",
    feature = "fmt",
    feature = "geo",
    feature = "graphql",
    feature = "mcp",
    feature = "ontology",
    feature = "shacl",
    feature = "shex",
    feature = "text"
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_answer_depends_on_hidden_data() {
    let (a, b, c) = tokio::join!(server(BASE), server(OTHER_GRAPH), server(OTHER_TRIPLES));
    let servers = [a, b, c];
    let mut wrong = Vec::new();
    let requests = matrix().into_iter().map(|row| (row, false));
    let previews = matrix::previews().into_iter().map(|row| (row, true));
    for (row, preview) in requests.chain(previews) {
        let mut statuses: BTreeMap<&str, Vec<u16>> = BTreeMap::from([("alice", Vec::new())]);
        let mut shown = BTreeSet::new();
        let probes = row.probes();
        for p in &probes {
            for caller in CALLERS {
                // every server gets every request, so that their own counters agree
                let mut answers = Vec::new();
                for s in &servers {
                    answers.push(send(&s.app, caller.name, p).await);
                }
                let name = caller.name.unwrap_or_default();
                let at = format!("{} {} as {name:?}", p.method, p.uri);
                statuses
                    .entry(name)
                    .or_default()
                    .push(answers[0].status.as_u16());
                wrong.extend(misanswered(p, name, &answers));
                let [ours, twin] = [0, caller.twin].map(|i| normalized(&answers[i], row.published));
                for text in [&ours, &twin] {
                    let leaked = found(text, caller.canaries, p);
                    if !leaked.is_empty() {
                        wrong.push(format!("{at}: shows {leaked:?}"));
                    }
                }
                if row.plans {
                    let given = estimates(&ours);
                    if !given.is_empty() {
                        wrong.push(format!("{at}: shows estimates {given:?}"));
                    }
                } else if ours != twin {
                    let d = difference(&ours, &twin);
                    wrong.push(format!("{at}: depends on hidden data: {d}"));
                }
            }
            for (name, _) in p.statuses {
                if CALLERS.iter().any(|c| c.name.unwrap_or_default() == *name) {
                    continue;
                }
                let mut answers = Vec::new();
                for s in &servers {
                    answers.push(send(&s.app, Some(name), p).await);
                }
                wrong.extend(misanswered(p, name, &answers));
            }
            // the administrator only reads, so that the data stays the same
            if preview || row.acl.controlled(p.method) {
                for (i, s) in servers.iter().enumerate() {
                    let r = send(&s.app, Some("alice"), p).await;
                    if i == 0 {
                        statuses.get_mut("alice").unwrap().push(r.status.as_u16());
                        shown.extend(found(&normalized(&r, &[]), GRAPH_CANARIES, p));
                    }
                }
            }
        }
        let at = format!("{} {} ({:?})", row.methods, row.route, row.acl);
        if let Some(why) = unexpected(row.acl, &statuses) {
            wrong.push(format!("{at}: {why}: {statuses:?}"));
        }
        if row.acl == Acl::View && shown.is_empty() {
            wrong.push(format!(
                "{at}: no probe shows the administrator hidden data"
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The catalog names the graphs of a dataset and the licences that apply to them. Each
/// caller gets all of those of the graphs it reads, and nothing of the others.
#[cfg(all(
    feature = "cypher",
    feature = "geo",
    feature = "graphql",
    feature = "ontology",
    feature = "text"
))]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_catalog_shows_each_caller_the_graphs_it_reads() {
    let s = server(BASE).await;
    let get = async |user: &str, uri: &str| {
        let r = send(&s.app, Some(user), &Probe::new("GET", uri, "", "")).await;
        assert_eq!(r.status, StatusCode::OK, "{user} {uri}: {}", r.text());
        r
    };
    // the values of `key` in the objects of a list
    let each = |list: &J, key: &str| -> Vec<String> {
        let list = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
        list.iter()
            .map(|x| x[key].as_str().unwrap().to_string())
            .collect()
    };
    let public = json!({ "graph": PUBLIC, "class": "attribution", "redistributable": true,
        "obligations": ["dsres 1", "pubsrc 1"] });
    let secret = json!({ "graph": SECRET, "class": "share-alike", "redistributable": true,
        "obligations": ["dsres 1", "zqgraphasrc 1"] });
    for (user, reads_secret) in [
        ("cgraph", false),
        ("cwriter", false),
        ("ctriple", true),
        ("alice", true),
    ] {
        let shown = |public: J, secret: J| {
            if reads_secret {
                vec![public, secret]
            } else {
                vec![public]
            }
        };
        let names = shown(json!(PUBLIC), json!(SECRET));
        let r = get(user, "/api/v1/server/catalog/resources/dsres/license")
            .await
            .json();
        assert_eq!(
            r["graphs"],
            json!(shown(public.clone(), secret.clone())),
            "{user}"
        );
        let mut licences: Vec<(String, String)> = each(&r["obligations"], "resource")
            .into_iter()
            .zip(each(&r["obligations"], "license"))
            .collect();
        licences.sort();
        let mut want = vec![("dsres", "CC0-1.0"), ("pubsrc", "CC-BY-4.0")];
        if reads_secret {
            want.push(("zqgraphasrc", "ODbL-1.0"));
        }
        let want: Vec<_> = want
            .iter()
            .map(|(r, l)| (r.to_string(), l.to_string()))
            .collect();
        assert_eq!(licences, want, "{user}");
        let class = if reads_secret {
            "share-alike"
        } else {
            "attribution"
        };
        assert_eq!(r["class"], class, "{user}");

        // the title and the page of a source need a catalog grant for it, and a licence
        // names its graphs unless it covers all that the caller reads
        let part = |id: &str, licence: &str, class: &str, graph: &str| {
            let mut s = if user == "alice" {
                let page = format!("https://spdx.org/licenses/{licence}.html");
                format!("\nTitle of {id} 1 ({id})\n  Licence: {licence} ({class})\n  {page}\n")
            } else {
                format!("\n{id} 1 ({id})\n  Licence: {licence} ({class})\n")
            };
            if reads_secret {
                s += &format!("  Graphs: {graph}\n");
            }
            s
        };
        let mut want = "NOTICE for dsres (dsres version 1)\n\n\
             This data combines material under the licences below.\n\n\
             dsres 1 (dsres)\n  Licence: CC0-1.0 (open)\n  \
             https://spdx.org/licenses/CC0-1.0.html\n"
            .to_string();
        want += &part("pubsrc", "CC-BY-4.0", "attribution", PUBLIC);
        if reads_secret {
            want += &part("zqgraphasrc", "ODbL-1.0", "share-alike", SECRET);
        }
        let notice = get(user, "/api/v1/server/catalog/resources/dsres/notice")
            .await
            .text();
        assert_eq!(notice, want, "{user}");

        let r = get(user, "/api/v1/server/catalog/resources/dsres")
            .await
            .json();
        let graphs = each(&r["versions"][0]["graphs"], "graph");
        assert_eq!(json!(graphs), json!(names), "{user}");
        let r = get(user, "/api/v1/server/catalog/resources/mixres")
            .await
            .json();
        assert_eq!(json!(each(&r["graphs"], "graph")), json!(names), "{user}");

        let r = get(user, "/api/v1/server/catalog/resources/mixres/header")
            .await
            .json();
        assert_eq!(json!(each(&r["graphs"], "graph")), json!(names), "{user}");
        assert_eq!(r["graphs"][0]["header"], format!("{NS}onto"), "{user}: {r}");
        if reads_secret {
            // the hidden graph has no ontology header
            assert_eq!(r["graphs"][1]["found"], false, "{user}: {r}");
        }
    }
}
