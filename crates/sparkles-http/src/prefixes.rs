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
use sparkles_runtime::server_memory;
use sparkles_runtime::settings::prefixes::{PREFIXES, PrefixMap, keeps};
use sparkles_runtime::settings::{self, Providers, http};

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
    let declared = st.settings.declared();
    let current = settings::resolved(st, owner, &PREFIXES);
    let mut prefixes = current.typed::<PrefixMap>(&owner.name).0;
    // The merged layers lose a declared `null`. `keeps` reads the layers as
    // they are written, so a removed name is not offered again.
    let discovered = discovery.finish(&prefixes, |name| {
        current.runtime.get(name).is_some()
            || current.base.get(name).is_some()
            || keeps(&declared, &owner.name, name)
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
pub fn import_defaults(document: J, entries: &Bindings) -> Result<J, String> {
    import_allowed(document, entries, entries)
}

/// [`import_defaults`] for the `entries` of `pack` that the server's own
/// declarations leave. The locks of the document are checked for all of `pack`.
fn import_allowed(mut document: J, pack: &Bindings, entries: &Bindings) -> Result<J, String> {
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
    let mut limit = None;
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
        // The serve loader refuses a document with both sources.
        if !document["server"]["settings"].is_null() {
            return Err(
                "the deployment reads server.settings: import into that settings file".into(),
            );
        }
        limit = serde_json::from_value::<Option<usize>>(document["server"]["maxPrefixes"].clone())
            .map_err(|e| format!("server.maxPrefixes: {e}"))?;
        &mut document["settings"]
    } else {
        &mut document
    };
    if settings.is_null() {
        *settings = json!({});
    }
    let declared = parse_declared(settings, limit)?;
    let layers = &*settings;
    let patch = defaults_patch(&declared, pack, entries, |ds, p| {
        let own = layers["datasets"][ds]["prefixes"].get(p);
        own.or_else(|| layers["defaults"]["prefixes"].get(p))
            .map(J::is_string)
    })?;
    for (p, ns) in patch {
        settings["defaults"]["prefixes"][p] = J::String(ns);
    }
    parse_declared(settings, limit)?;
    Ok(document)
}

/// Check a settings document against the `server.maxPrefixes` of its own
/// deployment, or against the limit of this process when it sets none. The
/// limit in [`settings::Declared::parse`] is always that of this process, so
/// with a limit of its own the prefixes are checked here and the returned
/// declarations hold none of them.
fn parse_declared(settings: &J, limit: Option<usize>) -> Result<settings::Declared, String> {
    let parse = |v: &J| settings::Declared::parse(&v.to_string(), Providers::Unchecked);
    let Some(limit) = limit else {
        return parse(settings);
    };
    let mut rest = settings.clone();
    let strip = |entry: &mut J| {
        if let Some(prefixes) = entry.get_mut("prefixes").filter(|p| p.is_object()) {
            *prefixes = json!({});
        }
    };
    if let Some(entry) = rest.get_mut("defaults") {
        strip(entry);
    }
    if let Some(datasets) = rest.get_mut("datasets").and_then(J::as_object_mut) {
        datasets.values_mut().for_each(strip);
    }
    let declared = parse(&rest)?;
    let well_known = sparkles::io::well_known_prefixes();
    let defaults = settings["defaults"].get("prefixes");
    let datasets = declared.dataset_names().map(|ds| {
        (
            format!("datasets.{ds}"),
            settings["datasets"][ds].get("prefixes"),
        )
    });
    for (label, own) in std::iter::once(("defaults".to_owned(), None)).chain(datasets) {
        let layers: Vec<&J> = defaults.into_iter().chain(own).collect();
        let base =
            settings::resolve_layers(&PREFIXES, &layers, vec![], json!({}), Providers::Unchecked)
                .base;
        let map: PrefixMap =
            serde_json::from_value(base).map_err(|e| format!("{label}.prefixes: {e}"))?;
        for (p, ns) in &map.0 {
            sparkles::store::check_prefix(p, ns).map_err(|e| format!("{label}.prefixes: {e}"))?;
        }
        let count = map
            .0
            .iter()
            .filter(|(p, ns)| well_known.get(*p) != Some(*ns))
            .count();
        if limit > 0 && count > limit {
            return Err(format!(
                "{label}.prefixes: {count} prefixes besides the well-known ones are more than the {limit} allowed (server.maxPrefixes)"
            ));
        }
    }
    Ok(declared)
}

/// Whether the settings file locks `prefix`, by its name or with the whole kind.
fn locks(r: &settings::Resolved, prefix: &str) -> bool {
    r.locked.iter().any(|l| l.is_empty() || l[0] == prefix)
}

/// Whether an import skips `prefix` because a layer names it, either with a
/// binding or with a `null` that removes it. `kept` is the answer of [`keeps`],
/// which reads the layers before the merge drops a `null`. A lock on a name
/// that the declared layers leave unbound has to refuse the import, so such a
/// name is never skipped, whatever the runtime layer holds for it.
fn configured(r: &settings::Resolved, prefix: &str, kept: bool) -> bool {
    r.base.get(prefix).is_some() || (!locks(r, prefix) && (kept || r.runtime.get(prefix).is_some()))
}

/// Refuse a dataset import when a lock covers a name of `pack` that the declared
/// layers leave unbound. [`http::plan`] compares the effective values before and
/// after a write, so it accepts a locked name whose runtime binding the pack only
/// restates. An `If-Match` that no longer holds is reported first, by planning a
/// patch that changes nothing.
fn refuse_locked_removals(
    cur: &settings::Resolved,
    pack: &Bindings,
    if_match: Option<&str>,
    owner: &str,
) -> ApiResult<()> {
    http::plan(cur, http::Op::Patch(json!({})), if_match, owner)?;
    let refused: Vec<String> = pack
        .keys()
        .filter(|p| locks(cur, p) && cur.base.get(p.as_str()).is_none())
        .cloned()
        .collect();
    if refused.is_empty() {
        Ok(())
    } else {
        Err(http::locked_error(&refused, owner))
    }
}

/// The `entries` that neither the well-known prefixes nor the declared defaults
/// name. It refuses a lock on a name of `pack` that the declared layers leave
/// unbound, before it skips any name. `named` reads the layers of a document
/// for a dataset, or for the defaults with an empty name: whether they bind a
/// prefix, or `None` when they do not name it. `declared` can lack the prefixes
/// of such a document.
fn defaults_patch(
    declared: &settings::Declared,
    pack: &Bindings,
    entries: &Bindings,
    named: impl Fn(&str, &str) -> Option<bool>,
) -> Result<Bindings, String> {
    let mut patch = entries.clone();
    for ds in std::iter::once("").chain(declared.dataset_names().map(String::as_str)) {
        let r = settings::resolve(&PREFIXES, declared, ds, json!({}), Providers::Unchecked);
        let bound = |p: &str| named(ds, p).unwrap_or_else(|| r.base.get(p).is_some());
        if pack.keys().any(|p| locks(&r, p) && !bound(p)) {
            return Err("locked-by-config".into());
        }
        if ds.is_empty() {
            patch.retain(|p, _| {
                named(ds, p).is_none() && !configured(&r, p, keeps(declared, ds, p))
            });
        }
        if patch.keys().any(|p| locks(&r, p)) {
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
            // The route also serves plain lookups, which take no memory, so
            // the admission layer gives it no grant. Wait here as a query does.
            if opts.grant.is_none() {
                opts.grant = server_memory::acquire(&st).await?.map(Arc::new);
            }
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
            let allowed = defaults_patch(&st.settings.declared(), &entries, &entries, |_, _| None)
                .map_err(|_| locked())?;
            let document = request.settings.unwrap_or_else(|| json!({}));
            let doc = import_allowed(document, &entries, &allowed).map_err(|e| {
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
                        let tag = tag.as_deref();
                        refuse_locked_removals(cur, &entries, tag, &format!("/{}", owner.name))?;
                        // Both this filter and `cur` read the live declarations.
                        let admits = st.settings.prefix_filter(&owner.name);
                        let mut patch = entries;
                        patch.retain(|p, _| !configured(cur, p, !admits(p)));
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
