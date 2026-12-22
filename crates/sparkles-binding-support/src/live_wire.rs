//! Counted rows preserve multiplicity without expanding a large duplicate run.
use serde_json::{Value, json};
use sparkles::incr::{LiveEvent, LiveRow};

fn rows(values: &[LiveRow]) -> Vec<Value> {
    values.iter().map(|r| json!({
        "terms": r.terms.iter().map(|t| t.as_ref().map(ToString::to_string)).collect::<Vec<_>>(),
        "count":r.count, "position":r.position
    })).collect()
}

pub fn event(e: LiveEvent) -> Value {
    match e {
        LiveEvent::Snapshot {
            commit,
            vars,
            rows: r,
            value,
            reset,
        } => json!({
            "event": if reset {"reset"} else {"snapshot"}, "commit":commit, "vars":&*vars,
            "rows":rows(&r), "value":value
        }),
        LiveEvent::Diff {
            commit,
            from,
            removed,
            added,
        } => {
            json!({"event":"diff","commit":commit,"from":from,"removed":rows(&removed),"added":rows(&added)})
        }
        LiveEvent::Value {
            commit,
            from,
            value,
        } => json!({"event":"diff","commit":commit,"from":from,"value":value}),
        LiveEvent::Error { code, message } => {
            json!({"event":"error","code":code,"message":message})
        }
    }
}
