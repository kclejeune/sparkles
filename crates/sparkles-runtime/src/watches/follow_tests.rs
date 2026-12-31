use super::*;
use sparkles::handles::ontology::classify::ClassifyRequest;
use sparkles::handles::ontology::{ImportTargets, OntologyRequest};
use sparkles::sparql::QueryOptions;

/// The kept hierarchy of the classes that `body` states.
fn kept(body: &str) -> KeptHierarchy {
    let ds = sparkles::Dataset::memory();
    ds.update(&format!(
        "PREFIX owl: <http://www.w3.org/2002/07/owl#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA {{ <urn:X> a owl:Class . {body} }}"
    ))
    .unwrap();
    let (o, c) = (OntologyRequest::default(), ClassifyRequest::default());
    let opts = QueryOptions::default();
    ds.ontology().classify(&o, &c, &opts).unwrap();
    ds.ontology()
        .kept_hierarchy(None, &ImportTargets::default(), &opts)
        .unwrap()
        .unwrap()
}

/// Climb from `urn:X`: whether a bound stopped it, the names visited, and the room
/// the queue took, which a `VecDeque` never gives back.
fn climbed(names: &Names, h: &Hierarchy, k: &KeptHierarchy, max: usize) -> (bool, usize, usize) {
    let mut c = Climb::new(names, Some(h), k, max);
    let mut visited = 0;
    let stopped = c.run("urn:X", |_, _| visited += 1);
    (stopped, visited, c.queue.capacity())
}

#[test]
fn a_climb_queues_no_more_than_its_bound() {
    const FAN: usize = 200;
    let each = |f: &dyn Fn(usize) -> String| (0..FAN).map(f).collect::<String>();
    let mut names = Names::default();
    let mut asserted = Hierarchy::default();
    let x = names.intern("urn:X");
    for i in 0..FAN {
        let p = names.intern(&format!("urn:P{i}"));
        asserted.add(x, p, 1);
    }
    let none = Hierarchy::default();
    let parents =
        each(&|i| format!("<urn:P{i}> a owl:Class . <urn:X> rdfs:subClassOf <urn:P{i}> . "));
    let equals = each(&|i| format!("<urn:P{i}> a owl:Class ; owl:equivalentClass <urn:X> . "));
    for (what, h, k) in [
        ("asserted parents", &asserted, kept("")),
        ("classified parents", &none, kept(&parents)),
        ("equivalent names", &none, kept(&equals)),
    ] {
        let (stopped, visited, room) = climbed(&names, h, &k, 1);
        assert!(stopped, "{what}");
        assert!(visited <= 1, "{what}: {visited}");
        // eight steps, however the queue rounds its room up
        assert!(room <= 16, "{what}: room for {room}");
        // a bound above the fan-out visits every name
        let (stopped, visited, _) = climbed(&names, h, &k, 10 * FAN);
        assert!(!stopped, "{what}");
        assert!(visited >= FAN, "{what}: {visited}");
    }
}
