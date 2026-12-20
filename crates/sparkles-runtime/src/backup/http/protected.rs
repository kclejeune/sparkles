//! Server-admin recovery using only the versions named by an external inventory.
use super::*;
use axum::extract::Request;
use sparkles_backup::{CheckLevel, Ctl, ProtectedVersions};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    inventory: ProtectedVersions,
    target: String,
}

async fn body<T: DeserializeOwned>(st: &AppState, req: Request) -> Result<T, Fail> {
    let json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|s| {
            s.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        });
    if !json {
        return Err(code_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "invalid-request",
            "expected application/json".into(),
        ));
    }
    let bytes = crate::http::read_admin_body_capped(
        req.into_body(),
        &st.limits,
        ProtectedVersions::MAX_BYTES,
        "Object Lock inventory",
    )
    .await
    .map_err(|e| Fail(Box::new(e.into_response())))?;
    Ok(parse(&bytes)?)
}

fn validate(name: &str, inventory: &ProtectedVersions) -> Result<(), Fail> {
    if inventory.name != name || !layout::valid_backup_name(name) {
        return Err(BackupError::new(
            Code::InvalidRequest,
            "inventory does not match the requested backup",
        )
        .into());
    }
    Ok(())
}

pub(super) async fn export(State(st): St, Path((repo, name)): Path<(String, String)>) -> Res {
    if !layout::valid_backup_name(&name) {
        return Err(BackupError::new(Code::InvalidName, "invalid backup name").into());
    }
    let b = backups(&st)?;
    let _admission = b.admit()?;
    let r = b.open_repo(&repo).await?;
    let pins = r.protected_versions(&name, &Ctl::default()).await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(pins)).into_response())
}

pub(super) async fn check(
    State(st): St,
    Path((repo, name)): Path<(String, String)>,
    request: Request,
) -> Res {
    let b = backups(&st)?;
    let _admission = b.admit()?;
    let pins: ProtectedVersions = body(&st, request).await?;
    validate(&name, &pins)?;
    let r = b.open_repo(&repo).await?;
    let keys = pins.check_visibility(&r, &Ctl::default()).await?;
    Ok(Json(json!({"shadowedObjects": keys})).into_response())
}

pub(super) async fn restore(
    State(st): St,
    Extension(p): Extension<Principal>,
    Path((repo, name)): Path<(String, String)>,
    request: Request,
) -> Res {
    writable_server(&st)?;
    let b = backups(&st)?;
    // Bound simultaneous inventory decodes and pinned manifest downloads
    // with the same admission that the task holds until publication.
    let admission = b.admit()?;
    let Restore { inventory, target } = body(&st, request).await?;
    validate(&name, &inventory)?;
    if !crate::state::valid_name(&target) {
        return Err(BackupError::new(Code::InvalidName, "invalid target dataset name").into());
    }
    let r = b.open_repo(&repo).await?;
    let m = inventory.verify_manifest(&r, &Ctl::default()).await?;
    let req = RestoreRequest {
        target: Some(target),
        identity: Identity::New,
        check: CheckLevel::Full,
        ..Default::default()
    };
    // Keep this repository operation server-scoped even when a dataset
    // happens to have the name recorded by the original backup.
    enqueue_restore(
        st,
        p,
        String::new(),
        repo,
        m,
        req,
        Some((inventory, admission)),
    )
    .await
}
