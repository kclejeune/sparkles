//! Dashboard definitions are settings. Panel reads have a separate, query-authorized route.
mod provision;
mod query;
mod schema;
#[cfg(test)]
mod tests;

use crate::{AdminBody, ApiError, ApiResult, St, blocking, dataset, err};
use axum::{
    Extension, Json, Router,
    extract::{MatchedPath, Path, Query},
    http::{HeaderMap, Method, StatusCode as S, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value as J, json};
use sha2::{Digest, Sha256};
use sparkles_runtime::{
    auth::{Endpoint, Level, Principal, ServerPerm},
    state::AppState,
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

#[derive(Default)]
struct Storage {
    roots: Vec<PathBuf>,
    generation: Option<provision::Boards>,
    memory: BTreeMap<String, Catalog>,
}
impl Storage {
    fn provisioned(&mut self) -> ApiResult<&provision::Boards> {
        match provision::load(&self.roots) {
            Ok(next) => {
                if self.generation.as_ref() != Some(&next) {
                    for ((dataset, id), document) in &next {
                        tracing::info!(
                            target: "sparkles::audit",
                            event = "dashboard_provisioned",
                            principal = "provisioner",
                            dataset = ?dataset,
                            id,
                            version = 1,
                            digest = %digest(document),
                        );
                    }
                    self.generation = Some(next);
                }
            }
            Err(e) => tracing::error!(error = %format!("{e:#}"), "dashboard reload failed"),
        }
        self.generation
            .as_ref()
            .ok_or_else(|| ApiError::internal("invalid dashboard provisioning"))
    }
}

/// The most bytes of `dashboards.json`, which is what a clone copies.
const MAX_CATALOG_BYTES: usize = sparkles::formats::MAX_SETTINGS_BYTES as usize;
/// The most encoded bytes of the shared dashboards, and of all private ones. Each half has
/// its own limit, so private dashboards never use the space of the shared ones. A file from
/// elsewhere can hold a larger half, so a write checks [`MAX_CATALOG_BYTES`] as well.
const MAX_HALF_BYTES: usize = MAX_CATALOG_BYTES / 2 - 1024;
/// The most revisions of one dashboard.
const MAX_REVISIONS: usize = 100;

/// The bytes of `value` in `dashboards.json`.
fn encoded_bytes(value: &impl Serialize) -> ApiResult<usize> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)
        .map_err(|_| ApiError::internal("cannot encode dashboards"))?;
    Ok(count.0)
}

type Revisions = Vec<J>;
type Entries = BTreeMap<String, Revisions>;
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Catalog {
    version: u32,
    dashboards: Entries,
    private: BTreeMap<String, Entries>,
}
impl Default for Catalog {
    fn default() -> Self {
        Self {
            version: 1,
            dashboards: Entries::new(),
            private: BTreeMap::new(),
        }
    }
}
impl Catalog {
    /// Drop the oldest superseded revisions of the half that was written until that half and
    /// the whole catalog fit their limits. `owner` names the writer of a private dashboard,
    /// which gives up only that owner's revisions. The current revision of a dashboard always
    /// stays, so a write that needs more space than the superseded revisions hold is refused.
    fn fit(&mut self, owner: Option<&str>) -> ApiResult<()> {
        let total = encoded_bytes(self)?;
        let (half, entries) = match owner {
            Some(owner) => (
                encoded_bytes(&self.private)?,
                self.private.entry(owner.to_owned()).or_default(),
            ),
            None => (encoded_bytes(&self.dashboards)?, &mut self.dashboards),
        };
        let mut excess = half
            .saturating_sub(MAX_HALF_BYTES)
            .max(total.saturating_sub(MAX_CATALOG_BYTES));
        while excess > 0 {
            let oldest = entries
                .values_mut()
                .filter(|rows| rows.len() > 1)
                .min_by(|a, b| a[0]["created"].as_str().cmp(&b[0]["created"].as_str()))
                .ok_or_else(|| {
                    err(
                        S::PAYLOAD_TOO_LARGE,
                        "saved dashboards have reached their size limit, delete one first",
                    )
                })?;
            // the revision and the comma after it
            excess = excess.saturating_sub(encoded_bytes(&oldest.remove(0))? + 1);
        }
        Ok(())
    }
    fn metadata(&self, access: &Access, route: &Route) -> (u64, String, String) {
        let id = route.id.as_ref().expect("writes have an id");
        let last = access
            .owner
            .as_ref()
            .and_then(|o| self.private.get(o))
            .and_then(|m| m.get(id))
            .or_else(|| self.dashboards.get(id))
            .and_then(|rows| rows.last());
        let Some(row) = last else {
            return Default::default();
        };
        (
            row["version"].as_u64().unwrap_or_default(),
            row["visibility"].as_str().unwrap_or_default().into(),
            row["digest"].as_str().unwrap_or_default().into(),
        )
    }
    fn read(path: &std::path::Path) -> ApiResult<Self> {
        let data = match std::fs::read_to_string(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            r => r.map_err(|_| ApiError::internal("cannot read dashboards"))?,
        };
        let invalid = || ApiError::internal("invalid dashboards.json");
        let raw = sparkles_runtime::config::parse(path, &data).map_err(|_| invalid())?;
        if raw["version"] != 1 {
            return Err(err(S::BAD_REQUEST, "unsupported dashboards.json version"));
        }
        let c: Self = serde_json::from_value(raw).map_err(|_| invalid())?;
        let shared = c.dashboards.iter().map(|(id, rows)| (id, None, rows));
        let personal = c.private.iter().flat_map(|(owner, entries)| {
            entries
                .iter()
                .map(move |(id, rows)| (id, Some(owner.as_str()), rows))
        });
        for (id, owner, revs) in shared.chain(personal) {
            let Some(last) = revs.last() else {
                return Err(invalid());
            };
            if last["document"]["owner"].as_str() != owner
                || (last["visibility"] == "private") != owner.is_some()
                || owner.is_some() && c.dashboards.contains_key(id)
            {
                return Err(invalid());
            }
            for r in revs {
                let d = &r["document"];
                if d["id"] != *id
                    || schema::validate(d, false).is_err()
                    || r["visibility"] != *d.get("visibility").unwrap_or(&d["scope"])
                    || !r["version"].is_u64()
                    || !r["digest"].is_string()
                {
                    return Err(invalid());
                }
            }
        }
        Ok(c)
    }
}
pub(super) fn routes() -> Router<Arc<AppState>> {
    let roots = std::env::var_os("SPARKLES_DASHBOARD_DIRS")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let storage = Arc::new(Mutex::new(Storage {
        roots,
        ..Default::default()
    }));
    Router::new()
        .route("/api/v1/dashboards", get(handle))
        .route(
            "/api/v1/dashboards/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route("/api/v1/dashboards/{id}/versions", get(handle))
        .route("/api/v1/datasets/{ds}/dashboards", get(handle))
        .route(
            "/api/v1/datasets/{ds}/dashboards/{id}",
            get(handle).put(handle).delete(handle),
        )
        .route(
            "/api/v1/datasets/{ds}/dashboards/{id}/versions",
            get(handle),
        )
        .route("/api/v1/dashboards/validate", post(validate))
        .route("/api/v1/datasets/{ds}/view-explain", post(query::explain))
        .route("/api/v1/datasets/{ds}/dashboard-query", post(query::run))
        .layer(Extension(storage))
        .layer(axum::middleware::map_response(
            |mut res: Response| async move {
                res.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                res
            },
        ))
}
fn parse(h: &HeaderMap, b: &[u8]) -> ApiResult<J> {
    if b.len() > 2 << 20 {
        return Err(err(S::PAYLOAD_TOO_LARGE, "dashboard exceeds 2 MiB"));
    }
    let yaml = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.contains("yaml"));
    let path = if yaml {
        "dashboard.yaml"
    } else {
        "dashboard.json"
    };
    let doc = sparkles_runtime::config::parse(
        path.as_ref(),
        std::str::from_utf8(b).map_err(|_| ApiError::bad_request("expected UTF-8"))?,
    )
    .map_err(|e| err(S::BAD_REQUEST, format!("{e:#}")))?;
    schema::validate(&doc, false).map_err(|e| err(S::BAD_REQUEST, format!("{e:#}")))?;
    Ok(doc)
}
async fn validate(h: HeaderMap, AdminBody(b): AdminBody) -> ApiResult<Json<J>> {
    blocking(move || {
        parse(&h, &b)?;
        Ok(Json(json!({"valid":true,"version":1})))
    })
    .await
}
#[derive(Deserialize)]
struct Selector {
    owner: Option<String>,
    message: Option<String>,
}
#[derive(Deserialize)]
struct Route {
    ds: Option<String>,
    id: Option<String>,
}
struct Access {
    owner: Option<String>,
    admin: bool,
    write: bool,
    server_admin: bool,
    explicit: bool,
    author: String,
}
fn denied() -> ApiError {
    err(S::FORBIDDEN, "dashboard access denied")
}
fn missing() -> ApiError {
    err(S::NOT_FOUND, "dashboard not found")
}
fn conflict() -> ApiError {
    err(S::CONFLICT, "dashboard id unavailable")
}
fn digest(doc: &J) -> String {
    use std::fmt::Write;
    let mut out = String::from("sha256:");
    for byte in Sha256::digest(doc.to_string()) {
        write!(out, "{byte:02x}").unwrap();
    }
    out
}
fn revision(doc: J, number: u64, author: &str, message: Option<&str>) -> J {
    let mut r = json!({
        "version": number,
        "parent": (number > 1).then(|| number - 1),
        "visibility": doc.get("visibility").unwrap_or(&doc["scope"]),
        "created": chrono::Utc::now().to_rfc3339(),
        "author": author,
        "message": message,
        "document": doc
    });
    r["digest"] = digest(&r).into();
    r
}
fn readable(mut d: J, admin: bool) -> J {
    if !admin {
        for p in d["panels"].as_array_mut().unwrap() {
            if let Some(a) = p.get_mut("alerts").and_then(J::as_object_mut) {
                a.remove("notificationRoute");
            }
        }
    }
    d
}
fn keep_routes(old: Option<&J>, mut new: Option<&mut J>) -> ApiResult<()> {
    if new.as_ref().is_some_and(|d| {
        d["panels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["alerts"].get("notificationRoute").is_some())
    }) {
        return Err(denied());
    }
    for p in old
        .and_then(|d| d["panels"].as_array())
        .into_iter()
        .flatten()
    {
        if let Some(route) = p["alerts"].get("notificationRoute") {
            let retained = new
                .as_deref_mut()
                .and_then(|d| d["panels"].as_array_mut())
                .and_then(|a| a.iter_mut().find(|n| n["id"] == p["id"]))
                .ok_or_else(denied)?;
            retained["alerts"]["notificationRoute"] = route.clone();
        }
    }
    Ok(())
}
fn conditions(h: &HeaderMap, tag: Option<&str>) -> ApiResult<()> {
    for (key, required) in [(header::IF_MATCH, true), (header::IF_NONE_MATCH, false)] {
        if let Some(value) = h.get(key) {
            let matches = value
                .to_str()
                .unwrap_or("")
                .split(',')
                .any(|s| tag.is_some_and(|t| s.trim() == "*" || s.trim() == t));
            if required != matches {
                return Err(err(S::PRECONDITION_FAILED, "dashboard changed"));
            }
        }
    }
    Ok(())
}
fn answer(d: J, tag: String, admin: bool, headers: &HeaderMap) -> Response {
    let d = readable(d, admin);
    if headers
        .get(header::ACCEPT)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|accept| {
            accept
                .split(',')
                .next()
                .is_some_and(|s| s.trim().starts_with("application/yaml"))
        })
    {
        return (
            [
                (header::ETAG, tag.as_str()),
                (header::CONTENT_TYPE, "application/yaml"),
            ],
            sparkles_runtime::openapi::to_yaml(&d),
        )
            .into_response();
    }
    ([(header::ETAG, tag)], Json(d)).into_response()
}

#[allow(clippy::too_many_arguments)]
async fn handle(
    st: St,
    Extension(p): Extension<Principal>,
    Extension(storage): Extension<Arc<Mutex<Storage>>>,
    Path(route): Path<Route>,
    matched: MatchedPath,
    Query(q): Query<Selector>,
    method: Method,
    h: HeaderMap,
    AdminBody(b): AdminBody,
) -> ApiResult {
    let server_admin = p.has(ServerPerm::ServerAdmin);
    let mut admin = server_admin;
    let mut write = p.has(ServerPerm::DashboardWrite);
    let (root, key) = if let Some(ds) = &route.ds {
        let d = dataset(&st, ds)?;
        admin = p.can_at(ds, Endpoint::Info, Level::Admin);
        write = p.can_at(ds, Endpoint::Info, Level::Write);
        (
            d.store.root().map(PathBuf::from),
            d.store.dataset_id().to_string(),
        )
    } else {
        (st.catalog.dir().map(PathBuf::from), String::new())
    };
    let explicit = q.owner.or_else(|| {
        h.get("Sparkles-Dashboard-Owner")
            .and_then(|v| v.to_str().ok())
            .map(String::from)
    });
    if explicit.is_some() && !admin {
        return Err(denied());
    }
    let a = Access {
        admin,
        write,
        server_admin,
        explicit: explicit.is_some(),
        owner: explicit.or_else(|| p.identity().map(String::from)),
        author: p.id(),
    };
    let versions = matched.as_str().ends_with("/versions");
    blocking(move || {
        let doc = if method == Method::PUT {
            Some(parse(&h, &b)?)
        } else {
            None
        };
        let mut storage = storage.lock();
        let path = root.map(|r| r.join("dashboards.json"));
        let mut c = match &path {
            Some(path) => Catalog::read(path)?,
            None => storage.memory.get(&key).cloned().unwrap_or_default(),
        };
        let provisioned = storage.provisioned()?;
        for (ds, id) in provisioned.keys() {
            if ds == &route.ds
                && (c.dashboards.contains_key(id) || c.private.values().any(|m| m.contains_key(id)))
            {
                tracing::error!(dataset = ?ds, id, "provisioned dashboard overrides a saved dashboard");
            }
        }
        let previous = (method == Method::DELETE).then(|| c.metadata(&a, &route));
        let response = operate(
            &mut c,
            provisioned,
            &a,
            &route,
            &method,
            &h,
            doc,
            versions,
            q.message.as_deref(),
        )?;
        if method == Method::PUT || method == Method::DELETE {
            let (version, visibility, digest) = previous.unwrap_or_else(|| c.metadata(&a, &route));
            if let Some(path) = path {
                let bytes = serde_json::to_vec(&c)
                    .map_err(|_| ApiError::internal("cannot encode dashboards"))?;
                sparkles::fsutil::write_setting(&path, &bytes)
                    .map_err(|_| ApiError::internal("cannot save dashboards"))?;
            } else {
                storage.memory.insert(key, c);
            }
            tracing::info!(
                target: "sparkles::audit",
                event = "dashboard_changed",
                principal = a.author,
                id = ?route.id,
                dataset = ?route.ds,
                method = %method,
                version,
                visibility,
                digest,
            );
        }
        Ok(response)
    })
    .await
}

#[allow(clippy::too_many_arguments)]
fn operate(
    c: &mut Catalog,
    boards: &provision::Boards,
    a: &Access,
    route: &Route,
    method: &Method,
    h: &HeaderMap,
    doc: Option<J>,
    versions: bool,
    message: Option<&str>,
) -> ApiResult {
    let private = a.owner.as_ref().and_then(|o| c.private.get(o));
    let Some(id) = &route.id else {
        let mut items = vec![];
        let mut add = |d: &J, source: &str, version: u64, writable: bool| {
            items.push(json!({
                "id": d["id"], "title": d["title"], "scope": d["scope"],
                "visibility": d.get("visibility").unwrap_or(&d["scope"]),
                "folder": d["folder"], "tags": d["tags"], "version": version,
                "source": source, "writable": writable
            }));
        };
        if !a.explicit {
            for ((ds, _), d) in boards {
                if ds == &route.ds {
                    add(d, "provisioned", 1, false)
                }
            }
        }
        for (id, rows) in private
            .into_iter()
            .flatten()
            .chain(c.dashboards.iter().filter(|_| !a.explicit))
        {
            if !boards.contains_key(&(route.ds.clone(), id.clone())) {
                let r = rows.last().unwrap();
                add(
                    &r["document"],
                    "saved",
                    r["version"].as_u64().unwrap(),
                    a.write || r["visibility"] == "private",
                );
            }
        }
        return Ok(Json(
            json!({"dashboards":items,"canWrite":a.write,"canCreatePrivate":a.owner.is_some()}),
        )
        .into_response());
    };
    if !schema::slug(id) {
        return Err(missing());
    }
    let reading = matches!(*method, Method::GET | Method::HEAD);
    if let Some(d) = boards.get(&(route.ds.clone(), id.clone())) {
        if !reading {
            if doc.as_ref().is_some_and(|d| d["visibility"] == "private") {
                return Err(conflict());
            }
            return Err(denied());
        }
        if a.explicit {
            return Err(missing());
        }
        if versions {
            return Ok(Json(json!({"versions":[]})).into_response());
        }
        return Ok(answer(
            d.clone(),
            format!("\"{}\"", digest(d)),
            a.server_admin,
            h,
        ));
    }
    let own = private.and_then(|m| m.get(id));
    if a.explicit && own.is_none() {
        return Err(missing());
    }
    let rows = own.or_else(|| c.dashboards.get(id));
    let last = rows.and_then(|r| r.last());
    let old = last.map(|r| &r["document"]);
    let tag = last.map(|r| format!("\"{}\"", r["digest"].as_str().unwrap()));
    if reading {
        let d = old.ok_or_else(missing)?;
        if versions {
            let mut history = vec![];
            for r in rows.unwrap().iter().rev() {
                if r["visibility"] == "private"
                    && r["document"]["owner"].as_str() != a.owner.as_deref()
                {
                    continue;
                }
                let mut m = r.clone();
                let fields = m.as_object_mut().unwrap();
                fields.remove("document");
                if !a.admin {
                    fields.remove("author");
                }
                history.push(m);
            }
            return Ok(Json(json!({"versions":history})).into_response());
        }
        let mut d = d.clone();
        // A directory clone or renamed dataset retains the original settings bytes.
        // Bind dataset-local targets to the catalog name that owns this copy.
        if let Some(ds) = &route.ds {
            d["defaultDataset"] = ds.clone().into();
            for panel in d["panels"].as_array_mut().unwrap() {
                if let Some(targets) = panel["targets"].as_array_mut() {
                    for target in targets {
                        if target.get("dataset").is_some() {
                            target["dataset"] = ds.clone().into();
                        }
                    }
                }
            }
        }
        return Ok(answer(d, tag.unwrap(), a.server_admin, h));
    }
    if method == Method::DELETE {
        if old.is_none() {
            return Err(missing());
        }
        if own.is_none() && !a.write {
            return Err(denied());
        }
        if !a.server_admin {
            keep_routes(old, None)?;
        }
        conditions(h, tag.as_deref())?;
        if own.is_some() {
            c.private
                .get_mut(a.owner.as_ref().unwrap())
                .unwrap()
                .remove(id);
        } else {
            c.dashboards.remove(id);
        }
        return Ok(S::NO_CONTENT.into_response());
    }
    let mut d = doc.ok_or_else(missing)?;
    let scope = if route.ds.is_some() {
        "dataset"
    } else {
        "server"
    };
    if d["id"] != *id
        || d["scope"] != scope
        || route.ds.as_ref().is_some_and(|s| d["defaultDataset"] != *s)
    {
        return Err(err(S::BAD_REQUEST, "dashboard scope or id mismatch"));
    }
    let personal = d["visibility"] == "private";
    if personal {
        let owner = a.owner.as_ref().ok_or_else(denied)?;
        if c.dashboards.contains_key(id) || own.is_none() && private.is_some_and(|m| m.len() >= 200)
        {
            return Err(conflict());
        }
        d["owner"] = owner.clone().into();
    } else {
        if !a.write {
            return Err(denied());
        }
        if c.private
            .iter()
            .any(|(o, m)| Some(o) != a.owner.as_ref() && m.contains_key(id))
        {
            return Err(conflict());
        }
    }
    if !a.server_admin {
        keep_routes(old, Some(&mut d))?;
    }
    conditions(h, tag.as_deref())?;
    let number = last.map_or(1, |r| r["version"].as_u64().unwrap().saturating_add(1));
    let r = revision(d.clone(), number, &a.author, message);
    let tag = format!("\"{}\"", r["digest"].as_str().unwrap());
    let mut history = if own.is_some() {
        c.private
            .get_mut(a.owner.as_ref().unwrap())
            .unwrap()
            .remove(id)
            .unwrap()
    } else {
        c.dashboards.remove(id).unwrap_or_default()
    };
    history.push(r);
    if history.len() > MAX_REVISIONS {
        history.remove(0);
    }
    let map = if personal {
        c.private.entry(a.owner.clone().unwrap()).or_default()
    } else {
        &mut c.dashboards
    };
    map.insert(id.clone(), history);
    c.fit(a.owner.as_deref().filter(|_| personal))?;
    Ok(answer(d, tag, a.server_admin, &HeaderMap::new()))
}
