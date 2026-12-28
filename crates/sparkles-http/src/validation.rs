//! Write-time validation (SHACL or ShEx): `/api/v1/datasets/{ds}/settings/validation`, per-write options, the
//! `Sparkles-Validation` header and 422 rejections.

use super::*;

#[cfg(feature = "shacl")]
pub use sparkles_runtime::http::validation_ctx::write_options;
pub use sparkles_runtime::http::validation_ctx::{
    SPARKLES_VALIDATION, with_validation, write_options_with_dry_run,
};

#[cfg(any(feature = "shacl", feature = "shex"))]
mod handlers {
    use super::*;
    use sparkles::guard::GuardLanguage;
    use sparkles::handles::GuardOutcome;
    use sparkles_runtime::write_validation::none_json;

    fn status_json(ds: &Dataset) -> J {
        let mut j = match ds.dataset.validation().guard().get() {
            Some(g) => g.json(),
            None => none_json(),
        };
        // a guard over `default`, and the overlay's other sources, validate the union of
        // the graphs when the server serves the union as the default graph
        j["unionDefaultGraph"] = J::Bool(ds.store.snapshot().union_default_graph);
        j
    }

    /// The language a `PUT` body asks for: `language`, or SHACL without one.
    fn language_of(j: &J) -> ApiResult<GuardLanguage> {
        match j.get("language") {
            None | Some(J::Null) => Ok(GuardLanguage::Shacl),
            Some(l) if l == "shacl" => Ok(GuardLanguage::Shacl),
            Some(l) if l == "shex" => Ok(GuardLanguage::Shex),
            Some(l) => Err(err(
                StatusCode::BAD_REQUEST,
                format!("invalid configuration: unknown language {l} (\"shacl\" or \"shex\")"),
            )),
        }
    }

    fn invalid(e: serde_json::Error) -> ApiError {
        err(
            StatusCode::BAD_REQUEST,
            format!("invalid configuration: {e}"),
        )
    }

    /// Set a SHACL configuration (format 1 or 2; written as format 2).
    #[cfg(feature = "shacl")]
    fn set_shacl(ds: &Dataset, j: J) -> ApiResult<GuardOutcome> {
        let cfg: sparkles_shacl::guard::ValidationConfig =
            serde_json::from_value(j).map_err(invalid)?;
        Ok(ds.dataset.validation().guard().set_shacl(cfg)?)
    }

    /// Set a ShEx configuration (format 3; format 2 is also read). Imports resolve as for
    /// `/api/v1/datasets/{ds}/validation/shex`: `file:` IRIs under `--load-dir` (and relative IRIs against it),
    /// http(s) through the outbound policy; there are no inline import bodies or
    /// externs, so an EXTERNAL shape is an error.
    #[cfg(feature = "shex")]
    fn set_shex(st: &AppState, ds: &Dataset, mut j: J) -> ApiResult<GuardOutcome> {
        use sparkles_shex::guard::{self, ShexValidationConfig};
        if let Some(o) = j.as_object_mut() {
            o.entry("format").or_insert(json!(guard::CONFIG_FORMAT));
        }
        let cfg: ShexValidationConfig = serde_json::from_value(j).map_err(invalid)?;
        Ok(ds
            .dataset
            .validation()
            .guard()
            .set_shex(cfg, &resolver(st))?)
    }

    #[cfg(feature = "shex")]
    fn resolver(st: &AppState) -> sparkles_shex::FileResolver {
        let budget = sparkles::outbound::RequestBudget::new(&st.outbound);
        sparkles_shex::FileResolver {
            dirs: match &st.file_loads {
                sparkles::sparql::FileLoads::Under(d) => vec![d.clone()],
                _ => Vec::new(),
            },
            files: st.file_loads.clone(),
            outbound: Some((st.outbound.clone(), budget)),
            limits: st.shex_import_limits,
            ..Default::default()
        }
    }

    #[cfg(all(feature = "shacl", feature = "shex"))]
    fn set_guards(st: &AppState, ds: &Dataset, j: J) -> ApiResult<GuardOutcome> {
        let configs = sparkles::write_guard::parse_configs(j)?;
        Ok(ds
            .dataset
            .validation()
            .guard()
            .set_guards(configs, &resolver(st))?)
    }

    pub(crate) async fn get(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
        let ds = dataset(&st, &name)?;
        Ok(Json(status_json(&ds)))
    }

    pub(crate) async fn put(
        State(st): St,
        Path(name): Path<String>,
        AdminBody(body): AdminBody,
    ) -> ApiResult {
        if st.read_only {
            return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
        }
        let ds = dataset(&st, &name)?;
        let mut j: J = serde_json::from_slice(&body)
            .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
        if let Some(o) = j.as_object_mut() {
            o.remove("updated");
        }
        let language = if j.get("guards").is_some() {
            GuardLanguage::Combined
        } else {
            language_of(&j)?
        };
        blocking(move || {
            let outcome = match language {
                #[cfg(feature = "shacl")]
                GuardLanguage::Shacl => set_shacl(&ds, j)?,
                #[cfg(feature = "shex")]
                GuardLanguage::Shex => set_shex(&st, &ds, j)?,
                #[cfg(all(feature = "shacl", feature = "shex"))]
                GuardLanguage::Combined => set_guards(&st, &ds, j)?,
                #[cfg(not(all(feature = "shacl", feature = "shex")))]
                GuardLanguage::Combined => {
                    return Err(err(
                        StatusCode::NOT_IMPLEMENTED,
                        "combined validation needs both the `shacl` and `shex` features",
                    ));
                }
                #[allow(unreachable_patterns)]
                l => {
                    let _ = (&st, j);
                    return Err(err(
                        StatusCode::NOT_IMPLEMENTED,
                        format!("built without the `{}` feature", l.name()),
                    ));
                }
            };
            match outcome {
                GuardOutcome::NotConforming(s) => Err(ApiError(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "dataset does not conform; fix the data or use mode 'warn' first",
                        "validation": s,
                    }),
                )),
                _ => Ok(Json(status_json(&ds)).into_response()),
            }
        })
        .await
    }

    pub(crate) async fn delete(State(st): St, Path(name): Path<String>) -> ApiResult {
        if st.read_only {
            return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
        }
        let ds = dataset(&st, &name)?;
        blocking(move || {
            // either language's removal takes every validation file away
            ds.dataset.validation().guard().reset()?;
            Ok(StatusCode::NO_CONTENT.into_response())
        })
        .await
    }
}

#[cfg(any(feature = "shacl", feature = "shex"))]
pub(super) use handlers::{
    delete as delete_validation, get as get_validation, put as put_validation,
};

#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) async fn get_validation() -> ApiResult {
    Err(err(
        StatusCode::NOT_IMPLEMENTED,
        "built without the `shacl` and `shex` features",
    ))
}
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as put_validation;
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as delete_validation;
// the routes of the quality record, which `quality` has with a validator
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as timeline;
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as results;
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as backfill;
#[cfg(not(any(feature = "shacl", feature = "shex")))]
pub(super) use get_validation as introduced;

#[cfg(all(test, feature = "shex"))]
#[path = "validation_shex_tests.rs"]
mod shex_tests;
