//! Named report configurations (spec C22b): several independently configured report
//! builds within one dataset, with an explicit default and one shared daily budget.
//!
//! `graphrag.json` holds one of two forms. The single form is the object of
//! [`GraphragSettings`], and it reads as one configuration named [`DEFAULT_NAME`]. The
//! named form holds `configurations`, `defaultConfiguration` and the dataset's `budget`,
//! and it is settings format 2.
//!
//! A configuration's identity is a UUID that a rename keeps. An entry without an `id`
//! takes the one [`derived_id`] computes from its name, so that every server and every
//! restart gives it the same one, and a rename states the `id` that the settings API
//! returned. A revision names the content of an entry, so every material edit has
//! another one and a rename has the same one.
//!
//! A reports graph belongs to the configuration whose build wrote it. The graph, and each
//! community and report in it, records that identity in the commit that writes the reports.
//! A copy of the reports therefore carries it, a graph that mixes two histories shows both,
//! and no change of the settings can hand one configuration's reports and reviews to another
//! one ([`graph_conflict`]).

use super::guard::{CacheKey, gr, with_predicate};
use super::settings::{Budget, ByteBound, GraphragSettings, RefreshMode};
use crate::settings::{Providers, Typed};
use crate::state::{AppState, Dataset};
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sparkles::id::Id;
use sparkles::store::Snapshot;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};
use uuid::Uuid;

/// The name of the one configuration that the single form declares.
pub const DEFAULT_NAME: &str = "default";
/// The most configurations of one dataset.
pub const MAX_CONFIGURATIONS: usize = 64;
/// The longest configuration name, in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// The start of the message, and the error code, of two configurations that would write
/// the same reports graph, and of one whose reports graph holds another one's reports.
pub const REPORT_GRAPH_CONFLICT: &str = "report-graph-conflict";

/// The start of the message, and the error code, of settings that cannot be used.
pub const INVALID_SETTINGS: &str = "invalid-settings";

const NAMED_MEMBERS: [&str; 2] = ["configurations", "defaultConfiguration"];

/// The identity of an entry that states none, from its name.
pub fn derived_id(name: &str) -> Uuid {
    let mut h = Sha256::new();
    h.update(b"sparkles:graphrag:configuration:v1\0");
    h.update(name.as_bytes());
    let digest = h.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

/// The identity of the single form's configuration. It keeps the files that a dataset
/// had before configurations were named.
pub fn default_id() -> Uuid {
    static ID: LazyLock<Uuid> = LazyLock::new(|| derived_id(DEFAULT_NAME));
    *ID
}

/// Which configuration a [`GraphragSettings`] value came from. It is not part of the
/// stored settings.
#[derive(Clone, Debug)]
pub struct Identity {
    pub id: Uuid,
    pub name: String,
    /// the digest of the configuration's content
    pub revision: String,
    pub is_default: bool,
    /// the dataset's daily cap in the named form, where `budget.tokensPerDay` of the
    /// settings is the configuration's own share. `None` in the single form, whose
    /// `budget.tokensPerDay` is the dataset's.
    pub dataset_tokens_per_day: Option<u64>,
    /// why no reports graph is this configuration's to read or write: it holds another
    /// one's reports, or the settings that would name it are invalid. The configuration
    /// then reads as disabled.
    pub graph_conflict: Option<String>,
    /// the configuration is enabled, and it only reads as disabled because the owner of its
    /// reports graph could not be read
    pub reports_unreadable: bool,
}

impl Default for Identity {
    fn default() -> Identity {
        Identity {
            id: default_id(),
            name: DEFAULT_NAME.into(),
            revision: String::new(),
            is_default: true,
            dataset_tokens_per_day: None,
            graph_conflict: None,
            reports_unreadable: false,
        }
    }
}

/// A rename and a change of the default leave a run's configuration the same, so neither
/// takes part in the comparison. A content change differs in the settings themselves.
impl PartialEq for Identity {
    fn eq(&self, o: &Identity) -> bool {
        self.id == o.id && self.dataset_tokens_per_day == o.dataset_tokens_per_day
    }
}

impl Identity {
    /// Whether the dataset's settings are in the named form.
    pub fn is_named(&self) -> bool {
        self.dataset_tokens_per_day.is_some()
    }

    /// The configuration as responses, task details and the settings API record it.
    pub fn json(&self) -> Value {
        json!({
            "name": self.name,
            "id": self.id,
            "revision": self.revision,
            "default": self.is_default,
        })
    }
}

/// The digest of a configuration's content, without its name and identity.
fn revision_of(s: &GraphragSettings) -> String {
    let bytes = serde_json::to_vec(s).expect("serializable");
    Sha256::digest(&bytes)
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    id: Uuid,
    settings: GraphragSettings,
}

#[derive(Clone, Debug, PartialEq)]
struct Named {
    default: String,
    budget: Budget,
    entries: BTreeMap<String, Entry>,
}

/// The value of the `graphrag` settings kind in either form.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    form: Form,
    /// the configurations whose reports graph is another one's, with the reason
    conflicts: BTreeMap<Uuid, String>,
    /// the conflicts are those of a store whose owner records could not be read
    unreadable: bool,
    /// why the settings cannot be used, which makes every configuration unavailable
    invalid: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Form {
    Single(Box<GraphragSettings>),
    Named(Named),
}

impl Default for Document {
    fn default() -> Document {
        Document::of(Form::Single(Box::default()))
    }
}

fn is_set(v: Option<&Value>) -> bool {
    v.is_some_and(|v| !v.is_null())
}

/// Whether a value of the kind is in the named form. An empty `configurations` is too: it
/// names no configuration and does not validate, and reading it as the single form would
/// show the reports of the built-in one.
pub fn is_named_form(v: &Value) -> bool {
    NAMED_MEMBERS.iter().any(|m| is_set(v.get(m)))
}

fn valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Document {
    fn of(form: Form) -> Document {
        Document {
            form,
            conflicts: BTreeMap::new(),
            unreadable: false,
            invalid: None,
        }
    }

    /// What stands for settings that cannot be used. Its one configuration is disabled
    /// and has no reports graph, since nothing says whose reports the built-in one holds.
    fn unavailable(why: impl std::fmt::Display) -> Document {
        Document {
            invalid: Some(format!("{INVALID_SETTINGS}: {why}")),
            ..Document::default()
        }
    }

    fn from_value(v: Value) -> Result<Document, String> {
        let named = is_named_form(&v);
        let Value::Object(mut m) = v else {
            return Err("the graphrag settings must be an object".into());
        };
        let entries = m.remove("configurations");
        let default = m.remove("defaultConfiguration");
        if !named {
            return serde_json::from_value(Value::Object(m))
                .map(|s| Document::of(Form::Single(Box::new(s))))
                .map_err(|e| e.to_string());
        }
        let Some(Value::Object(entries)) = entries else {
            return Err("configurations must be an object of named configurations".into());
        };
        let Some(Value::String(default)) = default else {
            return Err(
                "defaultConfiguration must name one of the configurations, since no other one is chosen for a request that names none"
                    .into(),
            );
        };
        let budget = match m.remove("budget") {
            None | Some(Value::Null) => Budget::default(),
            Some(b) => serde_json::from_value(b).map_err(|e| format!("budget: {e}"))?,
        };
        // the kind's built-in defaults are in the single form, and a member of it that
        // says something else would be ignored here
        let defaults =
            serde_json::to_value(GraphragSettings::default()).map_err(|e| e.to_string())?;
        for (k, v) in &m {
            if !v.is_null() && defaults.get(k) != Some(v) {
                return Err(format!(
                    "{k} cannot stand beside configurations: it belongs in an entry of configurations"
                ));
            }
        }
        let mut out = BTreeMap::new();
        for (name, v) in entries {
            let at = |e: String| format!("configurations.{name}: {e}");
            let Value::Object(mut e) = v else {
                return Err(at("a configuration must be an object".into()));
            };
            let id = match e.remove("id") {
                None | Some(Value::Null) => derived_id(&name),
                Some(id) => id
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .filter(|u| !u.is_nil())
                    .ok_or_else(|| at("id must be a UUID".into()))?,
            };
            // an entry is there to be built, so it is enabled unless it says otherwise
            e.entry("enabled").or_insert(Value::Bool(true));
            let settings =
                serde_json::from_value(Value::Object(e)).map_err(|e| at(e.to_string()))?;
            out.insert(name, Entry { id, settings });
        }
        Ok(Document::of(Form::Named(Named {
            default,
            budget,
            entries: out,
        })))
    }

    fn to_value(&self) -> Result<Value, serde_json::Error> {
        match &self.form {
            Form::Single(s) => serde_json::to_value(s),
            Form::Named(n) => {
                let mut entries = Map::new();
                for (name, e) in &n.entries {
                    let mut v = serde_json::to_value(&e.settings)?;
                    v["id"] = json!(e.id);
                    entries.insert(name.clone(), v);
                }
                Ok(json!({
                    "budget": n.budget,
                    "configurations": entries,
                    "defaultConfiguration": n.default,
                }))
            }
        }
    }

    /// Why the settings cannot be used, when they cannot.
    pub fn invalid(&self) -> Option<&str> {
        self.invalid.as_deref()
    }

    /// Whether the settings are in the named form.
    pub fn is_named(&self) -> bool {
        matches!(self.form, Form::Named(_))
    }

    /// Every configuration, by name.
    pub fn all(&self) -> Vec<GraphragSettings> {
        let mut all = self.composed();
        for s in &mut all {
            if let Some(why) = self.invalid.as_ref().or(self.conflicts.get(&s.identity.id)) {
                s.identity.reports_unreadable =
                    self.unreadable && self.invalid.is_none() && s.enabled;
                s.enabled = false;
                s.identity.graph_conflict = Some(why.clone());
            }
        }
        all
    }

    fn composed(&self) -> Vec<GraphragSettings> {
        match &self.form {
            Form::Single(s) => {
                let mut s = (**s).clone();
                s.identity = Identity {
                    revision: revision_of(&s),
                    ..Identity::default()
                };
                vec![s]
            }
            Form::Named(n) => n.entries.iter().map(|(k, e)| n.compose(k, e)).collect(),
        }
    }

    /// The configuration `name`, or the default one without a name. The default is never
    /// replaced by another configuration.
    pub fn select(&self, name: Option<&str>) -> Option<GraphragSettings> {
        self.all().into_iter().find(|s| match name {
            Some(n) => s.identity.name == n,
            None => s.identity.is_default,
        })
    }

    /// The configuration with this identity, whatever its name is now.
    pub fn by_id(&self, id: Uuid) -> Option<GraphragSettings> {
        self.all().into_iter().find(|s| s.identity.id == id)
    }

    /// The named form with the single form's configuration as its one entry, the same
    /// identity and the same daily cap. `None` when the form is named already.
    pub fn migrated(&self) -> Option<Document> {
        let Form::Single(s) = &self.form else {
            return None;
        };
        Some(Document::of(Form::Named(Named {
            default: DEFAULT_NAME.into(),
            budget: s.budget.clone(),
            entries: [(
                DEFAULT_NAME.to_string(),
                Entry {
                    id: default_id(),
                    settings: (**s).clone(),
                },
            )]
            .into(),
        })))
    }

    /// The checks of the values, of either form.
    pub fn check(&self) -> Result<(), String> {
        let n = match &self.form {
            Form::Single(s) => return s.check(),
            Form::Named(n) => n,
        };
        if n.entries.len() > MAX_CONFIGURATIONS {
            return Err(format!(
                "a dataset has at most {MAX_CONFIGURATIONS} configurations"
            ));
        }
        GraphragSettings {
            budget: n.budget.clone(),
            ..Default::default()
        }
        .check()?;
        let mut graphs: HashMap<&str, &str> = HashMap::new();
        let mut ids: HashMap<Uuid, &str> = HashMap::new();
        for (name, e) in &n.entries {
            if !valid_name(name) {
                return Err(format!(
                    "configurations: {name:?} is not a name of 1 to {MAX_NAME_BYTES} letters, digits, - and _ that starts with a letter or digit"
                ));
            }
            e.settings
                .check()
                .map_err(|m| format!("configurations.{name}: {m}"))?;
            if let Some(other) = graphs.insert(&e.settings.reports_graph, name) {
                return Err(format!(
                    "{REPORT_GRAPH_CONFLICT}: configurations {other} and {name} both write the reports graph {}",
                    e.settings.reports_graph
                ));
            }
            if let Some(other) = ids.insert(e.id, name) {
                return Err(format!(
                    "configurations {other} and {name} have the same id {}; give the new one an id of its own",
                    e.id
                ));
            }
            if *name != n.default && e.settings.refresh.mode == RefreshMode::Auto {
                return Err(format!(
                    "configurations.{name}: refresh.mode auto is available for the default configuration only"
                ));
            }
        }
        match n.entries.get(&n.default) {
            Some(e) if e.settings.enabled => Ok(()),
            Some(_) => Err(format!(
                "defaultConfiguration names {}, which is not enabled",
                n.default
            )),
            None => Err(format!(
                "defaultConfiguration names {:?}, which configurations does not hold",
                n.default
            )),
        }
    }
}

impl Named {
    /// The settings a run of one entry uses. The dataset's `budget` bounds every
    /// configuration: the lower build cap applies, provider counting needs both to allow
    /// it, and the larger allowances of a byte bound hold.
    fn compose(&self, name: &str, e: &Entry) -> GraphragSettings {
        let mut s = e.settings.clone();
        s.identity = Identity {
            id: e.id,
            name: name.to_string(),
            revision: revision_of(&e.settings),
            is_default: name == self.default,
            dataset_tokens_per_day: Some(self.budget.tokens_per_day),
            graph_conflict: None,
            reports_unreadable: false,
        };
        s.budget.tokens_per_build = s.budget.tokens_per_build.min(self.budget.tokens_per_build);
        s.budget.provider_counting &= self.budget.provider_counting;
        for (kind, d) in &self.budget.byte_bound {
            let b = s.budget.byte_bound_of(kind);
            s.budget.byte_bound.insert(
                kind.clone(),
                ByteBound {
                    per_message: b.per_message.max(d.per_message),
                    per_request: b.per_request.max(d.per_request),
                    multiplier: b.multiplier.max(d.multiplier),
                },
            );
        }
        s
    }
}

impl Serialize for Document {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_value()
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
}

impl<'de> Deserialize<'de> for Document {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Document, D::Error> {
        Document::from_value(Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl Typed for Document {
    fn validate(&self, _providers: Providers) -> Result<(), String> {
        self.check()
    }
}

/// Why the named form is refused under `locked`: a lock of a single-form field, such as
/// `graphrag.principal`, would otherwise bind nothing.
pub fn lock_conflict(v: &Value, locked: &[Vec<String>]) -> Option<String> {
    if !is_named_form(v) {
        return None;
    }
    let field = locked
        .iter()
        .filter_map(|p| p.first())
        .find(|f| *f != "budget" && !NAMED_MEMBERS.contains(&f.as_str()))?;
    Some(format!(
        "the settings file locks {field}, which named configurations would escape; lock the field of each configuration instead"
    ))
}

/// Remove from a runtime layer in the named form the `null`s of single-form members that
/// the declared layers do not set, since the built-in defaults have no part in that form.
pub fn tidy_layer(layer: &mut Value, declared: &Value) {
    if is_named_form(layer)
        && let Value::Object(m) = layer
    {
        m.retain(|k, v| !v.is_null() || is_set(declared.get(k)));
    }
}

/// The predicate by which a reports graph, and each community and report in it, names the
/// configuration whose build wrote it. What the default identity writes has none, as
/// before configurations were named.
fn owner_predicate() -> String {
    gr("reportConfiguration")
}

/// The statement in `graph` that `subject` is configuration `id`'s. A build writes it for
/// the graph itself in every commit, and for each community and report. `None` for the
/// default identity.
pub fn owner_quad(subject: &str, graph: &str, id: Uuid) -> Option<oxrdf::Quad> {
    (id != default_id()).then(|| {
        oxrdf::Quad::new(
            oxrdf::NamedNode::new_unchecked(subject),
            oxrdf::NamedNode::new_unchecked(owner_predicate()),
            oxrdf::Literal::new_simple_literal(id.to_string()),
            oxrdf::NamedNode::new_unchecked(graph),
        )
    })
}

/// The configurations that the graphs of one snapshot hold something of, by graph.
type Owners = HashMap<Id, BTreeSet<String>>;

/// Read the owners of every graph in `snap`. A community or a report without a record of
/// its own is the default identity's, also in a graph that another one's record names.
fn read_owners(snap: &Snapshot) -> sparkles::Result<Owners> {
    let mut owners = Owners::new();
    let mut recorded: HashSet<(Id, Id)> = HashSet::new();
    for [s, _, o, g] in with_predicate(snap, &owner_predicate())? {
        recorded.insert((s, g));
        owners.entry(g).or_default().insert(match snap.term(o) {
            Some(oxrdf::Term::Literal(l)) => l.value().to_string(),
            _ => "unknown".into(),
        });
    }
    // a community has a level, a report has a status, and both link to their footprint
    for p in ["disclosure", "status", "level"] {
        for [s, _, _, g] in with_predicate(snap, &gr(p))? {
            if !recorded.contains(&(s, g)) {
                owners
                    .entry(g)
                    .or_default()
                    .insert(default_id().to_string());
            }
        }
    }
    Ok(owners)
}

/// The snapshots whose owners are kept.
const CACHED_OWNERS: usize = 16;

/// [`read_owners`], kept for recent snapshots, since every request and every step of a
/// build asks for it.
fn owners_of(snap: &Snapshot) -> sparkles::Result<Arc<Owners>> {
    static CACHE: Mutex<Vec<(CacheKey, Arc<Owners>)>> = Mutex::new(Vec::new());
    let Some(key) = CacheKey::of(snap) else {
        return read_owners(snap).map(Arc::new);
    };
    if let Some((_, o)) = CACHE.lock().iter().find(|(k, _)| k.same(&key)) {
        return Ok(o.clone());
    }
    let owners = Arc::new(read_owners(snap)?);
    let mut cache = CACHE.lock();
    if !cache.iter().any(|(k, _)| k.same(&key)) {
        if cache.len() >= CACHED_OWNERS {
            cache.remove(0);
        }
        cache.push((key, owners.clone()));
    }
    Ok(owners)
}

/// Why the reports graph of `s` is not its own in `snap`: something in it is another
/// configuration's, whether or not the graph also holds reports of `s`. A graph that cannot
/// be read counts as another one's.
pub fn graph_conflict(snap: &Snapshot, s: &GraphragSettings) -> Option<String> {
    let g = snap.lookup_iri(&s.reports_graph)?;
    match owners_of(snap) {
        Ok(o) => conflict_of(s, Ok(o.get(&g)?)),
        Err(e) => conflict_of(s, Err(&e)),
    }
}

/// [`graph_conflict`] from the owners that the reports graph of `s` shows.
fn conflict_of(
    s: &GraphragSettings,
    owners: Result<&BTreeSet<String>, &sparkles::Error>,
) -> Option<String> {
    let (id, graph) = (s.identity.id, &s.reports_graph);
    let held = match owners {
        Ok(o) => o
            .iter()
            .find(|o| Uuid::parse_str(o).ok() != Some(id))
            .map(|o| format!("holds the reports of the configuration with id {o}"))?,
        Err(e) => format!("cannot be read ({e})"),
    };
    Some(format!(
        "{REPORT_GRAPH_CONFLICT}: the reports graph {graph} of configuration {} (id {id}) {held}; state that id to rename its configuration, name another reportsGraph, or drop the graph to discard its reports",
        s.identity.name,
    ))
}

impl Document {
    /// Find the configurations whose reports graph holds another one's reports in `snap`.
    fn with_conflicts(self, snap: &Snapshot) -> Document {
        self.with_conflicts_from(snap, owners_of)
    }

    /// [`Document::with_conflicts`] with the owners that `read` finds. One read decides both
    /// the conflicts and whether they come from a failure, since a second one could succeed
    /// where the first failed.
    fn with_conflicts_from(
        mut self,
        snap: &Snapshot,
        read: impl FnOnce(&Snapshot) -> sparkles::Result<Arc<Owners>>,
    ) -> Document {
        let held: Vec<(GraphragSettings, Id)> = self
            .composed()
            .into_iter()
            .filter_map(|s| {
                let g = snap.lookup_iri(&s.reports_graph)?;
                Some((s, g))
            })
            .collect();
        if held.is_empty() {
            return self;
        }
        let owners = read(snap);
        self.unreadable = owners.is_err();
        self.conflicts = held
            .iter()
            .filter_map(|(s, g)| {
                let of_graph = match &owners {
                    Ok(o) => Ok(o.get(g)?),
                    Err(e) => Err(e),
                };
                Some((s.identity.id, conflict_of(s, of_graph)?))
            })
            .collect();
        self
    }

    /// Why an enabled configuration may not have its reports graph in `snap`.
    pub fn conflict_in(&self, snap: &Snapshot) -> Option<String> {
        self.composed()
            .iter()
            .filter(|s| s.enabled)
            .find_map(|s| graph_conflict(snap, s))
    }
}

/// The dataset's configurations. Settings that cannot be read, and a named form that does
/// not validate, make every configuration unavailable, since an ambiguous document could mix
/// the outputs of two audiences and the built-in reports graph may hold a named
/// configuration's reports. A configuration whose reports graph holds another one's reports
/// reads as disabled too, however the settings came to name that graph.
pub fn document(st: &AppState, ds: &Dataset) -> Document {
    document_at(st, ds, &ds.store.snapshot())
}

/// [`document`] with the owners of the reports graphs as `snap` has them. Whoever reads
/// reports reads them from the same snapshot, since a commit between the two could mix
/// another configuration's reports into the graph.
pub fn document_at(st: &AppState, ds: &Dataset, snap: &Snapshot) -> Document {
    live(st, ds).with_conflicts(snap)
}

/// The dataset's configurations before the owners of their graphs are looked at.
fn live(st: &AppState, ds: &Dataset) -> Document {
    match usable(st, ds) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(target: "sparkles::graphrag", dataset = %ds.name, "GraphRAG is off: {e}");
            Document::unavailable(e)
        }
    }
}

fn usable(st: &AppState, ds: &Dataset) -> Result<Document, String> {
    let r = crate::settings::try_resolved(st, ds, &crate::settings::GRAPHRAG)
        .map_err(|e| format!("{e:#}"))?;
    // a lock that refuses the named form leaves the built-in defaults as the effective
    // object, so the layers say which form was asked for
    let named = [&r.runtime, &r.declared, &r.effective]
        .into_iter()
        .any(is_named_form);
    if named {
        r.status?;
    }
    serde_json::from_value(r.effective).map_err(|e| e.to_string())
}

/// The settings of the dataset's default configuration.
pub fn selected(st: &AppState, ds: &Dataset) -> GraphragSettings {
    selected_at(st, ds, &ds.store.snapshot())
}

/// [`selected`] for a reader of `snap`, as [`document_at`] is of [`document`].
pub fn selected_at(st: &AppState, ds: &Dataset, snap: &Snapshot) -> GraphragSettings {
    document_at(st, ds, snap).select(None).unwrap_or_default()
}

/// The reports graph that a request reads, and whether its reports may be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportsGraph {
    /// The graph on whose coverage the guard decides, also when its reports are withheld. An
    /// answer without the reports does not name it.
    pub graph: String,
    /// Whether whoever the guard proves the graph for may see its reports.
    pub available: bool,
}

/// The graph `named`, or the default configuration's without one, and whether its reports in
/// `snap` are available. They are not when the settings cannot be used, when the graph's
/// configuration does not own all of it, and when a graph that no configuration names holds
/// the reports of several or a record that names no configuration. A graph that the settings
/// no longer name stays readable while it has one owner. Settings that cannot be used name no
/// graph, and the built-in one stands for it.
pub fn reports_graph_at(
    st: &AppState,
    ds: &Dataset,
    snap: &Snapshot,
    named: Option<&str>,
) -> ReportsGraph {
    let doc = document_at(st, ds, snap);
    let (graph, configured) = match named {
        None => {
            let s = doc.select(None).unwrap_or_default();
            (s.reports_graph.clone(), Some(s))
        }
        Some(g) => (
            g.to_string(),
            doc.all().into_iter().find(|s| s.reports_graph == g),
        ),
    };
    let owned = match &configured {
        Some(s) => s.identity.graph_conflict.is_none(),
        None => match snap.lookup_iri(&graph) {
            None => true,
            Some(g) => owners_of(snap).is_ok_and(|o| o.get(&g).is_none_or(is_one_configuration)),
        },
    };
    ReportsGraph {
        available: owned && doc.invalid().is_none(),
        graph,
    }
}

/// Whether the owners that a graph shows are one configuration. A record that is not the id
/// of a configuration, such as an IRI, other text or the nil UUID, belongs to nobody.
fn is_one_configuration(owners: &BTreeSet<String>) -> bool {
    let ids: Option<BTreeSet<Uuid>> = owners
        .iter()
        .map(|o| Uuid::parse_str(o).ok().filter(|id| !id.is_nil()))
        .collect();
    ids.is_some_and(|ids| ids.len() == 1)
}

/// The statements by which a reports graph holds its hierarchy: the level and the current
/// report of each community and the status of each report, as subject, member name of the
/// `gr:` vocabulary and object. A write that was planned from one state compares them with
/// the state it is about to change.
pub fn report_records(snap: &Snapshot, graph: &str) -> sparkles::Result<BTreeSet<[String; 3]>> {
    let mut out = BTreeSet::new();
    let Some(graph) = snap.lookup_iri(graph) else {
        return Ok(out);
    };
    let text = |id: Id| snap.term(id).map(|t| t.to_string()).unwrap_or_default();
    for p in ["level", "report", "status"] {
        for [s, _, o, g] in with_predicate(snap, &gr(p))? {
            if g == graph {
                out.insert([text(s), p.to_string(), text(o)]);
            }
        }
    }
    Ok(out)
}

/// [`selected`] for a reader that holds no snapshot, such as one of an evidence view.
/// `rows` answers a query of one variable over everything that reader's state holds.
pub fn selected_from(
    st: &AppState,
    ds: &Dataset,
    rows: impl FnOnce(&str) -> sparkles::Result<Vec<String>>,
) -> GraphragSettings {
    let mut s = live(st, ds).select(None).unwrap_or_default();
    if s.identity.graph_conflict.is_none() {
        let q = format!(
            "SELECT DISTINCT ?o WHERE {{ GRAPH <{graph}> {{ {{ ?x <{owner}> ?o }} UNION {{ ?x <{d}>|<{status}>|<{level}> ?v FILTER NOT EXISTS {{ ?x <{owner}> ?any }} BIND(\"{default}\" AS ?o) }} }} }}",
            graph = s.reports_graph,
            owner = owner_predicate(),
            d = gr("disclosure"),
            status = gr("status"),
            level = gr("level"),
            default = default_id(),
        );
        let owners = rows(&q).map(BTreeSet::from_iter);
        s.identity.graph_conflict = conflict_of(&s, owners.as_ref());
        s.enabled &= s.identity.graph_conflict.is_none();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Declared, GRAPHRAG, resolve};

    fn entry(principal: &str, graph: &str) -> Value {
        json!({
            "principal": principal,
            "projection": { "graphs": ["urn:g"] },
            "reportsGraph": format!("urn:x-sparkles:graphrag:{graph}"),
        })
    }

    fn two() -> Value {
        json!({
            "defaultConfiguration": "shared",
            "budget": { "tokensPerDay": 1000 },
            "configurations": {
                "shared": entry("suppliers", "shared"),
                "internal": entry("staff", "internal"),
            }
        })
    }

    fn parse(v: Value) -> Result<Document, String> {
        let d: Document = serde_json::from_value(v).map_err(|e| e.to_string())?;
        d.check().map(|_| d)
    }

    #[test]
    fn the_single_form_is_one_configuration_named_default() {
        let v = json!({ "enabled": true, "principal": "p", "projection": { "graphs": ["urn:g"] } });
        let d = parse(v.clone()).unwrap();
        assert!(!d.is_named());
        let s = d.select(None).unwrap();
        assert_eq!(s.identity.name, "default");
        assert_eq!(s.identity.id, default_id());
        assert!(!s.identity.is_named());
        assert_eq!(d.select(Some("default")).unwrap(), s);
        assert!(d.select(Some("other")).is_none());
        // it serializes exactly as the settings did before configurations were named
        let s: GraphragSettings = serde_json::from_value(v).unwrap();
        assert_eq!(
            serde_json::to_value(&d).unwrap(),
            serde_json::to_value(&s).unwrap()
        );
    }

    /// The owners of the snapshot can be read here, so only the outcome of the one failed
    /// read can mark the configuration.
    #[test]
    fn one_failed_read_of_the_owners_decides_the_conflict_and_its_cause() {
        let store = sparkles::store::Store::in_memory(Default::default());
        let graph = GraphragSettings::default().reports_graph;
        sparkles::sparql::update::update(
            &store,
            &format!(
                "INSERT DATA {{ GRAPH <{graph}> {{ <urn:r> <{}> \"unreviewed\" }} }}",
                gr("status")
            ),
            &Default::default(),
        )
        .unwrap();
        let snap = store.snapshot();
        let doc = |enabled: bool| {
            parse(json!({
                "enabled": enabled,
                "principal": "p",
                "projection": { "graphs": ["urn:g"] },
            }))
            .unwrap()
        };
        let fail = |_: &Snapshot| Err(sparkles::Error::invalid("a transient failure"));

        let s = doc(true).with_conflicts(&snap).select(None).unwrap();
        assert!(s.enabled && !s.identity.reports_unreadable);
        assert_eq!(s.identity.graph_conflict, None);

        let s = doc(true)
            .with_conflicts_from(&snap, fail)
            .select(None)
            .unwrap();
        assert!(!s.enabled);
        assert!(s.identity.reports_unreadable);
        let why = s.identity.graph_conflict.unwrap();
        assert!(why.contains("a transient failure"), "{why}");

        // a configuration that is off stays off for its own reason
        let s = doc(false)
            .with_conflicts_from(&snap, fail)
            .select(None)
            .unwrap();
        assert!(!s.enabled && !s.identity.reports_unreadable);
    }

    #[test]
    fn the_default_is_explicit_and_never_replaced() {
        let d = parse(two()).unwrap();
        assert_eq!(d.select(None).unwrap().principal, "suppliers");
        assert_eq!(d.select(Some("internal")).unwrap().principal, "staff");
        assert!(d.select(Some("absent")).is_none());
        for default in [Value::Null, json!("absent"), json!(3)] {
            let mut v = two();
            v["defaultConfiguration"] = default;
            assert!(parse(v).is_err());
        }
        let mut v = two();
        v["configurations"]["shared"]["enabled"] = false.into();
        assert!(parse(v).unwrap_err().contains("not enabled"));
        assert!(parse(json!({ "defaultConfiguration": "shared" })).is_err());
    }

    #[test]
    fn a_rename_keeps_the_identity_and_an_edit_changes_the_revision() {
        let d = parse(two()).unwrap();
        let old = d.select(Some("internal")).unwrap();
        let mut v = serde_json::to_value(&d).unwrap();
        let e = v["configurations"]
            .as_object_mut()
            .unwrap()
            .remove("internal")
            .unwrap();
        v["configurations"]["staff"] = e;
        let renamed = parse(v.clone()).unwrap();
        let new = renamed.by_id(old.identity.id).unwrap();
        assert_eq!(new.identity.name, "staff");
        assert_eq!(new.identity.revision, old.identity.revision);
        assert_eq!(new, old, "a run started before the rename goes on");
        v["configurations"]["staff"]["language"] = "de".into();
        let edited = parse(v).unwrap().by_id(old.identity.id).unwrap();
        assert_ne!(edited.identity.revision, old.identity.revision);
        assert_ne!(edited, old);
    }

    #[test]
    fn an_empty_named_form_is_refused() {
        for v in [
            json!({ "configurations": {} }),
            json!({ "configurations": {}, "enabled": true, "principal": "p" }),
            json!({ "defaultConfiguration": {} }),
        ] {
            assert!(is_named_form(&v), "{v}");
            assert!(parse(v).is_err());
        }
        assert!(!is_named_form(&json!({ "configurations": null })));
        let layer = json!({ "configurations": {} });
        let r = resolve(
            &GRAPHRAG,
            &Declared::default(),
            "org",
            layer,
            Providers::Unchecked,
        );
        assert!(r.status.is_err());
    }

    #[test]
    fn aliased_outputs_and_identities_are_refused() {
        let mut v = two();
        v["configurations"]["internal"]["reportsGraph"] = "urn:x-sparkles:graphrag:shared".into();
        assert!(parse(v).unwrap_err().starts_with(REPORT_GRAPH_CONFLICT));
        let mut v = two();
        v["configurations"]["internal"]["id"] = json!(derived_id("shared"));
        assert!(parse(v).unwrap_err().contains("same id"));
        let mut v = two();
        v["configurations"]["internal"]["refresh"] = json!({ "mode": "auto" });
        assert!(parse(v).unwrap_err().contains("default configuration only"));
        let mut v = two();
        v["configurations"]["a b"] = entry("p", "ab");
        assert!(parse(v).unwrap_err().contains("not a name"));
    }

    #[test]
    fn single_form_members_do_not_mix_with_configurations() {
        let mut v = two();
        v["principal"] = "reports".into();
        assert!(parse(v).unwrap_err().contains("principal"));
        let mut v = two();
        v["surprise"] = 1.into();
        assert!(parse(v).is_err());
        // the built-in defaults below a runtime layer do
        let r = resolve(
            &GRAPHRAG,
            &Declared::default(),
            "org",
            two(),
            Providers::Unchecked,
        );
        r.status.clone().unwrap();
        assert!(r.effective.get("principal").is_none());
        assert_eq!(
            r.effective["configurations"]["shared"]["id"],
            json!(derived_id("shared"))
        );
    }

    #[test]
    fn a_single_form_lock_refuses_the_named_form() {
        let declared = Declared::parse(
            &json!({ "defaults": { "graphrag": { "enabled": false }, "locked": ["graphrag.enabled"] } })
                .to_string(),
            Providers::Unchecked,
        )
        .unwrap();
        let r = resolve(&GRAPHRAG, &declared, "org", two(), Providers::Unchecked);
        assert!(r.status.unwrap_err().contains("enabled"));
        assert_eq!(r.effective["enabled"], false);
        assert!(r.effective.get("configurations").is_none());
        // a lock of the dataset's cap binds both forms
        let declared = Declared::parse(
            &json!({ "defaults": { "graphrag": { "budget": { "tokensPerDay": 7 } },
                                   "locked": ["graphrag.budget.tokensPerDay"] } })
            .to_string(),
            Providers::Unchecked,
        )
        .unwrap();
        let r = resolve(&GRAPHRAG, &declared, "org", two(), Providers::Unchecked);
        r.status.clone().unwrap();
        let s = r.typed::<Document>("org").select(None).unwrap();
        assert_eq!(s.identity.dataset_tokens_per_day, Some(7));
    }

    #[test]
    fn the_dataset_budget_bounds_every_configuration() {
        let mut v = two();
        v["budget"] = json!({ "tokensPerDay": 9, "tokensPerBuild": 5, "providerCounting": false,
                              "byteBound": { "openai": { "perRequest": 4096 } } });
        v["configurations"]["internal"]["budget"] =
            json!({ "tokensPerDay": 8, "tokensPerBuild": 3 });
        let d = parse(v).unwrap();
        let shared = d.select(None).unwrap();
        assert_eq!(shared.budget.tokens_per_build, 5);
        assert_eq!(shared.identity.dataset_tokens_per_day, Some(9));
        assert!(!shared.budget.provider_counting);
        assert_eq!(shared.budget.byte_bound_of("openai").per_request, 4096);
        let internal = d.select(Some("internal")).unwrap();
        assert_eq!(internal.budget.tokens_per_build, 3);
        assert_eq!(internal.budget.tokens_per_day, 8);
    }

    #[test]
    fn migration_keeps_the_identity_and_the_cap() {
        let d = parse(json!({
            "enabled": true, "principal": "p", "projection": { "graphs": ["urn:g"] },
            "budget": { "tokensPerDay": 77 }
        }))
        .unwrap();
        let old = d.select(None).unwrap();
        let m = d.migrated().unwrap();
        m.check().unwrap();
        assert!(m.migrated().is_none());
        let new = m.select(None).unwrap();
        assert_eq!(new.identity.id, old.identity.id);
        assert_eq!(new.identity.name, "default");
        assert_eq!(new.identity.revision, old.identity.revision);
        assert_eq!(new.identity.dataset_tokens_per_day, Some(77));
        assert_eq!(new.reports_graph, old.reports_graph);
        let back: Document = serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
        assert_eq!(back, m);
    }
}
