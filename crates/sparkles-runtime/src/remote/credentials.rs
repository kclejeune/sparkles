//! Saved login management always bypasses ambient bearer tokens.
use anyhow::Result;
pub use sparkles_client::credentials::{
    Credentials, ServerCreds, default_server, forget, migrate, save, saved, servers,
};

pub fn load() -> Result<Credentials> {
    Ok(Credentials::load()?)
}
