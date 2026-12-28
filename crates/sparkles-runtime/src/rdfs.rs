//! RDFS on read for a dataset (Fuseki's `--rdfs FILE`, Jena's `ja:DatasetRDFS`): queries
//! match the RDFS closure of each graph with respect to a schema, computed at query time
//! (see [`sparkles::sparql::rdfs`]).
//!
//! The schema is a graph of the dataset, read in the state each query sees, or an RDF
//! document given once, whose closed schema triples are kept. `/api/v1/datasets/{ds}/settings/rdfs` reports,
//! sets and removes the setting, and `serve --rdfs NAME=FILE` sets it at startup. A
//! persistent dataset keeps it in `rdfs.json`, with an uploaded schema in
//! `rdfs-schema.nt`.
//!
//! Authorization (the route table in `auth/routes.rs`): `GET` needs `read` on `{ds}`,
//! `PUT` and `DELETE` need `admin`.

use crate::http::{AdminBody, ApiResult, dataset, err};
use crate::state::Dataset;
use anyhow::{Context, Result};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value as J, json};
use sparkles::io::{RdfFormat, Source};
use sparkles::sparql::rdfs::SchemaSource;
use std::sync::Arc;

type St = State<Arc<crate::state::AppState>>;

pub use sparkles::reasoning::rdfs::NewSchema;
#[cfg(any(test, feature = "failpoints"))]
pub use sparkles::reasoning::rdfs::{SCHEMA_FILE, SETTING_FILE};

/// The triples of an RDF file, its format (and compression) from its name.
pub fn read_file(path: &std::path::Path) -> Result<Vec<oxrdf::Triple>> {
    let (quads, _) = sparkles::io::parse_to_vec(&Source::from_path(path, None)?)?;
    Ok(quads.into_iter().map(oxrdf::Triple::from).collect())
}

/// The triples of an RDF document (the quads of every graph of a quad format).
pub fn parse(bytes: Vec<u8>, format: RdfFormat) -> Result<Vec<oxrdf::Triple>> {
    let (quads, _) = sparkles::io::parse_to_vec(&Source::from_bytes(bytes, format, None))?;
    Ok(quads.into_iter().map(oxrdf::Triple::from).collect())
}

/// Set the dataset's RDFS on read, or with `None` remove it (the library's
/// [`RdfsSetting`](sparkles::handles::RdfsSetting)).
pub fn set(ds: &Dataset, new: Option<NewSchema>) -> Result<()> {
    let setting = ds.dataset.reasoning().rdfs();
    match new {
        Some(n) => setting.set(n)?,
        None => setting.reset()?,
    }
    Ok(())
}

/// The setting for dataset info: `null`, or where the schema comes from.
pub fn info_json(ds: &Dataset) -> J {
    match ds
        .dataset
        .reasoning()
        .rdfs()
        .get()
        .as_deref()
        .map(|r| &r.source)
    {
        None => J::Null,
        Some(SchemaSource::Fixed(_)) => json!({ "source": "upload" }),
        Some(SchemaSource::Graph(g)) => {
            json!({ "source": "graph", "graph": g.as_deref().unwrap_or("default") })
        }
    }
}

/// `GET /api/v1/datasets/{ds}/settings/rdfs`: the setting and the schema it gives at the head.
fn status(ds: &Dataset) -> ApiResult<J> {
    let Some(r) = ds.dataset.reasoning().rdfs().get() else {
        return Ok(json!({ "enabled": false }));
    };
    let schema = r.schema(&ds.store.snapshot())?;
    let [classes, properties, domains, ranges] = schema.counts();
    let mut j = info_json(ds);
    j["enabled"] = true.into();
    j["schema"] = json!({
        "classesWithSuperclasses": classes,
        "propertiesWithSuperproperties": properties,
        "propertiesWithDomains": domains,
        "propertiesWithRanges": ranges,
        "skipped": schema.skipped,
    });
    if schema.skipped > 0 {
        j["warnings"] = json!([format!(
            "{} schema triples with a blank node or a literal were left out",
            schema.skipped
        )]);
    }
    Ok(j)
}

async fn get_rdfs(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(status(&ds)?))
}

/// `PUT /api/v1/datasets/{ds}/settings/rdfs`: `{"graph": IRI | "default"}`, or a schema as an RDF document
/// (Turtle, N-Triples, RDF/XML, JSON-LD, TriG, N-Quads by `Content-Type`).
async fn put_rdfs(
    State(st): St,
    Path(name): Path<String>,
    headers: HeaderMap,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let bad = |m: String| err(StatusCode::BAD_REQUEST, m);
    let new = if ct == "application/json" {
        let v: J = serde_json::from_slice(&body).map_err(|e| bad(e.to_string()))?;
        let g = v["graph"]
            .as_str()
            .ok_or_else(|| bad("expected {\"graph\": IRI or \"default\"}".into()))?;
        if g != "default" {
            oxrdf::NamedNode::new(g).map_err(|e| bad(format!("graph: {e}")))?;
        }
        NewSchema::Graph(g.to_string())
    } else {
        let format = sparkles::sparql::results::rdf_format_from_name(&ct).ok_or_else(|| {
            err(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                format!("unsupported Content-Type '{ct}': send JSON or an RDF document"),
            )
        })?;
        NewSchema::Triples(parse(body.to_vec(), format).map_err(|e| bad(format!("{e:#}")))?)
    };
    set(&ds, Some(new)).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    tracing::info!(target: "sparkles::rdfs", "/{name}: RDFS on read set");
    Ok(Json(status(&ds)?))
}

/// `DELETE /api/v1/datasets/{ds}/settings/rdfs`.
async fn delete_rdfs(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(crate::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    set(&ds, None).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(json!({ "enabled": false })))
}

pub fn routes() -> Router<Arc<crate::state::AppState>> {
    Router::new().route(
        "/api/v1/datasets/{ds}/settings/rdfs",
        get(get_rdfs).put(put_rdfs).delete(delete_rdfs),
    )
}

/// `serve --rdfs NAME=FILE`: the dataset's schema from a file.
pub fn configure(st: &crate::state::AppState, spec: &str) -> Result<()> {
    let (name, file) = spec
        .split_once('=')
        .with_context(|| format!("--rdfs {spec}: expected NAME=FILE"))?;
    let ds = st
        .datasets()
        .get(name)
        .cloned()
        .with_context(|| format!("--rdfs {spec}: no dataset /{name}"))?;
    let triples =
        read_file(std::path::Path::new(file)).with_context(|| format!("--rdfs {spec}"))?;
    set(&ds, Some(NewSchema::Triples(triples)))?;
    Ok(())
}
