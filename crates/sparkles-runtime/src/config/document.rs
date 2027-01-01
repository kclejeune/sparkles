//! Decode both syntaxes before domain deserialization. Never insert a key twice.
use anyhow::{Context, Result, bail, ensure};
use serde::de::{self, Deserialize, Deserializer, Visitor};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use yaml_rust2::{
    parser::{Event, Parser},
    scanner::TScalarStyle,
};

#[derive(Default)]
pub struct Documents {
    pub fields: Map<String, Value>,
    pub origins: BTreeMap<String, PathBuf>,
    pub files: Vec<PathBuf>,
}

impl Documents {
    pub fn read(paths: &[PathBuf]) -> Result<Self> {
        Self::read_using(paths, read_value)
    }

    /// Compose an edit candidate with the same parser and limits as on-disk roots.
    pub fn read_using(
        paths: &[PathBuf],
        mut load: impl FnMut(&Path) -> Result<Value>,
    ) -> Result<Self> {
        let mut docs = Self::default();
        for path in paths {
            docs.add(path, &mut Vec::new(), &mut load)?;
        }
        docs.fields.insert("version".into(), json!(1));
        Ok(docs)
    }

    fn add(
        &mut self,
        path: &Path,
        stack: &mut Vec<PathBuf>,
        load: &mut impl FnMut(&Path) -> Result<Value>,
    ) -> Result<()> {
        ensure!(
            !stack.iter().any(|p| p == path) && stack.len() < 64,
            "include cycle or excessive nesting at {}",
            path.display()
        );
        ensure!(self.files.len() < 4096, "too many config files");
        let value = load(path)?;
        let Value::Object(mut fields) = value else {
            bail!("expected object in {}", path.display())
        };
        ensure!(
            fields.remove("version") == Some(json!(1)),
            "expected version 1 in {}",
            path.display()
        );
        ensure!(
            fields.remove("$schema").is_none_or(|v| v.is_string()),
            "invalid $schema in {}",
            path.display()
        );
        let includes = fields
            .remove("include")
            .map(serde_json::from_value::<Vec<PathBuf>>)
            .transpose()
            .with_context(|| format!("invalid include in {}", path.display()))?
            .unwrap_or_default();
        merge_fields(&mut self.fields, &mut self.origins, "", fields, path)?;
        self.files.push(path.into());
        stack.push(path.into());
        for child in includes {
            self.add(
                &path.parent().unwrap_or(Path::new("")).join(child),
                stack,
                load,
            )?;
        }
        stack.pop();
        Ok(())
    }
}

/// Only descend through the containers of these maps. Each named entry
/// belongs to one file, even when the entry is itself an object.
#[doc(hidden)]
pub const NAMED_MAPS: &[&str] = &[
    "instances",
    "models.providers",
    "sources.registries",
    "connections.connections",
    "settings.datasets",
    "settings.defaults.prefixes",
];

fn merge_fields(
    target: &mut Map<String, Value>,
    origins: &mut BTreeMap<String, PathBuf>,
    parent: &str,
    fields: Map<String, Value>,
    path: &Path,
) -> Result<()> {
    let named = NAMED_MAPS.contains(&parent);
    for (key, value) in fields {
        // Dots in entry names are literal. A dotted schema field could otherwise
        // impersonate a nested origin, such as instances.desk.
        ensure!(
            named || !(key.contains('.') || parent.is_empty() && key == "sessions"),
            "unsupported configuration field {key} in {}",
            path.display()
        );
        if parent == "instances" {
            ensure!(
                super::instances::valid_name(&key),
                "invalid or reserved instance name in {}",
                path.display()
            );
        }
        let field = if parent.is_empty() {
            key.clone()
        } else {
            format!("{parent}.{key}")
        };
        let map = NAMED_MAPS.contains(&field.as_str());
        let container = matches!(
            field.as_str(),
            "models" | "sources" | "connections" | "settings" | "settings.defaults"
        );
        if let Some(old) = target.get(&key) {
            ensure!(
                map || (container
                    && old.as_object().is_some_and(|m| !m.is_empty())
                    && value.as_object().is_some_and(|m| !m.is_empty())),
                "conflicting {field} in {} and {}",
                origins[&field].display(),
                path.display()
            );
        }
        if map {
            ensure!(
                value.is_object(),
                "expected {field} object in {}",
                path.display()
            );
        }
        origins.entry(field.clone()).or_insert_with(|| path.into());
        if (map || container)
            && let Value::Object(entries) = value
        {
            let merged = target
                .entry(key)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .unwrap();
            merge_fields(merged, origins, &field, entries, path)?;
        } else {
            target.insert(key, value);
        }
    }
    Ok(())
}

pub fn read_value(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading config {}", path.display()))?;
    parse(path, &text)
}

pub fn parse(path: &Path, text: &str) -> Result<Value> {
    match path.extension().and_then(|s| s.to_str()) {
        Some("yaml" | "yml") => yaml(text),
        _ => jsonc(text),
    }
    .with_context(|| format!("invalid config {}", path.display()))
}

// Blank out comments and trailing commas without moving parser locations or
// joining tokens separated by a comment. Leave string escapes to serde_json.
fn jsonc(text: &str) -> Result<Value> {
    Ok(serde_json::from_slice::<Unique>(&clean_json(text, |_| {})?)?.0)
}

pub(super) fn clean_json(text: &str, mut trailing: impl FnMut(usize)) -> Result<Vec<u8>> {
    let mut bytes = text.as_bytes().to_vec();
    let mut i = 0;
    let mut last = None;
    let mut quoted = false;
    while i < bytes.len() {
        let c = bytes[i];
        if quoted {
            match c {
                b'\\' => i += 1,
                b'"' => quoted = false,
                _ => {}
            }
        } else if c == b'/' && matches!(bytes.get(i + 1), Some(b'/' | b'*')) {
            let block = bytes[i + 1] == b'*';
            bytes[i..i + 2].fill(b' ');
            i += 2;
            loop {
                if block && bytes.get(i..i + 2) == Some(b"*/") {
                    bytes[i..i + 2].fill(b' ');
                    i += 2;
                    break;
                }
                if i == bytes.len() {
                    ensure!(!block, "unterminated comment");
                    break;
                }
                if matches!(bytes[i], b'\r' | b'\n') {
                    if !block {
                        break;
                    }
                } else {
                    bytes[i] = b' ';
                }
                i += 1;
            }
            continue;
        } else if !c.is_ascii_whitespace() {
            if matches!(c, b']' | b'}')
                && let Some((comma, true)) = last
            {
                trailing(comma);
                bytes[comma] = b' ';
            }
            let valid_comma =
                c == b',' && last.is_some_and(|(j, _)| !matches!(bytes[j], b'[' | b'{' | b','));
            last = Some((i, valid_comma));
            quoted = c == b'"';
        }
        i += 1;
    }
    Ok(bytes)
}

struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Json).map(Self)
    }
}
struct Json;
impl<'de> Visitor<'de> for Json {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_map<A: de::MapAccess<'de>>(self, mut m: A) -> Result<Value, A::Error> {
        let mut out = Map::new();
        while let Some(k) = m.next_key::<String>()? {
            if out.contains_key(&k) {
                return Err(de::Error::custom(format_args!("duplicate key {k:?}")));
            }
            out.insert(k, m.next_value::<Unique>()?.0);
        }
        Ok(Value::Object(out))
    }
    fn visit_seq<A: de::SeqAccess<'de>>(self, mut s: A) -> Result<Value, A::Error> {
        let mut v = Vec::new();
        while let Some(Unique(x)) = s.next_element()? {
            v.push(x);
        }
        Ok(Value::Array(v))
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
}

fn yaml(text: &str) -> Result<Value> {
    let mut p = Parser::new_from_str(text);
    ensure!(
        p.next_token()?.0 == Event::StreamStart && p.next_token()?.0 == Event::DocumentStart,
        "expected YAML document"
    );
    let value = node(&mut p, 0)?;
    ensure!(
        p.next_token()?.0 == Event::DocumentEnd && p.next_token()?.0 == Event::StreamEnd,
        "expected exactly one YAML document"
    );
    Ok(value)
}

fn node(p: &mut Parser<std::str::Chars<'_>>, depth: usize) -> Result<Value> {
    ensure!(depth < 128, "YAML nesting limit");
    match p.next_token()?.0 {
        Event::MappingStart(0, None) => {
            let mut out = Map::new();
            while p.peek()?.0 != Event::MappingEnd {
                let Value::String(key) = node(p, depth + 1)? else {
                    bail!("expected string key")
                };
                ensure!(!out.contains_key(&key), "duplicate key {key:?}");
                out.insert(key, node(p, depth + 1)?);
            }
            p.next_token()?;
            Ok(Value::Object(out))
        }
        Event::SequenceStart(0, None) => {
            let mut out = Vec::new();
            while p.peek()?.0 != Event::SequenceEnd {
                out.push(node(p, depth + 1)?);
            }
            p.next_token()?;
            Ok(Value::Array(out))
        }
        Event::Scalar(s, TScalarStyle::Plain, 0, None) => scalar(s),
        Event::Scalar(s, _, 0, None) => Ok(s.into()),
        _ => bail!("YAML anchors, aliases and tags are unsupported"),
    }
}

// YAML 1.2 core. Only an explicit 0o prefix denotes octal.
fn scalar(s: String) -> Result<Value> {
    match s.as_str() {
        "" | "~" | "null" | "Null" | "NULL" => return Ok(Value::Null),
        "true" | "True" | "TRUE" => return Ok(true.into()),
        "false" | "False" | "FALSE" => return Ok(false.into()),
        ".nan" | ".NaN" | ".NAN" => bail!("non-finite number"),
        _ => {}
    }
    for (prefix, radix) in [("0o", 8), ("0x", 16)] {
        if let Some(n) = s.strip_prefix(prefix)
            && !n.is_empty()
            && n.chars().all(|c| c.is_digit(radix))
        {
            return Ok(u64::from_str_radix(n, radix)?.into());
        }
    }
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(&s);
    ensure!(
        !matches!(unsigned, ".inf" | ".Inf" | ".INF"),
        "non-finite number"
    );
    if !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit()) {
        return if s.starts_with('-') {
            Ok(s.parse::<i64>()?.into())
        } else {
            Ok(s.parse::<u64>()?.into())
        };
    }
    if unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && let Ok(v) = s.parse::<f64>()
    {
        ensure!(v.is_finite(), "non-finite number");
        return Ok(v.into());
    }
    Ok(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jsonc_strict() {
        let v = jsonc(
            r#"{// comment
        "url":"https://x/* */", "array":[1,/*comment*/],}"#,
        )
        .unwrap();
        assert_eq!(v, json!({"url":"https://x/* */","array":[1]}));
        for bad in [
            r#"{"a":[{"x":1,"\u0078":2}]}"#,
            "/*",
            "[,]",
            "[1,,]",
            "{,}",
            "1/* */2",
        ] {
            assert!(jsonc(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn yaml_strict() {
        assert_eq!(
            yaml("[0440, no, TRUE, 0o10, 0x10, '0440', ~]").unwrap(),
            json!([440, "no", true, 8, 16, "0440", null])
        );
        for bad in [
            "a: {x: 1, x: 2}",
            "a: &id x",
            "a: *id",
            "a: !custom 1",
            "a: &id [x]",
            "---\na: b\n---\n{}",
            "a: .NaN",
        ] {
            assert!(yaml(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn duplicate_names_in_one_file_identify_the_file_and_decoded_key() {
        for (file, input) in [
            ("a.yaml", "models: {providers: {same: {}, same: {}}}"),
            (
                "b.jsonc",
                r#"{"models":{"providers":{"same":{},"sa\u006de":{}}}}"#,
            ),
        ] {
            let error = parse(Path::new(file), input).unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains(file) && message.contains("same"),
                "{message}"
            );
        }
    }
    #[test]
    fn composition() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join("a.yml");
        let b = d.path().join("b.jsonc");
        let c = d.path().join("c.json");
        let read = || Documents::read(std::slice::from_ref(&a));
        std::fs::write(&a, "version: 1\ninclude: [b.jsonc]\nserver: {}").unwrap();
        assert!(read().is_err());
        std::fs::write(&b, r#"{"version":1,"include":["a.yml"]}"#).unwrap();
        assert!(read().err().unwrap().to_string().contains("cycle"));
        std::fs::write(&b, r#"{"version":1,"settings":{},}"#).unwrap();
        assert_eq!(read().unwrap().origins["settings"], b);
        std::fs::write(&c, r#"{"version":1,"settings":{}}"#).unwrap();
        let e = Documents::read(&[a, c]).err().unwrap().to_string();
        assert!(e.contains("b.jsonc") && e.contains("c.json"));
    }
}
