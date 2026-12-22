//! Schema-comparison and literal-diagnostic helpers shared by `assert_facts` and
//! `check_query`.

use super::reader::{Reader, local_name};
use super::render::{self, Terms};
use super::text::{edit_distance, words};
use crate::schema::{LiteralGroup, SchemaReport};
use oxrdf::{Literal, NamedNode, Term};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const XSD_STRING: &str = "http://www.w3.org/2001/XMLSchema#string";
const LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#langString";
const DIR_LANG_STRING: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#dirLangString";

/// How a literal meets the objects of a predicate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Meet {
    /// as the object of a triple pattern: term equality
    Pattern,
    /// compared in a FILTER: value comparison
    Filter,
}

/// One suggested term.
pub struct Suggestion {
    pub iri: String,
    pub label: Option<String>,
    pub count: u64,
    pub why: &'static str,
}

impl Suggestion {
    pub fn json(&self, terms: &mut Terms) -> Value {
        let mut s = json!({ "term": terms.iri(&self.iri), "count": self.count, "why": self.why });
        if let Some(l) = &self.label {
            s["label"] = l.clone().into();
        }
        s
    }
}

/// The candidates that resemble `unknown`, best first.
pub fn suggestions<'a>(
    unknown: &str,
    candidates: impl Iterator<Item = (&'a str, &'a [crate::schema::Lit], u64)>,
    max: usize,
) -> Vec<Suggestion> {
    let ul = local_name(unknown);
    let uw = words(ul);
    let un = uw.join(" ");
    let mut out: Vec<(usize, Suggestion)> = Vec::new();
    for (c, labels, count) in candidates {
        if c == unknown {
            continue;
        }
        let cl = local_name(c);
        let ns_differs = c[..c.len() - cl.len()] != unknown[..unknown.len() - ul.len()];
        let rank = if !ul.is_empty() && ul.eq_ignore_ascii_case(cl) && ns_differs {
            0
        } else {
            let cn = words(cl).join(" ");
            let longer = un.chars().count().max(cn.chars().count());
            if !un.is_empty() && !cn.is_empty() && edit_distance(&un, &cn) * 3 <= longer {
                1
            } else if !uw.is_empty()
                && labels.iter().any(|l| {
                    let lw = words(&l.value);
                    uw.iter().all(|w| lw.contains(w))
                })
            {
                2
            } else {
                continue;
            }
        };
        let why = ["same-local-name", "edit-distance", "label"][rank];
        let label = render::choose(
            labels.iter().map(|l| (l.value.as_str(), l.lang.as_deref())),
            "en",
        );
        out.push((
            rank,
            Suggestion {
                iri: c.to_string(),
                label,
                count,
                why,
            },
        ));
    }
    out.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.count.cmp(&a.1.count))
            .then_with(|| a.1.iri.cmp(&b.1.iri))
    });
    out.into_iter().take(max).map(|(_, s)| s).collect()
}

fn numeric(dt: &str) -> bool {
    dt.strip_prefix(XSD).is_some_and(|l| {
        matches!(
            l,
            "integer"
                | "decimal"
                | "double"
                | "float"
                | "int"
                | "long"
                | "short"
                | "byte"
                | "nonNegativeInteger"
                | "positiveInteger"
                | "negativeInteger"
                | "nonPositiveInteger"
                | "unsignedInt"
                | "unsignedLong"
                | "unsignedShort"
                | "unsignedByte"
        )
    })
}

fn tagged(dt: &str) -> bool {
    dt == LANG_STRING || dt == DIR_LANG_STRING
}

/// An issue reported for a query or literal check.
pub struct Issue {
    pub code: &'static str,
    pub error: bool,
    pub message: String,
    pub term: Option<String>,
    pub at: Option<(usize, usize)>,
    pub suggestions: Vec<Value>,
}

impl Issue {
    pub fn json(&self) -> Value {
        let mut j = json!({
            "code": self.code,
            "severity": if self.error { "error" } else { "warning" },
            "message": self.message,
        });
        if let Some(t) = &self.term {
            j["term"] = t.clone().into();
        }
        if let Some((l, c)) = self.at {
            j["line"] = l.into();
            j["column"] = c.into();
        }
        if !self.suggestions.is_empty() {
            j["suggestions"] = self.suggestions.clone().into();
        }
        j
    }
}

pub fn predicate<'r>(
    rep: &'r SchemaReport,
    iri: &str,
) -> Option<&'r crate::schema::PredicateEntry> {
    rep.predicates
        .binary_search_by(|e| e.iri.as_str().cmp(iri))
        .ok()
        .map(|i| &rep.predicates[i])
}

pub fn class<'r>(rep: &'r SchemaReport, iri: &str) -> Option<&'r crate::schema::ClassEntry> {
    rep.classes
        .binary_search_by(|e| e.iri.as_str().cmp(iri))
        .ok()
        .map(|i| &rep.classes[i])
}

/// Whether literal `l` is an object of predicate `p` in any graph.
pub fn is_object(snap: &crate::store::Snapshot, p: &NamedNode, l: &Literal) -> bool {
    let (Some(p), Some(o)) = (
        snap.lookup_iri(p.as_str()),
        snap.lookup_term(&Term::Literal(l.clone())),
    ) else {
        return false;
    };
    snap.count(crate::index::Perm::Pos, &[p.0, o.0])
        .is_ok_and(|n| n > 0)
}

/// What a warning from sampled objects adds to its message.
pub fn sample_note(n: u64) -> String {
    format!(
        " (in a sample of {n} of its literal objects, which may miss a rare datatype or language)"
    )
}

/// Whether `?pp` has a triple in the view, or is declared a property there.
pub fn exists_predicate(r: &Reader) -> String {
    format!(
        "ASK {{ {{ {} }} UNION {{ {} VALUES ?k {{ <http://www.w3.org/1999/02/22-rdf-syntax-ns#Property> <http://www.w3.org/2002/07/owl#ObjectProperty> <http://www.w3.org/2002/07/owl#DatatypeProperty> <http://www.w3.org/2002/07/owl#AnnotationProperty> }} }} }}",
        r.quads("?s ?pp ?o", &[]),
        r.quads("?pp a ?k", &[]),
    )
}

/// Whether `?c` has an instance in the view, or is declared a class there.
pub fn exists_class(r: &Reader) -> String {
    format!(
        "ASK {{ {{ {} }} UNION {{ {} VALUES ?k {{ <http://www.w3.org/2000/01/rdf-schema#Class> <http://www.w3.org/2002/07/owl#Class> }} }} }}",
        r.quads("?s a ?c", &[]),
        r.quads("?c a ?k", &[]),
    )
}

/// A literal that cannot match the objects of `p`: a simple literal where every object
/// has a language tag (`language-tag`), or a datatype none of the objects has
/// (`datatype-mismatch`; in a FILTER, numbers compare with numbers of any type).
pub fn literal_issue(
    p: &NamedNode,
    l: &Literal,
    meet: Meet,
    groups: &[LiteralGroup],
    terms: &mut Terms,
) -> Option<Issue> {
    let dt = l.datatype().as_str();
    let tp = terms.iri(p.as_str());
    let lt = terms.term(&Term::Literal(l.clone()));
    if dt == XSD_STRING && !groups.is_empty() && groups.iter().all(|g| tagged(&g.datatype)) {
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        for g in groups {
            for lc in g.languages.iter().flatten() {
                *counts.entry(lc.lang.as_str()).or_default() += lc.triples;
            }
        }
        let best = counts
            .iter()
            .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
            .map(|(t, n)| (t.to_string(), *n));
        let suggestions = best
            .and_then(|(tag, n)| {
                let lit = Literal::new_language_tagged_literal(l.value(), tag).ok()?;
                Some(vec![json!({
                    "term": terms.term(&Term::Literal(lit)),
                    "count": n,
                    "why": "language-tag",
                })])
            })
            .unwrap_or_default();
        return Some(Issue {
            code: "language-tag",
            error: false,
            message: format!(
                "every literal object of {tp} has a language tag, so the simple literal {lt} matches none of them"
            ),
            term: Some(lt),
            at: None,
            suggestions,
        });
    }
    if groups.iter().any(|g| g.datatype == dt)
        || (meet == Meet::Filter && numeric(dt) && groups.iter().any(|g| numeric(&g.datatype)))
        || (tagged(dt) && groups.iter().any(|g| tagged(&g.datatype)))
    {
        return None;
    }
    let mut suggestions: Vec<Value> = groups
        .iter()
        .map(|g| json!({ "term": terms.iri(&g.datatype), "count": g.triples, "why": "datatype" }))
        .collect();
    suggestions.truncate(10);
    let has = if groups.is_empty() {
        format!("{tp} has no literal objects")
    } else {
        format!("no object of {tp} has the datatype {}", terms.iri(dt))
    };
    Some(Issue {
        code: "datatype-mismatch",
        error: false,
        message: format!("{has}, so {lt} matches none of them"),
        term: Some(lt),
        at: None,
        suggestions,
    })
}
