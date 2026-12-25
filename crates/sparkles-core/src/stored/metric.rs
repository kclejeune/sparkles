//! Governed metrics (item 1328): a stored SELECT query of facts with the rules that turn
//! them into one number.
//!
//! The query of a metric returns facts. Its [`grain`](Metric::grain) names the variables
//! that identify one fact, and the [`measure`](Metric::measure) is the number of the fact.
//! A run groups by the dimensions that its caller names, which must be among the declared
//! ones. A fact that has two values of a requested dimension would count twice, so the
//! run refuses it or splits its measure ([`FanOut`]).
//!
//! The aggregation is compiled to SPARQL around the stored text. The caller's request
//! chooses among declared names only and never contributes query text.

use super::{DefKind, Definition, Stored, mentions, parse, valid_name, valid_param_name};
use crate::error::{ComponentError, Error, Result};
use serde::{Deserialize, Serialize};
use spargebra::Query;
use spargebra::algebra::GraphPattern;

/// Most variables of a grain.
pub const MAX_GRAIN: usize = 8;
/// Most dimensions of a metric.
pub const MAX_DIMENSIONS: usize = 16;
/// Most aliases of a metric.
pub const MAX_ALIASES: usize = 32;
/// Longest alias, in characters.
pub const MAX_ALIAS_CHARS: usize = 200;
/// Longest unit, in characters.
pub const MAX_UNIT_CHARS: usize = 64;

/// The request parameter that names the dimensions of a run.
pub const BY: &str = "by";
/// The variable of a compiled query that holds the value.
pub const VALUE: &str = "metric_value";
/// The variable of a compiled query that counts the facts of a row.
pub const FACTS: &str = "metric_facts";
/// The variable of the check query that counts the rows of one fact.
pub const ROWS: &str = "metric_rows";
/// The variable of the check query that counts the unusable rows of one fact.
pub const BAD: &str = "metric_bad";
const WEIGHT: &str = "metric_weight";

const GENERATED: [&str; 5] = [VALUE, FACTS, ROWS, BAD, WEIGHT];

/// An error of a metric with a stable `code`.
pub fn error(code: &str, message: impl Into<String>) -> Error {
    Error::Component(Box::new(ComponentError::new("metric", code, message)))
}

/// The HTTP status of an error of a metric: the request names an unknown dimension, the
/// state of the definition refuses the run, or the data does not fit the definition.
pub fn status(code: &str) -> u16 {
    match code {
        "metric-dimension" => 400,
        "metric-not-approved" | "metric-deprecated" | "metric-review" => 409,
        _ => 422,
    }
}

/// How the measures of the facts combine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Aggregate {
    Sum,
    Count,
    Avg,
    Min,
    Max,
}

impl Aggregate {
    pub fn as_str(self) -> &'static str {
        match self {
            Aggregate::Sum => "sum",
            Aggregate::Count => "count",
            Aggregate::Avg => "avg",
            Aggregate::Min => "min",
            Aggregate::Max => "max",
        }
    }
}

/// What a run does with a fact that falls into several groups.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FanOut {
    /// refuse the run
    #[default]
    Refuse,
    /// split the fact evenly over its groups
    Allocate,
}

/// Who may approve a version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewPolicy {
    /// any administrator
    #[default]
    None,
    /// an administrator other than the author of the draft
    Independent,
}

/// Where a version of a metric is in its life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Draft,
    Approved,
    Deprecated,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Draft => "draft",
            Status::Approved => "approved",
            Status::Deprecated => "deprecated",
        }
    }
}

/// The metric that a stored query of facts defines.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Metric {
    pub aggregate: Aggregate,
    /// The variable of the number of a fact. A `count` has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measure: Option<String>,
    /// The unit of the value, such as `EUR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// The variables that identify one fact.
    pub grain: Vec<String>,
    #[serde(default)]
    pub fan_out: FanOut,
    /// The variables a run may group by.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<String>,
    /// Other names of the metric, which Ask matches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub review: ReviewPolicy,
    #[serde(default)]
    pub status: Status,
    /// An incremental `table` view of the same query, which a run reads in place of
    /// evaluating the query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

/// Where a compiled query reads the facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source<'a> {
    /// the stored query
    Facts,
    /// the rows of an incremental view
    View(&'a str),
}

/// The variables a query projects, or `None` when it cuts its result.
fn projected(p: &GraphPattern) -> Option<Vec<&str>> {
    match p {
        GraphPattern::Project { variables, .. } => {
            Some(variables.iter().map(|v| v.as_str()).collect())
        }
        GraphPattern::Distinct { inner } | GraphPattern::Reduced { inner } => projected(inner),
        _ => None,
    }
}

/// The offset after the white space and the comments at `at`.
fn skip_space(text: &str, mut at: usize) -> usize {
    let bytes = text.as_bytes();
    while let Some(c) = bytes.get(at) {
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => at += 1,
            b'#' => {
                while bytes.get(at).is_some_and(|c| !matches!(c, b'\n' | b'\r')) {
                    at += 1;
                }
            }
            _ => break,
        }
    }
    at
}

/// The offset of the `SELECT` keyword of a query, after its `BASE` and `PREFIX`
/// declarations. The text is one that the parser accepts.
fn select_offset(text: &str) -> Option<usize> {
    let mut at = skip_space(text, 0);
    loop {
        let rest = text.get(at..)?;
        let end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let word = &rest[..end];
        if word.eq_ignore_ascii_case("select") {
            return Some(at);
        }
        let mut next = at + end;
        if word.eq_ignore_ascii_case("prefix") {
            next += text.get(next..)?.find(':')? + 1;
        } else if !word.eq_ignore_ascii_case("base") {
            return None;
        }
        next = skip_space(text, next);
        if text.as_bytes().get(next) != Some(&b'<') {
            return None;
        }
        next += text.get(next..)?.find('>')? + 1;
        at = skip_space(text, next);
    }
}

fn vars(names: &[&str]) -> String {
    names
        .iter()
        .map(|n| format!("?{n}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` in lower case with every run of other characters than letters and digits as one
/// space, so that `net_revenue` and `Net revenue?` are one name.
pub fn normalize(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Openings of a question that do not change which metric it names.
const OPENINGS: &[&str] = &[
    "what is our",
    "what is the",
    "what is",
    "what s the",
    "show me the",
    "show me",
    "show the",
    "show",
    "give me the",
    "give me",
];

/// Check that `query` gives the same set of facts each time it runs on one snapshot. A run
/// evaluates it once to look for a fact that would count twice and again for the values,
/// so a clock or a random number could pass the first and change the second. `extensions`
/// are the functions that a run would call by name.
pub fn check_stable(
    query: &str,
    extensions: Option<&crate::sparql::extensions::ExtensionRegistry>,
) -> std::result::Result<(), String> {
    let registered = extensions.is_some_and(|r| match parse(query) {
        Ok(Query::Select { pattern, .. }) => r.references(&pattern),
        _ => true,
    });
    if registered || !crate::sparql::stable::query_is_stable(query) {
        return Err(
            "the query of a metric must give the same facts each time it runs on a commit, so it cannot use the clock, random values, fresh identifiers, extension functions, full-text or other computed properties, a LIMIT or OFFSET in a subquery, or a subquery aggregate other than COUNT"
                .into(),
        );
    }
    Ok(())
}

impl Metric {
    /// Check the metric of `def`, whose text parses.
    pub(super) fn check(&self, def: &Definition) -> std::result::Result<(), String> {
        if def.kind != DefKind::Query {
            return Err("a metric is defined on a stored query, not on an update".into());
        }
        if !def.visibility.is_dataset() {
            return Err("a metric must have visibility \"dataset\"".into());
        }
        if def.results.is_some() {
            return Err("a metric has its own result format, so leave out results".into());
        }
        let parsed = parse(&def.query).map_err(|e| e.to_string())?;
        let Query::Select {
            pattern, dataset, ..
        } = &parsed
        else {
            return Err("the query of a metric must be a SELECT query".into());
        };
        if dataset.is_some() {
            return Err("the query of a metric must not have a FROM clause".into());
        }
        crate::sparql::check_no_service(&parsed).map_err(|e| e.to_string())?;
        let columns = projected(pattern)
            .ok_or("the query of a metric must return every fact, without LIMIT or OFFSET")?;
        check_stable(&def.query, None)?;
        if let Some(name) = GENERATED.iter().find(|n| mentions(&def.query, n)) {
            return Err(format!(
                "the variable ?{name} is reserved for compiled metrics"
            ));
        }
        if def.parameters.contains_key(BY) {
            return Err(format!(
                "the parameter name '{BY}' is reserved for the dimensions of a run"
            ));
        }
        if let Some((name, _)) = def.parameters.iter().find(|(_, p)| p.list) {
            return Err(format!(
                "parameter '{name}': a metric takes no list parameters"
            ));
        }
        let column = |what: &str, name: &str| {
            if !valid_param_name(name) || !columns.contains(&name) {
                return Err(format!("{what}: the query does not project ?{name}"));
            }
            if def.parameters.contains_key(name) {
                return Err(format!("{what}: ?{name} is a parameter"));
            }
            Ok(())
        };
        let distinct = |what: &str, names: &[String]| {
            for (i, n) in names.iter().enumerate() {
                if names[..i].contains(n) {
                    return Err(format!("{what}: ?{n} is listed twice"));
                }
            }
            Ok(())
        };
        if self.grain.is_empty() || self.grain.len() > MAX_GRAIN {
            return Err(format!("grain: name 1 to {MAX_GRAIN} variables"));
        }
        distinct("grain", &self.grain)?;
        for g in &self.grain {
            column("grain", g)?;
        }
        match (&self.measure, self.aggregate) {
            (Some(_), Aggregate::Count) => {
                return Err(
                    "measure: a count counts the facts of its grain, so leave it out".into(),
                );
            }
            (None, Aggregate::Count) => {}
            (None, a) => return Err(format!("measure: a {} needs one", a.as_str())),
            (Some(m), _) => {
                column("measure", m)?;
                if self.grain.contains(m) || self.dimensions.contains(m) {
                    return Err(format!(
                        "measure: ?{m} is also in the grain or the dimensions"
                    ));
                }
            }
        }
        if self.dimensions.len() > MAX_DIMENSIONS {
            return Err(format!("dimensions: at most {MAX_DIMENSIONS}"));
        }
        distinct("dimensions", &self.dimensions)?;
        for d in &self.dimensions {
            column("dimensions", d)?;
        }
        if self.fan_out == FanOut::Allocate
            && !matches!(self.aggregate, Aggregate::Sum | Aggregate::Count)
        {
            return Err("fanOut: only a sum or a count can be allocated".into());
        }
        if let Some(u) = &self.unit
            && (u.trim().is_empty() || u.chars().count() > MAX_UNIT_CHARS)
        {
            return Err(format!("unit: 1 to {MAX_UNIT_CHARS} characters"));
        }
        if self.aliases.len() > MAX_ALIASES {
            return Err(format!("aliases: at most {MAX_ALIASES}"));
        }
        let mut seen: Vec<String> = Vec::new();
        for a in &self.aliases {
            let n = normalize(a);
            if n.is_empty() || a.chars().count() > MAX_ALIAS_CHARS {
                return Err(format!(
                    "aliases: an alias has a letter or digit and at most {MAX_ALIAS_CHARS} characters"
                ));
            }
            if seen.contains(&n) {
                return Err(format!("aliases: '{a}' is listed twice"));
            }
            seen.push(n);
        }
        if let Some(v) = &self.view {
            if !valid_name(v) {
                return Err(format!("view: '{v}' is not a view name"));
            }
            if !def.parameters.is_empty() {
                return Err(
                    "view: a view holds one result, so the metric takes no parameters".into(),
                );
            }
        }
        // the compiled texts parse for every declared dimension
        let by: Vec<&str> = self.dimensions.iter().map(String::as_str).collect();
        for text in [
            self.check_query(&def.query, Source::Facts, &by),
            self.value_query(&def.query, Source::Facts, &by, 1),
        ] {
            let text =
                text.ok_or("the query of a metric must begin with SELECT after its prefixes")?;
            parse(&text).map_err(|e| format!("the metric does not compile: {e}"))?;
        }
        Ok(())
    }

    /// The requested dimensions in the order given. An undeclared or repeated one is
    /// `metric-dimension`.
    pub fn dimensions_of<'m>(&'m self, by: &[String]) -> Result<Vec<&'m str>> {
        let mut out: Vec<&str> = Vec::with_capacity(by.len().min(MAX_DIMENSIONS));
        for name in by {
            let name = name.trim_start_matches(['?', '$']);
            let Some(d) = self.dimensions.iter().find(|d| *d == name) else {
                let known = if self.dimensions.is_empty() {
                    "the metric has no dimensions".to_string()
                } else {
                    format!("the dimensions are {}", self.dimensions.join(", "))
                };
                return Err(error(
                    "metric-dimension",
                    format!("'{name}' is not a dimension of the metric: {known}"),
                ));
            };
            if out.contains(&d.as_str()) {
                return Err(error(
                    "metric-dimension",
                    format!("the dimension '{name}' is given twice"),
                ));
            }
            out.push(d);
        }
        Ok(out)
    }

    /// The grain, the dimensions `by` and the measure, each once.
    pub fn columns<'m>(&'m self, by: &[&'m str]) -> Vec<&'m str> {
        let mut out: Vec<&str> = self.grain.iter().map(String::as_str).collect();
        for c in by.iter().copied().chain(self.measure.as_deref()) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
        out
    }

    /// The prologue of `query`, and the facts of `source` as a group of distinct rows.
    fn facts<'q>(
        &self,
        query: &'q str,
        source: Source<'_>,
        by: &[&str],
    ) -> Option<(&'q str, String)> {
        let (prologue, select) = query.split_at(select_offset(query)?);
        let columns = self.columns(by);
        let body = match source {
            // the stored text may end in a comment
            Source::Facts => format!("{{ {select}\n}}"),
            Source::View(name) => format!(
                "SERVICE <urn:x-sparkles:view#read> {{ [] <urn:x-sparkles:view#name> \"{name}\" ; <urn:x-sparkles:view#bind> {} }}",
                columns
                    .iter()
                    .map(|c| format!("?{c}"))
                    .collect::<Vec<_>>()
                    .join(" , ")
            ),
        };
        Some((
            prologue,
            format!(
                "{{ SELECT DISTINCT {} WHERE {{ {body} }} }}",
                vars(&columns)
            ),
        ))
    }

    /// The query that finds one fact that the metric cannot aggregate by `by`. Its row has
    /// the grain, [`ROWS`] and [`BAD`], which is not 0 when a variable of the grain is
    /// unbound or the measure is not a number.
    pub fn check_query(&self, query: &str, source: Source<'_>, by: &[&str]) -> Option<String> {
        let (prologue, facts) = self.facts(query, source, by)?;
        let grain: Vec<&str> = self.grain.iter().map(String::as_str).collect();
        let mut usable: Vec<String> = grain.iter().map(|g| format!("BOUND(?{g})")).collect();
        if let Some(m) = &self.measure {
            usable.push(format!("BOUND(?{m})"));
            usable.push(format!("isNumeric(?{m})"));
        }
        let bad = format!("SUM(IF({}, 0, 1))", usable.join(" && "));
        let fans = match (self.fan_out, &self.measure) {
            (FanOut::Refuse, _) => "COUNT(*) > 1 || ".to_string(),
            // a fact falls into several groups, but it has one number
            (FanOut::Allocate, Some(m)) => format!("COUNT(DISTINCT ?{m}) > 1 || "),
            (FanOut::Allocate, None) => String::new(),
        };
        let g = vars(&grain);
        Some(format!(
            "{prologue}\nSELECT {g} (COUNT(*) AS ?{ROWS}) ({bad} AS ?{BAD}) WHERE {{ {facts} }}\nGROUP BY {g} HAVING ({fans}{bad} > 0) LIMIT 1"
        ))
    }

    /// The query of the values by `by`, at most `limit` rows in the order of the
    /// dimensions. Its rows have the dimensions, [`VALUE`] and [`FACTS`].
    pub fn value_query(
        &self,
        query: &str,
        source: Source<'_>,
        by: &[&str],
        limit: usize,
    ) -> Option<String> {
        let (prologue, facts) = self.facts(query, source, by)?;
        // without dimensions every fact is in the one group
        let split = self.fan_out == FanOut::Allocate && !by.is_empty();
        let value = match (self.aggregate, self.measure.as_deref()) {
            (Aggregate::Count, _) | (_, None) if split => format!("SUM(1 / ?{WEIGHT})"),
            (Aggregate::Count, _) | (_, None) => "COUNT(*)".into(),
            (Aggregate::Sum, Some(m)) if split => format!("SUM(?{m} / ?{WEIGHT})"),
            (Aggregate::Sum, Some(m)) => format!("SUM(?{m})"),
            // SPARQL gives 0 for the average of nothing, which this leaves unbound
            (Aggregate::Avg, Some(m)) => format!("IF(COUNT(*) > 0, AVG(?{m}), 1/0)"),
            (Aggregate::Min, Some(m)) => format!("MIN(?{m})"),
            (Aggregate::Max, Some(m)) => format!("MAX(?{m})"),
        };
        let weights = if split {
            let grain: Vec<&str> = self.grain.iter().map(String::as_str).collect();
            let g = vars(&grain);
            format!(" {{ SELECT {g} (COUNT(*) AS ?{WEIGHT}) WHERE {{ {facts} }} GROUP BY {g} }}")
        } else {
            String::new()
        };
        let d = vars(by);
        let (group, order) = if by.is_empty() {
            (String::new(), String::new())
        } else {
            (format!("\nGROUP BY {d}"), format!(" ORDER BY {d}"))
        };
        Some(format!(
            "{prologue}\nSELECT {d} ({value} AS ?{VALUE}) (COUNT(*) AS ?{FACTS}) WHERE {{ {facts}{weights} }}{group}{order} LIMIT {limit}"
        ))
    }

    /// The dimensions that `question` asks the metric `name` by, or `None` when it does
    /// not name the metric. Only the name, an alias or an example question matches, with
    /// one of a few fixed openings and with `by` and declared dimensions after it.
    fn matches(&self, name: &str, questions: &[String], question: &str) -> Option<Vec<String>> {
        let names: Vec<String> = std::iter::once(name)
            .chain(self.aliases.iter().map(String::as_str))
            .map(normalize)
            .collect();
        if questions.iter().any(|q| normalize(q) == question) {
            return Some(Vec::new());
        }
        let bare = OPENINGS
            .iter()
            .find_map(|o| question.strip_prefix(o)?.strip_prefix(' '));
        for q in [Some(question), bare].into_iter().flatten() {
            if names.iter().any(|n| n == q) {
                return Some(Vec::new());
            }
            for n in &names {
                if let Some(rest) = q
                    .strip_prefix(n.as_str())
                    .and_then(|r| r.strip_prefix(" by "))
                    && let Some(by) = self.named_dimensions(rest)
                {
                    return Some(by);
                }
            }
        }
        None
    }

    /// The dimensions that `text` lists, with `and` between them or not.
    fn named_dimensions(&self, text: &str) -> Option<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        let mut rest = text;
        while !rest.is_empty() {
            // the longest name wins, so that `country code` is not `country`
            let (d, n) = self
                .dimensions
                .iter()
                .map(|d| (d, normalize(d)))
                .filter(|(_, n)| {
                    rest.strip_prefix(n.as_str())
                        .is_some_and(|r| r.is_empty() || r.starts_with(' '))
                })
                .max_by_key(|(_, n)| n.len())?;
            if out.contains(d) {
                return None;
            }
            out.push(d.clone());
            rest = rest[n.len()..].trim_start();
            if let Some(r) = rest.strip_prefix("and ") {
                rest = r;
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// The metric among `metrics` that `question` names, and the dimensions it asks for. A
/// question that fits two metrics fits none.
pub fn match_question<'a>(
    question: &str,
    metrics: impl IntoIterator<Item = (&'a str, &'a Definition)>,
) -> Option<(&'a str, Vec<String>)> {
    let question = normalize(question);
    let mut found = metrics.into_iter().filter_map(|(name, def)| {
        let by = def
            .metric
            .as_ref()?
            .matches(name, &def.questions, &question)?;
        Some((name, by))
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Check that `change` may store `def` after `versions`, the kept history of the name. An
/// independent review stays in force once a version had it: an approved version must equal
/// the draft before it, and another account must store it. The author's name does not
/// count, since each credential of one account can have its own.
pub(super) fn check_review(
    name: &str,
    versions: &[Stored],
    def: &Definition,
    account: Option<&str>,
) -> Result<()> {
    let Some(m) = &def.metric else {
        return Ok(());
    };
    let independent = std::iter::once(m)
        .chain(versions.iter().filter_map(|s| s.definition.metric.as_ref()))
        .any(|m| m.review == ReviewPolicy::Independent);
    if m.status != Status::Approved || !independent {
        return Ok(());
    }
    let refuse = |why: &str| {
        Err(error(
            "metric-review",
            format!("the metric '{name}' needs an independent review: {why}"),
        ))
    };
    let mut draft = def.clone();
    if let Some(d) = &mut draft.metric {
        d.status = Status::Draft;
    }
    let Some(current) = versions.last().filter(|s| s.definition == draft) else {
        return refuse("store the same definition as a draft first");
    };
    match (current.version.author_identity.as_deref(), account) {
        (Some(a), Some(b)) if a != b => Ok(()),
        (Some(_), Some(_)) => refuse("the author of the draft cannot approve it"),
        _ => refuse("the draft and the approval each need an identified administrator"),
    }
}

/// The version that a run of the metric `name` uses when it names none. That is the newest
/// approved one, so a pending draft does not change an answer. A metric that was
/// deprecated after it has none.
pub(super) fn approved<'s>(name: &str, versions: &'s [Stored]) -> Result<&'s Stored> {
    for s in versions.iter().rev() {
        let Some(m) = &s.definition.metric else {
            break;
        };
        match m.status {
            Status::Approved => return Ok(s),
            Status::Deprecated => {
                return Err(error(
                    "metric-deprecated",
                    format!("the metric '{name}' is deprecated"),
                ));
            }
            Status::Draft => {}
        }
    }
    Err(error(
        "metric-not-approved",
        format!("the metric '{name}' has no approved version"),
    ))
}

#[cfg(test)]
mod tests;
