//! Stored, parameterized queries: named SPARQL queries kept per dataset in
//! `<db>/queries.json`, each with typed parameters, a description, a default result
//! format and a version history.
//!
//! A parameter is a variable of the query. A run binds it to one RDF term through
//! [`QueryOptions::initial_bindings`](crate::sparql::QueryOptions::initial_bindings),
//! which substitutes the term into the parsed query (Jena's `QueryExec.substitution`):
//! the value never becomes query text, so it cannot change the query's shape. Values are
//! checked against the parameter's type first. A query that assigns a parameter itself
//! (`BIND … AS ?p`, `VALUES ?p`, `(… AS ?p)`) is refused when it is stored.
//!
//! Every change of a query is a new version with the time, the author, an optional
//! message, the dataset's head commit when it was saved and a digest that chains the
//! versions, in the manner of commit identity. The last [`MAX_VERSIONS`] versions are
//! kept.
//!
//! A definition with `language: "graphql"` holds a GraphQL document (spec C03 §11). Its
//! parameters are the operation's variables, and the GraphQL adapter validates it and
//! runs it. This module checks its shape only, and [`Definition::bind`] refuses it, so no
//! SPARQL path runs one.

use crate::access::{Reservation, preparation::term_heap_bytes};
use crate::error::{Error, Result};
use oxrdf::{Literal, NamedNode, Term};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use spargebra::algebra::GraphPattern;
use spargebra::{Query, SparqlParser};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub mod metric;

/// The file of a database directory that holds its stored queries.
pub const FILE: &str = "queries.json";

/// Version of the file's JSON shape. Format 2 adds `kind`, list parameters, `owner`
/// and `visibility`. Format 3 adds `preconditions` and `review` of stored updates, and
/// `metric`. Format 4 adds `language` and `operationName`, and only a file that holds a
/// GraphQL definition is written as format 4.
pub const FORMAT: u32 = 4;

/// Versions kept per query; older ones are dropped.
pub const MAX_VERSIONS: usize = 100;

/// Longest query name.
pub const MAX_NAME: usize = 64;

/// Largest query text, in bytes.
pub const MAX_QUERY_BYTES: usize = 1 << 20;

/// Most stored queries per owner (private queries).
pub const MAX_PER_OWNER: usize = 200;

/// Default ceiling on list parameter values.
pub const DEFAULT_MAX_LIST_ITEMS: usize = 1_000;

/// Hard ceiling on list parameter `maxItems`.
pub const MAX_LIST_ITEMS: usize = 10_000;

/// Most preconditions of a stored update.
pub const MAX_PRECONDITIONS: usize = 16;

/// Largest text of one precondition, in bytes.
pub const MAX_PRECONDITION_BYTES: usize = 64 << 10;

/// Longest refusal message of a precondition, in characters.
pub const MAX_REFUSAL_CHARS: usize = 500;

/// Most example questions of a definition.
pub const MAX_QUESTIONS: usize = 20;

/// Longest example question, in characters.
pub const MAX_QUESTION_CHARS: usize = 500;

/// Request parameters of `/{ds}/queries/{name}` that are not query parameters, so no
/// query parameter may be named so.
pub const RESERVED: &[&str] = &[
    "query",
    "update",
    "format",
    "output",
    "results",
    "timeout",
    "nocache",
    "reasoning",
    "reasoningProfile",
    "maxDerived",
    "execution",
    "at",
    "version",
    "send",
    "receipt",
    "default-graph-uri",
    "named-graph-uri",
    "memory-mb",
    "max-result-mb",
    "max-rows",
    "max-rows-produced",
    "spill-mb",
    "aggregate-errors",
];

/// The further request parameters of a stored update's run, over HTTP and MCP, which
/// no parameter of an update may be named. Query definitions keep [`RESERVED`] only, so
/// that a definition stored before these existed still checks.
pub const RESERVED_UPDATE: &[&str] = &[
    "dryRun",
    "message",
    "ifHead",
    "ifVersion",
    "ifDigest",
    "branch",
    "validate",
    "validationLimit",
    "timeoutSeconds",
    "changes",
    "entailments",
    "maxMemory",
    "using-graph-uri",
    "using-named-graph-uri",
    "profile",
    "rules",
    "inputs",
    "vocabularies",
    "geoDefaultGeometry",
    "maxInferred",
    "threads",
];

/// The further request parameters of a stored GraphQL query's run, over HTTP and MCP,
/// which no variable of its operation may be named.
pub const RESERVED_GRAPHQL: &[&str] = &[
    "branch",
    "explain",
    "extensions",
    "operationName",
    "variables",
];

/// The most list parameters one definition may declare. Each adds one `VALUES` join, so
/// this bounds the depth the rewrite adds to the parsed pattern.
pub const MAX_LIST_PARAMS: usize = 16;

/// Result formats a definition may name as its default: solutions formats for SELECT
/// and ASK, RDF syntaxes for CONSTRUCT and DESCRIBE.
pub const SOLUTION_FORMATS: &[&str] = &["json", "xml", "csv", "tsv"];
pub const GRAPH_FORMATS: &[&str] = &["turtle", "ntriples", "jsonld", "rdfxml"];

/// The type of a parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ParamType {
    /// An absolute IRI, `<iri>` or a prefixed name of the dataset's prefixes.
    Iri,
    /// A plain string (or, with `language`, a language-tagged one).
    String,
    Integer,
    Decimal,
    Double,
    Boolean,
    Date,
    DateTime,
    /// A literal in SPARQL syntax (`"x"@en`, `"5"^^xsd:int`, `5`), or, with `datatype`,
    /// the lexical form of a literal of that datatype.
    Literal,
    /// An IRI or a literal in SPARQL syntax.
    Term,
}

impl ParamType {
    pub fn name(self) -> &'static str {
        match self {
            ParamType::Iri => "iri",
            ParamType::String => "string",
            ParamType::Integer => "integer",
            ParamType::Decimal => "decimal",
            ParamType::Double => "double",
            ParamType::Boolean => "boolean",
            ParamType::Date => "date",
            ParamType::DateTime => "dateTime",
            ParamType::Literal => "literal",
            ParamType::Term => "term",
        }
    }

    /// The XSD datatype of the typed kinds.
    fn xsd(self) -> Option<&'static str> {
        Some(match self {
            ParamType::Integer => "http://www.w3.org/2001/XMLSchema#integer",
            ParamType::Decimal => "http://www.w3.org/2001/XMLSchema#decimal",
            ParamType::Double => "http://www.w3.org/2001/XMLSchema#double",
            ParamType::Boolean => "http://www.w3.org/2001/XMLSchema#boolean",
            ParamType::Date => "http://www.w3.org/2001/XMLSchema#date",
            ParamType::DateTime => "http://www.w3.org/2001/XMLSchema#dateTime",
            _ => return None,
        })
    }
}

/// A declared parameter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Parameter {
    #[serde(rename = "type")]
    pub kind: ParamType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The value used when a run gives none (in the request's form: a string, or a JSON
    /// number or boolean).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Whether a run must give a value. Defaults to `true` without a `default`; an
    /// optional parameter without a default stays unbound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    /// `literal`: the datatype IRI of the value's lexical form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datatype: Option<String>,
    /// `string`: the language tag of the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The values a run may give (in the request's form).
    #[serde(default, rename = "enum", skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<Value>>,
    /// Bind several values: each is checked as a single value and joined as a `VALUES`
    /// block at the top of the WHERE clause.
    #[serde(default, skip_serializing_if = "is_false")]
    pub list: bool,
    /// Minimum number of values for a list parameter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_items: Option<usize>,
    /// Maximum number of values for a list parameter (default [`DEFAULT_MAX_LIST_ITEMS`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
}

impl Parameter {
    fn conversion_bytes(
        &self,
        value: &Value,
        prefixes: &BTreeMap<String, String>,
        prefix_bytes: u64,
    ) -> u64 {
        let text = value.as_str().map_or(32, str::len);
        let extra = match self.kind {
            ParamType::Iri => value
                .as_str()
                .and_then(|s| s.trim().split_once(':'))
                .and_then(|(prefix, _)| prefixes.get(prefix))
                .map_or(0, String::len) as u64,
            ParamType::Term | ParamType::Literal if self.datatype.is_none() => prefix_bytes,
            _ => self
                .datatype
                .as_ref()
                .or(self.language.as_ref())
                .map_or(0, String::len) as u64,
        };
        // Reserve lexical conversion, short-prefix validation, one real prefix
        // expansion, and parser copies before converting each value. Only the
        // resulting RDF term outlives this scratch.
        //
        // For `Term` and untyped `Literal`, `sparql_term` parses `VALUES ?v { text }`
        // and `spargebra` materializes every row before arity is checked. Each
        // `DataBlockValue` token occupies at least 2 bytes (e.g. `"0 "`, `"+0"`,
        // `""`, `<>`), so reserve conservatively for up to `(text / 2) + 1` rows
        // (including `Vec` growth headroom and per-term heap allocation).
        let values_rows_bytes = if matches!(self.kind, ParamType::Term | ParamType::Literal)
            && self.datatype.is_none()
        {
            let row_bytes = std::mem::size_of::<Vec<Option<spargebra::term::GroundTerm>>>()
                .saturating_add(std::mem::size_of::<Option<spargebra::term::GroundTerm>>())
                .saturating_add(64) as u64;
            ((text as u64) / 2)
                .saturating_add(1)
                .saturating_mul(row_bytes.saturating_mul(2))
        } else {
            0
        };
        (text as u64)
            .saturating_mul(12)
            .saturating_add(values_rows_bytes)
            .saturating_add(extra.saturating_mul(4))
            .saturating_add(256)
    }

    /// Whether a run must give a value.
    pub fn is_required(&self) -> bool {
        self.required.unwrap_or(self.default.is_none())
    }
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Whether a stored definition is a query or an update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefKind {
    #[default]
    Query,
    Update,
}

impl DefKind {
    pub fn is_query(&self) -> bool {
        *self == DefKind::Query
    }
}

/// The language of a stored definition's text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Sparql,
    Graphql,
}

impl Language {
    pub fn is_sparql(&self) -> bool {
        *self == Language::Sparql
    }
}

/// Who may see a stored definition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Dataset,
    Private,
}

impl Visibility {
    pub fn is_dataset(&self) -> bool {
        *self == Visibility::Dataset
    }
}

/// A condition the dataset must meet before a stored update writes. Exactly one of `ask`
/// and `shapes` is given.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateCondition {
    /// An ASK query that must answer `true`. The update's parameters bind in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask: Option<String>,
    /// SHACL shapes in Turtle that the dataset must conform to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shapes: Option<String>,
    /// What a refused run answers.
    pub message: String,
}

impl UpdateCondition {
    /// Check the condition of an update whose parameters are `parameters`.
    fn check(&self, parameters: &BTreeMap<String, Parameter>) -> std::result::Result<(), String> {
        if self.message.trim().is_empty() {
            return Err("message must not be empty".into());
        }
        if self.message.chars().count() > MAX_REFUSAL_CHARS {
            return Err(format!(
                "message has at most {MAX_REFUSAL_CHARS} characters"
            ));
        }
        let bounded = |text: &str| {
            if text.len() > MAX_PRECONDITION_BYTES {
                return Err(format!(
                    "the text has at most {MAX_PRECONDITION_BYTES} bytes"
                ));
            }
            Ok(())
        };
        match (&self.ask, &self.shapes) {
            (Some(ask), None) => {
                bounded(ask)?;
                let parsed = parse(ask).map_err(|e| format!("ask: {e}"))?;
                if kind_of(&parsed) != Kind::Ask {
                    return Err("ask must be an ASK query".into());
                }
                if parsed.dataset().is_some() {
                    return Err("ask must not have a FROM clause".into());
                }
                crate::sparql::check_no_service(&parsed).map_err(|e| format!("ask: {e}"))?;
                let mut assigns = Vec::new();
                assigned(pattern(&parsed), &mut assigns);
                if let Some(name) = assigns.iter().find(|a| parameters.contains_key(*a)) {
                    return Err(format!("ask assigns the parameter ?{name} itself"));
                }
                Ok(())
            }
            (None, Some(shapes)) => {
                bounded(shapes)?;
                let mut shacl = false;
                for t in oxttl::TurtleParser::new().for_slice(shapes.as_bytes()) {
                    let t = t.map_err(|e| format!("shapes: {e}"))?;
                    shacl |= t
                        .predicate
                        .as_str()
                        .starts_with("http://www.w3.org/ns/shacl#");
                }
                if !shacl {
                    return Err("shapes holds no SHACL shape".into());
                }
                Ok(())
            }
            _ => Err("give exactly one of ask and shapes".into()),
        }
    }
}

/// What a client stores: the query (or update) and how to run it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Definition {
    /// The SPARQL text, or the GraphQL document, which a client may also send as
    /// `document`.
    #[serde(alias = "document")]
    pub query: String,
    /// `"sparql"` (default) or `"graphql"`.
    #[serde(default, skip_serializing_if = "Language::is_sparql")]
    pub language: Language,
    /// GraphQL: the operation to run, when the document has several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Parameters by variable name (without `?`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    /// The result format of runs that ask for none (`json`, `xml`, `csv`, `tsv`, or
    /// `turtle`, `ntriples`, `jsonld`, `rdfxml` for graphs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<String>,
    /// Offer the query as an MCP tool.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub mcp: bool,
    /// Questions in natural language that the query answers, at most [`MAX_QUESTIONS`]
    /// of at most [`MAX_QUESTION_CHARS`] characters each. The MCP tool
    /// `similar_queries` ranks stored queries by them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<String>,
    /// `"query"` (default) or `"update"`. An update definition stores one SPARQL Update
    /// request whose parameters bind through `initial_bindings`.
    #[serde(default, skip_serializing_if = "DefKind::is_query")]
    pub kind: DefKind,
    /// The principal that owns a private definition. Set by the server on creation,
    /// never taken from the body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// `"dataset"` (default, visible to all readers) or `"private"` (visible only to
    /// the owner and to admins).
    #[serde(default, skip_serializing_if = "Visibility::is_dataset")]
    pub visibility: Visibility,
    /// Conditions of a stored update, checked in order on the head the update would
    /// change, with the writer lock held. The first one that fails refuses the run with
    /// its message, and nothing is written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preconditions: Vec<UpdateCondition>,
    /// Whether a run of a stored update must be staged for review: it commits on a
    /// branch and is refused on `main`, where only a preview runs.
    #[serde(default, skip_serializing_if = "is_false")]
    pub review: bool,
    /// The metric that the query's rows are the facts of (see [`metric`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<metric::Metric>,
}

/// The kind of a stored definition's text after checking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Kind {
    Select,
    Ask,
    Construct,
    Describe,
    Update,
    /// A GraphQL document, whose operation is a query.
    Graphql,
}

/// A query name: `[A-Za-z0-9_-]`, starting with a letter or digit, at most
/// [`MAX_NAME`] characters.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn valid_param_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn invalid(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}

/// Whether `?name` or `$name` occurs in the text as a whole variable.
fn mentions(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    for (i, _) in text.match_indices(name) {
        let before = i.checked_sub(1).map(|j| bytes[j]);
        let after = bytes.get(i + name.len()).copied();
        if matches!(before, Some(b'?' | b'$'))
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80)
        {
            return true;
        }
    }
    false
}

/// Variables a pattern assigns: `BIND … AS ?v`, `VALUES ?v`, aggregates and projected
/// expressions (`(… AS ?v)`, which become `Extend`).
fn assigned(p: &GraphPattern, out: &mut Vec<String>) {
    use GraphPattern as G;
    match p {
        G::Bgp { .. } | G::Path { .. } => {}
        G::Join { left, right }
        | G::Lateral { left, right }
        | G::LeftJoin { left, right, .. }
        | G::Union { left, right }
        | G::Minus { left, right }
        | G::SemiJoin { left, right }
        | G::AntiJoin { left, right } => {
            assigned(left, out);
            assigned(right, out);
        }
        G::Filter { inner, .. }
        | G::Graph { inner, .. }
        | G::Project { inner, .. }
        | G::Distinct { inner }
        | G::Reduced { inner }
        | G::Slice { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Service { inner, .. } => assigned(inner, out),
        G::Extend {
            inner, variable, ..
        }
        | G::Assign {
            inner, variable, ..
        } => {
            out.push(variable.as_str().to_string());
            assigned(inner, out);
        }
        G::Unfold {
            inner,
            variable,
            second,
            ..
        } => {
            out.push(variable.as_str().to_string());
            out.extend(second.iter().map(|v| v.as_str().to_string()));
            assigned(inner, out);
        }
        G::Values { variables, .. } => {
            out.extend(variables.iter().map(|v| v.as_str().to_string()));
        }
        G::Group {
            inner, aggregates, ..
        } => {
            out.extend(aggregates.iter().map(|(v, _)| v.as_str().to_string()));
            assigned(inner, out);
        }
    }
}

/// Parse a stored query's text (no predeclared prefixes: stored queries are
/// self-contained).
pub fn parse(text: &str) -> Result<Query> {
    Ok(SparqlParser::new().parse_query(text)?)
}

/// Parse a stored update's text.
pub fn parse_update(text: &str) -> Result<spargebra::Update> {
    Ok(SparqlParser::new().parse_update(text)?)
}

fn kind_of(q: &Query) -> Kind {
    match q {
        Query::Select { .. } => Kind::Select,
        Query::Ask { .. } => Kind::Ask,
        Query::Construct { .. } => Kind::Construct,
        Query::Describe { .. } => Kind::Describe,
    }
}

fn pattern(q: &Query) -> &GraphPattern {
    match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    }
}

/// Collect the WHERE patterns and their assigned variables from an update's operations.
fn update_patterns(ops: &[spargebra::GraphUpdateOperation]) -> Vec<&GraphPattern> {
    ops.iter()
        .filter_map(|op| match op {
            spargebra::GraphUpdateOperation::DeleteInsert { pattern, .. } => Some(pattern.as_ref()),
            _ => None,
        })
        .collect()
}

/// Whether an update has at least one DELETE/INSERT operation with a WHERE clause
/// (where initial_bindings can take effect). Data-only operations (INSERT DATA,
/// DELETE DATA) take no variables.
fn has_where_clause(ops: &[spargebra::GraphUpdateOperation]) -> bool {
    ops.iter()
        .any(|op| matches!(op, spargebra::GraphUpdateOperation::DeleteInsert { .. }))
}

impl Definition {
    /// Whether the text is a GraphQL document.
    pub fn is_graphql(&self) -> bool {
        self.language == Language::Graphql
    }

    /// The checks of a GraphQL definition that need no schema. The adapter validates the
    /// document against the installed schema.
    fn check_graphql(&self) -> Result<Kind> {
        if self.kind != DefKind::Query {
            return Err(invalid(
                "a GraphQL definition has kind \"query\"; mutations are not stored",
            ));
        }
        if !self.preconditions.is_empty() || self.review {
            return Err(invalid(
                "preconditions and review apply to stored updates only",
            ));
        }
        if self.metric.is_some() {
            return Err(invalid("metric: the facts of a metric are a SPARQL SELECT"));
        }
        if self.query.trim().is_empty() {
            return Err(invalid("the GraphQL document is empty"));
        }
        if !self.parameters.is_empty() {
            return Err(invalid(
                "parameters: the parameters of a GraphQL definition are the variables of its operation",
            ));
        }
        if self.results.is_some() {
            return Err(invalid(
                "results: a GraphQL definition answers with a GraphQL response and has no result format",
            ));
        }
        Ok(Kind::Graphql)
    }

    /// Check the definition: the text is one query (or one update when `kind` is
    /// `"update"`), every parameter is a variable of it that the query does not assign,
    /// and defaults, allowed values and the result format fit. Returns the kind. Of a
    /// GraphQL definition this checks only what needs no schema.
    pub fn check(&self) -> Result<Kind> {
        if self.query.len() > MAX_QUERY_BYTES {
            return Err(invalid(format!("query: at most {MAX_QUERY_BYTES} bytes")));
        }
        if self.questions.len() > MAX_QUESTIONS {
            return Err(invalid(format!(
                "questions: at most {MAX_QUESTIONS} questions"
            )));
        }
        for q in &self.questions {
            if q.trim().is_empty() {
                return Err(invalid("questions: a question must not be empty"));
            }
            if q.chars().count() > MAX_QUESTION_CHARS {
                return Err(invalid(format!(
                    "questions: a question has at most {MAX_QUESTION_CHARS} characters"
                )));
            }
        }
        if self.visibility == Visibility::Private && self.owner.is_none() {
            return Err(invalid("a private definition must have an owner"));
        }
        if self.is_graphql() {
            return self.check_graphql();
        }
        if self.operation_name.is_some() {
            return Err(invalid(
                "operationName applies to language \"graphql\" only",
            ));
        }
        let (kind, assigns) = match self.kind {
            DefKind::Query => {
                let parsed = parse(&self.query).map_err(|e| {
                    if SparqlParser::new().parse_update(&self.query).is_ok() {
                        invalid("only queries can be stored with kind \"query\"; use kind \"update\" for updates")
                    } else {
                        e
                    }
                })?;
                let kind = kind_of(&parsed);
                let mut assigns = Vec::new();
                assigned(pattern(&parsed), &mut assigns);
                (kind, assigns)
            }
            DefKind::Update => {
                let parsed = parse_update(&self.query).map_err(|e| {
                    if SparqlParser::new().parse_query(&self.query).is_ok() {
                        invalid("only updates can be stored with kind \"update\"; use kind \"query\" for queries")
                    } else {
                        e
                    }
                })?;
                if parsed.operations.is_empty() {
                    return Err(invalid("the update text has no operations"));
                }
                let mut assigns = Vec::new();
                for p in update_patterns(&parsed.operations) {
                    assigned(p, &mut assigns);
                }
                if !self.parameters.is_empty() && !has_where_clause(&parsed.operations) {
                    return Err(invalid(
                        "parameters require a DELETE/INSERT operation with a WHERE clause; \
                         INSERT DATA and DELETE DATA take no variables",
                    ));
                }
                (Kind::Update, assigns)
            }
        };
        if self.kind == DefKind::Query && (!self.preconditions.is_empty() || self.review) {
            return Err(invalid(
                "preconditions and review apply to stored updates only",
            ));
        }
        if self.preconditions.len() > MAX_PRECONDITIONS {
            return Err(invalid(format!(
                "preconditions: at most {MAX_PRECONDITIONS} conditions"
            )));
        }
        for (i, c) in self.preconditions.iter().enumerate() {
            c.check(&self.parameters)
                .map_err(|e| invalid(format!("preconditions[{i}]: {e}")))?;
        }
        if let Some(m) = &self.metric {
            m.check(self).map_err(|e| invalid(format!("metric: {e}")))?;
        }
        let reserved_extra = match self.kind {
            DefKind::Update => RESERVED_UPDATE,
            DefKind::Query => &[],
        };
        for (name, p) in &self.parameters {
            if !valid_param_name(name) {
                return Err(invalid(format!(
                    "parameter '{name}': a name is a SPARQL variable name of letters, digits and _, without ?"
                )));
            }
            if RESERVED.contains(&name.as_str()) || reserved_extra.contains(&name.as_str()) {
                return Err(invalid(format!(
                    "parameter '{name}': the name is reserved for a request parameter"
                )));
            }
            if !mentions(&self.query, name) {
                return Err(invalid(format!(
                    "parameter '{name}': the {} has no variable ?{name}",
                    match self.kind {
                        DefKind::Query => "query",
                        DefKind::Update => "update",
                    }
                )));
            }
            if assigns.iter().any(|a| a == name) {
                return Err(invalid(format!(
                    "parameter '{name}': the {} assigns ?{name} itself (BIND, VALUES or AS)",
                    match self.kind {
                        DefKind::Query => "query",
                        DefKind::Update => "update",
                    }
                )));
            }
            if p.datatype.is_some() && p.kind != ParamType::Literal {
                return Err(invalid(format!(
                    "parameter '{name}': datatype applies to type literal only"
                )));
            }
            if let Some(dt) = &p.datatype {
                NamedNode::new(dt.as_str())
                    .map_err(|e| invalid(format!("parameter '{name}': datatype: {e}")))?;
            }
            if p.language.is_some() && p.kind != ParamType::String {
                return Err(invalid(format!(
                    "parameter '{name}': language applies to type string only"
                )));
            }
            if let Some(l) = &p.language {
                Literal::new_language_tagged_literal("", l.as_str())
                    .map_err(|e| invalid(format!("parameter '{name}': language: {e}")))?;
            }
            if p.list {
                let max = p.max_items.unwrap_or(DEFAULT_MAX_LIST_ITEMS);
                if max > MAX_LIST_ITEMS {
                    return Err(invalid(format!(
                        "parameter '{name}': maxItems {max} exceeds the ceiling of {MAX_LIST_ITEMS}"
                    )));
                }
                if let Some(min) = p.min_items
                    && min > max
                {
                    return Err(invalid(format!(
                        "parameter '{name}': minItems {min} exceeds maxItems {max}"
                    )));
                }
                if p.allowed.is_some() {
                    return Err(invalid(format!(
                        "parameter '{name}': enum is not supported for list parameters"
                    )));
                }
            } else if p.min_items.is_some() || p.max_items.is_some() {
                return Err(invalid(format!(
                    "parameter '{name}': minItems and maxItems require list: true"
                )));
            }
            let none = BTreeMap::new();
            if let Some(d) = &p.default {
                if p.list {
                    let arr = d.as_array().ok_or_else(|| {
                        invalid(format!(
                            "parameter '{name}': default of a list must be an array"
                        ))
                    })?;
                    list_len(p, arr.len())
                        .map_err(|e| invalid(format!("parameter '{name}': default: {e}")))?;
                    for v in arr {
                        term(name, p, v, &none)
                            .map_err(|e| invalid(format!("parameter '{name}': default: {e}")))?;
                    }
                } else {
                    term(name, p, d, &none)
                        .map_err(|e| invalid(format!("parameter '{name}': default: {e}")))?;
                }
            }
            for v in p.allowed.iter().flatten() {
                term(name, p, v, &none)
                    .map_err(|e| invalid(format!("parameter '{name}': enum: {e}")))?;
            }
        }
        let lists = self.parameters.values().filter(|p| p.list).count();
        if lists > MAX_LIST_PARAMS {
            return Err(invalid(format!(
                "parameters: at most {MAX_LIST_PARAMS} list parameters, not {lists}"
            )));
        }
        if let Some(r) = &self.results {
            match kind {
                Kind::Update | Kind::Graphql => {
                    return Err(invalid(
                        "results: an update definition does not have a result format",
                    ));
                }
                Kind::Select | Kind::Ask => {
                    if !SOLUTION_FORMATS.contains(&r.as_str()) {
                        return Err(invalid(format!(
                            "results: '{r}' is not a format of this query; use {}",
                            SOLUTION_FORMATS.join(", ")
                        )));
                    }
                }
                Kind::Construct | Kind::Describe => {
                    if !GRAPH_FORMATS.contains(&r.as_str()) {
                        return Err(invalid(format!(
                            "results: '{r}' is not a format of this query; use {}",
                            GRAPH_FORMATS.join(", ")
                        )));
                    }
                }
            }
        }
        Ok(kind)
    }

    /// Whether a run of this update is governed: it has preconditions or is staged for
    /// review. A governed run names its definition in its commit and in the audit log.
    pub fn is_governed(&self) -> bool {
        self.review || !self.preconditions.is_empty()
    }

    /// The result of binding parameters: single-value bindings go into
    /// `initial_bindings`, list parameters go into `list_bindings` for rewriting into
    /// `VALUES` blocks.
    pub fn bind(
        &self,
        given: &BTreeMap<String, Value>,
        prefixes: &BTreeMap<String, String>,
    ) -> Result<Bindings> {
        self.bind_multi(given, prefixes, None, 0)
    }

    /// Bind under the request's admission. Keep the reservation until the
    /// bindings, including those moved into query options, have been dropped.
    pub fn bind_prepared(
        &self,
        given: &BTreeMap<String, Value>,
        store: &crate::store::Store,
        held: &mut Reservation,
    ) -> Result<Bindings> {
        let mut scratch = held.preparation().reserve(0)?;
        let prefixes = if self.parameters.is_empty() {
            BTreeMap::new()
        } else {
            store.binding_prefixes(&mut scratch)?
        };
        self.bind_multi(given, &prefixes, Some(held), scratch.bytes())
    }

    /// Bind parameter values, supporting both single and list parameters.
    fn bind_multi(
        &self,
        given: &BTreeMap<String, Value>,
        prefixes: &BTreeMap<String, String>,
        mut held: Option<&mut Reservation>,
        prefix_bytes: u64,
    ) -> Result<Bindings> {
        if self.is_graphql() {
            return Err(invalid(
                "a stored GraphQL query does not run as SPARQL; run it through the GraphQL endpoint",
            ));
        }
        for k in given.keys() {
            if let Some(h) = &held {
                h.preparation().check()?;
            }
            if !self.parameters.contains_key(k) {
                let known: Vec<&str> = self.parameters.keys().map(String::as_str).collect();
                let what = match self.kind {
                    DefKind::Query => "query",
                    DefKind::Update => "update",
                };
                return Err(invalid(if known.is_empty() {
                    format!("unknown parameter '{k}': this {what} has no parameters")
                } else {
                    format!(
                        "unknown parameter '{k}': the parameters are {}",
                        known.join(", ")
                    )
                }));
            }
        }
        let mut initial = Vec::new();
        let mut lists = Vec::new();
        // every list value of the run, against the ceiling of one list
        let mut total = 0usize;
        for (name, p) in &self.parameters {
            if let Some(h) = &mut held {
                // Vec growth can allocate four slots on the first push.
                h.grow_by((name.len() + 4 * size_of::<(String, Term)>()) as u64)?;
            }
            let bind_term = |v: &Value, held: Option<&mut Reservation>| -> Result<Term> {
                let _scratch = held
                    .as_ref()
                    .map(|h| {
                        h.preparation()
                            .reserve(p.conversion_bytes(v, prefixes, prefix_bytes))
                    })
                    .transpose()?;
                let t = term(name, p, v, prefixes)
                    .map_err(|e| invalid(format!("parameter '{name}': {e}")))?;
                if let Some(h) = held {
                    h.grow_by(term_heap_bytes(&t) as u64)?;
                }
                Ok(t)
            };
            if p.list {
                let values: &[Value] = match given.get(name) {
                    Some(Value::Array(arr)) => arr,
                    Some(v) if !v.is_null() => std::slice::from_ref(v),
                    _ => match p.default.as_ref() {
                        Some(Value::Array(arr)) => arr,
                        Some(v) => std::slice::from_ref(v),
                        None if p.is_required() => {
                            return Err(invalid(format!(
                                "missing parameter '{name}' (list of {})",
                                p.kind.name()
                            )));
                        }
                        None => continue,
                    },
                };
                list_len(p, values.len())
                    .map_err(|e| invalid(format!("parameter '{name}': {e}")))?;
                total = total.saturating_add(values.len());
                if total > MAX_LIST_ITEMS {
                    return Err(invalid(format!(
                        "the list parameters have more than {MAX_LIST_ITEMS} values in all"
                    )));
                }
                if let Some(h) = &mut held {
                    h.grow_by((values.len() * size_of::<Term>()) as u64)?;
                }
                let mut terms = Vec::with_capacity(values.len());
                for v in values {
                    terms.push(bind_term(v, held.as_deref_mut())?);
                }
                lists.push((name.clone(), terms));
            } else {
                let v = match given.get(name).or(p.default.as_ref()) {
                    Some(v) => v,
                    None if p.is_required() => {
                        return Err(invalid(format!(
                            "missing parameter '{name}' ({})",
                            p.kind.name()
                        )));
                    }
                    None => continue,
                };
                // reject arrays for non-list parameters
                if v.is_array() {
                    return Err(invalid(format!(
                        "parameter '{name}': multiple values require list: true in the definition"
                    )));
                }
                let t = bind_term(v, held.as_deref_mut())?;
                if let Some(allowed) = &p.allowed {
                    let mut ok = false;
                    for a in allowed {
                        let mut temporary = held
                            .as_ref()
                            .map(|h| h.preparation().reserve(0))
                            .transpose()?;
                        match bind_term(a, temporary.as_mut()) {
                            Ok(candidate) if candidate == t => {
                                ok = true;
                                break;
                            }
                            Ok(_) | Err(Error::Invalid(_)) => {}
                            Err(e) => return Err(e),
                        }
                    }
                    if !ok {
                        return Err(invalid(format!(
                            "parameter '{name}': {t} is not one of the allowed values"
                        )));
                    }
                }
                initial.push((name.clone(), t));
            }
        }
        Ok(Bindings { initial, lists })
    }
}

/// The text of a request value: a string as is, a number or boolean in JSON syntax.
fn text_of(v: &Value) -> std::result::Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err("expected a string, a number or a boolean".into()),
    }
}

#[cfg(test)]
static REAL_PREFIX_PARSES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn parse_single_values_term(
    text: &str,
    t: &str,
    parser: SparqlParser,
) -> std::result::Result<Term, String> {
    let q = parser
        .parse_query(&format!("SELECT * {{ VALUES ?v {{ {t} }} }}"))
        .map_err(|_| format!("'{text}' is not an IRI or literal in SPARQL syntax"))?;
    let bad = || format!("'{text}' is not a single IRI or literal");
    let Query::Select { pattern, .. } = q else {
        return Err(bad());
    };
    let GraphPattern::Project { inner, variables } = pattern else {
        return Err(bad());
    };
    let GraphPattern::Values {
        variables: vars,
        bindings,
    } = *inner
    else {
        return Err(bad());
    };
    if variables.len() != 1 || vars.len() != 1 || bindings.len() != 1 {
        return Err(bad());
    }
    match bindings
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next())
    {
        Some(Some(spargebra::term::GroundTerm::NamedNode(n))) => Ok(Term::NamedNode(n)),
        Some(Some(spargebra::term::GroundTerm::Literal(l))) => Ok(Term::Literal(l)),
        _ => Err(bad()),
    }
}

/// One term in SPARQL syntax: an IRI, a prefixed name or a literal. It is parsed as the
/// only value of a `VALUES` block, and anything but exactly one term is refused.
///
/// When prefixes are present, we first validate single-term arity using tiny dummy
/// namespaces so malformed multi-term payloads (e.g. `ex:a+1ex:a+1...`) cannot expand
/// unbounded 4 KiB namespaces before `bindings.len() != 1` rejects them.
fn sparql_term(
    text: &str,
    prefixes: &BTreeMap<String, String>,
) -> std::result::Result<Term, String> {
    let t = text.trim();
    if t.is_empty()
        || (t.contains(['{', '}', '\n', '\r']) && !t.starts_with('"') && !t.starts_with('\''))
    {
        return Err(format!("'{text}' is not a term"));
    }
    if !prefixes.is_empty() {
        let mut probe = SparqlParser::new();
        for (idx, p) in prefixes.keys().enumerate() {
            probe = probe
                .with_prefix(p, format!("urn:p{idx}:"))
                .map_err(|e| e.to_string())?;
        }
        // Reject multi-term or syntactically invalid input before real namespaces expand.
        let _ = parse_single_values_term(text, t, probe)?;
    }
    #[cfg(test)]
    REAL_PREFIX_PARSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut parser = SparqlParser::new();
    for (p, ns) in prefixes {
        parser = parser.with_prefix(p, ns).map_err(|e| e.to_string())?;
    }
    parse_single_values_term(text, t, parser)
}

fn checked(l: Literal) -> std::result::Result<Term, String> {
    if crate::xsd::is_valid(&l) {
        Ok(Term::Literal(l))
    } else {
        Err(format!(
            "'{}' is not a valid {}",
            l.value(),
            l.datatype().as_str()
        ))
    }
}

/// The term of one value of parameter `p`.
fn term(
    name: &str,
    p: &Parameter,
    v: &Value,
    prefixes: &BTreeMap<String, String>,
) -> std::result::Result<Term, String> {
    let _ = name;
    let text = text_of(v)?;
    match p.kind {
        ParamType::Iri => {
            let t = text.trim();
            let iri = if let Some(i) = t.strip_prefix('<').and_then(|i| i.strip_suffix('>')) {
                i.to_string()
            } else if let Some((pfx, local)) = t.split_once(':')
                && !local.starts_with("//")
                && let Some(ns) = prefixes.get(pfx)
            {
                format!("{ns}{local}")
            } else {
                t.to_string()
            };
            NamedNode::new(iri.as_str())
                .map(Term::NamedNode)
                .map_err(|e| format!("'{text}' is not an IRI: {e}"))
        }
        ParamType::String => Ok(Term::Literal(match &p.language {
            Some(l) => Literal::new_language_tagged_literal(text, l)
                .map_err(|e| format!("language: {e}"))?,
            None => Literal::new_simple_literal(text),
        })),
        ParamType::Literal if p.datatype.is_some() => {
            let dt = NamedNode::new(p.datatype.as_deref().unwrap_or_default())
                .map_err(|e| e.to_string())?;
            checked(Literal::new_typed_literal(text, dt))
        }
        ParamType::Literal => match sparql_term(&text, prefixes)? {
            Term::Literal(l) => checked(l),
            _ => Err(format!("'{text}' is not a literal")),
        },
        ParamType::Term => match sparql_term(&text, prefixes)? {
            Term::Literal(l) => checked(l),
            t => Ok(t),
        },
        k => {
            let dt = NamedNode::new_unchecked(k.xsd().unwrap_or_default());
            checked(Literal::new_typed_literal(text.trim(), dt))
        }
    }
}

/// Whether `n` values fit list parameter `p`'s `minItems` and `maxItems`.
fn list_len(p: &Parameter, n: usize) -> std::result::Result<(), String> {
    let max = p.max_items.unwrap_or(DEFAULT_MAX_LIST_ITEMS);
    if n > max {
        return Err(format!("{n} values exceeds the maximum of {max}"));
    }
    if let Some(min) = p.min_items
        && n < min
    {
        return Err(format!("{n} values is below the minimum of {min}"));
    }
    Ok(())
}

/// The result of [`Definition::bind`]: single-value and list bindings.
#[derive(Clone, Debug, Default)]
pub struct Bindings {
    /// Single-value bindings that go into `QueryOptions::initial_bindings`.
    pub initial: Vec<(String, Term)>,
    /// List bindings that become `VALUES` blocks joined with the WHERE clause.
    pub lists: Vec<(String, Vec<Term>)>,
}

impl Bindings {
    pub fn is_empty(&self) -> bool {
        self.initial.is_empty() && self.lists.is_empty()
    }

    /// The bindings of the variables that occur in `text`. A list bound in a query that
    /// does not use it would still join its rows.
    pub fn mentioned_in(&self, text: &str) -> Bindings {
        Bindings {
            initial: self
                .initial
                .iter()
                .filter(|(name, _)| mentions(text, name))
                .cloned()
                .collect(),
            lists: self
                .lists
                .iter()
                .filter(|(name, _)| mentions(text, name))
                .cloned()
                .collect(),
        }
    }
}

// ----------------------------------------------------------------- versions ------

/// The metadata of one version of a query.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    /// 1 for the first version, then one more per change.
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<u64>,
    /// RFC 3339 UTC.
    pub created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The account behind `author`, such as `user:bob`. Every credential of an account
    /// has the same value here, while `author` may name the credential. It is absent
    /// when the caller had no account. Only an independent review of a metric reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The dataset's head commit when the version was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset_commit: Option<u64>,
    /// Hex SHA-256 over the parent's digest and the definition's JSON.
    pub digest: String,
}

/// One stored version: its metadata and its definition.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stored {
    #[serde(flatten)]
    pub version: Version,
    pub definition: Definition,
}

impl Stored {
    /// Check the definition a run resolved against the version and the digest its caller
    /// expects. Version numbers start again when a definition is deleted and created
    /// anew, so only the digest pins its content.
    pub fn check_pins(&self, version: Option<u64>, digest: Option<&str>) -> Result<()> {
        if let Some(want) = version
            && want != self.version.version
        {
            return Err(Error::PreconditionFailed(format!(
                "ifVersion: the definition is at version {}, not {want}",
                self.version.version
            )));
        }
        if let Some(want) = digest
            && want != self.version.digest
        {
            return Err(Error::PreconditionFailed(format!(
                "ifDigest: version {} of the definition has another digest",
                self.version.version
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Entry {
    /// oldest first; the last one is current
    versions: Vec<Stored>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct FileDoc {
    format: u32,
    /// the dataset-visible queries, by name
    queries: BTreeMap<String, Entry>,
    /// the private queries, by owner and then by name (format 2): names are scoped by
    /// owner, so one owner's name never reveals another's
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    private: BTreeMap<String, BTreeMap<String, Entry>>,
}

impl FileDoc {
    /// The document of the bytes of a [`FILE`].
    fn parse(bytes: &[u8]) -> Result<FileDoc> {
        let v: Value =
            serde_json::from_slice(bytes).map_err(|e| invalid(format!("{FILE}: {e}")))?;
        // a newer format is Unsupported, a malformed file is not
        crate::formats::check_settings(FILE, &v)?;
        let mut doc: FileDoc =
            serde_json::from_value(v).map_err(|e| invalid(format!("{FILE}: {e}")))?;
        doc.place_private();
        Ok(doc)
    }

    fn is_empty(&self) -> bool {
        self.queries.is_empty() && self.private.values().all(BTreeMap::is_empty)
    }

    /// Remove and return the entry `name` of `slot`.
    fn take(&mut self, name: &str, slot: &Slot) -> Option<Entry> {
        match slot {
            Slot::Dataset => self.queries.remove(name),
            Slot::Private(o) => {
                let m = self.private.get_mut(o)?;
                let e = m.remove(name);
                if m.is_empty() {
                    self.private.remove(o);
                }
                e
            }
        }
    }

    /// Move every entry of `queries` whose current version is private under its owner,
    /// so a file that keeps one there never shows it to other callers.
    fn place_private(&mut self) {
        let misplaced: Vec<(String, String)> = self
            .queries
            .iter()
            .filter_map(|(n, e)| {
                let d = &e.versions.last()?.definition;
                (d.visibility == Visibility::Private)
                    .then(|| Some((n.clone(), d.owner.clone()?)))
                    .flatten()
            })
            .collect();
        for (name, owner) in misplaced {
            let mine = self.private.entry(owner).or_default();
            if mine.contains_key(&name) {
                continue;
            }
            if let Some(e) = self.queries.remove(&name) {
                mine.insert(name, e);
            }
        }
    }
}

/// Where an entry lives: among the dataset-visible queries or an owner's private ones.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    Dataset,
    Private(String),
}

/// Who asks the catalog: its identity (`None` for the anonymous and the local caller,
/// which cannot own private queries), whether it administers the dataset, the owner
/// whose private queries it names (only its own, unless it is an admin), and whether it
/// is the trusted caller of the library API.
#[derive(Clone, Copy, Debug, Default)]
pub struct Viewer<'a> {
    pub name: Option<&'a str>,
    pub admin: bool,
    pub owner: Option<&'a str>,
    /// Only the trusted caller creates a private definition for an owner it names.
    /// Another caller names an owner only to reach that owner's existing definitions,
    /// so a write naming an owner without one is [`Error::NotFound`].
    pub trusted: bool,
}

impl<'a> Viewer<'a> {
    /// The trusted caller of the library API, the CLI and the bindings: an admin
    /// without an identity, which resolves dataset-visible names.
    pub const TRUSTED: Viewer<'static> = Viewer {
        name: None,
        admin: true,
        owner: None,
        trusted: true,
    };

    /// A caller that is not an admin.
    pub fn user(name: &'a str) -> Viewer<'a> {
        Viewer {
            name: Some(name),
            admin: false,
            owner: None,
            trusted: false,
        }
    }

    /// The same caller, naming the private queries of `owner`.
    pub fn with_owner(self, owner: Option<&'a str>) -> Viewer<'a> {
        Viewer { owner, ..self }
    }

    fn may_name_owner(&self, owner: &str) -> bool {
        self.admin || self.name == Some(owner)
    }
}

/// Who saves a version, and the version a client expects to replace.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub author: Option<String>,
    pub message: Option<String>,
    pub dataset_commit: Option<u64>,
    /// Fail with [`Error::PreconditionFailed`] unless the current version is this one
    /// (`Some(0)`: the query must not exist yet).
    pub if_version: Option<u64>,
}

/// The outcome of a [`Catalog::put`].
#[derive(Clone, Debug)]
pub struct Saved {
    pub stored: Stored,
    /// `false`: the definition equals the current one and no version was added.
    pub changed: bool,
    pub created: bool,
}

/// The stored queries of one dataset, kept in memory and written to `<root>/queries.json`
/// (in-memory datasets keep them in memory only).
pub struct Catalog {
    root: Option<PathBuf>,
    doc: RwLock<FileDoc>,
    /// why the file could not be read ([`Catalog::open_or_broken`]); changes are refused
    broken: Option<String>,
}

fn digest(parent: Option<&str>, def: &Definition) -> String {
    let mut h = Sha256::new();
    h.update(parent.unwrap_or("").as_bytes());
    h.update([0u8]);
    h.update(serde_json::to_vec(def).unwrap_or_default());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

impl Catalog {
    /// The catalog of a database directory (`None`: in memory). A missing file is an
    /// empty catalog; a malformed one is an error.
    pub fn open(root: Option<&Path>) -> Result<Catalog> {
        let doc = match root {
            Some(r) => match std::fs::read(r.join(FILE)) {
                Ok(b) => FileDoc::parse(&b)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileDoc {
                    format: FORMAT,
                    ..Default::default()
                },
                Err(e) => return Err(e.into()),
            },
            None => FileDoc {
                format: FORMAT,
                ..Default::default()
            },
        };
        Ok(Catalog {
            root: root.map(Path::to_path_buf),
            doc: RwLock::new(doc),
            broken: None,
        })
    }

    /// The in-memory catalog of the bytes of a [`FILE`], with every version it keeps. It
    /// is independent of the catalog the bytes came from.
    pub fn from_settings(bytes: &[u8]) -> Result<Catalog> {
        Ok(Catalog {
            root: None,
            doc: RwLock::new(FileDoc::parse(bytes)?),
            broken: None,
        })
    }

    /// The bytes of this catalog's [`FILE`], or `None` when it has no queries. They hold
    /// the private queries too, so they are only for a copy of the whole dataset.
    pub fn settings_bytes(&self) -> Result<Option<Vec<u8>>> {
        self.writable()?;
        let doc = self.doc.read();
        if doc.is_empty() {
            return Ok(None);
        }
        crate::formats::settings_to_vec(FILE, &*doc).map(Some)
    }

    /// [`Catalog::open`], or, when the file cannot be read, an empty catalog that refuses
    /// changes (so a malformed file is never overwritten) and names the problem.
    pub fn open_or_broken(root: Option<&Path>) -> Catalog {
        Catalog::open(root).unwrap_or_else(|e| Catalog {
            root: root.map(Path::to_path_buf),
            doc: RwLock::new(FileDoc {
                format: FORMAT,
                ..Default::default()
            }),
            broken: Some(e.to_string()),
        })
    }

    /// Why the file could not be read, if it could not.
    pub fn broken(&self) -> Option<&str> {
        self.broken.as_deref()
    }

    /// Reload stored queries from `<root>/queries.json` into the live in-memory catalog
    /// (used when a read replica installs updated followed settings from its primary).
    pub fn reload_from_disk(&self) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let doc = match std::fs::read(root.join(FILE)) {
            Ok(b) => FileDoc::parse(&b)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileDoc {
                format: FORMAT,
                ..Default::default()
            },
            Err(e) => return Err(e.into()),
        };
        *self.doc.write() = doc;
        Ok(())
    }

    fn writable(&self) -> Result<()> {
        match &self.broken {
            Some(e) => Err(Error::Conflict(format!(
                "the stored queries cannot be changed until {FILE} is fixed or removed: {e}"
            ))),
            None => Ok(()),
        }
    }

    /// Every query at its latest version: the dataset-visible ones by name, then each
    /// owner's private ones. This is the trusted listing; [`Catalog::list_visible`]
    /// filters for a caller.
    pub fn list(&self) -> Vec<(String, Stored)> {
        let doc = self.doc.read();
        let shared = doc
            .queries
            .iter()
            .filter_map(|(n, e)| Some((n.clone(), e.versions.last()?.clone())));
        let private = doc
            .private
            .values()
            .flat_map(|m| m.iter())
            .filter_map(|(n, e)| Some((n.clone(), e.versions.last()?.clone())));
        shared.chain(private).collect()
    }

    /// The dataset-visible query `name` at `version`, or its latest version (the trusted
    /// lookup; [`Catalog::get_visible`] resolves private queries for a caller).
    pub fn get(&self, name: &str, version: Option<u64>) -> Option<Stored> {
        self.get_visible(name, version, Viewer::TRUSTED)
    }

    /// [`get`](Self::get), the dataset-visible lookup, that waits for a catalog write, which holds the catalog while
    /// it saves the file, only while `check` answers `Ok`, and answers its error
    /// otherwise. A merge gate looks stored queries up this way under a branch writer.
    pub fn get_until(
        &self,
        name: &str,
        version: Option<u64>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<Stored>> {
        let doc = loop {
            check()?;
            if let Some(doc) = self.doc.try_read_for(std::time::Duration::from_millis(20)) {
                break doc;
            }
        };
        let Some(e) = doc.queries.get(name) else {
            return Ok(None);
        };
        Ok(match version {
            None => e.versions.last().cloned(),
            Some(v) => e.versions.iter().find(|s| s.version.version == v).cloned(),
        })
    }

    /// Hold the catalog as a write does while it saves, until the guard is dropped. Tests
    /// of lookups behind a write use it.
    #[cfg(any(test, feature = "failpoints"))]
    pub fn hold_writes(&self) -> impl Sized + '_ {
        self.doc.write()
    }

    /// The kept versions of the dataset-visible query `name`, newest first.
    pub fn versions(&self, name: &str) -> Option<Vec<Version>> {
        self.versions_visible(name, Viewer::TRUSTED)
    }

    fn save(&self, doc: &FileDoc) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let path = root.join(FILE);
        if doc.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
        }
        let bytes = crate::formats::settings_to_vec(FILE, doc)?;
        crate::store::write_atomic(&path, &bytes)?;
        Ok(())
    }

    /// Whether `v` may see this version: a dataset-visible version is seen by every
    /// caller, a private one by its owner and by admins.
    fn version_visible(stored: &Stored, v: Viewer<'_>) -> bool {
        match stored.definition.visibility {
            Visibility::Dataset => true,
            Visibility::Private => {
                v.admin || (v.name.is_some() && stored.definition.owner.as_deref() == v.name)
            }
        }
    }

    /// The entry `name` resolves to for `v`: the private entry of the owner `v` names
    /// (its own, or any for an admin), else `v`'s own private entry, else the
    /// dataset-visible entry. Another owner's private entry never resolves for a
    /// non-admin, so a hidden name answers as an unused one.
    fn resolve(doc: &FileDoc, name: &str, v: Viewer<'_>) -> Option<Slot> {
        if let Some(o) = v.owner {
            if !v.may_name_owner(o) {
                return None;
            }
            return doc
                .private
                .get(o)
                .is_some_and(|m| m.contains_key(name))
                .then(|| Slot::Private(o.to_string()));
        }
        if let Some(n) = v.name
            && doc.private.get(n).is_some_and(|m| m.contains_key(name))
        {
            return Some(Slot::Private(n.to_string()));
        }
        doc.queries.contains_key(name).then_some(Slot::Dataset)
    }

    fn entry<'d>(doc: &'d FileDoc, name: &str, slot: &Slot) -> Option<&'d Entry> {
        match slot {
            Slot::Dataset => doc.queries.get(name),
            Slot::Private(o) => doc.private.get(o)?.get(name),
        }
    }

    /// The current version of every query `v` may see: the dataset-visible ones, `v`'s
    /// own private ones, and for an admin every owner's private ones.
    pub fn list_visible(&self, v: Viewer<'_>) -> Vec<(String, Stored)> {
        let doc = self.doc.read();
        let mut out: Vec<(String, Stored)> = doc
            .queries
            .iter()
            .filter_map(|(n, e)| Some((n.clone(), e.versions.last()?.clone())))
            .collect();
        for (owner, m) in &doc.private {
            if !(v.admin || v.name == Some(owner.as_str())) {
                continue;
            }
            out.extend(
                m.iter()
                    .filter_map(|(n, e)| Some((n.clone(), e.versions.last()?.clone()))),
            );
        }
        out
    }

    /// The current version of every query in `name`'s own view: the dataset-visible
    /// ones and its own private ones, one entry per name. MCP offers this view, whatever
    /// the caller's role, so that another owner's private query is never a tool.
    pub fn list_own(&self, name: Option<&str>) -> Vec<(String, Stored)> {
        let doc = self.doc.read();
        let mut out: BTreeMap<String, Stored> = doc
            .queries
            .iter()
            .filter_map(|(n, e)| Some((n.clone(), e.versions.last()?.clone())))
            .collect();
        if let Some(m) = name.and_then(|n| doc.private.get(n)) {
            for (n, e) in m {
                if let Some(s) = e.versions.last() {
                    out.insert(n.clone(), s.clone());
                }
            }
        }
        out.into_iter().collect()
    }

    /// Query `name` as `v` resolves it, at `version` or its latest version, when `v` may
    /// see that version. The lookup holds one read lock.
    pub fn get_visible(&self, name: &str, version: Option<u64>, v: Viewer<'_>) -> Option<Stored> {
        let doc = self.doc.read();
        let slot = Self::resolve(&doc, name, v)?;
        let e = Self::entry(&doc, name, &slot)?;
        let s = match version {
            None => e.versions.last()?,
            Some(n) => e.versions.iter().find(|s| s.version.version == n)?,
        };
        Self::version_visible(s, v).then(|| s.clone())
    }

    /// The version of the metric `name` that a run without a version uses, as `v`
    /// resolves the name: the newest approved one. A metric without one is
    /// `metric-not-approved` or `metric-deprecated`.
    pub fn approved_metric(&self, name: &str, v: Viewer<'_>) -> Result<Stored> {
        let doc = self.doc.read();
        let missing = || Error::NotFound(format!("no stored query '{name}'"));
        let slot = Self::resolve(&doc, name, v).ok_or_else(missing)?;
        let e = Self::entry(&doc, name, &slot).ok_or_else(missing)?;
        let s = metric::approved(name, &e.versions)?;
        if !Self::version_visible(s, v) {
            return Err(missing());
        }
        Ok(s.clone())
    }

    /// The kept versions of query `name` as `v` resolves it that `v` may see, newest
    /// first.
    pub fn versions_visible(&self, name: &str, v: Viewer<'_>) -> Option<Vec<Version>> {
        let doc = self.doc.read();
        let slot = Self::resolve(&doc, name, v)?;
        let e = Self::entry(&doc, name, &slot)?;
        if !e
            .versions
            .last()
            .is_some_and(|s| Self::version_visible(s, v))
        {
            return None;
        }
        Some(
            e.versions
                .iter()
                .rev()
                .filter(|s| Self::version_visible(s, v))
                .map(|s| s.version.clone())
                .collect(),
        )
    }

    /// The number of private queries `owner` has.
    pub fn count_owned(&self, owner: &str) -> usize {
        self.doc.read().private.get(owner).map_or(0, BTreeMap::len)
    }

    /// Store a checked definition as the query's next version, as `v`. An unchanged
    /// definition adds no version.
    ///
    /// Only an admin creates or changes a dataset-visible definition or an update. Any
    /// caller with an identity keeps private queries under its own name: the catalog
    /// sets `owner`, and an admin's edit of a private query keeps its owner. A private
    /// name that a dataset-visible query has is refused, and so is a dataset-visible name
    /// that another owner's private query has. A put with `visibility: "dataset"` on a
    /// private query publishes it with its history, and one with `"private"` on a
    /// dataset-visible query (by an admin) moves it under the admin's name. Every move
    /// into an owner's set counts against [`MAX_PER_OWNER`].
    ///
    /// The change has no account unless `v` is the trusted caller, whose `author` is
    /// taken at its word. [`put_by`](Self::put_by) names the account of another caller.
    pub fn put(&self, name: &str, def: Definition, change: Change, v: Viewer<'_>) -> Result<Saved> {
        let account = change
            .author
            .as_ref()
            .filter(|_| v.trusted)
            .map(|a| format!("local:{a}"));
        self.put_by(name, def, change, v, account)
    }

    /// [`put`](Self::put) for a caller whose stable identity is `account`, whichever of
    /// its credentials it used.
    pub fn put_by(
        &self,
        name: &str,
        mut def: Definition,
        change: Change,
        v: Viewer<'_>,
        account: Option<String>,
    ) -> Result<Saved> {
        if !valid_name(name) {
            return Err(invalid(format!(
                "invalid query name '{name}': use letters, digits, _ and -, at most {MAX_NAME} characters"
            )));
        }
        self.writable()?;
        if !v.admin {
            if def.visibility == Visibility::Dataset {
                return Err(Error::NotPermitted(
                    "admin access is required to create or modify dataset-visible definitions"
                        .into(),
                ));
            }
            if def.kind == DefKind::Update {
                return Err(Error::NotPermitted(
                    "admin access is required to create stored updates".into(),
                ));
            }
        }
        if let Some(o) = v.owner
            && !v.may_name_owner(o)
        {
            return Err(Error::NotPermitted(
                "admin access is required to name another owner".into(),
            ));
        }
        let mut doc = self.doc.write();
        let from = Self::resolve(&doc, name, v);
        // whether an owner other than `except` has a private query `name`
        fn other_private(doc: &FileDoc, name: &str, except: Option<&str>) -> bool {
            doc.private
                .iter()
                .any(|(o, m)| Some(o.as_str()) != except && m.contains_key(name))
        }
        let target = match (&from, def.visibility) {
            (Some(Slot::Private(o)), Visibility::Private) => Slot::Private(o.clone()),
            (Some(Slot::Private(o)), Visibility::Dataset) => {
                if doc.queries.contains_key(name) || other_private(&doc, name, Some(o.as_str())) {
                    return Err(Error::Conflict(format!(
                        "another stored query is named '{name}'; rename one before publishing"
                    )));
                }
                Slot::Dataset
            }
            (Some(Slot::Dataset), Visibility::Dataset) => Slot::Dataset,
            (Some(Slot::Dataset), Visibility::Private) => {
                if !v.admin {
                    return Err(Error::Conflict(format!(
                        "a dataset query is named '{name}'; choose another name"
                    )));
                }
                Slot::Private(v.name.map(str::to_string).ok_or_else(|| {
                    invalid("a private definition requires an authenticated principal")
                })?)
            }
            (None, Visibility::Dataset) => {
                // a named owner without such a private query has nothing to publish, and
                // the dataset entry the name may have is not the one named
                if let Some(o) = v.owner {
                    return Err(Error::NotFound(format!(
                        "owner '{o}' has no private query '{name}'"
                    )));
                }
                if doc.queries.contains_key(name) {
                    return Err(Error::Conflict(format!(
                        "a dataset query is named '{name}'"
                    )));
                }
                if other_private(&doc, name, None) {
                    return Err(Error::Conflict(format!(
                        "a private query is named '{name}'; rename it or publish it with its owner"
                    )));
                }
                Slot::Dataset
            }
            (None, Visibility::Private) => {
                // only the trusted caller creates a definition for another owner it names
                if let Some(o) = v.owner
                    && !v.trusted
                    && v.name != Some(o)
                {
                    return Err(Error::NotFound(format!(
                        "owner '{o}' has no private query '{name}'"
                    )));
                }
                let owner = v.owner.or(v.name).map(str::to_string).ok_or_else(|| {
                    invalid("a private definition requires an authenticated principal")
                })?;
                if doc.queries.contains_key(name) {
                    return Err(Error::Conflict(format!(
                        "a dataset query is named '{name}'; choose another name"
                    )));
                }
                Slot::Private(owner)
            }
        };
        def.owner = match &target {
            Slot::Private(o) => Some(o.clone()),
            Slot::Dataset => None,
        };
        def.check()?;
        if let Slot::Private(o) = &target
            && from.as_ref() != Some(&target)
        {
            let count = doc.private.get(o).map_or(0, BTreeMap::len);
            if count >= MAX_PER_OWNER {
                return Err(invalid(format!(
                    "owner '{o}' has {count} stored queries, the maximum is {MAX_PER_OWNER}"
                )));
            }
        }
        let current = from
            .as_ref()
            .and_then(|s| Self::entry(&doc, name, s))
            .and_then(|e| e.versions.last())
            .cloned();
        let have = current.as_ref().map_or(0, |c| c.version.version);
        if let Some(want) = change.if_version
            && want != have
        {
            return Err(Error::PreconditionFailed(format!(
                "query '{name}' is at version {have}, not {want}"
            )));
        }
        if let Some(c) = &current
            && c.definition == def
        {
            return Ok(Saved {
                stored: c.clone(),
                changed: false,
                created: false,
            });
        }
        let history = from
            .as_ref()
            .and_then(|s| Self::entry(&doc, name, s))
            .map_or(&[][..], |e| e.versions.as_slice());
        metric::check_review(name, history, &def, account.as_deref())?;
        let version = Version {
            version: have + 1,
            parent: (have > 0).then_some(have),
            created: crate::builder::now_rfc3339(),
            author: change.author,
            author_identity: account,
            message: change.message,
            dataset_commit: change.dataset_commit,
            digest: digest(current.as_ref().map(|c| c.version.digest.as_str()), &def),
        };
        let stored = Stored {
            version,
            definition: def,
        };
        let mut next = doc.clone();
        // a move between the shared and a private set takes the history along
        let mut entry = match &from {
            Some(s) if *s != target => next.take(name, s),
            _ => None,
        }
        .unwrap_or_default();
        let slot_entry = match &target {
            Slot::Dataset => next.queries.entry(name.to_string()).or_default(),
            Slot::Private(o) => next
                .private
                .entry(o.clone())
                .or_default()
                .entry(name.to_string())
                .or_default(),
        };
        slot_entry.versions.append(&mut entry.versions);
        // the new version follows the history it lands on, or the history is not the one
        // the precondition was checked against
        let last = slot_entry.versions.last().map_or(0, |s| s.version.version);
        if last != have {
            return Err(Error::Conflict(format!(
                "query '{name}' is at version {last} where version {have} was expected"
            )));
        }
        slot_entry.versions.push(stored.clone());
        if slot_entry.versions.len() > MAX_VERSIONS {
            let drop = slot_entry.versions.len() - MAX_VERSIONS;
            slot_entry.versions.drain(..drop);
        }
        self.save(&next)?;
        *doc = next;
        Ok(Saved {
            stored,
            changed: true,
            created: have == 0,
        })
    }

    /// Remove query `name` as `v` resolves it, with its versions; `false` when there is
    /// none. A dataset-visible query needs an admin. Another owner's private query
    /// answers as one that does not exist.
    pub fn delete(&self, name: &str, if_version: Option<u64>, v: Viewer<'_>) -> Result<bool> {
        self.writable()?;
        let mut doc = self.doc.write();
        let Some(slot) = Self::resolve(&doc, name, v) else {
            return Ok(false);
        };
        if slot == Slot::Dataset && !v.admin {
            return Err(Error::NotPermitted(
                "admin access is required to delete this definition".into(),
            ));
        }
        let have = Self::entry(&doc, name, &slot)
            .and_then(|e| e.versions.last())
            .map_or(0, |c| c.version.version);
        if let Some(want) = if_version
            && want != have
        {
            return Err(Error::PreconditionFailed(format!(
                "query '{name}' is at version {have}, not {want}"
            )));
        }
        if have == 0 {
            return Ok(false);
        }
        let mut next = doc.clone();
        next.take(name, &slot);
        self.save(&next)?;
        *doc = next;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
