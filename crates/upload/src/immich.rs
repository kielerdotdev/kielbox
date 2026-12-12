//! Immich, through a shared link with upload permission.
//!
//! * A pasted link `https://host/share/<key>` or `https://host/s/<slug>` is split by
//!   [`ShareLink::parse`] into the server origin and the key or slug. The key or slug is a
//!   secret: the uploader configuration only names the secret-store entry that holds it.
//! * It is sent as the `x-immich-share-key` / `x-immich-share-slug` header, never as a query
//!   parameter, so it cannot end up in a proxy or server access log. It never appears in an
//!   error message either: every server supplied text is passed through [`redact`].
//! * Uploads are a streamed multipart `POST {origin}/api/assets` (Immich v1.106 and newer)
//!   with the fields from `server/src/dtos/asset-media.dto.ts` and the file part last.
//!   `x-immich-checksum` is deliberately not sent: with it, Immich answers a duplicate before
//!   adding it to the link's album. Immich adds share-link uploads to the link's album (or to
//!   the link itself for `INDIVIDUAL` links), so no second call is needed.
//! * Immich deduplicates by checksum on the server, so replaying an upload whose response was
//!   lost is harmless: wrap this uploader with
//!   [`crate::RetryingUploader::with_idempotent_requests`].
//! * [`Uploader::check`] uploads nothing: it reads the public server version, then
//!   `GET /api/shared-links/me` with the share header, and reports the album and expiry.
//!   The first upload with a key or slug reads that link too and refuses a password protected
//!   one, one without upload permission and an expired one, so the server's password bypass
//!   for share-key uploads is never relied on, whether or not the user ran a check.
//! * The result's `url` is the deep link `<origin>/share/<key>/photos/<id>`. It opens the
//!   capture in a browser, but Immich v3.4.2 answers its server-rendered page with HTTP 404
//!   (only the bare `/share/<key>` is a 200), so chat apps that fetch a preview show none.
//!   That is accepted: the bare link would open the whole album instead of the capture.
//!   `stored_url` is `<origin>/photos/<id>`, which needs an Immich login and holds no secret;
//!   history keeps that one.
//! * Formats are checked locally against Immich's list (`server/src/utils/mime-types.ts`), so
//!   a `.ssxe` project or a text file is refused before any byte is sent.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;

use crate::body::{BodyPlan, Payload};
use crate::context::UploadContext;
use crate::error::UploadError;
use crate::http::{self, HttpResponse, RAW_RESPONSE_LIMIT, truncate_bytes};
use crate::multipart::{self, FilePart};
use crate::types::{CheckReport, UploadKind, UploadRequest, UploadResult, UploadSource, Uploader};
use crate::util::url_encode;

/// Oldest Immich release with `POST /api/assets` (it was `/api/asset/upload` before).
pub const MIN_SERVER_VERSION: (u64, u64, u64) = (1, 106, 0);

/// Header carrying a share key.
pub const SHARE_KEY_HEADER: &str = "x-immich-share-key";
/// Header carrying a share slug.
pub const SHARE_SLUG_HEADER: &str = "x-immich-share-slug";

/// `deviceId` sent with every upload; together with `deviceAssetId` it identifies the
/// uploading device to Immich v2 servers.
pub const DEVICE_ID: &str = "kielbox";

/// Image extensions Immich accepts.
pub const IMAGE_EXTENSIONS: &[&str] =
    &["png", "jpg", "jpeg", "webp", "gif", "avif", "heic", "heif", "tiff", "bmp"];
/// Video extensions Immich accepts (AV1 and MKV are transcoded by the server).
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mts", "m2ts", "ts", "3gp", "mpg", "mpeg", "wmv",
    "flv",
];

/// Whether Immich accepts files with extension `ext` (case-insensitive, a leading dot is
/// ignored).
pub fn accepts_extension(ext: &str) -> bool {
    let ext = ext.trim().trim_start_matches('.').to_ascii_lowercase();
    IMAGE_EXTENSIONS.contains(&ext.as_str()) || VIDEO_EXTENSIONS.contains(&ext.as_str())
}

const PASSWORD_LINKS: &str = "password-protected share links are not supported yet";
const INVALID_LINK: &str = "the share link is invalid, expired or was deleted";
const NO_UPLOADS: &str = "this share link does not allow uploads";
/// Text of the HTTP 413 error.
pub const TOO_LARGE: &str = "the server or a proxy in front of it rejected the file as too large \
                             (HTTP 413). Cloudflare Tunnel limits uploads to about 100 MB; raise \
                             the proxy limit or use a direct address.";

/// The key or slug of a shared link. `Debug` never prints the value.
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// The random key of `/share/<key>`.
    Key(String),
    /// The custom slug of `/s/<slug>`.
    Slug(String),
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key(_) => f.write_str("Key(<redacted>)"),
            Self::Slug(_) => f.write_str("Slug(<redacted>)"),
        }
    }
}

impl Credential {
    /// The secret value.
    pub fn secret(&self) -> &str {
        match self {
            Self::Key(s) | Self::Slug(s) => s,
        }
    }

    /// The request header that carries it.
    pub const fn header_name(&self) -> &'static str {
        match self {
            Self::Key(_) => SHARE_KEY_HEADER,
            Self::Slug(_) => SHARE_SLUG_HEADER,
        }
    }

    /// The `[uploaders.NAME]` key that references it (`share_key` / `share_slug`).
    pub const fn config_key(&self) -> &'static str {
        match self {
            Self::Key(_) => "share_key",
            Self::Slug(_) => "share_slug",
        }
    }

    /// The path segment of the link (`share` / `s`).
    const fn path_segment(&self) -> &'static str {
        match self {
            Self::Key(_) => "share",
            Self::Slug(_) => "s",
        }
    }
}

/// A pasted Immich shared link: the server origin plus the key or slug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareLink {
    origin: String,
    credential: Credential,
}

const EXPECTED_FORMS: &str = "expected an Immich shared link like \
                              https://photos.example.com/share/<key> or \
                              https://photos.example.com/s/<slug>";

impl ShareLink {
    /// Parse a pasted link. Accepts `http(s)://host[:port]/share/<key>[/...]` and
    /// `http(s)://host[:port]/s/<slug>[/...]`; the key or slug is percent-decoded and
    /// trimmed, query and fragment are ignored. Errors never repeat the input (it holds the
    /// secret) and name the expected forms.
    pub fn parse(link: &str) -> Result<Self, UploadError> {
        let link = link.trim();
        if link.is_empty() {
            return Err(UploadError::config(format!("the share link is empty; {EXPECTED_FORMS}")));
        }
        let url = url::Url::parse(link).map_err(|_| {
            UploadError::config(format!("the share link is not a URL; {EXPECTED_FORMS}"))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(UploadError::config(format!(
                "the share link must start with https:// or http://; {EXPECTED_FORMS}"
            )));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err(UploadError::config(format!(
                "the share link has no host; {EXPECTED_FORMS}"
            )));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(UploadError::config(format!(
                "the share link must not contain a user name or password; {EXPECTED_FORMS}"
            )));
        }
        let segments: Vec<&str> = url.path_segments().map(Iterator::collect).unwrap_or_default();
        let kind = segments.first().copied().unwrap_or_default();
        let raw = segments.get(1).copied().unwrap_or_default();
        let make: fn(String) -> Credential = match kind {
            "share" => Credential::Key,
            "s" => Credential::Slug,
            _ => {
                let nested = segments.iter().skip(1).any(|s| matches!(*s, "share" | "s"));
                return Err(UploadError::config(if nested {
                    format!(
                        "Immich cannot be served under a sub-path, so the link must start with \
                         /share/ or /s/ right after the host; {EXPECTED_FORMS}"
                    )
                } else {
                    format!("this is not an Immich shared link; {EXPECTED_FORMS}")
                }));
            }
        };
        let value = percent_encoding::percent_decode_str(raw)
            .decode_utf8()
            .map_err(|_| {
                UploadError::config(format!(
                    "the key or slug of the share link is not valid UTF-8; {EXPECTED_FORMS}"
                ))
            })?
            .trim()
            .to_owned();
        if value.is_empty() {
            return Err(UploadError::config(format!(
                "the share link has no key or slug after /{kind}/; {EXPECTED_FORMS}"
            )));
        }
        let origin = url.origin().ascii_serialization();
        Ok(Self { origin, credential: make(value) })
    }

    /// `scheme://host[:port]`, without a trailing slash.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The key or slug.
    pub fn credential(&self) -> &Credential {
        &self.credential
    }

    /// The viewer link of one asset: `<origin>/share/<key>/photos/<id>` (or `/s/<slug>/...`).
    /// It contains the secret: it is meant for the clipboard, not for logs.
    pub fn asset_url(&self, asset_id: &str) -> String {
        asset_url(&self.origin, &self.credential, asset_id)
    }

    /// The link itself, rebuilt (`<origin>/share/<key>` or `<origin>/s/<slug>`).
    pub fn link(&self) -> String {
        format!(
            "{}/{}/{}",
            self.origin,
            self.credential.path_segment(),
            url_encode(self.credential.secret())
        )
    }
}

/// The viewer link of `asset_id` on the shared link `credential` of the server at `origin`.
/// It contains the secret. Immich serves it with HTTP 404 to clients that do not run its web
/// app (link previews); browsers show the asset.
pub fn asset_url(origin: &str, credential: &Credential, asset_id: &str) -> String {
    format!(
        "{}/{}/{}/photos/{}",
        origin.trim_end_matches('/'),
        credential.path_segment(),
        url_encode(credential.secret()),
        url_encode(asset_id)
    )
}

/// The link of `asset_id` for someone logged in to the server: `<origin>/photos/<id>`. It holds
/// no secret, so it is what history keeps.
pub fn private_asset_url(origin: &str, asset_id: &str) -> String {
    format!("{}/photos/{}", origin.trim_end_matches('/'), url_encode(asset_id))
}

/// Replace every occurrence of `secret` (and its percent-encoded form) in `text`.
pub fn redact(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        return text.to_owned();
    }
    let mut out = text.replace(secret, "<redacted>");
    let encoded = url_encode(secret);
    if encoded != secret {
        out = out.replace(&encoded, "<redacted>");
    }
    out
}

/// How the uploader authenticates: the name of the secret-store entry holding the key or
/// slug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImmichAuth {
    /// A `/share/<key>` link.
    ShareKey {
        /// Secret-store entry holding the key.
        secret_key: String,
    },
    /// A `/s/<slug>` link.
    ShareSlug {
        /// Secret-store entry holding the slug.
        secret_key: String,
    },
}

/// Immich uploader configuration.
#[derive(Debug, Clone)]
pub struct ImmichConfig {
    /// Display name.
    pub name: String,
    /// Server origin (`https://photos.example.com`).
    pub server: String,
    /// Authentication.
    pub auth: ImmichAuth,
    /// `deviceId` form field (default [`DEVICE_ID`]).
    pub device_id: String,
}

impl ImmichConfig {
    /// Share-key auth with the key stored under `secret_key`.
    pub fn share_key(server: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Self::with_auth(server.into(), ImmichAuth::ShareKey { secret_key: secret_key.into() })
    }

    /// Share-slug auth with the slug stored under `secret_key`.
    pub fn share_slug(server: impl Into<String>, secret_key: impl Into<String>) -> Self {
        Self::with_auth(server.into(), ImmichAuth::ShareSlug { secret_key: secret_key.into() })
    }

    fn with_auth(server: String, auth: ImmichAuth) -> Self {
        Self { name: "Immich".into(), server, auth, device_id: DEVICE_ID.into() }
    }
}

/// The Immich uploader.
#[derive(Debug, Clone)]
pub struct ImmichUploader {
    cfg: ImmichConfig,
    origin: String,
    /// The credential whose link was last read from `GET /api/shared-links/me` and allows
    /// uploads; see [`ImmichUploader::verify_link`].
    verified: Arc<Mutex<Option<Credential>>>,
}

/// Normalise `server` to an origin, refusing paths (Immich has no sub-path support).
fn server_origin(server: &str) -> Result<String, UploadError> {
    let server = server.trim();
    if server.is_empty() {
        return Err(UploadError::config(
            "Immich needs `server`, the address of the server such as https://photos.example.com",
        ));
    }
    let url = url::Url::parse(server).map_err(|e| {
        UploadError::config(format!(
            "Immich `server` is not a URL ({e}); write it like https://photos.example.com"
        ))
    })?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(UploadError::config(
            "Immich `server` must be an http(s) address like https://photos.example.com",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UploadError::config(
            "Immich `server` must not contain a user name or password",
        ));
    }
    if url.path().trim_end_matches('/') != "" || url.query().is_some() || url.fragment().is_some() {
        return Err(UploadError::config(
            "Immich `server` must be just the scheme, host and port (Immich cannot be served \
             under a sub-path); the key or slug of a share link goes in the keyring",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// `message` of an Immich (NestJS) error body: a string or a list of strings.
fn server_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    match v.get("message")? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Array(a) => {
            let parts: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
            (!parts.is_empty()).then(|| parts.join("; "))
        }
        _ => None,
    }
}

fn parse_version(v: &Value) -> Option<(u64, u64, u64)> {
    Some((
        v.get("major")?.as_u64()?,
        v.get("minor")?.as_u64()?,
        v.get("patch").and_then(Value::as_u64).unwrap_or(0),
    ))
}

/// RFC 3339 UTC with milliseconds. A time chrono cannot represent (a broken sync tool can set
/// an mtime thousands of years away) becomes now: `DateTime::from(SystemTime)` would panic.
fn rfc3339(t: SystemTime) -> String {
    i64::try_from(unix_millis(t))
        .ok()
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .unwrap_or_else(Utc::now)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn unix_millis(t: SystemTime) -> i128 {
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_millis()).unwrap_or(i128::MAX),
        Err(e) => -i128::try_from(e.duration().as_millis()).unwrap_or(i128::MAX),
    }
}

/// The multipart text fields for an upload of `filename` (`size` bytes, modified at
/// `mtime`), in the order they are sent. The file part `assetData` follows them.
pub fn form_fields(
    filename: &str,
    size: u64,
    mtime: SystemTime,
    device_id: &str,
) -> Vec<(String, String)> {
    let at = rfc3339(mtime);
    vec![
        ("deviceAssetId".into(), format!("kielbox-{filename}-{size}-{}", unix_millis(mtime))),
        ("deviceId".into(), device_id.to_owned()),
        ("fileCreatedAt".into(), at.clone()),
        ("fileModifiedAt".into(), at),
        ("filename".into(), filename.to_owned()),
    ]
}

impl ImmichUploader {
    /// Build the uploader, rejecting a bad server address or an empty secret name.
    pub fn new(cfg: ImmichConfig) -> Result<Self, UploadError> {
        let origin = server_origin(&cfg.server)?;
        let (ImmichAuth::ShareKey { secret_key } | ImmichAuth::ShareSlug { secret_key }) =
            &cfg.auth;
        if secret_key.trim().is_empty() {
            return Err(UploadError::config(
                "Immich needs the secret name of the share link's key or slug",
            ));
        }
        Ok(Self { cfg, origin, verified: Arc::default() })
    }

    /// The server origin.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    fn credential(&self, ctx: &UploadContext) -> Result<Credential, UploadError> {
        Ok(match &self.cfg.auth {
            ImmichAuth::ShareKey { secret_key } => {
                Credential::Key(ctx.require_secret(secret_key)?.trim().to_owned())
            }
            ImmichAuth::ShareSlug { secret_key } => {
                Credential::Slug(ctx.require_secret(secret_key)?.trim().to_owned())
            }
        })
    }

    fn auth_headers(cred: &Credential) -> Result<HeaderMap, UploadError> {
        // `HeaderValue` would take Latin-1 bytes, which Immich (Node) would not match against
        // a UTF-8 slug; only printable ASCII is sent.
        let secret = cred.secret();
        let ascii = secret.bytes().all(|b| b.is_ascii_graphic() || b == b' ');
        let mut value = HeaderValue::from_str(secret).ok().filter(|_| ascii).ok_or_else(|| {
            UploadError::config(
                "the share link's key or slug contains characters that cannot be sent in an \
                 HTTP header; use a slug made of ASCII letters, digits and dashes",
            )
        })?;
        value.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(cred.header_name(), value);
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        Ok(headers)
    }

    fn api(&self, path: &str) -> String {
        format!("{}/api{path}", self.origin)
    }

    /// Map a failed upload response. Every server text is redacted.
    fn upload_error(resp: &HttpResponse, secret: &str) -> UploadError {
        let raw = server_message(&resp.text);
        // Classified on the server's own text: redacting first can cut words apart when the
        // secret is a short slug ("a" turns "Invalid" into "Inv<redacted>lid").
        let lower = raw.as_deref().unwrap_or_default().to_ascii_lowercase();
        let message = raw.map(|m| redact(&m, secret));
        let code = resp.status.as_u16();
        match code {
            401 => {
                let text = if lower.contains("password") {
                    PASSWORD_LINKS
                } else if lower.contains("invalid")
                    || lower.contains("expired")
                    || lower.contains("share key")
                    || lower.contains("share slug")
                {
                    INVALID_LINK
                } else {
                    // `requireUploadAccess` answers a bare 401 for a valid link without
                    // upload permission.
                    NO_UPLOADS
                };
                UploadError::Auth { message: text.to_owned() }
            }
            400 => UploadError::Http {
                status: 400,
                message: Some(message.unwrap_or_else(|| "Immich rejected the upload".into())),
                body_snippet: redact(&http::snippet(&resp.text), secret),
                retry_after: None,
            },
            413 => UploadError::Http {
                status: 413,
                message: Some(TOO_LARGE.to_owned()),
                body_snippet: String::new(),
                retry_after: None,
            },
            _ => redact_error(resp.to_error(message), secret),
        }
    }

    fn parse_success(
        &self,
        resp: &HttpResponse,
        cred: &Credential,
    ) -> Result<UploadResult, UploadError> {
        let v: Value = serde_json::from_str(&resp.text).map_err(|e| {
            UploadError::invalid_response(format!(
                "Immich did not return JSON ({e}): {}",
                redact(&http::snippet(&resp.text), cred.secret())
            ))
        })?;
        let id =
            v.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| {
                UploadError::invalid_response(format!(
                    "Immich's answer has no asset id: {}",
                    redact(&http::snippet(&resp.text), cred.secret())
                ))
            })?;
        let status = v.get("status").and_then(Value::as_str).map_or_else(
            || if resp.status.as_u16() == 200 { "duplicate" } else { "created" }.to_owned(),
            str::to_owned,
        );
        let mut extra = BTreeMap::new();
        extra.insert("asset_id".to_owned(), id.to_owned());
        extra.insert("status".to_owned(), status);
        Ok(UploadResult {
            url: asset_url(&self.origin, cred, id),
            stored_url: Some(private_asset_url(&self.origin, id)),
            delivery: crate::Delivery::Remote,
            thumbnail_url: None,
            deletion_url: None,
            raw_response: truncate_bytes(&redact(&resp.text, cred.secret()), RAW_RESPONSE_LIMIT),
            uploader_name: self.cfg.name.clone(),
            extra,
        })
    }

    /// Read the share link with `GET /api/shared-links/me` and refuse what an upload must not
    /// build on: an invalid, deleted or expired link, one without upload permission, and a
    /// password protected one. Immich v3.4.2 accepts share-key uploads to a password protected
    /// link without the password; that is a server-side bypass, not a feature, so it is not
    /// relied on. The answer echoes the key: it is never kept or shown verbatim.
    async fn link_info(
        &self,
        ctx: &UploadContext,
        cred: &Credential,
    ) -> Result<Value, UploadError> {
        let headers = Self::auth_headers(cred)?;
        let rb = ctx.http.get(self.api("/shared-links/me")).headers(headers);
        let resp = http::fetch(ctx, rb, None).await.map_err(|e| redact_error(e, cred.secret()))?;
        if !resp.is_success() {
            let raw = server_message(&resp.text);
            let lower = raw.as_deref().unwrap_or_default().to_ascii_lowercase();
            return Err(match resp.status.as_u16() {
                401 if lower.contains("password") => {
                    UploadError::Auth { message: PASSWORD_LINKS.to_owned() }
                }
                401 | 403 | 404 => UploadError::Auth { message: INVALID_LINK.to_owned() },
                // Nothing is uploaded by this call, so no upload advice (400, 413) either.
                _ => redact_error(
                    resp.to_error(raw.map(|m| redact(&m, cred.secret()))),
                    cred.secret(),
                ),
            });
        }
        let v: Value = serde_json::from_str(&resp.text).map_err(|_| {
            UploadError::invalid_response(format!(
                "{} answered GET /api/shared-links/me with something that is not JSON",
                self.origin
            ))
        })?;
        if v.get("password").and_then(Value::as_str).is_some_and(|p| !p.is_empty()) {
            return Err(UploadError::Auth { message: PASSWORD_LINKS.to_owned() });
        }
        if let Some(exp) = v.get("expiresAt").and_then(Value::as_str)
            && let Ok(t) = DateTime::parse_from_rfc3339(exp)
            && t.with_timezone(&Utc) <= Utc::now()
        {
            return Err(UploadError::Auth {
                message: format!(
                    "the share link expired on {}",
                    t.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Secs, true)
                ),
            });
        }
        if v.get("allowUpload").and_then(Value::as_bool) != Some(true) {
            return Err(UploadError::Auth {
                message: format!(
                    "{NO_UPLOADS}; enable \"Allow public user to upload\" on the link in Immich"
                ),
            });
        }
        Ok(v)
    }

    /// [`Self::link_info`] once per credential: the first upload (or a check) reads the link,
    /// later uploads with the same key or slug do not. A 401 on upload forgets it, so a link
    /// that lost its upload permission or gained a password is read again.
    async fn verify_link(&self, ctx: &UploadContext, cred: &Credential) -> Result<(), UploadError> {
        let known =
            self.verified.lock().unwrap_or_else(PoisonError::into_inner).as_ref() == Some(cred);
        if !known {
            self.link_info(ctx, cred).await?;
            self.remember(Some(cred));
        }
        Ok(())
    }

    fn remember(&self, cred: Option<&Credential>) {
        *self.verified.lock().unwrap_or_else(PoisonError::into_inner) = cred.cloned();
    }

    async fn server_version(&self, ctx: &UploadContext) -> Result<(u64, u64, u64), UploadError> {
        let not_immich = |what: &str| {
            UploadError::invalid_response(format!(
                "{} does not look like an Immich server ({what})",
                self.origin
            ))
        };
        let get = |path: &str| {
            ctx.http
                .get(self.api(path))
                .header(ACCEPT, HeaderValue::from_static("application/json"))
        };
        let mut resp = http::fetch(ctx, get("/server/version"), None).await?;
        if resp.status.as_u16() == 404 {
            // Releases before the `/server` rename only have `/server-info/version`.
            let old = http::fetch(ctx, get("/server-info/version"), None).await?;
            if old.is_success() {
                resp = old;
            } else {
                return Err(not_immich("GET /api/server/version answered HTTP 404"));
            }
        }
        if !resp.is_success() {
            return Err(match resp.status.as_u16() {
                401 | 403 => not_immich(&format!(
                    "GET /api/server/version answered HTTP {}; is a login proxy in front of it?",
                    resp.status.as_u16()
                )),
                _ => resp.to_error(server_message(&resp.text)),
            });
        }
        serde_json::from_str::<Value>(&resp.text)
            .ok()
            .as_ref()
            .and_then(parse_version)
            .ok_or_else(|| not_immich("its version answer is not Immich's"))
    }
}

/// Redact `secret` from the text fields of `e`.
fn redact_error(e: UploadError, secret: &str) -> UploadError {
    match e {
        UploadError::Http { status, message, body_snippet, retry_after } => UploadError::Http {
            status,
            message: message.map(|m| redact(&m, secret)),
            body_snippet: redact(&body_snippet, secret),
            retry_after,
        },
        UploadError::Auth { message } => UploadError::Auth { message: redact(&message, secret) },
        UploadError::InvalidResponse { why } => {
            UploadError::InvalidResponse { why: redact(&why, secret) }
        }
        UploadError::Network { message, timed_out } => {
            UploadError::Network { message: redact(&message, secret), timed_out }
        }
        UploadError::Connect { message } => {
            UploadError::Connect { message: redact(&message, secret) }
        }
        other => other,
    }
}

#[async_trait]
impl Uploader for ImmichUploader {
    fn name(&self) -> &str {
        &self.cfg.name
    }

    fn supports(&self, kind: UploadKind) -> bool {
        // `File` is allowed because the real gate is the extension: a `.mp4` handed over as a
        // plain file is still a video to Immich.
        matches!(kind, UploadKind::Image | UploadKind::Video | UploadKind::File)
    }

    async fn upload(
        &self,
        req: &UploadRequest,
        ctx: &UploadContext,
    ) -> Result<UploadResult, UploadError> {
        ctx.check_cancelled()?;
        if !self.supports(req.kind) {
            return Err(UploadError::Unsupported {
                uploader: self.cfg.name.clone(),
                kind: req.kind,
            });
        }
        let filename = req.resolved_filename();
        let ext = std::path::Path::new(&filename)
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !accepts_extension(&ext) {
            return Err(UploadError::UnsupportedFormat {
                uploader: self.cfg.name.clone(),
                extension: ext.to_ascii_lowercase(),
                accepted: format!(
                    "images ({}) and videos ({})",
                    IMAGE_EXTENSIONS.join(", "),
                    VIDEO_EXTENSIONS.join(", ")
                ),
            });
        }
        let cred = self.credential(ctx)?;
        let mut headers = Self::auth_headers(&cred)?;
        self.verify_link(ctx, &cred).await?;
        let mtime = match &req.source {
            UploadSource::Path(p) => tokio::fs::metadata(p)
                .await
                .map_err(|e| UploadError::io(format!("reading metadata of {}", p.display()), e))?
                .modified()
                .unwrap_or_else(|_| SystemTime::now()),
            UploadSource::Bytes { .. } => SystemTime::now(),
        };
        let payload = Payload::from_request(req).await?;
        let fields = form_fields(&filename, payload.len(), mtime, &self.cfg.device_id);
        let (content_type, plan): (String, BodyPlan) = multipart::plan(
            &fields,
            Some(FilePart {
                field: "assetData".into(),
                filename,
                mime: req.resolved_mime(),
                payload,
            }),
        );
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_str(&content_type)
                .map_err(|_| UploadError::config("bad multipart content type"))?,
        );
        let len = plan.content_length();
        let (body, fault) = plan.into_body(ctx).await?;
        let rb = ctx
            .http
            .post(self.api("/assets"))
            .headers(headers)
            .header(CONTENT_LENGTH, len)
            .body(body);
        let resp =
            http::fetch(ctx, rb, Some(&fault)).await.map_err(|e| redact_error(e, cred.secret()))?;
        if !resp.is_success() {
            if resp.status.as_u16() == 401 {
                // The link changed since it was read; read it again before the next upload.
                self.remember(None);
            }
            return Err(Self::upload_error(&resp, cred.secret()));
        }
        self.parse_success(&resp, &cred)
    }

    async fn check(&self, ctx: &UploadContext) -> Result<Option<CheckReport>, UploadError> {
        ctx.check_cancelled()?;
        let cred = self.credential(ctx)?;
        // A key or slug that cannot be sent fails before any request.
        Self::auth_headers(&cred)?;
        let version = self.server_version(ctx).await?;
        let shown = format!("v{}.{}.{}", version.0, version.1, version.2);
        if version < MIN_SERVER_VERSION {
            let (a, b, c) = MIN_SERVER_VERSION;
            return Err(UploadError::config(format!(
                "Immich {shown} is too old; uploads need Immich v{a}.{b}.{c} or newer"
            )));
        }
        let v = self.link_info(ctx, &cred).await?;
        self.remember(Some(&cred));
        let expires_at = v.get("expiresAt").and_then(Value::as_str).map(str::to_owned);
        let link_type = v.get("type").and_then(Value::as_str).map(str::to_owned);
        let album = v.get("album").filter(|a| a.is_object());
        let album_name = album
            .and_then(|a| a.get("albumName"))
            .and_then(Value::as_str)
            .map(|n| redact(n, cred.secret()));
        let album_id = album.and_then(|a| a.get("id")).and_then(Value::as_str).map(str::to_owned);
        let target = match (&album_name, link_type.as_deref()) {
            (Some(n), Some("INDIVIDUAL")) => format!("album \"{n}\" (an individual shared link)"),
            (Some(n), _) => format!("album \"{n}\" (an album shared link)"),
            (None, Some("INDIVIDUAL")) => "an individual shared link".to_owned(),
            (None, _) => "the shared link".to_owned(),
        };
        let expiry = expires_at
            .as_deref()
            .map_or_else(|| "never expires".to_owned(), |e| format!("expires {e}"));
        let summary =
            format!("Immich {shown} at {}: uploads go to {target}; the link {expiry}", self.origin);
        let mut extra = BTreeMap::new();
        if let Some(d) = v.get("description").and_then(Value::as_str).filter(|d| !d.is_empty()) {
            extra.insert("description".to_owned(), redact(d, cred.secret()));
        }
        Ok(Some(CheckReport {
            summary,
            server_version: Some(shown),
            link_type,
            album_id,
            album_name,
            expires_at,
            extra,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn extensions() {
        for e in ["png", ".PNG", "jpeg", "heic", "mp4", "MKV", "m2ts", "3gp"] {
            assert!(accepts_extension(e), "{e}");
        }
        for e in ["ssxe", "txt", "", "zip", "svg"] {
            assert!(!accepts_extension(e), "{e}");
        }
    }

    #[test]
    fn rfc3339_and_device_asset_id() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_millis(1_765_000_000_123);
        let f = form_fields("a b.png", 42, t, DEVICE_ID);
        let get = |k: &str| f.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str()).unwrap();
        assert_eq!(get("fileCreatedAt"), "2025-12-06T05:46:40.123Z");
        assert_eq!(get("fileModifiedAt"), get("fileCreatedAt"));
        assert_eq!(get("deviceAssetId"), "kielbox-a b.png-42-1765000000123");
        assert_eq!(get("deviceId"), "kielbox");
        assert_eq!(get("filename"), "a b.png");
        assert_eq!(rfc3339(SystemTime::UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let before = SystemTime::UNIX_EPOCH - Duration::from_millis(1500);
        assert_eq!(unix_millis(before), -1500);
        assert_eq!(rfc3339(before), "1969-12-31T23:59:58.500Z");
        // Out of chrono's range: now, instead of a panic. Windows `SystemTime` ends in
        // year 30828, before chrono's limit, so such a time cannot exist there.
        if let Some(far) = SystemTime::UNIX_EPOCH.checked_add(Duration::from_hours(2_500_000_000))
        {
            let now = rfc3339(far);
            assert!(now.starts_with("20"), "{now}");
            assert!(form_fields("a.png", 1, far, DEVICE_ID)[0].1.starts_with("kielbox-a.png-1-"));
        }
    }

    #[test]
    fn server_origin_rules() {
        assert_eq!(server_origin(" https://p.example.com/ ").unwrap(), "https://p.example.com");
        assert_eq!(server_origin("http://10.0.0.2:2283").unwrap(), "http://10.0.0.2:2283");
        assert_eq!(server_origin("https://p.example.com:443").unwrap(), "https://p.example.com");
        for bad in
            ["", "p.example.com", "ftp://p", "https://p/immich", "https://p/?a=1", "https://u:p@h"]
        {
            assert!(server_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn messages_and_redaction() {
        assert_eq!(
            server_message(r#"{"message":"Invalid share key"}"#).as_deref(),
            Some("Invalid share key")
        );
        assert_eq!(server_message(r#"{"message":["a","b"]}"#).as_deref(), Some("a; b"));
        assert_eq!(server_message("<html>"), None);
        assert_eq!(redact("x sec/ret y sec%2Fret", "sec/ret"), "x <redacted> y <redacted>");
        assert_eq!(redact("abc", ""), "abc");
        assert_eq!(format!("{:?}", Credential::Key("s3cr3t".into())), "Key(<redacted>)");
        let l = ShareLink::parse("https://h/share/s3cr3t").unwrap();
        assert!(!format!("{l:?}").contains("s3cr3t"));
    }

    #[test]
    fn version_parsing() {
        let v: Value = serde_json::from_str(r#"{"major":1,"minor":106,"patch":4}"#).unwrap();
        assert_eq!(parse_version(&v), Some((1, 106, 4)));
        assert!((1, 105, 9) < MIN_SERVER_VERSION && (2, 0, 0) > MIN_SERVER_VERSION);
        assert_eq!(parse_version(&serde_json::json!({"version":"1"})), None);
    }
}
