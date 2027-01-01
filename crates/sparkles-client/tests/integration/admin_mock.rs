//! A server with scripted replies for the typed administration tests. It records what
//! each request sent.

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::response::Response;
use serde_json::Value;
use sparkles_client::Client;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

#[derive(Debug)]
pub struct Seen {
    /// `METHOD /path?name=value&…` with the query decoded.
    pub line: String,
    pub accept: String,
    pub lease: Option<String>,
    pub body: Value,
}

#[derive(Clone, Default)]
pub struct Mock {
    replies: Arc<Mutex<VecDeque<Response>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    /// The one request since the last call.
    pub fn request(&self) -> Seen {
        let mut seen = self.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        seen.remove(0)
    }

    pub fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    pub fn json(&self, status: u16, body: impl ToString) {
        self.push(status, "application/json", Body::from(body.to_string()));
    }

    pub fn push(&self, status: u16, media: &str, body: Body) {
        let reply = Response::builder()
            .status(status)
            .header("content-type", media)
            .body(body);
        self.respond(reply.unwrap());
    }

    pub fn respond(&self, reply: Response) {
        self.replies.lock().unwrap().push_back(reply);
    }

    /// Answer an event stream that sends `text` and then ends, or stays open.
    pub fn events(&self, text: impl Into<Bytes>, open: bool) {
        use futures_util::StreamExt;
        let first = futures_util::stream::iter([Ok::<_, std::io::Error>(text.into())]);
        let body = if open {
            Body::from_stream(first.chain(futures_util::stream::pending()))
        } else {
            Body::from_stream(first)
        };
        self.push(200, "text/event-stream", body);
    }
}

async fn handle(State(mock): State<Mock>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 64 * 1024).await.unwrap();
    let url = reqwest::Url::parse(&format!("http://fixture{}", parts.uri)).unwrap();
    let query: Vec<String> = url
        .query_pairs()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let mut line = format!("{} {}", parts.method, url.path());
    if !query.is_empty() {
        line = format!("{line}?{}", query.join("&"));
    }
    let header = |name: &str| {
        let value = parts.headers.get(name)?;
        Some(value.to_str().unwrap().to_owned())
    };
    mock.seen.lock().unwrap().push(Seen {
        line,
        accept: header("accept").unwrap_or_default(),
        lease: header("sparkles-job-lease"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let reply = mock.replies.lock().unwrap().pop_front();
    reply.expect("unexpected HTTP request")
}

pub async fn start() -> (Client, Mock) {
    let mock = Mock::default();
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Client::new(base).unwrap(), mock)
}

/// The path of the dataset that the tests use.
pub const DS: &str = "/api/v1/datasets/ds";

/// Assert the method, path, query and JSON body of the one request.
#[track_caller]
pub fn sent(mock: &Mock, line: &str, body: Value) -> Seen {
    let seen = mock.request();
    let (method, path) = line.split_once(' ').unwrap();
    assert_eq!(seen.line, format!("{method} {DS}{path}"));
    assert_eq!(seen.accept, "application/json", "{line}");
    assert_eq!(seen.body, body, "{line}");
    seen
}
