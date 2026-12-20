//! Server-admin recovery using only the versions named by an external inventory.
use super::*;
use axum::extract::Request;
use sparkles::sparql::results::LimitedWriter;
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
    export_response(&pins, st.limits.max_admin_body_bytes)
}

fn export_response(pins: &ProtectedVersions, admin_limit: Option<u64>) -> Res {
    // Reserve the compact restore envelope, including the longest legal
    // dataset name (64 ASCII bytes, none requiring JSON escapes).
    const ENVELOPE: u64 = br#"{"inventory":,"target":""}"#.len() as u64 + 64;
    let limit = admin_limit
        .unwrap_or(u64::MAX)
        .min(ProtectedVersions::MAX_BYTES);
    let mut out = LimitedWriter::new(Vec::new(), Some(limit.saturating_sub(ENVELOPE)), None);
    serde_json::to_writer(&mut out, pins).map_err(|e| {
        if e.is_io() {
            code_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "inventory-too-large",
                format!("the inventory and restore envelope exceed the {limit}-byte request limit"),
            )
        } else {
            Fail::from(BackupError::internal(e.to_string()))
        }
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        out.into_inner(),
    )
        .into_response())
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

#[test]
fn protected_export_reserves_restore_bytes_at_both_limits() {
    let mut pins = ProtectedVersions {
        format: 1,
        repository_id: Default::default(),
        name: "good".into(),
        backup_id: Default::default(),
        manifest: "v\"1".into(),
        manifest_sha256: "0".repeat(64),
        blobs: Default::default(),
    };
    let target = "x".repeat(64);
    assert!(crate::state::valid_name(&target));
    for admin in [Some(1024_u64), None] {
        let limit = admin.unwrap_or(16 << 20) as usize;
        let size = serde_json::to_vec(&json!({"inventory": pins, "target": target}))
            .unwrap()
            .len();
        // Only the byte count matters here. Pad the serialized field up to
        // the exact limit without depending on a particular bucket layout.
        pins.manifest.push_str(&"a".repeat(limit - size));
        assert!(export_response(&pins, admin).is_ok());
        pins.manifest.push('x');
        let err = export_response(&pins, admin).unwrap_err();
        assert_eq!(err.0.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}
