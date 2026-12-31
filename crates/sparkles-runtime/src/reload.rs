//! Request entry pins one policy generation without a read lock. While a
//! reload waits for authorized writes the current generation keeps serving.
use crate::{
    models, ratelimit,
    replication::config::{PeerRoster, ReplicationCliArgs, ReplicationConfig},
    resources, settings,
    state::AppState,
};
use anyhow::Result;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Generation {
    pub(crate) published: crate::config::instances::Published,
    pub(crate) registry: Option<crate::config::Registry>,
    pub(crate) number: u64,
    pub(crate) pending_restart_fields: Vec<String>,
    pub(crate) paths: Option<(Option<std::path::PathBuf>, Option<std::path::PathBuf>)>,
    // The active generation also sees live settings edits. Before replacing
    // any policy the publisher freezes the old set for concurrent readers.
    retired: std::sync::OnceLock<Policies>,
}

#[derive(Clone)]
struct Policies {
    models: Option<Arc<models::Models>>,
    limits: Option<Arc<ratelimit::Inner>>,
    declarations: Arc<settings::Declared>,
    server: Arc<settings::server::ServerValues>,
    catalog: Option<Arc<resources::CatalogFile>>,
}

impl Generation {
    pub(crate) fn initial(published: crate::config::instances::Published) -> Self {
        Self {
            published,
            ..Self::default()
        }
    }
}

impl Policies {
    fn read(st: &AppState) -> Self {
        Self {
            declarations: st.settings.live_declared(),
            server: st.settings.server.live_values(),
            catalog: st.resources.live_catalog(),
            models: st.models.load_full(),
            limits: st.rate_limit.as_ref().map(|rl| rl.inner.load_full()),
        }
    }
}

#[derive(Clone)]
struct Snapshot {
    owner: std::sync::Weak<AppState>,
    generation: Arc<Generation>,
    policies: Policies,
}

tokio::task_local! {
    static REQUEST: Snapshot;
}

pub async fn generation(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    REQUEST.scope(snapshot(&st), next.run(req)).await
}

fn snapshot(st: &Arc<AppState>) -> Snapshot {
    let generation = st.generation.load_full();
    // Read live pointers *before* checking retirement. If publication raced
    // any load, the frozen set wins, even across multiple reloads.
    let live = Policies::read(st);
    let policies = generation.retired.get().cloned().unwrap_or(live);
    Snapshot {
        owner: Arc::downgrade(st),
        generation,
        policies,
    }
}

/// Tokio task locals do not cross spawn_blocking. Preserve the admitted
/// policies for the duration of the handler's blocking work.
pub(crate) fn pin<T>(f: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let snapshot = REQUEST.try_with(Clone::clone).ok();
    move || match snapshot {
        Some(snapshot) => REQUEST.sync_scope(snapshot, f),
        None => f(),
    }
}

pub(crate) fn request_generation(st: &AppState) -> Arc<Generation> {
    REQUEST
        .try_with(|s| std::ptr::eq(s.owner.as_ptr(), st).then(|| s.generation.clone()))
        .ok()
        .flatten()
        .unwrap_or_else(|| st.generation.load_full())
}

pub(crate) fn request_declarations(
    settings: &settings::Settings,
) -> Option<Arc<settings::Declared>> {
    REQUEST
        .try_with(|s| {
            let owner = s.owner.upgrade()?;
            std::ptr::eq(&owner.settings, settings).then(|| s.policies.declarations.clone())
        })
        .ok()
        .flatten()
}

pub(crate) fn request_server_values(
    server: &settings::server::ServerLayers,
) -> Option<Arc<settings::server::ServerValues>> {
    REQUEST
        .try_with(|s| {
            let owner = s.owner.upgrade()?;
            std::ptr::eq(&owner.settings.server, server).then(|| s.policies.server.clone())
        })
        .ok()
        .flatten()
}

// A pinned absence still selects runtime storage if a later reload declares a catalog.
pub(crate) fn request_catalog(
    store: &resources::Resources,
) -> Option<Option<Arc<resources::CatalogFile>>> {
    REQUEST
        .try_with(|s| {
            let owner = s.owner.upgrade()?;
            std::ptr::eq(&owner.resources, store).then(|| s.policies.catalog.clone())
        })
        .ok()
        .flatten()
}

#[cfg(feature = "auth")]
pub(crate) fn current_request(st: &AppState) -> bool {
    REQUEST
        .try_with(|s| !std::ptr::eq(s.owner.as_ptr(), st) || s.generation.retired.get().is_none())
        .unwrap_or(true)
}

pub(crate) fn request_models(st: &AppState) -> Option<Option<Arc<models::Models>>> {
    REQUEST
        .try_with(|s| std::ptr::eq(s.owner.as_ptr(), st).then(|| s.policies.models.clone()))
        .ok()
        .flatten()
}

pub(crate) fn request_limits(rl: &ratelimit::RateLimiter) -> Option<Arc<ratelimit::Inner>> {
    REQUEST
        .try_with(|s| {
            let owner = s.owner.upgrade()?;
            std::ptr::eq(owner.rate_limit.as_deref()?, rl)
                .then(|| s.policies.limits.clone())
                .flatten()
        })
        .ok()
        .flatten()
}

/// Contention and startup can resolve without a change to a watched file.
/// Use a typed cause so a validation message can never trigger a retry.
#[derive(Debug)]
pub(crate) struct Transient(pub(crate) &'static str);

impl std::fmt::Display for Transient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Transient {}

// Parser messages can quote whole lines, URLs or secret references. Report
// structured locations and I/O causes only, never the input or error chain.
pub(crate) fn rejected(stage: &str, error: anyhow::Error) -> anyhow::Error {
    let cause = if let Some(e) = error
        .chain()
        .find_map(|e| e.downcast_ref::<std::io::Error>())
    {
        e.kind().to_string()
    } else if let Some(e) = error.downcast_ref::<serde_json::Error>() {
        format!(
            "JSON {:?} at line {}, column {}",
            e.classify(),
            e.line(),
            e.column()
        )
    } else if let Some(span) = error
        .downcast_ref::<toml::de::Error>()
        .and_then(|e| e.span())
    {
        format!("invalid TOML at byte {}", span.start)
    } else {
        "validation failed".into()
    };
    anyhow::anyhow!("{stage}: {cause}")
}

#[derive(Clone, Default)]
pub struct Sources {
    pub models: models::ModelArgs,
    pub limits: ratelimit::Sources,
    pub replication: ReplicationCliArgs,
    pub root: Option<crate::config::Resolver>,
    pub watched: crate::config_watch::Paths,
}

pub fn replication(args: &ReplicationCliArgs) -> Result<(ReplicationConfig, Arc<PeerRoster>)> {
    let cfg = ReplicationConfig::from_cli(args)?;
    if let Some(path) = &args.token_file {
        crate::replication::config::read_token_file(path)?;
    }
    for spec in &cfg.replicas {
        if let Some(token) = &spec.token_file {
            crate::replication::config::read_token_file(token)?;
        }
        crate::replication::follower::build_client(spec, None)?;
    }
    let peers = match &args.peer_roster_file {
        Some(path) => PeerRoster::open(path)?,
        None => PeerRoster::from_peers(cfg.peers.clone(), None)?,
    };
    Ok((cfg, peers))
}

impl Sources {
    pub async fn reload(self: Arc<Self>, st: Arc<AppState>) -> Result<u64> {
        self.reload_watched(st, None).await
    }

    pub async fn reload_watched(
        self: Arc<Self>,
        st: Arc<AppState>,
        observer: Option<Arc<crate::config_watch::ReloadObserver>>,
    ) -> Result<u64> {
        let permit = st
            .workers
            .enter()
            .ok_or_else(|| anyhow::anyhow!("server draining"))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = match observer {
                Some(watch) => watch.reload(|| self.publish(&st)),
                None => self.publish(&st),
            };
            drop(st);
            result
        })
        .await?
    }

    pub(crate) fn publish(&self, st: &Arc<AppState>) -> Result<u64> {
        let previous = st.generation.load_full();
        let unchanged = settings::server::unchanged_since_now(st);
        let root = self
            .root
            .as_ref()
            .map(|resolve| resolve())
            .transpose()
            .map_err(|e| rejected("invalid root configuration", e))?;
        let mut model_args = self.models.clone();
        let mut rate_sources = self.limits.clone();
        if let Some(c) = &root {
            model_args.model_config.clone_from(&c.models);
            rate_sources.file.clone_from(&c.rate_limits);
        }
        let (cfg, peers) = replication(&self.replication)
            .map_err(|e| rejected("invalid replication configuration", e))?;
        let limits = rate_sources
            .load_with(root.as_ref().and_then(|c| c.inline.rate_limits.as_ref()))
            .map_err(|e| rejected("invalid rate limits", e))?;
        let rate =
            match (&st.rate_limit, limits) {
                (Some(rl), Some(cfg)) => Some(rl.prepare_reload(&cfg).map_err(|_| {
                    anyhow::anyhow!("invalid rate limits: policy validation failed")
                })?),
                (None, None) => None,
                (Some(rl), None) if root.is_some() => Some(
                    rl.prepare_reload(&Default::default())
                        .map_err(anyhow::Error::msg)?,
                ),
                _ => anyhow::bail!("rate limiter topology changed"),
            };
        let web = root.as_ref().map_or_else(
            || previous.published.clone(),
            |c| c.inline.published.clone(),
        );
        #[cfg(feature = "auth")]
        let auth = st
            .auth
            .as_ref()
            .map(|a| {
                a.prepare_reload().map_err(|e| {
                    a.metrics.reloads[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    rejected("invalid authentication policy", e)
                })
            })
            .transpose()?;
        #[cfg(feature = "auth")]
        let web = web.bind(auth.as_ref().and_then(|(url, _, _)| url.as_deref()))?;
        #[cfg(feature = "backup")]
        let backup = match &st.backup {
            Some(b) => b
                .prepare_reload()
                .map_err(|e| rejected("invalid backup configuration", e))?
                .map(|file| (&b.registry, file)),
            None => None,
        };
        // Model verification can read large files. Keep serving during that I/O.
        let models =
            settings::server::prepare(st, &model_args, root.as_ref()).map_err(|cause| {
                let message = format!("model configuration not reloaded due to {cause}");
                st.settings.models_reloaded(Err(message.clone()));
                anyhow::anyhow!(message)
            })?;
        // Serialize publishers and runtime edits, but keep request entry open
        // during durable replication transitions and registry validation.
        let lock = st.settings.write_lock("", &settings::server::MODELS);
        let _guard = lock.lock();
        anyhow::ensure!(st.phase() != crate::obs::Phase::Draining, "server draining");
        anyhow::ensure!(
            Arc::ptr_eq(&previous, &st.generation.load()) && unchanged(),
            Transient("configuration changed during reload")
        );
        let next_keys = st
            .settings
            .server
            .sealing
            .stage_reload(&st.data_dir)
            .map_err(|e| rejected("invalid secrets key or unreadable values", e))?;
        let cfg = Arc::new(cfg);
        let published = previous.number + 1;
        st.replication.reconcile(st, &cfg, || {
            // Evidence publications take declarations before authority. Follow
            // that order and keep the old generation live until both are held.
            #[cfg(all(feature = "auth", any(test, feature = "failpoints")))]
            if let Some(a) = &st.auth {
                a.run_hook(|hooks| &mut hooks.before_reload);
            }
            let declarations = if root.is_some() {
                Some(st.settings.root_update())
            } else {
                st.settings.declaration_update()
            };
            // Dropping an authority update advances the epoch even on error.
            // Reserve the checked names first, leaving both maps readable
            // until authority is exclusive. Publication can no longer fail.
            #[cfg(feature = "backup")]
            let apply_backup = backup
                .as_ref()
                .map(|(registry, file)| registry.stage_configured(file))
                .transpose()
                .map_err(|e| rejected("invalid backup registry", e))?;
            // Staging is the last step that can reject a generation. Keep
            // its recovery inventory marked incomplete through publication.
            #[cfg(feature = "backup")]
            let inventory = settings::secrets::recovery::stage_inventory(
                st,
                &next_keys,
                backup.as_ref().map(|(_, file)| file),
            )
            .map_err(|e| rejected("cannot publish recovery inventory", e))?;
            #[cfg(feature = "auth")]
            let auth = auth.map(|(_, before, apply)| {
                before();
                apply
            });
            #[cfg(feature = "auth")]
            let update = st
                .auth
                .as_ref()
                .map(|a| a.authority_registry().begin_update());
            #[cfg(feature = "backup")]
            if let Some(apply) = apply_backup {
                apply();
            }
            previous.retired.get_or_init(|| Policies::read(st));
            st.replication.publish_config(cfg.clone(), &peers);
            #[cfg(feature = "auth")]
            if let Some((apply, guard)) = auth.zip(update.as_ref()) {
                apply(&st.replication, guard);
            }
            if let Some(apply) = rate {
                apply();
            }
            st.settings.server.sealing.publish(next_keys);
            models(declarations.as_ref());
            let mut generation = Generation {
                number: published,
                published: web,
                ..Default::default()
            };
            if let Some(c) = root {
                st.resources.set_declared(c.inline.sources);
                generation.registry = c.registry;
                generation.pending_restart_fields = c.pending_restart_fields;
                generation.paths = Some((c.settings, c.models));
                self.watched.replace(c.files);
            }
            st.generation.store(Arc::new(generation));
            #[cfg(feature = "auth")]
            drop(update);
            drop(declarations);
            // The generation is live. A failed marker sync is a recovery
            // failure, not a reason to roll back replication or the ring.
            #[cfg(feature = "backup")]
            if let Err(error) = inventory.complete(st) {
                tracing::error!("recovery inventory incomplete after reload: {error}");
            }
            Ok(())
        })?;
        // Before another reload can publish, so that each one's policies are seen.
        #[cfg(feature = "backup")]
        if let Some(b) = &st.backup
            && b.config_path.is_some()
        {
            b.policies.reconcile(&b.registry);
        }
        drop(_guard);
        #[cfg(feature = "backup")]
        if let Some(b) = &st.backup
            && b.config_path.is_some()
        {
            let names: Vec<_> = b.registry.repos.read().keys().cloned().collect();
            for name in names {
                b.refresh_later(&name);
            }
        }
        Ok(published)
    }
}

#[cfg(test)]
#[path = "reload_tests.rs"]
mod tests;
