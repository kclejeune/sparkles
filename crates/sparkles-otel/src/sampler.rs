use crate::{
    Config, Error, Signal,
    mapping::{Batch, Edge, Event, Id, observed},
    ontology::{SEC, TELEMETRY},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write,
};
use tokio::time::Instant;
use uuid::Uuid;

#[derive(Default)]
struct Tail {
    promoted: bool,
    pending: Vec<Event>,
}

#[derive(Default)]
struct Histogram {
    buckets: [u64; 6],
}

fn edge_charge((src, dst): &Edge) -> usize {
    2048 + 12 * (src.len() + dst.len())
}
const TAIL_BYTES: usize = 256;
const EDGE_QUADS: usize = 5;

impl Histogram {
    fn add(&mut self, ns: u64) {
        let bucket = [1, 10, 100, 1000, 5000].partition_point(|ms| ms * 1_000_000 < ns);
        self.buckets[bucket] += 1;
    }
    fn render(&self, (src, dst): &Edge, at: &str) -> String {
        let count: u64 = self.buckets.iter().sum();
        let call = format!("<urn:sec:service:{src}> sec:calls <urn:sec:service:{dst}>");
        format!(
            "{call} .\n<urn:sec:edge:{}> <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> <<( {call} )>> ; sec:count {count} ; sec:observedAt {at} ; sec:latencyHistogram \"{:?}\" .\n",
            Uuid::new_v4(),
            self.buckets
        )
    }
}

#[derive(Default)]
pub(crate) struct State {
    tails: HashMap<Id, Tail>,
    deadlines: VecDeque<(Instant, Id)>,
    edges: HashMap<Edge, Histogram>,
    ready: VecDeque<Event>,
    quads: usize,
    used: usize,
    closed: bool,
    pub blocked: bool,
    failures: u64,
    dropped: u64,
    ignored: u64,
    rejected: [u64; 3],
    shed: [u64; 3],
}

fn sampled(id: Id, percent: u8) -> bool {
    let digest = Sha256::digest(id);
    u32::from_be_bytes(digest[..4].try_into().unwrap()) % 100 < u32::from(percent)
}

impl State {
    fn stage(&mut self, e: Event) {
        self.quads += e.quads;
        self.ready.push_back(e);
    }
    fn tail(&mut self, id: Id, cfg: &Config, now: Instant) -> &mut Tail {
        self.tails.entry(id).or_insert_with(|| {
            self.deadlines.push_back((now + cfg.tail, id));
            self.used += TAIL_BYTES;
            Tail::default()
        })
    }
    fn expire(&mut self, cfg: &Config, now: Instant, all: bool) {
        while self
            .deadlines
            .front()
            .is_some_and(|(end, _)| all || *end <= now)
        {
            let (end, id) = self.deadlines.pop_front().unwrap();
            let tail = self.tails.remove(&id).unwrap();
            self.used -= TAIL_BYTES;
            // A shutdown cannot rule out a future promotion. Keep incomplete traces.
            let keep = end > now
                || tail.promoted
                || (self.used <= cfg.capacity - cfg.priority_reserve
                    && sampled(id, cfg.normal_percent));
            for e in tail.pending {
                if keep {
                    self.stage(e)
                } else {
                    self.used -= e.charge();
                    if e.log_reference {
                        self.ignored += 1
                    } else {
                        self.dropped += 1
                    }
                }
            }
        }
    }
    pub fn accept(
        &mut self,
        cfg: &Config,
        batch: Batch,
        signal: Signal,
        now: Instant,
    ) -> Result<i64, Error> {
        self.expire(cfg, now, false);
        let i = signal as usize;
        let records = batch.records;
        let promoted: HashSet<_> = records
            .iter()
            .filter(|r| r.priority)
            .filter_map(|r| r.trace)
            .collect();
        let priority = |e: &Event| {
            e.priority
                || e.trace.is_some_and(|id| {
                    promoted.contains(&id) || self.tails.get(&id).is_some_and(|t| t.promoted)
                })
        };
        let elevated: Vec<_> = records.iter().map(priority).collect();
        // Preflight the entire export before mutating any counts. A retry must not
        // double count edges or accept a prefix of the priority records. Elevated
        // records are charged first, so they pay for the edges and traces that they
        // share with normal records, which may then be shed.
        let mut edges = HashSet::new();
        let mut ids = HashSet::new();
        let mut cost = |high: bool| -> usize {
            let mut sum = 0;
            for (e, _) in records.iter().zip(&elevated).filter(|(_, h)| **h == high) {
                sum += e.charge();
                if let Some((key, _)) = &e.edge
                    && !self.edges.contains_key(key)
                    && edges.insert(key)
                {
                    sum += edge_charge(key)
                }
                let exemplars = if high { &e.exemplars[..] } else { &[] };
                for id in e.trace.iter().chain(exemplars) {
                    if !self.tails.contains_key(id) && ids.insert(*id) {
                        sum += TAIL_BYTES
                    }
                }
            }
            sum
        };
        let required = self.used + cost(true);
        let normal = cost(false);
        // Normal records and their edges never enter the priority reserve.
        let shed = normal > 0 && required + normal > cfg.capacity - cfg.priority_reserve;
        if self.closed || self.blocked || required > cfg.capacity || (shed && !cfg.partial) {
            self.rejected[i] += records.len() as u64;
            return Err(Error::Busy);
        }
        self.ignored += batch.ignored as u64;
        let mut rejected = 0;
        for (mut e, high) in records.into_iter().zip(elevated) {
            // A shed record leaves no trace state and no topology edge.
            if shed && !high {
                rejected += 1;
                continue;
            }
            if let Some((key, ns)) = e.edge.take() {
                self.edges
                    .entry(key)
                    .or_insert_with_key(|k| {
                        self.used += edge_charge(k);
                        Histogram::default()
                    })
                    .add(ns);
            }
            self.used += e.charge();
            if high {
                for id in e.trace.into_iter().chain(std::mem::take(&mut e.exemplars)) {
                    let tail = self.tail(id, cfg, now);
                    tail.promoted = true;
                    for span in std::mem::take(&mut tail.pending) {
                        self.stage(span)
                    }
                }
            } else if let Some(id) = e.trace {
                self.tail(id, cfg, now).pending.push(e);
                continue;
            }
            self.stage(e);
        }
        self.shed[i] += rejected as u64;
        Ok(rejected)
    }

    pub fn full(&self, cfg: &Config) -> bool {
        self.quads + self.edges.len() * EDGE_QUADS >= cfg.max_quads
    }

    pub fn take(&mut self, cfg: &Config, now: Instant, closing: bool) -> Option<(String, usize)> {
        self.closed |= closing;
        self.expire(cfg, now, closing);
        if !self.edges.is_empty() {
            let at = observed(chrono::Utc::now().timestamp_nanos_opt().unwrap() as u64);
            for (key, h) in self.edges.drain() {
                let mut rdf = h.render(&key, &at);
                // Keep the rendered edge within the charge that admitted it.
                rdf.shrink_to_fit();
                let event = Event {
                    rdf,
                    priority: false,
                    log_reference: false,
                    trace: None,
                    exemplars: vec![],
                    edge: None,
                    quads: EDGE_QUADS,
                };
                self.used = self.used - edge_charge(&key) + event.charge();
                self.ready.push_back(event);
                self.quads += EDGE_QUADS;
            }
        }
        if self.ready.is_empty() {
            return None;
        }
        let mut update = format!("PREFIX sec: <{SEC}> INSERT DATA {{ GRAPH <{TELEMETRY}> {{\n");
        let mut charge = 0;
        let mut remaining = cfg.max_quads;
        while self
            .ready
            .front()
            .is_some_and(|e| charge == 0 || e.quads <= remaining)
        {
            let e = self.ready.pop_front().unwrap();
            charge += e.charge();
            self.quads -= e.quads;
            remaining = remaining.saturating_sub(e.quads);
            update.push_str(&e.rdf);
        }
        update.push_str("} }");
        Some((update, charge))
    }

    pub fn committed(&mut self, charge: usize) {
        self.used -= charge;
        self.blocked = false
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    /// Refuse further exports once no writer remains, and release staged records
    /// that can no longer be committed.
    pub fn exited(&mut self, failed: bool) {
        *self = Self {
            closed: true,
            failures: self.failures + u64::from(failed),
            dropped: self.dropped,
            ignored: self.ignored,
            rejected: self.rejected,
            shed: self.shed,
            ..Self::default()
        };
    }

    pub fn metrics(&self) -> String {
        let mut out = format!(
            "sparkles_otlp_worker_up {}\nsparkles_otlp_worker_failures_total {}\nsparkles_otlp_dropped_events_total{{signal=\"traces\",reason=\"tail\"}} {}\nsparkles_otlp_dropped_events_total{{signal=\"logs\",reason=\"tier2\"}} {}\n",
            u8::from(!self.closed),
            self.failures,
            self.dropped,
            self.ignored
        );
        for (i, name) in ["traces", "logs", "metrics"].iter().enumerate() {
            for (action, count) in [("dropped", self.shed[i]), ("rejected", self.rejected[i])] {
                writeln!(out,"sparkles_otlp_{action}_events_total{{signal=\"{name}\",reason=\"capacity\"}} {count}").unwrap();
            }
        }
        out
    }
}
