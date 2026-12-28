//! `sparkles backup <subcommand>` and the top-level `sparkles repo` spelling for
//! `sparkles backup repo` work on backup repositories without a server.
//! `--repo` takes a repository name from the backup config file
//! (`--backup-config FILE`, `$SPARKLES_BACKUP_CONFIG`, default
//! `$XDG_CONFIG_HOME/sparkles/backup.toml`) or a URL (`file:///abs/dir`,
//! `s3://bucket/prefix?region=…&endpoint=…&path_style=true&allow_http=true`,
//! `memory://`). The manifest cache is `$XDG_CACHE_HOME/sparkles/backup/<repo id>/`.
//! A progress bar goes to stderr on a terminal; exit codes are 0 (ok), 1 (errors)
//! and 2 (warnings, such as orphans in `repo verify`). Ctrl-C cancels the running
//! operation (a second one quits at once).
//!
//! Only `repo add` and `backup create` initialize an empty location; the other
//! commands attach to an existing repository (`memory://` is always new).
//!
//! `sparkles backup --loc DB --out DIR` (no subcommand) keeps writing a compressed
//! N-Quads dump, zstd by default (handled in `main.rs`).

mod remote;
use crate::backup::config::{
    self, ConfigFile, ConfiguredRepository, EncryptionPolicy, KeyInput, KeySource, RecipientInput,
    RepoToml, RepositoryEncryption,
};
use crate::cli::progress::{Bar, QuietArg, end_line};
use crate::state;
use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Subcommand};
use remote::Remote;
use serde::Serialize;
use serde_json::{Value as J, json};
use sparkles::store::StoreOptions;
use sparkles_backup::policy;
use sparkles_backup::{
    BackupSummary, CheckLevel, Credentials, Ctl, GcOptions, Identity, ListFilter, OpenEnv,
    ProtectedVersions, RepoConfig, RepoType, Repository, RestoreOptions, Source, VerifyLevel,
    VerifyOptions, VerifyReport, VerifyStatus,
};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The backup config file of a subcommand.
#[derive(Args, Clone, Debug, Default)]
pub struct ConfigArg {
    /// Backup config file (TOML) naming repositories and policies (default
    /// $XDG_CONFIG_HOME/sparkles/backup.toml)
    #[arg(
        long,
        value_name = "FILE",
        env = "SPARKLES_BACKUP_CONFIG",
        global = true
    )]
    pub backup_config: Option<PathBuf>,
    /// Override online key references when opening a repository (repeatable).
    #[arg(long, global = true)]
    pub repository_key_file: Vec<PathBuf>,
    #[arg(long, global = true)]
    pub repository_key_env: Vec<String>,
    #[arg(long, global = true)]
    pub repository_credential: Vec<String>,
    /// Exact bytes including a final newline.
    #[arg(long, global = true)]
    pub repository_passphrase_file: Vec<PathBuf>,
    /// The identity file of a recovery recipient. Alone it opens the repository read-only.
    /// Beside another key source it reads the backups of a write-only repository.
    #[arg(long, global = true)]
    pub repository_identity_file: Vec<PathBuf>,
    /// JSON argv array, executed directly without a shell; references only.
    #[arg(long, global = true)]
    pub repository_key_command_argv: Option<String>,
    #[arg(long, global = true, default_value_t = 10)]
    pub repository_key_command_timeout: u64,
    #[arg(long, global = true)]
    pub repository_single_key_ok: bool,
    /// Exact slot label for a passphrase override (one source, not counting identity files
    /// beside it).
    #[arg(long, global = true)]
    pub repository_key_label: Option<String>,
}

#[derive(Args, Clone, Debug, Default)]
pub struct NewKeyArgs {
    #[arg(long)]
    pub key_file: Vec<PathBuf>,
    #[arg(long)]
    pub key_env: Vec<String>,
    #[arg(long)]
    pub key_credential: Vec<String>,
    /// Exact bytes including a final newline.
    #[arg(long)]
    pub passphrase_file: Vec<PathBuf>,
    /// The recipient file of an offline recovery identity, which `repo key generate`
    /// writes (repeatable).
    #[arg(long)]
    pub recipient_file: Vec<PathBuf>,
    /// The algorithms to accept: standard, post-quantum (refuses classical recipients) or
    /// cnsa-2.0 (only 32-byte keys and ml-kem-1024 recipients)
    #[arg(long, value_parser = ["standard", "post-quantum", "cnsa-2.0"])]
    pub key_policy: Option<String>,
    #[arg(skip)]
    pub identity_file: Vec<PathBuf>,
    /// JSON argv array; put secrets in the provider, never in argv.
    #[arg(long)]
    pub key_command_argv: Option<String>,
    #[arg(long, default_value_t = 10)]
    pub key_command_timeout: u64,
    /// A custom label when adding exactly one input.
    #[arg(long)]
    pub key_label: Option<String>,
    #[arg(long)]
    pub single_key_ok: bool,
}
impl NewKeyArgs {
    fn references(&self) -> Result<Option<RepositoryEncryption>> {
        let mut keys = Vec::new();
        for (i, path) in self.key_file.iter().enumerate() {
            keys.push(KeyInput {
                label: format!("file-{}", i + 1),
                key: KeySource::File {
                    path: std::path::absolute(path)?.to_string_lossy().into_owned(),
                },
            });
        }
        for (i, var) in self.key_env.iter().enumerate() {
            keys.push(KeyInput {
                label: format!("env-{}", i + 1),
                key: KeySource::Env { var: var.clone() },
            });
        }
        for (i, name) in self.key_credential.iter().enumerate() {
            keys.push(KeyInput {
                label: format!("credential-{}", i + 1),
                key: KeySource::Credential { name: name.clone() },
            });
        }
        for (i, path) in self.passphrase_file.iter().enumerate() {
            keys.push(KeyInput {
                label: format!("passphrase-{}", i + 1),
                key: KeySource::PassphraseFile {
                    path: std::path::absolute(path)?.to_string_lossy().into_owned(),
                },
            });
        }
        if let Some(argv) = &self.key_command_argv {
            let argv = serde_json::from_str(argv)
                .map_err(|_| anyhow!("key command must be a JSON argv array"))?;
            keys.push(KeyInput {
                label: "command-1".into(),
                key: KeySource::Command {
                    argv,
                    timeout_secs: self.key_command_timeout,
                },
            });
        }
        // A given label may name another key's slot, so no identity takes it.
        let identity_labels = (1..)
            .map(|i| format!("identity-{i}"))
            .filter(|label| self.key_label.as_ref() != Some(label));
        for (path, label) in self.identity_file.iter().zip(identity_labels) {
            keys.push(KeyInput {
                label,
                key: KeySource::IdentityFile {
                    path: std::path::absolute(path)?.to_string_lossy().into_owned(),
                },
            });
        }
        let mut recipients = Vec::new();
        for (i, path) in self.recipient_file.iter().enumerate() {
            recipients.push(RecipientInput {
                label: format!("recipient-{}", i + 1),
                path: std::path::absolute(path)?.to_string_lossy().into_owned(),
            });
        }
        if keys.is_empty() && recipients.is_empty() {
            if self.key_label.is_some() || self.single_key_ok || self.key_policy.is_some() {
                bail!("key label, key policy and single-key override require a key source");
            }
            return Ok(None);
        }
        if let Some(label) = &self.key_label {
            // An identity needs no stored label, so beside another key the label is that
            // key's.
            let identity = |input: &KeyInput| matches!(input.key, KeySource::IdentityFile { .. });
            let only_identities = keys.iter().all(identity);
            let mut labelled: Vec<_> = keys
                .iter_mut()
                .filter(|input| only_identities || !identity(input))
                .collect();
            match (labelled.as_mut_slice(), recipients.as_mut_slice()) {
                ([key], []) => key.label.clone_from(label),
                ([], [recipient]) => recipient.label.clone_from(label),
                _ => bail!("--key-label requires exactly one new key source"),
            }
        }
        let settings = RepositoryEncryption {
            keys,
            recipients,
            policy: match self.key_policy.as_deref() {
                Some("post-quantum") => EncryptionPolicy::PostQuantum,
                Some("cnsa-2.0") => EncryptionPolicy::Cnsa2,
                _ => EncryptionPolicy::Standard,
            },
            write_only: false,
            single_key_ok: self.single_key_ok,
        };
        settings.validate_inputs()?;
        Ok(Some(settings))
    }
}
impl ConfigArg {
    fn keys(&self) -> Result<Option<RepositoryEncryption>> {
        NewKeyArgs {
            key_file: self.repository_key_file.clone(),
            key_env: self.repository_key_env.clone(),
            key_credential: self.repository_credential.clone(),
            passphrase_file: self.repository_passphrase_file.clone(),
            key_command_argv: self.repository_key_command_argv.clone(),
            key_command_timeout: self.repository_key_command_timeout,
            single_key_ok: self.repository_single_key_ok,
            key_label: self.repository_key_label.clone(),
            identity_file: self.repository_identity_file.clone(),
            ..Default::default()
        }
        .references()
    }

    /// The key references to open a repository with: the overrides given here, or else
    /// `configured`. Overrides replace the configured keys. The configured policy and
    /// write-only setting still apply, and so do the configured recipients unless the
    /// override is an identity alone, which opens the repository read-only.
    fn encryption(
        &self,
        configured: Option<RepositoryEncryption>,
    ) -> Result<Option<RepositoryEncryption>> {
        let Some(mut overrides) = self.keys()? else {
            return Ok(configured);
        };
        if let Some(configured) = configured {
            overrides.policy = configured.policy;
            overrides.write_only = configured.write_only;
            if !overrides.recovery_only() {
                overrides.recipients = configured.recipients;
            }
        }
        overrides.validate()?;
        Ok(Some(overrides))
    }
}

/// How a subcommand prints its result.
#[derive(Args, Clone, Debug, Default)]
pub struct OutputArg {
    /// Output: text or json
    #[arg(long, default_value = "text", value_parser = ["text", "json"], global = true)]
    pub format: String,
    /// Same as --format json
    #[arg(long, global = true)]
    pub json: bool,
}

impl OutputArg {
    fn is_json(&self) -> bool {
        self.json || self.format == "json"
    }
}

#[derive(Subcommand, Debug)]
pub enum RepoCmd {
    /// Add a repository to the backup config file, initialize it (or attach to it) and
    /// test it
    Add {
        /// Repository name: a-z, 0-9, '_' and '-'
        name: String,
        /// A local or mounted directory
        #[arg(long, required_unless_present = "s3", conflicts_with = "s3")]
        path: Option<PathBuf>,
        /// An S3 bucket
        #[arg(long, value_name = "BUCKET")]
        s3: Option<String>,
        /// Key prefix inside the bucket
        #[arg(long, requires = "s3")]
        prefix: Option<String>,
        #[arg(long, requires = "s3")]
        region: Option<String>,
        /// The service URL of MinIO, Cloudflare R2, Ceph RGW, …
        #[arg(long, requires = "s3")]
        endpoint: Option<String>,
        /// Path-style addressing (MinIO)
        #[arg(long, requires = "s3")]
        path_style: bool,
        /// Allow an http:// endpoint
        #[arg(long, requires = "s3")]
        allow_http: bool,
        /// Where S3 credentials come from: default (the AWS provider chain, the
        /// default), env (the AWS_* variables), env:KEY_VAR,SECRET_VAR[,TOKEN_VAR], or
        /// file:PATH (JSON)
        #[arg(long, requires = "s3")]
        credentials: Option<String>,
        /// Keep the credential source in the config file as [credentials.NAME], which the
        /// repository names: with --credentials it defines it, without it uses the one
        /// defined. A server started with this file can then register S3 repositories
        /// through its API with {"source": "named", "name": NAME}
        #[arg(long, value_name = "NAME", requires = "s3")]
        credentials_name: Option<String>,
        /// Never write to it (restore and verify only)
        #[arg(long)]
        readonly: bool,
        /// Use content-defined vocabulary chunks.
        #[arg(long, alias = "content-defined-chunking")]
        fastcdc: bool,
        #[arg(long, requires = "s3")]
        storage_class: Option<String>,
        #[arg(long, requires_all=["s3","retention_days"])]
        object_lock: Option<String>,
        #[arg(long, requires = "object_lock")]
        retention_days: Option<u16>,
        #[arg(long, requires = "object_lock")]
        legal_hold: bool,
        /// Attach only: fail unless the location already holds a repository
        #[arg(long)]
        no_init: bool,
        /// Initialize a client-encrypted repository (feature backup-encryption).
        #[arg(long)]
        encrypt: bool,
        /// Let this host write backups that only the holders of the recipients' identity
        /// files can read. Requires --recipient-file.
        #[arg(long, requires_all = ["encrypt", "recipient_file"])]
        write_only: bool,
        #[command(flatten)]
        keys: NewKeyArgs,
        #[command(flatten)]
        config: Box<ConfigArg>,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Manage encrypted repository recovery slots; secrets never appear in output.
    Key {
        #[command(subcommand)]
        command: RepoKeyCmd,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// List the repositories of the backup config file
    List {
        #[command(flatten)]
        remote: Remote,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Show a repository: settings, id, reachability and totals
    Show {
        #[command(flatten)]
        remote: Remote,
        /// A name from the backup config file, or a URL
        name: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Run the connection test (create, create again, read, list, delete a probe)
    Test {
        #[command(flatten)]
        remote: Remote,
        /// A name from the backup config file, or a URL
        repo: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Verify every backup of a repository and count orphaned blobs; exits 0 when
    /// clean, 1 on errors, 2 on warnings only (orphans)
    Verify {
        #[command(flatten)]
        remote: Remote,
        repo: String,
        /// exists or data
        #[arg(long, default_value = "exists", value_parser = ["exists", "data"])]
        level: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Remove a repository from the backup config file (its contents stay)
    Remove {
        name: String,
        #[command(flatten)]
        config: ConfigArg,
    },
    /// Copy verified backups to an existing repository, preserving complete runs.
    Copy {
        source: String,
        destination: String,
        #[arg(long = "name")]
        names: Vec<String>,
        /// Select this dataset's backups, including entire runs that contain it.
        #[arg(long)]
        dataset: Option<String>,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        allow_plaintext_destination: bool,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
        #[command(flatten)]
        remote: Remote,
    },
    /// Delete blobs no backup references (two-phase, under a repository lock)
    #[command(visible_alias = "prune")]
    Gc {
        #[command(flatten)]
        remote: Remote,
        repo: String,
        /// Report what would be deleted, delete nothing
        #[arg(long)]
        dry_run: bool,
        /// Keep unreferenced blobs younger than this (e.g. 24h, 7d)
        #[arg(long, default_value = "24h")]
        grace: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// List the repository's locks, or break one
    Locks {
        repo: String,
        /// Delete the lock with this id
        #[arg(long = "break", value_name = "ID")]
        break_lock: Option<String>,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
}

#[derive(Subcommand, Debug)]
pub enum RepoKeyCmd {
    /// Write a new recovery key pair: an identity file with the private key, to keep
    /// offline, and a recipient file with the public key. Existing files are never replaced
    Generate {
        #[arg(long, value_name = "FILE")]
        identity_file: PathBuf,
        #[arg(long, value_name = "FILE")]
        recipient_file: PathBuf,
        /// ml-kem-1024 (post-quantum), p384-ml-kem-1024 (hybrid) or p384 (classical, which
        /// a quantum computer could break)
        #[arg(long, default_value = "ml-kem-1024", value_parser = ["ml-kem-1024", "p384-ml-kem-1024", "p384"])]
        suite: String,
    },
    List {
        #[arg(long)]
        repo: String,
    },
    Add {
        #[arg(long)]
        repo: String,
        #[command(flatten)]
        keys: NewKeyArgs,
    },
    Remove {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        slot: Uuid,
    },
    RotateMaster {
        #[arg(long)]
        repo: String,
    },
    Retire {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        epoch: u32,
    },
}

#[derive(Subcommand, Debug)]
pub enum BackupCmd {
    /// Export trusted Object Lock version IDs as JSON to stdout.
    ExportProtected {
        #[arg(long)]
        repo: String,
        #[arg(long)]
        name: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Check an external Object Lock inventory. Exit 2 if any keys are shadowed.
    #[command(alias = "verify-protected")]
    CheckProtected {
        #[arg(long)]
        repo: String,
        #[arg(long, value_name = "FILE")]
        inventory: PathBuf,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Recover protected versions into an absent or empty directory.
    RestoreProtected {
        #[arg(long)]
        repo: String,
        #[arg(long, value_name = "FILE")]
        inventory: PathBuf,
        #[arg(long, required_unless_present = "dry_run")]
        to: Option<PathBuf>,
        /// Check visibility without downloading payloads or publishing a restore.
        #[arg(long)]
        dry_run: bool,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// Back up a database directory that no server has open to a repository
    Create {
        #[command(flatten)]
        remote: Remote,
        #[arg(long,required_unless_present_any=["data","server"], conflicts_with_all=["data","server","whole_server"])]
        loc: Option<PathBuf>,
        /// Capture a stopped catalog. Select datasets by repeating --dataset.
        #[arg(long, conflicts_with = "server")]
        data: Option<PathBuf>,
        /// Include the server settings and catalog in the run.
        #[arg(long)]
        whole_server: bool,
        /// Include retained generations, pins and retention settings.
        #[arg(long, alias = "history")]
        include_history: bool,
        /// A repository name from the backup config file, or a URL
        #[arg(long)]
        repo: String,
        /// Backup name (default {dataset}-{time})
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        note: Option<String>,
        /// The dataset name recorded in the backup (default: the directory's name)
        #[arg(long, value_name = "NAME", value_delimiter = ',', alias = "datasets")]
        dataset: Vec<String>,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
        #[command(flatten)]
        license: crate::resources::export::LocalArgs,
    },
    /// List a repository's backups, newest first
    List {
        #[command(flatten)]
        remote: Remote,
        #[arg(long)]
        repo: String,
        /// Only backups of this dataset name
        #[arg(long, conflicts_with = "dataset_id")]
        dataset: Option<String>,
        /// Only backups of this dataset id
        #[arg(long)]
        dataset_id: Option<String>,
        /// Only backups made by this policy
        #[arg(long)]
        policy: Option<String>,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Show a backup's manifest
    #[command(alias = "inspect")]
    Show {
        #[command(flatten)]
        remote: Remote,
        /// Dataset route on the remote server. Inferred for repository administrators.
        #[arg(long, requires = "server")]
        dataset: Option<String>,
        #[arg(long)]
        repo: String,
        name: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Delete a backup (its manifest; blobs go at the next GC)
    Delete {
        #[command(flatten)]
        remote: Remote,
        /// Dataset route on the remote server. Inferred for repository administrators.
        #[arg(long, requires = "server")]
        dataset: Option<String>,
        #[arg(long)]
        repo: String,
        name: String,
        #[command(flatten)]
        config: ConfigArg,
    },
    /// Restore a backup to a directory, or into a stopped server's data directory
    Restore {
        #[command(flatten)]
        remote: Remote,
        /// Dataset route on the remote server. Inferred for repository administrators.
        #[arg(long, requires = "server")]
        dataset: Option<String>,
        #[arg(long)]
        repo: String,
        name: String,
        /// Restore into this directory (absent or empty)
        #[arg(long, required_unless_present_any = ["data","server"], conflicts_with_all = ["data","server"])]
        to: Option<PathBuf>,
        /// With --to: replace the database in DIR (no process may hold it)
        #[arg(long, conflicts_with = "data")]
        replace: bool,
        /// A stopped server's data directory: restore into databases/<name> and
        /// register it
        #[arg(long, conflicts_with = "server")]
        data: Option<PathBuf>,
        /// With --data: the dataset name (default: the backup's)
        #[arg(long = "as", value_name = "DS", conflicts_with = "to")]
        as_name: Option<String>,
        /// auto (keep the dataset id unless a dataset has it), new, or keep
        #[arg(long, default_value = "auto", value_parser = ["auto", "new", "keep"])]
        identity: String,
        /// Integrity check of the restored database: quick, full or none
        #[arg(long, default_value = "quick", value_parser = ["quick", "full", "none"])]
        check: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Verify a backup: exists (blobs present), data (blobs hashed) or restore (a full
    /// restore and check in a temporary directory); exits 1 when it fails
    Verify {
        #[command(flatten)]
        remote: Remote,
        /// Dataset route on the remote server. Inferred for repository administrators.
        #[arg(long, requires = "server")]
        dataset: Option<String>,
        #[arg(long)]
        repo: String,
        name: String,
        #[arg(long, default_value = "exists", value_parser = ["exists", "data", "restore"])]
        level: String,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Restore a complete server or multi-dataset run offline into an empty catalog.
    #[command(visible_alias = "restore-run")]
    RestoreServer {
        name: String,
        #[arg(long)]
        repo: String,
        #[arg(long)]
        data: PathBuf,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// Lifecycle policies of the backup config file
    Policy {
        #[command(subcommand)]
        cmd: PolicyCmd,
        #[command(flatten)]
        config: ConfigArg,
        #[command(flatten)]
        out: OutputArg,
    },
    /// Manage backup repositories
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
}

#[derive(Subcommand, Debug)]
pub enum PolicyCmd {
    /// List the policies
    List,
    /// Show a policy, its next runs and what its retention keeps
    Show { policy: String },
    /// Run a configured policy against a stopped catalog
    Run {
        policy: String,
        /// Data directory of a stopped server
        #[arg(long, alias = "data-dir", value_name = "DIR")]
        data: PathBuf,
        /// What to do when catalog data cannot be cleared for redistribution
        #[arg(long, value_enum, default_value_t = crate::resources::license::Policy::Warn)]
        license_policy: crate::resources::license::Policy,
        #[command(flatten)]
        quiet: QuietArg,
    },
    /// A policy's backups in its repository, by run, with the retention verdicts
    History { policy: String },
    /// The next runs of a schedule, and its description
    Preview {
        /// cron (5 or 6 fields) or "every <duration>"
        schedule: String,
        /// IANA time zone
        #[arg(long, default_value = "UTC")]
        tz: String,
        /// How many runs
        #[arg(long, default_value_t = 5)]
        count: usize,
    },
}

/// The name a repository given by URL has (in `restore.json` and listings).
const URL_REPO_NAME: &str = "cli";

/// Exit status when only warnings were found.
const WARNINGS: i32 = 2;

// ------------------------------------------------------------------ plumbing ------

/// The runtime driving the engine, with Ctrl-C wired to a cancel flag.
struct Cli {
    rt: tokio::runtime::Runtime,
    cancel: Arc<AtomicBool>,
    bar: Bar,
}

impl Cli {
    /// A runtime for short operations, which draw no progress.
    fn new() -> Result<Cli> {
        Self::with_bar(QuietArg { quiet: true })
    }

    /// A runtime whose operations draw a bar. The caller finishes the bar before it
    /// prints its result.
    fn with_bar(quiet: QuietArg) -> Result<Cli> {
        let mut cli = Self::with_cancel(Arc::new(AtomicBool::new(false)))?;
        cli.bar = Bar::beside_handler(quiet.quiet);
        let c = cli.cancel.clone();
        cli.rt.spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() {
                end_line();
                if c.swap(true, Ordering::Relaxed) {
                    std::process::exit(130);
                }
                eprintln!("cancelling (Ctrl-C again to quit)");
            }
        });
        Ok(cli)
    }

    /// A policy worker drives provider/open I/O here while the owning CLI runtime
    /// keeps servicing signals. Both runtimes share the same cancellation flag.
    fn with_cancel(cancel: Arc<AtomicBool>) -> Result<Cli> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let bar = Bar::beside_handler(true);
        Ok(Cli { rt, cancel, bar })
    }

    fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    /// Run `work`, which blocks its thread, on another thread with a runtime of its own,
    /// while this one keeps servicing Ctrl-C. A library call that drives its own runtime
    /// needs this. The work gets this runtime's cancellation and progress.
    fn on_worker<T: Send>(
        &self,
        work: impl FnOnce(&Cli, &sparkles::task::Control) -> Result<T> + Send,
    ) -> Result<T> {
        let ctl = self.ctl().control();
        let (send, receive) = tokio::sync::oneshot::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let result = Cli::with_cancel(ctl.cancel.flag()).and_then(|cli| work(&cli, &ctl));
                let _ = send.send(result);
            });
            let result = self.block_on(receive);
            worker
                .join()
                .map_err(|_| anyhow!("the backup worker failed"))?;
            result?
        })
    }

    /// Cancellation, and the progress that the bar draws.
    fn ctl(&self) -> Ctl {
        Ctl {
            cancel: self.cancel.clone(),
            progress: self.bar.progress().as_fn(),
        }
    }

    /// Open (attach to) a repository; `init` also initializes an empty location.
    fn open(&self, cfg: &Registered, init: bool) -> Result<Repository> {
        self.open_forbidden(cfg, init, &[])
    }
    fn open_forbidden(
        &self,
        cfg: &Registered,
        init: bool,
        forbidden: &[PathBuf],
    ) -> Result<Repository> {
        self.open_options(cfg, init, forbidden, &cfg.options)
    }

    fn open_options(
        &self,
        cfg: &ConfiguredRepository,
        init: bool,
        forbidden: &[PathBuf],
        options: &sparkles_backup::RepositoryOptions,
    ) -> Result<Repository> {
        let env = OpenEnv {
            cache_dir: cache_dir(),
            init: init || cfg.kind == RepoType::Memory,
            ..Default::default()
        };
        if let Some(settings) = &cfg.encryption {
            #[cfg(feature = "backup-encryption")]
            {
                let mut roots = forbidden.to_vec();
                if let Some(path) = &cfg.path {
                    roots.push(path.into());
                }
                let context = sparkles::backup::keys::KeyContext::from_environment(roots);
                sparkles_backup::crypto::prepare_key_memory_for_process()?;
                let keys = self.block_on(sparkles::backup::keys::resolve(
                    settings,
                    &context,
                    &self.ctl(),
                ))?;
                return self
                    .block_on(Repository::open_encrypted_with_options(
                        &cfg.config,
                        &env,
                        &keys,
                        options,
                    ))
                    .map_err(Into::into);
            }
            #[cfg(not(feature = "backup-encryption"))]
            {
                let _ = (settings, forbidden);
                bail!(
                    "encrypted repository operation requires a build with backup-encryption enabled"
                );
            }
        }
        self.block_on(Repository::open_with_options(&cfg.config, &env, options))
            .with_context(|| format!("repository {}", describe_repo(cfg)))
    }
}

/// `$XDG_CONFIG_HOME`/`$XDG_CACHE_HOME` style directory: the variable if it is an
/// absolute path, else `$HOME/<fallback>`.
fn xdg_dir(var: &str, fallback: &str) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(var).map(PathBuf::from)
        && v.is_absolute()
    {
        return Some(v);
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(fallback))
}

/// The backup config file: `--backup-config`, `$SPARKLES_BACKUP_CONFIG`, else
/// `$XDG_CONFIG_HOME/sparkles/backup.toml`.
fn config_path(c: &ConfigArg) -> Result<PathBuf> {
    match &c.backup_config {
        Some(p) => Ok(p.clone()),
        None => xdg_dir("XDG_CONFIG_HOME", ".config")
            .map(|d| d.join("sparkles").join("backup.toml"))
            .ok_or_else(|| {
                anyhow!("no backup config file: pass --backup-config (HOME is not set)")
            }),
    }
}

/// The manifest cache root (`None` without a home directory).
fn cache_dir() -> Option<PathBuf> {
    xdg_dir("XDG_CACHE_HOME", ".cache").map(|d| d.join("sparkles").join("backup"))
}

/// The config file at `path`, or an empty one if it does not exist.
fn load_or_empty(path: &Path) -> Result<ConfigFile> {
    if path.exists() {
        config::load(path)
    } else {
        Ok(ConfigFile {
            version: 1,
            ..Default::default()
        })
    }
}

/// The config file at `path`, which must exist.
fn load_existing(path: &Path) -> Result<ConfigFile> {
    if !path.exists() {
        bail!(
            "backup config {} does not exist (add a repository with `sparkles repo add`, or pass --backup-config)",
            path.display()
        );
    }
    config::load(path)
}

// Home Manager and other declarative tools install links to immutable files.
// A rename would silently detach the managed path, even for a dangling link.
fn check_config_writable(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => bail!(
            "backup config {} is a symlink; edit its declaration or choose a writable --backup-config",
            path.display()
        ),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("checking backup config {}", path.display())),
    }
}

/// Rewrite the config file atomically (a temporary file with mode 0600, synced, then
/// renamed over it).
fn save_config(path: &Path, f: &ConfigFile) -> Result<()> {
    let text = f.to_text()?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let r = (|| -> Result<()> {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut file = o.open(&tmp)?;
        #[cfg(unix)]
        {
            // an existing temporary file keeps its mode
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        check_config_writable(path)?;
        std::fs::rename(&tmp, path)?;
        state::sync_dir(dir)
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r.with_context(|| format!("writing backup config {}", path.display()))
}

struct Registered {
    configured: ConfiguredRepository,
    options: sparkles_backup::RepositoryOptions,
}
impl std::ops::Deref for Registered {
    type Target = ConfiguredRepository;
    fn deref(&self) -> &Self::Target {
        &self.configured
    }
}

/// The configuration of `--repo`: a URL, or a name from the config file.
fn resolve(repo: &str, c: &ConfigArg) -> Result<Registered> {
    if repo.contains("://") {
        return Ok(Registered {
            options: Default::default(),
            configured: ConfiguredRepository::new(
                RepoConfig::from_url(URL_REPO_NAME, repo)?,
                c.encryption(None)?,
            ),
        });
    }
    let path = config_path(c)?;
    let f = load_existing(&path)?;
    match f.repositories.get(repo) {
        Some(r) => {
            let retained = r.configured(repo)?;
            let mut resolved = f.resolve_credentials(retained.config)?;
            // An override can replace a configured identity with a key that writes, so
            // the effective value follows the keys in use.
            resolved.readonly = r.readonly;
            let encryption = c.encryption(retained.encryption)?;
            Ok(Registered {
                configured: ConfiguredRepository::new(resolved, encryption),
                options: sparkles_backup::RepositoryOptions::registered(&path, repo)?,
            })
        }
        None => bail!(
            "no repository {repo:?} in {} (known: {}); a URL (file:///dir, s3://bucket/prefix) works too",
            path.display(),
            if f.repositories.is_empty() {
                "none".to_string()
            } else {
                f.repositories
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ),
    }
}

/// `name (type location)` of a configuration, for messages.
fn describe_repo(c: &RepoConfig) -> String {
    if c.name == URL_REPO_NAME {
        c.location()
    } else {
        format!("{} ({} {})", c.name, c.kind.as_str(), c.location())
    }
}

fn print_json<T: Serialize + ?Sized>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// Leave with `code` after flushing stdout.
fn exit_with(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    std::process::exit(code)
}

/// A byte count with decimal units (`286.1 MB`).
fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1000.0;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

fn short_id(id: &Uuid) -> String {
    format!("{}…", &id.simple().to_string()[..8])
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

pub(crate) use crate::backup::plural;

/// Rows as aligned columns (two spaces apart; the last column is not padded).
fn table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut width = vec![0; cols];
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            width[i] = width[i].max(c.chars().count());
        }
    }
    let mut out = String::new();
    for r in rows {
        let mut line = String::new();
        for (i, c) in r.iter().enumerate() {
            if i + 1 < r.len() {
                line.push_str(&format!("{c:<w$}  ", w = width[i]));
            } else {
                line.push_str(c);
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(not(feature = "backup-encryption"))]
fn run_repo_key(_command: RepoKeyCmd, _config: &ConfigArg, _out: &OutputArg) -> Result<()> {
    bail!("encrypted repository operation requires a build with backup-encryption enabled")
}

/// Write a new recovery key pair. Only its public fingerprint is printed.
#[cfg(feature = "backup-encryption")]
fn generate_recovery_pair(
    identity_file: &Path,
    recipient_file: &Path,
    suite: &str,
    out: &OutputArg,
) -> Result<()> {
    use sparkles_backup::crypto::{RecipientSuite, generate_identity};
    let suite =
        RecipientSuite::parse(suite).ok_or_else(|| anyhow!("unknown recipient suite {suite:?}"))?;
    sparkles_backup::crypto::prepare_key_memory_for_process()?;
    let pair = generate_identity(suite)?;
    write_new_file(identity_file, &pair.identity, 0o600)?;
    if let Err(error) = write_new_file(recipient_file, pair.recipient.as_bytes(), 0o644) {
        // Nothing is wrapped to this pair yet, so the identity just written is useless.
        let _ = std::fs::remove_file(identity_file);
        return Err(error);
    }
    if !suite.post_quantum() {
        eprintln!(
            "warning: {} is a classical suite; a quantum computer could open backups wrapped to it",
            suite.as_str()
        );
    }
    if out.is_json() {
        return print_json(&json!({
            "suite": suite.as_str(),
            "kekId": pair.kek_id,
            "identityFile": identity_file,
            "recipientFile": recipient_file,
        }));
    }
    println!(
        "{} · {} · identity {} · recipient {}",
        pair.kek_id,
        suite.as_str(),
        identity_file.display(),
        recipient_file.display()
    );
    Ok(())
}

/// Create `path` with `mode` and make it durable. An existing file is an error, and a
/// file that could not be written completely is removed.
#[cfg(feature = "backup-encryption")]
fn write_new_file(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    let written = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        state::sync_dir(path.parent().unwrap_or(Path::new(".")))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.with_context(|| format!("writing {}", path.display()))
}

#[cfg(feature = "backup-encryption")]
fn run_repo_key(command: RepoKeyCmd, config: &ConfigArg, out: &OutputArg) -> Result<()> {
    let new_settings = match &command {
        RepoKeyCmd::Add { keys, .. } => {
            if keys.key_label.is_none() {
                bail!("key add requires --key-label for the independent recovery slot");
            }
            let settings = keys
                .references()?
                .ok_or_else(|| anyhow!("a new recovery key source is required"))?;
            if settings.keys.len() + settings.recipients.len() != 1 {
                bail!("key add accepts exactly one recovery input");
            }
            if keys.key_policy.is_some() {
                bail!("key add uses the repository's configured key policy");
            }
            Some(settings)
        }
        _ => None,
    };
    let name = match &command {
        RepoKeyCmd::List { repo }
        | RepoKeyCmd::Add { repo, .. }
        | RepoKeyCmd::Remove { repo, .. }
        | RepoKeyCmd::RotateMaster { repo }
        | RepoKeyCmd::Retire { repo, .. } => repo,
        RepoKeyCmd::Generate {
            identity_file,
            recipient_file,
            suite,
        } => return generate_recovery_pair(identity_file, recipient_file, suite, out),
    };
    let cfg = resolve(name, config)?;
    let cli = Cli::new()?;
    let repo = cli.open(&cfg, false)?;
    match command {
        RepoKeyCmd::Generate { .. } => unreachable!("needs no repository"),
        RepoKeyCmd::List { .. } => {
            let slots = cli.block_on(repo.key_list())?;
            if out.is_json() {
                return print_json(&json!({"slots":slots}));
            }
            for slot in slots {
                println!(
                    "{} · epoch {} · {} · {} · {}",
                    slot.id, slot.epoch, slot.label, slot.source, slot.kek_id
                );
            }
        }
        RepoKeyCmd::Add { .. } => {
            let settings = new_settings.expect("validated key-add input");
            let mut roots = Vec::new();
            if let Some(path) = &cfg.path {
                roots.push(path.into());
            }
            let context = sparkles::backup::keys::KeyContext::from_environment(roots);
            sparkles_backup::crypto::prepare_key_memory_for_process()?;
            let inputs = cli.block_on(sparkles::backup::keys::resolve_inputs(
                &settings,
                &context,
                &cli.ctl(),
            ))?;
            let added = if let Some(key) = inputs.keys.first() {
                cli.block_on(repo.key_add(key, &cli.ctl()))?
            } else if let Some(recipient) = inputs.recipients.first() {
                cli.block_on(repo.key_add_recipient(recipient, &cli.ctl()))?
            } else {
                cli.block_on(repo.key_add_passphrase(&inputs.passphrases[0], &cli.ctl()))?
            };
            if out.is_json() {
                return print_json(&json!({"slots":added}));
            }
            for slot in added {
                println!("added {} · epoch {} · {}", slot.id, slot.epoch, slot.label);
            }
        }
        RepoKeyCmd::Remove { slot, .. } => {
            let removed = cli.block_on(repo.key_remove(slot, &cli.ctl()))?;
            if out.is_json() {
                return print_json(&json!({"slot":slot,"removed":removed}));
            }
            println!("slot {slot} · removed {removed}");
        }
        RepoKeyCmd::RotateMaster { .. } => {
            let epoch = cli.block_on(repo.key_rotate(&cli.ctl()))?;
            if out.is_json() {
                return print_json(&json!({"epoch":epoch}));
            }
            println!("active epoch {epoch}");
        }
        RepoKeyCmd::Retire { epoch, .. } => {
            cli.block_on(repo.key_retire(epoch, &cli.ctl()))?;
            if out.is_json() {
                return print_json(&json!({"epoch":epoch,"retired":true}));
            }
            println!("retired epoch {epoch}");
        }
    }
    Ok(())
}

fn verify_level(s: &str) -> VerifyLevel {
    match s {
        "data" => VerifyLevel::Data,
        "restore" => VerifyLevel::Restore,
        _ => VerifyLevel::Exists,
    }
}

fn status_str(s: VerifyStatus) -> &'static str {
    match s {
        VerifyStatus::Ok => "ok",
        VerifyStatus::Warning => "warning",
        VerifyStatus::Error => "error",
    }
}

// ---------------------------------------------------------------- sparkles repo ------

/// Run a repository management command from either CLI spelling.
pub fn run_repo(cmd: RepoCmd) -> Result<()> {
    match cmd {
        RepoCmd::Add {
            name,
            path: dir,
            s3,
            prefix,
            region,
            endpoint,
            path_style,
            allow_http,
            credentials,
            credentials_name,
            readonly,
            no_init,
            fastcdc,
            storage_class,
            object_lock,
            retention_days,
            legal_hold,
            encrypt,
            write_only,
            keys,
            config,
            out,
        } => {
            let mut encryption = keys.references()?;
            if let Some(settings) = &mut encryption {
                settings.write_only = write_only;
                settings.validate()?;
            }
            if encrypt != encryption.is_some() {
                bail!("--encrypt requires key source references; key sources require --encrypt");
            }
            if !no_init
                && encryption
                    .as_ref()
                    .is_some_and(|s| s.keys.len() + s.recipients.len() == 1 && !s.single_key_ok)
            {
                bail!(
                    "initializing with one key requires --single-key-ok or an independent second key source"
                );
            }
            if !no_init
                && encryption
                    .as_ref()
                    .is_some_and(|s| s.write_only && s.recipients.len() == 1 && !s.single_key_ok)
            {
                bail!(
                    "a write-only repository with one recipient requires --single-key-ok or a second --recipient-file, since only the recipients can read its backups"
                );
            }
            #[cfg(not(feature = "backup-encryption"))]
            if encrypt {
                bail!(
                    "encrypted repository operation requires a build with backup-encryption enabled"
                );
            }
            let mut cfg = RepoConfig {
                name: name.clone(),
                conditional_writes: true,
                readonly,
                ..Default::default()
            };
            let s3_only = prefix.is_some()
                || region.is_some()
                || endpoint.is_some()
                || path_style
                || allow_http
                || credentials.is_some()
                || credentials_name.is_some();
            if dir.is_some() && s3_only {
                clap::Error::raw(
                    clap::error::ErrorKind::ArgumentConflict,
                    "--prefix, --region, --endpoint, --path-style, --allow-http, --credentials and --credentials-name only apply to --s3\n",
                )
                .exit();
            }
            let path = config_path(&config)?;
            check_config_writable(&path)?;
            let mut f = load_or_empty(&path)?;
            // whether a credential source was defined in the config file
            let mut defined = false;
            match (dir, s3) {
                (Some(p), _) => {
                    cfg.kind = RepoType::Fs;
                    let p = std::path::absolute(&p)
                        .with_context(|| format!("resolving {}", p.display()))?;
                    cfg.path = Some(p.to_string_lossy().into_owned());
                }
                (None, Some(bucket)) => {
                    cfg.kind = RepoType::S3;
                    cfg.bucket = Some(bucket);
                    cfg.prefix = prefix.filter(|p| !p.trim_matches('/').is_empty());
                    cfg.region = region;
                    cfg.endpoint = endpoint;
                    cfg.path_style = path_style;
                    cfg.allow_http = allow_http;
                    let source = credentials.as_deref().map(parse_credentials).transpose()?;
                    (cfg.credentials, defined) =
                        credential_source(&mut f, &path, source, credentials_name)?;
                }
                (None, None) => bail!("--path or --s3 is required"),
            }
            cfg.validate(&[])?;
            if f.repositories.contains_key(&name) || f.policies.contains_key(&name) {
                bail!("{} already defines {name:?}", path.display());
            }
            if let Some((other, _)) = f
                .repositories
                .iter()
                .find(|(n, r)| r.configured(n).is_ok_and(|r| r.same_location(&cfg)))
            {
                bail!(
                    "repository {other:?} of {} already is at {}",
                    path.display(),
                    cfg.location()
                );
            }
            let cli = Cli::new()?;
            let retained =
                ConfiguredRepository::new(f.resolve_credentials(cfg.clone())?, encryption.clone());
            let storage_class = storage_class
                .map(|s| serde_json::from_value(json!(s.to_ascii_uppercase().replace('-', "_"))))
                .transpose()?;
            let object_lock = object_lock
                .map(|s| serde_json::from_value(json!(s.to_ascii_uppercase())))
                .transpose()?
                .map(|mode| sparkles_backup::ObjectLock {
                    mode,
                    retention_days: retention_days.unwrap_or_default(),
                    legal_hold,
                });
            let options = sparkles_backup::RepositoryOptions {
                content_defined_chunking: fastcdc,
                s3_policy: (object_lock.is_some() || storage_class.is_some()).then_some(
                    sparkles_backup::S3WritePolicy {
                        storage_class,
                        object_lock,
                    },
                ),
            };
            let repo = cli.open_options(&retained, !no_init && !readonly, &[], &options)?;
            let test = cli.block_on(repo.test())?;
            if !test.ok {
                print_test(&test);
                bail!(
                    "the connection test of {} failed; {} is unchanged",
                    describe_repo(&cfg),
                    path.display()
                );
            }
            let mut table = RepoToml::from_config(&cfg);
            table.encryption = encryption;
            f.repositories.insert(name.clone(), table);
            options.register(&path, &name)?;
            if let Err(e) = save_config(&path, &f) {
                let _ = sparkles_backup::RepositoryOptions::default().register(&path, &name);
                return Err(e);
            }
            if out.is_json() {
                print_json(&json!({
                    "repository": cfg,
                    "id": repo.id(),
                    "config": path,
                    "test": test,
                }))?;
            } else {
                println!(
                    "added repository {name} ({} {}) to {} · id {} · conditional writes {}{}{}",
                    cfg.kind.as_str(),
                    cfg.location(),
                    path.display(),
                    repo.id(),
                    yes_no(test.conditional_writes),
                    match &cfg.credentials {
                        Credentials::Named { name } if defined => {
                            format!(" · credentials {name} (defined)")
                        }
                        Credentials::Named { name } => format!(" · credentials {name}"),
                        _ => String::new(),
                    },
                    if readonly { " · read-only" } else { "" }
                );
            }
            Ok(())
        }
        RepoCmd::List {
            config,
            out,
            remote,
        } => {
            if remote.enabled() {
                return remote.get("/api/v1/server/backups/repositories", &[]);
            }
            let path = config_path(&config)?;
            let f = load_or_empty(&path)?;
            let repos = f.configured_repositories()?;
            if out.is_json() {
                return print_json(&json!({ "config": path, "repositories": repos }));
            }
            if repos.is_empty() {
                println!("no repositories in {}", path.display());
                return Ok(());
            }
            let mut rows = vec![vec![
                "name".to_string(),
                "type".into(),
                "location".into(),
                "readonly".into(),
            ]];
            for r in &repos {
                rows.push(vec![
                    r.name.clone(),
                    r.kind.as_str().into(),
                    r.location(),
                    yes_no(r.readonly).into(),
                ]);
            }
            print!("{}", table(&rows));
            Ok(())
        }
        RepoCmd::Key {
            command,
            config,
            out,
        } => run_repo_key(command, &config, &out),
        RepoCmd::Show {
            name,
            config,
            out,
            remote,
        } => {
            if remote.enabled() {
                remote.repository(&name, "", None)
            } else {
                repo_show(&name, &config, &out)
            }
        }
        RepoCmd::Test {
            repo,
            config,
            out,
            remote,
        } => {
            if remote.enabled() {
                return remote.repository(&repo, "/test", Some(json!({})));
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::new()?;
            let r = cli.open(&cfg, false)?;
            let test = cli.block_on(r.test())?;
            if out.is_json() {
                print_json(&test)?;
            } else {
                print_test(&test);
            }
            if !test.ok {
                exit_with(1);
            }
            Ok(())
        }
        RepoCmd::Verify {
            remote,
            repo,
            level,
            config,
            out,
        } => {
            if remote.enabled() {
                return remote.repository(&repo, "/verify", Some(json!({"level":level})));
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::with_bar(remote.quiet)?;
            let r = cli.open(&cfg, false)?;
            let o = VerifyOptions {
                level: verify_level(&level),
                ctl: cli.ctl(),
                ..Default::default()
            };
            let report = cli.block_on(r.verify(&[], &o))?;
            cli.bar.finish();
            if out.is_json() {
                print_json(&report)?;
            } else {
                print_verify(&report);
            }
            match report.status {
                VerifyStatus::Ok => Ok(()),
                VerifyStatus::Warning => exit_with(WARNINGS),
                VerifyStatus::Error => exit_with(1),
            }
        }
        RepoCmd::Remove { name, config } => {
            let path = config_path(&config)?;
            check_config_writable(&path)?;
            let mut f = load_existing(&path)?;
            if !f.repositories.contains_key(&name) {
                bail!("no repository {name:?} in {}", path.display());
            }
            let users: Vec<&str> = f
                .policies
                .iter()
                .filter(|(_, p)| p.repository == name)
                .map(|(n, _)| n.as_str())
                .collect();
            if !users.is_empty() {
                bail!(
                    "policies {} back up to {name:?}: remove them from {} first",
                    users.join(", "),
                    path.display()
                );
            }
            f.repositories.remove(&name);
            save_config(&path, &f)?;
            sparkles_backup::RepositoryOptions::default().register(&path, &name)?;
            println!(
                "removed repository {name} from {} (its contents are untouched)",
                path.display()
            );
            Ok(())
        }
        RepoCmd::Copy {
            source,
            destination,
            names,
            dataset,
            since,
            allow_plaintext_destination,
            remote,
            config,
            out,
        } => {
            if remote.enabled() {
                return remote.repository(&source,"/copy",Some(json!({"destination":destination,"names":names,"dataset":dataset,"since":since,"allowPlaintextDestination":allow_plaintext_destination})));
            }
            let cli = Cli::with_bar(remote.quiet)?;
            let src = cli.open(&resolve(&source, &config)?, false)?;
            let dst = cli.open(&resolve(&destination, &config)?, false)?;
            let report = cli.block_on(src.copy_to(
                &dst,
                &sparkles_backup::CopyOptions {
                    names,
                    dataset,
                    since,
                    allow_plaintext_destination,
                    ctl: cli.ctl(),
                },
            ))?;
            cli.bar.finish();
            if out.is_json() {
                print_json(&report)
            } else {
                println!(
                    "copied {} backups, {} already present",
                    report.copied.len(),
                    report.already_present.len()
                );
                Ok(())
            }
        }
        RepoCmd::Gc {
            remote,
            repo,
            dry_run,
            grace,
            config,
            out,
        } => {
            let grace_d = policy::parse_duration(&grace).context("--grace")?;
            if remote.enabled() {
                return remote.repository(
                    &repo,
                    "/gc",
                    Some(json!({"dryRun":dry_run,"graceHours":grace_d.as_secs_f64()/3600.0})),
                );
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::with_bar(remote.quiet)?;
            let r = cli.open(&cfg, false)?;
            let o = GcOptions {
                dry_run,
                grace: grace_d,
                ctl: cli.ctl(),
            };
            let g = cli.block_on(r.gc(&o))?;
            cli.bar.finish();
            if out.is_json() {
                return print_json(&g);
            }
            let verb = if g.dry_run { "would delete" } else { "deleted" };
            println!(
                "gc of {}: {} · {} referenced · {} listed · {verb} {} ({}) · {} younger than {grace} kept · stored {} · {:.2} s",
                describe_repo(&cfg),
                plural(g.manifests, "backup", "backups"),
                plural(g.referenced_blobs, "blob", "blobs"),
                g.listed_blobs,
                plural(
                    if g.dry_run { g.candidates } else { g.deleted },
                    "blob",
                    "blobs"
                ),
                bytes(g.deleted_bytes),
                g.kept_young,
                bytes(g.stored_bytes_after),
                g.millis as f64 / 1000.0
            );
            Ok(())
        }
        RepoCmd::Locks {
            repo,
            break_lock,
            config,
            out,
        } => {
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::new()?;
            let r = cli.open(&cfg, false)?;
            if let Some(id) = break_lock {
                if !cli.block_on(r.break_lock(&id))? {
                    bail!("no lock {id:?} in {}", describe_repo(&cfg));
                }
                if out.is_json() {
                    return print_json(&json!({ "broken": id }));
                }
                println!("broke lock {id} of {}", describe_repo(&cfg));
                return Ok(());
            }
            let locks = cli.block_on(r.locks())?;
            if out.is_json() {
                return print_json(&sparkles_backup::LockList { locks });
            }
            if locks.is_empty() {
                println!("no locks");
                return Ok(());
            }
            let mut rows = vec![vec![
                "id".to_string(),
                "kind".into(),
                "operation".into(),
                "holder".into(),
                "created".into(),
                "refreshed".into(),
                "stale".into(),
            ]];
            for l in &locks {
                rows.push(vec![
                    l.id.clone(),
                    json_str(&l.kind),
                    json_str(&l.operation),
                    format!("{} pid {}", l.holder.host, l.holder.pid),
                    l.created.clone(),
                    l.last_modified.clone(),
                    yes_no(l.stale).into(),
                ]);
            }
            print!("{}", table(&rows));
            Ok(())
        }
    }
}

/// The serde name of a unit enum value (`shared`, `create`).
fn json_str<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(J::String(s)) => s,
        _ => String::new(),
    }
}

/// The credentials of a repository `repo add` writes to config file `f` (at `file`):
/// `source` itself (default: the provider chain), or with `name` the credential source
/// `[credentials.<name>]`, which `source` defines if it does not exist yet (`f` gets it)
/// and must match if it does. Whether it was defined.
fn credential_source(
    f: &mut ConfigFile,
    file: &Path,
    source: Option<Credentials>,
    name: Option<String>,
) -> Result<(Credentials, bool)> {
    let Some(name) = name else {
        return Ok((source.unwrap_or_default(), false));
    };
    if !sparkles_backup::layout::valid_repo_name(&name) {
        bail!("invalid credential source name {name:?}: use a-z, 0-9, '_' and '-' (max 64)");
    }
    let existing = f.credentials.get(&name).cloned().map(Credentials::from);
    let defined = match (source, existing) {
        (Some(s), Some(e)) if s != e => bail!(
            "{} defines [credentials.{name}] otherwise; leave out --credentials to use it",
            file.display()
        ),
        (Some(s), None) => {
            f.credentials.insert(name.clone(), (&s).into());
            true
        }
        (None, None) => bail!(
            "{} has no [credentials.{name}]: define it with --credentials",
            file.display()
        ),
        _ => false,
    };
    Ok((Credentials::Named { name }, defined))
}

/// `--credentials`: default, env, env:KEY,SECRET[,TOKEN] or file:PATH.
fn parse_credentials(s: &str) -> Result<Credentials> {
    let aws = |k: &str| k.to_string();
    Ok(match s {
        "default" => Credentials::Default,
        "env" => Credentials::Env {
            access_key_id_var: aws("AWS_ACCESS_KEY_ID"),
            secret_access_key_var: aws("AWS_SECRET_ACCESS_KEY"),
            session_token_var: Some(aws("AWS_SESSION_TOKEN")),
        },
        _ => {
            if let Some(vars) = s.strip_prefix("env:") {
                let v: Vec<&str> = vars.split(',').map(str::trim).collect();
                match v.as_slice() {
                    [k, s] | [k, s, ""] => Credentials::Env {
                        access_key_id_var: k.to_string(),
                        secret_access_key_var: s.to_string(),
                        session_token_var: None,
                    },
                    [k, s, t] => Credentials::Env {
                        access_key_id_var: k.to_string(),
                        secret_access_key_var: s.to_string(),
                        session_token_var: Some(t.to_string()),
                    },
                    _ => bail!("--credentials env:KEY_VAR,SECRET_VAR[,TOKEN_VAR]"),
                }
            } else if let Some(p) = s.strip_prefix("file:").filter(|p| !p.is_empty()) {
                let p = std::path::absolute(p)?;
                Credentials::File {
                    path: p.to_string_lossy().into_owned(),
                }
            } else {
                bail!(
                    "--credentials takes default, env, env:KEY_VAR,SECRET_VAR[,TOKEN_VAR] or file:PATH"
                )
            }
        }
    })
}

fn print_test(t: &sparkles_backup::TestReport) {
    let mut rows = Vec::new();
    for s in &t.steps {
        rows.push(vec![
            json_str(&s.step),
            if s.ok { "ok".into() } else { "failed".into() },
            format!("{} ms", s.millis),
            s.error.clone().unwrap_or_default(),
        ]);
    }
    print!("{}", table(&rows));
    println!(
        "{} · conditional writes {}",
        if t.ok { "ok" } else { "failed" },
        yes_no(t.conditional_writes)
    );
}

fn print_verify(r: &VerifyReport) {
    for b in &r.backups {
        let mut problems = Vec::new();
        if !b.missing.is_empty() {
            problems.push(plural(
                b.missing.len() as u64,
                "missing blob",
                "missing blobs",
            ));
        }
        if !b.corrupt.is_empty() {
            problems.push(plural(
                b.corrupt.len() as u64,
                "corrupt blob",
                "corrupt blobs",
            ));
        }
        if let Some(e) = b
            .check
            .as_ref()
            .and_then(|c| c.get("error").and_then(J::as_str))
        {
            problems.push(e.to_string());
        } else if b.status == VerifyStatus::Error
            && let Some(c) = &b.check
        {
            problems.push(format!("check: {}", c.get("status").unwrap_or(c)));
        }
        if problems.is_empty() {
            println!("{}  {}", b.name, status_str(b.status));
        } else {
            println!(
                "{}  {}: {}",
                b.name,
                status_str(b.status),
                problems.join(", ")
            );
        }
        for id in b.missing.iter().chain(&b.corrupt).take(5) {
            println!("    {id}");
        }
    }
    if let Some(o) = r.orphans
        && o.blobs > 0
    {
        println!(
            "orphans: {} ({}), removed by `sparkles repo gc`",
            plural(o.blobs, "blob", "blobs"),
            bytes(o.bytes)
        );
    }
    println!(
        "{} · level {} · {} · {} LIST, {} HEAD, {} GET · {:.2} s",
        status_str(r.status),
        json_str(&r.level),
        plural(r.backups.len() as u64, "backup", "backups"),
        r.requests.list,
        r.requests.head,
        r.requests.get,
        r.millis as f64 / 1000.0
    );
}

fn repo_show(name: &str, c: &ConfigArg, out: &OutputArg) -> Result<()> {
    let cfg = resolve(name, c)?;
    let policies: Vec<String> = if name.contains("://") {
        Vec::new()
    } else {
        load_or_empty(&config_path(c)?)?
            .policies
            .iter()
            .filter(|(_, p)| p.repository == name)
            .map(|(n, _)| n.clone())
            .collect()
    };
    let cli = Cli::new()?;
    let opened = cli.open(&cfg, false);
    let mut view = sparkles_backup::types::Repository {
        config: cfg.config.clone(),
        source: sparkles_backup::ConfigSource::Config,
        id: None,
        status: sparkles_backup::RepoStatus {
            reachable: false,
            checked: sparkles_backup::now_rfc3339(),
            error: None,
            conditional_writes: None,
            single_writer: !cfg.conditional_writes,
        },
        stats: None,
        last_gc: None,
        policies,
        test: None,
    };
    match &opened {
        Ok(r) => {
            view.id = Some(r.id());
            match cli.block_on(r.stats()) {
                Ok(s) => {
                    view.status.reachable = true;
                    view.stats = Some(s);
                    view.last_gc = cli.block_on(r.last_gc()).ok().flatten();
                }
                Err(e) => view.status.error = Some(e.message().to_string()),
            }
            view.status.single_writer = r.single_writer();
        }
        Err(e) => view.status.error = Some(format!("{e:#}")),
    }
    if out.is_json() {
        print_json(&view)?;
    } else {
        let mut rows = vec![
            vec!["name".to_string(), cfg.name.clone()],
            vec!["type".into(), cfg.kind.as_str().into()],
            vec!["location".into(), cfg.location()],
        ];
        if let Some(r) = &cfg.region {
            rows.push(vec!["region".into(), r.clone()]);
        }
        if let Some(e) = &cfg.endpoint {
            rows.push(vec!["endpoint".into(), e.clone()]);
        }
        rows.push(vec!["readonly".into(), yes_no(cfg.readonly).into()]);
        if let Some(id) = view.id {
            rows.push(vec!["id".into(), id.to_string()]);
        }
        rows.push(vec![
            "reachable".into(),
            match &view.status.error {
                None => "yes".to_string(),
                Some(e) => format!("no: {e}"),
            },
        ]);
        if let Some(s) = &view.stats {
            rows.push(vec![
                "backups".into(),
                format!(
                    "{} · {}",
                    s.backups,
                    plural(s.datasets, "dataset", "datasets")
                ),
            ]);
            rows.push(vec![
                "stored".into(),
                format!(
                    "{} · logical {} · dedup {:.2}×",
                    bytes(s.stored_bytes),
                    bytes(s.logical_bytes),
                    s.dedup_ratio
                ),
            ]);
        }
        if let Some(g) = &view.last_gc {
            rows.push(vec![
                "last gc".into(),
                format!(
                    "{}{} · deleted {} ({})",
                    g.finished,
                    if g.report.dry_run { " (dry run)" } else { "" },
                    plural(g.report.deleted, "blob", "blobs"),
                    bytes(g.report.deleted_bytes)
                ),
            ]);
        }
        if !view.policies.is_empty() {
            rows.push(vec!["policies".into(), view.policies.join(", ")]);
        }
        print!("{}", table(&rows));
    }
    if !view.status.reachable {
        exit_with(1);
    }
    Ok(())
}

// -------------------------------------------------------------- sparkles backup ------

fn read_inventory(path: &Path) -> Result<ProtectedVersions> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .with_context(|| format!("opening inventory {}", path.display()))?
        .take(ProtectedVersions::MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > ProtectedVersions::MAX_BYTES {
        bail!("Object Lock inventory exceeds 16 MiB");
    }
    serde_json::from_slice(&bytes).context("invalid Object Lock inventory")
}

/// Run `sparkles backup <cmd>`; `opts` opens restored databases to check them.
pub fn run_backup(cmd: BackupCmd, opts: StoreOptions) -> Result<()> {
    match cmd {
        BackupCmd::ExportProtected {
            repo, name, config, ..
        } => {
            let cli = Cli::new()?;
            let r = cli.open(&resolve(&repo, &config)?, false)?;
            let inventory = cli.block_on(r.protected_versions(&name, &cli.ctl()))?;
            let json = serde_json::to_string(&inventory)?;
            if json.len() as u64 >= ProtectedVersions::MAX_BYTES {
                bail!("Object Lock inventory exceeds 16 MiB");
            }
            println!("{json}");
            Ok(())
        }
        BackupCmd::CheckProtected {
            repo,
            inventory,
            config,
            out,
        }
        | BackupCmd::RestoreProtected {
            repo,
            inventory,
            config,
            out,
            dry_run: true,
            ..
        } => {
            let pins = read_inventory(&inventory)?;
            let cli = Cli::new()?;
            let r = cli.open(&resolve(&repo, &config)?, false)?;
            let keys = cli.block_on(pins.check_visibility(&r, &cli.ctl()))?;
            if out.is_json() {
                print_json(&json!({"shadowedObjects": keys}))?;
            } else {
                println!("{} shadowed objects in {}", keys.len(), pins.name);
                for key in &keys {
                    println!("{key}");
                }
            }
            if !keys.is_empty() {
                exit_with(WARNINGS);
            }
            Ok(())
        }
        BackupCmd::RestoreProtected {
            repo,
            inventory,
            config,
            out,
            to,
            quiet,
            ..
        } => {
            let pins = read_inventory(&inventory)?;
            let args = RestoreArgs {
                name: pins.name.clone(),
                protected: Some(pins),
                identity: Identity::Auto,
                check: CheckLevel::Full,
                opts,
            };
            restore_to(
                &resolve(&repo, &config)?,
                args,
                &to.context("--to is required")?,
                false,
                &out,
                quiet,
            )
        }
        BackupCmd::Create {
            loc,
            data,
            whole_server,
            include_history,
            remote,
            repo,
            name,
            note,
            dataset,
            config,
            out,
            license,
        } => {
            if (remote.enabled() || data.is_some())
                && crate::cli::commands::branch::branch().is_some_and(|b| b != "main")
            {
                bail!("catalog and remote backups require the main branch");
            }
            if remote.enabled() {
                return remote.create(&repo, dataset, whole_server, name, note, include_history);
            }
            if let Some(data) = data {
                return create_catalog(
                    &data,
                    &repo,
                    name,
                    note,
                    dataset,
                    whole_server,
                    include_history,
                    &config,
                    &out,
                    &license,
                    remote.quiet,
                );
            }
            if dataset.len() > 1 {
                bail!("use --data for multiple datasets");
            }
            create(
                &loc.context("--loc is required")?,
                &repo,
                name,
                note,
                dataset.into_iter().next(),
                &config,
                &out,
                &license,
                include_history,
                remote.quiet,
            )
        }
        BackupCmd::RestoreServer {
            name,
            data,
            repo,
            config,
            out,
            quiet,
        } => {
            let cli = Cli::with_bar(quiet)?;
            let r = cli.open_forbidden(
                &resolve(&repo, &config)?,
                false,
                std::slice::from_ref(&data),
            )?;
            let report = cli.block_on(r.restore_run_report(
                &name,
                &data,
                &RestoreOptions {
                    identity: Identity::Keep,
                    store_opts: opts,
                    ctl: cli.ctl(),
                    ..Default::default()
                },
            ))?;
            cli.bar.finish();
            if out.is_json() {
                let mut result = serde_json::to_value(&report.backup)?;
                result["quarantined"] = json!(report.quarantined);
                if let Some(p) = &report.provenance {
                    result["checklist"] = json!(p.checklist(None));
                }
                print_json(&result)
            } else {
                println!("restored {name} to {}", data.display());
                print_checklist(&report);
                Ok(())
            }
        }
        BackupCmd::List {
            remote,
            repo,
            dataset,
            dataset_id,
            policy,
            config,
            out,
        } => {
            if remote.enabled() {
                return remote.list(
                    &repo,
                    dataset.as_deref(),
                    dataset_id.as_deref(),
                    policy.as_deref(),
                );
            }
            let dataset_id = dataset_id
                .map(|s| Uuid::parse_str(&s).with_context(|| format!("--dataset-id {s:?}")))
                .transpose()?;
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::new()?;
            let r = cli.open(&cfg, false)?;
            let filter = ListFilter {
                dataset,
                dataset_id,
                policy,
                ..Default::default()
            };
            let list = cli.block_on(r.list(&filter))?;
            if out.is_json() {
                return print_json(&sparkles_backup::BackupPage {
                    backups: list,
                    next: None,
                });
            }
            print_backups(&list);
            let s = cli.block_on(r.stats())?;
            println!(
                "repository {}  {} · {} · stored {} · dedup {:.2}×",
                short_id(&r.id()),
                plural(s.backups, "backup", "backups"),
                plural(s.datasets, "dataset", "datasets"),
                bytes(s.stored_bytes),
                s.dedup_ratio
            );
            Ok(())
        }
        BackupCmd::Show {
            remote,
            dataset,
            repo,
            name,
            config,
            out,
        } => {
            if remote.enabled() {
                return remote.backup(&repo, &name, dataset.as_deref(), "show", None);
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::new()?;
            let r = cli.open(&cfg, false)?;
            let m = cli.block_on(r.manifest(&name))?;
            let provenance = cli.block_on(r.config_provenance(&m, &cli.ctl()))?;
            if out.is_json() {
                let mut view = serde_json::to_value(m.view(&cfg.name))?;
                if let Some(p) = provenance {
                    view["configProvenance"] = json!(p);
                    view["checklist"] = json!(p.checklist(None));
                }
                return print_json(&view);
            }
            let mut rows = vec![
                vec!["name".to_string(), m.name.clone()],
                vec![
                    "dataset".into(),
                    format!("{} ({})", m.dataset.name, m.dataset.id),
                ],
                vec![
                    "commit".into(),
                    format!(
                        "{} at {} · {} quads",
                        m.commit.seq, m.commit.timestamp, m.commit.quads
                    ),
                ],
                vec!["generation".into(), m.generation.clone()],
                vec!["created".into(), m.created.clone()],
                vec![
                    "completed".into(),
                    format!("{} ({:.2} s)", m.completed, m.millis as f64 / 1000.0),
                ],
                vec![
                    "size".into(),
                    format!(
                        "{} logical · {} added · {} ({} new, {} reused)",
                        bytes(m.stats.logical_bytes),
                        bytes(m.stats.added_bytes),
                        plural(m.stats.blobs, "blob", "blobs"),
                        m.stats.new_blobs,
                        m.stats.reused_blobs
                    ),
                ],
            ];
            if m.is_run() {
                rows.splice(1..4, [vec!["kind".into(), m.dataset.kind.clone()]]);
                for member in &m.members {
                    rows.push(vec![
                        member.dataset.name.clone(),
                        format!(
                            "{} · commit {} · {}",
                            member.dataset.id, member.commit.seq, member.generation
                        ),
                    ]);
                }
            }
            if let Some(p) = provenance {
                for line in p.checklist(None) {
                    rows.push(vec!["checklist".into(), line]);
                }
            }
            if let Some(p) = &m.parent {
                rows.push(vec!["parent".into(), p.clone()]);
            }
            if let Some(p) = &m.policy {
                rows.push(vec![
                    "policy".into(),
                    format!("{p} (run {})", m.run.as_deref().unwrap_or("-")),
                ]);
            }
            if let Some(n) = &m.note {
                rows.push(vec!["note".into(), n.clone()]);
            }
            rows.push(vec!["server".into(), m.server.version.clone()]);
            print!("{}", table(&rows));
            println!();
            let mut files = vec![vec![
                "path".to_string(),
                "kind".into(),
                "size".into(),
                "blobs".into(),
            ]];
            for f in &m.files {
                files.push(vec![
                    f.path.clone(),
                    json_str(&f.kind),
                    bytes(f.size),
                    f.blobs.len().to_string(),
                ]);
            }
            print!("{}", table(&files));
            Ok(())
        }
        BackupCmd::Delete {
            repo,
            name,
            config,
            remote,
            dataset,
        } => {
            if remote.enabled() {
                return remote.backup(&repo, &name, dataset.as_deref(), "delete", None);
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::new()?;
            let r = cli.open(&cfg, false)?;
            if !cli.block_on(r.delete(&name))? {
                bail!("no backup {name:?} in {}", describe_repo(&cfg));
            }
            println!(
                "deleted backup {name} (its blobs stay until `sparkles repo gc` finds them unreferenced)"
            );
            Ok(())
        }
        BackupCmd::Restore {
            remote,
            dataset,
            repo,
            name,
            to,
            replace,
            data,
            as_name,
            identity,
            check,
            config,
            out,
        } => {
            if remote.enabled() {
                let body = json!({
                    "target": as_name, "replace": replace, "identity": identity, "check": check
                });
                return remote.backup(&repo, &name, dataset.as_deref(), "restore", Some(body));
            }
            let identity = match identity.as_str() {
                "new" => Identity::New,
                "keep" => Identity::Keep,
                _ => Identity::Auto,
            };
            let check = match check.as_str() {
                "full" => CheckLevel::Full,
                "none" => CheckLevel::None,
                _ => CheckLevel::Quick,
            };
            let cfg = resolve(&repo, &config)?;
            let a = RestoreArgs {
                protected: None,
                name,
                identity,
                check,
                opts,
            };
            match (to, data) {
                (Some(to), _) => restore_to(&cfg, a, &to, replace, &out, remote.quiet),
                (None, Some(data)) => restore_data(&cfg, a, &data, as_name, &out, remote.quiet),
                (None, None) => bail!("--to or --data is required"),
            }
        }
        BackupCmd::Verify {
            remote,
            dataset,
            repo,
            name,
            level,
            config,
            out,
        } => {
            if remote.enabled() {
                return remote.backup(
                    &repo,
                    &name,
                    dataset.as_deref(),
                    "verify",
                    Some(json!({"level":level})),
                );
            }
            let cfg = resolve(&repo, &config)?;
            let cli = Cli::with_bar(remote.quiet)?;
            let r = cli.open(&cfg, false)?;
            let o = VerifyOptions {
                level: verify_level(&level),
                store_opts: opts,
                ctl: cli.ctl(),
                ..Default::default()
            };
            let report = cli.block_on(r.verify(std::slice::from_ref(&name), &o))?;
            cli.bar.finish();
            if out.is_json() {
                print_json(&report)?;
            } else {
                print_verify(&report);
            }
            if report.status == VerifyStatus::Error {
                exit_with(1);
            }
            Ok(())
        }
        BackupCmd::Policy { cmd, config, out } => run_policy(cmd, &config, &out),
        BackupCmd::Repo { cmd } => run_repo(cmd),
    }
}

fn print_backups(list: &[BackupSummary]) {
    if list.is_empty() {
        println!("no backups");
        return;
    }
    let mut rows = vec![vec![
        "name".to_string(),
        "dataset".into(),
        "commit".into(),
        "completed".into(),
        "logical".into(),
        "added".into(),
        "policy".into(),
    ]];
    for b in list {
        rows.push(vec![
            b.name.clone(),
            b.dataset.name.clone(),
            b.commit.seq.to_string(),
            b.completed.clone(),
            bytes(b.logical_bytes),
            bytes(b.added_bytes),
            b.policy.clone().unwrap_or_else(|| "-".into()),
        ]);
    }
    print!("{}", table(&rows));
}

/// `reasoning.json` of a closed database, as the server adds it to a backup: only when
/// its inferences are not from a later commit than `seq`.
fn reasoning_file(root: &Path, seq: u64) -> Result<Option<(String, Vec<u8>)>> {
    use sparkles::reasoning::{RECORD_FILE, decode_record};
    use std::io::Read;

    sparkles_backup::restore::check_directory(root)?;
    let Some(mut file) = sparkles::store::open_nofollow_read(&root.join(RECORD_FILE), RECORD_FILE)?
    else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let Some(mut info) = decode_record(root, &bytes) else {
        return Ok(None);
    };
    if info.commit.is_some_and(|c| c > seq) {
        return Ok(None);
    }
    // Keep the legacy backup floor without downgrading routed records.
    info.reasoning_format = info.reasoning_format.max(2);
    Ok(Some((
        RECORD_FILE.into(),
        serde_json::to_vec_pretty(&info)?,
    )))
}

#[allow(clippy::too_many_arguments)]
fn create(
    loc: &Path,
    repo: &str,
    name: Option<String>,
    note: Option<String>,
    dataset: Option<String>,
    config: &ConfigArg,
    out: &OutputArg,
    license: &crate::resources::export::LocalArgs,
    history: bool,
    quiet: QuietArg,
) -> Result<()> {
    let dataset = match dataset {
        Some(d) => d,
        None => std::path::absolute(loc)?
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| "db".into()),
    };
    if !state::valid_name(&dataset) {
        bail!("{dataset:?} is not a valid dataset name: pass --dataset NAME");
    }
    let name = name.unwrap_or_else(|| {
        sparkles_backup::layout::default_backup_name(&dataset, chrono::Utc::now())
    });
    if !sparkles_backup::layout::valid_backup_name(&name) {
        bail!(
            "invalid backup name {name:?}: up to 64 of A-Z, a-z, 0-9, '.', '_' and '-', starting with a letter or digit"
        );
    }
    let cfg = resolve(repo, config)?;
    let cli = Cli::with_bar(quiet)?;
    // opens the database (the "in use by another process" error while a server has it)
    let src = capture_closed(loc, license, history, &cli)?;
    let r = cli.open_forbidden(&cfg, true, &[loc.to_path_buf()])?;
    let branch_root = src
        .branch
        .as_ref()
        .map(|b| loc.join("branches").join(b.id.to_string()));
    let extra = reasoning_file(branch_root.as_deref().unwrap_or(loc), src.commit.seq)?
        .into_iter()
        .collect();
    let o = sparkles_backup::CreateOptions {
        name,
        note,
        policy: None,
        dataset_name: dataset,
        extra,
        min_free_disk_bytes: None,
        ctl: cli.ctl(),
    };
    let s = cli.block_on(r.create(src, &o))?;
    cli.bar.finish();
    // the manifest (cached by the create) has the file and blob counts
    let stats = cli
        .block_on(r.manifest(&s.name))
        .map(|m| m.stats)
        .unwrap_or_default();
    if out.is_json() {
        let mut v = serde_json::to_value(&s)?;
        v["stats"] = serde_json::to_value(&stats)?;
        return print_json(&v);
    }
    println!(
        "backup {} of {} ({}) at commit {} · {} · {} logical · {} added · {} · {:.2} s",
        s.name,
        s.dataset.name,
        short_id(&s.dataset.id),
        s.commit.seq,
        plural(stats.files, "file", "files"),
        bytes(s.logical_bytes),
        bytes(s.added_bytes),
        plural(stats.new_blobs, "new blob", "new blobs"),
        s.millis as f64 / 1000.0
    );
    Ok(())
}

struct RestoreArgs {
    protected: Option<ProtectedVersions>,
    name: String,
    identity: Identity,
    check: CheckLevel,
    opts: StoreOptions,
}

/// Print what a restore did.
fn print_checklist(report: &sparkles_backup::RestoreReport) {
    if let Some(p) = &report.provenance {
        for line in p.checklist(None) {
            println!("{line}");
        }
    }
    for path in &report.quarantined {
        println!("Review before enabling {path}");
    }
}

fn print_restore(
    r: &sparkles_backup::RestoreReport,
    target: &Path,
    dataset: Option<&str>,
    out: &OutputArg,
) -> Result<()> {
    if out.is_json() {
        let mut v = json!({
            "backup": r.backup,
            "target": target,
            "datasetId": r.dataset_id,
            "identity": r.identity,
            "quarantined": r.quarantined,
            "check": r.check,
            "millis": r.millis,
        });
        if let Some(d) = dataset {
            v["dataset"] = json!(d);
        }
        if let Some(f) = &r.forked_from {
            v["forkedFrom"] = json!(f);
        }
        if let Some(p) = &r.provenance {
            v["checklist"] = json!(p.checklist(None));
        }
        return print_json(&v);
    }
    let check = match &r.check {
        Some(c) => format!(
            "check {}",
            c.get("status").and_then(J::as_str).unwrap_or("done")
        ),
        None => "no check".into(),
    };
    println!(
        "restored {} of {} (commit {}, {} quads) into {}{} · dataset id {} ({}) · {check} · {:.2} s",
        r.backup.name,
        r.backup.dataset.name,
        r.backup.commit.seq,
        r.backup.commit.quads,
        target.display(),
        dataset.map(|d| format!(" as /{d}")).unwrap_or_default(),
        r.dataset_id,
        r.identity,
        r.millis as f64 / 1000.0
    );
    print_checklist(r);
    Ok(())
}

/// An error of an offline backup or restore for the terminal. A busy database keeps its
/// code and message, and `RUST_LOG=info` shows the directory and the process of its lock.
fn busy(e: sparkles_backup::BackupError) -> anyhow::Error {
    match e.redacted() {
        Some(public) if e.code() == sparkles_backup::Code::DatasetBusy => {
            tracing::info!(target: "sparkles::backup", "{e}");
            public.into()
        }
        _ => e.into(),
    }
}

/// [`busy`] for the data directory of a server, whose lock the catalog takes.
fn busy_catalog(e: sparkles::Error) -> anyhow::Error {
    match e {
        e @ sparkles::Error::Locked { .. } => busy(e.into()),
        e => e.into(),
    }
}

/// The "in use by another process" error if a process holds `dir`'s database lock.
fn refuse_if_open(dir: &Path) -> Result<()> {
    let path = dir.join("sparkles.lock");
    let Ok(f) = std::fs::File::open(&path) else {
        return Ok(());
    };
    match f.try_lock() {
        // the probe unlocks explicitly, so a child forked meanwhile cannot keep the lock
        Ok(()) => drop(sparkles::store::ProcessLock::from_locked_file(f)),
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err(busy(
                sparkles::store::ProcessLock::contention_error(dir, f).into(),
            ));
        }
        Err(std::fs::TryLockError::Error(_)) => (),
    }
    Ok(())
}

/// `--to DIR [--replace]`: restore next to DIR, then rename (or swap) it into place.
/// `auto` identity keeps the id here (no registry to compare with).
fn restore_to(
    cfg: &Registered,
    a: RestoreArgs,
    to: &Path,
    replace: bool,
    out: &OutputArg,
    quiet: QuietArg,
) -> Result<()> {
    let to = std::path::absolute(to)?;
    sparkles_backup::restore::check_directory(&to)?;
    let empty = |d: &Path| std::fs::read_dir(d).is_ok_and(|mut e| e.next().is_none());
    if to.exists() {
        if !to.is_dir() {
            bail!("{} exists and is not a directory", to.display());
        }
        if !empty(&to) {
            if a.protected.is_some() {
                bail!(
                    "protected restore requires an absent or empty directory: {}",
                    to.display()
                );
            }
            if !replace {
                bail!(
                    "{} is not empty: pass --replace to replace the database in it",
                    to.display()
                );
            }
            if !to.join("CURRENT").is_file() {
                bail!(
                    "{} is not a database directory; refusing to replace it",
                    to.display()
                );
            }
            refuse_if_open(&to)?;
        }
    }
    let parent = to
        .parent()
        .ok_or_else(|| anyhow!("{} has no parent directory", to.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let file_name = to
        .file_name()
        .ok_or_else(|| anyhow!("{} has no name", to.display()))?
        .to_string_lossy();
    let tmp = parent.join(format!(".{file_name}.restore-{}", Uuid::new_v4()));
    let cli = Cli::with_bar(quiet)?;
    let r = cli.open_forbidden(cfg, false, std::slice::from_ref(&to))?;
    let o = RestoreOptions {
        identity: a.identity,
        check: a.check,
        id_in_use: Arc::new(|_| false),
        in_place_head: None,
        store_opts: a.opts,
        ctl: cli.ctl(),
    };
    let report = match &a.protected {
        Some(pins) => cli.block_on(r.restore_protected(pins, &tmp, &o))?,
        None => cli.block_on(r.restore(&a.name, &tmp, &o))?,
    };
    let published = (|| -> Result<()> {
        o.ctl.check()?;
        sparkles_backup::restore::check_directory(&to)?;
        if a.protected.is_some() {
            // A target populated during download must never be swapped out.
            std::fs::rename(&tmp, &to)?;
            sparkles::fsutil::sync_dir(parent)?;
            return Ok(());
        }
        if !replace && to.try_exists()? && !empty(&to) {
            bail!("{} was populated during restore", to.display());
        }
        if to.exists() && empty(&to) {
            std::fs::remove_dir(&to)?;
        }
        sparkles_backup::restore::swap_dir(&to, &tmp, false).map_err(busy)?;
        Ok(())
    })();
    if let Err(e) = published {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    cli.bar.finish();
    print_restore(&report, &to, None, out)
}

/// Restore into the catalog of a stopped server, using its registry and identity rules.
fn restore_data(
    cfg: &Registered,
    a: RestoreArgs,
    data: &Path,
    as_name: Option<String>,
    out: &OutputArg,
    quiet: QuietArg,
) -> Result<()> {
    let catalog = sparkles::Catalog::open(data, a.opts.into()).map_err(busy_catalog)?;
    let cli = Cli::with_bar(quiet)?;
    let req = sparkles_backup::RestoreRequest {
        target: as_name,
        identity: a.identity,
        check: a.check,
        ..Default::default()
    };
    // The catalog blocks on the restore, so the repository is opened and used on a worker.
    let (dataset, report) = cli.on_worker(|worker, ctl| {
        let repo = worker.open_forbidden(cfg, false, &[data.to_path_buf()])?;
        Ok(catalog.restore_report(&repo, &a.name, &req, ctl)?)
    })?;
    cli.bar.finish();
    let root = dataset.store().root().expect("persistent restore");
    print_restore(&report, root, dataset.name(), out)
}

// ------------------------------------------------------- sparkles backup policy ------

fn run_policy(cmd: PolicyCmd, c: &ConfigArg, out: &OutputArg) -> Result<()> {
    let now = chrono::Utc::now();
    let rfc =
        |t: chrono::DateTime<chrono::Utc>| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    match cmd {
        PolicyCmd::Preview {
            schedule,
            tz,
            count,
        } => {
            let s = policy::parse_schedule(&schedule)?;
            let zone = policy::parse_timezone(&tz)?;
            let next: Vec<String> = policy::next_runs(&s, zone, now, count.clamp(1, 100))
                .into_iter()
                .map(rfc)
                .collect();
            let p = sparkles_backup::PreviewResponse {
                next,
                description: policy::describe(&s, zone),
                sample: None,
            };
            if out.is_json() {
                return print_json(&p);
            }
            println!("{}", p.description);
            for n in &p.next {
                println!("  {n}");
            }
            Ok(())
        }
        PolicyCmd::Run {
            policy: name,
            data,
            license_policy,
            quiet,
        } => {
            use crate::resources::{Resources, export, license::Policy};
            if c.keys()?.is_some() {
                bail!(
                    "repository key overrides are unavailable for policy run; use offline repository commands"
                );
            }
            let path = config_path(c)?;
            let f = load_or_empty(&path)?;
            let p = f
                .policy_configs()
                .into_iter()
                .find(|p| p.name == name)
                .ok_or_else(|| anyhow!("no policy {name:?} in {}", path.display()))?;
            policy::check_policy(&p)?;
            check_catalog_source(&data)?;
            if !data.join("config.json").is_file() {
                bail!(
                    "{} is not a managed catalog (config.json is missing)",
                    data.display()
                );
            }
            let repositories = f.configured_repositories()?;
            #[cfg(not(feature = "backup-encryption"))]
            if repositories.iter().any(|r| r.encryption.is_some()) {
                bail!(
                    "encrypted policy configuration requires a build with backup-encryption enabled"
                );
            }
            for cfg in &repositories {
                cfg.validate(std::slice::from_ref(&data)).map_err(|error| {
                    if cfg.encryption.is_some() {
                        anyhow!(sparkles_backup::BackupError::new(
                            error.code(),
                            "encrypted policy repository configuration is invalid"
                        ))
                    } else {
                        anyhow!(error)
                    }
                })?;
            }
            let mut selected = repositories
                .iter()
                .find(|r| r.name == p.repository)
                .cloned()
                .ok_or_else(|| anyhow!("policy repository is not configured"))?;
            let mut forbidden = vec![data.clone()];
            forbidden.extend(
                repositories
                    .iter()
                    .filter_map(|r| r.path.as_ref().map(PathBuf::from)),
            );
            let cli = Cli::with_bar(quiet)?;
            let ctl = cli.ctl().control();
            // Keep the signal runtime responsive while the blocking facade opens
            // its catalog and drives repository operations on its own runtime.
            let (send, receive) = tokio::sync::oneshot::channel();
            // Tokio blocking workers still carry a runtime handle. The facade
            // requires a plain thread because it drives its own async runtime.
            let worker = std::thread::spawn(move || {
                let result = (|| -> Result<_> {
                    let catalog =
                        sparkles::Catalog::open_for_backup(&data, StoreOptions::default().into())
                            .map_err(busy_catalog)?;
                    // Preserve namespace collisions without projecting encrypted
                    // references into an ordinary plaintext registry entry.
                    let registered = catalog.repositories()?;
                    {
                        let entries = registered.registry.repos.read();
                        if repositories.iter().any(|r| entries.contains_key(&r.name)) {
                            bail!(
                                "a configured policy repository name is already registered in the catalog"
                            );
                        }
                    }
                    let mut dataset_roots = vec![data.clone()];
                    dataset_roots.extend(
                        catalog
                            .list()
                            .into_iter()
                            .filter_map(|dataset| dataset.path),
                    );
                    for configured in &repositories {
                        configured.validate(&dataset_roots).map_err(|error| {
                            if configured.encryption.is_some() {
                                anyhow!(sparkles_backup::BackupError::new(
                                    error.code(),
                                    "encrypted policy repository configuration is invalid"
                                ))
                            } else {
                                anyhow!(error)
                            }
                        })?;
                    }
                    forbidden.extend(dataset_roots);
                    ctl.check()?;
                    let worker_cli = Cli::with_cancel(ctl.cancel.flag())?;
                    let encrypted = selected.encryption.is_some();
                    let opened = (|| -> Result<_> {
                        selected.config = f.resolve_credentials(selected.config)?;
                        worker_cli.open_options(
                            &selected,
                            !selected.readonly,
                            &forbidden,
                            &sparkles_backup::RepositoryOptions::registered(&path, &selected.name)?,
                        )
                    })();
                    let repository = Arc::new(opened.map_err(|e| {
                        if !encrypted {
                            return e;
                        }
                        let code = e
                            .downcast_ref::<sparkles_backup::BackupError>()
                            .map(|e| e.code())
                            .unwrap_or(sparkles_backup::Code::RepositoryUnavailable);
                        anyhow!(sparkles_backup::BackupError::new(
                            code,
                            match code {
                                sparkles_backup::Code::Cancelled =>
                                    "encrypted policy opening was cancelled",
                                sparkles_backup::Code::WrongRepositoryKey =>
                                    "encrypted policy key did not unlock the repository",
                                sparkles_backup::Code::RepositoryKeyRequired =>
                                    "encrypted policy key input is unavailable",
                                _ => "encrypted policy repository could not be opened",
                            }
                        ))
                    })?);
                    ctl.check()?;
                    let resources = Resources::at_dir(&data);
                    let license_catalog = export::read_for_backup(&resources)?;
                    let announced = AtomicBool::new(false);
                    Ok(catalog.run_policy_in_checked(
                        &p,
                        repository,
                        &ctl,
                        |dataset, store, commit| {
                            let cut = export::DatasetCut {
                                name: dataset,
                                main: store,
                                selected: store,
                                commit,
                                versions: export::Versions::Historical,
                            };
                            if !cut.backup(&resources, license_catalog.as_deref())? {
                                return Ok(());
                            }
                            if license_policy == Policy::Enforce {
                                if !announced.swap(true, Ordering::Relaxed) {
                                    eprintln!(
                                        "error [{}]: {}",
                                        export::REFUSED_CODE,
                                        export::MESSAGE
                                    );
                                }
                                return Err(sparkles::backup::error(
                                    sparkles_backup::BackupError::new(
                                        sparkles_backup::Code::LicensePolicyRefused,
                                        format!("{}: {}", export::REFUSED_CODE, export::MESSAGE),
                                    ),
                                ));
                            }
                            export::cli(license_policy, !announced.swap(true, Ordering::Relaxed))
                        },
                    )?)
                })();
                let _ = send.send(result);
            });
            let result = cli.block_on(receive);
            worker
                .join()
                .map_err(|_| anyhow!("backup policy worker failed"))?;
            let report = result??;
            cli.bar.finish();
            if out.is_json() {
                print_json(&report)?;
            } else {
                println!(
                    "policy {} · run {} · {:?}",
                    report.policy, report.id, report.result
                );
                for ds in &report.datasets {
                    println!(
                        "  {} · {:?}{}",
                        ds.dataset,
                        ds.result,
                        ds.reason
                            .as_ref()
                            .map(|r| format!(" · {r}"))
                            .unwrap_or_default()
                    );
                }
            }
            if report.result != sparkles_backup::RunResult::Ok {
                bail!("policy run finished with {:?}", report.result);
            }
            if let Some(error) = report.retention.as_ref().and_then(|r| r.error.as_ref()) {
                bail!("policy retention failed: {error}");
            }
            Ok(())
        }
        PolicyCmd::List => {
            let path = config_path(c)?;
            let f = load_or_empty(&path)?;
            let list: Vec<J> = f
                .policy_configs()
                .iter()
                .map(|p| policy_json(p, now, 1))
                .collect();
            if out.is_json() {
                return print_json(&json!({ "config": path, "policies": list }));
            }
            if list.is_empty() {
                println!("no policies in {}", path.display());
                return Ok(());
            }
            let mut rows = vec![vec![
                "name".to_string(),
                "repository".into(),
                "datasets".into(),
                "schedule".into(),
                "next run".into(),
                "enabled".into(),
            ]];
            for (p, j) in f.policy_configs().iter().zip(&list) {
                rows.push(vec![
                    p.name.clone(),
                    p.repository.clone(),
                    p.datasets.join(","),
                    j["description"].as_str().unwrap_or("").to_string(),
                    j["next"][0].as_str().unwrap_or("-").to_string(),
                    yes_no(p.enabled).into(),
                ]);
            }
            print!("{}", table(&rows));
            Ok(())
        }
        PolicyCmd::Show { policy: name } => {
            let path = config_path(c)?;
            let f = load_existing(&path)?;
            let p = f
                .policies
                .get(&name)
                .map(|p| p.to_config(&name))
                .ok_or_else(|| anyhow!("no policy {name:?} in {}", path.display()))?;
            let j = policy_json(&p, now, 5);
            if out.is_json() {
                return print_json(&j);
            }
            let r = &p.retention;
            let mut rows = vec![
                vec!["name".to_string(), p.name.clone()],
                vec!["repository".into(), p.repository.clone()],
                vec!["datasets".into(), p.datasets.join(", ")],
                vec![
                    "schedule".into(),
                    format!(
                        "{} ({})",
                        p.schedule,
                        j["description"].as_str().unwrap_or("")
                    ),
                ],
                vec!["names".into(), p.name_template.clone()],
                vec![
                    "retention".into(),
                    format!(
                        "keep the newest {}{}{}",
                        r.min_count,
                        r.max_count
                            .map(|m| format!(", at most {m}"))
                            .unwrap_or_default(),
                        r.expire_after
                            .as_deref()
                            .map(|e| format!(", delete others older than {e}"))
                            .unwrap_or_default()
                    ),
                ],
                vec!["skip unchanged".into(), yes_no(p.skip_unchanged).into()],
                vec![
                    "gc after retention".into(),
                    yes_no(p.gc_after_retention).into(),
                ],
                vec!["catch up".into(), json_str(&p.catch_up)],
                vec!["enabled".into(), yes_no(p.enabled).into()],
            ];
            if let Some(e) = j["error"].as_str() {
                rows.push(vec!["error".into(), e.to_string()]);
            }
            print!("{}", table(&rows));
            if let Some(next) = j["next"].as_array().filter(|n| !n.is_empty()) {
                println!("next runs:");
                for n in next {
                    println!("  {}", n.as_str().unwrap_or(""));
                }
            }
            Ok(())
        }
        PolicyCmd::History { policy: name } => {
            let path = config_path(c)?;
            let f = load_existing(&path)?;
            let p = f
                .policies
                .get(&name)
                .map(|p| p.to_config(&name))
                .ok_or_else(|| anyhow!("no policy {name:?} in {}", path.display()))?;
            let repo = resolve(&p.repository, c)?;
            let cli = Cli::new()?;
            let r = cli.open(&repo, false)?;
            let list = cli.block_on(r.list(&ListFilter {
                policy: Some(name.clone()),
                ..Default::default()
            }))?;
            let plan = policy::retention(&list, &name, &p.retention, now, &HashSet::new());
            // by run, newest first (the listing is newest first)
            let mut runs: Vec<(String, Vec<&BackupSummary>)> = Vec::new();
            let mut at: BTreeMap<String, usize> = BTreeMap::new();
            for b in &list {
                let run = b.run.clone().unwrap_or_else(|| "-".into());
                let i = *at.entry(run.clone()).or_insert_with(|| {
                    runs.push((run, Vec::new()));
                    runs.len() - 1
                });
                runs[i].1.push(b);
            }
            let verdict = |b: &BackupSummary| {
                plan.reasons
                    .get(&b.name)
                    .map(|r| r.describe())
                    .unwrap_or("")
                    .to_string()
            };
            if out.is_json() {
                let runs: Vec<J> = runs
                    .iter()
                    .map(|(run, bs)| {
                        json!({
                            "run": run,
                            "backups": bs.iter().map(|b| {
                                let mut v = serde_json::to_value(b).unwrap_or(J::Null);
                                v["retention"] = json!(verdict(b));
                                v
                            }).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                return print_json(&json!({
                    "policy": name,
                    "repository": p.repository,
                    "runs": runs,
                }));
            }
            if runs.is_empty() {
                println!("no backups of policy {name} in {}", describe_repo(&repo));
                return Ok(());
            }
            for (run, bs) in &runs {
                println!("run {run}");
                let rows: Vec<Vec<String>> = bs
                    .iter()
                    .map(|b| {
                        vec![
                            format!("  {}", b.name),
                            b.dataset.name.clone(),
                            b.commit.seq.to_string(),
                            b.completed.clone(),
                            bytes(b.added_bytes),
                            verdict(b),
                        ]
                    })
                    .collect();
                print!("{}", table(&rows));
            }
            Ok(())
        }
    }
}

/// A policy with its schedule's description and next `n` runs (or the error that
/// makes it invalid).
fn policy_json(
    p: &sparkles_backup::PolicyConfig,
    now: chrono::DateTime<chrono::Utc>,
    n: usize,
) -> J {
    let mut j = serde_json::to_value(p).unwrap_or(J::Null);
    match policy::check_policy(p) {
        Ok((s, tz)) => {
            j["description"] = json!(policy::describe(&s, tz));
            j["next"] = json!(
                policy::next_runs(&s, tz, now, n)
                    .into_iter()
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    .collect::<Vec<_>>()
            );
        }
        Err(e) => {
            j["error"] = json!(e.message());
            j["next"] = json!([]);
        }
    }
    j
}

fn capture_closed(
    loc: &Path,
    license: &crate::resources::export::LocalArgs,
    history: bool,
    cli: &Cli,
) -> Result<Source> {
    use crate::resources::export::{self, DatasetCut, Versions};
    sparkles_backup::restore::check_directory(loc)?;
    sparkles_backup::restore::check_directory(&loc.join("dataset.json"))?;
    let (resources, catalog_name) = license.catalog(loc)?;
    let catalog = export::read_for_backup(&resources)?;
    let check = |main: &sparkles::store::Store,
                 selected: &sparkles::store::Store,
                 commit: u64|
     -> sparkles_backup::Result<()> {
        let cut = DatasetCut {
            name: &catalog_name,
            main,
            selected,
            commit,
            versions: Versions::Historical,
        };
        let blocked = cut.backup(&resources, catalog.as_deref())?;
        if blocked && license.license_policy == crate::resources::license::Policy::Enforce {
            return Err(sparkles_backup::BackupError::new(
                sparkles_backup::Code::LicensePolicyRefused,
                format!("{}: {}", export::REFUSED_CODE, export::MESSAGE),
            ));
        }
        license.check(blocked)?;
        Ok(())
    };
    let branch = crate::cli::commands::branch::branch().unwrap_or("main");
    if history {
        if branch != "main" {
            bail!("retained history requires the main branch");
        }
        return Source::from_closed_dir_checked(
            loc,
            true,
            &sparkles::guard::WriteOptions {
                cancel: Some(cli.cancel.clone()),
                ..Default::default()
            },
            check,
        )
        .map_err(busy);
    }
    Source::from_closed_branch_checked(
        loc,
        branch,
        &sparkles::store::MemoryCaptureOptions {
            cancel: Some(cli.cancel.clone()),
            ..Default::default()
        },
        check,
    )
    .map_err(busy)
}

fn check_catalog_source(data: &Path) -> Result<()> {
    // The lock writes a PID. Reject linked roots and leaves before that write
    // and before inspecting any member metadata, even for a partial selection.
    for entry in ["catalog.lock", "config.json", "databases"] {
        sparkles_backup::restore::check_directory(&data.join(entry))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_catalog(
    data: &Path,
    repo: &str,
    name: Option<String>,
    note: Option<String>,
    datasets: Vec<String>,
    whole: bool,
    history: bool,
    config: &ConfigArg,
    out: &OutputArg,
    license: &crate::resources::export::LocalArgs,
    quiet: QuietArg,
) -> Result<()> {
    check_catalog_source(data)?;
    let _lock = sparkles::catalog::lock_data_dir(data).map_err(busy_catalog)?;
    if !data.join("config.json").is_file() {
        bail!("missing catalog config.json");
    }
    let cli = Cli::with_bar(quiet)?;
    let catalog = sparkles::Catalog::inspect(data)?;
    let all = datasets.is_empty() || datasets == ["*"];
    let mut sources = Vec::new();
    for ds in catalog {
        if !all && !datasets.contains(&ds.name) {
            continue;
        }
        let path = ds
            .path
            .context("in-memory datasets require a live --server backup")?;
        let src = capture_closed(&path, license, history, &cli)?;
        let extra = reasoning_file(&path, src.commit.seq)?.into_iter().collect();
        sources.push((
            src,
            sparkles_backup::CreateOptions {
                dataset_name: ds.name,
                extra,
                ..Default::default()
            },
        ));
    }
    let registry: J = serde_json::from_slice(&std::fs::read(data.join("config.json"))?)?;
    let count = registry["datasets"]
        .as_array()
        .context("invalid catalog")?
        .len();
    if sources.len() != if all { count } else { datasets.len() } {
        bail!("missing, duplicate or unavailable dataset in backup selection");
    }
    let cfg = resolve(repo, config)?;
    cfg.validate(&[data.to_owned()])?;
    let r = cli.open_forbidden(&cfg, true, &[data.to_owned()])?;
    let opts = sparkles_backup::CreateOptions {
        name: name.unwrap_or_else(|| {
            sparkles_backup::layout::default_backup_name(
                if whole { "server" } else { "run" },
                chrono::Utc::now(),
            )
        }),
        note,
        ctl: cli.ctl(),
        ..Default::default()
    };
    let report = cli.block_on(r.create_run(sources, whole.then_some(data), &opts))?;
    cli.bar.finish();
    if out.is_json() {
        print_json(&report)
    } else {
        println!("created run {}", report.name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::{Parser, error::ErrorKind};

    /// The runtime that listens for Ctrl-C has one thread. It must run while the library
    /// blocks, or a cancellation arrives only after the work.
    #[test]
    fn a_worker_leaves_the_signal_runtime_running() {
        let cli = Cli::with_cancel(Arc::new(AtomicBool::new(false))).unwrap();
        let (started, start) = tokio::sync::oneshot::channel::<()>();
        let cancel = cli.cancel.clone();
        // stands for the Ctrl-C listener
        cli.rt.spawn(async move {
            start.await.unwrap();
            cancel.store(true, Ordering::Relaxed);
        });
        let error = cli
            .on_worker(|_, ctl| {
                started.send(()).unwrap();
                let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while std::time::Instant::now() < end {
                    ctl.check()?;
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Ok(())
            })
            .unwrap_err();
        let error = error.downcast_ref::<sparkles::Error>();
        assert!(matches!(error, Some(sparkles::Error::Cancelled)));
    }

    #[test]
    fn closed_backup_preserves_the_reasoning_format_at_the_capture_commit() {
        let dir = tempfile::tempdir().unwrap();
        for format in [2, 3] {
            let mut record = json!({
                "reasoningFormat": format, "profile": "rdfs", "commit": 7,
                "inferred": 1, "at": "2026-01-01T00:00:00Z"
            });
            if format == 3 {
                record["requestedProfile"] = json!("auto");
                record["resolvedProfile"] = json!("rdfs");
            }
            std::fs::write(dir.path().join("reasoning.json"), record.to_string()).unwrap();
            assert!(reasoning_file(dir.path(), 6).unwrap().is_none());
            let (_, bytes) = reasoning_file(dir.path(), 7).unwrap().unwrap();
            let archived: J = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(archived["reasoningFormat"], format);
            assert_eq!(archived["requestedProfile"], record["requestedProfile"]);
            assert_eq!(archived["resolvedProfile"], record["resolvedProfile"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn managed_backup_config_survives_repo_add_and_remove() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let target = dir.path().join("declared.toml");
                let link = dir.path().join("backup.toml");
                let repo = dir.path().join("new");
                let text = "version = 1\n[repositories.old]\ntype = 'fs'\npath = '/srv/old'\n";
                std::fs::write(&target, text).unwrap();
                std::os::unix::fs::symlink(&target, &link).unwrap();
                let run = |args: &[&str]| {
                    let cli = crate::Cli::try_parse_from(
                        ["sparkles", "repo"]
                            .into_iter()
                            .chain(args.iter().copied())
                            .chain(["--backup-config", link.to_str().unwrap()]),
                    )
                    .unwrap();
                    let crate::Cmd::Repo { cmd } = cli.cmd else {
                        unreachable!()
                    };
                    let error = run_repo(cmd).unwrap_err();
                    assert!(error.to_string().contains("symlink"), "{error}");
                    assert_eq!(std::fs::read_link(&link).unwrap(), target);
                };
                let add = ["add", "new", "--path", repo.to_str().unwrap()];
                run(&add);
                run(&["remove", "old"]);
                assert_eq!(std::fs::read_to_string(&target).unwrap(), text);
                std::fs::remove_file(&target).unwrap();
                run(&add);
                assert!(!repo.exists());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn backup_repo_parser_parity() {
        std::thread::Builder::new()
            .stack_size(crate::THREAD_STACK)
            .spawn(|| {
                for prefix in [&["sparkles", "repo"][..], &["sparkles", "backup", "repo"]] {
                    let parse = |args: &[&str]| {
                        crate::Cli::try_parse_from(prefix.iter().chain(args).copied())
                    };
                    let cli = parse(&[
                        "key",
                        "--backup-config",
                        "backup.toml",
                        "list",
                        "--repo",
                        "local",
                        "--repository-key-env",
                        "BACKUP_KEY",
                        "--json",
                    ])
                    .unwrap();
                    let cmd = match cli.cmd {
                        crate::Cmd::Repo { cmd }
                        | crate::Cmd::Backup(crate::cli::commands::backup::BackupArgs {
                            cmd: Some(BackupCmd::Repo { cmd }),
                            ..
                        }) => cmd,
                        _ => panic!("expected a repository command for {prefix:?}"),
                    };
                    let RepoCmd::Key {
                        command: RepoKeyCmd::List { repo },
                        config,
                        out,
                    } = cmd
                    else {
                        panic!("expected a key list command for {prefix:?}");
                    };
                    assert_eq!(repo, "local");
                    assert_eq!(
                        config.backup_config.as_deref(),
                        Some(Path::new("backup.toml"))
                    );
                    assert_eq!(config.repository_key_env, ["BACKUP_KEY"]);
                    assert!(out.json);

                    for (args, kind) in [
                        (&["add", "local"][..], ErrorKind::MissingRequiredArgument),
                        (
                            &["add", "local", "--path", "repo", "--s3", "bucket"],
                            ErrorKind::ArgumentConflict,
                        ),
                    ] {
                        assert_eq!(
                            parse(args).err().unwrap().kind(),
                            kind,
                            "{prefix:?} {args:?}"
                        );
                    }
                }
                assert!(
                    crate::Cli::try_parse_from([
                        "sparkles", "backup", "--loc", "db", "repo", "list"
                    ])
                    .is_err()
                );
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn named_credential_sources_are_defined_once_and_then_named() {
        let file = Path::new("/etc/sparkles/backup.toml");
        let mut f = ConfigFile {
            version: 1,
            ..Default::default()
        };
        let env = parse_credentials("env:MINIO_KEY,MINIO_SECRET").unwrap();
        // without a name: the source itself, the provider chain by default
        assert_eq!(
            credential_source(&mut f, file, None, None).unwrap(),
            (Credentials::Default, false)
        );
        assert_eq!(
            credential_source(&mut f, file, Some(env.clone()), None).unwrap(),
            (env.clone(), false)
        );
        assert!(f.credentials.is_empty());
        // a name not defined yet needs a source
        let e = credential_source(&mut f, file, None, Some("minio".into())).unwrap_err();
        assert!(e.to_string().contains("no [credentials.minio]"), "{e}");
        // defined with one, then named by itself or with the same source
        let named = Credentials::Named {
            name: "minio".into(),
        };
        assert_eq!(
            credential_source(&mut f, file, Some(env.clone()), Some("minio".into())).unwrap(),
            (named.clone(), true)
        );
        assert_eq!(
            Credentials::from(f.credentials["minio"].clone()),
            env.clone()
        );
        assert_eq!(
            credential_source(&mut f, file, None, Some("minio".into())).unwrap(),
            (named.clone(), false)
        );
        assert_eq!(
            credential_source(&mut f, file, Some(env), Some("minio".into())).unwrap(),
            (named.clone(), false)
        );
        // another source under the same name is refused
        let e = credential_source(
            &mut f,
            file,
            Some(Credentials::Default),
            Some("minio".into()),
        )
        .unwrap_err();
        assert!(e.to_string().contains("otherwise"), "{e}");
        assert!(credential_source(&mut f, file, None, Some("Bad Name".into())).is_err());
        // the file a server reads: the repository names the source
        let cfg = RepoConfig {
            name: "s3-main".into(),
            kind: RepoType::S3,
            bucket: Some("kg".into()),
            credentials: named,
            ..Default::default()
        };
        f.repositories
            .insert(cfg.name.clone(), RepoToml::from_config(&cfg));
        let text = f.to_text().unwrap();
        assert!(text.contains("[credentials.minio]"), "{text}");
        let back = ConfigFile::parse(&text).unwrap();
        assert_eq!(back, f);
        assert_eq!(
            back.resolve_credentials(cfg).unwrap().credentials,
            Credentials::from(f.credentials["minio"].clone())
        );
    }
}
