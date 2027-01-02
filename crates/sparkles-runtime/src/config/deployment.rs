//! The shared version 1 document shape. Decoding never opens server resources.
use super::{
    Documents,
    instances::{Instance, Instances, Published, Web},
    layout::StorageLayout,
};
use crate::server_memory;
use anyhow::{Context, Result, bail, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Deployment {
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    #[serde(rename = "$schema")]
    _schema: Option<String>,
    #[serde(default, rename = "include")]
    _include: Vec<PathBuf>,
    #[serde(default)]
    pub instances: BTreeMap<String, Instance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Web")]
    pub web: Option<Web>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "StorageLayout")]
    pub storage: Option<StorageLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Dashboards")]
    pub dashboards: Option<Dashboards>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "crate::settings::switches::OutboundSettings")]
    pub outbound: Option<crate::settings::switches::OutboundSettings>,
    #[serde(default)]
    #[schemars(with = "String")]
    pub default_instance: Option<String>,
    #[serde(default)]
    #[schemars(with = "String")]
    pub startup_instance: Option<String>,
    pub settings: Option<Input>,
    pub models: Option<Input>,
    pub rate_limits: Option<Input>,
    pub connections: Option<Input>,
    pub sources: Option<Input>,
    pub auth: Option<PathBuf>,
    pub backup: Option<PathBuf>,
    pub replication: Option<PathBuf>,
    #[serde(default)]
    pub server: Server,
    #[serde(default)]
    pub datasets: Vec<Dataset>,
    #[serde(default, alias = "locked")]
    pub pinned: BTreeSet<String>,
}

/// The live dashboards that files provide (spec U15).
#[derive(JsonSchema, Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Dashboards {
    pub provisioning: Provisioning,
}

/// Directories of read-only dashboard definitions. A relative path is resolved
/// against the directory of the file that declares it.
#[derive(JsonSchema, Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Provisioning {
    pub dirs: Vec<PathBuf>,
}

impl Dashboards {
    /// The variable holds directories in the syntax of `PATH`.
    pub const ENV: &str = "SPARKLES_DASHBOARD_DIRS";

    /// The directories of [`Self::ENV`], unless it is unset or names none.
    pub fn from_env() -> Option<Self> {
        Self::split(&std::env::var_os(Self::ENV)?)
    }

    fn split(value: &std::ffi::OsStr) -> Option<Self> {
        let dirs: Vec<_> = std::env::split_paths(value)
            .filter(|dir| !dir.as_os_str().is_empty())
            .collect();
        (!dirs.is_empty()).then_some(Self {
            provisioning: Provisioning { dirs },
        })
    }
}

#[derive(JsonSchema, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Server {
    pub data: Option<PathBuf>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub timeout: Option<f64>,
    pub shutdown_grace: Option<f64>,
    pub watch_config: Option<bool>,
    pub read_only: Option<bool>,
    pub lock_config: Option<bool>,
    pub readiness: Option<Readiness>,
    pub query_memory_mb: Option<u64>,
    pub total_query_memory_mb: Option<u64>,
    pub max_timeout: Option<f64>,
    pub update_timeout: Option<f64>,
    pub query_admission_wait: Option<f64>,
    pub classify_memory_mb: Option<u64>,
    pub max_ontology_triples: Option<usize>,
    pub max_rows: Option<usize>,
    pub max_rows_produced: Option<u64>,
    pub max_query_body_mb: Option<u64>,
    pub max_update_body_mb: Option<u64>,
    pub max_admin_body_mb: Option<u64>,
    pub max_upload_mb: Option<u64>,
    pub max_decompressed_mb: Option<u64>,
    pub max_result_mb: Option<u64>,
    pub max_export_mb: Option<u64>,
    pub max_live_queries: Option<usize>,
    pub max_live_queries_per_principal: Option<usize>,
    pub view_threads: Option<std::num::NonZeroUsize>,
    pub view_pass_timeout: Option<f64>,
    pub reason_max_derived: Option<usize>,
    pub geo_op_vertices: Option<u64>,
    pub schema_max_entries: Option<usize>,
    pub format_max_mb: Option<u64>,
    pub format_memory_mb: Option<u64>,
    pub format_timeout: Option<f64>,
    pub spill_max_mb: Option<u64>,
    pub query_spill_mb: Option<u64>,
    pub views_memory_mb: Option<u64>,
    pub reason_cache_triples: Option<usize>,
    pub geo_mb: Option<u64>,
    pub min_free_disk_mb: Option<u64>,
    pub max_mem_dataset_mb: Option<u64>,
    pub max_dataset_mb: Option<u64>,
    pub max_tasks: Option<usize>,
    pub max_clones: Option<usize>,
    pub open_threads: Option<u32>,
    pub idle_unload: Option<u32>,
    pub backup_max_tasks: Option<usize>,
    pub reason_threads: Option<usize>,
    pub reason_max_inferred: Option<usize>,
    pub metrics_max_datasets: Option<usize>,
    pub memory_profile: Option<server_memory::Profile>,
    pub cache_mb: Option<u64>,
    pub result_cache_mb: Option<u64>,
    pub service_cache_mb: Option<u64>,
    pub history_cache_mb: Option<u64>,
    pub derived_table_cache_mb: Option<u64>,
    pub service_cache_disk_mb: Option<u64>,
    pub vector_memory_mb: Option<u64>,
    pub algo_threads: Option<usize>,
    pub algo_max_threads_per_call: Option<usize>,
    pub algo_cache_mb: Option<u64>,
    pub algo_exact_betweenness_max: Option<usize>,
    pub history_max_generations: Option<usize>,
    pub change_log_mb: Option<u64>,
    pub max_snapshots: Option<usize>,
    pub max_branches: Option<usize>,
    pub max_branch_depth: Option<usize>,
    pub max_prefixes: Option<usize>,
    pub pattern_memory_mb: Option<usize>,
    pub stream_idle_timeout: Option<f64>,
    pub stream_transfer_timeout: Option<f64>,
    pub settings: Option<PathBuf>,
    pub auth_config: Option<PathBuf>,
    pub backup_config: Option<PathBuf>,
    pub segment_tier_config: Option<PathBuf>,
    pub replication_config: Option<PathBuf>,
    pub rate_limit_config: Option<PathBuf>,
    pub model_config: Option<PathBuf>,
    pub fuseki_config: Option<PathBuf>,
}

#[derive(JsonSchema, Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Readiness {
    Degraded,
    IgnoreFailed,
    RequireAll,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dataset {
    pub name: String,
    pub storage: Storage,
    pub text: Option<Setting>,
    pub geo: Option<Setting>,
    pub guard: Option<Setting>,
}

#[derive(JsonSchema, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Storage {
    Memory,
    Persistent(PathBuf),
    #[schemars(skip)]
    Registered,
}

#[derive(JsonSchema, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Setting {
    Default,
    File(PathBuf),
}

#[derive(JsonSchema, Deserialize)]
#[serde(untagged)]
pub enum Input {
    File(PathBuf),
    Inline(serde_json::Map<String, Value>),
}

/// Check the closed document shape without following any server references.
pub fn decode(docs: &mut Documents, insecure: bool) -> Result<(Deployment, Published)> {
    if let (Some(old), Some(new)) = (docs.origins.get("locked"), docs.origins.get("pinned")) {
        bail!(
            "conflicting locked in {} and pinned in {}",
            old.display(),
            new.display()
        );
    }
    for key in [
        "settings",
        "models",
        "connections",
        "sources",
        "rateLimits",
        "auth",
        "backup",
        "replication",
    ] {
        if let Some(v) = docs.fields.get(key) {
            ensure!(
                !v.is_null() && v.as_str() != Some(""),
                "invalid {key} section"
            );
        }
    }
    // Serde also accepts structs as positional arrays, bypassing checks by field name.
    if let Some(server) = docs.fields.get("server") {
        ensure!(
            server.is_object(),
            "invalid deployment configuration: server must be an object"
        );
    }
    if let Some(dashboards) = docs.fields.get("dashboards") {
        ensure!(
            dashboards.is_object() && dashboards.get("provisioning").is_none_or(Value::is_object),
            "invalid deployment configuration: dashboards and dashboards.provisioning must be objects"
        );
    }
    if let Some(Value::Array(datasets)) = docs.fields.get("datasets") {
        ensure!(
            datasets.iter().all(Value::is_object),
            "invalid deployment configuration: each dataset must be an object"
        );
    }
    let resolved = Instances::resolve(docs, insecure)?;
    // The runtime already decoded each entry against its own source path.
    docs.fields.remove("instances");
    let fields = std::mem::take(&mut docs.fields);
    let mut deployment: Deployment = serde_json::from_value(Value::Object(fields))
        .context("invalid deployment configuration")?;
    ensure!(deployment.version == 1, "unsupported deployment version");
    if let Some(dashboards) = &mut deployment.dashboards {
        let base = docs
            .origins
            .get("dashboards")
            .and_then(|file| file.parent())
            .context("missing dashboards origin")?;
        for dir in &mut dashboards.provisioning.dirs {
            ensure!(
                !dir.as_os_str().is_empty(),
                "empty directory in dashboards.provisioning.dirs"
            );
            *dir = std::path::absolute(base.join(&*dir))?;
        }
    }
    deployment.instances = resolved.entries;
    Ok((deployment, resolved.published))
}

impl Deployment {
    /// Protect both document-relative references and paths passed through
    /// unchanged by the serve plan, which the server opens relative to cwd.
    #[doc(hidden)]
    pub fn recovery_paths(&self, docs: &Documents) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let protect = |paths: &mut Vec<PathBuf>, section: &str, path: &Path| -> Result<()> {
            let dir = docs
                .origins
                .get(section)
                .and_then(|p| p.parent())
                .context("missing deployment origin")?;
            let declared = dir.join(path);
            if path.is_relative() {
                let working = std::path::absolute(path)?;
                if working != declared {
                    paths.push(working);
                }
            }
            paths.push(declared);
            Ok(())
        };
        let mut storage = Vec::new();
        let mut policy = Vec::new();
        let server = &self.server;
        if let Some(path) = &server.data {
            protect(&mut storage, "server", path)?;
        }
        for path in [
            &server.settings,
            &server.auth_config,
            &server.backup_config,
            &server.segment_tier_config,
            &server.replication_config,
            &server.rate_limit_config,
            &server.model_config,
            &server.fuseki_config,
        ]
        .into_iter()
        .flatten()
        {
            protect(&mut policy, "server", path)?;
        }
        for ds in &self.datasets {
            if let Storage::Persistent(path) = &ds.storage {
                protect(&mut storage, "datasets", path)?;
            }
            for setting in [&ds.text, &ds.geo, &ds.guard].into_iter().flatten() {
                if let Setting::File(path) = setting {
                    protect(&mut policy, "datasets", path)?;
                }
            }
        }
        // Decoding already resolved these against the declaring file.
        policy.extend(
            self.dashboards
                .iter()
                .flat_map(|d| d.provisioning.dirs.iter().cloned()),
        );
        for (section, input) in [
            ("settings", &self.settings),
            ("models", &self.models),
            ("connections", &self.connections),
            ("sources", &self.sources),
            ("rateLimits", &self.rate_limits),
        ] {
            if let Some(Input::File(path)) = input {
                protect(&mut policy, section, path)?;
            }
        }
        for (section, path) in [
            ("auth", &self.auth),
            ("backup", &self.backup),
            ("replication", &self.replication),
        ] {
            if let Some(path) = path {
                protect(&mut policy, section, path)?;
            }
        }
        Ok((storage, policy))
    }
}

/// Read only client targets after validating the complete deployment document.
pub fn client(docs: &mut Documents, insecure: bool) -> Result<Instances> {
    let (d, published) = decode(docs, insecure)?;
    Ok(Instances {
        published,
        entries: d.instances,
        default: d.default_instance,
        startup: d.startup_instance,
        storage: d.storage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recovery_paths_cover_each_sections_source_and_the_working_directory() -> Result<()> {
        let mut docs = Documents::read_using(&["root/app.json".into()], |path| {
            Ok(if path.ends_with("app.json") {
                json!({"version":1,"include":["shared/site.json"],"server":{"data":"catalog"}})
            } else {
                json!({"version":1,"auth":"rules.json","dashboards":{"provisioning":{"dirs":["boards"]}},"datasets":[{"name":"foo","storage":{"persistent":"store"},"guard":{"file":"guard.json"}}]})
            })
        })?;
        let (deployment, _) = decode(&mut docs, false)?;
        let (storage, policy) = deployment.recovery_paths(&docs)?;
        assert_eq!(
            storage,
            [
                std::path::absolute("catalog")?,
                PathBuf::from("root/catalog"),
                std::path::absolute("store")?,
                PathBuf::from("root/shared/store")
            ]
        );
        assert_eq!(
            policy,
            [
                std::path::absolute("guard.json")?,
                PathBuf::from("root/shared/guard.json"),
                std::path::absolute("root/shared/boards")?,
                std::path::absolute("rules.json")?,
                PathBuf::from("root/shared/rules.json")
            ]
        );
        Ok(())
    }

    #[test]
    fn dashboard_directories_are_typed_and_split_like_a_path() -> Result<()> {
        let read = |dashboards: Value| {
            let mut docs = Documents::read_using(&["deployment.json".into()], |_| {
                Ok(json!({"version":1,"dashboards":dashboards}))
            })?;
            anyhow::Ok(decode(&mut docs, false)?.0.dashboards.unwrap())
        };
        assert_eq!(read(json!({}))?, Dashboards::default());
        let dirs = [PathBuf::from("/etc/boards"), PathBuf::from("boards")];
        let declared = read(json!({"provisioning":{"dirs":dirs}}))?;
        assert_eq!(
            declared.provisioning.dirs,
            [dirs[0].clone(), std::path::absolute("boards")?]
        );
        for bad in [
            json!({"provisioning":{"dirs":[""]}}),
            json!({"provisioning":{"dirs":"boards"}}),
            json!({"provisioning":{"watch":true}}),
            json!({"dirs":["boards"]}),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
        let joined = std::env::join_paths(&dirs)?;
        assert_eq!(Dashboards::split(&joined).unwrap().provisioning.dirs, dirs);
        assert_eq!(Dashboards::split("".as_ref()), None);
        Ok(())
    }

    #[test]
    fn client_rejects_positional_structs() {
        for document in [
            json!({"version":1,"web":["east","local",[]]}),
            json!({"version":1,"server":[]}),
            json!({"version":1,"server":null}),
            json!({"version":1,"server":"localhost"}),
            json!({"version":1,"storage":["xdg"]}),
            json!({"version":1,"dashboards":null}),
            json!({"version":1,"dashboards":[{"dirs":["boards"]}]}),
            json!({"version":1,"dashboards":{"provisioning":[["boards"]]}}),
            json!({"version":1,"instances":{"desk":{
                "kind":"embedded","environment":"local","storage":["native"]
            }}}),
            json!({"version":1,"datasets":[["ds","memory",null,null,null]]}),
        ] {
            let mut docs =
                Documents::read_using(&["deployment.json".into()], |_| Ok(document.clone()))
                    .unwrap();
            assert!(client(&mut docs, false).is_err(), "{document}");
        }
    }
}
