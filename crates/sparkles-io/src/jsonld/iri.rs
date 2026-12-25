//! Resolving IRIs against a base, and the reverse.

use oxiri::{Iri, IriRef};

/// `reference` resolved against `base` by the algorithm of RFC 3986 §5.2, without
/// normalization. A base that is not an IRI leaves the reference as it is, and so does a
/// reference that has a scheme. The reference is not checked, since JSON-LD keeps a
/// malformed one. The function is not that of oxiri, which leaves the dot segments that
/// follow the first `.` or `..` of a path, and those of a base.
pub(super) fn resolve(base: Option<&str>, reference: &str) -> String {
    let Some(Ok(base)) = base.map(Iri::parse) else {
        return reference.to_string();
    };
    if starts_with_scheme(reference) {
        return reference.to_string();
    }
    let (rest, fragment) = split_before(reference, "#");
    let (rest, query) = split_before(rest, "?");
    let mut out = String::with_capacity(base.len() + reference.len() + 1);
    out.push_str(base.scheme());
    out.push(':');
    if let Some(rest) = rest.strip_prefix("//") {
        let (authority, path) = split_before(rest, "/");
        out.push_str("//");
        out.push_str(authority);
        push_without_dots(&mut out, path);
    } else {
        if let Some(authority) = base.authority() {
            out.push_str("//");
            out.push_str(authority);
        }
        if rest.is_empty() {
            out.push_str(base.path());
            if let Some(own) = base.query().filter(|_| query.is_empty()) {
                out.push('?');
                out.push_str(own);
            }
        } else if rest.starts_with('/') {
            push_without_dots(&mut out, rest);
        } else {
            // the reference takes the place of the last segment of the base
            let directory = match base.path().rfind('/') {
                Some(end) => &base.path()[..=end],
                None if base.authority().is_some() => "/",
                None => "",
            };
            push_without_dots(&mut out, &[directory, rest].concat());
        }
    }
    out.push_str(query);
    out.push_str(fragment);
    out
}

/// Whether a colon follows nothing but the characters of a scheme.
fn starts_with_scheme(reference: &str) -> bool {
    let end = reference
        .bytes()
        .position(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')));
    end.is_some_and(|end| {
        reference[end..].starts_with(':')
            && (end == 0 || reference.starts_with(|c: char| c.is_ascii_alphabetic()))
    })
}

/// What stands before the first `delimiter`, and the rest with it.
fn split_before<'a>(s: &'a str, delimiter: &str) -> (&'a str, &'a str) {
    s.split_at(s.find(delimiter).unwrap_or(s.len()))
}

/// Append a path without its `.` and `..` segments (RFC 3986 §5.2.4).
fn push_without_dots(out: &mut String, path: &str) {
    let start = out.len();
    let mut rest = path;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("../").or_else(|| rest.strip_prefix("./")) {
            rest = after;
        } else if rest.starts_with("/./") {
            rest = &rest[2..];
        } else if rest == "/." {
            rest = "/";
        } else if rest.starts_with("/../") || rest == "/.." {
            rest = if rest.len() > 3 { &rest[3..] } else { "/" };
            let parent = out[start..].rfind('/').unwrap_or(0);
            out.truncate(start + parent);
        } else if matches!(rest, "." | "..") {
            rest = "";
        } else {
            let end = rest.bytes().skip(1).position(|b| b == b'/');
            let (segment, after) = rest.split_at(end.map_or(rest.len(), |i| i + 1));
            out.push_str(segment);
            rest = after;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_resolve_without_dot_segments() {
        for (base, reference, expected) in [
            ("http://a/bb/ccc/d;p?q", "g:h", "g:h"),
            ("http://a/bb/ccc/d;p?q", "../../../g", "http://a/g"),
            ("http://a/bb/ccc/d;p?q", "./../g", "http://a/bb/g"),
            ("http://a/bb/ccc/d;p?q", "g/./h", "http://a/bb/ccc/g/h"),
            (
                "http://a/bb/ccc/d;p?q",
                "g?y/../x",
                "http://a/bb/ccc/g?y/../x",
            ),
            (
                "http://a/bb/ccc/d;p?q",
                "#s/./x",
                "http://a/bb/ccc/d;p?q#s/./x",
            ),
            // the dot segments of the base
            ("http://a/bb/ccc/./d;p?q", "g", "http://a/bb/ccc/g"),
            ("http://a/bb/ccc/./d;p?q", "..", "http://a/bb/"),
            ("http://a/bb/ccc/../d;p?q", ".", "http://a/bb/"),
            ("http://a/bb/ccc/../d;p?q", "../g", "http://a/g"),
            // which stay where the path of the base does
            ("http://a/bb/ccc/../d;p?q", "", "http://a/bb/ccc/../d;p?q"),
            ("http://a/bb/ccc/../d;p?q", "?y", "http://a/bb/ccc/../d;p?y"),
            ("http://a/bb", "//b/../c", "http://b/c"),
            ("http://a/bb", "//b?y", "http://b?y"),
            ("http://a/bb", "//b/.././x/../../c", "http://b/c"),
            ("http://a", "g", "http://a/g"),
            (
                "http://a/\u{e9}/b",
                "\u{e9}/../\u{fc}",
                "http://a/\u{e9}/\u{fc}",
            ),
            ("urn:a:b", "g", "urn:g"),
            ("file:///a/b", "../../g", "file:///g"),
            ("http://a/bb", ":g", ":g"),
            ("no base", "../g", "../g"),
        ] {
            let resolved = resolve(Some(base), reference);
            assert_eq!(resolved, expected, "<{reference}> against <{base}>");
        }
        assert_eq!(resolve(None, "./g"), "./g");
    }
}
