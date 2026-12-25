//! Version one of the deployment input and the read-only serve plan.
use super::*;
use anyhow::ensure;
use clap::parser::ValueSource;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Deployment {
    version: u32,
    #[serde(default)]
    server: Server,
    #[serde(default)]
    datasets: Vec<Dataset>,
    #[serde(default)]
    locked: BTreeSet<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Server {
    data: Option<PathBuf>,
    host: Option<String>,
    port: Option<u16>,
    timeout: Option<f64>,
    shutdown_grace: Option<f64>,
    watch_config: Option<bool>,
    read_only: Option<bool>,
    readiness: Option<Readiness>,
    query_memory_mb: Option<u64>,
    total_query_memory_mb: Option<u64>,
    max_timeout: Option<f64>,
    update_timeout: Option<f64>,
    query_admission_wait: Option<f64>,
    classify_memory_mb: Option<u64>,
    max_ontology_triples: Option<usize>,
    max_rows: Option<usize>,
    max_rows_produced: Option<u64>,
    max_query_body_mb: Option<u64>,
    max_update_body_mb: Option<u64>,
    max_admin_body_mb: Option<u64>,
    max_upload_mb: Option<u64>,
    max_decompressed_mb: Option<u64>,
    max_result_mb: Option<u64>,
    max_export_mb: Option<u64>,
    max_live_queries: Option<usize>,
    max_live_queries_per_principal: Option<usize>,
    view_threads: Option<std::num::NonZeroUsize>,
    view_pass_timeout: Option<f64>,
    reason_max_derived: Option<usize>,
    geo_op_vertices: Option<u64>,
    schema_max_entries: Option<usize>,
    #[cfg(feature = "fmt")]
    format_max_mb: Option<u64>,
    #[cfg(feature = "fmt")]
    format_memory_mb: Option<u64>,
    #[cfg(feature = "fmt")]
    format_timeout: Option<f64>,
    spill_max_mb: Option<u64>,
    query_spill_mb: Option<u64>,
    views_memory_mb: Option<u64>,
    reason_cache_triples: Option<usize>,
    geo_mb: Option<u64>,
    min_free_disk_mb: Option<u64>,
    max_mem_dataset_mb: Option<u64>,
    max_dataset_mb: Option<u64>,
    max_tasks: Option<usize>,
    max_clones: Option<usize>,
    open_threads: Option<u32>,
    idle_unload: Option<u32>,
    #[cfg(feature = "backup")]
    backup_max_tasks: Option<usize>,
    #[cfg(feature = "reasoning")]
    reason_threads: Option<usize>,
    reason_max_inferred: Option<usize>,
    metrics_max_datasets: Option<usize>,
    memory_profile: Option<server_memory::Profile>,
    cache_mb: Option<u64>,
    result_cache_mb: Option<u64>,
    service_cache_mb: Option<u64>,
    history_cache_mb: Option<u64>,
    #[cfg(feature = "reasoning")]
    derived_table_cache_mb: Option<u64>,
    service_cache_disk_mb: Option<u64>,
    vector_memory_mb: Option<u64>,
    algo_threads: Option<usize>,
    algo_max_threads_per_call: Option<usize>,
    algo_cache_mb: Option<u64>,
    algo_exact_betweenness_max: Option<usize>,
    history_max_generations: Option<usize>,
    change_log_mb: Option<u64>,
    max_snapshots: Option<usize>,
    max_branches: Option<usize>,
    max_branch_depth: Option<usize>,
    max_prefixes: Option<usize>,
    pattern_memory_mb: Option<usize>,
    stream_idle_timeout: Option<f64>,
    stream_transfer_timeout: Option<f64>,
    settings: Option<PathBuf>,
    auth_config: Option<PathBuf>,
    backup_config: Option<PathBuf>,
    segment_tier_config: Option<PathBuf>,
    replication_config: Option<PathBuf>,
    rate_limit_config: Option<PathBuf>,
    model_config: Option<PathBuf>,
    fuseki_config: Option<PathBuf>,
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Readiness {
    Degraded,
    IgnoreFailed,
    RequireAll,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dataset {
    name: String,
    storage: Storage,
    text: Option<Setting>,
    geo: Option<Setting>,
    guard: Option<Setting>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Storage {
    Memory,
    Persistent(PathBuf),
    Registered,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Setting {
    Default,
    File(PathBuf),
}

impl Setting {
    fn add(self, name: &str, values: &mut Vec<String>) {
        values.push(match self {
            Self::Default => name.into(),
            Self::File(path) => format!("{name}={}", path.display()),
        });
    }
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

// Canonicalize existing path components without creating a database. A path
// below a missing directory may still alias another through a symlink or "..".
fn database_key(path: &str) -> Result<PathBuf> {
    let mut key = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == std::path::Component::ParentDir {
            key.pop();
        } else {
            key.push(part);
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
        let key = database_key(path)?;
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
    let mut files = Vec::new();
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
    if !generated_auth {
        check(&a.auth_config, "auth", &|path| {
            #[cfg(feature = "auth")]
            {
                auth::Auth::check_file(path)
            }
            #[cfg(not(feature = "auth"))]
            {
                let _ = path;
                bail!("auth unavailable")
            }
        })?;
    }
    #[cfg(feature = "backup")]
    check(&a.backup_config, "backup", &|p| {
        backup::validate_file(&backup::config::load(p)?, &a.data)
    })?;
    #[cfg(feature = "backup")]
    check(&a.segment_tier_config, "segment tier", &|p| {
        sparkles::backup::segments::SegmentTierConfig::load(p).map(drop)
    })?;
    let limits = ratelimit::Sources {
        file: a.rate_limit_config.clone(),
        flags: a.rate_limit.clone(),
        trusted_proxies: a.rate_limit_trusted_proxy.clone(),
        trusted_proxy_header: a.rate_limit_trusted_proxy_header.clone(),
        auth: a.auth_config.is_some(),
    };
    limits
        .load()
        .map_err(|_| anyhow::anyhow!("invalid rate limit configuration"))?;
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
    let model =
        settings::server::preview(&a.data, a.settings.as_deref(), &a.models, outbound.clone())
            .map_err(|_| {
                anyhow::anyhow!("invalid settings, model configuration or secret reference")
            })?;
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

/// Resolve once before initializing telemetry, opening a store or generating files.
/// Clap retains the distinction between a default and an explicit equal value.
pub(crate) fn compile(cli: &mut crate::Cli, m: &clap::ArgMatches) -> Result<Value> {
    let crate::Cmd::Serve(a) = &mut cli.cmd else {
        unreachable!("deployment plans apply only to serve")
    };
    let deployment = match &a.deployment {
        Some(path) => serde_json::from_slice::<Deployment>(&std::fs::read(path)?).map_err(|e| {
            anyhow::anyhow!(
                "invalid deployment at line {}, column {}",
                e.line(),
                e.column()
            )
        })?,
        None => Deployment {
            version: 1,
            server: Server::default(),
            datasets: vec![],
            locked: Default::default(),
        },
    };
    ensure!(
        deployment.version == 1,
        "unsupported deployment version {}",
        deployment.version
    );
    let mut provenance = BTreeMap::new();
    let mut locked = deployment.locked.clone();
    let s = deployment.server;
    let source = |key: &str| match m.value_source(key) {
        Some(ValueSource::CommandLine) => Some("flag"),
        Some(ValueSource::EnvVariable) => Some("environment"),
        _ => None,
    };
    macro_rules! layer {
        ($key:literal,$id:expr,$slot:expr,$declared:expr) => {{
            let v = $declared;
            let lock = locked.remove($key);
            ensure!(!lock || v.is_some(), "locked setting {} has no value", $key);
            let explicit = source($id);
            if let Some(value) = v {
                if explicit.is_none() {
                    $slot = value;
                } else {
                    ensure!(
                        !lock || $slot == value,
                        "locked setting {} conflicts with override",
                        $key
                    );
                }
                provenance.insert($key, explicit.unwrap_or("deployment"));
            } else {
                provenance.insert($key, explicit.unwrap_or("default"));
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
    ensure!(locked.is_empty(), "unrecognized deployment lock");
    let mut dataset_sources = BTreeMap::new();
    for spec in a.mem.iter().chain(&a.loc) {
        dataset_sources.insert(startup::step_dataset(spec).to_owned(), "flag");
    }
    for ds in deployment.datasets {
        dataset_sources.insert(ds.name.clone(), "deployment");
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
                setting.add(&ds.name, specs);
            }
        }
    }
    let mut generated_auth = false;
    if let Some(path) = &a.fuseki_config {
        let converted = fuseki_config::prepare_serve(path, &a.data, a.auth_config.is_some())?;
        for ds in &converted.plan.datasets {
            dataset_sources.insert(ds.name.clone(), "fuseki");
        }
        let f = &converted.additions;
        a.mem.extend_from_slice(&f.mem);
        a.loc.extend_from_slice(&f.loc);
        a.text.extend_from_slice(&f.text);
        a.geo.extend_from_slice(&f.geo);
        a.rdfs.extend_from_slice(&f.rdfs);
        if a.timeout.is_none() && f.timeout.is_some() {
            a.timeout = f.timeout;
            provenance.insert("timeout", "fuseki");
        }
        if a.update_timeout.is_none() && f.update_timeout.is_some() {
            a.update_timeout = f.update_timeout;
            provenance.insert("updateTimeout", "fuseki");
        }
        if f.read_only && !a.read_only {
            ensure!(
                !deployment.locked.contains("readOnly"),
                "Fuseki conflicts with locked readOnly"
            );
            a.read_only = true;
            provenance.insert("readOnly", "fuseki");
        }
        if f.auth_config.is_some() {
            generated_auth = true;
            a.auth_config = f.auth_config.clone();
            provenance.insert("authConfig", "fuseki");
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
    let datasets = datasets(a, a.prepared.as_ref())?;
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
    a.tls.open()?;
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
    crate::tools::jsonld::local_documents(&a.jsonld_context)?;
    #[cfg(feature = "fmt")]
    ensure!(a.format_timeout > 0., "--format-timeout must be positive");
    ensure!(a.view_pass_timeout > 0., "invalid --view-pass-timeout");
    // Declared prefixes count against the resolved limit during preview and
    // every later settings reload, including when a deployment overrides it.
    settings::prefixes::set_max(store.max_prefixes);
    let files = validate_files(a, generated_auth)?;
    let watch = watch_config_enabled(a.watch_config, !a.reloadable_files().is_empty());
    let caches = server_memory::cache_sizes(&flags);
    let derived_tables = server_memory::derived_table_cache_bytes(&flags);
    let pool = server_memory::pool_capacity(
        a.total_query_memory_mb,
        flags.memory_profile,
        &caches,
        derived_tables,
    );
    if let Some(work) = pool {
        let vector_mb = store
            .vector_memory_mb
            .unwrap_or_else(server_memory::default_vector_memory_mb);
        let geo_mb = a.geo_mb.unwrap_or_else(server_memory::default_geo_mb);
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
            "metricsAddr": a.metrics_addr, "boltBind": bolt_bind, "readOnly": a.read_only, "timeout": a.timeout.unwrap_or(60.),
            "shutdownGrace": a.shutdown_grace, "watchConfig": watch, "readiness": ready,
            "allowOpenNetwork": a.allow_open_network, "auth": a.auth_config.is_some(),
        },
        "datasets": datasets, "datasetSources": dataset_sources, "files": files, "references": references,
        "secretReferences": vec!["<redacted>"; secrets],
        "provenance": provenance, "locked": deployment.locked,
        "memory": {
            "overrides": overrides,
            "queryMemoryMb": server_memory::query_memory_mb(a.query_memory_mb, flags.memory_profile, pool),
            "poolBytes": pool, "blockCacheBytes": caches.blocks, "resultCacheBytes": caches.results
        },
        "skipped": ["bind listeners", "acquire catalog and store locks", "open registered datasets",
            "validate stored data", "resolve runtime secrets"]
    });
    plan["server"].as_object_mut().unwrap().extend(limits);
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::FromArgMatches;

    fn plan(args: &[&str]) -> Result<Value> {
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(crate::THREAD_STACK)
                .spawn_scoped(scope, || parse(args))
                .unwrap()
                .join()
                .unwrap()
        })
    }

    fn parse(args: &[&str]) -> Result<Value> {
        let m = crate::cli::command().try_get_matches_from(
            ["sparkles", "serve", "--dry-run"]
                .into_iter()
                .chain(args.iter().copied()),
        )?;
        let serve = m.subcommand_matches("serve").unwrap();
        let mut cli = crate::Cli::from_arg_matches(&m)?;
        compile(&mut cli, serve)
    }

    #[test]
    fn deployment_limits_are_optional_typed_and_lockable() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        let path = input.to_str().unwrap();
        let args = ["--deployment", path];
        std::fs::write(&input, r#"{"version":1}"#).unwrap();
        assert_eq!(plan(&args).unwrap(), plan(&[]).unwrap());
        let limits = json!({
            "maxRows": 7, "maxRowsProduced": 0, "maxResultMb": 5,
            "maxUpdateBodyMb": 6, "maxUploadMb": 9, "maxDecompressedMb": 11,
            "classifyMemoryMb": 22, "maxOntologyTriples": 13,
            "maxDatasetMb": 8, "maxMemDatasetMb": 12, "minFreeDiskMb": 0,
            "maxTasks": 3, "maxClones": 1, "openThreads": 2,
            "querySpillMb": 33, "spillMaxMb": 45, "queryAdmissionWait": 0.25,
            "streamIdleTimeout": 0.5, "streamTransferTimeout": 8.0,
            "updateTimeout": 1.5, "maxTimeout": 22.0, "cacheMb": 9,
            "vectorMemoryMb": 7, "geoMb": 8, "maxLiveQueries": 3, "memoryProfile":"small"
        });
        std::fs::write(
            &input,
            json!({"version":1,"server":limits,
            "locked":["maxRows","cacheMb"]})
            .to_string(),
        )
        .unwrap();
        let resolved = plan(&args).unwrap();
        for (k, v) in limits.as_object().unwrap() {
            assert_eq!(resolved["server"][k], *v, "{k}");
            assert_eq!(resolved["provenance"][k], "deployment", "{k}");
        }
        assert_eq!(resolved["memory"]["blockCacheBytes"], 9 << 20);
        assert_eq!(resolved["memory"]["queryMemoryMb"], 1024);
        for flag in ["--max-rows", "--cache-mb"] {
            assert!(
                plan(&["--deployment", path, flag, "2"])
                    .unwrap_err()
                    .to_string()
                    .contains("locked")
            );
        }
        let over = plan(&["--deployment", path, "--max-rows", "7", "--max-tasks", "4"]).unwrap();
        assert_eq!(over["server"]["maxTasks"], 4);
        assert_eq!(over["provenance"]["maxTasks"], "flag");
    }

    #[test]
    fn deployment_checks_retained_and_total_pool_capacity() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        let args = ["--deployment", input.to_str().unwrap()];
        let half = 1_u64 << 43; // 2^63 bytes in MiB.
        for (server, message) in [
            (json!({"cacheMb": half, "resultCacheMb": half}), "retained"),
            (json!({"cacheMb": half, "vectorMemoryMb": half}), "retained"),
            #[cfg(feature = "geo")]
            (json!({"cacheMb": half, "geoMb": half}), "retained"),
            #[cfg(feature = "reasoning")]
            (
                json!({"cacheMb": half, "derivedTableCacheMb": half}),
                "retained",
            ),
            (
                json!({"cacheMb": half, "totalQueryMemoryMb": half}),
                "combined",
            ),
        ] {
            std::fs::write(&input, json!({"version":1,"server":server}).to_string()).unwrap();
            let error = plan(&args).unwrap_err().to_string();
            assert!(
                error.contains(message) && error.contains("overflow"),
                "{error}"
            );
        }
        // An explicit zero disables the pool, so startup has no retained allowance.
        std::fs::write(
            &input,
            json!({"version":1,"server":{
                "cacheMb":half, "resultCacheMb":half, "totalQueryMemoryMb":0
            }})
            .to_string(),
        )
        .unwrap();
        assert!(plan(&args).unwrap()["memory"]["poolBytes"].is_null());
    }

    #[test]
    fn deployment_reason_threads_requires_reasoning() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        std::fs::write(&input, r#"{"version":1,"server":{"reasonThreads":3}}"#).unwrap();
        let result = plan(&["--deployment", input.to_str().unwrap()]);
        #[cfg(feature = "reasoning")]
        assert_eq!(result.unwrap()["server"]["reasonThreads"], 3);
        #[cfg(not(feature = "reasoning"))]
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("invalid deployment")
        );
    }

    #[test]
    fn deployment_refuses_bad_limits_before_startup() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        for invalid in [
            json!({"maxRows":-1}),
            json!({"maxRow":2}),
            json!({"maxTasks":1.5}),
            json!({"maxDatasetMb":1_u64<<44}),
            json!({"streamTransferTimeout":0}),
            json!({"streamIdleTimeout":-1}),
            json!({"openThreads":0}),
            json!({"idleUnload":0}),
            json!({"classifyMemoryMb":0}),
            json!({"viewThreads":0}),
            json!({"spillMaxMb":0}),
            json!({"queryAdmissionWait":-0.1}),
            json!({"updateTimeout":1e30}),
        ] {
            std::fs::write(&input, json!({"version":1,"server":invalid}).to_string()).unwrap();
            assert!(
                plan(&["--deployment", input.to_str().unwrap()]).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn deployment_and_fuseki_share_one_read_only_plan() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        let data = root.path().join("absent");
        let fuseki = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../testsuite/fuseki/jena/examples/config-1-mem.ttl");
        std::fs::write(&input,json!({
            "version":1,"server":{"data":data,"fusekiConfig":fuseki,"watchConfig":true,"port":3100,"readiness":"requireAll"},
            "datasets":[{"name":"scratch","storage":"memory"}],"locked":["readiness"]
        }).to_string()).unwrap();
        let path = input.to_str().unwrap();
        let result = plan(&[
            "--deployment",
            path,
            "--port",
            "3030",
            "--watch-config=false",
            "--model-secret",
            "hidden=env:DO_NOT_PRINT",
        ])
        .unwrap();
        assert_eq!(result["datasets"]["dataset"]["storage"], "memory");
        assert_eq!(result["datasets"]["scratch"]["storage"], "memory");
        assert_eq!(result["server"]["port"], 3030);
        assert_eq!(result["provenance"]["port"], "flag");
        assert_eq!(result["server"]["watchConfig"], false);
        assert_eq!(result["server"]["readiness"], "requireAll");
        assert_eq!(result["provenance"]["totalQueryMemoryMb"], "default");
        assert!(!result.to_string().contains("DO_NOT_PRINT"));
        assert!(plan(&["--deployment", path, "--ready-ignore-failed"]).is_err());
        assert!(plan(&["--deployment", path, "--mem", "dataset"]).is_err());
        assert!(!data.exists());
    }

    #[cfg(feature = "backup")]
    #[test]
    fn a_segment_tier_is_checked_like_a_start_and_not_watched() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("tier.toml");
        let data = root.path().join("absent");
        let id = "5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10";
        let write = |id: &str, more: &str| {
            let text = format!(
                "version = 1\ncache_mb = 64\n[backend]\ntype = \"s3\"\nid = \"{id}\"\n\
                 bucket = \"segments\"\n{more}\n"
            );
            std::fs::write(&file, text).unwrap();
        };
        let tier = file.to_str().unwrap();
        let args = [
            "--data",
            data.to_str().unwrap(),
            "--segment-tier-config",
            tier,
        ];
        // Credentials are read at the start, so a dry run does not need them.
        let keys = root.path().join("keys.json").display().to_string();
        write(
            id,
            &format!("credentials = {{ source = \"file\", path = {keys:?} }}"),
        );
        let p = plan(&args).unwrap();
        assert_eq!(p["references"]["segmentTierConfig"], tier);
        assert_eq!(p["files"], json!([tier]));
        assert_eq!(p["server"]["watchConfig"], false);
        assert!(!data.exists());
        let settings = root.path().join("rate.json");
        std::fs::write(&settings, "{}").unwrap();
        let with_limits = [
            &args[..],
            &["--rate-limit-config", settings.to_str().unwrap()],
        ];
        let p = plan(&with_limits.concat()).unwrap();
        assert_eq!(p["server"]["watchConfig"], cfg!(unix));
        for (id, more) in [
            ("00000000-0000-0000-0000-000000000000", ""),
            (id, "prefix = \"a/../b\""),
            (id, "endpoint = \"minio:9000\""),
            (id, "endpoint = \"http://minio:9000\""),
        ] {
            write(id, more);
            let error = plan(&args).unwrap_err().to_string();
            assert!(error.contains("segment tier"), "{more}: {error}");
        }
    }

    #[cfg(all(feature = "text", feature = "geo", feature = "shacl"))]
    #[test]
    fn index_and_guard_sources_are_checked_without_installing() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("deployment.json");
        let guard = root.path().join("guard.json");
        let data = root.path().join("absent");
        std::fs::write(
            &guard,
            r#"{"mode":"reject","shapes":{"source":"shapes.ttl"}}"#,
        )
        .unwrap();
        let input = json!({
            "version":1, "server":{"data":data},
            "datasets":[{"name":"demo","storage":"memory","text":"default","geo":"default","guard":{"file":guard}}]
        });
        std::fs::write(&file, input.to_string()).unwrap();
        let args = ["--deployment", file.to_str().unwrap()];
        assert!(plan(&args).is_err());
        std::fs::write(
            root.path().join("shapes.ttl"),
            "<urn:S> a <http://www.w3.org/ns/shacl#NodeShape> .",
        )
        .unwrap();
        let p = plan(&args).unwrap();
        assert_eq!(p["datasetSources"]["demo"], "deployment");
        assert_eq!(
            p["datasets"]["demo"]["guard"],
            input["datasets"][0]["guard"]
        );
        assert_eq!(p["datasets"]["demo"]["text"], "default");
        assert!(!data.exists());
    }

    #[test]
    fn deployment_environment_and_flags_respect_locks() {
        const CHILD: &str = "SPARKLES_TEST_DEPLOYMENT";
        if std::env::var_os(CHILD).is_some() {
            let root = tempfile::tempdir().unwrap();
            let file = root.path().join("test.json");
            let path = file.to_str().unwrap();
            std::fs::write(
                &file,
                r#"{"version":1,"server":{"port":3100,"streamIdleTimeout":7}}"#,
            )
            .unwrap();
            let p = plan(&["--deployment", path]).unwrap();
            assert_eq!(p["server"]["port"], 3200);
            assert_eq!(p["provenance"]["port"], "environment");
            assert_eq!(p["provenance"]["streamIdleTimeout"], "environment");
            assert_eq!(p["server"]["streamIdleTimeout"], 3.5);
            assert_eq!(p["memory"]["overrides"], json!({}));
            std::fs::write(
                &file,
                r#"{"version":1,"server":{"port":3100},"locked":["port"]}"#,
            )
            .unwrap();
            assert!(plan(&["--deployment", path]).is_err());
            let p = plan(&[
                "--deployment",
                path,
                "--port",
                "3100",
                "--query-memory-mb",
                "0",
            ])
            .unwrap();
            assert_eq!(p["provenance"]["port"], "flag");
            assert_eq!(p["memory"]["overrides"], json!({"queryMemoryMb":0}));
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("deployment_environment_and_flags_respect_locks")
            .env(CHILD, "1")
            .env("SPARKLES_PORT", "3200")
            .env("SPARKLES_STREAM_IDLE_TIMEOUT", "3.5")
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn refuses_unknown_versions_bad_references_and_two_writers() {
        let root = tempfile::tempdir().unwrap();
        let input = root.path().join("deployment.json");
        std::fs::write(&input, r#"{"version":2}"#).unwrap();
        assert!(plan(&["--deployment", input.to_str().unwrap()]).is_err());
        assert!(plan(&["--loc", "one=shared", "--loc", "two=other/../shared"]).is_err());
        assert!(plan(&["--rate-limit-config", "missing-policy.json"]).is_err());
        assert!(plan(&["--require-all-datasets", "--ready-ignore-failed"]).is_err());
        assert!(plan(&["--validate", "ds=missing-guard.json"]).is_err());
        assert!(plan(&["--mem", "ds", "--validate", "ds"]).is_err());
        #[cfg(feature = "fmt")]
        assert!(plan(&["--format-timeout", "0"]).is_err());
        assert!(plan(&["--host", "0.0.0.0"]).is_err());
    }
}
