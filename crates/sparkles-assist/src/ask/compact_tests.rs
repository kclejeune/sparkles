//! Offline prompt measurements through the same provider adapter as a Gemini draft.
use super::*;
use std::fmt::Write;

// No Turtle prefix declarations, as with an N-Triples dump. Each class has an
// unlabelled alias with the same instances. Some properties mix several units.
fn encyclopedia() -> McpServer {
    const CLASS: &str = "http://dbpedia.org/ontology/";
    const ENTITY: &str = "http://dbpedia.org/resource/";
    const LABEL: &str = "<http://www.w3.org/2000/01/rdf-schema#label>";
    let mut ttl = format!("<{ENTITY}Berlin> {LABEL} \"Berlin\"@en ; a <{CLASS}City> .\n");
    for i in 0..120 {
        writeln!(ttl, "<{CLASS}Species{i}> {LABEL} \"Species {i}\"@en .").unwrap();
        for j in 0..(2 + i % 10) {
            writeln!(ttl, "<{ENTITY}Plant{i}_{j}> a <{CLASS}Species{i}>, <http://www.wikidata.org/entity/Q{i}> .").unwrap();
        }
    }
    for i in 0..320 {
        let p = format!("<http://dbpedia.org/property/field{i}>");
        writeln!(ttl, "{p} {LABEL} \"field {i}\"@en .").unwrap();
        for j in 0..(2 + i % 20) {
            writeln!(ttl, "<{ENTITY}Item{j}> {p} \"text\" .").unwrap();
        }
        if i % 8 == 0 {
            for j in 0..100 {
                writeln!(
                    ttl,
                    "<{ENTITY}Item{j}> {p} \"{j}\"^^<http://dbpedia.org/datatype/second> ."
                )
                .unwrap();
            }
            for unit in ["litre", "nicaraguanCórdoba", "inch", "squareMetre"] {
                writeln!(
                    ttl,
                    "<{ENTITY}Item0> {p} \"1\"^^<http://dbpedia.org/datatype/{unit}> ."
                )
                .unwrap();
            }
        }
    }
    writeln!(
        ttl,
        "<{ENTITY}Berlin> <{CLASS}birthPlace> <{ENTITY}Berlin> ."
    )
    .unwrap();
    server(&ttl)
}

#[test]
fn compact_dataset_and_question() {
    let s = encyclopedia();
    let mock = scripted(
        vec![draft("SELECT ?city WHERE { ?city a dbo:City }")],
        json!({}),
    );
    let mut m = models(&mock.url(), json!({}));
    m.config
        .providers
        .get_mut("mock")
        .unwrap()
        .defaults
        .context_tokens = Some(200_000);
    m.config.providers.get_mut("mock").unwrap().prompt_caching =
        Some(serde_json::from_value(json!({"enabled":true})).unwrap());
    for question in ["Which city is the birth place of Berlin?", "List species"] {
        let o = AskOptions {
            summary: false,
            pairs: vec![(Role::Draft, Pair::new("mock", "gemini-helium"))],
            ..opts(question)
        };
        let out = run(&s, &m, &o).0;
        assert_eq!(out["outcome"], "answered", "{out:#}");
    }
    let reqs = mock.requests();
    let messages = &reqs[0].body["messages"];
    assert_eq!(messages[1], reqs[1].body["messages"][1]);
    let common = messages[1]["content"].as_str().unwrap();
    let question = messages[2]["content"].as_str().unwrap();
    let data = |s: &str| {
        s.split_once("<data>\n")
            .unwrap()
            .1
            .split_once("\n</data>")
            .unwrap()
            .0
            .len()
    };
    eprintln!(
        "common {} (data {}), question {} (data {})",
        common.len(),
        data(common),
        question.len(),
        data(question)
    );
    // Same fixture and Gemini message boundaries at 22096c4d2. Compare
    // bytes inside the data blocks so instruction changes cannot mask growth.
    const BEFORE_COMMON: usize = 16_137;
    const BEFORE_QUESTION: usize = 8_120;
    assert!(data(common) * 2 <= BEFORE_COMMON);
    assert!(data(question) * 100 <= BEFORE_QUESTION * 65);
    assert!(common.contains("dbo: <http://dbpedia.org/ontology/>"));
    assert!(common.contains("dbp: <http://dbpedia.org/property/>"));
    assert!(common.contains("dt: <http://dbpedia.org/datatype/>"));
    assert!(common.contains("dt:second 100 xsd:string"));
    assert!(!common.contains("wd:Q") && !common.contains("dbr:"));
    assert!(question.contains("dbr: <http://dbpedia.org/resource/>"));
    assert!(question.contains("wd: <http://www.wikidata.org/entity/>"));
    assert!(question.contains("wd:Q"));
    assert!(question.contains("dbo:birthPlace  1 iri 1"));
    assert!(question.contains(r#"dbr:Berlin "Berlin" types: dbo:City"#));
    for text in [common, question] {
        assert!(!text.contains("nicaraguanCórdoba"));
    }
}

#[test]
fn standalone_prefixes_cover_voting_repair_and_preview() {
    let s = server(
        r#"
        <http://dbpedia.org/resource/Berlin> a <http://dbpedia.org/ontology/City> ;
            <http://dbpedia.org/property/time> "1"^^<http://dbpedia.org/datatype/second> .
    "#,
    );
    let q = r#"SELECT ?t WHERE { dbr:Berlin a dbo:City ; dbp:time ?t FILTER(datatype(?t) = dt:second) }"#;
    for (run_query, votes, repair) in [(true, 2, false), (true, 1, true), (false, 1, false)] {
        let mut drafts = vec![];
        if repair {
            drafts.push(draft("SELECT ?s WHERE { ?s unknown:name ?n }"));
        }
        drafts.push(draft(q));
        let mock = scripted(drafts, json!({}));
        let m = models(&mock.url(), json!({}));
        let o = AskOptions {
            summary: false,
            run: run_query,
            drafts: votes,
            ..opts("Which time is listed?")
        };
        let out = run(&s, &m, &o).0;
        assert_eq!(
            out["outcome"],
            if run_query { "answered" } else { "checked" },
            "{out}"
        );
        assert_eq!(mock.requests().len(), votes + usize::from(repair));
        let query = out["result"]["query"].as_str().unwrap();
        assert!(
            sparkles::sparql::parse_query(query, None, &[]).is_ok(),
            "{query}"
        );
        assert_eq!(query.matches("PREFIX ").count(), 4, "{query}");
        assert!(query.ends_with("LIMIT 1000"), "{query}");
        if run_query {
            assert_eq!(out["result"]["results"]["total"], 1, "{out}");
        }
    }
}

#[test]
fn organization_schema_and_stored_prefixes() {
    let s = server(include_str!("../../../../testsuite/ask/org.ttl"));
    let mock = scripted(
        vec![draft("SELECT ?p WHERE { ?p ex:memberOf res:team_Ingest }")],
        json!({}),
    );
    let m = models(&mock.url(), json!({"contextTokens":200000}));
    let o = AskOptions {
        summary: false,
        ..opts("Who belongs to a team?")
    };
    let out = run(&s, &m, &o).0;
    assert_eq!(out["outcome"], "answered", "{out}");
    let query = out["result"]["query"].as_str().unwrap();
    assert_eq!(query.matches("PREFIX ").count(), 2, "{query}");
    assert!(
        sparkles::sparql::parse_query(query, None, &[]).is_ok(),
        "{query}"
    );
    let text = mock::prompt_of(&mock.requests()[0]);
    for term in [
        "ex:Employee",
        "ex:Team",
        "ex:memberOf",
        "ex:hasSkill",
        "ex:author",
    ] {
        assert!(text.contains(term), "{text}");
    }
    assert!(!text.contains("dbpedia.org"));
}

#[test]
fn clarification_uses_a_synthesized_resource_prefix() {
    let s = server(
        r#"
        <http://dbpedia.org/resource/Paris> <http://www.w3.org/2000/01/rdf-schema#label> "Paris"@en .
        <http://dbpedia.org/resource/Berlin> <http://dbpedia.org/ontology/populationTotal> 100 .
    "#,
    );
    let mock = scripted(
        vec![draft(
            "SELECT ?n WHERE { dbr:Berlin dbo:populationTotal ?n }",
        )],
        json!({}),
    );
    let m = models(&mock.url(), json!({"contextTokens":200000}));
    let o = AskOptions {
        summary: false,
        clarification: Some("dbr:Berlin".into()),
        ..opts("Which city has a greater population than Paris?")
    };
    let mut entities = Value::Null;
    let out = ask(&s, &m, &Principal::local(), &o, &mut |event, v| {
        if event == "ground" {
            entities = v["predicateUse"]["entities"].clone();
        }
    });
    assert_eq!(out["outcome"], "answered", "{out}");
    let text = mock::prompt_of(&mock.requests()[0]);
    assert!(
        text.contains("dbr: <http://dbpedia.org/resource/>"),
        "{text}"
    );
    assert_eq!(
        entities[0], "http://dbpedia.org/resource/Berlin",
        "{entities}"
    );
    assert!(
        text.contains("dbr:Berlin as subject: dbo: populationTotal 1"),
        "{text}"
    );
}
