use super::*;

#[test]
fn return_to_and_ports() {
    assert_eq!(safe_return_to(Some("/ui/datasets")), "/ui/datasets");
    assert_eq!(safe_return_to(Some("https://evil.example")), "/ui/");
    assert_eq!(safe_return_to(Some("//evil.example/ui/")), "/ui/");
    assert_eq!(safe_return_to(Some("/ui/../$/x")), "/ui/");
    assert_eq!(safe_return_to(Some("/ui/%2e%2E/%2e./outside")), "/ui/");
    assert_eq!(safe_return_to(Some("/ui/%2e%2e/%2e%2e/ui/")), "/ui/");
    assert_eq!(safe_return_to(None), "/ui/");
    assert_eq!(
        loopback_port("http://127.0.0.1:50123/callback"),
        Some(50123)
    );
    assert_eq!(loopback_port("http://localhost:50123/callback"), None);
    assert_eq!(loopback_port("http://127.0.0.1:50123/other"), None);
}
