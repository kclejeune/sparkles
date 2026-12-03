//! CLI wrapper and server-level OpenAPI parity/contract tests. The OpenAPI 3.1 document
//! is built in [`sparkles_openapi`] and served by [`sparkles_runtime::openapi`].

#[cfg(test)]
pub(crate) mod contract_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use sparkles_openapi::{DOCS, sref};
pub(crate) use sparkles_runtime::openapi::{OutputFormat, build, to_json, to_yaml};
#[cfg(test)]
pub(crate) use sparkles_runtime::openapi::{UI_ROUTES, openapi_path};

/// `sparkles openapi`: print the document.
pub fn print(format: OutputFormat) -> anyhow::Result<()> {
    let doc = build(env!("CARGO_PKG_VERSION"));
    let text = match format {
        OutputFormat::Json => to_json(&doc),
        OutputFormat::Yaml => to_yaml(&doc),
    };
    crate::cli_docs::write_stdout(text.as_bytes())
}
