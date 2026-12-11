//! Uploaders for ssx.
//!
//! * [`Uploader`] / [`UrlShortener`]: the object-safe async traits every destination
//!   implements; [`UploadContext`] carries progress, cancellation, the shared HTTP client and
//!   the secret store.
//! * [`RetryingUploader`]: backoff + jitter + `Retry-After` around any uploader.
//! * `sxcu` (feature): ShareX `.sxcu` custom uploaders, template language included.
//! * [`immich`]: Immich through a shared link with upload permission.
//! * [`imgur`], `s3` (feature, with in-crate `sigv4`), [`http_uploader`], [`shorten`],
//!   [`local`]: built-in destinations.
//! * `oauth` (feature): loopback + PKCE OAuth2 helper.
//!
//! * `sftp` (feature): SFTP over pure-Rust SSH with host-key pinning; `ftp` (feature): FTP and
//!   FTPS (explicit or implicit TLS). Both share [`remote`] (paths, URL templates).
#![forbid(unsafe_code)]

pub mod body;
#[cfg(feature = "ftp")]
pub mod ftp;
pub mod context;
pub mod error;
pub mod http;
pub mod http_uploader;
pub mod imgur;
pub mod immich;
pub mod local;
pub mod multipart;
pub mod nameparser;
#[cfg(feature = "oauth")]
pub mod oauth;
pub mod progress;
pub mod proxy;
pub mod remote;
pub mod retry;
#[cfg(feature = "s3")]
pub mod s3;
pub mod secrets;
#[cfg(feature = "sftp")]
pub mod sftp;
pub mod shorten;
#[cfg(feature = "s3")]
pub mod sigv4;
#[cfg(feature = "sxcu")]
pub mod sxcu;
pub mod types;
pub mod util;

pub use context::UploadContext;
pub use error::UploadError;
pub use http::{RAW_RESPONSE_LIMIT, build_http_client, build_http_client_with};
pub use proxy::{ProxyConfig, ProxyMode, ResolvedProxy};
pub use progress::{NullProgress, ProgressSink, ThrottledProgress};
pub use retry::{Jitter, RetryPolicy, RetryingUploader};
pub use secrets::{InMemorySecretStore, SecretError, SecretStore};
pub use shorten::ShorteningUploader;
pub use types::{
    CheckReport, Delivery, UploadKind, UploadRequest, UploadResult, UploadSource, Uploader, UrlShortener,
};
