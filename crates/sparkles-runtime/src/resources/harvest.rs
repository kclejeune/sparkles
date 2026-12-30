//! Deterministic previews of public catalog metadata and Qleverfile input rules.
//! A preview never registers a source or evaluates a command.

use super::{Distribution, Result, invalid};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// A named registry provides metadata for a harvest. Declaration itself
/// performs no network I/O and installs no catalog entries.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Registry {
    OboFoundry { endpoint: String },
}

impl Registry {
    pub(super) fn validate(&self) -> anyhow::Result<()> {
        let Self::OboFoundry { endpoint } = self;
        use super::load::Location;
        anyhow::ensure!(
            matches!(Location::parse(endpoint), Ok(Location::Http)) && !endpoint.contains('?'),
            "invalid OBO Foundry registry endpoint"
        );
        Ok(())
    }

    pub fn preview(&self, document: String) -> Result<Preview> {
        let kind = match self {
            Self::OboFoundry { .. } => Kind::OboFoundry,
        };
        preview(Request { kind, document })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub kind: Kind,
    pub document: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    OboFoundry,
    Bioregistry,
    Lov,
    Ckan,
    Databus,
    Dcat,
    Qleverfile,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub candidates: Vec<Candidate>,
    pub inputs: Vec<QleverInput>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    #[serde(skip)]
    metadata: std::sync::Arc<str>,
    pub(super) id: String,
    title: String,
    pub(super) version: Option<String>,
    namespace: Option<String>,
    pub(super) distributions: Vec<Distribution>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QleverInput {
    files: Vec<String>,
    rdf_format: String,
    graph: Option<String>,
}

impl Preview {
    /// Filter candidates after validation and sorting. Qleverfile rules are
    /// inputs, not registry entries, and remain intact.
    pub fn filter(&mut self, query: &str, offset: usize, limit: Option<usize>) {
        self.candidates.retain(|c| {
            super::search::matches(
                query,
                [c.id.as_str(), &c.title, &c.metadata]
                    .into_iter()
                    .chain(c.namespace.as_deref())
                    .chain(c.version.as_deref())
                    .chain(c.distributions.iter().map(|d| d.url.as_str())),
            )
        });
        super::search::page(&mut self.candidates, offset, limit);
    }
}

fn string(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn distribution(url: String) -> Distribution {
    Distribution {
        url,
        media_type: None,
        byte_size: None,
        sha256: None,
    }
}

fn metadata(row: &Value) -> std::sync::Arc<str> {
    [
        "description",
        "tags",
        "keywords",
        "license",
        "license_id",
        "source",
        "registry",
        "domain",
    ]
    .iter()
    .filter_map(|key| row.get(key))
    .map(Value::to_string)
    .collect::<Vec<_>>()
    .join(" ")
    .into()
}

fn candidate(id: String, row: &Value, urls: impl IntoIterator<Item = String>) -> Candidate {
    make_candidate(id, row, urls, metadata(row))
}

fn make_candidate(
    id: String,
    row: &Value,
    urls: impl IntoIterator<Item = String>,
    metadata: std::sync::Arc<str>,
) -> Candidate {
    Candidate {
        metadata,
        title: string(row, "title")
            .or_else(|| string(row, "name"))
            .unwrap_or_else(|| id.clone()),
        version: string(row, "version"),
        namespace: string(row, "namespace").or_else(|| {
            let template = string(row, "uri_format")?;
            template.strip_suffix("$1").map(str::to_owned)
        }),
        id,
        distributions: urls.into_iter().map(distribution).collect(),
    }
}

fn rows<'a>(value: &'a Value, description: &str) -> Result<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(format!("expected {description}")))
}

fn id(row: &Value, key: &str) -> Result<String> {
    string(row, key).ok_or_else(|| invalid(format!("harvested entry has no {key}")))
}

fn json(kind: Kind, value: &Value) -> Result<Vec<Candidate>> {
    match kind {
        Kind::OboFoundry => rows(&value["ontologies"], "an OBO ontologies array")?
            .iter()
            .filter(|row| row["is_obsolete"] != true)
            .map(|row| Ok(candidate(id(row, "id")?, row, string(row, "ontology_purl"))))
            .collect(),
        Kind::Bioregistry => {
            let map = value
                .as_object()
                .ok_or_else(|| invalid("expected the Bioregistry prefix map"))?;
            Ok(map
                .iter()
                .map(|(prefix, row)| {
                    candidate(
                        prefix.clone(),
                        row,
                        string(row, "download_owl").or_else(|| string(row, "download_rdf")),
                    )
                })
                .collect())
        }
        Kind::Lov => {
            let id = id(value, "prefix")?;
            // All versions share the vocabulary metadata.
            let metadata = metadata(value);
            rows(&value["versions"], "a LOV versions array")?
                .iter()
                .map(|row| {
                    let mut entry =
                        make_candidate(id.clone(), value, string(row, "fileURL"), metadata.clone());
                    entry.version = string(row, "name").or_else(|| string(row, "issued"));
                    Ok(entry)
                })
                .collect()
        }
        Kind::Ckan => {
            if value["success"] != true {
                return Err(invalid("expected a successful CKAN package_show response"));
            }
            let row = &value["result"];
            let mut entry = candidate(id(row, "name")?, row, []);
            for resource in rows(&row["resources"], "a CKAN resources array")? {
                let mut file = distribution(id(resource, "url")?);
                file.media_type = string(resource, "mimetype");
                file.byte_size = resource["size"].as_u64();
                file.sha256 = string(resource, "hash").filter(|hash| is_digest(hash));
                entry.distributions.push(file);
            }
            Ok(vec![entry])
        }
        Kind::Databus => {
            let mut versions = BTreeMap::new();
            for row in rows(
                &value["results"]["bindings"],
                "a Databus SPARQL SELECT result",
            )? {
                let version = id(&row["version"], "value")?;
                let mut file = distribution(id(&row["file"], "value")?);
                file.sha256 = string(&row["sha256"], "value").filter(|hash| is_digest(hash));
                file.byte_size = string(&row["bytes"], "value").and_then(|s| s.parse().ok());
                versions.entry(version).or_insert_with(Vec::new).push(file);
            }
            Ok(versions
                .into_iter()
                .map(|(version, distributions)| Candidate {
                    metadata: Default::default(),
                    id: version.clone(),
                    title: version.clone(),
                    version: Some(version),
                    namespace: None,
                    distributions,
                })
                .collect())
        }
        Kind::Dcat | Kind::Qleverfile => unreachable!("non-JSON harvester"),
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn dcat(document: &str) -> Result<Vec<Candidate>> {
    use oxrdf::{NamedOrBlankNode, Term};
    use oxrdfio::{RdfFormat, RdfParser};
    const DCAT: &str = "http://www.w3.org/ns/dcat#";
    let mut datasets = HashMap::<NamedOrBlankNode, Vec<NamedOrBlankNode>>::new();
    let mut distributions = HashMap::<NamedOrBlankNode, Vec<Distribution>>::new();
    let mut titles = HashMap::<_, String>::new();
    let mut metadata = HashMap::<_, String>::new();
    let mut versions = HashMap::<NamedOrBlankNode, String>::new();
    for quad in RdfParser::from_format(RdfFormat::Turtle).for_slice(document.as_bytes()) {
        let quad = quad.map_err(|e| invalid(format!("invalid DCAT Turtle: {e}")))?;
        let subject = quad.subject;
        match quad.predicate.as_str().strip_prefix(DCAT) {
            Some("distribution") => {
                if let Ok(term) = NamedOrBlankNode::try_from(quad.object) {
                    datasets.entry(subject).or_default().push(term);
                }
            }
            Some("downloadURL") => {
                if let Term::NamedNode(url) = quad.object {
                    distributions
                        .entry(subject)
                        .or_default()
                        .push(distribution(url.into_string()));
                }
            }
            Some("version") => {
                if let Term::Literal(version) = quad.object {
                    versions.insert(subject, version.value().to_owned());
                }
            }
            _ if matches!(
                quad.predicate.as_str(),
                "http://www.w3.org/ns/dcat#keyword"
                    | "http://www.w3.org/ns/dcat#theme"
                    | "http://purl.org/dc/terms/description"
                    | "http://purl.org/dc/terms/license"
                    | "http://purl.org/dc/terms/source"
            ) =>
            {
                let text = metadata.entry(subject).or_default();
                text.push(' ');
                text.push_str(&quad.object.to_string());
            }
            _ if quad.predicate.as_str() == "http://purl.org/dc/terms/title" => {
                if let Term::Literal(title) = quad.object {
                    let value = title.value().to_owned();
                    let current = titles.entry(subject).or_insert_with(|| value.clone());
                    if value < *current {
                        *current = value;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(datasets
        .into_iter()
        .filter_map(|(dataset, links)| {
            let NamedOrBlankNode::NamedNode(ref name) = dataset else {
                return None;
            };
            let id = name.as_str().to_owned();
            let files = links
                .iter()
                .filter_map(|link| distributions.get(link))
                .flatten()
                .cloned()
                .collect();
            Some(Candidate {
                metadata: metadata.remove(&dataset).unwrap_or_default().into(),
                title: titles.remove(&dataset).unwrap_or_else(|| id.clone()),
                version: versions.remove(&dataset),
                id,
                namespace: None,
                distributions: files,
            })
        })
        .collect())
}

fn qleverfile(document: &str) -> Result<Vec<QleverInput>> {
    let mut index = false;
    let mut continuation = None;
    let mut settings: BTreeMap<&str, String> = BTreeMap::new();
    for raw in document.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            index = line == "[index]";
            continuation = None;
        } else if index {
            if raw.starts_with(char::is_whitespace)
                && let Some(key) = continuation
            {
                let value = settings.get_mut(key).expect("continuation has a setting");
                value.push(' ');
                value.push_str(line);
                continue;
            }
            continuation = None;
            if let Some((key, value)) = line.split_once('=') {
                let key = key.trim();
                if matches!(key, "INPUT_FILES" | "MULTI_INPUT_JSON") {
                    if settings.insert(key, value.trim().to_owned()).is_some() {
                        return Err(invalid(format!("duplicate Qleverfile setting {key}")));
                    }
                    continuation = Some(key);
                }
            }
        }
    }
    if let Some(inputs) = settings.get("MULTI_INPUT_JSON") {
        let value: Value = serde_json::from_str(&format!("[{inputs}]"))
            .map_err(|e| invalid(format!("invalid Qleverfile MULTI_INPUT_JSON: {e}")))?;
        return rows(&value, "Qleverfile input objects")?
            .iter()
            .map(|row| {
                let patterns = id(row, "for-each")?;
                let format = id(row, "format")?;
                if patterns.trim().is_empty() || format.trim().is_empty() {
                    return Err(invalid(
                        "Qleverfile input needs file patterns and an RDF format",
                    ));
                }
                let graph = string(row, "graph").filter(|s| s != "-");
                if let Some(g) = &graph {
                    super::iri("graph", g)?;
                }
                Ok(QleverInput {
                    files: patterns.split_whitespace().map(str::to_owned).collect(),
                    rdf_format: format,
                    graph,
                })
            })
            .collect();
    }
    let files = settings.get("INPUT_FILES").ok_or_else(|| {
        invalid("the Qleverfile needs INPUT_FILES or MULTI_INPUT_JSON in [index]")
    })?;
    if files.trim().is_empty() {
        return Err(invalid("Qleverfile INPUT_FILES needs at least one pattern"));
    }
    Ok(vec![QleverInput {
        files: files.split_whitespace().map(str::to_owned).collect(),
        rdf_format: String::new(),
        graph: None,
    }])
}

pub fn preview(request: Request) -> Result<Preview> {
    if request.document.len() > super::MAX_FILE_BYTES {
        return Err(super::Error::Limit(
            "the harvest document exceeds 16 MiB".into(),
        ));
    }
    let mut inputs = Vec::new();
    let mut candidates = match request.kind {
        Kind::Qleverfile => {
            inputs = qleverfile(&request.document)?;
            Vec::new()
        }
        Kind::Dcat => dcat(&request.document)?,
        kind => {
            let value =
                serde_json::from_str(&request.document).map_err(|e| invalid(e.to_string()))?;
            json(kind, &value)?
        }
    };
    if candidates.len() > super::MAX_RESOURCES || inputs.len() > super::MAX_LIST {
        return Err(super::Error::Limit(
            "too many entries in the harvest".into(),
        ));
    }
    candidates.sort_by(|a, b| (&a.id, &a.version).cmp(&(&b.id, &b.version)));
    for item in &mut candidates {
        super::list("distributions", &item.distributions)?;
        item.distributions.sort_by(|a, b| {
            (&a.url, &a.media_type, a.byte_size, &a.sha256).cmp(&(
                &b.url,
                &b.media_type,
                b.byte_size,
                &b.sha256,
            ))
        });
        item.distributions.dedup();
    }
    Ok(Preview { candidates, inputs })
}

#[test]
fn configured_obo_registry_uses_the_foundry_harvester() {
    use super::Resources;
    use serde_json::json;
    let config = |endpoint: &str| {
        Resources::configured(json!({
            "format":1, "registries":{"obo":{"kind":"obo-foundry","endpoint":endpoint}}
        }))
    };
    let catalog = config("https://obofoundry.org/registry/ontologies.jsonld").unwrap();
    let preview = catalog.registries["obo"]
        .preview(
            json!({"ontologies":[{"id":"go","ontology_purl":"https://example.org/go.owl"}]})
                .to_string(),
        )
        .unwrap();
    assert_eq!(preview.candidates[0].id, "go");
    assert!(
        serde_json::to_value(catalog.as_ref())
            .unwrap()
            .get("registries")
            .is_none()
    );
    for url in ["file:///etc/registry", "https://user:pass@example.org/"] {
        assert!(config(url).is_err());
    }
}

#[test]
fn builtin_obo_foundry_endpoint_parses_jsonld_registry() {
    use serde_json::json;
    assert_eq!(
        super::manager::OBO_FOUNDRY_ENDPOINT,
        "https://obofoundry.org/registry/ontologies.jsonld"
    );
    Registry::OboFoundry {
        endpoint: super::manager::OBO_FOUNDRY_ENDPOINT.to_owned(),
    }
    .validate()
    .unwrap();
    let document = json!({
        "@context": "https://obofoundry.org/registry/obo_context.jsonld",
        "ontologies": [
            {
                "id": "go",
                "title": "Gene Ontology",
                "description": "An ontology for describing the function of genes and gene products.",
                "activity_status": "active",
                "homepage": "http://geneontology.org/",
                "ontology_purl": "http://purl.obolibrary.org/obo/go.owl",
                "license": {
                    "url": "http://creativecommons.org/licenses/by/4.0/",
                    "label": "CC BY 4.0"
                },
                "products": [
                    {
                        "id": "go.owl",
                        "ontology_purl": "http://purl.obolibrary.org/obo/go.owl"
                    }
                ]
            },
            {
                "id": "obsolete-example",
                "title": "Obsolete Ontology",
                "activity_status": "inactive",
                "is_obsolete": true,
                "ontology_purl": "http://purl.obolibrary.org/obo/obsolete-example.owl"
            }
        ]
    })
    .to_string();
    let result = preview(Request {
        kind: Kind::OboFoundry,
        document,
    })
    .unwrap();
    assert_eq!(result.candidates.len(), 1);
    let go = &result.candidates[0];
    assert_eq!(go.id, "go");
    assert_eq!(go.title, "Gene Ontology");
    assert_eq!(go.distributions.len(), 1);
    assert_eq!(
        go.distributions[0].url,
        "http://purl.obolibrary.org/obo/go.owl"
    );
    assert!(result.inputs.is_empty());
}
