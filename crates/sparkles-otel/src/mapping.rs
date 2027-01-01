use crate::proto::{
    collector::{
        logs::v1::ExportLogsServiceRequest, metrics::v1::ExportMetricsServiceRequest,
        trace::v1::ExportTraceServiceRequest,
    },
    common::v1::{KeyValue, any_value::Value},
    metrics::v1::{Exemplar, metric::Data},
    resource::v1::Resource,
};
use crate::{Config, Error};
use oxrdf::Literal;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use std::{collections::BTreeSet, fmt::Write, sync::LazyLock};
use uuid::Uuid;

pub(crate) type Id = [u8; 16];
pub(crate) type Edge = (String, String);
pub(crate) struct Event {
    pub trace: Option<Id>,
    /// Traces named by metric exemplars. An elevated metric promotes them, while
    /// a normal metric bypasses the tail ring and leaves them undecided.
    pub exemplars: Vec<Id>,
    pub priority: bool,
    pub log_reference: bool,
    pub edge: Option<(Edge, u64)>,
    pub rdf: String,
    pub quads: usize,
}
impl Event {
    pub fn charge(&self) -> usize {
        // Account for container overhead, tail index, batch serialization and retry copy.
        512 + self.rdf.capacity() * 3
    }
}

#[derive(Default)]
pub(crate) struct Batch {
    pub records: Vec<Event>,
    bytes: usize,
    pub ignored: usize,
}
impl Batch {
    fn push(&mut self, cfg: &Config, event: Event) -> Result<(), Error> {
        self.bytes += event.charge()
            + event
                .edge
                .as_ref()
                .map_or(0, |((a, b), _)| a.len() + b.len());
        if self.bytes > cfg.capacity {
            return Err(Error::Busy);
        }
        self.records.push(event);
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
}
fn trace(bytes: &[u8]) -> Result<Id, Error> {
    if bytes.iter().all(|b| *b == 0) {
        return Err(Error::Invalid);
    }
    bytes.try_into().map_err(|_| Error::Invalid)
}
fn text<'a>(attrs: &'a [KeyValue], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find_map(|kv| match kv.value.as_ref()?.value.as_ref()? {
            Value::StringValue(v) if kv.key == key => Some(v.as_str()),
            _ => None,
        })
}
fn security(s: &str) -> bool {
    matches!(
        s.split(['.', ':', '/', '_', '-'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "security" | "audit" | "auditd" | "ebpf" | "tetragon" | "falco" | "crowdsec" | "anomaly"
    )
}
fn elevated(attrs: &[KeyValue]) -> bool {
    attrs.iter().any(|kv| {
        let Some(v) = kv.value.as_ref().and_then(|v| v.value.as_ref()) else {
            return false;
        };
        if matches!(v, Value::BoolValue(false)) || matches!(v, Value::StringValue(s) if s=="false")
        {
            return false;
        }
        match kv.key.as_str() {
            "policy.violation" | "latency.outlier" | "sparkles.security" | "sparkles.anomaly" => {
                true
            }
            "event.category" | "event.name" | "event.type" | "event.dataset" | "service.name"
            | "agent.type" => matches!(v, Value::StringValue(s) if security(s)),
            key => security(key),
        }
    })
}

impl Config {
    fn clean(&self, s: &str) -> String {
        static SECRET: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(
            r#"(?is)bearer\s+[^\s",\\]+|(?:AKIA|ASIA)[A-Z0-9]{16}|-----BEGIN [^-]*PRIVATE KEY-----.*?(?:-----END [^-]*PRIVATE KEY-----|\z)"#).unwrap()
        });
        let mut out = SECRET.replace_all(s, "[REDACTED]").into_owned();
        for r in &self.redact {
            out = r.replace_all(&out, "[REDACTED]").into_owned()
        }
        out
    }
    // Redact decoded string leaves before JSON escaping, including nested values.
    fn structured(&self, data: impl serde::Serialize) -> String {
        fn clean(cfg: &Config, value: &mut serde_json::Value) {
            match value {
                serde_json::Value::String(s) => *s = cfg.clean(s),
                serde_json::Value::Array(a) => a.iter_mut().for_each(|v| clean(cfg, v)),
                serde_json::Value::Object(o) => o.values_mut().for_each(|v| clean(cfg, v)),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(data).expect("OTLP message");
        clean(self, &mut value);
        value.to_string()
    }

    fn iri(&self, s: &str) -> String {
        utf8_percent_encode(&self.clean(s), NON_ALPHANUMERIC).to_string()
    }
}
pub(crate) fn observed(nanos: u64) -> String {
    let time = chrono::DateTime::from_timestamp(
        (nanos / 1_000_000_000) as i64,
        (nanos % 1_000_000_000) as u32,
    )
    .unwrap();
    format!(
        "\"{}\"^^<http://www.w3.org/2001/XMLSchema#dateTime>",
        time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    )
}

struct Context<'a> {
    cfg: &'a Config,
    service: String,
    agent: String,
    priority: bool,
}
impl<'a> Context<'a> {
    fn new(cfg: &'a Config, res: Option<&Resource>) -> Self {
        let attrs = res.map_or(&[][..], |r| &r.attributes[..]);
        let service = text(attrs, "service.name").unwrap_or("unknown");
        Self {
            cfg,
            service: cfg.iri(service),
            agent: cfg.iri(
                text(attrs, "agent.name")
                    .or_else(|| text(attrs, "host.name"))
                    .unwrap_or(service),
            ),
            priority: elevated(attrs),
        }
    }
    fn event(&self, kind: &str, time: u64, id: Option<Id>, attrs: &[KeyValue]) -> Event {
        let mut e = Event {
            trace: id,
            exemplars: vec![],
            priority: self.priority || elevated(attrs),
            log_reference: false,
            edge: None,
            quads: 4,
            rdf: format!(
                "<urn:sec:event:{}> a sec:{kind} ; sec:service <urn:sec:service:{}> ; sec:sourceAgent <urn:sec:agent:{}> ; sec:observedAt {}",
                Uuid::new_v4(),
                self.service,
                self.agent,
                observed(time)
            ),
        };
        if let Some(id) = id {
            e.field("traceId", hex(&id))
        }
        if !attrs.is_empty() {
            e.field("attributes", self.cfg.structured(attrs))
        }
        for (key, predicate) in [
            ("process.command_line", "commandLine"),
            ("process.executable.path", "processPath"),
        ] {
            if let Some(s) = text(attrs, key) {
                e.field(predicate, self.cfg.clean(s))
            }
        }
        e
    }
}
impl Event {
    fn field(&mut self, name: &str, value: String) {
        write!(
            self.rdf,
            " ; sec:{name} {}",
            Literal::new_simple_literal(value)
        )
        .unwrap();
        self.quads += 1
    }
    /// Link a metric to its exemplar traces. An exemplar recorded outside a trace
    /// carries an empty or zero ID and contributes no link.
    fn correlate(&mut self, exemplars: &[Exemplar]) -> Result<(), Error> {
        let ids = exemplars
            .iter()
            .filter(|x| x.trace_id.iter().any(|b| *b != 0))
            .map(|x| trace(&x.trace_id))
            .collect::<Result<BTreeSet<_>, _>>()?;
        for id in ids {
            self.field("traceId", hex(&id));
            self.exemplars.push(id);
        }
        Ok(())
    }
    fn finish(mut self) -> Self {
        self.rdf.push_str(" .\n");
        self
    }
}

pub(crate) trait Map {
    fn map(self, cfg: &Config) -> Result<Batch, Error>;
}
impl Map for ExportTraceServiceRequest {
    fn map(self, cfg: &Config) -> Result<Batch, Error> {
        let mut batch = Batch::default();
        for r in self.resource_spans {
            let ctx = Context::new(cfg, r.resource.as_ref());
            for scope in r.scope_spans {
                let priority = scope
                    .scope
                    .is_some_and(|s| security(&s.name) || elevated(&s.attributes));
                for s in scope.spans {
                    let id = trace(&s.trace_id)?;
                    if s.span_id.len() != 8
                        || s.span_id.iter().all(|b| *b == 0)
                        || s.end_time_unix_nano < s.start_time_unix_nano
                    {
                        return Err(Error::Invalid);
                    }
                    let mut e = ctx.event("Span", s.start_time_unix_nano, Some(id), &s.attributes);
                    let duration = s.end_time_unix_nano - s.start_time_unix_nano;
                    let code = s.status.as_ref().map_or(0, |v| v.code);
                    e.priority |= priority
                        || code == 2
                        || u128::from(duration) >= cfg.outlier.as_nanos()
                        || security(&s.name)
                        || s.events
                            .iter()
                            .any(|v| security(&v.name) || elevated(&v.attributes));
                    e.field("spanId", hex(&s.span_id));
                    if !s.parent_span_id.is_empty() {
                        e.field("parentSpanId", hex(&s.parent_span_id))
                    }
                    e.field("name", cfg.clean(&s.name));
                    e.field(
                        "status",
                        match code {
                            2 => "ERROR",
                            1 => "OK",
                            _ => "UNSET",
                        }
                        .into(),
                    );
                    write!(e.rdf, " ; sec:durationNs {duration}").unwrap();
                    e.quads += 1;
                    if !s.events.is_empty() {
                        e.field("events", cfg.structured(&s.events))
                    }
                    if let Some(dst) = [
                        "peer.service",
                        "service.peer.name",
                        "server.address",
                        "net.peer.name",
                        "rpc.service",
                        "dst_service",
                    ]
                    .iter()
                    .find_map(|k| text(&s.attributes, k))
                    {
                        let src = text(&s.attributes, "src_service")
                            .map(|s| cfg.iri(s))
                            .unwrap_or_else(|| ctx.service.clone());
                        e.edge = Some(((src, cfg.iri(dst)), duration));
                    }
                    batch.push(cfg, e.finish())?;
                }
            }
        }
        Ok(batch)
    }
}
impl Map for ExportLogsServiceRequest {
    fn map(self, cfg: &Config) -> Result<Batch, Error> {
        let mut batch = Batch::default();
        for r in self.resource_logs {
            let ctx = Context::new(cfg, r.resource.as_ref());
            for scope in r.scope_logs {
                let priority = scope
                    .scope
                    .is_some_and(|s| security(&s.name) || elevated(&s.attributes));
                for l in scope.log_records {
                    let high = priority
                        || ctx.priority
                        || elevated(&l.attributes)
                        || security(&l.event_name)
                        || l.severity_number >= 13
                        || matches!(
                            l.severity_text.to_ascii_uppercase().as_str(),
                            "WARN" | "WARNING" | "ERROR" | "FATAL"
                        );
                    if !high && l.trace_id.is_empty() {
                        batch.ignored += 1;
                        continue;
                    }
                    let id = if l.trace_id.is_empty() {
                        None
                    } else {
                        Some(trace(&l.trace_id)?)
                    };
                    let time = if l.time_unix_nano == 0 {
                        l.observed_time_unix_nano
                    } else {
                        l.time_unix_nano
                    };
                    // Correlate low-severity records without admitting raw Tier-2
                    // bodies or attributes to the tail ring or the graph.
                    if !high {
                        let mut link = ctx.event("LogReference", time, id, &[]);
                        link.log_reference = true;
                        batch.push(cfg, link.finish())?;
                        continue;
                    }
                    let mut e = ctx.event("LogEvent", time, id, &l.attributes);
                    e.priority = true;
                    if !l.span_id.is_empty() {
                        e.field("spanId", hex(&l.span_id))
                    }
                    if !l.event_name.is_empty() {
                        e.field("name", cfg.clean(&l.event_name))
                    }
                    e.field(
                        "severity",
                        cfg.clean(&format!("{} {}", l.severity_number, l.severity_text)),
                    );
                    if let Some(body) = l.body {
                        let body = match &body.value {
                            Some(Value::StringValue(s)) => cfg.clean(s),
                            _ => cfg.structured(&body),
                        };
                        e.field("body", body);
                    }
                    // An observation reifies the asserted edge. Require a stable
                    // process identity, since a bare PID can be reused.
                    if let (Some(process), Some(ip)) = (
                        text(&l.attributes, "process.entity_id"),
                        text(&l.attributes, "destination.address")
                            .or_else(|| text(&l.attributes, "network.peer.address")),
                    ) && let Ok(ip) = ip.parse::<std::net::IpAddr>()
                    {
                        let subject = format!("<urn:sec:proc:{}>", cfg.iri(process));
                        let call = format!("{subject} sec:connectedTo <urn:sec:ip:{ip}>");
                        write!(e.rdf, " ; <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( {call} )>> . {call} . {subject} a sec:Process").unwrap();
                        e.quads += 3;
                        if let Some(deploy) = text(&l.attributes, "deployment.name") {
                            write!(
                                e.rdf,
                                " ; sec:runsInDeployment <urn:sec:deploy:{}>",
                                cfg.iri(deploy)
                            )
                            .unwrap();
                            e.quads += 1;
                        }
                    }
                    batch.push(cfg, e.finish())?;
                }
            }
        }
        Ok(batch)
    }
}
impl Map for ExportMetricsServiceRequest {
    fn map(self, cfg: &Config) -> Result<Batch, Error> {
        let mut batch = Batch::default();
        for r in self.resource_metrics {
            let ctx = Context::new(cfg, r.resource.as_ref());
            for scope in r.scope_metrics {
                let priority = scope
                    .scope
                    .is_some_and(|s| security(&s.name) || elevated(&s.attributes));
                for m in scope.metrics {
                    macro_rules! points {
                        ($data:expr,$kind:literal,$point:ident => $exemplars:expr) => {
                            for p in $data.data_points {
                                let mut e =
                                    ctx.event("Metric", p.time_unix_nano, None, &p.attributes);
                                e.priority |= priority || security(&m.name);
                                let $point = &p;
                                e.correlate($exemplars)?;
                                e.field("name", cfg.clean(&m.name));
                                e.field("unit", cfg.clean(&m.unit));
                                e.field("metricKind", $kind.into());
                                e.field("point", cfg.structured(&p));
                                batch.push(cfg, e.finish())?;
                            }
                        };
                    }
                    match m.data {
                        Some(Data::Gauge(v)) => points!(v, "gauge", p => &p.exemplars),
                        Some(Data::Sum(v)) => points!(v, "sum", p => &p.exemplars),
                        Some(Data::Histogram(v)) => points!(v, "histogram", p => &p.exemplars),
                        Some(Data::ExponentialHistogram(v)) => {
                            points!(v, "exponentialHistogram", p => &p.exemplars)
                        }
                        Some(Data::Summary(v)) => points!(v, "summary", _p => &[]),
                        None => return Err(Error::Invalid),
                    }
                }
            }
        }
        Ok(batch)
    }
}
