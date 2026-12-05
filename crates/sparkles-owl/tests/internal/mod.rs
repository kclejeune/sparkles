#[path = "../support/oracle_store.rs"]
pub(super) mod oracle_store;

mod anonymous_individuals;
mod coverage;
mod disjoint_duplicates;
mod dl_automata;
mod dl_contain_harness;
mod dl_fixtures;
mod dl_ground_body_cut_contain;
mod dl_horn_share;
mod dl_incremental;
mod dl_marker_diag;
mod dl_marker_diag_contain;
mod dl_nom;
mod dl_nom_depth;
mod dl_nom_depth_cap;
mod dl_nom_sweep;
mod dl_nominals;
mod dl_number_order;
mod dl_self;
mod dl_steps;
mod dl_tier_d;
mod horn;
mod horn_individuals;
mod partial_el_horn;

use std::collections::{BTreeMap, BTreeSet};

const OWL_THING: &str = "http://www.w3.org/2002/07/owl#Thing";
const OWL_NOTHING: &str = "http://www.w3.org/2002/07/owl#Nothing";

fn iris(line: &str) -> Vec<String> {
    line.split('<')
        .skip(1)
        .filter_map(|p| p.split_once('>').map(|(iri, _)| iri.to_string()))
        .collect()
}

/// The subsumptions between `classes` that a reference taxonomy in functional-style
/// syntax entails, together with whether the reference is inconsistent.
pub(super) fn reference_with_consistency(
    text: &str,
    classes: &BTreeSet<String>,
) -> (BTreeSet<(String, String)>, bool) {
    let mut up: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for line in text.lines() {
        let ns = iris(line);
        if line.starts_with("SubClassOf(") && ns.len() == 2 {
            up.entry(ns[0].clone()).or_default().insert(ns[1].clone());
        } else if line.starts_with("EquivalentClasses(") {
            for a in &ns {
                for b in &ns {
                    up.entry(a.clone()).or_default().insert(b.clone());
                }
            }
        }
    }
    let above = |c: &str| -> BTreeSet<String> {
        let mut seen = BTreeSet::from([c.to_string(), OWL_THING.to_string()]);
        let mut stack = vec![c.to_string()];
        while let Some(x) = stack.pop() {
            for y in up.get(&x).into_iter().flatten() {
                if seen.insert(y.clone()) {
                    stack.push(y.clone());
                }
            }
        }
        seen
    };
    let inconsistent = above(OWL_THING).contains(OWL_NOTHING);
    let mut out = BTreeSet::new();
    for a in classes {
        let s = above(a);
        let unsat = inconsistent || s.contains(OWL_NOTHING);
        for b in classes {
            if unsat || s.contains(b) || b == OWL_THING || a == OWL_NOTHING {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    (out, inconsistent)
}

/// The subsumptions between `classes` that a reference taxonomy entails.
pub(super) fn reference(text: &str, classes: &BTreeSet<String>) -> BTreeSet<(String, String)> {
    reference_with_consistency(text, classes).0
}
