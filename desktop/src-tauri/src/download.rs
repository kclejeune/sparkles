//! Save an authenticated entity response to a user-chosen file. WebKitGTK
//! does not reliably save synthetic download anchors in an embedded view.
use crate::{
    report,
    server::{SAVE, Window},
};
use anyhow::{Context, Result};
use axum::{
    Extension, Router,
    body::Body,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use http_body_util::BodyExt;
use std::path::Path;
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use tokio::io::AsyncWriteExt;

fn suggestion(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || !matches!(ext, "ttl" | "nt" | "rdf" | "jsonld" | "ofn")
    {
        return None;
    }
    // A SKOS notation can start with a dot. Avoid suggesting a hidden file.
    if stem.starts_with('.') {
        Some(format!("entity.{ext}"))
    } else {
        Some(name.to_owned())
    }
}

pub fn routes<F>(
    save: impl FnOnce(Window, String, Body) -> F + Clone + Send + Sync + 'static,
) -> Router
where
    F: Future<Output = StatusCode> + Send + 'static,
{
    Router::new().route(
        SAVE,
        post(
            move |Extension(access): Extension<Window>, headers: HeaderMap, body: Body| async move {
                let Some(name) = headers
                    .get("X-Sparkles-Filename")
                    .and_then(|h| h.to_str().ok())
                    .and_then(suggestion)
                else {
                    return StatusCode::BAD_REQUEST;
                };
                save(access, name, body).await
            },
        ),
    )
}

pub async fn dialog(app: AppHandle, access: Window, name: String, body: Body) -> StatusCode {
    let Some(window) = app.get_webview_window(&access.label) else {
        return StatusCode::CONFLICT;
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_parent(&window)
        .set_title("Save RDF")
        .set_file_name(name)
        .save_file(move |file| {
            let _ = tx.send(file);
        });
    let result: Result<StatusCode> = async {
        if let Some(choice) = rx.await? {
            let path = choice.into_path()?;
            let temp = receive(&path, body).await?;
            let Some(result) = access.while_current(|| temp.persist(path)) else {
                return Ok(StatusCode::CONFLICT);
            };
            result?;
        }
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    result.unwrap_or_else(|error| {
        report(&app, Err(error));
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

// A cancelled request must not leave a partial file or truncate an existing one.
async fn receive(path: &Path, mut body: Body) -> Result<tempfile::TempPath> {
    let temp =
        tempfile::NamedTempFile::new_in(path.parent().context("Missing destination directory")?)?;
    let (file, temp) = temp.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame?.into_data() {
            file.write_all(&data).await?;
        }
    }
    file.flush().await?;
    drop(file);
    Ok(temp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_dot_notation_gets_a_visible_filename_in_the_requested_format() {
        for ext in ["ttl", "nt", "rdf", "jsonld", "ofn"] {
            assert_eq!(
                suggestion(&format!(".42.{ext}")),
                Some(format!("entity.{ext}"))
            );
        }
        assert!(suggestion(".42.exe").is_none());
        assert!(suggestion("../outside.ttl").is_none());
    }

    #[tokio::test]
    async fn only_suggest_a_filename_and_save_the_complete_rdf() -> Result<()> {
        assert_eq!(
            suggestion("Professor.ttl").as_deref(),
            Some("Professor.ttl")
        );
        for invalid in ["../outside.ttl", "C:\\data.ttl", ".profile", "run.cmd"] {
            assert!(suggestion(invalid).is_none());
        }
        let dir = tempfile::tempdir()?;
        let dest = dir.path().join("chosen.ttl");
        let rdf = "<urn:s> <urn:p> <urn:o> .";
        std::fs::write(&dest, "previous")?;
        drop(receive(&dest, Body::from("cancelled")).await?);
        assert_eq!(std::fs::read_to_string(&dest)?, "previous");
        assert_eq!(std::fs::read_dir(dir.path())?.count(), 1);
        receive(&dest, Body::from(rdf)).await?.persist(&dest)?;
        assert_eq!(std::fs::read_to_string(dest)?, rdf);
        Ok(())
    }
}
