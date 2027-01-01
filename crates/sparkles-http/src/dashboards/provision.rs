//! Rebuild a complete generation on access. A failed scan never publishes a partial map.
use super::{J, schema};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::PathBuf};
pub type Boards = BTreeMap<(Option<String>, String), J>;
pub fn load(roots: &[PathBuf]) -> Result<Boards> {
    let mut boards = Boards::new();
    for root in roots {
        let root = root.canonicalize()?;
        for entry in root.read_dir()? {
            let file = entry?.path();
            if !matches!(
                file.extension().and_then(|s| s.to_str()),
                Some("json" | "jsonc" | "yaml" | "yml")
            ) {
                continue;
            }
            let path = file.canonicalize()?;
            ensure!(
                path.starts_with(&root) && path.is_file(),
                "invalid provisioning path {}",
                file.display()
            );
            ensure!(
                path.metadata()?.len() <= 2 << 20,
                "oversize dashboard {}",
                file.display()
            );
            let d = sparkles_runtime::config::read_value(&path)?;
            if file.file_name().is_some_and(|n| n == "_folder.yaml") {
                schema::fields(&d, "title order")?;
                continue;
            }
            schema::validate(&d, true).with_context(|| file.display().to_string())?;
            let ds =
                (d["scope"] == "dataset").then(|| d["defaultDataset"].as_str().unwrap().to_owned());
            let key = (ds, d["id"].as_str().unwrap().to_owned());
            ensure!(
                boards.insert(key, d).is_none(),
                "duplicate dashboard {}",
                file.display()
            );
        }
    }
    Ok(boards)
}
