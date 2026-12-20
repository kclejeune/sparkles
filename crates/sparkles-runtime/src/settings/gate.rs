//! C31 settings shared by preview, synchronous and task merges.
use super::{Kind, Providers, Scope, Typed, check_as, defaults_of, normalize_as};
use serde::{Deserialize, Serialize};
use sparkles::gate::merge::*;
use sparkles::guard::GateSettings;

pub static GATE: Kind = Kind {
    name: "gate",
    scope: Scope::Dataset,
    file: "gate.json",
    members: &[
        "timeoutMs",
        "checkTimeoutMs",
        "queryMemoryBytes",
        "maxRows",
        "maxRowsProduced",
        "maxResults",
        "maxReportBytes",
        "gateReportBytes",
    ],
    removable: &[],
    shared: false,
    defaults: defaults_of::<Settings>,
    normalize: normalize_as::<Settings>,
    check: check_as::<Settings>,
};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Settings(pub GateSettings);

/// Merge entry points must fail closed if the runtime layer cannot be read.
pub fn effective(st: &super::AppState, ds: &super::Dataset) -> Result<GateSettings, String> {
    super::try_effective::<Settings>(st, ds, &GATE).map(|s| s.0)
}

impl Default for Settings {
    fn default() -> Self {
        Self(GateSettings {
            timeout_ms: DEFAULT_GATE_TIMEOUT.as_millis() as u64,
            check_timeout_ms: DEFAULT_CHECK_TIMEOUT.as_millis() as u64,
            query_memory_bytes: DEFAULT_GATE_MEMORY_BYTES,
            max_rows: DEFAULT_GATE_ROWS_PRODUCED as usize,
            max_rows_produced: DEFAULT_GATE_ROWS_PRODUCED,
            max_results: DEFAULT_GATE_RESULTS,
            max_report_bytes: DEFAULT_GATE_REPORT_BYTES,
            gate_report_bytes: MAX_GATE_REPORT_BYTES,
        })
    }
}

impl Typed for Settings {
    fn validate(&self, _: Providers) -> Result<(), String> {
        let s = self.0;
        if [
            s.timeout_ms,
            s.check_timeout_ms,
            s.query_memory_bytes,
            s.max_rows_produced,
            s.max_report_bytes,
        ]
        .contains(&0)
            || [s.max_rows, s.max_results, s.gate_report_bytes].contains(&0)
        {
            return Err("gate limits must be positive".into());
        }
        if s.gate_report_bytes > MAX_GATE_REPORT_BYTES {
            return Err(format!("gateReportBytes exceeds {MAX_GATE_REPORT_BYTES}"));
        }
        Ok(())
    }
}

#[test]
fn gate_limits_compose_across_settings_layers() {
    use super::{Declared, resolve};
    use serde_json::json;
    let providers = Providers::Unchecked;
    let d = Declared::parse(
        r#"{"defaults":{"gate":{"timeoutMs":90000,"maxResults":400}},
        "datasets":{"ds":{"gate":{"checkTimeoutMs":5000,"maxResults":50}}}}"#,
        providers,
    )
    .unwrap();
    let v = resolve(&GATE, &d, "ds", json!({"maxRowsProduced": 500}), providers);
    let s = serde_json::from_value::<Settings>(v.effective).unwrap().0;
    assert_eq!(
        (
            s.timeout_ms,
            s.check_timeout_ms,
            s.max_results,
            s.max_rows_produced
        ),
        (90000, 5000, 50, 500)
    );
    let defaults = Settings::default().0;
    assert_eq!(
        (defaults.timeout_ms, defaults.check_timeout_ms),
        (300000, 60000)
    );
    for invalid in [
        json!({"timeoutMs":0}),
        json!({"gateReportBytes":67108865}),
        json!({"checkTimeoutMs":-1}),
    ] {
        assert!(
            Declared::parse(&json!({"defaults":{"gate":invalid}}).to_string(), providers).is_err()
        );
    }
}
