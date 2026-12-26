use super::*;
use crate::io::{RdfFormat, Source};
use crate::sparql::{QueryOptions, query};
use crate::store::{Store, StoreOptions};
use serde_json::json;

fn def(q: &str, params: Value) -> Definition {
    serde_json::from_value(json!({ "query": q, "parameters": params })).unwrap()
}

fn prefixes() -> BTreeMap<String, String> {
    BTreeMap::from([("ex".to_string(), "http://ex.org/".to_string())])
}

fn given(v: Value) -> BTreeMap<String, Value> {
    serde_json::from_value(v).unwrap()
}

const PEOPLE: &str = "SELECT ?name WHERE { ?p <http://ex.org/name> ?name ; <http://ex.org/age> ?age FILTER(?age >= ?min) } ORDER BY ?name";

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        b"@prefix ex: <http://ex.org/> .
ex:a ex:name \"Ann\" ; ex:age 30 .
ex:b ex:name \"Bob\" ; ex:age 17 .
ex:c ex:name \"Cy\" ; ex:age 45 ; ex:knows ex:a ."
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

fn names(s: &Store, d: &Definition, g: Value) -> Vec<String> {
    let bindings = d.bind(&given(g), &prefixes()).unwrap();
    let opts = QueryOptions {
        initial_bindings: bindings.initial,
        list_bindings: bindings.lists,
        ..Default::default()
    };
    let r = query(s.snapshot(), &d.query, &opts).unwrap();
    r.test_application_rows()
        .into_iter()
        .map(|row| match &row[0] {
            Some(Term::Literal(l)) => l.value().to_string(),
            t => format!("{t:?}"),
        })
        .collect()
}

#[test]
fn parameters_bind_as_terms() {
    let d = def(
        PEOPLE,
        json!({ "min": { "type": "integer", "default": 18 } }),
    );
    assert_eq!(d.check().unwrap(), Kind::Select);
    let s = store();
    assert_eq!(names(&s, &d, json!({})), ["Ann", "Cy"]);
    assert_eq!(names(&s, &d, json!({ "min": "40" })), ["Cy"]);
    assert_eq!(names(&s, &d, json!({ "min": 0 })), ["Ann", "Bob", "Cy"]);
}

#[test]
fn values_cannot_inject_text() {
    let d = def(
        "SELECT ?p WHERE { ?p <http://ex.org/name> ?name }",
        json!({ "name": { "type": "string" } }),
    );
    let s = store();
    assert!(names(&s, &d, json!({ "name": "Ann\" } UNION { ?p ?q ?r } #" })).is_empty());
    assert_eq!(
        d.bind(&given(json!({ "name": "x\" }" })), &prefixes())
            .unwrap()
            .initial[0]
            .1,
        Term::Literal(Literal::new_simple_literal("x\" }"))
    );
    let t = def(
        "SELECT ?p WHERE { ?p <http://ex.org/knows> ?who }",
        json!({ "who": { "type": "term" } }),
    );
    for bad in [
        "ex:a } UNION { ?p ?q ?r",
        "ex:a ex:b",
        "?x",
        "_:b0",
        "",
        "{ }",
    ] {
        assert!(
            t.bind(&given(json!({ "who": bad })), &prefixes()).is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        t.bind(&given(json!({ "who": "ex:a" })), &prefixes())
            .unwrap()
            .initial[0]
            .1,
        Term::NamedNode(NamedNode::new_unchecked("http://ex.org/a"))
    );
    let i = def(
        "SELECT ?n WHERE { ?who <http://ex.org/name> ?n }",
        json!({ "who": { "type": "iri" } }),
    );
    for bad in ["not an iri", "<http://ex.org/a> } #", "\"x\""] {
        assert!(
            i.bind(&given(json!({ "who": bad })), &prefixes()).is_err(),
            "{bad}"
        );
    }
    assert_eq!(
        names(&s, &i, json!({ "who": "<http://ex.org/b>" })),
        ["Bob"]
    );
}

#[test]
fn types_are_checked() {
    let d = def(
        "SELECT * WHERE { ?s ?p ?o FILTER(?o = ?v || ?o = ?d || ?o = ?b || ?o = ?l || ?o = ?t) }",
        json!({
            "v": { "type": "integer", "required": false },
            "d": { "type": "date", "required": false },
            "b": { "type": "boolean", "required": false },
            "l": { "type": "literal", "datatype": "http://www.w3.org/2001/XMLSchema#gYear", "required": false },
            "t": { "type": "string", "language": "en", "required": false },
        }),
    );
    d.check().unwrap();
    let p = prefixes();
    assert!(d.bind(&given(json!({ "v": "1.5" })), &p).is_err());
    assert!(d.bind(&given(json!({ "v": "x" })), &p).is_err());
    assert!(d.bind(&given(json!({ "d": "2020-13-01" })), &p).is_err());
    assert!(d.bind(&given(json!({ "b": "yes" })), &p).is_err());
    assert!(d.bind(&given(json!({ "l": "20x" })), &p).is_err());
    let b = d
        .bind(
            &given(json!({ "v": 7, "b": true, "l": "2020", "t": "hi" })),
            &p,
        )
        .unwrap();
    assert_eq!(b.initial.len(), 4);
    assert!(
        b.initial
            .iter()
            .any(|(n, t)| n == "t" && t.to_string() == "\"hi\"@en")
    );
    assert!(d.bind(&given(json!({ "zzz": 1 })), &p).is_err());
    let r = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    let e = r.bind(&given(json!({})), &p).unwrap_err().to_string();
    assert!(e.contains("missing parameter 'min'"), "{e}");
}

#[test]
fn allowed_values() {
    let d = def(
        PEOPLE,
        json!({ "min": { "type": "integer", "enum": [18, 21], "default": 18 } }),
    );
    d.check().unwrap();
    assert!(d.bind(&given(json!({ "min": 21 })), &prefixes()).is_ok());
    assert!(d.bind(&given(json!({ "min": "21" })), &prefixes()).is_ok());
    assert!(d.bind(&given(json!({ "min": 30 })), &prefixes()).is_err());
}

#[test]
fn definitions_are_checked() {
    let bad = [
        (
            def("INSERT DATA { <a:a> <a:b> <a:c> }", json!({})),
            "queries",
        ),
        (def("SELECT ?x {", json!({})), "syntax"),
        (
            def(PEOPLE, json!({ "nope": { "type": "string" } })),
            "no variable ?nope",
        ),
        (
            def(
                "SELECT ?x WHERE { BIND(1 AS ?x) }",
                json!({ "x": { "type": "integer" } }),
            ),
            "assigns",
        ),
        (
            def(
                "SELECT ?x WHERE { VALUES ?x { 1 } }",
                json!({ "x": { "type": "integer" } }),
            ),
            "assigns",
        ),
        (
            def(
                "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }",
                json!({ "n": { "type": "integer" } }),
            ),
            "assigns",
        ),
        (
            def(
                "SELECT ?timeout WHERE { ?s ?p ?timeout }",
                json!({ "timeout": { "type": "integer" } }),
            ),
            "reserved",
        ),
        (
            def(
                PEOPLE,
                json!({ "min": { "type": "integer", "default": "old" } }),
            ),
            "default",
        ),
        (
            def(
                PEOPLE,
                json!({ "min": { "type": "integer", "language": "en" } }),
            ),
            "language",
        ),
    ];
    for (d, want) in bad {
        let e = d.check().unwrap_err().to_string();
        assert!(e.contains(want), "{want}: {e}");
    }
    let d = def(
        "SELECT ?minimum WHERE { ?s ?p ?minimum }",
        json!({ "min": { "type": "integer" } }),
    );
    assert!(d.check().is_err());
    let mut d = def(PEOPLE, json!({}));
    d.results = Some("turtle".into());
    assert!(d.check().is_err());
    d.results = Some("csv".into());
    assert!(d.check().is_ok());
}

#[test]
fn versions_and_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let c = Catalog::open(Some(dir.path())).unwrap();
    assert!(c.list().is_empty());
    let d1 = def(
        PEOPLE,
        json!({ "min": { "type": "integer", "default": 18 } }),
    );
    let s1 = c
        .put(
            "adults",
            d1.clone(),
            Change {
                author: Some("ann".into()),
                message: Some("first".into()),
                dataset_commit: Some(4),
                if_version: Some(0),
            },
            Viewer {
                name: Some("ann"),
                admin: true,
                owner: None,
                trusted: false,
            },
        )
        .unwrap();
    assert!(s1.changed && s1.created);
    assert_eq!(s1.stored.version.version, 1);
    assert_eq!(s1.stored.version.parent, None);
    let again = c
        .put("adults", d1.clone(), Change::default(), Viewer::TRUSTED)
        .unwrap();
    assert!(!again.changed);
    assert_eq!(again.stored.version.version, 1);
    let mut d2 = d1.clone();
    d2.description = Some("People of age".into());
    let e = c
        .put(
            "adults",
            d2.clone(),
            Change {
                if_version: Some(0),
                ..Default::default()
            },
            Viewer::TRUSTED,
        )
        .unwrap_err();
    assert!(matches!(e, Error::PreconditionFailed(_)), "{e}");
    let s2 = c
        .put("adults", d2.clone(), Change::default(), Viewer::TRUSTED)
        .unwrap();
    assert_eq!(s2.stored.version.version, 2);
    assert_eq!(s2.stored.version.parent, Some(1));
    assert_ne!(s2.stored.version.digest, s1.stored.version.digest);
    assert!(
        c.put("bad name", d1.clone(), Change::default(), Viewer::TRUSTED)
            .is_err()
    );
    let c2 = Catalog::open(Some(dir.path())).unwrap();
    assert_eq!(c2.get("adults", None).unwrap().definition, d2);
    assert_eq!(c2.get("adults", Some(1)).unwrap().definition, d1);
    let v: Vec<u64> = c2
        .versions("adults")
        .unwrap()
        .iter()
        .map(|v| v.version)
        .collect();
    assert_eq!(v, [2, 1]);
    assert_eq!(
        c2.get("adults", Some(1)).unwrap().version.author.as_deref(),
        Some("ann")
    );
    assert!(c2.delete("adults", Some(1), Viewer::TRUSTED).is_err());
    assert!(c2.delete("adults", None, Viewer::TRUSTED).unwrap());
    assert!(!c2.delete("adults", None, Viewer::TRUSTED).unwrap());
    assert!(!dir.path().join(FILE).exists());
}

#[test]
fn old_versions_are_dropped() {
    let c = Catalog::open(None).unwrap();
    for i in 0..(MAX_VERSIONS + 5) {
        let mut d = def(
            PEOPLE,
            json!({ "min": { "type": "integer", "default": 18 } }),
        );
        d.description = Some(format!("v{i}"));
        c.put("q", d, Change::default(), Viewer::TRUSTED).unwrap();
    }
    let v = c.versions("q").unwrap();
    assert_eq!(v.len(), MAX_VERSIONS);
    assert_eq!(v[0].version, MAX_VERSIONS as u64 + 5);
    assert!(c.get("q", Some(1)).is_none());
}

#[test]
fn stored_updates_are_checked() {
    let u: Definition = serde_json::from_value(json!({
        "kind": "update",
        "query": "DELETE { ?s <http://ex.org/status> ?o } INSERT { ?s <http://ex.org/status> \"done\" } WHERE { ?s <http://ex.org/status> ?o FILTER(?s = ?item) }",
        "parameters": { "item": { "type": "iri" } }
    }))
    .unwrap();
    assert_eq!(u.check().unwrap(), Kind::Update);

    let bad_query_as_update: Definition = serde_json::from_value(json!({
        "kind": "update",
        "query": "SELECT * WHERE { ?s ?p ?o }",
    }))
    .unwrap();
    let e = bad_query_as_update.check().unwrap_err().to_string();
    assert!(e.contains("updates"), "{e}");

    let query_as_update: Definition = serde_json::from_value(json!({
        "kind": "query",
        "query": "INSERT DATA { <a:a> <a:b> <a:c> }",
    }))
    .unwrap();
    let e = query_as_update.check().unwrap_err().to_string();
    assert!(e.contains("queries"), "{e}");

    let data_only_with_params: Definition = serde_json::from_value(json!({
        "kind": "update",
        "query": "INSERT DATA { <a:a> <a:b> <a:c> }",
        "parameters": { "x": { "type": "iri" } }
    }))
    .unwrap();
    let e = data_only_with_params.check().unwrap_err().to_string();
    assert!(e.contains("WHERE"), "{e}");

    let update_no_results: Definition = serde_json::from_value(json!({
        "kind": "update",
        "query": "INSERT DATA { <a:a> <a:b> <a:c> }",
        "results": "json"
    }))
    .unwrap();
    let e = update_no_results.check().unwrap_err().to_string();
    assert!(e.contains("result format"), "{e}");
}

#[test]
fn list_parameters() {
    let d = def(
        "SELECT ?name WHERE { ?p <http://ex.org/name> ?name ; <http://ex.org/age> ?age FILTER(?p = ?who) } ORDER BY ?name",
        json!({ "who": { "type": "iri", "list": true } }),
    );
    assert_eq!(d.check().unwrap(), Kind::Select);
    let s = store();
    let b = d
        .bind(
            &given(json!({ "who": ["<http://ex.org/a>", "<http://ex.org/c>"] })),
            &prefixes(),
        )
        .unwrap();
    assert!(b.initial.is_empty());
    assert_eq!(b.lists.len(), 1);
    assert_eq!(b.lists[0].0, "who");
    assert_eq!(b.lists[0].1.len(), 2);

    let opts = QueryOptions {
        list_bindings: b.lists,
        ..Default::default()
    };
    let r = query(s.snapshot(), &d.query, &opts).unwrap();
    let names: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| match &row[0] {
            Some(Term::Literal(l)) => l.value().to_string(),
            t => format!("{t:?}"),
        })
        .collect();
    assert_eq!(names, ["Ann", "Cy"]);

    let too_many = d.bind(
        &given(
            json!({ "who": (0..1001).map(|i| format!("<http://ex.org/{i}>")).collect::<Vec<_>>() }),
        ),
        &prefixes(),
    );
    assert!(too_many.is_err());

    let non_list_array = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    let e = non_list_array
        .bind(&given(json!({ "min": [1, 2] })), &prefixes())
        .unwrap_err()
        .to_string();
    assert!(e.contains("list"), "{e}");
}

#[test]
fn private_queries() {
    let c = Catalog::open(None).unwrap();
    let alice = Viewer::user("alice");
    let bob = Viewer::user("bob");
    let admin = Viewer {
        name: Some("root"),
        admin: true,
        owner: None,
        trusted: false,
    };
    let mut priv_def = def(
        PEOPLE,
        json!({ "min": { "type": "integer", "default": 18 } }),
    );
    priv_def.visibility = Visibility::Private;
    // the catalog sets the owner, whatever the definition says
    priv_def.owner = Some("mallory".into());
    let saved = c
        .put("my-query", priv_def.clone(), Change::default(), alice)
        .unwrap();
    assert_eq!(saved.stored.definition.owner.as_deref(), Some("alice"));
    assert_eq!(c.list_visible(alice).len(), 1);
    assert_eq!(c.list_visible(bob).len(), 0);
    assert_eq!(c.list_visible(admin).len(), 1);
    assert!(c.list_own(Some("root")).is_empty());
    assert!(c.get_visible("my-query", None, alice).is_some());
    assert!(c.get_visible("my-query", None, bob).is_none());
    assert!(c.versions_visible("my-query", bob).is_none());
    // an admin reaches another owner's query only by naming it
    assert!(c.get_visible("my-query", None, admin).is_none());
    assert!(
        c.get_visible("my-query", None, admin.with_owner(Some("alice")))
            .is_some()
    );
    // bob cannot name alice
    assert!(
        c.get_visible("my-query", None, bob.with_owner(Some("alice")))
            .is_none()
    );

    // bob's create of the same name succeeds, so it reveals nothing of alice's, also
    // with If-None-Match
    let mut bobs = priv_def.clone();
    bobs.query = "SELECT ?name WHERE { ?p <http://ex.org/name> ?name ; <http://ex.org/age> ?age FILTER(?age > ?min) }".into();
    let created = c
        .put(
            "my-query",
            bobs,
            Change {
                if_version: Some(0),
                ..Default::default()
            },
            bob,
        )
        .unwrap();
    assert!(created.created);
    assert_eq!(c.count_owned("alice"), 1);
    assert_eq!(c.count_owned("bob"), 1);
    assert_ne!(
        c.get_visible("my-query", None, alice)
            .unwrap()
            .definition
            .query,
        c.get_visible("my-query", None, bob)
            .unwrap()
            .definition
            .query
    );
    // a delete by version tag of a hidden query answers as an unused name
    assert!(!c.delete("other", Some(1), bob).unwrap());

    // a dataset-visible definition needs an admin
    let mut shared = def(PEOPLE, json!({}));
    shared.visibility = Visibility::Dataset;
    let e = c
        .put("shared", shared.clone(), Change::default(), alice)
        .unwrap_err()
        .to_string();
    assert!(e.contains("admin"), "{e}");
    // an admin's dataset query may not take a name that a private query has
    let e = c
        .put("my-query", shared.clone(), Change::default(), admin)
        .unwrap_err();
    assert!(matches!(e, Error::Conflict(_)), "{e}");
    c.put("shared", shared.clone(), Change::default(), admin)
        .unwrap();
    // and a private query may not take a dataset query's name, which every reader sees
    let e = c
        .put("shared", priv_def.clone(), Change::default(), alice)
        .unwrap_err();
    assert!(matches!(e, Error::Conflict(_)), "{e}");
    assert!(matches!(
        c.delete("shared", None, alice),
        Err(Error::NotPermitted(_))
    ));

    // an admin's edit keeps the owner
    let mut edit = priv_def.clone();
    edit.description = Some("edited".into());
    let saved = c
        .put(
            "my-query",
            edit,
            Change::default(),
            admin.with_owner(Some("alice")),
        )
        .unwrap();
    assert_eq!(saved.stored.definition.owner.as_deref(), Some("alice"));
    assert_eq!(saved.stored.version.version, 2);

    // bob's delete never reaches alice's query
    assert!(c.delete("my-query", None, bob).unwrap());
    assert!(c.get_visible("my-query", None, alice).is_some());
    assert!(!c.delete("my-query", None, bob).unwrap());
    assert!(c.delete("my-query", None, alice).unwrap());
    assert_eq!(c.count_owned("alice"), 0);
}

#[test]
fn published_queries_keep_their_private_past() {
    let c = Catalog::open(None).unwrap();
    let alice = Viewer::user("alice");
    let bob = Viewer::user("bob");
    let admin = Viewer {
        name: Some("root"),
        admin: true,
        owner: None,
        trusted: false,
    };
    let mut d = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    d.visibility = Visibility::Private;
    c.put("q", d.clone(), Change::default(), alice).unwrap();
    let mut published = d.clone();
    published.visibility = Visibility::Dataset;
    published.description = Some("shared now".into());
    let saved = c
        .put(
            "q",
            published,
            Change::default(),
            admin.with_owner(Some("alice")),
        )
        .unwrap();
    assert_eq!(saved.stored.version.version, 2);
    assert_eq!(saved.stored.definition.owner, None);
    assert_eq!(c.count_owned("alice"), 0);
    // bob sees the published version and not the private one before it
    assert!(c.get_visible("q", None, bob).is_some());
    assert!(c.get_visible("q", Some(1), bob).is_none());
    let versions: Vec<u64> = c
        .versions_visible("q", bob)
        .unwrap()
        .iter()
        .map(|v| v.version)
        .collect();
    assert_eq!(versions, [2]);
    // the owner still sees its own past
    assert!(c.get_visible("q", Some(1), alice).is_some());
    assert_eq!(c.versions_visible("q", alice).unwrap().len(), 2);
}

#[test]
fn per_owner_cap_counts_every_move() {
    let c = Catalog::open(None).unwrap();
    let alice = Viewer::user("alice");
    let mut d = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    d.visibility = Visibility::Private;
    for i in 0..MAX_PER_OWNER {
        c.put(&format!("q{i}"), d.clone(), Change::default(), alice)
            .unwrap();
    }
    let e = c
        .put("one-more", d.clone(), Change::default(), alice)
        .unwrap_err()
        .to_string();
    assert!(e.contains("maximum"), "{e}");
    // an edit of an existing one is not a move
    let mut edit = d.clone();
    edit.description = Some("x".into());
    c.put("q0", edit, Change::default(), alice).unwrap();
    // an admin's move of a dataset query under its own full set is refused too
    let admin = Viewer {
        name: Some("alice"),
        admin: true,
        owner: None,
        trusted: false,
    };
    let mut shared = d.clone();
    shared.visibility = Visibility::Dataset;
    c.put("shared", shared, Change::default(), Viewer::TRUSTED)
        .unwrap();
    let e = c
        .put("shared", d.clone(), Change::default(), admin)
        .unwrap_err()
        .to_string();
    assert!(e.contains("maximum"), "{e}");
}

#[test]
fn naming_an_owner_without_the_query_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let c = Catalog::open(Some(dir.path())).unwrap();
    let d = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    c.put("q", d.clone(), Change::default(), Viewer::TRUSTED)
        .unwrap();
    let before = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    let admin = Viewer {
        name: Some("root"),
        admin: true,
        owner: None,
        trusted: false,
    };
    let mut other = d.clone();
    other.description = Some("other".into());
    // bob has no private query `q`, with and without If-None-Match
    for if_version in [Some(0), None] {
        let e = c
            .put(
                "q",
                other.clone(),
                Change {
                    if_version,
                    ..Change::default()
                },
                admin.with_owner(Some("user:bob")),
            )
            .unwrap_err();
        assert!(matches!(e, Error::NotFound(_)), "{e}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
        before
    );
    let versions: Vec<u64> = c
        .versions_visible("q", admin)
        .unwrap()
        .iter()
        .map(|v| v.version)
        .collect();
    assert_eq!(versions, [1]);
    assert_eq!(
        c.get_visible("q", None, admin)
            .unwrap()
            .definition
            .description,
        None
    );
    // nor does a private body on a free name create bob's query, which only the trusted
    // caller of the library API may do
    let mut private = d.clone();
    private.visibility = Visibility::Private;
    for if_version in [Some(0), None] {
        let e = c
            .put(
                "free",
                private.clone(),
                Change {
                    if_version,
                    ..Change::default()
                },
                admin.with_owner(Some("user:bob")),
            )
            .unwrap_err();
        assert!(matches!(e, Error::NotFound(_)), "{e}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
        before
    );
    assert_eq!(c.count_owned("user:bob"), 0);
    // an admin names its own identity as the owner of a new private query
    let carol = Viewer {
        name: Some("user:carol"),
        admin: true,
        owner: None,
        trusted: false,
    };
    c.put(
        "mine",
        private.clone(),
        Change::default(),
        carol.with_owner(Some("user:carol")),
    )
    .unwrap();
    assert_eq!(c.count_owned("user:carol"), 1);
    let saved = c
        .put(
            "free",
            private,
            Change::default(),
            Viewer::TRUSTED.with_owner(Some("user:bob")),
        )
        .unwrap();
    assert_eq!(saved.stored.definition.owner.as_deref(), Some("user:bob"));
    assert_eq!(c.count_owned("user:bob"), 1);
}

#[test]
fn private_queries_persist_under_their_owner() {
    let dir = tempfile::tempdir().unwrap();
    let c = Catalog::open(Some(dir.path())).unwrap();
    let mut d = def(PEOPLE, json!({ "min": { "type": "integer" } }));
    d.visibility = Visibility::Private;
    c.put("q", d, Change::default(), Viewer::user("alice"))
        .unwrap();
    let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    let j: Value = serde_json::from_str(&text).unwrap();
    // only a GraphQL definition needs format 4
    assert_eq!(j["format"], 3);
    assert!(j["queries"].as_object().unwrap().is_empty());
    assert!(j["private"]["alice"]["q"].is_object());
    let c2 = Catalog::open(Some(dir.path())).unwrap();
    assert!(c2.get_visible("q", None, Viewer::user("alice")).is_some());
    assert!(c2.get_visible("q", None, Viewer::user("bob")).is_none());
    // a private entry found among the dataset queries is moved under its owner
    let misplaced = r#"{"format":2,"queries":{"m":{"versions":[{"version":1,"created":"2026-01-01T00:00:00Z","digest":"abc","definition":{"query":"SELECT * WHERE { ?s ?p ?o }","visibility":"private","owner":"carol"}}]}}}"#;
    std::fs::write(dir.path().join(FILE), misplaced).unwrap();
    let c3 = Catalog::open(Some(dir.path())).unwrap();
    assert!(c3.get_visible("m", None, Viewer::user("bob")).is_none());
    assert!(c3.get_visible("m", None, Viewer::user("carol")).is_some());
}

#[test]
fn empty_lists_bind_no_rows() {
    let s = store();
    let select = def(
        "SELECT ?name WHERE { ?p <http://ex.org/name> ?name }",
        json!({ "p": { "type": "iri", "list": true, "required": false } }),
    );
    let rows = |b: Bindings| {
        let opts = QueryOptions {
            list_bindings: b.lists,
            ..Default::default()
        };
        query(s.snapshot(), &select.query, &opts)
            .unwrap()
            .test_application_rows()
            .len()
    };
    // an explicit empty list: an empty VALUES block, no rows
    let b = select
        .bind(&given(json!({ "p": [] })), &prefixes())
        .unwrap();
    assert_eq!(b.lists.len(), 1);
    assert_eq!(rows(b), 0);
    // an empty default: no rows
    let mut with_default = select.clone();
    with_default.parameters.get_mut("p").unwrap().default = Some(json!([]));
    with_default.check().unwrap();
    assert_eq!(
        rows(with_default.bind(&given(json!({})), &prefixes()).unwrap()),
        0
    );
    // an optional list left out stays unbound, as an optional parameter does
    let b = select.bind(&given(json!({})), &prefixes()).unwrap();
    assert!(b.lists.is_empty());
    assert!(rows(b) > 0);

    // an update with an empty list deletes nothing
    let upd: Definition = serde_json::from_value(json!({
        "kind": "update",
        "query": "DELETE { ?p <http://ex.org/name> ?n } WHERE { ?p <http://ex.org/name> ?n }",
        "parameters": { "p": { "type": "iri", "list": true } }
    }))
    .unwrap();
    upd.check().unwrap();
    let b = upd.bind(&given(json!({ "p": [] })), &prefixes()).unwrap();
    let count = || {
        query(
            s.snapshot(),
            "SELECT * WHERE { ?s ?p ?o }",
            &QueryOptions::default(),
        )
        .unwrap()
        .test_application_rows()
        .len()
    };
    let before = count();
    let opts = QueryOptions {
        list_bindings: b.lists,
        ..Default::default()
    };
    crate::sparql::update::update(&s, &upd.query, &opts).unwrap();
    assert_eq!(count(), before);
    // a list of one deletes that one
    let b = upd
        .bind(&given(json!({ "p": ["<http://ex.org/a>"] })), &prefixes())
        .unwrap();
    let opts = QueryOptions {
        list_bindings: b.lists,
        ..Default::default()
    };
    crate::sparql::update::update(&s, &upd.query, &opts).unwrap();
    assert_eq!(count(), before - 1);
}

/// The list `who` = `ex:a`, `ex:c` that the differential tests bind, and the `VALUES`
/// block an author would write for it.
fn who() -> (Vec<(String, Vec<Term>)>, &'static str) {
    let a = Term::NamedNode(NamedNode::new("http://ex.org/a").unwrap());
    let c = Term::NamedNode(NamedNode::new("http://ex.org/c").unwrap());
    (
        vec![("who".to_string(), vec![a, c])],
        "VALUES ?who { <http://ex.org/a> <http://ex.org/c> }",
    )
}

/// The algebra of a parsed query or update, with the random names the parser gives
/// aggregate results replaced, so that two parses of one text compare equal. A name is
/// a random `u128` in hex without leading zeros, so it can be shorter than 32 digits.
fn algebra(parsed: &impl std::fmt::Debug) -> String {
    format!("{parsed:?}")
        .split('"')
        .map(|part| {
            if part.len() >= 16 && part.bytes().all(|b| b.is_ascii_hexdigit()) {
                "_"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join("\"")
}

/// Each query is a template whose `@` marks the start of its outermost WHERE group. Run
/// with the list, it must parse to the algebra of the same text with the `VALUES` block
/// written at `@`, and give the same variables and rows.
#[test]
fn list_bindings_match_explicit_values() {
    let s = store();
    let (list, values) = who();
    let opts = |lists: Vec<(String, Vec<Term>)>| QueryOptions {
        list_bindings: lists,
        ..Default::default()
    };
    let answer = |q: &str, lists: Vec<(String, Vec<Term>)>| {
        let r = query(s.snapshot(), q, &opts(lists)).unwrap();
        // `SELECT *` orders its columns by first appearance, so rows compare by name
        let mut vars: Vec<String> = r.variables().to_vec();
        let mut rows: Vec<String> = r
            .test_application_rows()
            .into_iter()
            .map(|row| {
                let mut cells: Vec<String> = vars
                    .iter()
                    .zip(row)
                    .map(|(v, t)| format!("{v}={t:?}"))
                    .collect();
                cells.sort();
                cells.join(" ")
            })
            .collect();
        rows.sort();
        vars.sort();
        (vars, rows, r.boolean, r.triples().len())
    };
    // the seeded parse, and whether its options lost their list bindings
    let seed = |q: &str| {
        crate::sparql::parse_query_for(q, &opts(list.clone()))
            .map(|(parsed, rest)| (parsed, rest.list_bindings.is_empty()))
            .unwrap()
    };
    let name = "<http://ex.org/name>";
    let age = "<http://ex.org/age>";
    let knows = "<http://ex.org/knows>";
    for (template, expect) in [
        // an outer FILTER sees the list
        (
            format!("SELECT ?name WHERE {{@ ?p {name} ?name FILTER(?p = ?who) }}"),
            2,
        ),
        // `SELECT *` projects the list variable, which only a FILTER mentions
        (
            format!("SELECT * WHERE {{@ ?p {name} ?name FILTER(?p = ?who) }}"),
            2,
        ),
        // a subquery with its own LIMIT, and a FILTER outside it
        (
            format!(
                "SELECT ?name WHERE {{@ {{ SELECT ?p ?name WHERE {{ ?p {name} ?name }} ORDER BY ?name LIMIT 10 }} FILTER(?p = ?who) }}"
            ),
            2,
        ),
        // a subquery does not see the list
        (
            format!(
                "SELECT ?name WHERE {{@ {{ SELECT ?name WHERE {{ ?p {name} ?name FILTER(?p = ?who) }} LIMIT 10 }} }}"
            ),
            0,
        ),
        // nor does a nested group's FILTER
        (
            format!(
                "SELECT ?name WHERE {{@ ?x {age} ?age {{ ?p {name} ?name FILTER(?p = ?who) }} }}"
            ),
            0,
        ),
        (
            format!("SELECT ?name WHERE {{@ {{ ?p {name} ?name FILTER(?p = ?who) }} }}"),
            0,
        ),
        // a first nested group keeps the list out of its MINUS: the operands share no
        // variable, so it removes nothing, and every subject stays once per value
        (
            format!(
                "SELECT ?s WHERE {{@ {{ ?s {name} ?o MINUS {{ ?who {knows} <http://ex.org/a> }} }} ?s {age} ?x }}"
            ),
            6,
        ),
        // OPTIONAL and MINUS of the group itself see it
        (
            format!(
                "SELECT ?p ?n WHERE {{@ ?p {age} ?age OPTIONAL {{ ?p {name} ?n FILTER(?p = ?who) }} }}"
            ),
            6,
        ),
        (
            format!("SELECT ?x ?n WHERE {{@ ?x {name} ?n OPTIONAL {{ ?x {knows} ?who }} }}"),
            6,
        ),
        (
            format!("SELECT ?x WHERE {{@ ?x {name} ?n MINUS {{ ?x {knows} ?who }} }}"),
            5,
        ),
        // aggregates and HAVING
        (
            format!(
                "SELECT (COUNT(?p) AS ?n) WHERE {{@ ?p {name} ?name FILTER(?p = ?who) }} HAVING(COUNT(?p) > 0)"
            ),
            1,
        ),
        // a VALUES clause after the WHERE clause
        (
            format!(
                "SELECT ?name WHERE {{@ ?p {name} ?name FILTER(?p = ?who) }} VALUES ?name {{ \"Ann\" \"Bob\" }}"
            ),
            1,
        ),
        // ASK and CONSTRUCT over a subquery and a FILTER
        (
            format!("ASK {{@ {{ SELECT ?p WHERE {{ ?p {name} ?name }} }} FILTER(?p = ?who) }}"),
            0,
        ),
        (
            format!(
                "CONSTRUCT {{ ?p <http://ex.org/picked> true }} WHERE {{@ {{ SELECT ?p WHERE {{ ?p {name} ?name }} }} FILTER(?p = ?who) }}"
            ),
            0,
        ),
    ] {
        let stored = template.replace('@', "");
        let explicit = template.replace('@', &format!(" {values}"));
        let (seeded, cleared) = seed(&stored);
        assert!(cleared, "{stored}");
        assert_eq!(
            algebra(&seeded),
            algebra(&crate::sparql::parse_query(&explicit, None, &[]).unwrap()),
            "{stored}"
        );
        let got = answer(&stored, list.clone());
        assert_eq!(got, answer(&explicit, vec![]), "{stored}");
        if expect > 0 {
            assert_eq!(got.1.len(), expect, "{stored}");
        }
        if template.starts_with("SELECT *") {
            assert!(got.0.contains(&"who".to_string()), "{got:?}");
        }
        if template.starts_with("ASK") {
            assert!(got.2, "{stored}");
        }
        if template.starts_with("CONSTRUCT") {
            assert_eq!(got.3, 2, "{stored}");
        }
    }
    // a WHERE group that is one subquery joins the list with it
    let stored = format!("SELECT ?p WHERE {{ SELECT ?p WHERE {{ ?p {name} ?name }} }}");
    let explicit =
        format!("SELECT ?p WHERE {{ {values} {{ SELECT ?p WHERE {{ ?p {name} ?name }} }} }}");
    let (seeded, _) = seed(&stored);
    assert_eq!(
        seeded,
        crate::sparql::parse_query(&explicit, None, &[]).unwrap()
    );
    assert_eq!(answer(&stored, list.clone()).1.len(), 6);
    // CONSTRUCT WHERE and DESCRIBE without WHERE join the list with their pattern
    let got = answer(
        &format!("CONSTRUCT WHERE {{ ?who {name} ?n }}"),
        list.clone(),
    );
    assert_eq!(got.3, 2);
    let (seeded, _) = seed("DESCRIBE ?who");
    assert_eq!(
        seeded,
        crate::sparql::parse_query(&format!("DESCRIBE ?who WHERE {{ {values} }}"), None, &[])
            .unwrap()
    );
    // EXISTS is a nested pattern: it does not see the list
    let template = format!(
        "SELECT ?p WHERE {{@ ?p {name} ?n FILTER EXISTS {{ ?p {knows} ?k FILTER(?k = ?who) }} }}"
    );
    let (seeded, _) = seed(&template.replace('@', ""));
    assert_eq!(
        seeded,
        crate::sparql::parse_query(&template.replace('@', &format!(" {values}")), None, &[])
            .unwrap()
    );
    // a query already parsed refuses list bindings rather than leave the variable free
    let parsed = crate::sparql::parse_query("SELECT * WHERE { ?who ?p ?o }", None, &[]).unwrap();
    let Err(e) = crate::sparql::execute_query(s.snapshot(), &parsed, &opts(list.clone()), 0.0)
    else {
        panic!("a parsed query ran with list bindings");
    };
    let e = e.to_string();
    assert!(e.contains("list parameters"), "{e}");
}

/// Updates: each operation's WHERE group starts with the list, which a nested group's
/// MINUS does not see.
#[test]
fn list_bindings_in_updates_match_explicit_values() {
    let (list, values) = who();
    let name = "<http://ex.org/name>";
    let age = "<http://ex.org/age>";
    let knows = "<http://ex.org/knows>";
    let opts = |lists: Vec<(String, Vec<Term>)>| QueryOptions {
        list_bindings: lists,
        ..Default::default()
    };
    let names = |s: &Store| {
        let mut r: Vec<String> = query(
            s.snapshot(),
            &format!("SELECT ?s WHERE {{ ?s {name} ?o }}"),
            &QueryOptions::default(),
        )
        .unwrap()
        .test_application_rows()
        .into_iter()
        .map(|row| format!("{row:?}"))
        .collect();
        r.sort();
        r
    };
    for (template, left) in [
        // a subquery and a FILTER: ex:a and ex:c lose their names
        (
            format!(
                "DELETE {{ ?s {name} ?o }} WHERE {{@ {{ SELECT ?s ?o WHERE {{ ?s {name} ?o }} }} FILTER(?s = ?who) }}"
            ),
            1,
        ),
        // MINUS of the group sees the list: it removes ex:c for ex:a, which ex:c knows,
        // but not for ex:c, so every name goes
        (
            format!(
                "DELETE {{ ?x {name} ?n }} WHERE {{@ ?x {name} ?n MINUS {{ ?x {knows} ?who }} }}"
            ),
            0,
        ),
        // a first nested group's MINUS does not: inside the group it removes ex:a, which
        // ex:c knows, so ex:a keeps its name
        (
            format!(
                "DELETE {{ ?s {name} ?o }} WHERE {{@ {{ ?s {name} ?o MINUS {{ ?who {knows} ?s }} }} ?s {age} ?x }}"
            ),
            1,
        ),
    ] {
        let stored = template.replace('@', "");
        let explicit = template.replace('@', &format!(" {values}"));
        assert_eq!(
            crate::sparql::update::parse_update(&stored, &opts(list.clone())).unwrap(),
            crate::sparql::update::parse_update(&explicit, &QueryOptions::default()).unwrap(),
            "{stored}"
        );
        let (a, b) = (store(), store());
        crate::sparql::update::update(&a, &stored, &opts(list.clone())).unwrap();
        crate::sparql::update::update(&b, &explicit, &QueryOptions::default()).unwrap();
        assert_eq!(names(&a), names(&b), "{stored}");
        assert_eq!(names(&a).len(), left, "{stored}: {:?}", names(&a));
    }
    // DELETE WHERE joins the list with its pattern
    let a = store();
    crate::sparql::update::update(
        &a,
        &format!("DELETE WHERE {{ ?who {name} ?o }}"),
        &opts(list.clone()),
    )
    .unwrap();
    assert_eq!(names(&a).len(), 1);
}

#[test]
fn list_bounds_are_checked() {
    let mut d = def(
        "SELECT ?p WHERE { ?p ?q ?o }",
        json!({ "p": { "type": "iri", "list": true, "minItems": 2, "maxItems": 3 } }),
    );
    d.check().unwrap();
    // a default must fit the bounds too
    d.parameters.get_mut("p").unwrap().default = Some(json!(["<http://ex.org/a>"]));
    let e = d.check().unwrap_err().to_string();
    assert!(e.contains("minimum"), "{e}");
    d.parameters.get_mut("p").unwrap().default = Some(json!([
        "<http://ex.org/a>",
        "<http://ex.org/b>",
        "<http://ex.org/c>",
        "<http://ex.org/d>"
    ]));
    let e = d.check().unwrap_err().to_string();
    assert!(e.contains("maximum"), "{e}");
    // too many list parameters
    let mut params = serde_json::Map::new();
    let mut text = String::from("SELECT * WHERE { ");
    for i in 0..=MAX_LIST_PARAMS {
        params.insert(format!("v{i}"), json!({ "type": "iri", "list": true }));
        text.push_str(&format!("?s ?p ?v{i} . "));
    }
    text.push('}');
    let many = def(&text, Value::Object(params));
    let e = many.check().unwrap_err().to_string();
    assert!(e.contains("list parameters"), "{e}");
    // the values of all lists of one run together stay under the ceiling of one list
    let two = def(
        "SELECT * WHERE { ?a ?p ?b }",
        json!({
            "a": { "type": "iri", "list": true, "maxItems": MAX_LIST_ITEMS },
            "b": { "type": "iri", "list": true, "maxItems": MAX_LIST_ITEMS }
        }),
    );
    two.check().unwrap();
    let many: Vec<String> = (0..MAX_LIST_ITEMS / 2 + 1)
        .map(|i| format!("<http://ex.org/{i}>"))
        .collect();
    let e = two
        .bind(&given(json!({ "a": many, "b": many })), &prefixes())
        .unwrap_err()
        .to_string();
    assert!(e.contains("in all"), "{e}");
}

#[test]
fn update_reserved_names() {
    for name in [
        "timeoutSeconds",
        "changes",
        "dryRun",
        "ifHead",
        "ifVersion",
        "ifDigest",
    ] {
        let u: Definition = serde_json::from_value(json!({
            "kind": "update",
            "query": format!("DELETE {{ ?s ?p ?o }} WHERE {{ ?s ?p ?o FILTER(?s = ?{name}) }}"),
            "parameters": { name: { "type": "iri" } }
        }))
        .unwrap();
        let e = u.check().unwrap_err().to_string();
        assert!(e.contains("reserved"), "{name}: {e}");
    }
    // a query may still use those names, as definitions stored before them do
    let q = def(
        "SELECT * WHERE { ?s ?p ?changes }",
        json!({ "changes": { "type": "iri" } }),
    );
    q.check().unwrap();
}

#[test]
fn preconditions_are_checked() {
    let with = |conditions: Value| -> Result<Kind> {
        let d: Definition = serde_json::from_value(json!({
            "kind": "update",
            "query": "INSERT { ?s <http://ex.org/done> true } WHERE { ?s ?p ?o FILTER(?s = ?item) }",
            "parameters": { "item": { "type": "iri" } },
            "preconditions": conditions
        }))
        .unwrap();
        d.check()
    };
    let shapes = "@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:s> a sh:NodeShape ; sh:targetNode <urn:x> .";
    with(json!([
        { "ask": "ASK { ?item ?p ?o }", "message": "no such item" },
        { "shapes": shapes, "message": "not conforming" }
    ]))
    .unwrap();
    for (condition, want) in [
        (json!({ "message": "m" }), "exactly one"),
        (
            json!({ "ask": "ASK {}", "shapes": shapes, "message": "m" }),
            "exactly one",
        ),
        (json!({ "ask": "ASK {}", "message": " " }), "message"),
        (
            json!({ "ask": "ASK {}", "message": "x".repeat(MAX_REFUSAL_CHARS + 1) }),
            "message",
        ),
        (
            json!({ "ask": "SELECT * { ?s ?p ?o }", "message": "m" }),
            "ASK query",
        ),
        (json!({ "ask": "ASK {", "message": "m" }), "ask: "),
        (
            json!({ "ask": "ASK FROM <urn:g> { ?s ?p ?o }", "message": "m" }),
            "FROM",
        ),
        (
            json!({ "ask": "ASK { FILTER EXISTS { SERVICE <urn:e> { ?s ?p ?o } } }", "message": "m" }),
            "SERVICE",
        ),
        (
            json!({ "ask": "ASK { BIND(<urn:x> AS ?item) }", "message": "m" }),
            "assigns",
        ),
        (
            json!({ "shapes": "<urn:a> <urn:b>", "message": "m" }),
            "shapes: ",
        ),
        (
            json!({ "shapes": "<urn:a> <urn:b> <urn:c> .", "message": "m" }),
            "no SHACL shape",
        ),
    ] {
        let e = with(json!([condition.clone()])).unwrap_err().to_string();
        assert!(
            e.contains("preconditions[0]") && e.contains(want),
            "{condition}: {e}"
        );
    }
    let many = vec![json!({ "ask": "ASK {}", "message": "m" }); MAX_PRECONDITIONS + 1];
    assert!(with(Value::Array(many)).is_err());
    // a query has neither preconditions nor a review policy
    for extra in [
        json!({ "preconditions": [{ "ask": "ASK {}", "message": "m" }] }),
        json!({ "review": true }),
    ] {
        let mut j = json!({ "query": "ASK {}" });
        for (k, v) in extra.as_object().unwrap() {
            j[k] = v.clone();
        }
        let d: Definition = serde_json::from_value(j).unwrap();
        let e = d.check().unwrap_err().to_string();
        assert!(e.contains("stored updates only"), "{e}");
    }
}

#[test]
fn conditions_bind_the_parameters_they_mention() {
    let b = Bindings {
        initial: vec![
            ("item".into(), NamedNode::new_unchecked("urn:i").into()),
            ("other".into(), NamedNode::new_unchecked("urn:o").into()),
        ],
        lists: vec![
            ("tags".into(), Vec::new()),
            (
                "items".into(),
                vec![NamedNode::new_unchecked("urn:i").into()],
            ),
        ],
    };
    let m = b.mentioned_in("ASK { ?item ?p $tags }");
    assert_eq!(m.initial.len(), 1);
    assert_eq!(m.initial[0].0, "item");
    assert_eq!(m.lists.len(), 1);
    assert_eq!(m.lists[0].0, "tags");
}

#[test]
fn a_run_pins_the_version_and_the_digest() {
    let c = Catalog::open(None).unwrap();
    let d = def("ASK {}", json!({}));
    let first = c
        .put("q", d.clone(), Change::default(), Viewer::TRUSTED)
        .unwrap()
        .stored;
    let digest = first.version.digest.clone();
    first.check_pins(None, None).unwrap();
    first.check_pins(Some(1), Some(&digest)).unwrap();
    assert!(matches!(
        first.check_pins(Some(2), None),
        Err(Error::PreconditionFailed(_))
    ));
    // a definition created anew has the version number again and another digest
    assert!(c.delete("q", None, Viewer::TRUSTED).unwrap());
    let again = c
        .put(
            "q",
            def("ASK { ?s ?p ?o }", json!({})),
            Change::default(),
            Viewer::TRUSTED,
        )
        .unwrap()
        .stored;
    again.check_pins(Some(1), None).unwrap();
    assert!(matches!(
        again.check_pins(Some(1), Some(&digest)),
        Err(Error::PreconditionFailed(_))
    ));
}

#[test]
fn a_newer_format_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let newer = format!(r#"{{"format":{},"queries":{{}}}}"#, FORMAT + 1);
    std::fs::write(dir.path().join(FILE), &newer).unwrap();
    assert!(matches!(
        Catalog::open(Some(dir.path())),
        Err(Error::Unsupported(_))
    ));
    // the unread file is not overwritten
    let c = Catalog::open_or_broken(Some(dir.path()));
    assert!(
        c.put(
            "q",
            def("ASK {}", json!({})),
            Change::default(),
            Viewer::TRUSTED
        )
        .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
        newer
    );
}

#[test]
fn format_1_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let v1 = r#"{"format":1,"queries":{"q":{"versions":[{"version":1,"created":"2026-01-01T00:00:00Z","digest":"abc","definition":{"query":"SELECT * WHERE { ?s ?p ?o }"}}]}}}"#;
    std::fs::write(dir.path().join(FILE), v1).unwrap();
    let c = Catalog::open(Some(dir.path())).unwrap();
    let s = c.get("q", None).unwrap();
    assert_eq!(s.definition.kind, DefKind::Query);
    assert_eq!(s.definition.visibility, Visibility::Dataset);
    assert!(s.definition.owner.is_none());
    assert!(!s.definition.parameters.values().any(|p| p.list));
}

/// A lookup that a catalog write holds up ends when its check stops it, and does not wait
/// for the write (C31: a merge gate looks stored queries up under a branch writer).
#[test]
fn a_lookup_stops_while_a_write_holds_the_catalog() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    let c = Catalog::open(None).unwrap();
    c.put(
        "q",
        def("ASK {}", json!({})),
        Change::default(),
        Viewer::TRUSTED,
    )
    .unwrap();
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let c = &c;
        scope.spawn(move || {
            let _doc = c.doc.write();
            held_tx.send(()).unwrap();
            let _ = release_rx.recv_timeout(Duration::from_secs(30));
        });
        held_rx.recv().unwrap();
        scope.spawn(move || {
            let until = Instant::now() + Duration::from_millis(100);
            let r = c.get_until("q", None, &mut || {
                if Instant::now() >= until {
                    Err(Error::Timeout)
                } else {
                    Ok(())
                }
            });
            let _ = done_tx.send(r.map(|s| s.is_some()));
        });
        let r = done_rx.recv_timeout(Duration::from_secs(5));
        // the writer is let go whatever the lookup did, so the scope always ends
        release_tx.send(()).unwrap();
        let r = r.expect("the lookup waited for the catalog write past its check");
        assert!(matches!(r, Err(Error::Timeout)), "{r:?}");
    });
    // with the write done, the lookup answers
    assert!(c.get_until("q", None, &mut || Ok(())).unwrap().is_some());
}

#[test]
fn prepared_bindings_charge_expanded_values_and_poll_mid_list() {
    use crate::access::Preparation;
    use crate::task::{Cancellation, Control};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let definition = def(
        "SELECT ?claim WHERE { ?claim ?p ?v }",
        json!({"p":{"type":"iri","list":true}, "v":{"type":"string","default":"value"}}),
    );
    let params = given(json!({"p": vec!["ex:p"; 128]}));
    let store = store();
    store
        .set_prefix("ex", &format!("urn:{}:", "x".repeat(1024)))
        .unwrap();
    let prep = Preparation::new(Control::none(), 1 << 20).unwrap();
    let available = prep.available_bytes();
    {
        let _other = prep.reserve(available - 32 * 1024).unwrap();
        let mut held = prep.reserve(0).unwrap();
        assert!(matches!(
            definition.bind_prepared(&params, &store, &mut held),
            Err(Error::BudgetExceeded(_))
        ));
    }
    {
        let mut held = prep.reserve(0).unwrap();
        let bound = definition
            .bind_prepared(&params, &store, &mut held)
            .unwrap();
        assert_eq!(bound.lists[0].1.len(), 128);
        assert_eq!(bound.initial.len(), 1);
        assert!(held.bytes() >= 128 * 1024);
    }
    assert_eq!(prep.available_bytes(), available);

    let polls = AtomicUsize::new(0);
    let opts = QueryOptions {
        cancellation: Some(Cancellation::from_check(move || {
            polls.fetch_add(1, Ordering::Relaxed) >= 32
        })),
        ..Default::default()
    };
    let prep = Preparation::for_request(&opts).unwrap();
    let mut held = prep.reserve(0).unwrap();
    assert!(matches!(
        definition.bind_prepared(&params, &store, &mut held),
        Err(Error::Cancelled)
    ));
}

#[test]
fn prepared_term_binding_rejects_multi_term_prefix_expansion_before_parse() {
    use crate::access::Preparation;
    use crate::task::Control;
    use std::sync::atomic::Ordering;

    let definition = def(
        "SELECT ?claim WHERE { ?claim <http://ex.org/p> ?v }",
        json!({"v":{"type":"term"}}),
    );
    let store = store();
    let long_ns = format!("urn:{}:", "x".repeat(4000));
    store.set_prefix("ex", &long_ns).unwrap();

    // Malformed multi-term VALUES payloads (whitespace, delimiters, and adjacent
    // signed numerics like `ex:a+1ex:a+1`) must be rejected during the short-prefix
    // arity check without ever invoking the real-prefix parse.
    let spaced = vec!["ex:a"; 64].join(" ");
    let tight_delims = vec!["ex:a<urn:b>"; 64].join("");
    let adjacent_numeric = vec!["ex:a+1"; 64].join("");
    let trailing_literal = format!("\"ok\"^^ex:a {}", vec!["ex:b"; 64].join(" "));
    for payload in [spaced, tight_delims, adjacent_numeric, trailing_literal] {
        let before = REAL_PREFIX_PARSES.load(Ordering::Relaxed);
        let params = given(json!({ "v": payload }));
        let prep = Preparation::new(Control::none(), 256 * 1024).unwrap();
        let mut held = prep.reserve(0).unwrap();
        let err = definition
            .bind_prepared(&params, &store, &mut held)
            .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "unexpected error: {err:?}"
        );
        assert_eq!(
            REAL_PREFIX_PARSES.load(Ordering::Relaxed),
            before,
            "multi-term payload must not reach real-prefix expansion"
        );
    }

    // Dense multi-term input without prefixes (e.g. `"0 ".repeat(1600)`) would
    // materialize >= 76 KiB of VALUES rows before arity checks run; admission
    // must conservatively reserve for row storage and refuse under a 64 KiB grant
    // before invoking the parser.
    {
        let before = REAL_PREFIX_PARSES.load(Ordering::Relaxed);
        let fresh_store = self::store();
        let dense = "0 ".repeat(1600);
        let params = given(json!({ "v": dense }));
        let prep = Preparation::new(Control::none(), 64 * 1024).unwrap();
        let mut held = prep.reserve(0).unwrap();
        let err = definition
            .bind_prepared(&params, &fresh_store, &mut held)
            .unwrap_err();
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded for dense multi-term input under 64 KiB grant, got {err:?}"
        );
        assert_eq!(
            REAL_PREFIX_PARSES.load(Ordering::Relaxed),
            before,
            "budget-refused dense input must not reach real-prefix expansion"
        );
    }

    // Valid escaped prefixed names (both standalone and as datatype suffixes) must
    // still be accepted and expanded accurately.
    for (input, expected) in [
        (
            r"ex:a\,b",
            Term::NamedNode(NamedNode::new(format!("{long_ns}a,b")).unwrap()),
        ),
        (
            r#""ok"^^ex:a\,b"#,
            Term::Literal(Literal::new_typed_literal(
                "ok",
                NamedNode::new(format!("{long_ns}a,b")).unwrap(),
            )),
        ),
    ] {
        let params = given(json!({ "v": input }));
        let prep = Preparation::new(Control::none(), 64 * 1024).unwrap();
        let mut held = prep.reserve(0).unwrap();
        let bound = definition
            .bind_prepared(&params, &store, &mut held)
            .unwrap();
        assert_eq!(bound.initial, vec![("v".to_string(), expected)]);
    }
}

/// A copy of a catalog's file is a catalog of its own, with every version and owner.
#[test]
fn settings_bytes_copy_a_catalog() {
    let empty = Catalog::open(None).unwrap();
    assert!(empty.settings_bytes().unwrap().is_none());
    let source = Catalog::open(None).unwrap();
    for q in ["ASK {}", "ASK { ?s ?p ?o }"] {
        source
            .put("q", def(q, json!({})), Change::default(), Viewer::TRUSTED)
            .unwrap();
    }
    let mine = json!({"query": "ASK {}", "visibility": "private", "owner": "ann"});
    source
        .put(
            "mine",
            serde_json::from_value(mine).unwrap(),
            Change::default(),
            Viewer::TRUSTED.with_owner(Some("ann")),
        )
        .unwrap();
    let bytes = source.settings_bytes().unwrap().unwrap();
    let copy = Catalog::from_settings(&bytes).unwrap();
    assert_eq!(copy.versions("q").unwrap().len(), 2);
    assert!(copy.get("mine", None).is_none());
    assert!(
        copy.get_visible("mine", None, Viewer::user("ann"))
            .is_some()
    );
    assert!(copy.delete("q", None, Viewer::TRUSTED).unwrap());
    assert!(source.get("q", None).is_some());
    // nothing reads a file that this build does not know
    assert!(Catalog::from_settings(b"{}").is_err());
    assert!(Catalog::from_settings(br#"{"format":99,"queries":{}}"#).is_err());
}

#[test]
fn graphql_definitions() {
    let of = |v: Value| serde_json::from_value::<Definition>(v).unwrap();
    // `document` is another name of `query`
    let d = of(json!({ "language": "graphql", "document": "{ a }", "operationName": "A" }));
    assert_eq!(d.query, "{ a }");
    assert_eq!(d.check().unwrap(), Kind::Graphql);
    // no SPARQL path binds one
    assert!(d.bind(&given(json!({})), &prefixes()).is_err());
    for bad in [
        json!({ "language": "graphql", "query": " " }),
        json!({ "language": "graphql", "query": "{ a }", "kind": "update" }),
        json!({ "language": "graphql", "query": "{ a }", "parameters": { "x": { "type": "string" } } }),
        json!({ "language": "graphql", "query": "{ a }", "visibility": "private" }),
        json!({ "language": "graphql", "query": "{ a }", "review": true }),
        json!({ "language": "graphql", "query": "{ a }", "preconditions": [{ "ask": "ASK {}", "message": "m" }] }),
        json!({ "language": "graphql", "query": "{ a }", "metric": { "aggregate": "sum", "measure": "amount", "grain": ["order"] } }),
        json!({ "query": "ASK { ?s ?p ?o }", "operationName": "A" }),
    ] {
        assert!(of(bad.clone()).check().is_err(), "{bad}");
    }
    // a SPARQL definition is written as before
    let j = serde_json::to_value(def("ASK { ?s ?p ?o }", json!({}))).unwrap();
    assert!(j.get("language").is_none() && j.get("operationName").is_none());

    // only a file that holds a GraphQL definition has the new format
    let dir = tempfile::tempdir().unwrap();
    let format = || -> Value {
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        serde_json::from_str::<Value>(&text).unwrap()["format"].clone()
    };
    let c = Catalog::open(Some(dir.path())).unwrap();
    let put = |name: &str, d: Definition| {
        c.put(name, d, Change::default(), Viewer::TRUSTED).unwrap();
    };
    put("s", def("ASK { ?s ?p ?o }", json!({})));
    assert_eq!(format(), 3);
    put("g", d.clone());
    assert_eq!(format(), 4);
    let again = Catalog::open(Some(dir.path())).unwrap();
    assert_eq!(again.get("g", None).unwrap().definition, d);
    // a later format is refused
    let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
    std::fs::write(
        dir.path().join(FILE),
        text.replacen("\"format\": 4", "\"format\": 5", 1).replacen(
            "\"format\":4",
            "\"format\":5",
            1,
        ),
    )
    .unwrap();
    assert!(Catalog::open(Some(dir.path())).is_err());
}
