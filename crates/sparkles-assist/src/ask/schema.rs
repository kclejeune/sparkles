//! Prompt-only rendering. Keep the MCP terms intact for linking, events and checks.
use super::{grounding, label, prompts};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt::Write;

/// A separate record of the abbreviations used by each part of the prompt.
/// A stored binding wins even if neither schema page happened to use it.
#[derive(Clone, Default)]
pub(super) struct Terms {
    available: Map<String, Value>,
    pub prefixes: Map<String, Value>,
}

impl Terms {
    pub fn new(dataset: &BTreeMap<String, String>) -> Self {
        let available = prompts::KNOWN_PREFIXES
            .iter()
            .filter(|(name, ns)| dataset.get(*name).is_none_or(|v| v == ns))
            .map(|&(name, ns)| (name.to_owned(), ns.into()))
            .collect();
        Self {
            available,
            ..Self::default()
        }
    }

    /// Abbreviate only complete IRI fields, never labels, literals or examples.
    pub fn term(&mut self, term: &str) -> String {
        if term.starts_with('<') && term.ends_with('>') {
            let short = grounding::compact(term, &self.available);
            if !short.starts_with('<')
                && let Some((name, _)) = short.split_once(':')
            {
                self.prefixes
                    .entry(name)
                    .or_insert_with(|| self.available[name].clone());
                return short;
            }
        }
        term.to_owned()
    }

    pub fn classes(&mut self, classes: &[Value]) -> String {
        if classes.is_empty() {
            return String::new();
        }
        let mut out = String::from("\nClasses (IRI, label, instances):\n");
        for c in classes {
            let iri = self.term(c["iri"].as_str().unwrap_or_default());
            let _ = writeln!(out, "{iri} {} {}", label(c), c["instances"]);
        }
        out
    }

    pub fn predicates<'a>(&mut self, predicates: impl IntoIterator<Item = &'a Value>) -> String {
        self.predicate_rows(predicates, |_, _| {})
    }

    /// Record row boundaries while rendering so a second order can reuse the text.
    pub fn predicate_rows<'a>(
        &mut self,
        predicates: impl IntoIterator<Item = &'a Value>,
        mut row: impl FnMut(std::ops::Range<usize>, &'a Value),
    ) -> String {
        let mut out = String::new();
        for p in predicates {
            if out.is_empty() {
                out.push_str(
                    "\nPredicates (IRI, label, triples, kinds or classes of the values):\n",
                );
            }
            let start = out.len();
            let iri = self.term(p["iri"].as_str().unwrap_or_default());
            let _ = write!(out, "{iri} {} {} ", label(p), p["triples"]);
            // MCP sorts by frequency. Even sampled kinds have already been
            // scaled to the predicate's triple count. Keep structural evidence
            // for joins and every kind on small predicates.
            let total = p["triples"].as_u64().unwrap_or_default();
            for (i, object) in p["objects"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .enumerate()
            {
                let (kind, count) = object.rsplit_once(' ').unwrap_or((object, ""));

                if total >= 100
                    && i >= 2
                    && !matches!(kind, "iri" | "blank" | "triple")
                    && count.parse::<u64>().is_ok_and(|n| n < total.div_ceil(50))
                {
                    continue;
                }
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&self.term(kind));
                if !count.is_empty() {
                    let _ = write!(out, " {count}");
                }
            }
            out.push('\n');
            row(start..out.len(), p);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kinds_keep_the_top_two_and_every_kind_at_two_percent() {
        let mut terms = Terms::new(&BTreeMap::new());
        let render = |n, objects| {
            json!({
                "iri":"dbp:page", "triples":n, "objectsSampled":20, "objects":objects
            })
        };
        let p = render(
            1000,
            json!(["xsd:string 961", "xsd:decimal 20", "xsd:float 18", "iri 1"]),
        );
        assert!(
            terms
                .predicates([&p])
                .ends_with("xsd:string 961 xsd:decimal 20 iri 1\n")
        );
        let p = render(
            1000,
            json!(["xsd:string 989", "xsd:decimal 10", "xsd:float 1"]),
        );
        assert!(
            terms
                .predicates([&p])
                .ends_with("xsd:string 989 xsd:decimal 10\n")
        );
        let p = render(
            1000,
            json!([
                "xsd:string 900",
                "xsd:decimal 60",
                "xsd:float 20",
                "xsd:integer 20"
            ]),
        );
        assert!(
            terms
                .predicates([&p])
                .ends_with("xsd:string 900 xsd:decimal 60 xsd:float 20 xsd:integer 20\n")
        );
        let p = render(
            80,
            json!([
                "rdf:langString@en,de 77",
                "xsd:string 1",
                "xsd:float 1",
                "xsd:integer 1"
            ]),
        );
        assert!(
            terms
                .predicates([&p])
                .ends_with("rdf:langString@en,de 77 xsd:string 1 xsd:float 1 xsd:integer 1\n")
        );
    }

    #[test]
    fn keep_significant_fourth_datatype_and_omit_rare_fifth() {
        let mut terms = Terms::new(&BTreeMap::new());
        let mut p = json!({
            "iri":"dbp:page", "triples":100,
            "objects":["xsd:string 28","xsd:decimal 26","xsd:float 24","xsd:integer 22"]
        });
        let expected = "xsd:string 28 xsd:decimal 26 xsd:float 24 xsd:integer 22\n";
        assert!(terms.predicates([&p]).ends_with(expected));
        p["triples"] = 101.into();
        p["objects"]
            .as_array_mut()
            .unwrap()
            .push(json!("xsd:double 1"));
        assert!(terms.predicates([&p]).ends_with(expected));
    }

    #[test]
    fn shorten_only_safe_names_with_unambiguous_bindings() {
        let mut terms = Terms::new(&BTreeMap::from([(
            "dbo".into(),
            "https://example.org/".into(),
        )]));
        for full in [
            "<http://dbpedia.org/ontology/City>",
            "<http://dbpedia.org/resource/Mercury_(planet)>",
            "<http://dbpedia.org/property/-bad>",
            "<http://dbpedia.org/property/metre²>",
            "<http://dbpedia.org/resource/Long>…(+5 chars)",
        ] {
            assert_eq!(terms.term(full), full);
        }
        assert!(terms.prefixes.is_empty());
        for (full, short) in [
            (
                "<http://dbpedia.org/datatype/nicaraguanCórdoba>",
                "dt:nicaraguanCórdoba",
            ),
            (
                "<http://dbpedia.org/resource/Category:Berlin>",
                "dbc:Berlin",
            ),
            (
                "<http://www.ontologydesignpatterns.org/ont/dul/DUL.owl#NaturalPerson>",
                "dul:NaturalPerson",
            ),
            ("<http://www.wikidata.org/entity/Q5>", "wd:Q5"),
        ] {
            assert_eq!(terms.term(full), short);
            let query =
                prompts::complete_prefixes(&format!("ASK {{ ?s a {short} }}"), &BTreeMap::new());
            let parsed = sparkles::sparql::parse_query(&query, None, &[]).unwrap();
            assert!(parsed.to_string().contains(full), "{query}");
        }
    }
}
