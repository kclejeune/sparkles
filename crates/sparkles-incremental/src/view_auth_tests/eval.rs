//! Containment of protections whose patterns the caller and the view evaluate apart:
//! a pattern that reads the clock, and a caller whose guards are decided at each
//! snapshot (spec F13 §6.1).

use super::*;
use sparkles_core::access::{Decider, Exemptions, GuardDecision, GuardSnapshot, Preparation};

const DATED: &str = r#"@prefix : <http://ex/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:a :age 30 ; :until "2030-01-01T00:00:00Z"^^xsd:dateTime ; :owner "alice" .
:b :age 40 ; :owner "bob" .
"#;
const AGES: &str = "SELECT ?s ?a WHERE { ?s <http://ex/age> ?a }";
const GUARDED: &str = "urn:x-test:guarded/*";

fn dated() -> Store {
    let s = Store::in_memory(StoreOptions::default());
    s.load(&[sparkles_core::io::Source::from_bytes(
        DATED.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .expect("load");
    s
}

fn alice() -> Caller {
    Caller {
        user: Some("alice".into()),
        ..Default::default()
    }
}

fn define_ages(rt: &Runtime, s: &Store, principal: &str) {
    let mut def = ViewDef::table(AGES.to_string());
    def.principal = Some(principal.into());
    rt.put(s, "ages", def).unwrap();
    rt.round(s);
}

fn direct_rows(s: &Store, caller: &Arc<GraphAccess>) -> usize {
    sparkles_core::sparql::query(
        s.snapshot(),
        AGES,
        &sparkles_core::sparql::QueryOptions {
            graphs: Some(caller.clone()),
            no_cache: true,
            ..Default::default()
        },
    )
    .expect("query")
    .test_application_rows()
    .len()
}

fn instant(t: &str) -> oxsdatatypes::DateTime {
    t.parse().expect("a dateTime")
}

/// A pattern that reads the clock lets other triples through on the same commit at
/// another time, so a caller with the view's own protection and attributes is not
/// contained, while a lift of its own, unrestricted access and a grant that names the
/// view still read it.
#[test]
fn a_pattern_that_reads_the_clock_is_not_contained() {
    let s = dated();
    let clock = protection(
        "current",
        Some("?s <http://ex/until> ?t FILTER(?t > NOW())"),
    );
    let snap = s.snapshot();
    let passing = |t: &str| {
        sparkles_core::sparql::ctx::at_test_clock(instant(t), || {
            match sparkles_core::access::triples::passes(
                &snap,
                &clock,
                &alice(),
                &Limits::default(),
            )
            .expect("pattern")
            {
                sparkles_core::access::triples::Passes::Keys { set, .. } => set.len(),
                sparkles_core::access::triples::Passes::All => usize::MAX,
                sparkles_core::access::triples::Passes::None => 0,
            }
        })
    };
    assert_eq!(passing("2029-06-01T00:00:00Z"), 1, "before the date");
    assert_eq!(
        passing("2031-06-01T00:00:00Z"),
        0,
        "after it, on the same commit"
    );

    let principal = protected(&["default"], &clock, Graphs::none(), alice());
    let caller = protected(&["default"], &clock, Graphs::none(), alice());
    let policy = Policy::with(&[("dated", Some(principal))]);
    let rt = runtime(&s, &policy);
    sparkles_core::sparql::ctx::at_test_clock(instant("2029-06-01T00:00:00Z"), || {
        define_ages(&rt, &s, "dated");
    });
    let decided = rt
        .authorize_view("ages", Some(&caller), ViewOp::Read)
        .unwrap();
    assert!(!decided.allowed(), "{decided:?}");
    assert_eq!(decided.reason(), "evaluation");
    assert_eq!(
        code(&read(&rt, &s, "ages", &caller).unwrap_err()),
        "view-access"
    );
    assert!(
        !covers(Some(&caller), Some(&caller)),
        "not even against itself"
    );

    // the view's own rows, as an unrestricted reader reads them
    let rows = read_at(&rt, &s, "ages", None, None).unwrap();
    assert_eq!(rows, 1);
    let lifted = protected(&["default"], &clock, Graphs::All, alice());
    assert_eq!(read(&rt, &s, "ages", &lifted).unwrap(), rows);
    let named = Arc::new(GraphAccess {
        views: ViewGrants::new(["ages".to_string()], Some("carol")),
        ..(*caller).clone()
    });
    assert_eq!(
        rt.authorize_view("ages", Some(&named), ViewOp::Read)
            .unwrap(),
        ViewDecision::Allow(super::super::ViewAllow::Declassified)
    );
}

/// A pattern whose result depends on the snapshot and the caller alone is contained
/// for the same caller, and the caller's own read holds every row of the view.
#[test]
fn a_stable_pattern_that_binds_the_caller_is_contained() {
    let s = dated();
    let own = protection("own", Some("?s <http://ex/owner> ?user"));
    let principal = protected(&["default"], &own, Graphs::none(), alice());
    let caller = protected(&["default"], &own, Graphs::none(), alice());
    let policy = Policy::with(&[("own", Some(principal))]);
    let rt = runtime(&s, &policy);
    define_ages(&rt, &s, "own");
    assert_eq!(
        rt.authorize_view("ages", Some(&caller), ViewOp::Read)
            .unwrap(),
        ViewDecision::Allow(super::super::ViewAllow::Contained)
    );
    let rows = read(&rt, &s, "ages", &caller).unwrap();
    assert_eq!(rows, 1);
    assert_eq!(direct_rows(&s, &caller), rows);
}

struct NoExemption;

impl GuardDecision for NoExemption {
    fn exempt(&self, _: &Arc<sparkles_core::store::Snapshot>) -> Vec<String> {
        Vec::new()
    }

    fn exempt_controlled(
        &self,
        _: &GuardSnapshot<'_>,
        prep: &Preparation,
    ) -> sparkles_core::Result<Exemptions> {
        Exemptions::new(prep)
    }
}

/// Grant sets whose graphs and protections are equal once their guards are closed,
/// with the guard fixed by the grants (`fixed`), decided at each snapshot
/// (`deciding`) and decided at one (`bound`). A pattern protection is in force.
fn guarded_callers(s: &Store) -> [Arc<GraphAccess>; 3] {
    let own = protection("own", Some("?s <http://ex/owner> ?user"));
    let with = |read: Graphs| {
        Arc::new(GraphAccess::with_triples(
            read,
            Graphs::none(),
            TripleRules {
                rules: vec![Rule {
                    protection: own.clone(),
                    read: Graphs::none(),
                    write: Graphs::none(),
                }],
                caller: alice(),
                limits: Limits::default(),
            },
        ))
    };
    let graphs = rule(&["default", "urn:ev:accepted"]);
    let fixed = with(graphs.guarded(GUARDED, &[]));
    let deciding = with(graphs.guarded_by(GUARDED, Decider(Arc::new(NoExemption))));
    let bound = deciding.bound(&s.snapshot());
    [fixed, deciding, bound]
}

/// This store has no projection outputs. A single read can prove that an
/// earlier stored fact cannot affect it. A watch cannot assume that forever.
#[test]
fn binding_guards_are_decided_for_one_publication_only() {
    let s = dated();
    let [fixed, deciding, bound] = guarded_callers(&s);
    assert_eq!(fixed.guards_closed(), deciding.guards_closed());
    assert_eq!(fixed.guards_closed(), bound.guards_closed());
    for order in [
        [&fixed, &deciding, &bound],
        [&bound, &deciding, &fixed],
        [&deciding, &fixed, &bound],
    ] {
        let policy = Policy::with(&[("own", Some(fixed.clone()))]);
        let rt = runtime(&s, &policy);
        define_ages(&rt, &s, "own");
        for c in order {
            for _ in 0..2 {
                let d = rt.authorize_view("ages", Some(c), ViewOp::Read).unwrap();
                assert!(d.allowed(), "{d:?}");
                assert!(rt.readable_by("ages", Some(c)));
                assert!(rt.get_readable(&s, "ages", Some(c)).unwrap().1);
                assert!(rt.list_readable(&s, Some(c))[0].1);
                assert_eq!(read(&rt, &s, "ages", c).unwrap(), direct_rows(&s, c));
                assert_eq!(
                    rt.authorize_view("ages", Some(c), ViewOp::Watch)
                        .unwrap()
                        .allowed(),
                    Arc::ptr_eq(c, &fixed)
                );
            }
        }
    }
    assert!(covers(Some(&fixed), Some(&fixed)));
    assert!(!covers(Some(&deciding), Some(&fixed)));
    assert!(!covers(Some(&bound), Some(&fixed)));
    // without a pattern in force, a guard decided at each snapshot is contained
    let plain = |g: Graphs| Arc::new(GraphAccess::graphs(g, Graphs::none()));
    assert!(covers(
        Some(&plain(
            rule(&["default"]).guarded_by(GUARDED, Decider(Arc::new(NoExemption)))
        )),
        Some(&plain(rule(&["default"]).guarded(GUARDED, &[]))),
    ));
}

/// The aggregate spelling is invisible when the policy projects just
/// the group key. Filtering on that spelling still refuses containment.
#[test]
fn only_unobserved_extrema_are_stable() {
    let s = dated();
    for agg in ["MIN", "MAX"] {
        for (suffix, allowed) in [("", true), (" FILTER(STR(?m) = \"30\")", false)] {
            let pattern = format!(
                "{{ SELECT ?s ({agg}(?a) AS ?m) WHERE {{ ?s <http://ex/age> ?a }} GROUP BY ?s }}{suffix}"
            );
            let p = protection("agg", Some(&pattern));
            let caller = protected(&["default"], &p, Graphs::none(), alice());
            let policy = Policy::with(&[("agg", Some(caller.clone()))]);
            let rt = runtime(&s, &policy);
            define_ages(&rt, &s, "agg");
            let d = rt
                .authorize_view("ages", Some(&caller), ViewOp::Read)
                .unwrap();
            assert_eq!(d.allowed(), allowed, "{pattern}: {d:?}");
            if allowed {
                assert_eq!(
                    read(&rt, &s, "ages", &caller).unwrap(),
                    direct_rows(&s, &caller)
                );
            }
        }
    }
}

#[test]
fn evidence_changes_invalidate_the_guard_proof_without_an_rdf_commit() {
    let s = dated();
    let prep = Preparation::new(sparkles_core::task::Control::none(), 64 << 20).unwrap();
    s.activate_memory_configuration_history(&prep).unwrap();
    let [fixed, deciding, _] = guarded_callers(&s);
    let policy = Policy::with(&[("own", Some(fixed.clone()))]);
    let rt = runtime(&s, &policy);
    define_ages(&rt, &s, "own");
    let before = s.snapshot().commit;
    assert_eq!(
        read(&rt, &s, "ages", &deciding).unwrap(),
        direct_rows(&s, &deciding)
    );
    crate::live::tests::enable_evidence_policy(&s, "urn:ev:accepted");
    assert_eq!(s.snapshot().commit, before);
    assert!(!rt.readable_by("ages", Some(&deciding)));
    rt.round(&s);
    let bound = deciding.bound(&s.snapshot());
    for c in [&fixed, &deciding, &bound] {
        assert_eq!(read(&rt, &s, "ages", c).unwrap(), direct_rows(&s, c));
    }
}

#[test]
fn attaching_the_first_view_refreshes_the_live_publication() {
    let s = dated();
    let [fixed, deciding, _] = guarded_callers(&s);
    let policy = Policy::with(&[("own", Some(fixed.clone()))]);
    let rt = runtime(&s, &policy);
    let _live = rt.live(&s, AGES, Some(fixed), &Default::default()).unwrap();
    let mut def = ViewDef::table(AGES);
    def.principal = Some("own".into());
    let info = rt.put(&s, "ages", def).unwrap();
    assert_eq!(info.commit, Some(s.snapshot().commit));
    assert!(rt.readable_by("ages", Some(&deciding)));
    assert_eq!(
        read(&rt, &s, "ages", &deciding).unwrap(),
        direct_rows(&s, &deciding)
    );
}
