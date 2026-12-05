//! Auth test harness for `sparkles-mcp` router tests (MCP + GraphRAG evidence).

use super::*;
#[allow(unused_imports)]
pub(crate) use sparkles_http::auth_test_support::{
    self, AuthServer, Fixture, R, b, basic, bearer, call, call_from, config_text, default_peer,
    graphs_fixture as graphs, password_session, raw_hash_password_with as hash_password_with, tok,
    triples_fixture as triples,
};

fn open_state(
    dir: &std::path::Path,
    config: &std::path::Path,
    f: &Fixture,
) -> (Arc<AppState>, Router) {
    auth_test_support::open_state_with(
        dir,
        config,
        f,
        |d| auth_test_support::default_app_state(d, StoreOptions::default()),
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
