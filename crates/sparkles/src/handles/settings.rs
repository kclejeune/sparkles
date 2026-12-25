//! The dataset's settings. Each has `get`, `set` and `reset`, which match `GET`, `PUT`
//! and `DELETE` on its route: `set` stores a new value in the dataset's file and applies
//! it at once, and `reset` removes the file so the defaults apply again.

use crate::Dataset;
use crate::error::Result;
use crate::history::{CatalogHorizon, HistoryStatus, Retention, Schedule};
use crate::sparql::AggregateErrors;
use crate::sparql::describe::{DescribeMode, DescribeOptions};
use crate::store::{
    ChangeLogSettings, ChangeLogStatus, CompactionMeasures, CompactionSettings, IndexSettings,
    QuotaStatus, ServiceCacheSettings, ServiceCacheStatus,
};
use crate::store::{CompactionPolicy, Trigger};
use serde::Serialize;

/// The dataset's settings (from [`Dataset::settings`]).
#[derive(Clone)]
pub struct Settings {
    pub(crate) ds: Dataset,
}

impl Settings {
    /// The vocabulary codec and predicate patterns for future generation builds.
    pub fn index(&self) -> IndexSetting {
        IndexSetting {
            ds: self.ds.clone(),
        }
    }

    /// Automatic compaction (`compaction.json`).
    pub fn compaction(&self) -> CompactionSetting {
        CompactionSetting {
            ds: self.ds.clone(),
        }
    }

    /// How DESCRIBE describes a resource (`describe.json`).
    pub fn describe(&self) -> DescribeSetting {
        DescribeSetting {
            ds: self.ds.clone(),
        }
    }

    /// How aggregates treat errors and values that are not strings
    /// (`aggregate-errors.json`).
    pub fn aggregate_errors(&self) -> AggregateErrorsSetting {
        AggregateErrorsSetting {
            ds: self.ds.clone(),
        }
    }

    /// The cache of remote SERVICE results: its disk tier and time to live
    /// (`service-cache.json`).
    pub fn service_cache(&self) -> ServiceCacheSetting {
        ServiceCacheSetting {
            ds: self.ds.clone(),
        }
    }

    /// The storage quota (`quota.json`).
    pub fn quota(&self) -> QuotaSetting {
        QuotaSetting {
            ds: self.ds.clone(),
        }
    }

    /// The retention window, the snapshot schedules and the catalog horizon.
    pub fn retention(&self) -> RetentionSetting {
        RetentionSetting {
            ds: self.ds.clone(),
        }
    }

    /// The change log (`changelog.json`).
    pub fn change_log(&self) -> ChangeLogSetting {
        ChangeLogSetting {
            ds: self.ds.clone(),
        }
    }
}

/// The build settings shared by a dataset and its branches.
#[derive(Clone)]
pub struct IndexSetting {
    ds: Dataset,
}

impl IndexSetting {
    /// Choices for the next build under the current policy.
    pub fn get(&self) -> IndexSettings {
        self.ds.store().index_settings()
    }

    /// The dataset's own overrides, with inherited fields absent.
    pub fn layer(&self) -> IndexSettings {
        self.ds.store().index_settings_layer()
    }

    /// Replace the dataset's overrides. Use the main dataset to edit them.
    pub fn set(&self, settings: IndexSettings) -> Result<()> {
        self.ds.store().set_index_settings(settings)
    }

    /// Remove the dataset's overrides.
    pub fn reset(&self) -> Result<()> {
        self.set(IndexSettings::default())
    }
}

/// The dataset's own compaction settings. Unset ones follow the caller's base policy
/// (`serve --auto-compact-*`).
#[derive(Clone)]
pub struct CompactionSetting {
    ds: Dataset,
}

impl CompactionSetting {
    pub fn get(&self) -> CompactionSettings {
        self.ds.store().compaction_settings()
    }

    pub fn set(&self, s: CompactionSettings) -> Result<()> {
        self.ds.store().set_compaction_settings(Some(s))
    }

    pub fn reset(&self) -> Result<()> {
        self.ds.store().set_compaction_settings(None)
    }

    /// What a compaction policy looks at, measured now.
    pub fn measures(&self) -> CompactionMeasures {
        self.ds.store().compaction_measures()
    }

    /// The policy in force: `base`, the caller's policy (`serve --auto-compact-*`), with
    /// the dataset's own settings applied.
    pub fn effective(&self, base: &CompactionPolicy) -> CompactionPolicy {
        base.with(&self.get())
    }

    /// The policy in force over `base`, what it measures now, and whether a compaction
    /// is due.
    pub fn status(&self, base: &CompactionPolicy) -> CompactionStatus {
        let own = self.get();
        let policy = base.with(&own);
        let m = self.measures();
        let trigger = policy.verdict(&m);
        let state = if !policy.enabled {
            CompactionState::Off
        } else if m.compacting {
            CompactionState::Running
        } else if trigger.is_some() {
            CompactionState::Due
        } else {
            CompactionState::Idle
        };
        CompactionStatus {
            enabled: policy.enabled,
            state,
            measures: CompactionReadings {
                threshold: policy.effective_threshold(&m),
                generation: m.generation,
                base_quads: m.base_quads,
                delta_quads: m.delta_quads,
                delta_bytes: m.delta_bytes,
                wal_bytes: m.wal_bytes,
                idle_seconds: m.idle_ms.map(|v| v / 1000),
                oldest_change_seconds: m.oldest_change_ms.map(|v| v / 1000),
            },
            policy,
            own,
            trigger,
        }
    }
}

/// Where automatic compaction of a dataset stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum CompactionState {
    /// the policy is off
    Off,
    /// a compaction is running
    Running,
    /// the policy's verdict is that a compaction is due
    Due,
    /// nothing is due
    Idle,
}

/// A dataset's automatic compaction as `GET /$/compaction/{ds}` reports it, without the
/// server's scheduler state: the policy in force, the dataset's own settings, the
/// measures and the verdict.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CompactionStatus {
    /// whether the policy in force is enabled
    pub enabled: bool,
    pub policy: CompactionPolicy,
    pub own: CompactionSettings,
    pub state: CompactionState,
    pub measures: CompactionReadings,
    /// the first trigger that fires, whether or not the policy is enabled; its detail
    /// in JSON
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "trigger_detail"
    )]
    pub trigger: Option<Trigger>,
}

fn trigger_detail<S: serde::Serializer>(
    t: &Option<Trigger>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    match t {
        Some(t) => s.serialize_str(&t.detail),
        None => s.serialize_none(),
    }
}

/// The measures of a [`CompactionStatus`], in seconds, with the delta size at which the
/// policy's relative trigger fires.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CompactionReadings {
    pub generation: String,
    pub base_quads: u64,
    pub delta_quads: u64,
    pub delta_bytes: u64,
    pub wal_bytes: u64,
    pub idle_seconds: Option<u64>,
    pub oldest_change_seconds: Option<u64>,
    pub threshold: u64,
}

/// How DESCRIBE describes a resource.
#[derive(Clone)]
pub struct DescribeSetting {
    ds: Dataset,
}

impl DescribeSetting {
    pub fn get(&self) -> DescribeOptions {
        self.ds.store().describe_settings()
    }

    pub fn set(&self, o: DescribeOptions) -> Result<()> {
        if let Some(stored) = self.ds.stored_describe(&o.mode) {
            stored.resolve()?;
        }
        self.ds.store().set_describe_settings(Some(o))
    }

    pub fn reset(&self) -> Result<()> {
        self.ds.store().set_describe_settings(None)
    }

    /// The setting as `GET /$/describe/{ds}` reports it.
    pub fn status(&self) -> DescribeStatus {
        DescribeStatus::of(&self.get())
    }
}

/// The dataset's setting for its cache of remote SERVICE results (see
/// [`ServiceCacheSettings`]). Unset members follow the store's options, which are the
/// server's `--service-cache-disk-mb` and `--service-cache-ttl`.
#[derive(Clone)]
pub struct ServiceCacheSetting {
    ds: Dataset,
}

impl ServiceCacheSetting {
    pub fn get(&self) -> Result<ServiceCacheSettings> {
        self.ds.store().service_cache_settings()
    }

    /// Replace the setting. It applies at once, and turning `disk` off removes the
    /// files.
    pub fn set(&self, s: ServiceCacheSettings) -> Result<()> {
        self.ds.store().set_service_cache_settings(Some(s))
    }

    pub fn reset(&self) -> Result<()> {
        self.ds.store().set_service_cache_settings(None)
    }

    /// The setting with the defaults applied, and what the disk tier holds.
    pub fn status(&self) -> Result<ServiceCacheStatus> {
        self.ds.store().service_cache_status()
    }
}

/// How the dataset's aggregates treat errors and values that are not strings, unless a
/// query chooses (see [`AggregateErrors`]). Without a setting of its own the dataset
/// follows the store's option, which is the server's default.
#[derive(Clone)]
pub struct AggregateErrorsSetting {
    ds: Dataset,
}

impl AggregateErrorsSetting {
    /// The reading the dataset's queries use: its own, else the store's option.
    pub fn get(&self) -> AggregateErrors {
        self.ds.store().aggregate_errors()
    }

    /// Give the dataset a reading of its own. Its views and live queries evaluate again
    /// under it.
    pub fn set(&self, m: AggregateErrors) -> Result<()> {
        self.ds.store().set_aggregate_errors_setting(Some(m))?;
        self.ds.inner.views.mode_changed();
        Ok(())
    }

    /// Remove the dataset's own reading, so that the store's option applies.
    pub fn reset(&self) -> Result<()> {
        self.ds.store().set_aggregate_errors_setting(None)?;
        self.ds.inner.views.mode_changed();
        Ok(())
    }

    /// The setting as `GET /$/aggregate-errors/{ds}` reports it.
    pub fn status(&self) -> AggregateErrorsStatus {
        AggregateErrorsStatus {
            mode: self.get(),
            source: if self.ds.store().aggregate_errors_setting().is_some() {
                SettingSource::Dataset
            } else {
                SettingSource::Default
            },
            modes: AggregateErrors::ALL.to_vec(),
        }
    }
}

/// The reading of errors in aggregates as `GET /$/aggregate-errors/{ds}` reports it:
/// the reading, whether the dataset has one of its own, and the readings there are.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct AggregateErrorsStatus {
    pub mode: AggregateErrors,
    pub source: SettingSource,
    pub modes: Vec<AggregateErrors>,
}

/// Whether a setting is the dataset's own or the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum SettingSource {
    /// the defaults apply
    Default,
    /// the dataset has a setting of its own
    Dataset,
}

/// The DESCRIBE setting as `GET /$/describe/{ds}` reports it: every option, limits
/// `null` when there are none, whether the dataset has a setting of its own, and the
/// modes there are.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct DescribeStatus {
    pub mode: DescribeMode,
    pub labels: bool,
    pub reifiers: bool,
    pub max_triples: Option<u64>,
    pub max_depth: Option<u32>,
    pub source: SettingSource,
    pub modes: Vec<DescribeMode>,
}

impl DescribeStatus {
    /// The status of the options `o`. They are the dataset's own unless they are the
    /// defaults.
    pub fn of(o: &DescribeOptions) -> DescribeStatus {
        DescribeStatus {
            mode: o.mode.clone(),
            labels: o.labels,
            reifiers: o.reifiers,
            max_triples: o.max_triples,
            max_depth: o.max_depth,
            source: if o.is_default() {
                SettingSource::Default
            } else {
                SettingSource::Dataset
            },
            modes: DescribeMode::ALL.to_vec(),
        }
    }
}

/// The storage quota of a persistent dataset.
#[derive(Clone)]
pub struct QuotaSetting {
    ds: Dataset,
}

impl QuotaSetting {
    /// The quota in effect and the bytes the dataset uses.
    pub fn get(&self) -> QuotaStatus {
        self.ds.store().quota()
    }

    /// A quota of `max_bytes` (0: unlimited) of the dataset's own.
    pub fn set(&self, max_bytes: u64) -> Result<QuotaStatus> {
        self.ds.store().set_quota(Some(max_bytes))
    }

    /// Remove the dataset's own quota, so that `StoreOptions::max_disk_bytes` applies.
    pub fn reset(&self) -> Result<QuotaStatus> {
        self.ds.store().set_quota(None)
    }
}

/// The history settings: the retention window, the snapshot schedules and the catalog
/// horizon.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct HistorySettings {
    pub retention: Retention,
    pub schedules: Vec<Schedule>,
    pub catalog: CatalogHorizon,
}

/// A change of the history settings, as `PUT /$/history/{ds}` makes one: a `None` field
/// keeps its value.
#[derive(Clone, Debug, Default)]
pub struct HistoryUpdate {
    pub retention: Option<Retention>,
    pub schedules: Option<Vec<Schedule>>,
    pub catalog: Option<CatalogHorizon>,
}

/// The retention window, the snapshot schedules and the catalog horizon.
#[derive(Clone)]
pub struct RetentionSetting {
    ds: Dataset,
}

impl RetentionSetting {
    pub fn get(&self) -> HistorySettings {
        let store = self.ds.store();
        HistorySettings {
            retention: store.retention(),
            schedules: store.schedules(),
            catalog: store.history().catalog,
        }
    }

    /// Apply the fields `u` sets, then collect what the retention no longer needs.
    pub fn set(&self, u: HistoryUpdate) -> Result<HistoryStatus> {
        let store = self.ds.store();
        if let Some(s) = u.schedules {
            store.set_schedules(s)?;
        }
        if let Some(c) = u.catalog {
            store.set_catalog_horizon(c)?;
        }
        match u.retention {
            Some(r) => store.set_retention(r),
            None => Ok(store.history()),
        }
    }

    /// The default retention, no schedules and the default catalog horizon.
    pub fn reset(&self) -> Result<HistoryStatus> {
        self.set(HistoryUpdate {
            retention: Some(Retention::default()),
            schedules: Some(Vec::new()),
            catalog: Some(CatalogHorizon::default()),
        })
    }
}

/// The change log's settings.
#[derive(Clone)]
pub struct ChangeLogSetting {
    ds: Dataset,
}

impl ChangeLogSetting {
    pub fn get(&self) -> ChangeLogSettings {
        self.ds.store().change_log_settings()
    }

    pub fn set(&self, s: ChangeLogSettings) -> Result<ChangeLogStatus> {
        self.ds.store().set_change_log_settings(s)
    }

    pub fn reset(&self) -> Result<ChangeLogStatus> {
        self.ds
            .store()
            .set_change_log_settings(ChangeLogSettings::default())
    }

    /// The change log's state and settings, or `None` for a dataset without a change
    /// log.
    pub fn status(&self) -> Option<ChangeLogStatus> {
        self.ds.store().change_log_status()
    }
}
