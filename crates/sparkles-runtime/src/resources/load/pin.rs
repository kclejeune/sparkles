//! Trust on first use: a person asks the server to read the files of a version that has no
//! digests and to record what it found. Every later load is verified against these
//! digests. Loads and schedules never do this by themselves.
use super::*;
use crate::resources::Distribution;
use crate::resources::task::Progress;
use crate::server_memory::transfer::Charged;
use sparkles::outbound::{OutboundPolicy, SourceClient};

/// The URLs that one size probe asks for.
pub(in crate::resources) const MAX_PROBES: usize = 64;
/// The time that one size probe may take for all its URLs.
const PROBE_TIME: Duration = Duration::from_secs(15);
/// The requests of one probe, or of one read of a registry, at once.
const PARALLEL: usize = 8;
/// The bytes of all documents that one preview of a registry reads, such as its list and the
/// details of the entries on the page. One document takes at most
/// [`MAX_FILE_BYTES`](crate::resources::MAX_FILE_BYTES).
pub(in crate::resources) const PAGE_BYTES: usize = 64 << 20;

/// What a `HEAD` request says of a file.
struct Headers {
    byte_size: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
    hops: Vec<String>,
}

/// Ask for the headers of a file. An origin that refuses `HEAD` is asked with `GET`, whose
/// body is not read.
async fn headers(client: &SourceClient) -> ApiResult<Headers> {
    let mut response = client.head().await.map_err(download_error)?;
    if matches!(response.status().as_u16(), 400 | 403 | 405 | 501) {
        response = client.get(0).await.map_err(download_error)?;
    }
    if response.status() != StatusCode::OK {
        return Err(transfer::status_error(response.status()));
    }
    let header = |name| response.header(name).map(str::to_owned);
    Ok(Headers {
        byte_size: header("content-length")
            .filter(|_| !response.encoded())
            .and_then(|n| n.parse().ok()),
        etag: header("etag"),
        last_modified: header("last-modified"),
        hops: client.hops(),
    })
}

/// The size of a file as its origin states it, or why it is unknown.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::resources) struct Sized {
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    byte_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Ask the origins of `urls` how large the files are. The requests carry no operator
/// credential, and nothing is stored.
pub(in crate::resources) fn sizes(
    st: &AppState,
    urls: Vec<String>,
    opts: &WriteOptions,
) -> ApiResult<Vec<Sized>> {
    use futures_util::StreamExt;
    online(st)?;
    let time = PROBE_TIME.min(st.outbound.timeout);
    let (deadline, opts) = probe::until(opts, time)?;
    let policy = &OutboundPolicy {
        timeout: time,
        request_timeout: time,
        ..st.outbound.clone()
    };
    let one = |url: String| async move {
        let asked = async {
            if !matches!(Location::parse(&url)?, Location::Http) {
                return Err(
                    super::super::invalid("only HTTP and HTTPS files have a size probe").into(),
                );
            }
            let client = policy
                .source_client(&url, deadline, None)
                .map_err(download_error)?;
            headers(&client).await
        };
        let (byte_size, error) = match asked.await {
            Ok(h) => (h.byte_size, None),
            Err(e) => (None, e.1["error"].as_str().map(str::to_owned)),
        };
        Sized {
            url,
            byte_size,
            error,
        }
    };
    let all = futures_util::stream::iter(urls.into_iter().map(one))
        .buffered(PARALLEL)
        .collect::<Vec<_>>();
    Ok(probe::runtime()?.block_on(until_cancelled(all, &opts))?)
}

/// The files of `pin` without a digest, which the caller may pin once the terms are
/// accepted, and whether the terms restrict them.
pub(in crate::resources) fn unpinned(
    st: &AppState,
    view: &View,
    pin: &Pin,
    opts: &WriteOptions,
) -> ApiResult<(Vec<Distribution>, bool)> {
    view.changes(&pin.resource)?;
    st.resources.changeable()?;
    probe::data_dir(st)?;
    let catalog = read_catalog(st, opts)?;
    let (_, version) = recipe::resolve(&catalog, pin)?;
    if version.retired.is_some() {
        return Err(retired(pin));
    }
    let restricted = check_terms_of(view, &catalog, [pin].into(), opts)?;
    let files = version.input.distributions.iter();
    let files = files.filter(|d| d.sha256.is_none()).cloned().collect();
    Ok((files, restricted.contains(pin)))
}

/// The address that a first download uses: HTTPS also for an `http` URL, as the digest
/// that it learns has nothing to be compared with.
fn secure(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_owned();
    };
    if parsed.scheme() == "http" && parsed.port().is_none() && !loopback(url) {
        // neither fails for a URL with a host
        let _ = parsed.set_scheme("https");
        return parsed.into();
    }
    url.to_owned()
}

fn loopback(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| match u.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    })
}

/// Refuse a file that any hop served without TLS.
fn check_hops(st: &AppState, resource: &str, hops: &[String]) -> ApiResult<()> {
    let insecure = |hop: &&String| hop.starts_with("http://") && !loopback(hop);
    let allowed = || {
        let ids = &st.source_store.source_insecure_promotion;
        ids.iter().any(|id| id == resource)
    };
    match hops.iter().find(insecure) {
        Some(hop) if !allowed() => Err(err_code(
            StatusCode::BAD_GATEWAY,
            "source-insecure",
            format!(
                "{hop} is not served over HTTPS, so what it serves cannot be trusted on first use"
            ),
        )),
        _ => Ok(()),
    }
}

/// Read every file of `pin` that has no digest into the store, and record the digest and
/// the size of each on the version.
pub(in crate::resources) fn fetch_and_pin(
    st: &AppState,
    p: &Principal,
    pin: &Pin,
    opts: &WriteOptions,
    progress: &Progress,
) -> ApiResult<Vec<Distribution>> {
    let view = st.resources.grants.view(p);
    let (wanted, limited) = unpinned(st, &view, pin, opts)?;
    let stop = sparkles::task::Cancellation::from_flags([st.resources.stop.clone()]);
    let opts = &WriteOptions {
        cancellation: Some(stop),
        ..opts.clone()
    };
    let mut budget = DOWNLOAD_LIMIT;
    let mut found = Vec::new();
    for (i, file) in wanted.iter().enumerate() {
        progress.source(pin, i + 1, wanted.len(), file.byte_size);
        let url = secure(&file.url);
        let _host = st.resources.monitor.host(probe::host(&url), opts)?;
        let now = first_look(st, &pin.resource, &url, limited, opts)?;
        let size = now.byte_size.or(file.byte_size);
        if size.is_some_and(|n| n > budget) {
            return Err(fetch_error("the files exceed the source download limit"));
        }
        let got = fetch_new(st, &url, limited, &now, budget, opts, progress)
            .map_err(|failed| failed.error)?;
        check_hops(st, &pin.resource, &got.hops)?;
        if let Some(declared) = file.byte_size.filter(|n| *n != got.byte_size) {
            return Err(err_code(
                StatusCode::CONFLICT,
                "source-size-mismatch",
                format!(
                    "{} has {} bytes, but the version declares {declared}",
                    file.url, got.byte_size
                ),
            ));
        }
        budget = budget.saturating_sub(got.byte_size);
        found.push(Distribution {
            byte_size: Some(got.byte_size),
            sha256: Some(got.sha256),
            ..file.clone()
        });
    }
    progress.phase(Phase::Publishing);
    let allowed = || -> ApiResult<()> {
        opts.check()?;
        if !st.access_current(p) {
            return Err(sparkles::Error::NotPermitted(
                "the caller's authorization changed during the download".into(),
            )
            .into());
        }
        Ok(())
    };
    allowed()?;
    if !found.is_empty() {
        // Another write can hold the catalog for a while. The last checks and the end of
        // cancellation come after that wait, right before the write.
        let mut refused = None;
        let publish = || {
            allowed()
                .and_then(|()| Ok(progress.begin_publication()?))
                .map_err(|e| {
                    refused = Some(e);
                    super::super::invalid("the pin was not published")
                })
        };
        let pinned = st.resources.acting(view).pin(pin, &found, &p.id(), publish);
        if let Some(e) = refused {
            return Err(e);
        }
        pinned?;
    }
    Ok(found)
}

/// The validators of a file, once every hop to it is known to use TLS. This precedes the
/// download, which then cannot spend its time on a file that is refused.
fn first_look(
    st: &AppState,
    resource: &str,
    url: &str,
    limited: bool,
    opts: &WriteOptions,
) -> ApiResult<Validators> {
    if !matches!(Location::parse(url)?, Location::File(_)) {
        online(st)?;
    }
    let policy = transfer_policy(st);
    let (location, token, _) = opened(st, probe::data_dir(st)?, &policy, url, limited)?;
    if location.scoped() {
        return match probe(st, url, limited, None, opts).map_err(|f| f.error)? {
            Seen::Changed(now) => Ok(now),
            Seen::Unchanged => Ok(Validators::default()),
        };
    }
    let (deadline, opts) = probe::until(opts, probe::CHECK_TIME.min(st.outbound.timeout))?;
    let client = policy
        .source_client(url, deadline, token.as_deref())
        .map_err(download_error)?;
    let head = probe::runtime()?.block_on(until_cancelled(headers(&client), &opts))??;
    check_hops(st, resource, &head.hops)?;
    Ok(Validators::of(
        head.etag.as_deref(),
        head.last_modified.as_deref(),
        head.byte_size,
    ))
}

/// Reads the documents of one registry, whose address an administrator configured, for one
/// preview.
pub(in crate::resources) struct RegistryReader<'a> {
    st: &'a AppState,
    endpoint: &'a str,
    api_key: bool,
    /// What the documents of the preview may still take, over all its reads.
    room: probe::Room<'a>,
    opts: &'a WriteOptions,
}

impl<'a> RegistryReader<'a> {
    /// A reader whose documents may take `page_bytes` together, however many reads ask for
    /// them. `api_key` says that the service takes its key as `apikey token=KEY`.
    pub(in crate::resources) fn new(
        st: &'a AppState,
        endpoint: &'a str,
        api_key: bool,
        page_bytes: usize,
        opts: &'a WriteOptions,
    ) -> Self {
        Self {
            st,
            endpoint,
            api_key,
            room: probe::Room::new(st.admission.decoded_meter(), page_bytes),
            opts,
        }
    }

    /// The operator's credential for the registry, which is bound to its endpoint.
    fn credential(&self) -> ApiResult<Option<String>> {
        if self.st.data_dir.as_os_str().is_empty() {
            return Ok(None);
        }
        let key = recipe::hash(self.endpoint.as_bytes());
        let (kind, prefix) = if self.api_key {
            ("apikey", "apikey token=")
        } else {
            ("bearer", "Bearer ")
        };
        let token = credential_of(&self.st.data_dir, &key, kind, false)?;
        Ok(token.map(|t| format!("{prefix}{t}")))
    }

    fn read_all(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Charged<String>>>> {
        use futures_util::{StreamExt, TryStreamExt};
        online(self.st)?;
        let time = probe::CHECK_TIME.min(self.st.outbound.timeout);
        let (deadline, opts) = probe::until(self.opts, time)?;
        let credential = self.credential()?;
        let origin = |url: &str| url::Url::parse(url).ok().map(|u| u.origin());
        let own = origin(self.endpoint);
        let policy = &transfer_policy(self.st);
        let room = &self.room;
        let open = |url: String| {
            // a registry's answer can name another host, which gets no credential
            let credential = credential.clone().filter(|_| origin(&url) == own);
            async move {
                let client = policy
                    .source_client_authorized(&url, deadline, credential.as_deref())
                    .map_err(download_error)?
                    .accepting(
                        "application/json, application/ld+json, application/sparql-results+json, */*;q=0.5",
                    );
                let response = client.get(0).await.map_err(download_error)?;
                match response.status() {
                    StatusCode::OK => {}
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                        return Err(err_code(
                            StatusCode::BAD_GATEWAY,
                            "registry-credential-required",
                            format!(
                                "the registry answered HTTP {}; it may need a key, which an operator provisions on the server",
                                response.status().as_u16()
                            ),
                        ));
                    }
                    StatusCode::TOO_MANY_REQUESTS => {
                        return Err(err_code(
                            StatusCode::BAD_GATEWAY,
                            "registry-busy",
                            "the registry limits the rate of requests; try again later",
                        ));
                    }
                    status => return Err(transfer::status_error(status)),
                }
                transfer::check_encoding(response.encoded())?;
                Ok(response)
            }
        };
        let one = |url: String| {
            let response = open(url);
            async move {
                match response.await {
                    Ok(mut response) => {
                        probe::body_text(&mut response, super::super::MAX_FILE_BYTES, room).await
                    }
                    Err(e) => Ok(Err(e)),
                }
            }
        };
        // a page that does not fit ends at once, and its documents give their credit back
        let all = futures_util::stream::iter(urls.iter().cloned().map(one))
            .buffered(PARALLEL)
            .try_collect::<Vec<_>>();
        probe::runtime()?.block_on(until_cancelled(all, &opts))?
    }
}

impl crate::resources::harvest::adapters::Read for RegistryReader<'_> {
    fn read(&self, urls: &[String]) -> ApiResult<Vec<ApiResult<Charged<String>>>> {
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        self.read_all(urls)
    }
}

#[test]
fn first_downloads_use_https() {
    for (given, used) in [
        (
            "http://purl.obolibrary.org/obo/go.owl",
            "https://purl.obolibrary.org/obo/go.owl",
        ),
        ("https://example.org/a.ttl", "https://example.org/a.ttl"),
        ("http://127.0.0.1/a.ttl", "http://127.0.0.1/a.ttl"),
        (
            "http://example.org:8080/a.ttl",
            "http://example.org:8080/a.ttl",
        ),
    ] {
        assert_eq!(secure(given), used);
    }
    assert!(loopback("http://[::1]:8080/") && !loopback("http://10.0.0.1/"));
}
