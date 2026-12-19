//! C27 bounded temporal projections. A name and version can be reused after
//! deletion, so authorization also pins the installed definition's digest.
use super::{Kind, Providers, Scope, Typed, check_as, defaults_of, normalize_as};
use serde::{Deserialize, Serialize};

pub static TEMPORAL: Kind = Kind {
    name: "temporal",
    scope: Scope::Dataset,
    file: "temporal.json",
    members: &[
        "enabled",
        "profileDigests",
        "candidates",
        "claimGraphs",
        "maxSpanMs",
    ],
    removable: &[],
    shared: false,
    defaults: defaults_of::<TemporalSettings>,
    normalize: normalize_as::<TemporalSettings>,
    check: check_as::<TemporalSettings>,
};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Candidate {
    pub name: String,
    pub version: u64,
    pub digest: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct TemporalSettings {
    pub enabled: bool,
    pub profile_digests: Vec<String>,
    pub candidates: Vec<Candidate>,
    pub claim_graphs: Vec<String>,
    pub max_span_ms: u64,
}

impl Typed for TemporalSettings {
    fn validate(&self, _: Providers) -> Result<(), String> {
        if self.enabled
            && (self.max_span_ms == 0
                || self.candidates.is_empty()
                || self.claim_graphs.is_empty()
                || self.profile_digests.is_empty())
        {
            return Err("temporal requires a positive maxSpanMs, candidates, claimGraphs and profileDigests".into());
        }
        if self.claim_graphs.len() > 64
            || self.candidates.len() > 256
            || self.profile_digests.len() > 64
        {
            return Err("temporal allows at most 64 graphs, 64 profiles and 256 candidates".into());
        }
        for (i, g) in self.claim_graphs.iter().enumerate() {
            if oxrdf::NamedNode::new(g.as_str()).is_err() || self.claim_graphs[..i].contains(g) {
                return Err("claimGraphs must contain distinct absolute IRIs".into());
            }
        }
        if self
            .candidates
            .iter()
            .any(|c| c.name.is_empty() || c.version == 0 || c.digest.is_empty())
        {
            return Err("each candidate requires a name, positive version and digest".into());
        }
        Ok(())
    }
}
