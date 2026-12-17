//! The Python, JVM and Node query adapters share one mapping to the engine's inference
//! view. Historical snapshots use today's query setting, like the HTTP endpoint.
use crate::reasoning::{INFERRED_GRAPH, QuerySetting, ReasoningMode};
use crate::sparql::QueryOptions;
use crate::{Dataset, Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[serde(alias = "false")]
    Off,
    #[serde(alias = "true")]
    Materialized,
    Demand,
    Auto,
}

/// A request changes only the named fields. Profile Auto selects a rule set,
/// independently of query Auto choosing materialization or derivation.
/// Omitted fields inherit the dataset's current setting even for historical reads.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Overrides {
    /// Node inherits the dataset's materialized graph by default. Python
    /// and Jena opt in unless the dataset sets a mode.
    #[serde(skip)]
    pub inherit_materialized: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(alias = "max_derived", skip_serializing_if = "Option::is_none")]
    pub max_derived: Option<usize>,
}

/// The options a query actually uses after applying its overrides.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Effective {
    pub mode: Mode,
    pub profile: Option<String>,
    pub max_derived: Option<usize>,
    pub max_millis: Option<u64>,
    pub max_union: Option<usize>,
    pub stale: Option<&'static str>,
    pub rdfs_on_read: bool,
    pub materialized: bool,
}

/// Validate the setting document before passing it to the engine. Serde ignores
/// unknown settings by default, which would silently discard misspelled limits.
pub fn setting(value: serde_json::Value) -> Result<QuerySetting> {
    let fields = value
        .as_object()
        .ok_or_else(|| Error::invalid("expected a query reasoning object"))?;
    for key in fields.keys() {
        if !matches!(
            key.as_str(),
            "default"
                | "profile"
                | "requestedProfile"
                | "rules"
                | "inputs"
                | "budget"
                | "stale"
                | "queryReasoningFormat"
        ) {
            return Err(Error::invalid(format!(
                "unknown query reasoning setting {key}"
            )));
        }
    }
    if let Some(budget) = value["budget"].as_object() {
        for key in budget.keys() {
            if !matches!(key.as_str(), "maxDerived" | "maxMillis" | "maxUnion") {
                return Err(Error::invalid(format!("unknown reasoning budget {key}")));
            }
        }
    }
    crate::formats::check_settings(crate::reasoning::setting::SETTING_FILE, &value)?;
    let setting: QuerySetting =
        serde_json::from_value(value).map_err(|e| Error::invalid(e.to_string()))?;
    setting.validate()?;
    Ok(setting)
}

impl Overrides {
    pub fn apply(
        &self,
        ds: &Dataset,
        include: Option<bool>,
        opts: &mut QueryOptions,
    ) -> Result<Effective> {
        self.resolve(ds, include, opts, false)
    }

    pub fn apply_write(
        &self,
        ds: &Dataset,
        include: Option<bool>,
        opts: &mut QueryOptions,
    ) -> Result<()> {
        self.resolve(ds, include, opts, true)?;
        opts.views = None;
        Ok(())
    }

    fn resolve(
        &self,
        ds: &Dataset,
        include: Option<bool>,
        opts: &mut QueryOptions,
        write: bool,
    ) -> Result<Effective> {
        if self.mode.is_some() && include.is_some() {
            return Err(Error::invalid(
                "choose either include_inferred or inference.mode",
            ));
        }
        if self.max_derived == Some(0) {
            return Err(Error::invalid("maxDerived must be positive"));
        }
        let setting = ds.query_reasoning().unwrap_or_default();
        let requested = self
            .mode
            .or_else(|| include.map(|yes| if yes { Mode::Materialized } else { Mode::Off }));
        let mode = requested.unwrap_or_else(|| match setting.default_mode() {
            Some(ReasoningMode::Off) => Mode::Off,
            Some(ReasoningMode::Demand(_)) => Mode::Demand,
            Some(ReasoningMode::Auto(_)) => Mode::Auto,
            _ => Mode::Materialized,
        });
        // A write view shares its base commit number. Auto's freshness test
        // cannot see the private delta, so derive against the view itself.
        let mode = if write && matches!(mode, Mode::Auto) {
            Mode::Demand
        } else {
            mode
        };
        let (profile, max_derived) = match mode {
            Mode::Off | Mode::Materialized => {
                if self.profile.is_some() || self.max_derived.is_some() {
                    return Err(Error::invalid(
                        "profile and maxDerived require demand or auto reasoning",
                    ));
                }
                ds.stored_inference_view(matches!(mode, Mode::Materialized))
                    .apply(opts);
                if matches!(mode, Mode::Materialized) {
                    // Without a configured default P01 and P04 opt into the
                    // materialized graph, but still inherit RDFS on read.
                    if requested.is_some() || setting.default.is_some() {
                        opts.default_graph_extra = vec![INFERRED_GRAPH.to_owned()];
                    } else if !self.inherit_materialized {
                        opts.default_graph_extra.clear();
                    }
                }
                (None, None)
            }
            Mode::Demand | Mode::Auto => {
                #[cfg(not(feature = "reasoning"))]
                return Err(Error::unsupported("built without reasoning"));
                #[cfg(feature = "reasoning")]
                {
                    let max_derived = self
                        .max_derived
                        .or(setting.budget.max_derived)
                        .or(Some(sparkles_reasoner::query::DEFAULT_MAX_DERIVED));
                    let demand = crate::reasoning::Demand {
                        profile: None,
                        max_derived,
                    };
                    let reasoning = if matches!(mode, Mode::Auto) {
                        ReasoningMode::Auto(demand)
                    } else {
                        ReasoningMode::Demand(demand)
                    };
                    let request = match &self.profile {
                        Some(name) => Some(
                            name.parse::<sparkles_reasoner::ProfileRequest>()
                                .map_err(|e| Error::invalid(e.to_string()))?,
                        ),
                        None => setting.profile_request()?,
                    };
                    let profile = request.as_ref().map(|p| p.name().to_owned()).or_else(|| {
                        ds.reasoning_record()
                            .map(|r| r.requested_profile.unwrap_or(r.profile))
                    });
                    ds.inference_view_with_profile_request(reasoning, request)?
                        .apply(opts);
                    (profile, max_derived)
                }
            }
        };
        #[cfg(feature = "reasoning")]
        let max_union = matches!(profile.as_deref(), Some("owl-ql" | "auto")).then_some(
            setting
                .budget
                .max_union
                .unwrap_or(sparkles_reasoner::qlrewrite::DEFAULT_MAX_UNION),
        );
        #[cfg(not(feature = "reasoning"))]
        let max_union = None;
        Ok(Effective {
            mode,
            profile,
            max_derived,
            max_millis: opts.reasoning.as_ref().and(setting.budget.max_millis),
            max_union,
            stale: matches!(mode, Mode::Auto).then_some(if setting.stale_allowed() {
                "allow"
            } else {
                "derive"
            }),
            rdfs_on_read: opts.reasoning.is_none() && opts.rdfs.is_some(),
            materialized: !matches!(mode, Mode::Demand) && !opts.default_graph_extra.is_empty(),
        })
    }
}

#[cfg(all(test, feature = "reasoning"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profile_and_query_auto_are_independent() {
        let ds = Dataset::memory();
        ds.set_query_reasoning(Some(
            setting(json!({
                "default":"auto", "profile":"owl-ql", "budget":{"maxDerived":7,"maxUnion":17}
            }))
            .unwrap(),
        ))
        .unwrap();
        let mut opts = QueryOptions::default();
        let overrides = Overrides {
            mode: Some(Mode::Demand),
            ..Default::default()
        };
        assert_eq!(json!(overrides), json!({"mode":"demand"}));
        let effective = overrides.apply(&ds, None, &mut opts).unwrap();
        assert_eq!(effective.profile.as_deref(), Some("owl-ql"));
        assert_eq!(effective.max_union, Some(17));
        assert_eq!(effective.max_derived, Some(7));
        assert_eq!(effective.stale, None);
        let automatic = Overrides {
            profile: Some("auto".into()),
            ..Default::default()
        };
        let effective = automatic
            .apply(&ds, None, &mut QueryOptions::default())
            .unwrap();
        assert!(matches!(effective.mode, Mode::Auto));
        assert_eq!(effective.profile.as_deref(), Some("auto"));
        assert_eq!(effective.stale, Some("derive"));
    }

    #[test]
    fn zero_derived_is_invalid_even_for_a_direct_view() {
        let ds = Dataset::memory();
        let demand = crate::reasoning::Demand {
            profile: Some(sparkles_reasoner::Profile::Rdfs),
            max_derived: Some(0),
        };
        for mode in [
            ReasoningMode::Auto(demand.clone()),
            ReasoningMode::Demand(demand),
        ] {
            assert!(matches!(ds.inference_view(mode), Err(Error::Invalid(_))));
        }
    }
}
