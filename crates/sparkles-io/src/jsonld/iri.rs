//! Resolving IRIs against a base, and the reverse.

use super::error::Result;
use super::options::{CANCEL_EVERY, Processor};
use oxiri::Iri;

/// `reference` resolved against `base` as [`resolve_url`] does it, but for a reference with
/// a scheme, which stays as it is. JSON-LD takes such an identifier for an absolute IRI.
pub(super) fn resolve(p: &Processor<'_>, base: Option<&str>, reference: &str) -> Result<String> {
    if split_scheme(reference).is_some() {
        return Ok(reference.to_string());
    }
    resolve_url(p, base, reference)
}

/// `reference` resolved against `base` by the algorithm of RFC 3986 §5.2, without
/// normalization. A base that is not an IRI leaves the reference as it is. The reference is
/// not checked, since JSON-LD keeps a malformed one. The function is not that of oxiri,
/// which leaves the dot segments that follow the first `.` or `..` of a path, and those of
/// a base.
pub(super) fn resolve_url(
    p: &Processor<'_>,
    base: Option<&str>,
    reference: &str,
) -> Result<String> {
    let Some(Ok(base)) = base.map(Iri::parse) else {
        return Ok(reference.to_string());
    };
    let mut walk = Walk::new(p);
    let (rest, fragment) = split_before(reference, "#");
    let (rest, query) = split_before(rest, "?");
    let own_scheme = split_scheme(rest);
    let (scheme, rest) = own_scheme.unwrap_or((base.scheme(), rest));
    let mut out = String::with_capacity(resolved_size(Some(base.as_str()), reference));
    out.push_str(scheme);
    out.push(':');
    if let Some(rest) = rest.strip_prefix("//") {
        let (authority, path) = split_before(rest, "/");
        out.push_str("//");
        out.push_str(authority);
        walk.push_without_dots(&mut out, "", path)?;
    } else if own_scheme.is_some() {
        walk.push_without_dots(&mut out, "", rest)?;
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
            walk.push_without_dots(&mut out, "", rest)?;
        } else {
            // the reference takes the place of the last segment of the base
            let directory = match base.path().rfind('/') {
                Some(end) => &base.path()[..=end],
                None if base.authority().is_some() => "/",
                None => "",
            };
            walk.push_without_dots(&mut out, directory, rest)?;
        }
    }
    out.push_str(query);
    out.push_str(fragment);
    Ok(out)
}

/// The most bytes that resolving a reference takes, all of them for the result.
pub(super) fn resolved_size(base: Option<&str>, reference: &str) -> usize {
    base.map_or(0, str::len) + reference.len() + 1
}

/// What stands before and after a first colon that follows nothing but the characters of a
/// scheme.
fn split_scheme(reference: &str) -> Option<(&str, &str)> {
    reference.split_once(':').filter(|(scheme, _)| {
        scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && (scheme.is_empty() || scheme.starts_with(|c: char| c.is_ascii_alphabetic()))
    })
}

/// What stands before the first `delimiter`, and the rest with it.
fn split_before<'a>(s: &'a str, delimiter: &str) -> (&'a str, &'a str) {
    s.split_at(s.find(delimiter).unwrap_or(s.len()))
}

/// A walk over the segments of paths, which counts as steps in whole batches. A long path
/// polls for cancellation at each batch, and a short one costs no step.
struct Walk<'p, 'o> {
    p: &'p Processor<'o>,
    segments: u64,
}

impl<'p, 'o> Walk<'p, 'o> {
    fn new(p: &'p Processor<'o>) -> Self {
        Walk { p, segments: 0 }
    }

    fn segment(&mut self) -> Result<()> {
        self.segments += 1;
        if self.segments.is_multiple_of(CANCEL_EVERY) {
            self.p.step(CANCEL_EVERY)?;
        }
        Ok(())
    }

    fn split<'a>(&mut self, path: &'a str) -> Result<Vec<&'a str>> {
        path.split('/')
            .map(|segment| self.segment().map(|()| segment))
            .collect()
    }

    /// Append the path `directory` followed by `rest` without its `.` and `..` segments
    /// (RFC 3986 §5.2.4). The directory is empty or ends with a slash.
    fn push_without_dots(&mut self, out: &mut String, directory: &str, rest: &str) -> Result<()> {
        let start = out.len();
        let directory = directory.strip_suffix('/').map(|d| d.split('/'));
        let mut segments = directory
            .into_iter()
            .flatten()
            .chain(rest.split('/'))
            .peekable();
        // whether a slash that is still to be written comes before the segment
        let mut slash = false;
        while let Some(segment) = segments.next() {
            self.segment()?;
            let dots = matches!(segment, "." | "..");
            if !slash {
                // dot segments at the start of a path without a root go with their slash
                if !dots {
                    out.push_str(segment);
                    slash = true;
                }
                continue;
            }
            if segment == ".." {
                let parent = out[start..].rfind('/').unwrap_or(0);
                out.truncate(start + parent);
            }
            if !dots {
                out.push('/');
                out.push_str(segment);
            } else if segments.peek().is_none() {
                out.push('/');
            }
        }
        Ok(())
    }
}

/// `iri` as the shortest reference below, beside or above `base`'s last path segment, or
/// `iri` itself when it has another scheme or authority, or when no reference resolves
/// back to it.
pub(super) fn relativize(p: &Processor<'_>, base: &str, iri: &str) -> Result<String> {
    if let Some(relative) = try_relativize(p, base, iri)?
        && resolve(p, Some(base), &relative)? == iri
    {
        return Ok(relative);
    }
    Ok(iri.to_string())
}

fn try_relativize(p: &Processor<'_>, base: &str, iri: &str) -> Result<Option<String>> {
    // an IRI that does not parse keeps its absolute form
    let (Ok(base), Ok(target)) = (Iri::parse(base), Iri::parse(iri)) else {
        return Ok(None);
    };
    if base.scheme() != target.scheme()
        || base.authority() != target.authority()
        || base.authority().is_none()
    {
        return Ok(None);
    }
    // the query and the fragment
    let suffix = &iri[iri.find(['?', '#']).unwrap_or(iri.len())..];
    let mut walk = Walk::new(p);
    let from = walk.split(base.path())?;
    let to = walk.split(target.path())?;
    // the last segment stays unless a query or fragment follows it
    let keep = usize::from(suffix.is_empty());
    // the common segments, and their length with the slash after each
    let (mut common, mut shared) = (0_usize, 0_usize);
    for (a, b) in from.iter().zip(&to[..to.len() - keep]) {
        walk.segment()?;
        if a != b {
            break;
        }
        common += 1;
        shared += b.len() + 1;
    }
    // a fragment alone also keeps the base's query, so spell the path out instead
    if common == from.len() && base.query().is_some() && target.query().is_none() {
        common -= 1;
        shared -= to[common].len() + 1;
    }
    let up = (from.len() - common).saturating_sub(1);
    let path = target.path().get(shared..).unwrap_or_default();
    // one allocation, with room for a `./`
    let mut out = String::with_capacity(3 * up + path.len() + suffix.len() + 2);
    for _ in 0..up {
        walk.segment()?;
        out.push_str("../");
    }
    out.push_str(path);
    out.push_str(suffix);
    if out.is_empty() {
        out.push_str("./");
    }
    // a colon in the first segment would read as a scheme
    let first = out.split(['/', '?', '#']).next().unwrap_or_default();
    if first.contains(':') {
        out.insert_str(0, "./");
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::super::options::Options;
    use super::*;

    #[test]
    fn references_resolve_without_dot_segments() {
        let options = Options::default();
        let p = Processor::new(&options);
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
            ("urn:a/b", "../../g", "urn:/g"),
            ("urn:./a/b", "./g/.", "urn:a/g/"),
            ("file:///a/b", "../../g", "file:///g"),
            ("http://a/bb", ":g", ":g"),
            ("no base", "../g", "../g"),
        ] {
            let resolved = resolve(&p, Some(base), reference).unwrap();
            assert_eq!(resolved, expected, "<{reference}> against <{base}>");
            assert!(resolved.capacity() <= resolved_size(Some(base), reference));
        }
        assert_eq!(resolve(&p, None, "./g").unwrap(), "./g");
    }

    #[test]
    fn only_a_url_with_a_scheme_loses_its_dot_segments() {
        let options = Options::default();
        let p = Processor::new(&options);
        let base = Some("http://a/bb/c");
        for (reference, expected) in [
            ("https://b/x/../y?q/../r#f/./g", "https://b/y?q/../r#f/./g"),
            ("https://b/..", "https://b/"),
            ("https://b", "https://b"),
            ("http:x/./y", "http:x/y"),
        ] {
            assert_eq!(resolve_url(&p, base, reference).unwrap(), expected);
            assert_eq!(resolve(&p, base, reference).unwrap(), reference);
            assert_eq!(resolve_url(&p, None, reference).unwrap(), reference);
        }
        assert_eq!(resolve_url(&p, base, "../d").unwrap(), "http://a/d");
    }

    #[test]
    fn relative_references_are_the_shortest() {
        let options = Options::default();
        let p = Processor::new(&options);
        for (base, iri, expected) in [
            ("http://a/b/c", "http://a/b/d", "d"),
            ("http://a/b/c", "http://a/b/", "./"),
            ("http://a/b/c", "http://a/b/c", "c"),
            ("http://a/b/c", "http://a/b/c?q#f", "?q#f"),
            ("http://a/b/c?q", "http://a/b/c#f", "c#f"),
            ("http://a/b/c", "http://a/x/y?q", "../x/y?q"),
            ("http://a/b/c", "http://a/b/x:y", "./x:y"),
            ("http://a/b/c", "http://a/b/x/../y", "http://a/b/x/../y"),
            ("http://a/b/c", "http://z/b/d", "http://z/b/d"),
        ] {
            let relative = relativize(&p, base, iri).unwrap();
            assert_eq!(relative, expected, "<{iri}> from <{base}>");
        }
    }
}
