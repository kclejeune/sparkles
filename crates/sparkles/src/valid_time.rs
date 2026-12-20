//! Versioned valid-time RDF resources and typed stored-query definitions.
//!
//! These resources interpret reported validity without asserting a claim's target
//! proposition. They do not install an HTTP helper, normalize source dates, authenticate
//! availability receipts, or change recorded-state selection.

/// A query and its C16 definition, ready for explicit administrator installation.
#[derive(Clone, Copy, Debug)]
pub struct QueryResource {
    pub name: &'static str,
    pub query: &'static str,
    /// JSON stored-query definition with typed RDF-term parameters.
    pub definition: &'static str,
}

/// One explicitly selected static profile version.
#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub version: u32,
    pub iri: &'static str,
    pub vocabulary: &'static str,
    pub manifest: &'static str,
    pub shapes: &'static str,
    pub queries: &'static [QueryResource],
}

const V1: Profile = Profile {
    version: 1,
    iri: "urn:x-sparkles:valid-time:profile:1",
    vocabulary: include_str!("../resources/valid-time/v1/vocabulary.ttl"),
    manifest: include_str!("../resources/valid-time/v1/manifest.ttl"),
    shapes: include_str!("../resources/valid-time/v1/shapes.ttl"),
    queries: &[
        QueryResource {
            name: "temporal-active-claims",
            query: include_str!("../resources/valid-time/v1/queries/temporal-active-claims.rq"),
            definition: include_str!(
                "../resources/valid-time/v1/queries/temporal-active-claims.json"
            ),
        },
        QueryResource {
            name: "temporal-overlapping-claims",
            query: include_str!(
                "../resources/valid-time/v1/queries/temporal-overlapping-claims.rq"
            ),
            definition: include_str!(
                "../resources/valid-time/v1/queries/temporal-overlapping-claims.json"
            ),
        },
    ],
};

/// Select a known profile version without opening or changing a dataset.
///
/// Unknown versions return `None`; there is no implicit fallback.
pub fn profile(version: u32) -> Option<&'static Profile> {
    (version == V1.version).then_some(&V1)
}

use crate::access::{
    Preparation, Reservation,
    contract::{ValidTimeSelection, parse_rfc3339_ms},
    preparation::term_heap_bytes,
};
use crate::{Error, Result};
use oxrdf::Term;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Parse the HTTP and embedded C27 selectors before starting a candidate.
pub fn selection(
    instant: Option<&str>,
    interval: Option<&[String; 2]>,
    max_span: u64,
) -> Result<ValidTimeSelection> {
    let invalid = || Error::invalid("temporal-selector-invalid");
    let parse = |s: &str| parse_rfc3339_ms(s).ok_or_else(invalid);
    let selection = match (instant, interval) {
        (Some(s), None) => ValidTimeSelection::At {
            instant_ms: parse(s)?,
        },
        (None, Some([a, b])) => {
            let (start_ms, end_ms) = (parse(a)?, parse(b)?);
            if start_ms.abs_diff(end_ms) > max_span {
                return Err(invalid());
            }
            ValidTimeSelection::Between { start_ms, end_ms }
        }
        _ => return Err(invalid()),
    };
    selection.validate()?;
    Ok(selection)
}

/// Reserve the complete row before copying RDF terms. The transport retains
/// the reservation until it has consumed the row.
pub fn projection_row(
    prep: &Preparation,
    names: &[String],
    values: &[Option<Term>],
    projection: &sparkles_core::evidence::temporal::Projection,
) -> Result<(Value, Reservation)> {
    let terms = names.iter().zip(values);
    let size = terms
        .clone()
        .map(|(k, t)| 128 + k.len() + t.as_ref().map_or(0, term_heap_bytes))
        .sum::<usize>()
        + projection.interval.as_ref().map_or(0, |i| i.as_str().len())
        + projection.revision.as_ref().map_or(0, |r| r.as_str().len());
    let held = prep.reserve(2048 + 16 * size as u64)?;
    let bindings: BTreeMap<_, _> = terms
        .map(|(k, t)| (k, t.as_ref().map(ToString::to_string)))
        .collect();
    Ok((
        json!({"bindings":bindings,"temporalVerdict":projection.verdict,
        "sourceRevision":projection.revision.as_ref().map(|r|r.as_str()),
        "interval":projection.interval.as_ref().map(|i|i.as_str()),"reason":projection.reason}),
        held,
    ))
}
