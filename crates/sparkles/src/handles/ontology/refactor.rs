//! Atomic graph-scoped refactorings over stored RDF, including unmapped terms.
use super::{Ontologies, OntologyRequest, check};
use crate::commit::{CommitKind, Receipt};
use crate::error::{Error, Result};
use crate::sparql::QueryOptions;
use oxrdf::{NamedNode, Term};
use serde::Deserialize;
use sparkles_owl::transform::replace_iri;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Refactor {
    Rename {
        iri: String,
        replacement: String,
    },
    Merge {
        iri: String,
        replacement: String,
    },
    Deprecate {
        iri: String,
        replacement: String,
    },
    Delete {
        iri: String,
    },
    Move {
        target: String,
        axioms: Vec<serde_json::Value>,
    },
}

impl Ontologies {
    /// Rewrite only the explicitly selected graphs. Hidden references make
    /// collision and usage checks unreliable, so refuse restricted reads.
    pub fn refactor(
        &self,
        req: &OntologyRequest,
        op: &Refactor,
        opts: &QueryOptions,
    ) -> Result<Receipt> {
        self.check_unpinned("refactoring")?;
        req.validate()?;
        if req.at.is_some()
            || req.inferences
            || req.imports == sparkles_reasoner::inputs::ImportMode::Fetch
        {
            return Err(Error::invalid(
                "refactoring edits local asserted graphs at the head",
            ));
        }
        let opts = self.anchored(opts)?;
        let mut write = opts.write.clone();
        if write.graphs.is_none() {
            write.graphs = opts.graphs.clone();
        }
        if [opts.graphs.as_ref(), write.graphs.as_ref()]
            .into_iter()
            .flatten()
            .any(|v| !v.reads_everything())
        {
            return Err(Error::NotPermitted(
                "refactoring requires a complete read view".into(),
            ));
        }
        if let Refactor::Move { target, axioms } = op {
            use super::{EditFromHeadError, EditRequest, GraphRef, ImportMode};
            let graph = if target == "default" {
                GraphRef::Default
            } else {
                NamedNode::new(target.as_str()).map_err(|e| Error::invalid(e.to_string()))?;
                GraphRef::Named(target.clone())
            };
            if req.graphs().len() != 1 || req.graphs().contains(&graph) || axioms.is_empty() {
                return Err(Error::invalid(
                    "move needs one source, a distinct target and at least one axiom",
                ));
            }
            let prefixes: Vec<_> = self.ds.prefixes().into_iter().collect();
            let moved = axioms
                .iter()
                .map(|a| super::wire::axiom_of(a, "axioms", &prefixes))
                .collect::<Result<Vec<_>>>()?;
            let local = OntologyRequest {
                imports: ImportMode::None,
                ..req.clone()
            };
            return self
                .edit_from_head(
                    &local,
                    Some(&graph),
                    None,
                    &opts,
                    |_, _| {},
                    |opened| {
                        for ax in &moved {
                            if !opened.contains_axiom(ax)? {
                                return Err(Error::invalid(
                                    "a moved axiom is absent from the source graph",
                                ));
                            }
                        }
                        Ok((
                            EditRequest {
                                add: moved.clone(),
                                remove: moved,
                                declare: Some(false),
                                graph: Some(graph.clone()),
                                message: None,
                            },
                            (),
                        ))
                    },
                )
                .map(|(outcome, ())| outcome.receipt)
                .map_err(|e| match e {
                    EditFromHeadError::Store(e) | EditFromHeadError::Build(e) => e,
                });
        }
        let (iri, replacement) = match op {
            Refactor::Move { .. } => unreachable!(),
            Refactor::Rename { iri, replacement }
            | Refactor::Merge { iri, replacement }
            | Refactor::Deprecate { iri, replacement } => (iri, Some(replacement)),
            Refactor::Delete { iri } => (iri, None),
        };
        let parse =
            |s: &String| NamedNode::new(s.clone()).map_err(|e| Error::invalid(e.to_string()));
        let from = parse(iri)?;
        let to = replacement.map(parse).transpose()?;
        if to.as_ref() == Some(&from) {
            return Err(Error::invalid("replacement equals source"));
        }
        let mut txn = self.ds.store().try_write_with(CommitKind::Update, write)?;
        txn.check_protected()?;
        if txn.is_dry_run() && txn.check_precondition().is_err() {
            return txn.commit();
        }
        txn.check_precondition()?;
        let head = txn.base().clone();
        // Datatypes and IRIs inside triple terms need not have standalone IDs.
        let source = head.lookup_iri(iri);
        let mut used = false;
        let mut destination_used = false;
        let mut memory = crate::reasoning::memory::Memory::query(&opts);
        for graph in req.graphs() {
            let Some(g) = graph.id(&head) else { continue };
            txn.check_graph_writable(g)?;
            let mut here = false;
            head.for_each_quad_in(&[g.0], |quad| {
                check(&opts)?;
                let mut next = *quad;
                let mut changed = false;
                for i in 0..3 {
                    if Some(quad[i]) != source
                        && i < 2
                        && !to
                            .as_ref()
                            .is_some_and(|n| head.lookup_iri(n.as_str()) == Some(quad[i]))
                    {
                        continue;
                    }
                    let mut term = head
                        .term(quad[i])
                        .ok_or_else(|| Error::invalid("cannot decode refactoring input"))?;
                    if let Some(target) = &to
                        && !destination_used
                    {
                        destination_used = replace_iri(&mut term.clone(), target, &from);
                    }
                    if replace_iri(&mut term, &from, to.as_ref().unwrap_or(&from)) {
                        if matches!(op, Refactor::Delete { .. }) && i != 0 {
                            return Err(Error::invalid("the entity is still in use"));
                        }
                        if matches!(op, Refactor::Rename { .. } | Refactor::Merge { .. }) {
                            next[i] = txn.intern(&term)?;
                        }
                        changed = true;
                    }
                }
                if changed {
                    here = true;
                    if !matches!(op, Refactor::Deprecate { .. }) {
                        memory.grow(1024)?;
                        txn.delete(*quad)?;
                        if to.is_some() {
                            txn.insert(next)?;
                        }
                    }
                }
                Ok(())
            })?;
            used |= here;
            if here && let Refactor::Deprecate { .. } = op {
                let source = txn.intern(&Term::NamedNode(from.clone()))?;
                let deprecated = txn.intern(&Term::NamedNode(NamedNode::new_unchecked(
                    "http://www.w3.org/2002/07/owl#deprecated",
                )))?;
                let replaced = txn.intern(&Term::NamedNode(NamedNode::new_unchecked(
                    "http://purl.obolibrary.org/obo/IAO_0100001",
                )))?;
                let yes = txn.intern(&Term::Literal(true.into()))?;
                let replacement = txn.intern(&Term::NamedNode(to.clone().unwrap()))?;
                txn.insert([source, deprecated, yes, g])?;
                txn.insert([source, replaced, replacement, g])?;
            }
        }
        if !used {
            return Err(Error::invalid(
                "the source is absent from the selected graphs",
            ));
        }
        if matches!(op, Refactor::Rename { .. }) && destination_used {
            return Err(Error::invalid("replacement exists, use merge"));
        }
        if matches!(op, Refactor::Merge { .. }) && !destination_used {
            return Err(Error::invalid("merge requires an existing replacement"));
        }
        txn.commit()
    }
}
