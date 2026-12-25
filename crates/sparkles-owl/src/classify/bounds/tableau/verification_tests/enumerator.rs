//! Small modules, all of them up to a size and a fixed sample above it.
//!
//! A module is a set of axioms from [`TEMPLATES`] over three classes, two properties with
//! their inverses and two names. Two modules that differ only in names, or in which of a
//! property and its inverse has the name, are one module. Every arm has to give the rows of
//! the reference, and no reported row may fail in a model of two or three elements that a
//! separate evaluator finds. A failure is made smaller and written to `.artifacts`.
use super::*;
use std::path::PathBuf;

/// One axiom. The arguments that its template does not use are zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Told {
    template: u8,
    classes: [u8; 3],
    /// twice the number of the property, and one more for its inverse
    roles: [u8; 2],
    names: [u8; 2],
}

struct Template {
    /// how many classes, properties and names it takes
    takes: [usize; 3],
    text: &'static str,
    holds: fn(&World, &Told) -> bool,
}

/// An interpretation over the elements `0..size`, with a set of elements as a bit mask.
struct World {
    size: usize,
    classes: [u8; 3],
    /// the successors of each element, for each property and then its inverse
    roles: [[u8; 3]; 4],
    names: [u8; 2],
}

impl World {
    fn all(&self) -> u8 {
        (1 << self.size) - 1
    }
    fn class(&self, t: &Told, at: usize) -> u8 {
        self.classes[t.classes[at] as usize]
    }
    fn name(&self, t: &Told, at: usize) -> u8 {
        1 << self.names[t.names[at] as usize]
    }
    /// The elements with at least `n` successors in `filler`.
    fn least(&self, role: u8, n: u32, filler: u8) -> u8 {
        let edges = &self.roles[role as usize];
        (0..self.size)
            .filter(|&x| (edges[x] & filler).count_ones() >= n)
            .fold(0, |set, x| set | 1 << x)
    }
    fn within(a: u8, b: u8) -> bool {
        a & !b == 0
    }
}

const TEMPLATES: &[Template] = &[
    Template {
        takes: [2, 0, 0],
        text: "SubClassOf({X} {Y})",
        holds: |w, t| World::within(w.class(t, 0), w.class(t, 1)),
    },
    Template {
        takes: [2, 1, 0],
        text: "SubClassOf({X} ObjectSomeValuesFrom({R} {Y}))",
        holds: |w, t| World::within(w.class(t, 0), w.least(t.roles[0], 1, w.class(t, 1))),
    },
    Template {
        takes: [2, 1, 0],
        text: "SubClassOf(ObjectSomeValuesFrom({R} {X}) {Y})",
        holds: |w, t| World::within(w.least(t.roles[0], 1, w.class(t, 0)), w.class(t, 1)),
    },
    Template {
        takes: [2, 1, 0],
        text: "SubClassOf(ObjectAllValuesFrom({R} {X}) {Y})",
        holds: |w, t| {
            let some = w.least(t.roles[0], 1, !w.class(t, 0));
            World::within(w.all() & !some, w.class(t, 1))
        },
    },
    Template {
        takes: [3, 0, 0],
        text: "SubClassOf({X} ObjectUnionOf({Y} {Z}))",
        holds: |w, t| World::within(w.class(t, 0), w.class(t, 1) | w.class(t, 2)),
    },
    Template {
        takes: [2, 0, 0],
        text: "DisjointClasses({X} {Y})",
        holds: |w, t| w.class(t, 0) & w.class(t, 1) == 0,
    },
    Template {
        takes: [1, 1, 0],
        text: "SubClassOf({X} ObjectMaxCardinality(1 {R}))",
        holds: |w, t| w.class(t, 0) & w.least(t.roles[0], 2, w.all()) == 0,
    },
    Template {
        takes: [2, 1, 0],
        text: "SubClassOf({X} ObjectMaxCardinality(1 {R} {Y}))",
        holds: |w, t| w.class(t, 0) & w.least(t.roles[0], 2, w.class(t, 1)) == 0,
    },
    Template {
        takes: [2, 1, 0],
        text: "SubClassOf({X} ObjectMinCardinality(2 {R} {Y}))",
        holds: |w, t| World::within(w.class(t, 0), w.least(t.roles[0], 2, w.class(t, 1))),
    },
    Template {
        takes: [1, 0, 1],
        text: "EquivalentClasses({X} ObjectOneOf({I}))",
        holds: |w, t| w.class(t, 0) == w.name(t, 0),
    },
    Template {
        takes: [1, 1, 1],
        text: "SubClassOf({X} ObjectHasValue({R} {I}))",
        holds: |w, t| World::within(w.class(t, 0), w.least(t.roles[0], 1, w.name(t, 0))),
    },
    Template {
        takes: [1, 0, 1],
        text: "ClassAssertion({X} {I})",
        holds: |w, t| World::within(w.name(t, 0), w.class(t, 0)),
    },
    Template {
        takes: [0, 1, 2],
        text: "ObjectPropertyAssertion({R} {I} {J})",
        holds: |w, t| World::within(w.name(t, 0), w.least(t.roles[0], 1, w.name(t, 1))),
    },
    Template {
        takes: [0, 0, 2],
        text: "DifferentIndividuals({I} {J})",
        holds: |w, t| w.name(t, 0) != w.name(t, 1),
    },
    Template {
        takes: [0, 2, 0],
        text: "SubObjectPropertyOf({R} {S})",
        holds: |w, t| {
            let [r, s] = t.roles.map(|r| &w.roles[r as usize]);
            (0..w.size).all(|x| World::within(r[x], s[x]))
        },
    },
    Template {
        takes: [0, 1, 0],
        text: "TransitiveObjectProperty({R})",
        holds: |w, t| {
            let r = &w.roles[t.roles[0] as usize];
            (0..w.size)
                .all(|x| (0..w.size).all(|y| r[x] & (1 << y) == 0 || World::within(r[y], r[x])))
        },
    },
    Template {
        takes: [0, 1, 0],
        text: "FunctionalObjectProperty({R})",
        holds: |w, t| w.least(t.roles[0], 2, w.all()) == 0,
    },
];

const CLASSES: [&str; 3] = [":A", ":B", ":C"];
const ROLES: [&str; 4] = [":r", "ObjectInverseOf(:r)", ":s", "ObjectInverseOf(:s)"];
const NAMES: [&str; 2] = [":a", ":b"];

fn text(told: &[Told]) -> String {
    let mut body =
        String::from("Declaration(Class(:A)) Declaration(Class(:B)) Declaration(Class(:C))");
    for t in told {
        let line = TEMPLATES[t.template as usize]
            .text
            .replace("{X}", CLASSES[t.classes[0] as usize])
            .replace("{Y}", CLASSES[t.classes[1] as usize])
            .replace("{Z}", CLASSES[t.classes[2] as usize])
            .replace("{R}", ROLES[t.roles[0] as usize])
            .replace("{S}", ROLES[t.roles[1] as usize])
            .replace("{I}", NAMES[t.names[0] as usize])
            .replace("{J}", NAMES[t.names[1] as usize]);
        write!(body, "\n{line}").unwrap();
    }
    body
}

/// Every axiom of the grammar, except the ones that hold in every model.
fn ground() -> Vec<Told> {
    let mut all = Vec::new();
    for (at, template) in TEMPLATES.iter().enumerate() {
        let [c, r, i] = template.takes;
        for code in 0..3usize.pow(c as u32) * 4usize.pow(r as u32) * 2usize.pow(i as u32) {
            let mut rest = code;
            let mut digit = |base: usize| {
                let d = rest % base;
                rest /= base;
                d as u8
            };
            let mut told = Told {
                template: at as u8,
                classes: [0; 3],
                roles: [0; 2],
                names: [0; 2],
            };
            told.classes[..c].fill_with(|| digit(3));
            told.roles[..r].fill_with(|| digit(4));
            told.names[..i].fill_with(|| digit(2));
            let trivial = match template.text.split('(').next().unwrap() {
                "SubClassOf" if c >= 2 && r == 0 => told.classes[1..c].contains(&told.classes[0]),
                "SubObjectPropertyOf" => told.roles[0] == told.roles[1],
                _ => false,
            };
            if !trivial {
                all.push(told);
            }
        }
    }
    all
}

const CLASS_ORDERS: [[u8; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

/// The least of the modules that differ from this one only in names.
fn canonical(told: &[Told]) -> Vec<Told> {
    let mut least: Option<Vec<Told>> = None;
    for order in CLASS_ORDERS {
        for roles in 0..8u8 {
            for swap in 0..2u8 {
                let mut renamed: Vec<Told> = told
                    .iter()
                    .map(|t| {
                        let [c, r, i] = TEMPLATES[t.template as usize].takes;
                        let mut t = *t;
                        for x in &mut t.classes[..c] {
                            *x = order[*x as usize];
                        }
                        for x in &mut t.roles[..r] {
                            // the bits of `roles`: exchange the two, invert one, invert the other
                            let other = (*x / 2) ^ (roles & 1);
                            *x = other * 2 + ((*x % 2) ^ ((roles >> (1 + other)) & 1));
                        }
                        for x in &mut t.names[..i] {
                            *x ^= swap;
                        }
                        t
                    })
                    .collect();
                renamed.sort();
                renamed.dedup();
                if least.as_ref().is_none_or(|l| renamed < *l) {
                    least = Some(renamed);
                }
            }
        }
    }
    least.unwrap()
}

/// What a model of the module refutes: that a class is below another or empty, that a name
/// has a class, and that there is no model.
#[derive(Default)]
struct Refuted {
    any: bool,
    above: Pairs,
    types: Pairs,
}

/// Reads every interpretation over `size` elements that gives a value to the names in use.
fn small_models(told: &[Told], size: usize, out: &mut Refuted) {
    let mut used = [[false; 3], [false; 3], [false; 3]];
    for t in told {
        let [c, r, i] = TEMPLATES[t.template as usize].takes;
        t.classes[..c]
            .iter()
            .for_each(|&x| used[0][x as usize] = true);
        t.roles[..r]
            .iter()
            .for_each(|&x| used[1][x as usize / 2] = true);
        t.names[..i]
            .iter()
            .for_each(|&x| used[2][x as usize] = true);
    }
    let used = used.map(|kind| (0..3).filter(|&at| kind[at]).collect::<Vec<usize>>());
    let count = |kind: usize| used[kind].len();
    let edges = size * size;
    let bits = count(0) * size + count(1) * edges;
    if bits > 18 {
        return;
    }
    let mut seen = 0u64;
    for code in 0..(1usize << bits) * size.pow(count(2) as u32) {
        let mut rest = code;
        let mut world = World {
            size,
            classes: [0; 3],
            roles: [[0; 3]; 4],
            names: [0; 2],
        };
        for &c in &used[0] {
            world.classes[c] = (rest & ((1 << size) - 1)) as u8;
            rest >>= size;
        }
        for &r in &used[1] {
            for x in 0..size {
                for y in 0..size {
                    if (rest >> (x * size + y)) & 1 != 0 {
                        world.roles[2 * r][x] |= 1 << y;
                        world.roles[2 * r + 1][y] |= 1 << x;
                    }
                }
            }
            rest >>= edges;
        }
        for &i in &used[2] {
            world.names[i] = (rest % size) as u8;
            rest /= size;
        }
        if !told
            .iter()
            .all(|t| (TEMPLATES[t.template as usize].holds)(&world, t))
        {
            continue;
        }
        out.any = true;
        // One bit for each row that this model refutes, so that repeats cost nothing.
        let mut bit = 0;
        let mut note = |refuted: bool, pairs: &mut Pairs, a: &str, b: &str| {
            if refuted && (seen >> bit) & 1 == 0 {
                seen |= 1 << bit;
                pairs.insert((a.to_string(), b.to_string()));
            }
            bit += 1;
        };
        let sets = [
            world.classes[0],
            world.classes[1],
            world.classes[2],
            world.all(),
            0,
        ];
        let named = ["A", "B", "C", "Thing", "Nothing"];
        for (a, &x) in named.iter().zip(&sets) {
            for (b, &y) in named.iter().zip(&sets) {
                note(!World::within(x, y), &mut out.above, a, b);
            }
        }
        for &i in &used[2] {
            for (c, &set) in named.iter().zip(&sets) {
                let missing = (set >> world.names[i]) & 1 == 0;
                note(missing, &mut out.types, ["a", "b"][i], c);
            }
        }
    }
}

/// The disagreement of the arms on one module, or how many of them declined.
fn compare(told: &[Told], arms: &[(CountedMode, Controls)]) -> Result<Vec<bool>, String> {
    let axioms = ontology(&text(told));
    let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
    let reference = settle_rows(&rows, CountedMode::ExplicitOnly, &Controls::reference(), 1);
    let mut declined = vec![reference == Answer::Declined];
    let mut refuted = Refuted::default();
    for size in 1..=3 {
        small_models(told, size, &mut refuted);
    }
    let sound = |answer: &Answer| match answer {
        Answer::Declined => Ok(()),
        Answer::Inconsistent if refuted.any => Err("inconsistent, with a small model".to_string()),
        Answer::Inconsistent => Ok(()),
        Answer::Rows { above, types } => {
            let wrong = above
                .intersection(&refuted.above)
                .chain(types.intersection(&refuted.types));
            match wrong.into_iter().next() {
                Some(row) => Err(format!("{row:?} fails in a small model")),
                None => Ok(()),
            }
        }
    };
    sound(&reference).map_err(|e| format!("the reference: {e}"))?;
    for (mode, arm) in arms {
        let answer = settle_rows(&rows, *mode, arm, 1);
        sound(&answer).map_err(|e| format!("{mode:?} {arm:?}: {e}"))?;
        declined.push(answer == Answer::Declined);
        if answer != Answer::Declined && reference != Answer::Declined && answer != reference {
            return Err(format!(
                "{mode:?} {arm:?} gives {answer:?} and the reference {reference:?}"
            ));
        }
    }
    Ok(declined)
}

/// The smallest module that still fails, by leaving out axioms and then by putting an
/// axiom with fewer arguments, or with an earlier class, in the place of one.
fn shrink(mut told: Vec<Told>, fails: impl Fn(&[Told]) -> bool) -> Vec<Told> {
    'again: loop {
        for at in 0..told.len() {
            let mut fewer = told.clone();
            fewer.remove(at);
            if fails(&fewer) {
                told = fewer;
                continue 'again;
            }
        }
        for at in 0..told.len() {
            let weight = |t: &Told| (TEMPLATES[t.template as usize].takes, *t);
            for simpler in ground() {
                if weight(&simpler) < weight(&told[at]) {
                    let mut other = told.clone();
                    other[at] = simpler;
                    if fails(&other) {
                        told = other;
                        continue 'again;
                    }
                }
            }
        }
        return told;
    }
}

fn report(told: &[Told], shard: &str, arms: &[(CountedMode, Controls)], why: &str) -> ! {
    let least = shrink(told.to_vec(), |t| compare(t, arms).is_err());
    let why_least = compare(&least, arms).unwrap_err();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.artifacts/f24-enumerator");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{shard}.ofn"));
    let body = text(&least);
    let file = format!("# {shard}\n# {why_least}\n{PREFIXES}\nOntology(\n{body}\n)\n");
    std::fs::write(&path, file).unwrap();
    panic!(
        "{shard}: {why}\nin {}\nleast failure, written to {}:\n{body}\n{why_least}",
        text(told),
        path.display()
    );
}

fn quick_arms() -> Vec<(CountedMode, Controls)> {
    let plain = |blocking| Controls {
        blocking,
        pseudo: false,
        harvest: false,
        ..Controls::default()
    };
    vec![
        (CountedMode::Auto, Controls::default()),
        (CountedMode::ExplicitOnly, plain(Blocking::Subset)),
        (CountedMode::ExplicitOnly, plain(Blocking::Core)),
        (CountedMode::CountedOnly, Controls::default()),
    ]
}

/// Compares every module and gives how many declined, for the reference and each arm.
fn sweep(modules: &[Vec<Told>], shard: &str, arms: &[(CountedMode, Controls)]) -> Vec<usize> {
    let mut declined = vec![0; arms.len() + 1];
    for told in modules {
        match compare(told, arms) {
            Ok(one) => {
                for (sum, d) in declined.iter_mut().zip(one) {
                    *sum += usize::from(d);
                }
            }
            Err(why) => report(told, shard, arms, &why),
        }
    }
    for (at, declines) in declined.iter().enumerate() {
        assert!(
            *declines < modules.len(),
            "arm {at} of {shard} never answers"
        );
    }
    declined
}

fn all_of_size_two() -> Vec<Vec<Told>> {
    let ground = ground();
    let mut modules = BTreeSet::new();
    for (at, a) in ground.iter().enumerate() {
        for b in &ground[at..] {
            modules.insert(canonical(&[*a, *b]));
        }
    }
    modules.into_iter().collect()
}

#[test]
fn every_module_of_two_axioms_has_the_reference_answer() {
    let modules = all_of_size_two();
    let single = modules.iter().filter(|m| m.len() == 1).count();
    println!(
        "{single} modules of one axiom and {} of two",
        modules.len() - single
    );
    // Each shard is the modules of one residue, so the counts do not depend on the threads.
    let shards: Vec<Vec<Vec<Told>>> = (0..8)
        .map(|s| modules.iter().skip(s).step_by(8).cloned().collect())
        .collect();
    let declined: Vec<Vec<usize>> = std::thread::scope(|scope| {
        let runs: Vec<_> = shards
            .iter()
            .enumerate()
            .map(|(s, shard)| {
                scope.spawn(move || sweep(shard, &format!("pairs-{s}"), &quick_arms()))
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let sums: Vec<usize> = (0..=quick_arms().len())
        .map(|arm| declined.iter().map(|d| d[arm]).sum())
        .collect();
    println!("declined by the reference and by each arm: {sums:?}");
}

/// Module `at` of a shard, drawn from the shard's number and nothing else.
fn sample(ground: &[Told], shard: u64, at: u64) -> Vec<Told> {
    let mut state = ((shard << 32) | at).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut draw = |n: usize| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    };
    let size = 3 + draw(2);
    let told: Vec<Told> = (0..size)
        .map(|_| {
            // Draw the template first, so that the ones with many arguments do not prevail.
            let template = draw(TEMPLATES.len()) as u8;
            let from = ground.partition_point(|t| t.template < template);
            let to = ground.partition_point(|t| t.template <= template);
            ground[from + draw(to - from)]
        })
        .collect();
    canonical(&told)
}

fn sampled(shard: u64, count: u64) -> Vec<Vec<Told>> {
    let ground = ground();
    let modules: BTreeSet<_> = (0..count).map(|at| sample(&ground, shard, at)).collect();
    modules.into_iter().collect()
}

#[test]
fn a_sample_of_larger_modules_has_the_reference_answer() {
    let modules = sampled(0, 400);
    let declined = sweep(&modules, "sample-0", &quick_arms());
    println!(
        "{} sampled modules of up to four axioms, declined: {declined:?}",
        modules.len()
    );
}

/// The shards `F24_SHARDS`, such as `0..16`, of `F24_SHARD_SIZE` draws each. This samples the
/// modules of three and four axioms and does not cover them.
#[test]
#[ignore = "takes minutes in a release build"]
fn f24_enumerator_shards() {
    let var = |name: &str, or: &str| std::env::var(name).unwrap_or(or.to_string());
    let shards = var("F24_SHARDS", "0..8");
    let (from, to) = shards.split_once("..").unwrap();
    let (from, to): (u64, u64) = (from.parse().unwrap(), to.parse().unwrap());
    let size: u64 = var("F24_SHARD_SIZE", "4000").parse().unwrap();
    let next = std::sync::atomic::AtomicU64::new(from);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    let shard = next.fetch_add(1, Relaxed);
                    if shard >= to {
                        return;
                    }
                    let mut all: Vec<(CountedMode, Controls)> = Vec::new();
                    for arm in arms() {
                        all.push((CountedMode::ExplicitOnly, arm));
                    }
                    all.push((CountedMode::Auto, Controls::default()));
                    all.push((CountedMode::CountedOnly, Controls::default()));
                    let modules = sampled(shard, size);
                    let declined = sweep(&modules, &format!("sample-{shard}"), &all);
                    println!(
                        "shard {shard}: {} modules, declined {declined:?}",
                        modules.len()
                    );
                }
            });
        }
    });
}

/// The classifier that users call, with its optional bounds and without them.
#[test]
fn the_classifier_agrees_with_the_reference_on_small_modules() {
    let mut complete = [0; 2];
    for told in all_of_size_two().iter().step_by(5).chain(&sampled(1, 100)) {
        let axioms = ontology(&text(told));
        let rows: Vec<&K> = axioms.iter().map(|a| &a.kind).collect();
        let reference = settle_rows(&rows, CountedMode::ExplicitOnly, &Controls::reference(), 1);
        if reference == Answer::Declined {
            continue;
        }
        for (arm, bounds) in [false, true].into_iter().enumerate() {
            let limits = Limits {
                bounds,
                hybrid: bounds,
                threads: 1,
                ..Limits::default()
            };
            let found = Saturation::new().classify(&rows, None, &limits).unwrap();
            let certain = found.complete;
            complete[arm] += usize::from(certain);
            let Answer::Rows { above, .. } = &reference else {
                assert!(!certain || !found.consistent, "{}", text(told));
                continue;
            };
            assert!(found.consistent, "{}", text(told));
            let tax = &found.taxonomy;
            let mut rows = Pairs::new();
            for a in tax.classes() {
                let node = tax.node_of(a).unwrap();
                // The bottom node has no list of what is above it, which is every class.
                if node == crate::classify::taxonomy::BOTTOM_NODE {
                    if short(a.as_str()) != "Nothing" {
                        let all = tax
                            .classes()
                            .map(|b| (short(a.as_str()), short(b.as_str())));
                        rows.extend(all);
                        rows.insert((short(a.as_str()), "Nothing".to_string()));
                    }
                    continue;
                }
                let up = tax.ancestors(node).into_iter().chain([node]);
                for b in up.flat_map(|n| &tax.node(n).classes) {
                    rows.insert((short(a.as_str()), short(b.as_str())));
                }
            }
            let told = text(told);
            for row in &rows {
                assert!(above.contains(row), "{row:?} is not entailed by {told}");
            }
            if certain {
                let named = |p: &&(String, String)| p.0 != "Nothing" && p.1 != "Thing";
                let missing = above.iter().filter(named).find(|p| !rows.contains(p));
                assert_eq!(missing, None, "with bounds {bounds}: {told}");
            }
        }
    }
    println!("complete without and with bounds: {complete:?}");
    assert!(complete.iter().all(|&n| n > 0));
}

#[test]
fn a_failure_is_made_smaller() {
    let ground = ground();
    let told = sample(&ground, 7, 3);
    assert!(told.len() >= 3);
    // A made-up failure that needs one axiom of a property and nothing of the rest.
    let fails = |t: &[Told]| {
        t.iter()
            .any(|t| TEMPLATES[t.template as usize].takes[1] > 0)
    };
    let mut told = told;
    told.push(*ground.iter().find(|t| t.template == 8).unwrap());
    let least = shrink(told, fails);
    assert_eq!(least.len(), 1);
    assert!(fails(&least));
    assert_eq!(TEMPLATES[least[0].template as usize].takes, [0, 1, 0]);
}

#[test]
fn renamed_modules_are_one_module() {
    let ground = ground();
    let count = |template: u8| {
        let of: BTreeSet<_> = ground
            .iter()
            .filter(|t| t.template == template)
            .map(|t| canonical(&[*t]))
            .collect();
        of.len()
    };
    // one inclusion between two classes, and one restriction with and one without a cycle
    assert_eq!(count(0), 1);
    assert_eq!(count(1), 2);
    // a property within the other one, and within its own inverse
    assert_eq!(count(14), 2);
    let again = canonical(&sample(&ground, 3, 9));
    assert_eq!(canonical(&again), again);
}
