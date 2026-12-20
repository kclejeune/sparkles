//! The constraints layer of a schema report ([`sparkles_schema::constraints`]) from
//! parsed shapes: for each class that shapes target, the property shapes with a
//! predicate path and their `sh:minCount`, `sh:maxCount`, `sh:datatype`, `sh:class` and
//! `sh:nodeKind`.
//!
//! A class's property shapes are those of the shapes that target it, and those reached
//! from them through `sh:node` and `sh:and`, which apply to the same focus nodes.
//! Shapes reached through `sh:or`, `sh:xone`, `sh:not` or qualified value shapes impose
//! nothing on their own and are not listed.

use crate::guard::{ShaclGuard, ValidationConfig, severity_of};
use crate::path::PropertyPath;
use crate::shapes::{Constraint, ShapeId, Shapes, Target};
use anyhow::Result;
use oxrdf::Term;
use rustc_hash::FxHashSet;
use sparkles_core::guard::{GuardMode, Severity};
use sparkles_core::store::Snapshot;
use sparkles_schema::constraints::{
    ClassConstraints, ConstraintSource, Enforcement, PropertyConstraint, SourceKind,
};
use std::collections::{BTreeMap, BTreeSet};

/// What checks a set of shapes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checked {
    /// Nothing, until the data is validated on request.
    OnRequest,
    /// Write-time validation with this mode and threshold.
    OnWrite {
        mode: GuardMode,
        threshold: Severity,
    },
}

impl Checked {
    fn enforcement(self, severity: &str) -> Enforcement {
        match self {
            Checked::OnRequest => Enforcement::ValidatedOnRequest,
            Checked::OnWrite {
                mode: GuardMode::Reject,
                threshold,
            } if severity_of(severity) >= threshold => Enforcement::RejectOnWrite,
            Checked::OnWrite {
                mode: GuardMode::Off,
                ..
            } => Enforcement::ValidatedOnRequest,
            Checked::OnWrite { .. } => Enforcement::WarnOnWrite,
        }
    }
}

/// The class constraints of `shapes`, sorted by class IRI, and the number of active
/// shapes whose targets are not classes.
pub fn class_constraints(shapes: &Shapes, checked: Checked) -> (Vec<ClassConstraints>, usize) {
    collect_classes(shapes, checked, Selection::All, &|_| Ok(())).expect("uncontrolled traversal")
}

/// Charge retained storage before expansion. A zero-byte charge checks the
/// caller's cancellation and deadline without increasing the reservation.
pub type Charge<'a> = dyn Fn(u64) -> sparkles_core::Result<()> + 'a;

/// Project the non-executable SHACL subset used to draft assertions. The
/// private projection cannot escape as a validator or a write guard.
pub fn graph_templates(
    graph: &oxrdf::Graph,
    class: Option<&str>,
    deadline: std::time::Instant,
    charge: &Charge<'_>,
) -> Result<Vec<ClassConstraints>> {
    // Account for root discovery, term interning, targets and direct
    // constraints. Expanded lists and paths are charged as visited.
    charge(graph.len() as u64 * (size_of::<Constraint>() + 6 * size_of::<Term>()) as u64)?;
    let shapes = crate::shapes::Parser::template_shapes(graph, class, deadline, charge)?;
    Ok(template_constraints(
        &shapes,
        Checked::OnRequest,
        class,
        charge,
    )?)
}

/// Read a single class from a compiled guard, or only the class IRIs for
/// discovery. Unselected classes never materialize their property lists.
pub fn template_constraints(
    shapes: &Shapes,
    checked: Checked,
    class: Option<&str>,
    charge: &Charge<'_>,
) -> sparkles_core::Result<Vec<ClassConstraints>> {
    let selection = class.map_or(Selection::Catalog, Selection::Class);
    Ok(collect_classes(shapes, checked, selection, charge)?.0)
}

enum Selection<'a> {
    All,
    Catalog,
    Class(&'a str),
}

fn collect_classes(
    shapes: &Shapes,
    checked: Checked,
    selection: Selection<'_>,
    charge: &Charge<'_>,
) -> sparkles_core::Result<(Vec<ClassConstraints>, usize)> {
    let mut by_class: BTreeMap<String, ClassAcc> = BTreeMap::new();
    let mut other_targets = 0usize;
    for (si, shape) in shapes.shapes().iter().enumerate() {
        charge(0)?;
        if shape.deactivated || shape.targets.is_empty() {
            continue;
        }
        let mut has_class = false;
        let mut walk = Walk::default();
        for target in &shape.targets {
            charge(0)?;
            let Target::Class(id) = target else { continue };
            let Term::NamedNode(class) = shapes.term(*id) else {
                continue;
            };
            has_class = true;
            let c = class.as_str();
            if matches!(selection, Selection::Class(selected) if c != selected) {
                continue;
            }
            charge(256 + c.len() as u64)?;
            let acc = by_class.entry(c.to_string()).or_default();
            if matches!(selection, Selection::Catalog) {
                continue;
            }
            walk.shape(shapes, si, charge)?;
            if let Term::NamedNode(n) = &shape.node {
                charge(96 + n.as_str().len() as u64)?;
                acc.shapes.insert(n.as_str().to_string());
            }
            acc.closed |= walk.closed;
            for &ps in &walk.properties {
                charge(48)?;
                acc.property_shapes.insert(ps);
            }
        }
        other_targets += usize::from(!has_class);
    }
    let mut classes = Vec::new();
    for (class, acc) in by_class {
        charge(0)?;
        let mut properties = Vec::new();
        let mut other_paths = 0usize;
        for ps in acc.property_shapes {
            match property(shapes, ps, checked, charge)? {
                Some(p) => properties.push(p),
                None => other_paths += 1,
            }
        }
        properties.sort_by(|a, b| {
            (&a.path, &a.shape, a.enforcement, &a.severity).cmp(&(
                &b.path,
                &b.shape,
                b.enforcement,
                &b.severity,
            ))
        });
        classes.push(ClassConstraints {
            class,
            shapes: acc.shapes.into_iter().collect(),
            closed: acc.closed,
            properties,
            other_paths,
        });
    }
    charge(0)?;
    Ok((classes, other_targets))
}

#[derive(Default)]
struct ClassAcc {
    shapes: BTreeSet<String>,
    closed: bool,
    /// property shapes, each once
    property_shapes: BTreeSet<ShapeId>,
}

/// The property shapes that apply to the focus nodes of a shape.
#[derive(Default)]
struct Walk {
    visited: FxHashSet<ShapeId>,
    properties: Vec<ShapeId>,
    closed: bool,
}

impl Walk {
    fn shape(
        &mut self,
        shapes: &Shapes,
        si: ShapeId,
        charge: &Charge<'_>,
    ) -> sparkles_core::Result<()> {
        let mut pending = vec![si];
        while let Some(si) = pending.pop() {
            charge(64)?;
            let shape = &shapes.shapes()[si];
            if shape.deactivated || !self.visited.insert(si) {
                continue;
            }
            if shape.is_property_shape() {
                self.properties.push(si);
                continue;
            }
            for c in &shape.constraints {
                charge(0)?;
                match c {
                    Constraint::Property(ps) => {
                        if !shapes.shapes()[*ps].deactivated && self.visited.insert(*ps) {
                            charge(64)?;
                            self.properties.push(*ps);
                        }
                    }
                    Constraint::Node(n) => pending.push(*n),
                    Constraint::And(list) => {
                        charge((2 * size_of_val(list.as_slice())) as u64)?;
                        pending.extend_from_slice(list);
                    }
                    Constraint::Closed { .. } => self.closed = true,
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

/// One property shape, or `None` when its path is not a single predicate.
fn property(
    shapes: &Shapes,
    ps: ShapeId,
    checked: Checked,
    charge: &Charge<'_>,
) -> sparkles_core::Result<Option<PropertyConstraint>> {
    charge(0)?;
    let shape = &shapes.shapes()[ps];
    let Some(PropertyPath::Predicate(path)) = &shape.path else {
        return Ok(None);
    };
    let name_bytes = match &shape.node {
        Term::NamedNode(n) => n.as_str().len(),
        _ => 0,
    };
    charge(
        (2 * size_of::<PropertyConstraint>()
            + path.as_str().len()
            + shape.severity.as_str().len()
            + name_bytes) as u64,
    )?;
    let severity = shape.severity.as_str().to_string();
    let mut p = PropertyConstraint {
        path: path.as_str().to_string(),
        inverse: false,
        shape: match &shape.node {
            Term::NamedNode(n) => Some(n.as_str().to_string()),
            _ => None,
        },
        enforcement: checked.enforcement(&severity),
        severity,
        min_count: None,
        max_count: None,
        datatype: None,
        class: Vec::new(),
        node_kind: None,
        values: Vec::new(),
        other: Vec::new(),
    };
    let mut other = BTreeSet::new();
    if let Some(components) = shapes.template_other.get(&ps) {
        for component in components {
            charge(128 + component.as_str().len() as u64)?;
            other.insert(component.as_str().to_owned());
        }
    }
    for c in &shape.constraints {
        charge(
            128 + match c {
                Constraint::Datatype(n) => n.as_str().len() as u64,
                Constraint::Class(t) => match shapes.term(*t) {
                    Term::NamedNode(n) => n.as_str().len() as u64,
                    _ => 0,
                },
                _ => 0,
            },
        )?;
        match c {
            Constraint::MinCount(n) => p.min_count = Some(p.min_count.map_or(*n, |m| m.max(*n))),
            Constraint::MaxCount(n) => p.max_count = Some(p.max_count.map_or(*n, |m| m.min(*n))),
            Constraint::Datatype(d) if p.datatype.is_none() => {
                p.datatype = Some(d.as_str().to_string());
            }
            Constraint::NodeKind(k) if p.node_kind.is_none() => {
                p.node_kind = Some(k.iri().as_str().to_string());
            }
            Constraint::Class(t) => match shapes.term(*t) {
                Term::NamedNode(n) => p.class.push(n.as_str().to_string()),
                _ => {
                    other.insert(c.component().into_string());
                }
            },
            c => {
                other.insert(c.component().into_string());
            }
        }
    }
    p.class.sort();
    p.class.dedup();
    p.other = other.into_iter().collect();
    Ok(Some(p))
}

/// The source of the shapes read from graphs of `snap` (graph IRIs, or `default` for
/// the default graph), validated on request only.
pub fn graphs_source(snap: &Snapshot, graphs: &[String]) -> Result<ConstraintSource> {
    let iris: Vec<String> = graphs
        .iter()
        .map(|g| match g.as_str() {
            "default" => sparkles_core::sparql::ctx::DEFAULT_GRAPH_IRI.to_string(),
            g => g.to_string(),
        })
        .collect();
    let shapes = Shapes::from_store_graphs(snap, &iris)?;
    let (classes, other_targets) = class_constraints(&shapes, Checked::OnRequest);
    Ok(ConstraintSource {
        kind: SourceKind::Graphs,
        graphs: graphs.to_vec(),
        file: false,
        mode: None,
        threshold: None,
        shapes: shapes.len(),
        other_targets,
        classes,
    })
}

fn mode_name(m: GuardMode) -> &'static str {
    match m {
        GuardMode::Reject => "reject",
        GuardMode::Warn => "warn",
        GuardMode::Off => "off",
    }
}

fn severity_name(s: Severity) -> &'static str {
    match s {
        Severity::Violation => "violation",
        Severity::Warning => "warning",
        Severity::Info => "info",
    }
}

/// The source of the shapes an installed write-time guard validates every write against.
pub fn guard_source(guard: &ShaclGuard) -> ConstraintSource {
    configured_source(guard.config(), &guard.shapes())
}

/// The source of the shapes of a write-time validation configuration
/// ([`crate::guard::configured_shapes`]).
pub fn configured_source(cfg: &ValidationConfig, shapes: &Shapes) -> ConstraintSource {
    let checked = Checked::OnWrite {
        mode: cfg.mode,
        threshold: cfg.threshold,
    };
    let (classes, other_targets) = class_constraints(shapes, checked);
    ConstraintSource {
        kind: SourceKind::Guard,
        graphs: cfg.shapes.graphs.clone().unwrap_or_default(),
        file: cfg.shapes.file.is_some() || cfg.shapes.inline.is_some(),
        mode: Some(mode_name(cfg.mode).to_string()),
        threshold: Some(severity_name(cfg.threshold).to_string()),
        shapes: shapes.len(),
        other_targets,
        classes,
    }
}

#[cfg(test)]
mod template_tests {
    use super::*;
    use sparkles_core::{Error, access::Preparation, sparql::QueryOptions};
    use std::cell::{Cell, RefCell};
    use std::time::{Duration, Instant};

    fn graph() -> oxrdf::Graph {
        // A short chain of shared subpaths would expand to over a million
        // occurrences if the template compiler didn't stop during recursion.
        let mut input = String::from(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            @prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
            <urn:A> sh:targetClass <urn:Small> ; sh:property [ sh:path <urn:name> ] .
            <urn:B> sh:targetClass <urn:Large> ; sh:property [ sh:path _:l20 ] .
            _:l0 rdf:first <urn:edge> ; rdf:rest (<urn:edge>) .
        "#,
        );
        for i in 0..20 {
            input.push_str(&format!(
                "_:l{} rdf:first _:l{i} ; rdf:rest (_:l{i}) .\n",
                i + 1
            ));
        }
        Shapes::read_graph(&input, oxrdfio::RdfFormat::Turtle, None).unwrap()
    }

    #[test]
    fn template_path_expansion_charges_each_occurrence_and_skips_other_classes() {
        let graph = graph();
        let until = Instant::now() + Duration::from_secs(10);
        let prep = Preparation::for_request(&QueryOptions {
            max_memory_bytes: Some(128 * 1024),
            deadline: Some(until),
            ..Default::default()
        })
        .unwrap();
        let compile = |class| {
            let held = RefCell::new(prep.reserve(0).unwrap());
            graph_templates(&graph, class, until, &|bytes| {
                held.borrow_mut().grow_by(bytes)
            })
        };
        let catalog = compile(None).unwrap();
        assert_eq!(catalog.len(), 2);
        assert!(catalog.iter().all(|c| c.properties.is_empty()));
        assert_eq!(
            compile(Some("urn:Small")).unwrap()[0].properties[0].path,
            "urn:name"
        );
        let err = compile(Some("urn:Large")).unwrap_err();
        assert!(
            matches!(err.downcast_ref::<Error>(), Some(Error::BudgetExceeded(_))),
            "{err:#}"
        );
        let calls = Cell::new(0);
        let err = graph_templates(&graph, Some("urn:Large"), until, &|_| {
            calls.set(calls.get() + 1);
            if calls.get() >= 200 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert!(
            matches!(err.downcast_ref::<Error>(), Some(Error::Cancelled)),
            "{err:#}"
        );
        let err = graph_templates(&graph, None, Instant::now(), &|_| Ok(())).unwrap_err();
        assert!(
            matches!(err.downcast_ref::<Error>(), Some(Error::Timeout)),
            "{err:#}"
        );
    }

    #[test]
    fn template_reports_uncompiled_constraint_names() {
        let graph = Shapes::read_graph(
            r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            <urn:S> sh:targetClass <urn:C> ; sh:property [ sh:path <urn:p> ;
                sh:pattern "[" ; sh:sparql [ sh:select "not a query" ] ;
                sh:node [ sh:path "not a path" ] ] .
        "#,
            oxrdfio::RdfFormat::Turtle,
            None,
        )
        .unwrap();
        let classes = graph_templates(
            &graph,
            Some("urn:C"),
            Instant::now() + Duration::from_secs(5),
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(
            classes[0].properties[0].other,
            ["Node", "Pattern", "SPARQL"]
                .map(|name| format!("http://www.w3.org/ns/shacl#{name}ConstraintComponent"))
        );
    }

    #[test]
    fn template_guard_extraction_checks_during_the_walk() {
        let shapes = Shapes::from_graph(
            Shapes::read_graph(
                r#"
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            <urn:A> sh:targetClass <urn:Class> ; sh:node <urn:B> .
            <urn:B> sh:and (<urn:A> <urn:C>) .
            <urn:C> sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .
        "#,
                oxrdfio::RdfFormat::Turtle,
                None,
            )
            .unwrap(),
        )
        .unwrap();
        for cancel in [false, true] {
            let calls = Cell::new(0);
            let err = template_constraints(&shapes, Checked::OnRequest, Some("urn:Class"), &|_| {
                calls.set(calls.get() + 1);
                if calls.get() < 8 {
                    Ok(())
                } else if cancel {
                    Err(Error::Cancelled)
                } else {
                    Err(Error::Timeout)
                }
            })
            .unwrap_err();
            assert!(matches!(
                (cancel, err),
                (true, Error::Cancelled) | (false, Error::Timeout)
            ));
        }
        let prep = Preparation::for_request(&QueryOptions {
            max_memory_bytes: Some(512),
            ..Default::default()
        })
        .unwrap();
        let held = RefCell::new(prep.reserve(0).unwrap());
        let err = template_constraints(&shapes, Checked::OnRequest, Some("urn:Class"), &|bytes| {
            held.borrow_mut().grow_by(bytes)
        })
        .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)));
    }
}
