//! Server-wide settings (spec C19 §11): the layers of every server-wide kind and the
//! `models` kind.
//!
//! The effective model configuration is C18's built-in defaults, then the declared
//! configuration of `--model-config`, then the runtime layer in `<dataDir>/models.json`,
//! merged as RFC 7396 says, with the fields that the settings file's `server.locked`
//! names taken from the declared layer. Providers merge member by member, a runtime
//! `null` removes a declared provider, and each role list is one field. The effective
//! object is checked as `--model-config` is, and the configuration built from it is the
//! one [`AppState::models`] serves. A change swaps it, so requests that start after it
//! use it and requests in flight keep theirs.
//!
//! A secret's runtime value ([`super::secrets`]) takes the place of its `--model-secret`
//! source unless `server.locked` names `secrets.NAME`.

use super::http::{Op, Write, if_match, op_of, plan};
use super::merge::path_string;
use super::switches::{Forced, Positions};
use super::{Declared, Kind, Providers, Resolved, Scope, read_file, resolve_layers};
use crate::http::{ApiResult, err, errors::blocking_live};
use crate::models::{ModelArgs, Models, ModelsConfig, PROVIDER_MEMBERS, Role, TLS_MEMBERS};
use crate::state::AppState;
use axum::http::{HeaderMap, StatusCode};
use serde_json::{Map, Value, json};
use sparkles::vector::embed::SecretSource;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The runtime layer of `models`, in the data directory.
pub const MODELS_FILE: &str = "models.json";

pub static MODELS: Kind = Kind {
    name: "models",
    scope: Scope::Server,
    file: MODELS_FILE,
    members: &["enabled", "providers", "roles", "routing"],
    removable: &["providers"],
    shared: false,
    defaults: models_defaults,
    normalize: models_normalize,
    check: models_check,
};

/// C18's built-in defaults: no provider and no role list.
fn models_defaults() -> Value {
    json!({ "providers": {}, "roles": {} })
}

/// The effective object is kept as JSON: serde's form of the configuration would add
/// every member a provider leaves out.
fn models_normalize(v: &Value) -> Result<Value, String> {
    ModelsConfig::from_value(v)
        .map(|_| v.clone())
        .map_err(|e| format!("{e:#}"))
}

fn models_check(v: &Value, _: Providers) -> Result<(), String> {
    ModelsConfig::from_value(v)
        .map(|_| ())
        .map_err(|e| format!("{e:#}"))
}

const ROUTING_MEMBERS: &[&str] = &["complexityThreshold", "exampleScore"];

/// The form of a field of `server.locked` after its root (§11.1): a member of `models`,
/// a provider or one of its members, a role list, a routing setting, or a secret's name.
pub fn check_lock(root: &str, p: &[String]) -> Result<(), String> {
    match root {
        "secrets" => {
            if p.len() != 1 {
                return Err("a secret is locked by its name, such as secrets.anthropic".into());
            }
            crate::models::check_secret_name(&p[0])
        }
        "notifications" => crate::notify::config::check_lock(p),
        "connections" => super::connections::check_lock(p),
        "outbound" => super::switches::check_lock(p),
        "registries" => crate::resources::harvest::registry::check_lock(p),
        _ => {
            let top = p[0].as_str();
            if !MODELS.members.contains(&top) {
                return Err(format!(
                    "models has no member {top:?}; use {}",
                    MODELS.members.join(", ")
                ));
            }
            match top {
                "enabled" if p.len() > 1 => {
                    return Err("models.enabled is one field".into());
                }
                "enabled" => {}
                "providers" => {
                    if let Some(m) = p.get(2)
                        && !PROVIDER_MEMBERS.contains(&m.as_str())
                    {
                        return Err(format!("a provider has no member {m:?}"));
                    }
                    if p.get(2).is_some_and(|m| m == "tls")
                        && let Some(t) = p.get(3)
                    {
                        if !TLS_MEMBERS.contains(&t.as_str()) {
                            return Err(format!(
                                "tls has no member {t:?}; use {}",
                                TLS_MEMBERS.join(", ")
                            ));
                        }
                        if p.len() > 4 {
                            return Err(format!(
                                "tls.{t} is one field, such as models.providers.NAME.tls.{t}"
                            ));
                        }
                    }
                }
                "roles" => {
                    if let Some(r) = p.get(1)
                        && Role::parse(r).is_none()
                    {
                        return Err(format!("no role named {r:?}"));
                    }
                    if p.len() > 2 {
                        return Err("a role list is one field, such as models.roles.draft".into());
                    }
                }
                _ => {
                    if let Some(m) = p.get(1)
                        && !ROUTING_MEMBERS.contains(&m.as_str())
                    {
                        return Err(format!("routing has no member {m:?}"));
                    }
                }
            }
            Ok(())
        }
    }
}

/// The locks of `server.locked` that name nothing the model configuration defines: a
/// provider it lacks, which the lock keeps from being added at runtime, and a secret
/// that no provider uses (`sparkles settings check --model-config`).
pub fn lock_warnings(d: &Declared, cfg: &ModelsConfig) -> Vec<String> {
    let mut out = Vec::new();
    for p in d.server_locked(&MODELS) {
        if p.len() >= 2 && p[0] == "providers" && !cfg.providers.contains_key(&p[1]) {
            out.push(format!(
                "server.locked: models.{} names provider {:?}, which the model configuration does not define; the lock keeps it from being added at runtime",
                path_string(&p),
                p[1]
            ));
        }
    }
    let channels: Vec<String> = d
        .server_value(&super::NOTIFICATIONS)
        .map(crate::notify::config::secret_names)
        .unwrap_or_default();
    for name in d.locked_secrets() {
        let used = cfg
            .providers
            .values()
            .any(|p| p.secret_names().any(|s| s == name))
            || channels.iter().any(|c| c == name);
        if !used {
            out.push(format!(
                "server.locked: secrets.{name} names a secret that no provider of the model configuration and no declared notification channel uses"
            ));
        }
    }
    out
}

// ---------------------------------------------------------------- the layers ------

/// One immutable set of server layers. A request keeps this pointer together
/// with the declarations and the model providers built from these values.
#[derive(Clone, Default)]
pub(crate) struct ServerValues {
    declared: Option<Arc<Value>>,
    sources: BTreeMap<String, SecretSource>,
    runtime: BTreeMap<&'static str, Arc<Value>>,
}

#[derive(Default)]
pub struct ServerLayers {
    /// File edits can change effective secret sources without changing either JSON layer.
    secret_revision: std::sync::atomic::AtomicU64,
    values: arc_swap::ArcSwap<ServerValues>,
    /// the data directory (`None`: the runtime layer lives in the process, and no
    /// secret can be stored)
    dir: Option<PathBuf>,
    /// how runtime secret values are kept (`serve --secrets-key`)
    pub sealing: super::secrets::Sealing,
}

impl ServerLayers {
    pub(super) fn secret_edited(&self) {
        self.secret_revision
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Keep the runtime layer and the secrets in the data directory `dir` (none for an
    /// empty path, as in embedded use).
    pub fn set_dir(&mut self, dir: &Path) {
        self.dir = (!dir.as_os_str().is_empty()).then(|| dir.to_path_buf());
    }

    pub(crate) fn live_values(&self) -> Arc<ServerValues> {
        self.values.load_full()
    }

    fn values(&self) -> Arc<ServerValues> {
        crate::reload::request_server_values(self).unwrap_or_else(|| self.live_values())
    }

    /// The sources of `--model-secret`.
    pub fn secret_sources(&self) -> BTreeMap<String, SecretSource> {
        self.values().sources.clone()
    }

    /// The runtime layer of any server kind, empty before the file is read.
    pub fn runtime_of(&self, kind: &Kind) -> Value {
        self.values()
            .runtime
            .get(kind.name)
            .map(|v| v.as_ref().clone())
            .unwrap_or_else(|| Value::Object(Map::new()))
    }

    /// `<dataDir>/secrets`, where runtime values are kept.
    pub fn secrets_dir(&self) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|d| d.join(super::secrets::SECRETS_DIR))
    }

    /// Read `--model-config` and `--model-secret`. The configuration must be valid by
    /// itself, as before the layers existed.
    fn load_declared(
        &self,
        args: &ModelArgs,
        inline: &crate::config::Inline,
    ) -> anyhow::Result<()> {
        let sources = crate::models::parse_secrets(&args.model_secret)?;
        let declared = match (&args.model_config, &inline.models) {
            (None, Some(value)) => {
                ModelsConfig::from_value(value)?;
                Some(value.clone())
            }
            (Some(p), None) => Some(ModelsConfig::load_value(p)?.1),
            (None, None) => None,
            _ => anyhow::bail!("conflicting models declarations"),
        };
        self.values.store(Arc::new(ServerValues {
            declared: declared.map(Arc::new),
            sources,
            ..Default::default()
        }));
        Ok(())
    }

    /// Stage every runtime override before publishing any of them.
    fn load_runtime(&self) -> anyhow::Result<()> {
        use anyhow::Context;
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let mut next = (*self.live_values()).clone();
        for kind in super::SERVER_KINDS {
            let path = dir.join(kind.file);
            let v = match std::fs::read(&path) {
                Ok(b) => read_layer(&path, &b)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            };
            if !v.is_object() {
                anyhow::bail!("{} is not a JSON object", path.display());
            }
            next.runtime.insert(kind.name, Arc::new(v));
        }
        self.values.store(Arc::new(next));
        Ok(())
    }

    /// Called under the server publication lock. Preserve the values held by
    /// admitted requests and publish only after the file operation succeeds.
    fn store_runtime(&self, kind: &'static Kind, v: &Value) -> std::io::Result<()> {
        if let Some(dir) = &self.dir {
            let path = dir.join(kind.file);
            if v.as_object().is_none_or(Map::is_empty) {
                match std::fs::remove_file(&path) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                    _ => {}
                }
            } else {
                let bytes = layer_bytes(&path, v);
                super::secrets::write_atomic(&path, &bytes, 0o644)?;
            }
        }
        let mut next = (*self.live_values()).clone();
        next.runtime.insert(kind.name, Arc::new(v.clone()));
        self.values.store(Arc::new(next));
        Ok(())
    }

    /// Whether anything configures models: `--model-config` or a runtime layer. The
    /// switch `enabled` alone configures none.
    fn configured(&self, runtime: &Value) -> bool {
        let switch = |m: &Map<String, Value>| m.len() == 1 && m.contains_key("enabled");
        let layer = |v: &Value| v.as_object().filter(|m| !switch(m)).cloned();
        self.values().declared.as_deref().and_then(layer).is_some()
            || layer(runtime).is_some_and(|m| !m.is_empty())
    }
}

/// The layers of `models` with the locks of `d`. A declared `enabled: false` is locked,
/// so that no runtime change enables AI features that the operator disabled.
pub(super) fn resolve_models(server: &ServerLayers, d: &Declared, runtime: Value) -> Resolved {
    let values = server.values();
    let forced = json!({ "enabled": false });
    let mut layers: Vec<&Value> = values.declared.as_deref().into_iter().collect();
    if d.ai_disabled {
        layers.push(&forced);
    }
    let mut locked = d.server_locked(&MODELS);
    let field = vec!["enabled".to_string()];
    if layers.last().is_some_and(|v| v["enabled"] == false) && !locked.contains(&field) {
        locked.push(field);
    }
    resolve_layers(&MODELS, &layers, locked, runtime, Providers::Unchecked)
}

/// A server-wide kind other than `models` with the locks of `d`: its built-in defaults,
/// the settings file's `server.<kind>` and its runtime layer (spec C21 §5.2).
pub(super) fn resolve_other(kind: &'static Kind, d: &Declared, runtime: Value) -> Resolved {
    let layers: Vec<&Value> = d.server_value(kind).into_iter().collect();
    resolve_layers(
        kind,
        &layers,
        d.server_locked(kind),
        runtime,
        Providers::Unchecked,
    )
}

/// The layers of the server-wide `kind` with the runtime layer `runtime`.
fn resolve_kind(st: &AppState, kind: &'static Kind, d: &Declared, runtime: Value) -> Resolved {
    if kind.name == MODELS.name {
        resolve_models(&st.settings.server, d, runtime)
    } else {
        resolve_other(kind, d, runtime)
    }
}

/// The server-wide `kind` as it stands, for `GET /api/v1/server/settings/{kind}`.
pub fn resolved_kind(st: &AppState, kind: &'static Kind) -> Resolved {
    resolve_kind(
        st,
        kind,
        &st.settings.declared(),
        st.settings.server.runtime_of(kind),
    )
}

/// The secret sources in force: the declared ones, with each runtime value that `d`
/// does not lock in place of its declared source, and the names of those values.
fn secret_sources(
    layers: &ServerLayers,
    d: &Declared,
) -> (BTreeMap<String, SecretSource>, BTreeSet<String>) {
    let mut sources = layers.secret_sources();
    let mut runtime = BTreeSet::new();
    if let Some(dir) = layers.secrets_dir() {
        for name in super::secrets::stored(&dir).into_keys() {
            if !d.secret_locked(&name) {
                sources.insert(name.clone(), SecretSource::File(dir.join(&name)));
                runtime.insert(name);
            }
        }
    }
    (sources, runtime)
}

/// Build the model configuration of `runtime` with the locks of `d` and serve it. An
/// effective object that is not valid leaves the configuration in force alone.
fn build(st: &AppState, d: &Declared, runtime: Value) -> Result<(), String> {
    st.set_models(candidate(st, &st.settings.server, d, runtime)?);
    Ok(())
}

fn candidate(
    st: &AppState,
    layers: &ServerLayers,
    d: &Declared,
    runtime: Value,
) -> Result<Option<Arc<Models>>, String> {
    if !layers.configured(&runtime) {
        return Ok(None);
    }
    let r = resolve_models(layers, d, runtime);
    r.status?;
    let cfg = ModelsConfig::from_value(&r.effective).map_err(|e| format!("{e:#}"))?;
    let (sources, runtime_secrets) = secret_sources(layers, d);
    let mut m = Models::new(cfg, sources, st.outbound.clone());
    m.set_runtime_secrets(runtime_secrets, st.settings.server.sealing.clone());
    if let Some(old) = st.configured_models() {
        m.inherit(&old);
    }
    Ok(Some(Arc::new(m)))
}

/// Serve the effective model configuration with the locks of `d`.
pub fn apply_with(st: &AppState, d: &Declared) -> Result<(), String> {
    build(st, d, st.settings.server.runtime_of(&MODELS))
}

/// Serve the effective model configuration.
pub fn apply(st: &AppState) -> Result<(), String> {
    apply_with(st, &st.settings.declared())
}

/// Serve the effective configuration, or when it is not valid, the declared one alone:
/// a runtime layer that a change of `--model-config` or of the locks made invalid
/// neither stops the server nor keeps it from starting, and its status reports why.
fn apply_or_declared(st: &AppState, d: &Declared) -> Result<(), String> {
    match apply_with(st, d) {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::error!(
                target: "sparkles::settings::server",
                "the runtime model settings do not apply, the declared configuration is used until they are changed: {e}"
            );
            if st.configured_models().is_none() {
                build(st, d, Value::Object(Map::new()))?;
            }
            Err(e)
        }
    }
}

/// Resolve the same declared and runtime layers as startup without preparing a
/// secrets directory, publishing settings, or opening the catalog.
pub fn preview(
    data: &Path,
    settings: Option<&Path>,
    args: &ModelArgs,
    outbound: sparkles::outbound::OutboundPolicy,
) -> anyhow::Result<Option<Models>> {
    preview_with(data, settings, args, outbound, &Default::default(), false)
}

fn declaration(
    path: Option<&Path>,
    inline: &crate::config::Inline,
) -> anyhow::Result<Option<Declared>> {
    let mut settings = match &inline.settings {
        Some(value) => Some(
            Declared::from_value(value.clone(), Providers::Unchecked)
                .map_err(anyhow::Error::msg)?,
        ),
        None => path
            .map(|p| read_file(p, Providers::Unchecked))
            .transpose()?,
    };
    if let Some(connections) = &inline.connections {
        super::connections::declare(settings.get_or_insert_default(), connections.clone())?;
    }
    if let Some(outbound) = &inline.outbound {
        settings
            .get_or_insert_default()
            .declare_outbound(outbound)?;
    }
    if let Some(sources) = inline.sources.as_ref().filter(|s| !s.registries.is_empty()) {
        crate::resources::harvest::registry::declare(
            settings.get_or_insert_default(),
            &sources.registries,
        )?;
    }
    Ok(settings)
}

pub fn preview_with(
    data: &Path,
    settings: Option<&Path>,
    args: &ModelArgs,
    outbound: sparkles::outbound::OutboundPolicy,
    inline: &crate::config::Inline,
    no_preflight: bool,
) -> anyhow::Result<Option<Models>> {
    let mut d = declaration(settings.filter(|_| !no_preflight), inline)?.unwrap_or_default();
    d.force(Forced {
        offline: outbound.switches.offline(),
        ai_disabled: args.disable_ai,
    });
    let mut layers = ServerLayers::default();
    layers.set_dir(data);
    if !no_preflight || args.model_config.is_none() {
        layers.load_declared(args, inline)?;
    }
    if !no_preflight {
        layers.load_runtime()?;
    }
    let resolve = |runtime| -> anyhow::Result<Option<Models>> {
        if !layers.configured(&runtime) {
            return Ok(None);
        }
        let r = resolve_models(&layers, &d, runtime);
        r.status.map_err(anyhow::Error::msg)?;
        let cfg = ModelsConfig::from_value(&r.effective)?;
        Ok(Some(Models::new(
            cfg,
            layers.secret_sources(),
            outbound.clone(),
        )))
    };
    // Startup falls back to declared providers for a stale runtime override.
    let models =
        resolve(layers.runtime_of(&MODELS)).or_else(|_| resolve(Value::Object(Map::new())))?;
    d.validate(if no_preflight && args.model_config.is_some() {
        Providers::Unchecked
    } else {
        Providers::Checked(models.as_ref())
    })
    .map_err(anyhow::Error::msg)?;
    Ok(models)
}

/// Read the settings file, the model configuration and the runtime layer at the start
/// of `serve`, and serve the effective configuration. A settings file or a model
/// configuration that does not load fails the start, and so does a settings file whose
/// dataset entries name providers that the effective configuration lacks.
pub fn start(st: &mut AppState, settings: Option<&Path>, args: &ModelArgs) -> anyhow::Result<()> {
    start_with(st, settings, args, &Default::default())
}

pub fn start_with(
    st: &mut AppState,
    settings: Option<&Path>,
    args: &ModelArgs,
    inline: &crate::config::Inline,
) -> anyhow::Result<()> {
    let mut declared = declaration(settings, inline)?;
    let forced = Forced {
        offline: st.outbound.switches.offline(),
        ai_disabled: args.disable_ai,
    };
    if forced != Forced::default() {
        declared.get_or_insert_default().force(forced);
    }
    // the stores' prefix filters hold the handle, so it is kept
    let mut s = super::Settings {
        declared: st.settings.declared.clone(),
        forced,
        ..Default::default()
    };
    if let Some(d) = declared {
        s.file = settings.map(Path::to_path_buf);
        s.replace_declared(Arc::new(d));
        s.status.lock().read_at = Some(super::now());
    }
    s.server.set_dir(&st.data_dir.clone());
    // the key of --secrets-key, which `serve` read into the handle before
    s.server.sealing = std::mem::take(&mut st.settings.server.sealing);
    if let Some(dir) = s.server.secrets_dir() {
        s.server.sealing.prepare(&dir)?;
    }
    s.server.load_declared(args, inline)?;
    if !st.config_registry.lock_config {
        s.server.load_runtime()?;
    }
    s.set_models_file(args.model_config.clone());
    st.resources.set_declared(inline.sources.clone());
    st.settings = s;
    let d = st.settings.declared();
    Positions::of(&st.settings.server, &d).apply(st);
    if let Err(e) = apply_or_declared(st, &d) {
        st.settings.models_reloaded(Err(e));
    }
    if settings.is_some() || inline.settings.is_some() {
        d.validate(Providers::Checked(st.configured_models().as_deref()))
            .map_err(|e| {
                anyhow::anyhow!(
                    "settings file {}: {e}",
                    settings.unwrap_or(Path::new("")).display()
                )
            })?;
    }
    Ok(())
}

/// Recheck under the publication lock in case a runtime PATCH raced file I/O.
pub(crate) fn unchanged_since_now(st: &AppState) -> impl FnOnce() -> bool + '_ {
    let s = &st.settings;
    let secret_revision = move || {
        s.server
            .secret_revision
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let before = secret_revision();
    let declared = s.live_declared();
    let values = s.server.live_values();
    move || {
        before == secret_revision()
            && Arc::ptr_eq(&declared, &s.live_declared())
            && Arc::ptr_eq(&values, &s.server.live_values())
    }
}

/// Stage every layer off to the side. A rejected settings file must leave even
/// the declared values used by the next runtime PATCH unchanged.
pub(crate) fn prepare<'a>(
    st: &'a AppState,
    args: &ModelArgs,
    root: Option<&crate::config::Candidate>,
) -> anyhow::Result<impl FnOnce(Option<&super::DeclarationUpdate<'_>>) + 'a + use<'a>> {
    let settings = &st.settings;
    let empty = crate::config::Inline::default();
    let inline = root.map_or(&empty, |c| &c.inline);
    let layers = ServerLayers {
        dir: settings.server.dir.clone(),
        ..Default::default()
    };
    use crate::reload::rejected;
    layers
        .load_declared(args, inline)
        .map_err(|e| rejected("invalid declared models", e))?;
    if !st.config_registry.lock_config {
        layers
            .load_runtime()
            .map_err(|e| rejected("invalid runtime settings", e))?;
    }
    // Only failures of the declared settings belong in the file report. Record
    // them after redaction and leave readAt unchanged until publication.
    let record_settings_error = |error: &anyhow::Error| {
        if settings.file.is_some() {
            let mut status = settings.status.lock();
            status.error = Some(error.to_string());
            status.error_at = Some(super::now());
        }
    };
    let mut d = if let Some(c) = root {
        Arc::new(
            declaration(c.settings.as_deref(), inline)
                .map_err(|e| rejected("invalid declared settings", e))
                .inspect_err(record_settings_error)?
                .unwrap_or_default(),
        )
    } else if let Some(path) = &settings.file {
        Arc::new(
            read_file(path, Providers::Unchecked)
                .map_err(|e| rejected("invalid settings file", e))
                .inspect_err(record_settings_error)?,
        )
    } else {
        settings.declared()
    };
    if settings.forced != Forced::default() {
        Arc::make_mut(&mut d).force(settings.forced);
    }
    let positions = Positions::of(&layers, &d);
    let models = candidate(st, &layers, &d, layers.runtime_of(&MODELS))
        .map_err(|_| anyhow::anyhow!("model provider validation failed"))?;
    d.validate(Providers::Checked(models.as_deref()))
        .map_err(|_| anyhow::anyhow!("settings provider validation failed"))
        .inspect_err(record_settings_error)?;
    if let (Some(local), Some(m)) = (&st.local_models, &models) {
        local
            .validate_manifests(&m.config)
            .map_err(|e| rejected("model manifest verification failed", e))?;
    }
    Ok(move |declarations: Option<&super::DeclarationUpdate<'_>>| {
        settings.server.values.store(layers.values.into_inner());
        st.set_models(models);
        positions.apply(st);
        if let Some(guard) = declarations {
            settings.publish_declared(d, guard);
            let mut s = settings.status.lock();
            s.read_at = Some(super::now());
            s.error = None;
            s.error_at = None;
        }
        settings.models_reloaded(Ok(()));
    })
}

pub fn reload(st: &AppState, args: &ModelArgs) {
    let lock = st.settings.write_lock("", &MODELS);
    let _guard = lock.lock();
    match prepare(st, args, None) {
        Ok(apply) => apply(st.settings.declaration_update().as_ref()),
        Err(_) => st
            .settings
            .models_reloaded(Err("invalid model configuration or settings".into())),
    }
}

// ------------------------------------------------------------------- writes ------

/// The fields where `a` and `b` differ: the paths of the members that one side lacks or
/// that differ, without descending into a member that only one side has.
fn changed(a: &Value, b: &Value) -> Vec<String> {
    fn walk(a: Option<&Value>, b: Option<&Value>, path: &mut Vec<String>, out: &mut Vec<String>) {
        match (a, b) {
            (Some(Value::Object(x)), Some(Value::Object(y))) => {
                let keys: BTreeSet<&String> = x.keys().chain(y.keys()).collect();
                for k in keys {
                    path.push(k.clone());
                    walk(x.get(k), y.get(k), path, out);
                    path.pop();
                }
            }
            (x, y) if x != y => out.push(path_string(path)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(Some(a), Some(b), &mut Vec::new(), &mut out);
    out
}

/// Apply `w` to the runtime layer of a server-wide kind (§11.3): check `If-Match`, the
/// locks and the effective object after the change, store the layer, serve the new
/// configuration and record the change under `sparkles::audit`.
pub async fn write(
    st: Arc<AppState>,
    kind: &'static Kind,
    w: Write,
    headers: &HeaderMap,
    principal: String,
) -> ApiResult<Resolved> {
    super::http::refuse_read_only(&st)?;
    let if_match = if_match(headers);
    let op: Op = op_of(w, kind)?;
    let operation = match &op {
        Op::Put(_) => "put",
        Op::Patch(_) => "patch",
        Op::Delete(_) => "delete",
    };
    blocking_live(move || {
        // All server kinds share one snapshot with reload and model edits.
        let lock = st.settings.write_lock("", &MODELS);
        let _g = lock.lock();
        let d = st.settings.live_declared();
        let cur = resolve_kind(&st, kind, &d, st.settings.server.runtime_of(kind));
        let new = plan(&cur, op, if_match.as_deref(), "the server")?;
        let r = resolve_kind(&st, kind, &d, new);
        if let Err(e) = &r.status {
            return Err(invalid(kind, &r.effective, e));
        }
        if r.runtime == cur.runtime {
            return Ok(r);
        }
        let stored = st.settings.server.store_runtime(kind, &r.runtime);
        stored.map_err(|e| {
            if let Some(reason) = crate::config::Refusal::storage(&e) {
                return reason.into();
            }
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot store {}: {e}", kind.file),
            )
        })?;
        if kind.name == MODELS.name
            && let Err(e) = apply_with(&st, &d)
        {
            tracing::error!(target: "sparkles::settings::server", "model configuration not rebuilt: {e}");
        }
        if [MODELS.name, super::OUTBOUND.name].contains(&kind.name) {
            Positions::of(&st.settings.server, &d).apply(&st);
        }
        let fields = changed(&cur.effective, &r.effective);
        tracing::info!(
            target: "sparkles::audit",
            event = "server_settings_changed",
            kind = kind.name,
            operation,
            fields = fields.join(", ").as_str(),
            principal = principal.as_str()
        );
        super::log_invalid(&st);
        Ok(r)
    })
    .await
}

/// The `400` of a write that leaves `effective` invalid. For `models` it names the field
/// that fails as a dotted path in `field`, when the check knows it, so a form can show
/// the message beside that field.
fn invalid(kind: &Kind, effective: &Value, e: &str) -> crate::http::ApiError {
    let mut body = json!({ "error": format!("{}: {e}", kind.name), "code": "bad-settings" });
    if kind.name == MODELS.name
        && let Some(f) = crate::models::invalid_field(effective)
    {
        body["field"] = path_string(&f).into();
    }
    crate::http::err_body(StatusCode::BAD_REQUEST, body)
}

/// A runtime layer read from its file: JSON, with its `format` member checked against
/// the registry ([`sparkles::formats::SETTINGS`]) and then removed, since it is not a
/// setting.
fn read_layer(path: &std::path::Path, b: &[u8]) -> anyhow::Result<Value> {
    use anyhow::Context;
    let mut v = serde_json::from_slice::<Value>(b)
        .with_context(|| format!("{} is not JSON", path.display()))?;
    if let Some(f) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(sparkles::formats::settings_file)
    {
        sparkles::formats::check_settings(f.name, &v)
            .with_context(|| format!("reading {}", path.display()))?;
        if let Some(m) = v.as_object_mut() {
            m.remove(f.member);
        }
    }
    Ok(v)
}

/// The bytes of a runtime layer's file, with its `format` member.
fn layer_bytes(path: &std::path::Path, v: &Value) -> Vec<u8> {
    let mut v = v.clone();
    if let Some(f) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(sparkles::formats::settings_file)
    {
        sparkles::formats::stamp_settings(f.name, &mut v);
    }
    let mut bytes = serde_json::to_vec_pretty(&v).unwrap_or_default();
    bytes.push(b'\n');
    bytes
}
