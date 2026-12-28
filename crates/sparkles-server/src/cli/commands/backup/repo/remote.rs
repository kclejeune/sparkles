//! Remote operations use the same credential lookup and task observer as
//! other client commands. Repository URLs and key providers are local only.
use super::*;
use reqwest::Method;
use sparkles_backup::layout::{valid_backup_name, valid_repo_name};
use sparkles_client::{Client, WaitOptions, WaitState};

#[derive(Debug, Args)]
pub struct Remote {
    /// Operate on a running server using saved credentials.
    #[arg(long, value_name = "URL")]
    server: Option<String>,
    /// Return the accepted task without waiting for it to finish.
    #[arg(long, requires = "server")]
    no_wait: bool,
    /// Allow plaintext HTTP outside loopback.
    #[arg(long, requires = "server")]
    insecure: bool,
    #[command(flatten)]
    pub(super) quiet: QuietArg,
}

impl Remote {
    pub(super) fn enabled(&self) -> bool {
        self.server.is_some()
    }

    fn client(&self) -> Result<Client> {
        let url = sparkles_client::credentials::normalize(
            self.server.as_deref().context("missing server")?,
            self.insecure,
        )?;
        let builder = Client::builder(url).saved_credentials();
        Ok(if self.insecure {
            builder.allow_insecure_http()
        } else {
            builder
        }
        .build()?)
    }

    fn call(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<J>,
    ) -> Result<()> {
        let cli = Cli::with_bar(self.quiet)?;
        let client = self.client()?;
        let response = cli.block_on(client.call_json(method, path, query, body.as_ref()))?;
        if self.no_wait || !response["state"].is_string() || !response["id"].is_string() {
            if response["ok"] == false {
                bail!("repository test failed: {response}");
            }
            return print_json(&response);
        }
        let id = response["id"].as_str().unwrap();
        let wait = WaitOptions {
            interval: Duration::from_millis(500),
            deadline: Instant::now() + Duration::from_secs(86400),
            cancel: Default::default(),
        };
        let observe = client.wait_for_task_with(id, &wait, |task| {
            if cli.bar.draws()
                && let Ok(task) = serde_json::to_value(task)
            {
                cli.bar.show_task(&task);
            }
        });
        let observation = cli.block_on(async {
            tokio::select! {
                result = observe => Ok(result?),
                _ = tokio::signal::ctrl_c() => bail!("stopped waiting for task {id}"),
            }
        })?;
        let task = observation
            .last
            .with_context(|| format!("task {id} is unavailable"))?;
        let failed = observation.state != WaitState::Ready
            || task.detail.as_ref().is_some_and(|d| d["status"] == "error");
        if failed {
            cli.bar.end();
        } else {
            cli.bar.finish();
        }
        print_json(&task)?;
        if failed {
            bail!(
                "task {id} {:?}: {}",
                observation.state,
                task.message.unwrap_or_default()
            );
        }
        Ok(())
    }

    pub(super) fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<()> {
        self.call(Method::GET, path, query, None)
    }

    pub(super) fn repository(&self, repo: &str, suffix: &str, body: Option<J>) -> Result<()> {
        if !valid_repo_name(repo) {
            bail!("expected a registered repository name");
        }
        let method = if body.is_some() {
            Method::POST
        } else {
            Method::GET
        };
        self.call(
            method,
            &format!("/api/v1/server/backups/repositories/{repo}{suffix}"),
            &[],
            body,
        )
    }

    pub(super) fn create(
        &self,
        repo: &str,
        datasets: Vec<String>,
        whole: bool,
        name: Option<String>,
        note: Option<String>,
        history: bool,
    ) -> Result<()> {
        if !valid_repo_name(repo) {
            bail!("expected a registered repository name");
        }
        let mut body = json!({"repository":repo,"name":name,"note":note,"includeHistory":history});
        if !whole && datasets.len() == 1 && datasets[0] != "*" {
            if !state::valid_name(&datasets[0]) {
                bail!("invalid dataset name");
            }
            return self.call(
                Method::POST,
                &format!("/api/v1/datasets/{}/backups", datasets[0]),
                &[],
                Some(body),
            );
        }
        if !whole && datasets.is_empty() {
            bail!("specify --dataset NAME or --dataset '*'");
        }
        body["datasets"] = if datasets.is_empty() || datasets == ["*"] {
            json!("*")
        } else {
            json!(datasets)
        };
        if whole {
            self.call(Method::POST, "/api/v1/server/backups", &[], Some(body))
        } else {
            self.repository(repo, "/backups", Some(body))
        }
    }

    pub(super) fn list(
        &self,
        repo: &str,
        dataset: Option<&str>,
        id: Option<&str>,
        policy: Option<&str>,
    ) -> Result<()> {
        if !valid_repo_name(repo) {
            bail!("expected a registered repository name");
        }
        if let (Some(ds), None, None) = (dataset, id, policy) {
            if !state::valid_name(ds) {
                bail!("invalid dataset name");
            }
            return self.get(
                &format!("/api/v1/datasets/{ds}/backups"),
                &[("repository", repo)],
            );
        }
        let q = [("dataset", dataset), ("datasetId", id), ("policy", policy)]
            .into_iter()
            .filter_map(|(k, v)| v.map(|s| (k, s)))
            .collect::<Vec<_>>();
        let backups = self.pages(repo, &q, None)?;
        print_json(&json!({"backups": backups, "next": null}))
    }

    // A repository may have more backups than the server's page limit.
    // For show/verify/delete, stop as soon as the routing name is known.
    fn pages(&self, repo: &str, filters: &[(&str, &str)], find: Option<&str>) -> Result<Vec<J>> {
        let cli = Cli::new()?;
        let client = self.client()?;
        let path = format!("/api/v1/server/backups/repositories/{repo}/backups");
        let mut cursor = None::<String>;
        let mut backups = Vec::new();
        loop {
            let mut q = filters.to_vec();
            q.push(("limit", "1000"));
            if let Some(before) = cursor.as_deref() {
                q.push(("before", before));
            }
            let mut page = cli.block_on(client.call_json(Method::GET, &path, &q, None))?;
            let items = page["backups"]
                .as_array_mut()
                .context("invalid backup listing")?;
            if let Some(name) = find {
                if let Some(index) = items.iter().position(|b| b["name"] == name) {
                    return Ok(vec![items.swap_remove(index)]);
                }
            } else {
                backups.append(items);
            }
            let Some(next) = page["next"].as_str() else {
                return Ok(backups);
            };
            if cursor.as_deref().is_some_and(|prev| next >= prev) {
                bail!("non-advancing backup listing");
            }
            cursor = Some(next.to_owned());
        }
    }

    pub(super) fn backup(
        &self,
        repo: &str,
        name: &str,
        dataset: Option<&str>,
        action: &str,
        body: Option<J>,
    ) -> Result<()> {
        if !valid_repo_name(repo) || !valid_backup_name(name) {
            bail!("invalid remote repository or backup name");
        }
        let ds = if let Some(ds) = dataset {
            ds.to_owned()
        } else {
            self.pages(repo, &[], Some(name))?
                .pop()
                .with_context(|| format!("no backup {name} in {repo}"))?["dataset"]["name"]
                .as_str()
                .context("missing dataset")?
                .to_owned()
        };
        if !state::valid_name(&ds) {
            bail!("invalid dataset name");
        }
        let path = format!("/api/v1/datasets/{ds}/backups/{repo}/{name}");
        match action {
            "show" => self.get(&path, &[]),
            "delete" => self.call(Method::DELETE, &path, &[], None),
            _ => self.call(Method::POST, &format!("{path}/{action}"), &[], body),
        }
    }
}
