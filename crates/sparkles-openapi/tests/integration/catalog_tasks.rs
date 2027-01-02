use serde_json::{Value as J, json};

fn doc() -> J {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Released clients match on the kinds of `SourceTask`. A new kind of task is a schema of
/// its own, which only the routes of that kind answer.
#[test]
fn a_pin_has_its_own_task_schema() {
    let doc = doc();
    let kind = |schema: &str| &doc["components"]["schemas"][schema]["properties"]["kind"]["enum"];
    assert_eq!(
        *kind("SourceTask"),
        json!([
            "source-load",
            "source-check",
            "source-fetch",
            "source-mirror"
        ])
    );
    assert_eq!(*kind("SourcePinTask"), json!(["source-pin"]));

    let pin = "/api/v1/server/catalog/resources/{id}/versions/{version}/pin";
    let mut answered = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        let schema = &item["post"]["responses"]["202"]["content"]["application/json"]["schema"];
        match schema["$ref"].as_str() {
            Some("#/components/schemas/SourcePinTask") => assert_eq!(path, pin),
            Some("#/components/schemas/SourceTask") => answered.push(path.as_str()),
            _ => continue,
        }
    }
    assert!(
        answered.len() > 3 && !answered.contains(&pin),
        "{answered:?}"
    );
    let schema = &doc["paths"][pin]["post"]["responses"]["202"]["content"]["application/json"];
    assert_eq!(
        schema["schema"]["$ref"],
        "#/components/schemas/SourcePinTask"
    );
}
