//! Bounded debug diagnostics for Ask stages. Timings are inclusive wall time, so a
//! grounding total contains its tool stages and tools contain nested embedding work.
//! These diagnostics do not change the public usage accounting.

use super::Ground;
use crate::mcp::errors::ToolError;
use serde_json::Value;

pub use sparkles_mcp::mcp::profile::{
    Pipeline, Stage, TARGET, Timer, context_tokens, nested, pipeline,
};

/// Tool error codes are static, but an explicit set keeps the diagnostic vocabulary
/// stable when a tool adds a new error. Messages and error details never enter it.
fn error_code(code: &str) -> &'static str {
    match code {
        "timeout" => "timeout",
        "cancelled" => "cancelled",
        "forbidden" => "forbidden",
        "budget-exceeded" => "budget-exceeded",
        "bad-argument" => "bad-argument",
        "not-found" => "not-found",
        _ => "other",
    }
}

pub(super) fn tool(
    stage: Stage,
    call: impl FnOnce() -> Result<Value, ToolError>,
) -> Result<Value, ToolError> {
    let timer = Timer::new(stage, None, None);
    let _entered = timer.span.enter();
    let result = call();
    match &result {
        Ok(v) => timer.finish(
            if matches!(stage, Stage::QueryCheck) && v["ok"] == false {
                "rejected"
            } else {
                "ok"
            },
            "none",
            v["commit"].as_u64(),
        ),
        Err(e) => timer.finish("error", error_code(&e.code), None),
    }
    result
}

pub(super) fn ground(context_tokens: u64, call: impl FnOnce() -> Ground) -> Ground {
    let timer = Timer::new(Stage::Ground, Some(context_tokens), None);
    let _entered = timer.span.enter();
    let ground = call();
    timer.finish(
        if ground.ambiguous.is_some() {
            "ambiguous"
        } else {
            "ok"
        },
        "none",
        None,
    );
    ground
}

pub(super) fn execution<T>(
    call: impl FnOnce() -> Result<(Value, T), ToolError>,
) -> Result<(Value, T), ToolError> {
    let timer = Timer::new(Stage::QueryExecution, None, None);
    let _entered = timer.span.enter();
    let result = call();
    match &result {
        Ok((v, _)) => timer.finish("ok", "none", v["commit"].as_u64()),
        Err(e) => timer.finish("error", error_code(&e.code), None),
    }
    result
}
