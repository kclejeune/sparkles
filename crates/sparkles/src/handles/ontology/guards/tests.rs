use super::*;
use crate::Dataset;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

const UNIVERSITY: &str = ":Student a owl:Class ; owl:disjointWith :Course .
    :Course a owl:Class ; rdfs:subClassOf [ a owl:Restriction ;
        owl:onProperty :taughtBy ; owl:minCardinality \"1\"^^xsd:nonNegativeInteger ] .
    :taughtBy a owl:ObjectProperty, owl:FunctionalProperty ;
        rdfs:domain :Course ; rdfs:range :Professor .
    :Lecturer a owl:Class ; rdfs:subClassOf :Professor .
    :Professor a owl:Class .
    :age a owl:DatatypeProperty ; rdfs:range xsd:integer .";

fn insert(ds: &Dataset, body: &str) -> Result<()> {
    ds.update(&format!(
        "PREFIX : <http://ex.org/>
         PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
         INSERT DATA {{ {body} }}"
    ))
    .map(|_| ())
}

fn dataset(body: &str) -> Dataset {
    let ds = Dataset::memory();
    insert(&ds, body).unwrap();
    ds
}

fn guards(ds: &Dataset, opts: &QueryOptions) -> Result<GuardAnswer> {
    ds.ontology()
        .shacl_guards(&OntologyRequest::default(), &GuardRequest::default(), opts)
}

#[test]
fn the_answer_counts_what_the_shapes_enforce() {
    let ds = dataset(UNIVERSITY);
    let g = guards(&ds, &QueryOptions::default()).unwrap();
    // disjointness, the cardinality, the functional property, its domain and its range,
    // and the data range
    assert_eq!((g.enforced, g.shapes), (6, 6), "{}", g.turtle);
    assert_eq!((g.unenforced, g.listed.len()), (1, 1));
    assert!(g.listed[0].axiom.contains("Lecturer"), "{:?}", g.listed);
    assert!(!g.listed[0].partial);
    assert_eq!(g.unmapped, 0);
    // the shapes of an axiom keep their names when the ontology grows
    insert(&ds, ":head a owl:ObjectProperty, owl:FunctionalProperty .").unwrap();
    let more = guards(&ds, &QueryOptions::default()).unwrap();
    assert_eq!(more.shapes, 7);
    let names = |t: &str| -> Vec<String> {
        t.lines()
            .filter(|l| l.ends_with(" a sh:NodeShape ;"))
            .map(str::to_string)
            .collect()
    };
    let after = names(&more.turtle);
    assert!(names(&g.turtle).iter().all(|n| after.contains(n)));
}

#[cfg(feature = "shacl")]
#[test]
fn the_shapes_accept_and_reject_data() {
    let shapes = |ds: &Dataset| {
        let g = guards(ds, &QueryOptions::default()).unwrap();
        sparkles_shacl::Shapes::parse(&g.turtle, oxrdfio::RdfFormat::Turtle, None).unwrap()
    };
    let conforms = |data: &str| {
        let ds = dataset(UNIVERSITY);
        insert(&ds, data).unwrap();
        ds.validation()
            .shacl(&shapes(&ds), &Default::default())
            .unwrap()
            .conforms
    };
    // a lecturer is a professor by the class hierarchy in the data, and an int an integer
    assert!(conforms(
        ":c a :Course ; :taughtBy :p . :p a :Lecturer ; :age \"41\"^^xsd:int ."
    ));
    // one violation of each axiom
    for data in [
        // a literal is no individual to be taught by
        ":c a :Course ; :taughtBy \"Ada\" .",
        ":c a :Course .",
        ":c a :Course ; :taughtBy :p, :q . :p a :Professor . :q a :Professor .",
        ":c a :Course ; :taughtBy :p .",
        ":c :taughtBy :p . :p a :Professor .",
        ":c a :Course, :Student ; :taughtBy :p . :p a :Professor .",
        ":p :age \"old\" .",
    ] {
        assert!(!conforms(data), "{data}");
    }
}

#[cfg(feature = "shacl")]
#[test]
fn a_cardinality_counts_individuals_or_literals_and_not_both() {
    let shapes = ":Course a owl:Class ; rdfs:subClassOf
            [ a owl:Restriction ; owl:onProperty :taughtBy ;
              owl:minCardinality \"1\"^^xsd:nonNegativeInteger ] ,
            [ a owl:Restriction ; owl:onProperty :title ;
              owl:minCardinality \"1\"^^xsd:nonNegativeInteger ] .
        :taughtBy a owl:ObjectProperty . :title a owl:DatatypeProperty .";
    let conforms = |data: &str| {
        let ds = dataset(shapes);
        let g = guards(&ds, &QueryOptions::default()).unwrap();
        assert_eq!(g.unenforced, 0, "{:?}", g.listed);
        let shapes =
            sparkles_shacl::Shapes::parse(&g.turtle, oxrdfio::RdfFormat::Turtle, None).unwrap();
        insert(&ds, data).unwrap();
        ds.validation()
            .shacl(&shapes, &Default::default())
            .unwrap()
            .conforms
    };
    assert!(conforms(":c a :Course ; :taughtBy :p ; :title \"Logic\" ."));
    assert!(conforms(":c a :Course ; :taughtBy [] ; :title \"Logic\" ."));
    assert!(!conforms(
        ":c a :Course ; :taughtBy \"Ada\" ; :title \"Logic\" ."
    ));
    assert!(!conforms(":c a :Course ; :taughtBy :p ; :title :logic ."));
}

#[cfg(feature = "shacl")]
#[test]
fn an_installed_guard_rejects_a_write() {
    let ds = dataset(UNIVERSITY);
    let g = guards(&ds, &QueryOptions::default()).unwrap();
    let cfg = serde_json::json!({"mode": "reject", "shapes": {"inline": g.turtle}});
    ds.validation()
        .guard()
        .set_shacl(serde_json::from_value(cfg).unwrap())
        .unwrap();
    assert!(insert(&ds, ":c a :Course .").is_err());
    insert(&ds, ":c a :Course ; :taughtBy :p . :p a :Professor .").unwrap();
}

#[test]
fn a_request_is_refused_at_its_bounds() {
    let ds = dataset(UNIVERSITY);
    let run = |req: &OntologyRequest, g: &GuardRequest, opts: &QueryOptions| {
        ds.ontology().shacl_guards(req, g, opts).err().unwrap()
    };
    let (req, all, opts) = (
        OntologyRequest::default(),
        GuardRequest::default(),
        QueryOptions::default(),
    );
    let one = GuardRequest {
        max_shapes: 1,
        ..all
    };
    assert!(run(&req, &one, &opts).to_string().contains("maxShapes"));
    let inferred = OntologyRequest {
        inferences: true,
        ..req.clone()
    };
    assert!(
        run(&inferred, &all, &opts)
            .to_string()
            .contains("inferences")
    );
    let cancelled = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(run(&req, &all, &cancelled), Error::Cancelled));
}

#[test]
fn a_body_is_charged_and_can_be_stopped() {
    use super::super::wire;
    let ds = dataset(UNIVERSITY);
    let g = guards(&ds, &QueryOptions::default()).unwrap();
    let write = |opts: &QueryOptions| {
        wire::guards_body("d", &g, &OntologyRequest::default(), opts)
            .and_then(|b| b.into_bytes(opts))
    };
    let bytes = write(&QueryOptions::default()).unwrap();
    let j: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(j["shapes"], g.turtle);
    assert_eq!(j["unenforced"][0]["reason"], g.listed[0].reason);
    let tight = QueryOptions {
        max_memory_bytes: Some(g.held() + g.opened.request_bytes + g.turtle.len() as u64),
        ..Default::default()
    };
    let e = write(&tight).unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
    let cancelled = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(write(&cancelled), Err(Error::Cancelled)));
}

#[test]
fn a_large_axiom_is_named_under_the_memory_budget() {
    // the whole text of the axiom names its shape
    let names: String = (0..2000).map(|i| format!(" :Class{i}")).collect();
    let ds = dataset(&format!(
        "[] a owl:AllDisjointClasses ; owl:members ({names} ) ."
    ));
    let (mut refused, mut admitted) = (0, 0);
    for step in 0..18 {
        let opts = QueryOptions {
            max_memory_bytes: Some(1024 << step),
            ..Default::default()
        };
        match guards(&ds, &opts) {
            Ok(g) => {
                assert_eq!(g.shapes, 1);
                admitted += 1;
            }
            Err(e) => {
                assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
                assert_eq!(admitted, 0);
                refused += 1;
            }
        }
    }
    assert!(refused > 0 && admitted > 0);
}

#[test]
fn the_compilation_is_charged_to_the_request() {
    let mut body = String::new();
    for i in 0..400 {
        body.push_str(&format!(
            ":p{i} a owl:ObjectProperty, owl:FunctionalProperty ; rdfs:domain :C{i} . :C{i} a owl:Class .\n"
        ));
    }
    let ds = dataset(&body);
    // every budget admits the whole compilation or refuses it as a memory refusal
    let (mut refused, mut admitted) = (0, 0);
    for step in 0..24 {
        let opts = QueryOptions {
            max_memory_bytes: Some(1024 << step),
            ..Default::default()
        };
        match guards(&ds, &opts) {
            Ok(g) => {
                assert_eq!(g.shapes, 800);
                admitted += 1;
            }
            Err(e) => {
                assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
                assert_eq!(admitted, 0);
                refused += 1;
            }
        }
    }
    assert!(refused > 0 && admitted > 0);
}
