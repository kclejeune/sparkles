//! Human diagnostics only. Protocol and JSON renderers keep full RDF terms.
use crate::cli::style::{Style, sanitize_inline, sanitize_terminal_text, visible_width};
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
        self.generate(iri, pos + 1)
    }

    /// Make up a prefix for the first `end` bytes of an IRI.
    fn generate(&mut self, iri: &str, end: usize) -> String {
        let (ns, local) = iri.split_at(end);
        let mut i = self.generated.len() + 1;
        while self.prefixes.iter().any(|(p, _)| p == &format!("ns{i}")) {
            i += 1;
        }
        let p = format!("ns{i}");
        self.prefixes.push((p.clone(), ns.into()));
        self.generated.push(format!("{p}: <{ns}>"));
        format!("{p}:{local}")
    }

    /// An IRI as a prefixed name that reads back as the same IRI, or in angle brackets when
    /// no prefix leaves a plain local name.
    #[cfg(feature = "reasoning")]
    pub fn name(&mut self, iri: &str) -> String {
        let plain = |local: &str| {
            !local.is_empty()
                && local
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-'))
        };
        let end = iri.rfind(['/', '#']).map_or(0, |i| i + 1);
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
            .filter(|(_, ns)| iri.strip_prefix(ns).is_some_and(plain))
            .max_by_key(|(_, ns)| ns.len());
        if let Some((p, ns)) = known {
            return format!("{p}:{}", &iri[ns.len()..]);
        }
        // `http://` alone is no namespace
        if end == 0 || !plain(&iri[end..]) || iri[..end].ends_with("://") {
            return format!("<{iri}>");
        }
        self.generate(iri, end)
    }

    /// The prefixes made up so far, as Turtle would declare them.
    #[cfg(feature = "reasoning")]
    pub fn generated(&mut self) -> Vec<String> {
        std::mem::take(&mut self.generated)
    }

    pub(super) fn compact(&mut self, mut s: &str) -> String {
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

    fn style_title(style: Style, title: &str) -> String {
        let lower = title.to_ascii_lowercase();
        if lower.starts_with("error")
            || lower.starts_with("violation")
            || lower.starts_with("nonconformant")
        {
            style.bold_err(title)
        } else if lower.starts_with("warning") {
            style.bold_warn(title)
        } else if lower.starts_with("conformant") {
            style.bold_ok(title)
        } else {
            style.bold_accent(title)
        }
    }

    pub fn show(
        &mut self,
        out: &mut impl Write,
        title: &str,
        focus: &str,
        fields: &[(&str, String)],
    ) -> io::Result<()> {
        self.show_with_style(out, Style::stdout(), title, focus, fields)
    }

    pub fn show_with_style(
        &mut self,
        out: &mut impl Write,
        style: Style,
        title: &str,
        focus: &str,
        fields: &[(&str, String)],
    ) -> io::Result<()> {
        let title = sanitize_inline(title);
        let focus = sanitize_inline(&self.compact(focus));
        if !style.is_enabled() {
            writeln!(out, "{title}\n  --> {focus}\n   |")?;
            for (label, value) in fields {
                let label = sanitize_inline(label);
                for (i, line) in value.lines().enumerate() {
                    let label = if i == 0 { label.as_str() } else { "" };
                    let compacted = sanitize_terminal_text(&self.compact(line));
                    writeln!(out, "   | {label:>10}  {compacted}")?;
                }
            }
            for ns in self.generated.drain(..) {
                writeln!(out, "   = prefix {}", sanitize_inline(&ns))?;
            }
            return Ok(());
        }
        writeln!(
            out,
            "{}  {} {}",
            Self::style_title(style, &title),
            style.dim("-->"),
            style.bold(&focus),
        )?;
        let width = fields
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, _)| visible_width(&sanitize_inline(k)))
            .max()
            .unwrap_or(0);
        let bar = style.dim("│");
        for (label, value) in fields {
            let label = sanitize_inline(label);
            for (i, line) in value.lines().enumerate() {
                let compacted = sanitize_terminal_text(&self.compact(line));
                if i == 0 {
                    let pad = width.saturating_sub(visible_width(&label));
                    writeln!(
                        out,
                        "  {bar} {}{}  {compacted}",
                        " ".repeat(pad),
                        style.dim(&label),
                    )?;
                } else {
                    writeln!(out, "  {bar} {}  {compacted}", " ".repeat(width))?;
                }
            }
        }
        if !self.generated.is_empty() {
            writeln!(out, "  {}", style.dim("Prefixes:"))?;
            for ns in self.generated.drain(..) {
                writeln!(out, "    {}", style.dim(sanitize_inline(&ns)))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::style::strip_ansi;

    #[test]
    fn prefixes_and_continuations_align() {
        let mut out = vec![];
        Diagnostic::new([("ex".into(), "https://example.org/".into())])
            .show_with_style(
                &mut out,
                Style::plain(),
                "error[shacl]",
                "<https://example.org/person>",
                &[(
                    "path",
                    "<http://www.w3.org/2000/01/rdf-schema#label>\n<https://other.test/name>"
                        .into(),
                )],
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\x1b'));
        assert_eq!(
            text,
            "error[shacl]\n  --> ex:person\n   |\n   |       path  rdfs:label\n   |             ns1:name\n   = prefix ns1: <https://other.test/>\n"
        );
    }

    #[test]
    fn styled_diagnostic_highlights_header_labels_and_prefixes_footer() {
        let mut out = vec![];
        Diagnostic::new([("ex".into(), "https://example.org/".into())])
            .show_with_style(
                &mut out,
                Style::styled(),
                "Warning[SHACL]",
                "<https://example.org/person>",
                &[
                    ("constraint", "sh:MinCountConstraintComponent".into()),
                    (
                        "path",
                        "<http://www.w3.org/2000/01/rdf-schema#label>\n<https://other.test/name>"
                            .into(),
                    ),
                ],
            )
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[1;33mWarning[SHACL]\x1b[0m"));
        assert!(text.contains("\x1b[1mex:person\x1b[0m"));
        assert!(text.contains("\x1b[2mPrefixes:\x1b[0m"));
        assert_eq!(
            strip_ansi(&text),
            concat!(
                "Warning[SHACL]  --> ex:person\n",
                "  │ constraint  sh:MinCountConstraintComponent\n",
                "  │       path  rdfs:label\n",
                "  │             ns1:name\n",
                "  Prefixes:\n",
                "    ns1: <https://other.test/>\n",
            )
        );
    }

    #[test]
    fn styled_diagnostic_maps_severity_colors() {
        for (title, code) in [
            ("Violation[SHACL]", "\x1b[1;31m"),
            ("Warning[SHACL]", "\x1b[1;33m"),
            ("Info[SHACL]", "\x1b[1;36m"),
            ("conformant[ShEx]", "\x1b[1;32m"),
            ("nonconformant[ShEx]", "\x1b[1;31m"),
        ] {
            let mut out = vec![];
            Diagnostic::default()
                .show_with_style(&mut out, Style::styled(), title, "ex:a", &[])
                .unwrap();
            let text = String::from_utf8(out).unwrap();
            assert!(text.contains(code), "{title}: {text:?}");
        }
    }

    #[test]
    fn diagnostic_sanitizes_control_sequences_in_plain_and_styled_modes() {
        let evil_focus = "<https://example.org/\x1b[31mpwn\x1b]0;title\x07\u{9b}31m>";
        let evil_msg = "bad \x1b[31mcolor\x1b]0;osc\x07\rcr\x7f\u{9b}1m\nnext line";

        for style in [Style::plain(), Style::styled()] {
            let mut out = vec![];
            Diagnostic::default()
                .show_with_style(
                    &mut out,
                    style,
                    "Violation[SHACL]\x1b[31m",
                    evil_focus,
                    &[("message", evil_msg.into())],
                )
                .unwrap();
            let text = String::from_utf8(out).unwrap();
            let visible = if style.is_enabled() {
                strip_ansi(&text)
            } else {
                assert!(
                    !text.contains('\x1b'),
                    "plain diagnostic leaked ESC: {text:?}"
                );
                text.clone()
            };
            assert!(
                !visible.contains('\x1b'),
                "escaped ESC leaked into visible text: {visible:?}"
            );
            assert!(
                !visible
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t'),
                "control char leaked into diagnostic: {visible:?}"
            );
            assert!(
                !text.contains('\x07') && !text.contains('\u{9b}') && !text.contains('\r'),
                "raw BEL/C1/CR leaked into diagnostic: {text:?}"
            );
            assert!(visible.contains("next line"));
        }
    }
}
