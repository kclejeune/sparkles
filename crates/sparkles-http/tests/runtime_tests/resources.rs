//! The resource catalog: the model's checks, references, licence propagation, the
//! NOTICE, the DCAT description, the file format and the routes.

#[allow(unused_imports)]
mod parent_imports {
    pub use parking_lot::Mutex;
    pub use serde::{Deserialize, Serialize};
    pub use sparkles_runtime::resources::license::Class;
    pub use std::collections::BTreeSet;
    pub use std::fs::Metadata;
    pub use std::path::{Path, PathBuf};
    pub use std::sync::{Arc, LazyLock};
}
#[allow(unused_imports)]
use parent_imports::*;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value as J, json};
use sparkles::io::Source;
use sparkles::store::StoreOptions;
use sparkles_runtime::resources::*;
use sparkles_runtime::state::{AppState, DbType};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const VOCAB: &str = r#"
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix dct: <http://purl.org/dc/terms/> .
@prefix vann: <http://purl.org/vocab/vann/> .
<http://ex/vocab/g> {
  <http://ex/v#> a owl:Ontology ;
    owl:versionInfo "2.0" ;
    dct:license <https://spdx.org/licenses/CC-BY-4.0.html> ;
    dct:title "Example vocabulary" ;
    vann:preferredNamespacePrefix "exv" ;
    vann:preferredNamespaceUri "http://ex/v#" .
}
"#;

fn input(kind: Kind, title: &str) -> ResourceInput {
    ResourceInput {
        kind,
        title: title.into(),
        description: None,
        homepage: None,
        ownership: Ownership::Owned,
        license: None,
        license_class: None,
        license_url: None,
        attribution: None,
        namespaces: Vec::new(),
        graphs: Vec::new(),
        dataset: None,
        iri_policy: None,
    }
}

fn version(v: &str) -> VersionInput {
    VersionInput {
        version: v.into(),
        ..Default::default()
    }
}

fn pin(r: &str, v: &str) -> Pin {
    Pin {
        resource: r.into(),
        version: v.into(),
    }
}

#[test]
fn ids_versions_and_members_are_checked() {
    assert!(valid_id("osm") && valid_id("a.b_c-1") && !valid_id("-x") && !valid_id(""));
    assert!(!valid_id(&"x".repeat(65)) && !valid_id("a b"));
    assert!(valid_version("2024-01+1") && !valid_version("1 0") && !valid_version(""));
    let mut i = input(Kind::Source, "S");
    assert!(check_input(&i).is_ok());
    i.ownership = Ownership::Mirrored;
    assert!(message(&check_input(&i).unwrap_err()).contains("item 81"));
    i.ownership = Ownership::Synced;
    assert!(message(&check_input(&i).unwrap_err()).contains("item 339"));
    i.ownership = Ownership::Owned;
    i.namespaces.push(Namespace {
        prefix: "x".into(),
        iri: "http://ex/x#".into(),
    });
    assert!(message(&check_input(&i).unwrap_err()).contains("vocabulary"));
    let mut v = input(Kind::Vocabulary, "V");
    v.namespaces = i.namespaces.clone();
    assert!(check_input(&v).is_ok());
    v.namespaces.push(Namespace {
        prefix: "x".into(),
        iri: "http://ex/y#".into(),
    });
    assert!(check_input(&v).is_err());
    let mut l = input(Kind::Source, "L");
    l.license = Some("LicenseRef-x".into());
    assert!(message(&check_input(&l).unwrap_err()).contains("licenseClass"));
    l.license_class = Some(license::Class::Restricted);
    assert!(check_input(&l).is_ok());
    l.license = None;
    assert!(check_input(&l).is_err(), "a class without a licence");
    let mut t = input(Kind::Source, " ");
    assert!(check_input(&t).is_err());
    t.title = "a\u{1}".into();
    assert!(check_input(&t).is_err());
    let mut d = version("1");
    d.distributions.push(Distribution {
        url: "https://ex/d.nt".into(),
        media_type: Some("application/n-triples".into()),
        byte_size: Some(10),
        sha256: Some("AB".repeat(32)),
    });
    assert!(check_version(Kind::Source, &d).is_ok());
    d.distributions[0].sha256 = Some("xyz".into());
    assert!(check_version(Kind::Source, &d).is_err());
    d.distributions[0].sha256 = None;
    d.distributions[0].media_type = Some("nope".into());
    assert!(check_version(Kind::Source, &d).is_err());
    let mut g = version("1");
    g.graphs.push(GraphRecord {
        graph: "http://ex/g".into(),
        sources: Vec::new(),
    });
    assert!(check_version(Kind::Source, &g).is_err());
    assert!(check_version(Kind::Dataset, &g).is_ok());
    g.issued = Some("2024-13-40".into());
    assert!(check_version(Kind::Dataset, &g).is_err());
    g.issued = Some("2024-02-01".into());
    assert!(check_version(Kind::Dataset, &g).is_ok());
}

/// A catalog in memory with a source, a vocabulary importing a second vocabulary, and a
/// dataset whose graphs come from the source and the vocabulary.
fn sample() -> Resources {
    let r = Resources::in_dir(Path::new(""));
    let mut osm = input(Kind::Source, "OpenStreetMap");
    osm.license = Some("ODbL-1.0".into());
    osm.attribution = Some("© OpenStreetMap contributors".into());
    r.admin()
        .create("osm", osm, vec![version("2024"), version("2025")], "admin")
        .unwrap();
    let mut base = input(Kind::Vocabulary, "Base");
    base.license = Some("CC0-1.0".into());
    base.namespaces.push(Namespace {
        prefix: "base".into(),
        iri: "http://ex/base#".into(),
    });
    r.admin()
        .create("base", base, vec![version("1")], "admin")
        .unwrap();
    let mut v = input(Kind::Vocabulary, "Example vocabulary");
    v.license = Some("CC-BY-4.0".into());
    v.namespaces.push(Namespace {
        prefix: "exv".into(),
        iri: "http://ex/v#".into(),
    });
    v.graphs.push(Location {
        dataset: "ds".into(),
        graph: "http://ex/vocab/g".into(),
    });
    let mut v2 = version("2.0");
    v2.imports.push(pin("base", "1"));
    r.admin().create("exv", v, vec![v2], "admin").unwrap();
    let mut imdb = input(Kind::Source, "IMDb");
    imdb.license = Some("LicenseRef-imdb".into());
    imdb.license_class = Some(license::Class::Restricted);
    r.admin()
        .create("imdb", imdb, vec![version("1")], "admin")
        .unwrap();
    r
}

#[test]
fn references_pin_existing_versions_and_block_removal() {
    let r = sample();
    let mut bad = version("3");
    bad.imports.push(pin("base", "9"));
    assert_eq!(
        r.admin().add_version("exv", bad, "a").unwrap_err(),
        no_such_version("base", "9")
    );
    assert!(matches!(
        r.admin().add_version("exv", version("2.0"), "a"),
        Err(Error::Conflict("version-exists", _))
    ));
    assert!(matches!(
        r.admin().delete("base", None),
        Err(Error::Conflict("resource-in-use", m)) if m.contains("exv 2.0")
    ));
    assert!(matches!(
        r.admin().delete_version("base", "1", "a"),
        Err(Error::Conflict("resource-in-use", _))
    ));
    // a resource's own versions do not keep it
    let mut own = version("2026");
    own.imports.push(pin("osm", "2024"));
    r.admin().add_version("osm", own, "a").unwrap();
    assert!(matches!(
        r.admin().delete_version("osm", "2024", "a"),
        Err(Error::Conflict("resource-in-use", _))
    ));
    r.admin().delete("osm", None).unwrap();
    // a namespace belongs to one vocabulary
    let mut dup = input(Kind::Vocabulary, "Dup");
    dup.namespaces.push(Namespace {
        prefix: "other".into(),
        iri: "http://ex/v#".into(),
    });
    assert!(matches!(
        r.admin().create("dup", dup, Vec::new(), "a"),
        Err(Error::Conflict("namespace-owned", m)) if m.contains("exv")
    ));
    // the kind stays
    assert!(
        r.admin()
            .replace("exv", input(Kind::Source, "X"), None, "a")
            .is_err()
    );
}

#[test]
fn obligations_propagate_and_the_gate_warns_unless_enforced() {
    let r = sample();
    let mut ds = input(Kind::Dataset, "Built");
    ds.license = Some("CC-BY-4.0".into());
    ds.dataset = Some("ds".into());
    let mut v = version("1");
    v.graphs.push(GraphRecord {
        graph: "http://ex/osm".into(),
        sources: vec![pin("osm", "2025")],
    });
    v.graphs.push(GraphRecord {
        graph: "http://ex/vocab".into(),
        sources: vec![pin("exv", "2.0")],
    });
    r.admin().create("built", ds, vec![v], "a").unwrap();
    let c = r.read().unwrap();
    let rep = report::license_report(&c, "built", None, license::Policy::Warn).unwrap();
    assert_eq!(rep.class, license::Class::ShareAlike);
    assert!(rep.redistributable);
    assert_eq!(rep.verdict, license::Verdict::Allow);
    let g: Vec<(&str, license::Class)> = rep
        .graphs
        .iter()
        .map(|g| (g.graph.as_str(), g.class))
        .collect();
    assert_eq!(
        g,
        [
            ("http://ex/osm", license::Class::ShareAlike),
            ("http://ex/vocab", license::Class::Attribution)
        ]
    );
    // the vocabulary graph carries the import's licence too
    assert!(rep.graphs[1].obligations.contains(&"base 1".to_string()));
    let n = report::notice(&rep);
    assert!(n.contains("© OpenStreetMap contributors"), "{n}");
    assert!(n.contains("https://spdx.org/licenses/ODbL-1.0.html"), "{n}");
    assert!(n.contains("Graphs: http://ex/osm"), "{n}");

    // a restricted source makes its graph and the version not redistributable
    let mut v2 = version("2");
    v2.graphs.push(GraphRecord {
        graph: "http://ex/movies".into(),
        sources: vec![pin("imdb", "1")],
    });
    r.admin().add_version("built", v2, "a").unwrap();
    let c = r.read().unwrap();
    let warn = report::license_report(&c, "built", None, license::Policy::Warn).unwrap();
    assert_eq!(warn.class, license::Class::Restricted);
    assert_eq!(warn.verdict, license::Verdict::Warn);
    assert_eq!(warn.unaccepted, ["imdb"]);
    let enforce = report::license_report(&c, "built", None, license::Policy::Enforce).unwrap();
    assert_eq!(enforce.verdict, license::Verdict::Refuse);
    let old = report::license_report(&c, "built", Some("1"), license::Policy::Enforce).unwrap();
    assert_eq!(old.verdict, license::Verdict::Allow);

    // acceptance is reported, and a licence change withdraws it
    r.admin().accept("imdb", "root").unwrap();
    let c = r.read().unwrap();
    let rep = report::license_report(&c, "built", None, license::Policy::Warn).unwrap();
    assert!(rep.unaccepted.is_empty());
    assert!(matches!(
        r.admin().accept("osm", "root"),
        Err(Error::Conflict("not-restricted", _))
    ));
    let mut imdb = find(&c, "imdb").unwrap().input.clone();
    imdb.license = Some("LicenseRef-imdb-2".into());
    let after = r.admin().replace("imdb", imdb, None, "root").unwrap();
    assert!(after.acceptance.is_none());
    // a new version under other terms leaves an old acceptance stale
    r.admin().accept("imdb", "root").unwrap();
    let mut nc = version("2");
    nc.license = Some("CC-BY-NC-4.0".into());
    let r2 = r.admin().add_version("imdb", nc, "root").unwrap();
    assert!(r2.acceptance.is_some() && !r2.accepted());

    // a missing licence is unknown
    r.admin()
        .create(
            "mine",
            input(Kind::Dataset, "Mine"),
            vec![version("1")],
            "a",
        )
        .unwrap();
    let c = r.read().unwrap();
    let rep = report::license_report(&c, "mine", None, license::Policy::Warn).unwrap();
    assert_eq!(rep.class, license::Class::Unknown);
    assert!(!rep.redistributable && rep.warnings[0].contains("no licence"));
}

#[test]
fn the_catalog_is_described_in_dcat() {
    let r = sample();
    let mut v = version("2.1");
    v.license = Some("CC-BY-4.0 OR MIT".into());
    v.issued = Some("2025-01-02".into());
    v.distributions.push(Distribution {
        url: "https://ex/v.ttl".into(),
        media_type: Some("text/turtle".into()),
        byte_size: Some(1234),
        sha256: Some("0f".repeat(32)),
    });
    v.imports.push(pin("base", "1"));
    r.admin().add_version("exv", v, "a").unwrap();
    let c = r.read().unwrap();
    let nt = rdf::describe(&c, Some("exv"), oxrdfio::RdfFormat::NTriples);
    for want in [
        "<urn:x-sparkles:resources> <http://www.w3.org/ns/dcat#dataset> <urn:x-sparkles:resource:exv>",
        "<urn:x-sparkles:resource:exv> <http://purl.org/dc/terms/license> <http://spdx.org/licenses/CC-BY-4.0>",
        "<urn:x-sparkles:resource:exv> <http://www.w3.org/ns/dcat#hasCurrentVersion> <urn:x-sparkles:resource:exv/2.1>",
        "<urn:x-sparkles:resource:exv/2.1> <http://www.w3.org/ns/dcat#previousVersion> <urn:x-sparkles:resource:exv/2.0>",
        "<urn:x-sparkles:resource:exv/2.1> <http://www.w3.org/ns/prov#wasDerivedFrom> <urn:x-sparkles:resource:base/1>",
        "<http://www.w3.org/ns/dcat#mediaType> <https://www.iana.org/assignments/media-types/text/turtle>",
        "\"1234\"^^<http://www.w3.org/2001/XMLSchema#nonNegativeInteger>",
        "<http://spdx.org/rdf/terms#algorithm> <http://spdx.org/rdf/terms#checksumAlgorithm_sha256>",
        "<http://purl.org/vocab/vann/preferredNamespacePrefix> \"exv\"",
        "<http://rdfs.org/ns/void#inDataset> <urn:x-sparkles:dataset:ds>",
        "\"CC-BY-4.0 OR MIT\"",
        "\"2025-01-02\"^^<http://www.w3.org/2001/XMLSchema#date>",
    ] {
        assert!(nt.contains(want), "{want} missing from\n{nt}");
    }
    assert!(!nt.contains("resource:osm"));
    // every syntax the description offers parses back
    let ttl = rdf::describe(&c, None, oxrdfio::RdfFormat::Turtle);
    let n = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::Turtle)
        .for_slice(ttl.as_bytes())
        .count();
    assert!(n > 40, "{n}");
}

#[test]
fn a_file_of_an_unknown_format_is_refused_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let r = Resources::in_dir(dir.path());
    assert!(r.read().unwrap().resources.is_empty());
    r.admin()
        .create("s", input(Kind::Source, "S"), Vec::new(), "a")
        .unwrap();
    let f = dir.path().join(FILE);
    let v: J = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    assert_eq!(v["format"], 1);
    // adding versionIri or snapshot writes format 2
    let mut v2 = version("1.0");
    v2.version_iri = Some("http://ex/s/1.0".into());
    v2.snapshot = Some("commit:1".into());
    r.admin().add_version("s", v2, "a").unwrap();
    let v: J = serde_json::from_slice(&std::fs::read(&f).unwrap()).unwrap();
    assert_eq!(v["format"], 2);
    assert_eq!(
        r.read().unwrap().resources[0].versions[0]
            .input
            .version_iri
            .as_deref(),
        Some("http://ex/s/1.0")
    );
    // format 1 carrying format 2 fields (populated or explicit null) is rejected
    let mut downgraded = v.clone();
    downgraded["format"] = json!(1);
    std::fs::write(&f, serde_json::to_vec(&downgraded).unwrap()).unwrap();
    assert!(matches!(r.read(), Err(Error::Unreadable(m)) if m.contains("format 2")));
    for field in ["versionIri", "snapshot"] {
        let mut with_null = json!({
            "format": 1,
            "resources": [{
                "id": "s",
                "kind": "source",
                "title": "S",
                "versions": [{
                    "version": "1.0",
                    "added": {"by": "a", "at": "2026-01-01T00:00:00Z"}
                }],
                "created": {"by": "a", "at": "2026-01-01T00:00:00Z"},
                "modified": {"by": "a", "at": "2026-01-01T00:00:00Z"}
            }]
        });
        with_null["resources"][0]["versions"][0][field] = J::Null;
        std::fs::write(&f, serde_json::to_vec(&with_null).unwrap()).unwrap();
        assert!(
            matches!(r.read(), Err(Error::Unreadable(m)) if m.contains("format 2")),
            "format 1 must reject explicit null {field}"
        );
    }
    // a newer unknown format is refused and left untouched
    let newer = br#"{"format": 5, "resources": []}"#;
    std::fs::write(&f, newer).unwrap();
    let e = r.read().unwrap_err();
    assert!(
        matches!(&e, Error::Unreadable(m) if m.contains("newer release")),
        "{e:?}"
    );
    assert!(matches!(
        r.admin()
            .create("t", input(Kind::Source, "T"), Vec::new(), "a"),
        Err(Error::Unreadable(_))
    ));
    assert_eq!(std::fs::read(&f).unwrap(), newer);
    std::fs::write(&f, b"{not json").unwrap();
    assert!(matches!(r.read(), Err(Error::Unreadable(_))));
    // a file that breaks the catalog's rules is unreadable too
    std::fs::write(
        &f,
        br#"{"format":1,"resources":[{"id":"-bad","kind":"source","title":"x","created":{"by":"a","at":"t"},"modified":{"by":"a","at":"t"}}]}"#,
    )
    .unwrap();
    assert!(matches!(r.read(), Err(Error::Unreadable(_))));
}

#[cfg(unix)]
#[test]
fn export_catalog_cache_detects_replacement_with_same_length_and_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let resources = Resources::at_dir(dir.path());
    resources
        .admin()
        .create("source", input(Kind::Source, "Original"), vec![], "local")
        .unwrap();
    let original = resources.read_for_export().unwrap();
    assert!(Arc::ptr_eq(
        &original,
        &resources.read_for_export().unwrap()
    ));

    let path = dir.path().join(FILE);
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let updated = std::fs::read_to_string(&path)
        .unwrap()
        .replace("Original", "Replaced");
    let replacement = dir.path().join("replacement.json");
    std::fs::write(&replacement, updated).unwrap();
    std::fs::File::open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    std::fs::rename(replacement, &path).unwrap();

    let updated = resources.read_for_export().unwrap();
    assert_eq!(updated.resources[0].input.title, "Replaced");
    assert!(!Arc::ptr_eq(&original, &updated));
    std::fs::remove_file(path).unwrap();
    assert!(resources.read_for_export().unwrap().resources.is_empty());
}

// ------------------------------------------------------------------- routes ------

struct Server {
    _dir: tempfile::TempDir,
    st: Arc<AppState>,
    app: Router,
}

fn server(read_only: bool, policy: license::Policy) -> Server {
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.read_only = read_only;
    st.license_policy = policy;
    let st = Arc::new(st);
    let ds = st.attach("ds", DbType::Mem, None).unwrap();
    ds.store
        .load(&[Source::from_bytes(
            VOCAB.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = crate::router(st.clone());
    Server { _dir: dir, st, app }
}

struct Resp {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> J {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&self.body)))
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn code(&self) -> String {
        self.json()["code"].as_str().unwrap_or_default().to_string()
    }
}

async fn send(app: &Router, req: Request<Body>) -> Resp {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Resp {
        status,
        headers,
        body,
    }
}

fn req(method: &str, uri: &str, body: Option<J>) -> Request<Body> {
    let b = Request::builder().method(method).uri(uri);
    match body {
        Some(j) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(j.to_string()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    }
}

fn vocabulary() -> J {
    json!({
        "id": "exv",
        "kind": "vocabulary",
        "title": "Example vocabulary",
        "license": "CC-BY-4.0",
        "namespaces": [{"prefix": "exv", "iri": "http://ex/v#"}],
        "graphs": [{"dataset": "ds", "graph": "http://ex/vocab/g"}],
        "versions": [{"version": "2.0", "issued": "2024-05-01"}],
    })
}

#[tokio::test]
async fn resources_are_created_read_replaced_and_removed() {
    let s = server(false, license::Policy::Warn);
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(vocabulary()),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(
        r.headers[header::LOCATION],
        "/api/v1/server/catalog/resources/exv"
    );
    let tag = r.headers[header::ETAG].to_str().unwrap().to_string();
    assert_eq!(r.json()["versions"][0]["added"]["by"], "local");
    let again = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(vocabulary()),
        ),
    )
    .await;
    assert_eq!(
        (again.status, again.code().as_str()),
        (StatusCode::CONFLICT, "resource-exists")
    );
    let list = send(&s.app, req("GET", "/api/v1/server/catalog/resources", None))
        .await
        .json();
    assert_eq!(list["resources"][0]["id"], "exv");
    let one = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/exv", None),
    )
    .await;
    assert_eq!(one.headers[header::ETAG].to_str().unwrap(), tag);
    let ttl = send(
        &s.app,
        Request::get("/api/v1/server/catalog/resources")
            .header(header::ACCEPT, "text/turtle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert!(
        ttl.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/turtle")
    );
    assert!(ttl.text().contains("dcat:Catalog"), "{}", ttl.text());
    let nt = send(
        &s.app,
        req(
            "GET",
            "/api/v1/server/catalog/resources/exv?format=ntriples",
            None,
        ),
    )
    .await;
    assert!(nt.text().contains("<urn:x-sparkles:resource:exv>"));

    // members the catalog sets, unknown members and versions in a PUT are refused
    for (body, needle) in [
        (
            json!({"kind": "source", "title": "x", "created": {}}),
            "set by the catalog",
        ),
        (
            json!({"kind": "source", "title": "x", "colour": 1}),
            "not a member",
        ),
        (
            json!({"kind": "vocabulary", "title": "x", "versions": []}),
            "versions change",
        ),
    ] {
        let r = send(
            &s.app,
            req("PUT", "/api/v1/server/catalog/resources/exv", Some(body)),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert!(r.text().contains(needle), "{}", r.text());
    }
    let mut body = vocabulary();
    let o = body.as_object_mut().unwrap();
    o.remove("versions");
    o.insert("title".into(), json!("Renamed"));
    let stale = send(
        &s.app,
        Request::put("/api/v1/server/catalog/resources/exv")
            .header(header::IF_MATCH, "\"nope\"")
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    let ok = send(
        &s.app,
        Request::put("/api/v1/server/catalog/resources/exv")
            .header(header::IF_MATCH, &tag)
            .body(Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert_eq!(ok.json()["title"], "Renamed");
    assert_eq!(ok.json()["versions"].as_array().unwrap().len(), 1);

    // versions are added and removed, never changed
    let v = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/exv/versions",
            Some(json!({"version": "2.1"})),
        ),
    )
    .await;
    assert_eq!(v.status, StatusCode::CREATED, "{}", v.text());
    let dup = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/exv/versions",
            Some(json!({"version": "2.1"})),
        ),
    )
    .await;
    assert_eq!(dup.code(), "version-exists");
    let gone = send(
        &s.app,
        req(
            "DELETE",
            "/api/v1/server/catalog/resources/exv/versions/9",
            None,
        ),
    )
    .await;
    assert_eq!(
        (gone.status, gone.code().as_str()),
        (StatusCode::NOT_FOUND, "no-such-version")
    );
    assert_eq!(
        send(
            &s.app,
            req(
                "DELETE",
                "/api/v1/server/catalog/resources/exv/versions/2.1",
                None
            )
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    // a dataset resource pins the vocabulary, which then cannot go
    let ds = json!({
        "id": "built", "kind": "dataset", "title": "Built", "dataset": "ds",
        "versions": [{"version": "1", "graphs": [{"graph": "http://ex/vocab/g",
            "sources": [{"resource": "exv", "version": "2.0"}]}]}],
    });
    assert_eq!(
        send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(ds))
        )
        .await
        .status,
        StatusCode::CREATED
    );
    let used = send(
        &s.app,
        req("DELETE", "/api/v1/server/catalog/resources/exv", None),
    )
    .await;
    assert_eq!(
        (used.status, used.code().as_str()),
        (StatusCode::CONFLICT, "resource-in-use")
    );
    assert_eq!(
        send(
            &s.app,
            req("DELETE", "/api/v1/server/catalog/resources/built", None)
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(
            &s.app,
            req("DELETE", "/api/v1/server/catalog/resources/exv", None)
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    let missing = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/exv", None),
    )
    .await;
    assert_eq!(missing.code(), "no-such-resource");
    // a mirrored resource names the work it waits for
    let m = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(json!({"id": "m", "kind": "source", "title": "M", "ownership": "mirrored"})),
        ),
    )
    .await;
    assert_eq!(m.status, StatusCode::BAD_REQUEST);
    assert!(m.text().contains("item 81"));
    assert!(s.st.data_dir.join(FILE).exists());
}

#[tokio::test]
async fn licence_reports_follow_the_policy() {
    for (policy, verdict) in [
        (license::Policy::Warn, "warn"),
        (license::Policy::Enforce, "refuse"),
    ] {
        let s = server(false, policy);
        let src = json!({"id": "imdb", "kind": "source", "title": "IMDb",
            "license": "LicenseRef-imdb", "licenseClass": "restricted",
            "versions": [{"version": "1"}]});
        assert_eq!(
            send(
                &s.app,
                req("POST", "/api/v1/server/catalog/resources", Some(src))
            )
            .await
            .status,
            StatusCode::CREATED
        );
        let rep = send(
            &s.app,
            req("GET", "/api/v1/server/catalog/resources/imdb/license", None),
        )
        .await
        .json();
        assert_eq!(rep["verdict"], verdict);
        assert_eq!(
            rep["policy"],
            if verdict == "warn" { "warn" } else { "enforce" }
        );
        assert_eq!(rep["class"], "restricted");
        assert_eq!(rep["unaccepted"], json!(["imdb"]));
        let acc = send(
            &s.app,
            req(
                "POST",
                "/api/v1/server/catalog/resources/imdb/acceptance",
                None,
            ),
        )
        .await;
        assert_eq!(acc.status, StatusCode::OK, "{}", acc.text());
        assert!(acc.json()["acceptance"]["at"].is_string());
        let rep = send(
            &s.app,
            req(
                "GET",
                "/api/v1/server/catalog/resources/imdb/license?version=1",
                None,
            ),
        )
        .await
        .json();
        assert!(rep.get("unaccepted").is_none(), "{rep}");
        let w = send(
            &s.app,
            req(
                "DELETE",
                "/api/v1/server/catalog/resources/imdb/acceptance",
                None,
            ),
        )
        .await
        .json();
        assert!(w.get("acceptance").is_none());
        let n = send(
            &s.app,
            req("GET", "/api/v1/server/catalog/resources/imdb/notice", None),
        )
        .await;
        assert!(
            n.headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/plain")
        );
        assert!(
            n.text().contains("LicenseRef-imdb (restricted)"),
            "{}",
            n.text()
        );
        assert!(n.text().contains("may not be redistributed"));
        let none = send(
            &s.app,
            req(
                "GET",
                "/api/v1/server/catalog/resources/imdb/license?version=7",
                None,
            ),
        )
        .await;
        assert_eq!(none.code(), "no-such-version");
    }
}

#[tokio::test]
async fn graph_downloads_and_server_dumps_apply_the_licence_policy() {
    use sparkles_runtime::resources::export::{
        POLICY_HEADER, REFUSED_CODE, WARNING_CODE, WARNING_HEADER,
    };
    for policy in [license::Policy::Warn, license::Policy::Enforce] {
        let s = server(false, policy);
        let mut resource = vocabulary();
        resource["license"] = "CC-BY-NC-4.0".into();
        let registered = send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(resource)),
        )
        .await;
        assert_eq!(
            registered.status,
            StatusCode::CREATED,
            "{}",
            registered.text()
        );
        let accepted = send(
            &s.app,
            req(
                "POST",
                "/api/v1/server/catalog/resources/exv/acceptance",
                None,
            ),
        )
        .await;
        assert!(accepted.status.is_success(), "{}", accepted.text());
        for (method, uri, success) in [
            ("GET", "/ds/data", StatusCode::OK),
            ("GET", "/ds/data?graph=urn:x-arq:UnionGraph", StatusCode::OK),
            (
                "GET",
                "/ds/get?graph=http%3A%2F%2Fex%2Fvocab%2Fg",
                StatusCode::OK,
            ),
            ("HEAD", "/ds/data", StatusCode::OK),
            ("POST", "/$/backup/ds", StatusCode::ACCEPTED),
        ] {
            let response = send(&s.app, req(method, uri, None)).await;
            if policy == license::Policy::Warn {
                assert_eq!(
                    response.status,
                    success,
                    "{method} {uri}: {}",
                    response.text()
                );
                assert_eq!(response.headers[WARNING_HEADER], WARNING_CODE);
            } else {
                assert_eq!(
                    response.status,
                    StatusCode::FORBIDDEN,
                    "{method} {uri}: {}",
                    response.text()
                );
                if method != "HEAD" {
                    assert_eq!(response.code(), REFUSED_CODE);
                    assert!(!response.text().contains("exv"));
                }
            }
        }
        let default = send(&s.app, req("GET", "/ds/data?default", None)).await;
        assert_eq!(default.status, StatusCode::OK);
        assert!(!default.headers.contains_key(WARNING_HEADER));
        #[cfg(feature = "reasoning")]
        {
            // The schema contributes even to an export of the default graph.
            s.st.get("ds")
                .unwrap()
                .dataset
                .reasoning()
                .rdfs()
                .set(sparkles::reasoning::rdfs::NewSchema::Graph(
                    "http://ex/vocab/g".into(),
                ))
                .unwrap();
            let inferred = send(&s.app, req("GET", "/ds/data?default", None)).await;
            if policy == license::Policy::Warn {
                assert_eq!(inferred.headers[WARNING_HEADER], WARNING_CODE);
            } else {
                assert_eq!(inferred.status, StatusCode::FORBIDDEN);
            }
            let stored = send(&s.app, req("GET", "/ds/data?default&rdfs=false", None)).await;
            assert_eq!(stored.status, StatusCode::OK);
            assert!(!stored.headers.contains_key(WARNING_HEADER));
        }
        let mut request = req("GET", "/ds/data", None);
        request
            .headers_mut()
            .insert(POLICY_HEADER, "enforce".parse().unwrap());
        let tightened = send(&s.app, request).await;
        assert_eq!(tightened.status, StatusCode::FORBIDDEN);
        assert_eq!(tightened.code(), REFUSED_CODE);
    }
}

#[tokio::test]
async fn dataset_licence_covers_default_and_unlisted_graphs() {
    let s = server(false, license::Policy::Warn);
    s.st.get("ds")
        .unwrap()
        .store
        .load(&[Source::from_bytes(
            b"<urn:s> <urn:p> <urn:o> . <urn:other> { <urn:s> <urn:p> <urn:o> . }".to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();

    for (id, terms) in [("open", "CC0-1.0"), ("restricted", "CC-BY-NC-4.0")] {
        let response = send(
            &s.app,
            req(
                "POST",
                "/api/v1/server/catalog/resources",
                Some(json!({
                    "id": id, "kind": "source", "title": id, "license": terms,
                    "versions": [{"version": "1"}]
                })),
            ),
        )
        .await;
        assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    }

    for (terms, source, whole_dataset_blocks) in [
        ("CC-BY-NC-4.0", "open", true),
        ("CC0-1.0", "restricted", false),
    ] {
        let registered = send(&s.app, req("POST", "/api/v1/server/catalog/resources", Some(json!({
            "id": "dataset", "kind": "dataset", "title": "Dataset", "dataset": "ds",
            "license": terms,
            "versions": [{"version": "1", "graphs": [{
                "graph": "http://ex/vocab/g", "sources": [{"resource": source, "version": "1"}]
            }]}]
        })))).await;
        assert_eq!(
            registered.status,
            StatusCode::CREATED,
            "{}",
            registered.text()
        );
        for (selector, blocked) in [
            ("default", whole_dataset_blocks),
            ("graph=urn:other", whole_dataset_blocks),
            ("graph=http%3A%2F%2Fex%2Fvocab%2Fg", true),
        ] {
            let uri = format!("/ds/data?{selector}");
            let warn = send(&s.app, req("GET", &uri, None)).await;
            assert_eq!(warn.status, StatusCode::OK, "{uri}: {}", warn.text());
            assert_eq!(
                warn.headers.contains_key(export::WARNING_HEADER),
                blocked,
                "{uri}"
            );
            let mut enforce = req("GET", &uri, None);
            enforce
                .headers_mut()
                .insert(export::POLICY_HEADER, "enforce".parse().unwrap());
            let enforce = send(&s.app, enforce).await;
            if blocked {
                assert_eq!(
                    enforce.status,
                    StatusCode::FORBIDDEN,
                    "{uri}: {}",
                    enforce.text()
                );
                assert_eq!(enforce.code(), export::REFUSED_CODE);
            } else {
                assert_eq!(enforce.status, StatusCode::OK, "{uri}: {}", enforce.text());
            }
        }
        let removed = send(
            &s.app,
            req("DELETE", "/api/v1/server/catalog/resources/dataset", None),
        )
        .await;
        assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.text());
    }
}

#[cfg(feature = "auth")]
#[derive(Clone, Copy)]
enum SourceHistory {
    Merge,
    CherryPick,
    Pruned,
    Historical,
}

#[cfg(feature = "auth")]
async fn hidden_source_load_stays_hidden(history: SourceHistory) {
    use base64::Engine as _;
    use sparkles::commit::CommitKind;
    use sparkles::history::CatalogHorizon;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let password = sparkles_runtime::auth::hash_password_with("secret", 8, 1, 1).unwrap();
    let auth_file = dir.path().join("auth.toml");
    std::fs::write(
        &auth_file,
        format!(
            r#"
version = 1
[anonymous]
datasets = {{}}
[[users]]
name = "operator"
password = "{password}"
server = ["server-admin"]
[[users]]
name = "reader"
password = "{password}"
[[users.grants]]
dataset = "ds"
level = "read"
graphs = ["urn:public"]
"#
        ),
    )
    .unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.auth =
        sparkles_runtime::auth::load(Some(&auth_file), dir.path(), "127.0.0.1", false).unwrap();
    st.outbound.allow_private = true;
    let ds = st.attach("ds", DbType::Persistent, None).unwrap();
    let store = &ds.store;
    store
        .load(&[Source::from_bytes(
            b"<urn:public> { <urn:s> <urn:p> <urn:o> . }".to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let app = crate::router(Arc::new(st));
    let auth = |user| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:secret"))
        )
    };
    let admin = auth("operator");
    let reader = auth("reader");
    let mut at = None;
    if matches!(history, SourceHistory::Historical) {
        store.create_branch("early", &Default::default()).unwrap();
        let early = store.branch("early").unwrap();
        early
            .load(&[Source::from_bytes(
                b"<urn:hidden> { <urn:s> <urn:p> <urn:early> . }".to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
        store.merge("early", "main", &Default::default()).unwrap();
        let commit = store.head_commit();
        assert_eq!(commit.kind, CommitKind::Merge);
        at = Some(commit.seq);
    }

    let get = |uri: &str, user: &str, enforce: bool| {
        let mut req = Request::get(uri).header(header::AUTHORIZATION, user);
        if enforce {
            req = req.header(export::POLICY_HEADER, "enforce");
        }
        req.body(Body::empty()).unwrap()
    };
    let visible = at.map_or_else(
        || "/ds/data".to_owned(),
        |seq| format!("/ds/data?at=commit:{seq}"),
    );
    let before = send(&app, get(&visible, &reader, true)).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.text());
    assert!(!before.headers.contains_key(export::WARNING_HEADER));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bytes = b"<urn:s> <urn:p> <urn:private> .\n";
    let served = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.write_all(bytes).await.unwrap();
    });
    let post = |uri, body: Option<J>| {
        let mut request = req("POST", uri, body);
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, admin.parse().unwrap());
        request
    };
    provision_token(dir.path(), &format!("http://{addr}/private.nt"));
    let registered = send(&app, post("/api/v1/server/catalog/resources", Some(json!({
        "id": "private", "kind": "source", "title": "Private source", "license": "CC-BY-NC-4.0",
        "versions": [{"version": "1", "distributions": [{
            "url": format!("http://{addr}/private.nt"), "sha256": recipe::hash(bytes)
        }]}]
    })))).await;
    assert_eq!(
        registered.status,
        StatusCode::CREATED,
        "{}",
        registered.text()
    );
    let accepted = send(
        &app,
        post("/api/v1/server/catalog/resources/private/acceptance", None),
    )
    .await;
    assert!(accepted.status.is_success(), "{}", accepted.text());
    let loaded = send(&app, post("/api/v1/datasets/ds/catalog/load", Some(json!({
        "format": 1, "kind": "recipe",
        "inputs": [{"source": {"resource": "private", "version": "1"}, "graph": "urn:hidden"}]
    })))).await;
    assert_eq!(loaded.status, StatusCode::OK, "{}", loaded.text());
    served.await.unwrap();
    let load_commit = store.head_commit().seq;
    let private = send(&app, get("/ds/data?graph=urn:hidden", &admin, true)).await;
    assert_eq!(private.status, StatusCode::FORBIDDEN, "{}", private.text());
    assert_eq!(private.code(), export::REFUSED_CODE);

    match history {
        SourceHistory::Merge | SourceHistory::CherryPick => {
            store.create_branch("edit", &Default::default()).unwrap();
            let edit = store.branch("edit").unwrap();
            edit.load(&[Source::from_bytes(
                b"<urn:hidden> { <urn:s2> <urn:p> <urn:added> . }".to_vec(),
                oxrdfio::RdfFormat::TriG,
                None,
            )])
            .unwrap();
            if matches!(history, SourceHistory::Merge) {
                store.merge("edit", "main", &Default::default()).unwrap();
                assert_eq!(store.head_commit().kind, CommitKind::Merge);
            } else {
                store
                    .cherry_pick("edit", edit.head_commit().seq, "main", &Default::default())
                    .unwrap();
                assert_eq!(store.head_commit().kind, CommitKind::CherryPick);
            }
            let private = send(&app, get("/ds/data?graph=urn:hidden", &admin, true)).await;
            assert_eq!(private.status, StatusCode::FORBIDDEN, "{}", private.text());
        }
        SourceHistory::Pruned => {
            store
                .load(&[Source::from_bytes(
                    b"<urn:hidden> { <urn:s2> <urn:p> <urn:added> . }".to_vec(),
                    oxrdfio::RdfFormat::TriG,
                    None,
                )])
                .unwrap();
            store.compact().unwrap();
            store
                .set_catalog_horizon(CatalogHorizon {
                    keep_commits: Some(1),
                    keep_age_ms: None,
                })
                .unwrap();
            assert!(store.commit(load_commit).is_none());
            assert!(store.annotation(load_commit).is_none());
            assert_eq!(
                store.source_manifest_commits(store.head_commit().seq, 1),
                [load_commit]
            );
            let private = send(&app, get("/ds/data?graph=urn:hidden", &admin, true)).await;
            assert_eq!(private.status, StatusCode::FORBIDDEN);
            let loaded = send(
                &app,
                get(
                    &format!("/api/v1/datasets/ds/catalog/manifests/{load_commit}"),
                    &admin,
                    false,
                ),
            )
            .await;
            assert_eq!(loaded.status, StatusCode::OK, "{}", loaded.text());
        }
        SourceHistory::Historical => assert!(at.unwrap() < load_commit),
    }

    for enforce in [false, true] {
        let response = send(&app, get(&visible, &reader, enforce)).await;
        assert_eq!(response.status, StatusCode::OK, "{}", response.text());
        assert!(!response.headers.contains_key(export::WARNING_HEADER));
        assert_eq!(response.body, before.body);
    }
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn hidden_source_load_stays_hidden_after_merge() {
    hidden_source_load_stays_hidden(SourceHistory::Merge).await;
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn hidden_source_load_stays_hidden_after_cherry_pick() {
    hidden_source_load_stays_hidden(SourceHistory::CherryPick).await;
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn hidden_source_load_stays_hidden_after_pruning() {
    hidden_source_load_stays_hidden(SourceHistory::Pruned).await;
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn later_source_load_stays_hidden_at_earlier_commit() {
    hidden_source_load_stays_hidden(SourceHistory::Historical).await;
}

async fn replaced_source_with_fork(
    dir: &Path,
    kind: DbType,
    options: StoreOptions,
) -> (
    Arc<AppState>,
    Arc<sparkles_runtime::state::Dataset>,
    Router,
    u64,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let restricted_data = b"<urn:item> <urn:p> <urn:x> .\n";
    let open_data = b"<urn:item> <urn:p> <urn:y> .\n";
    let served = tokio::spawn(async move {
        for source_data in [restricted_data, open_data] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                source_data.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.write_all(source_data).await.unwrap();
        }
    });
    let mut st = AppState::new(dir, options, Duration::from_secs(30)).unwrap();
    st.outbound.allow_private = true;
    st.license_policy = license::Policy::Enforce;
    let ds = st.attach("ds", kind, None).unwrap();
    let st = Arc::new(st);
    let app = crate::router(st.clone());
    for (id, terms, bytes) in [
        ("restricted", "CC-BY-NC-4.0", restricted_data),
        ("open", "CC0-1.0", open_data),
    ] {
        let registered = send(
            &app,
            req(
                "POST",
                "/api/v1/server/catalog/resources",
                Some(json!({
                    "id": id, "kind": "source", "title": id, "license": terms,
                    "versions": [{"version": "1", "distributions": [{
                        "url": format!("http://{addr}/{id}.nt"), "sha256": recipe::hash(bytes)
                    }]}],
                })),
            ),
        )
        .await;
        assert_eq!(
            registered.status,
            StatusCode::CREATED,
            "{}",
            registered.text()
        );
    }
    let accepted = send(
        &app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/restricted/acceptance",
            None,
        ),
    )
    .await;
    assert!(accepted.status.is_success(), "{}", accepted.text());
    provision_token(dir, &format!("http://{addr}/restricted.nt"));
    let mut restricted_commit = 0;
    for (idx, (resource, graph)) in [
        ("restricted", "urn:g"),
        ("open", "urn:other"),
        ("open", "urn:g"),
    ]
    .into_iter()
    .enumerate()
    {
        let loaded = send(
            &app,
            req(
                "POST",
                "/api/v1/datasets/ds/catalog/load",
                Some(json!({
                    "format": 1, "kind": "recipe",
                    "inputs": [{"source": {"resource": resource, "version": "1"}, "graph": graph}]
                })),
            ),
        )
        .await;
        assert_eq!(loaded.status, StatusCode::OK, "{}", loaded.text());
        if idx == 0 {
            restricted_commit = loaded.json()["receipt"]["commit"]["seq"].as_u64().unwrap();
            ds.store.create_branch("fork", &Default::default()).unwrap();
        }
        let read = send(&app, req("GET", "/ds/data?graph=urn:g", None)).await;
        if idx == 2 {
            assert_eq!(read.status, StatusCode::OK, "{}", read.text());
            assert!(!read.headers.contains_key(export::WARNING_HEADER));
        } else {
            assert_eq!(read.status, StatusCode::FORBIDDEN, "{}", read.text());
            assert_eq!(read.code(), export::REFUSED_CODE);
        }
    }
    served.await.unwrap();
    (st, ds, app, restricted_commit)
}

#[tokio::test]
async fn historical_memory_export_and_clone_fail_closed_after_source_eviction() {
    use sparkles::history::At;
    use sparkles::store::CloneOptions;
    let dir = tempfile::tempdir().unwrap();
    let (st, ds, app, cut) = replaced_source_with_fork(
        dir.path(),
        DbType::Memory,
        StoreOptions {
            memory_commit_ring: 2,
            ..Default::default()
        },
    )
    .await;
    for i in 0..3 {
        let update = Request::builder()
            .method("POST")
            .uri("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(format!(
                "INSERT DATA {{ <urn:bump{i}> <urn:p> <urn:o> }}"
            )))
            .unwrap();
        assert!(send(&app, update).await.status.is_success());
    }
    assert_eq!(cut, 1);
    assert!(ds.store.source_manifest_digest(cut).is_none());
    assert!(!ds.store.has_source_manifest(0));
    // A fork holds the RDF snapshot independently of the annotation ring.
    ds.store
        .snapshot_at(&At::Commit(cut), &Default::default())
        .unwrap();
    let out = dir.path().join("historical");
    ds.store
        .clone_to(
            &out,
            &CloneOptions {
                at: Some(At::Commit(cut)),
                ..Default::default()
            },
        )
        .unwrap();
    let cloned = st
        .attach("historical", DbType::Persistent, Some(&out))
        .unwrap();
    assert!(cloned.store.source_provenance_unknown());
    for uri in [
        "/ds/data?graph=urn:g&at=commit:1",
        "/historical/data?graph=urn:g",
        "/ds@fork/data?graph=urn:g",
    ] {
        let response = send(&app, req("GET", uri, None)).await;
        assert_eq!(
            response.status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            response.text()
        );
        assert_eq!(response.code(), export::REFUSED_CODE);
    }
    let head = send(&app, req("GET", "/ds/data?graph=urn:g", None)).await;
    assert_eq!(head.status, StatusCode::OK, "{}", head.text());
}

#[cfg(feature = "backup")]
async fn standalone_fork_backup(kind: DbType, native: bool) {
    use sparkles::store::MemoryCaptureOptions;
    use sparkles_backup::{
        CreateOptions, Identity, OpenEnv, RepoConfig, Repository, RestoreOptions,
    };
    let dir = tempfile::tempdir().unwrap();
    let (st, ds, app, _) =
        replaced_source_with_fork(dir.path(), kind, StoreOptions::default()).await;
    let fork = ds.store.branch("fork").unwrap();
    let capture = if native {
        fork.load(&[Source::from_bytes(
            b"<urn:extra> <urn:p> <urn:o> .".to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
        fork.compact().unwrap();
        fork.backup_capture("standalone").unwrap()
    } else {
        fork.materialized_backup_capture(
            "standalone",
            &MemoryCaptureOptions {
                tmp_dir: dir.path().join("scratch"),
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert!(capture.file("source-current.json").is_some());
    assert!(capture.file("source-manifests/0.json").is_some());
    let repo = Repository::open(
        &RepoConfig::from_url("fork", "memory://").unwrap(),
        &OpenEnv::default(),
    )
    .await
    .unwrap();
    repo.create(
        capture.into(),
        &CreateOptions {
            name: "standalone".into(),
            dataset_name: "ds".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let restored = dir.path().join("restored");
    repo.restore(
        "standalone",
        &restored,
        &RestoreOptions {
            identity: Identity::New,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    st.attach("restored", DbType::Persistent, Some(&restored))
        .unwrap();
    let manifest = send(
        &app,
        req("GET", "/api/v1/datasets/restored/catalog/manifests/0", None),
    )
    .await;
    assert_eq!(manifest.status, StatusCode::OK, "{}", manifest.text());
    assert_eq!(
        manifest.json()["plan"]["files"][0]["source"]["resource"],
        "restricted"
    );
    let read = send(&app, req("GET", "/restored/data?graph=urn:g", None)).await;
    assert_eq!(read.status, StatusCode::FORBIDDEN, "{}", read.text());
    assert_eq!(read.code(), export::REFUSED_CODE);
}

#[cfg(feature = "backup")]
#[tokio::test]
async fn standalone_memory_branch_restore_enforces_inherited_licence() {
    standalone_fork_backup(DbType::Memory, false).await;
}

#[cfg(feature = "backup")]
#[tokio::test]
async fn standalone_persistent_branch_restore_enforces_inherited_licence() {
    standalone_fork_backup(DbType::Persistent, false).await;
    standalone_fork_backup(DbType::Persistent, true).await;
}

#[tokio::test]
async fn source_load_licence_follows_each_graphs_replacement_and_fork_cut() {
    let dir = tempfile::tempdir().unwrap();
    let (st, ds, app, restricted_commit) =
        replaced_source_with_fork(dir.path(), DbType::Persistent, StoreOptions::default()).await;
    for uri in [
        format!("/ds/data?graph=urn:g&at=commit:{restricted_commit}"),
        "/ds@fork/data?graph=urn:g".into(),
    ] {
        let response = send(&app, req("GET", &uri, None)).await;
        assert_eq!(
            response.status,
            StatusCode::FORBIDDEN,
            "{uri}: {}",
            response.text()
        );
        assert_eq!(response.code(), export::REFUSED_CODE);
    }
    #[cfg(feature = "backup")]
    {
        let catalog = st.resources.read().unwrap();
        let archive = export::DatasetCut {
            name: "ds",
            main: &ds.store,
            selected: &ds.store,
            commit: ds.store.head_commit().seq,
            versions: export::Versions::Historical,
        };
        assert!(
            archive.backup(&st.resources, Some(&catalog)).unwrap(),
            "a repository backup can carry the old restricted source manifest"
        );
    }

    // The fork inherits the restricted pin even though main has since
    // replaced the graph with open data. A clone has no upstream of its own.
    let copied = dir.path().join("copied-fork");
    ds.store
        .branch("fork")
        .unwrap()
        .clone_to(&copied, &Default::default())
        .unwrap();
    st.attach("fork-copy", DbType::Persistent, Some(&copied))
        .unwrap();
    let response = send(&app, req("GET", "/fork-copy/data?graph=urn:g", None)).await;
    assert_eq!(
        response.status,
        StatusCode::FORBIDDEN,
        "{}",
        response.text()
    );
    let manifest = send(
        &app,
        req(
            "GET",
            "/api/v1/datasets/fork-copy/catalog/manifests/0",
            None,
        ),
    )
    .await;
    assert_eq!(
        manifest.json()["plan"]["files"][0]["source"]["resource"],
        "restricted"
    );
    // The same source history survives closing and reopening the store.
    let loc = ds.store.root().unwrap().to_path_buf();
    drop(app);
    drop(ds);
    drop(st);
    let reopened = sparkles::store::Store::open(&loc, StoreOptions::default()).unwrap();
    let st2 = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    let catalog = st2.resources.read().unwrap();
    let (hist_snap, _) = reopened
        .snapshot_at(
            &sparkles::history::At::Commit(restricted_commit),
            &Default::default(),
        )
        .unwrap();
    let cut = export::DatasetCut {
        name: "ds",
        main: &reopened,
        selected: &reopened,
        commit: restricted_commit,
        versions: export::Versions::Historical,
    };
    let blocked = cut
        .blocked(
            &st2.resources,
            Some(&catalog),
            &mut export::snapshot_coverage(&hist_snap, None, export::GraphSelection::All),
        )
        .unwrap();
    let refused = export::cli(license::Policy::Enforce, blocked).unwrap_err();
    assert!(
        refused.to_string().contains(export::REFUSED_CODE),
        "{refused:#}"
    );
    let head_snap = reopened.snapshot();
    let squash = export::DatasetCut {
        name: "ds",
        main: &reopened,
        selected: &reopened,
        commit: reopened.head_commit().seq,
        versions: export::Versions::Current,
    };
    let head_blocked = squash
        .blocked(
            &st2.resources,
            Some(&catalog),
            &mut export::snapshot_coverage(&head_snap, None, export::GraphSelection::All),
        )
        .unwrap();
    export::cli(license::Policy::Enforce, head_blocked).unwrap();
}

#[tokio::test]
async fn a_read_only_server_refuses_catalog_writes() {
    let s = server(true, license::Policy::Warn);
    for (m, u) in [
        ("POST", "/api/v1/server/catalog/resources"),
        ("PUT", "/api/v1/server/catalog/resources/x"),
        ("DELETE", "/api/v1/server/catalog/resources/x"),
        ("POST", "/api/v1/server/catalog/resources/x/versions"),
        ("DELETE", "/api/v1/server/catalog/resources/x/versions/1"),
        ("POST", "/api/v1/server/catalog/resources/x/acceptance"),
        ("DELETE", "/api/v1/server/catalog/resources/x/acceptance"),
        ("POST", "/api/v1/datasets/ds/catalog/resources/x/install"),
    ] {
        let r = send(&s.app, req(m, u, Some(json!({})))).await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (StatusCode::CONFLICT, "server-read-only"),
            "{m} {u}"
        );
    }
    assert_eq!(
        send(&s.app, req("GET", "/api/v1/server/catalog/resources", None))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn an_unreadable_catalog_answers_503_on_every_route() {
    let s = server(false, license::Policy::Warn);
    let f = s.st.data_dir.join(FILE);
    let newer = br#"{"format": 9, "resources": []}"#;
    std::fs::write(&f, newer).unwrap();
    for (m, u, b) in [
        ("GET", "/api/v1/server/catalog/resources", None),
        (
            "POST",
            "/api/v1/server/catalog/resources",
            Some(vocabulary()),
        ),
        ("GET", "/api/v1/server/catalog/resources/x", None),
        (
            "PUT",
            "/api/v1/server/catalog/resources/x",
            Some(json!({"kind": "source", "title": "x"})),
        ),
        ("DELETE", "/api/v1/server/catalog/resources/x", None),
        (
            "POST",
            "/api/v1/server/catalog/resources/x/versions",
            Some(json!({"version": "1"})),
        ),
        (
            "DELETE",
            "/api/v1/server/catalog/resources/x/versions/1",
            None,
        ),
        (
            "POST",
            "/api/v1/server/catalog/resources/x/acceptance",
            None,
        ),
        (
            "DELETE",
            "/api/v1/server/catalog/resources/x/acceptance",
            None,
        ),
        ("GET", "/api/v1/server/catalog/resources/x/license", None),
        ("GET", "/api/v1/server/catalog/resources/x/notice", None),
        ("GET", "/api/v1/server/catalog/resources/x/header", None),
        (
            "POST",
            "/api/v1/datasets/ds/catalog/resources/x/install",
            None,
        ),
    ] {
        let r = send(&s.app, req(m, u, b)).await;
        assert_eq!(
            (r.status, r.code().as_str()),
            (StatusCode::SERVICE_UNAVAILABLE, "catalog-unreadable"),
            "{m} {u}: {}",
            r.text()
        );
    }
    assert_eq!(std::fs::read(&f).unwrap(), newer);
    // the datasets keep serving
    assert_eq!(
        send(&s.app, req("GET", "/ds/sparql?query=ASK%7B%7D", None))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_header_is_read_and_compared() {
    let s = server(false, license::Policy::Warn);
    let mut v = vocabulary();
    v["graphs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"dataset": "nope", "graph": "http://ex/vocab/g"}));
    v["graphs"]
        .as_array_mut()
        .unwrap()
        .push(json!({"dataset": "ds", "graph": "http://ex/empty"}));
    assert_eq!(
        send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(v))
        )
        .await
        .status,
        StatusCode::CREATED
    );
    let h = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/exv/header", None),
    )
    .await
    .json();
    let g = &h["graphs"];
    assert_eq!(g[0]["found"], true, "{h}");
    assert_eq!(g[0]["versionInfo"], "2.0");
    assert_eq!(g[0]["prefix"], "exv");
    assert_eq!(g[0]["disagreements"], json!([]), "{h}");
    assert!(g[1]["error"].as_str().unwrap().contains("nope"));
    assert_eq!(g[2]["found"], false);
    // a new version and another licence disagree with the header
    send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/exv/versions",
            Some(json!({"version": "3.0", "license": "CC0-1.0"})),
        ),
    )
    .await;
    let h = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/exv/header", None),
    )
    .await
    .json();
    let d = h["graphs"][0]["disagreements"].as_array().unwrap();
    assert_eq!(d.len(), 2, "{h}");
    // only a vocabulary has a header
    send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(json!({"id": "s", "kind": "source", "title": "S"})),
        ),
    )
    .await;
    let r = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/s/header", None),
    )
    .await;
    assert_eq!(r.code(), "not-a-vocabulary");
}

#[tokio::test]
async fn a_vocabulary_installs_its_namespaces_and_its_imports() {
    let s = server(false, license::Policy::Warn);
    let base = json!({"id": "base", "kind": "vocabulary", "title": "Base",
        "namespaces": [{"prefix": "base", "iri": "http://ex/base#"},
                       {"prefix": "rdfs", "iri": "http://www.w3.org/2000/01/rdf-schema#"}],
        "versions": [{"version": "1"}]});
    send(
        &s.app,
        req("POST", "/api/v1/server/catalog/resources", Some(base)),
    )
    .await;
    let mut v = vocabulary();
    v["versions"][0]["imports"] = json!([{"resource": "base", "version": "1"}]);
    let r = send(
        &s.app,
        req("POST", "/api/v1/server/catalog/resources", Some(v)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let out = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/exv/install",
            None,
        ),
    )
    .await;
    assert_eq!(out.status, StatusCode::OK, "{}", out.text());
    let j = out.json();
    let installed: Vec<&str> = j["installed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["prefix"].as_str().unwrap())
        .collect();
    assert_eq!(installed.len(), 2, "{j}");
    assert!(installed.contains(&"exv") && installed.contains(&"base"));
    assert_eq!(j["unchanged"][0]["prefix"], "rdfs");
    let p = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/settings/prefixes", None),
    )
    .await
    .json();
    assert_eq!(p["prefixes"]["exv"], "http://ex/v#", "{p}");
    // installing again changes nothing
    let again = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/exv/install",
            None,
        ),
    )
    .await
    .json();
    assert_eq!(again["installed"], json!([]));
    // a prefix bound elsewhere conflicts unless replaced
    let set = send(
        &s.app,
        Request::post("/ds/prefixes")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from("prefix=exv&uri=http%3A%2F%2Fother%2F"))
            .unwrap(),
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.text());
    let c = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/exv/install",
            None,
        ),
    )
    .await;
    assert_eq!(
        (c.status, c.code().as_str()),
        (StatusCode::CONFLICT, "prefix-conflict"),
        "{}",
        c.text()
    );
    assert_eq!(c.json()["conflicts"][0]["bound"], "http://other/");
    let ok = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/exv/install?replace=true",
            None,
        ),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
    assert_eq!(ok.json()["replaced"][0]["prefix"], "exv");
    let p = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/settings/prefixes", None),
    )
    .await
    .json();
    assert_eq!(p["prefixes"]["exv"], "http://ex/v#");
    let src = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(json!({"id": "s", "kind": "source", "title": "S"})),
        ),
    )
    .await;
    assert_eq!(src.status, StatusCode::CREATED);
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/s/install",
            None,
        ),
    )
    .await;
    assert_eq!(r.code(), "not-a-vocabulary");
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/nope/catalog/resources/exv/install",
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

// ------------------------------------------------------- review regressions ------

#[test]
fn shared_imports_are_expanded_once() {
    let r = Resources::in_dir(Path::new(""));
    // each vocabulary imports every earlier one, which a walk without a visited set of
    // pins expands exponentially
    for i in 0..24 {
        let mut v = input(Kind::Vocabulary, &format!("V{i}"));
        v.namespaces.push(Namespace {
            prefix: format!("v{i}"),
            iri: format!("http://ex/v{i}#"),
        });
        let mut ver = version("1");
        ver.imports = (0..i).map(|j| pin(&format!("v{j}"), "1")).collect();
        r.admin()
            .create(&format!("v{i}"), v, vec![ver], "a")
            .unwrap();
    }
    let c = r.read().unwrap();
    let start = std::time::Instant::now();
    let b = sparkles_runtime::resources::http::bundle(&c, find(&c, "v23").unwrap());
    assert_eq!(b.len(), 24);
    assert!(start.elapsed() < Duration::from_secs(5));
    let rep = report::license_report(&c, "v23", None, license::Policy::Warn).unwrap();
    assert_eq!(rep.obligations.len(), 24);
    // a version names a pin once
    let mut dup = version("2");
    dup.imports = vec![pin("v0", "1"), pin("v0", "1")];
    assert!(message(&r.admin().add_version("v1", dup, "a").unwrap_err()).contains("twice"));
}

#[tokio::test]
async fn sentinels_and_listed_licences_keep_their_class() {
    let s = server(false, license::Policy::Enforce);
    for (lic, class) in [
        ("NONE", "open"),
        ("NOASSERTION", "open"),
        ("CC-BY-4.0", "open"),
    ] {
        let r = send(
            &s.app,
            req(
                "POST",
                "/api/v1/server/catalog/resources",
                Some(json!({"id": "x", "kind": "source", "title": "X",
                    "license": lic, "licenseClass": class})),
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{lic}: {}", r.text());
    }
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(
                json!({"id": "x", "kind": "source", "title": "X", "license": "NONE",
                "versions": [{"version": "1"}]}),
            ),
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED);
    let rep = send(
        &s.app,
        req("GET", "/api/v1/server/catalog/resources/x/license", None),
    )
    .await
    .json();
    assert_eq!(
        (rep["class"].as_str(), rep["verdict"].as_str()),
        (Some("unknown"), Some("refuse"))
    );
}

#[tokio::test]
async fn an_install_plans_again_after_a_concurrent_prefix_write() {
    let s = server(false, license::Policy::Warn);
    let base = json!({"id": "base", "kind": "vocabulary", "title": "Base",
        "namespaces": [{"prefix": "base", "iri": "http://ex/base#"}],
        "versions": [{"version": "1"}]});
    send(
        &s.app,
        req("POST", "/api/v1/server/catalog/resources", Some(base)),
    )
    .await;
    let ds = s.st.get("ds").unwrap();
    sparkles_runtime::resources::http::BEFORE_INSTALL_WRITE
        .lock()
        .insert(
            "ds".into(),
            Box::new(move || {
                sparkles_runtime::settings::prefixes::store_layer(
                    &ds,
                    &json!({"base": "http://elsewhere/"}),
                )
                .unwrap();
            }),
        );
    let r = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/base/install",
            None,
        ),
    )
    .await;
    assert_eq!(
        (r.status, r.code().as_str()),
        (StatusCode::CONFLICT, "prefix-conflict"),
        "{}",
        r.text()
    );
    let p = send(
        &s.app,
        req("GET", "/api/v1/datasets/ds/settings/prefixes", None),
    )
    .await
    .json();
    assert_eq!(p["prefixes"]["base"], "http://elsewhere/");
}

#[test]
fn versions_that_reuse_a_graph_keep_their_own_sources() {
    let r = sample();
    let mut ds = input(Kind::Dataset, "Built");
    ds.license = Some("CC0-1.0".into());
    let graph = |src: &str| GraphRecord {
        graph: "http://ex/g".into(),
        sources: vec![pin("osm", src)],
    };
    let mut v1 = version("1");
    v1.graphs.push(graph("2024"));
    let mut v2 = version("2");
    v2.graphs.push(graph("2025"));
    r.admin().create("built", ds, vec![v1, v2], "a").unwrap();
    let c = r.read().unwrap();
    let nt = rdf::describe(&c, Some("built"), oxrdfio::RdfFormat::NTriples);
    let triples: Vec<oxrdf::Triple> = oxrdfio::RdfParser::from_format(oxrdfio::RdfFormat::NTriples)
        .for_slice(nt.as_bytes())
        .map(|q| oxrdf::Triple::from(q.unwrap()))
        .collect();
    let objects = |s: &oxrdf::NamedOrBlankNode, p: &str| -> Vec<oxrdf::Term> {
        triples
            .iter()
            .filter(|t| &t.subject == s && t.predicate.as_str() == p)
            .map(|t| t.object.clone())
            .collect()
    };
    for (v, src) in [("1", "2024"), ("2", "2025")] {
        let me = oxrdf::NamedOrBlankNode::from(oxrdf::NamedNode::new_unchecked(rdf::version_iri(
            "built", v,
        )));
        let parts = objects(&me, "http://purl.org/dc/terms/hasPart");
        assert_eq!(parts.len(), 1, "{nt}");
        let part = match &parts[0] {
            oxrdf::Term::BlankNode(b) => oxrdf::NamedOrBlankNode::from(b.clone()),
            t => panic!("{t}"),
        };
        let from = objects(&part, "http://www.w3.org/ns/prov#wasDerivedFrom");
        assert_eq!(
            from,
            [oxrdf::Term::from(oxrdf::NamedNode::new_unchecked(
                rdf::version_iri("osm", src)
            ))]
        );
    }
}

#[test]
fn an_oversized_file_is_refused_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let r = Resources::in_dir(dir.path());
    let f = dir.path().join(FILE);
    let mut big = br#"{"format": 1, "resources": []}"#.to_vec();
    big.resize(MAX_FILE_BYTES + 10, b' ');
    std::fs::write(&f, &big).unwrap();
    assert!(matches!(r.read(), Err(Error::Unreadable(m)) if m.contains("larger")));
    assert!(
        r.admin()
            .create("s", input(Kind::Source, "S"), Vec::new(), "a")
            .is_err()
    );
    assert_eq!(std::fs::metadata(&f).unwrap().len(), big.len() as u64);
}

#[test]
fn header_reads_count_as_queries() {
    let c = sparkles_runtime::ratelimit::classify(
        Some("/api/v1/server/catalog/resources/{id}/header"),
        &axum::http::Method::GET,
        &"/api/v1/server/catalog/resources/x/header".parse().unwrap(),
        &axum::http::HeaderMap::new(),
    );
    assert!(matches!(c, Some(sparkles_runtime::ratelimit::Class::Query)));
}

#[test]
fn headers_compare_whole_versions_and_exact_licence_urls() {
    let r = sample();
    let mut v = version("1.0");
    v.license = Some("LicenseRef-terms".into());
    v.license_class = Some(license::Class::Restricted);
    v.license_url = Some("https://ex/Terms/A".into());
    r.admin().add_version("exv", v, "a").unwrap();
    let c = r.read().unwrap();
    let exv = find(&c, "exv").unwrap();
    let header = |info: Option<&str>, iri: Option<&str>, lic: Option<&str>| {
        let mut h = BTreeMap::new();
        for (k, v) in [
            ("versionInfo", info),
            ("versionIRI", iri),
            ("license", lic),
            ("prefix", None),
            ("namespace", None),
        ] {
            h.insert(k, v.map(str::to_string));
        }
        sparkles_runtime::resources::http::disagreements(exv, &h)
    };
    assert_eq!(
        header(None, Some("https://ex/releases/1.0/v.ttl"), None).len(),
        0
    );
    assert_eq!(
        header(None, Some("https://ex/releases/11.0"), None).len(),
        1
    );
    // versionInfo decides even when the IRI names the version
    assert_eq!(header(Some("2.0"), Some("https://ex/1.0"), None).len(), 1);
    assert_eq!(
        header(Some("1.0"), None, Some("https://ex/Terms/A")).len(),
        0
    );
    assert_eq!(
        header(Some("1.0"), None, Some("https://ex/Terms/a")).len(),
        1
    );
    assert_eq!(
        header(Some("1.0"), None, Some("http://ex/Terms/A")).len(),
        1
    );
    // the query and the authority never name the version
    assert_eq!(
        header(None, Some("https://ex/releases/2.0?redirect=/1.0/v"), None).len(),
        1
    );
    assert_eq!(header(None, Some("https://1.0/vocab"), None).len(), 1);
    assert_eq!(header(None, Some("https://ex/vocab#1.0"), None).len(), 0);
    assert_eq!(header(None, Some("urn:ex:vocab:1.0"), None).len(), 0);
    // SPDX pages compare by identifier, and nothing else collides with them
    let mut mit = find(&c, "osm").unwrap().clone();
    mit.input.license = Some("MIT".into());
    mit.versions.clear();
    let lic = |l: &str| {
        let mut h = BTreeMap::new();
        for k in ["versionInfo", "versionIRI", "prefix", "namespace"] {
            h.insert(k, None);
        }
        h.insert("license", Some(l.to_string()));
        sparkles_runtime::resources::http::disagreements(&mit, &h).len()
    };
    assert_eq!(lic("https://SPDX.org/licenses/MIT.html"), 0);
    assert_eq!(lic("http://spdx.org/licenses/mit"), 0);
    assert_eq!(lic("spdx:mit"), 1);
    assert_eq!(lic("https://spdx.org:8443/licenses/MIT.html"), 1);
    assert_eq!(lic("https://spdx.org:443/licenses/MIT.html"), 0);
    assert_eq!(lic("https://user@spdx.org/licenses/MIT.html"), 1);
    assert_eq!(lic("https://spdx.org/licenses/MIT.html?x=1"), 1);
    assert_eq!(lic("https://spdx.org/licenses/Apache-2.0"), 1);
}

#[tokio::test]
async fn recipe_load_and_reload_verify_bytes_and_commit_once() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = tokio::spawn(async move {
        // Close the listener after the first fetch. Reload must use the store.
        let body = "<urn:a> <urn:p> <urn:b> .\n";
        {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            let text = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert!(text.contains("accept: */*\r\n"), "{text}");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.outbound.allow_private = true;
    let ds = st.attach("ds", DbType::Persistent, None).unwrap();
    let root = ds.store.root().unwrap().to_path_buf();
    let st = Arc::new(st);
    let app = crate::router(st.clone());
    let source = json!({
        "id": "example",
        "kind": "source",
        "title": "Example",
        "license": "CC0-1.0",
        "versions": [{"version": "1", "distributions": [{
            "url": format!("http://{addr}/example.nt"),
            "sha256": recipe::hash(b"<urn:a> <urn:p> <urn:b> .\n"),
        }]}],
    });
    assert_eq!(
        send(
            &app,
            req("POST", "/api/v1/server/catalog/resources", Some(source))
        )
        .await
        .status,
        StatusCode::CREATED
    );
    let document = json!({
        "format": 1, "kind": "recipe",
        "inputs": [{"source": {"resource": "example", "version": "1"}, "graph": "urn:example:graph"}]
    });
    let mut bad = document.clone();
    bad["inputs"][0]["rdfFormat"] = "trig".into();
    let refused = send(
        &app,
        req("POST", "/api/v1/datasets/ds/catalog/load", Some(bad)),
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    let mut bad = document.clone();
    bad["inputs"][0]["graph"] = "URN:x-sparkles:iri-reservations:example".into();
    let refused = send(
        &app,
        req("POST", "/api/v1/datasets/ds/catalog/load", Some(bad)),
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::BAD_REQUEST,
        "{}",
        refused.text()
    );
    let loaded = send(
        &app,
        req("POST", "/api/v1/datasets/ds/catalog/load", Some(document)),
    )
    .await;
    assert_eq!(loaded.status, StatusCode::OK, "{}", loaded.text());
    assert_eq!(loaded.headers[header::CACHE_CONTROL], "no-store");
    let loaded = loaded.json();
    let seq = loaded["receipt"]["commit"]["seq"].as_u64().unwrap();
    assert_eq!(ds.store.head_commit().seq, seq);
    assert_eq!(ds.store.snapshot().len(), 1);
    let manifest = root.join("source-manifests").join(format!("{seq}.json"));
    assert_eq!(
        serde_json::from_slice::<J>(&std::fs::read(&manifest).unwrap()).unwrap(),
        loaded["manifest"]
    );
    let reload_path = format!("/api/v1/datasets/ds/catalog/manifests/{seq}/reload");
    let reloaded = send(&app, req("POST", &reload_path, None)).await;
    assert_eq!(reloaded.status, StatusCode::OK, "{}", reloaded.text());
    let reloaded = reloaded.json();
    assert_eq!(reloaded["receipt"]["commit"]["seq"], seq + 1);
    assert_eq!(reloaded["manifest"]["reloadedFrom"], seq);
    assert_eq!(ds.store.snapshot().len(), 1);
    // A file shorter than the smallest chunk is one chunk with the file's own digest.
    let digest = recipe::hash(b"<urn:a> <urn:p> <urn:b> .\n");
    let blob = dir
        .path()
        .join(".source-store/chunks")
        .join(&digest[..2])
        .join(format!("{digest}.zst"));
    let original = std::fs::read(&blob).unwrap();
    assert!(original.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
    std::fs::write(&blob, &original[..original.len() - 1]).unwrap();
    let failed = send(&app, req("POST", &reload_path, None)).await;
    std::fs::write(blob, original).unwrap();
    assert_eq!(failed.status, StatusCode::BAD_GATEWAY, "{}", failed.text());
    assert_eq!(ds.store.head_commit().seq, seq + 1);
    assert_eq!(ds.store.snapshot().len(), 1);
    let stop = st.resources.stop.clone();
    ds.store.set_failpoint(
        "commit-intent-persisted",
        Some(Arc::new(move |_| {
            stop.store(true, std::sync::atomic::Ordering::Release);
        })),
    );
    let cancelled = send(&app, req("POST", &reload_path, None)).await;
    assert_ne!(cancelled.status, StatusCode::OK, "{}", cancelled.text());
    assert_eq!(ds.store.head_commit().seq, seq + 1);
    let orphan = root
        .join("source-manifests")
        .join(format!("{}.json", seq + 2));
    assert!(!orphan.exists(), "the cancelled intent must be retired");
    ds.store.set_failpoint("commit-intent-persisted", None);
    st.resources
        .stop
        .store(false, std::sync::atomic::Ordering::Release);
    let update = Request::builder()
        .method("POST")
        .uri("/ds/update")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .body(Body::from(
            "INSERT DATA { <urn:ordinary> <urn:p> <urn:commit> }",
        ))
        .unwrap();
    assert!(send(&app, update).await.status.is_success());
    assert_eq!(ds.store.head_commit().seq, seq + 2);
    // A leftover from an older server can still exist at a reused sequence.
    std::fs::write(&orphan, b"unreferenced").unwrap();
    let backup = ds.store.backup_capture("resource-test").unwrap();
    assert!(
        backup
            .file(&format!("source-manifests/{seq}.json"))
            .is_some()
    );
    assert!(
        backup
            .file(&format!("source-manifests/{}.json", seq + 1))
            .is_some()
    );
    assert!(
        backup
            .file(&format!("source-manifests/{}.json", seq + 2))
            .is_none()
    );
    let read_path = format!("/api/v1/datasets/ds/catalog/manifests/{seq}");
    let read = send(&app, req("GET", &read_path, None)).await;
    assert_eq!(read.json(), loaded["manifest"]);
    assert_eq!(read.headers[header::CACHE_CONTROL], "no-store");
    #[cfg(feature = "backup")]
    {
        use sparkles_backup::{
            CreateOptions, Identity, OpenEnv, RepoConfig, Repository, RestoreOptions, VerifyLevel,
            VerifyOptions, VerifyStatus,
        };

        let repo = Repository::open(
            &RepoConfig::from_url("source-test", "memory://").unwrap(),
            &OpenEnv::default(),
        )
        .await
        .unwrap();
        repo.create(
            backup.into(),
            &CreateOptions {
                name: "catalog-load".into(),
                dataset_name: "ds".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let verify = repo
            .verify(
                &["catalog-load".into()],
                &VerifyOptions {
                    level: VerifyLevel::Restore,
                    tmp_dir: Some(dir.path().into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(verify.status, VerifyStatus::Ok, "{verify:?}");
        let restored_dir = tempfile::tempdir().unwrap();
        let restored_st = Arc::new(
            AppState::new(
                restored_dir.path(),
                StoreOptions::default(),
                Duration::from_secs(30),
            )
            .unwrap(),
        );
        for (name, identity, expected) in [
            ("preserved", Identity::Keep, StatusCode::OK),
            ("new", Identity::New, StatusCode::OK),
        ] {
            let dest = restored_dir.path().join(name);
            repo.restore(
                "catalog-load",
                &dest,
                &RestoreOptions {
                    identity,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            let restored = restored_st
                .attach(name, DbType::Persistent, Some(&dest))
                .unwrap();
            assert_eq!(restored.store.head_commit().seq, seq + 2);
            assert_eq!(restored.store.snapshot().len(), 2);
            let app = crate::router(restored_st.clone());
            let path = format!("/api/v1/datasets/{name}/catalog/manifests/{seq}");
            let r = send(&app, req("GET", &path, None)).await;
            assert_eq!(r.status, expected, "{}", r.text());
            assert_eq!(r.json(), loaded["manifest"]);
        }
    }
    std::fs::write(manifest, b"corrupted").unwrap();
    let unreadable = send(&app, req("GET", &read_path, None)).await;
    assert_eq!(unreadable.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unreadable.code(), "source-manifest-unreadable");
    served.await.unwrap();
}

#[tokio::test]
async fn import_lock_checks_format_and_digest_and_mint_reserves_in_a_dedicated_graph() {
    let s = server(false, license::Policy::Warn);
    let mut v = vocabulary();
    v["iriPolicy"] = json!({
        "namespace": "http://ex/v#",
        "rule": {"kind": "slug", "template": "{slug}"},
    });
    let response = send(
        &s.app,
        req("POST", "/api/v1/server/catalog/resources", Some(v)),
    )
    .await;
    assert_eq!(response.status, StatusCode::CREATED, "{}", response.text());
    let unknown = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/exv/versions/2.0/lock",
            Some(json!({"future":true,"format":22,"kind":"future"})),
        ),
    )
    .await;
    assert_eq!(unknown.status, StatusCode::BAD_REQUEST);
    assert!(unknown.text().contains("unsupported document format 22"));
    let lock_path = "/api/v1/server/catalog/resources/exv/versions/2.0/lock";
    let lock = send(&s.app, req("GET", lock_path, None)).await.json();
    assert_eq!(
        lock,
        send(&s.app, req("POST", lock_path, Some(lock.clone())))
            .await
            .json()
    );
    let mut wrong = lock;
    wrong["root"]["sha256"] = "0".repeat(64).into();
    let wrong = send(&s.app, req("POST", lock_path, Some(wrong))).await;
    assert_eq!(
        (wrong.status, wrong.code().as_str()),
        (StatusCode::CONFLICT, "import-lock-mismatch")
    );
    let mint = || {
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/resources/exv/mint",
            Some(json!({"label":"Term Name"})),
        )
    };
    let (a, b) = tokio::join!(send(&s.app, mint()), send(&s.app, mint()));
    let (created, conflict) = if a.status == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(created.status, StatusCode::OK, "{}", created.text());
    assert_eq!(created.json()["iri"], "http://ex/v#term-name");
    assert_eq!(
        (conflict.status, conflict.code().as_str()),
        (StatusCode::CONFLICT, "iri-unavailable")
    );
    let ds = s.st.get("ds").unwrap();
    assert!(
        ds.store
            .snapshot()
            .lookup_iri("urn:x-sparkles:iri-reservations:exv")
            .is_some()
    );
    let spoof = Request::builder()
        .method("POST")
        .uri("/ds/update")
        .header(header::CONTENT_TYPE, "application/sparql-update")
        .header(
            "Sparkles-Commit-Message",
            format!("source manifest sha256:{}", "0".repeat(64)),
        )
        .body(Body::from("INSERT DATA { <urn:a> <urn:p> <urn:o> }"))
        .unwrap();
    assert_eq!(send(&s.app, spoof).await.status, StatusCode::BAD_REQUEST);
}

#[test]
fn source_load_checks_query_and_upload_on_every_target() {
    use sparkles_runtime::auth::{Access, Endpoint, Grants, Level, Principal, Restricted, Scheme};
    let s = server(false, license::Policy::Warn);
    let ds = s.st.get("ds").unwrap();
    let plan: recipe::Plan = recipe::decode(
        &serde_json::to_vec(&json!({
            "kind": "load-plan", "format": 1,
            "files": [{
                "graph": "urn:allowed", "source": {"resource":"source","version":"1"},
                "url": "https://example.invalid/file.nt", "rdfFormat":"application/n-triples",
                "sha256": "0".repeat(64), "byteSize": null
            }],
            "prefixes": {}, "recommendedIndexes": {}
        }))
        .unwrap(),
    )
    .unwrap();
    let grant = |endpoints, graph: &str| Restricted {
        dataset: "ds".into(),
        level: Level::Write,
        endpoints: Some(endpoints),
        graphs: Some(vec![graph.into()]),
        branches: None,
        lifts: Vec::new(),
        server_models: false,
        views: Vec::new(),
    };
    let principal = |restricted| {
        Principal::new(
            sparkles_runtime::auth::Kind::User,
            "loader",
            Scheme::Basic,
            Access::of(Grants {
                restricted,
                ..Default::default()
            }),
        )
    };
    let query = grant(vec![Endpoint::Query], "urn:allowed");
    let upload = grant(vec![Endpoint::Upload], "urn:allowed");
    assert!(
        load::allow_graphs(
            &principal(vec![query.clone(), upload.clone()]),
            &ds,
            &plan,
            true
        )
        .is_ok()
    );
    assert!(load::allow_graphs(&principal(vec![upload.clone()]), &ds, &plan, true).is_err());
    assert!(
        load::allow_graphs(
            &principal(vec![query, grant(vec![Endpoint::Upload], "urn:other")]),
            &ds,
            &plan,
            true
        )
        .is_err()
    );
    assert!(
        load::allow_graphs(
            &principal(vec![grant(vec![Endpoint::Query], "urn:other"), upload]),
            &ds,
            &plan,
            true
        )
        .is_err()
    );
}

#[tokio::test]
async fn automatic_iri_policies_allow_an_omitted_label_and_reserve_unique_terms() {
    for (name, rule) in [
        ("uuid", json!({"kind":"uuid"})),
        ("ulid", json!({"kind":"ulid"})),
        (
            "sequence",
            json!({"kind":"sequence","stem":"S","width":3,"start":7,"end":8}),
        ),
        (
            "obo",
            json!({"kind":"obo","stem":"O_","width":3,"ranges":{"local":{"start":7,"end":8}}}),
        ),
    ] {
        let s = server(false, license::Policy::Warn);
        let mut v = vocabulary();
        v["id"] = json!(name);
        v["iriPolicy"] = json!({"namespace": "http://ex/v#", "rule": rule});
        let result = send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(v)),
        )
        .await;
        assert_eq!(result.status, StatusCode::CREATED, "{}", result.text());
        let path = format!("/api/v1/datasets/ds/catalog/resources/{name}/mint");
        let mut minted = Vec::new();
        for _ in 0..2 {
            let result = send(&s.app, req("POST", &path, Some(json!({})))).await;
            assert_eq!(result.status, StatusCode::OK, "{}", result.text());
            minted.push(result.json()["iri"].as_str().unwrap().to_string());
        }
        assert_ne!(minted[0], minted[1]);
        match name {
            "uuid" => {
                let suffix = minted[0].strip_prefix("http://ex/v#").unwrap();
                assert_eq!(uuid::Uuid::parse_str(suffix).unwrap().get_version_num(), 4);
            }
            "ulid" => {
                let suffix = minted[0].strip_prefix("http://ex/v#").unwrap();
                assert_eq!(suffix.len(), 26);
                assert!(
                    suffix
                        .bytes()
                        .all(|c| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&c))
                );
            }
            _ => {
                let stem = if name == "sequence" { "S" } else { "O_" };
                assert_eq!(
                    minted,
                    [
                        format!("http://ex/v#{stem}007"),
                        format!("http://ex/v#{stem}008")
                    ]
                );
                let result = send(&s.app, req("POST", &path, Some(json!({})))).await;
                assert_eq!(result.code(), "iri-unavailable");
            }
        }
    }
}

#[tokio::test]
async fn source_load_refuses_unaccepted_import_terms_and_private_destinations() {
    let s = server(false, license::Policy::Warn);
    let restricted = json!({
        "id":"restricted", "kind":"source", "title":"Restricted",
        "license":"LicenseRef-private", "licenseClass":"restricted",
        "versions":[{"version":"1"}],
    });
    let source = json!({
        "id":"loader", "kind":"source", "title":"Loader",
        "versions":[{"version":"1",
            "imports":[{"resource":"restricted","version":"1"}],
            "distributions":[{"url":"http://127.0.0.1:1/data.nt", "sha256":"0".repeat(64)}],
        }],
    });
    for item in [restricted, source] {
        let result = send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(item)),
        )
        .await;
        assert_eq!(result.status, StatusCode::CREATED, "{}", result.text());
    }
    let ds = s.st.get("ds").unwrap();
    let head = ds.store.head_commit().seq;
    let document = json!({"format":1,"kind":"recipe","inputs":[{
        "source": {"resource":"loader", "version":"1"}, "graph":"urn:example:g"
    }]});
    let result = send(
        &s.app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/load",
            Some(document.clone()),
        ),
    )
    .await;
    assert_eq!(result.code(), "license-unaccepted", "{}", result.text());
    let acceptance = send(
        &s.app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/restricted/acceptance",
            None,
        ),
    )
    .await;
    assert!(acceptance.status.is_success(), "{}", acceptance.text());
    let result = send(
        &s.app,
        req("POST", "/api/v1/datasets/ds/catalog/load", Some(document)),
    )
    .await;
    assert_eq!(result.code(), "source-fetch-failed", "{}", result.text());
    assert!(result.text().contains("loopback"), "{}", result.text());
    assert_eq!(ds.store.head_commit().seq, head);
}

#[tokio::test]
async fn source_download_errors_hide_transport_details_and_classify_timeouts() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        for (path, reply) in [
            (
                "/truncated",
                "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n",
            ),
            (
                "/redirect",
                "HTTP/1.1 302 Found\r\nLocation: /redirect\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
        ] {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(conn.read_u8().await.unwrap());
            }
            assert!(request.starts_with(format!("GET {path} ").as_bytes()));
            conn.write_all(reply.as_bytes()).await.unwrap();
        }
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut byte = [0u8; 1];
        while conn.read(&mut byte).await.is_ok_and(|n| n != 0) {}
    });
    let policy = sparkles::outbound::OutboundPolicy {
        allow_private: true,
        max_redirects: 0,
        ..Default::default()
    };
    let url = |path| format!("http://{address}/{path}");
    let deadline = || std::time::Instant::now() + Duration::from_secs(2);
    let mut response = policy
        .open_download(&url("truncated"), deadline())
        .await
        .unwrap();
    let body_error = response.chunk().await.err().expect("body was truncated");
    assert!(
        matches!(body_error, sparkles::Error::Invalid(m) if m == "the download body could not be read")
    );

    let redirected = policy.open_download(&url("redirect"), deadline()).await;
    assert!(matches!(redirected, Err(sparkles::Error::Invalid(m)) if m == "more than 0 redirects"));
    let stalled = policy
        .open_download(
            &url("stalled"),
            std::time::Instant::now() + Duration::from_millis(200),
        )
        .await;
    assert!(matches!(stalled, Err(sparkles::Error::Timeout)));
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
}

#[test]
fn qleverfile_harvest_requires_nonempty_file_patterns() {
    for document in [
        "[index]\nINPUT_FILES = ",
        "[index]\nMULTI_INPUT_JSON = {\"for-each\":\"   \",\"format\":\"ttl\"}",
    ] {
        let request: sparkles_runtime::resources::harvest::Request =
            serde_json::from_value(json!({"kind":"qleverfile","document":document})).unwrap();
        assert!(sparkles_runtime::resources::harvest::preview(request).is_err());
    }
}

#[tokio::test]
async fn export_manifest_check_honors_cancellation_and_deadline() {
    use std::sync::atomic::AtomicBool;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = b"<urn:s> <urn:p> <urn:o> .\n";
    let served = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.write_all(body).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    st.outbound.allow_private = true;
    let ds = st.attach("ds", DbType::Persistent, None).unwrap();
    let st = Arc::new(st);
    let app = crate::router(st.clone());
    assert_eq!(
        send(
            &app,
            req(
                "POST",
                "/api/v1/server/catalog/resources",
                Some(json!({
                    "id": "open", "kind": "source", "title": "Open", "license": "CC0-1.0",
                    "versions": [{"version": "1", "distributions": [{
                        "url": format!("http://{addr}/open.nt"), "sha256": recipe::hash(body)
                    }]}]
                })),
            ),
        )
        .await
        .status,
        StatusCode::CREATED
    );
    assert_eq!(
        send(
            &app,
            req(
                "POST",
                "/api/v1/datasets/ds/catalog/load",
                Some(json!({
                    "format": 1, "kind": "recipe",
                    "inputs": [{"source": {"resource": "open", "version": "1"}, "graph": "urn:g"}]
                })),
            ),
        )
        .await
        .status,
        StatusCode::OK
    );
    served.await.unwrap();

    let catalog = st.resources.read().unwrap();
    let snap = ds.store.snapshot();
    let cut = export::DatasetCut {
        name: "ds",
        main: &ds.store,
        selected: &ds.store,
        commit: snap.commit,
        versions: export::Versions::Current,
    };
    let cancel = AtomicBool::new(true);
    let mut includes = export::snapshot_coverage(&snap, None, export::GraphSelection::All);
    let cancelled = cut.blocked_with(
        &st.resources,
        Some(&catalog),
        &mut includes,
        None,
        export::CheckControl {
            cancel: Some(&cancel),
            deadline: None,
        },
    );
    assert!(matches!(cancelled, Err(sparkles::Error::Cancelled)));

    let timed_out = cut.blocked_with(
        &st.resources,
        Some(&catalog),
        &mut includes,
        None,
        export::CheckControl {
            cancel: None,
            deadline: Some(std::time::Instant::now() - Duration::from_secs(1)),
        },
    );
    assert!(matches!(timed_out, Err(sparkles::Error::Timeout)));
}

#[tokio::test]
async fn in_memory_manifest_ring_eviction_retains_restricted_provenance() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let restricted_body = b"<urn:r> <urn:p> <urn:secret> .\n";
    let served = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            restricted_body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.write_all(restricted_body).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        memory_commit_ring: 2,
        ..StoreOptions::default()
    };
    let mut st = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    st.outbound.allow_private = true;
    st.license_policy = license::Policy::Enforce;
    let ds = st.attach("ds", DbType::Memory, None).unwrap();
    let st = Arc::new(st);
    let app = crate::router(st.clone());

    provision_token(dir.path(), &format!("http://{addr}/restricted.nt"));
    let created = send(
        &app,
        req(
            "POST",
            "/api/v1/server/catalog/resources",
            Some(json!({
                "id": "restricted", "kind": "source", "title": "restricted", "license": "CC-BY-NC-4.0",
                "versions": [{"version": "1", "distributions": [{
                    "url": format!("http://{addr}/restricted.nt"), "sha256": recipe::hash(restricted_body)
                }]}]
            })),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.text());
    let accepted = send(
        &app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/restricted/acceptance",
            None,
        ),
    )
    .await;
    assert!(accepted.status.is_success(), "{}", accepted.text());

    let loaded = send(
        &app,
        req(
            "POST",
            "/api/v1/datasets/ds/catalog/load",
            Some(json!({
                "format": 1, "kind": "recipe",
                "inputs": [{"source": {"resource": "restricted", "version": "1"}, "graph": "urn:r"}]
            })),
        ),
    )
    .await;
    assert_eq!(loaded.status, StatusCode::OK, "{}", loaded.text());
    let load_seq = loaded.json()["receipt"]["commit"]["seq"].as_u64().unwrap();
    served.await.unwrap();

    // The store owns its manifest independently of the runtime catalog cache.
    let catalog = st.resources.read().unwrap();
    let fresh_resources = Resources::at_dir(Path::new(""));
    let snap = ds.store.snapshot();
    let cut = export::DatasetCut {
        name: "ds",
        main: &ds.store,
        selected: &ds.store,
        commit: snap.commit,
        versions: export::Versions::Current,
    };
    let mut includes = export::snapshot_coverage(&snap, None, export::GraphSelection::All);
    assert!(
        cut.blocked(&fresh_resources, Some(&catalog), &mut includes)
            .unwrap()
    );

    // The commit ring forgets the annotation but retains the source binding.
    for i in 0..3 {
        let update = Request::builder()
            .method("POST")
            .uri("/ds/update")
            .header(header::CONTENT_TYPE, "application/sparql-update")
            .body(Body::from(format!(
                "INSERT DATA {{ <urn:bump{i}> <urn:p> <urn:o> }}"
            )))
            .unwrap();
        assert!(send(&app, update).await.status.is_success());
    }
    assert!(ds.store.commit(load_seq).is_none());
    assert!(
        ds.store
            .source_manifest_commits(ds.store.head_commit().seq, 10)
            .contains(&load_seq)
    );
    assert!(ds.store.annotation(load_seq).is_none());
    let capture = ds
        .store
        .memory_backup_capture(
            "current-sources",
            &sparkles::store::MemoryCaptureOptions {
                tmp_dir: dir.path().join("capture"),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(capture.file("source-current.json").is_some());
    assert!(
        capture
            .file(&format!("source-manifests/{load_seq}.json"))
            .is_some()
    );
    assert_eq!(
        send(&app, req("GET", "/ds/data?graph=urn:r", None))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            req(
                "GET",
                &format!("/api/v1/datasets/ds/catalog/manifests/{load_seq}"),
                None
            )
        )
        .await
        .status,
        StatusCode::OK
    );
}

fn provision_token(dir: &Path, url: &str) {
    let secrets = dir.join(".source-credentials");
    std::fs::create_dir_all(&secrets).unwrap();
    std::fs::write(
        secrets.join(format!("{}.bearer", recipe::hash(url.as_bytes()))),
        "private-test-token\n",
    )
    .unwrap();
}

#[tokio::test]
async fn interrupted_credentialed_source_resumes_and_checks_the_whole_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Prefixes are kept in whole blocks of 512 KiB.
    const BLOCK: usize = 512 << 10;
    static BODY: LazyLock<Vec<u8>> =
        LazyLock::new(|| b"<urn:s> <urn:p> <urn:o> .\n".repeat(BLOCK / 26 + 8));
    #[derive(Clone, Copy, PartialEq)]
    enum Reply {
        Resume,
        Changed,
        WrongRange,
        Restart,
        Redirect,
    }
    use Reply::*;
    for reply in [Resume, Changed, WrongRange, Restart, Redirect] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/terms.nt", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                assert!(request.contains("authorization: bearer private-test-token\r\n"));
                if attempt == 0 {
                    assert!(!request.contains("range:"));
                } else {
                    assert!(
                        request.contains(&format!("range: bytes={BLOCK}-\r\n")),
                        "{request}"
                    );
                }
                if attempt == 0 || reply == Restart {
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len()
                    );
                    socket.write_all(headers.as_bytes()).await.unwrap();
                    let len = if attempt == 0 { BLOCK + 10 } else { BODY.len() };
                    socket.write_all(&BODY[..len]).await.unwrap();
                } else if reply == Redirect {
                    socket
                        .write_all(
                            b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
                        )
                        .await
                        .unwrap();
                } else {
                    let mut suffix = BODY[BLOCK..].to_vec();
                    if reply == Changed {
                        suffix[1] = b'x';
                    }
                    let first = if reply == WrongRange {
                        BLOCK - 1
                    } else {
                        BLOCK
                    };
                    let headers = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        BODY.len() - 1,
                        BODY.len(),
                        suffix.len()
                    );
                    socket.write_all(headers.as_bytes()).await.unwrap();
                    socket.write_all(&suffix).await.unwrap();
                }
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(10)).unwrap();
        st.outbound.allow_private = true;
        let ds = st.attach("ds", DbType::Persistent, None).unwrap();
        let app = crate::router(Arc::new(st));
        let item = json!({"id":"terms","kind":"source","title":"Terms","license":"CC-BY-NC-4.0",
            "versions":[{"version":"1","distributions":[{"url":url,"sha256":recipe::hash(&BODY),"byteSize":BODY.len()}]}]});
        assert_eq!(
            send(
                &app,
                req("POST", "/api/v1/server/catalog/resources", Some(item))
            )
            .await
            .status,
            StatusCode::CREATED
        );
        assert!(
            send(
                &app,
                req(
                    "POST",
                    "/api/v1/server/catalog/resources/terms/acceptance",
                    None
                )
            )
            .await
            .status
            .is_success()
        );
        let load = || {
            req(
                "POST",
                "/api/v1/datasets/ds/catalog/load",
                Some(
                    json!({"format":1,"kind":"recipe","inputs":[{"source":{"resource":"terms","version":"1"},"graph":"urn:g"}]}),
                ),
            )
        };
        let head = ds.store.head_commit().seq;
        assert_eq!(
            send(&app, load()).await.code(),
            "source-credential-required"
        );
        provision_token(dir.path(), &url);
        let first = send(&app, load()).await;
        assert_eq!(first.status, StatusCode::BAD_GATEWAY, "{}", first.text());
        assert!(!first.text().contains("private-test-token"));
        assert_eq!(ds.store.head_commit().seq, head);
        load::clean_staging(dir.path()).unwrap();
        let second = send(&app, load()).await;
        assert!(!second.text().contains("private-test-token"));
        if matches!(reply, Changed | WrongRange | Redirect) {
            assert_eq!(second.code(), "source-fetch-failed", "{}", second.text());
            assert_eq!(ds.store.head_commit().seq, head);
            assert!(ds.store.snapshot().is_empty());
            assert!(!ds.store.has_source_manifest(head + 1));
        } else {
            assert_eq!(second.status, StatusCode::OK, "{}", second.text());
            assert_eq!(ds.store.head_commit().seq, head + 1);
            assert_eq!(ds.store.snapshot().len(), 1);
        }
        assert_eq!(
            std::fs::read_dir(dir.path().join(".source-partials"))
                .unwrap()
                .count(),
            usize::from(reply == Redirect)
        );
        served.await.unwrap();
    }
}

#[tokio::test]
async fn lock_proposal_verifies_baseline_and_records_diff_and_gates_only_on_branch() {
    let s = server(false, license::Policy::Enforce);
    let ds = s.st.get("ds").unwrap();
    for item in [
        json!({"id":"imported","kind":"vocabulary","title":"Imported","license":"CC0-1.0",
            "versions":[{"version":"1"},{"version":"2","license":"CC-BY-NC-4.0"}]}),
        json!({"id":"root","kind":"vocabulary","title":"Root","license":"CC0-1.0",
            "versions":[{"version":"1","imports":[{"resource":"imported","version":"1"}]},
                        {"version":"2","imports":[{"resource":"imported","version":"2"}]}]}),
    ] {
        let r = send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(item)),
        )
        .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    }
    let lock = send(
        &s.app,
        req(
            "GET",
            "/api/v1/server/catalog/resources/root/versions/1/lock",
            None,
        ),
    )
    .await
    .json();
    let main = ds.store.head_commit().seq;
    ds.store
        .create_branch("review", &Default::default())
        .unwrap();
    let url = "/api/v1/datasets/ds/catalog/resources/root/versions/2/lock/propose";
    assert_eq!(
        send(&s.app, req("POST", url, Some(lock.clone())))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let url = format!("{url}?branch=review");
    let mut stale = lock.clone();
    stale["imports"][0]["sha256"] = json!("0".repeat(64));
    let refused = send(&s.app, req("POST", &url, Some(stale))).await;
    assert_eq!(refused.code(), "import-lock-mismatch", "{}", refused.text());
    let response = send(&s.app, req("POST", &url, Some(lock.clone()))).await;
    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    let value = response.json();
    assert_eq!(value["proposal"]["base"], lock);
    assert_eq!(value["proposal"]["added"][1]["pin"]["version"], "2");
    assert_eq!(value["proposal"]["removed"][1]["pin"]["version"], "1");
    assert_eq!(value["proposal"]["gates"]["termsAccepted"], false);
    assert_eq!(value["proposal"]["gates"]["redistribution"], "refuse");
    assert_eq!(ds.store.head_commit().seq, main);
    let branch = ds.store.branch("review").unwrap();
    assert_eq!(branch.snapshot().len(), ds.store.snapshot().len() + 1);
    assert!(
        branch
            .snapshot()
            .lookup_iri(value["id"].as_str().unwrap())
            .is_some()
    );
}

#[tokio::test]
async fn pruned_sources_survive_reopen_clone_backup_and_reload() {
    use sparkles::history::CatalogHorizon;
    use sparkles::store::CloneOptions;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let bytes = b"<urn:s> <urn:p> <urn:o> .\n";
    let served = tokio::spawn(async move {
        // Two URLs and two datasets share one raw digest, even after reopen. The open
        // source fetches its own copy, since the first one was restricted.
        for _ in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
            }
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            socket.write_all(bytes).await.unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let mut st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(15)).unwrap();
        st.outbound.allow_private = true;
        st.license_policy = license::Policy::Enforce;
        Arc::new(st)
    };
    let root = dir.path().join("original");
    let st = open();
    let ds = st.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    let app = crate::router(st.clone());
    let mut seqs = Vec::new();
    for (id, terms) in [("r", "CC-BY-NC-4.0"), ("o", "CC0-1.0")] {
        let url = format!("http://{addr}/{id}.nt");
        let item = json!({"id":id,"kind":"source","title":id,"license":terms,
            "versions":[{"version":"1","distributions":[{"url":url,"sha256":recipe::hash(bytes)}]}]});
        assert_eq!(
            send(
                &app,
                req("POST", "/api/v1/server/catalog/resources", Some(item))
            )
            .await
            .status,
            StatusCode::CREATED
        );
        if id == "r" {
            provision_token(dir.path(), &url);
            assert!(
                send(
                    &app,
                    req(
                        "POST",
                        "/api/v1/server/catalog/resources/r/acceptance",
                        None
                    )
                )
                .await
                .status
                .is_success()
            );
        }
        let recipe = json!({"format":1,"kind":"recipe","inputs":[{"source":{"resource":id,"version":"1"},"graph":format!("urn:{id}")}]});
        let r = send(
            &app,
            req("POST", "/api/v1/datasets/ds/catalog/load", Some(recipe)),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        seqs.push(ds.store.head_commit().seq);
    }
    ds.store
        .load(&[Source::from_bytes(
            bytes.to_vec(),
            oxrdfio::RdfFormat::NTriples,
            None,
        )])
        .unwrap();
    ds.store.compact().unwrap();
    ds.store
        .set_catalog_horizon(CatalogHorizon {
            keep_commits: Some(1),
            keep_age_ms: None,
        })
        .unwrap();
    for &seq in &seqs {
        assert!(ds.store.commit(seq).is_none());
        assert!(ds.store.annotation(seq).is_none());
    }
    drop((app, ds, st));
    let st = open();
    let ds = st.attach("ds", DbType::Persistent, Some(&root)).unwrap();
    let app = crate::router(st.clone());
    let capture = ds.store.backup_capture("pruned-catalog").unwrap();
    assert!(capture.file("source-current.json").is_some());
    for &seq in &seqs {
        assert!(
            capture
                .file(&format!("source-manifests/{seq}.json"))
                .is_some()
        );
        let r = send(
            &app,
            req(
                "GET",
                &format!("/api/v1/datasets/ds/catalog/manifests/{seq}"),
                None,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    #[cfg(feature = "backup")]
    {
        use sparkles_backup::{
            CreateOptions, Identity, OpenEnv, RepoConfig, Repository, RestoreOptions,
        };
        let repo = Repository::open(
            &RepoConfig::from_url("pruned", "memory://").unwrap(),
            &OpenEnv::default(),
        )
        .await
        .unwrap();
        repo.create(
            capture.into(),
            &CreateOptions {
                name: "pruned".into(),
                dataset_name: "ds".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let restored = dir.path().join("restored");
        repo.restore(
            "pruned",
            &restored,
            &RestoreOptions {
                identity: Identity::New,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        st.attach("copy", DbType::Persistent, Some(&restored))
            .unwrap();
        let r = send(&app, req("GET", "/copy/data?graph=urn:r", None)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
        let r = send(&app, req("GET", "/copy/data?graph=urn:o", None)).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    let cloned = dir.path().join("cloned");
    ds.store
        .clone_to(
            &cloned,
            &CloneOptions {
                exclude_graphs: vec![oxrdf::NamedNode::new("urn:o").unwrap()],
                ..Default::default()
            },
        )
        .unwrap();
    st.attach("cloned", DbType::Persistent, Some(&cloned))
        .unwrap();
    let r = send(
        &app,
        req("GET", "/api/v1/datasets/cloned/catalog/manifests/0", None),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["plan"]["files"].as_array().unwrap().len(), 1);
    assert_eq!(r.json()["plan"]["files"][0]["graph"], "urn:r");
    assert_eq!(
        send(&app, req("GET", "/cloned/data?graph=urn:r", None))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let r = send(
        &app,
        req(
            "POST",
            "/api/v1/datasets/cloned/catalog/manifests/0/reload",
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["manifest"]["reloadedFrom"], 0);
    let r = send(
        &app,
        req(
            "POST",
            &format!("/api/v1/datasets/ds/catalog/manifests/{}/reload", seqs[0]),
            None,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["manifest"]["reloadedFrom"], seqs[0]);
    served.await.unwrap();
}

#[cfg(feature = "ontology")]
#[tokio::test]
async fn ontology_discovers_graph_policy_and_concurrent_mints_are_distinct() {
    let s = server(false, license::Policy::Warn);
    let mut v = vocabulary();
    v["iriPolicy"] = json!({"namespace":"http://ex/v#","rule":{"kind":"sequence","start":1,"end":2,"stem":"C","width":3}});
    assert_eq!(
        send(
            &s.app,
            req("POST", "/api/v1/server/catalog/resources", Some(v))
        )
        .await
        .status,
        StatusCode::CREATED
    );
    for (graph, n) in [("http://ex/vocab/g", 1), ("urn:other", 0)] {
        let r = send(
            &s.app,
            req(
                "GET",
                &format!("/api/v1/datasets/ds/ontology/iri-policy?graph={graph}"),
                None,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(r.json()["policies"].as_array().unwrap().len(), n);
    }
    let mint = || {
        send(
            &s.app,
            req(
                "POST",
                "/api/v1/datasets/ds/catalog/resources/exv/mint",
                Some(json!({})),
            ),
        )
    };
    let (a, b) = tokio::join!(mint(), mint());
    let mut iris = [a.json()["iri"].clone(), b.json()["iri"].clone()];
    iris.sort_by_key(|v| v.to_string());
    assert_eq!(iris, [json!("http://ex/v#C001"), json!("http://ex/v#C002")]);
    assert_eq!(mint().await.status, StatusCode::CONFLICT);
}

const TRIPLE: &[u8] = b"<urn:a> <urn:p> <urn:b> .\n";

/// Register a source with one distribution that is pinned to `digest`.
async fn register(app: &Router, id: &str, url: &str, license: &str, digest: &str, size: usize) {
    let item = json!({"id":id,"kind":"source","title":id,"license":license,
        "versions":[{"version":"1","distributions":[{"url":url,"sha256":digest,"byteSize":size}]}]});
    let r = send(
        app,
        req("POST", "/api/v1/server/catalog/resources", Some(item)),
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
}

async fn load_into(app: &Router, dataset: &str, id: &str) -> Resp {
    let recipe = json!({"format":1,"kind":"recipe","inputs":[{
        "source":{"resource":id,"version":"1"},"graph":format!("urn:{id}")
    }]});
    let path = format!("/api/v1/datasets/{dataset}/catalog/load");
    send(app, req("POST", &path, Some(recipe))).await
}

/// An origin that answers every request with `body`, once `release` has a permit for a
/// path that starts with `/slow`. It counts the requests of each path.
async fn counting_origin(
    body: &'static [u8],
    release: Arc<tokio::sync::Semaphore>,
) -> (
    String,
    Arc<Mutex<BTreeMap<String, usize>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(BTreeMap::new()));
    let counts = seen.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (counts, release) = (counts.clone(), release.clone());
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let request = String::from_utf8(request).unwrap();
                let path = request.split(' ').nth(1).unwrap().to_owned();
                *counts.lock().entry(path.clone()).or_default() += 1;
                if path.starts_with("/slow") {
                    release.acquire().await.unwrap().forget();
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.unwrap();
                socket.write_all(body).await.unwrap();
            });
        }
    });
    (base, seen, task)
}

#[tokio::test]
async fn a_stalled_origin_delays_only_its_own_distribution() {
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (slow, slow_seen, slow_origin) = counting_origin(TRIPLE, release.clone()).await;
    const OTHER: &[u8] = b"<urn:c> <urn:p> <urn:d> .\n";
    let (fast, fast_seen, fast_origin) = counting_origin(OTHER, release.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(60)).unwrap();
    st.outbound.allow_private = true;
    for name in ["a", "b", "c"] {
        st.attach(name, DbType::Persistent, None).unwrap();
    }
    let app = crate::router(Arc::new(st));
    let digest = recipe::hash(TRIPLE);
    register(
        &app,
        "slow",
        &format!("{slow}/slow.nt"),
        "CC0-1.0",
        &digest,
        TRIPLE.len(),
    )
    .await;
    let other = recipe::hash(OTHER);
    for id in ["cached", "new"] {
        // One is a cache hit below and the other a download of different bytes.
        let (url, digest, size) = if id == "cached" {
            (format!("{fast}/cached.nt"), &other, OTHER.len())
        } else {
            (format!("{slow}/new.nt"), &digest, TRIPLE.len())
        };
        register(&app, id, &url, "CC0-1.0", digest, size).await;
    }
    let r = load_into(&app, "c", "cached").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());

    let stalled = ["a", "b"].map(|dataset| {
        let app = app.clone();
        tokio::spawn(async move { load_into(&app, dataset, "slow").await })
    });
    while slow_seen.lock().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // The origin holds the first transfer. A cache hit and another URL still finish.
    for id in ["cached", "new"] {
        let r = tokio::time::timeout(Duration::from_secs(20), load_into(&app, "c", id))
            .await
            .expect("a stalled origin blocked an unrelated load");
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    assert!(stalled.iter().all(|load| !load.is_finished()));
    // A second request of the slow URL would be answered too, and counted.
    release.add_permits(2);
    for load in stalled {
        let r = load.await.unwrap();
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    }
    assert_eq!(slow_seen.lock()["/slow.nt"], 1);
    assert_eq!(slow_seen.lock()["/new.nt"], 1);
    assert_eq!(fast_seen.lock()["/cached.nt"], 1);
    slow_origin.abort();
    fast_origin.abort();
}

#[tokio::test]
async fn only_bytes_that_anyone_can_fetch_serve_another_url() {
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let (base, seen, origin) = counting_origin(TRIPLE, release).await;
    let dir = tempfile::tempdir().unwrap();
    let mut st =
        AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(15)).unwrap();
    st.outbound.allow_private = true;
    st.attach("ds", DbType::Persistent, None).unwrap();
    let app = crate::router(Arc::new(st));
    let digest = recipe::hash(TRIPLE);
    for (id, terms) in [
        ("restricted", "CC-BY-NC-4.0"),
        ("credentialed", "CC0-1.0"),
        ("open", "CC0-1.0"),
        ("alias", "CC0-1.0"),
    ] {
        let url = format!("{base}/{id}.nt");
        register(&app, id, &url, terms, &digest, TRIPLE.len()).await;
        if matches!(id, "restricted" | "credentialed") {
            provision_token(dir.path(), &url);
        }
    }
    let r = send(
        &app,
        req(
            "POST",
            "/api/v1/server/catalog/resources/restricted/acceptance",
            None,
        ),
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    // No URL here can reuse the bytes that an earlier one fetched, up to the open one.
    for id in ["restricted", "credentialed", "open"] {
        let r = load_into(&app, "ds", id).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        assert_eq!(seen.lock()[&format!("/{id}.nt")], 1, "{id}");
    }
    origin.abort();
    let _ = origin.await;
    // The bytes are public now, and each URL can also be loaded again.
    for id in ["alias", "restricted", "credentialed", "open"] {
        let r = load_into(&app, "ds", id).await;
        assert_eq!(r.status, StatusCode::OK, "{id}: {}", r.text());
    }
    assert_eq!(seen.lock().len(), 3);
}

#[cfg(unix)]
#[tokio::test]
async fn local_sources_stay_behind_the_import_roots_and_fail_alike() {
    let data = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let root = input.path().canonicalize().unwrap();
    let file = |name: &str| format!("file://{}", root.join(name).display());
    std::fs::write(root.join("data.nt"), TRIPLE).unwrap();
    std::fs::create_dir(root.join("dir.ttl")).unwrap();
    std::os::unix::fs::symlink(root.join("data.nt"), root.join("link.nt")).unwrap();
    let open = |roots: Vec<PathBuf>| {
        let mut st = AppState::new(
            data.path(),
            StoreOptions::default(),
            Duration::from_secs(10),
        )
        .unwrap();
        st.outbound.allow_private = true;
        st.source_store.source_file_root = roots;
        st.attach("ds", DbType::Persistent, None).unwrap();
        crate::router(Arc::new(st))
    };
    let app = open(vec![root.clone()]);
    let digest = recipe::hash(TRIPLE);
    let wrong = recipe::hash(b"other");
    let size = TRIPLE.len();
    // A port that was free a moment ago refuses connections.
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let outside = format!("file://{}", data.path().join("data.nt").display());
    for (id, url, digest, size) in [
        ("missing", file("missing.nt"), &digest, size),
        ("size", file("data.nt"), &digest, size + 1),
        ("digest", file("data.nt"), &wrong, size),
        ("directory", file("dir.ttl"), &digest, size),
        ("symlink", file("link.nt"), &digest, size),
        ("local", file("data.nt"), &digest, size),
        ("alias", format!("http://{closed}/data.nt"), &digest, size),
        ("outside", outside, &digest, size),
    ] {
        register(&app, id, &url, "CC0-1.0", digest, size).await;
    }
    // The answers do not tell which files exist or how large they are.
    let mut answers = BTreeSet::new();
    for id in ["missing", "size", "digest", "directory", "symlink"] {
        let r = load_into(&app, "ds", id).await;
        assert_eq!(r.code(), "source-fetch-failed", "{id}: {}", r.text());
        answers.insert((r.status, r.json()["error"].to_string()));
    }
    assert_eq!(answers.len(), 1, "{answers:?}");
    let r = load_into(&app, "ds", "local").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // The cached copy of a local file serves neither another URL nor a withdrawn root.
    let r = load_into(&app, "ds", "alias").await;
    assert_eq!(r.code(), "source-fetch-failed", "{}", r.text());
    let r = load_into(&app, "ds", "outside").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    drop(app);
    let app = open(Vec::new());
    let r = load_into(&app, "ds", "local").await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}
