//! The `backup` settings kind of a dataset (spec C21 §5.4): after how many consecutive
//! failed refreshes of a repository that backs the dataset up the event
//! `repository.refresh.failed` is sent, kept in `<db>/backup.json`.

use crate::settings::{Providers, Typed};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// The file in a dataset's directory that keeps the runtime layer.
pub const BACKUP_FILE: &str = "backup.json";

/// The kind's top-level members.
pub const MEMBERS: &[&str] = &["refresh"];

/// The largest `refresh.notifyAfterFailures`.
pub const MAX_NOTIFY_AFTER_FAILURES: u32 = 1000;

/// What a dataset sets about the backups of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct BackupSettings {
    #[serde(
        default,
        deserialize_with = "object",
        skip_serializing_if = "Option::is_none"
    )]
    pub refresh: Option<RefreshSettings>,
}

/// Read a member that is an object. A derived struct would also take an array of its
/// members in order, which the published schema refuses.
fn object<'de, D: Deserializer<'de>>(d: D) -> Result<Option<RefreshSettings>, D::Error> {
    match Value::deserialize(d)? {
        Value::Null => Ok(None),
        v @ Value::Object(_) => RefreshSettings::deserialize(v)
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Err(serde::de::Error::custom("refresh: an object")),
    }
}

/// The background refresh of the repositories the dataset is backed up into.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RefreshSettings {
    /// the consecutive failures of one repository after which it is reported; without
    /// it none is
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_after_failures: Option<u32>,
}

impl BackupSettings {
    /// `refresh.notifyAfterFailures`, if the dataset sets it.
    pub fn notify_after_failures(&self) -> Option<u32> {
        self.refresh.as_ref()?.notify_after_failures
    }
}

impl Typed for BackupSettings {
    fn validate(&self, _: Providers) -> Result<(), String> {
        match self.notify_after_failures() {
            Some(n) if !(1..=MAX_NOTIFY_AFTER_FAILURES).contains(&n) => Err(format!(
                "refresh.notifyAfterFailures is a whole number from 1 to {MAX_NOTIFY_AFTER_FAILURES}"
            )),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check(v: Value) -> Result<(), String> {
        let s: BackupSettings = serde_json::from_value(v).map_err(|e| e.to_string())?;
        s.validate(Providers::Unchecked)
    }

    #[test]
    fn the_threshold_is_unset_by_default_and_bounded() {
        assert_eq!(
            serde_json::to_value(BackupSettings::default()).unwrap(),
            json!({})
        );
        for good in [
            json!({}),
            json!({"refresh": {}}),
            json!({"refresh": {"notifyAfterFailures": 1}}),
            json!({"refresh": {"notifyAfterFailures": 1000}}),
        ] {
            assert_eq!(check(good.clone()), Ok(()), "{good}");
        }
        for bad in [
            json!({"refresh": {"notifyAfterFailures": 0}}),
            json!({"refresh": {"notifyAfterFailures": 1001}}),
            json!({"refresh": {"notifyAfterFailures": -1}}),
            json!({"refresh": {"notifyAfterFailures": 1.5}}),
            json!({"refresh": {"notifyAfterFailures": "3"}}),
            json!({"refresh": {"after": 3}}),
            json!({"refresh": [3]}),
            json!({"refresh": []}),
            json!({"refresh": 3}),
            json!({"repository": "local"}),
        ] {
            assert!(check(bad.clone()).is_err(), "{bad}");
        }
    }
}
