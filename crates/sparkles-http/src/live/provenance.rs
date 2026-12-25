//! A one-off annotated SELECT uses a private circuit and returns a SPARQL
//! JSON binding per occurrence. The response owns its transfer credit.
use super::*;
use sparkles::incr::{Atom, Circuit, Kind, Provenance};
use sparkles::sparql::QueryPhase;
use sparkles::task::Control;

/// The rows between two reports of a query's live progress.
const PROGRESS_ROWS: u64 = 256;

// Include JSON maps, their temporary copies in json! and the escaped
// encoding (up to six bytes per input byte, with Vec growth). Embedded
// triple terms contain a separate JSON object for each component.
fn term_scratch(mut term: &oxrdf::Term) -> u64 {
    let mut bytes = (sparkles::explain::term_bytes(term) as u64)
        .saturating_mul(20)
        .saturating_add(4096);
    while let oxrdf::Term::Triple(triple) = term {
        bytes = bytes.saturating_add(4 * 4096);
        term = &triple.object;
    }
    bytes
}

pub(crate) fn query(
    st: &AppState,
    ds: &Dataset,
    text: &str,
    opts: &QueryOptions,
    params: &Params,
    limit: Option<u64>,
) -> ApiResult {
    if params.get("provenance") != Some("why")
        || !opts.default_graph_uris.is_empty()
        || !opts.named_graph_uris.is_empty()
        || opts.reasoning.is_some()
        || opts.rdfs.is_some()
        || !opts.default_graph_extra.is_empty()
    {
        return Err(bad(
            "provenance=why requires a SELECT over stored data without protocol dataset overrides",
        ));
    }
    let mut control = opts
        .cancel
        .clone()
        .map(Control::with_cancel)
        .unwrap_or_default();
    control.deadline = opts
        .deadline
        .into_iter()
        .chain(opts.timeout.and_then(|t| Instant::now().checked_add(t)))
        .min();
    let at = history::at_param(params)?;
    let (snap, _) = history::snapshot_for(ds, at.as_ref(), opts)?;
    let snap = sparkles::sparql::with_union_default(snap, opts);
    let (query, opts) = sparkles::sparql::parse_query_for(text, opts)?;
    // The circuit's annotated rows come without an order. A one-off query has
    // ordered result semantics and must never silently discard the order.
    if let spargebra::Query::Select { pattern, .. } = &query {
        use spargebra::algebra::GraphPattern as G;
        let mut outer = pattern;
        while let G::Distinct { inner } | G::Reduced { inner } | G::Project { inner, .. } = outer {
            outer = inner;
        }
        if matches!(outer, G::OrderBy { .. } | G::Slice { .. }) {
            return Err(bad(
                "annotated results require an unordered SELECT without a slice",
            ));
        }
    }
    let whole = sparkles::incr::runtime::whole_reason_on(opts.graphs.as_ref(), &snap);
    let plan = sparkles::incr::compile(&query, whole)?;
    if plan.kind != Kind::Select
        || plan.dataset.is_some()
        || plan.root.has_recompute()
        || plan.root.result_window().is_some()
    {
        return Err(bad(
            "provenance requires an incremental unordered SELECT without FROM",
        ));
    }
    let mut circuit = Circuit::new(plan, opts.graphs.clone());
    circuit.set_pool(
        opts.pool.clone(),
        opts.grant.as_ref().map(|g| g.memory_parent()),
    );
    circuit.max_memory_bytes = opts.max_memory_bytes;
    circuit.aggregate_errors = opts.aggregate_errors;
    circuit.set_provenance(Provenance::why())?;
    // The circuit evaluates the whole query before the first row, outside the engine's
    // query context, so the list of running queries learns its progress from here.
    if let Some(telemetry) = &opts.telemetry {
        telemetry.set_phase(QueryPhase::Executing);
        telemetry.set_memory_bytes(circuit.live_bytes());
    }
    circuit.build(snap, &control)?;
    let report = |rows: u64| {
        if let Some(telemetry) = &opts.telemetry {
            telemetry.set_rows_emitted(rows);
            telemetry.set_phase(QueryPhase::Streaming);
            telemetry.set_memory_bytes(circuit.live_bytes());
        }
    };
    report(0);
    let mut response = circuit.scratch_lease();
    let vars = circuit.columns_charged(&mut response)?;
    let names = vars
        .iter()
        .fold(0u64, |n, v| n.saturating_add(v.len() as u64 + 64))
        .saturating_mul(16);
    if vars.iter().any(|v| v == "provenance") {
        return Err(bad("provenance is reserved in annotated bindings"));
    }
    let mut out = Vec::new();
    let mut credit = st
        .admission
        .response_meter()
        .reserve(0)
        .map_err(Error::from)?;
    let mut n = 0u64;
    let mut append = |bytes: &[u8]| -> sparkles::Result<()> {
        let size = out.len().saturating_add(bytes.len());
        if limit.is_some_and(|max| size as u64 > max) {
            return Err(sparkles::incr::error(
                "over-budget",
                "annotated result exceeds the response limit",
            ));
        }
        if size > credit.bytes() {
            let target = size.max(credit.bytes().saturating_mul(2)).max(1024);
            // Reallocation can temporarily retain both buffers.
            let old = credit.bytes();
            response.try_reserve(target as u64)?;
            credit.grow(target - old)?;
            out.reserve_exact(target - out.len());
            response.release(old as u64);
        }
        out.extend_from_slice(bytes);
        Ok(())
    };
    append(br#"{"head":{"vars":"#)?;
    {
        let mut header = circuit.scratch_lease();
        header.try_reserve(names)?;
        append(json!(vars).to_string().as_bytes())?;
    }
    append(br#"},"results":{"bindings":["#)?;
    circuit.visit_support(&control, |row, weight, annotation, facts| {
        let mut scratch = circuit.scratch_lease();
        scratch.try_reserve(names.saturating_add(4096))?;
        for term in row.iter().flatten() {
            scratch.try_reserve(term_scratch(term))?;
        }
        for witness in &annotation.witnesses {
            scratch.try_reserve(256)?;
            for atom in witness.atoms() {
                control.check()?;
                scratch.try_reserve(4096)?;
                if let Atom::Fact(key) = atom {
                    let (terms, graph) = &facts[key];
                    for term in terms.iter().chain(graph) {
                        scratch.try_reserve(term_scratch(term))?;
                    }
                }
            }
        }
        let mut binding = serde_json::Map::new();
        for (var, term) in vars.iter().zip(row) {
            if let Some(term) = term {
                binding.insert(var.clone(), results::term_json(term));
            }
        }
        let mut witnesses = Vec::with_capacity(annotation.witnesses.len());
        for witness in &annotation.witnesses {
            let mut atoms = Vec::with_capacity(witness.atoms().len());
            for atom in witness.atoms() {
                control.check()?;
                atoms.push(match atom {
                    Atom::Fact(key) => {
                        let ([s, p, o], graph) = &facts[key];
                        json!({
                            "subject": results::term_json(s),
                            "predicate": results::term_json(p),
                            "object": results::term_json(o),
                            "graph": graph.as_ref().map(results::term_json)
                        })
                    }
                    Atom::Absent(absence) => json!({
                        "absent": {
                            "node": absence.node,
                            "bindings": format!("{:032x}", absence.bindings.as_u128())
                        }
                    }),
                });
            }
            witnesses.push(atoms);
        }
        binding.insert(
            "provenance".into(),
            json!({
                "count": annotation.count,
                "witnesses": witnesses,
                "witnessesTruncated": annotation.truncated
            }),
        );
        let bytes = J::Object(binding).to_string();
        for _ in 0..weight {
            control.check()?;
            if opts.max_rows.is_some_and(|max| n >= max as u64)
                || opts.max_rows_produced.is_some_and(|max| n >= max)
            {
                return Err(sparkles::incr::error(
                    "over-budget",
                    "annotated result exceeds row limit",
                ));
            }
            if n != 0 {
                append(b",")?;
            }
            append(bytes.as_bytes())?;
            n += 1;
            if n.is_multiple_of(PROGRESS_ROWS) {
                report(n);
            }
        }
        Ok(())
    })?;
    report(n);
    append(b"]}}")?;
    Ok((
        [(header::CONTENT_TYPE, "application/sparql-results+json")],
        credit.attach(out.into()),
    )
        .into_response())
}
