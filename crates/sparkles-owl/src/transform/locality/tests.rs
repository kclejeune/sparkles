use super::*;
use crate::classify::Classifier;
use crate::model::Class;
use std::cell::Cell;

fn read(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<http://e/#>)\nOntology(<http://e/o>\n{body}\n)"
    ))
    .unwrap()
    .axioms
    .into_iter()
    .collect()
}

fn iri(s: &str) -> String {
    format!("http://e/#{s}")
}

fn module<'a>(axioms: &'a [Axiom], seed: &[&str], kind: ModuleKind) -> Module<'a> {
    let given: Vec<&Axiom> = axioms.iter().collect();
    let seed: Vec<String> = seed.iter().map(|s| iri(s)).collect();
    let seed: Vec<&str> = seed.iter().map(String::as_str).collect();
    extract(&given, &seed, kind, None, &|| false, &|_| true).unwrap()
}

/// The axioms of the module in functional-style syntax without their prefix.
fn text(m: &Module<'_>) -> Vec<String> {
    let mut out: Vec<String> = m
        .axioms
        .iter()
        .map(|a| {
            crate::ofn::Renderer::default()
                .axiom(a)
                .replace("<http://e/#", ":")
                .replace('>', "")
        })
        .collect();
    out.sort();
    out
}

const TREE: &str = "
SubClassOf(:A :B)
SubClassOf(:B :C)
SubClassOf(:D :A)
SubClassOf(:X :Y)
";

#[test]
fn a_bottom_module_looks_up_and_a_top_module_down() {
    let axioms = read(TREE);
    assert_eq!(
        text(&module(&axioms, &["A"], ModuleKind::Bottom)),
        ["SubClassOf(:A :B)", "SubClassOf(:B :C)"]
    );
    assert_eq!(
        text(&module(&axioms, &["A"], ModuleKind::Top)),
        ["SubClassOf(:D :A)"]
    );
    // no axiom between other classes constrains one class alone
    assert!(module(&axioms, &["A"], ModuleKind::Star).axioms.is_empty());
    assert_eq!(
        text(&module(&axioms, &["A", "C"], ModuleKind::Star)),
        ["SubClassOf(:A :B)", "SubClassOf(:B :C)"]
    );
}

#[test]
fn a_module_keeps_the_declarations_and_annotations_of_its_axioms() {
    let axioms = read(
        "Declaration(Class(:A))
         Declaration(Class(:Alone))
         Declaration(Class(:X))
         SubClassOf(Annotation(<http://e/#note> \"kept\") :A :B)",
    );
    let m = module(&axioms, &["A", "Alone", "Missing"], ModuleKind::Bottom);
    assert_eq!(m.axioms.len(), 3, "{:?}", text(&m));
    assert!(m.axioms.iter().any(|a| !a.annotations.is_empty()));
    assert_eq!(
        m.signature,
        [iri("A"), iri("Alone"), iri("B"), iri("Missing")]
    );
    // a declared entity is known although no logical axiom names it
    assert_eq!(m.unknown, [iri("Missing")]);
}

#[test]
fn properties_and_individuals_seed_modules() {
    let axioms = read(
        "SubObjectPropertyOf(:r :s)
         ObjectPropertyDomain(:s :Dom)
         ObjectPropertyAssertion(:r :a :b)
         ClassAssertion(:K :a)
         SubClassOf(:Far :Away)",
    );
    let bottom = module(&axioms, &["r"], ModuleKind::Bottom);
    assert_eq!(bottom.axioms.len(), 4, "{:?}", text(&bottom));
    let star = module(&axioms, &["a", "Dom"], ModuleKind::Star);
    assert!(star.axioms.len() <= 4, "{:?}", text(&star));
    assert!(!text(&star).contains(&"SubClassOf(:Far :Away)".to_string()));
}

#[test]
fn an_undecided_axiom_stays_in_every_module() {
    let axioms = read(
        "DatatypeDefinition(:Small DatatypeRestriction(<http://www.w3.org/2001/XMLSchema#integer> <http://www.w3.org/2001/XMLSchema#maxInclusive> \"9\"^^<http://www.w3.org/2001/XMLSchema#integer>))
         SubClassOf(:X :Y)",
    );
    for kind in ModuleKind::ALL {
        assert_eq!(module(&axioms, &["A"], kind).axioms.len(), 1, "{kind:?}");
    }
}

/// The named subsumptions over the seed that a classification of `axioms` finds.
fn subsumptions(axioms: &[&Axiom], seed: &[&str]) -> Vec<(String, String)> {
    let mut k = Classifier::new();
    k.add(axioms.iter().copied());
    let t = k.classify(&Default::default()).unwrap().taxonomy;
    let mut out = Vec::new();
    for a in seed {
        for b in seed {
            let (x, y) = (Class::new(iri(a)), Class::new(iri(b)));
            if t.node_of(&x).is_some() && t.node_of(&y).is_some() && t.is_subclass(&x, &y) {
                out.push((a.to_string(), b.to_string()));
            }
        }
    }
    out
}

#[test]
fn modules_preserve_the_subsumptions_over_their_seed() {
    let axioms = read(
        "EquivalentClasses(:Nucleated ObjectIntersectionOf(:Cell ObjectSomeValuesFrom(:hasPart :Nucleus)))
         SubClassOf(:Eukaryote :Cell)
         SubClassOf(:Eukaryote ObjectSomeValuesFrom(:hasPart :BigNucleus))
         SubClassOf(:BigNucleus :Nucleus)
         SubClassOf(:Rock :Mineral)
         SubClassOf(:Bad :Cell)
         SubClassOf(:Bad :Rock)
         DisjointClasses(:Cell :Mineral)
         TransitiveObjectProperty(:hasPart)",
    );
    let all: Vec<&Axiom> = axioms.iter().collect();
    let names = [
        "Nucleated",
        "Cell",
        "Eukaryote",
        "Nucleus",
        "BigNucleus",
        "Rock",
        "Mineral",
        "Bad",
    ];
    for i in 0..names.len() {
        for j in i..names.len() {
            let seed = [names[i], names[j]];
            let want: Vec<_> = subsumptions(&all, &seed)
                .into_iter()
                .filter(|(a, b)| a != b)
                .collect();
            for kind in ModuleKind::ALL {
                let m = module(&axioms, &seed, kind);
                // a class that left the module is still a class to ask about
                let declared: Vec<Axiom> = seed
                    .iter()
                    .map(|s| Axiom::declaration(crate::model::Entity::Class(Class::new(iri(s)))))
                    .collect();
                let mut given = m.axioms.clone();
                given.extend(&declared);
                let got: Vec<_> = subsumptions(&given, &seed)
                    .into_iter()
                    .filter(|(a, b)| a != b)
                    .collect();
                assert_eq!(got, want, "{kind:?} {seed:?}");
            }
            let star = module(&axioms, &seed, ModuleKind::Star);
            for kind in [ModuleKind::Bottom, ModuleKind::Top] {
                let wide = module(&axioms, &seed, kind);
                assert!(star.axioms.iter().all(|a| wide.axioms.contains(a)));
            }
        }
    }
}

/// `count` axioms of which each alternating pass over the seed `S` removes only the last.
fn alternating(count: usize) -> Vec<Axiom> {
    let mut body = String::new();
    for i in 0..count {
        body.push_str(&match i % 2 {
            0 => format!("SubClassOf(:X{i} ObjectIntersectionOf(:S :X{}))\n", i + 1),
            _ => format!("SubClassOf(ObjectUnionOf(:S :X{}) :X{i})\n", i + 1),
        });
    }
    read(&body)
}

#[test]
fn a_star_module_is_extracted_until_no_pass_removes_an_axiom() {
    let axioms = alternating(20);
    let m = module(&axioms, &["S"], ModuleKind::Star);
    assert_eq!(text(&m), [""; 0]);
    assert_eq!(m.signature, [iri("S")]);
    // one removal a pass costs quadratic work, which the bound refuses and never cuts
    let axioms = alternating(4000);
    let given: Vec<&Axiom> = axioms.iter().collect();
    let s = iri("S");
    assert_eq!(
        extract(&given, &[&s], ModuleKind::Star, None, &|| false, &|_| true).unwrap_err(),
        ModuleError::Work
    );
}

#[test]
fn a_module_past_its_limit_is_refused_and_not_cut() {
    let axioms = read(TREE);
    let given: Vec<&Axiom> = axioms.iter().collect();
    let a = iri("A");
    let run = |limit| {
        extract(
            &given,
            &[a.as_str()],
            ModuleKind::Bottom,
            Some(limit),
            &|| false,
            &|_| true,
        )
    };
    assert_eq!(
        run(1).unwrap_err(),
        ModuleError::TooLarge {
            axioms: 2,
            limit: 1
        }
    );
    assert_eq!(run(2).unwrap().axioms.len(), 2);
}

#[test]
fn every_refused_admission_and_every_stop_ends_without_a_module() {
    let mut body = String::new();
    for i in 0..400 {
        body.push_str(&format!("SubClassOf(:C{i} :C{})\n", i + 1));
    }
    let axioms = read(&body);
    let given: Vec<&Axiom> = axioms.iter().collect();
    let (from, to) = (iri("C0"), iri("C400"));
    let seed = [from.as_str(), to.as_str()];
    for kind in ModuleKind::ALL {
        let peak = Cell::new(0);
        let polls = Cell::new(0usize);
        let m = extract(
            &given,
            &seed,
            kind,
            None,
            &|| {
                polls.set(polls.get() + 1);
                false
            },
            &|b| {
                peak.set(peak.get().max(b));
                true
            },
        )
        .unwrap();
        assert_eq!(m.axioms.len(), 400, "{kind:?}");
        assert!(m.bytes > 0 && m.bytes < peak.get());
        // a cap below the peak refuses wherever it falls
        for part in 0..16 {
            let cap = peak.get() * part / 16;
            assert_eq!(
                extract(&given, &seed, kind, None, &|| false, &|b| b <= cap).unwrap_err(),
                ModuleError::Memory,
                "{kind:?} {part}"
            );
        }
        assert!(polls.get() > 16, "{kind:?}: {}", polls.get());
        for part in 0..16 {
            let left = Cell::new(polls.get() * part / 16);
            let stop = || {
                let n = left.get();
                left.set(n.saturating_sub(1));
                n == 0
            };
            assert_eq!(
                extract(&given, &seed, kind, None, &stop, &|_| true).unwrap_err(),
                ModuleError::Stopped,
                "{kind:?} {part}"
            );
        }
    }
}

#[test]
fn a_kind_reads_back_from_its_name() {
    for kind in ModuleKind::ALL {
        assert_eq!(ModuleKind::parse(kind.name()), Some(kind));
        assert_eq!(ModuleKind::parse(&kind.name().to_uppercase()), Some(kind));
    }
    assert_eq!(ModuleKind::parse("botx"), None);
}
