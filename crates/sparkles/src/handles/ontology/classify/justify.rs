//! One checked support for a clause of an immutable classification. Each trial uses
//! private saturation state and the same producer options. No trial publishes a result.
use super::super::kept::{KeptQuery, KeptRead, Part};
use super::*;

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
        let support = minimize(&o, &request, opts, &[], |out, sat, _| {
            let t = &out.taxonomy;
            let class = sparkles_owl::Class::new;
            out.consistent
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
                }
        })?;
        let renderer = sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
        let support = support.iter().map(|a| renderer.axiom(a)).collect();
        if self
            .kept_select(req, &snap, opts, q.result_id, q.assertions, q.el_only)
            .1
            .is_none()
        {
            return Err(unavailable());
        }
        Ok((reply, support))
    }

    /// Check a requested axiom independently of a kept page. A missing proof
    /// is never reported as a negative entailment.
    pub fn justify_axiom(
        &self,
        req: &OntologyRequest,
        goal: &Axiom,
        assertions: bool,
        opts: &QueryOptions,
    ) -> Result<(Opened, Vec<Axiom>)> {
        if req.inferences || req.imports == ImportMode::Fetch {
            return Err(Error::invalid("justification needs asserted, local inputs"));
        }
        sparkles_owl::validate::axiom(goal).map_err(|e| Error::invalid(e.0))?;
        let opts = self.anchored(opts)?;
        let o = self.open(req, &opts)?;
        if !logical(&goal.kind) && o.ontology.contains(goal) {
            return Ok((o, vec![goal.clone()]));
        }
        let request = ClassifyRequest {
            assertions,
            threads: 1,
            ..Default::default()
        };
        let probes = sparkles_owl::transform::entailment_probes(&goal.kind, || {
            sparkles_owl::Individual::named(format!(
                "urn:x-sparkles:witness:{}",
                uuid::Uuid::new_v4()
            ))
        });
        let support = minimize(&o, &request, &opts, &probes, |out, _, input| {
            input.contains(&&goal.kind)
                || (!probes.is_empty() && !out.consistent)
                || sparkles_owl::transform::hierarchy_entails(&out.taxonomy, &goal.kind)
                    == Some(true)
        })?;
        Ok((o, support))
    }
}

fn minimize(
    o: &Opened,
    request: &ClassifyRequest,
    opts: &QueryOptions,
    probes: &[AxiomKind],
    proved: impl Fn(&Classification, &Saturation, &[&AxiomKind]) -> bool,
) -> Result<Vec<Axiom>> {
    let unavailable =
        || Error::invalid("no checked support for this axiom in the selected classifier fragment");
    let work = working(opts, o);
    let too_large = || Error::invalid("justification exceeds the 1 MiB byte budget");
    let mut axioms = Vec::new();
    let mut bytes = 0usize;
    let mut charge = |kind: &AxiomKind| -> Result<()> {
        check(opts)?;
        stage_axioms(&work, 1)?;
        bytes = bytes.saturating_add(sparkles_owl::classify::axiom_copy_bytes(kind));
        if bytes > MAX_BYTES {
            return Err(too_large());
        }
        Ok(())
    };
    for ax in o.ontology.axioms.keys() {
        check(opts)?;
        if logical(&ax.kind) {
            charge(&ax.kind)?;
            axioms.push(&ax.kind);
        }
    }
    let mut assertions = Vec::new();
    if request.assertions {
        o.assertions_with_memory(opts, Some(&work), |ax, triple, _| {
            if let Some(ax) = classified(ax, triple)
                && logical(&ax.kind)
            {
                charge(&ax.kind)?;
                stage_assertion(&work, &ax)?;
                assertions.push(ax);
            }
            Ok(true)
        })?;
        axioms.extend(assertions.iter().map(|a| &a.kind));
    }
    for probe in probes {
        charge(probe)?;
    }
    let staged = work.lock().bytes();
    let proves = |premises: &[&AxiomKind]| -> Result<bool> {
        let mut input = premises.to_vec();
        input.extend(probes);
        check(opts)?;
        let mut sat = Saturation::new();
        let (out, _) = run(
            &mut sat,
            ClassifyRun {
                axioms: &input,
                changes: None,
                par: admit(1, opts)?,
                opts,
                request,
                dropped: None,
                unmapped: &Unmapped::default,
                work: &work,
                reused_credit: 0,
            },
        )?;
        work.lock().grow(sat.description_memory() as u64)?;
        let holds = proved(&out, &sat, premises);
        drop(out);
        drop(sat);
        work.lock().shrink_to(staged);
        Ok(holds)
    };
    if !proves(&axioms)? {
        return Err(unavailable());
    }
    // Drop large irrelevant blocks first. The final singleton pass checks
    // every surviving premise, including premises at a chunk boundary.
    let mut width = axioms.len().next_power_of_two();
    loop {
        let mut end = axioms.len();
        while end != 0 {
            let start = end.saturating_sub(width);
            let mut trial = Vec::with_capacity(axioms.len());
            trial.extend_from_slice(&axioms[..start]);
            trial.extend_from_slice(&axioms[end..]);
            if proves(&trial)? {
                axioms = trial;
            }
            end = start;
        }
        if width == 1 {
            break;
        }
        width /= 2;
    }
    if !proves(&axioms)? {
        return Err(unavailable());
    }
    work.lock().grow((bytes * 8 + MAX_BYTES) as u64)?;
    let renderer = sparkles_owl::ofn::Renderer::new(std::iter::empty::<(String, String)>());
    let mut remaining = MAX_BYTES;
    axioms
        .into_iter()
        .map(|ax| {
            check(opts)?;
            let ax = Axiom::new(ax.clone());
            let text = renderer
                .axiom_bounded(&ax, remaining)
                .ok_or_else(too_large)?;
            remaining -= text.len();
            Ok(ax)
        })
        .collect()
}

#[test]
fn a_small_support_can_be_checked_among_more_than_256_axioms() {
    let ds = crate::Dataset::memory();
    let mut update =
        String::from("PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> INSERT DATA { ");
    for i in 0..300 {
        update.push_str(&format!("<urn:C{i}> rdfs:subClassOf <urn:Top> . "));
    }
    update.push_str("<urn:Top> rdfs:subClassOf <urn:End> }");
    ds.update(&update).unwrap();
    let goal = Axiom::sub_class_of(
        sparkles_owl::Class::new("urn:C42"),
        sparkles_owl::Class::new("urn:End"),
    );
    let (_, support) = ds
        .ontology()
        .justify_axiom(&Default::default(), &goal, false, &Default::default())
        .unwrap();
    assert_eq!(support.len(), 2);
}
