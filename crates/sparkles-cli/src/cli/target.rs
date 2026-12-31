//! Target selection for the mixed local and remote query and update commands.

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, error::ErrorKind};
use std::borrow::Cow;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Expand only target options. The typed handlers retain their normal local,
/// remote, credential, branch and feature checks.
pub(super) fn expand(
    cmd: &clap::Command,
    path: &str,
    root: &mut super::dispatch::Args,
    args: &mut super::dispatch::Args,
) -> Result<()> {
    use super::dispatch::{file_target, option, take};
    use sparkles_runtime::config::{Documents, deployment, instances::Instance, layout::Roots};

    let supports = |name: &str| cmd.get_arguments().any(|a| a.get_long() == Some(name));
    let mut profile = take(root, "--profile")?;
    if path == "ui" {
        if let Some(name) = profile {
            args.extend(["--profile".into(), name]);
        }
        while let Some(i) = option(root, "--config") {
            anyhow::ensure!(i + 1 < root.len(), "missing --config PATH");
            args.extend(root.drain(i..i + 2));
        }
        return Ok(());
    }
    let inspection = matches!(path, "serve" | "config check")
        || path == "config show" && option(args, "--effective").is_some();
    if path.starts_with("instance ") || inspection {
        anyhow::ensure!(
            profile.is_none(),
            "--profile cannot select a target for {path}"
        );
        let mut config = Vec::new();
        while let Some(i) = option(root, "--config") {
            anyhow::ensure!(i + 1 < root.len(), "missing --config PATH");
            config.extend(root.drain(i..i + 2));
        }
        args.splice(0..0, config);
        return Ok(());
    }
    if !supports("server") && !supports("data-dir") {
        anyhow::ensure!(
            profile.is_none() && option(root, "--config").is_none(),
            "instance selection is unavailable for {path}"
        );
        return Ok(());
    }
    // A command-local --config can name a GraphRAG report. Only consume
    // options introduced for instance selection and the shared config show flag.
    let mut paths = Vec::new();
    let leaf_config =
        path == "config show" || cmd.get_arguments().any(|a| a.get_id() == "instance-config");
    for options in std::iter::once(root).chain(leaf_config.then_some(&mut *args)) {
        while let Some(i) = option(options, "--config") {
            let value = options
                .get(i + 1)
                .filter(|v| !v.as_encoded_bytes().starts_with(b"--"))
                .context("missing --config PATH")?;
            paths.push(PathBuf::from(value));
            options.drain(i..i + 2);
        }
    }
    if cmd
        .get_arguments()
        .any(|a| a.get_id() == "instance-profile")
        && let Some(local) = take(args, "--profile")?
    {
        anyhow::ensure!(
            profile.replace(local).is_none(),
            "duplicate instance --profile"
        );
    }
    let has = |flag| option(args, flag).is_some();
    let local = [
        "--store",
        "--input",
        "--data-dir",
        "--endpoint",
        "--offline",
        "--parse-only",
    ]
    .into_iter()
    .any(has)
        || file_target(cmd, path, args)
        || (path == "ai mcp" && has("--url"));

    if profile.is_some() && (local || has("--server")) {
        return Err(super::dispatch::conflict(
            cmd,
            "--profile conflicts with another explicit target",
        ));
    }
    if local {
        if option(args, "--server")
            .and_then(|i| args.get(i + 1))
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"@"))
        {
            return Err(super::dispatch::conflict(
                cmd,
                "--server conflicts with another explicit target",
            ));
        }
        return Ok(());
    }
    let mut server_only = false;
    let mut replace = None;
    if let Some(i) = option(args, "--server") {
        let Some(name) = args
            .get(i + 1)
            .and_then(|v| v.to_str())
            .and_then(|s| s.strip_prefix('@'))
        else {
            return Ok(());
        };
        profile = Some(name.into());
        server_only = true;
        replace = Some(i + 1);
    } else if profile.is_none() {
        if !super::dispatch::accepts_ambient_server(cmd, path) {
            return Ok(());
        }
        if let Some(server) = std::env::var_os("SPARKLES_SERVER") {
            let Some(name) = server.to_str().and_then(|s| s.strip_prefix('@')) else {
                return Ok(());
            };
            profile = Some(name.into());
            server_only = true;
        } else if matches!(path, "server ready" | "server live")
            || (path == "query" && !has("--dataset") && !has("--live") && !has("--insecure-http"))
            || matches!(path, "update" | "patch" | "load")
        {
            // A bare query stays in memory. A configured name alone never
            // supplies consent for a write that needs a target.
            return Ok(());
        }
    }
    let roots = Roots::discover(paths)?;
    let mut docs = Documents::read(&roots.paths)?;
    let insecure = has("--insecure-http") || (supports("insecure") && has("--insecure"));
    let instances = deployment::client(&mut docs, insecure)?;
    let name = match profile.as_ref() {
        Some(name) => name.to_str().context("invalid instance name")?,
        None => match instances.default.as_deref() {
            Some(name) => name,
            None => return Ok(()),
        },
    };
    // The token command spells its grant list --dataset too. Only target
    // selectors, including the source of a dataset clone, take defaults.
    let dataset = cmd.get_arguments().any(|a| {
        a.get_long() == Some("dataset")
            && matches!(a.get_id().as_str(), "dataset" | "remote-dataset" | "source")
    }) && !matches!(path, "server live" | "dataset create")
        && !has("--scope")
        && !has("--dataset")
        && !(matches!(path, "dataset delete" | "dataset rename")
            && super::dispatch::positional_indices(cmd, args)
                .next()
                .is_some());
    if server_only && let Some(local) = name.strip_prefix("desktop/") {
        anyhow::ensure!(
            matches!(
                path,
                "query" | "update" | "load" | "patch" | "dataset stats" | "graph schema"
            ),
            "Desktop sharing permits data commands only"
        );
        #[cfg(not(feature = "auth"))]
        {
            let _ = local;
            return super::common::remote_unavailable();
        }
        #[cfg(feature = "auth")]
        {
            let layout = instances.storage.map_or(roots.layout, |s| s.layout);
            let (dir, default) = if local == "desktop" {
                (layout.desktop()?.workspace, None)
            } else {
                let entry = instances
                    .entries
                    .get(local)
                    .context("unknown embedded Desktop instance")?;
                (entry.catalog(local, layout)?, entry.dataset())
            };
            let selected = sparkles_runtime::config::session::select(layout, local, &dir)?;
            if let Some(i) = replace {
                args[i] = selected.into();
            } else {
                args.extend(["--server".into(), selected.into()]);
            }
            if dataset
                && let Some(ds) =
                    std::env::var_os("SPARKLES_DATASET").or_else(|| default.map(Into::into))
            {
                args.extend(["--dataset".into(), ds]);
            }
            return Ok(());
        }
    }
    let entry = instances
        .entries
        .get(name)
        .context("unknown instance, see sparkles instance list")?;
    match entry {
        Instance::Remote { url, .. } => {
            anyhow::ensure!(supports("server"), "{path} cannot select a remote instance");
            #[cfg(not(feature = "auth"))]
            {
                let _ = (url, replace, dataset);
                super::common::remote_unavailable()
            }
            #[cfg(feature = "auth")]
            {
                if let Some(i) = replace {
                    args[i] = url.into();
                } else {
                    args.extend(["--server".into(), url.into()]);
                }
                if dataset
                    && let Some(ds) = std::env::var_os("SPARKLES_DATASET")
                        .or_else(|| entry.dataset().map(Into::into))
                {
                    args.extend(["--dataset".into(), ds]);
                }
                Ok(())
            }
        }
        Instance::Embedded { .. } => {
            anyhow::ensure!(
                !server_only && supports("data-dir"),
                "embedded instance {name} cannot select a server for {path}"
            );
            anyhow::ensure!(!insecure, "insecure HTTP requires a server");
            let fallback = instances.storage.map_or(roots.layout, |s| s.layout);
            let dir = entry.catalog(name, fallback)?;
            if matches!(entry, Instance::Embedded { data_dir: None, .. }) {
                let other = entry.layout(fallback).other().workspace(name)?;
                anyhow::ensure!(
                    !sparkles_runtime::config::layout::populated_alternative(&dir, &other)?,
                    "managed workspace {} contains data in the other layout. Choose {} or {} explicitly with --data-dir",
                    other.display(),
                    other.display(),
                    dir.display()
                );
            }
            args.extend(["--data-dir".into(), dir.into_os_string()]);
            if dataset && let Some(ds) = entry.dataset() {
                args.extend(["--dataset".into(), ds.into()]);
            }
            Ok(())
        }
    }
}

pub(crate) struct Selectors<'a> {
    pub loc: Option<&'a Path>,
    pub server: Option<&'a str>,
    pub dataset: Option<&'a str>,
    pub insecure_http: bool,
}

pub(crate) enum Target<L> {
    Local(L),
    #[cfg(feature = "auth")]
    Remote(RemoteTarget),
}

pub(crate) enum QueryLocal<'a> {
    Store(&'a Path),
    Memory(&'a [PathBuf]),
}

#[cfg(feature = "auth")]
pub(crate) use crate::remote::RemoteTarget;

impl<'a> Selectors<'a> {
    pub fn update(
        &self,
        branch: Option<&str>,
        dry_run: bool,
        commit_digests: bool,
        ambient: impl FnOnce() -> Option<OsString>,
    ) -> Result<Target<PathBuf>> {
        if let Some(loc) = self.loc {
            if self.has_remote_intent() {
                return Err(usage(
                    "update",
                    ErrorKind::ArgumentConflict,
                    "give either --store PATH or --server URL --dataset NAME. --server, --dataset and --insecure-http cannot be used with --store",
                ));
            }
            if dry_run && commit_digests {
                return Err(usage(
                    "update",
                    ErrorKind::ArgumentConflict,
                    "--commit-digests changes a persistent setting and cannot be used with --dry-run",
                ));
            }
            return Ok(Target::Local(loc.to_owned()));
        }

        if commit_digests {
            return Err(usage(
                "update",
                ErrorKind::ArgumentConflict,
                "--commit-digests requires --store",
            ));
        }
        let server = self.server_with("update", ambient)?.ok_or_else(|| {
            usage(
                "update",
                ErrorKind::MissingRequiredArgument,
                "give either --store PATH or --server URL --dataset NAME",
            )
        })?;
        let dataset = remote_dataset(self.dataset, branch, "update")?;
        remote_target(&server, dataset, self.insecure_http)
    }

    pub fn query(
        &self,
        data: &'a [PathBuf],
        branch: Option<&str>,
        live: bool,
        ambient: impl FnOnce() -> Option<OsString>,
    ) -> Result<Target<QueryLocal<'a>>> {
        if self.loc.is_some() || !data.is_empty() {
            if (self.loc.is_some() && !data.is_empty()) || self.has_remote_intent() {
                return Err(usage(
                    "query",
                    ErrorKind::ArgumentConflict,
                    "choose one query target: --store PATH, --input FILE, --data-dir DIR --dataset NAME, --endpoint URL or --server URL --dataset NAME",
                ));
            }
            if live {
                bail!("--live requires a query on --server");
            }
            if let Some(loc) = self.loc {
                return Ok(Target::Local(QueryLocal::Store(loc)));
            }
            return memory_query(data, branch);
        }

        if let Some(server) = self.server_with("query", ambient)? {
            let dataset = remote_dataset(self.dataset, branch, "query")?;
            return remote_target(&server, dataset, self.insecure_http);
        }
        if live {
            return Err(usage(
                "query",
                ErrorKind::MissingRequiredArgument,
                "the following required arguments were not provided:\n  --server <SERVER>",
            ));
        }
        if self.has_remote_intent() {
            return Err(usage(
                "query",
                ErrorKind::MissingRequiredArgument,
                "remote query options require --server URL or SPARKLES_SERVER, with --dataset NAME",
            ));
        }
        memory_query(data, branch)
    }

    fn has_remote_intent(&self) -> bool {
        self.server.is_some() || self.dataset.is_some() || self.insecure_http
    }

    fn server_with(
        &self,
        command: &str,
        ambient: impl FnOnce() -> Option<OsString>,
    ) -> Result<Option<Cow<'a, str>>> {
        if let Some(server) = self.server {
            return Ok(Some(Cow::Borrowed(server)));
        }
        ambient()
            .map(|server| {
                server.into_string().map(Cow::Owned).map_err(|_| {
                    usage(
                        command,
                        ErrorKind::InvalidUtf8,
                        "SPARKLES_SERVER must be valid UTF-8",
                    )
                })
            })
            .transpose()
    }
}

/// Called only after selecting remote dataset mode. Local and endpoint requests
/// never read the ambient dataset, even with a configured server.
pub(crate) fn remote_dataset(
    dataset: Option<&str>,
    branch: Option<&str>,
    command: &str,
) -> Result<String> {
    let ambient;
    let dataset = match dataset {
        Some(name) => name,
        None => {
            ambient = std::env::var("SPARKLES_DATASET").map_err(|error| match error {
                std::env::VarError::NotPresent => {
                    anyhow::anyhow!("--dataset NAME is required with --server")
                }
                std::env::VarError::NotUnicode(_) => {
                    anyhow::anyhow!("SPARKLES_DATASET must be valid UTF-8")
                }
            })?;
            &ambient
        }
    };
    qualified_dataset(dataset, branch, command)
}

fn memory_query<'a>(data: &'a [PathBuf], branch: Option<&str>) -> Result<Target<QueryLocal<'a>>> {
    if non_main_branch(branch).is_some() {
        bail!("--branch needs a database (--store)");
    }
    Ok(Target::Local(QueryLocal::Memory(data)))
}

fn non_main_branch(branch: Option<&str>) -> Option<&str> {
    branch.filter(|branch| *branch != sparkles::branch::MAIN)
}

pub(crate) fn qualified_dataset(
    dataset: &str,
    branch: Option<&str>,
    command: &str,
) -> Result<String> {
    let (name, qualified) = dataset
        .split_once('@')
        .map_or((dataset, None), |(n, b)| (n, Some(b)));
    if name.trim().is_empty() || matches!(name, "." | "..") || name.contains('/') {
        bail!("invalid --dataset name");
    }
    if qualified
        .into_iter()
        .chain(branch)
        .any(|b| !sparkles::branch::valid_name(b))
    {
        bail!("invalid branch name");
    }
    match (dataset.split_once('@'), branch) {
        (Some((_, qualified)), Some(branch)) if qualified != branch => Err(usage(
            command,
            ErrorKind::ArgumentConflict,
            "--dataset and --branch select different branches",
        )),
        (None, Some(branch)) if branch != sparkles::branch::MAIN => {
            Ok(format!("{dataset}@{branch}"))
        }
        _ => Ok(dataset.to_owned()),
    }
}

fn remote_target<L>(server: &str, dataset: String, insecure_http: bool) -> Result<Target<L>> {
    #[cfg(feature = "auth")]
    {
        if server.starts_with("@desktop/") {
            return Ok(Target::Remote(RemoteTarget {
                base: server.to_owned(),
                dataset,
            }));
        }
        let base = crate::remote::normalize(server, insecure_http).map_err(|error| {
            if server.contains(['@', '?', '#']) {
                anyhow::anyhow!("invalid or disallowed --server URL")
            } else {
                error
            }
        })?;
        Ok(Target::Remote(RemoteTarget { base, dataset }))
    }
    #[cfg(not(feature = "auth"))]
    {
        let _ = server;
        crate::cli::common::no_remote(&dataset, insecure_http)
    }
}

pub(super) fn usage(command: &str, kind: ErrorKind, message: &str) -> anyhow::Error {
    let clap_color = super::style::clap_color_choice_from_env(super::style::choice());
    let mut cli = crate::Cli::command().name("sparkles");
    cli.build();
    let mut cli = super::style::apply_clap_color(cli, clap_color);
    cli.find_subcommand_mut(command)
        .expect("the mixed-target command is defined")
        .error(kind, message)
        .into()
}

pub(crate) fn exit_on_usage<T>(result: Result<T>) -> Result<T> {
    result.map_err(|error| match error.downcast::<clap::Error>() {
        Ok(error) => super::report::usage(error),
        Err(error) => error,
    })
}

const OUTBOUND_FLAGS: [&str; 10] = [
    "outbound_allow_private",
    "outbound_block_private",
    "outbound_allow",
    "outbound_timeout",
    "outbound_max_mb",
    "outbound_request_max_mb",
    "outbound_request_timeout",
    "service_bulk_size",
    "service_bulk_max",
    "service_parallel_max",
];

/// The first explicitly supplied option that a remote query path cannot apply.
#[cfg(feature = "auth")]
#[derive(Default)]
pub(crate) struct RemoteQueryFlags {
    normal: Option<&'static str>,
    live: Option<&'static str>,
}

#[cfg(feature = "auth")]
impl RemoteQueryFlags {
    pub fn from_matches(matches: &clap::ArgMatches) -> Self {
        use clap::parser::ValueSource::CommandLine;
        // The local executor alone applies these settings. --rules already has its own
        // diagnostic on normal remote queries.
        let normal = [
            "at",
            "time",
            "rdfs",
            "rdfs_graph",
            "memory_mb",
            "no_validate",
        ]
        .into_iter()
        .chain(OUTBOUND_FLAGS)
        .find(|flag| matches.value_source(flag) == Some(CommandLine));
        // Live sends only the query and the SSE Accept header, and renders the events.
        let live = normal.or_else(|| {
            [
                "timeout",
                "execution",
                "receipt",
                "reasoning",
                "profile",
                "rules",
                "max_derived",
                "describe",
                "describe_labels",
                "describe_reifiers",
                "describe_max_triples",
                "describe_max_depth",
                "aggregate_errors",
            ]
            .into_iter()
            .find(|flag| matches.value_source(flag) == Some(CommandLine))
        });
        Self { normal, live }
    }

    pub fn validate(self, live: bool) -> Result<()> {
        let (flag, route) = if live {
            (self.live, "a live query")
        } else {
            (self.normal, "a remote query")
        };
        if let Some(flag) = flag {
            let flag = flag.replace('_', "-");
            return Err(usage(
                "query",
                ErrorKind::ArgumentConflict,
                &format!("--{flag} cannot be used for {route}"),
            ));
        }
        Ok(())
    }
}

/// Mixed commands inherit the server from the environment. Only explicit
/// selectors compete with a local target. Check the source before deriving
/// typed arguments, including options inherited by nested commands.
pub(crate) struct CheckTargets;

impl clap::Args for CheckTargets {
    fn augment_args(cmd: clap::Command) -> clap::Command {
        cmd
    }
    fn augment_args_for_update(cmd: clap::Command) -> clap::Command {
        cmd
    }
}

impl clap::FromArgMatches for CheckTargets {
    fn from_arg_matches(root: &clap::ArgMatches) -> clap::error::Result<Self> {
        use clap::parser::ValueSource::CommandLine;
        super::discovery::check(root)?;
        let Some((name, mut args)) = root.subcommand() else {
            return Ok(Self);
        };
        #[cfg(feature = "reasoning")]
        if name == "reason" {
            super::commands::reason::validate(args)?;
            if args.subcommand_name() == Some("query") {
                return Ok(Self);
            }
        }
        if !matches!(
            name,
            "load"
                | "update"
                | "patch"
                | "dump"
                | "dataset"
                | "branch"
                | "index"
                | "memory"
                | "graphrag"
                | "views"
                | "cypher"
                | "analysis"
                | "describe-settings"
                | "quota"
                | "compaction"
                | "ontology"
                | "reason"
                | "merge"
                | "revert"
                | "cherry-pick"
        ) {
            return Ok(Self);
        }
        let parent = args;
        let vector = name == "index" && args.subcommand_name() == Some("vector");
        while let Some((_, child)) = args.subcommand() {
            args = child;
        }
        let explicit = |id| {
            [args, parent].into_iter().any(|m| {
                m.try_contains_id(id).unwrap_or(false) && m.value_source(id) == Some(CommandLine)
            })
        };
        if matches!(name, "load" | "patch") && explicit("dry_run") && explicit("commit_digests") {
            return Err(clap::Error::raw(
                ErrorKind::ArgumentConflict,
                "--commit-digests changes a persistent setting and cannot be used with --dry-run",
            ));
        }
        // Match the typed handler's argument ID, but report the public spelling.
        let (local, selector) = match name {
            "dataset" => ("data_dir", "--data-dir"),
            "ontology" | "reason" if explicit("file") => ("file", "--file"),
            "reason" if explicit("file_option") => ("file_option", "--file"),
            _ => ("loc", "--store"),
        };
        // These local options would otherwise be silently discarded. Inspect
        // value sources so an explicit default is checked just like any other value.
        if !explicit(local) {
            let local_only: &[&str] = match name {
                "update" | "patch" => &["no_validate"],
                "load" => &[
                    "no_validate",
                    "lookup",
                    "parse_mode",
                    "auto_buffer_bytes",
                    "jsonld_streaming",
                    "lenient",
                    "commit_digests",
                ],
                "graphrag" => &["model_config", "model_secret"],
                "views" => &["wait"],
                _ if vector => &[
                    "embedding_secret",
                    "embed_timeout",
                    "embed_api_key_env",
                    "embed_api_key_file",
                ],
                _ => &[],
            };
            let outbound = vector || matches!(name, "update" | "graphrag");
            if let Some(flag) = local_only
                .iter()
                .copied()
                .chain(OUTBOUND_FLAGS.into_iter().filter(|_| outbound))
                .find(|id| explicit(id))
            {
                return Err(clap::Error::raw(
                    ErrorKind::ArgumentConflict,
                    format!("--{} requires --store", flag.replace('_', "-")),
                ));
            }
        }
        // Update resolves its explicit and ambient selectors separately.
        if name == "update" {
            return Ok(Self);
        }
        if name == "graphrag" && explicit("model_secret") && !explicit("model_config") {
            return Err(clap::Error::raw(
                ErrorKind::MissingRequiredArgument,
                "--model-secret requires --model-config",
            ));
        }
        if name == "memory"
            && explicit("results")
            && explicit("json")
            && args
                .get_one::<String>("results")
                .is_some_and(|v| v != "json")
        {
            return Err(clap::Error::raw(
                ErrorKind::ArgumentConflict,
                "--json conflicts with a non-JSON --results format",
            ));
        }
        let local_label = matches!(name, "memory" | "graphrag");
        if !local_label
            && !args.try_contains_id("server").unwrap_or(false)
            && (explicit("dataset") || explicit("insecure_http"))
            && !explicit(local)
        {
            return Err(clap::Error::raw(
                ErrorKind::MissingRequiredArgument,
                "--dataset and --insecure-http require --server",
            ));
        }
        if explicit(local) {
            for (id, flag) in [
                ("server", "--server"),
                ("insecure_http", "--insecure-http"),
                ("dataset", "--dataset"),
                ("if_reachable", "--if-reachable"),
            ] {
                if explicit(id) && !(local_label && id == "dataset") {
                    return Err(clap::Error::raw(
                        ErrorKind::ArgumentConflict,
                        format!("{selector} conflicts with {flag}"),
                    ));
                }
            }
            if local_label && let Some(loc) = args.get_one::<std::path::PathBuf>("loc") {
                super::common::require_database(loc)
                    .map_err(|e| clap::Error::raw(ErrorKind::ValueValidation, e.to_string()))?;
            }
        }
        Ok(Self)
    }

    fn update_from_arg_matches(&mut self, args: &clap::ArgMatches) -> clap::error::Result<()> {
        Self::from_arg_matches(args).map(drop)
    }
}

/// Historical reads use the same target precedence and branch validation as queries.
#[derive(clap::Args)]
pub(crate) struct ReadTarget {
    /// Read a single database offline
    #[arg(long)]
    loc: Option<PathBuf>,
    /// Deployment base URL, defaults to SPARKLES_SERVER
    #[arg(long)]
    server: Option<String>,
    /// Remote dataset name, defaults to SPARKLES_DATASET
    #[arg(long)]
    dataset: Option<String>,
    /// Permit an unencrypted connection outside localhost
    #[arg(long)]
    insecure_http: bool,
}

impl ReadTarget {
    pub(crate) fn resolve(self, command: &str) -> Result<Target<PathBuf>> {
        if let Some(loc) = self.loc {
            if self.server.is_some() || self.dataset.is_some() || self.insecure_http {
                bail!("choose either --store or --server with --dataset");
            }
            return Ok(Target::Local(loc));
        }
        let server = self
            .server
            .or_else(|| std::env::var("SPARKLES_SERVER").ok())
            .context("provide --store or --server with --dataset")?;
        let dataset = remote_dataset(
            self.dataset.as_deref(),
            super::commands::branch::explicit_branch(),
            command,
        )?;
        remote_target(&server, dataset, self.insecure_http)
    }
}

#[cfg(feature = "auth")]
pub(crate) fn read_remote(
    target: RemoteTarget,
    route: &str,
    params: &[(&str, String)],
    accept: &str,
) -> Result<()> {
    let (name, branch) = target
        .dataset
        .split_once('@')
        .map_or((target.dataset.as_str(), None), |(n, b)| (n, Some(b)));
    let client = crate::remote::Remote::open_base(target.base)?;
    let path = format!(
        "/api/v1/datasets/{}/{route}",
        super::common::percent_encode(name)
    );
    let mut query = form_urlencoded::Serializer::new(String::new());
    for (k, v) in params {
        query.append_pair(k, v);
    }
    if let Some(branch) = branch {
        query.append_pair("branch", branch);
    }
    let query = query.finish();
    let path = if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    };
    let request = client
        .req(reqwest::Method::GET, &path)
        .header("accept", accept);
    let mut response = client.check(request.send(), Some(&target.dataset))?;
    let media = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .unwrap_or_default();
    anyhow::ensure!(
        media.trim().eq_ignore_ascii_case(accept),
        "unexpected result media type {media:?}"
    );
    super::report::read_stdout(|out| {
        std::io::copy(&mut response, out)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selectors() -> Selectors<'static> {
        Selectors {
            loc: None,
            server: None,
            dataset: None,
            insecure_http: false,
        }
    }

    #[test]
    fn local_and_jena_data_skip_the_ambient_lookup() {
        let data = ["one.ttl".into(), "two.ttl".into()];
        let local = Selectors {
            loc: Some(Path::new("db")),
            ..selectors()
        };
        assert!(matches!(
            local.query(&[], Some("review"), false, || panic!("ambient lookup")),
            Ok(Target::Local(QueryLocal::Store(loc))) if loc == Path::new("db")
        ));
        assert!(matches!(
            selectors().query(&data, Some("main"), false, || panic!("ambient lookup")),
            Ok(Target::Local(QueryLocal::Memory(files))) if files == &data[..]
        ));
    }

    #[test]
    fn only_a_remote_target_needs_a_dataset() {
        assert!(matches!(
            selectors().query(&[], None, false, || None),
            Ok(Target::Local(QueryLocal::Memory([])))
        ));
        let error = selectors()
            .query(&[], None, false, || Some("http://localhost".into()))
            .err()
            .unwrap();
        assert_eq!(
            error.to_string(),
            "--dataset NAME is required with --server"
        );
    }

    #[cfg(feature = "auth")]
    #[test]
    fn an_explicit_query_server_skips_ambient_lookup_and_normalizes_before_credentials() {
        let remote = Selectors {
            server: Some("https://USER:SECRET@Example.com/base/?token=secret#fragment"),
            dataset: Some("ds"),
            ..selectors()
        };
        let Ok(Target::Remote(target)) =
            remote.query(&[], Some("review"), true, || panic!("ambient lookup"))
        else {
            panic!("expected a remote target");
        };
        assert_eq!(target.base, "https://example.com/base");
        assert_eq!(target.dataset, "ds@review");
    }
}
