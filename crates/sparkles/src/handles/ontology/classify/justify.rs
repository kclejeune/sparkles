//! One checked support for a clause of an immutable classification. Each trial uses
//! private saturation state and the same producer options. No trial publishes a result.
use super::super::kept::{KeptQuery, KeptRead, Part};
use super::*;

const MAX_AXIOMS: usize = 256;
const MAX_BYTES: usize = 1 << 20;

impl Ontologies {
    /// Explain the named clause at the pinned page offset, or unsatisfiability
    /// for a status read with owl:Nothing as the target.
    pub fn justify_kept(
        &self,
        req: &OntologyRequest,
        q: &KeptQuery,
        iri: &str,
        opts: &QueryOptions,
    ) -> Result<(KeptRead, Vec<String>)> {
        if req.imports == ImportMode::Fetch
            || q.result_id.is_none()
            || !matches!(req.at, Some(crate::history::At::Commit(_)))
        {
            return Err(Error::invalid(
                "justify requires a resultId and at=commit:N",
            ));
        }
        let about = q
            .about
            .as_deref()
            .ok_or_else(|| Error::invalid("justify requires about"))?;
        if !matches!(
            q.part,
            Part::Status
                | Part::Parents
                | Part::Equivalents
                | Part::ObjectParents
                | Part::ObjectEquivalents
                | Part::DataParents
                | Part::DataEquivalents
                | Part::Types
        ) {
            return Err(Error::invalid("this part does not name a frame clause"));
        }
        let (snap, controls) = self.state(req, opts)?;
        if controls.graphs.is_some() || !snap.cacheable {
            return Err(Error::NotPermitted(
                "a restricted view cannot use a shared classification".into(),
            ));
        }
        let opts = &controls;
        let reply = self.kept_classification(req, q, opts)?;
        let unavailable =
            || Error::invalid("the selected clause or its classification is unavailable");
        let result = reply.result.as_ref().ok_or_else(unavailable)?;
        if result.justifications == "unavailable"
            || if q.part == Part::Status {
                iri != vocab::OWL_NOTHING
                    || !reply
                        .entity
                        .as_ref()
                        .is_some_and(|e| e.unsatisfiable == Some(true))
            } else {
                reply
                    .page
                    .as_ref()
                    .and_then(|p| p.items.first())
                    .and_then(|item| item["iri"].as_str())
                    != Some(iri)
            }
        {
            return Err(unavailable());
        }
        let o = self.open_at(&snap, req, opts)?;
        let work = working(opts, &o);
        let too_large = || Error::invalid("justification exceeds 256 logical axioms or 1 MiB");
        stage_axioms(&work, MAX_AXIOMS)?;
        let mut axioms = Vec::with_capacity(MAX_AXIOMS);
        let mut bytes = 0usize;
        let mut charge = |kind: &AxiomKind| -> Result<()> {
            check(opts)?;
            bytes = bytes.saturating_add(sparkles_owl::classify::axiom_copy_bytes(kind));
            if bytes > MAX_BYTES {
                return Err(too_large());
            }
            Ok(())
        };
        for ax in o.ontology.axioms.keys() {
            check(opts)?;
            if logical(&ax.kind) {
                if axioms.len() == MAX_AXIOMS {
                    return Err(too_large());
                }
                charge(&ax.kind)?;
                axioms.push(&ax.kind);
            }
        }
        let mut assertions = Vec::new();
        if q.assertions {
            o.assertions_with_memory(opts, Some(&work), |ax, triple, _| {
                if let Some(ax) = classified(ax, triple)
                    && logical(&ax.kind)
                {
                    if axioms.len() + assertions.len() == MAX_AXIOMS {
                        return Err(too_large());
                    }
                    charge(&ax.kind)?;
                    stage_assertion(&work, &ax)?;
                    assertions.push(ax);
                }
                Ok(true)
            })?;
            axioms.extend(assertions.iter().map(|a| &a.kind));
        }
        let request = ClassifyRequest {
            assertions: q.assertions,
            el_only: q.el_only,
            threads: 1,
            expansion: if result.expansion == "eager" {
                Expansion::Eager
            } else {
                Expansion::Cautious
            },
            ..Default::default()
        };
        let staged = work.lock().bytes();
        let proves = |input: &[&AxiomKind]| -> Result<bool> {
            check(opts)?;
            let mut sat = Saturation::new();
            let (out, _) = run(
                &mut sat,
                ClassifyRun {
                    axioms: input,
                    changes: None,
                    par: admit(1, opts)?,
                    opts,
                    request: &request,
                    dropped: None,
                    unmapped: &Unmapped::default,
                    work: &work,
                    reused_credit: 0,
                },
            )?;
            work.lock().grow(sat.description_memory() as u64)?;
            let t = &out.taxonomy;
            let class = sparkles_owl::Class::new;
            let proved = out.consistent
                && match q.part {
                    Part::Status => t.is_unsatisfiable(&class(about)),
                    Part::Parents => t.is_subclass(&class(about), &class(iri)),
                    Part::Equivalents => t.equivalents(&class(about)).contains(&class(iri)),
                    Part::Types => {
                        let mut found = false;
                        sat.visit_realization(&mut |name, types| {
                            if name == about {
                                for c in types {
                                    found |= c == iri;
                                }
                            }
                            !found
                        });
                        found
                    }
                    _ => {
                        let object =
                            matches!(q.part, Part::ObjectParents | Part::ObjectEquivalents);
                        let mut forward = false;
                        let mut reverse = matches!(q.part, Part::ObjectParents | Part::DataParents);
                        sat.visit_property_hierarchy(object, &mut |name, _, supers| {
                            if name == about {
                                for p in supers {
                                    forward |= p == iri;
                                }
                            } else if name == iri && !reverse {
                                for p in supers {
                                    reverse |= p == about;
                                }
                            }
                            !(forward && reverse)
                        });
                        forward && reverse
                    }
                };
            drop(out);
            drop(sat);
            work.lock().shrink_to(staged);
            Ok(proved)
        };
        if !proves(&axioms)? {
            return Err(unavailable());
        }
        for index in (0..axioms.len()).rev() {
            let omitted = axioms.remove(index);
            if !proves(&axioms)? {
                axioms.insert(index, omitted);
            }
        }
        if !proves(&axioms)? {
            return Err(unavailable());
        }
        work.lock().grow((bytes * 8 + MAX_BYTES) as u64)?;
        let renderer = sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
        let mut support = Vec::new();
        let mut remaining = MAX_BYTES;
        for ax in axioms {
            check(opts)?;
            let text = renderer.axiom(&Axiom::new(ax.clone()));
            remaining = remaining.checked_sub(text.len()).ok_or_else(too_large)?;
            support.push(text);
        }
        if self
            .kept_select(req, &snap, opts, q.result_id, q.assertions, q.el_only)
            .1
            .is_none()
        {
            return Err(unavailable());
        }
        Ok((reply, support))
    }
}
