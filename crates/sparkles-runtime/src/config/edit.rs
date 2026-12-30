//! Change one member of a version 1 root without reserializing its other fields.
//! The parsed result must equal the requested structural change exactly.
use super::{
    Documents,
    document::{clean_json, parse},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub enum Change {
    Add(String, Value),
    Remove(String),
    Select(&'static str, Option<String>),
}

impl Change {
    fn apply(&self, docs: &Documents, root: &Path, value: &mut Value) -> Result<()> {
        let owner = |field: &str| {
            if let Some(path) = docs.origins.get(field) {
                ensure!(path == root, "{field} belongs to {}", path.display());
            }
            Ok(())
        };
        match self {
            Self::Add(name, entry) => {
                ensure!(
                    super::instances::valid_name(name),
                    "invalid or reserved instance name"
                );
                if let Some(path) = docs.origins.get(&format!("instances.{name}")) {
                    bail!("duplicate instance {name} defined in {}", path.display());
                }
                value["instances"][name] = entry.clone();
            }
            Self::Remove(name) => {
                owner(&format!("instances.{name}"))?;
                ensure!(
                    value["instances"]
                        .as_object_mut()
                        .and_then(|m| m.remove(name))
                        .is_some(),
                    "unknown instance"
                );
                for key in ["defaultInstance", "startupInstance"] {
                    ensure!(
                        docs.fields.get(key).and_then(Value::as_str) != Some(name),
                        "instance is referenced by {key} in {}",
                        docs.origins[key].display()
                    );
                }
            }
            Self::Select(key, selection) => {
                owner(key)?;
                if let Some(name) = selection {
                    value[key] = json!(name);
                } else {
                    value.as_object_mut().unwrap().remove(*key);
                }
            }
        }
        Ok(())
    }
}

struct Input {
    text: String,
    metadata: Option<Metadata>,
}

impl Input {
    fn read(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "expected a regular file");
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        Ok(Self {
            text,
            metadata: Some(metadata),
        })
    }

    fn unchanged(&self, path: &Path) -> Result<bool> {
        let Some(before) = &self.metadata else {
            return Ok(!path.try_exists()? && !path.is_symlink());
        };
        let current = Self::read(path)?;
        let after = current.metadata.unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
                return Ok(false);
            }
        }
        Ok(before.modified()? == after.modified()? && self.text == current.text)
    }
}

fn writable(root: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(root)?;
    ensure!(
        meta.is_file() && !meta.permissions().readonly(),
        "read-only or linked config {}",
        root.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "linked config {}", root.display());
    }
    File::options().write(true).open(root)?;
    Ok(())
}

/// Lock a stable sibling across replacement. An implicit first edit publishes
/// with no-clobber semantics so a newly created document always wins.
pub fn commit(
    paths: &[PathBuf],
    root: &Path,
    create: bool,
    change: Change,
    validate: impl Fn(&mut Documents) -> Result<()>,
) -> Result<()> {
    let parent = root
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(parent)?;
    } else {
        writable(root)?;
    }
    let mut lock_path = root.as_os_str().to_owned();
    lock_path.push(".lock");
    let mut options = File::options();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock = options.open(lock_path)?;
    lock.try_lock()
        .with_context(|| format!("config edit busy at {}", root.display()))?;
    let mut inputs = BTreeMap::<PathBuf, Input>::new();
    let mut docs = Documents::read_using(paths, |path| {
        let input = if create && path == root {
            Input {
                text: "{\n  \"version\": 1\n}\n".into(),
                metadata: None,
            }
        } else {
            Input::read(path).with_context(|| format!("reading {}", path.display()))?
        };
        let value = parse(path, &input.text)?;
        inputs.insert(path.into(), input);
        Ok(value)
    })?;
    let source = &inputs
        .get(root)
        .context("edit target is not a loaded root")?
        .text;
    let mut expected = parse(root, source)?;
    let original = expected.clone();
    change.apply(&docs, root, &mut expected)?;
    validate(&mut docs)?;
    if original == expected {
        return Ok(());
    }
    let candidate = rewrite(root, source, &original, &expected, &change)
        .with_context(|| format!("cannot edit {} losslessly", root.display()))?;
    ensure!(
        parse(root, &candidate)? == expected,
        "cannot edit {} losslessly",
        root.display()
    );
    let mut composed = Documents::read_using(paths, |path| {
        if path == root {
            return Ok(expected.clone());
        }
        parse(path, &inputs[path].text)
    })?;
    validate(&mut composed)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(candidate.as_bytes())?;
    tmp.as_file().sync_all()?;
    for (path, input) in inputs {
        ensure!(
            input.unchanged(&path)?,
            "config changed during edit at {}",
            path.display()
        );
    }
    if create {
        tmp.persist_noclobber(root)?;
    } else {
        writable(root)?;
        tmp.persist(root)?;
    }
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn rewrite(
    path: &Path,
    text: &str,
    original: &Value,
    expected: &Value,
    change: &Change,
) -> Result<String> {
    let (nested, key) = match change {
        Change::Select(key, _) => (false, *key),
        Change::Add(name, _) | Change::Remove(name) if original.get("instances").is_some() => {
            (true, name.as_str())
        }
        _ => (false, "instances"),
    };
    let object = if nested {
        &expected["instances"]
    } else {
        expected
    };
    let replacement = object.get(key);
    if matches!(
        path.extension().and_then(|s| s.to_str()),
        Some("yaml" | "yml")
    ) && !text.trim_start().starts_with('{')
    {
        return block_yaml(text, nested, key, replacement, object);
    }
    json_member(text, nested, key, replacement)
}

fn json_member(text: &str, nested: bool, key: &str, replacement: Option<&Value>) -> Result<String> {
    let mut trailing = Vec::new();
    let clean = clean_json(text, |i| trailing.push(i))?;
    // A YAML flow document may resemble JSON while using other syntax.
    serde_json::from_slice::<serde::de::IgnoredAny>(&clean)?;
    let start = next(&clean, 0);
    let start = if nested {
        member(&clean, start, "instances")?
            .context("missing instances")?
            .value
    } else {
        start
    };
    let mut result = text.to_owned();
    if let Some(span) = member(&clean, start, key)? {
        if let Some(value) = replacement {
            result.replace_range(span.value..span.end, &value.to_string());
        } else {
            let after = next(&clean, span.end);
            let (begin, end) = if clean[after] == b',' {
                (span.key, after + 1)
            } else if let Some(comma) = span.previous {
                (comma, span.end)
            } else {
                // A trailing comma was blanked by clean_json.
                (span.key, span.end)
            };
            let mut bytes = result.into_bytes();
            // Leave comments and spacing in place, including comments attached
            // to a neighbouring key. Blank a trailing comma on the last member.
            for i in begin..end {
                if !clean[i].is_ascii_whitespace() {
                    bytes[i] = b' ';
                }
            }
            for comma in trailing {
                if (begin..after).contains(&comma) {
                    bytes[comma] = b' ';
                }
            }
            result = String::from_utf8(bytes)?;
        }
    } else if let Some(value) = replacement {
        let comma = if clean[next(&clean, start + 1)] == b'}' {
            ""
        } else {
            ","
        };
        result.insert_str(start + 1, &format!("\n  {}: {value}{comma}", json!(key)));
    }
    Ok(result)
}

struct Member {
    previous: Option<usize>,
    key: usize,
    value: usize,
    end: usize,
}

fn next(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn member(bytes: &[u8], start: usize, name: &str) -> Result<Option<Member>> {
    let mut key = next(bytes, start + 1);
    let mut previous = None;
    while bytes[key] != b'}' {
        let mut keys = serde_json::Deserializer::from_slice(&bytes[key..]).into_iter::<String>();
        let field = keys.next().context("missing key")??;
        let value = next(bytes, next(bytes, key + keys.byte_offset()) + 1);
        let mut items = serde_json::Deserializer::from_slice(&bytes[value..])
            .into_iter::<serde::de::IgnoredAny>();
        items.next().context("missing value")??;
        let end = value + items.byte_offset();
        if field == name {
            return Ok(Some(Member {
                previous,
                key,
                value,
                end,
            }));
        }
        let comma = next(bytes, end);
        if bytes[comma] != b',' {
            break;
        }
        previous = Some(comma);
        key = next(bytes, comma + 1);
    }
    Ok(None)
}

// Edit ordinary block mappings. JSON values are valid YAML flow values.
// Reject a complex spelling if its boundaries cannot be preserved.
fn block_yaml(
    text: &str,
    nested: bool,
    key: &str,
    replacement: Option<&Value>,
    object: &Value,
) -> Result<String> {
    let mut lines: Vec<_> = text.split_inclusive('\n').map(str::to_owned).collect();
    let significant = |line: &str| !line.trim().is_empty() && !line.trim_start().starts_with('#');
    let indent = |line: &str| line.len() - line.trim_start().len();
    let matches = |line: &str, key: &str| {
        line.split_once(':')
            .is_some_and(|(k, _)| k.trim().trim_matches(['\'', '"']) == key)
    };
    let mut start = 0;
    let mut end = lines.len();
    let mut depth = 0;
    if nested {
        let parent = lines
            .iter()
            .position(|l| indent(l) == 0 && matches(l, "instances"))
            .context("unsupported instances mapping")?;
        start = parent + 1;
        end = (start..lines.len())
            .find(|&i| significant(&lines[i]) && indent(&lines[i]) == 0)
            .unwrap_or(lines.len());
        depth = lines[start..end]
            .iter()
            .find(|l| significant(l))
            .map_or(2, |l| indent(l));
        let (_, rest) = lines[parent].split_once(':').unwrap();
        if rest.trim_start().starts_with('{') {
            let close = rest.rfind('}').context("multiline flow mapping")?;
            ensure!(!rest[..close].contains('#'), "comment inside flow mapping");
            let offset = lines[parent].len() - rest.len();
            let flow = &rest[..=close];
            let updated = if let Some(value) = replacement {
                let mut updated = flow.to_owned();
                let comma = if flow.trim() == "{}" { "" } else { "," };
                updated.insert_str(
                    flow.find('{').unwrap() + 1,
                    &format!("{}: {value}{comma}", json!(key)),
                );
                updated
            } else if object.as_object().unwrap().is_empty() {
                " {}".to_owned()
            } else {
                json_member(flow, false, key, None)?
            };
            lines[parent].replace_range(offset..=offset + close, &updated);
            return Ok(lines.concat());
        }
        if object.as_object().unwrap().is_empty() {
            let at = lines[parent].find(':').unwrap() + 1;
            lines[parent].insert_str(at, " {}");
        }
    }
    if let Some(i) = (start..end).find(|&i| indent(&lines[i]) == depth && matches(&lines[i], key)) {
        let stop = (i + 1..end)
            .find(|&j| significant(&lines[j]) && indent(&lines[j]) <= depth)
            .unwrap_or(end);
        for line in &mut lines[i..stop] {
            if significant(line) {
                let keep = line.find('#').unwrap_or(line.trim_end().len());
                line.replace_range(..keep, "");
            }
        }
        if let Some(value) = replacement {
            lines[i].insert_str(0, &format!("{key}: {value} "));
        }
    } else if let Some(value) = replacement {
        if !nested {
            start = lines
                .iter()
                .position(|l| indent(l) == 0 && matches(l, "version"))
                .context("unsupported YAML root")?;
        }
        lines.insert(
            start,
            format!("{}{}: {value}\n", " ".repeat(depth), json!(key)),
        );
    }
    Ok(lines.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_recheck_other_inputs_even_when_only_the_identity_changes() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root.yaml");
        let child = d.path().join("child.yaml");
        let text = "version: 1\ninclude: [child.yaml]\n";
        fs::write(&root, text).unwrap();
        fs::write(&child, "version: 1").unwrap();
        let change = Change::Add(
            "desk".into(),
            json!({"kind":"embedded","environment":"local"}),
        );
        let result = commit(std::slice::from_ref(&root), &root, false, change, |docs| {
            super::super::instances::Instances::resolve(docs, false)?;
            if docs.fields.contains_key("instances") {
                let tmp = d.path().join("other");
                fs::copy(&child, &tmp)?;
                fs::rename(tmp, &child)?;
            }
            Ok(())
        });
        assert!(result.unwrap_err().to_string().contains("changed"));
        assert_eq!(fs::read_to_string(root).unwrap(), text);
    }

    #[test]
    fn jsonc_removal_preserves_neighbouring_comments() {
        let path = Path::new("root.jsonc");
        for source in [
            r#"{"version":1,"instances":{"a":{}, /* keep */ "b":{},}}"#,
            r#"{"version":1,"instances":{"b":{}, /* keep */ "a":{}}}"#,
            r#"{"version":1,"instances":{"a":{}, /* keep */}}"#,
            r#"{"version":1,"instances":{"a":{"kind":"embedded",}, /* keep */}}"#,
        ] {
            let original = parse(path, source).unwrap();
            let mut expected = original.clone();
            expected["instances"].as_object_mut().unwrap().remove("a");
            let result = rewrite(
                path,
                source,
                &original,
                &expected,
                &Change::Remove("a".into()),
            )
            .unwrap();
            assert!(result.contains("/* keep */"));
            assert_eq!(parse(path, &result).unwrap(), expected);
        }
    }
}
