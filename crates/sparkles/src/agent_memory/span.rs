//! Transport-free source-span and text-rendition helpers used by `assert_facts`,
//! `recall`, and ingestion.

use super::reader::{PROV, RDF_TYPE, Reader, SPK};
use crate::error::Error;
use oxrdf::{NamedNode, Term};
use std::collections::HashMap;

/// Collapse runs of whitespace to one ASCII space and trim.
pub fn fold_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Code-point slice `[a, b)` of `text`.
pub fn slice_chars(text: &str, a: usize, b: usize) -> String {
    text.chars().skip(a).take(b.saturating_sub(a)).collect()
}

/// Span IRI `…#char=a,b`.
pub fn span_iri(rendition: &str, a: usize, b: usize) -> NamedNode {
    NamedNode::new_unchecked(format!("{rendition}#char={a},{b}"))
}

/// The rendition and offsets of a span IRI `…#char=a,b`.
pub fn parse_span(iri: &str) -> Option<(&str, usize, usize)> {
    let (r, frag) = iri.rsplit_once("#char=")?;
    let (a, b) = frag.split_once(',')?;
    Some((r, a.parse().ok()?, b.parse().ok()?))
}

/// A rendition as the caller's view holds it.
pub struct Rendition {
    pub length: usize,
    /// the chunks with their text, in order (empty when the text is not kept)
    pub chunks: Vec<(usize, usize, String)>,
    /// (graph, source) pairs that name this rendition as theirs or derive it
    pub sources: Vec<(NamedNode, NamedNode)>,
    /// the profile it was registered with
    pub profile: Option<String>,
}

impl Rendition {
    /// The text at `[a, b)`, when the chunks cover it.
    pub fn text(&self, a: usize, b: usize) -> Option<String> {
        if self.chunks.is_empty() || b > self.length {
            return None;
        }
        let mut out = String::new();
        let mut covered = a;
        for (s, e, t) in &self.chunks {
            if *e <= covered || *s >= b {
                continue;
            }
            if *s > covered {
                return None;
            }
            let from = covered - s;
            let to = (b.min(*e)) - s;
            out.push_str(&slice_chars(t, from, to));
            covered = b.min(*e);
            if covered >= b {
                break;
            }
        }
        (covered >= b).then_some(out)
    }

    /// The source of this rendition in graph `g`, else any.
    pub fn source_in(&self, g: &NamedNode) -> Option<&NamedNode> {
        self.sources
            .iter()
            .find(|(x, _)| x == g)
            .or_else(|| self.sources.first())
            .map(|(_, s)| s)
    }
}

/// The rendition `iri` as `r` sees it, or `None` when no graph of the view holds it.
pub fn read_rendition(r: &Reader, rend: &NamedNode) -> Result<Option<Rendition>, Error> {
    let q = format!(
        "SELECT ?len ?prof WHERE {{ {} }} LIMIT 1",
        r.quads(
            &format!(
                "?r <{RDF_TYPE}> <{SPK}TextRendition> ; <{SPK}length> ?len OPTIONAL {{ ?r <{SPK}ingestProfile> ?prof }}"
            ),
            &[]
        )
    );
    let rows = r.rows(&q, vec![("r".into(), rend.clone().into())])?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let length = match &row[0] {
        Some(Term::Literal(l)) => l.value().parse().unwrap_or(0),
        _ => 0,
    };
    let profile = match &row[1] {
        Some(Term::Literal(l)) => Some(l.value().to_string()),
        _ => None,
    };
    let q = format!(
        "SELECT DISTINCT ?s ?e ?t WHERE {{ {} }} ORDER BY ?s",
        r.quads(
            &format!("?c <{SPK}chunkOf> ?r ; <{SPK}start> ?s ; <{SPK}end> ?e ; <{SPK}text> ?t"),
            &[]
        )
    );
    let mut chunks = Vec::new();
    for row in r.rows(&q, vec![("r".into(), rend.clone().into())])? {
        if let [
            Some(Term::Literal(s)),
            Some(Term::Literal(e)),
            Some(Term::Literal(t)),
        ] = row.as_slice()
            && let (Ok(s), Ok(e)) = (s.value().parse::<usize>(), e.value().parse::<usize>())
        {
            chunks.push((s, e, t.value().to_string()));
        }
    }
    let q = format!(
        "SELECT DISTINCT ?g ?src WHERE {{ {} }} LIMIT 20",
        r.quads(
            &format!("{{ ?src <{SPK}rendition> ?r }} UNION {{ ?r <{PROV}wasDerivedFrom> ?src }}"),
            &[]
        )
    );
    let mut sources = Vec::new();
    for row in r.rows(&q, vec![("r".into(), rend.clone().into())])? {
        if let [Some(Term::NamedNode(g)), Some(Term::NamedNode(s))] = row.as_slice()
            && !sources
                .iter()
                .any(|(a, b): &(NamedNode, NamedNode)| a == g && b == s)
        {
            sources.push((g.clone(), s.clone()));
        }
    }
    Ok(Some(Rendition {
        length,
        chunks,
        sources,
        profile,
    }))
}

/// The renditions of `assert_facts` spans, read once each.
#[derive(Default)]
pub struct Renditions(HashMap<String, Option<Rendition>>);

impl Renditions {
    pub fn get(&mut self, r: &Reader, rend: &NamedNode) -> Result<Option<&Rendition>, Error> {
        if !self.0.contains_key(rend.as_str()) {
            let v = read_rendition(r, rend)?;
            self.0.insert(rend.as_str().to_string(), v);
        }
        Ok(self.0.get(rend.as_str()).and_then(Option::as_ref))
    }
}

/// The outcome of the span check of one fact.
pub enum SpanCheck {
    Ok {
        span: NamedNode,
        source: Option<NamedNode>,
        quote: String,
        profile: Option<String>,
    },
    Failed {
        code: &'static str,
        message: String,
    },
}

/// The span check: the span lies inside the rendition, and the quote, when given, is
/// the passage at the span after whitespace folding. A rendition whose text is not
/// kept is checked by its length alone and needs a quote.
#[allow(clippy::too_many_arguments)]
pub fn check_span(
    rends: &mut Renditions,
    r: &Reader,
    rendition: &NamedNode,
    start: usize,
    end: usize,
    quote: Option<&str>,
    graph: &NamedNode,
    max_quote: usize,
) -> Result<SpanCheck, Error> {
    let fail = |code, message: String| Ok(SpanCheck::Failed { code, message });
    if end <= start {
        return fail(
            "span-mismatch",
            format!("the span {start}..{end} is empty: end must be greater than start"),
        );
    }
    let Some(rend) = rends.get(r, rendition)? else {
        return fail(
            "unknown-rendition",
            format!(
                "<{}> is not a rendition you can read: register the source with register_source first",
                rendition.as_str()
            ),
        );
    };
    if end > rend.length {
        return fail(
            "span-mismatch",
            format!(
                "the span {start}..{end} ends after the rendition, which has {} characters",
                rend.length
            ),
        );
    }
    let source = rend.source_in(graph).cloned();
    let profile = rend.profile.clone();
    let span = span_iri(rendition.as_str(), start, end);
    match rend.text(start, end) {
        Some(passage) => {
            let quote = match quote {
                Some(q) => {
                    if fold_ws(q) != fold_ws(&passage) {
                        let shown: String = passage.chars().take(120).collect();
                        return fail(
                            "span-mismatch",
                            format!(
                                "the quote is not the passage at {start}..{end}, which reads {shown:?}"
                            ),
                        );
                    }
                    q.to_string()
                }
                None => {
                    if passage.chars().count() > max_quote {
                        return fail(
                            "span-mismatch",
                            format!(
                                "the span has more than {max_quote} characters: give a shorter span or a quote"
                            ),
                        );
                    }
                    passage
                }
            };
            Ok(SpanCheck::Ok {
                span,
                source,
                quote,
                profile,
            })
        }
        None if rend.chunks.is_empty() => match quote {
            Some(q) => Ok(SpanCheck::Ok {
                span,
                source,
                quote: q.to_string(),
                profile,
            }),
            None => fail(
                "quote-required",
                "this dataset keeps no source text, so a fact with a span needs its quote".into(),
            ),
        },
        None => fail(
            "span-mismatch",
            format!("the chunks you can read do not cover the span {start}..{end}"),
        ),
    }
}
