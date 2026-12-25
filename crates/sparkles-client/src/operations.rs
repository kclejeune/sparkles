//! The parts the typed administration operations share: their call options, the request
//! of a dataset operation and its JSON body.

use crate::Dataset;
use crate::client::{CallOptions, Req, ReqBody, call_options, read_bytes, read_typed};
use crate::error::{Error, Result};
use crate::routes::Op;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// Per-call controls of the typed administration operations that take no selectors of
/// their own.
#[derive(Clone, Debug, Default)]
pub struct AdminOptions {
    pub(crate) call: CallOptions,
}

impl AdminOptions {
    pub fn new() -> Self {
        Self::default()
    }
}
call_options!(AdminOptions);

impl Dataset {
    /// A request for an operation on this dataset. `path` holds the path parameters
    /// beyond `{ds}`.
    pub(crate) fn admin(
        &self,
        op: &'static Op,
        path: &[(&str, &str)],
        call: &CallOptions,
    ) -> Result<Req> {
        let mut params = vec![("ds", self.name())];
        params.extend_from_slice(path);
        let mut request = self.client.op_req(op, &params)?;
        request.accept = Some("application/json");
        request.call = call.clone();
        Ok(request)
    }

    /// Send a request without a body and decode the reply.
    pub(crate) async fn admin_call<T: DeserializeOwned>(
        &self,
        op: &'static Op,
        path: &[(&str, &str)],
        call: &CallOptions,
    ) -> Result<T> {
        let request = self.admin(op, path, call)?;
        self.admin_send(request).await
    }

    /// Send a request whose success has no body.
    pub(crate) async fn admin_empty(
        &self,
        op: &'static Op,
        path: &[(&str, &str)],
        call: &CallOptions,
    ) -> Result<()> {
        let request = self.admin(op, path, call)?;
        read_bytes(self.client.send(request).await?).await?;
        Ok(())
    }

    pub(crate) async fn admin_send<T: DeserializeOwned>(&self, request: Req) -> Result<T> {
        read_typed(self.client.send(request).await?).await
    }
}

/// A JSON request body.
pub(crate) fn json_body(value: &impl Serialize) -> Result<ReqBody> {
    let value = serde_json::to_value(value).map_err(|e| Error::parse("JSON", e))?;
    Ok(ReqBody::json(&value))
}
