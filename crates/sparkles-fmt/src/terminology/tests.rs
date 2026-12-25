use super::*;
use spargebra::{Query, SparqlParser};
use std::cell::Cell;

const PREFIXES: &str = "PREFIX : <http://x/>\nPREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>\nPREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>\nPREFIX owl: <http://www.w3.org/2002/07/owl#>\nPREFIX xsd: <http://www.w3.org/2001/XMLSchema#>\n";

/// People and courses are disjoint, and each has a property about it.
const SCHOOL: &str = ":Person owl:disjointWith :Course .
:Student rdfs:subClassOf :Person .
:Freshman rdfs:subClassOf :Student .
:teaches a owl:ObjectProperty ; rdfs:domain :Person ; rdfs:range :Course .
:taughtBy owl:inverseOf :teaches .
:lectures rdfs:subPropertyOf :teaches .
:name a owl:DatatypeProperty ; rdfs:domain :Person .
:credits rdfs:domain :Course ; rdfs:range xsd:integer .";

fn ontology(turtle: &str) -> Terminology {
    Terminology::read(&format!("{PREFIXES}{turtle}"), Language::Turtle).unwrap()
}

fn query(text: &str) -> Query {
    SparqlParser::new()
        .parse_query(&format!("{PREFIXES}{text}"))
        .unwrap()
}

fn pattern(q: &Query) -> &GraphPattern {
    match q {
        Query::Select { pattern, .. }
        | Query::Ask { pattern, .. }
        | Query::Construct { pattern, .. }
        | Query::Describe { pattern, .. } => pattern,
    }
}

fn found(t: &Terminology, text: &str) -> Vec<Conflict> {
    conflicts(pattern(&query(text)), t, &|| false).unwrap()
}

/// `node kind`, with ` in part` for a conflict that leaves the rest of the query a match.
fn short(t: &Terminology, text: &str) -> Vec<String> {
    found(t, text)
        .iter()
        .map(|c| {
            let part = if c.whole { "" } else { " in part" };
            format!("{} {:?}{part}", c.node, c.kind)
        })
        .collect()
}

#[test]
fn disjoint_types() {
    let t = ontology(SCHOOL);
    let c = found(&t, "SELECT * { ?x a :Person , :Course }");
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].node, "?x");
    assert_eq!(c[0].kind, ConflictKind::Disjoint);
    assert!(c[0].whole);
    assert_eq!(c[0].first.because, Because::Type("http://x/Person".into()));
    assert_eq!(c[0].term(), Some("http://x/Course"));
    let message = c[0].message(&mut |iri| iri.replace("http://x/", ":"));
    assert_eq!(
        message,
        "?x has to be a :Person by its type and a :Course by its type, and those classes are \
         disjoint; the pattern matches nothing in data that agrees with the ontology"
    );
    // through the hierarchy, from either end of the axiom, and over a join
    assert_eq!(
        short(&t, "SELECT * { ?x a :Freshman . { ?x a :Course } }"),
        ["?x Disjoint"]
    );
    assert_eq!(
        short(&t, "SELECT * { GRAPH ?g { ?x a :Course } ?x a :Student }"),
        ["?x Disjoint"]
    );
    // a constant and a blank node
    assert_eq!(
        short(&t, "ASK { :ada a :Student , :Course }"),
        ["<http://x/ada> Disjoint"]
    );
    assert_eq!(
        short(&t, "ASK { [] a :Student , :Course }"),
        ["a blank node Disjoint"]
    );
    // no conflict: compatible classes, two nodes, a class the ontology does not know
    for q in [
        "SELECT * { ?x a :Student , :Person }",
        "SELECT * { ?x a :Person . ?y a :Course }",
        "SELECT * { ?x a :Person , :Other }",
    ] {
        assert_eq!(short(&t, q), Vec::<String>::new(), "{q}");
    }
    // no ontology, no conflict
    assert_eq!(
        short(
            &Terminology::default(),
            "SELECT * { ?x a :Person , :Course }"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn forms_of_disjointness() {
    for axioms in [
        "[] a owl:AllDisjointClasses ; owl:members ( :A :C :B ) .",
        ":U owl:disjointUnionOf ( :A :B ) .",
        ":A rdfs:subClassOf [ owl:complementOf :B ] .",
        ":A owl:complementOf :B .",
        ":A owl:equivalentClass :A2 . :A2 owl:disjointWith :B .",
        ":A2 owl:equivalentClass :A . :A2 owl:disjointWith :B .",
        ":A owl:equivalentClass [ owl:intersectionOf ( :A2 [ a owl:Restriction ] ) ] . :A2 owl:disjointWith :B .",
        ":A rdfs:subClassOf :A2 . :A2 rdfs:subClassOf :A . :B owl:disjointWith :A2 .",
    ] {
        let t = ontology(axioms);
        assert_eq!(
            short(&t, "SELECT * { ?x a :A , :B }"),
            ["?x Disjoint"],
            "{axioms}"
        );
    }
    // the members of other n-ary axioms are not classes
    let t = ontology("[] a owl:AllDisjointProperties ; owl:members ( :A :B ) .");
    assert_eq!(short(&t, "SELECT * { ?x a :A , :B }"), Vec::<String>::new());
    // a union puts its parts below it
    let t = ontology(":U owl:disjointUnionOf ( :A :B ) . :U owl:disjointWith :C .");
    assert_eq!(short(&t, "SELECT * { ?x a :A , :C }"), ["?x Disjoint"]);
}

#[test]
fn classes_without_instances() {
    let t = ontology(
        ":None rdfs:subClassOf owl:Nothing . :Both rdfs:subClassOf :A , :B . :A owl:disjointWith :B .",
    );
    for q in [
        "SELECT * { ?x a :None }",
        "SELECT * { ?x a :Both }",
        "SELECT * { ?x a owl:Nothing }",
    ] {
        let c = found(&t, q);
        assert_eq!(c.len(), 1, "{q}");
        assert_eq!((c[0].kind, &c[0].second), (ConflictKind::Empty, &None));
        assert!(
            c[0].message(&mut |i| i.to_string())
                .contains("has no instances"),
            "{q}"
        );
    }
}

#[test]
fn domains_and_ranges() {
    let t = ontology(SCHOOL);
    for (q, want) in [
        // a type against a domain, and against a range
        ("SELECT * { ?x a :Course ; :teaches ?y }", "?x Disjoint"),
        ("SELECT * { ?y a :Student . ?x :teaches ?y }", "?y Disjoint"),
        // two properties
        ("SELECT * { ?x :teaches ?y ; :credits ?n }", "?x Disjoint"),
        // an inverse, a superproperty and an inverse path
        ("SELECT * { ?x a :Person ; :taughtBy ?y }", "?x Disjoint"),
        ("SELECT * { ?x a :Course ; :lectures ?y }", "?x Disjoint"),
        ("SELECT * { ?x a :Person ; ^:teaches ?y }", "?x Disjoint"),
        // the ends of longer paths
        (
            "SELECT * { ?x a :Course . ?x :teaches/:credits ?n }",
            "?x Disjoint",
        ),
        ("SELECT * { ?x a :Course . ?x :teaches+ ?y }", "?x Disjoint"),
    ] {
        assert_eq!(short(&t, q), [want], "{q}");
    }
    let c = found(&t, "SELECT * { ?y a :Student . ?x :teaches ?y }");
    assert_eq!(
        c[0].second.as_ref().unwrap().because,
        Because::Range("http://x/teaches".into())
    );
    assert_eq!(c[0].term(), Some("http://x/teaches"));
    for q in [
        "SELECT * { ?x a :Student ; :teaches ?y . ?y a :Course }",
        // the empty path and either branch say nothing of the ends
        "SELECT * { ?x a :Course ; :teaches* ?y }",
        "SELECT * { ?x a :Course ; (:teaches|:other) ?y }",
        "SELECT * { ?x a :Course ; !:teaches ?y }",
    ] {
        assert_eq!(short(&t, q), Vec::<String>::new(), "{q}");
    }
}

#[test]
fn literals_and_resources() {
    let t = ontology(SCHOOL);
    for (q, want) in [
        // a value of a data property as a subject
        ("SELECT * { ?x :name ?n . ?n :other ?z }", "?n Literal"),
        ("SELECT * { ?x :credits ?n . ?n a :Course }", "?n Literal"),
        ("SELECT * { ?x :name ?n . ?n ?p ?z }", "?n Literal"),
        // a literal for an object property, and an IRI for a data property
        ("SELECT * { ?x :teaches \"Logic\" }", "\"Logic\" Literal"),
        ("SELECT * { ?x :name :ada }", "<http://x/ada> Literal"),
        // one value of both kinds of property
        ("SELECT * { ?x :name ?v . ?y :teaches ?v }", "?v Literal"),
    ] {
        assert_eq!(short(&t, q), [want], "{q}");
    }
    let c = found(&t, "SELECT * { ?x :teaches \"Logic\" }");
    assert_eq!(
        c[0].message(&mut |i| i.replace("http://x/", ":")),
        "\"Logic\" has to be a literal as it is written and a resource as a value of :teaches; \
         the pattern matches nothing in data that agrees with the ontology"
    );
    for q in [
        "SELECT * { ?x :name \"Ada\" ; :other ?y }",
        "SELECT * { ?x :credits 5 }",
        "SELECT * { ?x rdfs:label \"Ada\" }",
    ] {
        assert_eq!(short(&t, q), Vec::<String>::new(), "{q}");
    }
    // a property declared as both kinds says nothing of its values
    let t = ontology(":p a owl:ObjectProperty , owl:DatatypeProperty .");
    assert_eq!(
        short(&t, "SELECT * { ?x :p \"a\" . ?y :p :b }"),
        Vec::<String>::new()
    );
}

#[test]
fn types_through_the_hierarchy() {
    let t = ontology(SCHOOL);
    for path in ["rdf:type/rdfs:subClassOf*", "a/rdfs:subClassOf+"] {
        let c = found(
            &t,
            &format!("SELECT * {{ ?x a :Student ; {path} :Course }}"),
        );
        assert_eq!(c.len(), 1, "{path}");
        assert_eq!(c[0].node, "?x");
        assert_eq!(
            c[0].second.as_ref().unwrap().because,
            Because::Subclass("http://x/Course".into())
        );
    }
    assert_eq!(
        short(
            &t,
            "SELECT * { ?x a :Student ; a ?c . ?c rdfs:subClassOf* :Course }"
        ),
        ["?x Disjoint"]
    );
    assert_eq!(
        short(
            &t,
            "SELECT * { ?x a :Student ; rdf:type/rdfs:subClassOf* :Person }"
        ),
        Vec::<String>::new()
    );
}

#[test]
fn scopes() {
    let t = ontology(SCHOOL);
    for (q, want) in [
        // what the group requires holds in its parts, and not the other way around
        (
            "SELECT * { ?x a :Student OPTIONAL { ?x a :Course } }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT * { ?x a :Student . { ?x a :Course } UNION { ?x :name ?n } }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT * { ?x a :Student FILTER EXISTS { ?x a :Course } }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT * { { ?x a :Student } UNION { ?x a :Course } }",
            vec![],
        ),
        (
            "SELECT * { ?y :p ?x OPTIONAL { ?x a :Student } OPTIONAL { ?x a :Course } }",
            vec![],
        ),
        // the absence of a contradiction, and another dataset
        (
            "SELECT * { ?x a :Student FILTER NOT EXISTS { ?x a :Course } }",
            vec![],
        ),
        ("SELECT * { ?x a :Student MINUS { ?x a :Course } }", vec![]),
        (
            "SELECT * { ?x a :Student SERVICE <http://y/> { ?x a :Course } }",
            vec![],
        ),
        // a subquery passes on what it projects, and keeps the rest
        (
            "SELECT * { ?x a :Student { SELECT ?x { ?x a :Course } } }",
            vec!["?x Disjoint"],
        ),
        (
            "SELECT * { ?x a :Student { SELECT ?y { ?x a :Course ; :credits ?y } } }",
            vec![],
        ),
        (
            "SELECT * { ?z :p ?y { SELECT ?y { ?x a :Student , :Course ; :p ?y } } }",
            vec!["?x Disjoint"],
        ),
        (
            "SELECT ?x (COUNT(*) AS ?n) { ?x a :Student , :Course } GROUP BY ?x",
            vec!["?x Disjoint"],
        ),
        // an aggregate over no match still has a row, of the query and of a subquery
        (
            "SELECT (COUNT(*) AS ?n) { ?x a :Student , :Course }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT * { ?y a :Person { SELECT (COUNT(*) AS ?n) { ?x a :Student , :Course } } }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT * { ?y a :Person , :Course { SELECT (COUNT(*) AS ?n) { ?x a :Student , :Course } } }",
            vec!["?x Disjoint in part", "?y Disjoint"],
        ),
        // what the pattern of the aggregate says of a constant need not hold
        (
            "SELECT * { :ada a :Student { SELECT (COUNT(*) AS ?n) { :ada a :Course } } }",
            vec![],
        ),
        // a grouped query inside an aggregate, and an aggregate inside a grouped query
        (
            "SELECT (COUNT(*) AS ?n) { { SELECT ?x { ?x a :Student , :Course } GROUP BY ?x } }",
            vec!["?x Disjoint in part"],
        ),
        (
            "SELECT ?n { { SELECT (COUNT(*) AS ?n) { ?x a :Student , :Course } } } GROUP BY ?n",
            vec!["?x Disjoint in part"],
        ),
    ] {
        assert_eq!(short(&t, q), want, "{q}");
    }
    let c = found(&t, "SELECT * { ?x a :Student OPTIONAL { ?x a :Course } }");
    assert!(
        c[0].message(&mut |i| i.to_string())
            .contains("this part of the query matches nothing")
    );
}

#[test]
fn the_caller_stops_a_check() {
    let t = ontology(SCHOOL);
    let q = query("SELECT * { ?x a :Person , :Course }");
    assert_eq!(conflicts(pattern(&q), &t, &|| true), Err(Stopped));
    // a stop that comes later is seen between steps
    let mut chain = String::new();
    for i in 0..2000 {
        chain.push_str(&format!(":c{i} rdfs:subClassOf :c{} .\n", i + 1));
    }
    let t = ontology(&chain);
    let q = query("SELECT * { ?x a :c0 }");
    let asked = Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() > 2
    };
    assert_eq!(conflicts(pattern(&q), &t, &stop), Err(Stopped));
    assert_eq!(asked.get(), 3);
}

#[test]
fn a_large_check_ends_at_its_bound() {
    let mut chain = String::new();
    for i in 0..3000 {
        chain.push_str(&format!(":c{i} rdfs:subClassOf :c{} .\n", i + 1));
    }
    let t = ontology(&chain);
    // each node walks the whole chain, which passes the bound before the last one
    let mut q = "SELECT * { ?a a owl:Nothing .".to_string();
    for i in 0..200 {
        q.push_str(&format!(" ?v{i} a :c0 ."));
    }
    q.push('}');
    assert_eq!(short(&t, &q), ["?a Empty"]);
}

/// A vocabulary with one relation that names a new class or property for as long as it is
/// asked for one.
struct Endless(&'static str);

impl Endless {
    fn feed(&self, relation: &str, each: &mut dyn FnMut(&str) -> bool) {
        let mut names = (0..).map(|i| format!("http://x/{relation}{i}"));
        if relation == self.0 {
            while names.next().is_some_and(|n| each(&n)) {}
        }
    }
}

impl Vocabulary for Endless {
    fn superclasses(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("superclasses", each);
    }
    fn disjoint(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("disjoint", each);
    }
    fn superproperties(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("superproperties", each);
    }
    fn inverses(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("inverses", each);
    }
    fn domains(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("domains", each);
    }
    fn ranges(&self, _: &str, each: &mut dyn FnMut(&str) -> bool) {
        self.feed("ranges", each);
    }
    fn values(&self, _: &str) -> Option<Values> {
        None
    }
}

#[test]
fn every_relation_is_bounded_and_can_be_stopped() {
    let q = query("SELECT * { ?x a :A ; :p ?y }");
    for relation in [
        "superclasses",
        "disjoint",
        "superproperties",
        "inverses",
        "domains",
        "ranges",
    ] {
        let v = Endless(relation);
        let asked = Cell::new(0);
        let count = || {
            asked.set(asked.get() + 1);
            false
        };
        assert_eq!(conflicts(pattern(&q), &v, &count), Ok(vec![]), "{relation}");
        // asked before the first step, and then once in 256 steps up to the bound
        assert_eq!(asked.get(), 1 + MAX_WORK / 256, "{relation}");
        let asked = Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        };
        assert_eq!(conflicts(pattern(&q), &v, &stop), Err(Stopped));
        assert_eq!(asked.get(), 3, "{relation}");
    }
    // a relation of a real ontology ends as early
    let members: String = (0..500).map(|i| format!(" :c{i}")).collect();
    let t = ontology(&format!(
        "[] a owl:AllDisjointClasses ; owl:members ({members} ) . :c0 rdfs:subClassOf :a , :b , :c ."
    ));
    let mut named = 0;
    t.disjoint("http://x/c0", &mut |_| {
        named += 1;
        named < 3
    });
    t.superclasses("http://x/c0", &mut |_| {
        named += 1;
        named < 5
    });
    assert_eq!(named, 5);
}

#[test]
fn syntaxes() {
    let nt = "<http://x/A> <http://www.w3.org/2002/07/owl#disjointWith> <http://x/B> .";
    let nq = "<http://x/A> <http://www.w3.org/2002/07/owl#disjointWith> <http://x/B> <http://g/> .";
    let trig = "GRAPH <http://g/> { <http://x/A> <http://www.w3.org/2002/07/owl#disjointWith> <http://x/B> }";
    let jsonld = r#"{"@id": "http://x/A", "http://www.w3.org/2002/07/owl#disjointWith": {"@id": "http://x/B"}}"#;
    for (text, language) in [
        (nt, Language::NTriples),
        (nt, Language::Turtle),
        (nq, Language::NQuads),
        (trig, Language::TriG),
        (jsonld, Language::JsonLd),
    ] {
        let t = Terminology::read(text, language).unwrap();
        assert_eq!(
            short(&t, "SELECT * { ?x a :A , :B }"),
            ["?x Disjoint"],
            "{language:?}"
        );
    }
    assert!(Terminology::read("ASK {}", Language::Sparql).is_err());
    assert!(Terminology::read("<a> <b>", Language::Turtle).is_err());
    // axioms add up over documents
    let mut t = Terminology::default();
    t.add(nt, Language::NTriples).unwrap();
    t.add(
        "<http://x/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://x/B> .",
        Language::NTriples,
    )
    .unwrap();
    assert_eq!(short(&t, "ASK { ?x a :A , :C }"), ["?x Disjoint"]);
}
