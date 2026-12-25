//! The W3C JSON-LD 1.1 suites: expansion, compaction, flattening and the conversions from
//! and to RDF of `w3c/json-ld-api`, and framing of `w3c/json-ld-framing`.
//!
//! `SPARKLES_JSONLD_SUITES` names a directory that holds the two checkouts as
//! `json-ld-api` and `json-ld-framing`. Without it the tests read
//! `.artifacts/test-suites/w3c`, where `scripts/fetch-test-suites.sh` puts them, and are
//! skipped when the suites are not there. With it, a missing manifest fails the run.
//! `SPARKLES_JSONLD_FILTER=substr` restricts the run to ids such as `compact/t0001` that
//! contain `substr`, and `SPARKLES_JSONLD_VERBOSE=1` also prints the skipped tests and the
//! known failures.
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
//! Results compare as the suites define it. The order of an array matters only in `@list`
//! and in a JSON literal, blank nodes match under a one-to-one mapping of their labels, and
//! the datasets of `toRdf` match by RDFC-1.0 canonicalization. A compacted document does not
//! show which of its strings are blank nodes or which arrays are ordered. The harness finds
//! the blank nodes by expanding the document with one string changed at a time, and the
//! document also has to expand to what the expected document expands to. A failure that
//! `tests/jsonld-known-failures.txt` lists with its reason does not fail the run.

use oxrdf::dataset::{CanonicalizationAlgorithm, CanonicalizationHashAlgorithm};
use oxrdf::{Dataset, GraphName, Quad};
use oxrdfio::{RdfFormat, RdfParser};
use serde_json::{Value, json};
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

/// Compare an expanded result with the expected file, or an error with the expected code.
fn check(test: &Test<'_>, produced: Produced) -> Result<(), String> {
    check_with(test, produced, |actual, expected| {
        Ok(alike(actual, expected))
    })
}

fn check_with(
    test: &Test<'_>,
    produced: Produced,
    same: impl FnOnce(&Value, &Value) -> Result<bool, String>,
) -> Result<(), String> {
    if let Some(code) = test.text("expectErrorCode") {
        return match produced {
            Ok(v) => Err(format!("expected the error '{code}', got {v}")),
            Err(e) if e.code().map(|c| c.as_str()) == Some(code) => Ok(()),
            Err(e) => Err(format!("expected the error '{code}', got: {e}")),
        };
    }
    let actual = produced.map_err(|e| e.to_string())?;
    let expected = test.json("expect")?;
    if same(&actual, &expected)? {
        Ok(())
    } else {
        Err(format!("expected {expected}\n    got      {actual}"))
    }
}

/// [`check`] for a compacted result: the documents have to be alike, and what they expand
/// to the same, where each literal and the order of each list shows.
fn check_compacted(test: &Test<'_>, options: &Options, produced: Produced) -> Result<(), String> {
    check_with(test, produced, |actual, expected| {
        let expand = |v: &Value| jsonld::expand(v, options).map_err(|e| format!("expanding: {e}"));
        let (long_actual, long_expected) = (expand(actual)?, expand(expected)?);
        if !alike(&long_actual, &long_expected) {
            return Err(format!(
                "the result expands to {long_actual}\n    and not to {long_expected}"
            ));
        }
        Ok(alike_compacted(
            (&long_actual, &marked(actual, &long_actual, options)),
            (&long_expected, &marked(expected, &long_expected, options)),
        ))
    })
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
    match context {
        Some(_) => check_compacted(test, &options, result),
        None => check(test, result),
    }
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
                .map(|q| {
                    let graph = match &q.graph_name {
                        GraphName::DefaultGraph => String::new(),
                        name => format!(" {name}"),
                    };
                    format!("{} {} {}{graph} .\n", q.subject, q.predicate, q.object)
                })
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

/// The terms of a line of N-Quads, without the final dot.
fn terms(line: &str) -> Vec<&str> {
    let mut terms = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() && !rest.starts_with(['.', '#']) {
        // a literal goes on after its closing quote, and an IRI may hold no space
        let mut escaped = false;
        let mut quoted = false;
        let end = rest.char_indices().find(|(_, c)| {
            if quoted && escaped {
                escaped = false;
            } else if quoted && *c == '\\' {
                escaped = true;
            } else if *c == '"' {
                quoted = !quoted;
            }
            !quoted && c.is_whitespace()
        });
        let (term, after) = rest.split_at(end.map_or(rest.len(), |(i, _)| i));
        terms.push(term);
        rest = after.trim_start();
    }
    terms
}

/// The canonical dataset of N-Quads. A quad of generalized RDF, whose predicate is a blank
/// node, stands as a node with the three terms in the same graph, which RDF can hold.
fn dataset(text: &str) -> Result<Dataset, String> {
    let mut plain = String::new();
    for (i, line) in text.lines().enumerate() {
        match terms(line).as_slice() {
            [s, p, o, graph @ ..] if p.starts_with("_:") => {
                let graph = graph.first().copied().unwrap_or_default();
                for (role, term) in [("s", s), ("p", p), ("o", o)] {
                    plain.push_str(&format!(
                        "_:generalized{i} <urn:generalized:{role}> {term} {graph} .\n"
                    ));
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

#[test]
fn generalized_quads_keep_their_graph_and_their_literals() {
    let same = |a: &str, b: &str| dataset(a).unwrap() == dataset(b).unwrap();
    let a = "<http://s/> _:p \"a \\\" . b\"@en <http://g/> .\n";
    assert!(same(a, &a.replace("_:p", "_:q")));
    assert!(!same(a, &a.replace("<http://g/> ", "")));
    assert!(!same(a, &a.replace("http://g/", "http://h/")));
    assert!(!same(a, &a.replace(" . b", " . c")));
}

// ------------------------------------------------------------ comparing JSON-LD ----

/// The hash that stands for each blank node label.
type Colors = BTreeMap<String, u64>;

/// Whether two expanded documents are equal up to the order of what has none and the labels
/// of blank nodes. A string is a label only where an identifier stands, and never in a
/// literal.
fn alike(a: &Value, b: &Value) -> bool {
    isomorphic((a, None), (b, None), colors(a), colors(b))
}

/// The same for two compacted documents, each after what it expands to. One mapping of the
/// labels has to make both the expanded and the compacted documents equal. The labels of a
/// compacted document are the strings that [`marked`] found, and its arrays but those of
/// `@list` compare without their order.
fn alike_compacted(a: (&Value, &Value), b: (&Value, &Value)) -> bool {
    let with = |(long, short)| (long, Some(short));
    isomorphic(with(a), with(b), colors(a.0), colors(b.0))
}

/// What stands before each label in a compacted document that [`marked`] returns. Another
/// string that starts with it gets it once more, so the two stay apart.
const MARK: char = '\u{1}';

/// A compacted document with a [`MARK`] before each string and each key that is a blank node
/// label. A term can make `_:a` a label or a plain literal, which only the context tells. So
/// each such string is replaced on its own by a label that the document does not have, and it
/// is a label when the document then expands to the same as before, `long`, but for that
/// label in the place of an identifier.
fn marked(short: &Value, long: &Value, options: &Options) -> Value {
    let text = format!("{short}{long}");
    let probe = (0..)
        .map(|i| format!("_:probe{i}"))
        .find(|p| !text.contains(p.as_str()))
        .unwrap();
    let target = write(long, Place::Expanded, &str::to_string);
    let mut strings = Vec::new();
    rewritten(short, &mut |s| {
        strings.push(s.to_string());
        s.to_string()
    });
    let is_label = |position: usize| {
        let original = strings[position].as_str();
        if !original.starts_with("_:") {
            return false;
        }
        let mut at = 0;
        let probed = rewritten(short, &mut |s| {
            at += 1;
            let here = at - 1 == position;
            if here { probe.clone() } else { s.to_string() }
        });
        let Ok(expanded) = jsonld::expand(&probed, options) else {
            return false;
        };
        let mut labels = BTreeSet::new();
        collect_labels(&expanded, &mut labels);
        let back = |label: &str| {
            let label = if label == probe { original } else { label };
            label.to_string()
        };
        labels.contains(&probe) && write(&expanded, Place::Expanded, &back) == target
    };
    let labels: Vec<bool> = (0..strings.len()).map(is_label).collect();
    let mut labels = labels.into_iter();
    rewritten(short, &mut |s| {
        if labels.next() == Some(true) || s.starts_with(MARK) {
            format!("{MARK}{s}")
        } else {
            s.to_string()
        }
    })
}

/// A copy of a compacted document in which `f` replaces each string and each key outside the
/// context.
fn rewritten(value: &Value, f: &mut dyn FnMut(&str) -> String) -> Value {
    match value {
        Value::String(s) => Value::String(f(s)),
        Value::Array(a) => {
            let mut items = Vec::new();
            for v in a {
                items.push(rewritten(v, f));
            }
            Value::Array(items)
        }
        Value::Object(m) => {
            let mut entries = serde_json::Map::new();
            for (k, v) in m {
                if k == "@context" {
                    entries.insert(k.clone(), v.clone());
                    continue;
                }
                let key = f(k);
                entries.insert(key, rewritten(v, f));
            }
            Value::Object(entries)
        }
        v => v.clone(),
    }
}

/// An expanded document, and a compacted form of it.
type Pair<'a> = (&'a Value, Option<&'a Value>);

/// Whether some one-to-one mapping of the labels makes two documents equal. The hashes of
/// the labels leave few to choose from: a label maps to one of the same hash. Where several
/// share a hash, one of them is mapped to each candidate in turn, and what follows from that
/// choice is hashed again.
fn isomorphic(a: Pair<'_>, b: Pair<'_>, of_a: Colors, of_b: Colors) -> bool {
    let (groups_a, groups_b) = (groups(&of_a), groups(&of_b));
    let sizes = |groups: &BTreeMap<u64, Vec<String>>| -> Vec<(u64, usize)> {
        groups
            .iter()
            .map(|(c, labels)| (*c, labels.len()))
            .collect()
    };
    if sizes(&groups_a) != sizes(&groups_b) {
        return false;
    }
    let shared = groups_a
        .iter()
        .filter(|(_, labels)| labels.len() > 1)
        .min_by_key(|(_, labels)| labels.len());
    let Some((color, labels)) = shared else {
        // every hash stands for one label on each side, which is a mapping
        let text = |(long, short): Pair<'_>, colors: &Colors| {
            let label = recolored(colors);
            let short = short.map(|v| write(v, Place::Compacted, &label));
            (write(long, Place::Expanded, &label), short)
        };
        return text(a, &of_a) == text(b, &of_b);
    };
    let choose = |document: &Value, colors: &Colors, label: &String| {
        let mut colors = colors.clone();
        let mut hasher = DefaultHasher::new();
        ("chosen", color).hash(&mut hasher);
        colors.insert(label.clone(), hasher.finish());
        refined(document, colors)
    };
    let chosen = choose(a.0, &of_a, &labels[0]);
    groups_b[color]
        .iter()
        .any(|candidate| isomorphic(a, b, chosen.clone(), choose(b.0, &of_b, candidate)))
}

/// The labels that share each hash.
fn groups(colors: &Colors) -> BTreeMap<u64, Vec<String>> {
    let mut groups: BTreeMap<u64, Vec<String>> = BTreeMap::new();
    for (label, color) in colors {
        groups.entry(*color).or_default().push(label.clone());
    }
    groups
}

fn recolored(colors: &Colors) -> impl Fn(&str) -> String {
    move |label| match colors.get(label) {
        Some(color) => format!("_:{color:x}"),
        None => label.to_string(),
    }
}

fn colors(expanded: &Value) -> Colors {
    let mut labels = BTreeSet::new();
    collect_labels(expanded, &mut labels);
    refined(expanded, labels.into_iter().map(|l| (l, 0)).collect())
}

/// Replace the hash of each label by one of that hash and of what the document says about
/// the label, until that tells no more labels apart.
fn refined(expanded: &Value, mut colors: Colors) -> Colors {
    loop {
        let mut next = BTreeMap::new();
        for (label, color) in &colors {
            let mut around = Vec::new();
            describe(expanded, label, &colors, &mut around);
            around.sort();
            let mut hasher = DefaultHasher::new();
            (color, around).hash(&mut hasher);
            next.insert(label.clone(), hasher.finish());
        }
        let settled = groups(&next).len() <= groups(&colors).len();
        colors = next;
        if settled {
            return colors;
        }
    }
}

/// The entries of a map in an expanded document that can hold labels.
fn labelled(map: &serde_json::Map<String, Value>) -> impl Iterator<Item = (&String, &Value)> {
    map.iter()
        .filter(|(k, _)| !matches!(k.as_str(), "@value" | "@index" | "@language" | "@direction"))
}

fn is_identifier(key: &str) -> bool {
    matches!(key, "@id" | "@type")
}

/// The items of an array, or the value itself.
fn items(value: &Value) -> &[Value] {
    match value {
        Value::Array(a) => a,
        v => std::slice::from_ref(v),
    }
}

fn collect_labels(value: &Value, labels: &mut BTreeSet<String>) {
    match value {
        Value::Array(a) => a.iter().for_each(|v| collect_labels(v, labels)),
        Value::Object(m) => {
            for (k, v) in labelled(m) {
                let identifiers = items(v)
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|_| is_identifier(k));
                labels.extend(
                    identifiers
                        .chain([k.as_str()])
                        .filter(|s| s.starts_with("_:"))
                        .map(str::to_string),
                );
                collect_labels(v, labels);
            }
        }
        _ => {}
    }
}

/// Whether the value of an entry is `label`, or refers to it directly or in a list.
fn mentions(key: &str, value: &Value, label: &str) -> bool {
    items(value).iter().any(|v| match v {
        Value::String(s) => is_identifier(key) && s == label,
        Value::Object(m) => {
            m.get("@id").is_some_and(|id| id == label)
                || m.get("@list").is_some_and(|l| mentions("@list", l, label))
        }
        _ => false,
    })
}

/// The maps that name `label` in an entry or as a key, with that label marked.
fn describe(value: &Value, label: &str, colors: &Colors, out: &mut Vec<String>) {
    match value {
        Value::Array(a) => a.iter().for_each(|v| describe(v, label, colors, out)),
        Value::Object(m) => {
            if labelled(m).any(|(k, v)| k == label || mentions(k, v, label)) {
                out.push(write(value, Place::Expanded, &|other| {
                    if other == label {
                        return "_:this".to_string();
                    }
                    let color = colors.get(other).copied().unwrap_or_default();
                    format!("_:{color:x}")
                }));
            }
            labelled(m).for_each(|(_, v)| describe(v, label, colors, out));
        }
        _ => {}
    }
}

/// Where a value stands, which decides whether its strings are labels and its arrays
/// ordered.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    /// In an expanded document, outside what the others name.
    Expanded,
    /// The items of `@list` in an expanded document.
    List,
    /// The value of `@id` or `@type`.
    Identifier,
    /// In a literal, where everything is what it says.
    Literal,
    /// In a compacted document, whose labels have a [`MARK`].
    Compacted,
    /// The items of `@list` in a compacted document.
    CompactedList,
    /// In the context of a compacted document, which has no labels to rename.
    Context,
}

impl Place {
    /// The place of the value of an entry.
    fn entry(self, key: &str) -> Place {
        match (self, key) {
            (Place::Context, _) | (Place::Compacted | Place::CompactedList, "@context") => {
                Place::Context
            }
            (Place::Literal, _) | (_, "@value" | "@index" | "@direction") => Place::Literal,
            (Place::Compacted | Place::CompactedList, "@list") => Place::CompactedList,
            (Place::Compacted | Place::CompactedList, _) => Place::Compacted,
            (_, "@list") => Place::List,
            (_, "@id" | "@type") => Place::Identifier,
            _ => Place::Expanded,
        }
    }

    /// The place of an item of an array.
    fn item(self) -> Place {
        match self {
            Place::List => Place::Expanded,
            Place::CompactedList => Place::Compacted,
            place => place,
        }
    }
}

fn write(value: &Value, place: Place, label: &dyn Fn(&str) -> String) -> String {
    let quote = |s: &str| Value::from(s).to_string();
    let compacted = matches!(place, Place::Compacted | Place::CompactedList);
    let name = |s: &str, is_label: bool| match s.strip_prefix(MARK) {
        // marked twice, a string that starts with the mark itself
        Some(literal) if compacted && literal.starts_with(MARK) => quote(literal),
        Some(marked) if compacted => quote(&label(marked)),
        _ if is_label && !compacted && s.starts_with("_:") => quote(&label(s)),
        _ => quote(s),
    };
    match value {
        Value::String(s) => name(s, place == Place::Identifier),
        // 1 and 1.0 are one JSON number
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => format!("{f:.0}"),
            _ => n.to_string(),
        },
        Value::Array(a) => {
            let mut items: Vec<_> = a.iter().map(|v| write(v, place.item(), label)).collect();
            if !matches!(place, Place::List | Place::CompactedList | Place::Literal) {
                items.sort();
            }
            format!("[{}]", items.join(","))
        }
        Value::Object(m) => {
            let mut entries: Vec<_> = m
                .iter()
                .map(|(k, v)| {
                    let v = match v {
                        Value::String(s) if k == "@language" && place != Place::Literal => {
                            quote(&s.to_lowercase())
                        }
                        v => write(v, place.entry(k), label),
                    };
                    format!(
                        "{}:{v}",
                        name(k, !matches!(place, Place::Literal | Place::Context))
                    )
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
    let parse = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    let a = parse(r#"[{"@id": "_:a", "p": [1, {"@id": "_:b"}]}, {"@id": "_:b", "q": 2.0}]"#);
    let b = parse(r#"[{"@id": "_:a", "q": 2}, {"@id": "_:x", "p": [{"@id": "_:a"}, 1]}]"#);
    let c = parse(r#"[{"@id": "_:a", "q": 2}, {"@id": "_:x", "p": [{"@id": "_:x"}, 1]}]"#);
    assert!(alike(&a, &b));
    assert!(!alike(&a, &c));
    let list = |s: &str| parse(&format!(r#"{{"@list": {s}}}"#));
    assert!(alike(&list("[1, 2]"), &list("[1, 2]")));
    assert!(!alike(&list("[1, 2]"), &list("[2, 1]")));
}

/// Every node of a cycle has the same neighbourhood as every other, whatever the length.
#[test]
fn the_comparison_maps_labels_one_to_one() {
    let cycles = |cycles: &[&[&str]]| -> Value {
        let nodes = cycles.iter().flat_map(|cycle| {
            (0..cycle.len()).map(move |i| {
                let next = cycle[(i + 1) % cycle.len()];
                json!({"@id": format!("_:{}", cycle[i]), "http://p/": [{"@id": format!("_:{next}")}]})
            })
        });
        nodes.collect()
    };
    let six = cycles(&[&["a", "b", "c", "d", "e", "f"]]);
    let other = cycles(&[&["f", "b", "d", "a", "c", "e"]]);
    let threes = cycles(&[&["a", "b", "c"], &["d", "e", "f"]]);
    let mixed = cycles(&[&["d", "b", "f"], &["a", "e", "c"]]);
    assert!(alike(&six, &other));
    assert!(alike(&threes, &mixed));
    assert!(!alike(&six, &threes));
    assert!(!alike(&threes, &six));
    // a compacted document has to agree with the same mapping
    let label = |s: &str| format!("{MARK}{s}");
    let short = |first: &str, second: &str| json!({"x": label(first), "y": label(second)});
    let pair = cycles(&[&["a", "b"], &["c", "d"]]);
    let (near, far) = (short("_:a", "_:b"), short("_:a", "_:c"));
    let renamed = short("_:d", "_:c");
    assert!(alike_compacted((&pair, &near), (&pair, &renamed)));
    assert!(!alike_compacted((&pair, &near), (&pair, &far)));
}

#[test]
fn the_comparison_reads_literals_as_they_are() {
    let value = |v: Value| json!([{"@id": "_:a", "p": [{"@value": v}]}]);
    assert!(!alike(&value(json!("_:a")), &value(json!("_:b"))));
    let literals = |a: Value, b: Value| {
        let literal = |v: Value| json!([{"@id": "_:a", "p": [{"@type": "@json", "@value": v}]}]);
        alike(&literal(a), &literal(b))
    };
    assert!(!literals(json!([1, 2]), json!([2, 1])));
    assert!(!literals(json!({"@id": "_:a"}), json!({"@id": "_:b"})));
    assert!(!literals(
        json!({"@list": [[1, 2]]}),
        json!({"@list": [[2, 1]]})
    ));
    assert!(literals(json!({"a": 1, "b": 2.0}), json!({"b": 2, "a": 1})));
    // two nodes that differ only in what refers to them
    let refer = |x: &str, y: &str| {
        json!([
            {"@id": "http://a/", "p": [{"@id": x}], "q": [{"@list": [{"@id": y}, {"@id": x}]}]},
            {"@id": "http://b/", "p": [{"@id": "_:x"}]}
        ])
    };
    assert!(!alike(&refer("_:x", "_:y"), &refer("_:y", "_:x")));
}

#[test]
fn the_comparison_reads_compacted_literals_as_they_are() {
    let options = Options::default();
    let with_marks = |short: &Value| {
        let long = jsonld::expand(short, &options).unwrap();
        let short = marked(short, &long, &options);
        (long, short)
    };
    let same = |a: &Value, b: &Value| {
        let (a, b) = (with_marks(a), with_marks(b));
        alike_compacted((&a.0, &a.1), (&b.0, &b.1))
    };
    let document = |node: &str, literal: &str| {
        json!({
            "@context": {
                // reads as a marked label, and has no effect on the terms below
                "@vocab": format!("{MARK}_:a"),
                "p": "http://p.test/",
                "json": {"@id": "http://json.test/", "@type": "@json"},
                "node": {"@id": "http://node.test/", "@type": "@id"},
                "ids": {"@id": "http://ids.test/", "@container": "@id"},
                "index": {"@id": "http://index.test/", "@container": "@index"}
            },
            "@id": node,
            "p": literal,
            "json": {"@id": literal},
            "node": [node],
            "ids": {node: {"p": 1}},
            "index": {literal: 1}
        })
    };
    let a = document("_:a", "_:a");
    assert!(same(&a, &a));
    // the node has another label, and the literals are the same
    assert!(same(&a, &document("_:b", "_:a")));
    assert!(!same(&a, &document("_:b", "_:b")));
    assert!(!same(&a, &document("_:a", "_:b")));
    let (_, short) = with_marks(&a);
    let label = format!("{MARK}_:a");
    assert_eq!(short["@id"], json!(label));
    assert_eq!(short["node"], json!([label]));
    assert!(short["ids"].get(&label).is_some());
    assert_eq!(short["p"], json!("_:a"));
    assert_eq!(short["json"], json!({"@id": "_:a"}));
    assert_eq!(short["index"], json!({"_:a": 1}));
    // documents that hold the label of the probe, or the mark
    for name in ["_:probe0", "_:probe1"] {
        let a = document(name, name);
        let (_, short) = with_marks(&a);
        assert_eq!(short["@id"], json!(format!("{MARK}{name}")));
        assert_eq!(short["p"], json!(name));
        assert!(same(&a, &document("_:b", name)));
        assert!(!same(&a, &document(name, "_:b")));
    }
    for literal in [format!("{MARK}_:a"), format!("{MARK}{MARK}_:a")] {
        let a = document("_:a", &literal);
        assert_eq!(with_marks(&a).1["p"], json!(format!("{MARK}{literal}")));
        assert!(same(&a, &document("_:b", &literal)));
        assert!(!same(&a, &document("_:a", "_:a")));
    }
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
    let file = file_of(&manifest).unwrap();
    if !file.is_file() {
        assert!(
            std::env::var_os("SPARKLES_JSONLD_SUITES").is_none(),
            "SPARKLES_JSONLD_SUITES has no {}",
            file.display()
        );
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
