//! Resolving IRIs against a base, and the reverse.

use oxiri::{Iri, IriRef};

/// `reference` resolved against `base` by the basic algorithm of RFC 3986, without
/// normalization. A base that is not an IRI leaves the reference as it is.
pub(super) fn resolve(base: Option<&str>, reference: &str) -> String {
    match base.map(Iri::parse) {
        Some(Ok(base)) => base.resolve_unchecked(reference).into_inner(),
        _ => reference.to_string(),
    }
}

/// `iri` as the shortest reference below, beside or above `base`'s last path segment, or
/// `iri` itself when it has another scheme or authority, or when no reference resolves
/// back to it.
pub(super) fn relativize(base: &str, iri: &str) -> String {
    try_relativize(base, iri)
        .filter(|r| resolve(Some(base), r) == iri)
        .unwrap_or_else(|| iri.to_string())
}

fn try_relativize(base: &str, iri: &str) -> Option<String> {
    let base = Iri::parse(base).ok()?;
    // an IRI that does not parse keeps its absolute form
    let target = Iri::parse(iri).ok()?;
    if base.scheme() != target.scheme() || base.authority() != target.authority() {
        return None;
    }
    base.authority()?;
    let suffix = IriRef::parse(iri).ok().and_then(|r| {
        (r.query().is_some() || r.fragment().is_some()).then(|| {
            let mut s = String::new();
            if let Some(q) = r.query() {
                s.push('?');
                s.push_str(q);
            }
            if let Some(f) = r.fragment() {
                s.push('#');
                s.push_str(f);
            }
            s
        })
    });
    let from: Vec<&str> = base.path().split('/').collect();
    let to: Vec<&str> = target.path().split('/').collect();
    // the last segment stays unless a query or fragment follows it
    let keep = usize::from(suffix.is_none());
    let mut common = from
        .iter()
        .zip(&to)
        .take_while(|(a, b)| a == b)
        .count()
        .min(to.len().saturating_sub(keep));
    // a fragment alone also keeps the base's query, so spell the path out instead
    if common == from.len() && base.query().is_some() && target.query().is_none() {
        common = common.saturating_sub(1);
    }
    let up = (from.len() - common).saturating_sub(1);
    let mut out = "../".repeat(up);
    out.push_str(&to[common..].join("/"));
    out.push_str(suffix.as_deref().unwrap_or_default());
    if out.is_empty() {
        out.push_str("./");
    }
    // a colon in the first segment would read as a scheme
    let first = out.split(['/', '?', '#']).next().unwrap_or_default();
    if first.contains(':') {
        out.insert_str(0, "./");
    }
    Some(out)
}
