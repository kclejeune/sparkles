//! The session document is a separate, closed v1 input. It never participates
//! in deployment composition, credential lookup or configuration reload.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSession {
    origin: String,
    generation: String,
    expires_at: u64,
    channel: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionOverlay {
    #[schemars(range(min = 1, max = 1))]
    version: u32,
    sessions: BTreeMap<String, DesktopSession>,
}

#[cfg(feature = "auth")]
mod channel;
#[cfg(feature = "auth")]
mod identity;
#[cfg(feature = "auth")]
mod owner;
#[cfg(feature = "auth")]
pub use owner::{Advertisement, Connection, DesktopOwner, Running, discover, select};
