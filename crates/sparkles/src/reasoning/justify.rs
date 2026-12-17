//! Bounded black-box contraction and hitting-set enumeration of asserted supports.

use super::analysis::{self, AnalysisControl, AnalysisOptions, AnalysisProgram, hold};
use super::diff::{check_complete, finding_json, finding_key};
use super::memory::Memory;
use crate::id::Id;
use crate::store::Snapshot;
use crate::{Dataset, Error, Result};
use oxrdf::{GraphName, NamedNode, Quad, Term};
use serde_json::{Value, json};
use sparkles_reasoner::diagnostics::{Evidence, Finding, Severity};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum JustifyTarget {
    Finding(Finding),
    Class(NamedNode),
    AllClasses,
}

#[derive(Clone)]
pub struct JustifyRequest {
    pub target: JustifyTarget,
    pub at: String,
    pub analysis: AnalysisOptions,
    pub max_checks: usize,
    pub max_justifications: usize,
}

impl JustifyRequest {
    pub fn new(target: JustifyTarget) -> Self {
        Self {
            target,
            at: "head".into(),
            analysis: Default::default(),
            max_checks: 500,
            max_justifications: 5,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SupportFact {
    pub quad: Quad,
    /// `schema` for ontology axioms, otherwise `assertion`.
    pub role: &'static str,
}

#[derive(Clone, Debug)]
pub struct Justification {
    pub facts: Vec<SupportFact>,
}

#[derive(Clone, Debug)]
pub struct JustifiedTarget {
    pub class: Option<NamedNode>,
    pub finding: Option<Finding>,
    /// A negative result is conclusive only when `complete` is true.
    pub holds: bool,
    pub justifications: Vec<Justification>,
    pub complete: bool,
}

#[derive(Clone, Debug)]
pub struct JustificationReport {
    pub commit: u64,
    pub results: Vec<JustifiedTarget>,
    pub checks: usize,
    pub complete: bool,
}

impl JustificationReport {
    pub fn to_json(&self) -> Value {
        let term = crate::sparql::results::term_json;
        json!({"justificationFormat":1,"commit":self.commit,"checks":self.checks,"complete":self.complete,
            "results":self.results.iter().map(|result| json!({
                "class":result.class.as_ref().map(NamedNode::as_str),"finding":result.finding.as_ref().map(finding_json),
                "holds":result.holds,"complete":result.complete,
                "justifications":result.justifications.iter().map(|support| json!({"facts":support.facts.iter().map(|fact| {
                    let graph=match &fact.quad.graph_name {GraphName::DefaultGraph=>json!("default"),GraphName::NamedNode(node)=>term(&node.clone().into()),GraphName::BlankNode(node)=>term(&node.clone().into())};
                    json!({"triple":[term(&fact.quad.subject.clone().into()),term(&fact.quad.predicate.clone().into()),term(&fact.quad.object)],"graph":graph,"role":fact.role})
                }).collect::<Vec<_>>() })).collect::<Vec<_>>() })).collect::<Vec<_>>()})
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Truth {
    Yes,
    No,
    Unknown,
}

struct Search<'a> {
    dataset: &'a Dataset,
    snapshot: Arc<Snapshot>,
    program: AnalysisProgram,
    options: &'a AnalysisOptions,
    control: &'a AnalysisControl,
    quads: Vec<[Id; 4]>,
    fixed: HashSet<[Id; 4]>,
    target: Finding,
    probe: Option<Term>,
    variables: HashSet<String>,
    checks: &'a mut usize,
    max_checks: usize,
    bytes: usize,
    stopped: bool,
}

impl Search<'_> {
    fn oracle(&mut self, support: &[usize]) -> Result<Truth> {
        if let Err(error) = self.control.check() {
            if matches!(error, Error::Cancelled) {
                return Err(error);
            }
            self.stopped = true;
            return Ok(Truth::Unknown);
        }
        if self.stopped || *self.checks >= self.max_checks {
            self.stopped = true;
            return Ok(Truth::Unknown);
        }
        *self.checks += 1;
        // Contraction and exhaustive enumeration both preserve the order
        // of the sorted quad IDs. Borrow the support throughout the copy.
        let subset = |quad: &[Id; 4]| {
            self.fixed.contains(quad)
                || support
                    .binary_search_by_key(quad, |&i| self.quads[i])
                    .is_ok()
        };
        let check_list = if self.probe.is_some() {
            Vec::new()
        } else {
            vec![self.target.check.to_string()]
        };
        let state = match analysis::probe(
            analysis::AnalyzeRequest {
                dataset: self.dataset,
                snapshot: &self.snapshot,
                program: &self.program,
                options: self.options,
                control: self.control,
                retained: self.bytes,
                subset: Some(&subset),
                checks: &check_list,
            },
            analysis::Capture::Diagnostics,
        ) {
            Ok(state) => state,
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(error) => {
                if self.control.check().is_err() {
                    self.stopped = true;
                    return Ok(Truth::Unknown);
                }
                return Err(error);
            }
        };
        let mut matched = false;
        for finding in &state.diagnostics.findings {
            let matches = match if let Some(probe) = &self.probe {
                Ok(probe_conflict(finding, probe))
            } else {
                matches_finding(&self.target, finding, &self.variables, self.control)
            } {
                Ok(matches) => matches,
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(error) => {
                    if self.control.check().is_err() {
                        self.stopped = true;
                        return Ok(Truth::Unknown);
                    }
                    return Err(error);
                }
            };
            if matches {
                matched = true;
                break;
            }
        }
        if matched {
            Ok(Truth::Yes)
        } else if if self.probe.is_some() {
            state
                .diagnostics
                .checks
                .iter()
                .all(|check| check_complete(&state.diagnostics, check.id))
        } else {
            check_complete(&state.diagnostics, self.target.check)
        } {
            Ok(Truth::No)
        } else {
            self.stopped = true;
            Ok(Truth::Unknown)
        }
    }

    /// Chunk contraction followed by every single deletion certifies subset minimality
    /// for monotone programs. No support is returned after an unknown check.
    fn contract(&mut self, mut support: Vec<usize>, monotone: bool) -> Result<Option<Vec<usize>>> {
        if !monotone {
            return self.exhaustive(&support);
        }
        match self.oracle(&support)? {
            Truth::Yes => {}
            Truth::No | Truth::Unknown => return Ok(None),
        }
        let mut width = (support.len() / 2).max(1);
        while width > 1 {
            let mut start = 0;
            while start < support.len() {
                let end = (start + width).min(support.len());
                let candidate = support[..start]
                    .iter()
                    .chain(&support[end..])
                    .copied()
                    .collect::<Vec<_>>();
                match self.oracle(&candidate)? {
                    Truth::Yes => support = candidate,
                    Truth::No => start = end,
                    Truth::Unknown => return Ok(None),
                }
            }
            width /= 2;
        }
        let mut index = 0;
        while index < support.len() {
            let candidate = support[..index]
                .iter()
                .chain(&support[index + 1..])
                .copied()
                .collect::<Vec<_>>();
            match self.oracle(&candidate)? {
                Truth::Yes => support = candidate,
                Truth::No => index += 1,
                Truth::Unknown => return Ok(None),
            }
        }
        Ok(Some(support))
    }

    /// Nonmonotone programs require checking all smaller subsets, including when the
    /// whole candidate fails. Cardinality order makes every returned support minimal.
    fn exhaustive(&mut self, allowed: &[usize]) -> Result<Option<Vec<usize>>> {
        for size in 0..=allowed.len() {
            let mut positions: Vec<_> = (0..size).collect();
            loop {
                let support: Vec<_> = positions
                    .iter()
                    .map(|&position| allowed[position])
                    .collect();
                match self.oracle(&support)? {
                    Truth::Yes => return Ok(Some(support)),
                    Truth::Unknown => return Ok(None),
                    Truth::No => {}
                }
                let Some(pivot) = (0..size)
                    .rev()
                    .find(|&index| positions[index] < allowed.len() - size + index)
                else {
                    break;
                };
                positions[pivot] += 1;
                for index in pivot + 1..size {
                    positions[index] = positions[index - 1] + 1;
                }
            }
        }
        Ok(None)
    }

    fn enumerate(&mut self, max: usize, monotone: bool) -> Result<(Vec<Justification>, bool)> {
        if max == 0 {
            return Ok((Vec::new(), false));
        }
        let mut queue = VecDeque::from([BTreeSet::new()]);
        let mut visited = HashSet::new();
        let mut known = HashSet::new();
        let mut results = Vec::new();
        while let Some(forbidden) = queue.pop_front() {
            if let Err(error) = self.control.check() {
                if matches!(error, Error::Cancelled) {
                    return Err(error);
                }
                return Ok((results, false));
            }
            if !visited.insert(forbidden.clone()) {
                continue;
            }
            let allowed = (0..self.quads.len())
                .filter(|index| !forbidden.contains(index))
                .collect();
            let Some(support) = self.contract(allowed, monotone)? else {
                if self.stopped {
                    return Ok((results, false));
                }
                continue;
            };
            if known.insert(support.clone()) {
                // A diagnostics-only probe does not decode the asserted facts.
                // Admit each returned support under the same decoding share
                // as a full analysis, including previously retained results.
                let mut facts = Vec::new();
                for &index in &support {
                    self.control.check()?;
                    let mut scratch =
                        decoding_memory(self.dataset, self.control, self.options, self.bytes)?;
                    let ids = &self.quads[index];
                    let [s, p, o] =
                        analysis::decode_fact(&self.snapshot, ids, self.control, &mut scratch)?;
                    let graph = if ids[3] == Id::DEFAULT_GRAPH {
                        GraphName::DefaultGraph
                    } else {
                        match super::memory::term(&self.snapshot, ids[3], &mut scratch, &mut || {
                            self.control.check()
                        })
                        .map_err(analysis::share_error)?
                        {
                            Some(Term::NamedNode(n)) => GraphName::NamedNode(n),
                            Some(Term::BlankNode(b)) => GraphName::BlankNode(b),
                            _ => return Err(Error::Corrupt("invalid support graph".into())),
                        }
                    };
                    let quad = Quad::new(
                        oxrdf::NamedOrBlankNode::try_from(s)
                            .map_err(|_| Error::Corrupt("invalid support subject".into()))?,
                        NamedNode::try_from(p)
                            .map_err(|_| Error::Corrupt("invalid support predicate".into()))?,
                        o,
                        graph,
                    );
                    hold(
                        self.options.max_memory,
                        &mut self.bytes,
                        256 + quad.to_string().len() * 2,
                    )?;
                    facts.push(SupportFact {
                        role: role(&quad),
                        quad,
                    });
                }
                results.push(Justification { facts });
                // A cutoff cannot certify unvisited alternatives. Do not
                // allocate a child for each fact if none can be searched.
                if results.len() >= max || *self.checks >= self.max_checks {
                    return Ok((results, support.is_empty() && queue.is_empty()));
                }
            }
            // Every other minimal support must exclude at least one element of this
            // support. The empty support therefore closes this whole search tree.
            for &index in &support {
                self.control.check()?;
                hold(
                    self.options.max_memory,
                    &mut self.bytes,
                    64 + (forbidden.len() + 1) * 16,
                )?;
                let mut child = forbidden.clone();
                child.insert(index);
                queue.push_back(child);
            }
        }
        Ok((results, true))
    }
}

fn decoding_memory(
    dataset: &Dataset,
    control: &AnalysisControl,
    options: &AnalysisOptions,
    retained: usize,
) -> Result<Memory> {
    Ok(Memory::new(
        control
            .available(options, retained)?
            .map(|bytes| (bytes / 8) as u64),
        dataset.state().pool.as_ref().map(|pool| pool.work_parent()),
    ))
}

fn role(quad: &Quad) -> &'static str {
    let predicate = quad.predicate.as_str();
    if predicate.starts_with("http://www.w3.org/2000/01/rdf-schema#")
        || predicate.starts_with("http://www.w3.org/2002/07/owl#")
        || matches!(
            predicate,
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#first"
                | "http://www.w3.org/1999/02/22-rdf-syntax-ns#rest"
        )
    {
        "schema"
    } else {
        "assertion"
    }
}

fn monotone(program: &AnalysisProgram) -> Result<bool> {
    use sparkles_reasoner::Clause;
    fn safe(rule: &sparkles_reasoner::Rule) -> bool {
        rule.body.iter().all(|clause| match clause {
            Clause::Builtin(call) => !matches!(
                call.name.as_str(),
                "noValue" | "now" | "listNotContains" | "listLength" | "listEntry" | "listForAll"
            ),
            Clause::Rule(rule) => safe(rule),
            // a negated atom is not monotone
            Clause::Not(_) => false,
            _ => true,
        }) && rule.head.iter().all(|clause| match clause {
            Clause::Builtin(_) => false,
            Clause::Rule(rule) => safe(rule),
            _ => true,
        })
    }
    Ok(!program.extras.geo_default_geometry
        && program
            .profile
            .rules()
            .map_err(|error| Error::invalid(error.to_string()))?
            .iter()
            .all(safe))
}

struct FindingSupportRequest<'a> {
    dataset: &'a Dataset,
    snapshot: Arc<Snapshot>,
    program: AnalysisProgram,
    options: &'a AnalysisOptions,
    control: &'a AnalysisControl,
    target: Finding,
    fixed: HashSet<[Id; 4]>,
    request: &'a JustifyRequest,
    probe: Option<Term>,
}

fn finding_support(req: FindingSupportRequest<'_>, checks: &mut usize) -> Result<JustifiedTarget> {
    let FindingSupportRequest {
        dataset,
        snapshot,
        program,
        options,
        control,
        target,
        fixed,
        request,
        probe,
    } = req;
    let view = analysis::view(&snapshot, options)?;
    let (graphs, graphs_bytes) = analysis::input_graphs_controlled(
        &view,
        &program,
        options,
        control,
        options.max_memory,
        dataset.state().pool.as_ref().map(|p| p.work_parent()),
    )?;
    let mut bytes = 0;
    hold(options.max_memory, &mut bytes, graphs_bytes)?;
    let mut quads = Vec::new();
    view.for_each_quad(|quad| {
        control.check()?;
        if graphs.contains(&quad[3]) && !fixed.contains(quad) {
            hold(options.max_memory, &mut bytes, 64)?;
            quads.push(*quad);
        }
        Ok(())
    })?;
    quads.sort();
    // Storage IDs of generated witnesses change when an isolated closure allocates
    // them again. Only blank nodes actually present in the source inferred graph and
    // absent from asserted inputs are existential variables. Asserted blank identities
    // and unknown user-supplied labels remain constants.
    let mut target_blanks = HashSet::new();
    blank_names(&target.focus, &mut target_blanks);
    for (_, evidence) in &target.evidence {
        match evidence {
            Evidence::One(term) => blank_names(term, &mut target_blanks),
            Evidence::Many(terms) => {
                for term in terms {
                    blank_names(term, &mut target_blanks);
                }
            }
        }
    }
    for name in &target_blanks {
        hold(options.max_memory, &mut bytes, 128 + name.len() * 2)?;
    }
    let quad_blanks = |quad: &[Id; 4]| -> Result<HashSet<String>> {
        let mut scratch = decoding_memory(dataset, control, options, bytes)?;
        let [subject, _, object] = analysis::decode_fact(&view, quad, control, &mut scratch)?;
        let mut names = HashSet::new();
        blank_names(&subject, &mut names);
        blank_names(&object, &mut names);
        Ok(names)
    };
    for quad in quads.iter().chain(&fixed) {
        if target_blanks.is_empty() {
            break;
        }
        control.check()?;
        let names = quad_blanks(quad)?;
        target_blanks.retain(|name| !names.contains(name));
    }
    let mut generated_blanks = HashSet::new();
    if !target_blanks.is_empty()
        && let Some(graph) = view.lookup_iri(super::INFERRED_GRAPH)
    {
        view.for_each_quad(|quad| {
            control.check()?;
            if quad[3] == graph {
                let names = quad_blanks(quad)?;
                generated_blanks.extend(
                    names
                        .into_iter()
                        .filter(|name| target_blanks.contains(name)),
                );
            }
            Ok(())
        })?;
    }
    let monotone = monotone(&program)?;
    let mut search = Search {
        dataset,
        snapshot: view,
        program,
        options,
        control,
        quads,
        fixed,
        target: target.clone(),
        probe,
        variables: generated_blanks,
        checks,
        max_checks: request.max_checks,
        bytes,
        stopped: false,
    };
    let (justifications, complete) = search.enumerate(request.max_justifications, monotone)?;
    Ok(JustifiedTarget {
        class: None,
        holds: !justifications.is_empty(),
        finding: Some(target),
        justifications,
        complete,
    })
}

fn probe_conflict(finding: &Finding, probe: &Term) -> bool {
    finding.severity == Severity::Inconsistency
        && (finding.focus == *probe
            || finding.evidence.iter().any(|(_, value)| match value {
                Evidence::One(term) => term == probe,
                Evidence::Many(terms) => terms.contains(probe),
            }))
}

struct ClassSupportRequest<'a> {
    dataset: &'a Dataset,
    snapshot: &'a Arc<Snapshot>,
    program: &'a AnalysisProgram,
    options: &'a AnalysisOptions,
    control: &'a AnalysisControl,
    class: NamedNode,
    request: &'a JustifyRequest,
}

fn class_support(req: ClassSupportRequest<'_>, checks: &mut usize) -> Result<JustifiedTarget> {
    let ClassSupportRequest {
        dataset,
        snapshot,
        program,
        options,
        control,
        class,
        request,
    } = req;
    let view = analysis::view(snapshot, options)?;
    let pool = dataset.state().pool.clone();
    let (graphs, graphs_bytes) = analysis::input_graphs_controlled(
        &view,
        program,
        options,
        control,
        options.max_memory,
        pool.as_ref().map(|p| p.work_parent()),
    )?;
    let copy = dataset
        .store()
        .copy_view_to_memory_with_parent(
            &view,
            crate::store::StoreOptions {
                max_memory_bytes: options
                    .max_memory
                    .map(|limit| (limit.saturating_sub(graphs_bytes) / 8) as u64),
                result_cache_bytes: 0,
                service_cache_bytes: 0,
                ..Default::default()
            },
            &control.write_options(),
            pool.as_ref().map(|p| p.work_parent()),
            |quad| Ok(graphs.contains(&quad[3])),
        )
        .map_err(|error| control.error(error))?;
    let copied = Dataset::from_store_with(
        copy,
        crate::DatasetOptions {
            pool,
            ..Default::default()
        },
    );
    let graph = NamedNode::new(format!(
        "urn:x-sparkles:class-probe:{}",
        uuid::Uuid::new_v4()
    ))
    .unwrap();
    let mut transaction = copied
        .store()
        .write_with(crate::commit::CommitKind::Update, control.write_options());
    let probe = transaction.new_bnode();
    let predicate = transaction.intern(&oxrdf::vocab::rdf::TYPE.into_owned().into())?;
    let object = transaction.intern(&class.clone().into())?;
    let graph_id = transaction.intern(&graph.clone().into())?;
    let probe_quad = [probe, predicate, object, graph_id];
    transaction.insert(probe_quad)?;
    transaction.commit()?;
    let snapshot = copied.store().snapshot();
    let probe = snapshot.term(probe).unwrap();
    let mut program = program.clone();
    program.inputs = InputsForProbe::inputs(&view, &graphs, graph);
    let mut options = options.clone();
    options.access = None;
    if *checks >= request.max_checks {
        return Ok(JustifiedTarget {
            class: Some(class),
            finding: None,
            holds: false,
            justifications: Vec::new(),
            complete: false,
        });
    }
    *checks += 1;
    let state = analysis::probe(
        analysis::AnalyzeRequest {
            dataset: &copied,
            snapshot: &snapshot,
            program: &program,
            options: &options,
            control,
            retained: 0,
            subset: None,
            checks: &[],
        },
        analysis::Capture::Diagnostics,
    )?;
    let finding = state
        .diagnostics
        .findings
        .iter()
        .find(|finding| probe_conflict(finding, &probe))
        .cloned();
    let complete = state
        .diagnostics
        .checks
        .iter()
        .all(|check| check_complete(&state.diagnostics, check.id));
    drop(state);
    let Some(finding) = finding else {
        return Ok(JustifiedTarget {
            class: Some(class),
            finding: None,
            holds: false,
            justifications: Vec::new(),
            complete,
        });
    };
    let mut result = finding_support(
        FindingSupportRequest {
            dataset: &copied,
            snapshot,
            program,
            options: &options,
            control,
            target: finding,
            fixed: HashSet::from([probe_quad]),
            request,
            probe: Some(probe),
        },
        checks,
    )?;
    result.class = Some(class);
    Ok(result)
}

struct InputsForProbe;
impl InputsForProbe {
    fn inputs(snapshot: &Snapshot, graphs: &[Id], probe: NamedNode) -> sparkles_reasoner::Inputs {
        use sparkles_reasoner::{GraphRef, ImportMode, Inputs};
        let mut selected: Vec<_> = graphs
            .iter()
            .filter_map(|graph| {
                if *graph == Id::DEFAULT_GRAPH {
                    Some(GraphRef::Default)
                } else {
                    match snapshot.term(*graph) {
                        Some(Term::NamedNode(node)) => Some(GraphRef::Named(node.into_string())),
                        _ => None,
                    }
                }
            })
            .collect();
        selected.push(GraphRef::Named(probe.into_string()));
        Inputs {
            data_graphs: selected,
            ontology_graphs: Vec::new(),
            imports: ImportMode::None,
            location_mapping: Default::default(),
        }
    }
}

pub fn justify(dataset: &Dataset, request: &JustifyRequest) -> Result<JustificationReport> {
    let control = AnalysisControl::new(&request.analysis)?;
    let snapshot = super::diff::resolve(dataset, &request.at, &control)?;
    let program = if matches!(request.target, JustifyTarget::Finding(_))
        && request.analysis.program.is_none()
        && dataset.reasoning().record().is_none()
    {
        AnalysisProgram {
            profile: sparkles_reasoner::Profile::Rules(String::new()),
            extras: Default::default(),
            inputs: Default::default(),
        }
    } else {
        analysis::program(dataset, &request.analysis)?
    };
    let mut checks = 0;
    let mut results = Vec::new();
    let mut exhausted = true;
    match &request.target {
        JustifyTarget::Finding(finding) => results.push(finding_support(
            FindingSupportRequest {
                dataset,
                snapshot: snapshot.clone(),
                program,
                options: &request.analysis,
                control: &control,
                target: finding.clone(),
                fixed: HashSet::new(),
                request,
                probe: None,
            },
            &mut checks,
        )?),
        JustifyTarget::Class(class) => results.push(class_support(
            ClassSupportRequest {
                dataset,
                snapshot: &snapshot,
                program: &program,
                options: &request.analysis,
                control: &control,
                class: class.clone(),
                request,
            },
            &mut checks,
        )?),
        JustifyTarget::AllClasses => {
            if request.max_checks == 0 {
                exhausted = false;
            } else {
                checks += 1;
                let state = analysis::analyze(analysis::AnalyzeRequest {
                    dataset,
                    snapshot: &snapshot,
                    program: &program,
                    options: &request.analysis,
                    control: &control,
                    retained: 0,
                    subset: None,
                    checks: &["unsatisfiable-class".into()],
                })?;
                let classes = relevant_classes(
                    &state.closure,
                    &control,
                    request.analysis.max_memory,
                    state.bytes,
                )?;
                drop(state);
                let mut retained = classes.iter().map(|class| 96 + class.as_str().len()).sum();
                for class in classes {
                    if checks >= request.max_checks {
                        exhausted = false;
                        break;
                    }
                    let mut available = request.analysis.clone();
                    available.max_memory = request
                        .analysis
                        .max_memory
                        .map(|limit| {
                            limit
                                .checked_sub(retained)
                                .filter(|left| *left > 0)
                                .ok_or_else(|| {
                                    analysis::budget(
                                        "retained class supports exhaust their memory limit",
                                    )
                                })
                        })
                        .transpose()?;
                    let result = class_support(
                        ClassSupportRequest {
                            dataset,
                            snapshot: &snapshot,
                            program: &program,
                            options: &available,
                            control: &control,
                            class,
                            request,
                        },
                        &mut checks,
                    )?;
                    hold(
                        request.analysis.max_memory,
                        &mut retained,
                        result_bytes(&result),
                    )?;
                    results.push(result);
                }
            }
        }
    }
    let complete = exhausted && results.iter().all(|result| result.complete);
    Ok(JustificationReport {
        commit: snapshot.commit,
        results,
        checks,
        complete,
    })
}

impl JustifyRequest {
    pub fn from_json(value: &Value) -> Result<Self> {
        use sparkles_reasoner::diagnostics::{Basis, CHECKS};
        let targets = [
            value.get("finding"),
            value.get("class"),
            value.get("classes"),
        ]
        .into_iter()
        .filter(Option::is_some)
        .count();
        if targets != 1 {
            return Err(Error::invalid(
                "name exactly one finding, class or classes target",
            ));
        }
        let target = if let Some(class) = value.get("class") {
            JustifyTarget::Class(
                NamedNode::new(
                    class
                        .as_str()
                        .ok_or_else(|| Error::invalid("class must be an IRI string"))?,
                )
                .map_err(|error| Error::invalid(error.to_string()))?,
            )
        } else if let Some(classes) = value.get("classes") {
            if classes != "all" {
                return Err(Error::invalid("classes must be all"));
            }
            JustifyTarget::AllClasses
        } else {
            let finding = &value["finding"];
            let check = CHECKS
                .iter()
                .find(|check| Some(check.id) == finding.get("check").and_then(Value::as_str))
                .ok_or_else(|| Error::invalid("finding.check must name a diagnostics check"))?;
            let focus = super::explain::term_from_json(
                finding
                    .get("focus")
                    .ok_or_else(|| Error::invalid("finding.focus is missing"))?,
                "finding.focus",
            )?;
            let object = finding
                .get("evidence")
                .and_then(Value::as_object)
                .ok_or_else(|| Error::invalid("finding.evidence must be an object"))?;
            const KEYS: &[&str] = &[
                "type",
                "classes",
                "axiom",
                "other",
                "property",
                "values",
                "path",
                "restriction",
                "class",
                "value",
                "individuals",
                "properties",
                "target",
                "range",
                "literal",
            ];
            let mut evidence = Vec::new();
            for (key, value) in object {
                let key = *KEYS
                    .iter()
                    .find(|&&known| known == key)
                    .ok_or_else(|| Error::invalid(format!("unknown finding evidence {key}")))?;
                let evidence_value = match value.as_array() {
                    Some(values) => Evidence::Many(
                        values
                            .iter()
                            .map(|value| super::explain::term_from_json(value, key))
                            .collect::<Result<Vec<_>>>()?,
                    ),
                    None => Evidence::One(super::explain::term_from_json(value, key)?),
                };
                evidence.push((key, evidence_value));
            }
            let rule = finding
                .get("rule")
                .and_then(Value::as_str)
                .and_then(|rule| check.rules.iter().find(|&&known| known == rule).copied())
                .unwrap_or(check.rules[0]);
            JustifyTarget::Finding(Finding {
                check: check.id,
                rule,
                severity: check.severity,
                focus,
                evidence,
                basis: Basis::Asserted,
                message: String::new(),
            })
        };
        let mut request = Self::new(target);
        request.analysis = AnalysisOptions::from_json(value)?;
        request.at = value
            .get("at")
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| Error::invalid("at must be a state selector"))
            })
            .transpose()?
            .unwrap_or("head")
            .to_string();
        request.max_checks = analysis::positive(value, "maxChecks", 500, 100_000)?;
        request.max_justifications = analysis::positive(value, "maxJustifications", 5, 100)?;
        Ok(request)
    }
}

fn blank_names(term: &Term, names: &mut HashSet<String>) {
    match term {
        Term::BlankNode(node) => {
            names.insert(node.as_str().to_string());
        }
        Term::Triple(triple) => {
            blank_names(&triple.subject.clone().into(), names);
            blank_names(&triple.object, names);
        }
        _ => {}
    }
}

fn matches_finding(
    target: &Finding,
    candidate: &Finding,
    variables: &HashSet<String>,
    control: &AnalysisControl,
) -> Result<bool> {
    use std::collections::HashMap;
    if target.check != candidate.check {
        return Ok(false);
    }
    fn term(
        target: &Term,
        candidate: &Term,
        variables: &HashSet<String>,
        mapping: &mut HashMap<String, String>,
    ) -> bool {
        if let Term::BlankNode(node) = target
            && variables.contains(node.as_str())
        {
            let Term::BlankNode(other) = candidate else {
                return false;
            };
            if let Some(previous) = mapping.get(node.as_str()) {
                return previous == other.as_str();
            }
            // Distinct anonymous witnesses remain distinct under the renaming.
            if mapping.values().any(|value| value == other.as_str()) {
                return false;
            }
            mapping.insert(node.as_str().to_string(), other.as_str().to_string());
            return true;
        }
        if let (Term::Triple(target), Term::Triple(candidate)) = (target, candidate) {
            return target.predicate == candidate.predicate
                && term(
                    &target.subject.clone().into(),
                    &candidate.subject.clone().into(),
                    variables,
                    mapping,
                )
                && term(&target.object, &candidate.object, variables, mapping);
        }
        target == candidate
    }
    type Group<'a> = (Vec<&'a Term>, Vec<&'a Term>);
    fn groups_match(
        groups: &[Group<'_>],
        variables: &HashSet<String>,
        mapping: &mut HashMap<String, String>,
        used: &mut [bool],
        group_index: usize,
        term_index: usize,
        control: &AnalysisControl,
    ) -> Result<bool> {
        control.check()?;
        if group_index == groups.len() {
            return Ok(true);
        }
        let (target, candidate) = &groups[group_index];
        if term_index == target.len() {
            let size = groups
                .get(group_index + 1)
                .map_or(0, |(_, terms)| terms.len());
            return groups_match(
                groups,
                variables,
                mapping,
                &mut vec![false; size],
                group_index + 1,
                0,
                control,
            );
        }
        for (position, value) in candidate.iter().enumerate() {
            if used[position] {
                continue;
            }
            let mut next = mapping.clone();
            if term(target[term_index], value, variables, &mut next) {
                used[position] = true;
                if groups_match(
                    groups,
                    variables,
                    &mut next,
                    used,
                    group_index,
                    term_index + 1,
                    control,
                )? {
                    *mapping = next;
                    return Ok(true);
                }
                used[position] = false;
            }
        }
        Ok(false)
    }
    let mut mapping = HashMap::new();
    if !term(&target.focus, &candidate.focus, variables, &mut mapping) {
        return Ok(false);
    }
    let mut groups = Vec::new();
    for (name, evidence) in &target.evidence {
        // The path is a proof presentation, not the identity of an unsatisfiable class.
        if target.check == "unsatisfiable-class" && *name == "path" {
            continue;
        }
        let Some((_, other)) = candidate.evidence.iter().find(|(key, _)| key == name) else {
            return Ok(false);
        };
        let target: Vec<_> = match evidence {
            Evidence::One(term) => vec![term],
            Evidence::Many(terms) => terms.iter().collect(),
        };
        let candidate: Vec<_> = match other {
            Evidence::One(term) => vec![term],
            Evidence::Many(terms) => terms.iter().collect(),
        };
        if target.len() > candidate.len() {
            return Ok(false);
        }
        groups.push((target, candidate));
    }
    let size = groups.first().map_or(0, |(_, terms)| terms.len());
    groups_match(
        &groups,
        variables,
        &mut mapping,
        &mut vec![false; size],
        0,
        0,
        control,
    )
}

#[derive(Clone, Debug)]
pub struct JustifiedDiagnostics {
    pub diagnostics: super::run::Diagnostics,
    pub supports: JustificationReport,
}

impl JustifiedDiagnostics {
    /// Add each finding's first support and completeness to an existing diagnostics
    /// JSON document, preserving its freshness and scope metadata.
    pub fn attach(&self, document: &mut Value) {
        let supports = self.supports.to_json();
        if let Some(findings) = document.get_mut("findings").and_then(Value::as_array_mut) {
            for (index, finding) in findings.iter_mut().enumerate() {
                let support = &supports["results"][index];
                finding["justification"] = support["justifications"][0].clone();
                finding["justificationComplete"] =
                    support["complete"].as_bool().unwrap_or(false).into();
            }
        }
        document["justificationsComplete"] = self.supports.complete.into();
        document["justificationChecks"] = self.supports.checks.into();
    }
}

fn result_bytes(result: &JustifiedTarget) -> usize {
    512 + result.class.as_ref().map_or(0, |node| node.as_str().len())
        + result.finding.as_ref().map_or(0, |finding| {
            256 + finding.message.len() + finding_key(finding).len() * 2
        })
        + result
            .justifications
            .iter()
            .flat_map(|support| &support.facts)
            .map(|fact| 256 + fact.quad.to_string().len() * 2)
            .sum::<usize>()
}

/// Diagnostics and their first justifications use one retained state, program,
/// deadline, cancellation flag and oracle-check allowance.
pub fn diagnose(
    dataset: &Dataset,
    options: &sparkles_reasoner::diagnostics::DiagnoseOptions,
    analysis: &AnalysisOptions,
    max_checks: usize,
) -> Result<JustifiedDiagnostics> {
    let mut analysis = analysis.clone();
    analysis.timeout = match (analysis.timeout, options.timeout) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let control = AnalysisControl::new(&analysis)?;
    let snapshot = analysis::view(&dataset.store().snapshot(), &analysis)?;
    let record = dataset.reasoning().record();
    let state = dataset.state();
    let owned_options;
    let options = if options.grant.is_none()
        && let Some(pool) = &state.pool
    {
        let mut pooled = options.clone();
        pooled.grant = Some(Arc::new(pool.empty_grant()));
        owned_options = pooled;
        &owned_options
    } else {
        options
    };
    let diagnostics = super::run::diagnose_snapshot_with(
        dataset.store(),
        record.as_ref(),
        Some(&state.closure),
        options,
        snapshot.clone(),
        &sparkles_reasoner::diagnostics::DiagnosticControls {
            access: analysis
                .access
                .as_ref()
                .map(|access| access.bound(&snapshot)),
            deadline: control.deadline,
            cancel: Some(control.cancel.clone()),
            max_memory: analysis.max_memory.map(|limit| (limit / 16) as u64),
            memory_parent: options
                .grant
                .as_ref()
                .map(|g| g.memory_parent())
                .or_else(|| state.pool.as_ref().map(|p| p.work_parent())),
        },
    )
    .map_err(|error| control.error(analysis::share_error(error)))?;
    let program = if options.inferences && (analysis.program.is_some() || record.is_some()) {
        analysis::program(dataset, &analysis)?
    } else {
        use sparkles_reasoner::{GraphRef, ImportMode, Inputs};
        let graphs = if options.graphs.is_empty() {
            vec![GraphRef::Default]
        } else {
            options
                .graphs
                .iter()
                .map(|graph| GraphRef::parse(graph).map_err(Error::invalid))
                .collect::<Result<Vec<_>>>()?
        };
        AnalysisProgram {
            profile: sparkles_reasoner::Profile::Rules(String::new()),
            extras: Default::default(),
            inputs: Inputs {
                data_graphs: graphs,
                ontology_graphs: Vec::new(),
                imports: ImportMode::None,
                location_mapping: Default::default(),
            },
        }
    };
    let mut results = Vec::new();
    let mut checks = 0;
    let mut retained = 0;
    for finding in &diagnostics.report.findings {
        if checks >= max_checks || control.check().is_err() {
            if matches!(control.check(), Err(Error::Cancelled)) {
                return Err(Error::Cancelled);
            }
            let result = JustifiedTarget {
                class: None,
                finding: Some(finding.clone()),
                holds: true,
                justifications: Vec::new(),
                complete: false,
            };
            hold(analysis.max_memory, &mut retained, result_bytes(&result))?;
            results.push(result);
            continue;
        }
        let mut available = analysis.clone();
        available.max_memory = analysis
            .max_memory
            .map(|limit| {
                limit
                    .checked_sub(retained)
                    .filter(|left| *left > 0)
                    .ok_or_else(|| {
                        analysis::budget("diagnostic supports exhaust their memory limit")
                    })
            })
            .transpose()?;
        let mut request = JustifyRequest::new(JustifyTarget::Finding(finding.clone()));
        request.max_checks = max_checks;
        request.max_justifications = 1;
        let mut result = finding_support(
            FindingSupportRequest {
                dataset,
                snapshot: snapshot.clone(),
                program: program.clone(),
                options: &available,
                control: &control,
                target: finding.clone(),
                fixed: HashSet::new(),
                request: &request,
                probe: None,
            },
            &mut checks,
        )?;
        // The endpoint asks for one certified support, not exhaustion of all
        // alternatives. Every returned support has already passed minimality checks.
        result.complete |= !result.justifications.is_empty();
        hold(analysis.max_memory, &mut retained, result_bytes(&result))?;
        results.push(result);
    }
    let complete = results.iter().all(|result| result.complete);
    Ok(JustifiedDiagnostics {
        supports: JustificationReport {
            commit: snapshot.commit,
            results,
            checks,
            complete,
        },
        diagnostics,
    })
}

impl JustificationReport {
    /// Reified asserted quads preserve the support's graph without changing Turtle's
    /// single-graph syntax. Finding check/focus identify the diagnostic being justified.
    pub fn to_turtle(&self) -> String {
        let report = oxrdf::BlankNode::default();
        let literal = |value: &str| oxrdf::Literal::new_simple_literal(value).to_string();
        let mut text = format!(
            "\n{report} a <urn:x-sparkles:JustificationReport> ; <urn:x-sparkles:complete> {} .\n",
            self.complete
        );
        for result in &self.results {
            let target = oxrdf::BlankNode::default();
            text.push_str(&format!("{report} <urn:x-sparkles:target> {target} .\n{target} <urn:x-sparkles:holds> {} ; <urn:x-sparkles:complete> {} .\n",result.holds,result.complete));
            if let Some(class) = &result.class {
                text.push_str(&format!("{target} <urn:x-sparkles:class> {class} .\n"));
            }
            if let Some(finding) = &result.finding {
                text.push_str(&format!(
                    "{target} <urn:x-sparkles:check> {} ; <urn:x-sparkles:focus> {} .\n",
                    literal(finding.check),
                    finding.focus
                ));
            }
            for support in &result.justifications {
                let set = oxrdf::BlankNode::default();
                text.push_str(&format!(
                    "{target} <urn:x-sparkles:justification> {set} .\n"
                ));
                for fact in &support.facts {
                    let node = oxrdf::BlankNode::default();
                    text.push_str(&format!("{set} <urn:x-sparkles:fact> {node} .\n{node} <http://www.w3.org/1999/02/22-rdf-syntax-ns#subject> {} ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#predicate> {} ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#object> {} ; <urn:x-sparkles:role> {} ; <urn:x-sparkles:graph> {} .\n",fact.quad.subject,fact.quad.predicate,fact.quad.object,literal(fact.role),match &fact.quad.graph_name {GraphName::DefaultGraph=>"<urn:x-arq:DefaultGraph>".to_string(),graph=>graph.to_string()}));
                }
            }
        }
        text
    }
}

/// The named classes whose superclass cone reaches a contradiction axiom. Use the
/// computed schema so rules that derive subclass links and intersection classes count.
fn relevant_classes(
    facts: &analysis::Facts,
    control: &AnalysisControl,
    limit: Option<usize>,
    mut bytes: usize,
) -> Result<Vec<NamedNode>> {
    use std::collections::HashMap;
    const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
    const OWL: &str = "http://www.w3.org/2002/07/owl#";
    let nothing: Term = NamedNode::new_unchecked("http://www.w3.org/2002/07/owl#Nothing").into();
    let mut reverse: HashMap<&Term, HashSet<&Term>> = HashMap::new();
    let mut seeds = HashSet::from([&nothing]);
    let mut first: HashMap<&Term, Vec<&Term>> = HashMap::new();
    let mut rest: HashMap<&Term, Vec<&Term>> = HashMap::new();
    let mut members: HashMap<&Term, Vec<&Term>> = HashMap::new();
    let mut disjoint = HashSet::new();
    for triple in facts.values() {
        control.check()?;
        if let Term::NamedNode(predicate) = &triple[1] {
            let predicate = predicate.as_str();
            match predicate {
                "http://www.w3.org/2000/01/rdf-schema#subClassOf"
                | "http://www.w3.org/2002/07/owl#equivalentClass" => {
                    if matches!(&triple[0], Term::NamedNode(_) | Term::BlankNode(_))
                        && matches!(&triple[2], Term::NamedNode(_) | Term::BlankNode(_))
                    {
                        let (sub, sup) = (&triple[0], &triple[2]);
                        if reverse.entry(sup).or_default().insert(sub) {
                            hold(limit, &mut bytes, 96)?;
                        }
                        if predicate.ends_with("equivalentClass")
                            && reverse.entry(sub).or_default().insert(sup)
                        {
                            hold(limit, &mut bytes, 96)?;
                        }
                    }
                }
                "http://www.w3.org/2002/07/owl#disjointWith"
                | "http://www.w3.org/2002/07/owl#complementOf" => {
                    for term in [&triple[0], &triple[2]] {
                        if matches!(term, Term::NamedNode(_) | Term::BlankNode(_))
                            && seeds.insert(term)
                        {
                            hold(limit, &mut bytes, 64)?;
                        }
                    }
                }
                _ if predicate.strip_prefix(RDF) == Some("first") => {
                    first.entry(&triple[0]).or_default().push(&triple[2]);
                    hold(limit, &mut bytes, 64)?;
                }
                _ if predicate.strip_prefix(RDF) == Some("rest") => {
                    rest.entry(&triple[0]).or_default().push(&triple[2]);
                    hold(limit, &mut bytes, 64)?;
                }
                _ if predicate.strip_prefix(OWL) == Some("members") => {
                    members.entry(&triple[0]).or_default().push(&triple[2]);
                    hold(limit, &mut bytes, 64)?;
                }
                _ if predicate.strip_prefix(RDF) == Some("type")
                    && matches!(&triple[2],Term::NamedNode(node) if node.as_str().strip_prefix(OWL)==Some("AllDisjointClasses")) =>
                {
                    disjoint.insert(&triple[0]);
                    hold(limit, &mut bytes, 64)?;
                }
                _ => {}
            }
        }
    }
    let mut lists = VecDeque::new();
    for axiom in disjoint {
        if let Some(lists_of) = members.get(axiom) {
            lists.extend(lists_of.iter().copied());
        }
    }
    let mut visited = HashSet::new();
    while let Some(list) = lists.pop_front() {
        control.check()?;
        if !visited.insert(list) {
            continue;
        }
        hold(limit, &mut bytes, 64)?;
        if let Some(values) = first.get(list) {
            for value in values {
                if matches!(value, Term::NamedNode(_) | Term::BlankNode(_)) && seeds.insert(*value)
                {
                    hold(limit, &mut bytes, 64)?;
                }
            }
        }
        if let Some(tails) = rest.get(list) {
            lists.extend(tails.iter().copied());
        }
    }
    let mut queue: VecDeque<_> = seeds.iter().copied().collect();
    while let Some(class) = queue.pop_front() {
        control.check()?;
        if let Some(subclasses) = reverse.get(class) {
            for &subclass in subclasses {
                if seeds.insert(subclass) {
                    hold(limit, &mut bytes, 64)?;
                    queue.push_back(subclass);
                }
            }
        }
    }
    let mut classes = Vec::new();
    for term in seeds {
        if let Term::NamedNode(name) = term {
            hold(limit, &mut bytes, 64 + name.as_str().len())?;
            classes.push(name.clone());
        }
    }
    classes.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok(classes)
}

#[cfg(test)]
mod search_tests {
    use super::*;

    #[test]
    fn nonmonotone_support_requires_complete_smaller_subset_checks() {
        let dataset = Dataset::memory();
        dataset
            .update("INSERT DATA { <urn:x> <urn:p> 1 ; <urn:block> 1 }")
            .unwrap();
        let witness = Dataset::memory();
        witness
            .update("INSERT DATA { <urn:x> a <http://www.w3.org/2002/07/owl#Nothing> }")
            .unwrap();
        let target = witness
            .reasoning()
            .diagnostics(&sparkles_reasoner::diagnostics::DiagnoseOptions {
                checks: vec!["nothing-member".into()],
                ..Default::default()
            })
            .unwrap()
            .report
            .findings
            .remove(0);
        let mut request = JustifyRequest::new(JustifyTarget::Finding(target));
        request.analysis.program = Some(AnalysisProgram {
            profile: sparkles_reasoner::Profile::Rules("[r: (?x <urn:p> 1), noValue(?x, <urn:block>) -> (?x <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <http://www.w3.org/2002/07/owl#Nothing>)]".into()),
            inputs: Default::default(),
            extras: Default::default(),
        });
        for n in [0, 1] {
            request.max_checks = n;
            let r = justify(&dataset, &request).unwrap();
            assert_eq!(r.checks, n);
            assert!(!r.complete && r.results[0].justifications.is_empty());
        }
        request.max_checks = 20;
        request.max_justifications = 1;
        let limited = justify(&dataset, &request).unwrap();
        assert!(!limited.complete);
        assert!(limited.results[0].holds);
        request.max_justifications = 2;
        let r = justify(&dataset, &request).unwrap();
        assert!(r.complete && r.results[0].holds);
        let facts = &r.results[0].justifications[0].facts;
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].quad.predicate.as_str(), "urn:p");
        dataset
            .update("DELETE WHERE { <urn:x> <urn:p> ?v }")
            .unwrap();
        let absent = justify(&dataset, &request).unwrap();
        assert!(absent.complete && !absent.results[0].holds);
    }
}
