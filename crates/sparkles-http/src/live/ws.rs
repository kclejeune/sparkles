//! Multiplex the same pinned, metered pages as SSE. The connection owns the
//! pending receive futures, so cancellation cannot leave a forwarding task behind.
use super::*;
use axum::extract::{
    Request, WebSocketUpgrade,
    ws::{Message, WebSocket},
};
use sparkles_runtime::ratelimit::{Class, limit_as};
use std::{collections::VecDeque, pin::Pin, task::Poll};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Command {
    id: String,
    query: Option<String>,
    after: Option<String>,
    #[serde(default)]
    coalesce_ms: u64,
    #[serde(default)]
    unsubscribe: bool,
}

type Page =
    Pin<Box<dyn Future<Output = Option<(Result<Bytes, std::convert::Infallible>, Stream)>> + Send>>;
type Subscriptions = VecDeque<(String, Page)>;

async fn next_page(active: &mut Subscriptions) -> Bytes {
    std::future::poll_fn(|cx| {
        for _ in 0..active.len() {
            let (id, mut page) = active.pop_front().unwrap();
            match page.as_mut().poll(cx) {
                Poll::Pending => active.push_back((id, page)),
                Poll::Ready(None) => {}
                Poll::Ready(Some((Ok(bytes), stream))) => {
                    if !stream.done {
                        active.push_back((id, Box::pin(stream.next())));
                    }
                    return Poll::Ready(bytes);
                }
            }
        }
        Poll::Pending
    })
    .await
}

struct Connection {
    st: Arc<AppState>,
    ds: Arc<Dataset>,
    access: LiveAccess,
    // Only request metadata needed by the configured rate limiter.
    request: Request,
}

impl Connection {
    async fn start(&mut self, cmd: Command) -> ApiResult<Stream> {
        let query = cmd
            .query
            .ok_or_else(|| bad("a subscription needs a query"))?;
        let after = cmd
            .after
            .as_deref()
            .map(|s| commit_param(s).ok_or_else(|| bad("after takes commit:N")))
            .transpose()?;
        let coalesce = Duration::from_millis(cmd.coalesce_ms).min(MAX_COALESCE);
        let start = subscribe(
            self.st.clone(),
            self.ds.clone(),
            self.access.clone(),
            query,
            after,
            coalesce,
            Some(cmd.id),
        );
        let Some(rl) = &self.st.rate_limit else {
            return start.await;
        };
        let mut req = Request::default();
        *req.headers_mut() = self.request.headers().clone();
        *req.extensions_mut() = self.request.extensions().clone();
        let mut result = None;
        let resp = limit_as(
            rl,
            Class::Query,
            Some(self.ds.name.clone()),
            req,
            |_| async {
                result = Some(start.await);
                StatusCode::OK.into_response()
            },
        )
        .await;
        result.unwrap_or_else(|| {
            Err(ApiError(
                resp.status(),
                json!({"code":"rate-limited","error":"live query admission refused"}),
            ))
        })
    }

    async fn command(&mut self, text: &str, active: &mut Subscriptions) -> Option<Bytes> {
        let mut id = None;
        let result = async {
            let cmd: Command =
                serde_json::from_str(text).map_err(|_| bad("invalid subscription message"))?;
            if cmd.id.is_empty() || cmd.id.len() > 128 {
                return Err(bad("id must be a string of 1 to 128 bytes"));
            }
            id = Some(cmd.id.clone());
            let existing = active.iter().position(|(key, _)| key == &cmd.id);
            if cmd.unsubscribe {
                if cmd.query.is_some() || cmd.after.is_some() || cmd.coalesce_ms != 0 {
                    return Err(bad("unsubscribe takes only an id"));
                }
                active.remove(existing.ok_or_else(|| bad("unknown subscription"))?);
            } else {
                if existing.is_some() {
                    return Err(bad("duplicate subscription id"));
                }
                let key = cmd.id.clone();
                let stream = self.start(cmd).await?;
                active.push_back((key, Box::pin(stream.next())));
            }
            Ok(())
        }
        .await;
        result
            .err()
            .map(|e| Bytes::from(json!({"id":id, "event":"error", "data":e.1}).to_string()))
    }

    async fn run(mut self, mut socket: WebSocket) {
        let mut active = Subscriptions::new();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            let frame = tokio::select! {
                _ = tick.tick() => {
                    if self.st.phase() == sparkles_runtime::obs::Phase::Draining
                        || !self.access.current(&self.ds)
                        || !self.st.opening_current(&self.ds)
                        || self.ds.offline.load(std::sync::atomic::Ordering::Acquire) {
                        return;
                    }
                    if self.st.access_current(&self.access.principal) {continue}
                    if active.is_empty() {return}
                    continue
                }
                message = socket.recv() => match message {
                    Some(Ok(Message::Text(text))) => {
                        if !self.access.current(&self.ds) || !self.st.access_current(&self.access.principal) {return}
                        let Some(error) = self.command(&text, &mut active).await else {continue};
                        error
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    _ => return,
                },
                page = next_page(&mut active) => page,
            };
            if !self.access.current(&self.ds) {
                return;
            }
            let Ok(text) = frame.try_into() else { return };
            if !matches!(
                tokio::time::timeout(
                    self.st.stream_idle_timeout,
                    socket.send(Message::Text(text))
                )
                .await,
                Ok(Ok(()))
            ) {
                return;
            }
        }
    }
}

pub(crate) async fn websocket(
    State(st): St,
    Path(name): Path<String>,
    Extension(principal): Extension<Principal>,
    ws: WebSocketUpgrade,
    req: Request,
) -> ApiResult {
    use axum::extract::ConnectInfo;
    let ds = dataset(&st, &name)?;
    let mut request = Request::default();
    *request.headers_mut() = req.headers().clone();
    request.extensions_mut().insert(principal.clone());
    if let Some(addr) = req.extensions().get::<ConnectInfo<std::net::SocketAddr>>() {
        request.extensions_mut().insert(*addr);
    }
    if let Some(peer) = req
        .extensions()
        .get::<ConnectInfo<sparkles_runtime::auth::Peer>>()
    {
        request.extensions_mut().insert(peer.clone());
    }
    let conn = Connection {
        st,
        access: LiveAccess::bind(&ds, principal)?,
        ds,
        request,
    };
    Ok(ws
        .max_message_size(1 << 20)
        .max_frame_size(1 << 20)
        .on_upgrade(move |socket| conn.run(socket)))
}
