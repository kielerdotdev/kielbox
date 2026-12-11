//! FTP and FTPS destination (`suppaftp` on tokio, rustls with the ring provider).
//!
//! * **TLS.** [`FtpTls::Explicit`] (the default: `AUTH TLS` on the normal port, then
//!   `PBSZ 0` / `PROT P` so the data connections are encrypted too), [`FtpTls::Implicit`]
//!   (TLS from the first byte, port 990) or [`FtpTls::None`] (plain FTP: the password crosses
//!   the network in clear text). Certificates are checked with the platform verifier, as for
//!   HTTPS; data connections reuse the control connection's TLS session where the server
//!   offers resumption, which servers such as vsftpd with `require_ssl_reuse` demand.
//! * **Data connections.** Passive (`PASV`, with the server's advertised address replaced by
//!   the control connection's when it is a private one behind NAT) or active (`PORT`).
//!   Transfers are binary.
//! * **Paths.** [`RemotePath`]; with [`FtpConfig::create_dirs`] every component is created
//!   (`MKD`, failures ignored) before changing into the directory, which then must succeed.
//!   An existing file is replaced (`STOR`).
//! * **Errors.** Not reaching the server is [`UploadError::Connect`]; 4xx replies and lost
//!   connections are [`UploadError::Network`]; a refused login (530) is
//!   [`UploadError::Auth`]; TLS failures and other 5xx replies are [`UploadError::Config`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Local;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode};

use crate::context::UploadContext;
use crate::error::UploadError;
use crate::nameparser::NameParser;
use crate::remote::{RemotePath, copy_payload, fallback_url, public_url};
use crate::types::{Delivery, UploadKind, UploadRequest, UploadResult, Uploader};

/// How (and whether) the connection is encrypted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FtpTls {
    /// Plain FTP.
    None,
    /// FTPS with `AUTH TLS` (RFC 4217).
    #[default]
    Explicit,
    /// FTPS with TLS from the start (port 990).
    Implicit,
}

impl FtpTls {
    /// The usual port.
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Implicit => 990,
            Self::None | Self::Explicit => 21,
        }
    }

    fn scheme(self) -> &'static str {
        match self {
            Self::None => "ftp",
            Self::Explicit | Self::Implicit => "ftps",
        }
    }
}

/// Configuration of an [`FtpUploader`]. The password is a key *name* in the
/// [`crate::SecretStore`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtpConfig {
    /// Display name.
    pub name: String,
    /// Server host name or address.
    pub host: String,
    /// Server port; `None` is the usual one for [`FtpConfig::tls`].
    pub port: Option<u16>,
    /// Login name (`anonymous` when empty).
    pub username: String,
    /// Secret holding the password; `None` sends an empty password.
    pub password_key: Option<String>,
    /// Encryption.
    pub tls: FtpTls,
    /// Passive (default) or active data connections.
    pub passive: bool,
    /// Remote directory; `%` codes allowed; empty is the login directory.
    pub remote_dir: String,
    /// Create missing directories.
    pub create_dirs: bool,
    /// Result URL template; `None` reports an `ftp://` URL.
    pub public_url_template: Option<String>,
    /// Limit for connecting, the greeting, TLS and login.
    pub connect_timeout: Duration,
}

impl FtpConfig {
    /// A configuration with defaults: explicit TLS, passive mode, login directory, create
    /// directories.
    pub fn new(
        name: impl Into<String>,
        host: impl Into<String>,
        username: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: None,
            username: username.into(),
            password_key: None,
            tls: FtpTls::Explicit,
            passive: true,
            remote_dir: String::new(),
            create_dirs: true,
            public_url_template: None,
            connect_timeout: Duration::from_secs(20),
        }
    }

    /// The port in use.
    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or_else(|| self.tls.default_port())
    }
}

/// Uploads over FTP or FTPS. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct FtpUploader {
    cfg: FtpConfig,
}

impl FtpUploader {
    /// Validates `cfg` (no network I/O).
    pub fn new(cfg: FtpConfig) -> Result<Self, UploadError> {
        if cfg.host.trim().is_empty() {
            return Err(UploadError::config("FTP needs a host"));
        }
        if cfg.host.contains(['/', ' ']) || cfg.host.contains("://") {
            return Err(UploadError::config(format!(
                "host {:?} must be a host name or address, not a URL",
                cfg.host
            )));
        }
        if cfg.port == Some(0) {
            return Err(UploadError::config("port 0 is not valid"));
        }
        RemotePath::build(&cfg.remote_dir, "x", &NameParser::default())?;
        Ok(Self { cfg })
    }

    /// The configuration.
    pub fn config(&self) -> &FtpConfig {
        &self.cfg
    }

    fn connector() -> Result<AsyncRustlsConnector, UploadError> {
        let tls = crate::http::tls_client_config()?;
        Ok(AsyncRustlsConnector::from(
            tokio_rustls::TlsConnector::from(Arc::new(tls)),
        ))
    }

    /// TCP, greeting, TLS and login.
    async fn open(&self, password: &str) -> Result<AsyncRustlsFtpStream, UploadError> {
        let port = self.cfg.effective_port();
        let where_ = format!("{}:{port}", self.cfg.host);
        let socket = tokio::net::TcpStream::connect((self.cfg.host.as_str(), port))
            .await
            .map_err(|e| UploadError::Connect {
                message: format!("cannot connect to {where_}: {e}"),
            })?;
        let _ = socket.set_nodelay(true);
        let domain = self.cfg.host.trim_start_matches('[').trim_end_matches(']');
        let greeting = |e: FtpError| match e {
            FtpError::SecureError(m) => tls_error(&where_, &m),
            other => UploadError::Connect {
                message: format!("{where_} did not greet: {other}"),
            },
        };
        let mut ftp =
            match self.cfg.tls {
                FtpTls::Implicit => AsyncRustlsFtpStream::connect_secure_implicit_with_stream(
                    socket,
                    Self::connector()?,
                    domain,
                )
                .await
                .map_err(greeting)?,
                FtpTls::None | FtpTls::Explicit => {
                    let plain = AsyncRustlsFtpStream::connect_with_stream(socket)
                        .await
                        .map_err(greeting)?;
                    if self.cfg.tls == FtpTls::Explicit {
                        plain.into_secure(Self::connector()?, domain).await.map_err(|e| match e {
                        FtpError::SecureError(m) => tls_error(&where_, &m),
                        FtpError::UnexpectedResponse(r) if r.status.code() >= 500 => {
                            UploadError::config(format!(
                                "{where_} does not offer FTPS with AUTH TLS ({}); use tls = \
                                 \"implicit\" if it listens for TLS on port 990, or tls = \"none\" \
                                 to send the password unencrypted",
                                reply_text(&r)
                            ))
                        }
                        other => ftp_err(&where_, other),
                    })?
                    } else {
                        plain
                    }
                }
            };
        let user = if self.cfg.username.trim().is_empty() {
            "anonymous"
        } else {
            &self.cfg.username
        };
        ftp.login(user, password).await.map_err(|e| match e {
            FtpError::UnexpectedResponse(r) if matches!(r.status.code(), 530 | 331 | 332) => {
                UploadError::Auth {
                    message: format!(
                        "{} refused the login of {user:?} ({})",
                        self.cfg.host,
                        reply_text(&r)
                    ),
                }
            }
            other => ftp_err("logging in", other),
        })?;
        Ok(ftp)
    }

    async fn transfer(
        &self,
        req: &UploadRequest,
        ctx: &UploadContext,
        names: &NameParser,
    ) -> Result<UploadResult, UploadError> {
        let path = RemotePath::build(&self.cfg.remote_dir, &req.resolved_filename(), names)?;
        let total = req.payload_len().await?;
        let password = match &self.cfg.password_key {
            Some(k) => ctx.require_secret(k)?,
            None => String::new(),
        };
        let mut ftp =
            match tokio::time::timeout(self.cfg.connect_timeout, self.open(&password)).await {
                Ok(r) => r?,
                Err(_) => {
                    return Err(UploadError::Connect {
                        message: format!(
                            "no FTP session with {}:{} within {} s",
                            self.cfg.host,
                            self.cfg.effective_port(),
                            self.cfg.connect_timeout.as_secs()
                        ),
                    });
                }
            };
        ftp.transfer_type(FileType::Binary)
            .await
            .map_err(|e| ftp_err("switching to binary mode", e))?;
        if self.cfg.passive {
            ftp.set_mode(Mode::Passive);
            ftp.set_passive_nat_workaround(true);
        } else {
            ftp = ftp.active_mode(Duration::from_secs(30));
        }

        if self.cfg.create_dirs {
            for dir in path.dir_prefixes() {
                // Fails when it exists (or cannot be made); the CWD below tells which.
                let _ = ftp.mkdir(&dir).await;
            }
        }
        let dir = path.dir();
        if !dir.is_empty() {
            ftp.cwd(&dir).await.map_err(|e| match e {
                FtpError::UnexpectedResponse(r) if r.status.code() >= 500 => {
                    UploadError::config(format!(
                        "cannot change into the remote directory {dir:?} ({}){}",
                        reply_text(&r),
                        if self.cfg.create_dirs {
                            ""
                        } else {
                            "; enable create_dirs or create it"
                        }
                    ))
                }
                other => ftp_err(&format!("changing into {dir}"), other),
            })?;
        }
        let full = path.full();
        let mut stream = ftp
            .put_with_stream(&path.file)
            .await
            .map_err(|e| ftp_err(&format!("starting the upload of {full}"), e))?;
        let write_err = |e: std::io::Error| UploadError::Network {
            message: format!("sending {full} failed: {e}"),
            timed_out: e.kind() == std::io::ErrorKind::TimedOut,
        };
        let sent = copy_payload(req, &mut stream, total, ctx, write_err).await?;
        // 226: the server has the whole file.
        stream
            .finish()
            .await
            .map_err(|e| ftp_err(&format!("finishing {full}"), e))?;
        let _ = ftp.quit().await;

        let url = match &self.cfg.public_url_template {
            Some(t) => public_url(t, &path, names),
            None => fallback_url(
                self.cfg.tls.scheme(),
                &self.cfg.host,
                self.cfg.effective_port(),
                self.cfg.tls.default_port(),
                &path,
            ),
        };
        let mut extra = std::collections::BTreeMap::new();
        extra.insert("remote_path".to_owned(), full);
        extra.insert("bytes".to_owned(), sent.to_string());
        Ok(UploadResult {
            url,
            delivery: Delivery::Remote,
            stored_url: None,
            thumbnail_url: None,
            deletion_url: None,
            raw_response: String::new(),
            uploader_name: self.cfg.name.clone(),
            extra,
        })
    }
}

fn reply_text(r: &suppaftp::types::Response) -> String {
    let body = String::from_utf8_lossy(&r.body);
    let body = body.trim();
    if body.is_empty() {
        r.status.code().to_string()
    } else {
        body.chars().take(200).collect()
    }
}

fn tls_error(where_: &str, message: &str) -> UploadError {
    UploadError::config(format!("TLS with {where_} failed: {message}"))
}

fn ftp_err(what: &str, e: FtpError) -> UploadError {
    match e {
        FtpError::ConnectionError(io) => UploadError::Network {
            message: format!("{what}: {io}"),
            timed_out: io.kind() == std::io::ErrorKind::TimedOut,
        },
        FtpError::UnexpectedResponse(r) if (400..500).contains(&r.status.code()) => {
            UploadError::Network {
                message: format!("{what}: {}", reply_text(&r)),
                timed_out: false,
            }
        }
        FtpError::UnexpectedResponse(r) if r.status.code() == 530 => UploadError::Auth {
            message: format!("{what}: {}", reply_text(&r)),
        },
        FtpError::UnexpectedResponse(r) => {
            UploadError::config(format!("{what}: the server refused ({})", reply_text(&r)))
        }
        FtpError::SecureError(m) => tls_error(what, &m),
        other => UploadError::invalid_response(format!("{what}: {other}")),
    }
}

#[async_trait]
impl Uploader for FtpUploader {
    fn name(&self) -> &str {
        &self.cfg.name
    }

    fn supports(&self, kind: UploadKind) -> bool {
        !matches!(kind, UploadKind::Url)
    }

    async fn upload(
        &self,
        req: &UploadRequest,
        ctx: &UploadContext,
    ) -> Result<UploadResult, UploadError> {
        ctx.check_cancelled()?;
        let names = NameParser {
            now: Some(Local::now().fixed_offset()),
            ..NameParser::default()
        };
        tokio::select! {
            biased;
            () = ctx.cancel.cancelled() => Err(UploadError::Cancelled),
            r = self.transfer(req, ctx, &names) => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_and_ports() {
        let c = FtpConfig::new("f", "ftp.example.com", "me");
        assert_eq!(c.effective_port(), 21);
        assert_eq!(
            FtpConfig {
                tls: FtpTls::Implicit,
                ..c.clone()
            }
            .effective_port(),
            990
        );
        assert_eq!(
            FtpConfig {
                port: Some(2121),
                ..c.clone()
            }
            .effective_port(),
            2121
        );
        assert!(FtpUploader::new(c.clone()).is_ok());
        assert!(
            FtpUploader::new(FtpConfig {
                username: String::new(),
                ..c.clone()
            })
            .is_ok(),
            "anonymous"
        );
        for bad in [
            FtpConfig {
                host: "ftp://h".into(),
                ..c.clone()
            },
            FtpConfig {
                host: String::new(),
                ..c.clone()
            },
            FtpConfig {
                port: Some(0),
                ..c.clone()
            },
            FtpConfig {
                remote_dir: "a/../b".into(),
                ..c.clone()
            },
        ] {
            assert!(FtpUploader::new(bad.clone()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn reply_classes_map_to_retry_semantics() {
        let reply = |code: u32, text: &str| {
            FtpError::UnexpectedResponse(suppaftp::types::Response::new(
                suppaftp::Status::from(code),
                text.as_bytes().to_vec(),
            ))
        };
        let e = ftp_err("x", reply(421, "421 too many users"));
        assert!(matches!(e, UploadError::Network { .. }) && e.is_retryable());
        let e = ftp_err("x", reply(530, "530 Login incorrect."));
        assert!(matches!(e, UploadError::Auth { .. }) && !e.is_retryable());
        let e = ftp_err("x", reply(553, "553 Could not create file."));
        assert!(
            matches!(e, UploadError::Config { .. }) && e.to_string().contains("553"),
            "{e}"
        );
        let e = ftp_err(
            "x",
            FtpError::ConnectionError(std::io::ErrorKind::ConnectionReset.into()),
        );
        assert!(matches!(e, UploadError::Network { .. }));
    }
}
