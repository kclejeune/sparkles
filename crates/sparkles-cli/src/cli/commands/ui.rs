//! Launch the trusted native shell or a paired foreground browser workbench.
use anyhow::{Context, Result, ensure};
use axum::{
    extract::{Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
};
use sparkles_runtime::{
    config::launch::{Launch, Target, open_browser},
    shutdown,
    state::{AppState, DbType},
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(clap::Args)]
pub struct Args {
    /// Require an installed Sparkles Desktop
    #[arg(long, conflicts_with = "browser")]
    desktop: bool,
    /// Use the system browser
    #[arg(long)]
    browser: bool,
    /// Select a configured instance
    #[arg(long, conflicts_with_all = ["server", "loc", "data_dir"])]
    profile: Option<String>,
    #[arg(long)]
    /// Read a version 1 root. Repeat to compose roots
    config: Vec<PathBuf>,
    /// Open a remote deployment by URL or @NAME
    #[arg(long, conflicts_with_all = ["loc", "data_dir"])]
    server: Option<String>,
    /// Open one existing database as main
    #[arg(long, conflicts_with = "data_dir")]
    loc: Option<PathBuf>,
    /// Open this catalog
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[cfg(feature = "auth")]
fn desktop() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("SPARKLES_DESKTOP_BIN") {
        let path = PathBuf::from(path);
        return (path.is_absolute() && path.is_file()).then_some(path);
    }
    let name = format!("sparkles-desktop{}", std::env::consts::EXE_SUFFIX);
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.to_owned());
    }
    #[cfg(target_os = "macos")]
    dirs.push("/Applications/Sparkles.app/Contents/MacOS".into());
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .filter(|p| p.is_absolute())
        .map(|p| p.join(&name))
        .find(|p| p.is_file())
}

pub fn run(app: crate::Application, args: Args) -> Result<()> {
    let local = match (args.loc, args.data_dir) {
        (Some(store), _) => Some(Target::Store(
            store.canonicalize().context("cannot open store")?,
        )),
        (_, Some(dir)) => Some(Target::Catalog(std::path::absolute(dir)?)),
        _ => None,
    };
    let ambient = || {
        std::env::var("SPARKLES_SERVER")
            .ok()
            .filter(|s| !s.is_empty())
    };
    let server = if local.is_none() && args.profile.is_none() {
        args.server.or_else(ambient)
    } else {
        None
    };
    let request = Launch::resolve(args.config, args.profile, server, local)?;
    let choice = &request.selected;
    choice.validate()?;
    #[cfg(not(feature = "auth"))]
    if matches!(choice.target, Target::Remote(_)) {
        anyhow::bail!("remote workbenches require a build with auth");
    }
    #[cfg(feature = "auth")]
    if !args.browser
        && let Some(exe) = desktop()
    {
        eprintln!("Desktop: {}", choice.display());
        return sparkles_runtime::config::launch::ipc::send(request, || {
            use std::process::{Command, Stdio};
            Command::new(exe)
                .env_remove("SPARKLES_TOKEN")
                .env_remove("SPARKLES_TLS_IDENTITY")
                .env_remove("SPARKLES_TLS_PKCS11_PIN")
                .env_remove("SPARKLES_TLS_PKCS11_URI")
                .env_remove("SPARKLES_TLS_PKCS11_MODULE")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("cannot start Sparkles Desktop")?;
            Ok(())
        });
    }
    ensure!(
        !args.desktop,
        "install Sparkles Desktop and add sparkles-desktop to PATH, or use --browser"
    );
    eprintln!("Browser: {}", choice.display());
    if let Target::Remote(base) = &choice.target {
        return open_browser(&format!("{base}/ui/"));
    }
    let temporary;
    let (path, store) = match &choice.target {
        Target::Catalog(path) => (path.as_path(), None),
        Target::Store(store) => {
            temporary = tempfile::tempdir()?;
            (temporary.path(), Some(store))
        }
        _ => unreachable!(),
    };
    let state = Arc::new(AppState::new(
        path,
        Default::default(),
        Duration::from_secs(30),
    )?);
    if let Some(store) = store {
        state.attach_existing("main", store)?;
    } else if state.datasets().is_empty() && state.unavailable_datasets().is_empty() {
        state.create("main", DbType::Persistent)?;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(sparkles_runtime::THREAD_STACK)
        .enable_all()
        .build()?;
    let managed = {
        let _enter = runtime.enter();
        sparkles_runtime::lifecycle::Managed::start(
            state.clone(),
            vec![],
            Default::default(),
            |_, _| Ok(()),
            |_| eprintln!("Workbench startup failed"),
        )?
    };
    let control = managed.control();
    let result: Result<()> = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let code = Uuid::new_v4().simple().to_string()[..12].to_owned();
        let pairing = Pairing::new(origin.clone(), code.clone());
        let router = app
            .router(state.clone())
            .layer(middleware::from_fn_with_state(pairing, authorize));
        open_browser(&format!("{origin}/pair"))?;
        eprintln!("Enter pairing code {code} at {origin}/pair (Ctrl-C to stop)");
        let (tx, rx) = tokio::sync::oneshot::channel();
        let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{SignalKind, signal};
                if let Ok(mut term) = signal(SignalKind::terminate()) {
                    tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
                } else {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
            control.drain();
            let _ = tx.send(());
        });
        shutdown::drain(
            std::future::IntoFuture::into_future(serve),
            rx,
            Duration::from_secs(2),
        )
        .await?;
        Ok(())
    });
    drop(runtime);
    managed.shutdown(Instant::now() + shutdown::CANCEL_WAIT)?;
    sparkles_runtime::auth::flush(&state);
    result
}

enum PairState {
    Pending(String),
    Active(Instant),
}

#[derive(Clone)]
struct Pairing {
    origin: String,
    state: Arc<Mutex<PairState>>,
    cookie: String,
    start: Instant,
}
impl Pairing {
    fn new(origin: String, code: String) -> Self {
        Self {
            origin,
            state: Arc::new(Mutex::new(PairState::Pending(code))),
            cookie: format!("sparkles-pair-{}={}", Uuid::new_v4(), Uuid::new_v4()),
            start: Instant::now(),
        }
    }
}

async fn authorize(State(pair): State<Pairing>, mut req: Request, next: Next) -> Response {
    let headers = req.headers();
    let origin = headers.get(header::ORIGIN);
    let same = origin.is_some_and(|o| o == pair.origin.as_str())
        && headers.get_all(header::ORIGIN).iter().count() == 1;
    if headers.get_all(header::HOST).iter().count() != 1
        || !headers
            .get(header::HOST)
            .is_some_and(|h| h == &pair.origin[7..])
        || (origin.is_some()
            || !matches!(*req.method(), Method::GET | Method::HEAD)
            || headers.contains_key(header::UPGRADE))
            && !same
        || req.uri().authority().is_some()
        || req.uri().path().starts_with("/_desktop")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.uri().path() == "/pair" {
        if req.method() == Method::GET {
            let headers = [
                (header::CACHE_CONTROL, "no-store"),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; form-action 'self'; frame-ancestors 'none'",
                ),
            ];
            let form = Html(concat!(
                "<title>Sparkles</title><form method=post>",
                "<label>Terminal pairing code <input name=code autocomplete=off required autofocus></label>",
                "<button>Open Sparkles</button></form>"
            ));
            return (headers, form).into_response();
        }
        if req.method() != Method::POST || pair.start.elapsed() > Duration::from_secs(300) {
            return StatusCode::FORBIDDEN.into_response();
        }
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), 128).await else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let mut state = pair.state.lock().unwrap();
        let PairState::Pending(code) = &*state else {
            return StatusCode::FORBIDDEN.into_response();
        };
        if bytes.as_ref() != format!("code={code}").as_bytes() {
            return StatusCode::FORBIDDEN.into_response();
        }
        *state = PairState::Active(Instant::now());
        return (
            [(
                header::SET_COOKIE,
                format!(
                    "{}; Path=/; HttpOnly; SameSite=Strict; Max-Age=1800",
                    pair.cookie
                ),
            )],
            Redirect::to("/ui/"),
        )
            .into_response();
    }
    if !matches!(*pair.state.lock().unwrap(),PairState::Active(since) if since.elapsed()<Duration::from_secs(1800))
        || !headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok())
            .flat_map(|s| s.split(';'))
            .any(|s| s.trim() == pair.cookie)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    req.headers_mut().remove(header::COOKIE);
    req.headers_mut().remove(header::AUTHORIZATION);
    next.run(req).await
}
