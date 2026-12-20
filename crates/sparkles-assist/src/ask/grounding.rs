//! Conservative question-time choices over candidates already visible to the caller.
use serde_json::Value;

/// Return unique entries and the length of their question-independent head.
/// On large schemas halve the common allowance, keeping the entire original
/// question allowance. Size comes from the common report alone so a question
/// can never change the cache boundary.
pub(super) fn balanced_entries(
    common: &Value,
    relevant: &Value,
    key: &str,
    max: usize,
) -> (Vec<Value>, usize) {
    let large = common["totals"][key].as_u64().unwrap_or_default()
        > if key == "classes" { 200 } else { 300 };
    let prefixes = &common["prefixes"];
    let common = common[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let relevant = relevant[key]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut head: Vec<_> = common.iter().collect();
    if large && key == "classes" {
        // Equal counts alone cannot identify aliases. Only defer unlabelled
        // Wikidata items and DUL classes, and only in the common head.
        let labelled: std::collections::BTreeSet<_> = common
            .iter()
            .filter(|c| c["label"].is_string())
            .filter_map(|c| c["instances"].as_u64())
            .collect();
        head.sort_by_cached_key(|c| {
            !c["label"].is_string()
                && c["instances"]
                    .as_u64()
                    .is_some_and(|n| labelled.contains(&n))
                && result_iri(&c["iri"], prefixes).is_some_and(|iri| {
                    iri.starts_with("http://www.ontologydesignpatterns.org/ont/dul/DUL.owl#")
                        || iri
                            .strip_prefix("http://www.wikidata.org/entity/Q")
                            .is_some_and(|id| {
                                !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
                            })
                })
        });
    }
    let allowance = if large { max / 4 } else { max / 2 };
    let limit = if large && !relevant.is_empty() {
        allowance + max / 2
    } else {
        max
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut unique = |entry: &&Value| {
        entry["iri"]
            .as_str()
            .is_some_and(|iri| seen.insert(iri.to_string()))
    };
    let mut entries: Vec<_> = head
        .into_iter()
        .take(allowance)
        .filter(&mut unique)
        .cloned()
        .collect();
    let split = entries.len();
    entries.extend(
        relevant
            .iter()
            .chain(common)
            .filter(unique)
            .take(limit - split)
            .cloned(),
    );
    (entries, split)
}

/// Words that distinguish a question's subject from its grammatical form.
pub(super) fn content_words(
    question: &str,
    all: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    use crate::mcp::relevance::words;
    static GRAMMAR: std::sync::LazyLock<std::collections::BTreeSet<String>> =
        std::sync::LazyLock::new(|| {
            words(
                "who what which where when whose how many the are was were does did can show list give has have had for from and with that there all this these those",
            )
        });
    let mut content: std::collections::BTreeSet<_> = all.difference(&GRAMMAR).cloned().collect();
    // Keep acronyms and explicitly quoted names even when they resemble question words.
    for token in question.split_whitespace() {
        if token.chars().all(|c| !c.is_lowercase()) || token.contains(['"', '“', '”', '\'']) {
            content.extend(words(token));
        }
    }
    content
}

/// Rank only the question-specific tail. Even a grammatical word like "from"
/// can be an entire predicate name, so keep every entry and preserve ties.
pub(super) fn rank_question_predicates<T>(
    predicates: &mut [(T, &Value)],
    question: &str,
    prefixes: &Value,
) {
    use crate::mcp::relevance::{entry_score, words};
    let all = words(question);
    let content = content_words(question, &all);
    if content.is_empty() || content == all {
        return;
    }
    predicates.sort_by_cached_key(|(_, p)| {
        let iri = expanded(p["iri"].as_str().unwrap_or_default(), prefixes);
        let score = |q| entry_score(&iri, p["label"].as_str().into_iter(), q);
        (score(&content) == 0, score(&all) == 0)
    });
}

fn local(iri: &str) -> Option<String> {
    let iri = iri.trim_matches(['<', '>']);
    // A prefixed category keeps its namespace marker in the local component.
    let part = iri.rsplit(['/', '#']).next()?;
    let part = if part.contains(':') && !part.starts_with("Category:") {
        part.split_once(':').map_or(part, |(_, p)| p)
    } else {
        part
    };
    Some(
        percent_encoding::percent_decode_str(part)
            .decode_utf8()
            .ok()?
            .replace('_', " "),
    )
}

fn folded(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(super) fn expanded(iri: &str, prefixes: &Value) -> String {
    if let Some(full) = iri.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        return full.to_owned();
    }
    if let Some((prefix, local)) = iri.split_once(':')
        && let Some(namespace) = prefixes[prefix].as_str()
    {
        return format!("{namespace}{local}");
    }
    iri.to_string()
}

fn taxonomic(candidate: &Value) -> bool {
    candidate["iri"]
        .as_str()
        .is_some_and(|iri| iri.starts_with("http://dbpedia.org/resource/Category:"))
        || candidate["types"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|iri| {
                matches!(
                    iri,
                    "http://www.w3.org/2004/02/skos/core#Concept"
                        | "http://www.w3.org/2004/02/skos/core#ConceptScheme"
                        | "http://www.w3.org/2000/01/rdf-schema#Class"
                        | "http://www.w3.org/2002/07/owl#Class"
                        | "http://www.w3.org/1999/02/22-rdf-syntax-ns#Property"
                        | "http://www.w3.org/2002/07/owl#ObjectProperty"
                        | "http://www.w3.org/2002/07/owl#DatatypeProperty"
                )
            })
}

fn matching_label(candidate: &Value, normalized: &str) -> bool {
    candidate["label"]
        .as_str()
        .is_some_and(|label| folded(label) == normalized)
        || candidate["altLabels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|label| folded(label) == normalized)
}

/// A conservative display preference among choices already offered to the person.
/// Display metadata is bounded and cannot prove uniqueness. This helper must never
/// change an ambiguous verdict or suppress clarification.
pub(super) fn preferred_display_candidate(
    mention: &str,
    question: &str,
    candidates: &[Value],
    prefixes: &Value,
) -> Option<usize> {
    let candidates: Vec<Value> = candidates
        .iter()
        .map(|candidate| {
            let mut candidate = candidate.clone();
            if let Some(iri) = candidate["iri"].as_str() {
                candidate["iri"] = expanded(iri, prefixes).into();
            }
            if let Some(types) = candidate["types"].as_array() {
                candidate["types"] = types
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|iri| Value::from(expanded(iri, prefixes)))
                    .collect();
            }
            candidate
        })
        .collect();
    let normalized = folded(mention);
    if normalized.is_empty() || normalized.contains("category:") {
        return None;
    }
    let q = question.to_lowercase();
    // A request about categories should retain the choices rather than silently
    // imposing the resource reading.
    if q.split(|c: char| !c.is_alphanumeric()).any(|w| {
        matches!(
            w,
            "category"
                | "categories"
                | "class"
                | "classes"
                | "property"
                | "properties"
                | "concept"
                | "concepts"
        )
    }) {
        return None;
    }
    // This shortcut removes ambiguity introduced by a category. Without one,
    // qualified namesakes can express a different intended entity even when their
    // displayed labels differ, so the person must still choose.
    if !candidates.iter().any(taxonomic) {
        return None;
    }
    let matches: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            !taxonomic(candidate)
                && candidate["iri"]
                    .as_str()
                    .and_then(local)
                    .is_some_and(|s| folded(&s) == normalized)
                && candidate["typeMatch"] != false
        })
        .map(|(i, _)| i)
        .collect();
    let [index] = matches.as_slice() else {
        return None;
    };
    let candidate = &candidates[*index];
    let types = candidate["types"].as_array()?;
    let concrete_types = |c: &Value| -> std::collections::BTreeSet<String> {
        c["types"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|iri| {
                !matches!(
                    *iri,
                    "http://www.w3.org/2002/07/owl#Thing"
                        | "http://www.w3.org/2000/01/rdf-schema#Resource"
                        | "http://www.w3.org/2002/07/owl#NamedIndividual"
                )
            })
            .map(str::to_owned)
            .collect()
    };
    let selected_types = concrete_types(candidate);
    if selected_types.is_empty()
        || taxonomic(candidate)
        || !matching_label(candidate, &normalized)
        || types
            .iter()
            .filter_map(Value::as_str)
            .any(|t| t.to_lowercase().contains("disambiguation"))
        || candidates.iter().enumerate().any(|(i, c)| {
            i != *index
                && !taxonomic(c)
                && (matching_label(c, &normalized)
                    || c["matchedBy"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|m| m == "exact" || m == "normalized"))
        })
    {
        return None;
    }
    // A different kind of substantive entity can be the intended namesake even
    // with a qualified label, such as a film and the city it is named after.
    if candidates
        .iter()
        .enumerate()
        .any(|(i, c)| i != *index && !taxonomic(c) && selected_types != concrete_types(c))
    {
        return None;
    }
    // A canonical lexical match cannot overrule a person explicitly naming a kind.
    if let Some(pos) = q.find(&mention.to_lowercase()) {
        let before = q[..pos].trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\'' | '"' | '“' | '‘' | '’')
        });
        let before = before
            .strip_suffix("called")
            .or_else(|| before.strip_suffix("named"))
            .or_else(|| before.strip_suffix("titled"))
            .unwrap_or(before)
            .trim_end();
        let kind = before.split_whitespace().last().unwrap_or("");
        if matches!(
            kind,
            "book" | "film" | "movie" | "song" | "album" | "city" | "town" | "country" | "river"
        ) {
            let expected = if kind == "movie" { "film" } else { kind };
            if !candidate["types"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter_map(local)
                .any(|t| folded(&t) == expected)
            {
                return None;
            }
        }
    }
    Some(*index)
}

/// The plain-name subset used in prompts. Keep punctuation and escapes in
/// full IRIs, and intersect Unicode alphanumerics with SPARQL 1.1 PN_LOCAL.
/// Mirror querybuilder/term.rs through U+FFFD. The query parser does not
/// accept supplementary characters in prefixed names.
fn plain_local(local: &str) -> bool {
    !local.is_empty()
        && local.char_indices().all(|(i, c)| {
            if c.is_ascii() {
                return c.is_ascii_alphanumeric() || c == '_' || (i != 0 && c == '-');
            }
            let base = matches!(c,
                '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
                | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
                | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
                | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
            );
            let continuation =
                matches!(c, '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}');
            c.is_alphanumeric() && (base || (i != 0 && continuation))
        })
}

/// The compact form of `iri` under the longest matching namespace of `prefixes`, when
/// its local part is a plain name, else the IRI in angle brackets.
pub(super) fn compact(iri: &str, prefixes: &serde_json::Map<String, Value>) -> String {
    let iri = iri.trim_matches(['<', '>']);
    let best = prefixes
        .iter()
        .filter_map(|(p, ns)| Some((p, ns.as_str()?)))
        .filter(|(_, ns)| !ns.is_empty() && iri.starts_with(ns) && iri.len() > ns.len())
        .max_by_key(|(_, ns)| ns.len());
    if let Some((p, ns)) = best {
        let local = &iri[ns.len()..];
        if plain_local(local) {
            return format!("{p}:{local}");
        }
    }
    format!("<{iri}>")
}

/// `ranked` predicates with their counts, grouped by namespace in order of first
/// appearance, as `<ns> local n, local n; prefix: local n`. A predicate whose local
/// part is not a plain name keeps its full IRI in a group of its own.
pub(super) fn grouped(
    ranked: &[(String, u64)],
    prefixes: &serde_json::Map<String, Value>,
) -> String {
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for (iri, n) in ranked {
        let short = compact(iri, prefixes);
        let (head, item) = if let Some((p, local)) = short.split_once(':')
            && !short.starts_with('<')
        {
            (format!("{p}:"), format!("{local} {n}"))
        } else {
            let cut = iri.rfind(['/', '#']).map_or(0, |i| i + 1);
            let local = &iri[cut..];
            let plain = !local.is_empty()
                && local
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
            if plain && cut > 0 {
                (format!("<{}>", &iri[..cut]), format!("{local} {n}"))
            } else {
                (String::new(), format!("<{iri}> {n}"))
            }
        };
        match groups.iter_mut().find(|(h, _)| *h == head) {
            Some((_, items)) => items.push(item),
            None => groups.push((head, vec![item])),
        }
    }
    groups
        .iter()
        .map(|(h, items)| {
            if h.is_empty() {
                items.join(", ")
            } else {
                format!("{h} {}", items.join(", "))
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// An IRI from a term string of a compact query result, such as `<http://x>` or a
/// prefixed name under the result's `prefixes`.
pub(super) fn result_iri(cell: &Value, prefixes: &Value) -> Option<String> {
    let s = cell.as_str()?;
    if let Some(inner) = s.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
        return (!inner.is_empty()).then(|| inner.to_string());
    }
    let (p, local) = s.split_once(':')?;
    let ns = prefixes[p].as_str()?;
    (!s.starts_with('"')).then(|| format!("{ns}{local}"))
}

/// An integer from a term string of a compact query result, such as `"12"^^xsd:integer`.
pub(super) fn result_count(cell: &Value) -> Option<u64> {
    let s = cell.as_str()?;
    let lexical = s
        .strip_prefix('"')
        .and_then(|t| t.split_once('"').map(|(v, _)| v))
        .unwrap_or(s);
    lexical.parse().ok()
}

/// The predicates of one usage query result, as `(predicate IRI, count)`, ranked by
/// how many question words their local name shares and then by count, without the ones
/// every context lists anyway, at most `max`.
pub(super) fn ranked_usage(
    result: &Value,
    question: &std::collections::BTreeSet<String>,
    skip: &[&str],
    max: usize,
) -> Vec<(String, u64)> {
    let mut found: Vec<(usize, u64, String)> = result["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let iri = result_iri(row.get(0)?, &result["prefixes"])?;
            let n = result_count(row.get(1)?)?;
            (!skip.contains(&iri.as_str())).then(|| {
                let score = crate::mcp::relevance::entry_score(&iri, std::iter::empty(), question);
                (score, n, iri)
            })
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    found
        .into_iter()
        .take(max)
        .map(|(_, n, iri)| (iri, n))
        .collect()
}

/// The classes of `classes` whose name or label shares a word with the question, best
/// first, at most `max`.
pub(super) fn matched_classes(
    classes: &[Value],
    question: &std::collections::BTreeSet<String>,
    prefixes: &Value,
    max: usize,
) -> Vec<String> {
    let mut scored: Vec<(usize, u64, String)> = classes
        .iter()
        .filter_map(|c| {
            let iri = expanded(c["iri"].as_str()?, prefixes);
            let label = c["label"].as_str();
            let score = crate::mcp::relevance::entry_score(&iri, label.into_iter(), question);
            (score > 0).then(|| (score, c["instances"].as_u64().unwrap_or(0), iri))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    scored
        .into_iter()
        .take(max)
        .map(|(_, _, iri)| iri)
        .collect()
}

/// Whether `iri` is absolute and can stand between angle brackets in a query.
pub(super) fn safe_iri(iri: &str) -> bool {
    oxiri::Iri::parse(iri).is_ok() && !iri.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// An absolute IRI that a clarification answer names, in angle brackets or under one
/// of `prefixes`.
pub(super) fn answered_iri(answer: &str, prefixes: &Value) -> Option<String> {
    let a = answer.trim();
    let iri = if a.starts_with('<') && a.ends_with('>') {
        a.trim_matches(['<', '>']).to_string()
    } else {
        let e = expanded(a, prefixes);
        if e == a {
            return None;
        }
        e
    };
    safe_iri(&iri).then_some(iri)
}

#[cfg(test)]
#[path = "grounding_tests.rs"]
mod tests;
