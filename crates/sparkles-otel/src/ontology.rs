//! Canonical C37 terms. Schema and shapes are loaded separately from live data.
use oxrdf::Triple;
use oxrdfio::{RdfFormat, RdfParser, RdfSyntaxError};

pub const SEC: &str = "urn:x-sparkles:security:";
pub const TELEMETRY: &str = "urn:x-sparkles:sec:telemetry";
pub const INVENTORY: &str = "urn:x-sparkles:sec:inventory";
pub const INTEL: &str = "urn:x-sparkles:sec:intel";
pub const VIEW_PREFIX: &str = "urn:x-sparkles:sec:view:";
pub const ANALYTICS: &str = "urn:x-sparkles:sec:analytics";
pub const TRIAGE: &str = "urn:x-sparkles:sec:triage";

macro_rules! terms {
    ($($constant:ident => $term:ident),* $(,)?) => {
        $(pub const $constant: &str = concat!("urn:x-sparkles:security:",stringify!($term));)*
    };
}
terms! {
    LOG_REFERENCE => LogReference, CONTAINER => Container,
    SERVICE => Service, DEPLOYMENT => Deployment, HOST => Host, PROCESS => Process,
    NETWORK_FLOW => NetworkFlow, SPAN => Span, LOG_EVENT => LogEvent, METRIC => Metric,
    ARTIFACT => Artifact, COMPONENT => Component, SBOM => SBOM, VULNERABILITY => Vulnerability,
    ADVISORY => Advisory, THREAT_DECISION => ThreatDecision, ALERT => Alert,
    ACTIVE_EXPLOIT => ActiveExploit, INTERNET_EXPOSED_SERVICE => InternetExposedService,
    RUNS_IN_DEPLOYMENT => runsInDeployment, RUNS_ARTIFACT => runsArtifact,
    CONTAINS_COMPONENT => containsComponent, DEPENDS_ON => dependsOn, CONNECTED_TO => connectedTo,
    OBSERVED_AT => observedAt, SOURCE_AGENT => sourceAgent, TRACE_ID => traceId,
    DURATION_NS => durationNs, LATENCY_HISTOGRAM => latencyHistogram, COUNT => count,
    COMMAND_LINE => commandLine, PROCESS_PATH => processPath, PARENT_SPAN_ID => parentSpanId,
    NAME => name, STATUS => status, SEVERITY => severity, ATTRIBUTES => attributes,
    POINT => point, UNIT => unit, METRIC_KIND => metricKind, EVENTS => events,
    CALLS => calls, PURL => purl, CVE => cve, BODY => body, SPAN_ID => spanId,
}

pub const SCHEMA: &str = include_str!("schema.ttl");
pub const SHAPES: &str = include_str!("shapes.ttl");

/// Stream the embedded schema or optional connector shapes into a caller-owned graph.
pub fn load(turtle: &[u8]) -> impl Iterator<Item = Result<Triple, RdfSyntaxError>> + '_ {
    RdfParser::from_format(RdfFormat::Turtle)
        .for_slice(turtle)
        .map(|q| q.map(Triple::from))
}

#[test]
fn embedded_vocabularies_parse() {
    for (text, iri) in [(SCHEMA, DEPENDS_ON), (SHAPES, PURL)] {
        let triples = load(text.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(triples.iter().any(|t| t.to_string().contains(iri)));
    }
}
