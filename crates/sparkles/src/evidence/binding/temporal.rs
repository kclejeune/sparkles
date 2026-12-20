//! Embedded C27 projection. The local caller supplies the graph boundary
//! explicitly because an embedded dataset has no HTTP settings registry.
use super::*;
use crate::access::{Preparation, Reservation, contract::VerdictPolicy, prepare_bounded_view};
use crate::sparql::{CursorOptions, select_source_cursor};
use crate::valid_time;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    name: String,
    #[serde(deserialize_with = "de_u64")]
    version: u64,
    digest: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    dataset_id: Option<Uuid>,
    branch_id: Option<Uuid>,
    at: String,
    profile: u32,
    candidate: Candidate,
    #[serde(default)]
    parameters: BTreeMap<String, J>,
    claim_graphs: Vec<String>,
    valid_at: Option<String>,
    valid_between: Option<[String; 2]>,
    verdict_policy: Option<VerdictPolicy>,
}

/// Run a digest-pinned SELECT on one committed physical view. The cursor and
/// the metadata join share admission. Unlike the HTTP stream the document
/// bindings retain all returned rows, charged to the same bounded grant.
/// Hold the returned reservation through conversion into the host representation.
pub fn project_validity_bytes(
    main: &Dataset,
    branch: Option<&str>,
    bytes: &[u8],
    control: &Control,
) -> Result<(J, Reservation)> {
    control.check()?;
    check_raw_bytes(bytes, MAX_REVIEW_BYTES)?;
    main.store().check_transaction_caller(None)?;
    let logical = logical_store(main, branch)?;
    let mut opts = main.query_options();
    opts.cancel = Some(control.cancel.flag());
    opts.deadline = control
        .deadline
        .or_else(|| Some(std::time::Instant::now() + std::time::Duration::from_secs(30)));
    opts.max_memory_bytes = Some(64 << 20);
    opts.max_rows_produced = Some(1_000_000);
    opts.allow_service = false;
    opts.forbid_service = true;
    opts.service_cache_mgmt = false;
    let policy = Arc::new(GraphAccess::all());
    opts.graphs = Some(policy.clone());
    let prep = Preparation::for_request(&opts)?;
    let mut held = prep.reserve(4096 + 16 * bytes.len() as u64)?;
    let req: Request = serde_json::from_slice(bytes).map_err(|e| bad("temporal selector", e))?;
    let at = req.at.parse()?;
    let selection = valid_time::selection(
        req.valid_at.as_deref(),
        req.valid_between.as_ref(),
        u64::MAX,
    )?;
    let profile = valid_time::profile(req.profile)
        .ok_or_else(|| Error::invalid("unknown temporal profile"))?;
    if req.claim_graphs.is_empty()
        || req.claim_graphs.len() > 64
        || req
            .claim_graphs
            .iter()
            .enumerate()
            .any(|(i, g)| NamedNode::new(g.as_str()).is_err() || req.claim_graphs[..i].contains(g))
    {
        return Err(Error::invalid(
            "claimGraphs requires 1 to 64 distinct graph IRIs",
        ));
    }
    let dataset = logical.owner_dataset_id();
    let branch = logical.branch_id();
    if req.dataset_id.is_some_and(|id| id != dataset)
        || req.branch_id.is_some_and(|id| id != branch)
    {
        return Err(Error::Conflict("recorded identity is unavailable".into()));
    }
    let stored = main
        .state()
        .queries
        .get_until(
            &req.candidate.name,
            Some(req.candidate.version),
            &mut || prep.check(),
        )?
        .filter(|s| s.version.digest == req.candidate.digest)
        .ok_or_else(|| Error::NotFound("temporal candidate unavailable".into()))?;
    if !stored.definition.kind.is_query()
        || !matches!(
            crate::stored::parse(&stored.definition.query)?,
            spargebra::Query::Select { .. }
        )
    {
        return Err(Error::invalid("temporal candidate must be a SELECT"));
    }
    let bindings = stored
        .definition
        .bind_prepared(&req.parameters, &logical, &mut held)?;
    opts.initial_bindings = bindings.initial;
    opts.list_bindings = bindings.lists;
    let (view, resolved, _) = prepare_bounded_view(main.store(), &logical, &at, policy, &prep)?;
    let mut cursor = select_source_cursor(
        view.read_source(),
        &logical,
        &stored.definition.query,
        &opts,
        &CursorOptions {
            batch_rows: 64,
            ..Default::default()
        },
    )?;
    let claim = cursor
        .variables()
        .iter()
        .position(|v| v == "claim")
        .ok_or_else(|| Error::invalid("temporal candidate must return ?claim"))?;
    let mut remaining = 1_000_000;
    let mut scanned = 0;
    let mut rows = Vec::new();
    while let Some(batch) = cursor.next_batch()? {
        for i in 0..batch.len() {
            scanned += 1;
            if scanned > 100_000 {
                return Err(Error::BudgetExceeded(Budget {
                    kind: BudgetKind::Rows,
                    limit: 100_000,
                    requested: scanned,
                }));
            }
            let row = batch.row(i)?;
            let projection = view.project_validity(
                &logical,
                &resolved,
                row.values()[claim].as_ref(),
                &req.claim_graphs,
                &selection,
                &mut remaining,
            )?;
            if req
                .verdict_policy
                .is_some_and(|policy| !projection.verdict.matches(policy))
            {
                continue;
            }
            let (frame, credit) =
                valid_time::projection_row(&prep, cursor.variables(), row.values(), &projection)?;
            held.merge(credit);
            rows.push(frame);
        }
    }
    prep.check()?;
    let mut response = json!({"datasetId":dataset,"branchId":branch,"commit":view.commit(),
        "profile":req.profile,"profileDigest":crate::jobs::digest_hex(profile.vocabulary.as_bytes()),
        "candidate":req.candidate,"candidateDigest":req.candidate.digest,"validTime":selection,
        "verdictPolicy":req.verdict_policy,"claimGraphs":req.claim_graphs});
    response["rows"] = J::Array(rows);
    Ok((response, held))
}
