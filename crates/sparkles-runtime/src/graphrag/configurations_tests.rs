use super::*;
use crate::settings::{Declared, GRAPHRAG, resolve};

fn entry(principal: &str, graph: &str) -> Value {
    json!({
        "principal": principal,
        "projection": { "graphs": ["urn:g"] },
        "reportsGraph": format!("urn:x-sparkles:graphrag:{graph}"),
    })
}

fn two() -> Value {
    json!({
        "defaultConfiguration": "shared",
        "budget": { "tokensPerDay": 1000 },
        "configurations": {
            "shared": entry("suppliers", "shared"),
            "internal": entry("staff", "internal"),
        }
    })
}

fn parse(v: Value) -> Result<Document, String> {
    let d: Document = serde_json::from_value(v).map_err(|e| e.to_string())?;
    d.check().map(|_| d)
}

#[test]
fn the_single_form_is_one_configuration_named_default() {
    let v = json!({ "enabled": true, "principal": "p", "projection": { "graphs": ["urn:g"] } });
    let d = parse(v.clone()).unwrap();
    assert!(!d.is_named());
    let s = d.select(None).unwrap();
    assert_eq!(s.identity.name, "default");
    assert_eq!(s.identity.id, default_id());
    assert!(!s.identity.is_named());
    assert_eq!(d.select(Some("default")).unwrap(), s);
    assert!(d.select(Some("other")).is_none());
    // it serializes exactly as the settings did before configurations were named
    let s: GraphragSettings = serde_json::from_value(v).unwrap();
    assert_eq!(
        serde_json::to_value(&d).unwrap(),
        serde_json::to_value(&s).unwrap()
    );
}

/// The owners of the snapshot can be read here, so only the outcome of the one failed
/// read can mark the configuration.
#[test]
fn one_failed_read_of_the_owners_decides_the_conflict_and_its_cause() {
    let store = sparkles::store::Store::in_memory(Default::default());
    let graph = GraphragSettings::default().reports_graph;
    sparkles::sparql::update::update(
        &store,
        &format!(
            "INSERT DATA {{ GRAPH <{graph}> {{ <urn:r> <{}> \"unreviewed\" }} }}",
            gr("status")
        ),
        &Default::default(),
    )
    .unwrap();
    let snap = store.snapshot();
    let doc = |enabled: bool| {
        parse(json!({
            "enabled": enabled,
            "principal": "p",
            "projection": { "graphs": ["urn:g"] },
        }))
        .unwrap()
    };
    let fail = |_: &Snapshot| Err(sparkles::Error::invalid("a transient failure"));

    let s = doc(true).with_conflicts(&snap).select(None).unwrap();
    assert!(s.enabled && !s.identity.reports_unreadable);
    assert_eq!(s.identity.graph_conflict, None);

    let s = doc(true)
        .with_conflicts_from(&snap, fail)
        .select(None)
        .unwrap();
    assert!(!s.enabled);
    assert!(s.identity.reports_unreadable);
    let why = s.identity.graph_conflict.unwrap();
    assert!(why.contains("a transient failure"), "{why}");

    // a configuration that is off stays off for its own reason
    let s = doc(false)
        .with_conflicts_from(&snap, fail)
        .select(None)
        .unwrap();
    assert!(!s.enabled && !s.identity.reports_unreadable);
}

#[test]
fn the_default_is_explicit_and_never_replaced() {
    let d = parse(two()).unwrap();
    assert_eq!(d.select(None).unwrap().principal, "suppliers");
    assert_eq!(d.select(Some("internal")).unwrap().principal, "staff");
    assert!(d.select(Some("absent")).is_none());
    for default in [Value::Null, json!("absent"), json!(3)] {
        let mut v = two();
        v["defaultConfiguration"] = default;
        assert!(parse(v).is_err());
    }
    let mut v = two();
    v["configurations"]["shared"]["enabled"] = false.into();
    assert!(parse(v).unwrap_err().contains("not enabled"));
    assert!(parse(json!({ "defaultConfiguration": "shared" })).is_err());
}

#[test]
fn a_rename_keeps_the_identity_and_an_edit_changes_the_revision() {
    let d = parse(two()).unwrap();
    let old = d.select(Some("internal")).unwrap();
    let mut v = serde_json::to_value(&d).unwrap();
    let e = v["configurations"]
        .as_object_mut()
        .unwrap()
        .remove("internal")
        .unwrap();
    v["configurations"]["staff"] = e;
    let renamed = parse(v.clone()).unwrap();
    let new = renamed.by_id(old.identity.id).unwrap();
    assert_eq!(new.identity.name, "staff");
    assert_eq!(new.identity.revision, old.identity.revision);
    assert_eq!(new, old, "a run started before the rename goes on");
    v["configurations"]["staff"]["language"] = "de".into();
    let edited = parse(v).unwrap().by_id(old.identity.id).unwrap();
    assert_ne!(edited.identity.revision, old.identity.revision);
    assert_ne!(edited, old);
}

#[test]
fn an_empty_named_form_is_refused() {
    for v in [
        json!({ "configurations": {} }),
        json!({ "configurations": {}, "enabled": true, "principal": "p" }),
        json!({ "defaultConfiguration": {} }),
    ] {
        assert!(is_named_form(&v), "{v}");
        assert!(parse(v).is_err());
    }
    assert!(!is_named_form(&json!({ "configurations": null })));
    let layer = json!({ "configurations": {} });
    let r = resolve(
        &GRAPHRAG,
        &Declared::default(),
        "org",
        layer,
        Providers::Unchecked,
    );
    assert!(r.status.is_err());
}

#[test]
fn aliased_outputs_and_identities_are_refused() {
    let mut v = two();
    v["configurations"]["internal"]["reportsGraph"] = "urn:x-sparkles:graphrag:shared".into();
    assert!(parse(v).unwrap_err().starts_with(REPORT_GRAPH_CONFLICT));
    let mut v = two();
    v["configurations"]["internal"]["id"] = json!(derived_id("shared"));
    assert!(parse(v).unwrap_err().contains("same id"));
    let mut v = two();
    v["configurations"]["internal"]["refresh"] = json!({ "mode": "auto" });
    assert!(parse(v).unwrap_err().contains("default configuration only"));
    let mut v = two();
    v["configurations"]["a b"] = entry("p", "ab");
    assert!(parse(v).unwrap_err().contains("not a name"));
}

#[test]
fn single_form_members_do_not_mix_with_configurations() {
    let mut v = two();
    v["principal"] = "reports".into();
    assert!(parse(v).unwrap_err().contains("principal"));
    let mut v = two();
    v["surprise"] = 1.into();
    assert!(parse(v).is_err());
    // the built-in defaults below a runtime layer do
    let r = resolve(
        &GRAPHRAG,
        &Declared::default(),
        "org",
        two(),
        Providers::Unchecked,
    );
    r.status.clone().unwrap();
    assert!(r.effective.get("principal").is_none());
    assert_eq!(
        r.effective["configurations"]["shared"]["id"],
        json!(derived_id("shared"))
    );
}

#[test]
fn a_single_form_lock_refuses_the_named_form() {
    let declared = Declared::parse(
            &json!({ "defaults": { "graphrag": { "enabled": false }, "locked": ["graphrag.enabled"] } })
                .to_string(),
            Providers::Unchecked,
        )
        .unwrap();
    let r = resolve(&GRAPHRAG, &declared, "org", two(), Providers::Unchecked);
    assert!(r.status.unwrap_err().contains("enabled"));
    assert_eq!(r.effective["enabled"], false);
    assert!(r.effective.get("configurations").is_none());
    // a lock of the dataset's cap binds both forms
    let declared = Declared::parse(
        &json!({ "defaults": { "graphrag": { "budget": { "tokensPerDay": 7 } },
                                   "locked": ["graphrag.budget.tokensPerDay"] } })
        .to_string(),
        Providers::Unchecked,
    )
    .unwrap();
    let r = resolve(&GRAPHRAG, &declared, "org", two(), Providers::Unchecked);
    r.status.clone().unwrap();
    let s = r.typed::<Document>("org").select(None).unwrap();
    assert_eq!(s.identity.dataset_tokens_per_day, Some(7));
}

#[test]
fn the_dataset_budget_bounds_every_configuration() {
    let mut v = two();
    v["budget"] = json!({ "tokensPerDay": 9, "tokensPerBuild": 5, "providerCounting": false,
                              "byteBound": { "openai": { "perRequest": 4096 } } });
    v["configurations"]["internal"]["budget"] = json!({ "tokensPerDay": 8, "tokensPerBuild": 3 });
    let d = parse(v).unwrap();
    let shared = d.select(None).unwrap();
    assert_eq!(shared.budget.tokens_per_build, 5);
    assert_eq!(shared.identity.dataset_tokens_per_day, Some(9));
    assert!(!shared.budget.provider_counting);
    assert_eq!(shared.budget.byte_bound_of("openai").per_request, 4096);
    let internal = d.select(Some("internal")).unwrap();
    assert_eq!(internal.budget.tokens_per_build, 3);
    assert_eq!(internal.budget.tokens_per_day, 8);
}

#[test]
fn migration_keeps_the_identity_and_the_cap() {
    let d = parse(json!({
        "enabled": true, "principal": "p", "projection": { "graphs": ["urn:g"] },
        "budget": { "tokensPerDay": 77 }
    }))
    .unwrap();
    let old = d.select(None).unwrap();
    let m = d.migrated().unwrap();
    m.check().unwrap();
    assert!(m.migrated().is_none());
    let new = m.select(None).unwrap();
    assert_eq!(new.identity.id, old.identity.id);
    assert_eq!(new.identity.name, "default");
    assert_eq!(new.identity.revision, old.identity.revision);
    assert_eq!(new.identity.dataset_tokens_per_day, Some(77));
    assert_eq!(new.reports_graph, old.reports_graph);
    let back: Document = serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
    assert_eq!(back, m);
}
