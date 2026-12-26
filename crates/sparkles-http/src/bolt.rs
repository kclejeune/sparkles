//! The Bolt listener of a server (spec F29). [`sparkles_bolt`] speaks the protocol, and
//! this module answers it with the services of the HTTP routes: the authenticator, the
//! grants, the rate limits, the memory pool, the inventory of running queries and the
//! Cypher frontend.

mod bookmark;
mod cursor;
mod metrics;
mod plan;
mod refusal;
mod transport;
mod values;

pub use cursor::Cursor;
pub use metrics::render;
pub use sparkles_bolt::message::valid_address;
pub use sparkles_bolt::{Config, Stats};

use self::bookmark::Bookmark;
use self::cursor::{About, Answer};
use self::refusal::{Refusal, Request};
use super::{CallerContext, Params, query_reasoning};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use sparkles::replication::LineageCheck;
use sparkles::sparql::QueryOptions;
use sparkles::store::Snapshot;
use sparkles::task::Control;
use sparkles_bolt::backend::{Begun, Call, Fetch, Fetched, Opened, Query};
use sparkles_bolt::discovery::Database;
use sparkles_bolt::message::{Credentials, Extra, shortened};
use sparkles_bolt::status::{Failure, Status};
use sparkles_bolt::{Account, Backend, Cancel};
use sparkles_cypher::{Mode as Kind, Options, Parameter, Parameters};
use sparkles_runtime::auth::logon::{self, Refusal as Refused};
use sparkles_runtime::auth::{Endpoint, Level, Peer, Principal, split_branch};
use sparkles_runtime::obs::{self, CancelOnDrop, Observation, Op};
use sparkles_runtime::ratelimit::{self, Class, Held};
use sparkles_runtime::server_memory::transfer::Credit;
use sparkles_runtime::state::{AppState, Dataset, Lookup, ResidencyLease as Lease, Unavailable};
use sparkles_runtime::{replication, server_memory};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio::net::TcpListener;
use tracing::Instrument;

pub use transport::Transport;

/// The name of the database that answers the statements of the server alone.
const SYSTEM: &str = "system";

/// The longest name that a message repeats.
const SHOWN_NAME: usize = 200;

/// Serve Bolt on `listener` until `stop` resolves. `default` is the dataset, or
/// `dataset@branch`, of clients that name none.
pub async fn serve(
    st: Arc<AppState>,
    listener: TcpListener,
    transport: Transport,
    default: Option<String>,
    mut config: Config,
    stop: impl Future<Output = ()> + Send,
) {
    // a longer message could never be charged, and a client would send it again and again
    let most = usize::try_from(st.admission.bolt_meter().limit()).unwrap_or(usize::MAX);
    config.max_message = config.max_message.min(most);
    let stats = Arc::new(Stats::default());
    let shown = stats.clone();
    let _ = st
        .bolt_metrics
        .set(Box::new(move |out| metrics::render(&shown, out)));
    let server = Arc::new(Server {
        st,
        default: default.map(|d| d.strip_suffix("@main").unwrap_or(&d).to_string()),
    });
    sparkles_bolt::listener::serve(listener, transport, server, config, stats, stop).await;
}

pub struct Server {
    st: Arc<AppState>,
    default: Option<String>,
}

/// A user with the credentials to check it again.
pub struct Login {
    principal: Principal,
    credentials: Option<HeaderValue>,
    bearer: bool,
}

/// A dataset or branch that a user may query.
pub struct Target {
    name: Arc<str>,
    ds: Arc<Dataset>,
    /// the user on the branch
    principal: Principal,
    _lease: Option<Lease>,
}

/// One commit and the view of its user, which a transaction keeps.
pub struct View {
    snap: Arc<Snapshot>,
    bookmark: String,
    options: QueryOptions,
    prefixes: Vec<(String, String)>,
}

pub enum Transaction {
    /// for the statements of the server
    System,
    Pinned(Arc<Target>, Arc<View>),
}

/// Memory for the input of a connection. It has an allowance of its own beside the query
/// memory pool, since a request holds its input while it waits for its grant of the pool.
pub struct Input(Credit);

impl Account for Input {
    fn resize(&mut self, bytes: u64) -> bool {
        let Ok(bytes) = usize::try_from(bytes) else {
            return false;
        };
        let held = self.0.bytes();
        if bytes > held {
            return self.0.grow(bytes - held).is_ok();
        }
        drop(self.0.split(held - bytes));
        true
    }
}

/// What a database name stands for.
enum Named {
    System,
    Data {
        base: String,
        branch: Option<String>,
    },
}

impl Named {
    fn of(name: &str) -> Named {
        let (base, branch) = split_branch(name);
        Named::Data {
            base: base.to_string(),
            branch: (branch != sparkles::branch::MAIN).then(|| branch.to_string()),
        }
    }

    fn name(&self) -> Arc<str> {
        match self {
            Named::System => SYSTEM.into(),
            Named::Data { base, branch } => match branch {
                Some(b) => format!("{base}@{b}").into(),
                None => base.as_str().into(),
            },
        }
    }
}

fn unknown(name: &str) -> Failure {
    let name = shortened(name, SHOWN_NAME);
    Failure::new(
        Status::DatabaseNotFound,
        format!("database-not-found: there is no database {name}"),
    )
}

fn system_only() -> Failure {
    Failure::new(
        Status::Unsupported,
        "cypher-unsupported: the system database only answers SHOW DATABASES and CALL dbms.components()",
    )
}

/// The peer as the authenticator and the rate limits know it.
fn peer_of(peer: &sparkles_bolt::Peer<Peer>) -> Peer {
    peer.certificate.clone().unwrap_or(Peer::Tcp(peer.remote))
}

/// Wait for a step of admission until the deadline or the cancellation of its request.
async fn within<T>(
    cancel: &Cancel,
    request: Request<'_>,
    step: impl Future<Output = Result<T, Refusal>>,
) -> Result<T, Refusal> {
    let late = async {
        match request.deadline.at {
            Some(at) => tokio::time::sleep_until(at.into()).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(request.engine(sparkles::Error::Cancelled)),
        () = late => Err(request.engine(sparkles::Error::Timeout)),
        done = step => done,
    }
}

impl Server {
    /// The database of a request, which `login` may query.
    fn resolve(&self, login: &Login, name: Option<&str>) -> Result<Named, Failure> {
        let name = name.filter(|n| !n.is_empty());
        if let Some(name) = name {
            let named = Named::of(name);
            match self.sight(&login.principal, &named) {
                Sight::Query => return Ok(named),
                Sight::Other => {
                    return Err(Failure::new(
                        Status::Forbidden,
                        "forbidden: the grants on this database do not include the query endpoint",
                    ));
                }
                Sight::None if name == SYSTEM => return Ok(Named::System),
                Sight::None if name != "neo4j" => return Err(unknown(name)),
                Sight::None => {}
            }
        }
        let Some(default) = &self.default else {
            return Err(Failure::new(
                Status::DatabaseNotFound,
                "database-not-found: the request names no database, and the server has no --bolt-default-dataset",
            ));
        };
        let named = Named::of(default);
        match self.sight(&login.principal, &named) {
            Sight::Query => Ok(named),
            // the client learns no more than for a name of its own
            _ => Err(unknown(name.unwrap_or(default))),
        }
    }

    fn sight(&self, p: &Principal, named: &Named) -> Sight {
        let Named::Data { base, branch } = named else {
            return Sight::Query;
        };
        let p = p.clone().on_branch(branch.as_deref());
        let exists = match self.st.lookup(base) {
            Lookup::Missing => false,
            Lookup::Unavailable(_) => true,
            Lookup::Open(ds) => branch
                .as_ref()
                .is_none_or(|b| ds.store.branch_id_of(b).is_ok()),
        };
        if exists && p.can_at(base, Endpoint::Query, Level::Read) {
            Sight::Query
        } else if exists && p.can(base, Level::Read) {
            Sight::Other
        } else {
            Sight::None
        }
    }

    /// Open the dataset of a name, which can wait until it is read from disk. The time of
    /// the request bounds the wait.
    async fn open(
        &self,
        login: &Login,
        named: &Named,
        call: &Call<'_, Server>,
        request: Request<'_>,
    ) -> Result<Arc<Target>, Refusal> {
        within(call.cancel, request, self.locate(login, named, request)).await
    }

    async fn locate(
        &self,
        login: &Login,
        named: &Named,
        request: Request<'_>,
    ) -> Result<Arc<Target>, Refusal> {
        let Named::Data { base, branch } = named else {
            return Err(system_only().into());
        };
        let principal = login.principal.clone().on_branch(branch.as_deref());
        let lease = self
            .st
            .admit_resident(base, branch.as_deref(), &principal)
            .await
            .map_err(|e| request.api(e, "dataset-opening"))?;
        let main = match self.st.lookup(base) {
            Lookup::Open(ds) => ds,
            Lookup::Unavailable(u) => {
                let e = sparkles_runtime::http::unavailable_error(base, &u);
                return Err(request.api(e, "dataset-failed"));
            }
            Lookup::Missing => return Err(unknown(&named.name()).into()),
        };
        if main.offline.load(Ordering::Acquire) {
            return Err(request.refuse(
                Status::DatabaseUnavailable,
                "dataset-offline",
                "the dataset is offline",
            ));
        }
        let ds = match branch {
            None => main,
            Some(b) => {
                let (st, b) = (self.st.clone(), b.clone());
                let opened = blocking(move || st.branch_dataset(&main, &b)).await;
                opened
                    .map_err(|e| request.engine(e))?
                    .map_err(|e| request.engine(e))?
            }
        };
        Ok(Arc::new(Target {
            name: named.name(),
            ds,
            principal,
            _lease: lease,
        }))
    }

    /// Wait until the commits of the bookmarks for `target` are visible.
    async fn wait(
        &self,
        target: &Target,
        bookmarks: &[Bookmark],
        call: &Call<'_, Server>,
        request: Request<'_>,
    ) -> Result<(), Refusal> {
        let own: Vec<&Bookmark> = bookmarks
            .iter()
            .filter(|b| *b.database == *target.name)
            .collect();
        let store = &target.ds.store;
        let belongs = || {
            let lost = own.iter().find(|b| {
                matches!(
                    store.check_lineage(b.lineage, b.seq),
                    LineageCheck::AncestorLost(_) | LineageCheck::Mismatch
                )
            });
            match lost {
                None => Ok(()),
                Some(b) => Err(request.refuse(
                    Status::InvalidBookmark,
                    "commit-not-in-lineage",
                    &format!(
                        "commit {} of a bookmark is not a commit of {}",
                        b.seq, target.name
                    ),
                )),
            }
        };
        belongs()?;
        let Some(seq) = own.iter().map(|b| b.seq).max() else {
            return Ok(());
        };
        if *store.subscribe_commits().borrow() >= seq {
            return Ok(());
        }
        let config = self.st.replication.config.load_full();
        let mut most = config.min_commit_wait;
        if let Some(at) = call.deadline.at {
            most = most.min(at.saturating_duration_since(Instant::now()));
        }
        let metrics = self.st.replication.metrics.dataset_handle_for_opening(
            &self.st,
            &target.ds.name,
            target.ds.open_id,
        );
        metrics.min_commit_waits.fetch_add(1, Ordering::Relaxed);
        let began = Instant::now();
        let reached = tokio::select! {
            head = replication::wait_for_commit(store, seq, most) => head >= seq,
            () = call.cancel.cancelled() => {
                return Err(request.engine(sparkles::Error::Cancelled));
            }
        };
        let waited = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        metrics
            .min_commit_wait_ms_sum
            .fetch_add(waited, Ordering::Relaxed);
        // a failover during the wait can lose the commit
        belongs()?;
        if reached {
            return Ok(());
        }
        metrics.min_commit_timeouts.fetch_add(1, Ordering::Relaxed);
        Err(request.refuse(
            Status::BookmarkTimeout,
            "commit-not-visible",
            &format!(
                "commit {seq} did not become visible on {} in time",
                target.name
            ),
        ))
    }

    /// Take the current commit of `target` with the options of its user.
    fn view(&self, target: &Target, request: Request<'_>) -> Result<View, Refusal> {
        let (st, ds, p) = (&*self.st, &*target.ds, &target.principal);
        let params = Params(Vec::new());
        let mut options = CallerContext::for_caller(st, ds, p).options(&params, Endpoint::Query);
        query_reasoning(st, ds, &params, &mut options).map_err(|e| request.api(e, "reasoning"))?;
        let store = &ds.store;
        // the id changes when a replica is promoted, and must be that of the commit
        let (snap, lineage) = loop {
            let id = store.dataset_id();
            let snap = store.snapshot();
            if store.dataset_id() == id {
                break (snap, id);
            }
        };
        let bookmark = Bookmark {
            database: target.name.to_string(),
            lineage,
            seq: snap.commit,
        };
        Ok(View {
            snap,
            bookmark: bookmark.to_string(),
            options,
            prefixes: sparkles_runtime::settings::prefixes::bound(st, ds)
                .into_iter()
                .collect(),
        })
    }

    /// Count a query on `dataset` against the rate limits of its user and run it inside
    /// their permits.
    async fn limited<T>(
        &self,
        peer: &sparkles_bolt::Peer<Peer>,
        p: &Principal,
        dataset: Option<&str>,
        run: impl Future<Output = Result<T, Refusal>>,
    ) -> Result<T, Refusal> {
        let Some(limits) = &self.st.rate_limit else {
            return run.await;
        };
        let mut req = axum::extract::Request::new(Body::empty());
        req.extensions_mut().insert(ConnectInfo(peer_of(peer)));
        req.extensions_mut().insert(p.clone());
        let mut out = None;
        let slot = &mut out;
        let run = |_| async move {
            let done = run.await;
            let mut resp = axum::response::Response::default();
            if let Err(e) = &done {
                *resp.status_mut() = e.http();
            }
            *slot = Some(done);
            resp
        };
        let dataset = dataset.map(str::to_string);
        let resp = ratelimit::limit_as(limits, Class::Query, dataset, req, run).await;
        out.unwrap_or_else(|| {
            let after = resp
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("1");
            Err(Failure::new(
                Status::RateLimit,
                format!("rate-limited: too many queries. Retry after {after} s"),
            )
            .into())
        })
    }

    /// Admit and open a query. What it holds goes into the cursor.
    async fn start(
        &self,
        call: Call<'_, Server>,
        query: Query<'_, Transaction>,
        observation: Observation,
        id: String,
        target: Result<Arc<Target>, Refusal>,
        pinned: Option<Arc<View>>,
    ) -> Result<Opened<Cursor>, Box<(Observation, Refusal)>> {
        let about = About {
            id,
            text: query.text.clone(),
            mode: query.mode(),
            deadline: call.deadline,
            cancel: call.cancel.flag(),
        };
        let mut observation = Some(observation);
        let opened = self
            .admit_and_open(call, query, &mut observation, about, target, pinned)
            .await;
        opened.map_err(|refusal| {
            let o = observation.expect("only a cursor takes the observation");
            Box::new((o, refusal))
        })
    }

    async fn admit_and_open(
        &self,
        call: Call<'_, Server>,
        query: Query<'_, Transaction>,
        observation: &mut Option<Observation>,
        about: About,
        target: Result<Arc<Target>, Refusal>,
        pinned: Option<Arc<View>>,
    ) -> Result<Opened<Cursor>, Refusal> {
        let target = target?;
        let base = &target.ds.name;
        let p = &target.principal;
        let work = async {
            if pinned.is_none() {
                let bookmarks = Bookmark::all(&query.extra.bookmarks)?;
                self.wait(&target, &bookmarks, &call, about.request())
                    .await?;
            }
            let mut control = Control::with_cancel(call.cancel.flag());
            control.deadline = call.deadline.at;
            let grant = server_memory::acquire_for_call(&self.st, &control)
                .await
                .map_err(|e| about.request().engine(e))?
                .map(Arc::new);
            Ok((grant, ratelimit::hold()))
        };
        let (grant, held): (_, Held) = self.limited(call.peer, p, Some(base), work).await?;
        let view = pinned.clone();
        let st = self.st.clone();
        let server = Server {
            st: st.clone(),
            default: None,
        };
        let limit = st.limits.max_result_bytes;
        let parameters = query.parameters;
        let metadata = query.extra.metadata.clone();
        let span = observation
            .as_ref()
            .map_or_else(tracing::Span::none, |o| o.span().clone());
        let taken = target.clone();
        let opened = tokio::task::spawn_blocking(move || {
            sparkles_runtime::cpus::place_request();
            let _in = span.enter();
            obs::log_query_text(&about.text);
            let target = taken;
            let fresh;
            let view = match &view {
                Some(v) => v,
                None => {
                    fresh = server.view(&target, about.request())?;
                    &fresh
                }
            };
            let mut options = view.options.clone();
            options.grant = grant.clone();
            options.cancel = Some(about.cancel.clone());
            // the inventory of running queries shows the time that the query has
            let now = Instant::now();
            options.timeout = about
                .deadline
                .at
                .map(|at| at.saturating_duration_since(now));
            let running = st.running.register(
                &target.principal,
                &target.ds,
                about.id.clone(),
                CancelOnDrop(about.cancel.clone()),
                &mut options,
            );
            if let Some(metadata) = metadata {
                running.describe(metadata);
            }
            options.timeout = None;
            options.deadline = about.deadline.at;
            options.pin_grant();
            let options = Options {
                query: options,
                prefixes: view.prefixes.clone(),
                max_path_length: Some(st.cypher_max_path_length),
                ..Default::default()
            };
            let request = about.request();
            let parameters = parameters
                .into_iter()
                .map(|(name, v)| match values::parameter(v) {
                    Ok(v) => Ok((name, v)),
                    Err(why) => Err(request.refuse(
                        Status::ParameterType,
                        "cypher-parameter",
                        &format!("the parameter ${name} is refused: {why}"),
                    )),
                })
                .collect::<Result<Vec<(Arc<str>, Parameter)>, Refusal>>()?;
            let prepared = target
                .ds
                .dataset
                .cypher()
                .prepare_on(
                    view.snap.clone(),
                    &about.text,
                    Parameters::Typed(&parameters),
                    &options,
                )
                .map_err(|e| request.cypher(e))?;
            drop(parameters);
            let fields: Vec<Arc<str>> = prepared.fields().iter().map(|f| (&**f).into()).collect();
            let answer = match prepared.mode {
                Kind::Explain => {
                    Answer::Plan(Box::new(prepared.explain().map_err(|e| request.cypher(e))?))
                }
                kind => Answer::Rows {
                    engine: Box::new(prepared.open().map_err(|e| request.cypher(e))?),
                    profile: kind == Kind::Profile,
                },
            };
            if let Some(grant) = &grant {
                grant.trim_to_used();
            }
            let bookmark = view.bookmark.clone();
            let cursor = Cursor {
                answer: Some(answer),
                grant,
                inexact: vec![false; fields.len()],
                fields,
                limit,
                sent: 0,
                about,
                _running: running,
                _held: held,
                observation: None,
                _target: target,
            };
            Ok::<_, Refusal>((cursor, bookmark))
        })
        .await;
        let (mut cursor, bookmark) = opened.map_err(crashed)??;
        cursor.observation = observation.take();
        Ok(Opened {
            fields: cursor.fields.clone(),
            cursor,
            database: target.name.clone(),
            bookmark: pinned.is_none().then_some(bookmark),
        })
    }

    async fn authenticate(
        &self,
        peer: &sparkles_bolt::Peer<Peer>,
        credentials: Option<HeaderValue>,
    ) -> Result<Principal, Refused> {
        logon::logon(&self.st, &peer_of(peer), credentials).await
    }
}

enum Sight {
    Query,
    /// readable, but not through the query endpoint
    Other,
    None,
}

/// A task that panicked. The panic itself is in the log.
fn crashed(e: tokio::task::JoinError) -> Refusal {
    tracing::error!(target: "sparkles::bolt", "a blocking task failed: {e}");
    Failure::new(Status::Internal, "internal error").into()
}

/// Run `f` where it may block.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> sparkles::Result<T> {
    let span = tracing::Span::current();
    tokio::task::spawn_blocking(move || {
        sparkles_runtime::cpus::place_request();
        span.in_scope(f)
    })
    .await
    .map_err(|e| sparkles::Error::Io(std::io::Error::other(e)))
}

fn refused(r: Refused, bearer: bool) -> Failure {
    let (status, text) = match r {
        Refused::Expired if bearer => {
            (Status::TokenExpired, "token-expired: the token has expired")
        }
        // the same words for a wrong user and a wrong password
        Refused::Invalid | Refused::Expired | Refused::NotAllowed => (
            Status::Unauthorized,
            "unauthorized: the credentials are not valid",
        ),
        Refused::Limited => (
            Status::AuthenticationRateLimit,
            "rate-limited: too many failed logins. Retry later",
        ),
        Refused::Busy => (
            Status::AuthProviderFailed,
            "auth-busy: the server cannot check credentials now. Retry later",
        ),
        Refused::Provider => (
            Status::AuthProviderFailed,
            "auth-provider: the identity provider cannot be reached",
        ),
    };
    Failure::new(status, text)
}

impl Backend for Server {
    type Certificate = Peer;
    type Login = Login;
    type Transaction = Transaction;
    type Cursor = Box<Cursor>;
    type Account = Input;

    fn account(&self) -> Input {
        let meter = self.st.admission.bolt_meter();
        Input(meter.reserve(0).expect("zero bytes always fit"))
    }

    fn upgrade(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        sparkles_runtime::auth::check_websocket(&self.st, headers)
    }

    async fn logon(
        &self,
        peer: &sparkles_bolt::Peer<Peer>,
        credentials: Credentials,
    ) -> Result<Login, Failure> {
        let (header, bearer) = match credentials {
            Credentials::None => (None, false),
            Credentials::Basic {
                principal,
                password,
            } => {
                // the header ends the name at its first colon
                if principal.contains(':') {
                    return Err(refused(Refused::Invalid, false));
                }
                let pair = BASE64.encode(format!("{principal}:{password}"));
                (Some(format!("Basic {pair}")), false)
            }
            Credentials::Bearer { token } => (Some(format!("Bearer {token}")), true),
        };
        let header = header
            .map(|h| HeaderValue::from_str(&h))
            .transpose()
            .map_err(|_| refused(Refused::Invalid, bearer))?
            .map(|mut h| {
                h.set_sensitive(true);
                h
            });
        let principal = self
            .authenticate(peer, header.clone())
            .await
            .map_err(|r| refused(r, bearer))?;
        Ok(Login {
            principal,
            credentials: header,
            bearer,
        })
    }

    async fn check(
        &self,
        peer: &sparkles_bolt::Peer<Peer>,
        login: &mut Login,
        open: bool,
    ) -> Result<(), Failure> {
        if self.st.access_current(&login.principal) {
            return Ok(());
        }
        let before = login.principal.access_epoch();
        login.principal = self
            .authenticate(peer, login.credentials.clone())
            .await
            .map_err(|r| match r {
                // a revoked token is told apart from a wrong one, since it was right
                Refused::Invalid | Refused::NotAllowed if login.bearer => {
                    refused(Refused::Expired, true)
                }
                r => refused(r, login.bearer),
            })?;
        if open && login.principal.access_epoch() != before {
            return Err(Failure::new(
                Status::AuthorizationExpired,
                "authorization-expired: the access policy changed. Run the transaction again",
            ));
        }
        Ok(())
    }

    async fn admit(&self, peer: &sparkles_bolt::Peer<Peer>, login: &Login) -> Result<(), Failure> {
        self.limited(peer, &login.principal, None, async { Ok(()) })
            .await
            .map_err(|r| r.failure)
    }

    async fn begin(
        &self,
        call: Call<'_, Server>,
        extra: &Extra,
    ) -> Result<Begun<Transaction>, Failure> {
        let id = obs::new_request_id();
        let request = Request {
            id: &id,
            text: "",
            mode: extra.mode,
            deadline: call.deadline,
        };
        let bookmarks = Bookmark::all(&extra.bookmarks)?;
        let named = self.resolve(call.login, extra.database.as_deref())?;
        if matches!(named, Named::System) {
            return Ok(Begun {
                transaction: Transaction::System,
                database: SYSTEM.into(),
            });
        }
        let begun = async {
            let target = self.open(call.login, &named, &call, request).await?;
            self.wait(&target, &bookmarks, &call, request).await?;
            let server = Server {
                st: self.st.clone(),
                default: None,
            };
            let (pinned, text, mode, deadline) =
                (target.clone(), id.clone(), extra.mode, call.deadline);
            let view = blocking(move || {
                let request = Request {
                    id: &text,
                    text: "",
                    mode,
                    deadline,
                };
                server.view(&pinned, request)
            });
            let view = async { view.await.map_err(|e| request.engine(e)).and_then(|v| v) };
            let view = within(call.cancel, request, view).await?;
            Ok::<_, Refusal>((target, view))
        };
        let (target, view) = begun.await.map_err(|r| r.failure)?;
        Ok(Begun {
            database: target.name.clone(),
            transaction: Transaction::Pinned(target, Arc::new(view)),
        })
    }

    fn commit(&self, transaction: &Transaction) -> Option<String> {
        match transaction {
            Transaction::System => None,
            Transaction::Pinned(_, view) => Some(view.bookmark.clone()),
        }
    }

    async fn run(
        &self,
        call: Call<'_, Server>,
        query: Query<'_, Transaction>,
    ) -> Result<Opened<Box<Cursor>>, Failure> {
        let id = obs::new_request_id();
        let request = Request {
            id: &id,
            text: &query.text,
            mode: query.mode(),
            deadline: call.deadline,
        };
        let (target, pinned) = match query.transaction {
            Some(Transaction::System) => (Err(system_only().into()), None),
            Some(Transaction::Pinned(target, view)) => (Ok(target.clone()), Some(view.clone())),
            None => {
                let target = match self.resolve(call.login, query.extra.database.as_deref()) {
                    Ok(named) => self.open(call.login, &named, &call, request).await,
                    Err(f) => Err(f.into()),
                };
                (target, None)
            }
        };
        let observation = Observation::new(
            self.st.clone(),
            &id,
            "bolt",
            Op::Cypher,
            target.as_ref().ok().map(|t| t.ds.name.clone()),
            &call.login.principal,
        );
        let span = observation.span().clone();
        self.start(call, query, observation, id, target, pinned)
            .instrument(span)
            .await
            .map(|o| Opened {
                cursor: Box::new(o.cursor),
                fields: o.fields,
                database: o.database,
                bookmark: o.bookmark,
            })
            .map_err(|failed| {
                let (observation, refusal) = *failed;
                observation.complete(refusal.http(), &cursor::report(&refusal));
                refusal.failure
            })
    }

    async fn fetch(
        &self,
        cursor: Box<Cursor>,
        fetch: Fetch,
    ) -> Result<(Option<Box<Cursor>>, Fetched), Failure> {
        let span = cursor.span();
        let work = tokio::task::spawn_blocking(move || {
            sparkles_runtime::cpus::place_request();
            span.in_scope(|| cursor.fetch(fetch))
        });
        let (cursor, fetched) = work
            .await
            .map_err(crashed)
            .and_then(|r| r)
            .map_err(|r| r.failure)?;
        Ok((cursor.map(Box::new), fetched))
    }

    async fn release(&self, cursors: Vec<Box<Cursor>>, transaction: Option<Transaction>) {
        // closing deletes spill files and can delete those of an old generation
        let work = tokio::task::spawn_blocking(move || {
            cursors.into_iter().for_each(|c| c.release());
            drop(transaction);
        });
        if let Err(e) = work.await {
            crashed(e);
        }
    }

    fn route(
        &self,
        login: &Login,
        database: Option<&str>,
        bookmarks: &[Arc<str>],
    ) -> Result<Arc<str>, Failure> {
        Bookmark::all(bookmarks)?;
        Ok(self.resolve(login, database)?.name())
    }

    fn databases(&self, login: &Login) -> Vec<Database> {
        let default = self.default.as_deref().map(|d| split_branch(d).0);
        let readable = |name: &str| {
            login
                .principal
                .level_any_branch(name)
                .is_some_and(|l| l >= Level::Read)
        };
        let entry = |name: String, online: bool, message: &str, replica: bool| Database {
            default: default == Some(&*name),
            name: name.into(),
            online,
            message: message.into(),
            replica,
        };
        let open = self.st.datasets();
        let mut out: Vec<Database> = open
            .iter()
            .filter(|(name, _)| readable(name))
            .map(|(name, ds)| {
                let offline = ds.offline.load(Ordering::Acquire);
                let message = if offline {
                    "the dataset is offline"
                } else {
                    ""
                };
                let replica = ds.store.role().is_replica();
                entry(name.clone(), !offline, message, replica)
            })
            .collect();
        for (name, _, why) in self.st.unavailable_datasets() {
            if open.contains_key(&name) || !readable(&name) {
                continue;
            }
            let (online, message) = match &why {
                // it opens for its first request
                Unavailable::Idle => (true, ""),
                Unavailable::Opening => (false, "the dataset is opening"),
                Unavailable::Failed(_) => (false, "the dataset failed to open"),
            };
            out.push(entry(name, online, message, false));
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

#[cfg(test)]
pub(crate) mod tests;
