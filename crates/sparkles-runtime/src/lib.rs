//! Core HTTP/SPARQL server runtime for Sparkles: application state, HTTP handlers and
//! middleware, authentication, replication, backup runtime, observability, OpenTelemetry,
//! settings, resource catalog, linked data, governance, notifications, watches, and
//! Fuseki configuration.

pub mod alloc;
pub mod ask_types;
pub mod assist;
pub mod assistant;
pub mod audit;
pub mod auth;
#[cfg(feature = "backup")]
pub mod backup;
pub mod clone;
pub mod compaction;
pub mod compress;
pub mod config;
pub mod config_watch;
pub mod cpus;
pub mod evidence;
pub mod exposure;
#[cfg(feature = "fmt")]
pub use sparkles_lsp::fmt;
pub mod fuseki_config;
pub mod geo;
pub mod git_sync;
pub mod governance;
#[cfg(feature = "graphql")]
pub mod graphql;
pub mod graphrag;
pub mod http;
pub mod jobs;
pub mod lifecycle;
pub mod linked_data;
pub mod model_store;
pub mod models;
pub mod notify;
pub mod obs;
pub mod openapi;
pub mod otel;
pub mod outbound;
pub mod prewarm;
pub mod projection;
pub mod ratelimit;
pub mod rdfs;
pub mod reasoning;
pub mod reload;
#[cfg(feature = "auth")]
pub mod remote;
pub mod replication;
pub mod resources;
pub mod scheme;
pub mod server_memory;
pub mod settings;
#[cfg(feature = "shacl")]
pub mod shacl;
pub mod shex_report;
pub mod shutdown;
pub mod startup;
pub mod state;
pub mod tiering;
#[cfg(feature = "tls")]
pub mod tls;
pub mod tools;
pub mod transport;
pub mod validation_common;
pub mod vector;
pub mod watches;
pub mod write_validation;

pub use sparkles_tls;
pub use sparkles_tls::client::ambient_config as client_tls;

use anyhow::{Context, Result};

/// Stack size for worker threads running deeply nested SPARQL, reasoning, or validation work.
pub const THREAD_STACK: usize = 8 << 20;

/// `90s`, `30m`, `12h`, `7d`, `2w` (see [`sparkles::duration::parse_duration`]), or
/// plain seconds, to a duration that fits in signed milliseconds.
pub fn parse_duration_ms(s: &str) -> Result<u64> {
    let d = match s.trim().parse::<u64>() {
        Ok(secs) => secs.checked_mul(1000),
        Err(_) => {
            sparkles::duration::parse_duration(s).and_then(|d| u64::try_from(d.as_millis()).ok())
        }
    };
    d.filter(|&ms| ms <= i64::MAX as u64)
        .with_context(|| format!("invalid duration {s:?}: use ms, s, m, h, d or w"))
}

#[cfg(test)]
mod duration_tests {
    #[test]
    fn oversized_schedule_durations_are_rejected() {
        use super::parse_duration_ms;
        assert_eq!(
            parse_duration_ms("9223372036854775807ms").unwrap(),
            i64::MAX as u64
        );
        for input in [
            "9223372036854776",
            "18446744073709551",
            "9223372036854775808ms",
        ] {
            assert!(parse_duration_ms(input).is_err(), "{input}");
        }
    }
}
