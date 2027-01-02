use super::*;
use crate::http::err_code;
use axum::http::StatusCode;
use parking_lot::Mutex;
use serde_json::json;
use std::collections::BTreeMap;

/// Answers by the start of the URL, the longest match first, and keeps what was asked.
#[derive(Default)]
struct Fake {
    answers: Vec<(String, String)>,
    asked: Mutex<Vec<String>>,
}

impl Fake {
    fn on(mut self, start: &str, answer: impl ToString) -> Self {
        self.answers.push((start.into(), answer.to_string()));
        self
    }
}

impl Read for Fake {
    fn read(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Document>>> {
        self.asked.lock().extend_from_slice(urls);
        Ok(urls
            .iter()
            .map(|url| {
                self.answers
                    .iter()
                    .filter(|(start, _)| url.starts_with(start.as_str()))
                    .max_by_key(|(start, _)| start.len())
                    .map(|(_, answer)| answer.clone().into())
                    .ok_or_else(|| {
                        err_code(StatusCode::BAD_GATEWAY, "source-fetch-failed", "HTTP 404")
                    })
            })
            .collect())
    }
}

const ALL: Window<'_> = Window {
    query: "",
    offset: 0,
    limit: None,
};

fn registry(kind: Adapter) -> Registry {
    Registry {
        kind: Some(kind),
        endpoint: Some("https://r.example/base/".into()),
        ..Default::default()
    }
}

fn candidates(kind: Adapter, window: Window<'_>, fake: &Fake) -> Value {
    let preview = browse(&registry(kind), window, fake)
        .map_err(|e| e.1)
        .unwrap();
    serde_json::to_value(preview).unwrap()["candidates"].take()
}

fn ids(candidates: &Value) -> Vec<&str> {
    let all = candidates.as_array().unwrap();
    all.iter().map(|c| c["id"].as_str().unwrap()).collect()
}

const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

#[test]
fn the_bundled_pack_is_pinned_and_needs_no_network() {
    let fake = Fake::default();
    let core = Registry {
        kind: Some(Adapter::Bundled),
        ..Default::default()
    };
    let found = browse(&core, ALL, &fake).map_err(|e| e.1).unwrap();
    assert!(fake.asked.lock().is_empty());
    for id in [
        "schema-org",
        "skos",
        "prov-o",
        "dcat",
        "foaf",
        "dcterms",
        "geosparql",
        "qudt",
        "owl-time",
    ] {
        assert!(found.candidates.iter().any(|c| c.id == id), "{id}");
    }
    for c in &found.candidates {
        assert!(crate::resources::valid_id(&c.id), "{}", c.id);
        assert!(crate::resources::valid_version(
            c.version.as_deref().unwrap()
        ));
        assert!(c.namespace.is_some() && c.description.is_some(), "{}", c.id);
        assert!(!c.distributions.is_empty(), "{}", c.id);
        for d in &c.distributions {
            assert!(d.url.starts_with("https://"), "{}", d.url);
            assert!(is_digest(d.sha256.as_deref().unwrap()));
            assert!(d.byte_size.unwrap() > 0);
        }
    }
    let window = Window {
        query: "provenance",
        ..ALL
    };
    let found = browse(&core, window, &fake).map_err(|e| e.1).unwrap();
    assert!(found.candidates.iter().any(|c| c.id == "prov-o"));
    assert!(found.candidates.iter().all(|c| c.id != "foaf"));
}

#[test]
fn obo_foundry_leaves_out_obsolete_ontologies() {
    let fake = Fake::default().on(
        "https://r.example/base",
        json!({"ontologies": [
            {"id": "go", "title": "Gene Ontology",
             "ontology_purl": "http://purl.obolibrary.org/obo/go.owl",
             "products": [{"id": "go.owl", "ontology_purl": "http://purl.obolibrary.org/obo/go.owl"}]},
            {"id": "old", "title": "Obsolete", "is_obsolete": true,
             "ontology_purl": "http://purl.obolibrary.org/obo/old.owl"},
        ]}),
    );
    let found = candidates(Adapter::OboFoundry, ALL, &fake);
    assert_eq!(ids(&found), ["go"]);
    assert_eq!(found[0]["title"], "Gene Ontology");
    assert_eq!(
        found[0]["distributions"],
        json!([{"url": "http://purl.obolibrary.org/obo/go.owl"}])
    );
    // the endpoint is the document itself, so a mirror serves it at any address
    assert_eq!(*fake.asked.lock(), ["https://r.example/base"]);
}

#[test]
fn bioregistry_lists_prefixes_with_a_file() {
    let fake = Fake::default().on(
        "https://r.example/base",
        json!({
            "chebi": {"name": "ChEBI", "download_owl": "http://purl.obolibrary.org/obo/chebi.owl"},
            "pubmed": {"name": "PubMed"},
        }),
    );
    assert_eq!(
        ids(&candidates(Adapter::Bioregistry, ALL, &fake)),
        ["chebi"]
    );
}

#[test]
fn lov_reads_the_details_of_the_page_only() {
    let list: Vec<_> = ["foaf", "dcat", "skos"]
        .map(|p| {
            json!({"prefix": p, "nsp": format!("http://example.org/{p}#"),
                "uri": format!("http://example.org/{p}"),
                "titles": [{"value": format!("{p} fr"), "lang": "fr"}, {"value": format!("{p} en"), "lang": "en"}]})
        })
        .into();
    let fake = Fake::default()
        .on("https://r.example/base/vocabulary/list", json!(list))
        .on(
            "https://r.example/base/vocabulary/info?vocab=foaf",
            json!({
                "descriptions": [{"value": "People &amp; <b>friends</b>", "lang": "en"}],
                "versions": [
                    {"name": "v0.1", "issued": "2010-08-09T00:00:00Z", "fileURL": "https://r.example/v1.n3"},
                    {"name": "v0.2", "issued": "2014-01-14T00:00:00Z", "fileURL": "https://r.example/v2.n3"},
                    {"name": "v0.3", "issued": "2016-01-14T00:00:00Z"},
                ]}),
        );
    let window = Window {
        offset: 1,
        limit: Some(2),
        ..ALL
    };
    let found = candidates(Adapter::Lov, window, &fake);
    assert_eq!(ids(&found), ["foaf", "skos"]);
    assert_eq!(found[0]["title"], "foaf en");
    assert_eq!(found[0]["description"], "People & friends");
    assert_eq!(found[0]["version"], "v0.2");
    assert_eq!(
        found[0]["distributions"],
        json!([{"url": "https://r.example/v2.n3"}])
    );
    // an entry whose details fail keeps its place in the page
    assert_eq!(found[1]["distributions"], json!([]));
    assert_eq!(fake.asked.lock().len(), 3);
}

#[test]
fn databus_files_carry_their_digest_and_size() {
    let version = "https://databus.example/dbpedia/mappings/geo/2022.12.01";
    let file = |name: &str, sha: &str| {
        json!({
            "version": {"value": version}, "title": {"value": "Geo"},
            "license": {"value": "https://creativecommons.org/licenses/by-sa/3.0/"},
            "file": {"value": format!("{version}/{name}")},
            "sha256": {"value": sha}, "bytes": {"value": "1234"},
        })
    };
    let fake = Fake::default().on(
        "https://r.example/base?query=",
        json!({"results": {"bindings": [
            file("a.ttl.bz2", &DIGEST.to_uppercase()), file("b.ttl.bz2", "none"),
        ]}}),
    );
    let window = Window {
        query: "geo\") } DROP ALL #",
        offset: 20,
        limit: Some(10),
    };
    let found = candidates(Adapter::Databus, window, &fake);
    assert_eq!(ids(&found), [version]);
    assert_eq!(found[0]["version"], "2022.12.01");
    assert_eq!(found[0]["title"], "geo: Geo");
    let files = &found[0]["distributions"];
    assert_eq!(files[0]["sha256"], DIGEST);
    assert_eq!(files[0]["byteSize"], 1234);
    assert!(files[1].get("sha256").is_none());
    let asked = fake.asked.lock();
    let query = url::Url::parse(&asked[0]).unwrap();
    let query = query.query_pairs().next().unwrap().1.into_owned();
    assert!(query.contains("LIMIT 10 OFFSET 20"), "{query}");
    // the words of the search cannot leave their string
    for word in ["geo", "drop", "all"] {
        assert!(query.contains(&format!(",\"{word}\"))")), "{query}");
    }
    assert!(!query.contains("DROP"), "{query}");
}

#[test]
fn qleverfiles_give_literal_addresses_only() {
    let raw = "https://raw.example/Qleverfile";
    let fake = Fake::default()
        .on(
            "https://r.example/base",
            json!([
                {"type": "file", "name": "Qleverfile.olympics", "download_url": format!("{raw}.olympics")},
                {"type": "file", "name": "Qleverfile.computed", "download_url": format!("{raw}.computed")},
                {"type": "file", "name": "README.md", "download_url": format!("{raw}.md")},
                {"type": "dir", "name": "Qleverfile.d"},
            ]),
        )
        .on(
            &format!("{raw}.olympics"),
            "[data]\nNAME = olympics\nBASE_URL = https://data.example/olympics\n\
             GET_DATA_CMD = curl -sLo olympics.zip \\\n  ${BASE_URL}/olympics.nt.gz\n\
             DESCRIPTION = 120 Years of Olympics\n[index]\nX = https://data.example/other.nt\n",
        )
        .on(
            &format!("{raw}.computed"),
            "[data]\nDATE = $$(date)\nGET_DATA_CMD = curl https://data.example/${DATE}/x.nt.gz\n",
        );
    let found = candidates(Adapter::Qleverfiles, ALL, &fake);
    assert_eq!(ids(&found), ["olympics", "computed"]);
    assert_eq!(found[0]["description"], "120 Years of Olympics");
    assert_eq!(
        found[0]["distributions"],
        json!([{"url": "https://data.example/olympics/olympics.nt.gz"}])
    );
    assert_eq!(found[1]["distributions"], json!([]));
}

#[test]
fn zenodo_sizes_and_sums_are_reported_without_a_pin() {
    let fake = Fake::default().on(
        "https://r.example/base/api/records?q=",
        json!({"hits": {"hits": [{
            "id": 42,
            "metadata": {"title": "A graph", "version": "1.0", "description": "<p>About a graph</p>",
                "license": {"id": "cc-by-4.0"}},
            "links": {"self_html": "https://r.example/base/records/42"},
            "files": [
                {"key": "my graph.ttl", "size": 99, "checksum": "md5:900150983cd24fb0d6963f7d28e17f72"},
                {"key": "paper.pdf", "size": 5, "checksum": "md5:00"},
            ],
        }]}}),
    );
    let window = Window {
        query: "gene AND (x",
        ..ALL
    };
    let found = candidates(Adapter::Zenodo, window, &fake);
    let c = &found[0];
    assert_eq!(c["id"], "zenodo-42");
    assert_eq!(c["version"], "1.0");
    assert_eq!(c["license"], "cc-by-4.0");
    assert_eq!(c["description"], "About a graph");
    let url = "https://r.example/base/records/42/files/my%20graph.ttl";
    assert_eq!(c["distributions"], json!([{"url": url, "byteSize": 99}]));
    assert_eq!(
        c["checksums"],
        json!([{"url": url, "algorithm": "md5", "value": "900150983cd24fb0d6963f7d28e17f72"}])
    );
}

#[test]
fn zenodo_pages_follow_the_offset() {
    let hits = |from: u64, n: u64| {
        let rows: Vec<_> = (from..from + n)
            .map(|id| json!({"id": id, "metadata": {"title": "t"}, "files": []}))
            .collect();
        json!({ "hits": { "hits": rows } }).to_string()
    };
    struct Pages<F>(F, Mutex<Vec<String>>);
    impl<F: Fn(&BTreeMap<String, String>) -> String> Read for Pages<F> {
        fn read(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Document>>> {
            self.1.lock().extend_from_slice(urls);
            let parse = |u: &String| {
                url::Url::parse(u)
                    .unwrap()
                    .query_pairs()
                    .into_owned()
                    .collect()
            };
            Ok(urls
                .iter()
                .map(|u| Ok((self.0)(&parse(u)).into()))
                .collect())
        }
    }
    let pages = Pages(
        |q: &BTreeMap<String, String>| {
            let (size, page): (u64, u64) = (q["size"].parse().unwrap(), q["page"].parse().unwrap());
            // 60 records in all
            let from = (page - 1) * size;
            hits(from, size.min(60u64.saturating_sub(from)))
        },
        Mutex::default(),
    );
    for (offset, limit, first, n) in [
        (0, 21, 0, 21),
        (20, 21, 20, 21),
        (40, 51, 40, 20),
        (60, 21, 60, 0),
    ] {
        let window = Window {
            query: "",
            offset,
            limit: Some(limit),
        };
        let found = browse(&registry(Adapter::Zenodo), window, &pages)
            .map_err(|e| e.1)
            .unwrap();
        assert_eq!(found.candidates.len(), n, "{offset} {limit}");
        if n > 0 {
            assert_eq!(found.candidates[0].id, format!("zenodo-{first}"));
        }
    }
    assert!(pages.1.lock().iter().all(|u| !u.contains("size=51")));
}

#[test]
fn dataverse_pins_sha256_and_hides_restricted_files() {
    let item = |id: u64, kind: &str, value: &str, restricted: bool| {
        json!({
            "name": "data.ttl", "file_id": id.to_string(), "dataset_name": "Set",
            "dataset_persistent_id": "doi:10.1/ABC", "url": format!("https://r.example/file/{id}"),
            "file_content_type": "text/turtle", "size_in_bytes": 7, "restricted": restricted,
            "published_at": "2024-02-03T04:05:06Z", "checksum": {"type": kind, "value": value},
        })
    };
    let fake = Fake::default().on(
        "https://r.example/base/api/search?q=*&type=file",
        json!({"data": {"items": [
            item(1, "SHA-256", DIGEST, false), item(2, "MD5", "900150983cd24fb0d6963f7d28e17f72", false),
            item(3, "MD5", "00", true),
        ]}}),
    );
    let found = candidates(Adapter::Dataverse, ALL, &fake);
    assert_eq!(
        ids(&found),
        ["doi:10.1/ABC/1", "doi:10.1/ABC/2", "doi:10.1/ABC/3"]
    );
    assert_eq!(
        found[0]["distributions"],
        json!([{"url": "https://r.example/file/1", "mediaType": "text/turtle", "byteSize": 7, "sha256": DIGEST}])
    );
    assert_eq!(found[0]["homepage"], "https://doi.org/10.1/ABC");
    assert_eq!(found[0]["version"], "2024-02-03");
    assert!(found[1]["distributions"][0].get("sha256").is_none());
    assert_eq!(found[1]["checksums"][0]["algorithm"], "md5");
    assert_eq!(found[2]["distributions"], json!([]));
}

#[test]
fn ols4_prefers_the_released_file() {
    let fake = Fake::default().on(
        "https://r.example/base/api/v2/ontologies?size=25&page=0&search=anatomy",
        json!({"elements": [
            {"ontologyId": "uberon", "title": "Uberon", "description": ["Anatomy"],
             "ontologyPurl": "http://purl.obolibrary.org/obo/uberon.owl",
             "http://www.w3.org/2002/07/owl#versionIRI":
                 "http://purl.obolibrary.org/obo/uberon/releases/2026-11-05/uberon.owl"},
            {"ontologyId": "efo", "title": "EFO", "ontologyPurl": "http://www.ebi.ac.uk/efo/efo.owl",
             "http://www.w3.org/2002/07/owl#versionInfo": "3.60.0"},
        ]}),
    );
    let window = Window {
        query: "anatomy",
        ..ALL
    };
    let found = candidates(Adapter::Ols4, window, &fake);
    assert_eq!(found[0]["version"], "2026-11-05");
    assert_eq!(
        found[0]["distributions"][0]["url"],
        "http://purl.obolibrary.org/obo/uberon/releases/2026-11-05/uberon.owl"
    );
    assert_eq!(found[1]["version"], "3.60.0");
    assert_eq!(
        found[1]["distributions"][0]["url"],
        "http://www.ebi.ac.uk/efo/efo.owl"
    );
}

#[test]
fn ontoportal_offers_public_addresses_only() {
    let fake = Fake::default()
        .on(
            "https://r.example/base/ontologies?display=",
            json!([{"acronym": "B", "name": "Second"}, {"acronym": "A", "name": "First"}]),
        )
        .on(
            "https://r.example/base/ontologies/A/latest_submission",
            json!({"version": "2.1", "description": "One", "pullLocation": "https://a.example/a.owl"}),
        )
        .on(
            "https://r.example/base/ontologies/B/latest_submission",
            json!({"released": "2025-01-02T00:00:00Z", "pullLocation": null}),
        );
    let found = candidates(Adapter::Ontoportal, ALL, &fake);
    assert_eq!(ids(&found), ["A", "B"]);
    assert_eq!(found[0]["version"], "2.1");
    assert_eq!(
        found[0]["distributions"],
        json!([{"url": "https://a.example/a.owl"}])
    );
    assert_eq!(found[1]["version"], "2025-01-02");
    assert_eq!(found[1]["distributions"], json!([]));
}

#[test]
fn hugging_face_addresses_name_the_commit() {
    let list = |ids: &[(&str, u64)]| {
        ids.iter()
            .map(|(id, n)| json!({"id": id, "downloads": n}))
            .collect::<Value>()
    };
    let fake = Fake::default()
        .on(
            "https://r.example/base/api/datasets?filter=rdf&",
            list(&[("org/a", 5), ("org/b", 50)]),
        )
        .on(
            "https://r.example/base/api/datasets?filter=knowledge-graph&",
            list(&[("org/a", 5)]),
        )
        .on(
            "https://r.example/base/api/datasets/org/b?blobs=true",
            json!({
                "sha": "0123456789abcdef0123", "cardData": {"license": "cc0-1.0"},
                "siblings": [
                    {"rfilename": "data/kg.nt.gz", "size": 130, "lfs": {"sha256": DIGEST, "size": 9000}},
                    {"rfilename": "small.ttl", "size": 12},
                    {"rfilename": "train.parquet", "size": 1},
                ]}),
        );
    let found = candidates(Adapter::HuggingFace, ALL, &fake);
    assert_eq!(ids(&found), ["org/b", "org/a"]);
    let at = "https://r.example/base/datasets/org/b/resolve/0123456789abcdef0123";
    assert_eq!(
        found[0]["distributions"],
        json!([
            {"url": format!("{at}/data/kg.nt.gz"), "byteSize": 9000, "sha256": DIGEST},
            {"url": format!("{at}/small.ttl"), "byteSize": 12},
        ])
    );
    assert_eq!(found[0]["version"], "0123456789ab");
    assert_eq!(found[0]["license"], "cc0-1.0");
}

#[test]
fn a_registry_that_fails_says_so() {
    for kind in [
        Adapter::OboFoundry,
        Adapter::Lov,
        Adapter::Databus,
        Adapter::Zenodo,
        Adapter::HuggingFace,
    ] {
        assert!(
            browse(&registry(kind), ALL, &Fake::default()).is_err(),
            "{kind:?}"
        );
        let html = Fake::default().on("https://", "<html>");
        assert!(browse(&registry(kind), ALL, &html).is_err(), "{kind:?}");
    }
    // one failed entry is left without files, and a page of failures is an error
    let list = json!([{"acronym": "A", "name": "First"}]);
    let fake = Fake::default().on("https://r.example/base/ontologies?display=", list);
    assert!(browse(&registry(Adapter::Ontoportal), ALL, &fake).is_err());
}

#[test]
fn descriptions_are_plain_and_short() {
    assert_eq!(
        description("<p>a &lt; b</p>\n c").as_deref(),
        Some("a < b c")
    );
    assert_eq!(description("1 < 2").as_deref(), Some("1 < 2"));
    assert_eq!(description(" <br/> "), None);
    let long = description(&"é".repeat(700)).unwrap();
    assert_eq!(long.chars().count(), MAX_DESCRIPTION + 1);
}

/// A Databus answer with one row for each number of `files`, all of one version.
fn databus_rows(files: impl IntoIterator<Item = usize>) -> Value {
    let version = "https://databus.example/group/set/1.0";
    let rows: Vec<_> = files
        .into_iter()
        .map(|n| {
            json!({
                "version": {"value": version},
                "file": {"value": format!("{version}/part-{n:03}.nt")},
                "sha256": {"value": DIGEST}, "bytes": {"value": "7"},
            })
        })
        .collect();
    json!({ "results": { "bindings": rows } })
}

#[test]
fn an_entry_lists_all_of_its_files_or_none() {
    let found = |rows: Value| {
        let fake = Fake::default().on("https://r.example/base?query=", rows);
        candidates(Adapter::Databus, ALL, &fake)[0].take()
    };
    let files = |c: &Value| c["distributions"].as_array().unwrap().len();

    let whole = found(databus_rows(0..256));
    assert_eq!(files(&whole), 256);
    assert!(whole.get("omittedFiles").is_none());

    // a part of the files would load as if it were the whole entry
    let large = found(databus_rows(0..257));
    assert_eq!(files(&large), 0);
    assert_eq!(large["omittedFiles"], 257);

    // one file can take several rows, such as one for each licence
    let repeated = found(databus_rows((0..300).map(|n| n % 200)));
    assert_eq!(files(&repeated), 200);
    assert!(repeated.get("omittedFiles").is_none());
    assert_eq!(
        repeated["distributions"][199]["url"],
        "https://databus.example/group/set/1.0/part-199.nt"
    );
}

#[test]
fn an_entry_without_its_files_has_no_checksums_either() {
    let files: Vec<_> = (0..257)
        .map(|n| json!({"key": format!("{n}.ttl"), "size": 1, "checksum": "md5:00"}))
        .collect();
    let fake = Fake::default().on(
        "https://r.example/base/api/records?q=",
        json!({"hits": {"hits": [{"id": 1, "metadata": {"title": "t"}, "files": files}]}}),
    );
    let found = candidates(Adapter::Zenodo, ALL, &fake);
    assert_eq!(found[0]["omittedFiles"], 257);
    assert!(found[0].get("checksums").is_none());
}

#[test]
fn a_supplied_document_counts_each_file_once() {
    let preview = |files: &mut dyn Iterator<Item = usize>| {
        super::super::preview(super::super::Request {
            kind: Kind::Databus,
            document: databus_rows(files).to_string(),
        })
    };
    let found = preview(&mut (0..300).map(|n| n % 256)).unwrap();
    assert_eq!(found.candidates[0].distributions.len(), 256);
    assert!(preview(&mut (0..257)).is_err());
}

/// Refuses a page of several documents, as a server without the memory for them does.
struct Full(Fake);

impl Read for Full {
    fn read(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Document>>> {
        if urls.len() > 1 {
            return Err(err_code(
                StatusCode::SERVICE_UNAVAILABLE,
                "source-staging-busy",
                "busy",
            ));
        }
        self.0.read(urls)
    }
}

#[test]
fn a_page_that_does_not_fit_is_an_error_and_not_entries_without_files() {
    let list = json!([{"acronym": "A", "name": "First"}, {"acronym": "B", "name": "Second"}]);
    let fake = Fake::default().on("https://r.example/base/ontologies?display=", list);
    let refused = browse(&registry(Adapter::Ontoportal), ALL, &Full(fake));
    assert_eq!(refused.err().unwrap().1["code"], "source-staging-busy");
}
