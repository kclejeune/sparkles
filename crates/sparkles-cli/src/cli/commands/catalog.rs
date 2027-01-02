//! Discover sources and run pinned transfers locally or on a Sparkles server.
use crate::cli::{
    progress::{self, Bar, QuietArg},
    report,
    style::{Column, Style, Table, sanitize_inline},
};
use crate::resources::{self, Resources, grants::View, manager, recipe};
use crate::state::AppState;
use anyhow::{Context, Result, anyhow, ensure};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use sparkles::store::StoreOptions;
use sparkles_client::{
    Client, Task,
    catalog::{HarvestRequest, Kind, Progress, Recipe, Resource, Search},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Args)]
pub(crate) struct CatalogArgs {
    /// Read a stopped server's data directory
    #[arg(long, global = true, conflicts_with = "url")]
    data_dir: Option<PathBuf>,
    /// Use this JSON sources declaration with the stopped data directory
    #[arg(long, global = true, requires = "data_dir", value_name = "FILE")]
    sources_file: Option<PathBuf>,
    /// Connect to a Sparkles server, using saved credentials
    #[arg(long, global = true)]
    url: Option<String>,
    /// Allow a local transfer to contact private and loopback addresses
    #[arg(long, global = true, requires = "data_dir")]
    outbound_allow_private: bool,
    /// Write one JSON report to stdout
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List visible resources and their current versions
    List(Filter),
    /// Match all query words in resource metadata
    Search {
        /// Words to find across the visible record
        query: String,
        #[command(flatten)]
        filter: Filter,
    },
    /// List source records and configured registry names
    Sources,
    /// Preview entries from obo-foundry or a configured registry
    Harvest {
        /// Use obo-foundry or a name from catalog sources
        registry: String,
        /// Match all words in candidate metadata
        #[arg(long)]
        query: Option<String>,
        /// Maximum number of matches to return
        #[arg(long)]
        limit: Option<usize>,
        /// Number of matches to skip
        #[arg(long)]
        offset: Option<usize>,
    },
    /// Verify and stage every distribution without changing a dataset
    Fetch(Transfer),
    /// Replace the pinned resource's named graphs on main
    Install {
        #[command(flatten)]
        transfer: Transfer,
        /// Existing dataset whose named graphs will be replaced
        #[arg(long)]
        dataset: String,
    },
}

#[derive(Args)]
struct Filter {
    /// Match an id prefix or source URL
    #[arg(long)]
    registry: Option<String>,
    /// Match a resource or version licence
    #[arg(long)]
    license: Option<String>,
    /// Maximum number of matches to return
    #[arg(long)]
    limit: Option<usize>,
    /// Number of matches to skip
    #[arg(long)]
    offset: Option<usize>,
}

#[derive(Args)]
struct Transfer {
    /// Registered resource id
    id: String,
    /// Pin this version instead of the latest active one
    #[arg(long)]
    version: Option<String>,
    /// Show the selected files or graph plan without downloading or writing
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    quiet: QuietArg,
}

struct Monitor {
    bar: Bar,
    start: Instant,
    source: usize,
}

impl Monitor {
    fn new(quiet: bool) -> Self {
        let bar = Bar::new(quiet);
        bar.report(0.0, "connecting");
        Self {
            bar,
            start: Instant::now(),
            source: 0,
        }
    }

    fn observe(&mut self, task: &Task) {
        if !self.bar.draws() {
            return;
        }
        if let Some(p) = task.catalog_progress() {
            self.draw(task.progress.unwrap_or_default() as f32, &p);
        }
    }

    fn draw(&mut self, fraction: f32, p: &Progress) {
        if self.source != p.source {
            self.source = p.source;
            self.start = Instant::now();
        }
        self.bar
            .report(fraction, &transfer_message(p, self.start.elapsed()));
    }
}

fn transfer_message(p: &Progress, elapsed: Duration) -> String {
    let mut message = format!("{} · {}", p.phase, p.received_bytes);
    if let Some(total) = p.total_bytes {
        message.push_str(&format!("/{total}"));
    }
    message.push_str(" B");
    let bytes = p
        .received_bytes
        .saturating_sub(p.resumed_from.unwrap_or_default());
    if p.reused {
        message.push_str(" · cached");
    } else if bytes > 0 && elapsed >= Duration::from_millis(100) {
        let speed = bytes as f64 / elapsed.as_secs_f64();
        message.push_str(&format!(" · {speed:.0} B/s"));
        if let Some(total) = p.total_bytes.filter(|t| *t > p.received_bytes) {
            message.push_str(&progress::eta(
                Duration::try_from_secs_f64((total - p.received_bytes) as f64 / speed).ok(),
            ));
        }
    }
    message
}

fn catalog_error(error: resources::Error) -> anyhow::Error {
    anyhow!("{}", resources::message(&error))
}

fn api_error(error: sparkles_runtime::http::ApiError) -> anyhow::Error {
    anyhow!("{}", error.1)
}

enum Target<'a> {
    Local(Local<'a>),
    Remote(Client),
}

struct Local<'a> {
    dir: &'a Path,
    opts: &'a StoreOptions,
    declared: Option<Arc<resources::CatalogFile>>,
    allow_private: bool,
}

impl Local<'_> {
    fn read(&self) -> Result<resources::CatalogFile> {
        match &self.declared {
            Some(c) => Ok((**c).clone()),
            None => Resources::at_dir(self.dir).read().map_err(catalog_error),
        }
    }

    fn state(&self) -> Result<Arc<AppState>> {
        let mut state = AppState::new(self.dir, self.opts.clone(), Duration::from_secs(3600))?;
        state.outbound.allow_private = self.allow_private;
        let inline = sparkles_runtime::config::Inline {
            sources: self.declared.clone(),
            ..Default::default()
        };
        crate::settings::server::start_with(&mut state, None, &Default::default(), &inline)?;
        Ok(Arc::new(state))
    }

    fn list(&self, search: Search, sources: bool) -> Result<Value> {
        let mut c = self.read()?;
        if sources {
            c.resources
                .retain(|r| r.input.kind == resources::Kind::Source);
        }
        resources::search::Search {
            q: search.q,
            registry: search.registry,
            license: search.license,
            limit: search.limit,
            offset: search.offset.unwrap_or_default(),
        }
        .filter(&mut c);
        let view = View::admin();
        let rows: Vec<_> = c.resources.iter().map(|r| view.record(r, false)).collect();
        let mut result =
            json!({"resources":rows,"access":{"admin":true,"create":view.creation_scopes()}});
        if sources {
            let names = resources::harvest::registry::enabled_in(self.dir, &c.registries);
            result["registries"] = json!(names.map_err(anyhow::Error::msg)?);
        }
        Ok(result)
    }

    fn transfer(&self, t: &Transfer, dataset: Option<&str>) -> Result<Value> {
        let state = (!t.dry_run).then(|| self.state()).transpose()?;
        let c = match &state {
            Some(st) => st.resources.read().map_err(catalog_error)?,
            None => self.read()?,
        };
        let r = resources::find(&c, &t.id).context("no such resource")?;
        let version = match &t.version {
            Some(v) => r.version(v),
            None => r.current(),
        }
        .filter(|v| v.retired.is_none())
        .context("no matching active version")?;
        let pin = resources::Pin {
            resource: t.id.clone(),
            version: version.input.version.clone(),
        };
        let operation = if let Some(dataset) = dataset {
            let recipe = match r.input.kind {
                resources::Kind::Vocabulary => recipe::bundle(&c, &pin).map_err(catalog_error)?,
                resources::Kind::Dataset => {
                    recipe::from_version(&c, &pin).map_err(catalog_error)?
                }
                resources::Kind::Source => {
                    serde_json::from_value(json!(single(&pin.resource, &pin.version)))?
                }
            };
            if t.dry_run {
                let plan = manager::plan_install(&c, &recipe).map_err(api_error)?;
                return Ok(json!({"dataset":dataset,"plan":plan}));
            }
            manager::LocalOperation::Load {
                dataset: dataset.into(),
                recipe,
            }
        } else {
            if t.dry_run {
                return preview_fetch(&pin, &version.input.distributions);
            }
            manager::LocalOperation::Fetch(pin)
        };
        let state = state.context("catalog task requires an open data directory")?;
        let mut monitor = Monitor::new(t.quiet.quiet);
        let mut task = operation.start(&state).map_err(api_error)?;
        loop {
            if monitor.bar.draws()
                && let Some(value) = task.detail.as_ref().and_then(|d| d.get("progress"))
            {
                monitor.draw(
                    task.progress.unwrap_or_default(),
                    &serde_json::from_value(value.clone())?,
                );
            }
            if !task.active() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
            task = state
                .tasks
                .lock()
                .iter()
                .find(|v| v.id == task.id)
                .cloned()
                .context("missing catalog task")?;
        }
        let mut detail = task.detail.unwrap_or_default();
        ensure!(
            task.state == "done",
            "{}",
            detail
                .get("error")
                .cloned()
                .unwrap_or_else(|| json!(task.message))
        );
        monitor.bar.finish();
        Ok(detail["result"].take())
    }
}

fn single(id: &str, version: &str) -> Recipe {
    Recipe::single(id, version, format!("urn:sparkles-source:{id}"))
}

fn preview_fetch(pin: &resources::Pin, files: &[resources::Distribution]) -> Result<Value> {
    recipe::fetch_plan(pin, files).map_err(catalog_error)?;
    Ok(json!({"resource":pin.resource,"version":pin.version,"files":files}))
}

/// The server refuses a lock with hidden imports. Individual records alone
/// could otherwise silently omit those imports from the preview.
async fn remote_bundle(client: &Client, root: &Resource, pin: &resources::Pin) -> Result<Recipe> {
    let api = client.catalog();
    let lock: recipe::ImportLock = serde_json::from_value(json!(
        api.get_import_lock(&pin.resource, &pin.version).await?
    ))?;
    let mut catalog = resources::CatalogFile::default();
    catalog.resources.push(serde_json::from_value(json!(root))?);
    for import in &lock.imports {
        if import.pin != *pin {
            let record = api.get_resource(&import.pin.resource).await?;
            catalog
                .resources
                .push(serde_json::from_value(json!(record))?);
        }
    }
    ensure!(
        recipe::lock(&catalog, pin).map_err(catalog_error)? == lock,
        "vocabulary imports changed while planning the install"
    );
    Ok(serde_json::from_value(json!(
        recipe::bundle(&catalog, pin).map_err(catalog_error)?
    ))?)
}

async fn remote_transfer(client: &Client, t: &Transfer, dataset: Option<&str>) -> Result<Value> {
    let api = client.catalog();
    let resource: Resource = api.get_resource(&t.id).await?;
    let selected = resource
        .active_version(t.version.as_deref())
        .context("no matching active version")?;
    let version = &selected.version;
    if t.dry_run {
        let pin = resources::Pin {
            resource: t.id.clone(),
            version: version.clone(),
        };
        let Some(ds) = dataset else {
            let files: Vec<_> = serde_json::from_value(json!(selected.distributions))?;
            return preview_fetch(&pin, &files);
        };
        let recipe = match resource.kind {
            Kind::Vocabulary => remote_bundle(client, &resource, &pin).await?,
            Kind::Dataset => api.get_recipe(&t.id, version).await?,
            Kind::Source => single(&t.id, version),
        };
        return Ok(json!({"dataset":ds,"plan":api.plan_load(&recipe).await?}));
    }
    let mut monitor = Monitor::new(t.quiet.quiet);
    let callback = |task: &Task| monitor.observe(task);
    let result = match dataset {
        Some(ds) => json!(
            api.install_resource_with_progress(ds, &t.id, version, callback)
                .await?
        ),
        None => json!(
            api.fetch_version_with_progress(&t.id, version, callback)
                .await?
        ),
    };
    monitor.bar.finish();
    Ok(result)
}

pub(crate) fn run(args: CatalogArgs, opts: StoreOptions) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let _guard = rt.enter();
    let target = if let Some(dir) = args.data_dir.as_deref() {
        ensure!(dir.is_dir(), "no such data directory {}", dir.display());
        let declared = args
            .sources_file
            .map(|path| {
                let file = std::fs::File::open(&path)
                    .with_context(|| format!("read {}", path.display()))?;
                ensure!(
                    file.metadata()?.len() <= resources::MAX_FILE_BYTES as u64,
                    "oversized sources document"
                );
                Resources::configured(serde_json::from_reader(file)?)
            })
            .transpose()?;
        Target::Local(Local {
            dir,
            opts: &opts,
            declared,
            allow_private: args.outbound_allow_private,
        })
    } else {
        Target::Remote(match args.url {
            Some(url) => Client::builder(url).saved_credentials().build()?,
            None => Client::from_env()?,
        })
    };
    let list = |q: Option<String>, filter: Filter| -> Result<(&'static str, Value)> {
        let name = if q.is_some() {
            "catalog search"
        } else {
            "catalog list"
        };
        let search = Search {
            q,
            registry: filter.registry,
            license: filter.license,
            limit: filter.limit,
            offset: filter.offset,
        };
        let result = match &target {
            Target::Local(local) => local.list(search, false)?,
            Target::Remote(client) => {
                json!(rt.block_on(client.catalog().search_resources(&search))?)
            }
        };
        Ok((name, result))
    };
    let transfer = |t: Transfer, dataset: Option<String>| -> Result<(&'static str, Value)> {
        if let Some(name) = &dataset {
            ensure!(sparkles::catalog::valid_name(name), "invalid dataset name");
        }
        let name = if dataset.is_some() {
            "catalog install"
        } else {
            "catalog fetch"
        };
        let mut result = match &target {
            Target::Local(local) => local.transfer(&t, dataset.as_deref())?,
            Target::Remote(client) => {
                rt.block_on(remote_transfer(client, &t, dataset.as_deref()))?
            }
        };
        Ok((
            name,
            if t.dry_run {
                json!({"dryRun":true,"preview":result})
            } else if dataset.is_some() {
                result["type"] = "receipt".into();
                result["target"] = json!(dataset);
                result["branch"] = "main".into();
                result
            } else {
                json!({"type":"receipt","receipt":result})
            },
        ))
    };
    let (name, mut doc) = match args.command {
        Command::List(filter) => list(None, filter)?,
        Command::Search { query, filter } => list(Some(query), filter)?,
        Command::Fetch(t) => transfer(t, None)?,
        Command::Install {
            transfer: t,
            dataset,
        } => transfer(t, Some(dataset))?,
        Command::Sources => (
            "catalog sources",
            match &target {
                Target::Local(local) => local.list(Search::default(), true)?,
                Target::Remote(client) => json!(rt.block_on(client.catalog().list_sources())?),
            },
        ),
        Command::Harvest {
            registry,
            query,
            limit,
            offset,
        } => {
            let request = HarvestRequest {
                query,
                limit,
                offset,
                ..HarvestRequest::registry(registry)
            };
            let result = match &target {
                Target::Local(local) => {
                    let request: manager::Harvest = serde_json::from_value(json!(request))?;
                    json!(
                        request
                            .preview(local.state()?.as_ref(), &View::admin())
                            .map_err(api_error)?
                    )
                }
                Target::Remote(client) => {
                    json!(rt.block_on(client.catalog().harvest_sources(&request))?)
                }
            };
            ("catalog harvest", result)
        }
    };
    if args.json {
        report::envelope(&mut doc, name, "ok");
        report::line(&mut std::io::stdout().lock(), &doc)
    } else {
        write_catalog_text(&mut std::io::stdout().lock(), &doc, Style::stdout())
    }
}

fn write_catalog_text(out: &mut impl std::io::Write, doc: &Value, style: Style) -> Result<()> {
    let mut printed_registries = false;
    if let Some(registries) = doc["registries"].as_array().filter(|a| !a.is_empty()) {
        let mut table = Table::new(style, vec![Column::left("registry")]);
        for registry in registries {
            let name = sanitize_inline(registry.as_str().unwrap_or_default());
            table.row([style.accent(&name)]);
        }
        table.write_to(out)?;
        printed_registries = true;
    }
    if let Some(rows) = doc["resources"]
        .as_array()
        .or_else(|| doc["candidates"].as_array())
    {
        if !rows.is_empty() {
            if printed_registries {
                writeln!(out)?;
            }
            let mut table = Table::new(
                style,
                vec![
                    Column::left("id"),
                    Column::left("version"),
                    Column::left("title"),
                ],
            );
            for r in rows {
                let id = sanitize_inline(r["id"].as_str().unwrap_or_default());
                let raw_version = r["version"]
                    .as_str()
                    .or_else(|| {
                        r["versions"]
                            .as_array()?
                            .iter()
                            .rev()
                            .find(|v| v["retired"].is_null())?["version"]
                            .as_str()
                    })
                    .unwrap_or("-");
                let version = sanitize_inline(raw_version);
                let title = sanitize_inline(r["title"].as_str().unwrap_or_default());
                let version_cell = if version == "-" {
                    style.dim("-")
                } else {
                    style.code(&version)
                };
                table.row([style.bold_accent(&id), version_cell, title]);
            }
            table.write_to(out)?;
        }
    } else if !printed_registries {
        writeln!(out, "{}", serde_json::to_string_pretty(doc)?)?;
    }
    Ok(())
}

#[test]
fn transfer_rate_excludes_resumed_bytes() {
    let p: Progress = serde_json::from_value(json!({
        "phase":"transferring", "resource":"go", "version":"1", "source":1, "sources":1,
        "receivedBytes":600, "resumedFrom":400, "totalBytes":1000, "reused":false
    }))
    .unwrap();
    assert_eq!(
        transfer_message(&p, Duration::from_secs(2)),
        "transferring · 600/1000 B · 100 B/s · eta 4s"
    );
}

#[test]
fn catalog_text_table_aligns_plain_and_styled() {
    use crate::cli::style::strip_ansi;

    let doc = json!({
        "registries": ["obo-foundry"],
        "resources": [
            {"id": "obo-go", "version": "2026-01", "title": "Gene Ontology"},
            {"id": "foaf", "title": "FOAF"}
        ]
    });
    let mut plain_buf = Vec::new();
    write_catalog_text(&mut plain_buf, &doc, Style::plain()).unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains('\x1b'));
    assert!(plain.contains("registry\n"));
    assert!(plain.contains("obo-foundry\n"));
    assert!(plain.contains("id      version  title\n"));

    let mut styled_buf = Vec::new();
    write_catalog_text(&mut styled_buf, &doc, Style::styled()).unwrap();
    let styled = String::from_utf8(styled_buf).unwrap();
    assert!(styled.contains('\x1b'));
    assert_eq!(strip_ansi(&styled), plain);
}

#[test]
fn catalog_text_table_sanitizes_untrusted_titles_and_ids() {
    use crate::cli::style::strip_ansi;

    let doc = json!({
        "registries": ["reg\x1b[31m\x07"],
        "resources": [
            {
                "id": "id\u{9b}1m",
                "version": "1.0\r\n2",
                "title": "Title \x1b]0;pwn\x07\nfake row"
            }
        ]
    });
    let mut plain_buf = Vec::new();
    write_catalog_text(&mut plain_buf, &doc, Style::plain()).unwrap();
    let plain = String::from_utf8(plain_buf).unwrap();
    assert!(!plain.contains('\x1b'));
    assert!(!plain.contains('\x07'));
    assert!(!plain.contains('\r'));
    assert!(!plain.contains('\u{9b}'));

    let mut styled_buf = Vec::new();
    write_catalog_text(&mut styled_buf, &doc, Style::styled()).unwrap();
    let styled = String::from_utf8(styled_buf).unwrap();
    assert!(!styled.contains('\x07'));
    assert!(!styled.contains('\r'));
    assert!(!styled.contains('\u{9b}'));
    assert_eq!(strip_ansi(&styled), plain);
}
