//! SHACL validation, built-in SKOS shapes, and forms feature-gate handlers.

#[cfg(feature = "shacl")]
pub(super) use super::forms::{check as forms_check, model as forms_model, save as forms_save};
use super::*;

/// Fuseki's SHACL service: `POST /{ds}/shacl?graph=default|union|<iri>` with the
/// shapes graph as the body; answers with the validation report.
///
/// `target` may repeat, up to [`MAX_FOCUS_NODES`] times, to validate a set of nodes.
/// `shapes=guard` or `shapes=<graph IRI>` takes the shapes from the write-time guard or
/// from a graph of the dataset instead of the body, which must then be empty or a form
/// of further parameters (spec U07 §11.3).
#[cfg(feature = "shacl")]
pub(super) async fn shacl(
    State(st): St,
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    QueryBody(body): QueryBody,
) -> ApiResult {
    use sparkles_runtime::shacl::ReportFormat;
    use sparkles_runtime::validation_common::GraphParam;
    let ds = dataset(&st, &name)?;
    let mut params = Params::from_query(&uri);
    let ct = content_type(&headers);
    // a named source: the body holds no shapes, at most a form of parameters
    let source = params.get("shapes").map(str::to_string);
    let stored_blank_nodes = match params.get("storedBlankNodes") {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "storedBlankNodes must be true or false",
            ));
        }
    };
    if stored_blank_nodes && source.is_some() {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "storedBlankNodes applies only to an inline RDF draft, not shapes=",
        ));
    }
    let mut body = body;
    if source.is_some() {
        if ct == "application/x-www-form-urlencoded" {
            params.extend_form(&body);
            body = Default::default();
        } else if !body.iter().all(u8::is_ascii_whitespace) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "give the shapes in the body or name them with shapes=, not both",
            ));
        }
    }
    // Turtle unless the content type names another RDF syntax or SHACLC
    // (`text/shaclc`); curl's default `application/x-www-form-urlencoded` is Turtle, and
    // so is `text/plain`, as Turtle is a superset of N-Triples
    let format = match ct.as_str() {
        "text/plain" => sparkles_shacl::ShapesSyntax::default(),
        ct => sparkles_shacl::ShapesSyntax::from_media_type(ct).unwrap_or_default(),
    };
    if stored_blank_nodes && format == sparkles_shacl::ShapesSyntax::Compact {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "storedBlankNodes needs RDF with explicit blank labels, not SHACLC",
        ));
    }
    let guard_shapes =
        match source.as_deref() {
            None => None,
            Some("guard") => {
                if params.has("graph") {
                    return Err(err(
                        StatusCode::BAD_REQUEST,
                        "shapes=guard validates the guard's data graph: leave out graph",
                    ));
                }
                match ds.validation.read().as_ref() {
                Some(g) => Some(g.shacl().cloned().ok_or_else(|| {
                    err(StatusCode::BAD_REQUEST, format!(
                            "the write-time guard of /{} validates ShEx: use /{}/shex?schema=guard",
                            ds.name, ds.name
                        ))
                })?),
                None => {
                    return Err(err(
                        StatusCode::NOT_FOUND,
                        format!("/{} has no write-time validation", ds.name),
                    ));
                }
            }
            }
            Some(iri) => {
                oxrdf::NamedNode::new(iri).map_err(|e| {
                    err(
                        StatusCode::BAD_REQUEST,
                        format!("invalid shapes '{iri}' (guard or a graph IRI): {e}"),
                    )
                })?;
                None
            }
        };
    let shapes_graph = source.filter(|s| s != "guard");
    let graph = GraphParam::parse(params.get("graph").unwrap_or("default"))
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    // Fuseki's `?target=`: validate one node, an IRI or a prefixed name of the dataset's
    // prefixes; repeated, a set of nodes
    let given = params.all("target");
    if given.len() > MAX_FOCUS_NODES {
        return Err(err(
            StatusCode::BAD_REQUEST,
            format!(
                "too many targets: {} (at most {MAX_FOCUS_NODES})",
                given.len()
            ),
        ));
    }
    let bound = sparkles_runtime::settings::prefixes::bound(&st, &ds);
    let targets = given
        .iter()
        .map(|t| shacl_target(t, &bound))
        .collect::<ApiResult<Vec<_>>>()?;
    let rfmt = match params.get("format") {
        Some(f) => ReportFormat::from_name(f).ok_or_else(|| {
            err(
                StatusCode::BAD_REQUEST,
                format!("unknown report format '{f}'"),
            )
        })?,
        None => {
            let accept = headers
                .get(header::ACCEPT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("*/*");
            negotiate(accept, &ReportFormat::OFFERS)
                .and_then(|i| ReportFormat::from_name(ReportFormat::OFFERS[i]))
                .unwrap_or(ReportFormat::Rdf(RdfFormat::Turtle))
        }
    };
    let use_inferred = reasoning_mode(&ds, &params).reads_inferences();
    let has_inferred = ds.read_reasoning().is_some();
    let timeout = timeout_param(&st, &params);
    let at = history::at_param(&params)?;
    // a client that disconnects stops the validation at its next check
    let (cancel, _cancel_on_drop) = cancel_on_drop();
    let max_bytes = st.limits.max_result_bytes;
    let max_results = sparkles_runtime::validation_common::max_results(&st.limits);
    let too_large = move |requested: u64| -> ApiError {
        Error::BudgetExceeded(sparkles::Budget {
            kind: BudgetKind::ResultBytes,
            limit: max_bytes.unwrap_or(u64::MAX),
            requested,
        })
        .into()
    };
    blocking(move || {
        let past = QueryOptions {
            timeout: Some(timeout),
            cancel: Some(cancel.clone()),
            ..Default::default()
        };
        let (snap, resolved) = history::snapshot_for(&ds, at.as_ref(), &past)?;
        let inferred = has_inferred.then_some(INFERRED_GRAPH);
        // the shapes, and the data graph they are validated on
        let (shapes, mut opts) = if let Some(g) = &guard_shapes {
            // the guard's shapes as they are now, on its data graph at the state read
            let Some(o) = g.data_graph_options(&snap) else {
                // none of the guard's data graphs exists: nothing to validate
                let empty = sparkles_shacl::ValidationReport {
                    conforms: true,
                    results: Vec::new(),
                };
                let buf = sparkles_runtime::shacl::write_report(&empty, rfmt)?;
                let resp = ([(header::CONTENT_TYPE, rfmt.media_type())], buf).into_response();
                let resp = with_commit(resp, &ds, snap.commit);
                return Ok(history::history_headers(resp, resolved.as_ref(), &uri));
            };
            (g.shapes(), o)
        } else {
            let shapes = match &shapes_graph {
                Some(iri) => {
                    if !sparkles_runtime::validation_common::graph_exists(&snap, iri) {
                        return Err(err(
                            StatusCode::NOT_FOUND,
                            format!("no such shapes graph: <{iri}>"),
                        ));
                    }
                    sparkles_shacl::Shapes::from_store_graphs_with(
                        &snap,
                        std::slice::from_ref(iri),
                        None,
                    )
                    .map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?
                }
                None => {
                    let text = std::str::from_utf8(&body)
                        .map_err(|_| err(StatusCode::BAD_REQUEST, "shapes graph is not UTF-8"))?;
                    let parsed = if stored_blank_nodes {
                        sparkles_shacl::syntax::read_document(text, format, None).and_then(|doc| {
                            sparkles_shacl::Shapes::from_graph_with_stored_blank_nodes(doc.graph)
                        })
                    } else {
                        sparkles_shacl::Shapes::parse(text, format, None)
                    };
                    parsed.map_err(|e| err(StatusCode::BAD_REQUEST, format!("{e:#}")))?
                }
            };
            if let GraphParam::Named(iri) = &graph
                && !sparkles_runtime::validation_common::graph_exists(&snap, iri)
            {
                return Err(err(
                    StatusCode::NOT_FOUND,
                    format!("no such graph: <{iri}>"),
                ));
            }
            let mut opts =
                sparkles_runtime::shacl::validate_options(&snap, &graph, inferred, use_inferred)?;
            // a shapes graph of the dataset is not part of the data it validates
            if let Some(iri) = &shapes_graph {
                opts.exclude_graphs.push(iri.clone());
            }
            (std::sync::Arc::new(shapes), opts)
        };
        opts.timeout = Some(timeout);
        opts.cancellation = Some(sparkles::task::Cancellation::from_flags([cancel]));
        opts.max_results = max_results;
        opts.pool = sparkles_runtime::validation_common::validation_pool();
        let t = std::time::Instant::now();
        let _validate = tracing::info_span!(target: "sparkles::http", "shacl.validate").entered();
        let report = match targets.as_slice() {
            [] => sparkles_shacl::validate(&snap, &shapes, &opts),
            [node] => sparkles_shacl::validate_node(&snap, &shapes, node, &opts),
            nodes => sparkles_shacl::validate_nodes(&snap, &shapes, nodes, &opts),
        }
        .map_err(|e| {
            let msg = format!("{e:#}");
            if let Some(r) = e.downcast_ref::<sparkles_shacl::TooManyResults>() {
                // the report would be at least this large
                return too_large(
                    (r.limit as u64 + 1) * sparkles_runtime::validation_common::MIN_RESULT_BYTES,
                );
            }
            if e.is::<Error>() {
                ApiError::from(e)
            } else if msg.contains("timed out") {
                err(StatusCode::REQUEST_TIMEOUT, msg)
            } else if msg.contains("cancelled") {
                ApiError::from(Error::Cancelled)
            } else {
                err(StatusCode::BAD_REQUEST, msg)
            }
        })?;
        tracing::debug!(
            target: "sparkles::http",
            "SHACL validation of /{} in {:?}: {} results",
            ds.name,
            t.elapsed(),
            report.results.len()
        );
        let buf = sparkles_runtime::shacl::write_report(&report, rfmt)?;
        drop(report);
        if max_bytes.is_some_and(|m| buf.len() as u64 > m) {
            return Err(too_large(buf.len() as u64));
        }
        let resp = ([(header::CONTENT_TYPE, rfmt.media_type())], buf).into_response();
        let resp = with_commit(resp, &ds, snap.commit);
        let resp = history::history_headers(resp, resolved.as_ref(), &uri);
        let inferences = if guard_shapes.is_some() {
            opts.extra_graphs.iter().any(|g| g == INFERRED_GRAPH)
        } else {
            has_inferred && use_inferred
        };
        Ok(with_inferences(resp, &ds, inferences, snap.commit, false))
    })
    .await
}

/// The most focus nodes one validation request may name (`target` of `/{ds}/shacl`, the
/// associations of a `/{ds}/shex` shape map under `schema=guard`).
#[cfg_attr(not(any(feature = "shacl", feature = "shex")), allow(dead_code))]
pub const MAX_FOCUS_NODES: usize = 1000;

/// The node of a SHACL `?target=`: a prefixed name of `prefixes` expanded, an IRI in
/// angle brackets or bare, or a blank node label `_:b…` of a stored blank node.
#[cfg(any(feature = "shacl", feature = "shex"))]
pub(super) fn shacl_target(
    t: &str,
    prefixes: &std::collections::BTreeMap<String, String>,
) -> ApiResult<oxrdf::Term> {
    if let Some(label) = t.strip_prefix("_:") {
        return oxrdf::BlankNode::new(label)
            .map(oxrdf::Term::BlankNode)
            .map_err(|e| {
                err(
                    StatusCode::BAD_REQUEST,
                    format!("invalid target '{t}': {e}"),
                )
            });
    }
    let iri = if let Some(inner) = t.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        inner.to_string()
    } else {
        match t.split_once(':') {
            Some((p, local)) if !local.starts_with("//") => match prefixes.get(p) {
                Some(ns) => format!("{ns}{local}"),
                None => t.to_string(),
            },
            _ => t.to_string(),
        }
    };
    oxrdf::NamedNode::new(iri)
        .map(oxrdf::Term::NamedNode)
        .map_err(|e| {
            err(
                StatusCode::BAD_REQUEST,
                format!("invalid target '{t}': {e}"),
            )
        })
}

/// `GET /$/skos/shapes`: the built-in SKOS shapes as Turtle (`sparkles::skos`).
pub(super) async fn skos_shapes() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/turtle; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        sparkles::skos::SHAPES,
    )
        .into_response()
}

#[cfg(not(feature = "shacl"))]
pub(super) async fn forms_model() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `shacl` feature",
    ))
}

#[cfg(not(feature = "shacl"))]
pub(super) async fn forms_check() -> ApiResult {
    forms_model().await
}

#[cfg(not(feature = "shacl"))]
pub(super) async fn forms_save() -> ApiResult {
    forms_model().await
}

#[cfg(not(feature = "shacl"))]
pub(super) async fn shacl() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `shacl` feature",
    ))
}
