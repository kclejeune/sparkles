use super::*;
use serde_json::json;
fn preferred_candidate(mention: &str, question: &str, candidates: &[Value]) -> Option<usize> {
    preferred_display_candidate(
        mention,
        question,
        candidates,
        &json!({
            "dbr":"http://dbpedia.org/resource/", "dbc":"http://dbpedia.org/resource/Category:",
            "dbo":"http://dbpedia.org/ontology/", "skos":"http://www.w3.org/2004/02/skos/core#",
            "owl":"http://www.w3.org/2002/07/owl#", "rdf":"http://www.w3.org/1999/02/22-rdf-syntax-ns#",
            "rdfs":"http://www.w3.org/2000/01/rdf-schema#"
        }),
    )
}
fn candidates() -> Vec<Value> {
    vec![
        json!({"iri":"<http://dbpedia.org/resource/Category:Salt_Lake_City>","label":"Salt Lake City","types":["skos:Concept"]}),
        json!({"iri":"<http://dbpedia.org/resource/Salt_Lake_City_(fictional_city)>","label":"Salt Lake City fictional city","types":["dbo:City"]}),
        json!({"iri":"<http://dbpedia.org/resource/Salt_Lake_City>","label":"Salt Lake City","types":["dbo:City"]}),
    ]
}
#[test]
fn resource_beats_its_category_and_qualified_namesake() {
    assert_eq!(
        preferred_candidate(
            "Salt Lake City",
            "What is the time zone of Salt Lake City?",
            &candidates()
        ),
        Some(2)
    );
}
#[test]
fn true_ambiguity_explicit_categories_and_conflicting_kinds_remain() {
    let mut c = candidates();
    c.push(json!({"iri":"<https://example.org/Salt_Lake_City>"}));
    assert_eq!(
        preferred_candidate("Salt Lake City", "Salt Lake City?", &c),
        None
    );
    assert_eq!(
        preferred_candidate(
            "Salt Lake City",
            "Which category represents Salt Lake City?",
            &candidates()
        ),
        None
    );
    assert_eq!(
        preferred_candidate(
            "Salt Lake City",
            "Who wrote the book Salt Lake City?",
            &candidates()
        ),
        None
    );
    assert_eq!(
        preferred_candidate(
            "Ana Lima",
            "Who is Ana Lima?",
            &[json!({"iri":"res:ana"}), json!({"iri":"res:ana2"})]
        ),
        None
    );
}
#[test]
fn prefixed_and_percent_encoded_names_and_matching_explicit_kind() {
    assert_eq!(
        preferred_candidate(
            "São Paulo",
            "São Paulo?",
            &[
                json!({"iri":"<http://dbpedia.org/resource/S%C3%A3o_Paulo>","label":"São Paulo","types":["dbo:City"]}),
                json!({"iri":"dbc:São_Paulo","label":"São Paulo","types":["skos:Concept"]})
            ]
        ),
        Some(0)
    );
    assert_eq!(
        preferred_candidate(
            "Berlin",
            "What is the city Berlin?",
            &[
                json!({"iri":"dbr:Berlin","label":"Berlin","types":["dbo:City"]}),
                json!({"iri":"dbc:Berlin","label":"Berlin","types":["skos:Concept"]})
            ]
        ),
        Some(0)
    );
    assert_eq!(
        preferred_candidate(
            "Berlin",
            "Berlin?",
            &[json!({"iri":"dbr:Berlin","typeMatch":false})]
        ),
        None
    );
}
#[test]
fn disambiguation_pages_and_genuine_same_label_namesakes_remain_ambiguous() {
    let c = vec![
        json!({"iri":"dbr:Mercury","label":"Mercury","types":["dbo:WikimediaDisambiguation"]}),
        json!({"iri":"dbr:Mercury_(planet)","label":"Mercury","types":["dbo:Planet"]}),
        json!({"iri":"dbc:Mercury","label":"Mercury","types":["skos:Concept"]}),
    ];
    assert_eq!(preferred_candidate("Mercury", "What is Mercury?", &c), None);
    let c = vec![
        json!({"iri":"dbr:Washington","label":"Washington","types":["dbo:State"]}),
        json!({"iri":"dbr:Washington,_D.C.","label":"Washington","types":["dbo:City"]}),
        json!({"iri":"dbc:Washington","label":"Washington","types":["skos:Concept"]}),
    ];
    assert_eq!(
        preferred_candidate("Washington", "Where is Washington?", &c),
        None
    );
    assert_eq!(
        preferred_candidate(
            "Berlin",
            "Berlin?",
            &[
                json!({"iri":"dbr:Berlin","label":"Berlin"}),
                json!({"iri":"dbc:Berlin","label":"Berlin","types":["skos:Concept"]})
            ]
        ),
        None
    );
}
#[test]
fn category_free_namesakes_and_generic_thing_types_do_not_get_auto_selected() {
    let c = vec![
        json!({"iri":"dbr:Casablanca","label":"Casablanca","types":["dbo:City"]}),
        json!({"iri":"dbr:Casablanca_(film)","label":"Casablanca (film)","types":["dbo:Film"]}),
    ];
    assert_eq!(
        preferred_candidate("Casablanca", "Who is the director of Casablanca?", &c),
        None
    );
    let mut with_category = c.clone();
    with_category
        .push(json!({"iri":"dbc:Casablanca","label":"Casablanca","types":["skos:Concept"]}));
    assert_eq!(
        preferred_candidate(
            "Casablanca",
            "Who is the director of Casablanca?",
            &with_category
        ),
        None
    );
    let c = vec![
        json!({"iri":"dbr:German","label":"German","types":["owl:Thing"]}),
        json!({"iri":"dbc:German","label":"German","types":["skos:Concept"]}),
    ];
    assert_eq!(
        preferred_candidate("German", "Which German cities?", &c),
        None
    );
}
#[test]
fn balanced_schema_keeps_structure_question_matches_and_unique_terms() {
    let common =
        json!([{"iri":"rdf:type"},{"iri":"rdfs:label"},{"iri":"ex:common"},{"iri":"ex:other"}]);
    let relevant = json!([{"iri":"rdfs:label"},{"iri":"ex:timeZone"},{"iri":"ex:birthPlace"},{"iri":"ex:common"}]);
    let common = json!({"classes": common});
    let relevant = json!({"classes": relevant});
    let (actual, split) = balanced_entries(&common, &relevant, "classes", 4);
    assert_eq!(split, 2);
    assert_eq!(
        actual
            .iter()
            .map(|e| e["iri"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["rdf:type", "rdfs:label", "ex:timeZone", "ex:birthPlace"]
    );
    assert_eq!(
        balanced_entries(&Value::Null, &relevant, "classes", 4)
            .0
            .len(),
        4
    );
    assert_eq!(
        balanced_entries(&common, &Value::Null, "classes", 4)
            .0
            .len(),
        4
    );
    assert!(
        balanced_entries(&common, &relevant, "classes", 0)
            .0
            .is_empty()
    );
}
#[test]
fn display_preference_respects_type_namespaces_and_rival_match_evidence() {
    let c = vec![
        json!({"iri":"dbr:Berlin","label":"Berlin","types":["dbo:City"]}),
        json!({"iri":"<http://other.example/Berlin>","label":"Berlin","types":["<http://example.org/Concept>"]}),
    ];
    assert_eq!(preferred_candidate("Berlin", "What is Berlin?", &c), None);
    let c = vec![
        json!({"iri":"dbr:Dune","label":"Dune","types":["dbo:Novel","dbo:Work"]}),
        json!({"iri":"dbr:Dune_(film)","label":"Dune (film)","types":["dbo:Film","dbo:Work"]}),
        json!({"iri":"dbc:Dune","label":"Dune","types":["skos:Concept"]}),
    ];
    assert_eq!(preferred_candidate("Dune", "Who directed Dune?", &c), None);
    let c = vec![
        json!({"iri":"dbr:Berlin","label":"Berlin","types":["dbo:City"]}),
        json!({"iri":"dbr:Berlin_(town)","label":"Berlin (town)","types":["dbo:City"],"matchedBy":["exact"]}),
        json!({"iri":"dbc:Berlin","label":"Berlin","types":["skos:Concept"]}),
    ];
    assert_eq!(preferred_candidate("Berlin", "Where is Berlin?", &c), None);
    assert_eq!(
        preferred_candidate(
            "Salt Lake City",
            "Who wrote the book ‘Salt Lake City’?",
            &candidates()
        ),
        None
    );
}

#[test]
fn compact_names_keep_the_plain_sparql_subset() {
    let prefixes = json!({"ex":"urn:example:"});
    let prefixes = prefixes.as_object().unwrap();
    for local in ["9Lives", "_猫", "São_Paulo", "東-京", "a\u{345}"] {
        let iri = format!("urn:example:{local}");
        let short = compact(&iri, prefixes);
        assert_eq!(short, format!("ex:{local}"));
        let query = format!("PREFIX ex: <urn:example:> ASK {{ ?s a {short} }}");
        assert!(
            sparkles::sparql::parse_query(&query, None, &[]).is_ok(),
            "{query}"
        );
    }
    for local in [
        "-bad", "metre²", "ª", "𐐀", "\u{345}a", "A(B)", "x.", "x:y", "a%20b",
    ] {
        let iri = format!("urn:example:{local}");
        assert_eq!(compact(&iri, prefixes), format!("<{iri}>"));
    }
}

#[test]
fn safe_iris_are_absolute_and_safe_in_a_sparql_iriref() {
    assert!(safe_iri("urn:example:東京"));
    assert!(safe_iri("https://example.org/a%20b"));
    for bad in [
        "1bad:scheme",
        "urn:x%zz",
        "http://[bad",
        "urn:a>b",
        "urn:a\\b",
        "urn:a\nb",
        "urn:a\u{85}b",
        "urn:a\u{a0}b",
        "urn:a\u{2003}b",
    ] {
        assert!(!safe_iri(bad), "{bad:?}");
    }
}

#[test]
fn usage_lines_rank_question_words_then_counts_and_compact_iris() {
    let prefixes = json!({"ex": "http://example.org/", "exv": "http://example.org/v/"});
    let p = prefixes.as_object().unwrap();
    assert_eq!(
        compact("http://example.org/v/elevation", p),
        "exv:elevation"
    );
    assert_eq!(
        compact("<http://example.org/a(b)>", p),
        "<http://example.org/a(b)>"
    );
    assert_eq!(compact("http://other.org/x", p), "<http://other.org/x>");
    let rows = json!({"prefixes": {"ex2": "http://example.org/"}, "rows": [
        ["ex2:wikiLink", "\"900\"^^xsd:integer"],
        ["<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>", "\"40\"^^xsd:integer"],
        ["<http://example.org/elevation>", "\"3\"^^xsd:integer"],
        ["<http://example.org/name>", "12"],
        ["\"not an iri\"", "1"],
        ["unknown:x", "1"],
    ]});
    let words = crate::mcp::relevance::words("How high is the elevation of Mont Blanc?");
    let ranked = ranked_usage(
        &rows,
        &words,
        &["http://www.w3.org/1999/02/22-rdf-syntax-ns#type"],
        3,
    );
    assert_eq!(
        ranked,
        [
            ("http://example.org/elevation".to_string(), 3),
            ("http://example.org/wikiLink".to_string(), 900),
            ("http://example.org/name".to_string(), 12)
        ]
    );
}

#[test]
fn usage_groups_by_namespace() {
    let prefixes = json!({"ex": "http://example.org/"});
    let p = prefixes.as_object().unwrap();
    let ranked = [
        ("http://dbpedia.org/property/satellites".to_string(), 1),
        ("http://example.org/name".to_string(), 3),
        ("http://dbpedia.org/property/mass".to_string(), 2),
        ("http://dbpedia.org/property/a(b)".to_string(), 4),
    ];
    assert_eq!(
        grouped(&ranked, p),
        "<http://dbpedia.org/property/> satellites 1, mass 2; ex: name 3; <http://dbpedia.org/property/a(b)> 4"
    );
}

#[test]
fn matched_classes_and_clarification_iris() {
    let prefixes = json!({"ex": "http://example.org/"});
    let classes = vec![
        json!({"iri": "ex:Mountain", "label": "mountain", "instances": 10}),
        json!({"iri": "ex:Person", "label": "person", "instances": 99}),
        json!({"iri": "ex:MountainRange", "instances": 5}),
    ];
    let words = crate::mcp::relevance::words("What is the highest mountain in Germany?");
    assert_eq!(
        matched_classes(&classes, &words, &prefixes, 2),
        [
            "http://example.org/Mountain",
            "http://example.org/MountainRange"
        ]
    );
    assert_eq!(
        answered_iri("<http://example.org/Mars>", &prefixes).as_deref(),
        Some("http://example.org/Mars")
    );
    assert_eq!(
        answered_iri("ex:Mars", &prefixes).as_deref(),
        Some("http://example.org/Mars")
    );
    assert_eq!(answered_iri("the planet", &prefixes), None);
    assert_eq!(answered_iri("<http://example.org/a b>", &prefixes), None);
    assert!(safe_iri("http://example.org/A_(b)"));
    assert!(!safe_iri("http://example.org/a> } DROP"));
    assert!(!safe_iri("relative"));
}

#[test]
fn rebound_vocabulary_prefix_is_not_a_standard_taxonomy_type() {
    let c = vec![
        json!({"iri":"<http://example.org/Berlin>","label":"Berlin","types":["<http://example.org/City>"]}),
        json!({"iri":"<http://other.example/Berlin>","label":"Berlin","types":["skos:Concept"]}),
    ];
    assert_eq!(
        preferred_display_candidate(
            "Berlin",
            "Berlin?",
            &c,
            &json!({"skos":"http://example.org/"})
        ),
        None
    );
}

#[test]
fn content_matches_rank_before_grammatical_matches_without_dropping_entries() {
    let prefixes = json!({"ex":"https://example.org/"});
    let entries = [
        json!({"iri":"ex:theWinner"}),
        json!({"iri":"ex:theLead", "label":"project manager"}),
        json!({"iri":"ex:inChargeOf"}),
        json!({"iri":"ex:projectCode"}),
    ];
    let mut predicates: Vec<_> = entries.iter().enumerate().collect();
    rank_question_predicates(&mut predicates, "Who was the project manager?", &prefixes);
    assert_eq!(
        predicates.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
        [1, 3, 0, 2]
    );
    let original = predicates.clone();
    rank_question_predicates(&mut predicates, "Who was there?", &prefixes);
    assert_eq!(predicates, original);
}

#[test]
fn quoted_words_and_acronyms_keep_their_role_in_predicate_selection() {
    let question = r#"Which WHO project has a "list"?"#;
    let words = crate::mcp::relevance::words(question);
    let content = content_words(question, &words);
    assert_eq!(content, crate::mcp::relevance::words("WHO project list"));
}

#[test]
fn direct_from_predicate_survives_a_full_page() {
    let entries = [
        json!({"iri":"ex:head"}),
        json!({"iri":"ex:other"}),
        json!({"iri":"ex:from"}),
        json!({"iri":"ex:message"}),
    ];
    let mut predicates: Vec<_> = entries.iter().enumerate().collect();
    rank_question_predicates(
        &mut predicates[1..],
        "Which messages are from Alice?",
        &json!({"ex":"https://example.org/"}),
    );
    assert_eq!(predicates.len(), 4);
    assert_eq!(predicates[0].1["iri"], "ex:head");
    assert_eq!(predicates[1].1["iri"], "ex:message");
    assert_eq!(predicates[2].1["iri"], "ex:from");
}

#[test]
fn large_schema_defers_equal_count_aliases_without_excluding_matches() {
    let common = json!({
        "totals": {"classes": 300},
        "prefixes": {"wd":"http://www.wikidata.org/entity/"},
        "classes": [
            {"iri":"wd:Q5", "instances":10},
            {"iri":"<http://www.ontologydesignpatterns.org/ont/dul/DUL.owl#NaturalPerson>", "instances":10},
            {"iri":"dbo:Person","label":"Person","instances":10},
            {"iri":"dbo:Place","instances":9},
            {"iri":"dbo:City","instances":8},
            {"iri":"dbo:Country","instances":7},
            {"iri":"dbo:School","instances":6},
            {"iri":"dbo:Team","instances":5}
        ]
    });
    let relevant = json!({"classes":[{"iri":"wd:Q5"}, {"iri":"dbo:Lake"}]});
    let (entries, head) = balanced_entries(&common, &relevant, "classes", 8);
    assert_eq!(head, 2);
    assert_eq!(entries.len(), 6);
    assert_eq!(entries[0]["iri"], "dbo:Person");
    assert_eq!(entries[1]["iri"], "dbo:Place");
    assert_eq!(entries[2]["iri"], "wd:Q5");
    assert_eq!(entries[3]["iri"], "dbo:Lake");
    let (fallback, n) = balanced_entries(&common, &Value::Null, "classes", 8);
    assert_eq!(&entries[..head], &fallback[..n]);
    assert_eq!(fallback.len(), 8);
}

#[test]
fn equal_counts_preserve_unlabelled_domain_classes_at_the_cutoff() {
    let common = json!({
        "totals": {"classes": 300},
        "prefixes": {"wd":"https://example.org/domain/"},
        "classes": [
            {"iri":"wd:Q5", "instances":10},
            {"iri":"ex:Team","label":"Team","instances":10},
            {"iri":"ex:Country","instances":9}
        ]
    });
    let relevant = json!({"classes":[{"iri":"ex:City"}, {"iri":"ex:Lake"}]});
    let (entries, head) = balanced_entries(&common, &relevant, "classes", 4);
    assert_eq!(head, 1);
    assert_eq!(entries[0]["iri"], "wd:Q5");
}
