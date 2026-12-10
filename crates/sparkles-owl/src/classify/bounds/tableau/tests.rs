use super::*;

fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:t:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Prefix(xsd:=<http://www.w3.org/2001/XMLSchema#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:t:{n}"))
}

/// Runs `f` with a scratch that admits a quarter of a gibibyte.
fn scratch<T>(f: impl FnOnce(&Scratch<'_>) -> T) -> T {
    let limits = Limits::default();
    let admit = |n: usize| n <= 1 << 28;
    let meter = Meter::new(Some(&admit));
    let s = Scratch {
        meter: &meter,
        limits: &limits,
        work: Cell::new(0),
    };
    f(&s)
}

/// Whether the tableau proves `sub ⊑ sup` in `body`, or `None` outside the fragment.
fn entails(body: &str, sub: &str, sup: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(sub))?), s)
            .unwrap();
        let b = kb
            .intern(Con::Not(*kb.atom_of.get(&class(sup))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        let sat = test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s).unwrap()?;
        Some(!sat)
    })
}

/// Whether `name` is satisfiable in `body`.
fn satisfiable(body: &str, name: &str) -> Option<bool> {
    let axioms = ontology(body);
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    scratch(|s| {
        let mut kb = Kb::read(&rows, s).unwrap()?;
        let a = kb
            .intern(Con::Atom(*kb.atom_of.get(&class(name))?), s)
            .unwrap();
        let mut work = WORK;
        let mut atoms = Vec::new();
        test(&mut kb, &[a], &mut atoms, &mut work, &mut 0, s).unwrap()
    })
}

#[test]
fn a_union_and_a_universal_restriction_give_a_subsumption() {
    let body = "SubClassOf(:A ObjectUnionOf(:B :C)) SubClassOf(:B :D) SubClassOf(:C :D)
        SubClassOf(:E ObjectSomeValuesFrom(:r :A))
        SubClassOf(ObjectSomeValuesFrom(:r :D) :F)
        EquivalentClasses(:G ObjectIntersectionOf(:E ObjectAllValuesFrom(:r :H)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :H)) :K)";
    assert_eq!(entails(body, "A", "D"), Some(true));
    assert_eq!(entails(body, "E", "F"), Some(true));
    assert_eq!(entails(body, "G", "K"), Some(true));
    assert_eq!(entails(body, "E", "K"), Some(false));
    assert_eq!(entails(body, "A", "B"), Some(false));
}

#[test]
fn a_universal_restriction_on_the_left_is_decided() {
    // an element without a successor over `r` has every universal restriction over it
    let body = "EquivalentClasses(:Leaf ObjectAllValuesFrom(:r owl:Nothing))
        EquivalentClasses(:Good ObjectAllValuesFrom(:r :P))
        SubClassOf(:X ObjectIntersectionOf(:Y ObjectAllValuesFrom(:r ObjectIntersectionOf(:P :Q))))";
    assert_eq!(entails(body, "Leaf", "Good"), Some(true));
    assert_eq!(entails(body, "X", "Good"), Some(true));
    assert_eq!(entails(body, "Good", "Leaf"), Some(false));
}

#[test]
fn inverse_and_transitive_properties_propagate() {
    let body = "InverseObjectProperties(:part :partOf) TransitiveObjectProperty(:part)
        SubObjectPropertyOf(:direct :part)
        SubClassOf(:Whole ObjectAllValuesFrom(:part :Piece))
        SubClassOf(:A ObjectSomeValuesFrom(:partOf ObjectSomeValuesFrom(:partOf :Whole)))
        SubClassOf(:B ObjectSomeValuesFrom(:direct ObjectSomeValuesFrom(:direct :T)))
        SubClassOf(ObjectSomeValuesFrom(:part :T) :HasT)
        SubClassOf(:C ObjectSomeValuesFrom(ObjectInverseOf(:direct) :Whole))";
    assert_eq!(entails(body, "A", "Piece"), Some(true));
    assert_eq!(entails(body, "B", "HasT"), Some(true));
    assert_eq!(entails(body, "C", "Piece"), Some(true));
    assert_eq!(entails(body, "B", "Piece"), Some(false));
}

#[test]
fn number_restrictions_merge_and_clash() {
    let body = "SubClassOf(:A ObjectIntersectionOf(ObjectSomeValuesFrom(:r :B) ObjectSomeValuesFrom(:r :C)
            ObjectMaxCardinality(1 :r)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Both)
        DisjointClasses(:B :D)
        SubClassOf(:E ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :D)))
        SubClassOf(:F ObjectIntersectionOf(ObjectMinCardinality(3 :r :B) ObjectMaxCardinality(2 :r)))
        SubClassOf(:G ObjectIntersectionOf(ObjectExactCardinality(2 :r :B) ObjectSomeValuesFrom(:r :C)
            ObjectAllValuesFrom(:r ObjectUnionOf(:B :P))))
        SubClassOf(:H ObjectIntersectionOf(ObjectMinCardinality(2 :r :B) ObjectMaxCardinality(2 :r)
            ObjectSomeValuesFrom(:r :C)))
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:B :C)) :Both)";
    assert_eq!(entails(body, "A", "Both"), Some(true));
    assert_eq!(satisfiable(body, "E"), Some(false));
    assert_eq!(satisfiable(body, "F"), Some(false));
    assert_eq!(satisfiable(body, "G"), Some(true));
    assert_eq!(entails(body, "G", "Both"), Some(false));
    assert_eq!(entails(body, "H", "Both"), Some(true));
}

#[test]
fn a_functional_inverse_merges_a_successor_into_the_parent() {
    let body = "InverseObjectProperties(:life :lifeOf) FunctionalObjectProperty(:lifeOf)
        SubClassOf(:Being ObjectSomeValuesFrom(:life :Life))
        SubClassOf(:Life ObjectSomeValuesFrom(:lifeOf :Owner))
        SubClassOf(:Owner :Marked)";
    // the life's owner is the being itself
    assert_eq!(entails(body, "Being", "Marked"), Some(true));
    assert_eq!(entails(body, "Life", "Marked"), Some(false));
}

#[test]
fn a_cycle_is_blocked() {
    // every `A` has a successor that sends `B` back to it
    let body = "InverseObjectProperties(:r :s)
        SubClassOf(:A ObjectSomeValuesFrom(:r :A))
        SubClassOf(:A ObjectAllValuesFrom(:s :B))
        SubClassOf(:B ObjectAllValuesFrom(:s ObjectUnionOf(:C :D)))
        SubClassOf(:Start ObjectIntersectionOf(:A ObjectComplementOf(:B)))
        SubClassOf(:Free ObjectSomeValuesFrom(:r :Free))
        SubClassOf(:Free ObjectAllValuesFrom(:r ObjectUnionOf(:C :D)))";
    assert_eq!(satisfiable(body, "A"), Some(true));
    assert_eq!(satisfiable(body, "Start"), Some(false));
    assert_eq!(entails(body, "A", "B"), Some(true));
    assert_eq!(satisfiable(body, "Free"), Some(true));
    assert_eq!(entails(body, "Free", "C"), Some(false));
    // the first element of a chain is reached from nothing, so nothing is sent to it
    let more = format!("{body} SubClassOf(:Loop ObjectSomeValuesFrom(:s :A))");
    assert_eq!(entails(&more, "Loop", "B"), Some(false));
    assert_eq!(entails(&more, "Loop", "C"), Some(false));
}

#[test]
fn constructs_outside_the_fragment_decline() {
    for body in [
        "TransitiveObjectProperty(:r) SubClassOf(:A ObjectHasSelf(:r))",
        "SubObjectPropertyOf(ObjectPropertyChain(:r :s :r) :s) SubClassOf(:A :B)",
        "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) SubObjectPropertyOf(ObjectPropertyChain(:r :q) :p) SubClassOf(:A :B)",
        "SubClassOf(:A ObjectOneOf(:i))",
        "TransitiveObjectProperty(:r) SubClassOf(:A ObjectMaxCardinality(1 :r))",
        "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) SubClassOf(:A ObjectMaxCardinality(1 :r))",
        "SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))",
        "ClassAssertion(:A :i)",
    ] {
        assert_eq!(satisfiable(body, "A"), None, "{body}");
    }
}

#[test]
fn sriq_reflexive_irreflexive_asymmetric_self_and_chains() {
    let body = "
        ReflexiveObjectProperty(:refl)
        SubClassOf(:A ObjectAllValuesFrom(:refl :B))
        IrreflexiveObjectProperty(:irref)
        SubClassOf(:BadSelf ObjectHasSelf(:irref))
        AsymmetricObjectProperty(:asym)
        SymmetricObjectProperty(:sym)
        SubObjectPropertyOf(:sym :asym)
        SubClassOf(:BadAsym ObjectSomeValuesFrom(:sym :X))
        SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
        SubClassOf(:ChainSrc ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:q :Target)))
        SubClassOf(ObjectSomeValuesFrom(:r :Target) :ChainHit)
        SubObjectPropertyOf(ObjectPropertyChain(:s :t) :t)
        SubObjectPropertyOf(ObjectPropertyChain(:t :s) :t)
        SubClassOf(:TwoSide ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:t ObjectSomeValuesFrom(:s :Leaf))))
        SubClassOf(ObjectSomeValuesFrom(:t :Leaf) :TwoSideHit)
        SubClassOf(:HasS ObjectIntersectionOf(ObjectHasSelf(:s1) ObjectAllValuesFrom(:s1 :GotSelf)))
        SubClassOf(:MergeSelf ObjectIntersectionOf(ObjectHasSelf(:m) ObjectSomeValuesFrom(:m :Other) ObjectMaxCardinality(1 :m)))
    ";
    assert_eq!(entails(body, "A", "B"), Some(true));
    assert_eq!(satisfiable(body, "BadSelf"), Some(false));
    assert_eq!(satisfiable(body, "BadAsym"), Some(false));
    assert_eq!(entails(body, "ChainSrc", "ChainHit"), Some(true));
    assert_eq!(entails(body, "TwoSide", "TwoSideHit"), Some(true));
    assert_eq!(entails(body, "HasS", "GotSelf"), Some(true));
    assert_eq!(entails(body, "MergeSelf", "Other"), Some(true));
}

#[test]
fn disjoint_reflexive_roles_make_the_module_unsatisfiable() {
    for reflexivity in [
        "ReflexiveObjectProperty(:r) ReflexiveObjectProperty(:s)",
        "ReflexiveObjectProperty(:p) SubObjectPropertyOf(:p :r) SubObjectPropertyOf(:p :s)",
    ] {
        let body = format!("{reflexivity} DisjointObjectProperties(:r :s) SubClassOf(:A :B)");
        assert_eq!(satisfiable(&body, "A"), Some(false));
    }
}

#[test]
fn transitive_subproperty_under_chain_component_propagates() {
    let body = "
        TransitiveObjectProperty(:q)
        SubObjectPropertyOf(:q :s)
        SubObjectPropertyOf(ObjectPropertyChain(:s :t) :r)
        SubClassOf(:A ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:t :D))))
        SubClassOf(ObjectSomeValuesFrom(:r :D) :E)
        SubClassOf(:A2 ObjectSomeValuesFrom(:q ObjectSomeValuesFrom(:t :D)))
    ";
    assert_eq!(entails(body, "A2", "E"), Some(true));
    assert_eq!(entails(body, "A", "E"), Some(true));
}

#[test]
fn build_nfas_respects_memory_and_work_limits() {
    use std::fmt::Write;
    let mut plain_body = String::new();
    for i in 0..800 {
        write!(plain_body, "Declaration(ObjectProperty(:p{i})) ").unwrap();
    }
    let plain_axioms = ontology(&plain_body);
    let plain_rows: Vec<&K> = plain_axioms.iter().map(|a| &a.kind).collect();
    let plain_peak = {
        let limits = Limits::default();
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut kb = Kb::read(&plain_rows, &s).unwrap().expect("plain read");
        kb.mem.free(&s);
        assert_eq!(meter.live(), 0);
        meter.peak()
    };

    let chained_body =
        format!("{plain_body} SubObjectPropertyOf(ObjectPropertyChain(:p0 :p1) :p2)");
    let chained_axioms = ontology(&chained_body);
    let chained_rows: Vec<&K> = chained_axioms.iter().map(|a| &a.kind).collect();

    // Tight memory limit: enough for entity/hierarchy collection, too small for `p_reach`
    // (`800 * 800 = 640_000` bytes) in `build_nfas`.
    let cap = plain_peak + 128 * 1024;
    {
        let limits = Limits::default();
        let admit = |n: usize| n <= cap;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let err = Kb::read(&chained_rows, &s).err();
        assert!(
            matches!(err, Some(Error::Memory { .. })),
            "expected Memory decline in build_nfas, got {err:?}"
        );
        assert_eq!(meter.live(), 0);
        assert!(meter.peak() <= cap);
    }

    // Tight work budget: passes entity/property collection, trips `s.spend` in `build_nfas`.
    {
        let limits = Limits::default();
        let admit = |n: usize| n <= 1 << 28;
        let meter = Meter::new(Some(&admit));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(ROW_WORK.saturating_sub(4_000)),
        };
        assert!(Kb::read(&chained_rows, &s).unwrap().is_none());
        assert_eq!(meter.live(), 0);
    }
}

#[test]
fn settle_frees_meter_on_early_return_and_accounts_proved_once() {
    // Module proves `A ⊑ B`, while `C` is unsatisfiable; an inconsistent module with
    // `top = true` exits early with `Ok(None)`.
    let unsat_body = "
        Declaration(Class(:A)) Declaration(Class(:B))
        SubClassOf(owl:Thing :A)
        SubClassOf(:A :B)
        DisjointClasses(:A :B)
    ";
    let unsat_axioms = ontology(unsat_body);
    let unsat_rows: Vec<&K> = unsat_axioms.iter().map(|a| &a.kind).collect();
    let empty_tax = Saturation::new()
        .classify(&[], None, &Limits::default())
        .unwrap()
        .taxonomy;
    scratch(|s| {
        let rows = closure(&empty_tax, false, s).unwrap().unwrap();
        let mark = s.meter.live();
        assert!(
            settle(&unsat_rows, &[], true, &empty_tax, &rows, s)
                .unwrap()
                .is_none()
        );
        assert_eq!(s.meter.live(), mark);
    });

    // Normal settle proves `A ⊑ D` and leaves exactly `vec_bytes + heap` on the meter.
    let body = "
        SubClassOf(:A ObjectUnionOf(:B :C))
        SubClassOf(:B :D)
        SubClassOf(:C :D)
    ";
    let axioms = ontology(body);
    let mod_rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let decls = ontology(
        "Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C)) Declaration(Class(:D))",
    );
    let decl_rows: Vec<&K> = decls.iter().map(|a| &a.kind).collect();
    let low_tax = Saturation::new()
        .classify(&decl_rows, None, &Limits::default())
        .unwrap()
        .taxonomy;
    let a = class("A");
    let seed = [&a];
    scratch(|s| {
        let rows = closure(&low_tax, false, s).unwrap().unwrap();
        let mark = s.meter.live();
        let (proved, _) = settle(&mod_rows, &seed, false, &low_tax, &rows, s)
            .unwrap()
            .expect("settled");
        assert!(!proved.is_empty());
        assert_eq!(s.meter.live(), mark + vec_bytes(&proved) + heap(&proved));
    });
}

#[test]
fn sriq_datatypes_clash_and_entail() {
    let body = "
        FunctionalDataProperty(:val)
        SubClassOf(:Str DataSomeValuesFrom(:val xsd:string))
        SubClassOf(:Int DataSomeValuesFrom(:val xsd:integer))
        SubClassOf(:Both ObjectIntersectionOf(:Str :Int))
        SubClassOf(:OnlyInt DataAllValuesFrom(:val xsd:integer))
        SubClassOf(:StrOnlyInt ObjectIntersectionOf(:Str :OnlyInt))
        SubClassOf(:TrueVal DataHasValue(:val \"true\"^^xsd:boolean))
        SubClassOf(:FalseVal DataHasValue(:val \"false\"^^xsd:boolean))
        SubClassOf(:BothBool ObjectIntersectionOf(:TrueVal :FalseVal))
        SubClassOf(:Ok ObjectIntersectionOf(:Int :OnlyInt))
    ";
    assert_eq!(satisfiable(body, "Both"), Some(false));
    assert_eq!(satisfiable(body, "StrOnlyInt"), Some(false));
    assert_eq!(satisfiable(body, "BothBool"), Some(false));
    assert_eq!(satisfiable(body, "Ok"), Some(true));
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

const CLASSES: usize = 6;

/// A property for a restriction: `t` is transitive and stays out of number restrictions.
fn property(rng: &mut Rng, counted: bool) -> String {
    let names = if counted { 3 } else { 4 };
    let p = [":p", ":q", ":f", ":t"][rng.below(names)];
    if rng.chance(25) {
        format!("ObjectInverseOf({p})")
    } else {
        p.to_string()
    }
}

fn name(rng: &mut Rng) -> String {
    format!(":C{}", rng.below(CLASSES))
}

fn expression(rng: &mut Rng, depth: usize) -> String {
    if depth == 0 || rng.chance(30) {
        return if rng.chance(15) {
            format!("ObjectComplementOf({})", name(rng))
        } else {
            name(rng)
        };
    }
    let inner = |rng: &mut Rng| expression(rng, depth - 1);
    match rng.below(9) {
        0 => format!("ObjectIntersectionOf({} {})", inner(rng), inner(rng)),
        1 | 2 => format!("ObjectUnionOf({} {})", inner(rng), inner(rng)),
        3 | 4 => format!(
            "ObjectSomeValuesFrom({} {})",
            property(rng, false),
            inner(rng)
        ),
        5 | 6 => format!(
            "ObjectAllValuesFrom({} {})",
            property(rng, false),
            inner(rng)
        ),
        7 => format!(
            "ObjectMinCardinality({} {} {})",
            2 + rng.below(2),
            property(rng, true),
            inner(rng)
        ),
        _ => {
            let n = 1 + rng.below(2);
            let p = property(rng, true);
            match rng.below(3) {
                0 => format!("ObjectMaxCardinality({n} {p})"),
                1 => format!("ObjectMaxCardinality({n} {p} {})", inner(rng)),
                _ => format!("ObjectExactCardinality({n} {p} {})", inner(rng)),
            }
        }
    }
}

/// A small terminology of SHIQ in functional-style syntax.
fn terminology(seed: u64) -> String {
    use std::fmt::Write;
    let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x5851_F42D);
    let mut body = String::from("TransitiveObjectProperty(:t) ");
    for i in 0..CLASSES {
        write!(body, "Declaration(Class(:C{i})) ").unwrap();
    }
    if rng.chance(50) {
        body.push_str("SubObjectPropertyOf(:p :q) ");
    }
    if rng.chance(40) {
        body.push_str("InverseObjectProperties(:p :f) ");
    }
    if rng.chance(40) {
        body.push_str("FunctionalObjectProperty(:f) ");
    }
    if rng.chance(20) {
        body.push_str("InverseFunctionalObjectProperty(:q) ");
    }
    if rng.chance(30) {
        body.push_str("SubObjectPropertyOf(:q :t) ");
    }
    if rng.chance(20) {
        body.push_str("SymmetricObjectProperty(:q) ");
    }
    for _ in 0..4 + rng.below(6) {
        let left = match rng.below(10) {
            0 => format!(
                "ObjectIntersectionOf({} {})",
                name(&mut rng),
                name(&mut rng)
            ),
            1 => format!(
                "ObjectSomeValuesFrom({} {})",
                property(&mut rng, false),
                name(&mut rng)
            ),
            2 => format!(
                "ObjectAllValuesFrom({} {})",
                property(&mut rng, false),
                name(&mut rng)
            ),
            3 => expression(&mut rng, 1),
            _ => name(&mut rng),
        };
        let right = expression(&mut rng, 2);
        if rng.chance(15) {
            write!(body, "EquivalentClasses({left} {right}) ").unwrap();
        } else {
            write!(body, "SubClassOf({left} {right}) ").unwrap();
        }
    }
    if rng.chance(30) {
        write!(
            body,
            "DisjointClasses({} {}) ",
            name(&mut rng),
            name(&mut rng)
        )
        .unwrap();
    }
    if rng.chance(25) {
        write!(
            body,
            "ObjectPropertyDomain({} {}) ",
            property(&mut rng, false),
            expression(&mut rng, 1)
        )
        .unwrap();
    }
    if rng.chance(25) {
        write!(
            body,
            "ObjectPropertyRange({} {}) ",
            property(&mut rng, false),
            expression(&mut rng, 1)
        )
        .unwrap();
    }
    body
}

/// Every subsumption between two named classes of seeded terminologies agrees with a
/// complete run of the classifier.
#[test]
fn seeded_shiq_tests_match_the_classifier() {
    let seeds: u64 = std::env::var("SPARKLES_TABLEAU_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let mut compared = 0usize;
    let mut held = 0usize;
    let mut over = 0usize;
    for seed in 0..seeds {
        let body = terminology(seed);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let reference = sat
            .classify(
                &rows,
                None,
                &Limits {
                    bounds: false,
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        if !reference.complete {
            continue;
        }
        scratch(|s| {
            let mut kb = Kb::read(&rows, s).unwrap().expect("in the fragment");
            let mut work = 1 << 20;
            let mut atoms = Vec::new();
            for i in 0..CLASSES {
                for j in 0..CLASSES {
                    if i == j {
                        continue;
                    }
                    let (sub, sup) = (class(&format!("C{i}")), class(&format!("C{j}")));
                    let a = kb.intern(Con::Atom(kb.atom_of[&sub]), s).unwrap();
                    let b = kb.intern(Con::Not(kb.atom_of[&sup]), s).unwrap();
                    let model = match test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s) {
                        Ok(Some(model)) => model,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    let expected = reference.taxonomy.is_subclass(&sub, &sup);
                    assert_eq!(!model, expected, "seed {seed}: C{i} ⊑ C{j} in {body}");
                    compared += 1;
                    held += usize::from(expected);
                }
            }
            kb.mem.free(s);
        });
    }
    if std::env::var_os("SPARKLES_TABLEAU_STATS").is_some() {
        eprintln!("seeds={seeds} compared={compared} held={held} over={over}");
    }
    if seeds >= 400 {
        assert!(compared >= 5000, "{compared}");
        assert!(held >= 500, "{held}");
        assert!(over <= 40, "{over}");
    }
}

/// A small terminology of SRIQ(D): reflexive, irreflexive, asymmetric and disjoint
/// properties, `ObjectHasSelf`, regular property chains and datatype restrictions.
fn sriq_d_terminology(seed: u64) -> String {
    use std::fmt::Write;
    let mut rng = Rng(seed.wrapping_mul(0x632B_E59B_D9B4_E019) ^ 0x517C_C1B7);
    let mut body = String::from(
        "Declaration(ObjectProperty(:p)) Declaration(ObjectProperty(:q)) \
         Declaration(ObjectProperty(:r)) Declaration(ObjectProperty(:s)) \
         Declaration(ObjectProperty(:t)) \
         Declaration(DataProperty(:d1)) Declaration(DataProperty(:d2)) ",
    );
    for i in 0..CLASSES {
        write!(body, "Declaration(Class(:C{i})) ").unwrap();
    }
    if rng.chance(40) {
        body.push_str("SubObjectPropertyOf(:p :q) ");
    }
    if rng.chance(45) {
        body.push_str("TransitiveObjectProperty(:t) ");
    }
    if rng.chance(55) {
        body.push_str("SubObjectPropertyOf(:t :q) ");
    }
    if rng.chance(35) {
        body.push_str("ReflexiveObjectProperty(:r) ");
    }
    if rng.chance(35) {
        body.push_str("IrreflexiveObjectProperty(:s) ");
    }
    if rng.chance(25) {
        body.push_str("AsymmetricObjectProperty(:p) ");
    }
    if rng.chance(25) {
        body.push_str("DisjointObjectProperties(:p :s) ");
    }
    if rng.chance(45) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r) ");
    }
    if rng.chance(35) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:q :r) :r) ");
    }
    if rng.chance(40) {
        body.push_str("FunctionalDataProperty(:d1) ");
    }
    if rng.chance(35) {
        body.push_str("SubDataPropertyOf(:d2 :d1) ");
    }
    let data_expr = |rng: &mut Rng| -> String {
        let dp = if rng.chance(60) { ":d1" } else { ":d2" };
        match rng.below(5) {
            0 => format!("DataSomeValuesFrom({dp} xsd:integer)"),
            1 => format!("DataSomeValuesFrom({dp} xsd:string)"),
            2 => format!("DataAllValuesFrom({dp} xsd:integer)"),
            3 => format!("DataHasValue({dp} \"true\"^^xsd:boolean)"),
            _ => format!("DataHasValue({dp} \"false\"^^xsd:boolean)"),
        }
    };
    let sriq_expr = |rng: &mut Rng| -> String {
        match rng.below(9) {
            0 => format!(
                "ObjectHasSelf({})",
                if rng.chance(50) { ":s" } else { ":p" }
            ),
            1 | 2 => data_expr(rng),
            3 => format!(
                "ObjectAllValuesFrom({} {})",
                [":p", ":q", ":r", ":s", ":t"][rng.below(5)],
                name(rng)
            ),
            4 => format!(
                "ObjectSomeValuesFrom({} {})",
                [":p", ":q", ":r", ":s", ":t"][rng.below(5)],
                name(rng)
            ),
            5 => format!("ObjectUnionOf({} {})", name(rng), name(rng)),
            6 => format!("ObjectIntersectionOf({} {})", name(rng), name(rng)),
            7 => format!(
                "ObjectMaxCardinality(1 {} {})",
                if rng.chance(50) { ":p" } else { ":s" },
                name(rng)
            ),
            _ => format!("ObjectComplementOf({})", name(rng)),
        }
    };
    for _ in 0..5 + rng.below(6) {
        let left = if rng.chance(20) {
            sriq_expr(&mut rng)
        } else {
            name(&mut rng)
        };
        let right = sriq_expr(&mut rng);
        if rng.chance(15) {
            write!(body, "EquivalentClasses({left} {right}) ").unwrap();
        } else {
            write!(body, "SubClassOf({left} {right}) ").unwrap();
        }
    }
    body
}

#[test]
fn seeded_sriq_d_tests_match_the_classifier() {
    let seeds: u64 = std::env::var("SPARKLES_TABLEAU_SRIQ_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let mut compared = 0usize;
    let mut held = 0usize;
    let mut over = 0usize;
    for seed in 0..seeds {
        let body = sriq_d_terminology(seed);
        let axioms = ontology(&body);
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let reference = sat
            .classify(
                &rows,
                None,
                &Limits {
                    bounds: false,
                    threads: 1,
                    ..Limits::default()
                },
            )
            .unwrap();
        if !reference.complete {
            continue;
        }
        scratch(|s| {
            let Some(mut kb) = Kb::read(&rows, s).unwrap() else {
                return;
            };
            let mut work = 1 << 20;
            let mut atoms = Vec::new();
            for i in 0..CLASSES {
                for j in 0..CLASSES {
                    if i == j {
                        continue;
                    }
                    let (sub, sup) = (class(&format!("C{i}")), class(&format!("C{j}")));
                    let a = kb.intern(Con::Atom(kb.atom_of[&sub]), s).unwrap();
                    let b = kb.intern(Con::Not(kb.atom_of[&sup]), s).unwrap();
                    let model = match test(&mut kb, &[a, b], &mut atoms, &mut work, &mut 0, s) {
                        Ok(Some(model)) => model,
                        Ok(None) | Err(Error::Memory { .. }) => {
                            over += 1;
                            kb.mem.free(s);
                            return;
                        }
                        Err(e) => panic!("seed {seed}: {e:?}"),
                    };
                    let expected = reference.taxonomy.is_subclass(&sub, &sup);
                    assert_eq!(!model, expected, "seed {seed}: C{i} ⊑ C{j} in {body}");
                    compared += 1;
                    held += usize::from(expected);
                }
            }
            kb.mem.free(s);
        });
    }
    if seeds >= 200 {
        assert!(compared >= 1500, "{compared}");
        assert!(held >= 150, "{held}");
        assert!(over <= 20, "{over}");
    }
}
