//! Output formats and serialization for ShEx validation reports, shared between
//! `POST /api/v1/datasets/{ds}/validation/shex` and `sparkles shex`.

#[cfg(feature = "shex")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShexFormat {
    /// the Sparkles JSON report
    Json,
    /// the ShapeMap JSON result map
    ShapeMap,
    /// the compact result map (`<n>@<S>`, `<n>@!<S>`)
    Smap,
    /// Jena's text report
    Text,
}

#[cfg(feature = "shex")]
impl ShexFormat {
    /// From a format name (`json`, `shapemap`, `smap`, `text`) or a media type.
    pub fn from_name(s: &str) -> Option<ShexFormat> {
        match s.trim().to_ascii_lowercase().as_str() {
            "json" | "application/json" => Some(ShexFormat::Json),
            "shapemap" => Some(ShexFormat::ShapeMap),
            "smap" => Some(ShexFormat::Smap),
            "text" | "txt" | "text/plain" => Some(ShexFormat::Text),
            _ => None,
        }
    }

    /// Accept-header offers, in preference order.
    pub const OFFERS: [&'static str; 2] = ["application/json", "text/plain"];

    pub fn media_type(self) -> &'static str {
        match self {
            ShexFormat::Json | ShexFormat::ShapeMap => "application/json",
            ShexFormat::Smap | ShexFormat::Text => "text/plain; charset=utf-8",
        }
    }
}

/// A result map in `format` (JSON compact, without a final newline), with the typing's
/// counters in the JSON report when `stats` is set.
#[cfg(feature = "shex")]
pub fn write_report(r: &sparkles_shex::ResultMap, format: ShexFormat, stats: bool) -> String {
    match format {
        ShexFormat::Json => {
            let mut v = r.to_json();
            if stats && let Some(o) = v.as_object_mut() {
                let s = &r.stats;
                o.insert(
                    "stats".into(),
                    serde_json::json!({"pairs": s.pairs, "evaluations": s.evaluations, "waves": s.waves}),
                );
            }
            v.to_string()
        }
        ShexFormat::ShapeMap => r.to_shapemap_json().to_string(),
        ShexFormat::Smap => r.to_smap(),
        ShexFormat::Text => r.to_text(),
    }
}
