//! Opt-in operations on the native dataset prefixes route. Ordinary Fuseki
//! reads still return only stored bindings. Discovery never mutates settings.
//! GET ?packs=true lists packs, ?pack=NAME reads one, and ?discover=true
//! returns the editor map and declarations. POST ?pack=NAME installs a pack.
//! With `target=defaults`, POST merges the pack into the supplied `settings`
//! document and returns the new document for the operator to deploy.
//! A refresh supplies a JSON prefix map for this import only. The server
//! never contacts a registry or accepts a server-side path from a client.
use super::*;
use serde::Deserialize;
use sparkles::access::{GraphAccess, Preparation};
use sparkles_runtime::auth::Endpoint;
use sparkles_runtime::settings::{self, Providers, http, prefixes::PREFIXES};

mod catalog;
pub use catalog::{Bindings, PACKS, pack, shorten};

fn bad(message: impl Into<String>) -> ApiError {
    err_code(StatusCode::BAD_REQUEST, "invalid-prefix-pack", message)
}

fn discover(st: &AppState, ds: &Dataset, opts: QueryOptions, iri: Option<&str>) -> ApiResult<J> {
    let prep = Preparation::for_request(&opts)?;
    let main = ds.main();
    let owner = main.as_deref().unwrap_or(ds);
    let view = ds.store.prepare_read(
        opts.graphs.unwrap_or_else(|| Arc::new(GraphAccess::all())),
        &prep,
    )?;
    let mut discovery = catalog::Discovery::default();
    let snap = view.snapshot_arc();
    // GSPO groups each graph's rows. Check its visibility before looking
    // at any IRI, including the graph name itself. The snapshot already
    // carries the triple mask. The prepared scan also polls on hidden rows.
    let mut graph = None;
    let mut readable = false;
    let mut last = [None; 4];
    prep.scan(&snap, Perm::Gspo, &[], |quad| {
        if graph != Some(quad[3]) {
            graph = Some(quad[3]);
            readable = view.readable_id(&snap, quad[3]);
        }
        if readable {
            for (prev, id) in last.iter_mut().zip(quad) {
                if prev.replace(id) != Some(id) {
                    prep.with_iri(&snap, id, |iri| {
                        if let Some(iri) = iri {
                            discovery.observe(iri);
                        }
                        Ok(())
                    })?;
                }
            }
        }
        Ok(true)
    })?;
    let current = settings::resolved(st, owner, &PREFIXES);
    let mut prefixes = current
        .typed::<settings::prefixes::PrefixMap>(&owner.name)
        .0;
    let discovered = discovery.finish(&prefixes, |name| {
        current.runtime.get(name).is_some()
            || current.base.get(name).is_some()
            || current.locked.iter().any(|p| p.is_empty() || p[0] == name)
    });
    let mut sparql = String::new();
    let mut turtle = String::new();
    for (p, ns) in &discovered {
        use std::fmt::Write;
        writeln!(sparql, "PREFIX {p}: <{ns}>").unwrap();
        writeln!(turtle, "@prefix {p}: <{ns}> .").unwrap();
    }
    prefixes.extend(discovered.clone());
    let curie = iri.and_then(|iri| shorten(&prefixes, iri));
    Ok(
        json!({"prefixes":prefixes, "discovered":discovered, "sparql":sparql, "turtle":turtle, "curie":curie}),
    )
}

/// A registry refresh can update the stems of a named pack only. It cannot
/// introduce new names or aliases for reserved Sparkles namespaces.
pub fn import_pack(name: &str, refresh: Option<Bindings>) -> Result<Bindings, String> {
    let mut entries = pack(name).ok_or_else(|| format!("unknown prefix pack {name:?}"))?;
    if let Some(refresh) = refresh {
        let mut changed = false;
        for (p, ns) in &mut entries {
            if let Some(value) = refresh.get(p) {
                sparkles::store::check_prefix(p, value).map_err(|e| e.to_string())?;
                if sparkles::io::SPARKLES_PREFIXES
                    .iter()
                    .any(|(_, reserved)| value.starts_with(reserved))
                {
                    return Err(format!("reserved namespace for {p}"));
                }
                ns.clone_from(value);
                changed = true;
            }
        }
        if !changed {
            return Err(format!("registry contains no names from {name}"));
        }
    }
    Ok(entries)
}

// Defaults are operator declarations. Transform the supplied document and
// return it to the owner. No HTTP request edits deployment files on disk.
pub fn import_defaults(mut document: J, entries: &Bindings) -> Result<J, String> {
    let locked = "locked-by-config";
    if !document.is_object() {
        return Err("expected a settings object".into());
    }
    if document["server"]["locked"]
        .as_array()
        .is_some_and(|locks| {
            locks.iter().filter_map(J::as_str).any(|path| {
                path == "prefixes" || path.starts_with("prefixes.") || path == "defaults.prefixes"
            })
        })
    {
        return Err(locked.into());
    }
    let settings = if document.get("version").is_some() {
        if document["version"] != 1 || document.get("include").is_some() {
            return Err("expected a standalone version 1 deployment".into());
        }
        for key in ["pinned", "locked"] {
            if let Some(value) = document.get(key) {
                let pins: Vec<String> =
                    serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
                if pins.iter().any(|p| {
                    p == "settings"
                        || p.starts_with("settings.")
                        || p == "defaults.prefixes"
                        || p.starts_with("defaults.prefixes.")
                }) {
                    return Err(locked.into());
                }
            }
        }
        if document["server"]["lockConfig"] == true || document["server"]["readOnly"] == true {
            return Err(locked.into());
        }
        &mut document["settings"]
    } else {
        &mut document
    };
    if settings.is_null() {
        *settings = json!({});
    }
    let parse = |v: &J| settings::Declared::parse(&v.to_string(), Providers::Unchecked);
    let declared = parse(settings)?;
    let patch = defaults_patch(&declared, entries)?;
    for (p, ns) in patch {
        settings["defaults"]["prefixes"][p] = J::String(ns);
    }
    parse(settings)?;
    Ok(document)
}

fn defaults_patch(declared: &settings::Declared, entries: &Bindings) -> Result<Bindings, String> {
    let mut patch = entries.clone();
    for ds in std::iter::once("").chain(declared.dataset_names().map(String::as_str)) {
        let r = settings::resolve(&PREFIXES, declared, ds, json!({}), Providers::Unchecked);
        if ds.is_empty() {
            patch.retain(|p, _| r.base.get(p).is_none());
        }
        if r.locked
            .iter()
            .any(|path| path.is_empty() || patch.contains_key(&path[0]))
            && !patch.is_empty()
        {
            return Err("locked-by-config".into());
        }
    }
    Ok(patch)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    refresh: Option<Bindings>,
    settings: Option<J>,
}

pub(super) async fn handle(
    State(st): St,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: AdminBody,
) -> ApiResult {
    let params = Params::from_query(&uri);
    if !params.has("pack") && !params.has("packs") && !params.has("discover") {
        return dataset_prefixes(State(st), Path(name), principal, method, uri, headers, body)
            .await;
    }
    let ds = dataset(&st, &name)?;
    let Extension(p) = principal.ok_or_else(|| err(StatusCode::FORBIDDEN, "missing principal"))?;
    if params
        .0
        .iter()
        .filter(|(k, _)| matches!(k.as_str(), "pack" | "packs" | "discover"))
        .count()
        != 1
        || params.has("prefix")
        || params.has("uri")
    {
        return Err(bad("select one prefix operation"));
    }
    let answer = if method == Method::GET || method == Method::HEAD {
        if params.get("packs") == Some("true") {
            json!({"packs":PACKS})
        } else if let Some(name) = params.get("pack") {
            json!({"pack":name,"prefixes":import_pack(name,None).map_err(bad)?})
        } else if params.get("discover") == Some("true") {
            if !p.can_at(&name, Endpoint::Query, Level::Read) {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "discovery requires query access",
                ));
            }
            let mut opts = CallerContext::for_caller(&st, &ds, &p).read_options();
            let (cancel, _guard) = cancel_on_drop();
            opts.cancel = Some(cancel);
            blocking(move || discover(&st, &ds, opts, params.get("iri"))).await?
        } else {
            return Err(bad("expected packs=true or discover=true"));
        }
    } else {
        if method != Method::POST || !p.can(&name, Level::Admin) {
            return Err(err(
                StatusCode::FORBIDDEN,
                "prefix pack installation requires dataset admin",
            ));
        }
        http::refuse_read_only(&st)?;
        let pack = params.get("pack").ok_or_else(|| bad("missing pack"))?;
        let request = if body.0.is_empty() {
            Import::default()
        } else {
            serde_json::from_slice::<Import>(&body.0).map_err(|e| bad(e.to_string()))?
        };
        let entries = import_pack(pack, request.refresh).map_err(bad)?;
        if params.all("target").len() > 1 {
            return Err(bad("duplicate target"));
        }
        let target = params.get("target").unwrap_or("dataset");
        if target == "defaults" {
            if !p.has(ServerPerm::ServerAdmin) {
                return Err(err(StatusCode::FORBIDDEN, "defaults require server admin"));
            }
            let locked = || http::locked_error_of("prefixes", &[String::new()], "defaults");
            let entries =
                defaults_patch(&st.settings.declared(), &entries).map_err(|_| locked())?;
            let doc = import_defaults(request.settings.unwrap_or_else(|| json!({})), &entries)
                .map_err(|e| {
                    if e == "locked-by-config" {
                        locked()
                    } else {
                        bad(e)
                    }
                })?;
            json!({"settings":doc})
        } else {
            if target != "dataset" || request.settings.is_some() {
                return Err(bad("use target=defaults for a settings document"));
            }
            let owner = ds.main().unwrap_or(ds);
            let tag = http::if_match(&headers);
            blocking(move || {
                let result = http::apply_with(
                    &st,
                    &owner,
                    &PREFIXES,
                    |cur| {
                        let mut patch = entries;
                        patch.retain(|p, _| {
                            cur.base.get(p).is_none() && cur.runtime.get(p).is_none()
                        });
                        Ok(http::Op::Patch(json!(patch)))
                    },
                    tag.as_deref(),
                    None,
                    None,
                    &p.id(),
                )?;
                Ok(json!({"prefixes":result.effective}))
            })
            .await?
        }
    };
    Ok(Json(answer).into_response())
}

#[cfg(test)]
mod tests;
