//! The model store of the server and its local embedding models (spec F12).
//!
//! * `serve --models-dir DIR` (default `<data>/models`) names the store of
//!   [`sparkles_modelstore`]: snapshots under `DIR/<owner>/<name>/<revision>/`, each with
//!   a `sparkles-manifest.json`. The store may be read-only, such as a Nix store path.
//! * `serve --models-download on` lets the server download a pinned snapshot that a
//!   `local` provider names and the store lacks, through the outbound policy. The
//!   default `off` only reads what `sparkles models pull` or the operator put there.
//! * A `local` provider's models run in the process through `sparkles-embed` (cargo
//!   feature `embed-local`). [`LocalModels`] keeps one runtime per provider and model,
//!   created at first use, and replaces it when the model's settings change.
//! * [`ServerProviders`] resolves the `provider` of a vector index's `embedding`: a local
//!   model, or the embeddings endpoint and key of an `openai` or `ollama` provider.

use parking_lot::Mutex;
use serde_json::{Value, json};
use sparkles::outbound::OutboundPolicy;
use sparkles::vector::embed::client::CallError;
use sparkles::vector::embed::{Providers, Target};
use sparkles_modelstore::{HttpClient, HttpResponse, ModelStore, SnapshotId};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use crate::models::{Kind, ModelsConfig};
use crate::state::AppState;

/// Whether the server may download snapshots.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Download {
    /// only snapshots already in the store or in a model's `path`
    #[default]
    Off,
    /// pinned revisions a local provider names, through the outbound policy
    On,
}

/// `serve --models-dir` and `--models-download`.
#[derive(clap::Args, Clone, Debug, Default)]
pub struct ModelStoreArgs {
    /// The model store: downloaded snapshots under DIR/<owner>/<name>/<revision>/
    /// [default: <data>/models]. It may be read-only
    #[arg(long, value_name = "DIR", env = "SPARKLES_MODELS_DIR")]
    pub models_dir: Option<PathBuf>,
    /// Whether the server downloads a pinned snapshot that a local provider names and
    /// the store lacks, through the outbound policy (off: only snapshots already there)
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        default_value = "off",
        env = "SPARKLES_MODELS_DOWNLOAD"
    )]
    pub models_download: Download,
}

/// The outbound policy of model downloads: the server's destinations and private
/// address rules, with ceilings and timeouts that fit files of several gigabytes.
pub fn download_policy(base: &OutboundPolicy) -> OutboundPolicy {
    OutboundPolicy {
        max_response_bytes: 64 << 30,
        max_request_bytes: 64 << 30,
        timeout: Duration::from_secs(6 * 3600),
        request_timeout: Duration::from_secs(6 * 3600),
        ..base.for_ai()
    }
}

/// The store's HTTP client on an outbound policy: every request and every redirect hop
/// is checked against it.
pub struct OutboundClient(pub OutboundPolicy);

impl HttpClient for OutboundClient {
    fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<HttpResponse, String> {
        let (status, body) = sparkles::outbound::get_stream(&self.0, url, headers, self.0.timeout)
            .map_err(|f| f.to_string())?;
        Ok(HttpResponse { status, body })
    }
}

/// The resolved settings of one local model, compared to notice a change.
#[derive(Clone, Debug, PartialEq)]
struct LocalSpec {
    source: Source,
    dtype: String,
    threads: usize,
    idle_unload_secs: u64,
    dimensions: Option<usize>,
    max_tokens: Option<usize>,
    query_prefix: Option<String>,
    document_prefix: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
enum Source {
    Store(SnapshotId),
    Path(PathBuf),
}

/// The default threads and idle time of a local model.
pub const DEFAULT_THREADS: usize = 2;
pub const DEFAULT_IDLE_UNLOAD_SECS: u64 = 600;

fn local_spec(cfg: &ModelsConfig, provider: &str, model: &str) -> Result<LocalSpec, String> {
    let p = cfg
        .providers
        .get(provider)
        .ok_or_else(|| format!("no provider named {provider:?} in the model configuration"))?;
    if p.kind != Kind::Local {
        return Err(format!("provider {provider} is not of the local kind"));
    }
    let o = p.models.get(model).ok_or_else(|| {
        format!(
            "provider {provider} defines no model {model:?} (a local provider lists its models)"
        )
    })?;
    // the provider's members are the defaults of its models
    let d = &p.defaults;
    let pick = |a: &Option<String>, b: &Option<String>| a.clone().or_else(|| b.clone());
    let source = match (
        pick(&o.path, &d.path),
        pick(&o.repo, &d.repo),
        pick(&o.revision, &d.revision),
    ) {
        (Some(path), _, _) => Source::Path(PathBuf::from(path)),
        (None, Some(repo), Some(revision)) => Source::Store(SnapshotId { repo, revision }),
        _ => return Err(format!("model {model}: give repo and revision, or path")),
    };
    Ok(LocalSpec {
        source,
        dtype: pick(&o.dtype, &d.dtype).unwrap_or_else(|| "f32".into()),
        threads: o.threads.or(d.threads).unwrap_or(DEFAULT_THREADS),
        idle_unload_secs: o
            .idle_unload_secs
            .or(d.idle_unload_secs)
            .unwrap_or(DEFAULT_IDLE_UNLOAD_SECS),
        dimensions: o.dimensions.or(d.dimensions),
        max_tokens: o.max_tokens.or(d.max_tokens),
        query_prefix: pick(&o.query_prefix, &d.query_prefix),
        document_prefix: pick(&o.document_prefix, &d.document_prefix),
    })
}

#[cfg(feature = "embed-local")]
struct Running {
    spec: LocalSpec,
    embedder: Arc<sparkles_embed::Embedder>,
}

/// The local models of the server.
pub struct LocalModels {
    store: ModelStore,
    download: Download,
    #[cfg(feature = "embed-local")]
    outbound: OutboundPolicy,
    #[cfg(feature = "embed-local")]
    running: Mutex<HashMap<(String, String), Running>>,
    /// snapshots being downloaded, and the last download error of each
    pulls: Mutex<(HashSet<SnapshotId>, HashMap<SnapshotId, String>)>,
}

impl LocalModels {
    pub fn new(dir: PathBuf, download: Download, outbound: OutboundPolicy) -> LocalModels {
        #[cfg(not(feature = "embed-local"))]
        let _ = (download, outbound);
        LocalModels {
            store: ModelStore::new(dir),
            download,
            #[cfg(feature = "embed-local")]
            outbound,
            #[cfg(feature = "embed-local")]
            running: Mutex::new(HashMap::new()),
            pulls: Mutex::new((HashSet::new(), HashMap::new())),
        }
    }

    pub fn dir(&self) -> &Path {
        self.store.root()
    }

    /// A pinned snapshot must agree with its directory. Never download during
    /// validation. A missing snapshot is deferred only under explicit download mode.
    pub fn validate_manifests(&self, cfg: &ModelsConfig) -> anyhow::Result<()> {
        for (name, p) in &cfg.providers {
            if p.kind != Kind::Local {
                continue;
            }
            for model in p.models.keys() {
                match local_spec(cfg, name, model)
                    .map_err(anyhow::Error::msg)?
                    .source
                {
                    Source::Path(path) => anyhow::ensure!(
                        path.is_dir(),
                        "local model directory missing for {name}/{model}"
                    ),
                    Source::Store(id) => {
                        let dir = self.store.dir(&id)?;
                        if self.download == Download::On && !dir.try_exists()? {
                            continue;
                        }
                        let manifest = sparkles_modelstore::read_manifest(&dir)?;
                        anyhow::ensure!(
                            manifest.id == id,
                            "snapshot identity mismatch for {name}/{model}"
                        );
                        anyhow::ensure!(
                            !manifest.files.is_empty(),
                            "empty model manifest for {name}/{model}"
                        );
                        let mut seen = std::collections::HashSet::new();
                        for f in manifest.files {
                            sparkles_modelstore::check_rel_path(&f.path)?;
                            let path = dir.join(&f.path);
                            let meta = path.metadata()?;
                            let digest = sparkles_modelstore::Digest::sha256_hex(&f.sha256)
                                .ok_or_else(|| {
                                    anyhow::anyhow!("invalid model digest for {name}/{model}")
                                })?;
                            anyhow::ensure!(
                                meta.is_file()
                                    && meta.len() == f.size
                                    && seen.insert(f.path)
                                    && digest.of_file(&path)? == digest,
                                "invalid model file for {name}/{model}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The snapshot directory of `spec`, or why there is none yet. A missing snapshot
    /// starts a download in the background when downloads are on.
    #[cfg(feature = "embed-local")]
    fn snapshot(self: &Arc<Self>, source: &Source) -> Result<PathBuf, CallError> {
        let id = match source {
            Source::Path(p) => {
                return if p.is_dir() {
                    Ok(p.clone())
                } else {
                    tracing::error!(target: "sparkles::model_store", "the model directory {} does not exist", p.display());
                    Err(CallError::Fatal(
                        "the directory of the local model does not exist; the server's log holds the details".into(),
                    ))
                };
            }
            Source::Store(id) => id,
        };
        if let Some(s) = self.store.get(id).map_err(|e| {
            tracing::error!(target: "sparkles::model_store", "cannot read the model store: {e}");
            CallError::Fatal(
                "the model store could not be read; the server's log holds the details".into(),
            )
        })? {
            return Ok(s.dir);
        }
        let label = format!("{}@{}", id.repo, id.revision);
        if self.download == Download::Off {
            tracing::warn!(
                target: "sparkles::model_store",
                "the model {label} is not in the store {}",
                self.store.root().display()
            );
            return Err(CallError::Fatal(format!(
                "the model {label} is not in the server's model store; run `sparkles models pull {label}` for that store, or start the server with --models-download on"
            )));
        }
        let mut pulls = self.pulls.lock();
        if !pulls.0.contains(id) {
            pulls.0.insert(id.clone());
            pulls.1.remove(id);
            let me = self.clone();
            let id = id.clone();
            std::thread::Builder::new()
                .name("sparkles-model-pull".into())
                .spawn(move || me.pull(id))
                .map_err(|e| {
                    tracing::error!(target: "sparkles::model_store", "cannot start a download: {e}");
                    CallError::Fatal(
                        "the download of the model could not start; the server's log holds the details".into(),
                    )
                })?;
        }
        Err(CallError::Transient(
            format!("the model {label} is being downloaded"),
            Some(Duration::from_secs(30)),
        ))
    }

    #[cfg(feature = "embed-local")]
    fn pull(&self, id: SnapshotId) {
        let client = OutboundClient(download_policy(&self.outbound));
        let label = format!("{}@{}", id.repo, id.revision);
        tracing::info!(
            target: "sparkles::model_store",
            "downloading the model {label} into {}",
            self.store.root().display()
        );
        // a mirror and a token for gated repositories, as `sparkles models pull` reads them
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let hub = sparkles_modelstore::HubSource {
            endpoint: env("SPARKLES_HUB_ENDPOINT")
                .unwrap_or_else(|| sparkles_modelstore::DEFAULT_ENDPOINT.into()),
            token: env("HF_TOKEN"),
        };
        let r = hub
            .plan(
                &client,
                &id.repo,
                &id.revision,
                false,
                &sparkles_embed::sentence_transformers_files,
            )
            .and_then(|plan| self.store.fetch(&client, &plan, &mut |_| {}));
        let mut pulls = self.pulls.lock();
        pulls.0.remove(&id);
        match r {
            Ok(s) => {
                tracing::info!(target: "sparkles::model_store", "downloaded the model {label} to {}", s.dir.display())
            }
            Err(e) => {
                tracing::error!(target: "sparkles::model_store", "cannot download the model {label}: {e}");
                let public = match e {
                    sparkles_modelstore::Error::Status { status, .. } => {
                        format!("the model hub answered HTTP status {status}")
                    }
                    _ => "the model could not be downloaded; the server's log holds the details"
                        .into(),
                };
                pulls.1.insert(id, public);
            }
        }
    }

    /// The runtime of a local model, created or replaced as its settings require.
    #[cfg(feature = "embed-local")]
    fn embedder(
        self: &Arc<Self>,
        cfg: &ModelsConfig,
        provider: &str,
        model: &str,
    ) -> Result<Arc<sparkles_embed::Embedder>, CallError> {
        let spec = local_spec(cfg, provider, model).map_err(CallError::Fatal)?;
        let key = (provider.to_string(), model.to_string());
        if let Some(r) = self.running.lock().get(&key)
            && r.spec == spec
        {
            return Ok(r.embedder.clone());
        }
        let dir = self.snapshot(&spec.source)?;
        let mut ms = sparkles_embed::ModelSpec::new(dir);
        ms.dtype = match spec.dtype.as_str() {
            "bf16" => sparkles_embed::Dtype::Bf16,
            _ => sparkles_embed::Dtype::F32,
        };
        ms.dimension = spec.dimensions;
        ms.max_tokens = spec.max_tokens;
        ms.query_prompt = spec.query_prefix.clone();
        ms.document_prompt = spec.document_prefix.clone();
        let opts = sparkles_embed::Options {
            threads: spec.threads,
            idle_unload: (spec.idle_unload_secs > 0)
                .then(|| Duration::from_secs(spec.idle_unload_secs)),
            // the freed weights go back to the system at once, not at the next idle
            // release of the request threads
            release: Some(sparkles_embed::Release(Arc::new(
                crate::alloc::release_current_thread,
            ))),
            ..Default::default()
        };
        let e = Arc::new(
            sparkles_embed::Embedder::new(ms, opts)
                .map_err(|e| {
                    tracing::error!(target: "sparkles::model_store", "cannot start {provider}/{model}: {e}");
                    CallError::Fatal(format!("{provider}/{model}: {}", e.public_message()))
                })?,
        );
        self.running.lock().insert(
            key,
            Running {
                spec,
                embedder: e.clone(),
            },
        );
        Ok(e)
    }

    /// The local models of `cfg` with their state, for `GET /api/v1/server/models`: `absent`,
    /// `downloading`, `present` (in the store, not started), `unloaded`, `loading` or
    /// `loaded`, with the weights' size while loaded.
    pub fn describe(&self, cfg: &ModelsConfig) -> Value {
        let mut out = Vec::new();
        for (pname, p) in &cfg.providers {
            if p.kind != Kind::Local {
                continue;
            }
            for model in p.models.keys() {
                let Ok(spec) = local_spec(cfg, pname, model) else {
                    continue;
                };
                let mut j = json!({
                    "provider": pname,
                    "model": model,
                    "dtype": spec.dtype,
                    "threads": spec.threads,
                    "idleUnloadSecs": spec.idle_unload_secs,
                    "runtime": cfg!(feature = "embed-local"),
                });
                let present = match &spec.source {
                    Source::Path(path) => {
                        j["path"] = path.display().to_string().into();
                        path.is_dir()
                    }
                    Source::Store(id) => {
                        j["repo"] = id.repo.clone().into();
                        j["revision"] = id.revision.clone().into();
                        matches!(self.store.get(id), Ok(Some(_)))
                    }
                };
                let mut state = if present { "present" } else { "absent" };
                if let Source::Store(id) = &spec.source {
                    let pulls = self.pulls.lock();
                    if pulls.0.contains(id) {
                        state = "downloading";
                    }
                    if let Some(e) = pulls.1.get(id) {
                        j["downloadError"] = e.clone().into();
                    }
                }
                #[cfg(feature = "embed-local")]
                if let Some(r) = self
                    .running
                    .lock()
                    .get(&(pname.clone(), model.clone()))
                    .filter(|r| r.spec == spec)
                {
                    let s = r.embedder.status();
                    let i = r.embedder.info();
                    state = match s.state {
                        sparkles_embed::State::Loaded => "loaded",
                        sparkles_embed::State::Loading => "loading",
                        sparkles_embed::State::Unloaded => "unloaded",
                    };
                    j["arch"] = i.arch.into();
                    j["dimension"] = i.dimension.into();
                    j["maxTokens"] = i.max_tokens.into();
                    j["weightBytes"] = s.weight_bytes.into();
                    j["loads"] = s.loads.into();
                    j["unloads"] = s.unloads.into();
                    j["texts"] = s.texts.into();
                    j["queued"] = (s.queued_queries + s.queued_documents).into();
                    if let Some(e) = s.last_error {
                        j["lastError"] = e.into();
                    }
                }
                j["state"] = state.into();
                out.push(j);
            }
        }
        Value::Array(out)
    }

    /// The state of one local model, for the vector index card.
    pub fn describe_one(&self, cfg: &ModelsConfig, provider: &str, model: &str) -> Option<Value> {
        match self.describe(cfg) {
            Value::Array(a) => a
                .into_iter()
                .find(|j| j["provider"] == provider && j["model"] == model),
            _ => None,
        }
    }
}

#[cfg(feature = "embed-local")]
struct Adapter(Arc<sparkles_embed::Embedder>);

#[cfg(feature = "embed-local")]
impl sparkles::vector::embed::LocalModel for Adapter {
    fn embed(
        &self,
        inputs: &[String],
        query: bool,
        dimension: Option<usize>,
    ) -> Result<Vec<Vec<f32>>, CallError> {
        self.run(inputs, query, dimension, None)
    }

    fn embed_controlled(
        &self,
        inputs: &[String],
        query: bool,
        dimension: Option<usize>,
        stopped: &dyn Fn() -> bool,
    ) -> Result<Vec<Vec<f32>>, CallError> {
        self.run(inputs, query, dimension, Some(stopped))
    }
}

#[cfg(feature = "embed-local")]
impl Adapter {
    fn run(
        &self,
        inputs: &[String],
        query: bool,
        dimension: Option<usize>,
        stopped: Option<&dyn Fn() -> bool>,
    ) -> Result<Vec<Vec<f32>>, CallError> {
        let refs: Vec<&str> = inputs.iter().map(String::as_str).collect();
        let kind = if query {
            sparkles_embed::Kind::Query
        } else {
            sparkles_embed::Kind::Document
        };
        let mut vs = match stopped {
            Some(stop) => self.0.embed_controlled(&refs, kind, stop),
            None => self.0.embed(&refs, kind),
        }
        .map_err(|e| match e {
            sparkles_embed::Error::Busy => {
                CallError::Transient(e.to_string(), Some(Duration::from_secs(1)))
            }
            e => {
                tracing::error!(target: "sparkles::model_store", "local embedding failed: {e}");
                CallError::Fatal(e.public_message())
            }
        })?;
        if let Some(d) = dimension {
            let renorm = self.0.info().normalize;
            for v in &mut vs {
                sparkles_embed::pooling::truncate(v, d, renorm);
            }
        }
        Ok(vs)
    }
}

/// The providers of the server's model configuration, for vector indexes (spec F12 §6).
pub struct ServerProviders {
    state: OnceLock<Weak<AppState>>,
    pub local: Arc<LocalModels>,
}

impl std::fmt::Debug for ServerProviders {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerProviders")
            .field("models_dir", &self.local.dir())
            .finish_non_exhaustive()
    }
}

impl ServerProviders {
    pub fn new(local: Arc<LocalModels>) -> ServerProviders {
        ServerProviders {
            state: OnceLock::new(),
            local,
        }
    }

    /// Give the providers the server's state, once it is shared.
    pub fn attach(&self, st: &Arc<AppState>) {
        let _ = self.state.set(Arc::downgrade(st));
    }
}

impl Providers for ServerProviders {
    fn resolve(&self, provider: &str, model: &str) -> Result<Target, CallError> {
        // a model of this process runs without the network, so the AI switch leaves it,
        // and the outbound policy refuses the requests to the others
        let models = self
            .state
            .get()
            .and_then(Weak::upgrade)
            .and_then(|st| st.configured_models())
            .ok_or_else(|| {
                CallError::Fatal(format!(
                    "the server has no model configuration, so the provider {provider:?} is unknown"
                ))
            })?;
        let (kind, url, key) = models
            .embedding_endpoint(provider, model)
            .map_err(CallError::Fatal)?;
        if kind != Kind::Local {
            return Ok(Target::Remote { url, bearer: key });
        }
        #[cfg(feature = "embed-local")]
        {
            let e = self.local.embedder(&models.config, provider, model)?;
            Ok(Target::Local(Arc::new(Adapter(e))))
        }
        #[cfg(not(feature = "embed-local"))]
        {
            let _ = local_spec(&models.config, provider, model).map_err(CallError::Fatal)?;
            Err(CallError::Fatal(
                "this build has no local embedding runtime (cargo feature embed-local)".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Models;
    use sparkles::store::StoreOptions;

    const REV: &str = "1110a243fdf4706b3f48f1d95db1a4f5529b4d41";

    /// A server state with an openai provider, a local provider and the providers
    /// attached, as `serve` builds them.
    fn setup(dir: &Path) -> (Arc<AppState>, ServerProviders) {
        let key = dir.join("key");
        std::fs::write(&key, "sk-gw\n").unwrap();
        let cfg = ModelsConfig::parse(
            &json!({ "providers": {
                "gw": { "kind": "openai", "endpoint": "http://127.0.0.1:48012/v1",
                        "apiKey": { "secret": "gw" } },
                "emb": { "kind": "local", "threads": 3,
                         "models": { "minilm": { "repo": "org/minilm", "revision": REV } } }
            } })
            .to_string(),
        )
        .unwrap();
        let secrets = [(
            "gw".to_string(),
            format!("file:{}", key.display()).parse().unwrap(),
        )]
        .into();
        let mut st = AppState::new(dir, StoreOptions::default(), Duration::from_secs(30)).unwrap();
        let local = Arc::new(LocalModels::new(
            dir.join("models"),
            Download::Off,
            OutboundPolicy::default(),
        ));
        st.local_models = Some(local.clone());
        let st = Arc::new(st);
        st.set_models(Some(Arc::new(Models::new(
            cfg,
            secrets,
            OutboundPolicy::default(),
        ))));
        let p = ServerProviders::new(local);
        p.attach(&st);
        (st, p)
    }

    #[test]
    fn pinned_snapshot_requires_matching_manifest_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (st, _) = setup(tmp.path());
        let local = st.local_models.as_ref().unwrap();
        let cfg = &st.models().unwrap().config;
        let dir = local.dir().join("org/minilm").join(REV);
        assert!(local.validate_manifests(cfg).is_err());
        std::fs::create_dir_all(&dir).unwrap();
        let write = |revision: &str| {
            let manifest = json!({
                "repo": "org/minilm", "revision": revision,
                "files": [{"path":"weights", "size":1,
                    "sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}]
            });
            std::fs::write(
                dir.join(sparkles_modelstore::MANIFEST),
                manifest.to_string(),
            )
            .unwrap()
        };
        write(&"a".repeat(40));
        assert!(
            local
                .validate_manifests(cfg)
                .unwrap_err()
                .to_string()
                .contains("identity")
        );
        write(REV);
        assert!(local.validate_manifests(cfg).is_err());
        std::fs::write(dir.join("weights"), "y").unwrap();
        assert!(local.validate_manifests(cfg).is_err());
        std::fs::write(dir.join("weights"), "x").unwrap();
        local.validate_manifests(cfg).unwrap();
    }

    #[test]
    fn providers_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let (st, p) = setup(tmp.path());
        match p.resolve("gw", "text-embedding-3-small").unwrap() {
            Target::Remote { url, bearer } => {
                assert_eq!(url, "http://127.0.0.1:48012/v1/embeddings");
                assert_eq!(bearer.as_deref(), Some("sk-gw"));
            }
            Target::Local(_) => panic!("gw is remote"),
        }
        let e = |r: Result<Target, CallError>| match r {
            Err(CallError::Fatal(m)) => m,
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("resolved"),
        };
        assert!(e(p.resolve("nope", "m")).contains("nope"));
        assert!(e(p.resolve("emb", "other")).contains("other"));
        let m = e(p.resolve("emb", "minilm"));
        if cfg!(feature = "embed-local") {
            assert!(m.contains("sparkles models pull org/minilm@"), "{m}");
            assert!(!m.contains(tmp.path().to_str().unwrap()), "{m}");
        } else {
            assert!(m.contains("embed-local"), "{m}");
        }

        // the state of the local model for GET /api/v1/server/models
        let local = st.local_models.as_ref().unwrap();
        let models = st.models().unwrap();
        let d = local.describe(&models.config);
        assert_eq!(d.as_array().unwrap().len(), 1);
        assert_eq!(d[0]["state"], "absent");
        assert_eq!(d[0]["threads"], 3, "the provider's defaults apply");
        assert_eq!(d[0]["repo"], "org/minilm");

        // a snapshot in the store is present
        let snap = tmp.path().join("models/org/minilm").join(REV);
        std::fs::create_dir_all(&snap).unwrap();
        std::fs::write(
            snap.join(sparkles_modelstore::MANIFEST),
            json!({ "repo": "org/minilm", "revision": REV, "files": [] }).to_string(),
        )
        .unwrap();
        let d = local.describe_one(&models.config, "emb", "minilm").unwrap();
        assert_eq!(d["state"], "present");
    }

    /// A local model from a directory: resolved, embedded in the process, its state
    /// reported, and a change of its settings starts a new runtime.
    #[cfg(feature = "embed-local")]
    #[test]
    fn a_local_model_embeds() {
        let tmp = tempfile::tempdir().unwrap();
        let model = tmp.path().join("tiny");
        std::fs::create_dir_all(&model).unwrap();
        sparkles_embed::testing::tiny_bert(&model);
        let mut st =
            AppState::new(tmp.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        let local = Arc::new(LocalModels::new(
            tmp.path().join("models"),
            Download::Off,
            OutboundPolicy::default(),
        ));
        st.local_models = Some(local.clone());
        let st = Arc::new(st);
        let config = |dimensions: Option<usize>| {
            let mut m = json!({ "path": model.display().to_string(), "threads": 1 });
            if let Some(d) = dimensions {
                m["dimensions"] = d.into();
            }
            let cfg = ModelsConfig::parse(
                &json!({ "providers": { "emb": { "kind": "local", "models": { "tiny": m } } } })
                    .to_string(),
            )
            .unwrap();
            Arc::new(Models::new(
                cfg,
                Default::default(),
                OutboundPolicy::default(),
            ))
        };
        st.set_models(Some(config(None)));
        let p = ServerProviders::new(local.clone());
        p.attach(&st);
        let Target::Local(m) = p.resolve("emb", "tiny").unwrap() else {
            panic!("a local target");
        };
        let v = m
            .embed(
                &["hello world".into(), "rivers of france".into()],
                false,
                None,
            )
            .unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].len(), 32);
        let q = m.embed(&["hello world".into()], true, Some(8)).unwrap();
        assert_eq!(q[0].len(), 8);
        let d = local
            .describe_one(&st.models().unwrap().config, "emb", "tiny")
            .unwrap();
        assert_eq!(d["state"], "loaded", "{d}");
        assert_eq!(d["arch"], "bert");
        assert!(d["weightBytes"].as_u64().unwrap() > 0);

        // new settings, a new runtime with them
        st.set_models(Some(config(Some(16))));
        let Target::Local(m) = p.resolve("emb", "tiny").unwrap() else {
            panic!("a local target");
        };
        assert_eq!(
            m.embed(&["hello".into()], false, None).unwrap()[0].len(),
            16
        );
    }

    /// A local model that does not start names its provider and model. The directory and
    /// the cause are in the log.
    #[cfg(feature = "embed-local")]
    #[test]
    fn a_local_model_that_does_not_start_names_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (st, p) = setup(tmp.path());
        let dir = tmp.path().join("marker-secret");
        let cfg = ModelsConfig::parse(
            &json!({ "providers": { "emb": { "kind": "local", "models": {
                "tiny": { "path": dir.display().to_string(), "threads": 1 }
            } } } })
            .to_string(),
        )
        .unwrap();
        st.set_models(Some(Arc::new(Models::new(
            cfg,
            Default::default(),
            OutboundPolicy::default(),
        ))));
        let failure = || match p.resolve("emb", "tiny") {
            Err(CallError::Fatal(m)) => {
                assert!(m.contains("the server's log holds the details"), "{m}");
                for private in ["marker-secret", "config.json", "os error"] {
                    assert!(!m.contains(private), "{m}");
                }
                m
            }
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("resolved"),
        };
        assert!(failure().contains("directory of the local model"));
        // a directory without a snapshot fails when the runtime starts
        std::fs::create_dir(&dir).unwrap();
        assert!(failure().contains("emb/tiny"));
    }
}
