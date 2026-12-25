//! GraphQL answers against the equivalent SPARQL on random small graphs: filters (and,
//! or, not, nested object filters), orders with the id tie-break, slices, nested lists
//! and multi-valued fields.

use oxrdf::Term;
use serde_json::{Value as J, json};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_graphql::{Compiled, Config, Options, Request, execute_on};

const EX: &str = "http://example.org/";

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const NAMES: [&str; 4] = ["Ann", "Bob", "Cy", "Dee"];

fn graph(r: &mut Rng) -> String {
    let n = 5 + r.below(20);
    let mut s = format!("@prefix ex: <{EX}> .\n");
    for i in 0..n {
        if r.below(5) > 0 {
            s.push_str(&format!("ex:n{i:02} a ex:T .\n"));
        }
        for _ in 0..r.below(3) {
            s.push_str(&format!(
                "ex:n{i:02} ex:name \"{}\" .\n",
                NAMES[r.below(4) as usize]
            ));
        }
        if r.below(3) > 0 {
            s.push_str(&format!("ex:n{i:02} ex:age {} .\n", r.below(60)));
        }
        for _ in 0..r.below(4) {
            s.push_str(&format!("ex:n{i:02} ex:knows ex:n{:02} .\n", r.below(n)));
        }
    }
    s
}

/// A filter as GraphQL input and as a SPARQL expression on `?n`.
fn filter(r: &mut Rng, depth: u32, k: &mut usize) -> (J, String) {
    *k += 1;
    let v = format!("?v{k}");
    let choice = if depth == 0 { r.below(4) } else { r.below(7) };
    match choice {
        0 => {
            let a = r.below(60);
            let (op, sop) =
                [("gt", ">"), ("lt", "<"), ("eq", "="), ("gte", ">=")][r.below(4) as usize];
            (
                json!({ "age": { op: a } }),
                format!("EXISTS {{ ?n ex:age {v} FILTER({v} {sop} {a}) }}"),
            )
        }
        1 => {
            let name = NAMES[r.below(4) as usize];
            (
                json!({ "name": { "eq": name } }),
                format!(
                    "EXISTS {{ ?n ex:name {v} FILTER(isLiteral({v}) && STR({v}) = \"{name}\") }}"
                ),
            )
        }
        2 => {
            let x = r.below(2) == 0;
            let p = format!("EXISTS {{ ?n ex:age {v} }}");
            (
                json!({ "age": { "exists": x } }),
                if x { p } else { format!("!({p})") },
            )
        }
        3 => {
            let names: Vec<&str> = (0..2).map(|_| NAMES[r.below(4) as usize]).collect();
            (
                json!({ "name": { "in": names } }),
                format!(
                    "EXISTS {{ ?n ex:name {v} FILTER(isLiteral({v}) && STR({v}) IN (\"{}\", \"{}\")) }}",
                    names[0], names[1]
                ),
            )
        }
        4 => {
            let (f, e) = filter(r, depth - 1, k);
            (json!({ "not": f }), format!("!({e})"))
        }
        5 => {
            let (f, e) = filter(r, depth - 1, k);
            let (g, h) = filter(r, depth - 1, k);
            (json!({ "or": [f, g] }), format!("(({e}) || ({h}))"))
        }
        _ => {
            let a = r.below(60);
            *k += 1;
            let m = format!("?m{k}");
            (
                json!({ "knows": { "age": { "lt": a } } }),
                format!("EXISTS {{ ?n ex:knows {m} . {m} ex:age {v} FILTER({v} < {a}) }}"),
            )
        }
    }
}

fn ids(r: &sparkles_core::sparql::QueryResult) -> Vec<String> {
    r.rows()
        .unwrap()
        .iter()
        .filter_map(|row| match &row.values()[0] {
            Some(Term::NamedNode(n)) => Some(n.as_str().to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn graphql_answers_equal_sparql() {
    let sdl = format!(
        "extend schema @rdf(vocab: \"{EX}\") @prefix(name: \"ex\", iri: \"{EX}\")\ntype T {{ name: [String!]! age: Int knows: [T!]! }}\n"
    );
    let (c, _) = Compiled::new(Config::new(sdl), 1, &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let mut rng = Rng(0x9E3779B97F4A7C15);
    let mut cases = 0;
    let graphs: usize = std::env::var("SPARKLES_GRAPHQL_DIFF_GRAPHS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(16);
    for _ in 0..graphs {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                graph(&mut rng).into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        for _ in 0..10 {
            let mut k = 0;
            let (f, e) = filter(&mut rng, 2, &mut k);
            let desc = rng.below(2) == 0;
            let order = if rng.below(2) == 0 {
                Some(if desc { "AGE_DESC" } else { "AGE_ASC" })
            } else {
                None
            };
            let first = 1 + rng.below(8);
            let offset = rng.below(4);
            let gq = format!(
                "query($f: TFilter) {{ allT(filter: $f, first: {first}, offset: {offset}{}) {{ totalCount nodes {{ id name knows {{ id }} }} }} }}",
                order
                    .map(|o| format!(", orderBy: [{o}]"))
                    .unwrap_or_default()
            );
            let r = execute_on(
                &c,
                store.snapshot(),
                &Request {
                    query: gq.clone(),
                    variables: serde_json::from_value(json!({ "f": f })).unwrap(),
                    ..Default::default()
                },
                &Options::default(),
            );
            assert!(r.body.get("errors").is_none(), "{gq} {f}: {:#}", r.body);
            let got = &r.body["data"]["allT"];
            let sort = match order {
                Some(_) if desc => "ORDER BY DESC(?o) ?n",
                Some(_) => "ORDER BY ?o ?n",
                None => "ORDER BY ?n",
            };
            let base = format!(
                "PREFIX ex: <{EX}> SELECT ?n WHERE {{ {{ SELECT DISTINCT ?n WHERE {{ ?n a ex:T FILTER({e}) }} }} OPTIONAL {{ ?n ex:age ?o }} }} {sort}"
            );
            let all = sparkles_core::sparql::query(store.snapshot(), &base, &Default::default())
                .unwrap_or_else(|err| panic!("{base}: {err}"));
            let all = ids(&all);
            assert_eq!(got["totalCount"], all.len(), "{gq} {f}\n{base}");
            let want: Vec<String> = all
                .iter()
                .skip(offset as usize)
                .take(first as usize)
                .cloned()
                .collect();
            let have: Vec<String> = got["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n["id"].as_str().unwrap().to_string())
                .collect();
            assert_eq!(have, want, "{gq} {f}\n{base}");
            // nested lists: the names and the people known, in the engine's term order
            for n in got["nodes"].as_array().unwrap() {
                let id = n["id"].as_str().unwrap();
                let q = format!("SELECT DISTINCT ?m WHERE {{ <{id}> <{EX}knows> ?m }} ORDER BY ?m");
                let knows =
                    ids(
                        &sparkles_core::sparql::query(store.snapshot(), &q, &Default::default())
                            .unwrap(),
                    );
                let have: Vec<String> = n["knows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|k| k["id"].as_str().unwrap().to_string())
                    .collect();
                assert_eq!(have, knows, "{id}");
                let q = format!("SELECT DISTINCT ?v WHERE {{ <{id}> <{EX}name> ?v }} ORDER BY ?v");
                let names: Vec<String> =
                    sparkles_core::sparql::query(store.snapshot(), &q, &Default::default())
                        .unwrap()
                        .rows()
                        .unwrap()
                        .iter()
                        .filter_map(|row| match &row.values()[0] {
                            Some(Term::Literal(l)) => Some(l.value().to_string()),
                            _ => None,
                        })
                        .collect();
                assert_eq!(n["name"], json!(names), "{id}");
            }
            cases += 1;
        }
    }
    assert_eq!(cases, graphs * 10);
}

/// The nodes of `list` by id.
fn listed(list: &J) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect()
}

/// The slice of `all` that a connection's arguments select, with the page flags, by the
/// algorithm of the Relay specification with an offset before `first` and `last`.
fn slice(
    all: &[String],
    offset: usize,
    first: Option<usize>,
    last: Option<usize>,
) -> (Vec<String>, bool, bool) {
    let mut lo = offset.min(all.len());
    let mut hi = all.len();
    if let Some(f) = first {
        hi = hi.min(lo + f);
    }
    if let Some(l) = last {
        lo = lo.max(hi.saturating_sub(l));
    }
    // an offset skips items without looking whether they exist
    (all[lo..hi].to_vec(), offset > 0 || lo > 0, hi < all.len())
}

/// Windows per parent (`first`, `offset`, `filter` and `orderBy` of a nested list), nested
/// connections with their counts, and pages in both directions, each against the whole
/// ordered list of the parent from SPARQL.
#[test]
fn nested_windows_and_connections_equal_sparql() {
    let sdl = format!(
        "extend schema @rdf(vocab: \"{EX}\") @prefix(name: \"ex\", iri: \"{EX}\")\ntype T {{ name: [String!]! age: Int knows: [T!]! knownBy: [T!]! @rdf(iri: \"ex:knows\", inverse: true) }}\n"
    );
    let (c, _) = Compiled::new(Config::new(sdl), 1, &|_, _, _| true)
        .unwrap_or_else(|e| panic!("{}", e.message()));
    let mut rng = Rng(0xD1B54A32D192ED03);
    for _ in 0..24 {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                graph(&mut rng).into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let ask = |query: &str, variables: J| {
            let r = execute_on(
                &c,
                store.snapshot(),
                &Request {
                    query: query.into(),
                    variables: serde_json::from_value(variables.clone()).unwrap(),
                    ..Default::default()
                },
                &Options::default(),
            );
            assert!(
                r.body.get("errors").is_none(),
                "{query} {variables}: {:#}",
                r.body
            );
            r.body["data"].clone()
        };
        for _ in 0..6 {
            let mut k = 0;
            let (f, e) = filter(&mut rng, 1, &mut k);
            let (order, sort) = [
                ("ID_ASC", "?n"),
                ("AGE_ASC", "?o ?n"),
                ("AGE_DESC", "DESC(?o) ?n"),
            ][rng.below(3) as usize];
            let (field, pattern) = [
                ("knows", "?parent ex:knows ?n"),
                ("knownBy", "?n ex:knows ?parent"),
            ][rng.below(2) as usize];
            let first = 1 + rng.below(3) as usize;
            let offset = rng.below(3) as usize;
            let last = 1 + rng.below(3) as usize;
            let args = format!("filter: $f, orderBy: [{order}]");
            let q = format!(
                "query($f: TFilter) {{ allT(first: 40) {{ nodes {{ id
                   list: {field}({args}, first: {first}, offset: {offset}) {{ id name }}
                   head: {field}Connection({args}, first: {first}, offset: {offset}) {{ ...C }}
                   tail: {field}Connection({args}, last: {last}) {{ ...C }}
                 }} }} }}
                 fragment C on TConnection {{ totalCount nodes {{ id }} pageInfo {{ hasNextPage hasPreviousPage }} }}"
            );
            let data = ask(&q, json!({ "f": f }));
            for n in data["allT"]["nodes"].as_array().unwrap() {
                let id = n["id"].as_str().unwrap();
                let whole = format!(
                    "PREFIX ex: <{EX}> SELECT ?n WHERE {{ {{ SELECT DISTINCT ?n WHERE {{ {} FILTER({e}) }} }} OPTIONAL {{ ?n ex:age ?o }} }} ORDER BY {sort}",
                    pattern.replace("?parent", &format!("<{id}>"))
                );
                let all = ids(&sparkles_core::sparql::query(
                    store.snapshot(),
                    &whole,
                    &Default::default(),
                )
                .unwrap_or_else(|err| panic!("{whole}: {err}")));
                let why = format!("{id} {q} {f}\n{whole}");
                let (want, ..) = slice(&all, offset, Some(first), None);
                assert_eq!(listed(&n["list"]), want, "{why}");
                for (name, (want, prev, next)) in [
                    ("head", slice(&all, offset, Some(first), None)),
                    ("tail", slice(&all, 0, None, Some(last))),
                ] {
                    let conn = &n[name];
                    assert_eq!(listed(&conn["nodes"]), want, "{name} {why}");
                    assert_eq!(conn["totalCount"], all.len(), "{name} {why}");
                    assert_eq!(
                        conn["pageInfo"],
                        json!({ "hasNextPage": next, "hasPreviousPage": prev }),
                        "{name} {why}"
                    );
                }
                // every page forward and backward gives the whole list
                for (size, cursor, edge, more) in [
                    ("first", "after", "endCursor", "hasNextPage"),
                    ("last", "before", "startCursor", "hasPreviousPage"),
                ] {
                    let page = format!(
                        "query($f: TFilter, $id: ID!, $c: String) {{ t(id: $id) {{ page: {field}Connection({args}, {size}: 2, {cursor}: $c) {{ nodes {{ id }} pageInfo {{ {edge} {more} }} }} }} }}"
                    );
                    let mut pages: Vec<Vec<String>> = Vec::new();
                    let mut at = J::Null;
                    loop {
                        let d = ask(&page, json!({ "f": f, "id": id, "c": at }));
                        let p = &d["t"]["page"];
                        pages.push(listed(&p["nodes"]));
                        assert!(pages.len() <= all.len() / 2 + 1, "{page} {why}");
                        if p["pageInfo"][more] == false {
                            break;
                        }
                        at = p["pageInfo"][edge].clone();
                    }
                    if size == "last" {
                        pages.reverse();
                    }
                    assert_eq!(pages.concat(), all, "{page} {why}");
                }
            }
        }
    }
}
