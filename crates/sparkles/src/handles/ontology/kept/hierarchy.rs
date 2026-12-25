//! The named hierarchy of a kept classification, for readers that climb it from many
//! names at once and need no page, pin or exact commit, such as the watches of spec U12.

use super::{InputKey, KeptClassification, SlotKey, consistency};
use crate::handles::ontology::{ImportTargets, Ontologies, OntologyRequest};
use crate::sparql::QueryOptions;
use sparkles_owl::classify::BOTTOM_NODE;
use sparkles_reasoner::inputs::{GraphRef, ImportMode};
use std::sync::Arc;

/// The class hierarchy of a kept classification and, when the result holds them, its
/// object and data property hierarchies. It holds the result in memory while it lives.
#[derive(Clone)]
pub struct KeptHierarchy(Arc<KeptClassification>);

/// A group of equivalent classes or properties of a [`KeptHierarchy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HierarchyGroup {
    Classes(usize),
    ObjectProperties(u32),
    DataProperties(u32),
}

impl KeptHierarchy {
    /// The commit that was classified.
    pub fn commit(&self) -> u64 {
        self.0.source.commit
    }

    /// The groups that hold the class or property `iri`. An unsatisfiable class and an
    /// empty property are in none, since they are below everything.
    pub fn groups(&self, iri: &str) -> impl Iterator<Item = HierarchyGroup> + use<> {
        let class = self
            .0
            .classification
            .taxonomy
            .node_of_iri(iri)
            .filter(|&n| n != BOTTOM_NODE)
            .map(HierarchyGroup::Classes);
        let property = |object: bool| {
            let t = self.0.entailments.properties(object)?;
            let i = t.index_of(iri)?;
            let group = t.group[i as usize];
            (!t.is_empty_property(i)).then_some(if object {
                HierarchyGroup::ObjectProperties(group)
            } else {
                HierarchyGroup::DataProperties(group)
            })
        };
        [class, property(true), property(false)]
            .into_iter()
            .flatten()
    }

    /// The names of the group `g`.
    pub fn members(&self, g: HierarchyGroup) -> Box<dyn Iterator<Item = &str> + '_> {
        let properties = |object: bool, g: u32| {
            self.0
                .entailments
                .properties(object)
                .into_iter()
                .flat_map(move |t| {
                    t.groups[g as usize]
                        .properties
                        .iter()
                        .map(move |&i| t.names[i as usize].as_str())
                })
        };
        match g {
            HierarchyGroup::Classes(n) => Box::new(
                self.0
                    .classification
                    .taxonomy
                    .node(n)
                    .classes
                    .iter()
                    .map(|c| c.as_str()),
            ),
            HierarchyGroup::ObjectProperties(g) => Box::new(properties(true, g)),
            HierarchyGroup::DataProperties(g) => Box::new(properties(false, g)),
        }
    }

    /// The groups directly above the group `g`.
    pub fn parents(&self, g: HierarchyGroup) -> Box<dyn Iterator<Item = HierarchyGroup> + '_> {
        let parents = |object: bool, g: u32| {
            self.0
                .entailments
                .properties(object)
                .into_iter()
                .flat_map(move |t| t.groups[g as usize].parents.iter().copied())
        };
        match g {
            HierarchyGroup::Classes(n) => Box::new(
                self.0
                    .classification
                    .taxonomy
                    .node(n)
                    .parents
                    .iter()
                    .map(|&p| HierarchyGroup::Classes(p)),
            ),
            HierarchyGroup::ObjectProperties(g) => {
                Box::new(parents(true, g).map(HierarchyGroup::ObjectProperties))
            }
            HierarchyGroup::DataProperties(g) => {
                Box::new(parents(false, g).map(HierarchyGroup::DataProperties))
            }
        }
    }
}

impl Ontologies {
    /// The hierarchy of the classification kept of an ontology whose requested graphs
    /// include `graph` (`None`: the default graph). Of several in memory it is the one
    /// of the newest commit. When none is in memory it is the first that can be read
    /// from disk, where the ontology must be the graph alone, with its imports resolved
    /// through `targets` or without them. The classified commit may be older than the
    /// head, and nothing is classified here. `None` when there is none, or when it found
    /// the ontology inconsistent. The caller must read every graph of the dataset, since
    /// the hierarchy tells what the imports entail.
    pub fn kept_hierarchy(
        &self,
        graph: Option<&str>,
        targets: &ImportTargets,
        opts: &QueryOptions,
    ) -> Option<KeptHierarchy> {
        // the default reasoner covers what the EL one does, and a terminology answers
        // for its assertions in the class hierarchy unless they are inconsistent
        const SLOTS: [SlotKey; 4] = [
            SlotKey::new(false, false),
            SlotKey::new(true, false),
            SlotKey::new(false, true),
            SlotKey::new(true, true),
        ];
        if let Some(h) = self.hierarchy_in_memory(&SLOTS, graph) {
            return Some(h);
        }
        let snapshot = self.ds.store().snapshot();
        for imports in [ImportMode::Dataset, ImportMode::None] {
            let req = OntologyRequest {
                graphs: vec![graph.map_or(GraphRef::Default, |g| GraphRef::Named(g.into()))],
                imports,
                import_targets: targets.clone(),
                ..Default::default()
            };
            let key = InputKey::of(self, &req, &snapshot);
            for slot in SLOTS {
                if let Err(e) = self.ensure_kept_loaded(&snapshot, slot, &key, opts) {
                    tracing::debug!(slot = slot.file_name(), error = %e, "a kept classification is not read");
                    continue;
                }
                if let Some(h) = self.hierarchy_in_memory(&[slot], graph) {
                    return Some(h);
                }
            }
        }
        None
    }

    /// The hierarchy of the newest result in memory among `slots`, the first of them on
    /// a tie.
    fn hierarchy_in_memory(&self, slots: &[SlotKey], graph: Option<&str>) -> Option<KeptHierarchy> {
        // only pointers are cloned under the slot lock
        let kept: Vec<Arc<KeptClassification>> = {
            let cache = self.ds.state().classify_cache.lock();
            slots
                .iter()
                .filter_map(|&s| cache.slot_for(s).publication.clone())
                .collect()
        };
        let graph = graph.unwrap_or("default");
        let mut best: Option<Arc<KeptClassification>> = None;
        for p in kept {
            if p.source.input.graphs.iter().any(|g| g == graph)
                && consistency(&p.classification) != "inconsistent"
                && best
                    .as_ref()
                    .is_none_or(|b| p.source.commit > b.source.commit)
            {
                best = Some(p);
            }
        }
        best.map(KeptHierarchy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dataset;
    use crate::handles::ontology::classify::ClassifyRequest;

    const EX: &str = "http://ex.org/";
    const ONTOLOGY: &str = "
        PREFIX : <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#>
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        INSERT DATA {
          :Animal a owl:Class . :Dog a owl:Class ; rdfs:subClassOf :Animal .
          :Canine a owl:Class ; owl:equivalentClass :Dog .
          :Plant a owl:Class ; owl:disjointWith :Animal .
          :Bad a owl:Class ; rdfs:subClassOf :Animal , :Plant .
          :relatedTo a owl:ObjectProperty .
          :hasPart a owl:ObjectProperty ; rdfs:subPropertyOf :relatedTo .
        }";

    fn classify(ds: &Dataset, assertions: bool) {
        let c = ClassifyRequest {
            assertions,
            threads: 1,
            ..Default::default()
        };
        ds.ontology()
            .classify(&OntologyRequest::default(), &c, &QueryOptions::default())
            .unwrap();
    }

    fn hierarchy(ds: &Dataset, graph: Option<&str>) -> Option<KeptHierarchy> {
        ds.ontology()
            .kept_hierarchy(graph, &ImportTargets::default(), &QueryOptions::default())
    }

    /// The names of `iri`'s groups and those of the groups directly above them.
    fn around(h: &KeptHierarchy, iri: &str) -> (Vec<String>, Vec<String>) {
        let names = |g| -> Vec<String> { h.members(g).map(|m| m.replace(EX, "")).collect() };
        let own: Vec<HierarchyGroup> = h.groups(&format!("{EX}{iri}")).collect();
        (
            own.iter().flat_map(|&g| names(g)).collect(),
            own.iter()
                .flat_map(|&g| h.parents(g).collect::<Vec<_>>())
                .flat_map(names)
                .collect(),
        )
    }

    fn check(h: &KeptHierarchy) {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(around(h, "Dog"), (s(&["Canine", "Dog"]), s(&["Animal"])));
        assert_eq!(around(h, "hasPart"), (s(&["hasPart"]), s(&["relatedTo"])));
        // an unsatisfiable class is below every class, which places it nowhere
        assert_eq!(around(h, "Bad"), (vec![], vec![]));
        assert_eq!(around(h, "Absent"), (vec![], vec![]));
    }

    #[test]
    fn a_hierarchy_names_groups_and_their_parents() {
        let ds = Dataset::memory();
        ds.update(ONTOLOGY).unwrap();
        assert!(hierarchy(&ds, None).is_none(), "nothing is classified here");
        classify(&ds, false);
        check(&hierarchy(&ds, None).unwrap());
        assert!(hierarchy(&ds, Some("urn:g")).is_none());
        // an older result still answers, and a newer one of another kind replaces it
        let first = hierarchy(&ds, None).unwrap().commit();
        ds.update("INSERT DATA { <http://ex.org/Dog> <urn:p> 1 }")
            .unwrap();
        assert_eq!(hierarchy(&ds, None).unwrap().commit(), first);
        classify(&ds, true);
        assert!(hierarchy(&ds, None).unwrap().commit() > first);
    }

    #[test]
    fn a_hierarchy_is_read_from_disk_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(ONTOLOGY).unwrap();
            classify(&ds, true);
        }
        let ds = Dataset::open(dir.path()).unwrap();
        check(&hierarchy(&ds, None).unwrap());
    }
}
