//! The CLI's atomic replacement of the startup root is the commit point
//! when there is an edit. Otherwise the synced journal records the decision.
use super::*;
use sparkles_runtime::config::{Documents, deployment, edit};
use std::collections::BTreeMap;

const JOURNAL: &str = ".desktop-reset.json";
const CREATED: &str = ".desktop-created-root.json";
const HISTORY: &str = "recent.json";
const ROOTS: [&str; 4] = [
    "sparkles.json",
    "sparkles.jsonc",
    "sparkles.yaml",
    "sparkles.yml",
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Created {
    version: u32,
    root: Identity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Config {
    dir: PathBuf,
    inputs: BTreeMap<PathBuf, (Identity, Vec<u8>)>,
    files: BTreeMap<PathBuf, Identity>,
    startup: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    version: u32,
    theme: String,
}

fn validate(rel: &Path, bytes: &[u8]) -> Result<()> {
    let value: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(value.is_object(), "invalid Desktop state");
    if rel == Path::new(HISTORY) {
        let history: crate::workspace::Recent = serde_json::from_value(value)?;
        ensure!(history.version == 1, "unknown history version");
    } else {
        let prefs: Preferences = serde_json::from_value(value)?;
        ensure!(
            prefs.version == 1 && matches!(prefs.theme.as_str(), "light" | "dark" | "system"),
            "unknown Desktop preferences"
        );
    }
    Ok(())
}

fn read(path: &Path) -> Result<(Identity, Vec<u8>)> {
    let id = recovery::input_identity(path)?;
    let bytes = fs::read(path)?;
    ensure!(
        id == recovery::input_identity(path)?,
        "changed configuration"
    );
    Ok((id, bytes))
}

fn paths(name: &str) -> [PathBuf; 2] {
    [
        HISTORY.into(),
        Path::new("instances").join(name).join("preferences.json"),
    ]
}

impl Config {
    pub(super) fn inspect(dir: PathBuf, name: &str, roots: &[PathBuf]) -> Result<Self> {
        let mut inputs = BTreeMap::new();
        let mut retained = Vec::new();
        let mut docs = Documents::read_using(roots, |path| {
            let input = read(path)?;
            let value = sparkles_runtime::config::parse(path, std::str::from_utf8(&input.1)?)?;
            retained.push(input.0);
            inputs.insert(path.to_owned(), input);
            Ok(value)
        })?;
        let (deployment, _) = deployment::decode(&mut docs, false)?;
        let (_, policy) = deployment.recovery_paths(&docs)?;
        for path in policy {
            if path.try_exists()? || path.is_symlink() {
                retained.push(recovery::input_identity(&path)?);
            }
        }
        let mut files = BTreeMap::new();
        for rel in paths(name) {
            let p = dir.join(&rel);
            if p.try_exists()? || p.is_symlink() {
                ensure!(unlinked(&dir, &p)?, "linked Desktop state");
                let (id, bytes) = read(&p)?;
                ensure!(
                    !retained.contains(&id),
                    "Desktop state overlaps retained configuration"
                );
                ensure!(recovery::identity(&p)? == id, "unsafe Desktop state");
                validate(&rel, &bytes)?;
                files.insert(rel, id);
                inputs.insert(p, (id, bytes));
            }
        }
        // Current Desktop creates no implicit unified document. Only an explicit
        // creation receipt for this exact file can authorize a startup edit.
        let mut startup = None;
        if let Some(root) = docs.origins.get("startupInstance")
            && deployment.startup_instance.as_deref() == Some(name)
            && roots.contains(root)
            && root.parent() == Some(dir.as_path())
            && let Some(file) = root.file_name().and_then(|n| n.to_str())
            && ROOTS.contains(&file)
            && dir.join(CREATED).try_exists()?
            && let Some(bytes) = private::read(&dir.join(CREATED))?
        {
            let receipt: Created = serde_json::from_slice(&bytes)?;
            ensure!(receipt.version == 1, "unknown Desktop root receipt");
            if receipt.root == recovery::input_identity(root)? {
                ensure!(
                    retained.iter().filter(|id| **id == receipt.root).count() == 1,
                    "startup root overlaps retained configuration"
                );
                private::read(root)?.context("root disappeared")?;
                startup = Some(file.into());
            }
        }
        Ok(Self {
            dir,
            inputs,
            files,
            startup,
        })
    }

    pub(super) fn describe(&self) -> String {
        let mut paths = self
            .files
            .keys()
            .map(|p| self.dir.join(p).display().to_string())
            .collect::<Vec<_>>();
        if let Some(file) = &self.startup {
            paths.push(format!(
                "Clear startupInstance in {}",
                self.dir.join(file).display()
            ));
        }
        paths.join("\n")
    }

    pub(super) fn apply(&self, name: &str, roots: &[PathBuf], expires: Instant) -> Result<()> {
        let dir = &self.dir;
        private::directory(dir)?;
        let _lock = private::try_lock(&dir.join(".desktop-reset.lock"))?;
        ensure!(
            !dir.join(JOURNAL).try_exists()?,
            "configuration recovery pending"
        );
        let stage = |replacement: Option<&Path>| -> Result<()> {
            ensure!(
                Self::inspect(dir.clone(), name, roots)? == *self,
                "configuration changed"
            );
            let mut journal = Journal {
                version: 1,
                dir: recovery::identity(dir)?,
                name: name.into(),
                files: self.files.clone(),
                root: None,
                committed: false,
            };
            if let (Some(file), Some(tmp)) = (&self.startup, replacement) {
                journal.root = Some((
                    file.clone(),
                    recovery::identity(&dir.join(file))?,
                    recovery::identity(tmp)?,
                ));
            }
            // The CLI invokes this callback under all composition locks.
            ensure!(Instant::now() < expires, "reset preview expired");
            journal.save(dir)?;
            for (path, id) in &self.files {
                let src = dir.join(path);
                let dst = staged(&src);
                ensure!(
                    recovery::identity(&src)? == *id && !dst.try_exists()? && !dst.is_symlink(),
                    "changed Desktop state"
                );
                fs::rename(&src, dst)?;
                sync(src.parent().unwrap())?;
            }
            if replacement.is_none() {
                journal.committed = true;
                journal.save(dir)?;
            }
            Ok(())
        };
        let result = if let Some(file) = &self.startup {
            edit::commit_guarded(
                roots,
                &dir.join(file),
                false,
                edit::Change::Select("startupInstance", None),
                |docs| deployment::client(docs, false).map(|_| ()),
                |tmp| stage(Some(tmp)),
            )
        } else {
            edit::guard_inputs(roots, || stage(None))
        };
        finish(dir)?;
        result
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    dir: Identity,
    name: String,
    files: BTreeMap<PathBuf, Identity>,
    root: Option<(String, Identity, Identity)>,
    committed: bool,
}
impl Journal {
    fn save(&self, dir: &Path) -> Result<()> {
        Ok(private::replace(
            &dir.join(JOURNAL),
            &serde_json::to_vec(self)?,
        )?)
    }
}
fn staged(src: &Path) -> PathBuf {
    src.with_extension("desktop-reset")
}
fn sync(_dir: &Path) -> Result<()> {
    #[cfg(unix)]
    fs::File::open(_dir)?.sync_all()?;
    Ok(())
}
pub(crate) fn recover(dir: &Path) -> Result<()> {
    if !dir.join(JOURNAL).try_exists()? && !dir.join(JOURNAL).is_symlink() {
        return Ok(());
    }
    let _lock = private::try_lock(&dir.join(".desktop-reset.lock"))?;
    finish(dir)
}
fn finish(dir: &Path) -> Result<()> {
    let Some(bytes) = private::read(&dir.join(JOURNAL))? else {
        return Ok(());
    };
    let j: Journal = serde_json::from_slice(&bytes)?;
    ensure!(
        j.version == 1 && j.dir == recovery::identity(dir)? && valid(&j.name),
        "unknown or mismatched Desktop reset"
    );
    let committed = if let Some((file, old, new)) = j.root {
        ensure!(ROOTS.contains(&file.as_str()), "unexpected root");
        let id = recovery::identity(&dir.join(file))?;
        ensure!(id == old || id == new, "startup root changed");
        id == new
    } else {
        j.committed
    };
    sync(dir)?;
    let mut pending = vec![];
    for (path, id) in j.files {
        ensure!(paths(&j.name).contains(&path), "unexpected Desktop state");
        let src = dir.join(path);
        ensure!(unlinked(dir, src.parent().unwrap())?, "linked config path");
        let dst = staged(&src);
        if dst.try_exists()? || dst.is_symlink() {
            ensure!(
                recovery::identity(&dst)? == id && !src.try_exists()? && !src.is_symlink(),
                "changed staged settings"
            );
            pending.push((src, dst));
        } else if !committed {
            ensure!(recovery::identity(&src)? == id, "missing settings");
        } else {
            ensure!(
                !src.try_exists()? && !src.is_symlink(),
                "unexpected settings"
            );
        }
    }
    for (src, dst) in pending {
        if committed {
            fs::remove_file(dst)?;
        } else {
            fs::rename(dst, &src)?;
        }
        sync(src.parent().unwrap())?;
    }
    fs::remove_file(dir.join(JOURNAL))?;
    sync(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<(tempfile::TempDir, PathBuf)> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("config");
        private::directory(&root)?;
        private::replace(&root.join(HISTORY), br#"{"version":1,"paths":[]}"#)?;
        let prefs = root.join(paths("desk")[1].clone());
        private::directory(prefs.parent().unwrap())?;
        private::replace(&prefs, br#"{"version":1,"theme":"light"}"#)?;
        Ok((dir, root))
    }

    #[test]
    fn preferences_cannot_remove_a_root_include_or_policy() -> Result<()> {
        let (_dir, root) = fixture()?;
        let prefs = root.join(&paths("desk")[1]);
        let file = root.join("sparkles.json");
        let roots = std::slice::from_ref(&file);
        let bytes = br#"{"version":1,"server":{"readOnly":true}}"#;
        private::replace(&prefs, bytes)?;
        assert!(Config::inspect(root.clone(), "desk", &[]).is_err());
        assert!(Config::inspect(root.clone(), "desk", std::slice::from_ref(&prefs)).is_err());
        fs::write(
            &file,
            br#"{"version":1,"include":["instances/desk/preferences.json"]}"#,
        )?;
        assert!(Config::inspect(root.clone(), "desk", roots).is_err());
        assert_eq!(fs::read(&prefs)?, bytes);
        let valid = br#"{"version":1,"theme":"dark"}"#;
        private::replace(&prefs, valid)?;
        fs::write(
            &file,
            br#"{"version":1,"settings":"instances/desk/preferences.json"}"#,
        )?;
        assert!(Config::inspect(root.clone(), "desk", roots).is_err());
        assert_eq!(fs::read(&prefs)?, valid);
        assert!(root.join(HISTORY).exists());
        Ok(())
    }

    #[test]
    fn retained_shared_configuration_is_read_only() -> Result<()> {
        let (temp, root) = fixture()?;
        let file = temp.path().join("startup.json");
        let team = temp.path().join("team.json");
        let source = br#"{"version":1,"include":["team.json"],"startupInstance":"desk"}"#;
        let shared =
            br#"{"version":1,"instances":{"desk":{"kind":"embedded","environment":"local"}}}"#;
        fs::write(&file, source)?;
        fs::write(&team, shared)?;
        fs::hard_link(&team, temp.path().join("shared.json"))?;
        fs::hard_link(&file, temp.path().join("shared-startup.json"))?;
        let roots = std::slice::from_ref(&file);
        let plan = Config::inspect(root.clone(), "desk", roots)?;
        let edit_lock = fs::File::create(team.with_extension("json.lock"))?;
        edit_lock.try_lock()?;
        assert!(
            plan.apply("desk", roots, Instant::now() + Duration::from_secs(60))
                .is_err()
        );
        assert!(root.join(HISTORY).exists());
        drop(edit_lock);
        plan.apply("desk", roots, Instant::now() + Duration::from_secs(60))?;
        assert_eq!(fs::read(file)?, source);
        assert_eq!(fs::read(team)?, shared);
        assert!(!root.join(HISTORY).exists());
        Ok(())
    }

    #[test]
    fn busy_lock_and_expired_plan_never_stage() -> Result<()> {
        let (_temp, root) = fixture()?;
        let plan = Config::inspect(root.clone(), "desk", &[])?;
        let held = private::lock(&root.join(".desktop-reset.lock"))?;
        assert!(
            plan.apply("desk", &[], Instant::now() + Duration::from_secs(60))
                .is_err()
        );
        drop(held);
        assert!(plan.apply("desk", &[], Instant::now()).is_err());
        assert_eq!(plan, Config::inspect(root.clone(), "desk", &[])?);
        assert!(!root.join(JOURNAL).exists());
        Ok(())
    }

    #[test]
    fn only_owned_active_startup_is_edited_losslessly() -> Result<()> {
        for (owned, active) in [(false, true), (true, false), (true, true)] {
            let (dir, root) = fixture()?;
            let login = root.join("logins.json");
            let other = dir.path().join("other-layout");
            let team = root.join("team.yaml");
            fs::write(&login, "keep")?;
            fs::write(&other, "keep")?;
            let include = "version: 1\ninstances:\n  desk: {kind: embedded, environment: local}\n  dev: {kind: embedded, environment: local}\n";
            fs::write(&team, include)?;
            let file = root.join("sparkles.jsonc");
            let source = format!(
                "{{\n // keep this\n \"version\": 1,\n \"include\": [\"team.yaml\"],\n \"defaultInstance\": \"dev\",\n \"startupInstance\": \"{}\"\n}}\n",
                if active { "desk" } else { "dev" }
            );
            private::replace(&file, source.as_bytes())?;
            if owned {
                private::replace(
                    &root.join(CREATED),
                    &serde_json::to_vec(&Created {
                        version: 1,
                        root: recovery::identity(&file)?,
                    })?,
                )?;
            }
            let roots = std::slice::from_ref(&file);
            Config::inspect(root.clone(), "desk", roots)?.apply(
                "desk",
                roots,
                Instant::now() + Duration::from_secs(60),
            )?;
            let result = fs::read_to_string(&file)?;
            if owned && active {
                assert!(!result.contains("startupInstance"));
                assert!(
                    result.contains("// keep this")
                        && result.contains("\"defaultInstance\": \"dev\"")
                );
            } else {
                assert_eq!(result, source);
            }
            assert_eq!(fs::read_to_string(team)?, include);
            assert_eq!(fs::read_to_string(login)?, "keep");
            assert_eq!(fs::read_to_string(other)?, "keep");
            assert!(paths("desk").iter().all(|p| !root.join(p).exists()));
            assert!(!root.join(JOURNAL).exists());
        }
        Ok(())
    }

    #[test]
    fn interrupted_config_edits_roll_back_or_finish() -> Result<()> {
        for (count, committed) in [(0, false), (1, false), (2, false), (2, true)] {
            let (_dir, root) = fixture()?;
            let config = Config::inspect(root.clone(), "desk", &[])?;
            let j = Journal {
                version: 1,
                dir: recovery::identity(&root)?,
                files: config.files,
                name: "desk".into(),
                root: None,
                committed,
            };
            j.save(&root)?;
            for rel in j.files.keys().take(count) {
                let p = root.join(rel);
                fs::rename(&p, staged(&p))?;
            }
            recover(&root)?;
            for rel in j.files.keys() {
                let p = root.join(rel);
                assert_eq!(p.exists(), !committed);
                assert!(!staged(&p).exists());
            }
        }
        Ok(())
    }
}
