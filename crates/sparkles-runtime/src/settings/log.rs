//! The settings history of a dataset (spec F06): every change to its runtime settings,
//! with the time, the author and the old and new values of the fields that changed.
//!
//! Settings are not commits, so the changes are kept beside them in
//! `settings-log.jsonl` in the dataset's directory. The first line is a header with the
//! format version and every other line is one change. The file keeps the newest
//! [`MAX_ENTRIES`] changes in at most [`MAX_BYTES`]. A file of a newer format is neither
//! read nor written, and a settings change that it would have to record is refused before
//! it is applied.
//!
//! A change is recorded once it is stored and in force, and the history is a best-effort
//! record of it. Entries are synced as they are appended, so an entry that was written
//! survives a crash. When the write fails, the change stays in force, the failure is
//! logged, the file goes back to the entries it had and the change is missing from the
//! history. A crash between the two leaves the change out in the same way, without a log
//! message.
//!
//! The changes that the settings file of `serve --settings` makes are not recorded: its
//! layers belong to the operator, who keeps that file.

use super::LOG_LOCK;
use super::merge::path_string;
use crate::state::{AppState, Dataset};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;

pub const FILE: &str = "settings-log.jsonl";

/// The changes a log keeps.
pub const MAX_ENTRIES: usize = 1_000;
/// The largest file. A change that would pass it drops the oldest ones, down to half of
/// it so that most appends only append.
pub const MAX_BYTES: u64 = 16 << 20;
/// The fields one change lists, the bytes their paths take together, and the bytes of
/// JSON that their values do.
const MAX_FIELDS: usize = 256;
const MAX_KEY_BYTES: usize = 64 << 10;
const MAX_VALUE_BYTES: usize = 64 << 10;

/// What stands for a value that may be a secret.
pub const REDACTED: &str = "[redacted]";

/// One field that a change set, changed or removed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    /// The field's path, as the `field` parameter of a settings `DELETE` takes it. The
    /// user information of a URL in a member's name is redacted, as in a value.
    pub key: String,
    /// absent when the layer did not set the field
    #[serde(default, skip_serializing_if = "Option::is_none", with = "present")]
    pub old: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "present")]
    pub new: Option<Value>,
    /// a value was left out for its size
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omitted: bool,
}

/// `null` as a value, and not as an absent one: a runtime layer stores `null` to remove
/// a declared member.
mod present {
    use super::Value;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<Value>, s: S) -> Result<S::Ok, S::Error> {
        v.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
        Value::deserialize(d).map(Some)
    }
}

/// One recorded change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// RFC 3339
    pub time: String,
    pub author: String,
    /// the layer that changed: `runtime`
    pub layer: String,
    pub kind: String,
    pub changes: Vec<Field>,
    /// the fields past the most that one change lists
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more_changes: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// A log as it is read.
#[derive(Debug, Default)]
pub struct Log {
    /// oldest first
    pub entries: Vec<Entry>,
    /// lines that are not a change, which a damaged file has
    pub damaged: usize,
}

/// Whether a member's name says that its value is a secret. Dataset settings name keys
/// by reference and refuse the members that would hold one, so this guards values of
/// kinds to come and of files edited by hand.
fn names_secret(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    [
        "password",
        "passphrase",
        "secret",
        "secrets",
        "token",
        "apikey",
        "accesskey",
        "privatekey",
        "credential",
        "credentials",
        "authorization",
    ]
    .iter()
    .any(|s| name.ends_with(s))
}

/// The value with its secrets replaced: the members named as secrets, and the user
/// information of URLs, in values and in the names of members.
fn redacted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut names = Names::default();
            Value::Object(
                m.iter()
                    .map(|(k, v)| {
                        let v = match names_secret(k) && !v.is_null() {
                            true => Value::String(REDACTED.into()),
                            false => redacted(v),
                        };
                        (names.shown(k), v)
                    })
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.iter().map(redacted).collect()),
        Value::String(s) => Value::String(without_user_info(s)),
        v => v.clone(),
    }
}

/// The names of one object's members as they are shown. A settings map can take any name,
/// so a name can be a URL with user information.
#[derive(Default)]
struct Names(BTreeSet<String>);

impl Names {
    /// The name without user information. Two names that differ only in it stay apart by
    /// a number.
    fn shown(&mut self, name: &str) -> String {
        let shown = without_user_info(name);
        let mut unique = shown.clone();
        let mut n = 1;
        while !self.0.insert(unique.clone()) {
            n += 1;
            unique = format!("{shown} ({n})");
        }
        unique
    }
}

/// Every `scheme://user:password@host` with the part before the `@` replaced.
fn without_user_info(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("://") {
        let (scheme, after) = rest.split_at(i + 3);
        out.push_str(scheme);
        let authority = after.find(['/', '?', '#']).unwrap_or(after.len());
        rest = match after[..authority].rfind('@') {
            Some(at) => {
                out.push_str(REDACTED);
                &after[at..]
            }
            None => after,
        };
    }
    out.push_str(rest);
    out
}

/// The fields in which two layers differ, with their paths and values redacted: the
/// members that one side lacks or that differ, without descending into a member that only one has.
fn differences(old: &Value, new: &Value) -> (Vec<Field>, usize) {
    fn walk(
        old: Option<&Value>,
        new: Option<&Value>,
        secret: bool,
        path: &mut Vec<String>,
        out: &mut Vec<Field>,
    ) {
        match (old, new) {
            (Some(Value::Object(a)), Some(Value::Object(b))) => {
                let names: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
                let mut shown = Names::default();
                for name in names {
                    path.push(shown.shown(name));
                    let secret = secret || names_secret(name);
                    walk(a.get(name), b.get(name), secret, path, out);
                    path.pop();
                }
            }
            (a, b) if a != b => {
                let shown = |v: &Value| match secret && !v.is_null() {
                    true => Value::String(REDACTED.into()),
                    false => redacted(v),
                };
                out.push(Field {
                    key: path_string(path),
                    old: a.map(shown),
                    new: b.map(shown),
                    omitted: false,
                });
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(Some(old), Some(new), false, &mut Vec::new(), &mut out);
    let all = out.len();
    let mut keys = MAX_KEY_BYTES;
    out.truncate(MAX_FIELDS);
    out.retain(|f| {
        let fits = f.key.len() <= keys;
        if fits {
            keys -= f.key.len();
        }
        fits
    });
    let more = all - out.len();
    let mut left = MAX_VALUE_BYTES;
    for f in &mut out {
        let size: usize = [&f.old, &f.new]
            .into_iter()
            .flatten()
            .map(|v| v.to_string().len())
            .sum();
        if size > left {
            (f.old, f.new, f.omitted) = (None, None, true);
        } else {
            left -= size;
        }
    }
    (out, more)
}

fn parse(text: &str) -> anyhow::Result<Log> {
    let mut log = Log::default();
    // a line without its end was cut off while it was written
    let whole = text.rfind('\n').map_or("", |i| &text[..i]);
    let mut lines = whole.lines();
    let header: Value = lines
        .next()
        .and_then(|l| serde_json::from_str(l).ok())
        // unlike a settings file, a log never had a format without a number
        .filter(|v: &Value| v["format"].as_u64().is_some_and(|n| n > 0))
        .with_context(|| format!("{FILE} does not start with its format"))?;
    sparkles::formats::check_settings(FILE, &header)?;
    for line in lines {
        match serde_json::from_str(line) {
            Ok(e) => log.entries.push(e),
            Err(_) => log.damaged += 1,
        }
    }
    Ok(log)
}

fn read_path(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read(path) {
        // the entry being written when the power failed may end anywhere
        Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {FILE}")),
    }
}

fn header() -> Value {
    let mut v = json!({});
    sparkles::formats::stamp_settings(FILE, &mut v);
    v
}

/// Replace the file with a header and `entries`.
fn rewrite(path: &Path, entries: &[Entry]) -> anyhow::Result<()> {
    let mut text = format!("{}\n", header());
    for e in entries {
        text.push_str(&serde_json::to_string(e)?);
        text.push('\n');
    }
    sparkles::fsutil::write_atomic(path, text.as_bytes()).with_context(|| format!("writing {FILE}"))
}

fn append_path(path: &Path, entry: &Entry) -> anyhow::Result<()> {
    let Some(text) = read_path(path)? else {
        return rewrite(path, std::slice::from_ref(entry));
    };
    let mut log = parse(&text)?;
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    let fits = (text.len() + line.len()) as u64 <= MAX_BYTES;
    if log.entries.len() < MAX_ENTRIES && fits && text.ends_with('\n') {
        let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
        return f
            .write_all(line.as_bytes())
            .and_then(|()| f.sync_data())
            .map_err(|e| {
                // The entry is reported as missing, so do not leave a part of it, or an
                // entry that a crash may still lose.
                if let Err(undo) = f.set_len(text.len() as u64) {
                    tracing::warn!(target: "sparkles::settings", "{FILE} was not restored: {undo}");
                }
                e.into()
            });
    }
    log.entries.push(entry.clone());
    keep_newest(
        &mut log.entries,
        if fits { MAX_BYTES } else { MAX_BYTES / 2 },
    )?;
    rewrite(path, &log.entries)
}

/// Drop the oldest entries past [`MAX_ENTRIES`] or `bytes` of text, but never the last.
fn keep_newest(entries: &mut Vec<Entry>, bytes: u64) -> anyhow::Result<()> {
    let mut size = header().to_string().len() as u64 + 1;
    let mut keep = 0;
    for e in entries.iter().rev().take(MAX_ENTRIES) {
        size += serde_json::to_string(e)?.len() as u64 + 1;
        if keep > 0 && size > bytes {
            break;
        }
        keep += 1;
    }
    entries.drain(..entries.len() - keep);
    Ok(())
}

/// The log of a dataset. A branch shows its main dataset's, whose settings it has.
pub fn read(st: &AppState, ds: &Dataset) -> anyhow::Result<Log> {
    let main = ds.main();
    let ds = main.as_deref().unwrap_or(ds);
    let mut log = match ds.store.root() {
        Some(root) => match read_path(&root.join(FILE))? {
            Some(text) => parse(&text).with_context(|| format!("{FILE} of {}", ds.name))?,
            None => Log::default(),
        },
        None => Log {
            entries: match crate::assist::read_file(st, ds, FILE)? {
                Some(v) => serde_json::from_value(v)?,
                None => Vec::new(),
            },
            damaged: 0,
        },
    };
    let extra = log.entries.len().saturating_sub(MAX_ENTRIES);
    log.entries.drain(..extra);
    Ok(log)
}

/// Refuse a change that the dataset's log could not record, because a newer release
/// wrote the file or it is damaged. Call it before the change is stored.
pub(super) fn check(ds: &Dataset) -> sparkles::Result<()> {
    let main = ds.main();
    let ds = main.as_deref().unwrap_or(ds);
    let Some(root) = ds.store.root() else {
        return Ok(());
    };
    let mut head = String::new();
    match std::fs::File::open(root.join(FILE)) {
        Ok(f) => BufReader::new(f.take(4096)).read_line(&mut head)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    match parse(&head) {
        Ok(_) => Ok(()),
        Err(e) => Err(match e.downcast::<sparkles::Error>() {
            Ok(e) => e,
            Err(e) => sparkles::Error::Corrupt(format!("{e:#} of {}", ds.name)),
        }),
    }
}

/// Record a change of `kind`'s runtime layer from `old` to `new`, which is stored
/// already. A log that cannot be written is reported and leaves the change in force and
/// out of the history (see the module documentation).
pub(super) fn record(
    st: &AppState,
    ds: &Dataset,
    kind: &str,
    old: &Value,
    new: &Value,
    author: &str,
) {
    let (changes, more_changes) = differences(old, new);
    if changes.is_empty() {
        return;
    }
    let main = ds.main();
    let ds = main.as_deref().unwrap_or(ds);
    let entry = Entry {
        time: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        author: author.to_string(),
        layer: "runtime".into(),
        kind: kind.to_string(),
        changes,
        more_changes,
    };
    // The writes of two kinds hold different locks.
    let lock = st.settings.lock_of(Some(ds.name.clone()), LOG_LOCK);
    let _guard = lock.lock();
    let written = match ds.store.root() {
        Some(root) => append_path(&root.join(FILE), &entry),
        None => (|| {
            let mut entries: Vec<Entry> = match crate::assist::read_file(st, ds, FILE)? {
                Some(v) => serde_json::from_value(v)?,
                None => Vec::new(),
            };
            entries.push(entry);
            keep_newest(&mut entries, MAX_BYTES)?;
            crate::assist::write_file(st, ds, FILE, &serde_json::to_value(entries)?)
        })(),
    };
    if let Err(e) = written {
        tracing::error!(
            target: "sparkles::settings",
            dataset = %ds.name,
            kind,
            "a settings change is in force but not in the settings history: {e:#}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: usize) -> Entry {
        Entry {
            time: "2026-01-01T00:00:00.000Z".into(),
            author: format!("user:{n}"),
            layer: "runtime".into(),
            kind: "assistant".into(),
            changes: vec![Field {
                key: "historyDays".into(),
                old: None,
                new: Some(json!(n)),
                omitted: false,
            }],
            more_changes: 0,
        }
    }

    #[test]
    fn differences_name_the_fields_and_keep_removals() {
        let (d, more) = differences(
            &json!({"a": 1, "b": {"c": 2, "d": 3}, "e": null}),
            &json!({"b": {"c": 4, "d": 3}, "e": "x", "f": null}),
        );
        assert_eq!(more, 0);
        assert_eq!(
            serde_json::to_value(d).unwrap(),
            json!([
                {"key": "a", "old": 1},
                {"key": "b.c", "old": 2, "new": 4},
                {"key": "e", "old": null, "new": "x"},
                {"key": "f", "new": null},
            ])
        );
    }

    #[test]
    fn a_null_value_survives_a_round_trip() {
        let f: Field = serde_json::from_value(json!({"key": "f", "new": null})).unwrap();
        assert_eq!((f.old, f.new), (None, Some(Value::Null)));
    }

    #[test]
    fn secrets_are_redacted() {
        let (d, _) = differences(
            &json!({}),
            &json!({
                "client_secret": "s3cret",
                "nested": {"apiKey": "k3y", "accessToken": "t0ken", "maxTokens": 5},
                "url": "https://me:pa55@example.org/x?y=@z",
                "list": [{"password": "pa55"}],
            }),
        );
        let text = serde_json::to_string(&d).unwrap();
        for secret in ["s3cret", "k3y", "t0ken", "pa55"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(text.contains(r#""maxTokens":5"#), "{text}");
        assert!(
            text.contains("https://[redacted]@example.org/x?y=@z"),
            "{text}"
        );
        // everything below a member named as a secret is one
        let (d, _) = differences(
            &json!({"credentials": {"user": "old"}}),
            &json!({"credentials": {"user": "new"}}),
        );
        assert_eq!(
            (d[0].key.as_str(), &d[0].old, &d[0].new),
            (
                "credentials.user",
                &Some(json!(REDACTED)),
                &Some(json!(REDACTED))
            )
        );
    }

    #[test]
    fn large_changes_are_bounded() {
        let many: serde_json::Map<String, Value> = (0..MAX_FIELDS + 7)
            .map(|i| (format!("p{i:04}"), json!("x".repeat(1000))))
            .collect();
        let (d, more) = differences(&json!({}), &Value::Object(many));
        assert_eq!((d.len(), more), (MAX_FIELDS, 7));
        assert!(!d[0].omitted && d[MAX_FIELDS - 1].omitted);
        assert!(serde_json::to_string(&d).unwrap().len() < 2 * MAX_VALUE_BYTES);
    }

    #[test]
    fn user_information_is_redacted_in_names() {
        let (d, _) = differences(
            &json!({"agents": {"https://me:0ld@a.example/x": {"model": "m"}}}),
            &json!({
                "agents": {
                    "https://me:0ld@a.example/x": {"model": "n"},
                    "https://me:n3w@a.example/x": {"https://u:pa55@b.example": 1},
                },
                "note": "from https://a.example/ to ftp://u:pa55@c.example",
            }),
        );
        let text = serde_json::to_string(&d).unwrap();
        for secret in ["0ld", "n3w", "pa55"] {
            assert!(!text.contains(secret), "{text}");
        }
        let keys: Vec<_> = d.iter().map(|f| f.key.as_str()).collect();
        // the two agents stay apart
        assert_eq!(
            keys,
            [
                r"agents.https://[redacted]@a\.example/x.model",
                r"agents.https://[redacted]@a\.example/x (2)",
                "note"
            ]
        );
        assert_eq!(d[1].new, Some(json!({"https://[redacted]@b.example": 1})));
        assert_eq!(
            d[2].new,
            Some(json!(
                "from https://a.example/ to ftp://[redacted]@c.example"
            ))
        );
        // two members of one value that differ only in their user information
        assert_eq!(
            redacted(&json!({"a://1@h": 1, "a://2@h": 2})),
            json!({"a://[redacted]@h": 1, "a://[redacted]@h (2)": 2})
        );
    }

    #[test]
    fn long_field_paths_are_bounded() {
        let many: serde_json::Map<String, Value> = (0..100)
            .map(|i| (format!("{i:03}{}", "k".repeat(4000)), json!(i)))
            .collect();
        let (d, more) = differences(&json!({}), &Value::Object(many));
        assert_eq!((d.len(), more), (16, 84));
    }

    #[test]
    fn the_file_keeps_the_newest_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let old: Vec<Entry> = (0..MAX_ENTRIES - 1).map(entry).collect();
        rewrite(&path, &old).unwrap();
        let lines = |p: &Path| std::fs::read_to_string(p).unwrap().lines().count();
        for n in 5000..5003 {
            append_path(&path, &entry(n)).unwrap();
            assert_eq!(lines(&path), 1 + MAX_ENTRIES);
        }
        let log = parse(&read_path(&path).unwrap().unwrap()).unwrap();
        assert_eq!(log.entries.last(), Some(&entry(5002)));
        assert_eq!(log.entries[MAX_ENTRIES - 2], entry(5001));
        assert_eq!(log.entries[0], entry(2));
    }

    #[test]
    fn the_file_stays_within_its_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let large = |n: usize| {
            let mut e = entry(n);
            e.changes[0].new = Some(json!("x".repeat(60 << 10)));
            e
        };
        let one = serde_json::to_string(&large(100)).unwrap().len() as u64 + 1;
        let full = (MAX_BYTES / one) as usize - 1;
        let old: Vec<Entry> = (100..100 + full).map(large).collect();
        rewrite(&path, &old).unwrap();
        let size = |p: &Path| std::fs::metadata(p).unwrap().len();
        let mut halved = false;
        for n in 500..503 {
            append_path(&path, &large(n)).unwrap();
            assert!(size(&path) <= MAX_BYTES, "{}", size(&path));
            halved |= size(&path) <= MAX_BYTES / 2;
            let log = parse(&read_path(&path).unwrap().unwrap()).unwrap();
            assert_eq!(log.entries.last(), Some(&large(n)));
        }
        assert!(halved);
    }

    #[test]
    fn a_torn_end_is_dropped_and_a_damaged_line_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        append_path(&path, &entry(1)).unwrap();
        append_path(&path, &entry(2)).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 9);
        std::fs::write(&path, &bytes).unwrap();
        append_path(&path, &entry(3)).unwrap();
        let log = parse(&read_path(&path).unwrap().unwrap()).unwrap();
        assert_eq!(log.entries, [entry(1), entry(3)]);
        assert_eq!(log.damaged, 0);
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replacen("\"author\"", "\"auth", 1);
        std::fs::write(&path, text).unwrap();
        let log = parse(&read_path(&path).unwrap().unwrap()).unwrap();
        assert_eq!((log.entries, log.damaged), (vec![entry(3)], 1));
    }

    #[test]
    fn an_unknown_format_is_refused_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        for text in [
            "{\"format\":2}\n{\"new\":1}\n",
            "",
            "{\"time\":\"x\"}\n",
            "{\"format\":null}\n",
            "{\"format\":0}\n",
            "{\"format\":-1}\n",
            "{\"format\":1.0}\n",
            "{\"format\":\"1\"}\n",
            "[1]\n",
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(parse(text).is_err(), "{text:?}");
            assert!(append_path(&path, &entry(1)).is_err(), "{text:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }
}
