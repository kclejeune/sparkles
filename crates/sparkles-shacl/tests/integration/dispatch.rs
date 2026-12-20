//! Write-time validation dispatched by predicate, side and target class: scripted
//! writes over fixtures that exercise the dispatch index, the shared term mapping of the
//! two states and the reverse-walk budget. After every write the guard's counts,
//! decision and new results are checked against full validations of the states before
//! and after it, in `warn` mode and in grandfather `reject` mode.

use super::incremental::{blocking, config, full, identity, is_blocking, minus};
use sparkles_core::Error;
use sparkles_core::guard::{GuardMode, GuardStatus, Strategy, ValidationSummary};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::sparql::update::update;
use sparkles_core::store::{Store, StoreOptions};
use sparkles_shacl::Shapes;
use sparkles_shacl::guard::{self, BaselinePolicy, SetOutcome};
use sparkles_shacl::incremental::Tuning;
use std::collections::BTreeSet;

const PRE: &str = "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .\n";
const RDF_TYPE: &str = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>";
const SUB: &str = "<http://www.w3.org/2000/01/rdf-schema#subClassOf>";

fn ex(local: &str) -> String {
    format!("<http://ex.org/{local}>")
}

/// One write: triples to delete and to insert (N-Triples, without the final dot), and
/// what the guard must report for it in `warn` mode (`None`: anything).
struct Write {
    del: Vec<String>,
    ins: Vec<String>,
    strategy: Option<Strategy>,
    fallback: Option<Option<&'static str>>,
    focus: Option<u64>,
}

fn write(del: &[String], ins: &[String]) -> Write {
    Write {
        del: del.to_vec(),
        ins: ins.to_vec(),
        strategy: None,
        fallback: None,
        focus: None,
    }
}

impl Write {
    fn incremental(mut self, focus: u64) -> Write {
        self.strategy = Some(Strategy::Incremental);
        self.fallback = Some(None);
        self.focus = Some(focus);
        self
    }
    fn expect(mut self, strategy: Strategy, fallback: Option<&'static str>) -> Write {
        self.strategy = Some(strategy);
        self.fallback = Some(fallback);
        self
    }
}

/// A result identity without a blank-node source shape, which each parse of the
/// shapes labels afresh.
fn norm(json: &str) -> String {
    let mut r: serde_json::Value = serde_json::from_str(json).unwrap();
    if r["sourceShape"]["type"] == "bnode" {
        r.as_object_mut().unwrap().remove("sourceShape");
    }
    r.to_string()
}

fn norms(v: &[String]) -> Vec<String> {
    let mut v: Vec<String> = v.iter().map(|j| norm(j)).collect();
    v.sort();
    v
}

fn load(store: &Store, data: &BTreeSet<String>) {
    if data.is_empty() {
        return;
    }
    let nt: String = data.iter().map(|t| format!("{t} .\n")).collect();
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();
}

/// Run `writes` over `data` under `shapes` in `warn` mode and in grandfather `reject`
/// mode, checking each against full validation.
fn check(name: &str, shapes: &str, data: &[String], writes: &[Write], tuning: Option<Tuning>) {
    let text = format!("{PRE}{shapes}");
    let parsed = Shapes::parse(&text, RdfFormat::Turtle, None).unwrap();
    for (mode, policy) in [
        (GuardMode::Warn, BaselinePolicy::Strict),
        (GuardMode::Reject, BaselinePolicy::Grandfather),
    ] {
        let ctx = |step: usize| format!("{name} {mode:?} {policy:?} write {step}");
        let store = Store::in_memory(StoreOptions::default());
        let mut state: BTreeSet<String> = data.iter().cloned().collect();
        load(&store, &state);
        let g = match guard::set_config(&store, Some(config(mode, policy, &text))).unwrap() {
            SetOutcome::Installed(g, _) => g,
            other => panic!(
                "{name}: not installed: {:?}",
                matches!(other, SetOutcome::Removed)
            ),
        };
        if let Some(t) = tuning {
            g.set_tuning(t);
        }
        let mut before = norms(&full(&state, &parsed).0);
        for (step, w) in writes.iter().enumerate() {
            let mut next = state.clone();
            for t in &w.del {
                next.remove(t);
            }
            for t in &w.ins {
                next.insert(t.clone());
            }
            let mut u = String::new();
            if !w.del.is_empty() {
                u.push_str(&format!("DELETE DATA {{ {} }} ;\n", w.del.join(" . ")));
            }
            u.push_str(&format!("INSERT DATA {{ {} }}", w.ins.join(" . ")));
            let (after, after_c) = full(&next, &parsed);
            let after = norms(&after);
            let introduced = minus(&after, &before);
            let new_blocking = introduced.iter().filter(|j| is_blocking(j)).count() as u64;
            let should_reject = mode == GuardMode::Reject && next != state && new_blocking > 0;
            let res = update(&store, &u, &QueryOptions::default());
            if next == state {
                // a write that changes nothing commits nothing to validate
                assert!(res.is_ok(), "no-op write failed: {}", ctx(step));
                continue;
            }
            let s: ValidationSummary = match res {
                Err(Error::Rejected(r)) => {
                    assert!(
                        should_reject,
                        "rejected, full validation passes: {}",
                        ctx(step)
                    );
                    r.summary
                }
                Err(e) => panic!("{e}: {}", ctx(step)),
                Ok(st) => {
                    assert!(
                        !should_reject,
                        "accepted, full validation rejects: {}",
                        ctx(step)
                    );
                    let commit = st
                        .commit
                        .unwrap_or_else(|| panic!("no commit: {}", ctx(step)));
                    let v = commit
                        .validation
                        .unwrap_or_else(|| panic!("not validated: {}", ctx(step)));
                    (*v).clone()
                }
            };
            if s.status != GuardStatus::Skipped {
                assert_eq!(s.by_severity, after_c, "counts: {}", ctx(step));
                assert_eq!(s.total as usize, after.len(), "total: {}", ctx(step));
                assert_eq!(s.blocking, blocking(&after_c), "blocking: {}", ctx(step));
                let listed: Vec<String> = s.results.iter().map(identity).collect();
                let listed = norms(&listed);
                assert!(
                    minus(&listed, &after).is_empty(),
                    "listed results the state does not have: {}",
                    ctx(step)
                );
                assert!(
                    minus(&introduced, &listed).is_empty(),
                    "new results not listed: {}",
                    ctx(step)
                );
                if policy == BaselinePolicy::Grandfather {
                    assert_eq!(
                        s.introduced,
                        Some(new_blocking),
                        "introduced: {}",
                        ctx(step)
                    );
                }
            } else {
                assert_eq!(
                    after,
                    before,
                    "a skipped write changed results: {}",
                    ctx(step)
                );
            }
            if mode == GuardMode::Warn {
                if let Some(st) = w.strategy {
                    assert_eq!(s.strategy, st, "strategy ({:?}): {}", s.fallback, ctx(step));
                }
                if let Some(f) = w.fallback {
                    assert_eq!(s.fallback.as_deref(), f, "fallback: {}", ctx(step));
                }
                if let Some(n) = w.focus {
                    assert_eq!(s.focus_nodes, Some(n), "focus nodes: {}", ctx(step));
                }
            }
            if !should_reject {
                state = next;
                before = after;
            }
        }
    }
}

/// 10,000 disjoint local shapes, each with its own class target and predicate: a write
/// of one predicate, or one type, validates one shape on one node.
#[test]
fn ten_thousand_disjoint_local_shapes_dispatch_one_shape() {
    let n = 10_000;
    let mut shapes = String::new();
    for i in 0..n {
        shapes.push_str(&format!(
            "ex:S{i} a sh:NodeShape ; sh:targetClass ex:C{i} ; \
             sh:property [ sh:path ex:p{i} ; sh:minCount 1 ; sh:maxCount 1 ] .\n"
        ));
    }
    let mut data = Vec::new();
    for i in 0..n {
        data.push(format!(
            "{} {RDF_TYPE} {}",
            ex(&format!("n{i}")),
            ex(&format!("C{i}"))
        ));
        if i % 2 == 0 {
            data.push(format!(
                "{} {} \"v\"",
                ex(&format!("n{i}")),
                ex(&format!("p{i}"))
            ));
        }
    }
    let p =
        |i: usize, v: &str| format!("{} {} \"{v}\"", ex(&format!("n{i}")), ex(&format!("p{i}")));
    let ty = |i: usize, c: usize| {
        format!(
            "{} {RDF_TYPE} {}",
            ex(&format!("n{i}")),
            ex(&format!("C{c}"))
        )
    };
    let writes = [
        // one changed predicate: one shape, one node
        write(&[], &[p(5, "x")]).incremental(1),
        write(&[p(4, "v")], &[]).incremental(1),
        // a second value breaks sh:maxCount
        write(&[], &[p(4, "a"), p(4, "b")]).incremental(1),
        // one changed type: only the shape that targets the class, though n3 is the
        // target of another class too
        write(&[], &[ty(3, 9)]).incremental(1),
        write(&[ty(3, 9)], &[]).incremental(0),
        // a predicate no shape reads is skipped
        write(&[], &[format!("{} {} \"z\"", ex("n1"), ex("unread"))]),
    ];
    check("disjoint", &shapes, &data, &writes, None);
}

/// Recursive and disconnected reads coexist with local shapes.
#[test]
fn mixed_global_and_local_shapes() {
    let shapes = r#"
ex:Person a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
ex:Tree a sh:NodeShape ; sh:targetNode ex:root ;
  sh:property [ sh:path ex:child ; sh:node ex:Tree ] ;
  sh:property [ sh:path ex:label ; sh:maxCount 1 ] .
ex:Unique a sh:NodeShape ; sh:targetNode ex:root ;
  sh:sparql [ sh:select "SELECT $this WHERE { ?a <http://ex.org/code> ?c . ?b <http://ex.org/code> ?c . FILTER (?a != ?b) }" ] .
ex:Email a sh:NodeShape ; sh:targetObjectsOf ex:email ;
  sh:property [ sh:path [ sh:inversePath ex:email ] ; sh:maxCount 1 ] .
"#;
    let data = vec![
        format!("{} {RDF_TYPE} {}", ex("al"), ex("Person")),
        format!("{} {} \"Al\"", ex("al"), ex("name")),
        format!("{} {} {}", ex("root"), ex("child"), ex("c1")),
        format!("{} {} \"one\"", ex("c1"), ex("label")),
        format!("{} {} \"al@ex\"", ex("al"), ex("email")),
    ];
    let writes = [
        // Only the class target changes.
        {
            let mut w = write(&[], &[format!("{} {RDF_TYPE} {}", ex("bo"), ex("Person"))]);
            w.strategy = Some(Strategy::Incremental);
            w
        },
        write(&[], &[format!("{} {} \"two\"", ex("c1"), ex("label"))]),
        write(&[], &[format!("{} {} \"al@ex\"", ex("bo"), ex("email"))]),
        write(
            &[],
            &[
                format!("{} {} \"x\"", ex("al"), ex("code")),
                format!("{} {} \"x\"", ex("bo"), ex("code")),
            ],
        ),
        write(
            &[format!("{} {} \"two\"", ex("c1"), ex("label"))],
            &[format!("{} {} \"Bo\"", ex("bo"), ex("name"))],
        ),
    ];
    check("mixed", shapes, &data, &writes, None);
}

/// A high-degree reverse star: 2,000 nodes link to one hub, and a change at the hub is
/// read by every one of them. Under a small visit budget the reverse walk stops as soon
/// as it passes the budget and the write is validated in full; under the default budget
/// it is validated on the 2,000 nodes.
#[test]
fn high_degree_reverse_star_stops_at_the_budget() {
    let shapes = r#"
ex:Linker a sh:NodeShape ; sh:targetSubjectsOf ex:link ;
  sh:property [ sh:path ex:link ; sh:node ex:Hub ] .
ex:Hub a sh:NodeShape ; sh:property [ sh:path ex:q ; sh:maxCount 1 ] .
"#;
    let n = 2000;
    let mut data = Vec::new();
    for i in 0..n {
        data.push(format!(
            "{} {} {}",
            ex(&format!("s{i}")),
            ex("link"),
            ex("hub")
        ));
    }
    let q = |v: &str| format!("{} {} \"{v}\"", ex("hub"), ex("q"));
    // the share of a shape's focus nodes does not decide here
    let wide = Tuning {
        max_share: 1.0,
        ..Tuning::default()
    };
    let small = Tuning {
        max_visit: 100,
        ..wide
    };
    let writes = [
        write(&[], &[q("a")]).expect(Strategy::Full, Some("budget")),
        write(&[], &[q("b")]).expect(Strategy::Full, Some("budget")),
        // a change no reverse walk reads stays incremental
        write(&[], &[format!("{} {} {}", ex("t"), ex("link"), ex("hub2"))]).incremental(1),
    ];
    check("star-small", shapes, &data, &writes, Some(small));
    let writes = [
        write(&[], &[q("a")]).incremental(n),
        write(&[], &[q("b")]).incremental(n),
        write(&[q("a")], &[]).incremental(n),
    ];
    check("star-default", shapes, &data, &writes, Some(wide));
}

/// Inverse paths read the incoming edges of the focus node and the value nodes'
/// outgoing ones.
#[test]
fn inverse_paths() {
    let shapes = r#"
ex:Parent a sh:NodeShape ; sh:targetClass ex:Parent ;
  sh:property [ sh:path [ sh:inversePath ex:parent ] ; sh:minCount 1 ; sh:node ex:Named ] .
ex:Named a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:minCount 1 ] .
"#;
    let data = vec![
        format!("{} {RDF_TYPE} {}", ex("p"), ex("Parent")),
        format!("{} {} {}", ex("k1"), ex("parent"), ex("p")),
        format!("{} {} \"K1\"", ex("k1"), ex("name")),
    ];
    let writes = [
        write(&[], &[format!("{} {} {}", ex("k2"), ex("parent"), ex("p"))]).incremental(1),
        write(&[], &[format!("{} {} \"K2\"", ex("k2"), ex("name"))]).incremental(1),
        write(&[format!("{} {} \"K1\"", ex("k1"), ex("name"))], &[]).incremental(1),
        write(
            &[
                format!("{} {} {}", ex("k1"), ex("parent"), ex("p")),
                format!("{} {} {}", ex("k2"), ex("parent"), ex("p")),
            ],
            &[],
        )
        .incremental(1),
        // a name on a node that is no one's child reaches no parent
        write(&[], &[format!("{} {} \"X\"", ex("x"), ex("name"))]).incremental(0),
    ];
    check("inverse", shapes, &data, &writes, None);
}

/// Adding and deleting `rdfs:subClassOf` edges changes the instances of the classes
/// above; class targets of unrelated classes are not reached.
#[test]
fn subclass_insertion_and_deletion() {
    let shapes = r#"
ex:AgentShape a sh:NodeShape ; sh:targetClass ex:Agent ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .
ex:ThingShape a sh:NodeShape ; sh:targetClass ex:Thing ;
  sh:property [ sh:path ex:id ; sh:minCount 1 ] .
ex:Typed a sh:NodeShape ; sh:targetNode ex:x ;
  sh:property [ sh:path ex:owner ; sh:class ex:Agent ] .
"#;
    let data = vec![
        format!("{} {SUB} {}", ex("Robot"), ex("Agent")),
        format!("{} {SUB} {}", ex("Android"), ex("Robot")),
        format!("{} {RDF_TYPE} {}", ex("r1"), ex("Robot")),
        format!("{} {} \"R1\"", ex("r1"), ex("name")),
        format!("{} {RDF_TYPE} {}", ex("a1"), ex("Android")),
        format!("{} {RDF_TYPE} {}", ex("t1"), ex("Thing")),
        format!("{} {} \"1\"", ex("t1"), ex("id")),
        format!("{} {} {}", ex("x"), ex("owner"), ex("a1")),
    ];
    let writes = [
        // a1 has no name; deleting Robot ⊑ Agent removes both robots from the targets
        // and makes x's owner no Agent
        write(&[format!("{} {SUB} {}", ex("Robot"), ex("Agent"))], &[])
            .expect(Strategy::Incremental, None),
        write(&[], &[format!("{} {SUB} {}", ex("Robot"), ex("Agent"))])
            .expect(Strategy::Incremental, None),
        // Android ⊑ Thing: a1 becomes a Thing without an id
        write(&[], &[format!("{} {SUB} {}", ex("Android"), ex("Thing"))])
            .expect(Strategy::Incremental, None),
        write(&[format!("{} {SUB} {}", ex("Android"), ex("Robot"))], &[])
            .expect(Strategy::Incremental, None),
        // a type below no target class reaches no class target
        write(&[], &[format!("{} {RDF_TYPE} {}", ex("r1"), ex("Other"))]).incremental(0),
    ];
    check("subclass", shapes, &data, &writes, None);
}

/// One write that puts two classes of one node under two new superclasses: each
/// changed branch reaches the class targets above it, though the node is an instance of
/// both changed classes.
#[test]
fn subclass_changes_on_two_branches_of_one_node() {
    let shapes = r#"
ex:CShape a sh:NodeShape ; sh:targetClass ex:C ;
  sh:property [ sh:path ex:c ; sh:minCount 1 ] .
ex:DShape a sh:NodeShape ; sh:targetClass ex:D ;
  sh:property [ sh:path ex:d ; sh:minCount 1 ] .
"#;
    let data = vec![
        format!("{} {RDF_TYPE} {}", ex("x"), ex("A")),
        format!("{} {RDF_TYPE} {}", ex("x"), ex("B")),
        format!("{} {RDF_TYPE} {}", ex("y"), ex("B")),
    ];
    let both = [
        format!("{} {SUB} {}", ex("A"), ex("C")),
        format!("{} {SUB} {}", ex("B"), ex("D")),
    ];
    // the same, with the changed classes in the other order of their ids
    let swapped = [
        format!("{} {SUB} {}", ex("B"), ex("C")),
        format!("{} {SUB} {}", ex("A"), ex("D")),
    ];
    let writes = [
        write(&[], &both).expect(Strategy::Incremental, None),
        write(&both, &[]).expect(Strategy::Incremental, None),
        write(&[], &swapped).expect(Strategy::Incremental, None),
        write(&swapped, &both).expect(Strategy::Incremental, None),
        write(&both, &[]).expect(Strategy::Incremental, None),
    ];
    check("two-branches", shapes, &data, &writes, None);
}

/// A change at the tail reaches the target through the recursive path.
#[test]
fn recursive_shapes() {
    let shapes = r#"
ex:List a sh:NodeShape ; sh:targetNode ex:head ;
  sh:property [ sh:path ex:next ; sh:maxCount 1 ; sh:node ex:List ] .
ex:Item a sh:NodeShape ; sh:targetSubjectsOf ex:value ;
  sh:property [ sh:path ex:value ; sh:datatype <http://www.w3.org/2001/XMLSchema#string> ] .
"#;
    let data = vec![
        format!("{} {} {}", ex("head"), ex("next"), ex("e1")),
        format!("{} {} {}", ex("e1"), ex("next"), ex("e2")),
        format!("{} {} \"a\"", ex("e1"), ex("value")),
    ];
    let writes = [
        write(&[], &[format!("{} {} {}", ex("e2"), ex("next"), ex("e3"))])
            .expect(Strategy::Incremental, None),
        write(&[], &[format!("{} {} {}", ex("e2"), ex("next"), ex("e4"))]),
        write(
            &[],
            &[format!(
                "{} {} \"5\"^^<http://www.w3.org/2001/XMLSchema#integer>",
                ex("e2"),
                ex("value")
            )],
        ),
        write(&[format!("{} {} {}", ex("e2"), ex("next"), ex("e4"))], &[]),
    ];
    check("recursive", shapes, &data, &writes, None);
}

/// Shape constants the store does not have yet are local ids before the write that
/// adds them and store ids after it, and the other way round for a write that is
/// rejected or deleted again.
#[test]
fn local_to_store_term_transitions() {
    let shapes = r#"
ex:Later a sh:NodeShape ; sh:targetClass ex:LaterClass ;
  sh:property [ sh:path ex:status ; sh:in ( ex:fresh ex:stale ) ] ;
  sh:property [ sh:path ex:tag ; sh:hasValue "brand-new" ] .
ex:Pinned a sh:NodeShape ; sh:targetNode ex:pinned ;
  sh:property [ sh:path ex:ref ; sh:hasValue ex:anchor ] .
"#;
    let data = vec![format!("{} {} \"x\"", ex("other"), ex("misc"))];
    let writes = [
        // the target class, the target node and the constants arrive
        write(
            &[],
            &[
                format!("{} {RDF_TYPE} {}", ex("l1"), ex("LaterClass")),
                format!("{} {} {}", ex("l1"), ex("status"), ex("fresh")),
            ],
        ),
        write(&[], &[format!("{} {} \"brand-new\"", ex("l1"), ex("tag"))]),
        write(
            &[],
            &[format!(
                "{} {} {}",
                ex("pinned"),
                ex("ref"),
                ex("elsewhere")
            )],
        ),
        write(
            &[],
            &[format!("{} {} {}", ex("pinned"), ex("ref"), ex("anchor"))],
        ),
        write(
            &[format!("{} {} {}", ex("l1"), ex("status"), ex("fresh"))],
            &[format!("{} {} {}", ex("l1"), ex("status"), ex("rotten"))],
        ),
    ];
    check("terms", shapes, &data, &writes, None);
}

#[test]
fn switching_inverse_branches_preserves_prior_violations() {
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetNode ex:a, ex:b, ex:prior ;
  sh:property [ sh:path ( [ sh:inversePath ex:owner ] ex:ok ) ; sh:minCount 1 ] .
"#;
    let owner = |who| format!("{} {} {}", ex("child"), ex("owner"), ex(who));
    let ok = format!("{} {} {}", ex("child"), ex("ok"), ex("yes"));
    let data = [owner("a"), ok.clone()];
    let writes = [
        write(&[owner("a")], &[owner("b")]).incremental(2),
        write(std::slice::from_ref(&ok), &[]).incremental(1),
        write(&[], &[ok]).incremental(1),
    ];
    check("inverse branches", shapes, &data, &writes, None);
}

#[test]
fn dead_end_reverse_frontiers_exhaust_the_guard_budget() {
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetNode ex:prior ;
  sh:property [ sh:path ( ex:absent ex:link ex:value ) ; sh:minCount 1 ] .
"#;
    let data: Vec<_> = (0..128)
        .map(|i| format!("{} {} {}", ex(&format!("n{i}")), ex("link"), ex("hub")))
        .collect();
    let edge = format!("{} {} {}", ex("hub"), ex("value"), ex("x"));
    check(
        "dead ends",
        shapes,
        &data,
        &[
            write(&[], std::slice::from_ref(&edge)).expect(Strategy::Full, Some("budget")),
            write(&[edge], &[]).expect(Strategy::Full, Some("budget")),
        ],
        Some(Tuning {
            max_visit: 4,
            ..Default::default()
        }),
    );
}

#[test]
fn inverse_path_and_target_move_in_the_same_write() {
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetObjectsOf ex:select ;
  sh:property [ sh:path ( [ sh:inversePath ex:owner ] ex:value ) ; sh:minCount 1 ] .
"#;
    let select = |who| format!("{} {} {}", ex("list"), ex("select"), ex(who));
    let owner = |who| format!("{} {} {}", ex("child"), ex("owner"), ex(who));
    let value = format!("{} {} {}", ex("child"), ex("value"), ex("ok"));
    let data = [select("prior"), select("a"), owner("a"), value.clone()];
    let writes = [
        write(
            &[select("a"), owner("a"), value.clone()],
            &[select("b"), owner("b")],
        ),
        write(&[], std::slice::from_ref(&value)),
        write(&[select("b"), owner("b")], &[select("a"), owner("a")]),
    ];
    let writes = writes.map(|write| write.expect(Strategy::Incremental, None));
    check("target and inverse path", shapes, &data, &writes, None);
}

#[test]
fn mutual_recursion_closes_cycles_in_both_states() {
    let shapes = r#"
ex:A a sh:NodeShape ; sh:targetNode ex:a, ex:isolated ;
  sh:property [ sh:path ex:left ; sh:node ex:B ] .
ex:B a sh:NodeShape ; sh:property [ sh:path ex:right ; sh:node ex:A ] ;
  sh:property [ sh:path ex:name ; sh:maxCount 1 ] .
"#;
    let edge = |s, p, o| format!("{} {} {}", ex(s), ex(p), ex(o));
    let data = [
        edge("a", "left", "b"),
        edge("b", "right", "c"),
        edge("c", "left", "d"),
        edge("d", "right", "a"),
        edge("d", "name", "one"),
    ];
    let writes = [
        write(&[], &[edge("d", "name", "two")]),
        write(&[edge("b", "right", "c")], &[edge("b", "right", "a")]),
        write(&[], &[edge("b", "right", "c")]),
        write(&[edge("d", "name", "one")], &[]),
    ]
    .map(|w| w.expect(Strategy::Incremental, None));
    check("mutual recursion", shapes, &data, &writes, None);
}

#[test]
fn disconnected_sparql_watches_only_matching_deltas() {
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetNode ex:a, ex:b ;
 sh:sparql [ sh:select "SELECT $this WHERE { $this <http://ex.org/v> ?v . <http://ex.org/config> <http://ex.org/limit> ?m . FILTER (?v > ?m) }" ] .
"#;
    let value = |s, p, n| {
        format!(
            "{} {} \"{n}\"^^<http://www.w3.org/2001/XMLSchema#integer>",
            ex(s),
            ex(p)
        )
    };
    let data = [
        value("a", "v", 3),
        value("b", "v", 6),
        value("config", "limit", 4),
    ];
    let writes = [
        write(&[], &[value("other", "limit", 0)]).incremental(0),
        write(&[value("a", "v", 3)], &[value("a", "v", 5)]).incremental(1),
        write(
            &[value("config", "limit", 4)],
            &[value("config", "limit", 7)],
        )
        .expect(Strategy::Incremental, Some("sparql")),
        write(
            &[value("config", "limit", 7)],
            &[value("config", "limit", 2), value("b", "v", 1)],
        ),
        write(&[value("config", "limit", 2)], &[]),
    ];
    check("disconnected join", shapes, &data, &writes, None);
}

#[test]
fn recursive_negation_uses_the_full_validators_cycle_rule() {
    let shapes = r#"
ex:S a sh:NodeShape ; sh:targetNode ex:a ;
  sh:property [ sh:path ex:next ; sh:not ex:S ] ;
  sh:property [ sh:path ex:error ; sh:maxCount 0 ] .
"#;
    let edge = |s, p, o| format!("{} {} {}", ex(s), ex(p), ex(o));
    let data = [
        edge("a", "next", "b"),
        edge("b", "next", "c"),
        edge("c", "next", "a"),
    ];
    let writes = [
        write(&[], &[edge("c", "error", "one")]),
        write(&[edge("c", "next", "a")], &[]),
        write(&[edge("c", "error", "one")], &[edge("c", "next", "b")]),
        write(&[edge("b", "next", "c")], &[]),
    ]
    .map(|w| w.expect(Strategy::Incremental, None));
    check("negative cycle", shapes, &data, &writes, None);
}
