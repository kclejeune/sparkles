//! The harvesters of live registries: which documents a page of a registry needs, and the
//! candidates in them.
//!
//! An adapter reads through [`Read`], which applies the outbound policy and the size
//! limit, and never follows an address of its own making. A registry that publishes one
//! document is filtered here. The others search and page on their side, and then every
//! hit stays in the answer, also one without a loadable file, so that a full page tells
//! the caller that another may follow.

use super::registry::{Adapter, Registry};
use super::{Candidate, Checksum, Kind, Preview, distribution, is_digest, rows, string};
use crate::http::ApiResult;
use crate::resources::{Distribution, invalid};
use crate::server_memory::transfer::Charged;
use serde_json::{Map, Value};
use sparkles::io::RdfSyntax;
use std::path::Path;
use url::form_urlencoded::byte_serialize;

/// The entries of a page when the request names no limit.
const PAGE: usize = 25;
/// The most entries of a page of a registry that is asked for each of them.
const MAX_PAGE: usize = 100;
const MAX_DESCRIPTION: usize = 600;
const RDF: [&str; 5] = ["ttl", "owl", "rdf", "nt", "n3"];
const RDF_TYPES: [&str; 5] = [
    "text/turtle",
    "application/rdf+xml",
    "application/n-triples",
    "text/n3",
    "text/rdf+n3",
];

/// A document of a registry, which counts toward the server's memory while it is held.
pub(in crate::resources) type Document = Charged<String>;

/// Reads documents of a registry, one answer for each URL. An error of the whole read,
/// such as documents that do not fit in memory together, leaves no answer.
pub(in crate::resources) trait Read {
    fn read(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Document>>>;
}

/// The part of a registry that a request asks for.
#[derive(Clone, Copy, Debug)]
pub(in crate::resources) struct Window<'a> {
    pub query: &'a str,
    pub offset: usize,
    pub limit: Option<usize>,
}

impl Window<'_> {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(PAGE).min(MAX_PAGE)
    }
}

/// The bundled vocabularies, which need no network.
const VOCABULARIES: &str = include_str!("../vocabularies.json");

/// The candidates of a registry in the window, in the registry's order.
pub(in crate::resources) fn browse(
    registry: &Registry,
    window: Window<'_>,
    read: &dyn Read,
) -> ApiResult<Preview> {
    let base = registry
        .endpoint
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches('/');
    let adapter = registry
        .kind
        .ok_or_else(|| invalid("the registry has no kind"))?;
    let mut candidates = match adapter {
        Adapter::Bundled => filtered(bundled()?, window),
        Adapter::OboFoundry => filtered(document(read, base, Kind::OboFoundry)?, window),
        Adapter::Bioregistry => {
            let mut all = document(read, base, Kind::Bioregistry)?;
            // most prefixes name a database, which has nothing to load
            all.retain(|c| !c.distributions.is_empty());
            filtered(all, window)
        }
        Adapter::Lov => lov(read, base, window)?,
        Adapter::Databus => databus(read, base, window)?,
        Adapter::Qleverfiles => filtered(qleverfiles(read, base)?, window),
        Adapter::Zenodo => zenodo(read, base, window)?,
        Adapter::Dataverse => dataverse(read, base, window)?,
        Adapter::Ols4 => ols4(read, base, window)?,
        Adapter::Ontoportal => ontoportal(read, base, window)?,
        Adapter::HuggingFace => hugging_face(read, base, window)?,
    };
    for c in &mut candidates {
        c.limit_files();
    }
    Ok(Preview {
        candidates,
        inputs: Vec::new(),
    })
}

fn filtered(candidates: Vec<Candidate>, window: Window<'_>) -> Vec<Candidate> {
    let mut preview = Preview {
        candidates,
        inputs: Vec::new(),
    };
    preview.filter(window.query, window.offset, window.limit);
    preview.candidates
}

fn one(read: &dyn Read, url: String) -> ApiResult<Charged<Value>> {
    let document = read
        .read(&[url])?
        .pop()
        .ok_or_else(|| invalid("the registry returned no document"))??;
    json(document)
}

/// The JSON of a document. It keeps the document's credit, and the text is dropped.
fn json(document: Document) -> ApiResult<Charged<Value>> {
    document.try_map(|text| parsed(&text))
}

fn parsed(text: &str) -> ApiResult<Value> {
    serde_json::from_str(text)
        .map_err(|e| invalid(format!("the registry's answer is not JSON: {e}")).into())
}

fn document(read: &dyn Read, url: &str, kind: Kind) -> ApiResult<Vec<Candidate>> {
    let value = one(read, url.to_owned())?;
    let mut all = super::json(kind, &value)?;
    all.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(all)
}

/// The answers for the entries of a page. One entry that cannot be read keeps its place
/// in the page without files, and a registry that answers none of them fails.
fn details(read: &dyn Read, urls: &[String]) -> ApiResult<Vec<Option<Document>>> {
    let mut first = None;
    let all: Vec<Option<Document>> = read
        .read(urls)?
        .into_iter()
        .map(|answer| {
            answer
                .inspect_err(|_| {
                    tracing::debug!(target: "sparkles::resources", "a registry entry could not be read");
                })
                .map_err(|e| first.get_or_insert(e))
                .ok()
        })
        .collect();
    match first {
        Some(e) if all.iter().all(Option::is_none) => Err(e),
        _ => Ok(all),
    }
}

/// Fetch the pages of `size` entries, at most `max`, that cover the window.
fn paged(
    window: Window<'_>,
    max: usize,
    mut page: impl FnMut(usize, usize) -> ApiResult<Vec<Candidate>>,
) -> ApiResult<Vec<Candidate>> {
    let limit = window.limit();
    if limit == 0 {
        return Ok(Vec::new());
    }
    let size = limit.min(max);
    let mut number = window.offset / size;
    let skip = window.offset % size;
    let mut out = Vec::new();
    while out.len() < skip + limit {
        let next = page(number, size)?;
        let last = next.len() < size;
        out.extend(next);
        if last {
            break;
        }
        number += 1;
    }
    crate::resources::search::page(&mut out, skip, Some(limit));
    Ok(out)
}

// ------------------------------------------------------------------- values ------

fn encoded(s: &str) -> String {
    byte_serialize(s.as_bytes()).collect()
}

/// A path segment or a relative path, whose `/` stays.
fn path(s: &str) -> String {
    s.split('/')
        .map(|part| encoded(part).replace('+', "%20"))
        .collect::<Vec<_>>()
        .join("/")
}

/// The words of a query that a search syntax cannot misread.
fn words(query: &str) -> Vec<String> {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The first text of a value that can be a string, a list or an object with a `value`.
fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Value::Array(all) => all.iter().find_map(text),
        Value::Object(m) => m.get("value").and_then(text),
        _ => None,
    }
}

/// The English text of a list of language-tagged values, or else its first.
fn english(v: &Value) -> Option<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .find(|t| t["lang"] == "en")
        .and_then(text)
        .or_else(|| text(v))
}

/// Plain text of at most [`MAX_DESCRIPTION`] characters. The markup of HTML is left out,
/// since a client shows the text as it is.
fn description(s: &str) -> Option<String> {
    let mut plain = String::new();
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => {
                tag = true;
                plain.push(' ');
            }
            '>' if tag => tag = false,
            _ if !tag => plain.push(c),
            _ => {}
        }
    }
    if tag {
        // a lone `<` is text
        plain = s.to_owned();
    }
    for (entity, c) in [
        ("&nbsp;", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&amp;", "&"),
    ] {
        plain = plain.replace(entity, c);
    }
    let mut out = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = out.char_indices().nth(MAX_DESCRIPTION) {
        out.truncate(end);
        out.push('…');
    }
    (!out.is_empty()).then_some(out)
}

/// Whether the loader reads a file of this name as one graph.
fn is_rdf(name: &str) -> bool {
    !name.ends_with(".xml")
        && RdfSyntax::from_path(Path::new(name))
            .is_some_and(|f| f.rdf().is_some() && !f.supports_datasets())
}

fn is_http(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// The name of the file that a URL serves.
fn file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').next().unwrap_or_default()
}

fn entry(id: String, title: Option<String>) -> Candidate {
    Candidate {
        metadata: Default::default(),
        title: title.unwrap_or_else(|| id.clone()),
        id,
        version: None,
        namespace: None,
        description: None,
        homepage: None,
        license: None,
        distributions: Vec::new(),
        omitted_files: None,
        checksums: Vec::new(),
    }
}

// --------------------------------------------------------------- the adapters ------

fn bundled() -> ApiResult<Vec<Candidate>> {
    let value = parsed(VOCABULARIES)?;
    rows(&value["vocabularies"], "the bundled vocabularies")?
        .iter()
        .map(|row| {
            let mut c = super::candidate(super::id(row, "id")?, row, []);
            c.description = string(row, "description");
            c.homepage = string(row, "homepage");
            c.distributions =
                serde_json::from_value::<Vec<Distribution>>(row["distributions"].clone())
                    .map_err(|e| invalid(e.to_string()))?;
            Ok(c)
        })
        .collect()
}

/// The list names every vocabulary, and the newest version with a file comes from the
/// details of each one on the page.
fn lov(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    let list = one(read, format!("{base}/vocabulary/list"))?;
    let mut all: Vec<Candidate> = rows(&list, "the LOV vocabulary list")?
        .iter()
        .filter_map(|row| {
            let mut c = entry(string(row, "prefix")?, english(&row["titles"]));
            c.namespace = string(row, "nsp");
            c.homepage = string(row, "uri");
            Some(c)
        })
        .collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    let limit = Some(window.limit());
    let mut page = filtered(all, Window { limit, ..window });
    let urls: Vec<_> = page
        .iter()
        .map(|c| format!("{base}/vocabulary/info?vocab={}", encoded(&c.id)))
        .collect();
    for (c, answer) in page.iter_mut().zip(details(read, &urls)?) {
        let Some(info) = answer.and_then(|d| json(d).ok()) else {
            continue;
        };
        c.description = english(&info["descriptions"])
            .as_deref()
            .and_then(description);
        c.homepage = string(&info, "homepage").or(c.homepage.take());
        let newest = info["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| string(v, "fileURL").is_some())
            .max_by_key(|v| string(v, "issued"));
        if let Some(version) = newest {
            c.version = string(version, "name")
                .or_else(|| string(version, "issued").map(|s| s.chars().take(10).collect()));
            c.distributions
                .extend(string(version, "fileURL").map(distribution));
        }
    }
    Ok(page)
}

/// A page of versions with their RDF files. The Databus records the digest and the size
/// of each file, so its candidates are pinned.
fn databus(read: &dyn Read, endpoint: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    let extensions = RDF.map(|e| format!("\"{e}\"")).join(",");
    let matches: String = words(window.query)
        .iter()
        .map(|w| {
            format!(
                "FILTER(CONTAINS(LCASE(CONCAT(STR(?version),\" \",STR(?name))),\"{}\")) ",
                w.to_lowercase()
            )
        })
        .collect();
    let (limit, offset) = (window.limit(), window.offset);
    let query = format!(
        "PREFIX dcat: <http://www.w3.org/ns/dcat#> \
         PREFIX dct: <http://purl.org/dc/terms/> \
         PREFIX databus: <https://dataid.dbpedia.org/databus#> \
         SELECT ?version ?title ?license ?file ?sha256 ?bytes WHERE {{ \
         {{ SELECT ?version (SAMPLE(?name) AS ?title) WHERE {{ \
         ?version dct:title ?name ; dcat:distribution/databus:formatExtension ?extension . \
         FILTER(STR(?extension) IN ({extensions})) {matches}}} \
         GROUP BY ?version ORDER BY ?version LIMIT {limit} OFFSET {offset} }} \
         ?version dcat:distribution ?part . \
         ?part databus:file ?file ; databus:formatExtension ?format . \
         FILTER(STR(?format) IN ({extensions})) \
         OPTIONAL {{ ?part databus:sha256sum ?sha256 }} \
         OPTIONAL {{ ?part dcat:byteSize ?bytes }} \
         OPTIONAL {{ ?version dct:license ?license }} }} ORDER BY ?version ?file"
    );
    let answer = one(read, format!("{endpoint}?query={}", encoded(&query)))?;
    let bindings = rows(&answer["results"]["bindings"], "a Databus SPARQL answer")?;
    let mut out: Vec<Candidate> = Vec::new();
    for row in bindings {
        let Some(version) = text(&row["version"]) else {
            continue;
        };
        if out.last().is_none_or(|c| c.id != version) {
            // .../GROUP/ARTIFACT/VERSION
            let mut parts = version.rsplit('/');
            let name = parts.next().unwrap_or_default().to_owned();
            let artifact = parts.next().unwrap_or_default().to_owned();
            let title = text(&row["title"]).filter(|t| *t != name);
            let mut c = entry(
                version.clone(),
                Some(title.map_or_else(|| artifact.clone(), |t| format!("{artifact}: {t}"))),
            );
            c.version = Some(name);
            c.homepage = Some(version).filter(|v| is_http(v));
            c.license = text(&row["license"]);
            out.push(c);
        }
        if let (Some(c), Some(url)) = (out.last_mut(), text(&row["file"])) {
            c.distributions.push(Distribution {
                sha256: text(&row["sha256"])
                    .filter(|d| is_digest(d))
                    .map(|d| d.to_ascii_lowercase()),
                byte_size: text(&row["bytes"]).and_then(|s| s.parse().ok()),
                ..distribution(url)
            });
        }
    }
    Ok(out)
}

/// The Qleverfiles of a repository directory. Only the addresses written in `[data]`
/// are read: no command runs, and a file that a command computes or converts is absent.
fn qleverfiles(read: &dyn Read, base: &str) -> ApiResult<Vec<Candidate>> {
    let list = one(read, base.to_owned())?;
    let files: Vec<(String, String)> = rows(&list, "a repository directory listing")?
        .iter()
        .filter(|row| row["type"] == "file")
        .filter_map(|row| {
            let name = string(row, "name")?.strip_prefix("Qleverfile.")?.to_owned();
            Some((name, string(row, "download_url")?))
        })
        .take(MAX_PAGE)
        .collect();
    let urls: Vec<_> = files.iter().map(|(_, url)| url.clone()).collect();
    let texts = details(read, &urls)?;
    Ok(files
        .into_iter()
        .zip(texts)
        .map(|((name, url), text)| {
            let mut c = entry(name.clone(), None);
            c.homepage = Some(url);
            let settings = text.as_ref().map(|t| data_settings(t)).unwrap_or_default();
            c.description = settings
                .get("DESCRIPTION")
                .and_then(Value::as_str)
                .map(|s| expand(s, &settings))
                .and_then(|s| description(s.trim_matches('"')));
            c.metadata = c.description.clone().unwrap_or_default().into();
            c.distributions = addresses(&settings).into_iter().map(distribution).collect();
            c
        })
        .collect())
}

/// The settings of a Qleverfile's `[data]` section, with continued lines joined.
fn data_settings(document: &str) -> Map<String, Value> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut data = false;
    for line in document.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(['#', ';']) {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            data = trimmed == "[data]";
        } else if !data {
        } else if line.starts_with(char::is_whitespace) {
            if let Some((_, value)) = out.last_mut() {
                value.push(' ');
                value.push_str(trimmed);
            }
        } else if let Some((key, value)) = trimmed.split_once('=') {
            out.push((key.trim().to_owned(), value.trim().to_owned()));
        }
    }
    out.into_iter().map(|(k, v)| (k, v.into())).collect()
}

/// `value` with each `${NAME}` and `${data:NAME}` of a literal setting replaced. One that
/// a command computes stays as it is.
fn expand(value: &str, settings: &Map<String, Value>) -> String {
    let mut value = value.to_owned();
    for _ in 0..4 {
        let mut out = String::new();
        let mut rest = value.as_str();
        let mut changed = false;
        while let Some(start) = rest.find("${") {
            let Some(end) = rest[start..].find('}').map(|n| start + n) else {
                break;
            };
            let name = rest[start + 2..end].trim_start_matches("data:");
            let known = settings
                .get(name)
                .and_then(Value::as_str)
                .filter(|v| !v.contains("$$") && v.len() <= 2048);
            out.push_str(&rest[..start]);
            out.push_str(known.unwrap_or(&rest[start..=end]));
            changed |= known.is_some();
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        value = out;
        if !changed || value.len() > 64 << 10 {
            break;
        }
    }
    value
}

/// The complete HTTP addresses of RDF files in the settings.
fn addresses(settings: &Map<String, Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in settings.values().filter_map(Value::as_str) {
        for word in
            expand(value, settings).split(|c: char| c.is_whitespace() || "\"'();|&<>,`".contains(c))
        {
            if is_http(word)
                && !word.contains(['$', '{', '}', '*', '[', ']', '\\', '%'])
                && is_rdf(file_name(word))
                && !out.iter().any(|u| u == word)
            {
                out.push(word.to_owned());
            }
        }
    }
    out
}

/// Zenodo serves at most 25 records a page to an anonymous client.
fn zenodo(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    let types = format!("files.types:({})", RDF.join(" OR "));
    let query = match words(window.query).join(" AND ") {
        words if words.is_empty() => types,
        words => format!("({words}) AND {types}"),
    };
    paged(window, 25, |page, size| {
        let answer = one(
            read,
            format!(
                "{base}/api/records?q={}&size={size}&page={}",
                encoded(&query),
                page + 1
            ),
        )?;
        Ok(rows(&answer["hits"]["hits"], "a Zenodo search answer")?
            .iter()
            .map(|row| zenodo_record(base, row))
            .collect())
    })
}

fn zenodo_record(base: &str, row: &Value) -> Candidate {
    let id = row["id"]
        .as_u64()
        .map(|n| n.to_string())
        .or_else(|| string(row, "recid"))
        .unwrap_or_default();
    let meta = &row["metadata"];
    let mut c = entry(
        format!("zenodo-{id}"),
        string(meta, "title").or_else(|| string(row, "title")),
    );
    c.version = string(meta, "version").or_else(|| string(meta, "publication_date"));
    c.description = string(meta, "description").as_deref().and_then(description);
    c.homepage = string(&row["links"], "self_html").or_else(|| string(row, "doi_url"));
    c.license = string(&meta["license"], "id");
    for file in row["files"].as_array().into_iter().flatten() {
        let Some(name) = string(file, "key").filter(|n| is_rdf(n)) else {
            continue;
        };
        // the address of the page, whose path ends in the file's name
        let url = format!("{base}/records/{id}/files/{}", path(&name));
        // ALGORITHM:HEX
        let (algorithm, value) = string(file, "checksum")
            .and_then(|sum| {
                let (a, v) = sum.split_once(':')?;
                Some((a.to_owned(), v.to_owned()))
            })
            .unzip();
        let size = file["size"].as_u64();
        c.push_file(url, None, size, algorithm, value);
    }
    c
}

/// One candidate for each RDF file, with the checksum that the installation is set to
/// record. Only a SHA-256 checksum is a pin.
fn dataverse(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    let query = match words(window.query).join(" ") {
        words if words.is_empty() => "*".to_owned(),
        words => words,
    };
    let types = RDF_TYPES.map(|t| format!("\"{t}\"")).join(" OR ");
    paged(window, 100, |page, size| {
        let answer = one(
            read,
            format!(
                "{base}/api/search?q={}&type=file&fq={}&per_page={size}&start={}",
                encoded(&query),
                encoded(&format!("fileContentType:({types})")),
                page * size
            ),
        )?;
        Ok(rows(&answer["data"]["items"], "a Dataverse search answer")?
            .iter()
            .map(dataverse_file)
            .collect())
    })
}

fn dataverse_file(row: &Value) -> Candidate {
    let name = string(row, "name").unwrap_or_default();
    let dataset = string(row, "dataset_persistent_id");
    let file = text(&row["file_id"]).or_else(|| row["file_id"].as_u64().map(|n| n.to_string()));
    let id = match (&dataset, &file) {
        (Some(d), Some(f)) => format!("{d}/{f}"),
        (Some(d), None) => format!("{d}/{name}"),
        _ => name.clone(),
    };
    let title = match string(row, "dataset_name") {
        Some(set) => format!("{set} ({name})"),
        None => name,
    };
    let mut c = entry(id, Some(title));
    c.version = string(row, "published_at").map(|s| s.chars().take(10).collect());
    c.description = string(row, "description")
        .or_else(|| string(row, "dataset_citation"))
        .as_deref()
        .and_then(description);
    c.homepage = dataset
        .as_deref()
        .and_then(|d| d.strip_prefix("doi:"))
        .map(|doi| format!("https://doi.org/{doi}"));
    if let Some(url) = string(row, "url").filter(|_| row["restricted"] != true) {
        let sum = &row["checksum"];
        c.push_file(
            url,
            string(row, "file_content_type"),
            row["size_in_bytes"].as_u64(),
            string(sum, "type"),
            string(sum, "value"),
        );
    }
    c
}

fn ols4(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    paged(window, 100, |page, size| {
        let search = match window.query.trim() {
            "" => String::new(),
            q => format!("&search={}", encoded(q)),
        };
        let answer = one(
            read,
            format!("{base}/api/v2/ontologies?size={size}&page={page}{search}"),
        )?;
        Ok(rows(&answer["elements"], "an OLS4 ontology list")?
            .iter()
            .map(ols4_ontology)
            .collect())
    })
}

fn ols4_ontology(row: &Value) -> Candidate {
    const OWL: &str = "http://www.w3.org/2002/07/owl#";
    let id = string(row, "ontologyId").unwrap_or_default();
    let mut c = entry(id, text(&row["title"]));
    let iri = row.get(format!("{OWL}versionIRI")).and_then(text);
    // .../releases/2026-11-05/uberon.owl
    let dated = iri.as_deref().and_then(|iri| {
        iri.split('/')
            .find(|p| p.len() == 10 && p.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
    });
    let is_dated = dated.is_some();
    c.version = dated
        .map(str::to_owned)
        .or_else(|| row.get(format!("{OWL}versionInfo")).and_then(text));
    c.description = text(&row["description"]).as_deref().and_then(description);
    c.homepage = text(&row["homepage"]).filter(|h| is_http(h));
    c.license = text(&row["license"]).or_else(|| text(&row["license"]["url"]));
    // the released file of an OBO ontology does not change, and its PURL moves on
    let release = iri.filter(|i| {
        i.starts_with("http://purl.obolibrary.org/obo/") && is_dated && is_rdf(file_name(i))
    });
    c.distributions.extend(
        release
            .or_else(|| text(&row["ontologyPurl"]).filter(|u| is_http(u)))
            .map(distribution),
    );
    c
}

/// The list names every ontology, and each one on the page is asked for its latest
/// submission. A file that the portal keeps itself needs the portal's key to download, so
/// only the public address of a submission is a distribution.
fn ontoportal(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    let list = one(read, format!("{base}/ontologies?display=acronym,name"))?;
    let mut all: Vec<Candidate> = rows(&list, "an OntoPortal ontology list")?
        .iter()
        .filter_map(|row| Some(entry(string(row, "acronym")?, string(row, "name"))))
        .collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    let limit = Some(window.limit());
    let mut page = filtered(all, Window { limit, ..window });
    let urls: Vec<_> = page
        .iter()
        .map(|c| {
            format!(
                "{base}/ontologies/{}/latest_submission?display=version,released,description,homepage,pullLocation",
                path(&c.id)
            )
        })
        .collect();
    for (c, answer) in page.iter_mut().zip(details(read, &urls)?) {
        let Some(latest) = answer.and_then(|d| json(d).ok()) else {
            continue;
        };
        c.version = text(&latest["version"])
            .or_else(|| string(&latest, "released").map(|s| s.chars().take(10).collect()));
        c.description = text(&latest["description"])
            .as_deref()
            .and_then(description);
        c.homepage = text(&latest["homepage"]).filter(|h| is_http(h));
        c.distributions.extend(
            text(&latest["pullLocation"])
                .filter(|u| is_http(u))
                .map(distribution),
        );
    }
    Ok(page)
}

/// The data sets with one of the tags of RDF data. The Hub pages by an opaque cursor, so
/// a page reads the list from its start and then the files of each hit.
fn hugging_face(read: &dyn Read, base: &str, window: Window<'_>) -> ApiResult<Vec<Candidate>> {
    const DEEPEST: usize = 1000;
    let wanted = window.offset.saturating_add(window.limit());
    if wanted > DEEPEST {
        return Err(invalid("narrow the search to see more data sets").into());
    }
    let search = match window.query.trim() {
        "" => String::new(),
        q => format!("&search={}", encoded(q)),
    };
    let lists: Vec<_> = ["rdf", "knowledge-graph"]
        .map(|tag| {
            format!("{base}/api/datasets?filter={tag}&sort=downloads&limit={wanted}{search}")
        })
        .into();
    let mut hits: Vec<(u64, Candidate)> = Vec::new();
    for list in read.read(&lists)? {
        for row in rows(&*json(list?)?, "a Hugging Face data set list")? {
            let Some(id) = string(row, "id") else {
                continue;
            };
            if hits.iter().all(|(_, c)| c.id != id) {
                let downloads = row["downloads"].as_u64().unwrap_or(0);
                let mut c = entry(id.clone(), None);
                c.description = string(row, "description").as_deref().and_then(description);
                c.homepage = Some(format!("{base}/datasets/{}", path(&id)));
                hits.push((downloads, c));
            }
        }
    }
    hits.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.id.cmp(&y.id)));
    let mut page: Vec<_> = hits.into_iter().map(|(_, c)| c).collect();
    crate::resources::search::page(&mut page, window.offset, Some(window.limit()));
    let urls: Vec<_> = page
        .iter()
        .map(|c| format!("{base}/api/datasets/{}?blobs=true", path(&c.id)))
        .collect();
    for (c, answer) in page.iter_mut().zip(details(read, &urls)?) {
        let Some(info) = answer.and_then(|d| json(d).ok()) else {
            continue;
        };
        let Some(revision) = string(&info, "sha") else {
            continue;
        };
        c.version = Some(revision.chars().take(12).collect());
        c.license = text(&info["cardData"]["license"]);
        for file in info["siblings"].as_array().into_iter().flatten() {
            let Some(name) = string(file, "rfilename").filter(|n| is_rdf(n)) else {
                continue;
            };
            // the address names the commit, so the file does not change
            let url = format!(
                "{base}/datasets/{}/resolve/{revision}/{}",
                path(&c.id),
                path(&name)
            );
            let lfs = &file["lfs"];
            let size = lfs["size"].as_u64().or_else(|| file["size"].as_u64());
            let digest = string(lfs, "sha256");
            c.push_file(url, None, size, Some("sha256".into()), digest);
        }
    }
    Ok(page)
}

impl Candidate {
    /// Add a file with the checksum that its registry records. A SHA-256 digest pins the
    /// file, and any other one is only shown.
    fn push_file(
        &mut self,
        url: String,
        media_type: Option<String>,
        byte_size: Option<u64>,
        algorithm: Option<String>,
        value: Option<String>,
    ) {
        let mut file = Distribution {
            media_type,
            byte_size,
            ..distribution(url)
        };
        if let (Some(algorithm), Some(value)) = (algorithm, value) {
            let algorithm = algorithm.to_ascii_lowercase().replace('-', "");
            if algorithm == "sha256" && is_digest(&value) {
                file.sha256 = Some(value.to_ascii_lowercase());
            } else if value.len() <= 128 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
                self.checksums.push(Checksum {
                    url: file.url.clone(),
                    algorithm,
                    value: value.to_ascii_lowercase(),
                });
            }
        }
        self.distributions.push(file);
    }
}

#[cfg(test)]
#[path = "adapters_tests.rs"]
mod tests;
