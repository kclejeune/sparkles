//! Transport-free agent memory operations (`recall`, `link_entities`, `assert_facts`,
//! `shape_template` and `entity_timeline`) running directly against a [`Dataset`] handle.
//!
//! No HTTP server, MCP protocol adapter, pin table, or `AppState` is constructed.
//! Both native Rust callers (via [`Dataset::agent_memory`] / [`AgentMemory`]) and
//! language bindings (via [`Operation`] and [`error_class`]) execute through this
//! module, and `sparkles-mcp` delegates its corresponding MCP tools here.

#[doc(hidden)]
pub mod assert;
#[doc(hidden)]
pub mod check_helpers;
#[doc(hidden)]
pub mod coverage;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod evidence_budget;
#[doc(hidden)]
pub mod host;
#[doc(hidden)]
pub mod link;
#[doc(hidden)]
pub mod reader;
#[doc(hidden)]
pub mod recall;
#[doc(hidden)]
pub mod render;
#[doc(hidden)]
pub mod span;
#[doc(hidden)]
pub mod stored;
#[cfg(feature = "shacl")]
#[doc(hidden)]
pub mod template;
#[doc(hidden)]
pub mod text;
#[doc(hidden)]
pub mod timeline;
#[doc(hidden)]
pub mod write_helpers;

pub use error::error_class;

use crate::Dataset;
use crate::error::{Error, Result};
use crate::task::Control;
use error::{ToolError, binding_error};
use host::{EmbeddedHost, Outcome};
use serde_json::{Map, Value};

/// Transport-free handle for running agent-memory operations directly on a [`Dataset`].
///
/// Construct via [`Dataset::agent_memory`] or [`AgentMemory::new`].
#[derive(Clone)]
pub struct AgentMemory {
    ds: Dataset,
}

impl AgentMemory {
    /// Wrap a `main` [`Dataset`] handle for agent-memory operations.
    pub fn new(ds: Dataset) -> Self {
        Self { ds }
    }

    /// Borrow the underlying [`Dataset`].
    pub fn dataset(&self) -> &Dataset {
        &self.ds
    }

    /// Run `recall` directly against this dataset, returning structured JSON.
    pub fn recall(&self, args: &Value, ctl: &Control) -> Result<Value> {
        Operation::Recall.run_value(&self.ds, args, ctl)
    }

    /// Run `link_entities` directly against this dataset.
    pub fn link_entities(&self, args: &Value, ctl: &Control) -> Result<Value> {
        Operation::Link.run_value(&self.ds, args, ctl)
    }

    /// Run `assert_facts` directly against this dataset.
    pub fn assert_facts(&self, args: &Value, ctl: &Control) -> Result<Value> {
        Operation::Assert.run_value(&self.ds, args, ctl)
    }

    /// Run `shape_template` directly against this dataset.
    pub fn shape_template(&self, args: &Value, ctl: &Control) -> Result<Value> {
        Operation::Template.run_value(&self.ds, args, ctl)
    }

    /// Run `entity_timeline` directly against this dataset.
    pub fn entity_timeline(&self, args: &Value, ctl: &Control) -> Result<Value> {
        Operation::Timeline.run_value(&self.ds, args, ctl)
    }

    /// Execute an [`Operation`] from a JSON object string (used by language bindings).
    pub fn run(&self, op: Operation, input: &str, ctl: &Control) -> Result<Value> {
        op.run(&self.ds, input, ctl)
    }
}

/// Agent-memory operation selector for direct embedded and binding execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Recall,
    Link,
    Assert,
    Template,
    Timeline,
}

impl Operation {
    /// Canonical tool name corresponding to this operation.
    pub fn name(self) -> &'static str {
        match self {
            Self::Recall => "recall",
            Self::Link => "link_entities",
            Self::Assert => "assert_facts",
            Self::Template => "shape_template",
            Self::Timeline => "entity_timeline",
        }
    }

    /// Check logical transaction ownership on the caller's thread before a worker can
    /// wait on the caller's writer permit. Live reads need no lock.
    pub fn needs_writer_check(self, input: &str) -> Result<bool> {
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

    fn arguments(input: &str) -> Result<Map<String, Value>> {
        if input.len() > 1 << 20 {
            return Err(Error::invalid("memory arguments exceed 1 MiB"));
        }
        serde_json::from_str(input)
            .map_err(|e| Error::invalid(format!("invalid memory arguments: {e}")))
    }

    /// Run this operation from a JSON object string against `ds` under `ctl`.
    pub fn run(self, ds: &Dataset, input: &str, ctl: &Control) -> Result<Value> {
        ctl.check()?;
        let args = Self::arguments(input)?;
        self.run_map(ds, args, ctl)
    }

    /// Run this operation from a [`serde_json::Value`] object against `ds` under `ctl`.
    pub fn run_value(self, ds: &Dataset, input: &Value, ctl: &Control) -> Result<Value> {
        ctl.check()?;
        let args = input
            .as_object()
            .cloned()
            .ok_or_else(|| Error::invalid("memory arguments must be a JSON object"))?;
        self.run_map(ds, args, ctl)
    }

    fn run_map(self, ds: &Dataset, mut args: Map<String, Value>, ctl: &Control) -> Result<Value> {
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
        if ds.store().branch_name() != crate::branch::MAIN {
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
        #[cfg(not(feature = "shacl"))]
        if matches!(self, Self::Template) {
            return Err(Error::Unsupported(format!(
                "{} is unavailable in this build",
                self.name()
            )));
        }

        let branch = match args.remove("branch") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim().to_string();
                if trimmed == crate::branch::MAIN {
                    None
                } else {
                    Some(trimmed)
                }
            }
            Some(_) => {
                return Err(binding_error(ToolError::bad_argument(
                    "branch must be a branch name",
                )));
            }
        };

        let host = EmbeddedHost::new(ds, branch.as_deref(), ctl).map_err(binding_error)?;
        let out = match self {
            Self::Recall => recall::recall(&host, args),
            Self::Link => link::link_entities(&host, args),
            Self::Assert => assert::assert_facts(&host, args),
            Self::Timeline => timeline::entity_timeline(&host, args),
            #[cfg(feature = "shacl")]
            Self::Template => template::shape_template(&host, args),
            #[cfg(not(feature = "shacl"))]
            Self::Template => unreachable!(),
        }
        .map_err(binding_error)?;

        let out = match (out, branch.as_deref()) {
            (Outcome::Structured(Value::Object(mut m)), Some(b))
                if b != crate::branch::MAIN
                    && m.contains_key("dataset")
                    && !m.contains_key("branch") =>
            {
                m.insert("branch".into(), b.into());
                Outcome::Structured(Value::Object(m))
            }
            (out, _) => out,
        };
        Ok(out.into_json_value())
    }
}

#[cfg(test)]
mod stored_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{Duration, Instant};

    #[test]
    fn embedded_memory_does_not_clamp_caller_deadline_to_60s() {
        let ds = Dataset::memory();
        ds.update(
            r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {
                <urn:e:1> a <urn:Thing> ; rdfs:label "Widget" .
            }"#,
        )
        .unwrap();
        let mut ctl = Control::none();
        ctl.deadline = Some(Instant::now() + Duration::from_secs(300));
        let mem = ds.agent_memory();
        let linked = mem
            .link_entities(
                &json!({
                    "mentions": [{ "text": "Widget" }],
                    "timeoutSeconds": 120.0
                }),
                &ctl,
            )
            .unwrap();
        assert_eq!(linked["mentions"][0]["verdict"], "exact");
        let recalled = mem
            .recall(
                &json!({
                    "seeds": ["urn:e:1"],
                    "timeoutSeconds": 120.0
                }),
                &ctl,
            )
            .unwrap();
        assert_eq!(recalled["entities"][0]["label"], "Widget");
    }

    #[test]
    fn embedded_memory_runs_assert_and_recall_on_branch() {
        let ds = Dataset::memory();
        ds.update(
            r#"PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
            PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {
                <urn:Thing> a rdfs:Class .
                <urn:note> a rdf:Property .
                <urn:e:1> a <urn:Thing> ; rdfs:label "Alpha" .
            }"#,
        )
        .unwrap();
        ds.create_branch("scratch", &Default::default()).unwrap();
        let mem = ds.agent_memory();
        let out = mem
            .assert_facts(
                &json!({
                    "branch": "scratch",
                    "graph": "urn:g:notes",
                    "facts": [{ "s": "urn:e:1", "p": "urn:note", "o": "\"hello\"" }]
                }),
                &Control::none(),
            )
            .unwrap();
        assert_eq!(out["committed"], true);
        assert_eq!(out["branch"], "scratch");

        let recalled = mem
            .recall(
                &json!({
                    "branch": "scratch",
                    "seeds": ["urn:e:1"]
                }),
                &Control::none(),
            )
            .unwrap();
        let facts = recalled["entities"][0]["facts"].as_array().unwrap();
        assert!(facts.iter().any(|f| f["o"] == "\"hello\""));
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn embedded_guard_catalog_and_bound_request() {
        let ds = Dataset::memory();
        let guard = serde_json::from_value(json!({
            "format":2,"language":"shacl","mode":"reject","dataGraph":"union",
            "shapes":{"inline":r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
            <urn:Shape> a sh:NodeShape ; sh:targetClass <urn:Project> ;
            sh:property [ sh:path <urn:owner> ; sh:minCount 1 ; sh:nodeKind sh:IRI ] ."#}
        }))
        .unwrap();
        ds.validation().guard().set_shacl(guard).unwrap();
        let template =
            |args: Value| Operation::Template.run(&ds, &args.to_string(), &Control::none());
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

    #[cfg(feature = "shacl")]
    #[test]
    fn template_examples_skip_optional_blanks_and_vary_temporal_values() {
        let ds = Dataset::memory();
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
        Operation::Assert
            .run(&ds, &out["example"].to_string(), &Control::none())
            .unwrap();
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn template_graph_and_guard_report_the_same_other_components() {
        let ds = Dataset::memory();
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
            property.as_object_mut().unwrap().remove("enforcement");
            property
        };
        let explicit = property(json!({"class":"urn:Event","shapesGraph":"urn:shapes"}));
        assert_eq!(explicit, property(json!({"class":"urn:Event"})));
        let other = explicit["other"].as_array().unwrap();
        assert_eq!(other.len(), 4);
        assert!(other.contains(&json!("urn:custom")));
    }

    #[cfg(feature = "shacl")]
    #[test]
    fn demo21_core_fixture_runs_directly_without_mcp_server() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../testsuite/memory/demo21-core.json"
        ))
        .unwrap();
        let ds = Dataset::memory();
        ds.update(fixture["setup"].as_str().unwrap()).unwrap();
        let mem = ds.agent_memory();
        let linked = mem
            .link_entities(&fixture["link"], &Control::none())
            .unwrap();
        assert_eq!(linked["mentions"][0]["verdict"], "exact");
        assert_eq!(
            linked["mentions"][0]["candidates"][0]["evidence"]["iri"],
            "urn:e4:ledger"
        );
        let templated = mem
            .shape_template(&fixture["template"], &Control::none())
            .unwrap();
        let mut assertion = templated["assertion"].clone();
        assertion["dryRun"] = Value::Bool(false);
        assertion["idempotencyKey"] = fixture["key"].clone();
        let asserted = mem.assert_facts(&assertion, &Control::none()).unwrap();
        assert_eq!(asserted["committed"], true);
        let recalled = mem.recall(&fixture["recall"], &Control::none()).unwrap();
        let facts = recalled["entities"][0]["facts"].as_array().unwrap();
        assert!(facts.iter().any(|f| {
            f["s"] == fixture["expected"]["s"]
                && f["p"] == fixture["expected"]["p"]
                && f["o"] == fixture["expected"]["o"]
        }));
    }

    #[test]
    fn embedded_memory_preserves_review_status_and_branch_proposed_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("memory.json"),
            r#"{"format": 1, "agentGraphs": ["urn:agent/*"]}"#,
        )
        .unwrap();
        ds.update(
            "INSERT DATA {
                GRAPH <urn:reviewed> {
                    <urn:e1> <http://www.w3.org/2000/01/rdf-schema#label> \"Ada\" ;
                             <urn:role> \"engineer\" .
                }
                GRAPH <urn:agent/notes> {
                    <urn:e1> <urn:note> \"draft note\" .
                }
            }",
        )
        .unwrap();

        let mem = ds.agent_memory();
        let all = mem
            .recall(&json!({"seeds": ["urn:e1"]}), &Control::none())
            .unwrap();
        let facts = all["entities"][0]["facts"].as_array().unwrap();
        let status_of = |pred: &str| {
            facts
                .iter()
                .find(|f| f["p"].as_str() == Some(pred))
                .and_then(|f| f["status"].as_str())
                .map(str::to_owned)
        };
        assert_eq!(
            status_of("<urn:role>").as_deref(),
            Some("reviewed"),
            "{all:#}"
        );
        assert_eq!(
            status_of("<urn:note>").as_deref(),
            Some("unreviewed"),
            "{all:#}"
        );

        let reviewed_only = mem
            .recall(
                &json!({"seeds": ["urn:e1"], "statuses": ["reviewed"]}),
                &Control::none(),
            )
            .unwrap();
        let reviewed_facts = reviewed_only["entities"][0]["facts"].as_array().unwrap();
        assert!(
            reviewed_facts.iter().any(|f| f["p"] == "<urn:role>"),
            "{reviewed_only:#}"
        );
        assert!(
            !reviewed_facts.iter().any(|f| f["p"] == "<urn:note>"),
            "{reviewed_only:#}"
        );

        // Facts added on a branch that are absent from main report status = "proposed".
        ds.create_branch("scratch", &Default::default()).unwrap();
        let br = ds.branch("scratch").unwrap();
        br.update("INSERT DATA { GRAPH <urn:reviewed> { <urn:e1> <urn:proposal> \"pending\" } }")
            .unwrap();
        let on_branch = mem
            .recall(
                &json!({"seeds": ["urn:e1"], "branch": "scratch"}),
                &Control::none(),
            )
            .unwrap();
        let branch_facts = on_branch["entities"][0]["facts"].as_array().unwrap();
        let proposed = branch_facts
            .iter()
            .find(|f| f["p"] == "<urn:proposal>")
            .unwrap_or_else(|| panic!("missing branch proposal fact: {on_branch:#}"));
        assert_eq!(
            proposed["status"].as_str(),
            Some("proposed"),
            "{on_branch:#}"
        );
    }

    #[test]
    fn embedded_memory_loads_large_memory_settings_over_1_mib() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        // Valid memory.json larger than 1 MiB must still load without disabling status filtering.
        let padding = " ".repeat((1 << 20) + 4096);
        let settings = format!(r#"{{"format": 1, "agentGraphs": ["urn:agent/*"]}}{padding}"#);
        assert!(settings.len() > (1 << 20));
        std::fs::write(dir.path().join("memory.json"), settings).unwrap();
        ds.update(
            "INSERT DATA {
                GRAPH <urn:reviewed> {
                    <urn:e1> <http://www.w3.org/2000/01/rdf-schema#label> \"Ada\" ;
                             <urn:role> \"engineer\" .
                }
                GRAPH <urn:agent/notes> {
                    <urn:e1> <urn:note> \"draft note\" .
                }
            }",
        )
        .unwrap();

        let mem = ds.agent_memory();
        let reviewed_only = mem
            .recall(
                &json!({"seeds": ["urn:e1"], "statuses": ["reviewed"]}),
                &Control::none(),
            )
            .unwrap();
        let facts = reviewed_only["entities"][0]["facts"].as_array().unwrap();
        assert!(
            facts
                .iter()
                .any(|f| f["p"] == "<urn:role>" && f["status"] == "reviewed"),
            "{reviewed_only:#}"
        );
        assert!(
            !facts.iter().any(|f| f["p"] == "<urn:note>"),
            "unreviewed agent-graph fact must be filtered out even when memory.json > 1 MiB: {reviewed_only:#}"
        );
    }
}
