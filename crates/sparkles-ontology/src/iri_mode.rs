//! IRI validation for OWL syntax readers.

use oxiri::{Iri, IriParseError};
use std::fmt::{self, Write};
use std::str::FromStr;

/// How an OWL reader handles invalid IRI characters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum IriMode {
    /// Require a valid RFC 3987 IRI.
    #[default]
    Strict,
    /// Retry with illegal characters percent-encoded as UTF-8.
    Lenient,
}

impl fmt::Display for IriMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Strict => "strict",
            Self::Lenient => "lenient",
        })
    }
}

impl FromStr for IriMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.eq_ignore_ascii_case("strict") {
            Ok(Self::Strict)
        } else if s.eq_ignore_ascii_case("lenient") {
            Ok(Self::Lenient)
        } else {
            Err(format!("expected strict or lenient, got {s:?}"))
        }
    }
}

impl IriMode {
    /// Parse an absolute IRI. Only a failed parse can enter the repair path.
    #[inline]
    pub fn parse(self, raw: &str) -> Result<Iri<String>, IriParseError> {
        Iri::parse(raw)
            .map(Iri::from)
            .or_else(|e| self.retry(raw, None, e))
    }

    /// Resolve an OWL/XML IRI reference against its base.
    pub fn resolve(self, base: &Iri<String>, raw: &str) -> Result<Iri<String>, IriParseError> {
        base.resolve(raw)
            .or_else(|e| self.retry(raw, Some(base), e))
    }

    /// Skipped annotations need validation without copying valid IRIs.
    #[inline]
    pub(crate) fn validate(self, raw: &str) -> Result<(), IriParseError> {
        Iri::parse(raw)
            .map(|_| ())
            .or_else(|e| self.retry(raw, None, e).map(|_| ()))
    }

    #[cold]
    fn retry(
        self,
        raw: &str,
        base: Option<&Iri<String>>,
        original: IriParseError,
    ) -> Result<Iri<String>, IriParseError> {
        if self == Self::Strict {
            return Err(original);
        }
        let encoded = encode_illegal(raw);
        match base {
            Some(base) => base.resolve(&encoded),
            None => Iri::parse(encoded),
        }
        .map_err(|_| original)
    }
}

// Keep brackets around an IP literal. Leaving malformed bracketed hosts in place
// also lets oxiri reject them instead of silently turning them into DNS names.
fn host_literal(raw: &str) -> std::ops::Range<usize> {
    let rest = match raw.find([':', '/', '?', '#']) {
        Some(i) if raw.as_bytes()[i] == b':' => &raw[i + 1..],
        _ => raw,
    };
    let Some(authority) = rest.strip_prefix("//") else {
        return 0..0;
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if !host.starts_with('[') {
        return 0..0;
    }
    let start = raw.len() - rest.len() + 2 + authority.len() - host.len();
    start..start + host.len()
}

fn encode_illegal(raw: &str) -> String {
    let literal = host_literal(raw);
    let mut encoded = String::with_capacity(raw.len());
    let mut query = false;
    let mut fragment = false;
    for (i, c) in raw.char_indices() {
        let escape = match c {
            '?' if !fragment => {
                query = true;
                false
            }
            '#' if fragment => true,
            '#' => {
                fragment = true;
                query = false;
                false
            }
            '[' | ']' => !literal.contains(&i),
            '%' => !raw
                .as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit)),
            ' ' | '"' | '<' | '>' | '{' | '}' | '|' | '\\' | '^' | '`' => true,
            c if c.is_ascii() => c.is_ascii_control(),
            // RFC 3987 permits private characters only in the query.
            '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}' => {
                !query
            }
            c => oxiri::IriRef::parse(&raw[i..i + c.len_utf8()]).is_err(),
        };
        if escape {
            for byte in c.encode_utf8(&mut [0; 4]).bytes() {
                write!(encoded, "%{byte:02X}").unwrap();
            }
        } else {
            encoded.push(c);
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iri_mode_values() {
        assert_eq!(IriMode::default(), IriMode::Strict);
        for mode in [IriMode::Strict, IriMode::Lenient] {
            assert_eq!(mode.to_string().parse(), Ok(mode));
            assert_eq!(mode.to_string().to_uppercase().parse(), Ok(mode));
        }
        for s in ["", "repair", " strict "] {
            assert!(
                s.parse::<IriMode>()
                    .unwrap_err()
                    .contains("strict or lenient")
            );
        }
    }

    #[test]
    fn iri_mode_repairs_only_illegal_characters() {
        let valid = "http://user@[2001:db8::1]:80/café%2f?a=\u{e000}#β";
        assert_eq!(IriMode::Lenient.parse(valid).unwrap().as_str(), valid);
        let raw = "http://user@[2001:db8::1]:80/café%2f [a]{}|\\^`\t\u{7f}\u{fffd}?a=\u{e000}#β";
        let repaired = IriMode::Lenient.parse(raw).unwrap();
        assert_eq!(
            repaired.as_str(),
            "http://user@[2001:db8::1]:80/café%2f%20%5Ba%5D%7B%7D%7C%5C%5E%60%09%7F%EF%BF%BD?a=\u{e000}#β"
        );
        assert!(oxrdf::NamedNode::new(repaired.into_inner()).is_ok());
        assert_eq!(
            IriMode::Lenient.parse("urn:x%zz%20#f#g").unwrap().as_str(),
            "urn:x%25zz%20#f%23g"
        );
        for bad in [
            "a[b]",
            "missing scheme",
            "http://[xyz]/a b",
            "http://host:bad/a b",
            "bad scheme:x",
        ] {
            assert_eq!(
                IriMode::Lenient.parse(bad).unwrap_err().to_string(),
                IriMode::Strict.parse(bad).unwrap_err().to_string()
            );
        }
    }
}
