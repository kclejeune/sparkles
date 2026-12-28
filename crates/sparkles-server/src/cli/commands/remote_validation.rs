/// Validation always requests the compact JSON report from a remote server.
/// Its conforms field determines the process exit status.
#[derive(clap::Args, Debug)]
pub struct RemoteValidation {
    #[arg(long, requires = "dataset")]
    pub server: Option<String>,
    #[arg(long, requires = "server")]
    dataset: Option<String>,
    #[arg(long, requires = "server")]
    insecure_http: bool,
}

#[cfg(any(feature = "shacl", feature = "shex"))]
impl RemoteValidation {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn validate(
        &self,
        kind: &str,
        media: &str,
        body: String,
        graph: &str,
        no_inferences: bool,
        timeout: Option<f64>,
        mut query: Vec<(&str, String)>,
    ) -> anyhow::Result<()> {
        let ds = self.dataset.as_deref().unwrap();
        anyhow::ensure!(sparkles::catalog::valid_name(ds), "invalid dataset name");
        query.push(("format", "json".into()));
        query.push(("graph", graph.into()));
        if no_inferences {
            query.push(("reasoning", "false".into()));
        }
        if let Some(t) = timeout {
            if !t.is_finite() || t < 0.0 {
                crate::cli::report::invalid("invalid validation timeout");
            }
            query.push(("timeout", t.to_string()));
        }
        #[cfg(feature = "auth")]
        {
            use crate::remote::{JsonBody, Remote};
            let r = Remote::open(self.server.as_deref(), self.insecure_http)?;
            let path = format!(
                "/api/v1/datasets/{ds}/validation/{kind}?{}",
                crate::cli::common::encode_query_pairs(
                    &query
                        .into_iter()
                        .map(|(k, v)| (k.to_owned(), v))
                        .collect::<Vec<_>>()
                )
            );
            let req = r
                .req(reqwest::Method::POST, &path)
                .header("content-type", media)
                .body(body);
            let report = r.check(req.send(), Some(ds))?.json_value()?;
            let conforms = report["conforms"]
                .as_bool()
                .ok_or_else(|| anyhow::anyhow!("validation report lacks conforms"))?;
            crate::cli::report::line(&mut std::io::stdout().lock(), &report)?;
            if !conforms {
                std::process::exit(1)
            }
            Ok(())
        }
        #[cfg(not(feature = "auth"))]
        {
            let _ = (kind, media, body);
            crate::cli::common::no_remote(ds, self.insecure_http)
        }
    }
}
