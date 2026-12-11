//! The Immich uploader against a mock server: share-link parsing, the upload request, error
//! mapping, `check()`, retries and cancellation. The secret never appears in a URL, a
//! message or a result field other than the deep link.

mod common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::{ctx, header, multipart_of};
use upload::immich::{
    Credential, ImmichConfig, ImmichUploader, ShareLink, TOO_LARGE, accepts_extension,
};
use upload::{
    InMemorySecretStore, Jitter, RetryPolicy, RetryingUploader, SecretStore as _, UploadContext,
    UploadError, UploadKind, UploadRequest, Uploader,
};
use wiremock::matchers::{header as header_is, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const KEY: &str = "Xq3secretKEY_abc-123";

fn secret_ctx(name: &str, value: &str) -> UploadContext {
    let store = InMemorySecretStore::new();
    store.set(name, value).expect("set");
    ctx().with_secrets(Arc::new(store))
}

fn key_uploader(server: &MockServer) -> ImmichUploader {
    ImmichUploader::new(ImmichConfig::share_key(server.uri(), "immich-key")).expect("uploader")
}

fn key_ctx() -> UploadContext {
    secret_ctx("immich-key", KEY)
}

fn png() -> UploadRequest {
    UploadRequest::from_bytes(vec![0x89, b'P', b'N', b'G', 1, 2, 3], "shot.png", UploadKind::Image)
}

fn assert_no_secret_in_urls(reqs: &[Request]) {
    for r in reqs {
        let u = r.url.as_str();
        assert!(!u.contains(KEY) && !u.contains("Xq3secret"), "secret in URL {u}");
        assert!(!u.contains("family"), "slug in URL {u}");
    }
}

fn assert_no_secret(e: &UploadError) {
    let text = format!("{e} {e:?}");
    assert!(!text.contains(KEY), "secret leaked into error: {text}");
}

/// What `GET /api/shared-links/me` answers for a link that allows uploads.
const LINK_OK: &str = r#"{"id":"l1","type":"ALBUM","allowUpload":true,"expiresAt":null}"#;

/// The link read before the first upload, for any credential.
async fn mount_link(server: &MockServer, status: u16, body: &str) {
    Mock::given(method("GET"))
        .and(path("/api/shared-links/me"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(server)
        .await;
}

/// The upload requests the server received (the link read before them is left out).
async fn posts(server: &MockServer) -> Vec<Request> {
    let all = server.received_requests().await.unwrap();
    assert_no_secret_in_urls(&all);
    all.into_iter().filter(|r| r.method.as_str() == "POST").collect()
}

async fn only_post(server: &MockServer) -> Request {
    let mut reqs = posts(server).await;
    assert_eq!(reqs.len(), 1, "exactly one upload request");
    reqs.remove(0)
}

async fn mount_created(server: &MockServer) {
    mount_link(server, 200, LINK_OK).await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .respond_with(
            ResponseTemplate::new(201).set_body_string(r#"{"id":"asset-1","status":"created"}"#),
        )
        .mount(server)
        .await;
}

// ---- share link parsing ----

#[test]
fn share_links_parse_into_origin_and_credential() {
    let l = ShareLink::parse(&format!("  https://photos.example.com/share/{KEY}  ")).unwrap();
    assert_eq!(l.origin(), "https://photos.example.com");
    assert_eq!(l.credential(), &Credential::Key(KEY.into()));
    assert_eq!(l.credential().header_name(), "x-immich-share-key");
    assert_eq!(l.credential().config_key(), "share_key");
    assert_eq!(l.asset_url("a-1"), format!("https://photos.example.com/share/{KEY}/photos/a-1"));

    let l = ShareLink::parse("http://10.0.0.5:2283/s/family%20trip").unwrap();
    assert_eq!(l.origin(), "http://10.0.0.5:2283");
    assert_eq!(l.credential(), &Credential::Slug("family trip".into()));
    assert_eq!(l.credential().header_name(), "x-immich-share-slug");
    assert_eq!(l.asset_url("a"), "http://10.0.0.5:2283/s/family%20trip/photos/a");
    assert_eq!(l.link(), "http://10.0.0.5:2283/s/family%20trip");

    // Trailing path (a deep link), query and fragment are ignored.
    let l = ShareLink::parse(&format!("https://h:8443/share/{KEY}/photos/abc?x=1#y")).unwrap();
    assert_eq!(l.origin(), "https://h:8443");
    assert_eq!(l.credential().secret(), KEY);
    let l = ShareLink::parse("https://h/s/%20slug%20/").unwrap();
    assert_eq!(l.credential(), &Credential::Slug("slug".into()), "decoded and trimmed");
    let l = ShareLink::parse("HTTPS://H.EXAMPLE.COM:443/share/k").unwrap();
    assert_eq!(l.origin(), "https://h.example.com");
}

#[test]
fn bad_share_links_name_the_expected_forms_and_never_echo_the_input() {
    for bad in [
        "",
        "   ",
        "not a url",
        "ftp://h/share/k",
        "https://h/",
        "https://h/albums/k",
        "https://h/share/",
        "https://h/share/%20",
        "https://h/s",
        "https://h/immich/share/secretvalue",
        "https://u:pw@h/share/secretvalue",
        "https://h/share/%FF",
        "photos.example.com/share/secretvalue",
    ] {
        let e = ShareLink::parse(bad).expect_err(bad);
        let msg = e.to_string();
        assert!(matches!(e, UploadError::Config { .. }), "{bad}: {e:?}");
        assert!(msg.contains("/share/<key>") && msg.contains("/s/<slug>"), "{bad}: {msg}");
        assert!(!msg.contains("secretvalue"), "{bad}: {msg}");
    }
    let e = ShareLink::parse("https://h/immich/share/k").unwrap_err().to_string();
    assert!(e.contains("sub-path"), "{e}");
}

#[test]
fn formats_and_config_validation() {
    assert!(accepts_extension("webm") && accepts_extension(".HEIF"));
    assert!(!accepts_extension("ssxe"));
    for bad in ["", "https://h/immich", "photos.example.com", "https://h/share/abc"] {
        assert!(ImmichUploader::new(ImmichConfig::share_key(bad, "k")).is_err(), "{bad}");
    }
    assert!(ImmichUploader::new(ImmichConfig::share_key("https://h", " ")).is_err());
    let up = ImmichUploader::new(ImmichConfig::share_slug("https://h/", "s")).unwrap();
    assert_eq!(up.origin(), "https://h");
    assert!(up.supports(UploadKind::Image) && up.supports(UploadKind::Video));
    assert!(!up.supports(UploadKind::Text) && !up.supports(UploadKind::Url));
}

// ---- upload request ----

#[tokio::test]
async fn upload_sends_the_documented_multipart_with_the_file_last() {
    let server = MockServer::start().await;
    mount_created(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("clip.mp4");
    std::fs::write(&file, vec![7u8; 100_000]).unwrap();
    let mtime = SystemTime::UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(mtime).unwrap();

    let r = key_uploader(&server)
        .upload(&UploadRequest::from_path(&file, UploadKind::Video), &key_ctx())
        .await
        .unwrap();
    assert_eq!(r.url, format!("{}/share/{KEY}/photos/asset-1", server.uri()));
    assert_eq!(r.extra.get("asset_id").map(String::as_str), Some("asset-1"));
    assert_eq!(r.extra.get("status").map(String::as_str), Some("created"));
    assert_eq!(r.deletion_url, None);
    assert_eq!(r.delivery, upload::Delivery::Remote);
    assert_eq!(r.uploader_name, "Immich");

    let req = only_post(&server).await;
    assert_eq!(req.url.path(), "/api/assets");
    assert_eq!(req.url.query(), None);
    assert_eq!(header(&req, "x-immich-share-key").as_deref(), Some(KEY));
    assert_eq!(header(&req, "x-immich-checksum"), None, "no checksum with share links");
    assert_eq!(header(&req, "transfer-encoding"), None);
    let len: usize = header(&req, "content-length").unwrap().parse().unwrap();
    assert_eq!(len, req.body.len(), "Content-Length is exact");

    let parts = multipart_of(&req);
    let names: Vec<&str> = parts.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["deviceAssetId", "deviceId", "fileCreatedAt", "fileModifiedAt", "filename", "assetData"]
    );
    let get = |n: &str| parts.iter().find(|p| p.name == n).unwrap();
    assert_eq!(get("deviceAssetId").text(), "kielbox-clip.mp4-100000-1765000000123");
    assert_eq!(get("deviceId").text(), "kielbox");
    assert_eq!(get("fileCreatedAt").text(), "2025-12-06T05:46:40.123Z");
    assert_eq!(get("fileModifiedAt").text(), "2025-12-06T05:46:40.123Z");
    assert_eq!(get("filename").text(), "clip.mp4");
    let data = get("assetData");
    assert_eq!(data.filename.as_deref(), Some("clip.mp4"));
    assert_eq!(data.content_type.as_deref(), Some("video/mp4"));
    assert_eq!(data.data.len(), 100_000);
    assert!(parts.iter().all(|p| p.name != "duration"));
}

#[tokio::test]
async fn slug_links_use_the_slug_header() {
    let server = MockServer::start().await;
    mount_created(&server).await;
    let up = ImmichUploader::new(ImmichConfig::share_slug(server.uri(), "immich-slug")).unwrap();
    let r = up.upload(&png(), &secret_ctx("immich-slug", "trip-2026")).await.unwrap();
    assert_eq!(r.url, format!("{}/s/trip-2026/photos/asset-1", server.uri()));
    let req = only_post(&server).await;
    assert_eq!(header(&req, "x-immich-share-slug").as_deref(), Some("trip-2026"));
    assert_eq!(header(&req, "x-immich-share-key"), None);
    assert!(!req.url.as_str().contains("trip-2026"));
    // A slug that cannot be a header value is refused locally.
    let e = up.upload(&png(), &secret_ctx("immich-slug", "réunion")).await.unwrap_err();
    assert!(matches!(e, UploadError::Config { .. }), "{e:?}");
}

#[tokio::test]
async fn duplicates_are_a_success() {
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"{"id":"old","status":"duplicate"}"#),
        )
        .mount(&server)
        .await;
    let r = key_uploader(&server).upload(&png(), &key_ctx()).await.unwrap();
    assert_eq!(r.extra.get("status").map(String::as_str), Some("duplicate"));
    assert!(r.url.ends_with("/photos/old"));
}

#[tokio::test]
async fn unsupported_formats_and_kinds_are_refused_before_sending() {
    let server = MockServer::start().await;
    mount_created(&server).await;
    let up = key_uploader(&server);
    let e = up
        .upload(&UploadRequest::from_bytes(vec![1u8], "project.ssxe", UploadKind::File), &key_ctx())
        .await
        .unwrap_err();
    assert!(
        matches!(e, UploadError::UnsupportedFormat { ref extension, .. } if extension == "ssxe"),
        "{e:?}"
    );
    assert!(e.to_string().contains(".ssxe") && e.to_string().contains("mp4"), "{e}");
    assert!(!e.is_retryable());
    let e = up.upload(&UploadRequest::text("hi"), &key_ctx()).await.unwrap_err();
    assert!(matches!(e, UploadError::Unsupported { kind: UploadKind::Text, .. }), "{e:?}");
    let e = up
        .upload(&UploadRequest::from_bytes(vec![1u8], "noext", UploadKind::Image), &key_ctx())
        .await
        .unwrap_err();
    assert!(matches!(e, UploadError::UnsupportedFormat { .. }), "{e:?}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_missing_secret_is_an_auth_error_without_a_request() {
    let server = MockServer::start().await;
    let e = key_uploader(&server).upload(&png(), &ctx()).await.unwrap_err();
    assert!(matches!(e, UploadError::Auth { .. }), "{e:?}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

// ---- error mapping ----

async fn upload_error(status: u16, body: &str) -> UploadError {
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(&server)
        .await;
    let e = key_uploader(&server).upload(&png(), &key_ctx()).await.unwrap_err();
    assert_no_secret_in_urls(&server.received_requests().await.unwrap());
    assert_no_secret(&e);
    e
}

fn auth_message(e: &UploadError) -> &str {
    match e {
        UploadError::Auth { message } => message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn upload_errors_map_to_the_documented_messages() {
    let e = upload_error(401, r#"{"message":"Invalid share key","statusCode":401}"#).await;
    assert_eq!(auth_message(&e), "the share link is invalid, expired or was deleted");
    let e = upload_error(401, r#"{"message":"Unauthorized","statusCode":401}"#).await;
    assert_eq!(auth_message(&e), "this share link does not allow uploads");
    let e = upload_error(401, r#"{"message":"Password required"}"#).await;
    assert_eq!(auth_message(&e), "password-protected share links are not supported yet");

    let e = upload_error(400, r#"{"message":"Unsupported file type .xyz","statusCode":400}"#).await;
    match &e {
        UploadError::Http { status: 400, message: Some(m), .. } => {
            assert_eq!(m, "Unsupported file type .xyz");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(e.to_string(), "HTTP 400: Unsupported file type .xyz");
    assert!(!e.is_retryable());
    let e = upload_error(400, r#"{"message":["quota exceeded","file is empty"]}"#).await;
    assert!(e.to_string().contains("quota exceeded; file is empty"), "{e}");
    // A server echoing the key has it redacted.
    let e = upload_error(400, &format!(r#"{{"message":"bad key {KEY}"}}"#)).await;
    assert!(e.to_string().contains("<redacted>"), "{e}");

    let e = upload_error(413, "<html>413 Request Entity Too Large</html>").await;
    match &e {
        UploadError::Http { status: 413, message: Some(m), .. } => assert_eq!(m, TOO_LARGE),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        TOO_LARGE,
        "the server or a proxy in front of it rejected the file as too large (HTTP 413). \
         Cloudflare Tunnel limits uploads to about 100 MB; raise the proxy limit or use a direct \
         address."
    );
    assert!(!e.is_retryable());

    let e = upload_error(429, "").await;
    assert!(matches!(e, UploadError::RateLimited { .. }), "{e:?}");
    let e = upload_error(503, &format!("down {KEY}")).await;
    assert!(matches!(e, UploadError::Http { status: 503, .. }) && e.is_retryable(), "{e:?}");
    let e = upload_error(201, "not json").await;
    assert!(matches!(e, UploadError::InvalidResponse { .. }), "{e:?}");
    let e = upload_error(201, r#"{"status":"created"}"#).await;
    assert!(matches!(e, UploadError::InvalidResponse { .. }), "{e:?}");
}

#[tokio::test]
async fn short_slugs_do_not_break_the_error_messages() {
    // Redacting the slug "a" from "Invalid share slug" gives "Inv<redacted>lid sh<redacted>re
    // slug"; the message is classified on the server's own text.
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(401).set_body_string(r#"{"message":"Invalid share slug"}"#),
        )
        .mount(&server)
        .await;
    let up = ImmichUploader::new(ImmichConfig::share_slug(server.uri(), "s")).unwrap();
    let e = up.upload(&png(), &secret_ctx("s", "a")).await.unwrap_err();
    assert_eq!(auth_message(&e), "the share link is invalid, expired or was deleted");
}

// ---- the link is read before the first upload ----

async fn refused_before_upload(status: u16, body: &str) -> UploadError {
    let server = MockServer::start().await;
    mount_created(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/shared-links/me"))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .with_priority(1)
        .mount(&server)
        .await;
    let e = key_uploader(&server).upload(&png(), &key_ctx()).await.unwrap_err();
    assert!(posts(&server).await.is_empty(), "nothing is uploaded: {e:?}");
    assert_no_secret(&e);
    e
}

#[tokio::test]
async fn uploads_refuse_password_protected_and_upload_disabled_links() {
    // Immich v3.4.2 would accept the upload without the password; it is not relied on.
    let e = refused_before_upload(401, r#"{"message":"Invalid password"}"#).await;
    assert_eq!(auth_message(&e), "password-protected share links are not supported yet");
    let e = refused_before_upload(
        200,
        &format!(r#"{{"key":"{KEY}","allowUpload":true,"password":"pw"}}"#),
    )
    .await;
    assert_eq!(auth_message(&e), "password-protected share links are not supported yet");
    let e = refused_before_upload(200, r#"{"allowUpload":false}"#).await;
    assert!(auth_message(&e).starts_with("this share link does not allow uploads"), "{e:?}");
    let e =
        refused_before_upload(200, r#"{"allowUpload":true,"expiresAt":"2020-01-01T00:00:00Z"}"#)
            .await;
    assert!(auth_message(&e).contains("expired"), "{e:?}");
    let e = refused_before_upload(401, r#"{"message":"Invalid share key"}"#).await;
    assert_eq!(auth_message(&e), "the share link is invalid, expired or was deleted");
}

#[tokio::test]
async fn the_link_is_read_once_per_credential_and_again_after_a_401() {
    let server = MockServer::start().await;
    mount_created(&server).await;
    let up = key_uploader(&server);
    let links =
        |reqs: &[Request]| reqs.iter().filter(|r| r.url.path() == "/api/shared-links/me").count();
    up.upload(&png(), &key_ctx()).await.unwrap();
    up.upload(&png(), &key_ctx()).await.unwrap();
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(links(&reqs), 1);
    let me = reqs.iter().find(|r| r.url.path() == "/api/shared-links/me").unwrap();
    assert_eq!(header(me, "x-immich-share-key").as_deref(), Some(KEY));

    // Another key in the store is read again.
    up.upload(&png(), &secret_ctx("immich-key", "other-key")).await.unwrap();
    assert_eq!(links(&server.received_requests().await.unwrap()), 2);

    // A 401 on upload forgets the link.
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(401)).mount(&server).await;
    let up = key_uploader(&server);
    assert!(up.upload(&png(), &key_ctx()).await.is_err());
    assert!(up.upload(&png(), &key_ctx()).await.is_err());
    assert_eq!(links(&server.received_requests().await.unwrap()), 2);
}

// ---- retries and cancellation ----

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(5),
        jitter: Jitter::None,
        ..RetryPolicy::default()
    }
}

#[tokio::test]
async fn a_5xx_after_the_body_is_replayed_when_idempotent() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_created(&server).await;
    let up = RetryingUploader::new(Arc::new(key_uploader(&server)), fast_retry())
        .with_idempotent_requests();
    let r = up.upload(&png(), &key_ctx()).await.unwrap();
    assert_eq!(r.extra.get("asset_id").map(String::as_str), Some("asset-1"));
    let reqs = posts(&server).await;
    assert_eq!(reqs.len(), 2, "the link is read once, the upload is sent twice");
    let file_of = |r: &Request| {
        multipart_of(r).into_iter().find(|p| p.name == "assetData").expect("file part").data
    };
    assert_eq!(file_of(&reqs[0]), file_of(&reqs[1]), "the replay sends the same file");
    assert_no_secret_in_urls(&reqs);

    // Without the idempotency opt-in the ambiguous failure is final.
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(502)).mount(&server).await;
    let up = RetryingUploader::new(Arc::new(key_uploader(&server)), fast_retry());
    assert!(up.upload(&png(), &key_ctx()).await.is_err());
    assert_eq!(posts(&server).await.len(), 1);
}

#[tokio::test]
async fn permanent_errors_are_not_retried() {
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(413)).mount(&server).await;
    let up = RetryingUploader::new(Arc::new(key_uploader(&server)), fast_retry())
        .with_idempotent_requests();
    assert!(up.upload(&png(), &key_ctx()).await.is_err());
    assert_eq!(posts(&server).await.len(), 1);
}

#[tokio::test]
async fn cancelling_a_slow_upload_returns_promptly() {
    let server = MockServer::start().await;
    mount_link(&server, 200, LINK_OK).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_delay(Duration::from_secs(30)))
        .mount(&server)
        .await;
    let c = key_ctx();
    let token = c.cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        token.cancel();
    });
    let start = std::time::Instant::now();
    let up = RetryingUploader::new(Arc::new(key_uploader(&server)), fast_retry())
        .with_idempotent_requests();
    let e = up.upload(&png(), &c).await.unwrap_err();
    assert!(e.is_cancelled(), "{e:?}");
    assert!(start.elapsed() < Duration::from_secs(5));
}

// ---- check ----

async fn mount_version(server: &MockServer, major: u64, minor: u64) {
    Mock::given(method("GET"))
        .and(path("/api/server/version"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!(r#"{{"major":{major},"minor":{minor},"patch":3}}"#)),
        )
        .mount(server)
        .await;
}

async fn mount_me(server: &MockServer, status: u16, body: &str) {
    Mock::given(method("GET"))
        .and(path("/api/shared-links/me"))
        .and(header_is("x-immich-share-key", KEY))
        .respond_with(ResponseTemplate::new(status).set_body_string(body))
        .mount(server)
        .await;
}

fn me(allow_upload: bool, expires: &str, extra: &str) -> String {
    format!(
        r#"{{"id":"l1","key":"{KEY}","type":"ALBUM","allowUpload":{allow_upload},
            "expiresAt":{expires},"album":{{"id":"al1","albumName":"Trip"}}{extra}}}"#
    )
}

async fn check_with(
    version: (u64, u64),
    status: u16,
    body: &str,
) -> Result<upload::CheckReport, UploadError> {
    let server = MockServer::start().await;
    mount_version(&server, version.0, version.1).await;
    mount_me(&server, status, body).await;
    let r = key_uploader(&server).check(&key_ctx()).await;
    let reqs = server.received_requests().await.unwrap();
    assert_no_secret_in_urls(&reqs);
    assert!(reqs.iter().all(|r| r.method.as_str() == "GET"), "check uploads nothing");
    if let Some(v) = reqs.iter().find(|r| r.url.path() == "/api/server/version") {
        assert_eq!(header(v, "x-immich-share-key"), None, "the version call is public");
    }
    if let Err(e) = &r {
        assert_no_secret(e);
    }
    r.map(|o| o.expect("immich supports check"))
}

#[tokio::test]
async fn check_reports_album_type_and_expiry() {
    let r = check_with((1, 132), 200, &me(true, "\"2999-01-01T00:00:00.000Z\"", "")).await.unwrap();
    assert_eq!(r.album_name.as_deref(), Some("Trip"));
    assert_eq!(r.album_id.as_deref(), Some("al1"));
    assert_eq!(r.link_type.as_deref(), Some("ALBUM"));
    assert_eq!(r.expires_at.as_deref(), Some("2999-01-01T00:00:00.000Z"));
    assert_eq!(r.server_version.as_deref(), Some("v1.132.3"));
    assert!(r.summary.contains("album \"Trip\"") && r.summary.contains("2999"), "{}", r.summary);
    assert!(!format!("{r:?}").contains(KEY));

    let r = check_with(
        (2, 0),
        200,
        &format!(r#"{{"key":"{KEY}","type":"INDIVIDUAL","allowUpload":true,"expiresAt":null}}"#),
    )
    .await
    .unwrap();
    assert!(
        r.summary.contains("individual") && r.summary.contains("never expires"),
        "{}",
        r.summary
    );
    assert_eq!(r.album_name, None);
}

#[tokio::test]
async fn check_failures_explain_themselves() {
    let msg = |r: Result<upload::CheckReport, UploadError>| r.unwrap_err().to_string();
    let e = msg(check_with((1, 132), 200, &me(false, "null", "")).await);
    assert!(e.contains("does not allow uploads"), "{e}");
    let e = msg(check_with((1, 132), 200, &me(true, "\"2020-01-01T00:00:00.000Z\"", "")).await);
    assert!(e.contains("expired"), "{e}");
    let e = msg(check_with((1, 132), 401, r#"{"message":"Invalid share key"}"#).await);
    assert!(e.contains("invalid, expired or was deleted"), "{e}");
    let e = msg(check_with((1, 132), 401, r#"{"message":"Password required"}"#).await);
    assert!(e.contains("password-protected share links are not supported yet"), "{e}");
    let e = msg(check_with((1, 132), 200, &me(true, "null", r#","password":"pw""#)).await);
    assert!(e.contains("password-protected"), "{e}");
    // Other failures of the link call are not upload errors: no "rejected the upload", no
    // file-size advice.
    let e = msg(check_with((1, 132), 400, r#"{"message":"Bad Request"}"#).await);
    assert!(e.contains("HTTP 400") && !e.contains("rejected the upload"), "{e}");
    let e = msg(check_with((1, 132), 413, "too large").await);
    assert!(e.contains("HTTP 413") && !e.contains("Cloudflare"), "{e}");
    let e = msg(check_with((1, 105), 200, &me(true, "null", "")).await);
    assert!(e.contains("v1.105.3 is too old") && e.contains("v1.106.0"), "{e}");
}

#[tokio::test]
async fn check_recognises_servers_that_are_not_immich_or_too_old() {
    // Nothing at all: not Immich.
    let server = MockServer::start().await;
    let e = key_uploader(&server).check(&key_ctx()).await.unwrap_err();
    assert!(e.to_string().contains("does not look like an Immich server"), "{e}");

    // HTML instead of JSON.
    let server = MockServer::start().await;
    Mock::given(path("/api/server/version"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>login</html>"))
        .mount(&server)
        .await;
    let e = key_uploader(&server).check(&key_ctx()).await.unwrap_err();
    assert!(e.to_string().contains("does not look like an Immich server"), "{e}");

    // Pre-rename server: only `/server-info/version`.
    let server = MockServer::start().await;
    Mock::given(path("/api/server-info/version"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"{"major":1,"minor":94,"patch":1}"#),
        )
        .mount(&server)
        .await;
    let e = key_uploader(&server).check(&key_ctx()).await.unwrap_err();
    assert!(e.to_string().contains("v1.94.1 is too old"), "{e}");
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url.path() != "/api/shared-links/me")
    );
}

#[tokio::test]
async fn wrappers_forward_check() {
    let server = MockServer::start().await;
    mount_version(&server, 1, 140).await;
    mount_me(&server, 200, &me(true, "null", "")).await;
    let inner: Arc<dyn Uploader> = Arc::new(key_uploader(&server));
    let retrying = RetryingUploader::new(inner.clone(), fast_retry()).with_idempotent_requests();
    assert!(retrying.check(&key_ctx()).await.unwrap().is_some());
    let shortening = upload::ShorteningUploader::new(
        Arc::new(retrying),
        Arc::new(upload::shorten::HttpShortener::is_gd(Some("http://127.0.0.1:9/"))),
    );
    assert!(shortening.check(&key_ctx()).await.unwrap().is_some());
    assert!(inner.check(&key_ctx()).await.unwrap().is_some(), "Arc forwards");
    // Uploaders without a check report None.
    let local = upload::local::LocalUploader::noop();
    assert!(local.check(&key_ctx()).await.unwrap().is_none());
}

// ---- proxy ----

#[tokio::test]
async fn a_manual_proxy_carries_the_check_and_the_upload() {
    // The mock plays the proxy (it answers absolute-form requests); nothing resolves the
    // server's own name, so only the proxy can answer.
    let proxy = MockServer::start().await;
    mount_version(&proxy, 1, 140).await;
    mount_me(&proxy, 200, &me(true, "null", "")).await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .and(header_is("x-immich-share-key", KEY))
        .respond_with(
            ResponseTemplate::new(201).set_body_string(r#"{"id":"asset-1","status":"created"}"#),
        )
        .expect(1)
        .mount(&proxy)
        .await;
    let config = upload::ProxyConfig {
        mode: upload::ProxyMode::Manual,
        url: proxy.uri(),
        ..upload::ProxyConfig::default()
    };
    let http = upload::http::client_builder_with(&config.resolve(None).unwrap())
        .unwrap()
        .build()
        .unwrap();
    let store = InMemorySecretStore::new();
    store.set("immich-key", KEY).unwrap();
    let ctx = UploadContext::new(http).with_secrets(Arc::new(store));
    let up = ImmichUploader::new(ImmichConfig::share_key("http://immich.invalid:2283", "immich-key"))
        .unwrap();
    let report = up.check(&ctx).await.unwrap().expect("immich supports check");
    assert!(report.summary.contains("album \"Trip\""), "{}", report.summary);
    let result = up.upload(&png(), &ctx).await.unwrap();
    assert!(result.url.starts_with("http://immich.invalid:2283/"), "{}", result.url);
    let reqs = proxy.received_requests().await.unwrap();
    assert_no_secret_in_urls(&reqs);
    assert!(
        reqs.iter().all(|r| header(r, "host").as_deref() == Some("immich.invalid:2283")),
        "every request was meant for the Immich server"
    );
}
