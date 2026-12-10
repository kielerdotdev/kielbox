//! A manual proxy really carries the requests, with its credentials; `None` bypasses it.

use upload::{InMemorySecretStore, ProxyConfig, ProxyMode, SecretStore, build_http_client_with};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn manual_proxy_receives_the_request_with_basic_auth() {
    // wiremock answers absolute-form requests (`GET http://host/path`), which is what an
    // HTTP proxy sees.
    let proxy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/through-proxy"))
        // base64("me:s3cret")
        .and(header("proxy-authorization", "Basic bWU6czNjcmV0"))
        .respond_with(ResponseTemplate::new(200).set_body_string("via proxy"))
        .expect(1)
        .mount(&proxy)
        .await;
    let store = InMemorySecretStore::default();
    store.set("corp-proxy", "s3cret").unwrap();
    let config = ProxyConfig {
        mode: ProxyMode::Manual,
        url: proxy.uri(),
        username: "me".into(),
        password: "keyring:corp-proxy".into(),
        ..ProxyConfig::default()
    };
    let client = build_http_client_with(&config.resolve(Some(&store)).unwrap()).unwrap();
    // The target does not exist; only the proxy can answer.
    let body = client
        .get("http://upload-target.invalid/through-proxy")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "via proxy");
}

#[tokio::test]
async fn bypassed_hosts_and_direct_mode_skip_the_proxy() {
    let proxy = MockServer::start().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(500)).expect(0).mount(&proxy).await;
    let target = MockServer::start().await;
    Mock::given(path("/direct")).respond_with(ResponseTemplate::new(204)).mount(&target).await;

    let bypassing = ProxyConfig {
        mode: ProxyMode::Manual,
        url: proxy.uri(),
        bypass: "127.0.0.1,localhost".into(),
        ..ProxyConfig::default()
    };
    let direct = ProxyConfig { mode: ProxyMode::None, ..ProxyConfig::default() };
    for config in [bypassing, direct] {
        let client = build_http_client_with(&config.resolve(None).unwrap()).unwrap();
        let status = client.get(format!("{}/direct", target.uri())).send().await.unwrap().status();
        assert_eq!(status, 204, "{config:?}");
    }
}
