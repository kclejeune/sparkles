//! The build report of a binding (spec X12 §2.4). It has the members of
//! `sparkles version --format json`.

use serde_json::{Value, json};
use sparkles::formats;

/// The Cargo features of the calling crate, each with whether this build enables it. The
/// list names every feature of the crate's manifest, which
/// `scripts/bench-tests/test_binding_sources.py` checks.
#[macro_export]
macro_rules! cargo_features {
    ($($name:tt),+ $(,)?) => {
        [$(($name, cfg!(feature = $name))),+]
    };
}

/// The report of a binding with the package version `version` and the Cargo features
/// `features`.
pub fn build_info(version: &str, features: &[(&str, bool)]) -> Value {
    let mut enabled: Vec<&str> = features
        .iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| *name)
        .collect();
    enabled.sort_unstable();
    let allocator = if enabled.contains(&"mimalloc") {
        "mimalloc"
    } else {
        "system"
    };
    json!({
        "version": version,
        "commit": env!("SPARKLES_BUILD_COMMIT"),
        "target": env!("SPARKLES_TARGET"),
        "profile": env!("SPARKLES_PROFILE"),
        "features": enabled,
        "allocator": allocator,
        "availableParallelism": std::thread::available_parallelism().ok().map(usize::from),
        "formats": formats::report(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_lists_enabled_features_and_the_format_registry() {
        let info = build_info(
            "1.2.3",
            &[("text", true), ("geo", false), ("default", true)],
        );
        let mut members: Vec<_> = info
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        members.sort_unstable();
        assert_eq!(
            members,
            [
                "allocator",
                "availableParallelism",
                "commit",
                "features",
                "formats",
                "profile",
                "target",
                "version"
            ]
        );
        assert_eq!(info["version"], "1.2.3");
        assert_eq!(info["features"], json!(["default", "text"]));
        assert_eq!(info["allocator"], "system");
        assert_eq!(info["formats"], formats::report());
        let commit = info["commit"].as_str().unwrap();
        assert!(commit == "unknown" || matches!(commit.len(), 40 | 64));
        assert!(info["target"].as_str().unwrap().contains('-'));
    }

    #[test]
    fn the_mimalloc_feature_names_the_allocator() {
        assert_eq!(
            build_info("1.2.3", &[("mimalloc", true)])["allocator"],
            "mimalloc"
        );
        assert_eq!(
            build_info("1.2.3", &[("mimalloc", false)])["allocator"],
            "system"
        );
    }
}
