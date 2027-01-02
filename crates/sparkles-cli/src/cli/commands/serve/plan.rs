//! Version one of the deployment input and the read-only serve plan.
use super::*;
use anyhow::ensure;
use clap::parser::ValueSource;
use serde::Serialize;
use serde_json::{Value, json};
use sparkles_runtime::config::{
    Candidate, Documents, Domain, NAMED_MAPS, Provenance, Registry, Resolver,
};
use sparkles_runtime::config::{
    deployment::{
        Dashboards, Deployment, Input, Provisioning, Readiness, Setting, Storage, decode,
    },
    layout::Layout,
};
use std::collections::{BTreeMap, BTreeSet};

// Clients decode the full v1 document. Only the serve plan and its schema
// restrict server limits to the features compiled into this executable.
const DISABLED_SERVER_LIMITS: &[&str] = &[
    #[cfg(not(feature = "backup"))]
    "backupMaxTasks",
    #[cfg(not(feature = "fmt"))]
    "formatMaxMb",
    #[cfg(not(feature = "fmt"))]
    "formatMemoryMb",
    #[cfg(not(feature = "fmt"))]
    "formatTimeout",
    #[cfg(not(feature = "reasoning"))]
    "reasonThreads",
    #[cfg(not(feature = "reasoning"))]
    "derivedTableCacheMb",
];

pub(crate) fn schema() -> Value {
    let mut schema = json!(schemars::schema_for!(Deployment));
    // The runtime overlay shares definitions, never deployment properties.
    let mut overlay = json!(schemars::schema_for!(
        sparkles_runtime::config::session::SessionOverlay
    ));
    let fields = overlay.as_object_mut().unwrap();
    fields.remove("$schema");
    schema["$defs"]
        .as_object_mut()
        .unwrap()
        .extend(fields.remove("$defs").unwrap().as_object().unwrap().clone());
    schema["$defs"]["SessionOverlay"] = overlay;
    let limits = schema["$defs"]["Server"]["properties"]
        .as_object_mut()
        .unwrap();
    for &key in DISABLED_SERVER_LIMITS {
        limits.remove(key);
    }
    let name = json!({"type":"string","pattern":"^[a-z][a-z0-9_-]{0,62}$","not":{"enum":["self","desktop"]}});
    schema["properties"]["instances"]["propertyNames"] = name.clone();
    schema["$defs"]["Web"]["properties"]["name"] = name.clone();
    schema["$defs"]["Web"]["properties"]["publish"] =
        json!({"type":"array","uniqueItems":true,"items":name});
    for field in ["defaultInstance", "startupInstance"] {
        schema["properties"][field] = name.clone();
    }
    schema["title"] = json!("Sparkles configuration");
    schema["properties"]["locked"] = schema["properties"]["pinned"].clone();
    schema["properties"]["locked"]["deprecated"] = json!(true);
    schema["not"] = json!({"required":["locked","pinned"]});
    // The three settings parsers use dynamic maps. Keep their section
    // boundaries closed and derive the typed policy and connection forms.
    let object = json!({"type":"object"});
    let mut rate = json!(schemars::schema_for!(ratelimit::Config));
    let mut connection = json!(schemars::schema_for!(
        settings::connections::SourceConnection
    ));
    let mut sources = json!(schemars::schema_for!(resources::CatalogFile));
    sources["properties"]["format"] = json!({"type":"integer","minimum":1,"maximum":4});
    sources["additionalProperties"] = json!(false);
    let mut registry = json!(schemars::schema_for!(resources::harvest::Registry));
    let fields = registry.as_object_mut().unwrap();
    fields.remove("$schema");
    let adapters = fields.remove("$defs");
    let registries = json!({"type":"object","additionalProperties":registry});
    sources["properties"]["registries"] = registries.clone();
    if let Some(Value::Object(defs)) = adapters {
        schema["$defs"].as_object_mut().unwrap().extend(defs);
    }
    for record in ["Resource", "Version"] {
        sources["$defs"][record]["additionalProperties"] = json!(false);
    }
    for child in [&mut rate, &mut connection, &mut sources] {
        let fields = child.as_object_mut().unwrap();
        fields.remove("$schema");
        if let Some(Value::Object(defs)) = fields.remove("$defs") {
            schema["$defs"].as_object_mut().unwrap().extend(defs);
        }
    }
    let sqlite = json!({"type":"object","properties":{"kind":{"const":"sqlite"},"path":{"type":"string"},"jdbcDsn":{"type":"string"}},"required":["kind","path"],"additionalProperties":false});
    let named = json!({"type":"object","additionalProperties":{"oneOf":[sqlite,connection]}});
    let locks = json!({"type":"array","items":{"type":"string"}});
    let settings_server = json!({
        "type":"object", "additionalProperties":false,
        "properties":{
            "locked":locks,
            "notifications":object,
            "connections":{
                "type":"object", "additionalProperties":false,
                "properties":{"connections":{"type":"object","additionalProperties":sqlite}}
            },
            "outbound":{"$ref":"#/$defs/OutboundSettings"},
            "registries":{
                "type":"object", "additionalProperties":false,
                "properties":{"registries":registries}
            }
        }
    });
    let mut entry = json!({"locked":locks});
    for kind in settings::KINDS {
        entry[kind.name] = object.clone();
    }
    let entry = json!({"type":"object","properties":entry,"additionalProperties":false});
    for (name, inline) in [
        (
            "settings",
            json!({"type":"object","properties":{"defaults":entry,"datasets":{"type":"object","additionalProperties":entry},"server":settings_server},"additionalProperties":false}),
        ),
        (
            "models",
            json!({"type":"object","properties":{"enabled":{"type":"boolean"},"providers":object,"roles":object,"routing":object},"additionalProperties":false}),
        ),
        ("rateLimits", rate),
        (
            "connections",
            json!({"type":"object","properties":{"format":{"const":1},"connections":named},"additionalProperties":false}),
        ),
        ("sources", sources),
    ] {
        schema["properties"][name] = json!({"oneOf":[{"type":"string","minLength":1},inline]});
    }
    for name in ["auth", "backup", "replication"] {
        schema["properties"][name] = json!({"type":"string","minLength":1});
    }
    schema["properties"]["$schema"] = json!({"type":"string"});
    schema["$defs"].as_object_mut().unwrap().remove("Input");
    schema
}

#[derive(Serialize)]
struct PlannedDataset {
    storage: Storage,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<Setting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    geo: Option<Setting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    guard: Option<Setting>,
}

impl PlannedDataset {
    fn new(storage: Storage) -> Self {
        Self {
            storage,
            text: None,
            geo: None,
            guard: None,
        }
    }
}

fn readiness(args: &ServeArgs) -> Result<Readiness> {
    match (args.ready_ignore_failed, args.require_all_datasets) {
        (true, true) => bail!("--ready-ignore-failed conflicts with --require-all-datasets"),
        (true, false) => Ok(Readiness::IgnoreFailed),
        (false, true) => Ok(Readiness::RequireAll),
        _ => Ok(Readiness::Degraded),
    }
}

// Canonicalize existing path components without creating anything. A path
// below a missing directory may still alias another through a symlink or "..".
fn path_key(path: impl AsRef<std::path::Path>, no_preflight: bool) -> Result<PathBuf> {
    let mut key = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == std::path::Component::ParentDir {
            key.pop();
        } else {
            key.push(part);
            if no_preflight {
                continue;
            }
            match std::fs::canonicalize(&key) {
                Ok(target) => key = target,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(key)
}

fn datasets(
    a: &ServeArgs,
    converted: Option<&fuseki_config::Prepared>,
    no_preflight: bool,
) -> Result<BTreeMap<String, PlannedDataset>> {
    let mut datasets = BTreeMap::new();
    let mut paths = BTreeSet::new();
    let mut insert = |name: &str, storage: Storage| -> Result<()> {
        let name = name.trim_start_matches('/');
        ensure!(state::valid_name(name), "invalid dataset name {name:?}");
        ensure!(
            datasets
                .insert(name.to_owned(), PlannedDataset::new(storage))
                .is_none(),
            "conflicting dataset /{name}"
        );
        Ok(())
    };
    for name in &a.mem {
        insert(name, Storage::Memory)?;
    }
    for spec in &a.loc {
        let (name, path) = spec.split_once('=').context("--loc expects NAME=PATH")?;
        ensure!(!path.is_empty(), "empty database path");
        let key = path_key(path, no_preflight)?;
        ensure!(paths.insert(key), "multiple writers for one database");
        insert(name, Storage::Persistent(path.into()))?;
    }
    for (kind, specs) in [("text", &a.text), ("geo", &a.geo), ("guard", &a.validate)] {
        for spec in specs {
            let name = startup::step_dataset(spec);
            ensure!(state::valid_name(name), "invalid {kind} dataset name");
            let ds = datasets
                .entry(name.to_owned())
                .or_insert_with(|| PlannedDataset::new(Storage::Registered));
            let setting = match spec.split_once('=') {
                None => {
                    ensure!(
                        kind != "guard" || !matches!(ds.storage, Storage::Memory),
                        "new in-memory dataset /{name} has no existing guard, provide a guard file"
                    );
                    Setting::Default
                }
                Some((_, file)) => {
                    ensure!(!file.is_empty(), "empty {kind} file");
                    let path = PathBuf::from(file);
                    let generated = converted
                        .and_then(|c| c.plan.datasets.iter().find(|ds| ds.name == name))
                        .and_then(|ds| match kind {
                            "text" => ds.text.clone(),
                            "geo" => ds.geo.clone(),
                            _ => None,
                        });
                    let read = || -> Result<Value> {
                        match generated {
                            Some(v) => Ok(v),
                            None => Ok(serde_json::from_slice(&std::fs::read(&path)?)?),
                        }
                    };
                    if !no_preflight {
                        match kind {
                            "text" => {
                                serde_json::from_value::<settings::index::TextInput>(read()?)?
                                    .into_config()?;
                            }
                            "geo" => {
                                serde_json::from_value::<sparkles::geo::GeoConfig>(read()?)?
                                    .validate()?;
                            }
                            #[cfg(any(feature = "shacl", feature = "shex"))]
                            _ => write_validation::check_file(&path)?,
                            #[cfg(not(any(feature = "shacl", feature = "shex")))]
                            _ => bail!("validation disabled in this build"),
                        }
                    }
                    Setting::File(path)
                }
            };
            let slot = match kind {
                "text" => {
                    ensure!(cfg!(feature = "text"), "text disabled in this build");
                    &mut ds.text
                }
                "geo" => {
                    ensure!(cfg!(feature = "geo"), "geo disabled in this build");
                    &mut ds.geo
                }
                _ => {
                    ensure!(!a.read_only, "--validate: the server is read-only");
                    &mut ds.guard
                }
            };
            ensure!(
                slot.replace(setting).is_none(),
                "conflicting {kind} settings for /{name}"
            );
        }
    }
    Ok(datasets)
}

fn validate_files(a: &ServeArgs, generated_auth: bool) -> Result<Vec<PathBuf>> {
    let attached = a
        .loc
        .iter()
        .filter_map(|l| l.split_once('='))
        .map(|(_, path)| std::path::Path::new(path));
    a.source_store
        .check_roots(std::iter::once(a.data.as_path()).chain(attached))
        .map_err(anyhow::Error::msg)?;
    let mut files = Vec::new();
    if !generated_auth && let Some(path) = &a.auth_config {
        #[cfg(feature = "auth")]
        {
            let public = auth::Auth::checked_public_url(path)
                .map_err(|_| anyhow::anyhow!("invalid or missing auth file {}", path.display()))?;
            a.inline.published.check_public_url(public.as_deref())?;
            files.push(path.clone());
        }
        #[cfg(not(feature = "auth"))]
        bail!("auth unavailable for {}", path.display());
    }
    #[cfg(feature = "backup")]
    let mut check = |file: &Option<PathBuf>,
                     name: &str,
                     f: &dyn Fn(&std::path::Path) -> Result<()>|
     -> Result<()> {
        if let Some(path) = file {
            f(path).map_err(|_| {
                anyhow::anyhow!("invalid or missing {name} file {}", path.display())
            })?;
            files.push(path.clone());
        }
        Ok(())
    };
    #[cfg(feature = "backup")]
    check(&a.backup_config, "backup", &|p| {
        backup::validate_file(&backup::config::load(p)?, &a.data)
    })?;
    #[cfg(feature = "backup")]
    check(&a.segment_tier_config, "segment tier", &|p| {
        sparkles::backup::segments::SegmentTierConfig::load(p).map(drop)
    })?;
    let replication = replication::config::ReplicationCliArgs {
        replica_of: a.replica_of.clone(),
        replicate: a.replicate.clone(),
        token_file: a.replication_token_file.clone(),
        config_file: a.replication_config.clone(),
        peer_roster_file: a.peer_roster_file.clone(),
        min_commit_wait_secs: a.min_commit_wait,
        hold_ttl: a.replication_hold_ttl,
        capture_ttl: a.replication_capture_ttl,
        max_captures: a.replication_max_captures,
    };
    sparkles_runtime::reload::replication(&replication)
        .map_err(|_| anyhow::anyhow!("invalid replication configuration"))?;
    let outbound = a.outbound.policy()?;
    let model = settings::server::preview_with(
        &a.data,
        a.settings.as_deref(),
        &a.models,
        outbound.clone(),
        &a.inline,
        false,
    )
    .map_err(|_| anyhow::anyhow!("invalid settings, model configuration or secret reference"))?;
    if let Some(m) = &model {
        model_store::LocalModels::new(
            a.model_store
                .models_dir
                .clone()
                .unwrap_or_else(|| a.data.join("models")),
            a.model_store.models_download,
            outbound,
        )
        .validate_manifests(&m.config)?;
    }
    files.extend(
        [
            &a.settings,
            &a.models.model_config,
            &a.rate_limit_config,
            &a.replication_config,
            &a.peer_roster_file,
        ]
        .into_iter()
        .flatten()
        .cloned(),
    );
    if generated_auth {
        files.extend(a.auth_config.clone());
    }
    Ok(files)
}

/// Escape one name within a provenance path. An unescaped dot or bracket always
/// separates segments, so a dotted name cannot spell the path of a nested field.
fn segment(name: &str) -> String {
    name.replace('\\', r"\\")
        .replace('.', r"\.")
        .replace('[', r"\[")
}

/// The provenance path of a recorded origin. Only entry names can contain dots.
fn origin_path(key: &str) -> String {
    NAMED_MAPS
        .iter()
        .find_map(|map| {
            let name = key.strip_prefix(map)?.strip_prefix('.')?;
            Some(format!("{map}.{}", segment(name)))
        })
        .unwrap_or_else(|| key.to_owned())
}

/// Resolve once before initializing telemetry, opening a store or generating files.
/// Clap retains the distinction between a default and an explicit equal value.
pub(crate) fn compile(
    cli: &mut crate::Cli,
    m: &clap::ArgMatches,
    no_preflight: bool,
    reloading: bool,
) -> Result<Value> {
    let crate::Cmd::Serve(a) = &mut cli.cmd else {
        unreachable!()
    };
    if a.config.is_empty()
        && let Some(path) = std::env::var_os("SPARKLES_DEPLOYMENT")
    {
        a.config.push(path.into());
    }
    let mut docs = Documents::read(&a.config)?;
    // Check presence before decoding, since an explicit null becomes None.
    if let Some(server) = docs.fields.get("server") {
        for &key in DISABLED_SERVER_LIMITS {
            ensure!(
                server.get(key).is_none(),
                "invalid deployment configuration: server.{key} is unavailable in this build"
            );
        }
    }
    let (deployment, published) = decode(&mut docs, false)?;
    a.inline.published = published;
    a.inline.outbound = deployment.outbound.clone();
    a.config_files = docs.files;
    let mut provenance = BTreeMap::new();
    let mut pinned = deployment.pinned.clone();
    let mut s = deployment.server;
    let mut origins = BTreeMap::new();
    let mut extra = BTreeMap::new();
    for (root, legacy) in [
        ("auth", "authConfig"),
        ("backup", "backupConfig"),
        ("replication", "replicationConfig"),
        ("models", "modelConfig"),
        ("rateLimits", "rateLimitConfig"),
    ] {
        if pinned.remove(root) {
            ensure!(pinned.insert(legacy.to_owned()), "duplicate pin for {root}");
        }
    }
    for (name, input) in [
        ("connections", deployment.connections),
        ("sources", deployment.sources),
    ] {
        let Some(input) = input else { continue };
        let value = match input {
            Input::File(path) => {
                ensure!(!path.as_os_str().is_empty(), "empty {name} reference");
                a.config_files.push(path.clone());
                extra.insert(name, json!(path));
                if no_preflight {
                    continue;
                }
                sparkles_runtime::config::read_value(&path)?
            }
            Input::Inline(obj) => {
                let value = Value::Object(obj);
                extra.insert(name, value.clone());
                value
            }
        };
        if name == "connections" {
            a.inline.connections = Some(value);
        } else {
            a.inline.sources = Some(resources::Resources::configured(value)?);
        }
    }
    for (domain, key, file, slot) in [
        ("auth", "authConfig", deployment.auth, &mut s.auth_config),
        (
            "backup",
            "backupConfig",
            deployment.backup,
            &mut s.backup_config,
        ),
        (
            "replication",
            "replicationConfig",
            deployment.replication,
            &mut s.replication_config,
        ),
    ] {
        if let Some(path) = file {
            ensure!(slot.is_none(), "conflicting {domain} and server.{key}");
            *slot = Some(path);
            origins.insert(key, domain);
        }
    }
    for (domain, key, id, input, file, inline) in [
        (
            "settings",
            "settings",
            "settings",
            deployment.settings,
            &mut s.settings,
            &mut a.inline.settings,
        ),
        (
            "models",
            "modelConfig",
            "model_config",
            deployment.models,
            &mut s.model_config,
            &mut a.inline.models,
        ),
        (
            "rateLimits",
            "rateLimitConfig",
            "rate_limit_config",
            deployment.rate_limits,
            &mut s.rate_limit_config,
            &mut a.inline.rate_limits,
        ),
    ] {
        if let Some(input) = input {
            ensure!(file.is_none(), "conflicting {domain} and server.{key}");
            origins.insert(key, domain);
            match input {
                Input::File(path) => *file = Some(path),
                Input::Inline(obj) => {
                    let explicit = matches!(
                        m.value_source(id),
                        Some(ValueSource::CommandLine | ValueSource::EnvVariable)
                    );
                    ensure!(
                        !pinned.remove(key) || !explicit,
                        "pinned setting {key} conflicts with override"
                    );
                    if !explicit {
                        *inline = Some(Value::Object(obj));
                    }
                }
            }
        }
    }
    let origin = |domain: &str| docs.origins.get(domain).cloned().map(Provenance::Config);
    let command = crate::cli::command();
    let serve = command.find_subcommand("serve").unwrap();
    let source = |key: &str| {
        let which = m.value_source(key)?;
        if which == ValueSource::DefaultValue {
            return None;
        }
        let arg = serve.get_arguments().find(|a| a.get_id() == key)?;
        match which {
            ValueSource::CommandLine => Some(Provenance::Cli(format!("--{}", arg.get_long()?))),
            ValueSource::EnvVariable => Some(Provenance::Env(
                arg.get_env()?.to_string_lossy().into_owned(),
            )),
            _ => None,
        }
    };
    macro_rules! layer {
        ($key:literal,$id:expr,$slot:expr,$declared:expr) => {{
            let v = $declared;
            let lock = pinned.remove($key);
            ensure!(!lock || v.is_some(), "pinned setting {} has no value", $key);
            let explicit = source($id);
            if let Some(value) = v {
                if explicit.is_none() {
                    $slot = value;
                } else {
                    ensure!(
                        !lock || $slot == value,
                        "pinned setting {} conflicts with override",
                        $key
                    );
                }
                provenance.insert(
                    $key,
                    explicit
                        .or_else(|| origin(origins.get($key).copied().unwrap_or("server")))
                        .unwrap(),
                );
            } else {
                provenance.insert(
                    $key,
                    explicit
                        .or_else(|| origins.get($key).and_then(|name| origin(name)))
                        .unwrap_or(Provenance::Default),
                );
            }
        }};
    }
    layer!("host", "host", a.host, s.host);
    layer!("port", "port", a.port, s.port);
    layer!("data", "data", a.data, s.data);
    layer!("timeout", "timeout", a.timeout, s.timeout.map(Some));
    layer!(
        "shutdownGrace",
        "shutdown_grace",
        a.shutdown_grace,
        s.shutdown_grace
    );
    layer!("lockConfig", "lock_config", a.lock_config, s.lock_config);
    layer!("readOnly", "read_only", a.read_only, s.read_only);
    layer!(
        "queryMemoryMb",
        "query_memory_mb",
        a.query_memory_mb,
        s.query_memory_mb.map(Some)
    );
    layer!(
        "totalQueryMemoryMb",
        "total_query_memory_mb",
        a.total_query_memory_mb,
        s.total_query_memory_mb.map(Some)
    );
    // Global limits must reach store_opts as well as the dry-run report.
    // Use the same typed slots, source tracking and locks as the original fields.
    let mut limits = serde_json::Map::new();
    macro_rules! limit {
        ($key:literal, $target:ident.$field:ident) => {{
            layer!(
                $key,
                stringify!($field),
                $target.$field,
                s.$field.map(Into::into)
            );
            let value = json!($target.$field);
            if $key.ends_with("Mb") {
                ensure!(
                    value.as_u64().is_none_or(|n| n <= u64::MAX >> 20),
                    "{} overflows bytes",
                    $key
                );
            }
            limits.insert($key.into(), value);
        }};
    }
    limit!("maxTimeout", a.max_timeout);
    limit!("updateTimeout", a.update_timeout);
    limit!("queryAdmissionWait", a.query_admission_wait);
    limit!("classifyMemoryMb", a.classify_memory_mb);
    limit!("maxOntologyTriples", a.max_ontology_triples);
    limit!("maxRows", a.max_rows);
    limit!("maxRowsProduced", a.max_rows_produced);
    limit!("maxQueryBodyMb", a.max_query_body_mb);
    limit!("maxUpdateBodyMb", a.max_update_body_mb);
    limit!("maxAdminBodyMb", a.max_admin_body_mb);
    limit!("maxUploadMb", a.max_upload_mb);
    limit!("maxDecompressedMb", a.max_decompressed_mb);
    limit!("maxResultMb", a.max_result_mb);
    limit!("maxExportMb", a.max_export_mb);
    limit!("maxLiveQueries", a.max_live_queries);
    limit!(
        "maxLiveQueriesPerPrincipal",
        a.max_live_queries_per_principal
    );
    limit!("viewThreads", a.view_threads);
    limit!("viewPassTimeout", a.view_pass_timeout);
    limit!("reasonMaxDerived", a.reason_max_derived);
    limit!("geoOpVertices", a.geo_op_vertices);
    limit!("schemaMaxEntries", a.schema_max_entries);
    #[cfg(feature = "fmt")]
    limit!("formatMaxMb", a.format_max_mb);
    #[cfg(feature = "fmt")]
    limit!("formatMemoryMb", a.format_memory_mb);
    #[cfg(feature = "fmt")]
    limit!("formatTimeout", a.format_timeout);
    limit!("spillMaxMb", a.spill_max_mb);
    limit!("querySpillMb", a.query_spill_mb);
    limit!("viewsMemoryMb", a.views_memory_mb);
    limit!("reasonCacheTriples", a.reason_cache_triples);
    limit!("geoMb", a.geo_mb);
    limit!("minFreeDiskMb", a.min_free_disk_mb);
    limit!("maxMemDatasetMb", a.max_mem_dataset_mb);
    limit!("maxDatasetMb", a.max_dataset_mb);
    limit!("maxTasks", a.max_tasks);
    limit!("maxClones", a.max_clones);
    limit!("openThreads", a.open_threads);
    limit!("idleUnload", a.idle_unload);
    #[cfg(feature = "backup")]
    limit!("backupMaxTasks", a.backup_max_tasks);
    #[cfg(feature = "reasoning")]
    limit!("reasonThreads", a.reason_threads);
    limit!("reasonMaxInferred", a.reason_max_inferred);
    limit!("metricsMaxDatasets", a.metrics_max_datasets);
    let store = &mut cli.store;
    limit!("memoryProfile", store.memory_profile);
    limit!("cacheMb", store.cache_mb);
    limit!("resultCacheMb", store.result_cache_mb);
    limit!("serviceCacheMb", store.service_cache_mb);
    limit!("historyCacheMb", store.history_cache_mb);
    #[cfg(feature = "reasoning")]
    limit!("derivedTableCacheMb", store.derived_table_cache_mb);
    limit!("serviceCacheDiskMb", store.service_cache_disk_mb);
    limit!("vectorMemoryMb", store.vector_memory_mb);
    limit!("algoThreads", store.algo_threads);
    limit!("algoMaxThreadsPerCall", store.algo_max_threads_per_call);
    limit!("algoCacheMb", store.algo_cache_mb);
    limit!("algoExactBetweennessMax", store.algo_exact_betweenness_max);
    limit!("historyMaxGenerations", store.history_max_generations);
    limit!("changeLogMb", store.change_log_mb);
    limit!("maxSnapshots", store.max_snapshots);
    limit!("maxBranches", store.max_branches);
    limit!("maxBranchDepth", store.max_branch_depth);
    limit!("maxPrefixes", store.max_prefixes);
    limit!("patternMemoryMb", store.pattern_memory_mb);
    let stream = |seconds: f64| stream_timeout(seconds).map_err(anyhow::Error::msg);
    layer!(
        "streamIdleTimeout",
        "stream_idle_timeout",
        a.stream_idle_timeout,
        s.stream_idle_timeout
            .map(stream)
            .transpose()
            .context("invalid streamIdleTimeout")?
    );
    layer!(
        "streamTransferTimeout",
        "stream_transfer_timeout",
        a.stream_transfer_timeout,
        s.stream_transfer_timeout
            .map(stream)
            .transpose()
            .context("invalid streamTransferTimeout")?
            .map(Some)
    );
    limits.insert(
        "streamIdleTimeout".into(),
        json!(a.stream_idle_timeout.as_secs_f64()),
    );
    limits.insert(
        "streamTransferTimeout".into(),
        json!(a.stream_transfer_timeout.map(|d| d.as_secs_f64())),
    );
    ensure!(
        a.classify_memory_mb != Some(0),
        "classifyMemoryMb must be positive"
    );
    ensure!(a.open_threads != Some(0), "openThreads must be positive");
    ensure!(a.idle_unload != Some(0), "idleUnload must be positive");
    ensure!(
        a.spill_max_mb != Some(0) || a.spill == Some(SpillMode::Off),
        "--spill-max-mb must be positive"
    );
    layer!("settings", "settings", a.settings, s.settings.map(Some));
    layer!(
        "authConfig",
        "auth_config",
        a.auth_config,
        s.auth_config.map(Some)
    );
    #[cfg(feature = "backup")]
    layer!(
        "backupConfig",
        "backup_config",
        a.backup_config,
        s.backup_config.map(Some)
    );
    #[cfg(not(feature = "backup"))]
    ensure!(s.backup_config.is_none(), "backup unavailable");
    #[cfg(feature = "backup")]
    layer!(
        "segmentTierConfig",
        "segment_tier_config",
        a.segment_tier_config,
        s.segment_tier_config.map(Some)
    );
    #[cfg(not(feature = "backup"))]
    ensure!(
        s.segment_tier_config.is_none(),
        "segment tier unavailable without backup support"
    );
    layer!(
        "rateLimitConfig",
        "rate_limit_config",
        a.rate_limit_config,
        s.rate_limit_config.map(Some)
    );
    layer!(
        "replicationConfig",
        "replication_config",
        a.replication_config,
        s.replication_config.map(Some)
    );
    layer!(
        "modelConfig",
        "model_config",
        a.models.model_config,
        s.model_config.map(Some)
    );
    layer!(
        "fusekiConfig",
        "fuseki_config",
        a.fuseki_config,
        s.fuseki_config.map(Some)
    );
    layer!(
        "watchConfig",
        "watch_config",
        a.watch_config,
        s.watch_config.map(Some)
    );
    let mut ready = readiness(a)?;
    let ready_id = if a.ready_ignore_failed {
        "ready_ignore_failed"
    } else {
        "require_all_datasets"
    };
    layer!("readiness", ready_id, ready, s.readiness);
    a.ready_ignore_failed = ready == Readiness::IgnoreFailed;
    a.require_all_datasets = ready == Readiness::RequireAll;
    // Clap does not read the variable, since its value has the syntax of PATH.
    let (dashboards, dashboard_source) = {
        let declared = deployment.dashboards;
        let explicit = if a.dashboard_dirs.is_empty() {
            Dashboards::from_env().map(|d| (d, Provenance::Env(Dashboards::ENV.to_owned())))
        } else {
            let provisioning = Provisioning {
                dirs: std::mem::take(&mut a.dashboard_dirs),
            };
            source("dashboard_dirs").map(|source| (Dashboards { provisioning }, source))
        };
        if pinned.remove("dashboards") {
            let declared = declared
                .as_ref()
                .context("pinned setting dashboards has no value")?;
            // An override can name a declared directory relative to the working directory.
            let keys = |d: &Dashboards| -> Result<Vec<PathBuf>> {
                let dirs = d.provisioning.dirs.iter();
                dirs.map(|dir| path_key(dir, no_preflight)).collect()
            };
            if let Some((dashboards, _)) = &explicit {
                ensure!(
                    keys(dashboards)? == keys(declared)?,
                    "pinned setting dashboards conflicts with override"
                );
            }
        }
        match explicit.or_else(|| Some((declared?, origin("dashboards").unwrap()))) {
            Some((dashboards, source)) => (Some(dashboards), source),
            None => (None, Provenance::Default),
        }
    };
    a.dashboard_dirs = dashboards
        .as_ref()
        .map(|d| d.provisioning.dirs.clone())
        .unwrap_or_default();
    // A missing directory would otherwise surface only as an error of the first
    // dashboard request. A reload never changes the directories in use.
    for dir in &a.dashboard_dirs {
        ensure!(
            no_preflight || reloading || dir.is_dir(),
            "missing dashboard directory {}",
            dir.display()
        );
    }
    ensure!(pinned.is_empty(), "unrecognized deployment pin");
    let mut dataset_sources = BTreeMap::new();
    for (flag, specs) in [("--mem", &a.mem), ("--loc", &a.loc)] {
        for spec in specs {
            dataset_sources.insert(
                startup::step_dataset(spec).to_owned(),
                Provenance::Cli(flag.into()),
            );
        }
    }
    for ds in deployment.datasets {
        dataset_sources.insert(ds.name.clone(), origin("datasets").unwrap());
        ensure!(state::valid_name(&ds.name), "invalid deployment dataset");
        match ds.storage {
            Storage::Memory => a.mem.push(ds.name.clone()),
            Storage::Persistent(path) => a.loc.push(format!("{}={}", ds.name, path.display())),
            Storage::Registered => {
                bail!("a deployment dataset must specify memory or persistent storage")
            }
        }
        for (setting, specs) in [
            (ds.text, &mut a.text),
            (ds.geo, &mut a.geo),
            (ds.guard, &mut a.validate),
        ] {
            if let Some(setting) = setting {
                specs.push(match setting {
                    Setting::Default => ds.name.clone(),
                    Setting::File(path) => format!("{}={}", ds.name, path.display()),
                });
            }
        }
    }
    let mut generated_auth = false;
    if !no_preflight && let Some(path) = &a.fuseki_config {
        let converted = fuseki_config::prepare_serve(path, &a.data, a.auth_config.is_some())?;
        for ds in &converted.plan.datasets {
            dataset_sources.insert(ds.name.clone(), Provenance::Config(path.clone()));
        }
        let f = &converted.additions;
        a.mem.extend_from_slice(&f.mem);
        a.loc.extend_from_slice(&f.loc);
        a.text.extend_from_slice(&f.text);
        a.geo.extend_from_slice(&f.geo);
        a.rdfs.extend_from_slice(&f.rdfs);
        if a.timeout.is_none() && f.timeout.is_some() {
            a.timeout = f.timeout;
            provenance.insert("timeout", Provenance::Config(path.clone()));
        }
        if a.update_timeout.is_none() && f.update_timeout.is_some() {
            a.update_timeout = f.update_timeout;
            provenance.insert("updateTimeout", Provenance::Config(path.clone()));
        }
        if f.read_only && !a.read_only {
            ensure!(
                !deployment.pinned.contains("readOnly"),
                "Fuseki conflicts with pinned readOnly"
            );
            a.read_only = true;
            provenance.insert("readOnly", Provenance::Config(path.clone()));
        }
        if f.auth_config.is_some() {
            generated_auth = true;
            a.auth_config = f.auth_config.clone();
            provenance.insert("authConfig", Provenance::Config(path.clone()));
        }
        a.prepared = Some(converted);
    }
    limits.insert(
        "updateTimeout".into(),
        json!(a.update_timeout.unwrap_or(0.)),
    );
    let flags = crate::cli::common::cache_flags(store);
    let crate::Cmd::Serve(a) = &cli.cmd else {
        unreachable!()
    };
    let datasets = datasets(a, a.prepared.as_ref(), no_preflight)?;
    ensure!(!a.host.is_empty(), "empty host");
    exposure::check(
        &a.host,
        a.unix_socket.is_some(),
        a.auth_config.is_some(),
        a.allow_open_network,
    )?;
    if let Some(addr) = &a.metrics_addr {
        exposure::check_metrics_addr(addr, a.auth_config.is_some(), a.allow_open_network)?;
    }
    #[cfg(feature = "bolt")]
    a.bolt
        .check(a.auth_config.is_some(), a.allow_open_network)?;
    ensure!(
        a.tls.tls_cert.is_none() || a.unix_socket.is_none(),
        "TLS requires TCP"
    );
    for (name, value) in [
        ("timeout", a.timeout.unwrap_or(60.)),
        ("update-timeout", a.update_timeout.unwrap_or(0.)),
        ("shutdown-grace", a.shutdown_grace),
        ("query-admission-wait", a.query_admission_wait),
        ("max-timeout", a.max_timeout),
        ("view-pass-timeout", a.view_pass_timeout),
        #[cfg(feature = "fmt")]
        ("format-timeout", a.format_timeout),
    ] {
        let d = Duration::try_from_secs_f64(value).with_context(|| format!("invalid --{name}"))?;
        ensure!(
            std::time::Instant::now().checked_add(d).is_some(),
            "--{name} is too large"
        );
    }
    for n in [
        a.query_memory_mb,
        a.total_query_memory_mb,
        flags.cache_mb,
        flags.result_cache_mb,
        flags.service_cache_mb,
        flags.history_cache_mb,
        #[cfg(feature = "fmt")]
        a.format_memory_mb,
    ]
    .into_iter()
    .flatten()
    {
        ensure!(n <= u64::MAX >> 20, "memory limit overflows");
    }
    if !no_preflight {
        a.tls.open()?;
    }
    ensure!(
        a.cors_origin.iter().all(|s| exposure::valid_origin(s)),
        "invalid CORS origin"
    );
    exposure::Hosts::new(
        if a.unix_socket.is_some() {
            "unix"
        } else {
            &a.host
        },
        &a.public_host,
    )?;
    if let Some(url) = &a.map_style_url {
        ui::map_style_origin(url)?;
    }
    if !no_preflight {
        crate::tools::jsonld::local_documents(&a.jsonld_context)?;
    }
    #[cfg(feature = "fmt")]
    ensure!(a.format_timeout > 0., "--format-timeout must be positive");
    ensure!(a.view_pass_timeout > 0., "invalid --view-pass-timeout");
    // Declared prefixes count against the resolved limit during preview and
    // every later settings reload, including when a deployment overrides it.
    if !reloading {
        settings::prefixes::set_max(store.max_prefixes);
    }
    let mut files = if no_preflight {
        settings::server::preview_with(
            &a.data,
            a.settings.as_deref(),
            &a.models,
            a.outbound.policy()?,
            &a.inline,
            true,
        )
        .map_err(|_| anyhow::anyhow!("invalid inline settings or models"))?;
        Vec::new()
    } else {
        // Reload stages the key on the live sealing state so failed attempts
        // and a subsequent rollback are visible to the watcher.
        if !reloading && a.sealing_file()?.is_some() {
            settings::secrets::Sealing::start(a.secrets_key.as_deref(), &a.data)?;
        }
        validate_files(a, generated_auth)?
    };
    let mut rate_sources = BTreeMap::new();
    let rate_policy = ratelimit::Sources {
        flags: a.rate_limit.clone(),
        trusted_proxies: a.rate_limit_trusted_proxy.clone(),
        trusted_proxy_header: a.rate_limit_trusted_proxy_header.clone(),
        auth: a.auth_config.is_some(),
        file: a.rate_limit_config.clone().filter(|_| !no_preflight),
    }
    .resolve_with(a.inline.rate_limits.as_ref(), |path, source| {
        // A dataset name can contain dots, but the class after it cannot.
        let target = path
            .strip_prefix("datasets.")
            .and_then(|target| target.rsplit_once('.'));
        let path = match target {
            Some((dataset, class)) => format!("datasets.{}.{class}", segment(dataset)),
            None => path,
        };
        rate_sources.insert(format!("rateLimits.{path}"), source);
    })
    .map_err(|_| anyhow::anyhow!("invalid rate limit configuration"))?;
    files.extend(a.config_files.iter().cloned());
    let watch = watch_config_enabled(a.watch_config, !a.reloadable_files()?.is_empty());
    let available = if no_preflight {
        None
    } else {
        server_memory::available_memory()
    };
    let caches = server_memory::cache_sizes_for(&flags, available);
    let derived_tables = server_memory::derived_table_cache_bytes_for(&flags, available);
    // Without a host budget, check retained-size overflow and explicit work
    // sizes without probing cgroups or making up a deployment capacity.
    let pool = if no_preflight && a.total_query_memory_mb.is_none() {
        Some(0)
    } else {
        server_memory::pool_capacity(
            a.total_query_memory_mb,
            flags.memory_profile,
            &caches,
            derived_tables,
        )
    };
    if let Some(work) = pool {
        let vector_mb = store
            .vector_memory_mb
            .unwrap_or_else(|| server_memory::default_vector_memory_mb_for(available));
        let geo_mb = a
            .geo_mb
            .unwrap_or_else(|| server_memory::default_geo_mb_for(available));
        let retained = server_memory::checked_retained_capacity(
            &caches,
            derived_tables,
            vector_mb << 20,
            geo_mb << 20,
        )?;
        // QueryPool::with_retained_capacity also checks the final sum.
        ensure!(
            work.checked_add(retained).is_some(),
            "combined work and retained capacity overflows"
        );
    }
    let mut references = BTreeMap::new();
    for (key, file) in [
        ("settings", &a.settings),
        ("authConfig", &a.auth_config),
        #[cfg(feature = "backup")]
        ("backupConfig", &a.backup_config),
        #[cfg(feature = "backup")]
        ("segmentTierConfig", &a.segment_tier_config),
        ("modelConfig", &a.models.model_config),
        ("rateLimitConfig", &a.rate_limit_config),
        ("replicationConfig", &a.replication_config),
        ("peerRosterFile", &a.peer_roster_file),
        ("fusekiConfig", &a.fuseki_config),
    ] {
        if let Some(path) = file {
            references.insert(key, path);
        }
    }
    let secrets = a.models.model_secret.len()
        + usize::from(a.secrets_key.is_some())
        + usize::from(a.replication_token_file.is_some())
        + a.embedding_secret.len();
    let mut overrides = BTreeMap::new();
    for (key, value) in [
        ("queryMemoryMb", a.query_memory_mb),
        ("totalQueryMemoryMb", a.total_query_memory_mb),
        ("cacheMb", flags.cache_mb),
        ("resultCacheMb", flags.result_cache_mb),
    ] {
        if let Some(v) = value {
            overrides.insert(key, v);
        }
    }
    #[cfg(feature = "bolt")]
    let bolt_bind = &a.bolt.bolt_bind;
    #[cfg(not(feature = "bolt"))]
    let bolt_bind = None::<&str>;
    let mut plan = json!({
        "version": 1,
        "server": {
            "host": a.host, "port": a.port, "data": a.data, "unixSocket": a.unix_socket,
            "metricsAddr": a.metrics_addr, "boltBind": bolt_bind, "readOnly": a.read_only,"lockConfig":a.lock_config, "timeout": a.timeout.unwrap_or(60.),
            "queryMemoryMb":a.query_memory_mb,"totalQueryMemoryMb":a.total_query_memory_mb,
            "shutdownGrace": a.shutdown_grace, "watchConfig": watch, "readiness": ready,
            "allowOpenNetwork": a.allow_open_network, "auth": a.auth_config.is_some(),
        },
        "datasets": datasets, "datasetSources": dataset_sources, "files": files, "references": references,
        "secretReferences": vec!["<redacted>"; secrets],
        "settings": a.inline.settings, "models":a.inline.models, "rateLimits":rate_policy,
        "provenance": provenance, "pinned": deployment.pinned,
        "memory": {
            "overrides": overrides,
            "queryMemoryMb": server_memory::query_memory_bytes_for(
                a.query_memory_mb, flags.memory_profile, pool, available
            ).map_or(0, |bytes| bytes >> 20),
            "poolBytes": pool, "blockCacheBytes": caches.blocks, "resultCacheBytes": caches.results
        },
        "skipped": ["bind listeners", "acquire catalog and store locks", "open registered datasets",
            "validate stored data", "resolve runtime secrets"]
    });
    plan["server"].as_object_mut().unwrap().extend(limits);
    for (field, value) in [
        ("web", json!(deployment.web)),
        ("defaultInstance", json!(deployment.default_instance)),
        ("startupInstance", json!(deployment.startup_instance)),
        ("storage", json!(deployment.storage)),
        ("outbound", json!(deployment.outbound)),
    ] {
        if let Some(src) = origin(field) {
            plan[field] = value;
            plan["provenance"][field] = json!(src);
        }
    }
    if let Some(dashboards) = dashboards {
        plan["dashboards"] = json!(dashboards);
        plan["provenance"]["dashboards"] = json!(dashboard_source);
    }
    for (name, instance) in deployment.instances {
        plan["instances"][&name] = json!(instance);
        let key = format!("instances.{name}");
        plan["provenance"][&key] = json!(origin(&key));
    }
    for (name, key) in [
        ("settings", "settings"),
        ("models", "modelConfig"),
        ("auth", "authConfig"),
        ("backup", "backupConfig"),
        ("replication", "replicationConfig"),
    ] {
        if let Some(path) = plan["references"].get(key) {
            plan[name] = path.clone();
        }
        if let Some(src) = plan["provenance"].get(key).cloned() {
            plan["provenance"][name] = src;
        }
    }
    // Keep the reference in references.rateLimitConfig, and report the
    // actual policy, including automatic preauth and class replacements.
    plan["provenance"]["rateLimits"] = json!(
        a.rate_limit_config
            .clone()
            .map(Provenance::Config)
            .unwrap_or_else(|| provenance["rateLimitConfig"].clone())
    );
    for (key, src) in rate_sources {
        plan["provenance"][key] = json!(src);
    }
    for (name, value) in extra {
        plan[name] = value;
    }
    for name in ["connections", "sources", "datasets", "pinned"] {
        let src = if name == "pinned" {
            origin(name).or_else(|| origin("locked"))
        } else {
            origin(name)
        };
        provenance.insert(name, src.unwrap_or(Provenance::Default));
        plan["provenance"][name] = json!(provenance[name]);
    }
    // Merged sections can have a different owner for each field and named entry.
    // A file reference or an explicit override replaces the section as a whole.
    for (key, path) in &docs.origins {
        if let Some((section, _)) = key.split_once('.')
            && section != "instances"
            && plan[section].is_object()
        {
            plan["provenance"][origin_path(key)] = json!(Provenance::Config(path.clone()));
        }
    }
    for (key, id) in [
        ("unixSocket", "unix_socket"),
        ("metricsAddr", "metrics_addr"),
        ("allowOpenNetwork", "allow_open_network"),
        #[cfg(feature = "bolt")]
        ("boltBind", "bolt_bind"),
    ] {
        plan["provenance"][key] = json!(source(id).unwrap_or(Provenance::Default));
    }
    let mut registry = Registry::default();
    for (name, domain) in Domain::SECTIONS {
        let declared = match domain {
            Domain::Server | Domain::Datasets => false,
            Domain::RateLimits => {
                a.rate_limit_config.is_some()
                    || !a.rate_limit.is_empty()
                    || !a.rate_limit_trusted_proxy.is_empty()
                    || a.rate_limit_trusted_proxy_header.is_some()
            }
            _ => !plan[name].is_null(),
        };
        if docs.origins.contains_key(name) || declared {
            registry.declare(domain);
        }
    }
    registry.lock_config = a.lock_config;
    registry.read_only = a.read_only;
    plan["owners"] = json!(registry.owners());
    let crate::Cmd::Serve(a) = &mut cli.cmd else {
        unreachable!()
    };
    a.registry = registry;
    Ok(plan)
}

/// Retain the flat server keys of the dry-run contract and qualify the
/// individual members of compound declarations in the inspection command.
pub(crate) fn effective(mut plan: Value, fallback: Layout) -> Result<Value> {
    fn leaves(path: &str, value: &Value, source: &Value, declared: &Value, out: &mut Value) {
        let source = declared.get(path).unwrap_or(source);
        match value {
            Value::Object(fields) if !fields.is_empty() => {
                for (key, v) in fields {
                    leaves(
                        &format!("{path}.{}", segment(key)),
                        v,
                        source,
                        declared,
                        out,
                    );
                }
            }
            Value::Array(items) if !items.is_empty() => {
                for (i, v) in items.iter().enumerate() {
                    leaves(&format!("{path}[{i}]"), v, source, declared, out);
                }
            }
            _ => out[path] = source.clone(),
        }
    }
    let mut provenance = plan["provenance"].take();
    // Compute client paths only during inspection. Serving must never depend
    // on the invoking user's workstation directories.
    if plan.get("instances").is_some() {
        if plan.get("storage").is_none() {
            plan["storage"] = json!({"layout":fallback});
            provenance["storage"] = json!("default");
        }
        let root = plan["storage"].clone();
        for (name, entry) in plan["instances"].as_object_mut().unwrap() {
            let key = format!("instances.{name}");
            if entry.get("storage").is_none() {
                entry["storage"] = root.clone();
                provenance[format!("{key}.storage")] = provenance["storage"].clone();
            }
            if entry["kind"] == "embedded" && entry.get("dataDir").is_none() {
                let layout: Layout = serde_json::from_value(entry["storage"]["layout"].clone())?;
                entry["dataDir"] = json!(layout.workspace(name)?);
                provenance[format!("{key}.dataDir")] = json!("default");
            }
        }
    }
    let declared = provenance.clone();
    for (key, _) in Domain::SECTIONS {
        if key == "server" {
            for (field, v) in plan[key].as_object().unwrap() {
                let name = if field == "auth" { "authConfig" } else { field };
                let src = provenance.get(name).cloned().unwrap_or(json!("default"));
                leaves(
                    &format!("server.{field}"),
                    v,
                    &src,
                    &declared,
                    &mut provenance,
                );
            }
        } else if key == "datasets" {
            for (dataset, v) in plan[key].as_object().unwrap() {
                let src = plan["datasetSources"]
                    .get(dataset)
                    .cloned()
                    .unwrap_or(json!("default"));
                leaves(
                    &format!("datasets.{}", segment(dataset)),
                    v,
                    &src,
                    &declared,
                    &mut provenance,
                );
            }
        } else if let Some(v) = plan.get(key) {
            let src = provenance[key].clone();
            leaves(key, v, &src, &declared, &mut provenance);
        }
    }
    for field in ["storage", "instances", "web", "dashboards", "outbound"] {
        if let Some(value) = plan.get(field) {
            leaves(field, value, &json!("default"), &declared, &mut provenance);
        }
    }
    plan["provenance"] = provenance;
    Ok(plan)
}

// Compare against the running process, never against the last edited file.
// Mutable declarations and file membership are staged by reload::Sources.
fn startup(plan: &Value) -> BTreeMap<String, Value> {
    let mut fields = BTreeMap::new();
    for (name, v) in plan["server"].as_object().unwrap() {
        fields.insert(format!("server.{name}"), v.clone());
    }
    for key in [
        "datasets",
        "pinned",
        "auth",
        "backup",
        "replication",
        "dashboards",
    ] {
        fields.insert(key.into(), plan[key].clone());
    }
    for key in ["segmentTierConfig", "fusekiConfig"] {
        fields.insert(format!("server.{key}"), plan["references"][key].clone());
    }
    fields
}

pub(crate) fn resolver(matches: clap::ArgMatches, plan: &Value, args: &ServeArgs) -> Resolver {
    use clap::FromArgMatches;
    let initial = startup(plan);
    let roots = args.config.clone();
    let fixed = [
        args.auth_config.clone(),
        args.replication_config.clone(),
        args.peer_roster_file.clone(),
        #[cfg(feature = "backup")]
        args.backup_config.clone(),
    ];
    Arc::new(move || {
        let mut cli = crate::Cli::from_arg_matches(&matches)?;
        let crate::Cmd::Serve(a) = &mut cli.cmd else {
            unreachable!()
        };
        a.config.clone_from(&roots);
        let plan = compile(
            &mut cli,
            matches.subcommand_matches("serve").unwrap(),
            false,
            true,
        )?;
        let crate::Cmd::Serve(a) = cli.cmd else {
            unreachable!()
        };
        let pending_restart_fields = startup(&plan)
            .into_iter()
            .filter_map(|(k, v)| (initial.get(&k) != Some(&v)).then_some(k))
            .collect();
        let sealing_file = a.sealing_file()?;
        let mut files = a.config_files;
        files.extend(sealing_file);
        files.extend(fixed.iter().flatten().cloned());
        files.extend(
            [&a.settings, &a.models.model_config, &a.rate_limit_config]
                .into_iter()
                .flatten()
                .cloned(),
        );
        Ok(Candidate {
            registry: Some(a.registry),
            inline: a.inline,
            settings: a.settings,
            models: a.models.model_config,
            rate_limits: a.rate_limit_config,
            files,
            pending_restart_fields,
        })
    })
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
