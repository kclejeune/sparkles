//! A representation is eligible at the quality of its most specific range.
//! Only the opened execution knows which set of writers it can use.
use super::*;
use jena_formats::JenaFormat;
use std::cmp::Reverse;

#[derive(Default)]
struct Accept<'a>(Vec<(&'a str, u16)>);

impl<'a> Accept<'a> {
    fn read(headers: &'a HeaderMap) -> Self {
        let mut ranges = Vec::new();
        for header in headers.get_all(header::ACCEPT) {
            for range in header.to_str().unwrap_or_default().split(',') {
                let mut parts = range.split(';');
                let media = parts.next().unwrap_or_default().trim();
                let quality = parts
                    .filter_map(|p| p.split_once('='))
                    .find(|(k, _)| k.trim().eq_ignore_ascii_case("q"))
                    .map_or(1000, |(_, v)| {
                        v.trim()
                            .parse::<f32>()
                            .ok()
                            .filter(|q| (0.0..=1.0).contains(q))
                            .map_or(0, |q| (q * 1000.0).round() as u16)
                    });
                ranges.push((media, quality));
            }
        }
        if ranges.is_empty() {
            ranges.push(("*/*", 1000));
        }
        Self(ranges)
    }

    fn rank(&self, media: &str, aliases: &[&str]) -> Option<(u16, u8)> {
        let media = media.split(';').next()?;
        let (kind, _) = media.split_once('/')?;
        let (specificity, q) = self
            .0
            .iter()
            .filter_map(|&(range, q)| {
                let specificity = if range.eq_ignore_ascii_case(media) {
                    3
                } else if aliases.iter().any(|a| a.eq_ignore_ascii_case(range)) {
                    2
                } else if range
                    .strip_suffix("/*")
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(kind))
                {
                    1
                } else if range == "*/*" {
                    0
                } else {
                    return None;
                };
                Some((specificity, q))
            })
            .max()?;
        (q > 0).then_some((q, specificity))
    }
}

pub(super) fn native_requested(headers: &HeaderMap) -> bool {
    Accept::read(headers)
        .rank(SolutionsFormat::Sparkles.media_type(), &[])
        .is_some_and(|(_, s)| s == 3)
}

fn named_rdf(name: &str) -> Option<OutFormat> {
    let name = match name {
        "json" => "jsonld",
        "text" => "turtle",
        "xml" => "rdfxml",
        "n-quads" => "nquads",
        other => other,
    };
    results::rdf_format_from_name(name)
        .map(OutFormat::Rdf)
        .or_else(|| JenaFormat::from_name(name).map(OutFormat::Jena))
}

fn graph_format(accept: &Accept<'_>, quads: bool, native: bool) -> Option<(OutFormat, bool)> {
    use OutFormat::{Jena, Rdf};
    use RdfFormat::*;
    let mut offers = [
        Rdf(Turtle),
        Rdf(NTriples),
        Rdf(JsonLd {
            profile: Default::default(),
        }),
        Rdf(RdfXml),
        Rdf(TriG),
        Rdf(NQuads),
        Jena(JenaFormat::Thrift),
        Jena(JenaFormat::Protobuf),
        Jena(JenaFormat::RdfJson),
        Jena(JenaFormat::TriX),
    ];
    if quads {
        offers.swap(0, 4);
        offers.swap(1, 5);
    }
    let best = offers
        .into_iter()
        .enumerate()
        .filter(|(_, f)| !quads || dataset(*f))
        .filter_map(|(i, f)| {
            let aliases: &[&str] = match f {
                Rdf(NTriples | NQuads) => &["text/plain"],
                Jena(JenaFormat::TriX) => &["application/trix"],
                _ => &[],
            };
            Some((accept.rank(f.media_type(), aliases)?, Reverse(i), f))
        })
        .max_by_key(|(rank, index, _)| (*rank, *index));
    if native
        && accept
            .rank(SolutionsFormat::Sparkles.media_type(), &[])
            .is_some_and(|r| best.is_none_or(|b| r > b.0))
    {
        return Some((Rdf(Turtle), true));
    }
    best.map(|(_, _, f)| (f, false))
}

fn dataset(f: OutFormat) -> bool {
    match f {
        OutFormat::Rdf(f) => f.supports_datasets(),
        OutFormat::Jena(f) => f.quads(),
    }
}

fn binary(f: OutFormat) -> bool {
    matches!(
        f,
        OutFormat::Jena(JenaFormat::Thrift | JenaFormat::Protobuf)
    )
}

pub(super) fn export(params: &Params, headers: &HeaderMap, quads: bool) -> ApiResult<OutFormat> {
    let format = match format_param(params) {
        Some(name) => named_rdf(&name.to_ascii_lowercase()).filter(|f| !quads || dataset(*f)),
        None => graph_format(&Accept::read(headers), quads, false).map(|(f, _)| f),
    };
    format.ok_or_else(|| {
        err(
            StatusCode::NOT_ACCEPTABLE,
            if quads {
                "select a dataset syntax or scope the export with graph or default"
            } else {
                "no acceptable RDF syntax"
            },
        )
    })
}

#[derive(Clone, Copy)]
pub(super) struct Formats {
    pub solutions: Option<SolutionsFormat>,
    pub thrift: bool,
    pub graph: Option<(OutFormat, bool)>,
    select_json_fallback: bool,
    plain: bool,
}

impl Formats {
    pub fn new(params: &Params, headers: &HeaderMap) -> Self {
        use SolutionsFormat::*;
        let plain = params.has("force-accept");
        if let Some(name) = format_param(params) {
            let name = name.to_ascii_lowercase();
            let solutions = if name == "sparql" {
                Some(Xml)
            } else {
                SolutionsFormat::from_name(&name)
            };
            let graph = if solutions == Some(Sparkles) {
                Some((OutFormat::Rdf(RdfFormat::Turtle), true))
            } else {
                named_rdf(&name).map(|f| (f, false))
            };
            return Self {
                solutions,
                thrift: matches!(name.as_str(), "thrift" | jena_formats::RESULTS_THRIFT),
                graph,
                select_json_fallback: false,
                plain,
            };
        }
        let accept = Accept::read(headers);
        let best = [Json, Sparkles, Xml, Csv, Tsv]
            .into_iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let aliases: &[&str] = match f {
                    Json => &["application/json"],
                    Xml => &["application/xml", "text/xml"],
                    _ => &[],
                };
                Some((accept.rank(f.media_type(), aliases)?, Reverse(i), f))
            })
            .max_by_key(|(rank, index, _)| (*rank, *index));
        let thrift = accept
            .rank(jena_formats::RESULTS_THRIFT, &[])
            .is_some_and(|r| best.is_none_or(|b| r > b.0));
        // Jena's QueryExecHTTP can ask for Results Protobuf alone and read the
        // default JSON response. Keep normal ranking and exclusions for lists.
        let select_json_fallback = matches!(accept.0.as_slice(), [(media, q)]
            if *q > 0 && media.eq_ignore_ascii_case("application/sparql-results+protobuf"));
        Self {
            solutions: best.map(|(_, _, f)| f),
            thrift,
            graph: graph_format(&accept, false, true),
            select_json_fallback,
            plain,
        }
    }

    pub fn check(self, kind: QueryKind) -> ApiResult<()> {
        let supported = match kind {
            QueryKind::Select if self.thrift => !self.plain,
            QueryKind::Select if self.select_json_fallback => true,
            QueryKind::Select | QueryKind::Ask => self.solutions.is_some(),
            _ => self.graph.is_some_and(|(f, _)| !self.plain || !binary(f)),
        };
        if !supported {
            return Err(err(
                StatusCode::NOT_ACCEPTABLE,
                "no acceptable result format for this query form",
            ));
        }
        Ok(())
    }
}
