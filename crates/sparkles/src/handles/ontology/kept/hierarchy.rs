//! The named hierarchy of a kept classification, for readers that climb it from many
//! names at once and need no page, pin or exact commit, such as the watches of spec U12.

use super::{InputKey, KeptClassification, SlotKey, consistency};
use crate::error::{Error, Result};
use crate::handles::ontology::{ImportTargets, Ontologies, OntologyRequest, check};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use sparkles_owl::classify::BOTTOM_NODE;
use sparkles_owl::read::Mode;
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
    /// from disk, where the ontology must be the graph alone, read leniently or
    /// strictly, with its imports resolved through `targets` or without them. The
    /// classified commit may be older than the head, except that a pinned handle answers
    /// only a result of its own snapshot. Nothing is classified here.
    ///
    /// `None` when there is no such result, when it found the ontology inconsistent, and
    /// for `opts` with a graph view, since the hierarchy tells what the imports entail.
    /// An error says that a result may exist and could not be read, because `opts`
    /// stopped the read, its memory was refused, or the file is unreadable, corrupt or of
    /// a newer format. A later call can succeed.
    pub fn kept_hierarchy(
        &self,
        graph: Option<&str>,
        targets: &ImportTargets,
        opts: &QueryOptions,
    ) -> Result<Option<KeptHierarchy>> {
        // the default reasoner covers what the EL one does, and a terminology answers
        // for its assertions in the class hierarchy unless they are inconsistent
        const SLOTS: [SlotKey; 4] = [
            SlotKey::new(false, false),
            SlotKey::new(true, false),
            SlotKey::new(false, true),
            SlotKey::new(true, true),
        ];
        let (snapshot, opts) = self.state(&OntologyRequest::default(), opts)?;
        check(&opts)?;
        if opts.graphs.is_some() || !snapshot.cacheable {
            return Ok(None);
        }
        if let Some(h) = self.hierarchy_in_memory(&SLOTS, graph, &snapshot) {
            return Ok(Some(h));
        }
        let mut unread = None;
        for mode in [Mode::Lenient, Mode::Strict] {
            for imports in [ImportMode::Dataset, ImportMode::None] {
                let req = OntologyRequest {
                    graphs: vec![graph.map_or(GraphRef::Default, |g| GraphRef::Named(g.into()))],
                    imports,
                    mode,
                    import_targets: targets.clone(),
                    ..Default::default()
                };
                let key = InputKey::of(self, &req, &snapshot);
                for slot in SLOTS {
                    match self.reload_kept(&snapshot, slot, &key, &opts) {
                        Ok(()) => {}
                        // another slot can still hold a result this build reads
                        Err(e @ (Error::Unsupported(_) | Error::Corrupt(_))) => {
                            unread = Some(e);
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                    if let Some(h) = self.hierarchy_in_memory(&[slot], graph, &snapshot) {
                        return Ok(Some(h));
                    }
                }
            }
        }
        unread.map_or(Ok(None), Err)
    }

    /// The hierarchy of the newest result in memory among `slots` that a read at
    /// `snapshot` may use, the first of them on a tie.
    fn hierarchy_in_memory(
        &self,
        slots: &[SlotKey],
        graph: Option<&str>,
        snapshot: &Snapshot,
    ) -> Option<KeptHierarchy> {
        // only pointers are cloned under the slot lock
        let kept: Vec<Arc<KeptClassification>> = {
            let cache = self.ds.state().classify_cache.lock();
            slots
                .iter()
                .filter_map(|&s| cache.slot_for(s).publication.clone())
                .collect()
        };
        let graph = graph.unwrap_or("default");
        let store = self.ds.store().branch_id();
        let mut best: Option<Arc<KeptClassification>> = None;
        for p in kept {
            let source = &p.source;
            let state = if source.commit == snapshot.commit {
                p.matches_snapshot(snapshot)
            } else {
                self.pinned.is_none()
            };
            if state
                && source.input.bound_store_id == store
                && source.input.family_id == snapshot.dataset_id
                && source.input.graphs.iter().any(|g| g == graph)
                && consistency(&p.classification) != "inconsistent"
                && best
                    .as_ref()
                    .is_none_or(|b| source.commit > b.source.commit)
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
    use crate::access::{GraphAccess, Graphs};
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
        classify_as(ds, assertions, Mode::Lenient);
    }

    fn classify_as(ds: &Dataset, assertions: bool, mode: Mode) {
        let c = ClassifyRequest {
            assertions,
            threads: 1,
            ..Default::default()
        };
        ds.ontology()
            .classify(
                &OntologyRequest {
                    mode,
                    ..Default::default()
                },
                &c,
                &QueryOptions::default(),
            )
            .unwrap();
    }

    fn read(ds: &Dataset, opts: &QueryOptions) -> Result<Option<KeptHierarchy>> {
        ds.ontology()
            .kept_hierarchy(None, &ImportTargets::default(), opts)
    }

    fn hierarchy(ds: &Dataset, graph: Option<&str>) -> Option<KeptHierarchy> {
        ds.ontology()
            .kept_hierarchy(graph, &ImportTargets::default(), &QueryOptions::default())
            .unwrap()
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

    fn check_names(h: &KeptHierarchy) {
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
        check_names(&hierarchy(&ds, None).unwrap());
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
        check_names(&hierarchy(&ds, None).unwrap());
    }

    #[test]
    fn a_strict_hierarchy_is_read_from_disk_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(ONTOLOGY).unwrap();
            classify_as(&ds, true, Mode::Strict);
        }
        let ds = Dataset::open(dir.path()).unwrap();
        check_names(&hierarchy(&ds, None).unwrap());
    }

    #[test]
    fn a_result_in_memory_is_behind_the_controls_of_the_read() {
        let ds = Dataset::memory();
        ds.update(ONTOLOGY).unwrap();
        classify(&ds, false);
        assert!(read(&ds, &QueryOptions::default()).unwrap().is_some());
        // a graph view, even one that reads every graph, never sees the shared result
        for graphs in [Graphs::none(), Graphs::All] {
            let view = QueryOptions {
                graphs: Some(Arc::new(GraphAccess::graphs(graphs, Graphs::none()))),
                ..Default::default()
            };
            assert!(read(&ds, &view).unwrap().is_none());
        }
        let cancelled = QueryOptions {
            cancel: Some(Arc::new(true.into())),
            ..Default::default()
        };
        assert!(matches!(read(&ds, &cancelled), Err(Error::Cancelled)));
        let late = QueryOptions {
            deadline: Some(std::time::Instant::now()),
            ..Default::default()
        };
        assert!(matches!(read(&ds, &late), Err(Error::Timeout)));
    }

    #[test]
    fn a_pinned_handle_answers_only_its_own_commit() {
        let ds = Dataset::memory();
        ds.update(ONTOLOGY).unwrap();
        classify(&ds, false);
        let at = |snap| {
            ds.ontology()
                .at_snapshot(snap)
                .kept_hierarchy(None, &ImportTargets::default(), &QueryOptions::default())
                .unwrap()
        };
        let old = ds.store().snapshot();
        assert_eq!(at(old.clone()).unwrap().commit(), old.commit);
        ds.update("INSERT DATA { <http://ex.org/Dog> <urn:p> 1 }")
            .unwrap();
        // the head has no result of its own, which only a live read passes over
        assert!(at(ds.store().snapshot()).is_none());
        assert!(hierarchy(&ds, None).is_some());
        classify(&ds, false);
        assert!(at(old).is_none(), "a newer result replaced the pinned one");
    }

    #[test]
    fn a_result_that_cannot_be_read_is_not_absent() {
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(ONTOLOGY).unwrap();
            classify(&ds, true);
        }
        let ds = Dataset::open(dir.path()).unwrap();
        let tight = QueryOptions {
            max_memory_bytes: Some(1),
            ..Default::default()
        };
        assert!(matches!(read(&ds, &tight), Err(Error::BudgetExceeded(_))));
        // a file of a newer release, which stays as it is
        let path = SlotKey::new(true, false).path_in(dir.path());
        let bytes = std::fs::read(&path).unwrap();
        let mut newer = bytes.clone();
        newer[8..12].copy_from_slice(&99u32.to_le_bytes());
        std::fs::write(&path, &newer).unwrap();
        for _ in 0..2 {
            assert!(matches!(
                read(&ds, &QueryOptions::default()),
                Err(Error::Unsupported(_))
            ));
        }
        assert_eq!(std::fs::read(&path).unwrap(), newer);
        // neither failure is remembered
        std::fs::write(&path, &bytes).unwrap();
        check_names(&hierarchy(&ds, None).unwrap());
    }

    #[test]
    fn a_corrupt_result_is_not_absent() {
        use super::super::{Active, KeptQuery, Status};
        let dir = tempfile::tempdir().unwrap();
        {
            let ds = Dataset::open(dir.path()).unwrap();
            ds.update(ONTOLOGY).unwrap();
            classify(&ds, false);
        }
        let slot = SlotKey::new(false, false);
        let path = slot.path_in(dir.path());
        let bytes = std::fs::read(&path).unwrap();
        let mut flipped = bytes.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let req = OntologyRequest::default();
        for corrupt in [&bytes[..6], &bytes[..bytes.len() - 5], &flipped[..]] {
            std::fs::write(&path, corrupt).unwrap();
            let ds = Dataset::open(dir.path()).unwrap();
            let status = || {
                ds.ontology()
                    .kept_classification(&req, &KeptQuery::default(), &QueryOptions::default())
                    .unwrap()
                    .status
            };
            // a reader of the result goes on without it, before and after this one, which
            // is told each time
            for _ in 0..2 {
                assert_eq!(status(), Status::Unavailable);
                assert!(matches!(
                    read(&ds, &QueryOptions::default()),
                    Err(Error::Corrupt(_))
                ));
            }
            // also while a classification that will replace it runs
            let snap = ds.store().snapshot();
            let active = Active {
                token: uuid::Uuid::new_v4(),
                key: InputKey::of(&ds.ontology(), &req, &snap),
                assertions: false,
                el_only: false,
                commit: snap.commit,
                kind: "full",
                retained_bytes: 0,
            };
            let run = |a| ds.state().classify_cache.lock().slot_for_mut(slot).active = a;
            run(Some(Arc::new(active)));
            assert!(matches!(
                read(&ds, &QueryOptions::default()),
                Err(Error::Corrupt(_))
            ));
            run(None);
            // the file is read again once it is whole
            std::fs::write(&path, &bytes).unwrap();
            check_names(&hierarchy(&ds, None).unwrap());
        }
        // a result in another slot answers for a corrupt one
        {
            let ds = Dataset::open(dir.path()).unwrap();
            classify(&ds, true);
        }
        std::fs::write(&path, &flipped).unwrap();
        let ds = Dataset::open(dir.path()).unwrap();
        check_names(&hierarchy(&ds, None).unwrap());
    }
}
