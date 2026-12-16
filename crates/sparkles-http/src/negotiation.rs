//! Adapt HTTP parameters to the result writers shared with the Node binding.
use super::*;
use results::{Accept, Format, ResultFormats};

fn ranges(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .map(|h| h.to_str().unwrap_or_default())
}

pub(super) fn native_requested(headers: &HeaderMap) -> bool {
    Accept::read(ranges(headers)).native_requested()
}

fn rdf(format: Format) -> Option<OutFormat> {
    match format {
        Format::Rdf(f) => Some(OutFormat::Rdf(f)),
        Format::Jena(f) => Some(OutFormat::Jena(f)),
        _ => None,
    }
}

pub(super) fn export(params: &Params, headers: &HeaderMap, quads: bool) -> ApiResult<OutFormat> {
    let format = Accept::read(ranges(headers))
        .export(format_param(params), quads)
        .and_then(rdf);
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
    negotiated: ResultFormats,
    plain: bool,
}

impl Formats {
    pub fn new(params: &Params, headers: &HeaderMap) -> Self {
        Self {
            negotiated: ResultFormats::new(format_param(params), ranges(headers)),
            plain: params.has("force-accept"),
        }
    }

    // The execution opens after the options and response settings are prepared.
    // Keep each form's choice until its actual kind is known.
    pub fn solutions(self) -> SolutionsFormat {
        match self.negotiated.for_kind(QueryKind::Ask) {
            Some(Format::Solutions(f)) => f,
            _ => SolutionsFormat::Json,
        }
    }

    pub fn thrift(self) -> bool {
        self.negotiated.for_kind(QueryKind::Select) == Some(Format::ResultsThrift)
    }

    pub fn graph(self) -> (OutFormat, bool) {
        let graph = self.negotiated.for_kind(QueryKind::Construct);
        (
            graph
                .and_then(rdf)
                .unwrap_or(OutFormat::Rdf(RdfFormat::Turtle)),
            graph == Some(Format::Solutions(SolutionsFormat::Sparkles)),
        )
    }

    pub fn check(self, kind: QueryKind) -> ApiResult<Format> {
        self.negotiated
            .for_kind(kind)
            .filter(|f| !self.plain || !f.binary())
            .ok_or_else(|| {
                err(
                    StatusCode::NOT_ACCEPTABLE,
                    "no acceptable result format for this query form",
                )
            })
    }
}
