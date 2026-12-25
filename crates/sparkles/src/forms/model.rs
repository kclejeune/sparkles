//! The form model, checks and saves (the `shacl` feature).

use super::{FormSettings, ShapesSource};
use crate::Dataset;
use crate::access::preparation::{Buffer, Text, term_heap_bytes};
use crate::access::{GraphAccess, Preparation, PreparedView, Reservation};
use crate::commit::{CommitKind, Receipt};
use crate::error::{Error, Result};
use crate::guard::Precondition;
use crate::history::{At, HistoryOptions};
use crate::id::Id;
use crate::index::Perm;
use crate::preview::{DryRun, Preview};
use crate::sparql::QueryOptions;
use crate::store::Snapshot;
use oxrdf::{GraphName, NamedNode, Quad, Term};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value as J, json};
use sparkles_core::sparql::results::term_json;
use sparkles_shacl::form::{
    FieldGroup, FieldPath, FormField, FormLayout, form_layout_with, pick_lang,
};
use sparkles_shacl::{Shapes, ValidateOptions, ValidationReport};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

// Conservative charge for one B-tree node, including split space.
const BTREE_NODE_BYTES: u64 = 768;

/// The version of the form model's JSON.
pub const FORM_FORMAT: u32 = 1;
/// The most values one field lists; a field with more is read-only.
pub const MAX_FIELD_VALUES: usize = 200;
/// The most predicates the other properties list, and values per predicate.
pub const MAX_OTHER: usize = 100;
/// The most terms one change may remove and add, over all its fields.
pub const MAX_CHANGED_TERMS: usize = 1000;
/// How long the server check of a change may validate (spec U02 §2.8).
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// How many times a save plans its update again when other commits move the values of
/// its fields between graphs while it waits for the writer.
pub const SAVE_ROUNDS: usize = 3;
/// The most additional distinct affected targets admitted beyond directly touched nodes.
pub const MAX_DEPENDENTS: usize = 500;

#[path = "nested.rs"]
mod nested;
pub use nested::{
    MAX_NESTED_ANCHORS, MAX_NESTED_DEPTH, MAX_NESTED_FIELDS, MAX_NESTED_NODES, NestedAnchor,
    NestedFormModel, NestedNode, NestedRead, NestedTemplate,
};

#[path = "paths.rs"]
mod paths;
pub use paths::MAX_PATH_ROWS;
use paths::Placement;

#[path = "edit.rs"]
mod edit;
use edit::{Guard, Plan};
pub use edit::{MAX_LIST_ITEMS, MAX_SUBTREE_QUADS, NodeChange};

#[path = "wire.rs"]
mod wire;
pub use wire::{expect_from_json, field_changes_from_json, nested_from_json, term_from_json};

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
use sparkles_core::INFERRED_GRAPH as INFERRED;
const LABELS: [&str; 5] = [
    "http://www.w3.org/2004/02/skos/core#prefLabel",
    "http://www.w3.org/2000/01/rdf-schema#label",
    "http://schema.org/name",
    "http://xmlns.com/foaf/0.1/name",
    "http://purl.org/dc/terms/title",
];

// ------------------------------------------------------------------- the model ------

/// A request for the form model of a resource.
#[derive(Clone, Debug)]
pub struct FormRequest {
    /// the resource, an IRI
    pub focus: String,
    /// the state to read (`None`: the head); a form at a past state is read-only
    pub at: Option<At>,
    /// the language labels are picked in (then English, then untagged)
    pub lang: Option<String>,
    pub settings: FormSettings,
    /// whether the caller may write the branch (fields are read-only otherwise)
    pub writable: bool,
    /// a new instance of this class instead of `focus` (Phase 2): the form of the node
    /// shapes that would target it, with no values
    pub class: Option<String>,
    /// the view writes go through, which decides the fields and values that are
    /// writable: `None` takes the view of `opts.graphs` that reads go through, and
    /// `Some(None)` is a view that writes every graph
    pub write_graphs: Option<Option<Arc<GraphAccess>>>,
}

impl FormRequest {
    pub fn new(focus: impl Into<String>, settings: FormSettings) -> FormRequest {
        FormRequest {
            focus: focus.into(),
            at: None,
            lang: None,
            settings,
            writable: true,
            class: None,
            write_graphs: None,
        }
    }
}

/// The shapes a form was built from.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormShapes {
    pub source: ShapesSource,
    /// the node shapes that target the resource
    pub node_shapes: Vec<String>,
    /// the shapes source has no shapes (no SHACL guard, say), with the reason
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    /// DASH editors and viewers the form does not know, which fall back to the table
    pub unknown_hints: Vec<String>,
}

/// A group of fields.
#[derive(Clone, Debug, Serialize)]
pub struct FormGroup {
    /// the `sh:PropertyGroup`, or the node shape the fields were reached through
    pub iri: Option<String>,
    pub label: String,
    pub order: Option<f64>,
}

/// A value of a field.
#[derive(Clone, Debug, Serialize)]
pub struct FormValue {
    #[serde(serialize_with = "ser_term")]
    pub term: Term,
    /// the graph that holds it (`None`: the default graph)
    pub graph: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// the caller cannot write the graph that holds it, or `reason` says why no change
    /// can name it
    #[serde(skip_serializing_if = "std::ops::Not::not", rename = "readOnly")]
    pub read_only: bool,
    /// `complex-path`: the field's path reaches the value over more than one triple, or
    /// the triple that reaches it also leads to another value
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// the members of an `rdf:List` value of a list field, in order (`None`: not a list
    /// field, or the value is not a well-formed list)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<FormValue>>,
}

fn ser_term<S: serde::Serializer>(t: &Term, s: S) -> std::result::Result<S::Ok, S::Error> {
    term_json(t).serialize(s)
}

/// One field of a form.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    /// the path in SPARQL syntax, stable across models of the same shapes
    pub id: String,
    /// the predicate IRI, or the SPARQL path text of an inverse or complex path
    pub path: String,
    /// an inverse path: the values are subjects
    pub inverse: bool,
    pub editable: bool,
    /// why the field is read-only: `readOnly`, `protected`, `graph`, `complex-path`,
    /// `too-many`, `list` (not exactly one well-formed `rdf:List`) or `state`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub group: Option<String>,
    pub order: Option<f64>,
    pub widget: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    /// the constraints the browser checks, and `server`: the components only the
    /// server checks
    pub constraints: J,
    /// the property shapes the field applies
    pub sources: Vec<String>,
    pub values: Vec<FormValue>,
    /// the field holds more values than [`MAX_FIELD_VALUES`], or its path reads more than
    /// [`MAX_PATH_ROWS`] index rows and lists none
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Whether a change may add more values than it removes. A complex path that ends at
    /// several nodes has no single place for a new value, so each added value takes the
    /// place of the removed value at the same position.
    #[serde(skip_serializing_if = "Clone::clone")]
    pub addable: bool,
}

/// The values of a predicate no property shape covers.
#[derive(Clone, Debug, Serialize)]
pub struct OtherProperty {
    pub predicate: String,
    pub values: Vec<FormValue>,
}

/// The form of a resource (spec U02 §3.1).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormModel {
    pub form_format: u32,
    pub focus: Option<String>,
    pub types: Vec<String>,
    pub commit: u64,
    pub branch: String,
    /// the caller may save changes through this form
    pub editable: bool,
    pub shapes: FormShapes,
    pub groups: Vec<FormGroup>,
    pub fields: Vec<Field>,
    /// Node-level alternatives, with field ids referring to this model.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<J>,
    pub other: Vec<OtherProperty>,
    /// where new values go (`None`: the default graph)
    pub graph: Option<String>,
    /// a node shape is `sh:closed true`: other properties are problems
    pub closed: bool,
}

// ------------------------------------------------------------------ changes ------

/// A change to one field.
///
/// A value to `remove` may be a stored blank node of a field that declares `sh:node`:
/// the change then also deletes the child's visible quads when nothing else refers to it.
/// A blank node in `add` names a new child that [`FormChange::nested`] describes.
#[derive(Clone, Debug, Default)]
pub struct FieldChange {
    /// the field's id
    pub field: String,
    pub remove: Vec<Term>,
    /// the new values. In a field that is not [`addable`](Field::addable), each takes the
    /// place of the value of `remove` at the same position.
    pub add: Vec<Term>,
    /// a list field (SHACL 1.2 list constraints): the members its `rdf:List` value takes,
    /// replacing the stored list; `remove` and `add` stay empty
    pub list: Option<Vec<Term>>,
}

/// The changes a form makes to a resource.
#[derive(Clone, Debug, Default)]
pub struct FormChange {
    /// the resource; with `class`, the IRI the new instance takes, which must not be the
    /// subject of any triple yet
    pub focus: String,
    /// a new instance of this class: the change also adds `focus rdf:type class`
    pub class: Option<String>,
    pub changes: Vec<FieldChange>,
    /// the values the form loaded, by field id: one entry for every changed field, and
    /// for a list field the members of its list in order
    pub expect: BTreeMap<String, Vec<Term>>,
    pub message: Option<String>,
    pub settings: FormSettings,
    /// changes to nested blank-node children, which commit atomically with `changes`
    pub nested: Vec<NodeChange>,
}

/// What a check found (spec U02 §3.2).
#[derive(Debug)]
pub struct FormCheck {
    /// the dry run of the update
    pub preview: Preview,
    /// the changed fields another commit changed since the form loaded them, which a
    /// save would answer with `Conflict`
    pub conflicts: Vec<FieldConflict>,
    /// the update the change makes
    pub update: String,
    /// the validation of the nodes the change touches against the form's shapes:
    /// `None` when it was not run (`withheld`) or timed out
    pub results: Option<Vec<J>>,
    pub conforms: Option<bool>,
    /// the validation took longer than [`CHECK_TIMEOUT`]
    pub timed_out: bool,
    /// the caller's view hides part of the data, so no validation ran
    pub withheld: bool,
}

/// A field whose stored values changed since the form loaded them.
#[derive(Clone, Debug, Serialize)]
pub struct FieldConflict {
    pub id: String,
    /// the nested node the field belongs to (`None`: the root)
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "ser_opt_term"
    )]
    pub node: Option<Term>,
    /// the stored values now, or for a list field the members of its list
    #[serde(serialize_with = "ser_terms")]
    pub now: Vec<Term>,
}

fn ser_opt_term<S: serde::Serializer>(
    t: &Option<Term>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    match t {
        Some(t) => term_json(t).serialize(s),
        None => s.serialize_none(),
    }
}

fn ser_terms<S: serde::Serializer>(t: &[Term], s: S) -> std::result::Result<S::Ok, S::Error> {
    J::Array(t.iter().map(term_json).collect()).serialize(s)
}

/// What a save did.
#[derive(Debug)]
pub enum FormSaved {
    Saved(Box<Receipt>),
    /// the stored values of these fields are not those the form loaded
    Conflict(Vec<FieldConflict>),
}

/// The editing forms of a dataset (from [`Dataset::forms`]).
///
/// ```
/// use sparkles::Dataset;
/// use sparkles::forms::{FieldChange, FormChange, FormRequest, FormSettings, ShapesSource};
///
/// let ds = Dataset::memory();
/// ds.update(r#"PREFIX ex: <http://ex/> PREFIX sh: <http://www.w3.org/ns/shacl#>
///     INSERT DATA {
///       GRAPH <urn:shapes> { ex:S a sh:NodeShape ; sh:targetClass ex:P ;
///         sh:property [ sh:path ex:name ; sh:name "Name" ; sh:maxCount 1 ] }
///       ex:a a ex:P ; ex:name "A" }"#)?;
/// let settings = FormSettings {
///     shapes: ShapesSource::Graphs,
///     graphs: vec!["urn:shapes".into()],
///     ..Default::default()
/// };
/// let req = FormRequest::new("http://ex/a", settings.clone());
/// let model = ds.forms().model(&req, &Default::default())?;
/// assert_eq!(model.fields[0].label, "Name");
/// let name = oxrdf::Literal::new_simple_literal("A");
/// let change = FormChange {
///     focus: "http://ex/a".into(),
///     class: None,
///     changes: vec![FieldChange {
///         field: model.fields[0].id.clone(),
///         remove: vec![name.clone().into()],
///         add: vec![oxrdf::Literal::new_simple_literal("Ann").into()],
///         list: None,
///     }],
///     expect: [(model.fields[0].id.clone(), vec![name.into()])].into(),
///     message: Some("rename".into()),
///     settings,
///     nested: vec![],
/// };
/// let saved = ds.forms().save(&change, &Default::default())?;
/// assert!(matches!(saved, sparkles::forms::FormSaved::Saved(_)));
/// # Ok::<_, sparkles::Error>(())
/// ```
#[derive(Clone)]
pub struct Forms {
    pub(crate) ds: Dataset,
    graph: Option<String>,
}

impl Dataset {
    /// Editing forms generated from SHACL shapes.
    pub fn forms(&self) -> Forms {
        Forms {
            ds: self.clone(),
            graph: None,
        }
    }
}

impl Forms {
    /// Limit data reads and edits, including nested values and list cells, to
    /// the stored default graph (`default`) or one named graph. Shape sources
    /// and the dataset's write guard keep their own graph selections.
    pub fn in_graph(mut self, graph: &str) -> Result<Self> {
        if graph != "default" {
            NamedNode::new(graph).map_err(|_| Error::invalid("graph must be default or an IRI"))?;
            if matches!(
                graph,
                INFERRED | "urn:x-arq:DefaultGraph" | "urn:x-arq:UnionGraph"
            ) {
                return Err(Error::invalid("a form needs one stored data graph"));
            }
        }
        self.graph = Some(graph.to_owned());
        Ok(self)
    }

    /// The form model of a resource at `req.at` (the head when `None`), read under the
    /// view, deadline and cancellation of `opts`.
    pub fn model(&self, req: &FormRequest, opts: &QueryOptions) -> Result<FormModel> {
        let built = self.prepare_model(req, opts, None)?;
        let model = built.model(
            req.writable && req.at.is_none(),
            &self.ds.store().branch_name(),
        )?;
        built.limits.check()?;
        Ok(model)
    }

    fn prepare_model(
        &self,
        req: &FormRequest,
        opts: &QueryOptions,
        preparation: Option<nested::Preparation>,
    ) -> Result<Built> {
        let store = self.ds.store();
        let mut limits = Limits::of(opts)?;
        limits.controls.preparation = preparation;
        let snap = match &req.at {
            Some(at) if limits.controlled() => {
                // Keep the unmasked selection through permission binding. Edits
                // also need the original snapshot to check incoming references.
                let policy = Arc::new(GraphAccess::all());
                let selected = store.prepare_read_at(at, policy, &limits.read)?;
                let snap = selected.snapshot_arc();
                limits.controls.history = Some(selected);
                snap
            }
            None => store.snapshot(),
            Some(at) => {
                let o = HistoryOptions {
                    cancel: opts.cancel.clone(),
                    deadline: limits.deadline,
                };
                store.snapshot_at(at, &o)?.0
            }
        };
        let mut built = self.build_prepared(
            &snap,
            &req.focus,
            &req.settings,
            opts,
            (
                req.class.as_deref(),
                match &req.write_graphs {
                    Some(w) => w.as_ref(),
                    None => opts.graphs.as_ref(),
                },
            ),
            limits,
        )?;
        if let Some(lang) = &req.lang {
            built.limits.lexical(lang)?;
        }
        built.lang = req.lang.clone();
        Ok(built)
    }

    /// Preview a change as a dry run, and validate the nodes it touches at the state it
    /// would make against the form's shapes. The writer lock is held while it runs.
    /// `opts.write` carries the author, the view and the deadline of the write; with a
    /// view that hides part of the data, no validation runs (`withheld`), as the
    /// validation routes refuse such callers.
    pub fn check(&self, change: &FormChange, opts: &QueryOptions) -> Result<FormCheck> {
        let mut controlled = opts.clone();
        controlled.deadline = deadline(opts);
        let opts = &controlled;
        let store = self.ds.store();
        let head = store.snapshot();
        if let Some(check) = &opts.write.precondition {
            check.check(&head)?;
        }
        let limits = Limits::of(opts)?;
        let mut built = self.build_for(&head, change, opts, &limits)?;
        let dry = DryRun {
            changes: 1000,
            all_changes: false,
            max_changes: 0,
            retain_states: false,
            state_max_memory: None,
        };
        let mut wopts = opts.write.clone();
        wopts.message = change.message.clone().map(Arc::from);
        // Ordinary dry runs report a failed precondition in the preview.
        // A form check must refuse before returning a different model's fields.
        wopts.deadline = wopts.deadline.into_iter().chain(opts.deadline).min();
        // a dry run from the start: however the check ends, the terms it added go again
        wopts.dry_run = Some(dry.clone());
        let mut txn = store.pattern_writer(CommitKind::Update, wopts)?;
        if let Some(check) = &opts.write.precondition {
            check.check(txn.base())?;
        }
        // the change is planned on the state the transaction starts from
        if txn.base().commit != built.commit {
            let base = txn.base().clone();
            built = self.build_for(&base, change, opts, &limits)?;
        }
        let withheld = opts.graphs.as_ref().is_some_and(|a| !a.reads_everything());
        let mut plan = built.plan(change, !withheld && !built.shapes.is_empty())?;
        let guard = Guard::of(&built, &mut plan, change)?;
        let mut conflicts = guard
            .differ(txn.base(), opts.graphs.as_ref(), &built.limits)?
            .0;
        for lost in plan.lost.drain(..) {
            conflicts.push(lost)?;
        }
        let fresh = edit::apply(&mut txn, &plan, &built.limits)?;
        let (mut results, mut conforms, mut timed_out) = (None, None, false);
        if !withheld && !built.shapes.is_empty() {
            let post = Arc::new(txn.view());
            let mut v = built.vopts.clone();
            v.timeout = None;
            v.cancellation = match (opts.cancellation.clone(), opts.cancel.clone()) {
                (Some(existing), Some(flag)) => {
                    Some(existing.combine(&crate::task::Cancellation::from_flags([flag])))
                }
                (Some(existing), None) => Some(existing),
                (None, Some(flag)) => Some(crate::task::Cancellation::from_flags([flag])),
                (None, None) => None,
            };
            v.deadline = opts
                .deadline
                .into_iter()
                .chain([Instant::now() + CHECK_TIMEOUT])
                .min();
            v.parallel = false;
            let discovery = sparkles_shacl::incremental::AffectedLimits {
                additional_focus: MAX_DEPENDENTS,
                work: opts
                    .max_memory_bytes
                    .map_or(100_000, |bytes| (bytes / 128).min(100_000)),
            };
            let quads: Vec<Quad> = plan
                .quads
                .iter()
                .map(|q| edit::stored_quad(q, &fresh))
                .collect();
            let touched: Vec<Term> = plan
                .touched
                .iter()
                .map(|t| edit::stored(t, &fresh))
                .collect();
            match sparkles_shacl::incremental::validate_affected(
                txn.base(),
                &post,
                &built.shapes,
                &quads,
                &touched,
                &v,
                discovery,
            ) {
                Ok(report) => {
                    conforms = Some(report.conforms);
                    results = Some(built.map_results(&report, &plan, &fresh));
                }
                Err(e) if format!("{e:#}").contains("timed out") => timed_out = true,
                Err(e) => return Err(crate::handles::from_anyhow(e)),
            }
        }
        let preview = txn.preview(dry)?;
        Ok(FormCheck {
            preview,
            conflicts: conflicts.into_parts().0,
            update: plan.update(),
            results,
            conforms,
            timed_out,
            withheld,
        })
    }

    /// Commit a change as one update with its message, when the stored values of every
    /// changed field are still those `change.expect` names; otherwise answer the fields
    /// that differ and write nothing. The comparison runs under the writer lock, so no
    /// commit comes between it and the write. The update is planned on a state whose
    /// changed fields hold their values in the same graphs as the head the write starts
    /// from: when another commit moved one between graphs, the save plans again on the
    /// new head, up to [`SAVE_ROUNDS`] times. The write guard runs as for any write.
    pub fn save(&self, change: &FormChange, opts: &QueryOptions) -> Result<FormSaved> {
        let store = self.ds.store();
        let limits = Limits::of(opts)?;
        let mut head = store.snapshot();
        for _ in 0..SAVE_ROUNDS {
            if let Some(check) = &opts.write.precondition {
                check.check(&head)?;
            }
            let built = self.build_for(&head, change, opts, &limits)?;
            let mut plan = built.plan(change, false)?;
            // a nested node the form edits no longer hangs from its parent
            if !plan.lost.is_empty() {
                return Ok(FormSaved::Conflict(plan.lost));
            }
            let guard = Arc::new(Guard::of(&built, &mut plan, change)?);
            let access = opts.graphs.clone();
            let lim = built.limits.controls.clone();
            let differ =
                Arc::new(move |snap: &Arc<Snapshot>| guard.differ(snap, access.as_ref(), &lim));
            // a conflict already at the head: no need to wait for the writer
            let (early, _) = differ(&head)?;
            if !early.is_empty() {
                return Ok(FormSaved::Conflict(early.into_parts().0));
            }
            let found = Arc::new(Mutex::new(None));
            let moved: Arc<Mutex<bool>> = Default::default();
            let (sink, moved_sink) = (found.clone(), moved.clone());
            let check = differ.clone();
            let mut wopts = opts.write.clone();
            wopts.message = change.message.clone().map(Arc::from);
            wopts.dry_run = None;
            let prior = wopts.precondition.take();
            wopts.precondition = Some(Precondition::new(move |head: &Snapshot| {
                if let Some(prior) = &prior {
                    prior.check(head)?;
                }
                let (c, stale) = check(&Arc::new(head.clone()))?;
                if !c.is_empty() {
                    *sink.lock() = Some(c);
                } else if stale {
                    *moved_sink.lock() = true;
                } else {
                    return Ok(());
                }
                Err(Error::PreconditionFailed(
                    "the stored values of a field changed since the form loaded them".into(),
                ))
            }));
            let mut txn = match store.pattern_writer(CommitKind::Update, wopts) {
                Ok(t) => t,
                Err(Error::PreconditionFailed(m)) => {
                    if let Some(c) = found.lock().take() {
                        return Ok(FormSaved::Conflict(c.into_parts().0));
                    }
                    if *moved.lock() {
                        head = store.snapshot();
                        continue;
                    }
                    return Err(Error::PreconditionFailed(m));
                }
                Err(e) => return Err(e),
            };
            edit::apply(&mut txn, &plan, &limits)?;
            return Ok(FormSaved::Saved(Box::new(txn.commit()?)));
        }
        Err(Error::PreconditionFailed(format!(
            "other commits kept moving the values of the form between graphs: tried {SAVE_ROUNDS} times"
        )))
    }

    /// The fields of a change's resource at `snap`, writable through the view of `opts`.
    fn build_for(
        &self,
        snap: &Arc<Snapshot>,
        change: &FormChange,
        opts: &QueryOptions,
        request: &Limits,
    ) -> Result<Built> {
        // the nested nodes a change edits come from the same bounded pool discovery as
        // the nested read model
        let mut limits = request.for_state()?;
        limits.controls.preparation =
            (!change.nested.is_empty()).then(|| nested::Preparation::of(opts));
        self.build_prepared(
            snap,
            &change.focus,
            &change.settings,
            opts,
            (change.class.as_deref(), opts.graphs.as_ref()),
            limits,
        )
    }

    /// The fields of a resource at `snap`.
    #[cfg(test)]
    fn build(
        &self,
        snap: &Arc<Snapshot>,
        focus: &str,
        settings: &FormSettings,
        opts: &QueryOptions,
        class: Option<&str>,
        write: Option<&Arc<GraphAccess>>,
    ) -> Result<Built> {
        self.build_prepared(
            snap,
            focus,
            settings,
            opts,
            (class, write),
            Limits::of(opts)?,
        )
    }

    fn build_prepared(
        &self,
        snap: &Arc<Snapshot>,
        focus: &str,
        settings: &FormSettings,
        opts: &QueryOptions,
        scope: (Option<&str>, Option<&Arc<GraphAccess>>),
        mut limits: Limits,
    ) -> Result<Built> {
        let (class, write) = scope;
        // Flat reads and writes can expand the same shapes as nested reads.
        // Keep the preparation through rendering whenever choices are present.
        let flat = limits.preparation.is_none();
        limits
            .controls
            .preparation
            .get_or_insert_with(|| nested::Preparation::of(opts));
        limits.check()?;
        limits.lexical(focus)?;
        if let Some(class) = class {
            limits.lexical(class)?;
        }
        let focus = NamedNode::new(focus)
            .map_err(|e| Error::invalid(format!("focus: invalid IRI '{focus}': {e}")))?;
        let focus = Term::NamedNode(focus);
        let new_class = class
            .map(|c| {
                NamedNode::new(c.trim_start_matches('<').trim_end_matches('>'))
                    .map_err(|e| Error::invalid(format!("class: invalid IRI '{c}': {e}")))
            })
            .transpose()?;
        let bind = |a: &Arc<GraphAccess>| limits.bind(a, snap);
        let access = opts.graphs.as_ref().map(bind).transpose()?;
        let write_access = match (opts.graphs.as_ref(), write) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => access.clone(),
            _ => write.map(bind).transpose()?,
        };
        let mut read = Reader::new(snap, access.as_deref(), &limits)?;
        read.select(self.graph.as_deref())?;
        if let Some(g) = self.graph.as_deref() {
            let name = (g != "default").then(|| Term::NamedNode(NamedNode::new_unchecked(g)));
            if !read.readable(name.as_ref()) {
                return Err(Error::NotFound("no such form graph".into()));
            }
        }
        let types: Vec<String> = if let Some(c) = &new_class {
            vec![c.as_str().to_string()]
        } else {
            read.values(
                &focus,
                &FieldPath::Predicate(NamedNode::new_unchecked(RDF_TYPE)),
            )?
            .into_iter()
            .filter_map(|v| match v.term {
                Term::NamedNode(n) => Some(n.into_string()),
                _ => None,
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
        };
        // shapes graphs are read under the view, without the triples it hides
        let (shapes, mut vopts, missing) = self.shapes(&read, settings, &types, &access, opts)?;
        if let Some(g) = self.graph.as_deref() {
            if vopts.exclude_graphs.iter().any(|excluded| excluded == g) {
                return Err(Error::invalid(
                    "a shapes graph cannot be the form data graph",
                ));
            }
            vopts.data_graph = Some(
                if g == "default" {
                    "urn:x-arq:DefaultGraph"
                } else {
                    g
                }
                .into(),
            );
            vopts.extra_graphs.clear();
        }
        vopts.cancellation = match (opts.cancellation.clone(), opts.cancel.clone()) {
            (Some(existing), Some(flag)) => {
                Some(existing.combine(&crate::task::Cancellation::from_flags([flag])))
            }
            (Some(existing), None) => Some(existing),
            (None, Some(flag)) => Some(crate::task::Cancellation::from_flags([flag])),
            (None, None) => None,
        };
        vopts.deadline = limits.deadline;
        // a caller limited to some graphs: the targets and the queries of the shapes are
        // decided without the others, and the excluded names also leave the changes of
        // those graphs out of a check
        vopts.graphs.clone_from(&access);
        if let Some(a) = access.as_deref()
            && !a.reads_all()
        {
            if !a.read.default_graph() {
                vopts
                    .exclude_graphs
                    .push(crate::sparql::ctx::DEFAULT_GRAPH_IRI.into());
            }
            limits.read.scan_graph_ids(snap, |g| {
                limits.read.with_iri(snap, g, |iri| {
                    if let Some(iri) = iri
                        && !limits.read.allows_named_graph_iri(&a.read, iri)?
                    {
                        let mut held = limits.held.borrow_mut();
                        held.grow_by(128)?;
                        vopts
                            .exclude_graphs
                            .push(limits.read.copy_string(iri, &mut held)?);
                    }
                    Ok(())
                })
            })?;
        }
        // the allowance of the check's later discovery
        let max_work = opts
            .max_memory_bytes
            .map_or(100_000, |bytes| (bytes / 128).min(100_000));
        let node_shapes = if shapes.is_empty() {
            Vec::new()
        } else if let Some(c) = &new_class {
            sparkles_shacl::incremental::shapes_for_class_bounded(
                read.snap(),
                &shapes,
                &Term::NamedNode(c.clone()),
                &vopts,
                max_work,
            )
            .map_err(crate::handles::from_anyhow)?
        } else {
            // A target expression or filter may read the data, so applicability has the
            // same allowance.
            sparkles_shacl::incremental::shapes_for_node_bounded(
                read.snap(),
                &shapes,
                &focus,
                &vopts,
                max_work,
            )
            .map_err(crate::handles::from_anyhow)?
        };
        let layout = form_layout_with(&shapes, &node_shapes, &mut || {
            limits.unit().map_err(anyhow::Error::new)
        })
        .map_err(crate::handles::from_anyhow)?;
        let policy = self.graph.as_ref().unwrap_or(&settings.target_graph);
        let target = target_graph(&read, &focus, policy)?;
        limits.lexical(policy)?;
        let target_policy = policy.clone();
        let mut prefixes = crate::io::standard_prefixes();
        let admit = |name: &str, iri: &str| {
            limits.unit()?;
            limits.lexical(name)?;
            limits.lexical(iri)
        };
        for (name, iri) in &prefixes {
            admit(name, iri)?;
        }
        prefixes.extend(self.ds.store().prefixes_with(&limits.read, admit)?);
        if flat && layout.choices.is_empty() {
            limits.controls.preparation = None;
        }
        let (read_snap, masked) = (read.snap().clone(), read.masked);
        limits.view = read.limits.view.take();
        drop(read);
        limits.check()?;
        Ok(Built {
            scope: self.graph.clone(),
            raw: snap.clone(),
            focus,
            new_class,
            types,
            commit: snap.commit,
            source: settings.shapes,
            shapes,
            vopts,
            missing,
            node_shapes,
            layout,
            target,
            target_policy,
            access,
            write_access,
            limits,
            snap: read_snap,
            masked,
            lang: None,
            prefixes: Arc::new(prefixes),
        })
    }

    /// The shapes of `settings` over `snap`, their data graph, and why there are none.
    fn shapes(
        &self,
        read: &Reader<'_>,
        settings: &FormSettings,
        types: &[String],
        access: &Option<Arc<GraphAccess>>,
        opts: &QueryOptions,
    ) -> Result<(Arc<Shapes>, ValidateOptions, Option<String>)> {
        let snap = read.snap();
        let limits = &read.limits;
        let parse = |graph: &oxrdf::Graph, stored: Option<&str>| {
            Shapes::from_form_source(graph, stored, limits.deadline, &|bytes| {
                for _ in 0..bytes.div_ceil(128).max(1) {
                    limits.unit()?;
                }
                Ok(())
            })
            .map_err(crate::handles::from_anyhow)
        };
        let mut vopts = ValidateOptions::default();
        let empty = || Arc::new(Shapes::default());
        match settings.shapes {
            ShapesSource::Guard => match self.ds.write_guard() {
                Some(guard) => {
                    let Some(g) = guard.shacl() else {
                        return Ok((
                            empty(),
                            vopts,
                            Some(
                                "the write-time guard validates ShEx, and forms read SHACL".into(),
                            ),
                        ));
                    };
                    let Some(o) = g.data_graph_options(snap) else {
                        return Ok((g.shapes(), vopts, None));
                    };
                    Ok((g.shapes(), o, None))
                }
                None => Ok((
                    empty(),
                    vopts,
                    Some("the dataset has no write-time SHACL validation".into()),
                )),
            },
            ShapesSource::Graphs => {
                // a shapes graph the caller cannot read answers as one that does not exist
                if let Some(a) = access.as_deref()
                    && let Some(g) = settings.graphs.iter().find(|g| {
                        !a.readable(Some(&Term::NamedNode(NamedNode::new_unchecked(g.as_str()))))
                    })
                {
                    return Err(Error::NotFound(format!("no such shapes graph: <{g}>")));
                }
                let shapes = {
                    // Scan the masked source independently of the form's data graph.
                    let mut graph = oxrdf::Graph::new();
                    for iri in &settings.graphs {
                        limits.unit()?;
                        limits.lexical(iri)?;
                        let id = if iri == crate::sparql::ctx::DEFAULT_GRAPH_IRI {
                            Id::DEFAULT_GRAPH
                        } else if let Some(id) = read.lookup_iri(iri)? {
                            id
                        } else {
                            continue;
                        };
                        limits.read.scan(snap, Perm::Gspo, &[id.0], |q| {
                            limits.unit()?;
                            let quad = edit::quad_of(read, q)?
                                .ok_or_else(|| Error::invalid("cannot decode form source quad"))?;
                            graph.insert(&oxrdf::Triple::new(
                                quad.subject,
                                quad.predicate,
                                quad.object,
                            ));
                            Ok(true)
                        })?;
                    }
                    parse(&graph, settings.graphs.first().map(String::as_str))?
                };
                vopts.exclude_graphs = settings.graphs.clone();
                vopts.exclude_graphs.push(INFERRED.into());
                Ok((Arc::new(shapes), vopts, None))
            }
            ShapesSource::Skos => {
                vopts.exclude_graphs.push(INFERRED.into());
                Ok((crate::skos::shapes(), vopts, None))
            }
            ShapesSource::Drafted => {
                if types.is_empty() {
                    return Ok((empty(), vopts, Some("the resource has no type".into())));
                }
                let mut d = crate::schema::draft::DraftOptions {
                    classes: types.to_vec(),
                    dataset: self.ds.name().unwrap_or("dataset").to_string(),
                    ..Default::default()
                };
                if let Some(g) = &self.graph {
                    d.schema.graph =
                        crate::schema::GraphSelection::parse(g).map_err(Error::invalid)?;
                }
                d.schema.deadline = deadline(opts);
                d.schema.graphs = access.clone();
                // A scoped form always uses the stored default graph. The
                // snapshot clone shares its indexes with the original view.
                let mut data = snap.clone();
                if self.graph.as_deref() == Some("default") && snap.union_default_graph {
                    Arc::make_mut(&mut data).union_default_graph = false;
                }
                let draft = crate::schema::draft::draft_shapes(&data, &d).map_err(schema_error)?;
                let shapes = {
                    limits.lexical(&draft.shacl)?;
                    let graph =
                        Shapes::read_graph(&draft.shacl, crate::io::RdfFormat::Turtle, None)
                            .map_err(crate::handles::from_anyhow)?;
                    parse(&graph, None)?
                };
                vopts.exclude_graphs.push(INFERRED.into());
                Ok((Arc::new(shapes), vopts, None))
            }
        }
    }
}

fn schema_error(e: impl std::fmt::Display) -> Error {
    Error::invalid(format!("drafting shapes: {e}"))
}

fn deadline(opts: &QueryOptions) -> Option<Instant> {
    match (opts.deadline, opts.timeout) {
        (Some(d), _) => Some(d),
        (None, Some(t)) => Some(Instant::now() + t),
        _ => None,
    }
}

/// The graph new values go into: `None` is the default graph.
fn target_graph(read: &Reader<'_>, focus: &Term, policy: &str) -> Result<Option<String>> {
    Ok(match policy {
        "default" => None,
        "type" => {
            let typed = read.values(
                focus,
                &FieldPath::Predicate(NamedNode::new_unchecked(RDF_TYPE)),
            )?;
            // the default graph when it holds a type, else the first graph by name
            if typed.iter().any(|v| v.graph.is_none()) {
                None
            } else {
                typed.into_iter().filter_map(|v| v.graph).min()
            }
        }
        iri => {
            read.limits.lexical(iri)?;
            Some(iri.to_string())
        }
    })
}

/// The fields of a resource and what they were built from.
struct Built {
    scope: Option<String>,
    focus: Term,
    /// a new instance of this class: `focus` is the IRI minted for it
    new_class: Option<NamedNode>,
    types: Vec<String>,
    commit: u64,
    source: ShapesSource,
    shapes: Arc<Shapes>,
    vopts: ValidateOptions,
    missing: Option<String>,
    node_shapes: Vec<usize>,
    layout: FormLayout,
    target: Option<String>,
    target_policy: String,
    access: Option<Arc<GraphAccess>>,
    /// the view writes go through, which decides what is writable
    write_access: Option<Arc<GraphAccess>>,
    /// the state read, masked by the view
    snap: Arc<Snapshot>,
    /// the same state without the view's mask, for the references of removed children
    raw: Arc<Snapshot>,
    masked: bool,
    lang: Option<String>,
    prefixes: Arc<BTreeMap<String, String>>,
    // Drop the raw and masked aliases before releasing their admission.
    limits: Limits,
}

/// Known DASH editors and viewers (spec U02 §2.3).
const KNOWN_HINTS: &[&str] = &[
    "TextFieldEditor",
    "TextAreaEditor",
    "TextFieldWithLangEditor",
    "DatePickerEditor",
    "DateTimePickerEditor",
    "BooleanSelectEditor",
    "EnumSelectEditor",
    "InstancesSelectEditor",
    "AutoCompleteEditor",
    "URIEditor",
    "DetailsEditor",
    "LabelViewer",
    "LiteralViewer",
    "URIViewer",
    "DetailsViewer",
];

fn known_hint(n: &NamedNode) -> bool {
    n.as_str()
        .strip_prefix(sparkles_shacl::vocab::DASH_NS)
        .is_some_and(|l| KNOWN_HINTS.contains(&l))
}

impl Built {
    fn read(&self) -> Result<Reader<'_>> {
        let mut read = Reader {
            scope: None,
            snap: self.snap.clone(),
            access: self.access.as_deref(),
            masked: self.masked,
            limits: self.limits.clone(),
        };
        read.select(self.scope.as_deref())?;
        Ok(read)
    }

    fn shape_name(&self, t: &Term) -> String {
        match t {
            Term::NamedNode(n) => n.as_str().to_string(),
            Term::BlankNode(b) => format!("_:{}", b.as_str()),
            t => t.to_string(),
        }
    }

    /// The short form of an IRI with the dataset's prefixes, or its local name.
    fn short(&self, iri: &str) -> String {
        let best = self
            .prefixes
            .iter()
            .filter(|(_, ns)| !ns.is_empty() && iri.starts_with(ns.as_str()))
            .max_by_key(|(_, ns)| ns.len());
        match best {
            Some((p, ns)) => format!("{p}:{}", &iri[ns.len()..]),
            None => iri
                .rsplit(['#', '/'])
                .find(|s| !s.is_empty())
                .unwrap_or(iri)
                .to_string(),
        }
    }

    /// The model. A read that the request's cancellation or deadline stops fails the
    /// whole model, rather than leaving fields empty.
    fn model(&self, writable: bool, branch: &str) -> Result<FormModel> {
        let read = self.read()?;
        let lang = self.lang.as_deref();
        let mut groups: Vec<FormGroup> = Vec::new();
        let mut fields = Vec::new();
        let mut covered: BTreeSet<String> = BTreeSet::new();
        let mut unknown: BTreeSet<String> = BTreeSet::new();
        if let Some(target) = &self.target {
            self.limits.lexical(target)?;
        }
        let target_term = self.target.as_ref().map(|g| graph_term(g));
        for f in &self.layout.fields {
            if let FieldPath::Predicate(p) = &f.path {
                self.limits.lexical(p.as_str())?;
                covered.insert(p.as_str().to_string());
            }
            if self.hidden(f, target_term.as_ref()) {
                continue;
            }
            self.admit_metadata(f)?;
            for h in [&f.editor, &f.viewer].into_iter().flatten() {
                if !known_hint(h) {
                    unknown.insert(h.as_str().to_string());
                }
            }
            let group = f.group.as_ref().map(|g| {
                let node = g.node();
                let iri = self.shape_name(node);
                if !groups
                    .iter()
                    .any(|x| x.iri.as_deref() == Some(iri.as_str()))
                {
                    groups.push(self.group(g, lang));
                }
                iri
            });
            if let Some(preparation) = &self.limits.preparation {
                preparation.field()?;
            }
            let complex = match &f.path {
                FieldPath::Complex(path) => Some(self.path_field(&read, f, path)?),
                _ => None,
            };
            let (mut values, truncated, addable, blocked) = match complex {
                Some(field) => field,
                None => {
                    let mut values = read.values(&self.focus, &f.path)?;
                    let truncated = values.len() > MAX_FIELD_VALUES;
                    values.truncate(MAX_FIELD_VALUES);
                    for v in &mut values {
                        v.read_only = !self.writable_graph(v.graph.as_deref());
                    }
                    (values, truncated, true, None)
                }
            };
            for v in &mut values {
                if let Term::NamedNode(n) = &v.term {
                    v.label = read.label(n, lang)?;
                }
            }
            // a list field edits exactly one well-formed rdf:List
            let mut list_ok = true;
            if f.constraints.list.is_some() {
                list_ok = values.len() <= 1 && !matches!(f.path, FieldPath::Inverse(_));
                for v in &mut values {
                    v.items = read.list_items(&v.term)?;
                    match &mut v.items {
                        None => list_ok = false,
                        Some(items) => {
                            for item in items {
                                item.read_only = v.read_only;
                                if let Term::NamedNode(n) = &item.term {
                                    item.label = read.label(n, lang)?;
                                }
                            }
                        }
                    }
                }
            }
            let reason = if !writable {
                Some("state")
            } else if f.read_only {
                Some("readOnly")
            } else if blocked.is_some() {
                blocked
            } else if matches!(f.path, FieldPath::Complex(_)) {
                // each value and the site of new ones decided for themselves
                truncated.then_some("too-many")
            } else if !list_ok {
                Some("list")
            } else if self.protected(f, target_term.as_ref()) {
                Some("protected")
            } else if !self.writable_graph(self.target.as_deref()) {
                Some("graph")
            } else if truncated {
                Some("too-many")
            } else {
                None
            };
            let predicate = f.path.predicate().map(|p| p.as_str().to_string());
            let named = pick_lang(&f.names, lang).map(|l| l.value().to_string());
            let named = match (named, f.path.predicate()) {
                (None, Some(p)) => read.label(p, lang)?,
                (n, _) => n,
            };
            let label = named.unwrap_or_else(|| match &f.path {
                FieldPath::Predicate(p) => self.short(p.as_str()),
                FieldPath::Inverse(p) => format!("^{}", self.short(p.as_str())),
                FieldPath::Complex(p) => p.to_sparql(),
            });
            fields.push(Field {
                id: f.id(),
                path: match &f.path {
                    FieldPath::Predicate(_) => predicate.unwrap_or_default(),
                    p => p.sparql(),
                },
                inverse: matches!(f.path, FieldPath::Inverse(_)),
                editable: reason.is_none(),
                reason,
                label,
                description: pick_lang(&f.descriptions, lang).map(|l| l.value().to_string()),
                group,
                order: f.order,
                widget: f.widget(),
                editor: f.editor.as_ref().map(|n| n.as_str().to_string()),
                viewer: f.viewer.as_ref().map(|n| n.as_str().to_string()),
                constraints: constraints_json(f),
                sources: f
                    .sources
                    .iter()
                    .map(|si| self.shape_name(&self.shapes.shapes()[*si].node))
                    .collect(),
                values,
                truncated,
                addable,
            });
        }
        // by group order (ungrouped first), then by sh:order, then by label
        groups.sort_by(|a, b| cmp_order(a.order, b.order).then_with(|| a.label.cmp(&b.label)));
        let rank = |g: &Option<String>| match g {
            None => 0,
            Some(iri) => {
                1 + groups
                    .iter()
                    .position(|x| x.iri.as_deref() == Some(iri))
                    .unwrap_or(0)
            }
        };
        fields.sort_by(|a, b| {
            rank(&a.group)
                .cmp(&rank(&b.group))
                .then_with(|| cmp_order(a.order, b.order))
                .then_with(|| a.label.cmp(&b.label))
        });
        let other = read
            .others(&self.focus, &covered)?
            .into_iter()
            .map(|(p, mut values)| {
                for v in &mut values {
                    v.read_only = true;
                }
                OtherProperty {
                    predicate: p,
                    values,
                }
            })
            .collect();
        for value in &self.types {
            self.limits.lexical(value)?;
        }
        self.limits.retained_term(&self.focus)?;
        self.limits.lexical(branch)?;
        if let Some(value) = &self.target {
            self.limits.lexical(value)?;
        }
        for shape in &self.node_shapes {
            self.limits
                .retained_term(&self.shapes.shapes()[*shape].node)?;
        }
        let mut alternatives = Vec::new();
        for choice in &self.layout.choices {
            let mut options = Vec::new();
            for option in &choice.options {
                let shape = &self.shapes.shapes()[option.shape];
                self.limits.retained_term(&shape.node)?;
                let name = pick_lang(&shape.info().names, lang).map(|l| l.value());
                if let Some(name) = name {
                    self.limits.lexical(name)?;
                }
                let mut members = Vec::new();
                for field in &option.fields {
                    self.limits.unit()?;
                    if self.hidden(field, target_term.as_ref()) {
                        continue;
                    }
                    self.admit_metadata(field)?;
                    if let Some(preparation) = &self.limits.preparation {
                        preparation.field()?;
                    }
                    let common = self.layout.fields[..self.layout.common_fields]
                        .iter()
                        .any(|f| f.path == field.path);
                    members.push(json!({
                        "id": field.id(), "common": common,
                        "widget": field.widget(), "constraints": constraints_json(field),
                        "label": pick_lang(&field.names, lang).map(|l| l.value()),
                    }));
                }
                if members.is_empty() {
                    options.clear();
                    break;
                }
                options.push(json!({ "shape": self.shape_name(&shape.node), "label": name, "fields": members }));
            }
            if !options.is_empty() {
                alternatives.push(json!({ "kind": choice.kind.name(), "options": options }));
            }
        }
        Ok(FormModel {
            alternatives,
            form_format: FORM_FORMAT,
            focus: match &self.focus {
                Term::NamedNode(n) if self.new_class.is_none() => Some(n.as_str().to_string()),
                _ => None,
            },
            types: self.types.clone(),
            commit: self.commit,
            branch: branch.to_string(),
            editable: writable && !fields.is_empty() && fields.iter().any(|f| f.editable),
            shapes: FormShapes {
                source: self.source,
                node_shapes: self
                    .node_shapes
                    .iter()
                    .map(|si| self.shape_name(&self.shapes.shapes()[*si].node))
                    .collect(),
                missing: self.missing.clone(),
                unknown_hints: unknown.into_iter().collect(),
            },
            groups,
            fields,
            other,
            graph: self.target.clone(),
            closed: self.layout.closed,
        })
    }

    fn group(&self, g: &FieldGroup, lang: Option<&str>) -> FormGroup {
        let node = g.node();
        let iri = Some(self.shape_name(node));
        match g {
            FieldGroup::Group(t) => {
                let info = self.shapes.group(t);
                FormGroup {
                    iri,
                    label: info
                        .and_then(|i| pick_lang(&i.labels, lang))
                        .map(|l| l.value().to_string())
                        .unwrap_or_else(|| match t {
                            Term::NamedNode(n) => self.short(n.as_str()),
                            t => t.to_string(),
                        }),
                    order: info.and_then(|i| i.order),
                }
            }
            FieldGroup::Shape(t) => {
                let info = self.shapes.shape(t).map(|s| s.info());
                FormGroup {
                    iri,
                    label: info
                        .and_then(|i| pick_lang(&i.names, lang))
                        .map(|l| l.value().to_string())
                        .unwrap_or_else(|| match t {
                            Term::NamedNode(n) => self.short(n.as_str()),
                            t => t.to_string(),
                        }),
                    order: info.and_then(|i| i.order),
                }
            }
        }
    }

    /// Whether the view hides the field's predicate from reads in the graph new values go
    /// to, by a protection that names predicates and graphs only.
    fn hidden(&self, f: &FormField, target: Option<&Term>) -> bool {
        let Some(rules) = self.access.as_ref().and_then(|a| a.triples.as_ref()) else {
            return false;
        };
        // a complex path shows nothing of a predicate it only passes through either
        let mut names = Vec::new();
        match &f.path {
            FieldPath::Predicate(p) | FieldPath::Inverse(p) => names.push(p),
            FieldPath::Complex(path) => paths::predicates(path, &mut names),
        }
        rules.rules.iter().any(|r| {
            !r.read.is_all()
                && r.protection.classes.is_none()
                && r.protection.pattern.is_none()
                && names
                    .iter()
                    .any(|p| r.protection.covers_predicate(p.as_str()))
                && r.protection.covers_graph(target)
                && !r.read.allows(target)
        })
    }

    /// The values of a field with a complex path, whether there are more than the model
    /// lists, whether a change may add values without removing others, and why the field
    /// is read-only when neither its values nor a new one can be written.
    #[allow(clippy::type_complexity)]
    fn path_field(
        &self,
        read: &Reader<'_>,
        f: &FormField,
        path: &sparkles_shacl::PropertyPath,
    ) -> Result<(Vec<FormValue>, bool, bool, Option<&'static str>)> {
        let Some(found) = read.follow(&self.focus, path, self.placement())? else {
            return Ok((Vec::new(), true, false, Some("complex-path")));
        };
        // a list has cells of its own, which one triple does not replace
        let list = f.constraints.list.is_some();
        let named = !list && found.values.iter().any(|v| v.site.is_some());
        let site = found.open.filter(|_| !list).map(|i| &found.sites[i]);
        let addable = site.is_some_and(|s| self.site_blocked(s).is_none());
        let mut values = Vec::new();
        let mut blocked = site.and_then(|s| self.site_blocked(s));
        for v in found.values {
            let mut value = v.value;
            match v.site.filter(|_| !list).map(|i| &found.sites[i]) {
                None => {
                    value.read_only = true;
                    value.reason = Some("complex-path");
                }
                Some(site) => {
                    let why = self
                        .site_blocked(site)
                        .or_else(|| self.edge_blocked(&site.predicate, value.graph.as_deref()));
                    value.read_only = why.is_some();
                    blocked = blocked.or(why);
                }
            }
            values.push(value);
        }
        let reason = if site.is_none() && !named {
            Some("complex-path")
        } else if addable || values.iter().any(|v| !v.read_only) {
            None
        } else {
            blocked
        };
        let truncated = values.len() > MAX_FIELD_VALUES;
        values.truncate(MAX_FIELD_VALUES);
        Ok((values, truncated, addable, reason))
    }

    fn placement(&self) -> Placement<'_> {
        Placement {
            policy: &self.target_policy,
            target: self.target.as_deref(),
        }
    }

    /// Why the caller cannot write new values at a site of a complex path.
    fn site_blocked(&self, site: &paths::Site) -> Option<&'static str> {
        self.edge_blocked(&site.predicate, site.target.as_deref())
    }

    /// Why the caller cannot write triples of a predicate in a graph.
    fn edge_blocked(&self, predicate: &NamedNode, graph: Option<&str>) -> Option<&'static str> {
        if self.protects(predicate, graph.map(graph_term).as_ref()) {
            Some("protected")
        } else {
            (!self.writable_graph(graph)).then_some("graph")
        }
    }

    /// Whether the write view's protections keep the caller from writing the field's
    /// predicate in the graph new values go to. Only protections that name predicates
    /// and graphs alone count here: one scoped by classes or a pattern depends on the
    /// data, and the write itself enforces it.
    fn protected(&self, f: &FormField, target: Option<&Term>) -> bool {
        f.path.predicate().is_some_and(|p| self.protects(p, target))
    }

    fn protects(&self, p: &NamedNode, target: Option<&Term>) -> bool {
        let Some(rules) = self.write_access.as_ref().and_then(|a| a.triples.as_ref()) else {
            return false;
        };
        rules.rules.iter().any(|r| {
            !r.write.is_all()
                && r.protection.classes.is_none()
                && r.protection.pattern.is_none()
                && r.protection.covers_predicate(p.as_str())
                && r.protection.covers_graph(target)
                && !r.write.allows(target)
        })
    }

    fn writable_graph(&self, g: Option<&str>) -> bool {
        writable_in(self.write_access.as_deref(), g)
    }

    /// The results of a validation as JSON, each with the field it belongs to (`null`
    /// for a result on another focus node or a path no field has), and the nested node
    /// whose field it is.
    fn map_results(
        &self,
        report: &ValidationReport,
        plan: &Plan,
        fresh: &std::collections::HashMap<String, Id>,
    ) -> Vec<J> {
        report
            .results
            .iter()
            .map(|r| {
                let mut j = sparkles_shacl::report::result_json(r);
                let field_of = |layout: &FormLayout| {
                    r.result_path.as_ref().and_then(|p| {
                        layout
                            .fields
                            .iter()
                            .find(|f| f.path.matches(p))
                            .map(|f| f.id())
                    })
                };
                if r.focus_node == self.focus {
                    j["field"] = json!(field_of(&self.layout));
                } else if let Some((_, named, layout)) = plan
                    .nodes
                    .iter()
                    .find(|(t, _, _)| edit::stored(t, fresh) == r.focus_node)
                {
                    // a new child is named as the request names it
                    j["field"] = json!(field_of(layout));
                    j["node"] = term_json(named);
                } else {
                    j["field"] = J::Null;
                }
                j
            })
            .collect()
    }
}

fn graph_term(g: &str) -> Term {
    match g.strip_prefix("_:") {
        Some(label) => Term::BlankNode(oxrdf::BlankNode::new_unchecked(label)),
        None => Term::NamedNode(NamedNode::new_unchecked(g)),
    }
}

/// Whether a view lets writes into a graph (`None`: the default graph). The inferred
/// graph is never written by a form.
fn writable_in(access: Option<&GraphAccess>, g: Option<&str>) -> bool {
    if g == Some(INFERRED) || g.is_some_and(|name| name.starts_with("_:")) {
        return false;
    }
    match access {
        None => true,
        Some(a) => {
            let t = g.map(|g| Term::NamedNode(NamedNode::new_unchecked(g)));
            a.writable(t.as_ref())
        }
    }
}

/// Whether `focus` is the subject of a triple the reader sees.
fn describes(read: &Reader<'_>, focus: &Term) -> Result<bool> {
    Ok(match read.lookup_term(focus)? {
        None => false,
        Some(id) => !read.scan(Perm::Spo, &[id.0], 1)?.is_empty(),
    })
}

fn used_iri(focus: &Term) -> Error {
    Error::invalid(format!(
        "focus: {focus} already describes a resource; a new instance needs a new IRI"
    ))
}

/// Only these request controls cross into the writer precondition. Each
/// invocation owns its copies locally, including any retry on a new snapshot.
#[derive(Clone)]
struct Controls {
    read: Preparation,
    history: Option<PreparedView>,
    bounded: bool,
    deadline: Option<Instant>,
    preparation: Option<nested::Preparation>,
}

impl Controls {
    fn for_state(&self) -> Result<Limits> {
        Ok(Limits {
            controls: self.clone(),
            view: None,
            held: Rc::new(RefCell::new(self.read.reserve(512)?)),
        })
    }
}

#[derive(Clone)]
struct Limits {
    controls: Controls,
    view: Option<PreparedView>,
    held: Rc<RefCell<Reservation>>,
}

impl std::ops::Deref for Limits {
    type Target = Controls;

    fn deref(&self) -> &Controls {
        &self.controls
    }
}

impl Limits {
    fn of(opts: &QueryOptions) -> Result<Self> {
        let read = Preparation::for_request(opts)?;
        Controls {
            deadline: read.control().deadline,
            read,
            history: None,
            bounded: opts.has_preparation_controls(),
            preparation: None,
        }
        .for_state()
    }

    fn controlled(&self) -> bool {
        self.bounded || self.preparation.is_some()
    }

    fn bind(&self, policy: &Arc<GraphAccess>, snap: &Arc<Snapshot>) -> Result<Arc<GraphAccess>> {
        if self.controlled() {
            self.held.borrow_mut().bind_policy(policy, snap)
        } else {
            Ok(policy.bound(snap))
        }
    }

    fn unit(&self) -> Result<()> {
        self.check()?;
        if let Some(preparation) = &self.preparation {
            preparation.unit()?;
            self.held.borrow_mut().grow_by(128)?;
        }
        Ok(())
    }

    fn lexical(&self, value: &str) -> Result<()> {
        if self.preparation.is_some() {
            for _ in 0..value.len().div_ceil(128) {
                self.unit()?;
            }
        } else if self.bounded {
            self.held.borrow_mut().grow_by(value.len() as u64)?;
        }
        Ok(())
    }

    fn retained_term(&self, value: &Term) -> Result<()> {
        if self.preparation.is_some() {
            return self.nested_term(value, 0);
        }
        if self.bounded {
            crate::nesting::check_triple_term(value)
                .map_err(|_| Error::invalid("form term preparation nesting exceeded"))?;
            self.held
                .borrow_mut()
                .grow_by(size_of::<Term>().saturating_add(term_heap_bytes(value)) as u64)?;
        }
        Ok(())
    }

    // Nested forms meter each lexical component in 128-byte work units,
    // independently of the byte charge used by flat reads.
    fn nested_term(&self, value: &Term, depth: usize) -> Result<()> {
        self.unit()?;
        if depth > 64 {
            return Err(Error::invalid("form term preparation nesting exceeded"));
        }
        match value {
            Term::NamedNode(n) => self.lexical(n.as_str()),
            Term::BlankNode(n) => self.lexical(n.as_str()),
            Term::Literal(l) => {
                self.lexical(l.value())?;
                self.lexical(l.datatype().as_str())?;
                if let Some(language) = l.language() {
                    self.lexical(language)?;
                }
                Ok(())
            }
            Term::Triple(triple) => {
                match &triple.subject {
                    oxrdf::NamedOrBlankNode::NamedNode(n) => self.lexical(n.as_str())?,
                    oxrdf::NamedOrBlankNode::BlankNode(n) => self.lexical(n.as_str())?,
                }
                self.lexical(triple.predicate.as_str())?;
                self.nested_term(&triple.object, depth + 1)
            }
        }
    }

    fn check(&self) -> Result<()> {
        self.read.check()
    }
}

fn cmp_order(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// The constraints of a field the browser checks, as JSON.
fn constraints_json(f: &FormField) -> J {
    value_constraints_json(&f.constraints, f.single_line, f.default_value.as_ref())
}

/// The label of an option of an alternative: its `sh:name`, else what it constrains.
fn option_label(o: &sparkles_shacl::form::Alternative, n: usize) -> String {
    let local = |iri: &str| {
        iri.rsplit(['#', '/'])
            .find(|s| !s.is_empty())
            .unwrap_or(iri)
            .to_string()
    };
    let c = &o.constraints;
    pick_lang(&o.names, None)
        .map(|l| l.value().to_string())
        .or_else(|| c.classes.first().map(|n| local(n.as_str())))
        .or_else(|| c.datatype.as_ref().map(|n| local(n.as_str())))
        .or_else(|| c.node_kind.map(|k| local(k.iri().as_str())))
        .unwrap_or_else(|| format!("Option {}", n + 1))
}

/// Value constraints as JSON: those of a field, of a list's members or of an option.
fn value_constraints_json(
    c: &sparkles_shacl::form::FieldConstraints,
    single_line: Option<bool>,
    default_value: Option<&Term>,
) -> J {
    let mut o = serde_json::Map::new();
    let mut put = |k: &str, v: J| {
        o.insert(k.into(), v);
    };
    if let Some(n) = c.min_count {
        put("minCount", json!(n));
    }
    if let Some(n) = c.max_count {
        put("maxCount", json!(n));
    }
    if let Some(d) = &c.datatype {
        put("datatype", json!(d.as_str()));
    }
    if let Some(k) = c.node_kind {
        put("nodeKind", json!(k.iri().as_str()));
    }
    if !c.classes.is_empty() {
        put(
            "class",
            json!(c.classes.iter().map(|n| n.as_str()).collect::<Vec<_>>()),
        );
    }
    if let Some(a) = &c.allowed {
        put("in", J::Array(a.iter().map(term_json).collect()));
    }
    if !c.has_value.is_empty() {
        put(
            "hasValue",
            J::Array(c.has_value.iter().map(term_json).collect()),
        );
    }
    for (k, b) in [
        ("minInclusive", &c.min_inclusive),
        ("minExclusive", &c.min_exclusive),
        ("maxInclusive", &c.max_inclusive),
        ("maxExclusive", &c.max_exclusive),
    ] {
        if let Some(b) = b {
            put(k, term_json(&b.term));
        }
    }
    if let Some(n) = c.min_length {
        put("minLength", json!(n));
    }
    if let Some(n) = c.max_length {
        put("maxLength", json!(n));
    }
    if !c.patterns.is_empty() {
        put(
            "pattern",
            J::Array(
                c.patterns
                    .iter()
                    .map(|(p, f)| match f {
                        Some(f) => json!({ "pattern": p, "flags": f }),
                        None => json!({ "pattern": p }),
                    })
                    .collect(),
            ),
        );
    }
    if let Some(l) = &c.language_in {
        put("languageIn", json!(l));
    }
    if c.unique_lang {
        put("uniqueLang", json!(true));
    }
    if let Some(s) = single_line {
        put("singleLine", json!(s));
    }
    if let Some(d) = default_value {
        put("defaultValue", term_json(d));
    }
    if let Some(l) = &c.list {
        let mut list = serde_json::Map::new();
        if let Some(n) = l.min_length {
            list.insert("minLength".into(), json!(n));
        }
        if let Some(n) = l.max_length {
            list.insert("maxLength".into(), json!(n));
        }
        if l.unique {
            list.insert("unique".into(), json!(true));
        }
        list.insert(
            "memberShapes".into(),
            json!(
                l.member_shapes
                    .iter()
                    .map(|t| t.to_string())
                    .collect::<Vec<_>>()
            ),
        );
        list.insert(
            "member".into(),
            value_constraints_json(&l.member, None, None),
        );
        list.insert(
            "memberWidget".into(),
            json!(sparkles_shacl::form::widget_of(&l.member, None)),
        );
        put("list", J::Object(list));
    }
    if let Some(a) = &c.alternatives {
        put(
            "or",
            json!({
                "kind": a.kind.name(),
                "options": a.options.iter().enumerate().map(|(n, o)| json!({
                    "shape": o.shape.to_string(),
                    "label": option_label(o, n),
                    "widget": sparkles_shacl::form::widget_of(&o.constraints, None),
                    "constraints": value_constraints_json(&o.constraints, None, None),
                })).collect::<Vec<_>>(),
            }),
        );
    }
    if !c.node.is_empty() {
        put(
            "node",
            json!(c.node.iter().map(|t| t.to_string()).collect::<Vec<_>>()),
        );
    }
    if !c.server.is_empty() {
        put("server", json!(c.server));
    }
    J::Object(o)
}

// ------------------------------------------------------------------- reading ------

/// Reads of one state under a view: the quads of the graphs the view reads, without the
/// triples its protections hide and without materialized inferences.
struct Reader<'a> {
    // Re-resolved on each snapshot, including under the writer lock. UNDEF
    // denotes a named graph whose IRI is absent from this dictionary.
    scope: Option<Id>,
    snap: Arc<Snapshot>,
    access: Option<&'a GraphAccess>,
    /// `snap` is masked already
    masked: bool,
    limits: Limits,
}

fn render(
    value: &impl std::fmt::Display,
    read: &Preparation,
    held: &mut Reservation,
) -> Result<String> {
    let (key, charge) = Text::render(read, value)?;
    held.merge(charge);
    Ok(key)
}

/// Comparison values are local to one field. The guard and conflicts own
/// their copies separately. Drop the inputs before returning their credit.
struct Comparison<'a> {
    held: &'a RefCell<Reservation>,
    before: u64,
}

impl Drop for Comparison<'_> {
    fn drop(&mut self) {
        self.held.borrow_mut().release_to(self.before);
    }
}

impl<'a> Reader<'a> {
    fn new(
        snap: &Arc<Snapshot>,
        access: Option<&'a GraphAccess>,
        request: &Limits,
    ) -> Result<Self> {
        let mut limits = request.clone();
        limits.view = None;
        limits.check()?;
        let snap = match access {
            Some(policy) if limits.controlled() => {
                let view = policy.masked_controlled(snap, &limits.read)?;
                let masked = view.snapshot_arc();
                limits.view = Some(view);
                masked
            }
            Some(a) => a.masked(snap)?,
            None => snap.clone(),
        };
        Ok(Self {
            scope: None,
            masked: snap.has_mask(),
            snap,
            access,
            limits,
        })
    }

    fn comparison(&self) -> Comparison<'_> {
        Comparison {
            held: &self.limits.held,
            before: self.limits.held.borrow().bytes(),
        }
    }

    fn select(&mut self, graph: Option<&str>) -> Result<()> {
        self.scope = match graph {
            None => None,
            Some("default") => Some(Id::DEFAULT_GRAPH),
            Some(iri) => Some(self.lookup_iri(iri)?.unwrap_or(Id::UNDEF)),
        };
        Ok(())
    }

    fn snap(&self) -> &Arc<Snapshot> {
        &self.snap
    }

    fn lookup_iri(&self, iri: &str) -> Result<Option<Id>> {
        self.limits.read.lookup_iri(&self.snap, iri)
    }

    fn lookup_term(&self, term: &Term) -> Result<Option<Id>> {
        // Nested identities are labels read from this exact snapshot.
        if let Term::BlankNode(blank) = term {
            self.limits.check()?;
            return Ok(crate::store::parse_bnode_label(blank.as_str()));
        }
        self.limits.read.lookup_term(&self.snap, term)
    }

    fn term(&self, id: Id) -> Result<Option<Term>> {
        self.limits.read.with_term(&self.snap, id, |term| {
            if let Some(value) = term {
                self.limits.retained_term(value)?;
            }
            Ok(term.cloned())
        })
    }

    fn iri(&self, id: Id) -> Result<Option<String>> {
        self.limits.read.with_iri(&self.snap, id, |iri| {
            iri.map(|name| {
                if self.limits.preparation.is_some() {
                    self.limits.lexical(name)?;
                }
                self.limits
                    .read
                    .copy_string(name, &mut self.limits.held.borrow_mut())
            })
            .transpose()
        })
    }

    fn graph(&self, g: Id, held: &mut Reservation) -> Result<Option<Option<String>>> {
        if g == Id::DEFAULT_GRAPH {
            return Ok(self.readable(None).then_some(None));
        }
        if g.tag() == crate::id::Tag::BNode {
            return self.limits.read.with_term(&self.snap, g, |term| {
                let Some(Term::BlankNode(blank)) = term.filter(|_| self.readable(term)) else {
                    return Ok(None);
                };
                held.grow_by((blank.as_str().len() + 2) as u64)?;
                Ok(Some(Some(blank.to_string())))
            });
        }
        self.limits.read.with_iri(&self.snap, g, |iri| {
            let Some(iri) = iri.filter(|name| *name != INFERRED) else {
                return Ok(None);
            };
            if let Some(a) = self.access
                && !self.limits.read.allows_named_graph_iri(&a.read, iri)?
            {
                return Ok(None);
            }
            Ok(Some(Some(self.limits.read.copy_string(iri, held)?)))
        })
    }

    fn readable(&self, g: Option<&Term>) -> bool {
        self.access.is_none_or(|a| a.readable(g))
    }

    /// The scan owns its backing until the caller finishes consuming it.
    fn scan(&self, perm: Perm, prefix: &[u64], limit: usize) -> Result<Buffer<[Id; 4]>> {
        let read = &self.limits.read;
        let mut out = Buffer::new(read)?;
        read.scan(&self.snap, perm, prefix, |q| {
            self.limits.unit()?;
            if self.scope.is_none_or(|g| g == q[3]) {
                out.push_capped(q, limit)?;
            }
            Ok(out.len() < limit)
        })?;
        Ok(out)
    }

    /// The rows of [`scan`](Self::scan) and how many rows of the index it read, those of
    /// other graphs included. `None`: it would read more than `limit`.
    fn scan_counted(
        &self,
        perm: Perm,
        prefix: &[u64],
        limit: usize,
    ) -> Result<Option<(Buffer<[Id; 4]>, usize)>> {
        let read = &self.limits.read;
        let mut out = Buffer::new(read)?;
        let mut rows = 0;
        read.scan(&self.snap, perm, prefix, |q| {
            self.limits.unit()?;
            rows += 1;
            if rows > limit {
                return Ok(false);
            }
            if self.scope.is_none_or(|g| g == q[3]) {
                out.push_capped(q, limit)?;
            }
            Ok(true)
        })?;
        Ok((rows <= limit).then_some((out, rows)))
    }

    /// The values of a predicate or inverse path at `focus`, with their graphs, in a
    /// stable order. A complex path has none here: [`follow`](Self::follow) reads it.
    fn values(&self, focus: &Term, path: &FieldPath) -> Result<Vec<FormValue>> {
        let (Some(f), Some(p)) = (
            self.lookup_term(focus)?,
            path.predicate()
                .map(|p| self.lookup_iri(p.as_str()))
                .transpose()?
                .flatten(),
        ) else {
            return Ok(Vec::new());
        };
        let quads = match path {
            FieldPath::Predicate(_) => self.scan(Perm::Spo, &[f.0, p.0], 100_000)?,
            FieldPath::Inverse(_) => self.scan(Perm::Pos, &[p.0, f.0], 100_000)?,
            FieldPath::Complex(_) => return Ok(Vec::new()),
        };
        let mut out = Buffer::new(&self.limits.read)?;
        for q in quads.iter() {
            let Some(graph) = self.graph(q[3], &mut self.limits.held.borrow_mut())? else {
                continue;
            };
            let id = if matches!(path, FieldPath::Inverse(_)) {
                q[0]
            } else {
                q[2]
            };
            let Some(term) = self.term(id)? else {
                continue;
            };
            out.push(FormValue {
                term,
                graph,
                label: None,
                read_only: false,
                reason: None,
                items: None,
            })?;
        }
        drop(quads);
        let (mut out, charge) = out.into_parts();
        self.limits.held.borrow_mut().merge(charge);
        self.sort_values(&mut out)?;
        Ok(out)
    }

    fn sort_values(&self, values: &mut Vec<FormValue>) -> Result<()> {
        if values.len() < 2 {
            return Ok(());
        }
        if !self.limits.controlled() {
            values.sort_by(|a, b| {
                (a.term.to_string(), &a.graph).cmp(&(b.term.to_string(), &b.graph))
            });
            return Ok(());
        }
        // Render once per value and reuse the admitted output vector. A
        // predicate and focus identify at most one quad per (term, graph).
        let read = &self.limits.read;
        let mut scratch = read.reserve(0)?;
        let mut keyed = Vec::new();
        Buffer::reserve_in(&mut keyed, values.len(), &mut scratch)?;
        for value in values.drain(..) {
            self.limits.unit()?;
            keyed.push((render(&value.term, read, &mut scratch)?, value));
        }
        keyed.sort_unstable_by(|a, b| (&a.0, &a.1.graph).cmp(&(&b.0, &b.1.graph)));
        for (_, value) in keyed {
            values.push(value);
        }
        read.check()
    }

    /// The members of the `rdf:List` that `head` starts, with their graphs, or `None`
    /// when it is not a well-formed list the reader sees: every cell a blank node with
    /// one `rdf:first` and one `rdf:rest`, no cycle, at most [`MAX_LIST_ITEMS`] members.
    fn list_items(&self, head: &Term) -> Result<Option<Vec<FormValue>>> {
        let first = FieldPath::Predicate(NamedNode::new_unchecked(edit::RDF_FIRST));
        let rest = FieldPath::Predicate(NamedNode::new_unchecked(edit::RDF_REST));
        let one = |vs: Vec<FormValue>| {
            let mut iter = vs.into_iter();
            let first = iter.next()?;
            iter.all(|other| other.term == first.term).then_some(first)
        };
        let prep = &self.limits.read;
        let mut scratch = prep.reserve(0)?;
        let mut items = Buffer::new(prep)?;
        let mut seen = BTreeSet::new();
        let mut cell = std::borrow::Cow::Borrowed(head);
        loop {
            self.limits.unit()?;
            match cell.as_ref() {
                Term::NamedNode(n) if n.as_str() == edit::RDF_NIL => {
                    let (items, charge) = items.into_parts();
                    self.limits.held.borrow_mut().merge(charge);
                    return Ok(Some(items));
                }
                Term::BlankNode(b) => {
                    scratch.grow_by(BTREE_NODE_BYTES)?;
                    if !seen.insert(prep.copy_string(b.as_str(), &mut scratch)?)
                        || items.len() >= MAX_LIST_ITEMS
                    {
                        return Ok(None);
                    }
                }
                _ => return Ok(None),
            }
            let (Some(item), Some(next)) = (
                one(self.values(&cell, &first)?),
                one(self.values(&cell, &rest)?),
            ) else {
                return Ok(None);
            };
            items.push(item)?;
            cell = std::borrow::Cow::Owned(next.term);
        }
    }

    /// A label of an IRI in the readable graphs, in `lang` when it has one.
    fn label(&self, n: &NamedNode, lang: Option<&str>) -> Result<Option<String>> {
        let Some(s) = self.lookup_iri(n.as_str())? else {
            return Ok(None);
        };
        for lp in LABELS {
            let Some(p) = self.lookup_iri(lp)? else {
                continue;
            };
            let prep = &self.limits.read;
            let mut scratch = prep.reserve(0)?;
            let mut lits = Vec::new();
            for q in self.scan(Perm::Spo, &[s.0, p.0], 50)?.iter() {
                if self
                    .graph(q[3], &mut self.limits.read.reserve(0)?)?
                    .is_none()
                {
                    continue;
                }
                prep.with_term(&self.snap, q[2], |term| {
                    if let Some(value @ Term::Literal(literal)) = term {
                        self.limits.unit()?;
                        Buffer::reserve_in(&mut lits, 1, &mut scratch)?;
                        scratch.grow_by(term_heap_bytes(value) as u64)?;
                        lits.push(literal.clone());
                    }
                    Ok(())
                })?;
            }
            if let Some(l) = pick_lang(&lits, lang) {
                self.limits.lexical(l.value())?;
                return Ok(Some(l.value().to_string()));
            }
        }
        Ok(None)
    }

    /// The outgoing values of `focus` whose predicates no field covers, `rdf:type` aside.
    fn others(
        &self,
        focus: &Term,
        covered: &BTreeSet<String>,
    ) -> Result<Vec<(String, Vec<FormValue>)>> {
        let Some(f) = self.lookup_term(focus)? else {
            return Ok(Vec::new());
        };
        let read = &self.limits.read;
        let mut nodes = read.reserve(0)?;
        let mut by: BTreeMap<String, Vec<FormValue>> = BTreeMap::new();
        for q in self.scan(Perm::Spo, &[f.0], 100_000)?.iter() {
            let mut held = self.limits.held.borrow_mut();
            let before = held.bytes();
            let Some(graph) = self.graph(q[3], &mut held)? else {
                continue;
            };
            // Inspect the borrowed key before copying. Covered predicates,
            // repeats and full groups retain no new predicate storage.
            let list = read.with_iri(&self.snap, q[1], |iri| {
                let Some(p) = iri.filter(|p| *p != RDF_TYPE && !covered.contains(*p)) else {
                    return Ok(None);
                };
                if by.contains_key(p) {
                    return Ok(by.get_mut(p));
                }
                if by.len() >= MAX_OTHER {
                    return Ok(None);
                }
                // One leaf and one branch per distinct key cover BTreeMap
                // splits, including a new root.
                nodes.grow_by(2 * BTREE_NODE_BYTES)?;
                let name = read.copy_string(p, &mut held)?;
                Ok(Some(by.entry(name).or_default()))
            })?;
            let Some(list) = list.filter(|list| list.len() < MAX_OTHER) else {
                drop(graph);
                held.release_to(before);
                continue;
            };
            drop(held);
            let Some(term) = self.term(q[2])? else {
                continue;
            };
            self.limits.unit()?;
            let mut held = self.limits.held.borrow_mut();
            Buffer::reserve_in(list, 1, &mut held)?;
            list.push(FormValue {
                term,
                graph,
                label: None,
                read_only: true,
                reason: None,
                items: None,
            });
        }
        let mut out = Vec::new();
        Buffer::reserve_in(&mut out, by.len(), &mut self.limits.held.borrow_mut())?;
        out.extend(by);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_preparation_admits_unused_source_and_prefix_metadata() {
        for prefix in [false, true] {
            let ds = Dataset::memory();
            ds.update("INSERT DATA { GRAPH <urn:shapes> { <urn:s> <http://www.w3.org/ns/shacl#targetNode> <urn:a> } }").unwrap();
            let settings = FormSettings {
                shapes: ShapesSource::Graphs,
                graphs: vec!["urn:shapes".into()],
                ..Default::default()
            };
            let prepare = || {
                let opts = QueryOptions::default();
                let mut limits = Limits::of(&opts).unwrap();
                limits.controls.preparation = Some(nested::Preparation::of(&QueryOptions {
                    max_memory_bytes: Some(128 * 256),
                    ..Default::default()
                }));
                ds.forms().build_prepared(
                    &ds.store().snapshot(),
                    "urn:a",
                    &settings,
                    &opts,
                    (None, None),
                    limits,
                )
            };
            prepare().unwrap();
            if prefix {
                for n in 0..100 {
                    ds.store()
                        .set_prefix(&format!("unused{n}"), &format!("urn:unused:{n}:"))
                        .unwrap();
                }
            } else {
                ds.update(&format!(
                    r#"INSERT DATA {{ GRAPH <urn:shapes> {{ <urn:unused> <urn:note> "{}" }} }}"#,
                    "x".repeat(128 * 256)
                ))
                .unwrap();
            }
            let e = prepare().err().expect("oversized preparation");
            assert!(e.to_string().contains("preparation allowance"), "{e}");
        }
    }

    #[test]
    fn a_model_whose_request_is_cancelled_while_it_reads_fails() {
        let ds = Dataset::memory();
        ds.update(
            r#"PREFIX ex: <http://ex/> PREFIX sh: <http://www.w3.org/ns/shacl#>
            INSERT DATA {
              GRAPH <urn:shapes> { ex:S a sh:NodeShape ; sh:targetClass ex:P ;
                sh:property [ sh:path ex:name ] }
              ex:a a ex:P ; ex:name "A" }"#,
        )
        .unwrap();
        let settings = FormSettings {
            shapes: ShapesSource::Graphs,
            graphs: vec!["urn:shapes".into()],
            ..Default::default()
        };
        let forms = ds.forms();
        let built = forms
            .build(
                &ds.store().snapshot(),
                "http://ex/a",
                &settings,
                &QueryOptions::default(),
                None,
                None,
            )
            .unwrap();
        assert!(built.model(true, "main").is_ok());
        // the request is cancelled after the shapes were read: the values are not
        built.limits.read.control().cancel.cancel();
        assert!(matches!(built.model(true, "main"), Err(Error::Cancelled)));
    }

    #[test]
    fn a_child_whose_type_moved_to_another_graph_makes_the_plan_stale() {
        let ds = Dataset::memory();
        ds.update(
            r#"PREFIX ex: <http://ex/> PREFIX sh: <http://www.w3.org/ns/shacl#>
            INSERT DATA {
              GRAPH <urn:shapes> { ex:S a sh:NodeShape ; sh:targetClass ex:P ;
                sh:property [ sh:path ex:address ; sh:node ex:A ] .
                ex:A sh:property [ sh:path ex:street ] }
              ex:a a ex:P ; ex:address _:x .
              GRAPH <urn:g1> { _:x a ex:Address } }"#,
        )
        .unwrap();
        let settings = FormSettings {
            shapes: ShapesSource::Graphs,
            graphs: vec!["urn:shapes".into()],
            target_graph: "type".into(),
            ..Default::default()
        };
        let req = FormRequest::new("http://ex/a", settings.clone());
        let m = ds.forms().nested_model(&req, &Default::default()).unwrap();
        let Term::BlankNode(child) = m.nested_nodes[0].term.clone() else {
            panic!("a blank child");
        };
        let change = FormChange {
            focus: "http://ex/a".into(),
            settings,
            nested: vec![NodeChange {
                node: child,
                parent: None,
                field: "<http://ex/address>".into(),
                changes: vec![FieldChange {
                    field: "<http://ex/street>".into(),
                    add: vec![Term::Literal(oxrdf::Literal::new_simple_literal("Main"))],
                    ..Default::default()
                }],
                expect: BTreeMap::from([("<http://ex/street>".into(), vec![])]),
            }],
            ..Default::default()
        };
        let opts = QueryOptions::default();
        let forms = ds.forms();
        let head = ds.store().snapshot();
        let limits = Limits::of(&opts).unwrap();
        let built = forms.build_for(&head, &change, &opts, &limits).unwrap();
        let mut plan = built.plan(&change, false).unwrap();
        let guard = Guard::of(&built, &mut plan, &change).unwrap();
        let (conflicts, stale) = guard.differ(&head, None, &limits).unwrap();
        assert!(conflicts.is_empty() && !stale);
        // the child's type moves to another graph, so its new values belong there
        ds.update(
            r#"PREFIX ex: <http://ex/>
            DELETE { GRAPH <urn:g1> { ?x a ex:Address } } INSERT { GRAPH <urn:g2> { ?x a ex:Address } }
            WHERE { ex:a ex:address ?x }"#,
        )
        .unwrap();
        let now = ds.store().snapshot();
        let (conflicts, stale) = guard.differ(&now, None, &limits).unwrap();
        assert!(conflicts.is_empty() && stale);
        // the save plans again and writes the street into the new graph
        assert!(matches!(
            forms.save(&change, &opts).unwrap(),
            FormSaved::Saved(_)
        ));
        assert!(
            ds.ask(r#"ASK { GRAPH <urn:g2> { ?x <http://ex/street> "Main" } }"#)
                .unwrap()
        );
    }
}

#[cfg(test)]
#[path = "model_allocations.rs"]
mod model_allocations;
