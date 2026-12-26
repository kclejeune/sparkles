use super::*;
use crate::{Config, Options, execute_on};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::stored::{Catalog, Change};

const SDL: &str = r#"
extend schema @rdf(vocab: "http://example.org/")
enum Level { LOW HIGH }
type Person { name: String age: Int level: Level knows: [Person!]! }
"#;

fn compiled(sdl: &str, persisted_only: bool) -> Compiled {
    let config = Config {
        persisted_only,
        ..Config::new(sdl)
    };
    match Compiled::new(config, 1, &|_, _, _| true) {
        Ok((c, _)) => c,
        Err(e) => panic!("{}", e.message()),
    }
}

fn definition(j: J) -> Definition {
    serde_json::from_value(j).unwrap()
}

fn graphql(document: &str) -> Definition {
    definition(json!({ "language": "graphql", "document": document }))
}

fn store() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[Source::from_bytes(
        br#"@prefix ex: <http://example.org/> .
ex:a a ex:Person ; ex:name "Ann" ; ex:age 31 .
ex:b a ex:Person ; ex:name "Bob" ; ex:age 25 ."#
            .to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .unwrap();
    s
}

const NAMED: &str =
    "query Named($name: String!) { allPerson(filter: {name: {eq: $name}}) { nodes { name } } }";

#[test]
fn a_definition_is_validated_against_the_schema() {
    let c = compiled(SDL, false);
    c.check_stored(&graphql(NAMED)).unwrap();
    for (document, want) in [
        ("{ allPerson { nodes { nick } } }", "nick"),
        ("{ allPerson { nodes { name }", "syntax"),
        ("mutation { drop }", "mutation"),
        (
            "query A { allPerson { totalCount } } query B { allPerson { totalCount } }",
            "operation",
        ),
        (
            "query A($at: Int) { allPerson(first: $at) { totalCount } }",
            "reserved",
        ),
        (
            "query A($variables: Int) { allPerson(first: $variables) { totalCount } }",
            "reserved",
        ),
    ] {
        let e = c.check_stored(&graphql(document)).unwrap_err().to_string();
        assert!(e.contains(want), "{document}: {e}");
    }
    let two = "query A { allPerson { totalCount } } query B { allPerson { nodes { name } } }";
    let mut def = graphql(two);
    def.operation_name = Some("B".into());
    c.check_stored(&def).unwrap();
    def.operation_name = Some("C".into());
    assert!(c.check_stored(&def).is_err());
}

#[test]
fn textual_values_take_the_types_of_the_variables() {
    let c = compiled(SDL, false);
    let def = graphql(
        "query Q($n: Int, $names: [String!], $f: PersonFilter, $name: String) {
           allPerson(first: $n, filter: {and: [$f, {name: {in: $names}}, {name: {eq: $name}}]}) { totalCount } }",
    );
    c.check_stored(&def).unwrap();
    let text = BTreeMap::from([
        ("n".to_string(), json!("5")),
        ("names".to_string(), json!("Ann")),
        ("f".to_string(), json!(r#"{"age":{"gt":30}}"#)),
        ("name".to_string(), json!("5")),
    ]);
    assert_eq!(
        J::Object(c.stored_variables("q", &def, text).unwrap()),
        json!({"n": 5, "names": ["Ann"], "f": {"age": {"gt": 30}}, "name": "5"})
    );
    let unknown = Map::from_iter([("other".to_string(), json!(1))]);
    let e = c.stored_request("q", &def, unknown).unwrap_err();
    assert_eq!(e.code, Code::BadUserInput);
}

#[test]
fn variables_become_a_json_schema() {
    let c = compiled(SDL, false);
    let def = graphql(
        "query Q($n: Int = 3, $id: ID!, $level: Level, $names: [String!]!, $f: PersonFilter) {
           person(id: $id) { name }
           allPerson(first: $n, filter: {and: [$f, {level: {eq: $level}}, {name: {in: $names}}]}) { totalCount } }",
    );
    c.check_stored(&def).unwrap();
    let s = c.stored_input_schema(&def).unwrap();
    let p = &s["properties"];
    assert_eq!(
        (&p["n"]["type"], &p["n"]["default"]),
        (&json!("integer"), &json!(3))
    );
    assert_eq!(p["id"]["type"], "string");
    assert_eq!(p["level"]["enum"], json!(["LOW", "HIGH"]));
    assert_eq!(
        (&p["names"]["type"], &p["names"]["items"]["type"]),
        (&json!("array"), &json!("string"))
    );
    assert_eq!(p["f"]["$ref"], "#/$defs/PersonFilter");
    assert_eq!(s["required"], json!(["id", "names"]));
    // a filter type refers to itself
    let filter = &s["$defs"]["PersonFilter"];
    assert_eq!(filter["type"], "object");
    assert_eq!(
        filter["properties"]["and"]["items"]["$ref"],
        "#/$defs/PersonFilter"
    );
}

#[test]
fn a_schema_change_names_the_queries_it_breaks() {
    let catalog = Catalog::open(None).unwrap();
    for (name, def) in [
        ("PeopleNamed", graphql(NAMED)),
        ("Count", graphql("{ allPerson { totalCount } }")),
        (
            "sparql",
            definition(json!({"query": "SELECT * WHERE { ?s ?p ?o }"})),
        ),
        ("stale", graphql("{ allGone { totalCount } }")),
    ] {
        catalog
            .put(
                name,
                def,
                Change::default(),
                sparkles_core::stored::Viewer::TRUSTED,
            )
            .unwrap();
    }
    let queries = catalog.list();
    let before = compiled(SDL, false);
    let after = compiled(
        "extend schema @rdf(vocab: \"http://example.org/\")\ntype Person { age: Int }\n",
        false,
    );
    let names = |b: Vec<Broken>| b.into_iter().map(|b| b.name).collect::<Vec<_>>();
    assert_eq!(
        names(broken_by(Some(&before), Some(&after), &queries)),
        ["PeopleNamed"]
    );
    assert_eq!(
        names(broken_by(Some(&before), None, &queries)),
        ["Count", "PeopleNamed"]
    );
    assert!(broken_by(None, Some(&after), &queries).is_empty());
    let e = refuse_broken(Some(&before), Some(&after), &queries).unwrap_err();
    assert!(
        matches!(&e, Error::Conflict(m) if m.contains("PeopleNamed")),
        "{e}"
    );
    let e = after
        .stored_request("PeopleNamed", &graphql(NAMED), Map::new())
        .unwrap_err();
    assert_eq!(e.code, Code::StoredQueryInvalid);
    assert_eq!(crate::Outcome::of(e.code).status(false), 409);
}

#[test]
fn persisted_only_admits_stored_queries_and_administrators() {
    let c = compiled(SDL, true);
    let s = store();
    let def = graphql(NAMED);
    let req = c
        .stored_request(
            "PeopleNamed",
            &def,
            Map::from_iter([("name".to_string(), json!("Ann"))]),
        )
        .unwrap();
    let run = |admin, stored| {
        let o = Options {
            admin,
            stored,
            ..Default::default()
        };
        execute_on(&c, s.snapshot(), &req, &o).body
    };
    assert_eq!(
        run(false, false)["errors"][0]["extensions"]["code"],
        "PERSISTED_QUERY_REQUIRED"
    );
    for body in [run(false, true), run(true, false)] {
        assert_eq!(body["data"]["allPerson"]["nodes"], json!([{"name": "Ann"}]));
    }
    // a mutation is one as well, and it is refused before it writes
    let mut config = Config::new(SDL);
    config.persisted_only = true;
    config.mutations = Some(Default::default());
    let Ok((writable, _)) = Compiled::new(config, 1, &|_, _, _| true) else {
        panic!("the schema compiles");
    };
    let rename = Request {
        query: r#"mutation { updatePerson(id: "http://example.org/a", input: { name: "Zed" }) { name } }"#
            .into(),
        ..Default::default()
    };
    let head = s.snapshot().commit;
    for (admin, commits) in [(false, 0), (true, 1)] {
        let o = Options {
            admin,
            ..Default::default()
        };
        let r = crate::mutate(&writable, &s, &rename, &o, Default::default()).unwrap();
        assert_eq!(r.receipt.is_some(), admin, "{:#}", r.body);
        if !admin {
            assert_eq!(
                r.body["errors"][0]["extensions"]["code"],
                "PERSISTED_QUERY_REQUIRED"
            );
        }
        assert_eq!(s.snapshot().commit, head + commits);
    }
    // introspection is a document too
    let introspect = Request {
        query: "{ __schema { queryType { name } } }".into(),
        ..Default::default()
    };
    let o = Options {
        admin: false,
        ..Default::default()
    };
    assert_eq!(
        execute_on(&c, s.snapshot(), &introspect, &o).body["errors"][0]["extensions"]["code"],
        "PERSISTED_QUERY_REQUIRED"
    );
}

#[test]
fn only_a_persisted_configuration_raises_the_file_format() {
    let dir = tempfile::tempdir().unwrap();
    let catalog = crate::Catalog::open(Some(dir.path())).unwrap();
    let format = || {
        let b = std::fs::read(dir.path().join(crate::config::FILE)).unwrap();
        serde_json::from_slice::<J>(&b).unwrap()["format"].clone()
    };
    let mut config = Config::new(SDL);
    catalog
        .put(config.clone(), Default::default(), &|_, _, _| true)
        .unwrap();
    assert_eq!(format(), 1);
    config.persisted_only = true;
    catalog
        .put(config, Default::default(), &|_, _, _| true)
        .unwrap();
    assert_eq!(format(), 3);
    let again = crate::Catalog::open(Some(dir.path())).unwrap();
    assert!(again.get(None).unwrap().config.persisted_only);
}

/// A document with a mutation is no stored query, whichever operation the definition names.
#[test]
fn a_document_with_a_mutation_is_not_stored() {
    let config = Config {
        mutations: Some(Default::default()),
        ..Config::new(SDL)
    };
    let Ok((c, _)) = Compiled::new(config, 1, &|_, _, _| true) else {
        panic!("the schema compiles");
    };
    let mut def = graphql(
        r#"query Read { allPerson { totalCount } }
           mutation Write { updatePerson(id: "http://example.org/a", input: { name: "Zed" }) { name } }"#,
    );
    for name in ["Read", "Write"] {
        def.operation_name = Some(name.into());
        let e = c.check_stored(&def).unwrap_err().to_string();
        assert!(e.contains("not a mutation"), "{name}: {e}");
        // a definition that reached the catalog another way does not run
        let e = c.stored_request("both", &def, Map::new()).unwrap_err();
        assert_eq!(e.code, Code::StoredQueryInvalid, "{name}");
        assert!(c.stored_input_schema(&def).is_err());
    }
    def.query = "query Read { allPerson { totalCount } } query Other { __typename }".into();
    def.operation_name = Some("Read".into());
    c.check_stored(&def).unwrap();
}
