use super::*;
use crate::Dataset;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const CHAIN: &str = ":Nucleus rdfs:subClassOf :Organelle ; rdfs:label \"nucleus\" .
    :Organelle rdfs:subClassOf :Component .
    :Component rdfs:subClassOf :Part .
    :Leaf rdfs:subClassOf :PlantPart ; rdfs:label \"leaf\" .
    :n1 a :Nucleus . :l1 a :Leaf .";

fn dataset(body: &str) -> Dataset {
    let ds = Dataset::memory();
    ds.update(&format!(
        "PREFIX : <http://ex.org/>
         PREFIX owl: <http://www.w3.org/2002/07/owl#>
         PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA {{ {body} }}"
    ))
    .unwrap();
    ds
}

fn ex(name: &str) -> String {
    format!("http://ex.org/{name}")
}

fn seed(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| ex(n)).collect()
}

fn request(names: &[&str], kind: ModuleKind) -> ModuleRequest {
    ModuleRequest {
        seed: seed(names),
        kind,
        ..Default::default()
    }
}

fn module(ds: &Dataset, m: &ModuleRequest) -> ModuleAnswer {
    ds.ontology()
        .module(&OntologyRequest::default(), m, &QueryOptions::default())
        .unwrap()
}

fn refusal(ds: &Dataset, m: &ModuleRequest, opts: &QueryOptions) -> Error {
    ds.ontology()
        .module(&OntologyRequest::default(), m, opts)
        .err()
        .unwrap()
}

/// The logical axioms and annotation assertions of a module without the example prefix.
fn text(m: &ModuleAnswer) -> Vec<String> {
    let mut out: Vec<String> = m
        .axioms
        .iter()
        .filter(|a| !matches!(a.kind, AxiomKind::Declaration(_)))
        .map(|a| {
            a.to_string()
                .replace("<http://ex.org/", ":")
                .replace('>', "")
        })
        .collect();
    out.sort();
    out
}

#[test]
fn the_module_kinds_cut_the_terminology_around_the_seed() {
    let ds = dataset(CHAIN);
    let terms = |names: &[&str], kind| {
        let m = module(
            &ds,
            &ModuleRequest {
                assertions: false,
                ..request(names, kind)
            },
        );
        assert_eq!(m.total, 4);
        assert_eq!(m.unmapped, 0);
        assert!(m.unknown.is_empty());
        assert_eq!(m.logical, text(&m).len());
        text(&m)
    };
    let chain = [
        "SubClassOf(:Component :Part)",
        "SubClassOf(:Nucleus :Organelle)",
        "SubClassOf(:Organelle :Component)",
    ];
    assert_eq!(terms(&["Nucleus"], ModuleKind::Bottom), chain);
    assert!(terms(&["Nucleus"], ModuleKind::Top).is_empty());
    assert_eq!(terms(&["Part"], ModuleKind::Top), chain);
    assert!(terms(&["Part"], ModuleKind::Bottom).is_empty());
    // neither end of the chain alone says anything about itself, and both together do
    assert!(terms(&["Nucleus"], ModuleKind::Star).is_empty());
    assert_eq!(terms(&["Nucleus", "Part"], ModuleKind::Star), chain);
}

#[test]
fn a_module_reads_the_assertions_and_annotations_it_is_asked_for() {
    let ds = dataset(CHAIN);
    let mut m = request(&["Nucleus", "n1"], ModuleKind::Star);
    let with = module(&ds, &m);
    assert_eq!(with.total, 6);
    assert_eq!(text(&with), ["ClassAssertion(:Nucleus :n1)"]);
    m.assertions = false;
    assert!(text(&module(&ds, &m)).is_empty());
    m.assertions = true;
    m.annotations = true;
    let labelled = module(&ds, &m);
    let lines = text(&labelled);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("nucleus"), "{lines:?}");
    // an annotation is not a logical axiom
    assert_eq!(labelled.logical, 1);
}

#[test]
fn a_module_of_the_terminology_holds_no_assertion_however_it_is_written() {
    let reified = "[] a owl:Axiom ; owl:annotatedSource :n1 ;
        owl:annotatedProperty <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> ;
        owl:annotatedTarget :Nucleus ; rdfs:comment \"seen\" .";
    let expression = ":n1 a [ a owl:Class ; owl:complementOf :Leaf ] .";
    let asserted = |m: &ModuleAnswer| {
        let own = |a: &&Axiom| a.axiom_type().is_assertion();
        m.axioms.iter().filter(own).count()
    };
    for (more, assertions) in [("", 1), (reified, 1), (expression, 2)] {
        let ds = dataset(&format!("{CHAIN} {more}"));
        let mut m = request(&["Nucleus", "n1", "Leaf"], ModuleKind::Bottom);
        m.assertions = false;
        let terms = module(&ds, &m);
        assert_eq!((terms.total, asserted(&terms)), (4, 0), "{more}");
        assert_eq!(terms.logical, 4, "{more}: {:?}", text(&terms));
        m.assertions = true;
        let all = module(&ds, &m);
        // the ontology also has the type of l1
        assert_eq!(all.total, 5 + assertions, "{more}");
        assert!(asserted(&all) >= assertions, "{more}: {:?}", text(&all));
    }
}

#[test]
fn a_body_is_charged_and_can_be_stopped() {
    use super::super::wire;
    let mut body = String::new();
    for i in 0..2000 {
        body.push_str(&format!(":C{i} rdfs:subClassOf :C{} . ", i + 1));
    }
    let ds = dataset(&body);
    let answer = module(&ds, &request(&["C0", "C2000"], ModuleKind::Star));
    let (req, r) = (OntologyRequest::default(), wire::renderer(&ds));
    let write = |opts: &QueryOptions| wire::module_body("d", &answer, &req, &r, opts);
    let free = QueryOptions::default();
    let j = write(&free).unwrap().into_json();
    let rows = j["axioms"].as_array().unwrap();
    assert_eq!(rows.len(), answer.axioms.len());
    for (row, a) in rows.iter().zip(&answer.axioms) {
        assert_eq!(*row, wire::axiom_json(a, None, &r));
    }
    let bytes = write(&free).unwrap().into_bytes(&free).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
        j
    );

    // the answer is held beside its body, whose rows alone take more than their text
    let held = answer.held() + answer.opened.request_bytes;
    let (mut refused, mut admitted) = (0, 0);
    for more in [0, 4096, bytes.len() as u64, 64 << 20] {
        let opts = QueryOptions {
            max_memory_bytes: Some(held + more),
            ..Default::default()
        };
        match write(&opts).and_then(|b| b.into_bytes(&opts)) {
            Ok(b) => {
                assert_eq!(b, bytes);
                admitted += 1;
            }
            Err(e) => {
                assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
                refused += 1;
            }
        }
    }
    assert_eq!((refused, admitted), (3, 1));
    let cancelled = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(write(&cancelled).err(), Some(Error::Cancelled)));
    let e = write(&free).unwrap().into_bytes(&cancelled).unwrap_err();
    assert!(matches!(e, Error::Cancelled), "{e}");
}

#[test]
fn the_declared_individuals_are_charged_as_they_are_listed() {
    let mut body = String::new();
    for i in 0..3000 {
        body.push_str(&format!(":i{i} a owl:NamedIndividual . "));
    }
    let ds = dataset(&body);
    let opts = QueryOptions::default();
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts)
        .unwrap();
    let list = |limit| {
        let work: Working = Arc::new(parking_lot::Mutex::new(
            crate::reasoning::memory::Memory::new(limit, None),
        ));
        individual_axioms(&o, &mut Unmapped::default(), &opts, &work)
    };
    let axioms = list(None).unwrap();
    assert_eq!(axioms.len(), 3000);
    assert!(axioms.is_sorted());
    // the list of the names passes this budget before the first axiom is made
    let e = list(Some(4096)).unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
}

#[test]
fn a_declared_individual_is_charged_by_the_length_of_its_name() {
    let long = ex(&"i".repeat(100_000));
    let ds = dataset(&format!(
        "<{long}> a owl:NamedIndividual . :short a owl:NamedIndividual ."
    ));
    let opts = QueryOptions::default();
    let o = ds
        .ontology()
        .open(&OntologyRequest::default(), &opts)
        .unwrap();
    let list = |limit| {
        let work: Working = Arc::new(parking_lot::Mutex::new(
            crate::reasoning::memory::Memory::new(limit, None),
        ));
        let axioms = individual_axioms(&o, &mut Unmapped::default(), &opts, &work);
        let held = work.lock().bytes();
        (axioms, held)
    };
    let (axioms, held) = list(None);
    let axioms = axioms.unwrap();
    assert_eq!(axioms.len(), 2);
    // what is admitted before the copies is what the assertions take
    let expected: Working = Arc::new(parking_lot::Mutex::new(
        crate::reasoning::memory::Memory::new(None, None),
    ));
    for a in &axioms {
        stage_assertion(&expected, a).unwrap();
        stage_axioms(&expected, 1).unwrap();
    }
    assert_eq!(held, expected.lock().bytes());

    let (refused, held) = list(Some(100_000));
    let e = refused.unwrap_err();
    assert!(matches!(e, Error::BudgetExceeded(_)), "{e}");
    assert!(held < 100_000, "{held}");
}

#[test]
fn a_module_names_what_it_cannot_cover() {
    // a SWRL predicate declared an annotation property leaves a triple without an axiom
    let ds = dataset(&format!(
        "{CHAIN} <http://www.w3.org/2003/11/swrl#body> a owl:AnnotationProperty .
         :rule <http://www.w3.org/2003/11/swrl#body> <http://www.w3.org/1999/02/22-rdf-syntax-ns#nil> ."
    ));
    let m = module(&ds, &request(&["Nucleus", "Absent"], ModuleKind::Star));
    assert_eq!(m.unknown, [ex("Absent")]);
    assert!(m.signature.contains(&ex("Nucleus")), "{:?}", m.signature);
    assert_eq!(m.unmapped, 1);
}

#[test]
fn a_module_is_refused_and_never_cut() {
    let ds = dataset(CHAIN);
    let opts = QueryOptions::default();
    let whole = request(&["Nucleus", "Part"], ModuleKind::Star);
    let size = module(&ds, &whole).axioms.len();
    let fits = ModuleRequest {
        max_axioms: size,
        ..whole.clone()
    };
    assert_eq!(module(&ds, &fits).axioms.len(), size);
    let short = ModuleRequest {
        max_axioms: size - 1,
        ..whole.clone()
    };
    let e = refusal(&ds, &short, &opts).to_string();
    assert!(e.contains("maxAxioms"), "{e}");
    // the annotations count towards the limit too
    let labelled = ModuleRequest {
        annotations: true,
        ..fits
    };
    let e = refusal(&ds, &labelled, &opts).to_string();
    assert!(e.contains("annotations"), "{e}");
    for seed in [Vec::new(), vec![String::new()]] {
        let e = refusal(
            &ds,
            &ModuleRequest {
                seed,
                ..Default::default()
            },
            &opts,
        );
        assert!(e.to_string().contains("seed"), "{e}");
    }
    let many = ModuleRequest {
        seed: (0..=MAX_SEED).map(|i| ex(&i.to_string())).collect(),
        ..Default::default()
    };
    assert!(refusal(&ds, &many, &opts).to_string().contains("at most"));
    // inferred axioms would carry entailments of axioms outside the module
    let inferred = OntologyRequest {
        inferences: true,
        ..Default::default()
    };
    let e = ds
        .ontology()
        .module(&inferred, &whole, &opts)
        .err()
        .unwrap();
    assert!(e.to_string().contains("inferences"), "{e}");
}

#[test]
fn a_module_is_admitted_and_can_be_stopped() {
    let mut body = String::new();
    for i in 0..2000 {
        body.push_str(&format!(":C{i} rdfs:subClassOf :C{} . ", i + 1));
    }
    let ds = dataset(&body);
    let m = request(&["C0", "C2000"], ModuleKind::Star);
    assert_eq!(module(&ds, &m).logical, 2000);

    let pool = crate::sparql::pool::QueryPool::new(256 << 20);
    let pooled = QueryOptions {
        pool: Some(pool.clone()),
        ..Default::default()
    };
    let answer = ds
        .ontology()
        .module(&OntologyRequest::default(), &m, &pooled)
        .unwrap();
    assert!(pool.granted() > 0, "the answer keeps its charge");
    drop(answer);
    assert_eq!(pool.granted(), 0);

    // every budget either admits the whole module or refuses it as a memory refusal
    let mut refused = 0;
    for shift in 8..28 {
        let tight = QueryOptions {
            max_memory_bytes: Some(1 << shift),
            ..Default::default()
        };
        match ds
            .ontology()
            .module(&OntologyRequest::default(), &m, &tight)
        {
            Ok(a) => assert_eq!(a.logical, 2000),
            Err(Error::BudgetExceeded(b)) => {
                assert_eq!(b.kind, crate::BudgetKind::Memory);
                refused += 1;
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert!(refused > 0);

    let cancelled = QueryOptions {
        cancel: Some(Arc::new(AtomicBool::new(true))),
        ..Default::default()
    };
    assert!(matches!(refusal(&ds, &m, &cancelled), Error::Cancelled));
    // a stop at any later poll ends the run too, until one comes after the last poll
    let polled = |after: usize, polls: Arc<AtomicUsize>| QueryOptions {
        cancellation: Some(crate::task::Cancellation::from_check(move || {
            polls.fetch_add(1, Ordering::Relaxed) >= after
        })),
        ..Default::default()
    };
    let polls = Arc::new(AtomicUsize::new(0));
    ds.ontology()
        .module(
            &OntologyRequest::default(),
            &m,
            &polled(usize::MAX, polls.clone()),
        )
        .unwrap();
    let all = polls.load(Ordering::Relaxed);
    assert!(all > 8, "{all} polls");
    for k in 0..8 {
        let opts = polled(all * k / 8, Arc::default());
        assert!(
            matches!(refusal(&ds, &m, &opts), Error::Cancelled),
            "poll {k}"
        );
    }
}

#[test]
fn an_evaluation_counts_what_each_slice_keeps() {
    let ds = dataset(CHAIN);
    let evaluate = |slice: Option<&[Axiom]>| {
        ds.ontology()
            .evaluate_slices(
                &OntologyRequest::default(),
                &seed(&["Nucleus", "Part", "n1"]),
                slice,
                &QueryOptions::default(),
            )
            .unwrap()
    };
    let e = evaluate(None);
    // Nucleus is a Part, and n1 is a Nucleus and so a Part
    assert_eq!(e.entailments, 3);
    assert!(e.complete);
    let names: Vec<&str> = e.slices.iter().map(|s| s.name).collect();
    assert_eq!(names, ["bot", "top", "star", "neighborhood"]);
    for s in &e.slices[..3] {
        assert_eq!((s.kept, s.lost, s.extra), (3, 0, 0), "{s:?}");
        assert!(s.missing.is_empty() && s.complete, "{s:?}");
    }
    // the axioms next to the seed miss the middle of the chain
    let near = &e.slices[3];
    assert_eq!((near.kept, near.lost), (1, 2), "{near:?}");
    assert!(
        near.missing
            .contains(&"SubClassOf(<http://ex.org/Nucleus> <http://ex.org/Part>)".to_string()),
        "{near:?}"
    );
    let text: usize = near.missing.iter().map(String::len).sum();
    assert!(e.held() >= text as u64, "the evaluation keeps their charge");

    // a slice of another strategy, with an axiom the ontology lacks
    let other = dataset(":Part rdfs:subClassOf :Nucleus .");
    let slice = other
        .ontology()
        .open(&OntologyRequest::default(), &QueryOptions::default())
        .unwrap()
        .logical_axioms(&QueryOptions::default())
        .unwrap();
    let e = evaluate(Some(&slice));
    let given = e.slices.last().unwrap();
    assert_eq!(given.name, "given");
    assert_eq!(
        (given.kept, given.lost, given.extra),
        (0, 3, 1),
        "{given:?}"
    );
}

#[test]
fn an_evaluation_is_admitted_and_can_be_stopped() {
    let ds = dataset(CHAIN);
    let run = |opts: &QueryOptions| {
        ds.ontology()
            .evaluate_slices(
                &OntologyRequest::default(),
                &seed(&["Nucleus", "Part"]),
                None,
                opts,
            )
            .err()
            .unwrap()
    };
    assert!(matches!(
        run(&QueryOptions {
            max_memory_bytes: Some(1024),
            ..Default::default()
        }),
        Error::BudgetExceeded(_)
    ));
    assert!(matches!(
        run(&QueryOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..Default::default()
        }),
        Error::Cancelled
    ));
}
