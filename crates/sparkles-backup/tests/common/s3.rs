// Shared versioned S3 backend for the library, CLI and router tests.
use aws_lc_rs::hmac;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Utc;
use sha2::{Digest, Sha256};
use sparkles_backup::{
    Credentials, OpenEnv, RepoConfig, Repository, RepositoryOptions, S3WritePolicy,
};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const ROOT: &str = "test-lane";

// Verify the wire request independently of object_store's authorizer.
fn verify_signature(
    method: &str,
    path: &str,
    query: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
    required: &[&str],
) {
    let auth = headers["authorization"]
        .strip_prefix("AWS4-HMAC-SHA256 Credential=test-access/")
        .unwrap();
    let (scope, rest) = auth.split_once(", SignedHeaders=").unwrap();
    let (signed, signature) = rest.split_once(", Signature=").unwrap();
    let time = &headers["x-amz-date"];
    let day = &time[..8];
    assert_eq!(scope, format!("{day}/us-east-1/s3/aws4_request"));
    assert_eq!(headers["x-amz-security-token"], "test-session-token");
    for required in required.iter().copied().chain([
        "host",
        "x-amz-date",
        "x-amz-content-sha256",
        "x-amz-security-token",
    ]) {
        assert!(signed.split(';').any(|name| name == required), "{required}");
    }
    let payload = sparkles_backup::blob::hex(&Sha256::digest(body));
    assert_eq!(headers["x-amz-content-sha256"], payload);
    let canonical_headers = signed
        .split(';')
        .map(|name| {
            let value = headers[name]
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            format!("{name}:{value}\n")
        })
        .collect::<String>();
    let encode = |value: &str| {
        use std::fmt::Write;
        let mut encoded = String::new();
        for byte in percent_encoding::percent_decode_str(value) {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                encoded.push(char::from(byte));
            } else {
                write!(encoded, "%{byte:02X}").unwrap();
            }
        }
        encoded
    };
    let mut params = query
        .split('&')
        .filter(|param| !param.is_empty())
        .map(|param| {
            let (name, value) = param.split_once('=').unwrap_or((param, ""));
            (encode(name), encode(value))
        })
        .collect::<Vec<_>>();
    params.sort_unstable();
    let canonical_query = params
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let canonical =
        format!("{method}\n{path}\n{canonical_query}\n{canonical_headers}\n{signed}\n{payload}");
    let hashed = sparkles_backup::blob::hex(&Sha256::digest(canonical));
    let sign = |key: &[u8], message: &str| {
        hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), message.as_bytes())
    };
    let mut key = sign(b"AWS4test-secret", day);
    for part in ["us-east-1", "s3", "aws4_request"] {
        key = sign(key.as_ref(), part);
    }
    let to_sign = format!("AWS4-HMAC-SHA256\n{time}\n{scope}\n{hashed}");
    assert_eq!(
        signature,
        sparkles_backup::blob::hex(sign(key.as_ref(), &to_sign).as_ref())
    );
}

#[derive(Default)]
struct TestDns {
    deny: AtomicBool,
}

impl Resolver for TestDns {
    fn resolve(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        assert_eq!(host, "s3-controls.test");
        Ok(vec![if self.deny.load(Ordering::SeqCst) {
            Ipv4Addr::new(169, 254, 1, 1).into()
        } else {
            Ipv4Addr::LOCALHOST.into()
        }])
    }
}

#[derive(Clone)]
struct Stored {
    data: Vec<u8>,
    version: String,
    modified: chrono::DateTime<Utc>,
    headers: HashMap<String, String>,
}

#[derive(Default)]
struct Backend {
    objects: BTreeMap<String, Stored>,
    old: BTreeMap<String, Stored>,
    ignore_version: bool,
    next_version: u64,
    expire_retention: bool,
    legal_hold: Option<String>,
    deny_delete: Option<String>,
    retry_delete: Option<String>,
    timeout_manifest: bool,
    manifest_puts: usize,
    restored: bool,
    clock_offset_hours: i64,
    clock_offset_minutes: i64,
    override_date: Option<String>,
    omit_date: bool,
    block_after_head: Option<(String, usize, Arc<TestDns>)>,
    break_lease_after_head: Option<String>,
    concurrent_retention: Option<String>,
    blob_gets: usize,
    extensions: usize,
    immutable_deletes: usize,
    /// An access key the service no longer accepts.
    refused_access: Option<String>,
    /// The method and a part of the path of requests that get no answer.
    stall: Option<(&'static str, &'static str)>,
    stalled: usize,
}

#[derive(Default)]
struct Response {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
    head: bool,
}

impl Response {
    fn status(status: u16) -> Self {
        Self {
            status,
            ..Default::default()
        }
    }

    fn xml(status: u16, body: String) -> Self {
        Self {
            status,
            body: body.into_bytes(),
            ..Default::default()
        }
    }
}

impl Backend {
    fn respond(
        &mut self,
        method: &str,
        target: &str,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    ) -> Response {
        if let Some(access) = &self.refused_access
            && headers["authorization"].contains(&format!("Credential={access}/"))
        {
            return Response::xml(403, "<Error><Code>InvalidAccessKeyId</Code></Error>".into());
        }
        let clock = Utc::now()
            + chrono::Duration::hours(self.clock_offset_hours)
            + chrono::Duration::minutes(self.clock_offset_minutes);
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let key = path
            .strip_prefix("/bucket/")
            .unwrap_or(&path[1..])
            .to_string();
        let version = query
            .split('&')
            .find_map(|value| value.strip_prefix("versionId="))
            .map(|value| {
                percent_encoding::percent_decode_str(value)
                    .decode_utf8()
                    .unwrap()
            });
        let is_blob = key.starts_with(&format!("{ROOT}/blobs/"));
        let immutable = is_blob || key.starts_with(&format!("{ROOT}/backups/"));
        let checked_body = || {
            let mut required = vec!["x-amz-sdk-checksum-algorithm", "x-amz-checksum-sha256"];
            required.extend(
                [
                    "x-amz-storage-class",
                    "x-amz-object-lock-mode",
                    "x-amz-object-lock-retain-until-date",
                    "x-amz-object-lock-legal-hold",
                    "if-none-match",
                ]
                .into_iter()
                .filter(|name| headers.contains_key(*name)),
            );
            verify_signature(method, path, query, &headers, &body, &required);
            assert_eq!(headers["x-amz-sdk-checksum-algorithm"], "SHA256");
            assert_eq!(
                headers["x-amz-checksum-sha256"],
                STANDARD.encode(Sha256::digest(&body))
            );
            assert!(!headers.contains_key("x-amz-bypass-governance-retention"));
        };
        if method == "PUT" && query.contains("retention=") {
            checked_body();
            let object = self.objects.get_mut(&key).unwrap();
            assert_eq!(version.as_deref(), Some(object.version.as_str()));
            let xml = std::str::from_utf8(&body).unwrap();
            let until = xml
                .split_once("<RetainUntilDate>")
                .unwrap()
                .1
                .split_once("</RetainUntilDate>")
                .unwrap()
                .0;
            let previous = &object.headers["x-amz-object-lock-retain-until-date"];
            assert!(until > previous.as_str());
            object
                .headers
                .insert("x-amz-object-lock-retain-until-date".into(), until.into());
            self.extensions += 1;
            if self.concurrent_retention.as_ref() == Some(&key) {
                self.concurrent_retention = None;
                return Response::xml(403, "<Error><Code>AccessDenied</Code></Error>".into());
            }
            return Response::status(200);
        }
        match method {
            "PUT" => {
                if key.starts_with(&format!("{ROOT}/backups/")) {
                    self.manifest_puts += 1;
                    if self.timeout_manifest && self.manifest_puts == 1 {
                        return Response::status(504);
                    }
                }
                if headers.get("if-none-match").is_some_and(|mode| mode == "*")
                    && self.objects.contains_key(&key)
                {
                    return Response::status(412);
                }
                if let Some(expected) = headers.get("if-match")
                    && self
                        .objects
                        .get(&key)
                        .is_none_or(|object| expected != &format!("\"{}\"", object.version))
                {
                    return Response::status(412);
                }
                if headers.contains_key("x-amz-object-lock-mode")
                    || headers.contains_key("x-amz-storage-class")
                {
                    assert!(immutable);
                    checked_body();
                }
                self.next_version += 1;
                let version = format!("v+{}-/=_~", self.next_version);
                self.objects.insert(
                    key,
                    Stored {
                        data: body,
                        version: version.clone(),
                        modified: clock,
                        headers,
                    },
                );
                let mut response = Response::status(200);
                response.headers.push(("etag", format!("\"{version}\"")));
                response.headers.push(("x-amz-version-id", version));
                response
            }
            "HEAD" | "GET" if query.contains("list-type=2") => {
                let prefix = query
                    .split('&')
                    .find_map(|value| value.strip_prefix("prefix="))
                    .unwrap_or("");
                let prefix = percent_encoding::percent_decode_str(prefix)
                    .decode_utf8()
                    .unwrap();
                let mut result = "<ListBucketResult><IsTruncated>false</IsTruncated>".to_string();
                for (key, object) in &self.objects {
                    if key.starts_with(prefix.as_ref()) {
                        use std::fmt::Write;
                        let modified = object.modified.to_rfc3339();
                        write!(result,
                            "<Contents><Key>{key}</Key><LastModified>{modified}</LastModified><ETag>\"{}\"</ETag><Size>{}</Size><StorageClass>STANDARD</StorageClass></Contents>",
                            object.version, object.data.len(),
                        ).unwrap();
                    }
                }
                result.push_str("</ListBucketResult>");
                Response::xml(200, result)
            }
            "HEAD" | "GET" => {
                if method == "GET" && is_blob {
                    self.blob_gets += 1;
                }
                if method == "HEAD" && self.break_lease_after_head.as_ref() == Some(&key) {
                    self.break_lease_after_head = None;
                    self.objects.retain(|key, _| !key.contains("/locks/"));
                }
                if method == "HEAD"
                    && let Some((blob, remaining, dns)) = &mut self.block_after_head
                    && blob == &key
                {
                    *remaining -= 1;
                    if *remaining == 0 {
                        dns.deny.store(true, Ordering::SeqCst);
                        self.block_after_head = None;
                    }
                }
                let object = self.objects.get(&key);
                let object = match version.as_deref() {
                    Some(v) if !self.ignore_version => object
                        .into_iter()
                        .chain(self.old.get(&key))
                        .find(|o| o.version == v),
                    _ => object,
                };
                let Some(object) = object else {
                    return Response::status(404);
                };
                if method == "GET"
                    && !self.restored
                    && object
                        .headers
                        .get("x-amz-storage-class")
                        .is_some_and(|class| class == "DEEP_ARCHIVE")
                {
                    return Response::xml(
                        403,
                        "<Error><Code>InvalidObjectState</Code></Error>".into(),
                    );
                }
                let mut response = Response::status(200);
                response.head = method == "HEAD";
                response
                    .headers
                    .push(("etag", format!("\"{}\"", object.version)));
                response
                    .headers
                    .push(("x-amz-version-id", object.version.clone()));
                response.headers.push((
                    "last-modified",
                    object.modified.format("%a, %d %b %Y %T GMT").to_string(),
                ));
                let dates = if immutable && self.expire_retention {
                    clock + chrono::Duration::days(30)
                } else {
                    clock
                };
                if !(self.omit_date && immutable) {
                    let date = if immutable {
                        self.override_date.clone()
                    } else {
                        None
                    };
                    response.headers.push((
                        "date",
                        date.unwrap_or_else(|| dates.format("%a, %d %b %Y %T GMT").to_string()),
                    ));
                }
                for field in [
                    "x-amz-object-lock-mode",
                    "x-amz-object-lock-retain-until-date",
                    "x-amz-object-lock-legal-hold",
                ] {
                    if let Some(value) = object.headers.get(field) {
                        response.headers.push((field, value.clone()));
                    }
                }
                if self.legal_hold.as_ref() == Some(&key) {
                    response
                        .headers
                        .push(("x-amz-object-lock-legal-hold", "ON".into()));
                }
                response.body.clone_from(&object.data);
                response
            }
            "POST" if query.starts_with("delete") => {
                let mut response = "<DeleteResult>".to_string();
                for field in std::str::from_utf8(&body).unwrap().split("<Key>").skip(1) {
                    let key = field.split_once("</Key>").unwrap().0;
                    assert!(!key.contains("/blobs/") && !key.contains("/backups/"));
                    self.objects.remove(key);
                    response.push_str(&format!("<Deleted><Key>{key}</Key></Deleted>"));
                }
                response.push_str("</DeleteResult>");
                Response::xml(200, response)
            }
            "DELETE" => {
                if immutable {
                    assert!(!headers.contains_key("x-amz-bypass-governance-retention"));
                    verify_signature(method, path, query, &headers, &body, &[]);
                    let object = &self.objects[&key];
                    assert_eq!(version.as_deref(), Some(object.version.as_str()));
                    self.immutable_deletes += 1;
                    if self.retry_delete.as_ref() == Some(&key) {
                        self.retry_delete = None;
                        return Response::status(503);
                    }
                    if !self.expire_retention
                        || self.legal_hold.as_ref() == Some(&key)
                        || self.deny_delete.as_ref() == Some(&key)
                    {
                        return Response::xml(403, "<Error><Code>AccessDenied</Code><Message>private response</Message></Error>".into());
                    }
                }
                self.objects.remove(&key);
                Response::status(204)
            }
            _ => panic!("unexpected S3 request {method} {target}"),
        }
    }
}

async fn connection(stream: TcpStream, state: Arc<Mutex<Backend>>) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    if stream.read_line(&mut line).await.unwrap() == 0 {
        return;
    }
    let mut request = line.split_ascii_whitespace();
    let method = request.next().unwrap().to_string();
    let target = request.next().unwrap().to_string();
    let mut headers = HashMap::new();
    loop {
        line.clear();
        stream.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim_end().split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_string());
    }
    let mut body = vec![
        0;
        headers
            .get("content-length")
            .map_or(0, |n| n.parse().unwrap())
    ];
    stream.read_exact(&mut body).await.unwrap();
    let stalled = {
        let mut state = state.lock().unwrap();
        let stalled = state
            .stall
            .is_some_and(|(stalled, part)| stalled == method && target.contains(part));
        state.stalled += usize::from(stalled);
        stalled
    };
    if stalled {
        // keeps the connection open for as long as the client waits
        let _ = stream.read(&mut [0]).await;
        return;
    }
    let response = state
        .lock()
        .unwrap()
        .respond(&method, &target, headers, body);
    let mut header = format!(
        "HTTP/1.1 {} test\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status,
        response.body.len()
    );
    for (name, value) in &response.headers {
        header.push_str(&format!("{name}: {value}\r\n"));
    }
    header.push_str("\r\n");
    stream.write_all(header.as_bytes()).await.unwrap();
    if !response.head && method != "HEAD" {
        stream.write_all(&response.body).await.unwrap();
    }
}

async fn open(policy: S3WritePolicy) -> (tempfile::TempDir, Repository, Arc<Mutex<Backend>>) {
    open_with(policy, None).await
}

async fn open_with(
    policy: S3WritePolicy,
    dns: Option<Arc<TestDns>>,
) -> (tempfile::TempDir, Repository, Arc<Mutex<Backend>>) {
    let temp = tempfile::tempdir().unwrap();
    let credentials = temp.path().join("credentials.json");
    std::fs::write(
        &credentials,
        r#"{"accessKeyId":"test-access","secretAccessKey":"test-secret","sessionToken":"test-session-token"}"#,
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = if dns.is_some() {
        format!(
            "http://s3-controls.test:{}",
            listener.local_addr().unwrap().port()
        )
    } else {
        format!("http://{}", listener.local_addr().unwrap())
    };
    let state = Arc::new(Mutex::new(Backend::default()));
    let worker = state.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(connection(stream, worker.clone()));
        }
    });
    let cfg = RepoConfig {
        endpoint: Some(endpoint),
        allow_http: true,
        region: Some("us-east-1".into()),
        credentials: Credentials::File {
            path: credentials.display().to_string(),
        },
        ..RepoConfig::from_url("test", "s3://bucket/test-lane").unwrap()
    };
    let repo = Repository::open_with_options(
        &cfg,
        &OpenEnv {
            outbound: dns.map(|resolver| OutboundPolicy {
                allow_private: true,
                resolver,
                ..Default::default()
            }),
            ..Default::default()
        },
        &RepositoryOptions {
            s3_policy: Some(policy),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (temp, repo, state)
}
