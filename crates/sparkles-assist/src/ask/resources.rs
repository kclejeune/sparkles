//! Resource links supplied by the page or asserted by the caller's dataset.
use super::{Asking, Linked, MAX_USAGE_ENTITIES, UsageScope, candidate_line, grounding, schema};
use serde_json::json;
use std::collections::BTreeSet;

impl UsageScope {
    /// Follow only unambiguous, directional links. Leave namesakes, cycles,
    /// overlong chains and incomplete reads at their original linker verdict.
    pub(super) fn redirect(
        &self,
        iri: &str,
        query: impl Fn(String) -> Option<serde_json::Value>,
    ) -> Option<String> {
        // An unseen named graph could supply a conflicting target.
        if self.discovery_failed {
            return None;
        }
        let mut current = iri.to_owned();
        let mut seen = BTreeSet::new();
        for _ in 0..=3 {
            if !grounding::safe_iri(&current) || !seen.insert(current.clone()) {
                return None;
            }
            let edges = self.view(&format!("<{current}> ?p ?target"), "g");
            let result = query(format!(
                r#"SELECT DISTINCT ?target WHERE {{ {edges}
                FILTER(isIRI(?target) && REGEX(STR(?p), "[/#:](wikiPageRedirects?|redirects?(To)?|alias(Of)?|isAliasOf|canonical(Iri|Resource)?)$", "i"))
                }} LIMIT 2"#
            ))?;
            if !result["truncated"].is_null() || result["termsShortened"].as_u64().unwrap_or(0) > 0
            {
                return None;
            }
            match result["rows"].as_array()?.as_slice() {
                [] => return (current != iri).then_some(current),
                [row] => current = grounding::result_iri(&row[0], &result["prefixes"])?,
                _ => return None,
            }
        }
        None
    }
}

impl Asking<'_, '_> {
    fn resource_types(&self, scope: &UsageScope, iri: &str) -> Vec<String> {
        let pattern = scope.view(&format!("<{iri}> a ?class"), "g");
        let Some(result) = self.usage_query(format!(
            "SELECT DISTINCT ?class WHERE {{ {pattern} FILTER(isIRI(?class)) }} ORDER BY ?class LIMIT 3"
        )) else {
            return Vec::new();
        };
        result["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| grounding::result_iri(&row[0], &result["prefixes"]))
            .filter(|iri| grounding::safe_iri(iri))
            .map(|iri| format!("<{iri}>"))
            .collect()
    }

    /// Keep the alias as evidence in the prompt. Give the target first place
    /// for predicate use, graph placement, community context and claim lookup.
    pub(super) fn ground_resources(
        &self,
        linked: &mut Linked,
        scope: &UsageScope,
        terms: &mut schema::Terms,
    ) {
        if let Some(iri) = self
            .o
            .about_iri
            .as_deref()
            .filter(|i| grounding::safe_iri(i))
        {
            let candidate =
                json!({"iri": format!("<{iri}>"), "types": self.resource_types(scope, iri)});
            linked.lines.push_str("Page resource (exact):\n");
            linked
                .lines
                .push_str(&candidate_line(&candidate, false, |s| terms.term(s)));
            linked.shown.insert(iri.to_owned());
            linked.exact = true;
            linked.entities.insert(
                0,
                json!({"text": iri, "verdict":"exact", "candidates":[candidate]}),
            );
        }
        for entity in linked
            .entities
            .iter_mut()
            .filter(|e| e["verdict"] == "exact")
            .take(MAX_USAGE_ENTITIES)
        {
            let Some(source) = entity["candidates"][0]["iri"].as_str() else {
                continue;
            };
            let iri = grounding::expanded(source, &linked.prefixes);
            let Some(target) = scope.redirect(&iri, |q| self.usage_query(q)) else {
                continue;
            };
            let candidate =
                json!({"iri": format!("<{target}>"), "types": self.resource_types(scope, &target)});
            linked.lines.push_str(&format!("Target of <{iri}>:\n"));
            linked
                .lines
                .push_str(&candidate_line(&candidate, false, |s| terms.term(s)));
            linked.shown.insert(target);
            if let Some(candidates) = entity["candidates"].as_array_mut() {
                candidates.retain(|c| c["iri"] != candidate["iri"]);
                candidates.insert(0, candidate);
            }
        }
    }
}
