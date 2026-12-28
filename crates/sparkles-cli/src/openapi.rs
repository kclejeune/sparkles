//! Print the OpenAPI description for the CLI.

pub(crate) use sparkles_runtime::openapi::{OutputFormat, build, to_json, to_yaml};

/// `sparkles openapi`: print the document.
pub fn print(format: OutputFormat) -> anyhow::Result<()> {
    let doc = build(env!("CARGO_PKG_VERSION"));
    let text = match format {
        OutputFormat::Json => to_json(&doc),
        OutputFormat::Yaml => to_yaml(&doc),
    };
    crate::cli_docs::write_stdout(text.as_bytes())
}

#[cfg(test)]
mod tests {
    #[test]
    fn compatible_with_api_baseline() {
        crate::cli_docs::compatibility::compare_current("http", &super::build("0.0.0"));
    }
}
