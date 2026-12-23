//! The module's entry points in a wasm runtime (node, through wasm-bindgen-test-runner),
//! where `std` has no clock: a lint or format without a deadline must never read one.
//! `mise run fmt:wasm` runs these.
#![cfg(all(target_arch = "wasm32", target_os = "unknown"))]

use serde_json::{Value, json};
use sparkles_fmt_wasm::{format, lint};
use wasm_bindgen_test::wasm_bindgen_test;

fn lint_json(req: Value) -> Value {
    serde_json::from_str(&lint(&req.to_string())).unwrap()
}

#[wasm_bindgen_test]
fn json_ld_lints_without_a_clock() {
    let r = lint_json(json!({"text": "{}", "language": "jsonld"}));
    assert_eq!(r["diagnostics"], json!([]), "{r}");
    let doc = r#"{"@context": {"sh": "http://www.w3.org/ns/shacl#"}, "@id": "urn:s", "sh:select": "SELECT $this { $this p:p ?o FILTER(?o) }", "http://x/p": {"@value": "a", "@language": "EN"}}"#;
    let r = lint_json(json!({"text": doc, "language": "jsonld"}));
    let rules: Vec<&str> = r["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["rule"].as_str().unwrap())
        .collect();
    assert!(rules.contains(&"undefined-prefix"), "{r}");
    assert!(rules.contains(&"language-tag-case"), "{r}");
    // and the fixes, which expand the document again
    let r = lint_json(json!({"text": doc, "language": "jsonld", "fix": true}));
    assert_eq!(r["applied"], 1, "{r}");
}

#[wasm_bindgen_test]
fn every_language_lints_and_formats_without_a_clock() {
    for (text, lang) in [
        ("PREFIX u: <http://u/>\nASK {}", "sparql"),
        (
            "@prefix sh: <http://www.w3.org/ns/shacl#> .\n[ sh:select \"\"\"SELECT * { ?s ?p ?o }\"\"\" ] .\n",
            "turtle",
        ),
        ("<urn:s> <urn:p> \"a\"@EN .\n", "ntriples"),
        ("<urn:s> <urn:p> \"a\"@EN <urn:g> .\n", "nquads"),
        ("shape <http://x/S> { <http://x/p> IRI . }", "shaclc"),
    ] {
        let r = lint_json(json!({"text": text, "language": lang}));
        assert!(r["diagnostics"].is_array(), "{lang}: {r}");
        let f: Value = serde_json::from_str(&format(
            &json!({"text": text, "language": lang}).to_string(),
        ))
        .unwrap();
        assert!(f["text"].is_string(), "{lang}: {f}");
    }
}

#[wasm_bindgen_test]
fn format_and_lint_wire_contract() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../testsuite/consolidation/format-lint.json"
    ))
    .unwrap();
    assert!(!cases.is_empty());
    for case in cases {
        let input = case["request"].to_string();
        let output = match case["route"].as_str().unwrap() {
            "format" => format(&input),
            "lint" => lint(&input),
            route => panic!("unknown route {route}"),
        };
        let mut body: Value = serde_json::from_str(&output).unwrap();
        if case["status"] != 200 {
            assert_eq!(
                body.as_object_mut().unwrap().remove("status").unwrap(),
                case["status"],
                "{input}"
            );
        }
        assert_eq!(body, case["body"], "{input}");
    }
}

#[wasm_bindgen_test]
fn sparse_lint_offsets_survive_a_wider_stride() {
    // Exceed 4096 checkpoints at the initial 64-byte stride. The next
    // checkpoint falls inside the emoji, before a combining mark and CRLF.
    let text = format!(
        "#{}😀e\u{301}\r\n<urn:s> <urn:p> \"é\"@EN .\n",
        "a".repeat((1 << 18) - 2)
    );
    let from = text[..text.find("@EN").unwrap()].encode_utf16().count();
    let answer = lint_json(json!({"text": text, "language": "ntriples"}));
    let finding = &answer["diagnostics"][0];
    assert_eq!(finding["rule"], "language-tag-case", "{answer}");
    let edit = &finding["fix"]["edits"][0];
    for range in [finding, edit] {
        assert_eq!(range["from"], from);
        assert_eq!(range["to"], from + 3);
    }
    assert_eq!(edit["insert"], "@en");
}
