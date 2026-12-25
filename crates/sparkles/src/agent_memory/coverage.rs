//! How much a caller's view records about an entity, and whether a person has reviewed
//! it: the `coverage` of a `link_entities` candidate.
//!
//! The counts describe the caller's own view at the state the call reads, so a graph or
//! a triple that the view hides changes nothing here. They are a signal about what a
//! later read can find, and prove neither that the facts are true nor that the dataset
//! holds nothing else.

use super::error::{ErrorContext, ToolError};
use super::host::MemoryHost;
use super::reader::{RDF_REIFIES, Reader, is_vector};
use super::recall::{Fact, STATUS_TRIPLES, Status, fact_statuses, mark_proposed};
use oxrdf::{NamedNode, Term};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

/// Rows read per entity at most. An entity with more is reported as `capped`.
pub const FACT_CAP: usize = 100;

/// What the view records with one entity as the subject.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// distinct predicate and object pairs
    pub facts: usize,
    /// distinct graphs that assert them
    pub graphs: usize,
    /// whether more rows than [`FACT_CAP`] exist, which makes the counts lower bounds
    pub capped: bool,
    /// the facts by review status, when the dataset names agent memory graphs
    pub review: Option<Review>,
}

/// The facts of an entity by review status (C18 §8.8).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Review {
    pub reviewed: usize,
    pub unreviewed: usize,
    pub proposed: usize,
}

impl Review {
    /// The one status every fact has, `mixed` for several and `none` without facts.
    pub fn state(&self) -> &'static str {
        match (self.reviewed, self.unreviewed, self.proposed) {
            (0, 0, 0) => "none",
            (_, 0, 0) => Status::Reviewed.as_str(),
            (0, _, 0) => Status::Unreviewed.as_str(),
            (0, 0, _) => Status::Proposed.as_str(),
            _ => "mixed",
        }
    }
}

impl Coverage {
    pub fn json(&self) -> Value {
        let mut out = json!({ "facts": self.facts, "graphs": self.graphs });
        if self.capped {
            out["capped"] = true.into();
        }
        if let Some(r) = &self.review {
            out["review"] = r.state().into();
            // the split says something only when the states differ
            if r.state() == "mixed" {
                out["reviewed"] = r.reviewed.into();
                out["unreviewed"] = r.unreviewed.into();
                out["proposed"] = r.proposed.into();
            }
        }
        out
    }
}

/// The coverage of each entity in `graphs` (empty: every graph of the view), keyed by
/// IRI. One query reads the facts of all of them, at most [`FACT_CAP`] each.
pub fn of_entities<H: MemoryHost + ?Sized>(
    host: &H,
    ds: &H::Dataset,
    r: &Reader,
    entities: &[NamedNode],
    graphs: &[NamedNode],
    ctx: &ErrorContext,
) -> Result<HashMap<String, Coverage>, ToolError> {
    let mut out: HashMap<String, Coverage> = HashMap::new();
    if entities.is_empty() {
        return Ok(out);
    }
    let parts: Vec<String> = entities
        .iter()
        .map(|e| {
            format!(
                "{{ SELECT ?s ?p ?o ?g WHERE {{ VALUES ?s {{ {e} }} {} }} LIMIT {} }}",
                r.quads("?s ?p ?o", graphs),
                FACT_CAP + 1
            )
        })
        .collect();
    let q = format!("SELECT ?s ?p ?o ?g WHERE {{ {} }}", parts.join(" UNION "));
    let mut rows_of: HashMap<String, usize> = HashMap::new();
    let mut facts: Vec<Fact> = Vec::new();
    for row in r.rows(&q, Vec::new()).map_err(|e| ctx.engine(e))? {
        let [
            Some(Term::NamedNode(s)),
            Some(Term::NamedNode(p)),
            Some(o),
            Some(Term::NamedNode(g)),
        ] = row.as_slice()
        else {
            continue;
        };
        let n = rows_of.entry(s.as_str().to_string()).or_default();
        *n += 1;
        if *n > FACT_CAP || is_vector(o) || p.as_str() == RDF_REIFIES {
            continue;
        }
        facts.push(Fact {
            s: Term::NamedNode(s.clone()),
            p: p.clone(),
            o: o.clone(),
            g: g.clone(),
        });
    }
    // Rows of one triple in several graphs may be apart. Sorting keeps every copy of a
    // triple in one status query, which reads a bounded number of triples.
    facts.sort_by_cached_key(Fact::key);
    let statuses = if host.has_agent_graphs(ds) {
        let agent = |g: &NamedNode| host.is_agent_graph(ds, g.as_str());
        let mut all = Vec::with_capacity(facts.len());
        for chunk in facts.chunks(STATUS_TRIPLES) {
            let mut status = fact_statuses(r, chunk, &agent).map_err(|e| ctx.engine(e))?;
            mark_proposed(host, ds, chunk, &mut status, r.deadline, ctx)?;
            all.extend(status);
        }
        Some(all)
    } else {
        None
    };
    let mut seen: HashMap<&str, (BTreeSet<String>, BTreeSet<&str>)> = HashMap::new();
    for e in entities {
        let capped = rows_of.get(e.as_str()).is_some_and(|n| *n > FACT_CAP);
        out.insert(
            e.as_str().to_string(),
            Coverage {
                capped,
                review: statuses.as_ref().map(|_| Review::default()),
                ..Coverage::default()
            },
        );
        seen.insert(e.as_str(), Default::default());
    }
    for (i, f) in facts.iter().enumerate() {
        let Term::NamedNode(s) = &f.s else { continue };
        let (Some((triples, graphs)), Some(c)) =
            (seen.get_mut(s.as_str()), out.get_mut(s.as_str()))
        else {
            continue;
        };
        graphs.insert(f.g.as_str());
        c.graphs = graphs.len();
        if !triples.insert(format!("{} {}", f.p, f.o)) {
            continue;
        }
        c.facts += 1;
        if let (Some(review), Some(statuses)) = (&mut c.review, &statuses) {
            match statuses[i] {
                Status::Reviewed => review.reviewed += 1,
                Status::Unreviewed => review.unreviewed += 1,
                Status::Proposed => review.proposed += 1,
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dataset;
    use crate::agent_memory::Operation;
    use crate::task::Control;

    fn link(ds: &Dataset, args: Value) -> Value {
        Operation::Link
            .run_value(ds, &args, &Control::none())
            .unwrap()
    }

    fn coverage<'a>(out: &'a Value, iri: &str) -> &'a Value {
        out["mentions"][0]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["iri"] == iri)
            .map(|c| &c["coverage"])
            .unwrap_or_else(|| panic!("no candidate {iri}: {out:#}"))
    }

    #[test]
    fn states_name_one_status_or_mixed() {
        let r = |reviewed, unreviewed, proposed| Review {
            reviewed,
            unreviewed,
            proposed,
        };
        assert_eq!(r(0, 0, 0).state(), "none");
        assert_eq!(r(2, 0, 0).state(), "reviewed");
        assert_eq!(r(0, 1, 0).state(), "unreviewed");
        assert_eq!(r(0, 0, 3).state(), "proposed");
        assert_eq!(r(1, 0, 3).state(), "mixed");
    }

    #[test]
    fn counts_facts_and_graphs_without_review_state() {
        let ds = Dataset::memory();
        ds.update(
            r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {
                <urn:e:1> rdfs:label "Widget" ; <urn:p> 1 .
                GRAPH <urn:g> { <urn:e:1> <urn:p> 1, 2 . }
                <urn:other> <urn:p> <urn:e:1> .
            }"#,
        )
        .unwrap();
        let out = link(&ds, json!({"mentions": [{"text": "Widget"}]}));
        // the same triple in two graphs is one fact, and an incoming triple is none
        assert_eq!(
            coverage(&out, "<urn:e:1>"),
            &json!({"facts": 3, "graphs": 2}),
            "{out:#}"
        );
        let only = link(
            &ds,
            json!({"mentions": [{"text": "Widget"}], "graphs": ["default"]}),
        );
        assert_eq!(
            coverage(&only, "<urn:e:1>"),
            &json!({"facts": 2, "graphs": 1})
        );
        let off = link(
            &ds,
            json!({"mentions": [{"text": "Widget"}], "coverage": false}),
        );
        assert!(coverage(&off, "<urn:e:1>").is_null());
    }

    #[test]
    fn a_large_entity_is_capped_and_leaves_others_exact() {
        let ds = Dataset::memory();
        let many: String = (0..FACT_CAP + 20)
            .map(|i| format!("<urn:big> <urn:p> {i} . "))
            .collect();
        ds.update(&format!(
            r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {{ {many} <urn:big> rdfs:label "Twin" . <urn:small> rdfs:label "Twin" . }}"#
        ))
        .unwrap();
        let out = link(&ds, json!({"mentions": [{"text": "Twin"}]}));
        assert_eq!(coverage(&out, "<urn:big>")["capped"], true);
        assert_eq!(coverage(&out, "<urn:big>")["facts"], FACT_CAP);
        assert_eq!(
            coverage(&out, "<urn:small>"),
            &json!({"facts": 1, "graphs": 1})
        );
    }

    /// A value that is a blank node or a triple term is looked up in the graphs outside
    /// `graphs` like any other.
    #[test]
    fn a_reviewed_blank_node_or_triple_term_counts_as_reviewed() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("memory.json"),
            r#"{"format": 1, "agentGraphs": ["urn:agent/*"]}"#,
        )
        .unwrap();
        let facts =
            r#"<urn:a> rdfs:label "Ada" ; <urn:p> _:b ; <urn:q> <<( <urn:x> <urn:y> _:b )>> ."#;
        ds.update(&format!(
            "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {{ GRAPH <urn:kb> {{ {facts} }} GRAPH <urn:agent/n> {{ {facts} }} }}"
        ))
        .unwrap();
        let out = link(
            &ds,
            json!({"mentions": [{"text": "Ada"}], "graphs": ["urn:agent/n"]}),
        );
        assert_eq!(
            coverage(&out, "<urn:a>"),
            &json!({"facts": 3, "graphs": 1, "review": "reviewed"}),
            "{out:#}"
        );
    }

    #[test]
    fn review_states_follow_agent_graphs_and_branches() {
        let dir = tempfile::tempdir().unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("memory.json"),
            r#"{"format": 1, "agentGraphs": ["urn:agent/*"]}"#,
        )
        .unwrap();
        ds.update(
            r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
            INSERT DATA {
                GRAPH <urn:kb> { <urn:a> rdfs:label "Ada" . }
                GRAPH <urn:agent/n> { <urn:a> rdfs:label "Ada" . <urn:b> rdfs:label "Ada" . }
            }"#,
        )
        .unwrap();
        let out = link(&ds, json!({"mentions": [{"text": "Ada"}]}));
        // a reviewed graph asserts the triple too, so the agent's copy is reviewed
        assert_eq!(
            coverage(&out, "<urn:a>"),
            &json!({"facts": 1, "graphs": 2, "review": "reviewed"}),
            "{out:#}"
        );
        assert_eq!(coverage(&out, "<urn:b>")["review"], "unreviewed");

        ds.create_branch("scratch", &Default::default()).unwrap();
        ds.branch("scratch")
            .unwrap()
            .update(r#"INSERT DATA { GRAPH <urn:kb> { <urn:a> <urn:note> "new" } }"#)
            .unwrap();
        let on = link(
            &ds,
            json!({"mentions": [{"text": "Ada"}], "branch": "scratch"}),
        );
        assert_eq!(
            coverage(&on, "<urn:a>"),
            &json!({"facts": 2, "graphs": 2, "review": "mixed",
                "reviewed": 1, "unreviewed": 0, "proposed": 1}),
            "{on:#}"
        );
        // main does not see the branch's fact
        let main = link(&ds, json!({"mentions": [{"text": "Ada"}]}));
        assert_eq!(coverage(&main, "<urn:a>")["facts"], 1);
    }
}
