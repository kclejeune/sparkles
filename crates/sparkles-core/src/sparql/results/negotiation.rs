//! A representation is eligible at the quality of its most specific range.
//! Only the opened execution knows which set of writers it can use.
use super::{Format, SolutionsFormat, rdf_format_from_name, rdf_media_type};
use crate::jena_formats::{self, JenaFormat};
use crate::sparql::QueryKind;
use oxrdfio::RdfFormat;
use std::cmp::Reverse;

#[derive(Default)]
pub struct Accept<'a>(Vec<(&'a str, u16)>);

impl<'a> Accept<'a> {
    pub fn read(headers: impl IntoIterator<Item = &'a str>) -> Self {
        let mut ranges = Vec::new();
        for header in headers {
            for range in header.split(',') {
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

impl Accept<'_> {
    /// Whether the client explicitly requests Sparkles JSON.
    pub fn native_requested(&self) -> bool {
        self.rank(SolutionsFormat::Sparkles.media_type(), &[])
            .is_some_and(|(_, s)| s == 3)
    }

    /// Graph Store output must retain graph names on an unscoped export.
    pub fn export(&self, name: Option<&str>, quads: bool) -> Option<Format> {
        match name {
            Some(name) => named_rdf(&name.to_ascii_lowercase()).filter(|f| !quads || dataset(*f)),
            None => graph_format(self, quads, false),
        }
    }
}

impl Format {
    /// The content type produced by this writer.
    pub fn media_type(self) -> &'static str {
        match self {
            Self::Solutions(f) => f.media_type(),
            Self::ResultsThrift => jena_formats::RESULTS_THRIFT,
            Self::Rdf(f) => rdf_media_type(f),
            Self::Jena(f) => f.media_type(),
        }
    }

    pub fn binary(self) -> bool {
        matches!(
            self,
            Self::ResultsThrift | Self::Jena(JenaFormat::Thrift | JenaFormat::Protobuf)
        )
    }
}

fn named_rdf(name: &str) -> Option<Format> {
    let name = match name {
        "json" => "jsonld",
        "text" => "turtle",
        "xml" => "rdfxml",
        "n-quads" => "nquads",
        other => other,
    };
    rdf_format_from_name(name)
        .map(Format::Rdf)
        .or_else(|| JenaFormat::from_name(name).map(Format::Jena))
}

fn graph_format(accept: &Accept<'_>, quads: bool, native: bool) -> Option<Format> {
    use Format::{Jena, Rdf};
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
                Jena(JenaFormat::Protobuf) => &["application/x-protobuf"],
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
        return Some(Format::Solutions(SolutionsFormat::Sparkles));
    }
    best.map(|(_, _, f)| f)
}

fn dataset(f: Format) -> bool {
    match f {
        Format::Rdf(f) => f.supports_datasets(),
        Format::Jena(f) => f.quads(),
        _ => false,
    }
}

/// The best writer for each query form. ASK cannot use Results Thrift.
#[derive(Clone, Copy)]
pub struct ResultFormats {
    select: Option<Format>,
    ask: Option<Format>,
    graph: Option<Format>,
}

impl ResultFormats {
    /// A format override replaces all Accept ranges, including exclusions.
    pub fn new<'a>(name: Option<&str>, headers: impl IntoIterator<Item = &'a str>) -> Self {
        use SolutionsFormat::*;
        if let Some(name) = name {
            let name = name.trim().to_ascii_lowercase();
            let solutions = if name == "sparql" {
                Some(Xml)
            } else {
                SolutionsFormat::from_name(&name)
            };
            let ask = solutions.map(Format::Solutions);
            let select = if matches!(name.as_str(), "thrift" | jena_formats::RESULTS_THRIFT) {
                Some(Format::ResultsThrift)
            } else {
                ask
            };
            let graph = if solutions == Some(Sparkles) {
                ask
            } else {
                named_rdf(&name)
            };
            return Self { select, ask, graph };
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
        let ask = best.map(|(_, _, f)| Format::Solutions(f));
        let select = if thrift {
            Some(Format::ResultsThrift)
        } else if select_json_fallback {
            Some(Format::Solutions(Json))
        } else {
            ask
        };
        Self {
            select,
            ask,
            graph: graph_format(&accept, false, true),
        }
    }

    pub fn for_kind(self, kind: QueryKind) -> Option<Format> {
        match kind {
            QueryKind::Select => self.select,
            QueryKind::Ask => self.ask,
            QueryKind::Construct | QueryKind::Describe => self.graph,
        }
    }
}
