//! Write-time validation of a dataset: the guard installed on its store, SHACL or ShEx
//! after the `language` of `validation.json`, and installing it when the dataset opens.
//!
//! A store whose directory has a `validation.json` refuses writes with
//! [`Error::GuardMissing`] until a guard is installed. [`Dataset::open`] installs it with
//! the validator the configuration names, as the server does. When that validator is
//! not in the build (the `shacl` or `shex` feature), or the configuration cannot be
//! loaded, the dataset keeps refusing writes and [`Dataset::guard_error`] says why.
//!
//! [`Dataset::open`]: crate::Dataset::open
//! [`Dataset::guard_error`]: crate::Dataset::guard_error

// (without a validator nothing is installed, and a dataset that requires one refuses
// writes)
#![cfg_attr(not(any(feature = "shacl", feature = "shex")), allow(unused_imports))]

#[cfg(any(feature = "shacl", feature = "shex"))]
use crate::error::Error;
use crate::error::Result;
use crate::guard::GuardLanguage;
use crate::store::Store;
use serde_json::{Value as J, json};
use std::sync::Arc;

#[cfg(all(feature = "shacl", feature = "shex"))]
pub(crate) mod combined;
#[cfg(all(feature = "shacl", feature = "shex"))]
pub use combined::{CombinedGuard, GuardConfig, parse_configs};

/// The write-time validation installed on a dataset. It has no variants in a build
/// without the `shacl` and `shex` features.
#[derive(Clone)]
pub enum WriteGuard {
    #[cfg(feature = "shacl")]
    Shacl(Arc<sparkles_shacl::guard::ShaclGuard>),
    #[cfg(feature = "shex")]
    Shex(Arc<sparkles_shex::guard::ShexGuard>),
    #[cfg(all(feature = "shacl", feature = "shex"))]
    Combined(Arc<CombinedGuard>),
}

/// What the guard of one language validates with at one moment: its configuration, and its
/// shapes or schema as they were read then.
#[doc(hidden)]
#[derive(Clone)]
pub enum QualityModel {
    #[cfg(feature = "shacl")]
    Shacl(
        Arc<sparkles_shacl::guard::ShaclGuard>,
        sparkles_shacl::guard::QualityModel,
    ),
    #[cfg(feature = "shex")]
    Shex(
        Arc<sparkles_shex::guard::ShexGuard>,
        sparkles_shex::guard::QualityModel,
    ),
}

#[cfg_attr(
    not(all(feature = "shacl", feature = "shex")),
    allow(unused_variables, unreachable_patterns)
)]
impl QualityModel {
    /// Identifies the configuration in the quality record.
    pub fn config(&self) -> &str {
        match *self {
            #[cfg(feature = "shacl")]
            Self::Shacl(_, ref m) => m.config(),
            #[cfg(feature = "shex")]
            Self::Shex(_, ref m) => m.config(),
        }
    }

    /// Whether the two validate alike.
    pub fn same(&self, other: &QualityModel) -> bool {
        match (self, other) {
            #[cfg(feature = "shacl")]
            (Self::Shacl(_, a), Self::Shacl(_, b)) => a.same(b),
            #[cfg(feature = "shex")]
            (Self::Shex(_, a), Self::Shex(_, b)) => a.same(b),
            _ => false,
        }
    }

    /// The results of `snap` for the quality record, for the nodes `focus` names or for
    /// all of them.
    pub fn results(
        &self,
        snap: &Arc<crate::store::Snapshot>,
        focus: Option<&[oxrdf::Term]>,
        o: &crate::guard::WriteOptions,
    ) -> Result<(crate::guard::quality::Listed, crate::guard::quality::Totals)> {
        match *self {
            #[cfg(feature = "shacl")]
            Self::Shacl(ref g, ref m) => g.quality_results(m, snap, focus, o),
            #[cfg(feature = "shex")]
            Self::Shex(ref g, ref m) => g.quality_results(m, snap, focus, o),
        }
    }
}

impl std::fmt::Debug for WriteGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("WriteGuard")
            .field(&self.language().name())
            .finish()
    }
}

impl WriteGuard {
    pub fn language(&self) -> GuardLanguage {
        match *self {
            #[cfg(feature = "shacl")]
            WriteGuard::Shacl(_) => GuardLanguage::Shacl,
            #[cfg(feature = "shex")]
            WriteGuard::Shex(_) => GuardLanguage::Shex,
            #[cfg(all(feature = "shacl", feature = "shex"))]
            WriteGuard::Combined(_) => GuardLanguage::Combined,
        }
    }

    /// The strictest mode of the installed guards.
    pub fn mode(&self) -> crate::guard::GuardMode {
        #[cfg(all(feature = "shacl", feature = "shex"))]
        use crate::guard::GuardMode;
        match *self {
            #[cfg(feature = "shacl")]
            Self::Shacl(ref guard) => guard.config().mode,
            #[cfg(feature = "shex")]
            Self::Shex(ref guard) => guard.config().mode,
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(ref guard) => {
                if guard
                    .guards()
                    .iter()
                    .any(|guard| guard.mode() == GuardMode::Reject)
                {
                    GuardMode::Reject
                } else {
                    GuardMode::Warn
                }
            }
        }
    }

    /// The SHACL guard, when configured individually or with ShEx.
    #[cfg(feature = "shacl")]
    pub fn shacl(&self) -> Option<&Arc<sparkles_shacl::guard::ShaclGuard>> {
        match self {
            Self::Shacl(guard) => Some(guard),
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(guard) => guard.guards().iter().find_map(Self::shacl),
            #[cfg(feature = "shex")]
            Self::Shex(_) => None,
        }
    }

    /// The ShEx guard, when configured individually or with SHACL.
    #[cfg(feature = "shex")]
    pub fn shex(&self) -> Option<&Arc<sparkles_shex::guard::ShexGuard>> {
        match self {
            Self::Shex(guard) => Some(guard),
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(guard) => guard.guards().iter().find_map(Self::shex),
            #[cfg(feature = "shacl")]
            Self::Shacl(_) => None,
        }
    }

    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn commit_guard(&self) -> &dyn crate::guard::CommitGuard {
        match self {
            #[cfg(feature = "shacl")]
            Self::Shacl(guard) => guard.as_ref(),
            #[cfg(feature = "shex")]
            Self::Shex(guard) => guard.as_ref(),
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(guard) => guard.as_ref(),
        }
    }

    /// The languages whose quality record the guards keep.
    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn recorded(&self) -> Vec<GuardLanguage> {
        let mut recorded: Vec<GuardLanguage> = Vec::new();
        #[cfg(feature = "shacl")]
        recorded.extend(self.shacl().into_iter().flat_map(|g| g.recorded()));
        #[cfg(feature = "shex")]
        recorded.extend(self.shex().into_iter().flat_map(|g| g.recorded()));
        recorded
    }

    /// Install the guard on `store`. The files of records it does not keep are left for
    /// [`WriteGuard::remove_unused`].
    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn attach(&self, store: &Store) {
        let previous = store.guard();
        let head = store.snapshot().commit;
        crate::guard::quality::retire_unused(previous.as_deref(), &self.recorded());
        #[cfg(feature = "shacl")]
        if let Some(guard) = self.shacl() {
            guard.attach_quality(previous.as_deref(), store.root(), head);
        }
        #[cfg(feature = "shex")]
        if let Some(guard) = self.shex() {
            guard.attach_quality(previous.as_deref(), store.root(), head);
        }
        let guard: Arc<dyn crate::guard::CommitGuard> = match self {
            #[cfg(feature = "shacl")]
            Self::Shacl(guard) => guard.clone(),
            #[cfg(feature = "shex")]
            Self::Shex(guard) => guard.clone(),
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(guard) => guard.clone(),
        };
        store.set_guard(Some(guard));
        store.set_guard_required(true);
    }

    /// Remove the quality records that the guard, whose configuration is durable, does not
    /// keep.
    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn remove_unused(&self, store: &Store) {
        crate::guard::quality::remove_unused(store.root(), &self.recorded());
    }

    #[cfg(any(feature = "shacl", feature = "shex"))]
    fn fork_detached(&self, snap: &crate::store::Snapshot) -> Result<Self> {
        Ok(match self {
            #[cfg(feature = "shacl")]
            Self::Shacl(guard) => Self::Shacl(
                guard
                    .fork_detached(snap)
                    .map_err(crate::catalog::component)?,
            ),
            #[cfg(feature = "shex")]
            Self::Shex(guard) => Self::Shex(
                guard
                    .fork_detached(snap)
                    .map_err(crate::catalog::component)?,
            ),
            #[cfg(all(feature = "shacl", feature = "shex"))]
            Self::Combined(guard) => Self::Combined(guard.fork(snap)?),
        })
    }

    pub(crate) fn fork_for_store(&self, store: &Store) -> Result<Self> {
        #[cfg(any(feature = "shacl", feature = "shex"))]
        {
            let guard = self.fork_detached(&store.snapshot())?;
            guard.attach(store);
            guard.remove_unused(store);
            Ok(guard)
        }
        #[cfg(not(any(feature = "shacl", feature = "shex")))]
        {
            let _ = store;
            match *self {}
        }
    }

    /// The quality record of the guard of `language`: which results each validated commit
    /// introduced and resolved.
    pub fn quality(
        &self,
        language: GuardLanguage,
    ) -> Option<Arc<crate::guard::quality::QualityLog>> {
        match language {
            #[cfg(feature = "shacl")]
            GuardLanguage::Shacl => self.shacl()?.quality().cloned(),
            #[cfg(feature = "shex")]
            GuardLanguage::Shex => self.shex()?.quality().cloned(),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// What the guard of `language` validates with now.
    #[doc(hidden)]
    pub fn quality_model(&self, language: GuardLanguage) -> Option<QualityModel> {
        match language {
            #[cfg(feature = "shacl")]
            GuardLanguage::Shacl => {
                let guard = self.shacl()?;
                Some(QualityModel::Shacl(guard.clone(), guard.quality_model()))
            }
            #[cfg(feature = "shex")]
            GuardLanguage::Shex => {
                let guard = self.shex()?;
                Some(QualityModel::Shex(guard.clone(), guard.quality_model()))
            }
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }

    /// `{language, config, status}`, the configuration and the counts the server shows
    /// at `GET /$/validation/{ds}`.
    pub fn json(&self) -> J {
        match *self {
            #[cfg(feature = "shacl")]
            WriteGuard::Shacl(ref g) => {
                let mut config = json!(g.config());
                // Inline sources have no file on memory stores. Include them in the
                // editable response; on-disk configuration serialization stays compact.
                if let Some(text) = &g.config().shapes.inline {
                    config["shapes"]["inline"] = json!(text);
                    if let Some(format) = &g.config().shapes.format {
                        config["shapes"]["format"] = json!(format);
                    }
                }
                json!({ "language": "shacl", "config": config, "status": g.status() })
            }
            #[cfg(feature = "shex")]
            WriteGuard::Shex(ref g) => {
                let mut config = json!(g.config());
                if let Some((_, text)) = g.schema_copy()
                    && let Some(schema) = config["schema"].as_object_mut()
                {
                    schema.remove("file");
                    schema.insert("inline".into(), json!(text));
                }
                json!({ "language": "shex", "config": config, "status": g.status() })
            }
            #[cfg(all(feature = "shacl", feature = "shex"))]
            WriteGuard::Combined(ref guard) => {
                let guards: Vec<_> = guard
                    .guards()
                    .iter()
                    .map(|guard| {
                        let mut j = guard.json();
                        json!({ "language": guard.language().name(), "status": j["status"].take() })
                    })
                    .collect();
                json!({ "language": "combined", "config": guard.config(), "status": { "guards": guards } })
            }
        }
    }

    /// The files of this validation in a database directory, for a backup of an
    /// in-memory dataset, which has no directory: `validation.json`, and the copy of
    /// SHACL shapes given inline or of the ShEx schema. They are what a persistent
    /// dataset with the same configuration keeps.
    pub fn memory_files(&self) -> crate::guard::SettingsFiles {
        #[cfg(any(feature = "shacl", feature = "shex"))]
        {
            // no files when the configuration cannot be written
            let files = self.commit_guard().settings_files();
            files.ok().flatten().unwrap_or_default()
        }
        #[cfg(not(any(feature = "shacl", feature = "shex")))]
        match *self {}
    }

    /// One line for `sparkles stats`: `reject · 2 shape graphs · 20 shapes · last full
    /// 164 ms`.
    pub fn stats_line(&self) -> String {
        match *self {
            #[cfg(feature = "shacl")]
            WriteGuard::Shacl(ref g) => {
                let cfg = g.config();
                let s = g.status();
                let mut parts = vec![
                    mode_name(cfg.mode).to_string(),
                    match (&cfg.shapes.graphs, &cfg.shapes.file) {
                        (Some(g), file) => format!(
                            "{} shape graph{}{}",
                            g.len(),
                            if g.len() == 1 { "" } else { "s" },
                            if file.is_some() {
                                " and a shapes file"
                            } else {
                                ""
                            }
                        ),
                        (None, _) => "shapes file".to_string(),
                    },
                    format!("{} shapes", s.shape_count),
                ];
                if let Some(ms) = s.last_full_millis {
                    parts.push(format!("last full {ms} ms"));
                }
                parts.join(" · ")
            }
            #[cfg(feature = "shex")]
            WriteGuard::Shex(ref g) => {
                let s = g.status();
                let mut parts = vec![
                    mode_name(g.config().mode).to_string(),
                    "ShEx".to_string(),
                    format!("{} shapes", s.shape_count),
                ];
                if let Some(ms) = s.last_full_millis {
                    parts.push(format!("last full {ms} ms"));
                }
                parts.join(" · ")
            }
            #[cfg(all(feature = "shacl", feature = "shex"))]
            WriteGuard::Combined(ref guard) => guard
                .guards()
                .iter()
                .map(Self::stats_line)
                .collect::<Vec<_>>()
                .join(" / "),
        }
    }
}

/// `reject`, `warn` or `off`.
pub fn mode_name(m: crate::guard::GuardMode) -> &'static str {
    match m {
        crate::guard::GuardMode::Reject => "reject",
        crate::guard::GuardMode::Warn => "warn",
        crate::guard::GuardMode::Off => "off",
    }
}

/// Validate `<dir>/validation.json`, parse and compile any referenced local shape/schema
/// files, and construct the candidate guard before touching live dataset settings
/// (spec F10 §4.6; P1-4).
pub(crate) fn validate_dir(dir: &std::path::Path, store: &Store) -> Result<()> {
    let Some(language) = crate::guard::config::config_language(dir)? else {
        return Ok(());
    };
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let failed = |e: anyhow::Error| Error::invalid(format!("{e:#}"));
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let snap = store.snapshot();
    #[cfg(not(any(feature = "shacl", feature = "shex")))]
    let _ = store;
    match language {
        #[cfg(feature = "shacl")]
        GuardLanguage::Shacl => {
            let _ = sparkles_shacl::guard::validate_staged(dir, &snap).map_err(failed)?;
            Ok(())
        }
        #[cfg(feature = "shex")]
        GuardLanguage::Shex => {
            let _ = sparkles_shex::guard::validate_staged(dir, &snap).map_err(failed)?;
            Ok(())
        }
        #[cfg(all(feature = "shacl", feature = "shex"))]
        GuardLanguage::Combined => {
            let _ = combined::validate_dir(dir, &snap)?;
            Ok(())
        }
        #[cfg(not(all(feature = "shacl", feature = "shex")))]
        GuardLanguage::Combined => Err(crate::Error::unsupported(
            "combined write-time validation needs both the `shacl` and `shex` features",
        )),
        #[allow(unreachable_patterns)]
        l => Err(unbuilt(l)),
    }
}

/// Install a persistent store's write-time validation from its `validation.json`, with
/// the validator its `language` names. Without a configuration, or with mode `off`,
/// nothing is installed. An error, such as a configuration that cannot be loaded or a
/// language this build has no feature for, leaves the store refusing writes: it fails
/// closed.
///
/// It also installs the merge gate ([`crate::gate::merge::install`]) first, whatever
/// the configuration, so that a store opened by any surface runs the gate suites its
/// branches require on their merges.
pub fn install(store: &Store) -> Result<Option<WriteGuard>> {
    crate::gate::merge::install(store);
    let Some(root) = store.root() else {
        return Ok(None);
    };
    let Some(language) = crate::guard::config::config_language(root)? else {
        return Ok(None);
    };
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let failed = |e: anyhow::Error| Error::invalid(format!("{e:#}"));
    match language {
        #[cfg(feature = "shacl")]
        GuardLanguage::Shacl => Ok(sparkles_shacl::guard::install(store)
            .map_err(failed)?
            .map(WriteGuard::Shacl)),
        #[cfg(feature = "shex")]
        GuardLanguage::Shex => Ok(sparkles_shex::guard::install(store)
            .map_err(failed)?
            .map(WriteGuard::Shex)),
        #[cfg(all(feature = "shacl", feature = "shex"))]
        GuardLanguage::Combined => combined::install(store).map(Some),
        #[cfg(not(all(feature = "shacl", feature = "shex")))]
        GuardLanguage::Combined => Err(crate::Error::unsupported(
            "combined write-time validation needs both the `shacl` and `shex` features",
        )),
        #[allow(unreachable_patterns)]
        l => Err(unbuilt(l)),
    }
}

/// Install the validation whose files a new in-memory clone brings from its source, as
/// [`install`] does from a directory. The shapes or schema copy among `files` is kept
/// inside the guard, and the first validated write judges the clone in full. An error
/// leaves the clone refusing writes.
pub(crate) fn install_cloned(
    store: &Store,
    files: &[(String, Vec<u8>)],
) -> Result<Option<WriteGuard>> {
    crate::gate::merge::install(store);
    let file = |name: &str| {
        files
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, bytes)| bytes.as_slice())
    };
    let Some(config) = file(crate::guard::config::CONFIG_FILE) else {
        return Ok(None);
    };
    let language = crate::guard::config::language_of(config)?;
    if crate::guard::config::is_off(config) {
        return Ok(None);
    }
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let failed = |e: anyhow::Error| Error::invalid(format!("{e:#}"));
    #[cfg(any(feature = "shacl", feature = "shex"))]
    let guard = {
        let snap = store.snapshot();
        let invalid = |e: serde_json::Error| {
            Error::invalid(format!("{}: {e}", crate::guard::config::CONFIG_FILE))
        };
        let text = |name: &str| {
            file(name)
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .map(str::to_owned)
                .ok_or_else(|| Error::invalid(format!("cannot read the source's {name}")))
        };
        match language {
            #[cfg(feature = "shacl")]
            GuardLanguage::Shacl => {
                let mut cfg: sparkles_shacl::guard::ValidationConfig =
                    serde_json::from_slice(config).map_err(invalid)?;
                if cfg.shapes.file.take().is_some() {
                    cfg.shapes.inline = Some(text(crate::guard::config::SHACL_SHAPES_FILE)?);
                    cfg.shapes.sha256 = None;
                }
                let (guard, _) =
                    sparkles_shacl::guard::prepare_detached(cfg, &snap, false).map_err(failed)?;
                WriteGuard::Shacl(guard)
            }
            #[cfg(feature = "shex")]
            GuardLanguage::Shex => {
                let mut cfg: sparkles_shex::guard::ShexValidationConfig =
                    serde_json::from_slice(config).map_err(invalid)?;
                if let Some(name) = cfg.schema.file.take() {
                    let text = text(&name)?;
                    // before format 3 the configuration had no digest of the copy
                    if cfg.format < 3 && cfg.schema.copy_sha256.is_none() {
                        cfg.schema.copy_sha256 =
                            Some(crate::guard::config::sha256_hex(text.as_bytes()));
                    }
                    cfg.schema.inline = Some(text);
                }
                let (guard, _) = sparkles_shex::guard::prepare_detached(
                    cfg,
                    &snap,
                    &sparkles_shex::NoImports,
                    false,
                )
                .map_err(failed)?;
                WriteGuard::Shex(guard)
            }
            #[cfg(all(feature = "shacl", feature = "shex"))]
            GuardLanguage::Combined => combined::prepare_copy(config, &snap)?,
            #[allow(unreachable_patterns)]
            l => return Err(unbuilt(l)),
        }
    };
    #[cfg(any(feature = "shacl", feature = "shex"))]
    {
        guard.attach(store);
        Ok(Some(guard))
    }
    #[cfg(not(any(feature = "shacl", feature = "shex")))]
    Err(unbuilt(language))
}

/// The error of a dataset whose validation this build has no feature for.
fn unbuilt(l: GuardLanguage) -> crate::Error {
    crate::Error::unsupported(format!(
        "the dataset uses write-time {} validation, but Sparkles was built without the `{}` feature",
        l.title(),
        l.name()
    ))
}

#[cfg(all(test, feature = "shacl"))]
mod tiered;
