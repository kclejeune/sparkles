use axum::http::Uri;

/// Return the HTTP or HTTPS origin allowed by the map style's content security policy.
/// The CLI rejects relative URLs and credentials before starting the server.
pub fn map_style_origin(url: &str) -> anyhow::Result<String> {
    let bad = || anyhow::anyhow!("--map-style-url: {url:?} is not an absolute http(s) URL");
    let uri: Uri = url.parse().map_err(|_| bad())?;
    let scheme = uri.scheme_str().ok_or_else(bad)?.to_ascii_lowercase();
    let authority = uri.authority().ok_or_else(bad)?;
    if !matches!(scheme.as_str(), "http" | "https")
        || authority.as_str().contains('@')
        || authority.host().is_empty()
    {
        return Err(bad());
    }
    Ok(format!(
        "{scheme}://{}",
        authority.as_str().to_ascii_lowercase()
    ))
}
