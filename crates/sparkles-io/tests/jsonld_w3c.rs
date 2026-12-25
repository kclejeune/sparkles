//! The W3C JSON-LD 1.1 suites: expansion, compaction, flattening and the conversions from
//! and to RDF of `w3c/json-ld-api`, and framing of `w3c/json-ld-framing`.
//!
//! `SPARKLES_JSONLD_SUITES` names a directory that holds the two checkouts as
//! `json-ld-api` and `json-ld-framing`. Without it the tests read
//! `.artifacts/test-suites/w3c`, where `scripts/fetch-test-suites.sh` puts them, and they
//! are skipped when neither exists. `SPARKLES_JSONLD_FILTER=substr` restricts the run to
//! ids such as `compact/t0001` that contain `substr`, and `SPARKLES_JSONLD_VERBOSE=1`
//! also prints the skipped tests and the known failures.
//!
//! Every manifest is one test. The harness opens no connection: a loader maps the suites'
//! own IRIs to files, and refuses the rest. What it leaves out:
//!
//! * the tests of the JSON-LD 1.0 processing mode and of the 1.0 specification, which the
//!   crate does not implement. Framing tests that ask for the 1.0 mode do run, with the
//!   two defaults that differ there, unless they use the `@last` embed flag of 1.0;
//! * `remote-doc-manifest`, which tests HTTP content negotiation, `Link` headers and
//!   redirects of a document loader that Sparkles does not have;
//! * `html-manifest`, which tests JSON-LD in the script elements of HTML pages.
//!
//! Results compare as the suites define it. The order of map entries and of arrays
//! matters only for `@list`, blank nodes match up to their labels, and the datasets of
//! `toRdf` match by RDFC-1.0 canonicalization. A failure that
//! `tests/jsonld-known-failures.txt` lists with its reason does not fail the run.

use oxrdf::dataset::{CanonicalizationAlgorithm, CanonicalizationHashAlgorithm};
use oxrdf::{Dataset, Quad};
use oxrdfio::{RdfFormat, RdfParser};
use serde_json::Value;
use sparkles_io::jsonld::{
    self, ContextLoader, JsonLdError, LoadError, Options, RdfDirection, RemoteDocument,
};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const API: &str = "https://w3c.github.io/json-ld-api/tests/";
const FRAMING: &str = "https://w3c.github.io/json-ld-framing/tests/";

fn suites_dir() -> PathBuf {
    std::env::var_os("SPARKLES_JSONLD_SUITES").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.artifacts/test-suites/w3c"),
        PathBuf::from,
    )
}

/// The file of an IRI of the suites.
fn file_of(iri: &str) -> Option<PathBuf> {
    let (suite, path) = match (iri.strip_prefix(API), iri.strip_prefix(FRAMING)) {
        (Some(path), _) => ("json-ld-api", path),
        (_, Some(path)) => ("json-ld-framing", path),
        _ => return None,
    };
    let inside = !path.split('/').any(|part| part == "..");
    inside.then(|| suites_dir().join(suite).join("tests").join(path))
}

fn read(iri: &str) -> Result<String, String> {
    let path = file_of(iri).ok_or_else(|| format!("<{iri}> is outside the suites"))?;
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_json(iri: &str) -> Result<Value, String> {
    serde_json::from_str(&read(iri)?).map_err(|e| format!("{iri}: {e}"))
}

struct SuiteLoader;

impl ContextLoader for SuiteLoader {
    fn load(&self, iri: &str) -> Result<RemoteDocument, LoadError> {
        Ok(RemoteDocument {
            document_url: iri.to_string(),
            document: Arc::new(read_json(iri).map_err(LoadError::new)?),
        })
    }
}

/// One entry of a manifest.
struct Test<'a> {
    entry: &'a Value,
    base: &'a str,
}

impl Test<'_> {
    fn text(&self, key: &str) -> Option<&str> {
        self.entry.get(key)?.as_str()
    }

    fn iri(&self, key: &str) -> Result<String, String> {
        let file = self.text(key).ok_or_else(|| format!("no {key}"))?;
        Ok(format!("{}{file}", self.base))
    }

    fn json(&self, key: &str) -> Result<Value, String> {
        read_json(&self.iri(key)?)
    }

    fn option(&self, key: &str) -> Option<&Value> {
        self.entry.get("option")?.get(key)
    }

    fn mode_1_0(&self) -> bool {
        self.option("processingMode")
            .is_some_and(|m| m == "json-ld-1.0")
    }

    fn has_type(&self, ty: &str) -> bool {
        self.entry["@type"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t == ty))
    }

    fn options(&self) -> Result<Options, String> {
        let mut options = Options {
            base: Some(self.iri("input")?),
            loader: Arc::new(SuiteLoader),
            ..Options::default()
        };
        let Some(Value::Object(given)) = self.entry.get("option") else {
            return Ok(options);
        };
        for (key, value) in given {
            let flag = value.as_bool().unwrap_or_default();
            let text = value.as_str().unwrap_or_default();
            match key.as_str() {
                "base" => options.base = Some(text.to_string()),
                "expandContext" => {
                    options.expand_context = Some(read_json(&format!("{}{text}", self.base))?);
                }
                "compactArrays" => options.compact_arrays = flag,
                "compactToRelative" => options.compact_to_relative = flag,
                "useNativeTypes" => options.use_native_types = flag,
                "useRdfType" => options.use_rdf_type = flag,
                "omitGraph" => options.omit_graph = flag,
                "rdfDirection" => {
                    options.rdf_direction = Some(match text {
                        "i18n-datatype" => RdfDirection::I18nDatatype,
                        "compound-literal" => RdfDirection::CompoundLiteral,
                        other => return Err(format!("unknown rdfDirection {other}")),
                    });
                }
                // what the harness reads elsewhere, and what every run does
                "processingMode"
                | "specVersion"
                | "produceGeneralizedRdf"
                | "normative"
                | "ordered"
                | "useJCS" => {}
                other => return Err(format!("unknown option {other}")),
            }
        }
        Ok(options)
    }
}

/// What a test produced, or how the algorithm failed.
type Produced = Result<Value, JsonLdError>;

/// Compare a JSON result with the expected file, or an error with the expected code.
fn check(test: &Test<'_>, produced: Produced) -> Result<(), String> {
    if let Some(code) = test.text("expectErrorCode") {
        return match produced {
            Ok(v) => Err(format!("expected the error '{code}', got {v}")),
            Err(e) if e.code().map(|c| c.as_str()) == Some(code) => Ok(()),
            Err(e) => Err(format!("expected the error '{code}', got: {e}")),
        };
    }
    let actual = produced.map_err(|e| e.to_string())?;
    let expected = test.json("expect")?;
    if canonical(&actual) == canonical(&expected) {
        Ok(())
    } else {
        Err(format!("expected {expected}\n    got      {actual}"))
    }
}

/// [`check`], and for a compacted result also the expansion of both sides, where the order
/// of a list shows whatever term holds it.
fn check_compacted(test: &Test<'_>, options: &Options, produced: Produced) -> Result<(), String> {
    let again = produced.as_ref().ok().cloned();
    check(test, produced)?;
    let Some(actual) = again else { return Ok(()) };
    // a framed result can hold null where it stood for a missing value
    let expand = |v: &Value| jsonld::expand(v, options).map_err(|e| format!("expanding: {e}"));
    let expected = expand(&test.json("expect")?)?;
    let actual = expand(&actual)?;
    if canonical(&actual) == canonical(&expected) {
        Ok(())
    } else {
        Err(format!(
            "the result expands to {actual}\n    and not to {expected}"
        ))
    }
}

fn expand(test: &Test<'_>) -> Result<(), String> {
    check(test, jsonld::expand(&test.json("input")?, &test.options()?))
}

fn compact(test: &Test<'_>) -> Result<(), String> {
    let options = test.options()?;
    let result = jsonld::compact(&test.json("input")?, &test.json("context")?, &options);
    check_compacted(test, &options, result)
}

fn flatten(test: &Test<'_>) -> Result<(), String> {
    let context = match test.text("context") {
        Some(_) => Some(test.json("context")?),
        None => None,
    };
    let options = test.options()?;
    let result = jsonld::flatten(&test.json("input")?, context.as_ref(), &options);
    check(test, result)
}

fn frame(test: &Test<'_>) -> Result<(), String> {
    let mut options = test.options()?;
    if test.mode_1_0() {
        options.prune_blank_node_identifiers = false;
        options.omit_graph = test
            .option("omitGraph")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    }
    let result = jsonld::frame(&test.json("input")?, &test.json("frame")?, &options);
    check_compacted(test, &options, result)
}

fn from_rdf(test: &Test<'_>) -> Result<(), String> {
    let quads = parse_quads(&read(&test.iri("input")?)?)?;
    check(test, jsonld::from_rdf(&quads, &test.options()?))
}

fn to_rdf(test: &Test<'_>) -> Result<(), String> {
    let options = test.options()?;
    let input = test.json("input")?;
    let generalized = test
        .option("produceGeneralizedRdf")
        .and_then(Value::as_bool)
        .unwrap_or_default();
    let produced = if generalized {
        jsonld::to_generalized_rdf(&input, &options).map(|quads| {
            quads
                .iter()
                .map(|q| format!("{} {} {} .\n", q.subject, q.predicate, q.object))
                .collect::<String>()
        })
    } else {
        jsonld::to_rdf(&input, &options)
            .map(|quads| quads.iter().map(|q| format!("{q} .\n")).collect::<String>())
    };
    if test.text("expectErrorCode").is_some() || test.has_type("jld:PositiveSyntaxTest") {
        return match (test.text("expectErrorCode"), produced) {
            (None, Ok(_)) => Ok(()),
            (_, produced) => check(test, produced.map(Value::from)),
        };
    }
    let actual = produced.map_err(|e| e.to_string())?;
    let expected = read(&test.iri("expect")?)?;
    if dataset(&actual)? == dataset(&expected)? {
        Ok(())
    } else {
        Err(format!("expected\n{expected}\n    got\n{actual}"))
    }
}

fn parse_quads(text: &str) -> Result<Vec<Quad>, String> {
    // the suites hold language tags and IRIs that a strict reader refuses
    RdfParser::from_format(RdfFormat::NQuads)
        .lenient()
        .for_slice(text)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}

/// The canonical dataset of N-Quads. A triple of generalized RDF, whose predicate is a
/// blank node, stands as a node with the three terms, which RDF can hold.
fn dataset(text: &str) -> Result<Dataset, String> {
    let mut plain = String::new();
    for (i, line) in text.lines().enumerate() {
        let mut terms = line.trim().trim_end_matches('.').trim().splitn(3, ' ');
        match (terms.next(), terms.next(), terms.next()) {
            (Some(s), Some(p), Some(o)) if p.starts_with("_:") => {
                for (role, term) in [("s", s), ("p", p), ("o", o)] {
                    plain.push_str(&format!("_:statement{i} <urn:{role}> {term} .\n"));
                }
            }
            _ => {
                plain.push_str(line);
                plain.push('\n');
            }
        }
    }
    let mut dataset: Dataset = parse_quads(&plain)?.into_iter().collect();
    dataset.canonicalize(CanonicalizationAlgorithm::Rdfc10 {
        hash_algorithm: CanonicalizationHashAlgorithm::Sha256,
    });
    Ok(dataset)
}

// ------------------------------------------------------------ comparing JSON-LD ----

/// A text that two documents share exactly when they are equal up to the order of what
/// has none and the labels of blank nodes. Each label is replaced by a hash of what the
/// document says about it, refined until the labels of neighbours count too.
fn canonical(document: &Value) -> String {
    let mut labels = BTreeSet::new();
    collect_labels(document, &mut labels);
    let mut colors: BTreeMap<String, u64> = labels.into_iter().map(|l| (l, 0)).collect();
    for _ in 0..4 {
        let mut next = BTreeMap::new();
        for label in colors.keys() {
            let mut around = Vec::new();
            describe(document, label, &colors, &mut around);
            around.sort();
            let mut hasher = DefaultHasher::new();
            around.hash(&mut hasher);
            next.insert(label.clone(), hasher.finish());
        }
        colors = next;
    }
    write(document, false, &|label| match colors.get(label) {
        Some(color) => format!("_:{color:x}"),
        None => label.to_string(),
    })
}

fn collect_labels(value: &Value, labels: &mut BTreeSet<String>) {
    match value {
        Value::String(s) if s.starts_with("_:") => {
            labels.insert(s.clone());
        }
        Value::Array(a) => a.iter().for_each(|v| collect_labels(v, labels)),
        Value::Object(m) => {
            for (k, v) in m {
                if k.starts_with("_:") {
                    labels.insert(k.clone());
                }
                collect_labels(v, labels);
            }
        }
        _ => {}
    }
}

/// The maps that name `label` in an entry or as a key, with that label marked.
fn describe(value: &Value, label: &str, colors: &BTreeMap<String, u64>, out: &mut Vec<String>) {
    match value {
        Value::Array(a) => a.iter().for_each(|v| describe(v, label, colors, out)),
        Value::Object(m) => {
            let names = |v: &Value| match v {
                Value::Array(a) => a.iter().any(|v| v == label),
                v => v == label,
            };
            if m.iter().any(|(k, v)| k == label || names(v)) {
                out.push(write(value, false, &|other| {
                    if other == label {
                        return "_:this".to_string();
                    }
                    let color = colors.get(other).copied().unwrap_or_default();
                    format!("_:{color:x}")
                }));
            }
            m.values().for_each(|v| describe(v, label, colors, out));
        }
        _ => {}
    }
}

fn write(value: &Value, ordered: bool, label: &dyn Fn(&str) -> String) -> String {
    let name = |s: &str| {
        let s = match s.starts_with("_:") {
            true => label(s),
            false => s.to_string(),
        };
        Value::from(s).to_string()
    };
    match value {
        Value::String(s) => name(s),
        // 1 and 1.0 are one JSON number
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Value::Array(a) => {
            let mut items: Vec<_> = a.iter().map(|v| write(v, false, label)).collect();
            if !ordered {
                items.sort();
            }
            format!("[{}]", items.join(","))
        }
        Value::Object(m) => {
            let mut entries: Vec<_> = m
                .iter()
                .map(|(k, v)| {
                    let v = match v {
                        Value::String(s) if k == "@language" => {
                            Value::from(s.to_lowercase()).to_string()
                        }
                        v => write(v, k == "@list", label),
                    };
                    format!("{}:{v}", name(k))
                })
                .collect();
            entries.sort();
            format!("{{{}}}", entries.join(","))
        }
        v => v.to_string(),
    }
}

#[test]
fn the_comparison_ignores_labels_and_order() {
    let json = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    let a = json(r#"[{"@id": "_:a", "p": [1, {"@id": "_:b"}]}, {"@id": "_:b", "q": 2.0}]"#);
    let b = json(r#"[{"@id": "_:a", "q": 2}, {"@id": "_:x", "p": [{"@id": "_:a"}, 1]}]"#);
    let c = json(r#"[{"@id": "_:a", "q": 2}, {"@id": "_:x", "p": [{"@id": "_:x"}, 1]}]"#);
    assert_eq!(canonical(&a), canonical(&b));
    assert_ne!(canonical(&a), canonical(&c));
    let list = |s: &str| canonical(&json(&format!(r#"{{"@list": {s}}}"#)));
    assert_ne!(list("[1, 2]"), list("[2, 1]"));
}

// ----------------------------------------------------------------- the manifests ----

/// The id and reason of each known failure.
fn known_failures() -> BTreeMap<&'static str, &'static str> {
    include_str!("jsonld-known-failures.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_once(char::is_whitespace).unwrap_or((l, "")))
        .collect()
}

/// Why a test does not run.
fn skip_reason(group: &str, test: &Test<'_>) -> Option<&'static str> {
    if test
        .option("specVersion")
        .is_some_and(|v| v == "json-ld-1.0")
    {
        return Some("JSON-LD 1.0 behaviour that 1.1 changed");
    }
    if group != "frame" {
        return test.mode_1_0().then_some("the JSON-LD 1.0 processing mode");
    }
    let frame = test.iri("frame").and_then(|f| read(&f)).unwrap_or_default();
    frame
        .contains("\"@last\"")
        .then_some("the @last embed flag of JSON-LD 1.0 framing")
}

fn run(group: &str, base: &str, f: fn(&Test<'_>) -> Result<(), String>) {
    let manifest = format!("{base}{group}-manifest.jsonld");
    if !file_of(&manifest).is_some_and(|p| p.is_file()) {
        eprintln!("JSON-LD suites not found (set SPARKLES_JSONLD_SUITES); skipping {group}");
        return;
    }
    let manifest = read_json(&manifest).unwrap();
    let filter = std::env::var("SPARKLES_JSONLD_FILTER").unwrap_or_default();
    let verbose = std::env::var_os("SPARKLES_JSONLD_VERBOSE").is_some();
    let known = known_failures();
    let (mut passed, mut skipped, mut expected) = (0, 0, 0);
    let mut failures = Vec::new();
    let tests = manifest["sequence"].as_array().unwrap();
    for entry in tests {
        let test = Test { entry, base };
        let id = test.text("@id").unwrap_or_default().trim_start_matches('#');
        let id = format!("{group}/{id}");
        if !id.contains(&filter) {
            continue;
        }
        let name = test.text("name").unwrap_or_default();
        if let Some(reason) = skip_reason(group, &test) {
            skipped += 1;
            if verbose {
                println!("SKIP {id} {name}: {reason}");
            }
            continue;
        }
        match (f(&test), known.get(id.as_str())) {
            (Ok(()), None) => passed += 1,
            (Ok(()), Some(_)) => {
                passed += 1;
                println!("PASS {id} {name}, which is listed as a known failure");
            }
            (Err(e), Some(reason)) => {
                expected += 1;
                if verbose {
                    println!("KNOWN {id} {name}: {reason}\n    {e}");
                }
            }
            (Err(e), None) => {
                println!("FAIL {id} {name}\n    {e}");
                failures.push(id);
            }
        }
    }
    let ran = passed + expected + failures.len();
    println!(
        "jsonld {group}: {passed} of {ran} passed, {expected} known failures, {} failed, \
         {skipped} skipped",
        failures.len()
    );
    assert!(
        ran > 0 || !filter.is_empty(),
        "the {group} manifest is empty"
    );
    assert!(failures.is_empty(), "{group}: {}", failures.join(" "));
}

#[test]
fn w3c_expand() {
    run("expand", API, expand);
}

#[test]
fn w3c_compact() {
    run("compact", API, compact);
}

#[test]
fn w3c_flatten() {
    run("flatten", API, flatten);
}

#[test]
fn w3c_to_rdf() {
    run("toRdf", API, to_rdf);
}

#[test]
fn w3c_from_rdf() {
    run("fromRdf", API, from_rdf);
}

#[test]
fn w3c_frame() {
    run("frame", FRAMING, frame);
}
