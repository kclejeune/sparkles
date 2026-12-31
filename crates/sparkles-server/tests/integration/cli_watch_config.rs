//! `serve --watch-config` with a server process: a model configuration mounted the way
//! Kubernetes mounts a ConfigMap is reloaded when the volume's `..data` symlink moves to
//! a new version, and a version that does not load keeps the running configuration.

use crate::common;

use serde_json::{Value as J, json};
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

struct Server {
    child: common::ServerProcess,
    port: u16,
}

impl Server {
    fn start(data: &Path, extra: &[&str], log: &Path, env: &[(&str, &str)]) -> Server {
        let (child, port) = common::ServerProcess::start(
            common::serve()
                .arg("--data-dir")
                .arg(data)
                .args(extra)
                .envs(env.iter().copied())
                .env_remove("SPARKLES_BACKUP_CONFIG")
                .env("RUST_LOG", "info"),
            log,
        );
        let s = Server { child, port };
        let t0 = Instant::now();
        while s.get("/api/v1/server/ready").0 != 200 {
            assert!(
                t0.elapsed() < Duration::from_secs(30),
                "server did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        s
    }

    fn get(&self, path: &str) -> (u16, J) {
        self.get_host(path, "127.0.0.1")
    }

    fn get_host(&self, path: &str, host: &str) -> (u16, J) {
        let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", self.port)) else {
            return (0, J::Null);
        };
        let _ = write!(c, "GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n");
        let mut buf = String::new();
        if c.read_to_string(&mut buf).is_err() {
            return (0, J::Null);
        }
        let Some((head, body)) = buf.split_once("\r\n\r\n") else {
            return (0, J::Null);
        };
        if path == "/api/v1/server/instances" {
            assert!(
                head.to_lowercase().contains("cache-control: no-store"),
                "{head}"
            );
        }
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        (status, serde_json::from_str(body).unwrap_or(J::Null))
    }

    fn providers(&self) -> Vec<String> {
        let (_, v) = self.get("/api/v1/server/models");
        v["providers"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|p| p["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
}

fn eventually(what: &str, f: impl Fn() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(20), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn models(names: &[&str]) -> String {
    let providers: serde_json::Map<String, J> = names
        .iter()
        .map(|n| {
            (
                n.to_string(),
                json!({ "kind": "ollama", "endpoint": "http://127.0.0.1:9" }),
            )
        })
        .collect();
    json!({ "models": { "providers": providers } }).to_string()
}

/// A directory laid out as kubelet lays out a ConfigMap volume, with `models.json`.
struct ConfigMap<'a> {
    root: &'a Path,
    version: usize,
}

impl ConfigMap<'_> {
    fn publish(&mut self, body: &str) {
        self.version += 1;
        let dir = format!("..v{}", self.version);
        std::fs::create_dir(self.root.join(&dir)).unwrap();
        std::fs::write(self.root.join(&dir).join("models.json"), body).unwrap();
        let tmp = self.root.join("..data_tmp");
        std::os::unix::fs::symlink(&dir, &tmp).unwrap();
        std::fs::rename(&tmp, self.root.join("..data")).unwrap();
        if self.version == 1 {
            std::os::unix::fs::symlink("..data/models.json", self.root.join("models.json"))
                .unwrap();
        }
    }
}

#[test]
fn watch_config_reloads_a_configmap_and_keeps_a_bad_version_out() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let cm_dir = dir.path().join("config");
    std::fs::create_dir(&cm_dir).unwrap();
    let mut cm = ConfigMap {
        root: &cm_dir,
        version: 0,
    };
    cm.publish(&models(&["first"]));
    let log = dir.path().join("server.log");
    let cfg = cm_dir.join("models.json");
    let mut s = Server::start(
        &data,
        &["--model-config", cfg.to_str().unwrap()],
        &log,
        &[("SPARKLES_WATCH_CONFIG", "1")],
    );
    assert_eq!(s.providers(), ["first"]);

    // a new version of the volume
    cm.publish(&models(&["first", "second"]));
    eventually("the new configuration", || {
        s.providers().contains(&"second".to_string())
    });

    // a version that does not parse is logged, and the configuration stays
    cm.publish("{ not json");
    let text = || std::fs::read_to_string(&log).unwrap();
    eventually("the reload error", || {
        text().contains("model configuration not reloaded")
    });
    assert!(s.running());
    assert_eq!(s.providers(), ["first", "second"]);

    // a fixed version loads again
    cm.publish(&models(&["third"]));
    eventually("the fixed configuration", || s.providers() == ["third"]);
    let text = text();
    assert!(text.contains("watching"), "{text}");
    assert!(
        text.contains("configuration changed") && text.contains("models.json"),
        "{text}"
    );
}

#[test]
fn without_watch_config_a_change_is_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let cfg = dir.path().join("models.json");
    std::fs::write(&cfg, models(&["first"])).unwrap();
    let log = dir.path().join("server.log");
    let s = Server::start(
        &data,
        &["--model-config", cfg.to_str().unwrap()],
        &log,
        &[("SPARKLES_WATCH_CONFIG", "0")],
    );
    std::fs::write(&cfg, models(&["second"])).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(s.providers(), ["first"]);
}

/// `--watch-config=false` overrides `SPARKLES_WATCH_CONFIG` whatever it says, and the
/// removed `--no-watch-config` alias is rejected.
#[test]
fn watch_config_false_takes_the_environment_as_a_fallback() {
    for value in ["0", "1"] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let cfg = dir.path().join("models.json");
        std::fs::write(&cfg, models(&["first"])).unwrap();
        let log = dir.path().join("server.log");
        let s = Server::start(
            &data,
            &[
                "--model-config",
                cfg.to_str().unwrap(),
                "--watch-config=false",
            ],
            &log,
            &[("SPARKLES_WATCH_CONFIG", value)],
        );
        std::fs::write(&cfg, models(&["second"])).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(s.providers(), ["first"], "SPARKLES_WATCH_CONFIG={value}");
    }
    let dir = tempfile::tempdir().unwrap();
    let out = common::serve()
        .arg("--data-dir")
        .arg(dir.path().join("data"))
        .args(["--no-watch-config"])
        .env_remove("SPARKLES_WATCH_CONFIG")
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn published_instances_follow_the_last_valid_configmap() {
    let dir = tempfile::tempdir().unwrap();
    let mut cm = ConfigMap {
        root: dir.path(),
        version: 0,
    };
    let config = |publish: &[&str]| {
        json!({
        "version":1,
        "instances": {
            "qa":{"kind":"remote","environment":"staging","url":"https://QA.test:8443/graphs/","dataset":"private"},
            "second":{"kind":"remote","environment":"prod","url":"https://qa.test/second"},
            "hidden":{"kind":"remote","environment":"prod","url":"https://hidden.test"},
            "desk":{"kind":"embedded","environment":"local","dataDir":"SECRET-DIR"}
        },
        "web":{"name":"east","environment":"prod","publish":publish}
    }).to_string()
    };
    cm.publish(&config(&["qa"]));
    let log = dir.path().join("watch.log");
    let cfg = dir.path().join("models.json");
    let server = Server::start(
        &dir.path().join("data"),
        &[
            "--config",
            cfg.to_str().unwrap(),
            "--public-host",
            "qa.test",
            "--watch-config",
        ],
        &log,
        &[],
    );
    let path = "/api/v1/server/instances";
    let expected = json!({"current":{"id":"self","name":"east","environment":"prod","uiBase":"./"},
        "peers":[{"id":"qa","name":"qa","environment":"staging","uiBase":"https://qa.test:8443/graphs/ui/"}]});
    assert_eq!(server.get(path), (200, expected.clone()));
    for host in ["QA.test:8443", "qa.test:443"] {
        let (status, response) = server.get_host(path, host);
        assert_eq!(status, 200, "{response}");
        assert_eq!(response["peers"], json!([]));
    }
    cm.publish(&config(&["qa", "second"]));
    eventually("rejected duplicate hostname", || {
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("invalid root configuration")
    });
    assert_eq!(server.get(path).1, expected);
    cm.publish(&config(&["second"]));
    eventually("replacement peers", || {
        server.get(path).1["peers"][0]["id"] == "second"
    });
    cm.publish(r#"{"version":1}"#);
    eventually("publication removed", || {
        server.get(path).1["peers"] == json!([])
    });
}

#[cfg(feature = "auth")]
#[test]
fn anonymous_instance_discovery_never_serializes_server_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let auth = dir.path().join("private-policy.toml");
    let config = dir.path().join("web.json");
    std::fs::write(
        &auth,
        format!(
            r#"version = 1
[server]
public_url = "https://east.test"
[[tokens]]
name = "private-token"
hash = "sha256:{}"
server = ["server-admin"]
"#,
            "ab".repeat(32)
        ),
    )
    .unwrap();
    std::fs::write(
        &config,
        json!({
            "version": 1, "auth": auth,
            "instances": {"qa":{"kind":"remote","environment":"staging","url":"https://qa.test"}},
            "web":{"name":"east","environment":"prod","publish":["qa"]}
        })
        .to_string(),
    )
    .unwrap();
    let server = Server::start(
        &dir.path().join("data"),
        &["--config", config.to_str().unwrap()],
        &dir.path().join("server.log"),
        &[],
    );
    assert_eq!(server.get("/api/v1/server").0, 200);
    assert_eq!(
        server.get("/api/v1/server/instances"),
        (
            200,
            json!({
                "current":{"id":"self","name":"east","environment":"prod","uiBase":"./"},
                "peers":[{"id":"qa","name":"qa","environment":"staging","uiBase":"https://qa.test/ui/"}]
            })
        )
    );
}
