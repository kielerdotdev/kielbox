//! The real HTTP client must forward the active trace, not just generate IDs locally.
mod common;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};

#[test]
fn api_request_continues_the_submitting_trace() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let api = runtime.block_on(MockServer::start());
    runtime.block_on(async {
        Mock::given(method("GET")).and(path("/api/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "identity":"service","kind":"service",
                "limits":{"max_upload_bytes":100,"multipart_threshold":64,"part_size":32}
            }))).expect(1).mount(&api).await;
        Mock::given(method("POST")).and(path("/v1/traces"))
            .respond_with(ResponseTemplate::new(200)).mount(&api).await;
    });
    let guard = telemetry::init(&api.uri()).unwrap();
    let span = tracing::info_span!("test.cloud.action");
    let parent = span.in_scope(|| {
        let parent = telemetry::traceparent().unwrap();
        runtime.block_on(common::client(&api).me()).unwrap();
        parent
    });
    drop(span);
    drop(guard);
    let requests = runtime.block_on(api.received_requests()).unwrap();
    let request = requests.iter().find(|r| r.url.path() == "/api/me").unwrap();
    let header = request.headers.get("traceparent").unwrap().to_str().unwrap();
    assert_eq!(&header[..36], &parent[..36], "The client must retain the root trace ID");
    assert_ne!(header, parent, "The outgoing request has its own child span");
    assert!(requests.iter().any(|r| r.url.path() == "/v1/traces"));
}
