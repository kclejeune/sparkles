//! Exercise the shared root, include and edit-candidate loader through deployment decoding.
use super::{
    Documents, Inline,
    deployment::{self, Input},
};
use crate::{resources::Resources, settings::server::preview_with};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

fn fragment(name: &str) -> Value {
    json!({
        "version": 1,
        "instances": {name: {"kind":"embedded","environment":"local","dataDir":"db"}},
        "models": {"providers": {name: {"kind":"ollama","endpoint":"http://127.0.0.1:11434"}}},
        "sources": {"registries": {name: {"kind":"obo-foundry","endpoint":"https://example.org/registry"}}},
        "connections": {"connections": {name: {"kind":"s3","bucket":name}}},
        "settings": {
            "datasets": {name: {"locked":["assistant.send"]}},
            "defaults": {"prefixes": {name: format!("https://example.org/{name}/")}}
        }
    })
}

fn inline(input: Option<Input>) -> Value {
    let Some(Input::Inline(value)) = input else {
        panic!("expected inline declaration")
    };
    Value::Object(value)
}

#[test]
fn repeated_roots_and_nested_includes_compose_before_validation() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("root.jsonc");
    let middle = dir.path().join("team/middle.yml");
    let child = dir.path().join("team/nested/child.json");
    let second = dir.path().join("local/second.json");
    fs::create_dir_all(child.parent().unwrap())?;
    fs::create_dir(second.parent().unwrap())?;
    let mut first = fragment("first");
    first["include"] = json!(["team/middle.yml"]);
    first["defaultInstance"] = json!("third");
    first["pinned"] = json!(["models"]);
    first["settings"]["server"] = json!({"locked":["models.providers.third"]});
    fs::write(&root, first.to_string())?;
    fs::write(&middle, "version: 1\ninclude: [nested/child.json]\n")?;
    fs::write(&child, fragment("second").to_string())?;
    fs::write(&second, fragment("third").to_string())?;

    let mut docs = Documents::read(&[root.clone(), second.clone()])?;
    assert_eq!(
        docs.files,
        [&root, &middle, &child, &second].map(PathBuf::clone)
    );
    let (deployment, _) = deployment::decode(&mut docs, false)?;
    assert!(deployment.pinned.contains("models"));
    assert_eq!(deployment.default_instance.as_deref(), Some("third"));
    let settings = inline(deployment.settings);
    assert_eq!(settings["server"], first["settings"]["server"]);
    let sources = Resources::configured(inline(deployment.sources))?;
    let connections = inline(deployment.connections);
    let declared = Inline {
        settings: Some(settings.clone()),
        connections: Some(connections.clone()),
        models: Some(inline(deployment.models)),
        ..Default::default()
    };
    let models = preview_with(
        dir.path(),
        None,
        &Default::default(),
        Default::default(),
        &declared,
        true,
    )?
    .unwrap();
    for (name, owner) in [("first", root), ("second", child), ("third", second)] {
        for map in [
            "instances",
            "models.providers",
            "sources.registries",
            "connections.connections",
            "settings.datasets",
            "settings.defaults.prefixes",
        ] {
            assert_eq!(docs.origins[&format!("{map}.{name}")], owner);
        }
        assert_eq!(
            deployment.instances[name].catalog(name, super::layout::Layout::Native)?,
            owner.parent().unwrap().join("db")
        );
        assert!(models.provider(name).is_some());
        assert!(sources.registries.contains_key(name));
        assert_eq!(connections["connections"][name]["bucket"], name);
        assert_eq!(
            settings["datasets"][name]["locked"],
            json!(["assistant.send"])
        );
        assert_eq!(
            settings["defaults"]["prefixes"][name],
            format!("https://example.org/{name}/")
        );
    }
    Ok(())
}

#[test]
fn dashboard_directories_load_from_an_include_and_belong_to_one_file() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join("root.jsonc");
    let child = dir.path().join("team/dashboards.yaml");
    let second = dir.path().join("second.json");
    fs::create_dir(child.parent().unwrap())?;
    fs::write(
        &root,
        r#"{"version":1,"include":["team/dashboards.yaml"],"server":{"port":3031}}"#,
    )?;
    fs::write(
        &child,
        "version: 1\ndashboards:\n  provisioning:\n    dirs: [/etc/sparkles/dashboards, boards]\n",
    )?;
    let mut docs = Documents::read(std::slice::from_ref(&root))?;
    assert_eq!(docs.origins["dashboards"], child);
    let (deployment, _) = deployment::decode(&mut docs, false)?;
    assert_eq!(deployment.server.port, Some(3031));
    assert_eq!(
        deployment.dashboards.unwrap().provisioning.dirs,
        [
            PathBuf::from("/etc/sparkles/dashboards"),
            // Relative to the included file, neither the root nor the working directory.
            dir.path().join("team/boards"),
        ]
    );

    // The list has one owner, as every section that is not a named map.
    fs::write(
        &second,
        r#"{"version":1,"dashboards":{"provisioning":{"dirs":["more"]}}}"#,
    )?;
    let error = Documents::read(&[root, second]).err().unwrap().to_string();
    for part in ["conflicting dashboards", "dashboards.yaml", "second.json"] {
        assert!(error.contains(part), "{error}");
    }
    Ok(())
}

#[test]
fn conflicts_identify_the_entry_and_both_actual_owners() {
    for (field, entry) in [
        ("instances", json!({"instances":{"shared":{}}})),
        (
            "models.providers",
            json!({"models":{"providers":{"shared":{}}}}),
        ),
        (
            "sources.registries",
            json!({"sources":{"registries":{"shared":{}}}}),
        ),
        (
            "connections.connections",
            json!({"connections":{"connections":{"shared":{}}}}),
        ),
        (
            "settings.datasets",
            json!({"settings":{"datasets":{"shared":{}}}}),
        ),
        (
            "settings.defaults.prefixes",
            json!({"settings":{"defaults":{"prefixes":{"shared":"urn:x"}}}}),
        ),
    ] {
        for include in [false, true] {
            let mut paths = vec![PathBuf::from("root.json")];
            let mut root = fragment("other");
            root["include"] = if include {
                json!(["a/one.json", "b/two.json"])
            } else {
                paths.push("b/two.json".into());
                json!(["a/one.json"])
            };
            let err = Documents::read_using(&paths, |path| {
                if path.ends_with("root.json") {
                    return Ok(root.clone());
                }
                let mut doc = entry.clone();
                doc["version"] = json!(1);
                Ok(doc)
            })
            .err()
            .unwrap()
            .to_string();
            for expected in [
                format!("{field}.shared"),
                "a/one.json".into(),
                "b/two.json".into(),
            ] {
                assert!(err.contains(&expected), "{err} lacks {expected}");
            }
        }
    }
}

#[test]
fn only_named_maps_compose_and_each_entry_is_indivisible() {
    for (a, b) in [
        (
            json!({"server":{"port":1}}),
            json!({"server":{"host":"host"}}),
        ),
        (json!({"pinned":["models"]}), json!({"pinned":["settings"]})),
        (json!({"datasets":[]}), json!({"datasets":[]})),
        (
            json!({"settings":{"server":{"locked":[]}}}),
            json!({"settings":{"server":{"locked":["models.providers"]}}}),
        ),
        (
            json!({"settings":{"defaults":{"locked":[]}}}),
            json!({"settings":{"defaults":{"locked":[]}}}),
        ),
        (
            json!({"models":"m.json"}),
            json!({"models":{"providers":{}}}),
        ),
        (
            json!({"models":{"roles":{"draft":[]}}}),
            json!({"models":{"roles":{"repair":[]}}}),
        ),
        (
            json!({"models":{"providers":{"x":{"kind":"ollama"}}}}),
            json!({"models":{"providers":{"x":{"endpoint":"secret"}}}}),
        ),
        (
            json!({"sources":{"resources":[]}}),
            json!({"sources":{"resources":[]}}),
        ),
        (
            json!({"connections":{"format":1}}),
            json!({"connections":{"format":1}}),
        ),
        (
            json!({"settings":{"defaults":null}}),
            json!({"settings":{"defaults":{"prefixes":{}}}}),
        ),
    ] {
        for (first, second) in [(&a, &b), (&b, &a)] {
            let err = Documents::read_using(&["one.json".into(), "two.json".into()], |path| {
                let mut doc = if path.ends_with("one.json") {
                    first
                } else {
                    second
                }
                .clone();
                doc["version"] = json!(1);
                Ok(doc)
            })
            .err()
            .unwrap()
            .to_string();
            assert!(
                err.contains("one.json") && err.contains("two.json") && !err.contains("secret"),
                "{err}"
            );
        }
    }
}

#[test]
fn dotted_names_are_literal_and_cannot_be_forged_by_schema_fields() {
    let docs = Documents::read_using(&["one.json".into(), "two.json".into()], |path| {
        let name = if path.ends_with("one.json") {
            "a"
        } else {
            "a.b"
        };
        Ok(json!({"version":1,"connections":{"connections":{name:{"kind":"s3","bucket":"demo"}}}}))
    })
    .unwrap();
    assert_eq!(
        docs.origins["connections.connections.a.b"],
        PathBuf::from("two.json")
    );
    for bad in [
        json!({"version":1,"instances.desk":{}}),
        json!({"version":1,"settings":{"defaults.prefixes":{"other":"urn:o"}}}),
        json!({"version":1,"models":{"providers.a.b":{}}}),
        json!({"version":1,"sources":{"registries":[]}}),
    ] {
        assert!(Documents::read_using(&["root.json".into()], |_| Ok(bad.clone())).is_err());
    }
}

#[test]
fn legacy_and_current_pins_still_conflict_across_fragments() {
    let mut docs = Documents::read_using(&["one.json".into(), "two.json".into()], |path| {
        let mut doc = if path.ends_with("one.json") {
            fragment("one")
        } else {
            fragment("two")
        };
        let key = if path.ends_with("one.json") {
            "locked"
        } else {
            "pinned"
        };
        doc[key] = json!(["models"]);
        Ok(doc)
    })
    .unwrap();
    let error = deployment::decode(&mut docs, false)
        .err()
        .unwrap()
        .to_string();
    for part in ["locked", "pinned", "one.json", "two.json"] {
        assert!(error.contains(part), "{error}");
    }
}
