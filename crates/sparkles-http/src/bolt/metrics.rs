//! The metrics of the listener (spec F29 §10).

use sparkles_bolt::Stats;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};

/// Write the metrics in the Prometheus text format. No label names a user or a database.
pub fn render(stats: &Stats, out: &mut String) {
    let read = |n: &AtomicU64| n.load(Ordering::Relaxed);
    let mut family = |name: &str, kind: &str, help: &str, values: &[(String, u64)]| {
        let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
        for (labels, value) in values {
            let _ = writeln!(out, "{name}{labels} {value}");
        }
    };
    let one = |n: &AtomicU64| [(String::new(), read(n))];
    family(
        "sparkles_bolt_connections",
        "gauge",
        "Open Bolt connections.",
        &one(&stats.connections),
    );
    family(
        "sparkles_bolt_transactions",
        "gauge",
        "Open explicit Bolt transactions.",
        &one(&stats.transactions),
    );
    family(
        "sparkles_bolt_handshakes_total",
        "counter",
        "Bolt connections by the result of their handshake; refused ones were over a connection limit.",
        &[
            ("{result=\"ok\"}".into(), read(&stats.handshakes)),
            ("{result=\"failed\"}".into(), read(&stats.handshakes_failed)),
            ("{result=\"refused\"}".into(), read(&stats.refused)),
        ],
    );
    family(
        "sparkles_bolt_logon_failures_total",
        "counter",
        "Bolt LOGON messages that failed.",
        &one(&stats.logon_failures),
    );
    let messages: Vec<(String, u64)> = stats
        .messages()
        .map(|(name, n)| (format!("{{type=\"{name}\"}}"), n))
        .collect();
    family(
        "sparkles_bolt_messages_total",
        "counter",
        "Bolt messages received by type.",
        &messages,
    );
}
