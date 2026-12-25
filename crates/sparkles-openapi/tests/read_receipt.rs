//! The shared fixtures of spec C35 against the `ReadReceiptV1` schema. The Rust type and
//! the web UI's reader run the same fixtures. `spec_parity` compares the checked-in
//! document with the built one.

use serde_json::Value as J;
use sparkles_openapi::mismatch;
use std::collections::BTreeSet;

#[test]
fn the_shared_fixtures_agree() {
    let doc: J = serde_json::from_str(include_str!("../../../docs/openapi.json")).unwrap();
    let fixtures: J =
        serde_json::from_str(include_str!("../../../testsuite/read-receipt/v1.json")).unwrap();
    let schema = &doc["components"]["schemas"]["ReadReceiptV1"];
    let mut written = BTreeSet::new();
    for c in fixtures["accepted"].as_array().unwrap() {
        let (name, r) = (&c["name"], &c["receipt"]);
        assert_eq!(mismatch(&doc, schema, r, "$"), None, "{name}");
        let kept = c.get("written").unwrap_or(r).as_object().unwrap();
        written.extend(kept.keys().cloned());
    }
    // every described member has a fixture
    let described = schema["properties"].as_object().unwrap();
    assert!(described.keys().eq(written.iter()), "{written:?}");
    for c in fixtures["refused"].as_array().unwrap() {
        let (name, r) = (&c["name"], &c["receipt"]);
        assert!(mismatch(&doc, schema, r, "$").is_some(), "{name}");
    }
}
