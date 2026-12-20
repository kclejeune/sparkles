//! Run the memory tools against an already open binding handle. No listener,
//! directory reopen, store observers, or background review workers are needed.
use super::{AppState, Call, Dataset, DbType, McpConfig, McpServer, Principal, ToolError};
use serde_json::{Map, Value};
use sparkles::{Error, task::Control};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Operation {
    Recall,
    Link,
    Assert,
    Template,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Recall => "recall",
            Self::Link => "link_entities",
            Self::Assert => "assert_facts",
            Self::Template => "shape_template",
        }
    }

    /// Check logical transaction ownership on the caller's thread, before a
    /// worker can wait on the caller's writer permit. Live reads need no lock.
    pub fn needs_writer_check(self, input: &str) -> sparkles::Result<bool> {
        if matches!(self, Self::Assert) {
            return Ok(true);
        }
        let args = Self::arguments(input)?;
        Ok(
            ["at", "atCommit", "reviewPolicy", "matchingPolicy", "branch"]
                .iter()
                .any(|k| args.get(*k).is_some_and(|v| !v.is_null())),
        )
    }

    fn arguments(input: &str) -> sparkles::Result<Map<String, Value>> {
        if input.len() > 1 << 20 {
            return Err(Error::invalid("memory arguments exceed 1 MiB"));
        }
        serde_json::from_str(input)
            .map_err(|e| Error::invalid(format!("invalid memory arguments: {e}")))
    }

    pub fn run(
        self,
        ds: &sparkles::Dataset,
        input: &str,
        ctl: &Control,
    ) -> sparkles::Result<Value> {
        ctl.check()?;
        let mut args = Self::arguments(input)?;
        // Node transports u64 selectors as decimal strings to avoid rounding.
        for key in ["ifHead", "atCommit"] {
            if let Some(Value::String(raw)) = args.get(key) {
                let seq = raw
                    .parse::<u64>()
                    .map_err(|_| Error::invalid(format!("{key} must be a commit number")))?;
                args.insert(key.into(), seq.into());
            }
        }
        if args.contains_key("dataset") {
            return Err(Error::invalid("the dataset handle selects the dataset"));
        }
        if ds.store().branch_name() != sparkles::branch::MAIN {
            return Err(Error::invalid(
                "use the main dataset handle and the branch argument",
            ));
        }
        if matches!(self, Self::Recall) {
            if args.get("format").is_some_and(|v| v != "json") {
                return Err(Error::invalid("embedded recall returns JSON"));
            }
            args.insert("format".into(), "json".into());
        }
        let arrived = Instant::now();
        let mut cfg = McpConfig {
            allow_update: matches!(self, Self::Assert),
            stored_queries: false,
            only: Some([self.name().to_owned()].into()),
            ..Default::default()
        };
        if let Some(deadline) = ctl.deadline {
            let left = deadline
                .checked_duration_since(arrived)
                .ok_or(Error::Timeout)?;
            cfg.max_timeout = cfg.max_timeout.min(left);
            cfg.default_timeout = cfg.default_timeout.min(left);
        }
        let state = AppState::standalone(Default::default(), cfg.max_timeout);
        let mut server = McpServer::new(Arc::new(state), cfg);
        if !server.offers(self.name()) {
            return Err(Error::Unsupported(format!(
                "{} is unavailable in this build",
                self.name()
            )));
        }
        server.embedded = Some(wrap(ds.clone(), None));
        let mut call = Call {
            arrived,
            principal: Principal::local(),
            request_id: "embedded".into(),
            cancel: ctl.cancel.flag(),
            headers: None,
            grant: None,
            preparation: None,
            held: None,
            stored_writes: None,
        };
        server
            .run_now(self.name(), args, &mut call)
            .map(super::Outcome::into_json_value)
            .map_err(binding_error)
    }
}

// Unlike the server registry, a binding borrows a dataset and must leave
// its prefix filter, guard observer and materialized views alone.
pub(super) fn wrap(ds: sparkles::Dataset, main: Option<&Arc<Dataset>>) -> Arc<Dataset> {
    let name = main.map_or_else(|| ds.name().unwrap_or("memory"), |d| d.name.as_str());
    Arc::new(Dataset {
        name: name.into(),
        kind: if ds.store().is_persistent() {
            DbType::Persistent
        } else {
            DbType::Memory
        },
        branch: main.map(|main| crate::state::BranchOf {
            name: ds.store().branch_name().into(),
            main: Arc::downgrade(main),
        }),
        branches: Default::default(),
        ephemeral: true,
        validation_metrics: Arc::new(crate::obs::ValidationMetrics::new(name)),
        offline: Default::default(),
        dataset: ds,
    })
}

fn binding_error(e: ToolError) -> Error {
    match e.code.as_ref() {
        "cancelled" => Error::Cancelled,
        "timeout" => Error::Timeout,
        _ => Error::Component(Box::new(
            sparkles::error::ComponentError::new("memory", e.code.as_ref(), e.text())
                .with_source(e),
        )),
    }
}

/// Keep the MCP code while using the existing Python and Node exception classes.
pub fn error_class(error: &sparkles::error::ComponentError) -> &'static str {
    let Some(e) = error
        .source
        .as_ref()
        .and_then(|s| s.downcast_ref::<ToolError>())
    else {
        return "StorageError";
    };
    match e.status {
        _ if e.budget.is_some() => "BudgetExceededError",
        400 | 413 => "InvalidInputError",
        403 => "PermissionDeniedError",
        404 | 410 => "NotFoundError",
        409 | 412 => "ConflictError",
        422 => "WriteRejectedError",
        _ => "StorageError",
    }
}

#[cfg(all(test, feature = "shacl"))]
#[test]
fn embedded_guard_catalog_and_bound_request() {
    use serde_json::json;
    let ds = sparkles::Dataset::memory();
    let guard = serde_json::from_value(json!({
        "format":2,"language":"shacl","mode":"reject","dataGraph":"union",
        "shapes":{"inline":r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:Shape> a sh:NodeShape ; sh:targetClass <urn:Project> ;
        sh:property [ sh:path <urn:owner> ; sh:minCount 1 ; sh:nodeKind sh:IRI ] ."#}
    }))
    .unwrap();
    ds.validation().guard().set_shacl(guard).unwrap();
    let template = |args: Value| Operation::Template.run(&ds, &args.to_string(), &Control::none());
    assert_eq!(
        template(json!({})).unwrap()["classes"],
        json!(["urn:Project"])
    );
    assert!(template(json!({"dataset":"other"})).is_err());
    let mut args = json!({"class":"urn:Project","subject":"urn:p","graph":"urn:facts","values":{"urn:owner":["\"literal\""]}});
    assert_eq!(template(args.clone()).unwrap_err().code(), "bad-argument");
    args["values"]["urn:owner"] = json!(["<urn:alice>"]);
    let filled = template(args).unwrap();
    assert_eq!(filled["assertion"]["facts"][1]["o"], "<urn:alice>");
    assert_eq!(
        filled["schema"]["properties"]["graph"]["const"],
        "<urn:facts>"
    );
    assert_eq!(ds.store().head_commit().seq, 0);
}

#[cfg(all(test, feature = "shacl"))]
#[test]
fn template_examples_skip_optional_blanks_and_vary_temporal_values() {
    use serde_json::json;
    let ds = sparkles::Dataset::memory();
    // C17 requires known vocabulary and entities even for a dry run.
    ds.update(
        r#"PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
        INSERT DATA {
            <urn:example:subject> a <urn:Thing> .
            <urn:Event> a <http://www.w3.org/2000/01/rdf-schema#Class> .
            <urn:day> a rdf:Property .
            <urn:when> a rdf:Property .
        }"#,
    )
    .unwrap();
    let guard = serde_json::from_value(json!({
        "format":2,"language":"shacl","mode":"reject","dataGraph":"union",
        "shapes":{"inline":r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        <urn:Shape> a sh:NodeShape ; sh:targetClass <urn:Event> ;
        sh:property [ sh:path <urn:blank> ; sh:nodeKind sh:BlankNode ],
          [ sh:path <urn:day> ; sh:minCount 2 ; sh:datatype xsd:date ],
          [ sh:path <urn:when> ; sh:minCount 2 ; sh:datatype xsd:dateTime ] ."#}
    }))
    .unwrap();
    ds.validation().guard().set_shacl(guard).unwrap();
    let out = Operation::Template
        .run(&ds, r#"{"class":"urn:Event"}"#, &Control::none())
        .unwrap();
    let facts = out["example"]["facts"].as_array().unwrap();
    assert_eq!(facts.len(), 5);
    assert!(!facts.iter().any(|f| f["p"] == "<urn:blank>"));
    for path in ["<urn:day>", "<urn:when>"] {
        let values = facts
            .iter()
            .filter(|f| f["p"] == path)
            .map(|f| f["o"].as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(values.len(), 2);
    }
    // The actual guard checks the lexical forms and the distinct cardinalities.
    Operation::Assert
        .run(&ds, &out["example"].to_string(), &Control::none())
        .unwrap();
}

#[cfg(all(test, feature = "shacl"))]
#[test]
fn template_graph_and_guard_report_the_same_other_components() {
    use serde_json::json;
    let ds = sparkles::Dataset::memory();
    let shapes = r#"<urn:Shape> a sh:NodeShape ; sh:targetClass <urn:Event> ;
        sh:property [ sh:path <urn:name> ; sh:minCount 1 ; sh:minLength 2 ;
            sh:pattern "^a" ; sh:in ("apple" "apricot") ; sh:uniqueLang false ; <urn:flag> true ] .
        <urn:custom> a sh:ConstraintComponent ; sh:parameter [ sh:path <urn:flag> ] ;
            sh:validator [ sh:ask "ASK { FILTER ($flag) }" ] ."#;
    ds.update(&format!("PREFIX sh: <http://www.w3.org/ns/shacl#> INSERT DATA {{ GRAPH <urn:shapes> {{ {shapes} }} }}")).unwrap();
    let guard = serde_json::from_value(json!({
        "format":2,"language":"shacl","mode":"reject","dataGraph":"union",
        "shapes":{"inline":format!("@prefix sh: <http://www.w3.org/ns/shacl#> . {shapes}")}
    }))
    .unwrap();
    ds.validation().guard().set_shacl(guard).unwrap();
    let property = |args: Value| {
        let mut result = Operation::Template
            .run(&ds, &args.to_string(), &Control::none())
            .unwrap();
        let mut property = result["constraints"]["properties"][0].take();
        // Only the configured guard enforces the constraints on write.
        property.as_object_mut().unwrap().remove("enforcement");
        property
    };
    let explicit = property(json!({"class":"urn:Event","shapesGraph":"urn:shapes"}));
    assert_eq!(explicit, property(json!({"class":"urn:Event"})));
    let other = explicit["other"].as_array().unwrap();
    assert_eq!(other.len(), 4);
    assert!(other.contains(&json!("urn:custom")));
}
