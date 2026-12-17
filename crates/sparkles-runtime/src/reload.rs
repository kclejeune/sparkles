//! Stage one policy generation. Publication excludes HTTP handlers so no request
//! authenticates under one policy and enters a different rate or model policy.
use crate::{
    models, ratelimit,
    replication::config::{PeerRoster, ReplicationCliArgs, ReplicationConfig},
    settings,
    state::AppState,
};
use anyhow::Result;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use std::sync::Arc;

pub async fn generation(State(st): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let _generation = st.generation.read().await;
    next.run(req).await
}

#[derive(Clone, Default)]
pub struct Sources {
    pub models: models::ModelArgs,
    pub limits: ratelimit::Sources,
    pub replication: ReplicationCliArgs,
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
        let permit = st
            .workers
            .enter()
            .ok_or_else(|| anyhow::anyhow!("server draining"))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = self.publish(&st);
            drop(st);
            result
        })
        .await?
    }

    fn publish(&self, st: &Arc<AppState>) -> Result<u64> {
        let rt = tokio::runtime::Handle::current();
        let previous = *rt.block_on(st.generation.read());
        let unchanged = settings::server::unchanged_since_now(st);
        let (cfg, peers) = replication(&self.replication)
            .map_err(|_| anyhow::anyhow!("invalid replication configuration"))?;
        let limits = self
            .limits
            .load()
            .map_err(|_| anyhow::anyhow!("invalid rate limits"))?;
        let rate = match (&st.rate_limit, limits) {
            (Some(rl), Some(cfg)) => Some(rl.prepare_reload(&cfg).map_err(anyhow::Error::msg)?),
            (None, None) => None,
            _ => anyhow::bail!("rate limiter topology changed"),
        };
        #[cfg(feature = "auth")]
        let auth = st
            .auth
            .as_ref()
            .map(|a| a.prepare_reload())
            .transpose()
            .map_err(|_| anyhow::anyhow!("invalid authentication policy"))?;
        // Model verification can read large files. Keep serving during that I/O.
        let models = settings::server::prepare(st, &self.models).map_err(|_| {
            st.settings
                .models_reloaded(Err("invalid settings or model configuration".into()));
            anyhow::anyhow!(
                "model configuration not reloaded due to invalid settings or model configuration"
            )
        })?;
        // Take the generation fence before the settings lock, as HTTP writers do.
        let mut generation = rt.block_on(async {
            tokio::time::timeout(crate::shutdown::CANCEL_WAIT, st.generation.write()).await
        })?;
        anyhow::ensure!(st.phase() != crate::obs::Phase::Draining, "server draining");
        let lock = st.settings.write_lock("", &settings::server::MODELS);
        let _guard = lock.lock();
        anyhow::ensure!(
            *generation == previous && unchanged(),
            "configuration changed during reload"
        );
        // Registry replacement checks API name conflicts under the registry's
        // mutation lock. It is the last fallible step and leaves no changes on error.
        #[cfg(feature = "backup")]
        if let Some(b) = &st.backup {
            b.reload()
                .map_err(|_| anyhow::anyhow!("invalid backup configuration"))?;
            if b.config_path.is_some() {
                let names: Vec<_> = b.registry.repos.read().keys().cloned().collect();
                for name in names {
                    b.refresh_later(&name);
                }
            }
        }
        #[cfg(feature = "auth")]
        if let Some(apply) = auth {
            apply(&st.replication);
        }
        if let Some(apply) = rate {
            apply();
        }
        models();
        drop(_guard);
        rt.block_on(st.replication.install(st, cfg, peers));
        *generation += 1;
        Ok(*generation)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Role;
    use std::{fs, time::Duration};

    #[cfg(all(feature = "auth", feature = "backup"))]
    #[tokio::test]
    async fn backup_or_replication_failure_keeps_the_serving_auth_policy() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let auth = root.path().join("auth.toml");
        let backup = root.path().join("backup.toml");
        let replication = root.path().join("replication.toml");
        fs::write(&auth, "version = 1\nrealm = 'before'").unwrap();
        fs::write(&backup, "version = 1").unwrap();
        let mut st = AppState::new(&data, Default::default(), Duration::from_secs(1)).unwrap();
        st.auth = crate::auth::load(Some(&auth), &data, "127.0.0.1", false).unwrap();
        st.backup = Some(Arc::new(
            crate::backup::BackupState::new(&data, Some(backup.clone()), 1).unwrap(),
        ));
        let st = Arc::new(st);
        let mut src = Sources::default();
        src.replication.config_file = Some(replication.clone());
        let src = Arc::new(src);
        fs::write(&auth, "version = 1\nrealm = 'after'").unwrap();
        let policy = || st.auth.as_ref().unwrap().policy();
        for contents in [None, Some("[[replicas]]")] {
            if let Some(text) = contents {
                fs::write(&replication, text).unwrap();
            }
            assert!(src.clone().reload(st.clone()).await.is_err());
            assert_eq!(policy().realm, "before");
        }
        fs::write(&replication, "").unwrap();
        fs::write(&backup, "version = 2").unwrap();
        assert!(src.clone().reload(st.clone()).await.is_err());
        assert_eq!(policy().realm, "before");
        fs::write(&backup, "version = 1").unwrap();
        assert_eq!(src.reload(st.clone()).await.unwrap(), 1);
        assert_eq!(policy().realm, "after");
    }

    #[tokio::test]
    async fn invalid_generation_retains_rate_models_and_settings() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("providers.json");
        let rate = root.path().join("rate.json");
        let settings_file = root.path().join("settings.json");
        let write = |model: &str| {
            fs::write(
                &path,
                serde_json::json!({
                    "providers":{"p":{"kind":"openai","endpoint":"http://127.0.0.1:9/v1"}},
                    "roles":{"draft":[{"provider":"p","model":model}]}
                })
                .to_string(),
            )
            .unwrap()
        };
        write("before");
        fs::write(&rate, "{}").unwrap();
        fs::write(&settings_file, "{}").unwrap();
        let mut st = AppState::new(
            &root.path().join("data"),
            Default::default(),
            Duration::from_secs(1),
        )
        .unwrap();
        let mut src = Sources::default();
        src.models.model_config = Some(path.clone());
        src.limits.file = Some(rate.clone());
        let config = src.limits.load().unwrap().unwrap();
        st.rate_limit = Some(Arc::new(ratelimit::RateLimiter::new(&config).unwrap()));
        settings::server::start(&mut st, Some(&settings_file), &src.models).unwrap();
        let st = Arc::new(st);
        let sources = Arc::new(src);
        let old = st.models().unwrap();
        write("after");
        fs::remove_file(&rate).unwrap();
        assert!(sources.clone().reload(st.clone()).await.is_err());
        fs::write(&rate, "{}").unwrap();
        fs::write(&settings_file, "{\"bogus\":\"never-log-this\"}").unwrap();
        let err = sources
            .clone()
            .reload(st.clone())
            .await
            .unwrap_err()
            .to_string();
        assert!(!err.contains("never-log-this"));
        assert_eq!(*st.generation.read().await, 0);
        assert!(Arc::ptr_eq(&old, &st.models().unwrap()));
        fs::write(&settings_file, "{}").unwrap();
        assert_eq!(sources.reload(st.clone()).await.unwrap(), 1);
        assert_eq!(st.models().unwrap().pairs(Role::Draft)[0].model, "after");
        assert_eq!(old.pairs(Role::Draft)[0].model, "before");
    }
}
