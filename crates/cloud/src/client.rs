//! [`CloudClient`]: the API calls and the upload state machine.

use std::fmt::{self, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use std::time::SystemTime;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::{Bytes, BytesMut};
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
use upload::{ProgressSink, ThrottledProgress};
use url::Url;

use crate::body::{PartSink, ranged_body};
use crate::error::CloudError;
use crate::model::{
    CloudConfig, CompleteRequest, CompletedPart, CreateShareResponse, CreateUploadRequest,
    CreateUploadResponse, Item, ItemEnvelope, ListQuery, Me, NewUpload, Page, PartsRequest,
    PartsResponse, Share, ShareRequest, UploadTarget,
};

/// Part URLs are requested this many at a time.
const PART_URL_BATCH: u32 = 8;
/// Retries per part after the first attempt.
const PART_RETRIES: u32 = 4;
/// Upper bound for the best-effort abort call.
const ABORT_TIMEOUT: Duration = Duration::from_secs(10);
const API_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSFER_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// Largest API response body we buffer.
const MAX_API_BODY: usize = 8 * 1024 * 1024;
/// Progress callbacks are spaced at least this far apart.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(50);
/// S3 allows at most this many parts.
const MAX_PARTS: u32 = 10_000;

/// Client for one Kielbox Cloud deployment. Cheap to clone.
#[derive(Clone)]
pub struct CloudClient {
    /// Talks to the API origin only; redirects are not followed.
    api: reqwest::Client,
    /// Talks to presigned storage URLs; never carries credentials.
    storage: reqwest::Client,
    base: Url,
    client_id: String,
    client_secret: String,
    extra_headers: Vec<(HeaderName, HeaderValue)>,
    backoff: Duration,
}

impl fmt::Debug for CloudClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudClient")
            .field("base", &self.base.as_str())
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn build_clients(
    proxy: &upload::ResolvedProxy,
) -> Result<(reqwest::Client, reqwest::Client), CloudError> {
    let build = |api| {
        let mut b = upload::http::client_builder_with(proxy)
            .map_err(|e| CloudError::config(e.to_string()))?
            .redirect(reqwest::redirect::Policy::none());
        if api {
            b = b.timeout(API_TIMEOUT);
        }
        b.build()
            .map_err(|e| CloudError::config(format!("could not build HTTP client: {e}")))
    };
    Ok((build(true)?, build(false)?))
}

impl ShareRequest {
    /// Create a new share intent with a cryptographically random bearer token.
    pub fn new(expires_in: Option<Duration>) -> Result<Self, CloudError> {
        let mut entropy = [0; 32];
        getrandom::fill(&mut entropy)
            .map_err(|_| CloudError::config("could not generate a secure share token"))?;
        Ok(Self {
            expires_in_seconds: expires_in.map(|duration| duration.as_secs()),
            request_token: URL_SAFE_NO_PAD.encode(entropy),
        })
    }
}

/// Validate the scheme, host, and credentials of a deployment base URL.
pub fn validate_base(url: &Url) -> Result<(), CloudError> {
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => {
            return Err(CloudError::config(
                "the cloud URL must use https (http is only allowed for localhost)",
            ));
        }
        other => {
            return Err(CloudError::config(format!(
                "unsupported URL scheme '{other}'"
            )));
        }
    }
    if url.host_str().is_none() {
        return Err(CloudError::config("the cloud URL has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CloudError::config(
            "the cloud URL must not contain credentials",
        ));
    }
    Ok(())
}

impl CloudClient {
    /// Validate `config` and build the HTTP clients.
    pub fn new(config: CloudConfig) -> Result<Self, CloudError> {
        validate_base(&config.base_url)?;
        let mut base = config.base_url;
        base.set_query(None);
        base.set_fragment(None);
        if !base.path().ends_with('/') {
            let p = format!("{}/", base.path());
            base.set_path(&p);
        }
        let (api, storage) = build_clients(&upload::ResolvedProxy::system())?;
        Ok(Self {
            api,
            storage,
            base,
            client_id: config.client_id,
            client_secret: config.client_secret,
            extra_headers: Vec::new(),
            backoff: Duration::from_millis(500),
        })
    }

    /// `GET /api/me`: who the credentials belong to and the server limits. This is the
    /// "test connection" call.
    #[tracing::instrument(skip_all, name = "cloud.me")]
    pub async fn me(&self) -> Result<Me, CloudError> {
        self.json(Method::GET, "api/me", None::<&()>, None).await
    }

    /// Upload `new` and return the finished item.
    ///
    /// Files at or above the server's multipart threshold go up as sequential presigned
    /// parts, smaller ones as one `PUT`. `progress` receives monotonic `(sent, total)`
    /// counts over the whole file, also across retries. On failure or cancellation a
    /// best-effort `DELETE /api/uploads/:id` (at most 10 s) removes the half-finished item.
    #[tracing::instrument(skip_all, name = "cloud.upload")]
    pub async fn upload(
        &self,
        new: NewUpload,
        progress: Arc<dyn ProgressSink>,
        cancel: CancellationToken,
    ) -> Result<Item, CloudError> {
        self.upload_with_receipt(new, progress, cancel, |_| async { Ok(()) })
            .await
    }

    /// Record the upload ID before sending bytes so a restarted client can reconcile it.
    pub async fn upload_with_receipt<F, Fut>(
        &self,
        new: NewUpload,
        progress: Arc<dyn ProgressSink>,
        cancel: CancellationToken,
        record: F,
    ) -> Result<Item, CloudError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<(), CloudError>>,
    {
        check_cancel(&cancel)?;
        let content_type = content_type_for(&new.path).ok_or_else(|| {
            CloudError::config("this file type cannot be uploaded to Kielbox Cloud")
        })?;
        let source = Source::open(&new.path).await?;
        let size = source.size;
        let filename = new
            .path
            .file_name()
            .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
        let req = CreateUploadRequest {
            filename: &filename,
            size,
            content_type,
            kind: new.kind,
            title: new.title.as_deref(),
            captured_at: new.captured_at_ms,
            width: new.width,
            height: new.height,
            duration_ms: new.duration_ms,
            thumbnail: new.thumbnail_jpeg.is_some(),
        };
        let created: CreateUploadResponse = self
            .json(Method::POST, "api/uploads", Some(&req), Some(&cancel))
            .await?;
        let id = created.item_id.clone();
        if let Err(error) = record(id.clone()).await {
            self.abort(&id).await;
            return Err(error);
        }
        let progress: Arc<dyn ProgressSink> =
            Arc::new(ThrottledProgress::new(progress, PROGRESS_INTERVAL));
        match self
            .run_upload(
                &id,
                &new,
                &source,
                content_type,
                created,
                &progress,
                &cancel,
            )
            .await
        {
            Ok(item) => {
                progress.report(size, Some(size));
                Ok(item)
            }
            Err(e) => {
                // A completion can commit despite a dropped response or a local cancel.
                if let Ok(Ok(item)) =
                    tokio::time::timeout(Duration::from_secs(2), self.get_item(&id)).await
                {
                    progress.report(size, Some(size));
                    return Ok(item);
                }
                self.abort(&id).await;
                Err(e)
            }
        }
    }

    /// `GET /api/items`: one page of items, newest first.
    #[tracing::instrument(skip_all, name = "cloud.list")]
    pub async fn list(&self, query: &ListQuery) -> Result<Page, CloudError> {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if let Some(l) = query.limit {
            pairs.push(("limit", l.to_string()));
        }
        if let Some(c) = &query.cursor {
            pairs.push(("cursor", c.clone()));
        }
        if let Some(q) = &query.q {
            pairs.push(("q", q.clone()));
        }
        if let Some(k) = query.kind {
            pairs.push(("kind", k.as_str().to_owned()));
        }
        if query.favorite {
            pairs.push(("favorite", "1".to_owned()));
        }
        let mut url = self.endpoint("api/items")?;
        if !pairs.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(pairs.iter().map(|(k, v)| (*k, v.as_str())));
        }
        let bytes = self.send_api(Method::GET, url, None, None).await?;
        parse_json(&bytes)
    }

    /// Look up a published capture, including after an ambiguous completion.
    pub async fn get_item(&self, item_id: &str) -> Result<Item, CloudError> {
        let path = format!("api/items/{}", seg(item_id));
        let result: ItemEnvelope = self.json(Method::GET, &path, None::<&()>, None).await?;
        Ok(result.item)
    }

    /// List current share records without returning their bearer URLs.
    pub async fn list_shares(&self, item_id: &str) -> Result<Vec<Share>, CloudError> {
        #[derive(serde::Deserialize)]
        struct Shares {
            shares: Vec<Share>,
        }
        let path = format!("api/items/{}/shares", seg(item_id));
        let result: Shares = self.json(Method::GET, &path, None::<&()>, None).await?;
        Ok(result.shares)
    }

    /// Discard a previous upload that has yet to become a ready item.
    pub async fn discard_pending(&self, item_id: &str) -> Result<(), CloudError> {
        let url = self.endpoint(&format!("api/uploads/{}", seg(item_id)))?;
        match self.send_api(Method::DELETE, url, None, None).await {
            Ok(_) | Err(CloudError::Http { status: 404, .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// `POST /api/items/:id/shares`: create a public link. `None` means it never expires.
    /// The returned [`Share::url`] is the only time the server reveals the link.
    #[tracing::instrument(skip_all, name = "cloud.create_share")]
    pub async fn create_share(
        &self,
        item_id: &str,
        expires_in: Option<Duration>,
    ) -> Result<Share, CloudError> {
        self.create_share_with_request(item_id, &ShareRequest::new(expires_in)?)
            .await
    }

    /// Create or recover the share associated with a previously recorded request.
    pub async fn create_share_with_request(
        &self,
        item_id: &str,
        body: &ShareRequest,
    ) -> Result<Share, CloudError> {
        let path = format!("api/items/{}/shares", seg(item_id));
        let r: CreateShareResponse = match self.json(Method::POST, &path, Some(body), None).await {
            Err(
                error @ (CloudError::Network { .. }
                | CloudError::Http {
                    status: 500..=599, ..
                }),
            ) => {
                if !self.me().await.is_ok_and(|me| me.idempotent_share_create) {
                    return Err(error);
                }
                self.json(Method::POST, &path, Some(body), None).await?
            }
            result => result?,
        };
        let mut share = r.share;
        share.url = Some(r.url);
        Ok(share)
    }

    /// `DELETE /api/shares/:id`: the link stops working immediately.
    #[tracing::instrument(skip_all, name = "cloud.revoke_share")]
    pub async fn revoke_share(&self, share_id: &str) -> Result<(), CloudError> {
        let url = self.endpoint(&format!("api/shares/{}", seg(share_id)))?;
        self.send_api(Method::DELETE, url, None, None)
            .await
            .map(drop)
    }

    /// `DELETE /api/items/:id`: removes the media, thumbnail and its shares.
    #[tracing::instrument(skip_all, name = "cloud.delete_item")]
    pub async fn delete_item(&self, item_id: &str) -> Result<(), CloudError> {
        let url = self.endpoint(&format!("api/items/{}", seg(item_id)))?;
        self.send_api(Method::DELETE, url, None, None)
            .await
            .map(drop)
    }
}

/// Knobs for tests and local development. Not part of the normal surface.
impl CloudClient {
    /// Send `X-Dev-Identity: identity` with every API call. The server honours it only in
    /// `dev`/`test` mode on `localhost`; it is never sent to storage URLs.
    #[doc(hidden)]
    #[must_use]
    pub fn with_dev_identity(mut self, identity: &str) -> Self {
        if let Ok(v) = HeaderValue::try_from(identity) {
            self.extra_headers
                .push((HeaderName::from_static("x-dev-identity"), v));
        }
        self
    }

    /// Base delay of the part retry backoff (doubles per retry, capped at 8 s).
    #[doc(hidden)]
    #[must_use]
    pub fn with_retry_backoff(mut self, base: Duration) -> Self {
        self.backoff = base;
        self
    }

    /// Ignore `HTTP(S)_PROXY` (loopback test servers).
    #[doc(hidden)]
    pub fn without_proxy(mut self) -> Result<Self, CloudError> {
        (self.api, self.storage) = build_clients(&upload::ResolvedProxy::direct())?;
        Ok(self)
    }

    /// Use the user's proxy settings for both the API and the storage connections.
    /// [`ProxyMode::System`](upload::ProxyMode::System) is what [`new`](Self::new) already
    /// does, so it keeps the clients as they are.
    pub fn with_proxy(mut self, proxy: &upload::ResolvedProxy) -> Result<Self, CloudError> {
        if proxy.mode() != upload::ProxyMode::System {
            (self.api, self.storage) = build_clients(proxy)?;
        }
        Ok(self)
    }
}

// ---- upload state machine ----------------------------------------------------------------

enum PartFail {
    /// Not worth retrying.
    Fatal(CloudError),
    /// The presigned URL was rejected (403): fetch a new one.
    Expired(CloudError),
    /// Transient: back off and try again.
    Retry(CloudError),
}

struct PartUrls {
    urls: std::collections::HashMap<u32, String>,
}

impl CloudClient {
    #[allow(clippy::too_many_arguments, reason = "internal plumbing of one upload")]
    async fn run_upload(
        &self,
        id: &str,
        new: &NewUpload,
        source: &Source,
        content_type: &str,
        created: CreateUploadResponse,
        progress: &Arc<dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<Item, CloudError> {
        let parts = match created.upload {
            UploadTarget::Single { url, headers } => {
                self.put_single(&url, &headers, content_type, source, progress, cancel)
                    .await?;
                None
            }
            UploadTarget::Multipart {
                part_size,
                part_count,
            } => Some(
                self.put_parts(id, source, part_size, part_count, progress, cancel)
                    .await?,
            ),
        };
        if let (Some(jpeg), Some(UploadTarget::Single { url, headers })) =
            (&new.thumbnail_jpeg, &created.thumbnail_upload)
            && let Err(e) = self.put_thumbnail(url, headers, jpeg.clone(), cancel).await
        {
            if e.is_cancelled() {
                return Err(e);
            }
            tracing::warn!(error = %e, "thumbnail upload failed; continuing without it");
        }
        check_cancel(cancel)?;
        source.check_unchanged().await?;
        let body = CompleteRequest { parts };
        let path = format!("api/uploads/{}/complete", seg(id));
        // `complete` is idempotent server-side, so a dropped response may be retried.
        let mut attempt = 0;
        let envelope: ItemEnvelope = loop {
            match self
                .json(Method::POST, &path, Some(&body), Some(cancel))
                .await
            {
                Ok(v) => break v,
                Err(e @ (CloudError::Network { .. } | CloudError::Http { status: 500.., .. }))
                    if attempt < 2 =>
                {
                    tracing::warn!(error = %e, "completing the upload failed; retrying");
                    attempt += 1;
                    self.sleep(self.backoff_for(attempt), cancel).await?;
                }
                Err(e) => return Err(e),
            }
        };
        Ok(envelope.item)
    }

    #[allow(clippy::too_many_arguments, reason = "internal plumbing of one upload")]
    async fn put_single(
        &self,
        url: &str,
        headers: &std::collections::HashMap<String, String>,
        content_type: &str,
        source: &Source,
        progress: &Arc<dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<(), CloudError> {
        let size = source.size;
        let changed = Arc::new(AtomicBool::new(false));
        let (activity, idle) = watch::channel(());
        let sink = PartSink {
            progress: progress.clone(),
            cancel: cancel.clone(),
            base: 0,
            total: size,
            changed: changed.clone(),
        };
        let body = ranged_body(source.file.clone(), 0, size, sink, activity).await?;
        let mut req = self
            .storage
            .put(parse_storage_url(url)?)
            .header(CONTENT_LENGTH, size);
        let mut has_type = false;
        for (k, v) in headers {
            has_type |= k.eq_ignore_ascii_case("content-type");
            req = req.header(header_name(k)?, header_value(v)?);
        }
        if !has_type {
            req = req.header(CONTENT_TYPE, content_type);
        }
        let resp = send_storage(req.body(body), cancel, idle)
            .await
            .map_err(|error| {
                if changed.load(Ordering::SeqCst) {
                    CloudError::SourceChanged
                } else {
                    error
                }
            })?;
        storage_status(&resp)
    }

    async fn put_thumbnail(
        &self,
        url: &str,
        headers: &std::collections::HashMap<String, String>,
        jpeg: Bytes,
        cancel: &CancellationToken,
    ) -> Result<(), CloudError> {
        let mut req = self
            .storage
            .put(parse_storage_url(url)?)
            .header(CONTENT_LENGTH, jpeg.len());
        for (k, v) in headers {
            req = req.header(header_name(k)?, header_value(v)?);
        }
        if !headers
            .keys()
            .any(|key| key.eq_ignore_ascii_case("content-type"))
        {
            req = req.header(CONTENT_TYPE, "image/jpeg");
        }
        let (_activity, idle) = watch::channel(());
        let resp = send_storage(req.body(jpeg), cancel, idle).await?;
        storage_status(&resp)
    }

    #[allow(clippy::too_many_arguments, reason = "internal plumbing of one upload")]
    async fn put_parts(
        &self,
        id: &str,
        source: &Source,
        part_size: u64,
        part_count: u32,
        progress: &Arc<dyn ProgressSink>,
        cancel: &CancellationToken,
    ) -> Result<Vec<CompletedPart>, CloudError> {
        let size = source.size;
        if part_size == 0
            || part_count == 0
            || part_count > MAX_PARTS
            || size.div_ceil(part_size) != u64::from(part_count)
        {
            return Err(CloudError::invalid(format!(
                "inconsistent multipart plan: {size} bytes, {part_count} parts of {part_size}"
            )));
        }
        let changed = Arc::new(AtomicBool::new(false));
        let mut urls = PartUrls {
            urls: std::collections::HashMap::new(),
        };
        let mut done = Vec::with_capacity(part_count as usize);
        for n in 1..=part_count {
            check_cancel(cancel)?;
            let offset = u64::from(n - 1) * part_size;
            let len = part_size.min(size - offset);
            let mut attempt = 0;
            let mut refresh = false;
            let etag = loop {
                if refresh || !urls.urls.contains_key(&n) {
                    self.fetch_part_urls(id, n, part_count, &mut urls, cancel)
                        .await?;
                    refresh = false;
                }
                let url = urls.urls.get(&n).cloned().ok_or_else(|| {
                    CloudError::invalid(format!("server returned no URL for part {n}"))
                })?;
                let sink = PartSink {
                    progress: progress.clone(),
                    cancel: cancel.clone(),
                    base: offset,
                    total: size,
                    changed: changed.clone(),
                };
                let outcome = self
                    .try_part(&url, source, offset, len, sink, cancel, &changed)
                    .await;
                let err = match outcome {
                    Ok(etag) => break etag,
                    Err(PartFail::Fatal(e)) => return Err(e),
                    Err(PartFail::Expired(e)) => {
                        refresh = true;
                        e
                    }
                    Err(PartFail::Retry(e)) => e,
                };
                if attempt >= PART_RETRIES {
                    return Err(err);
                }
                attempt += 1;
                tracing::warn!(part = n, attempt, error = %err, "part upload failed; retrying");
                if !refresh {
                    self.sleep(self.backoff_for(attempt), cancel).await?;
                }
            };
            done.push(CompletedPart {
                part_number: n,
                etag,
            });
        }
        Ok(done)
    }

    /// Ask for URLs for parts `from..from+8` (clamped to `count`).
    async fn fetch_part_urls(
        &self,
        id: &str,
        from: u32,
        count: u32,
        urls: &mut PartUrls,
        cancel: &CancellationToken,
    ) -> Result<(), CloudError> {
        let last = count.min(from + PART_URL_BATCH - 1);
        let body = PartsRequest {
            part_numbers: (from..=last).collect(),
        };
        let path = format!("api/uploads/{}/parts", seg(id));
        let r: PartsResponse = self
            .json(Method::POST, &path, Some(&body), Some(cancel))
            .await?;
        for p in r.parts {
            urls.urls.insert(p.part_number, p.url);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments, reason = "internal plumbing of one upload")]
    async fn try_part(
        &self,
        url: &str,
        source: &Source,
        offset: u64,
        len: u64,
        sink: PartSink,
        cancel: &CancellationToken,
        changed: &AtomicBool,
    ) -> Result<String, PartFail> {
        let url = parse_storage_url(url).map_err(PartFail::Fatal)?;
        source.check_unchanged().await.map_err(PartFail::Fatal)?;
        let (activity, idle) = watch::channel(());
        let body = ranged_body(source.file.clone(), offset, len, sink, activity)
            .await
            .map_err(PartFail::Fatal)?;
        let sent = send_storage(
            self.storage.put(url).header(CONTENT_LENGTH, len).body(body),
            cancel,
            idle,
        )
        .await;
        let resp = match sent {
            Ok(r) => r,
            Err(e @ CloudError::Network { .. }) => {
                return Err(if changed.load(Ordering::SeqCst) {
                    PartFail::Fatal(CloudError::SourceChanged)
                } else {
                    PartFail::Retry(e)
                });
            }
            Err(e) => return Err(PartFail::Fatal(e)),
        };
        let status = resp.status();
        if status.is_success() {
            return resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
                .ok_or_else(|| PartFail::Fatal(CloudError::invalid("part response had no ETag")));
        }
        let err = CloudError::Http {
            status: status.as_u16(),
            code: None,
            message: "part upload rejected".to_owned(),
        };
        Err(match status.as_u16() {
            403 => PartFail::Expired(err),
            408 | 429 | 500..=599 => PartFail::Retry(err),
            _ => PartFail::Fatal(err),
        })
    }

    fn backoff_for(&self, attempt: u32) -> Duration {
        self.backoff
            .saturating_mul(1 << attempt.saturating_sub(1).min(4))
            .min(Duration::from_secs(8))
    }

    async fn sleep(&self, d: Duration, cancel: &CancellationToken) -> Result<(), CloudError> {
        tokio::select! {
            () = cancel.cancelled() => Err(CloudError::Cancelled),
            () = tokio::time::sleep(d) => Ok(()),
        }
    }

    /// Best-effort `DELETE /api/uploads/:id`, bounded and deliberately not cancellable.
    async fn abort(&self, id: &str) {
        match tokio::time::timeout(ABORT_TIMEOUT, self.discard_pending(id)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(error = %e, "could not abort the upload on the server"),
            Err(_) => tracing::warn!("aborting the upload on the server timed out"),
        }
    }
}

// ---- API plumbing ------------------------------------------------------------------------

impl CloudClient {
    fn endpoint(&self, path: &str) -> Result<Url, CloudError> {
        self.base
            .join(path)
            .map_err(|e| CloudError::config(format!("bad API path: {e}")))
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&impl Serialize>,
        cancel: Option<&CancellationToken>,
    ) -> Result<T, CloudError> {
        let body = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|e| CloudError::invalid(format!("could not encode request: {e}")))?;
        let bytes = self
            .send_api(method, self.endpoint(path)?, body, cancel)
            .await?;
        parse_json(&bytes)
    }

    /// One API call with credentials attached. Only ever called with URLs built from
    /// `self.base`, so the service token cannot reach another origin.
    #[tracing::instrument(skip_all, name = "cloud.send_api", fields(otel.kind = "client", http.request.method = %method, http.response.status_code = tracing::field::Empty, otel.status_code = tracing::field::Empty))]
    async fn send_api(
        &self,
        method: Method,
        url: Url,
        body: Option<Vec<u8>>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Bytes, CloudError> {
        debug_assert_eq!(url.origin(), self.base.origin());
        let mut req = self.api.request(method, url);
        let mut id = HeaderValue::try_from(self.client_id.as_str())
            .map_err(|_| CloudError::config("the client id contains invalid characters"))?;
        let mut secret = HeaderValue::try_from(self.client_secret.as_str())
            .map_err(|_| CloudError::config("the client secret contains invalid characters"))?;
        id.set_sensitive(true);
        secret.set_sensitive(true);
        req = req
            .header("cf-access-client-id", id)
            .header("cf-access-client-secret", secret);
        if let Some(parent) = telemetry::traceparent() {
            req = req.header("traceparent", parent);
        }
        for (k, v) in &self.extra_headers {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.header(CONTENT_TYPE, "application/json").body(b);
        }
        let mut resp = race(cancel, req.send()).await?;
        let status = resp.status();
        tracing::Span::current().record("http.response.status_code", status.as_u16());
        if !status.is_success() {
            tracing::Span::current().record("otel.status_code", "ERROR");
        }
        if status.is_redirection() {
            return Err(CloudError::Auth {
                message: "Cloudflare Access redirected to its login page: the service token was \
                          rejected. Check the client id and secret, and that the token is allowed \
                          by the Access policy."
                    .to_owned(),
            });
        }
        let mut buf = BytesMut::new();
        loop {
            let chunk = race(cancel, resp.chunk()).await?;
            let Some(chunk) = chunk else { break };
            if buf.len() + chunk.len() > MAX_API_BODY {
                return Err(CloudError::invalid("response body too large"));
            }
            buf.extend_from_slice(&chunk);
        }
        let buf = buf.freeze();
        if status.is_success() {
            Ok(buf)
        } else {
            Err(api_error(status, &buf))
        }
    }
}

fn api_error(status: StatusCode, body: &[u8]) -> CloudError {
    let envelope: Option<serde_json::Value> = serde_json::from_slice(body).ok();
    let field = |k: &str| {
        envelope
            .as_ref()
            .and_then(|v| v.get("error"))
            .and_then(|e| e.get(k))
            .and_then(|s| s.as_str())
            .map(str::to_owned)
    };
    let code = field("code");
    let message = field("message").unwrap_or_else(|| snippet(body));
    if matches!(status.as_u16(), 401 | 403) {
        return CloudError::Auth {
            message: format!(
                "the server rejected the credentials ({status}); check the service token{}",
                if message.is_empty() {
                    String::new()
                } else {
                    format!(": {message}")
                }
            ),
        };
    }
    CloudError::Http {
        status: status.as_u16(),
        code,
        message,
    }
}

fn snippet(body: &[u8]) -> String {
    String::from_utf8_lossy(body).chars().take(200).collect()
}

fn parse_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, CloudError> {
    serde_json::from_slice(bytes).map_err(|e| {
        CloudError::invalid(format!(
            "could not parse the response ({e}): {}",
            snippet(bytes)
        ))
    })
}

/// Await `fut`, abandoning it (and so the connection) when `cancel` fires.
async fn race<T>(
    cancel: Option<&CancellationToken>,
    fut: impl std::future::Future<Output = Result<T, reqwest::Error>>,
) -> Result<T, CloudError> {
    let out = match cancel {
        Some(c) => tokio::select! {
            () = c.cancelled() => return Err(CloudError::Cancelled),
            r = fut => r,
        },
        None => fut.await,
    };
    out.map_err(net_error)
}

fn net_error(e: reqwest::Error) -> CloudError {
    let e = e.without_url();
    let mut message = String::new();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(&e);
    while let Some(err) = cur {
        let part = err.to_string();
        if !part.is_empty() && !message.contains(&part) {
            if !message.is_empty() {
                message.push_str(": ");
            }
            message.push_str(&part);
        }
        cur = err.source();
    }
    CloudError::Network { message }
}

fn check_cancel(cancel: &CancellationToken) -> Result<(), CloudError> {
    if cancel.is_cancelled() {
        Err(CloudError::Cancelled)
    } else {
        Ok(())
    }
}

fn storage_status(resp: &reqwest::Response) -> Result<(), CloudError> {
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(CloudError::Http {
            status: status.as_u16(),
            code: None,
            message: "storage rejected the upload".to_owned(),
        })
    }
}

struct Source {
    file: Arc<Mutex<tokio::fs::File>>,
    size: u64,
    modified: SystemTime,
}

impl Source {
    async fn open(path: &Path) -> Result<Self, CloudError> {
        let metadata = tokio::fs::metadata(path)
            .await
            .map_err(|e| CloudError::io(format!("reading {}", path.display()), e))?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(CloudError::config(
                "only non-empty regular files can be uploaded",
            ));
        }
        let result = async {
            let file = tokio::fs::File::open(path).await?;
            let metadata = file.metadata().await?;
            Ok::<_, std::io::Error>((file, metadata))
        }
        .await
        .map_err(|e| CloudError::io(format!("opening {}", path.display()), e))?;
        let (file, metadata) = result;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(CloudError::config(
                "only non-empty regular files can be uploaded",
            ));
        }
        let modified = metadata
            .modified()
            .map_err(|e| CloudError::io("reading source modification time", e))?;
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
            size: metadata.len(),
            modified,
        })
    }

    async fn check_unchanged(&self) -> Result<(), CloudError> {
        let metadata = self
            .file
            .lock()
            .await
            .metadata()
            .await
            .map_err(|e| CloudError::io("checking the upload source", e))?;
        if metadata.len() == self.size && metadata.modified().ok() == Some(self.modified) {
            Ok(())
        } else {
            Err(CloudError::SourceChanged)
        }
    }
}

async fn send_storage(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
    mut activity: watch::Receiver<()>,
) -> Result<reqwest::Response, CloudError> {
    let send = request.send();
    tokio::pin!(send);
    let mut streaming = true;
    loop {
        tokio::select! {
            () = cancel.cancelled() => return Err(CloudError::Cancelled),
            result = &mut send => return result.map_err(net_error),
            changed = activity.changed(), if streaming => streaming = changed.is_ok(),
            () = tokio::time::sleep(TRANSFER_IDLE_TIMEOUT) => {
                return Err(CloudError::Network { message: "storage stopped responding".into() });
            }
        }
    }
}

fn parse_storage_url(url: &str) -> Result<Url, CloudError> {
    let u =
        Url::parse(url).map_err(|_| CloudError::invalid("server sent an invalid upload URL"))?;
    if matches!(u.scheme(), "http" | "https") {
        Ok(u)
    } else {
        Err(CloudError::invalid(
            "server sent an upload URL with an unsupported scheme",
        ))
    }
}

fn header_name(k: &str) -> Result<HeaderName, CloudError> {
    HeaderName::from_bytes(k.as_bytes())
        .map_err(|_| CloudError::invalid("server sent an invalid upload header name"))
}

fn header_value(v: &str) -> Result<HeaderValue, CloudError> {
    HeaderValue::try_from(v)
        .map_err(|_| CloudError::invalid("server sent an invalid upload header value"))
}

/// Percent-encode one path segment.
fn seg(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// Cloud upload capability shared with the Worker, including accepted filename aliases.
pub fn content_type_for(path: &Path) -> Option<&'static str> {
    static FORMATS: OnceLock<std::collections::BTreeMap<&str, Vec<&str>>> = OnceLock::new();
    let formats = FORMATS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../cloud/src/server/content_types.json"))
            .expect("valid checked-in Cloud upload formats")
    });
    let ext = path.extension()?.to_str()?;
    formats.iter().find_map(|(&mime, extensions)| {
        extensions
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(ext))
            .then_some(mime)
    })
}
