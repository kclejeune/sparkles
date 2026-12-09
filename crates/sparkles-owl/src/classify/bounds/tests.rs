use super::*;
use std::collections::BTreeSet;

fn ontology(body: &str) -> Vec<Axiom> {
    let text = format!(
        "Prefix(:=<urn:bounds:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>) Ontology({body})"
    );
    crate::ofn_read::parse(&text)
        .unwrap()
        .axioms
        .into_iter()
        .collect()
}

fn class(n: &str) -> Class {
    Class::new(format!("urn:bounds:{n}"))
}

fn classify(rows: &[&K], limits: &Limits) -> (Classification, Saturation) {
    let mut s = Saturation::new();
    let out = s.classify(rows, None, limits).unwrap();
    (out, s)
}

/// The taxonomy as the equivalent classes of each node and its direct superclasses.
fn lines(t: &Taxonomy) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for n in t.nodes() {
        let Some(first) = n.classes.first() else {
            continue;
        };
        let names: Vec<&str> = n.classes.iter().map(Class::as_str).collect();
        out.insert(format!("EQ {}", names.join(" ")));
        for &p in &n.parents {
            out.insert(format!(
                "SUB {} {}",
                first.as_str(),
                t.node(p).classes[0].as_str()
            ));
        }
    }
    out
}

/// A run whose rooted saturation passes its bound at once, so that Tier D falls back.
fn tight() -> Limits {
    Limits {
        dl_work: Some(1),
        dl_attempt_work: Some(1),
        bounds: true,
        ..Limits::default()
    }
}

const COVER: &str = "EquivalentClasses(:Nucleon ObjectUnionOf(:Neutron :Proton))
    SubClassOf(:Neutron :Particle) SubClassOf(:Proton :Particle)
    SubClassOf(:Neutron :Hadron) SubClassOf(:Proton :Hadron) SubClassOf(:Hadron :Matter)
    SubClassOf(:Atom ObjectSomeValuesFrom(:has :Nucleon))
    SubClassOf(ObjectSomeValuesFrom(:has :Hadron) :Composite)
    ClassAssertion(:Proton :p1) ClassAssertion(:Nucleon :n1) ClassAssertion(:Atom :a1)
    ObjectPropertyAssertion(:has :a1 :n1) ObjectPropertyAssertion(:near :p1 :n1)";

#[test]
fn a_cover_over_assertions_matches_whole_dl() {
    let axioms = ontology(COVER);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete && reference.stats.dl_work > 0);
    assert_eq!(reference.stats.bounds_runs, 0);
    assert!(
        reference
            .taxonomy
            .is_subclass(&class("Nucleon"), &class("Hadron"))
    );
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    assert!(!fallback.complete && fallback.stats.dl_over_budget);
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let (out, sat) = classify(
                &rows,
                &Limits {
                    threads,
                    expansion,
                    strict: true,
                    ..tight()
                },
            );
            assert!(out.complete && out.incomplete.is_empty());
            assert_eq!(out.consistency, Consistency::Consistent);
            assert!(out.stats.bounds_certified && out.stats.dl_over_budget);
            assert!(out.stats.bounds_runs >= 4, "{}", out.stats.bounds_runs);
            assert_eq!(out.stats.bounds_settled, 0);
            assert_eq!(out.stats.tier, Tier::Disjunctive);
            assert_eq!(out.stats.outside_el, reference.stats.outside_el);
            assert!(sat.excluded().is_empty());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
        }
    }
}

#[test]
fn the_next_run_reads_no_changes_against_a_bound() {
    let axioms = ontology(COVER);
    let more = ontology("SubClassOf(:Matter :Stuff)");
    let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    let first = sat.classify(&rows, None, &tight()).unwrap();
    assert!(first.stats.bounds_certified);
    rows.push(&more[0].kind);
    let added = [&more[0].kind];
    let edit = Changes {
        added: &added,
        removed: &[],
    };
    let second = sat.classify(&rows, Some(edit), &tight()).unwrap();
    assert!(second.complete && second.stats.bounds_certified);
    assert!(
        second
            .taxonomy
            .is_subclass(&class("Nucleon"), &class("Stuff"))
    );
    let (fresh, _) = classify(&rows, &tight());
    assert_eq!(lines(&second.taxonomy), lines(&fresh.taxonomy));
}

#[test]
fn an_inconsistent_lower_bound_settles_the_answer() {
    let axioms = ontology(&format!("{COVER} DisjointClasses(:Atom :Composite)"));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..Limits::default()
        },
    );
    assert!(!reference.consistent);
    let (out, sat) = classify(&rows, &tight());
    assert!(!out.consistent && out.stats.bounds_certified);
    assert_eq!(out.consistency, Consistency::Inconsistent);
    assert!(sat.excluded().is_empty());
    assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
}

#[test]
fn an_inconsistent_fallback_takes_one_lower_bound() {
    // the Horn rules find x in two disjoint classes with the cover left out
    let axioms = ontology(&format!(
        "{COVER} ClassAssertion(:Neutron :x) DisjointClasses(:Neutron :Particle)"
    ));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..tight()
        },
    );
    assert!(!fallback.consistent && !fallback.complete && fallback.stats.dl_over_budget);
    let (out, sat) = classify(&rows, &tight());
    assert!(!out.consistent && out.complete && out.stats.bounds_certified);
    assert_eq!(out.consistency, Consistency::Inconsistent);
    // no upper bound of an inconsistent ontology has a model, so the call runs none
    assert_eq!(out.stats.bounds_runs, 1);
    assert!(sat.excluded().is_empty());
}

/// Assertions that make the rooted run of the whole ontology pass a small bound, beside a
/// corner of the terminology that only case analysis decides.
fn corner(extra: &str) -> Vec<Axiom> {
    use std::fmt::Write;
    let mut body = format!(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R :S) SubClassOf(:Sub :P)
         SubClassOf(:Item ObjectSomeValuesFrom(:next :Item)) {extra}"
    );
    for i in 0..24 {
        write!(
            body,
            " ClassAssertion(:Item :i{i}) ObjectPropertyAssertion(:next :i{i} :i{})",
            (i + 1) % 24
        )
        .unwrap();
    }
    ontology(&body)
}

#[test]
fn open_classes_take_their_rows_from_the_module() {
    let axioms = corner("");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    assert!(reference.complete);
    assert!(reference.taxonomy.is_subclass(&class("Sub"), &class("S")));
    let rooted = Limits {
        dl_work: Some(16),
        bounds: true,
        ..Limits::default()
    };
    let (fallback, _) = classify(
        &rows,
        &Limits {
            bounds: false,
            ..rooted.clone()
        },
    );
    assert!(!fallback.complete);
    for threads in [1, 4] {
        let (out, sat) = classify(
            &rows,
            &Limits {
                threads,
                ..rooted.clone()
            },
        );
        assert!(out.complete && out.stats.bounds_certified);
        // P and Sub, which the first pick of the union leaves unsatisfiable
        assert_eq!(out.stats.bounds_settled, 2);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), whole.realization());
    }
}

/// The bounds that the runs of Tier D took since the last call, as
/// [`DL_WORK_LIMITS`] records them.
fn work_limits() -> Vec<(bool, bool, usize)> {
    DL_WORK_LIMITS.with(|t| std::mem::take(&mut *t.borrow_mut()))
}

#[test]
fn the_run_on_the_module_takes_the_settling_bound() {
    let axioms = corner("");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let rooted = Limits {
        dl_work: Some(16),
        bounds: true,
        threads: 1,
        ..Limits::default()
    };
    work_limits();
    let (out, _) = classify(&rows, &rooted);
    assert!(out.complete && out.stats.bounds_settled == 2);
    // the module's run neither counts nor is rooted, and it is the only such run
    assert_eq!(
        work_limits(),
        [(true, false, SETTLING_WORK_FACTOR * DL_ATTEMPT_FLOOR)]
    );
    // a bound that the caller set stays as it is
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_attempt_work: Some(1 << 12),
            ..rooted.clone()
        },
    );
    assert!(out.complete);
    assert_eq!(work_limits(), [(true, false, 1 << 12)]);
    // and one that the module's run passes leaves the answer of the fallback
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_attempt_work: Some(1),
            ..rooted
        },
    );
    assert!(!out.complete && !out.stats.bounds_certified);
    assert_eq!(work_limits(), [(true, false, 1)]);
}

#[test]
fn a_settling_run_that_counts_takes_the_settling_bound() {
    let axioms = ontology(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R ObjectMinCardinality(3 :t :T)) SubClassOf(:S ObjectMaxCardinality(2 :t :T))
         SubClassOf(:Sub :P) SubClassOf(:Sub :S)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        bounds: false,
        threads: 1,
        ..Limits::default()
    };
    let run = |settling: bool, limits: &Limits| {
        work_limits();
        let mut s = Saturation::new();
        s.settling = settling;
        let out = s.classify(&rows, None, limits).unwrap();
        assert!(out.complete);
        assert!(out.taxonomy.is_unsatisfiable(&class("Sub")));
        assert!(!out.taxonomy.is_unsatisfiable(&class("P")));
        work_limits()
    };
    assert_eq!(run(false, &limits), [(false, true, DL_WORK_BOUND)]);
    assert_eq!(
        run(true, &limits),
        [(true, true, SETTLING_WORK_FACTOR * DL_WORK_BOUND)]
    );
    let set = Limits {
        dl_work: Some(1 << 14),
        ..limits
    };
    assert_eq!(run(true, &set), [(true, true, 1 << 14)]);
}

#[test]
fn a_module_with_a_nominal_declines() {
    // the module of P reaches an individual, so a model of it need not extend
    let axioms = corner("SubClassOf(:S ObjectHasValue(:next :i0))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(
        &rows,
        &Limits {
            dl_work: Some(16),
            bounds: true,
            ..Limits::default()
        },
    );
    assert!(!out.complete && !out.stats.bounds_certified);
    assert!(out.stats.bounds_runs > 0 && out.stats.bounds_settled == 0);
}

#[test]
fn types_that_the_bounds_leave_apart_decline() {
    // i is a Q or an R, and only case analysis gives it S
    let axioms = ontology(
        "SubClassOf(:P ObjectUnionOf(:Q :R)) SubClassOf(:P ObjectComplementOf(:Q))
         SubClassOf(:R :S) ClassAssertion(:P :i)",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &tight());
    assert!(!out.complete && !out.stats.bounds_certified);
}

fn kinds(body: &str) -> BTreeSet<K> {
    ontology(body)
        .into_iter()
        .map(|a| a.kind)
        .filter(|k| !matches!(k, K::Declaration(_)))
        .collect()
}

fn rewritten(axiom: &str, up: bool, pick: usize) -> BTreeSet<K> {
    let mut out = Vec::new();
    for ax in kinds(axiom) {
        let mut rw = Rewrite {
            up,
            pick,
            common: None,
            left: EXPR_NODES,
            width: 0,
        };
        rw.axiom(&ax, &mut out).unwrap();
    }
    out.into_iter().collect()
}

#[test]
fn rewrites_follow_the_polarity() {
    // a union on the right is one disjunct above and owl:Thing below
    assert_eq!(
        rewritten("SubClassOf(:A ObjectUnionOf(:B :C))", true, 1),
        kinds("SubClassOf(:A :C)")
    );
    assert!(rewritten("SubClassOf(:A ObjectUnionOf(:B :C))", false, 0).is_empty());
    // an equivalence keeps its Horn half in both bounds
    assert_eq!(
        rewritten("EquivalentClasses(:A ObjectUnionOf(:B :C))", false, 0),
        kinds("SubClassOf(ObjectUnionOf(:B :C) :A)")
    );
    assert_eq!(
        rewritten("EquivalentClasses(:A ObjectUnionOf(:B :C))", true, 0),
        kinds("SubClassOf(:A :B) SubClassOf(ObjectUnionOf(:B :C) :A)")
    );
    // a universal restriction on the left is owl:Thing above and owl:Nothing below
    assert_eq!(
        rewritten(
            "SubClassOf(ObjectIntersectionOf(:A ObjectAllValuesFrom(:r :B)) :C)",
            true,
            0
        ),
        kinds("SubClassOf(ObjectIntersectionOf(:A owl:Thing) :C)")
    );
    assert_eq!(
        rewritten(
            "SubClassOf(ObjectIntersectionOf(:A ObjectAllValuesFrom(:r :B)) :C)",
            false,
            0
        ),
        kinds("SubClassOf(ObjectIntersectionOf(:A owl:Nothing) :C)")
    );
    // an at-most restriction of two is one of one above and nothing below
    assert_eq!(
        rewritten("SubClassOf(:A ObjectMaxCardinality(2 :r :B))", true, 0),
        kinds("SubClassOf(:A ObjectMaxCardinality(1 :r :B))")
    );
    assert!(rewritten("SubClassOf(:A ObjectMaxCardinality(2 :r :B))", false, 0).is_empty());
    // an enumeration on the right is one of its individuals above
    assert_eq!(
        rewritten("SubClassOf(:A ObjectOneOf(:a :b))", true, 0),
        kinds("SubClassOf(:A ObjectOneOf(:a))")
    );
}

/// SplitMix64, so that a seed names the same ontology on every host.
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

/// Small ontologies of ALCHOIQ in functional-style syntax: a told hierarchy, unions,
/// complements and universal restrictions, a role hierarchy with inverses, nominals and
/// qualified number restrictions up to two, over a few assertions.
struct Alchoiq {
    rng: Rng,
    classes: usize,
    roles: usize,
    individuals: usize,
}

impl Alchoiq {
    fn new(seed: u64) -> Self {
        let mut rng = Rng(seed ^ 0xB0D5_0F0A_11C4_01E5);
        Alchoiq {
            classes: 4 + rng.below(5),
            roles: 1 + rng.below(3),
            individuals: rng.below(4),
            rng,
        }
    }

    fn class(&mut self) -> String {
        format!(":C{}", self.rng.below(self.classes))
    }

    fn role(&mut self) -> String {
        let r = format!(":r{}", self.rng.below(self.roles));
        if self.rng.chance(25) {
            format!("ObjectInverseOf({r})")
        } else {
            r
        }
    }

    fn individual(&mut self) -> String {
        format!(":i{}", self.rng.below(self.individuals.max(1)))
    }

    /// An expression for the right of an inclusion.
    fn expr(&mut self, depth: usize) -> String {
        if depth == 0 {
            return self.class();
        }
        match self.rng.below(14) {
            0..=2 => format!(
                "ObjectUnionOf({} {})",
                self.expr(depth - 1),
                self.expr(depth - 1)
            ),
            3 | 4 => format!(
                "ObjectSomeValuesFrom({} {})",
                self.role(),
                self.expr(depth - 1)
            ),
            5 => format!(
                "ObjectAllValuesFrom({} {})",
                self.role(),
                self.expr(depth - 1)
            ),
            6 => format!(
                "ObjectIntersectionOf({} {})",
                self.expr(depth - 1),
                self.expr(depth - 1)
            ),
            7 => format!("ObjectComplementOf({})", self.class()),
            8 => format!(
                "ObjectMaxCardinality({} {} {})",
                1 + self.rng.below(2),
                self.role(),
                self.class()
            ),
            9 => format!(
                "ObjectMinCardinality({} {} {})",
                1 + self.rng.below(2),
                self.role(),
                self.class()
            ),
            10 if self.individuals > 0 => {
                if self.rng.chance(50) {
                    format!("ObjectOneOf({} {})", self.individual(), self.individual())
                } else {
                    format!("ObjectHasValue({} {})", self.role(), self.individual())
                }
            }
            _ => self.class(),
        }
    }

    /// An expression for the left of an inclusion.
    fn left(&mut self) -> String {
        match self.rng.below(10) {
            0 | 1 => format!("ObjectSomeValuesFrom({} {})", self.role(), self.class()),
            2 | 3 => format!("ObjectIntersectionOf({} {})", self.class(), self.class()),
            4 => format!("ObjectUnionOf({} {})", self.class(), self.class()),
            5 => format!("ObjectAllValuesFrom({} {})", self.role(), self.class()),
            6 => format!("ObjectMinCardinality(2 {} {})", self.role(), self.class()),
            _ => self.class(),
        }
    }

    fn axiom(&mut self) -> String {
        match self.rng.below(20) {
            0..=4 => format!("SubClassOf({} {})", self.class(), self.class()),
            5..=8 => format!("SubClassOf({} {})", self.class(), self.expr(2)),
            9 | 10 => format!("SubClassOf({} {})", self.left(), self.class()),
            11 | 12 => format!(
                "EquivalentClasses({} ObjectUnionOf({} {}))",
                self.class(),
                self.class(),
                self.class()
            ),
            13 => format!("DisjointClasses({} {})", self.class(), self.class()),
            14 => format!(
                "SubObjectPropertyOf(:r{} :r{})",
                self.rng.below(self.roles),
                self.rng.below(self.roles)
            ),
            15 => {
                let kind = if self.rng.chance(50) {
                    "Domain"
                } else {
                    "Range"
                };
                format!(
                    "ObjectProperty{kind}(:r{} {})",
                    self.rng.below(self.roles),
                    self.class()
                )
            }
            16 | 17 if self.individuals > 0 => {
                format!("ClassAssertion({} {})", self.expr(1), self.individual())
            }
            18 if self.individuals > 0 => format!(
                "ObjectPropertyAssertion(:r{} {} {})",
                self.rng.below(self.roles),
                self.individual(),
                self.individual()
            ),
            _ => format!("SubClassOf({} {})", self.class(), self.expr(1)),
        }
    }

    fn body(&mut self) -> String {
        let n = 6 + self.rng.below(12);
        let mut body = String::new();
        for c in 0..self.classes {
            body.push_str(&format!("Declaration(Class(:C{c})) "));
        }
        for _ in 0..n {
            body.push_str(&self.axiom());
            body.push(' ');
        }
        body
    }
}

/// A ring of assertions that takes the rooted run of the whole ontology past a small
/// bound and that no module of the terminology reaches.
fn ring(body: &mut String) {
    use std::fmt::Write;
    body.push_str("SubClassOf(:Item ObjectSomeValuesFrom(:next :Item))");
    for i in 0..24 {
        write!(
            body,
            " ClassAssertion(:Item :ring{i}) ObjectPropertyAssertion(:next :ring{i} :ring{})",
            (i + 1) % 24
        )
        .unwrap();
    }
}

/// What the seeded comparison met, for the floors that keep it from passing on nothing.
#[derive(Debug, Default)]
struct Met {
    /// ontologies whose reference run is complete
    compared: usize,
    /// answers that the bounds certified, each equal to the reference
    certified: usize,
    /// certified answers with classes settled by a run of Tier D on their module
    module: usize,
    /// certified answers of an inconsistent ontology
    inconsistent: usize,
    /// fallbacks whose bounds declined
    declined: usize,
    /// complete answers that needed no bounds
    plain: usize,
}

/// Every complete answer under `limits` equals the complete answer of the run without a
/// bound on Tier D and without the Horn bounds: consistency, taxonomy and realization.
fn differential(seed: u64, body: &str, limits: &Limits, met: &mut Met) {
    let axioms = ontology(body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (reference, whole) = classify(
        &rows,
        &Limits {
            bounds: false,
            threads: 1,
            ..Limits::default()
        },
    );
    if !reference.complete {
        return;
    }
    met.compared += 1;
    let (out, sat) = classify(&rows, limits);
    if !out.complete {
        assert!(!out.stats.bounds_certified, "seed {seed}: {body}");
        met.declined += usize::from(out.stats.bounds_runs > 0);
        return;
    }
    assert_eq!(out.consistent, reference.consistent, "seed {seed}: {body}");
    assert_eq!(
        out.consistency, reference.consistency,
        "seed {seed}: {body}"
    );
    assert_eq!(
        lines(&out.taxonomy),
        lines(&reference.taxonomy),
        "seed {seed}: {body}"
    );
    assert_eq!(
        sat.realization(),
        whole.realization(),
        "seed {seed}: {body}"
    );
    if out.stats.bounds_certified {
        assert!(out.incomplete.is_empty() && sat.excluded().is_empty());
        met.certified += 1;
        met.module += usize::from(out.stats.bounds_settled > 0);
        met.inconsistent += usize::from(!out.consistent);
    } else {
        met.plain += 1;
    }
}

#[test]
fn seeded_alchoiq_answers_match_the_unbounded_run() {
    let seeds: u64 = std::env::var("SPARKLES_BOUNDS_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300);
    // the rooted run falls back at once, and the bounds read the whole ontology
    let mut at_once = Met::default();
    // the rooted run of the whole ontology passes a small bound that a module's run fits
    let mut rooted = Met::default();
    for seed in 0..seeds {
        let mut body = Alchoiq::new(seed).body();
        let threads = if seed % 8 == 0 { 4 } else { 1 };
        let expansion = if seed % 3 == 0 {
            Expansion::Eager
        } else {
            Expansion::Cautious
        };
        differential(
            seed,
            &body,
            &Limits {
                threads,
                expansion,
                ..tight()
            },
            &mut at_once,
        );
        ring(&mut body);
        differential(
            seed,
            &body,
            &Limits {
                threads,
                expansion,
                dl_work: Some(48),
                bounds: true,
                ..Limits::default()
            },
            &mut rooted,
        );
    }
    if std::env::var_os("SPARKLES_BOUNDS_STATS").is_some() {
        eprintln!("seeds={seeds} at_once={at_once:?} rooted={rooted:?}");
    }
    // the default seeds certify 188 and 215 answers, 1 and 20 of them through a module
    // and 33 each of an inconsistent ontology
    if seeds >= 300 {
        assert!(at_once.certified >= 120, "{at_once:?}");
        assert!(at_once.inconsistent >= 15, "{at_once:?}");
        assert!(at_once.declined >= 20, "{at_once:?}");
        assert!(rooted.certified >= 140, "{rooted:?}");
        assert!(rooted.module >= 10, "{rooted:?}");
    }
}

#[test]
fn the_common_superclasses_are_metered_and_stop() {
    let axioms = ontology(
        "SubClassOf(:A :P) SubClassOf(:B :P) SubClassOf(:P :Q)
         SubClassOf(:X ObjectUnionOf(:A :B))",
    );
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let (out, _) = classify(&rows, &Limits::default());
    let tax = &out.taxonomy;
    let union: BTreeSet<C> = [C::Class(class("A")), C::Class(class("B"))].into();
    let free = Limits::default();
    let open = Meter::new(None);
    let whole = Scratch {
        meter: &open,
        limits: &free,
        work: Cell::new(0),
    };
    let above = closure(tax, &whole).unwrap().unwrap();
    // the read of one union under `limits`, an admission and the work spent before it
    let read = |limits: &Limits, admit: bool, work: usize| {
        let accept = move |_| admit;
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            meter: &meter,
            limits,
            work: Cell::new(work),
        };
        let common = Common {
            tax,
            rows: &above,
            s: &s,
            stopped: RefCell::new(None),
        };
        let found = common.of(&union);
        // the row in hand is given back on every way out
        assert_eq!(meter.live(), 0);
        let stopped = common.stopped.borrow_mut().take();
        // the rewrite of the trigger spends one unit before it reads the union
        s.work.set(work.saturating_sub(1));
        let trigger = [rows[3]];
        let bound = variant(&trigger, false, 0, Some(&common), &s);
        (found, stopped, bound)
    };

    // P is the least class above both disjuncts, and Q above it adds nothing
    let (found, stopped, bound) = read(&free, true, 0);
    assert_eq!(found, Some(C::Class(class("P"))));
    assert!(stopped.is_none());
    let (made, _) = bound.unwrap().unwrap();
    assert_eq!(
        made.into_iter().collect::<BTreeSet<_>>(),
        kinds("SubClassOf(:X :P)")
    );

    // a cancellation reaches the rewrite's caller from the first poll of the read
    let cancelled = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..Limits::default()
    };
    let (found, stopped, bound) = read(&cancelled, true, RANGE_POLL_STEP - 1);
    assert!(found.is_none() && matches!(stopped, Some(Error::Cancelled)));
    assert!(matches!(bound, Err(Error::Cancelled)));
    let late = Limits {
        deadline: Some(Instant::now()),
        ..Limits::default()
    };
    let (found, stopped, bound) = read(&late, true, RANGE_POLL_STEP - 1);
    assert!(found.is_none() && matches!(stopped, Some(Error::Timeout)));
    assert!(matches!(bound, Err(Error::Timeout)));

    // the row in hand is admitted before it is copied
    let (found, stopped, bound) = read(&free, false, 0);
    assert!(found.is_none() && matches!(stopped, Some(Error::Memory { .. })));
    assert!(matches!(bound, Err(Error::Memory { .. })));

    // past the bound on rows the union stays open and the bound declines
    let (found, stopped, bound) = read(&free, true, ROW_WORK);
    assert!(found.is_none() && stopped.is_none());
    assert!(matches!(bound, Ok(None)));
}
