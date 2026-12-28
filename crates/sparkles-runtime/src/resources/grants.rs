//! Who sees and changes the resource catalog (spec C30, phase 3B).
//!
//! `source-grants.json` lists grants of a tier over one resource id, an id prefix or
//! every resource. There are no deny rules: the tier of a caller for an id is the highest
//! among the grants that match both, and without a match the resource is hidden. Server
//! administrators always have [`Tier::ReadWrite`]. A missing file means that only they
//! see the catalog. A file of an unknown format, or one that does not parse, hides the
//! catalog from everyone else and is replaced only by an administrator's `PUT`.
//!
//! The server reads the file once, when it opens. [`Store::replace`] is the only change,
//! and its caller holds the access generation's update guard, so no decision mixes two
//! states of the file.

use super::{CatalogFile, Error, Pin, Resource, ResourceInput, Result, VersionInput, invalid};
use crate::auth::{Endpoint, Level, Principal, ServerPerm};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The grants' file in the data directory.
pub const FILE: &str = "source-grants.json";
/// The most grants of one server.
pub const MAX_GRANTS: usize = 10_000;
const MAX_FILE_BYTES: u64 = 8 << 20;
const MAX_SUBJECT: usize = 320;

/// What a grant allows. A caller without a tier for a resource does not see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    ReadOnly,
    ReadWrite,
}

/// One grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    /// `user:NAME`, `oidc:NAME`, `proxy:NAME`, `cert:NAME`, `token:ID`, `role:NAME`,
    /// `group:NAME` or `anonymous`
    pub subject: String,
    /// a resource id, an id prefix followed by `*`, or `*`
    pub scope: String,
    pub tier: Tier,
}

fn covers(scope: &str, id: &str) -> bool {
    match scope.strip_suffix('*') {
        Some(prefix) => id.starts_with(prefix),
        None => scope == id,
    }
}

impl Grant {
    fn check(&self) -> Result<()> {
        let subject = self.subject == "anonymous"
            || self.subject.split_once(':').is_some_and(|(kind, name)| {
                matches!(
                    kind,
                    "user" | "oidc" | "proxy" | "cert" | "token" | "role" | "group"
                ) && !name.is_empty()
                    && self.subject.len() <= MAX_SUBJECT
                    && !name.chars().any(char::is_control)
            });
        if !subject {
            return Err(invalid(format!(
                "subject: {:?} is not user:, oidc:, proxy:, cert:, token:, role: or group: with a name, or anonymous",
                self.subject
            )));
        }
        let scope = self.scope == "*"
            || super::valid_id(self.scope.strip_suffix('*').unwrap_or(&self.scope));
        if !scope {
            return Err(invalid(format!(
                "scope: {:?} is not a resource id, an id prefix followed by '*', or '*'",
                self.scope
            )));
        }
        Ok(())
    }
}

/// The file, without its format.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    pub grants: Vec<Grant>,
}

impl Grants {
    pub fn check(&self) -> Result<()> {
        if self.grants.len() > MAX_GRANTS {
            return Err(Error::Limit(format!(
                "{} source grants are more than the {MAX_GRANTS} allowed",
                self.grants.len()
            )));
        }
        let mut seen = BTreeSet::new();
        for g in &self.grants {
            g.check()?;
            if !seen.insert((&g.subject, &g.scope)) {
                return Err(invalid(format!(
                    "{} has two grants for the scope {}",
                    g.subject, g.scope
                )));
            }
        }
        Ok(())
    }

    /// The entity tag of the grants' JSON.
    pub fn etag(&self) -> String {
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        format!("\"{}\"", &super::recipe::hash(&bytes)[..24])
    }
}

type State = std::result::Result<Grants, String>;

/// The grants of a server: its file, or memory without a data directory.
pub struct Store {
    path: Option<PathBuf>,
    state: RwLock<Arc<State>>,
}

impl Store {
    pub fn open(dir: &Path) -> Store {
        let path = (!dir.as_os_str().is_empty()).then(|| dir.join(FILE));
        let state = path.as_deref().map_or_else(|| Ok(Grants::default()), load);
        if let Err(reason) = &state {
            tracing::error!(
                target: "sparkles::resources",
                reason,
                "the source grants cannot be read, so only server administrators see the catalog"
            );
        }
        Store {
            path,
            state: RwLock::new(Arc::new(state)),
        }
    }

    /// The grants, or why the file does not give any.
    pub fn read(&self) -> Result<Grants> {
        match &**self.state.read() {
            Ok(g) => Ok(g.clone()),
            Err(reason) => Err(Error::Unreadable(reason.clone())),
        }
    }

    /// Replace every grant, also when the file could not be read. The caller holds the
    /// access generation's update guard.
    pub fn replace(&self, grants: Grants, if_match: Option<&str>) -> Result<Grants> {
        grants.check()?;
        let mut state = self.state.write();
        if let Some(tags) = if_match
            && !match &**state {
                Ok(now) => tags
                    .split(',')
                    .any(|t| t.trim() == "*" || t.trim() == now.etag()),
                Err(_) => false,
            }
        {
            return Err(Error::Precondition(
                "the source grants have changed; read them again".into(),
            ));
        }
        if let Some(path) = &self.path {
            let bytes = sparkles::formats::settings_to_vec_at(FILE, &grants, 1)
                .map_err(|e| Error::Io(e.to_string()))?;
            sparkles::fsutil::write_atomic(path, &bytes)
                .map_err(|e| Error::Io(format!("writing {}: {e}", path.display())))?;
        }
        *state = Arc::new(Ok(grants.clone()));
        Ok(grants)
    }

    /// What `p` may do with each resource. This is the one decision that HTTP, MCP and
    /// the loader share.
    pub fn view(&self, p: &Principal) -> View {
        if p.has(ServerPerm::ServerAdmin) {
            return View::admin();
        }
        let state = self.state.read().clone();
        let scopes = match &*state {
            Ok(file) if !file.grants.is_empty() => {
                let subjects = p.grant_subjects();
                file.grants
                    .iter()
                    .filter(|g| subjects.contains(&g.subject))
                    .map(|g| (g.scope.clone(), g.tier))
                    .collect()
            }
            _ => Vec::new(),
        };
        View {
            principal: Some(p.clone()),
            scopes,
        }
    }
}

fn load(path: &Path) -> State {
    let named = |e: String| format!("{}: {e}", path.display());
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Grants::default()),
        Err(e) => return Err(named(e.to_string())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| named(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(named(format!("larger than {MAX_FILE_BYTES} bytes")));
    }
    let mut raw: Value = serde_json::from_slice(&bytes).map_err(|e| named(e.to_string()))?;
    sparkles::formats::check_settings(FILE, &raw).map_err(|e| named(e.to_string()))?;
    if let Some(o) = raw.as_object_mut() {
        o.remove("format");
    }
    let grants: Grants = serde_json::from_value(raw).map_err(|e| named(e.to_string()))?;
    grants.check().map_err(|e| named(super::message(&e)))?;
    Ok(grants)
}

/// What one caller may do with the catalog.
#[derive(Clone, Debug)]
pub struct View {
    /// `None` for a server administrator, whom nothing limits
    principal: Option<Principal>,
    scopes: Vec<(String, Tier)>,
}

impl View {
    pub fn admin() -> View {
        View {
            principal: None,
            scopes: Vec::new(),
        }
    }

    pub fn is_admin(&self) -> bool {
        self.principal.is_none()
    }

    /// The caller's tier for `id`, whether or not the catalog holds it. `None` is hidden.
    pub fn tier(&self, id: &str) -> Option<Tier> {
        if self.is_admin() {
            return Some(Tier::ReadWrite);
        }
        self.scopes
            .iter()
            .filter(|(scope, _)| covers(scope, id))
            .map(|(_, tier)| *tier)
            .max()
    }

    pub fn sees(&self, id: &str) -> bool {
        self.tier(id).is_some()
    }

    pub fn writes(&self, id: &str) -> bool {
        self.tier(id) == Some(Tier::ReadWrite)
    }

    /// The highest tier the caller has for any id.
    pub fn highest(&self) -> Option<Tier> {
        if self.is_admin() {
            return Some(Tier::ReadWrite);
        }
        self.scopes.iter().map(|(_, tier)| *tier).max()
    }

    /// Refuse a caller without any tier. The answer does not depend on the catalog.
    pub fn entered(&self) -> Result<()> {
        if self.highest().is_some() {
            Ok(())
        } else {
            Err(Error::NotFound(
                "no-such-resource",
                "the server shows this caller no resource catalog".into(),
            ))
        }
    }

    /// Refuse a caller that no tier lets register or change anything.
    pub fn enters_writing(&self) -> Result<()> {
        self.entered()?;
        if self.highest() == Some(Tier::ReadWrite) {
            Ok(())
        } else {
            Err(Error::Forbidden(
                "this needs a read-write catalog grant".into(),
            ))
        }
    }

    /// Refuse a hidden id as one that does not exist, before the catalog is read.
    pub fn reads(&self, id: &str) -> Result<()> {
        if self.sees(id) {
            Ok(())
        } else {
            Err(super::no_such(id))
        }
    }

    /// Refuse a hidden id as one that does not exist, and a change below read-write.
    pub fn changes(&self, id: &str) -> Result<()> {
        self.reads(id)?;
        if self.writes(id) {
            Ok(())
        } else {
            Err(Error::Forbidden(format!(
                "changing or loading {id} needs a read-write catalog grant"
            )))
        }
    }

    /// Whether the caller may create a resource `id`. The refusal is one answer for an id
    /// that is taken, hidden or free.
    pub fn creates(&self, id: &str) -> Result<()> {
        if self.writes(id) {
            Ok(())
        } else {
            Err(Error::Forbidden(
                "creating a resource needs a read-write catalog grant for its id".into(),
            ))
        }
    }

    /// The id scopes in which the caller may create resources.
    pub fn creation_scopes(&self) -> Vec<&str> {
        if self.is_admin() {
            return vec!["*"];
        }
        let mut out: Vec<&str> = self
            .scopes
            .iter()
            .filter(|(_, tier)| *tier == Tier::ReadWrite)
            .map(|(scope, _)| scope.as_str())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether the caller may know of the dataset `name`.
    pub fn reads_dataset(&self, name: &str) -> bool {
        self.principal
            .as_ref()
            .is_none_or(|p| p.can(name, Level::Read))
    }

    /// Whether the caller may know that the dataset `name` holds the graph `graph`, since
    /// its grants show it the graph through queries, Graph Store reads or the dataset's
    /// description. A grant can cover one of these endpoints alone. The licence of a graph
    /// applies to a caller who reads it through any of them.
    pub fn reads_graph(&self, name: &str, graph: &str) -> bool {
        self.principal.as_ref().is_none_or(|p| {
            [
                Endpoint::Query,
                Endpoint::GspR,
                Endpoint::GspRw,
                Endpoint::Info,
            ]
            .into_iter()
            .any(|e| {
                p.can_at(name, e, Level::Read)
                    && p.view(name, e)
                        .is_none_or(|v| v.read.allows_named_iri(graph))
            })
        })
    }

    fn writes_dataset(&self, name: &str) -> bool {
        self.principal
            .as_ref()
            .is_none_or(|p| p.can(name, Level::Write))
    }

    /// The catalog without the resources that are hidden from the caller. Lookups in it
    /// answer as if those resources did not exist.
    pub fn catalog(&self, mut c: CatalogFile) -> CatalogFile {
        if !self.is_admin() {
            c.resources.retain(|r| self.sees(&r.id));
        }
        c
    }

    /// Refuse to expand a version whose references leave the caller's grants. The answer
    /// names no hidden resource. `c` is the whole catalog, and a root that it does not
    /// hold is left to the lookup that follows.
    pub fn closed(&self, c: &CatalogFile, root: &Pin) -> Result<()> {
        if self.is_admin() {
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        let mut todo = vec![root];
        while let Some(pin) = todo.pop() {
            if !seen.insert(pin) {
                continue;
            }
            if pin != root && !self.sees(&pin.resource) {
                return Err(Error::Conflict(
                    "hidden-dependency",
                    format!(
                        "{} {} depends on a resource outside the caller's catalog grants",
                        root.resource, root.version
                    ),
                ));
            }
            if let Some(v) = super::find(c, &pin.resource).and_then(|r| r.version(&pin.version)) {
                todo.extend(Resource::pins(v));
            }
        }
        Ok(())
    }

    /// Remove what the caller may not know from a record it sees: references to hidden
    /// resources and to datasets and graphs that it may not read.
    pub fn redact(&self, r: &mut Resource) {
        if self.is_admin() {
            return;
        }
        r.input
            .graphs
            .retain(|l| self.reads_graph(&l.dataset, &l.graph));
        if let Some(d) = &r.input.dataset {
            for v in &mut r.versions {
                v.input.graphs.retain(|g| self.reads_graph(d, &g.graph));
            }
        }
        if r.input
            .dataset
            .as_deref()
            .is_some_and(|d| !self.reads_dataset(d))
        {
            r.input.dataset = None;
        }
        for v in &mut r.versions {
            v.input.imports.retain(|p| self.sees(&p.resource));
            for g in &mut v.input.graphs {
                g.sources.retain(|p| self.sees(&p.resource));
            }
        }
    }

    /// Keep the members of `old` that [`redact`](Self::redact) hid from the caller, so
    /// that writing back what it read removes nothing unseen.
    pub fn keep_unseen(&self, old: &ResourceInput, new: &mut ResourceInput) {
        if self.is_admin() {
            return;
        }
        for l in &old.graphs {
            if !self.reads_graph(&l.dataset, &l.graph) && !new.graphs.contains(l) {
                new.graphs.push(l.clone());
            }
        }
        if new.dataset.is_none()
            && let Some(d) = &old.dataset
            && !self.reads_dataset(d)
        {
            new.dataset = Some(d.clone());
        }
    }

    /// A record that names a dataset changes that dataset's published vocabularies and
    /// the licence checks of its exports, so a new name needs write access to it. The
    /// refusal does not say whether the dataset exists.
    pub fn names_datasets(&self, old: Option<&ResourceInput>, new: &ResourceInput) -> Result<()> {
        let added = new
            .graphs
            .iter()
            .filter(|l| !old.is_some_and(|o| o.graphs.contains(l)))
            .map(|l| &l.dataset)
            .chain(
                new.dataset
                    .iter()
                    .filter(|d| old.and_then(|o| o.dataset.as_ref()) != Some(*d)),
            );
        for name in added {
            if !self.writes_dataset(name) {
                return Err(Error::Forbidden(format!(
                    "naming the dataset {name} in a resource needs write access to it"
                )));
            }
        }
        Ok(())
    }

    /// Only a server administrator registers a distribution that the server reads with
    /// its own authority: a file, an S3 object or a URL with a provisioned credential.
    pub fn registers(&self, data: Option<&Path>, v: &VersionInput) -> Result<()> {
        if self.is_admin() {
            return Ok(());
        }
        for d in &v.distributions {
            let open = url::Url::parse(&d.url).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.username().is_empty()
                    && u.password().is_none()
            }) && !data.is_some_and(|dir| super::load::has_credential(dir, &d.url));
            if !open {
                return Err(Error::Forbidden(
                    "registering a distribution other than public HTTP or HTTPS needs server admin"
                        .into(),
                ));
            }
        }
        Ok(())
    }

    /// The record as the caller sees it, with its tier and the actions it may take now.
    pub fn record(&self, r: &Resource, read_only: bool) -> Value {
        let mut shown = r.clone();
        self.redact(&mut shown);
        let mut v = json!(shown);
        v["access"] = json!({
            "tier": self.tier(&r.id),
            "actions": self.actions(r, read_only),
        });
        v
    }

    /// The actions of a record. Read-only server mode and unaccepted terms remove actions
    /// and leave the tier as it is.
    fn actions(&self, r: &Resource, read_only: bool) -> Vec<&'static str> {
        if read_only || !self.writes(&r.id) {
            return Vec::new();
        }
        let mut out = vec!["edit", "delete", "add-version", "schedule"];
        if !r.restricted() || r.accepted() {
            out.push("check");
        }
        if r.versions.is_empty() {
            return out;
        }
        out.push("remove-version");
        if r.restricted() && self.is_admin() {
            out.push(if r.accepted() {
                "withdraw-terms"
            } else {
                "accept-terms"
            });
        }
        if r.versions.iter().any(|v| v.retired.is_none()) {
            out.push("retire");
            if !r.restricted() || r.accepted() {
                out.push("fetch");
                if r.input.kind != super::Kind::Dataset {
                    out.extend(["load", "mirror"]);
                }
            }
        }
        out
    }

    /// An error of a check over the whole catalog, without the names of hidden resources
    /// or figures that count them. `visible` is the result of the same check over the
    /// resources that the caller sees.
    pub(super) fn veil(&self, whole: Error, visible: Result<()>) -> Error {
        match (whole, visible) {
            (Error::Conflict(code, _), Err(Error::Conflict(seen, m))) if code == seen => {
                Error::Conflict(code, m)
            }
            (Error::Conflict(code, _), _) => Error::Conflict(
                code,
                "a resource outside the caller's catalog grants holds this namespace, prefix or version IRI".into(),
            ),
            // the caller's own references were checked against what it sees
            (Error::NotFound(..), _) => Error::Conflict(
                "resource-in-use",
                "a resource outside the caller's catalog grants references it".into(),
            ),
            (Error::Limit(_), Err(Error::Limit(m))) => Error::Limit(m),
            (Error::Limit(_), _) => full(),
            (e, _) => e,
        }
    }
}

pub(super) fn full() -> Error {
    Error::Limit("the catalog has reached its size limit".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Access, Grants as Rights, Kind, Scheme, Scope};

    fn grant(subject: &str, scope: &str, tier: Tier) -> Grant {
        Grant {
            subject: subject.into(),
            scope: scope.into(),
            tier,
        }
    }

    fn user(name: &str, roles: &[&str]) -> Principal {
        let rights = Rights {
            roles: roles.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        };
        Principal::new(Kind::User, name, Scheme::Basic, Access::of(rights))
    }

    fn store(grants: Vec<Grant>) -> Store {
        let s = Store::open(Path::new(""));
        s.replace(Grants { grants }, None).unwrap();
        s
    }

    #[test]
    fn the_highest_matching_grant_decides_and_the_default_is_hidden() {
        use Tier::{ReadOnly, ReadWrite};
        let s = store(vec![
            grant("user:bob", "obo-*", ReadOnly),
            grant("role:curators", "obo-chebi", ReadWrite),
            grant("anonymous", "open", ReadOnly),
        ]);
        let bob = s.view(&user("bob", &["curators"]));
        assert_eq!(bob.tier("obo-go"), Some(ReadOnly));
        assert_eq!(bob.tier("obo-chebi"), Some(ReadWrite));
        assert_eq!(bob.tier("obo"), None);
        assert_eq!(bob.tier("open"), None);
        assert_eq!(bob.creation_scopes(), ["obo-chebi"]);
        let eve = s.view(&user("eve", &[]));
        assert_eq!((eve.tier("obo-go"), eve.highest()), (None, None));
        assert!(matches!(eve.entered(), Err(Error::NotFound(..))));
        let local = s.view(&Principal::local());
        assert!(local.is_admin() && local.writes("anything"));
    }

    #[test]
    fn a_bounded_token_keeps_only_the_grants_to_itself() {
        let s = store(vec![
            grant("user:bob", "*", Tier::ReadWrite),
            grant("token:tok_1", "open", Tier::ReadOnly),
        ]);
        let token = |server: &[&str]| {
            let mut access = Access::of(Rights::default());
            access.scopes.push(Scope {
                datasets: Default::default(),
                server: server.iter().map(|s| s.to_string()).collect(),
            });
            Principal::new(Kind::Token, "tok_1", Scheme::Bearer, access).with_info(
                crate::auth::PrincipalInfo {
                    owner: Some(crate::auth::Identity {
                        kind: Kind::User,
                        name: "bob".into(),
                        groups: Vec::new(),
                        display_name: None,
                    }),
                    ..Default::default()
                },
            )
        };
        let narrow = s.view(&token(&["metrics"]));
        assert_eq!(narrow.tier("open"), Some(Tier::ReadOnly));
        assert_eq!(narrow.tier("other"), None);
        assert_eq!(s.view(&token(&["*"])).tier("other"), Some(Tier::ReadWrite));
    }

    #[test]
    fn an_unknown_format_hides_the_catalog_and_stays_as_it_is() {
        for text in [
            r#"{"format": 2, "grants": []}"#,
            r#"{"format": 1, "grants": [{"subject": "user:bob", "scope": "*", "tier": "owner"}]}"#,
            "not json",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(FILE);
            std::fs::write(&path, text).unwrap();
            let s = Store::open(dir.path());
            assert!(matches!(s.read(), Err(Error::Unreadable(_))), "{text}");
            assert_eq!(s.view(&user("bob", &[])).highest(), None);
            assert!(s.view(&Principal::local()).is_admin());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            let repaired = Grants {
                grants: vec![grant("user:bob", "*", Tier::ReadOnly)],
            };
            s.replace(repaired.clone(), None).unwrap();
            assert_eq!(Store::open(dir.path()).read().unwrap(), repaired);
        }
    }

    #[test]
    fn malformed_grants_are_refused() {
        for (subject, scope) in [
            ("bob", "*"),
            ("user:", "*"),
            ("robot:x", "*"),
            ("user:bob", ""),
            ("user:bob", "a*b"),
            ("user:bob", "-*"),
        ] {
            let g = Grants {
                grants: vec![grant(subject, scope, Tier::ReadOnly)],
            };
            assert!(g.check().is_err(), "{subject} {scope}");
        }
        let twice = Grants {
            grants: vec![
                grant("user:bob", "x", Tier::ReadOnly),
                grant("user:bob", "x", Tier::ReadWrite),
            ],
        };
        assert!(twice.check().is_err());
    }
}
