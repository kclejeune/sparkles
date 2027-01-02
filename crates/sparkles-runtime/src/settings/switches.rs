//! The kill switches of outbound traffic: the server-wide `outbound` kind, whose
//! `disabled` refuses every outbound request, and `models.enabled`, which refuses the
//! requests to AI providers.
//!
//! A switch can only be turned on by the command line (`--offline`, `--disable-ai`) or by
//! the configuration, and then it is locked: no runtime change reaches the network that
//! the operator closed. A switch that neither mentions follows its runtime setting.

use super::{Declared, Kind, Providers, Scope, server};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The runtime layer of `outbound`, in the data directory.
pub const OUTBOUND_FILE: &str = "outbound.json";

/// The effective `outbound` object as its type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OutboundSettings {
    /// Refuse every outbound network request, loopback destinations included.
    #[serde(default)]
    pub disabled: bool,
}

/// The server-wide `outbound` kind, declared in the root configuration's `outbound` or the
/// settings file's `server.outbound` and kept at runtime in `<dataDir>/outbound.json`.
pub static OUTBOUND: Kind = Kind {
    name: "outbound",
    scope: Scope::Server,
    file: OUTBOUND_FILE,
    members: &["disabled"],
    removable: &[],
    shared: false,
    defaults: || json!(OutboundSettings::default()),
    normalize: |v| Ok(json!(parse(v)?)),
    check: |v, _: Providers| parse(v).map(|_| ()),
};

fn parse(v: &Value) -> Result<OutboundSettings, String> {
    serde_json::from_value(v.clone()).map_err(|e| e.to_string())
}

/// The field of `server.locked` under `outbound`.
pub(super) fn check_lock(p: &[String]) -> Result<(), String> {
    match p {
        [m] if m == "disabled" => Ok(()),
        _ => Err("outbound is locked as outbound.disabled".into()),
    }
}

/// The switches that the command line turned on, which no configuration turns off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forced {
    pub offline: bool,
    pub ai_disabled: bool,
}

impl Declared {
    /// Declare and lock the switches of the command line.
    pub(super) fn force(&mut self, forced: Forced) {
        if forced.offline {
            self.server_values
                .insert(OUTBOUND.name, json!({ "disabled": true }));
        }
        self.ai_disabled |= forced.ai_disabled;
    }

    /// The root configuration's `outbound` section.
    pub(super) fn declare_outbound(&mut self, v: &OutboundSettings) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.server_value(&OUTBOUND).is_none(),
            "conflicting outbound and settings.server.outbound"
        );
        self.server_values.insert(OUTBOUND.name, json!(v));
        Ok(())
    }

    /// Whether the declared layer of `outbound` disables it, which locks the field.
    pub(super) fn offline(&self) -> bool {
        self.server_value(&OUTBOUND)
            .is_some_and(|v| v["disabled"] == true)
    }
}

/// The positions of both switches with the layers of `layers` and the locks of `d`.
/// Settings that do not read keep the server offline, since they cannot say otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Positions {
    offline: bool,
    ai_disabled: bool,
}

impl Positions {
    pub(super) fn of(layers: &server::ServerLayers, d: &Declared) -> Positions {
        let r = server::resolve_other(&OUTBOUND, d, layers.runtime_of(&OUTBOUND));
        let offline = match r.status.and_then(|()| parse(&r.effective)) {
            Ok(s) => s.disabled,
            Err(e) => {
                tracing::error!(target: "sparkles::settings::server", "the server stays offline until its outbound settings are valid: {e}");
                true
            }
        };
        let models = server::resolve_models(layers, d, layers.runtime_of(&server::MODELS));
        Positions {
            offline,
            ai_disabled: models.effective["enabled"] == false,
        }
    }

    pub(super) fn apply(self, st: &AppState) {
        let switches = &st.outbound.switches;
        let before = (switches.offline(), switches.ai_disabled());
        switches.set_offline(self.offline);
        switches.set_ai_disabled(self.ai_disabled);
        if before != (self.offline, self.ai_disabled) {
            tracing::warn!(
                target: "sparkles::settings::server",
                offline = self.offline,
                ai_disabled = self.ai_disabled,
                "outbound switches changed"
            );
        }
    }
}
