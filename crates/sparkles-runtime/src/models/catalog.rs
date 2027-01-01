//! The model catalog (spec C38 §2 and §3): advisory limits, capabilities and reference
//! prices of hosted models, from a snapshot compiled into the binary. Nothing here opens
//! a connection, and nothing here changes the configuration: `GET /api/v1/server/models`
//! returns the catalog for an administrator to choose from, and a chosen value reaches
//! the configuration only through `/api/v1/server/settings/models`, with its locks.
//!
//! The snapshot is normalized from `models.dev` (MIT, `catalog/LICENSE-models.dev`).
//! Its records hold no endpoint, header or name of a key, and the reader refuses a
//! member it does not know, so such a field cannot come back with a refresh.

use super::config::Kind;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

/// The layout of a catalog file that this build reads.
pub const FORMAT_VERSION: u32 = 1;

/// The upstream hosts whose models a catalog provider describes: the provider's kind, its
/// normalized endpoint and the catalog provider. Any other endpoint, such as a gateway's,
/// matches none, since it may serve another model or price under the same name.
const OFFICIAL: &[(Kind, &str, &str)] = &[
    (Kind::Anthropic, "https://api.anthropic.com", "anthropic"),
    (Kind::Openai, "https://api.openai.com/v1", "openai"),
    (
        Kind::Openai,
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "google",
    ),
    (Kind::Openai, "https://openrouter.ai/api/v1", "openrouter"),
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Catalog {
    pub format_version: u32,
    /// where the records come from, such as `models.dev-bundled`
    pub source: String,
    pub snapshot_revision: String,
    /// when the source was read, in RFC 3339
    pub retrieved_at: String,
    pub providers: BTreeMap<String, CatalogProvider>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CatalogProvider {
    pub name: String,
    /// the models by their exact, case-sensitive ID
    pub models: BTreeMap<String, CatalogModel>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// answers prompts, so a role list may name it
    #[default]
    Chat,
    Embedding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelStatus {
    Beta,
    Deprecated,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CatalogModel {
    pub name: String,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ModelStatus>,
    /// prompt and answer together
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    /// the limit of the prompt alone, when the source states one
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<CatalogPricing>,
}

/// Reference prices per million tokens. Unlike [`super::config::Pricing`], a rate the
/// source leaves out stays absent and is never derived from the input price.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CatalogPricing {
    pub input_per_m_tok: f64,
    pub output_per_m_tok: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m_tok: Option<f64>,
    /// writes with the provider's shorter TTL; the source has no 1-hour rate
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_m_tok: Option<f64>,
    /// the rates of larger prompts
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<PricingTier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct PricingTier {
    /// the prompt size where the tier starts; the source does not say whether a prompt of
    /// exactly this size belongs to it
    pub context_tokens: u64,
    pub input_per_m_tok: f64,
    pub output_per_m_tok: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_m_tok: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_m_tok: Option<f64>,
}

/// Whether a record's prices can stand for a flat operator `pricing` block (§4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PricingStatus {
    Complete,
    /// a cache rate is missing
    Incomplete,
    /// the prices depend on the prompt's size
    Unsupported,
    Unknown,
}

impl CatalogModel {
    pub fn pricing_status(&self) -> PricingStatus {
        match &self.pricing {
            None => PricingStatus::Unknown,
            Some(p) if !p.tiers.is_empty() => PricingStatus::Unsupported,
            Some(p) if p.cache_read_per_m_tok.is_none() || p.cache_write_per_m_tok.is_none() => {
                PricingStatus::Incomplete
            }
            Some(_) => PricingStatus::Complete,
        }
    }
}

impl Catalog {
    /// A catalog file's text. An unknown `formatVersion` is refused before anything else
    /// of the file is interpreted.
    pub fn parse(text: &str) -> Result<Catalog> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Head {
            format_version: u32,
        }
        let head: Head =
            serde_json::from_str(text).context("the model catalog states no formatVersion")?;
        ensure!(
            head.format_version == FORMAT_VERSION,
            "the model catalog has formatVersion {}, and this build reads {FORMAT_VERSION}",
            head.format_version
        );
        serde_json::from_str(text).context("the model catalog is not valid")
    }

    /// The form of `GET /api/v1/server/models`: the file's members, each model with its
    /// `pricingStatus`, and the `endpoints` that match a catalog provider.
    fn describe(&self) -> Value {
        let mut v = json!(self);
        for (name, p) in &self.providers {
            for (id, m) in &p.models {
                v["providers"][name]["models"][id]["pricingStatus"] = json!(m.pricing_status());
            }
        }
        v["endpoints"] = OFFICIAL
            .iter()
            .map(|(kind, endpoint, provider)| {
                json!({ "kind": kind.as_str(), "endpoint": endpoint, "provider": provider })
            })
            .collect();
        v
    }
}

/// The snapshot this build carries.
pub fn bundled() -> &'static Catalog {
    static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
        Catalog::parse(include_str!("catalog/bundled.json")).expect("the bundled model catalog")
    });
    &CATALOG
}

/// The snapshot as `GET /api/v1/server/models` returns it.
pub fn description() -> &'static Value {
    static DESCRIPTION: LazyLock<Value> = LazyLock::new(|| bundled().describe());
    &DESCRIPTION
}

/// The catalog provider of a configured provider, by its kind and endpoint alone (§3.3).
/// The ollama and local kinds match none.
pub fn matching(kind: Kind, endpoint: &str) -> Option<&'static str> {
    // the parser drops an empty user name, query or fragment, so these are checked first
    if endpoint.contains(['@', '?', '#']) {
        return None;
    }
    // parsing lowercases the scheme and host and drops the default port
    let url = url::Url::parse(endpoint).ok()?;
    if url.scheme() != "https" {
        return None;
    }
    let normalized = url.as_str();
    let normalized = normalized.strip_suffix('/').unwrap_or(normalized);
    OFFICIAL
        .iter()
        .find(|(k, e, _)| *k == kind && *e == normalized)
        .map(|(_, _, provider)| *provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_snapshot_is_well_formed() {
        let c = bundled();
        assert_eq!(c.source, "models.dev-bundled");
        chrono::DateTime::parse_from_rfc3339(&c.retrieved_at).unwrap();
        for (_, _, provider) in OFFICIAL {
            assert!(c.providers.contains_key(*provider), "{provider}");
        }
        assert_eq!(c.providers.len(), OFFICIAL.len());
        for (provider, p) in &c.providers {
            assert!(!p.models.is_empty(), "{provider}");
            for (id, m) in &p.models {
                let at = format!("{provider}/{id}");
                assert!(!m.name.is_empty(), "{at}");
                assert!(m.context_tokens.is_some_and(|n| n > 0), "{at}");
                // an embedding model has no answer to limit
                assert_eq!(
                    m.max_output_tokens.is_none(),
                    m.mode == Mode::Embedding,
                    "{at}"
                );
                assert!(m.max_output_tokens.is_none_or(|n| n > 0), "{at}");
                assert!(m.max_input_tokens <= m.context_tokens, "{at}");
                if let Some(x) = &m.pricing {
                    let rates = [Some(x.input_per_m_tok), Some(x.output_per_m_tok)]
                        .into_iter()
                        .chain([x.cache_read_per_m_tok, x.cache_write_per_m_tok]);
                    assert!(rates.flatten().all(|r| r.is_finite() && r >= 0.0), "{at}");
                }
            }
        }
        assert!(
            c.providers["openai"]
                .models
                .values()
                .any(|m| m.mode == Mode::Embedding)
        );
    }

    /// The models the presets start with are in the catalog of their endpoint.
    #[test]
    fn the_hosted_presets_resolve() {
        for name in ["anthropic", "openai"] {
            let p = crate::models::presets::preset(name).unwrap();
            let kind: Kind = serde_json::from_value(json!(p.kind)).unwrap();
            assert_eq!(matching(kind, p.endpoint), Some(name));
            assert!(bundled().providers[name].models.contains_key(p.model));
        }
    }

    /// A3: only the official endpoints match, whatever the form of their URL.
    #[test]
    fn endpoints_match_exactly() {
        use Kind::*;
        for (kind, endpoint, want) in [
            (Anthropic, "https://api.anthropic.com", Some("anthropic")),
            (
                Anthropic,
                "HTTPS://API.Anthropic.com:443/",
                Some("anthropic"),
            ),
            (Openai, "https://api.openai.com/v1/", Some("openai")),
            (
                Openai,
                "https://generativelanguage.googleapis.com/v1beta/openai/",
                Some("google"),
            ),
            (Openai, "https://openrouter.ai/api/v1", Some("openrouter")),
            (Openai, "http://api.openai.com/v1", None),
            (Openai, "https://api.openai.com", None),
            (Openai, "https://api.openai.com/V1", None),
            (Openai, "https://api.openai.com/v1//", None),
            (Openai, "https://api.openai.com/proxy/v1", None),
            (Openai, "https://api.openai.com:8443/v1", None),
            (Openai, "https://api.openai.com.evil.example/v1", None),
            (Openai, "https://user@api.openai.com/v1", None),
            (Openai, "https://@api.openai.com/v1", None),
            (Openai, "https://api.openai.com/v1?x=1", None),
            (Openai, "https://api.openai.com/v1?", None),
            (Openai, "https://api.openai.com/v1#f", None),
            (Openai, "https://gateway.example/v1", None),
            (Openai, "http://127.0.0.1:11434/v1", None),
            (Openai, "https://api.anthropic.com", None),
            (Anthropic, "https://api.openai.com/v1", None),
            (Ollama, "https://api.openai.com/v1", None),
            (Local, "", None),
        ] {
            assert_eq!(matching(kind, endpoint), want, "{kind:?} {endpoint}");
        }
    }

    /// A3: an ID is looked up as it is written.
    #[test]
    fn model_ids_are_exact() {
        let c = bundled();
        let has = |p: &str, id: &str| c.providers[p].models.contains_key(id);
        assert!(has("anthropic", "claude-sonnet-5-5"));
        assert!(!has("anthropic", "Claude-Sonnet-5-5"));
        assert!(!has("anthropic", "claude-sonnet-5.5"));
        assert!(has("openrouter", "anthropic/claude-sonnet-5.5"));
        assert!(!has("openrouter", "claude-sonnet-5.5"));
    }

    fn with_model(version: u32, model: Value) -> String {
        json!({
            "formatVersion": version, "source": "t", "snapshotRevision": "r",
            "retrievedAt": "2027-01-01T00:00:00Z",
            "providers": {"p": {"name": "P", "models": {"m": model}}},
        })
        .to_string()
    }

    #[test]
    fn unknown_versions_and_members_are_refused() {
        assert!(Catalog::parse(&with_model(1, json!({"name": "M"}))).is_ok());
        // the version is what the refusal names, also when the rest does not read
        let e = Catalog::parse(r#"{"formatVersion": 2, "models": []}"#).unwrap_err();
        assert!(e.to_string().contains("formatVersion 2"), "{e}");
        assert!(Catalog::parse("{}").is_err());
        // A4: no operational field of the source passes
        for member in ["api", "env", "headers", "npm"] {
            let text = with_model(1, json!({"name": "M", member: "x"}));
            assert!(Catalog::parse(&text).is_err(), "{member}");
        }
    }

    /// A6: a tier or a missing cache rate is reported and never filled in.
    #[test]
    fn prices_say_whether_they_are_complete() {
        let status = |pricing: Value| {
            let mut m = json!({"name": "M"});
            if !pricing.is_null() {
                m["pricing"] = pricing;
            }
            Catalog::parse(&with_model(1, m)).unwrap().describe()["providers"]["p"]["models"]["m"]
                ["pricingStatus"]
                .clone()
        };
        let flat = json!({"inputPerMTok": 2, "outputPerMTok": 10, "cacheReadPerMTok": 0.2, "cacheWritePerMTok": 2.5});
        assert_eq!(status(Value::Null), "unknown");
        assert_eq!(status(flat.clone()), "complete");
        for member in ["cacheReadPerMTok", "cacheWritePerMTok"] {
            let mut p = flat.clone();
            p.as_object_mut().unwrap().remove(member);
            assert_eq!(status(p), "incomplete", "{member}");
        }
        let mut tiered = flat;
        tiered["tiers"] =
            json!([{"contextTokens": 200000, "inputPerMTok": 4, "outputPerMTok": 15}]);
        assert_eq!(status(tiered), "unsupported");
    }
}
