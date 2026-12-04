//! Auth test harness for `sparkles-assist` router tests (MCP + GraphRAG evidence).

use super::*;
#[allow(unused_imports)]
pub(crate) use sparkles_http::auth_test_support::{
    self, AuthServer, Fixture, R, b, basic, bearer, call, call_from, config_text, default_peer,
    password_session, raw_hash_password_with as hash_password_with, tok,
};

pub(crate) mod graphrag_evidence;

pub(crate) mod graphrag {
    pub(crate) mod build_helpers {
        use crate::models::mock::{self, Received};
        use crate::models::{Models, ModelsConfig};
        use serde_json::{Value, json};

        pub const ORG: &str = "urn:g:org";

        pub fn data(n: usize) -> String {
            let mut t = format!("<{ORG}> {{\n");
            for c in ["x", "y"] {
                for i in 0..n {
                    t.push_str(&format!(
                        "<http://ex/{c}{i}> <http://www.w3.org/2000/01/rdf-schema#label> \"{c} person {i}\" .\n"
                    ));
                    for j in 0..n {
                        if i < j {
                            t.push_str(&format!(
                                "<http://ex/{c}{i}> <http://ex/knows> <http://ex/{c}{j}> .\n"
                            ));
                        }
                    }
                }
            }
            t.push_str("<http://ex/x0> <http://ex/knows> <http://ex/y0> .\n}\n");
            t
        }

        #[allow(dead_code)]
        pub fn answer(r: &Received) -> String {
            let prompt = mock::prompt_of(r);
            let first = prompt
                .lines()
                .find_map(|l| l.strip_prefix("[1] "))
                .unwrap_or("");
            let subject = first.split(' ').next().unwrap_or("");
            let entity = prompt
                .lines()
                .filter_map(|l| l.strip_prefix('E'))
                .find_map(|l| {
                    let (n, rest) = l.split_once(' ')?;
                    (rest.split(' ').next() == Some(subject)).then(|| n.parse::<u64>().ok())?
                })
                .unwrap_or(1);
            json!({
                "title": "A community",
                "summary": "People who know each other.",
                "findings": [{ "text": "They know each other.", "entities": [entity], "cites": [1] }],
                "rating": 5
            })
            .to_string()
        }

        pub fn models_for(url: &str, pair: &Value) -> Models {
            let cfg = json!({
                "providers": { "p": { "kind": "openai", "endpoint": url, "requestTimeoutSecs": 5,
                                      "allowedModels": ["m"], "structuredOutput": "json-schema" } },
                "roles": { "community": [pair] }
            });
            Models::new(
                ModelsConfig::parse(&cfg.to_string()).unwrap(),
                Default::default(),
                sparkles::outbound::OutboundPolicy {
                    allow_private: true,
                    ..Default::default()
                },
            )
        }
    }
}

fn open_state(
    dir: &std::path::Path,
    config: &std::path::Path,
    f: &Fixture,
) -> (Arc<AppState>, Router) {
    auth_test_support::open_state_with(
        dir,
        config,
        f,
        |d| {
            crate::configure_builder(crate::state::AppStateBuilder::new(
                d,
                StoreOptions::default(),
                Duration::from_secs(30),
            ))
            .build()
            .unwrap()
        },
        |st, f| {
            if let Some(flags) = &f.mcp {
                #[derive(clap::Parser)]
                struct Flags {
                    #[command(flatten)]
                    mcp: crate::mcp::http::ServeArgs,
                }
                use clap::Parser;
                let args = ["serve", "--mcp"].into_iter().chain(flags.iter().copied());
                crate::mcp::http::set_conf(
                    st,
                    Some(Arc::new(
                        Flags::parse_from(args).mcp.conf(st).unwrap().unwrap(),
                    )),
                )
                .unwrap();
            }
        },
        router,
    )
}

pub(crate) fn build(f: Fixture) -> AuthServer {
    AuthServer::build(f, open_state)
}
