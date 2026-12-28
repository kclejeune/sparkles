use super::*;
use crate::outbound::{Allow, Resolver};
use crate::sparql::svccache::ServiceCache;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, TcpListener, TcpStream};

const QUERY: &str = r#"SELECT * WHERE { ?s ?p "a+b & #é" }"#;

struct LocalDns;

impl Resolver for LocalDns {
    fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        assert_eq!(host, "private.test");
        Ok(vec!["127.0.0.2".parse().unwrap()])
    }
}

fn policy() -> OutboundPolicy {
    OutboundPolicy {
        allow_private: false,
        allow: vec![
            "127.0.0.1".parse().unwrap(),
            Allow::Host("private.test".into()),
        ],
        resolver: Arc::new(LocalDns),
        timeout: Duration::from_secs(5),
        ..Default::default()
    }
}

struct Request {
    line: String,
    body: String,
    headers: Vec<String>,
}

// An empty connection releases accept() when the policy stops the chain before the final 200.
fn run(
    policy: OutboundPolicy,
    redirects: &[(u16, &str)],
    query: &str,
) -> (Result<String>, Vec<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::scope(|scope| {
        let server = scope.spawn(move || {
            let mut requests = Vec::new();
            for (i, stream) in listener.incoming().enumerate() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let mut len = 0;
                let mut headers = Vec::new();
                for header in reader.by_ref().lines() {
                    let header = header.unwrap().to_ascii_lowercase();
                    if header.is_empty() {
                        break;
                    }
                    if let Some(n) = header.strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                    headers.push(header);
                }
                // A stale POST length on a redirected GET must not stall the test.
                let mut body = vec![0; if line.starts_with("POST ") { len } else { 0 }];
                reader.read_exact(&mut body).unwrap();
                requests.push(Request {
                    line: line.trim().to_owned(),
                    body: String::from_utf8(body).unwrap(),
                    headers,
                });
                let stream = reader.get_mut();
                if let Some((status, location)) = redirects.get(i) {
                    write!(stream, "HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
                    break;
                }
            }
            requests
        });
        let result = open(
            &policy,
            &RequestBudget::new(&policy),
            &format!("http://{addr}/sparql"),
            query,
            policy.timeout,
            &Arc::new(ServiceCache::new(0)),
            || false,
        )
        .and_then(|mut response| {
            let mut body = String::new();
            response.body.read_to_string(&mut body)?;
            Ok(body)
        });
        drop(TcpStream::connect(addr));
        (result, server.join().unwrap())
    })
}

#[test]
fn redirect_preserves_query() {
    for status in [301, 302, 303, 307, 308] {
        let (result, requests) = run(policy(), &[(status, "/next?graph=g")], QUERY);
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(requests.len(), 2);
        let form =
            reqwest::Url::parse_with_params("http://example.test", [("query", QUERY)]).unwrap();
        let form = form.query().unwrap();
        assert_eq!(requests[0].line, "POST /sparql HTTP/1.1");
        assert_eq!(requests[0].body, form);
        let (line, body) = if status <= 303 {
            (format!("GET /next?graph=g&{form} HTTP/1.1"), String::new())
        } else {
            ("POST /next?graph=g HTTP/1.1".into(), form.into())
        };
        assert_eq!(requests[1].line, line, "HTTP {status}");
        assert_eq!(requests[1].body, body, "HTTP {status}");
    }
}

#[test]
fn redirect_filters_hook_headers_on_method_change() {
    // The process-wide hook must only supply headers for these requests.
    thread_local! {
        static ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    assert!(crate::outbound::set_headers_hook(|add| {
        if ACTIVE.get() {
            add("cOnTeNt-TyPe", "application/test");
            add("Content-LENGTH", "7"); // query=q
            add("aUtHoRiZaTiOn", "test");
            add("X-Trace", "keep");
        }
    }));
    for status in [301, 302, 303, 307, 308] {
        ACTIVE.set(true);
        let (result, requests) = run(policy(), &[(status, "/next")], "q");
        ACTIVE.set(false);
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(requests.len(), 2);
        for header in [
            "content-type: application/test",
            "content-length: 7",
            "authorization: test",
        ] {
            assert!(requests[0].headers.iter().any(|h| h == header), "{header}");
            assert_eq!(
                requests[1].headers.iter().any(|h| h == header),
                status >= 307,
                "HTTP {status}, {header}"
            );
        }
        assert!(requests[1].headers.iter().any(|h| h == "x-trace: keep"));
    }
}

#[test]
fn redirect_preserves_raw_endpoint_parameters() {
    let params = "flag&lang=en%20GB&tag=a%2fb&tag=c%26d&empty=&q%3Duery=%FF";
    let location = format!("/next?%71uery=old&{params}&query&que%72y=other#fragment");
    for status in [302, 307] {
        let (result, requests) = run(policy(), &[(status, &location)], QUERY);
        assert_eq!(result.unwrap(), "ok");
        let expected = if status == 302 {
            format!("GET /next?{params}&{} HTTP/1.1", requests[0].body)
        } else {
            format!("POST /next?{params} HTTP/1.1")
        };
        assert_eq!(requests[1].line, expected);
    }
}

#[test]
fn redirect_rechecks_destination_and_hop_limit() {
    for (location, reason) in [
        ("http://127.0.0.2/", "loopback"),
        ("http://private.test/", "refused by the outbound policy"),
    ] {
        let (result, requests) = run(policy(), &[(301, "/again"), (307, location)], QUERY);
        assert!(
            matches!(&result, Err(Error::NotPermitted(m)) if m.contains(reason)),
            "{result:?}"
        );
        assert_eq!(requests.len(), 2);
    }
    let (result, requests) = run(policy(), &[(302, "ftp://127.0.0.1/")], QUERY);
    assert!(matches!(result, Err(Error::Service(m)) if m.contains("only http and https")));
    assert_eq!(requests.len(), 1);
    let mut policy = policy();
    policy.max_redirects = 1;
    let (result, requests) = run(policy, &[(303, "/again"), (302, "/again")], QUERY);
    assert!(matches!(result, Err(Error::Service(m)) if m.contains("more than 1 redirects")));
    assert_eq!(requests.len(), 2);
}

#[test]
fn redirect_keeps_get_and_replaces_duplicate_query_parameters() {
    let (result, requests) = run(
        policy(),
        &[
            (302, "/one"),
            (308, "two?query=wrong&lang=en&%71uery=other"),
        ],
        QUERY,
    );
    assert_eq!(result.unwrap(), "ok");
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].line,
        format!("GET /two?lang=en&{} HTTP/1.1", requests[0].body)
    );
    assert!(requests[2].body.is_empty());
}

#[test]
fn redirect_limits_encoded_url_length() {
    let query = "+".repeat(MAX_GET_URL / 2);
    for status in [301, 302] {
        let (result, requests) = run(policy(), &[(status, "/long")], &query);
        assert_eq!(result.unwrap(), "ok");
        assert_eq!(requests[1].line, "POST /long HTTP/1.1");
        assert_eq!(requests[1].body, requests[0].body);
    }
    let (result, requests) = run(policy(), &[(303, "/long")], &query);
    assert!(matches!(result, Err(Error::Service(m)) if m.contains("GET URL limit")));
    assert_eq!(requests.len(), 1);
}

#[test]
fn redirect_respects_allowlist_and_custom_tls_origin() {
    let mut local = policy();
    local.allow_private = true;
    local.allow = vec![Allow::Host("127.0.0.1".into())];
    let (result, requests) = run(local, &[(301, "http://other.test/")], QUERY);
    assert!(matches!(result, Err(Error::NotPermitted(m)) if m.contains("allowlist")));
    assert_eq!(requests.len(), 1);

    let mut custom = policy();
    custom.tls.insecure_skip_verify = true;
    let (result, requests) = run(custom, &[(308, "http://127.0.0.1:1/")], QUERY);
    assert!(matches!(result, Err(Error::NotPermitted(m)) if m.contains("TLS options")));
    assert_eq!(requests.len(), 1);
}
