//! Human diagnostics only. Protocol and JSON renderers keep full RDF terms.
use std::io::{self, Write};

const STANDARD: &[(&str, &str)] = &[
    ("rdf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#"),
    ("rdfs", "http://www.w3.org/2000/01/rdf-schema#"),
    ("sh", "http://www.w3.org/ns/shacl#"),
    ("owl", "http://www.w3.org/2002/07/owl#"),
    ("xsd", "http://www.w3.org/2001/XMLSchema#"),
    ("foaf", "http://xmlns.com/foaf/0.1/"),
    ("skos", "http://www.w3.org/2004/02/skos/core#"),
];

#[derive(Default)]
pub(super) struct Diagnostic {
    prefixes: Vec<(String, String)>,
    generated: Vec<String>,
}

impl Diagnostic {
    pub fn new(prefixes: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            prefixes: prefixes.into_iter().collect(),
            generated: Vec::new(),
        }
    }

    fn iri(&mut self, iri: &str) -> String {
        let known = self
            .prefixes
            .iter()
            .map(|(p, n)| (p.as_str(), n.as_str()))
            .chain(
                STANDARD
                    .iter()
                    .copied()
                    .filter(|(p, _)| !self.prefixes.iter().any(|(s, _)| s == p)),
            )
            .filter(|(_, ns)| iri.starts_with(ns))
            .max_by_key(|(_, ns)| ns.len());
        if let Some((p, ns)) = known {
            return format!("{p}:{}", &iri[ns.len()..]);
        }
        let Some(pos) = iri.rfind(['/', '#']).filter(|&i| i + 1 < iri.len()) else {
            return iri.to_owned();
        };
        let (ns, local) = iri.split_at(pos + 1);
        let mut i = self.generated.len() + 1;
        while self.prefixes.iter().any(|(p, _)| p == &format!("ns{i}")) {
            i += 1;
        }
        let p = format!("ns{i}");
        self.prefixes.push((p.clone(), ns.into()));
        self.generated.push(format!("{p}: <{ns}>"));
        format!("{p}:{local}")
    }

    fn compact(&mut self, mut s: &str) -> String {
        if (s.starts_with("http://") || s.starts_with("https://"))
            && !s.contains(char::is_whitespace)
        {
            return self.iri(s);
        }
        let mut out = String::new();
        while let Some((head, tail)) = s.split_once('<') {
            let Some((iri, rest)) = tail.split_once('>') else {
                break;
            };
            out.push_str(head);
            if iri.contains(':') && !iri.contains(char::is_whitespace) {
                out.push_str(&self.iri(iri));
            } else {
                out.push('<');
                out.push_str(iri);
                out.push('>');
            }
            s = rest;
        }
        out.push_str(s);
        out
    }

    pub fn show(
        &mut self,
        out: &mut impl Write,
        title: &str,
        focus: &str,
        fields: &[(&str, String)],
    ) -> io::Result<()> {
        let focus = self.compact(focus);
        writeln!(out, "{title}\n  --> {focus}\n   |")?;
        for (label, value) in fields {
            for (i, line) in value.lines().enumerate() {
                let label = if i == 0 { *label } else { "" };
                writeln!(out, "   | {label:>10}  {}", self.compact(line))?;
            }
        }
        for ns in self.generated.drain(..) {
            writeln!(out, "   = prefix {ns}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prefixes_and_continuations_align() {
        let mut out = vec![];
        Diagnostic::new([("ex".into(), "https://example.org/".into())])
            .show(
                &mut out,
                "error[shacl]",
                "<https://example.org/person>",
                &[(
                    "path",
                    "<http://www.w3.org/2000/01/rdf-schema#label>\n<https://other.test/name>"
                        .into(),
                )],
            )
            .unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "error[shacl]\n  --> ex:person\n   |\n   |       path  rdfs:label\n   |             ns1:name\n   = prefix ns1: <https://other.test/>\n"
        );
    }
}
