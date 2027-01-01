//! Validate the original document before assigning ownership or publishing it.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value as J;
use std::collections::HashSet;

pub fn fields(value: &J, keys: &str) -> Result<()> {
    for key in value.as_object().context("expected object")?.keys() {
        ensure!(
            keys.split_ascii_whitespace().any(|k| k == key),
            "unknown field {key}"
        );
    }
    Ok(())
}
fn array<'a>(v: &'a J, key: &str) -> Result<&'a [J]> {
    match v.get(key) {
        None => Ok(&[]),
        Some(J::Array(a)) => Ok(a),
        _ => bail!("expected array for {key}"),
    }
}
pub fn slug(id: &str) -> bool {
    (1..=63).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}
fn time(s: &str) -> bool {
    if s == "now" || s == "now/d" || chrono::DateTime::parse_from_rfc3339(s).is_ok() {
        return true;
    }
    let Some(value) = s.strip_prefix("now-") else {
        return false;
    };
    let Some(number) = value.strip_suffix(['s', 'm', 'h', 'd', 'w']) else {
        return false;
    };
    number.bytes().all(|b| b.is_ascii_digit()) && number.parse::<u32>().is_ok_and(|n| n > 0)
}
pub fn target(t: &J) -> Result<()> {
    fields(t, "kind refId name query dataset branch at mode")?;
    for k in ["dataset", "branch", "at", "mode"] {
        if let Some(v) = t.get(k) {
            ensure!(
                v.as_str().is_some_and(|s| !s.is_empty()),
                "invalid target {k}"
            );
        }
    }
    if let Some(ds) = t["dataset"].as_str() {
        ensure!(
            sparkles_runtime::state::valid_name(ds),
            "invalid target dataset"
        );
    }
    if let Some(b) = t["branch"].as_str() {
        ensure!(sparkles::branch::valid_name(b), "invalid target branch");
    }
    match t["kind"].as_str() {
        Some("view" | "storedQuery") => ensure!(
            t.get("query").is_none()
                && t["name"].as_str().is_some_and(sparkles::stored::valid_name),
            "invalid named target"
        ),
        Some("sparql") => {
            ensure!(t.get("name").is_none(), "unexpected name");
            let query = sparkles::stored::parse(t["query"].as_str().context("missing query")?)?;
            ensure!(
                !matches!(query, spargebra::Query::Describe { .. }),
                "expected SELECT, ASK or CONSTRUCT"
            );
        }
        _ => bail!("unknown target kind"),
    }
    Ok(())
}
fn panel(p: &J) -> Result<()> {
    fields(
        p,
        "id title kind rowId grid repeatBy targets transforms thresholds overrides alerts interactions limits options",
    )?;
    ensure!(
        p["title"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "missing panel title"
    );
    let g = &p["grid"];
    fields(g, "x y w h")?;
    let n = |k: &str| g[k].as_u64().unwrap_or(u64::MAX);
    ensure!(
        (2..=24).contains(&n("w"))
            && n("x") <= 24 - n("w")
            && (2..=48).contains(&n("h"))
            && n("y") < 100000,
        "invalid grid"
    );
    let options = match p["kind"].as_str() {
        Some("stat") => "valueField deltaMode sparkline colorMode",
        Some("gauge") => "valueField min max showThresholdMarkers",
        Some("bargauge") => "valueField orientation displayMode min max",
        Some("timeseries") => "timeField seriesField valueFields drawStyle stacking legend",
        Some("bar") => "categoryField valueFields orientation stacking",
        Some("scatter") => "xField yField sizeField colorField",
        Some("histogram") => "valueField bucketCount bucketSize",
        Some("heatmap") => "xField yField valueField colorScale",
        Some("table") => "columns pivot pageSize cellDisplay",
        Some("text") => "content",
        Some("map") => "layers",
        _ => bail!("unsupported panel kind"),
    };
    if let Some(o) = p.get("options") {
        fields(o, options)?;
        for key in ["min", "max", "bucketSize"] {
            if let Some(n) = o.get(key) {
                ensure!(n.is_number(), "invalid {key}");
            }
        }
        if let Some(count) = o.get("bucketCount") {
            ensure!(
                count.as_u64().is_some_and(|n| (1..=100).contains(&n)),
                "invalid bucketCount"
            );
        }
        for layer in array(o, "layers")? {
            fields(
                layer,
                "targetRef layerKind geometryField labelField sourceField targetField weightField colorField",
            )?;
        }
        if let Some(c) = o.get("content") {
            ensure!(c.is_string(), "expected text");
        }
        for k in [
            "valueField",
            "timeField",
            "categoryField",
            "xField",
            "yField",
            "seriesField",
        ] {
            if let Some(v) = o.get(k) {
                ensure!(v.is_string(), "invalid {k}");
            }
        }
        ensure!(
            array(o, "valueFields")?.len() <= 64
                && array(o, "valueFields")?.iter().all(J::is_string),
            "invalid valueFields"
        );
    }
    let ts = array(p, "targets")?;
    ensure!(
        ts.len() <= 8 && (!ts.is_empty() || p["kind"] == "text"),
        "expected 1 to 8 targets"
    );
    let mut seen = HashSet::new();
    for t in ts {
        target(t)?;
        let r = t["refId"].as_str().context("missing refId")?;
        ensure!(
            r.len() == 1 && ("A"..="H").contains(&r) && seen.insert(r),
            "invalid or duplicate refId"
        );
    }
    if let Some(l) = p.get("limits") {
        fields(l, "maxRows timeoutMs coalesceMs")?;
        for (k, max) in [
            ("maxRows", 10000),
            ("timeoutMs", 15000),
            ("coalesceMs", 60000),
        ] {
            if let Some(v) = l.get(k) {
                ensure!(
                    v.as_u64().is_some_and(|n| (1..=max).contains(&n)),
                    "invalid {k}"
                );
            }
        }
    }
    for t in array(p, "thresholds")? {
        fields(t, "value state color label")?;
        ensure!(
            t["value"].is_number()
                && matches!(t["state"].as_str(), Some("ok" | "warning" | "critical")),
            "invalid threshold"
        );
    }
    for o in array(p, "overrides")? {
        fields(o, "match unit decimals displayName color mappings")?;
        fields(&o["match"], "field regex")?;
        if let Some(n) = o.get("decimals") {
            ensure!(n.as_u64().is_some_and(|n| n <= 20), "invalid decimals");
        }
    }
    ensure!(array(p, "transforms")?.len() <= 64, "too many transforms");
    for t in array(p, "transforms")? {
        ensure!(
            array(t, "fields")?.len() <= 256 && array(t, "fields")?.iter().all(J::is_string),
            "invalid transform fields"
        );
        fields(
            t,
            "kind field fields descending count left right operator alias aggregate",
        )?;
        ensure!(
            matches!(
                t["kind"].as_str(),
                Some("filterFields" | "limit" | "sortBy" | "calculateField" | "groupBy")
            ),
            "unsupported transform"
        );
    }
    if let Some(a) = p.get("alerts") {
        fields(
            a,
            "view pendingForSec thresholdState silenceId notificationRoute",
        )?;
    }
    for i in array(p, "interactions")? {
        fields(i, "trigger field setParameter")?;
    }
    Ok(())
}
pub fn validate(d: &J, provisioned: bool) -> Result<()> {
    ensure!(
        d["version"] == 1,
        "unsupported dashboard version {}, expected 1",
        d["version"]
    );
    fields(
        d,
        "$schema version id title description scope visibility owner folder tags defaultDataset defaultBranch time refresh parameters annotations rows panels kiosk",
    )?;
    ensure!(d["id"].as_str().is_some_and(slug), "invalid dashboard id");
    ensure!(
        d["title"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty() && s.chars().count() <= 160),
        "invalid title"
    );
    ensure!(
        matches!(d["scope"].as_str(), Some("dataset" | "server")),
        "invalid scope"
    );
    let private = d["visibility"] == "private";
    ensure!(
        d.get("visibility").is_none() || d["visibility"] == d["scope"] || private && !provisioned,
        "invalid visibility"
    );
    ensure!(
        d.get("owner").is_none() || private && !provisioned && d["owner"].is_string(),
        "invalid owner"
    );
    for k in [
        "$schema",
        "description",
        "folder",
        "defaultDataset",
        "defaultBranch",
    ] {
        if let Some(v) = d.get(k) {
            ensure!(v.is_string(), "invalid {k}");
        }
    }
    if d["scope"] == "dataset" || d.get("defaultDataset").is_some() {
        ensure!(
            d["defaultDataset"]
                .as_str()
                .is_some_and(sparkles_runtime::state::valid_name),
            "invalid defaultDataset"
        );
    }
    if let Some(b) = d["defaultBranch"].as_str() {
        ensure!(sparkles::branch::valid_name(b), "invalid defaultBranch");
    }
    if let Some(folder) = d["folder"].as_str() {
        ensure!(slug(folder), "invalid folder");
    }
    let tags = array(d, "tags")?;
    ensure!(
        tags.len() <= 16
            && tags
                .iter()
                .all(|t| t.as_str().is_some_and(|s| s.to_lowercase() == s)),
        "invalid tags"
    );
    if let Some(t) = d.get("time") {
        fields(t, "from to timezone syncCrosshair allowZoom at")?;
        for k in ["from", "to"] {
            ensure!(t[k].as_str().is_some_and(time), "invalid time.{k}");
        }
        if let Some(v) = t.get("timezone") {
            ensure!(
                matches!(v.as_str(), Some("utc" | "local")),
                "invalid timezone"
            );
        }
        if let Some(v) = t.get("allowZoom") {
            ensure!(v.is_boolean(), "invalid allowZoom");
        }
        if let Some(v) = t.get("at") {
            ensure!(v.is_string(), "invalid time.at");
        }
        if let Some(v) = t.get("syncCrosshair") {
            ensure!(
                matches!(v.as_str(), Some("cursor" | "off" | "tooltip")),
                "invalid syncCrosshair"
            );
        }
    }
    if let Some(r) = d.get("refresh") {
        fields(r, "mode intervalSec coalesceMs pauseWhenHidden")?;
        ensure!(
            matches!(r["mode"].as_str(), Some("live" | "manual" | "interval")),
            "invalid refresh mode"
        );
        for (k, min, max) in [("intervalSec", 5, 3600), ("coalesceMs", 100, 60000)] {
            if let Some(v) = r.get(k) {
                ensure!(
                    v.as_u64().is_some_and(|n| (min..=max).contains(&n)),
                    "invalid {k}"
                );
            }
        }
    }
    if let Some(k) = d.get("kiosk") {
        fields(k, "mode showTimePicker showFilters")?;
    }
    let mut params = HashSet::new();
    for v in array(d, "parameters")? {
        fields(
            v,
            "name label type multi includeAll default options optionsQuery hideInBar datatype",
        )?;
        let name = v["name"].as_str().context("missing parameter name")?;
        ensure!(
            !name.starts_with("__") && oxrdf::Variable::new(name).is_ok() && params.insert(name),
            "invalid parameter name"
        );
        ensure!(
            matches!(
                v["type"].as_str(),
                Some(
                    "iri"
                        | "string"
                        | "integer"
                        | "decimal"
                        | "double"
                        | "boolean"
                        | "date"
                        | "dateTime"
                        | "literal"
                        | "term"
                        | "dataset"
                        | "branch"
                        | "tag"
                )
            ),
            "invalid parameter type"
        );
        if let Some(q) = v.get("optionsQuery") {
            target(q)?;
        }
    }
    for a in array(d, "annotations")? {
        fields(
            a,
            "id name target timeField endTimeField labelField tagsField entityField color enabled",
        )?;
        target(&a["target"])?;
    }
    for r in array(d, "rows")? {
        fields(r, "id title collapsed order repeatBy maxRepeats")?;
    }
    let panels = d["panels"].as_array().context("missing panels")?;
    ensure!(panels.len() <= 64, "too many panels");
    let mut ids = HashSet::new();
    for p in panels {
        let id = p["id"].as_str().context("missing panel id")?;
        ensure!(slug(id) && ids.insert(id), "invalid or duplicate panel id");
        panel(p).with_context(|| format!("panel {id}"))?;
        for t in array(p, "targets")? {
            ensure!(
                d["scope"] != "dataset"
                    || t.get("dataset").is_none()
                    || t["dataset"] == d["defaultDataset"],
                "cross-dataset target requires server scope"
            );
        }
    }
    Ok(())
}
