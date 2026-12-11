//! SFTP destination (`russh` + `russh-sftp`, pure Rust).
//!
//! * **Host key.** The server's key must match [`SftpConfig::host_key`] (an OpenSSH
//!   `SHA256:` fingerprint). With no pinned key the upload is refused with
//!   [`crate::remote::untrusted_host_key_message`], which carries the offered fingerprint, so
//!   the first use is an explicit "trust this key" decision; a different key is refused with
//!   a mismatch message and never offered for trust. Nothing is sent before the key check.
//! * **Authentication.** A private key file (`OpenSSH` or `PuTTY` format, optionally encrypted
//!   with a passphrase from the secret store) is tried first, then a password from the secret
//!   store. Secrets are read at upload time.
//! * **Paths.** [`RemotePath`] (`%` codes in the remote directory, `..` refused); missing
//!   directories are created when [`SftpConfig::create_dirs`] is set. An existing file of the
//!   same name is replaced, which also makes a retry after a dropped connection safe.
//! * **Errors.** Failing to reach the server (TCP connect, timeout, the handshake) is
//!   [`UploadError::Connect`] and retried; a connection lost during the transfer is
//!   [`UploadError::Network`]; host-key and login failures are [`UploadError::Auth`]; a
//!   server refusing a path is [`UploadError::Config`]. Proxy settings do not apply (they are
//!   HTTP proxies).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Local;
use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::io::AsyncWriteExt as _;

use crate::context::UploadContext;
use crate::error::UploadError;
use crate::nameparser::NameParser;
use crate::remote::{
    RemotePath, copy_payload, fallback_url, host_key_mismatch_message, is_valid_fingerprint,
    normalize_fingerprint, public_url, untrusted_host_key_message,
};
use crate::types::{Delivery, UploadKind, UploadRequest, UploadResult, Uploader};

/// The default SSH port.
pub const DEFAULT_PORT: u16 = 22;

/// Configuration of an [`SftpUploader`]. Secrets are key *names* in the
/// [`crate::SecretStore`], never values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SftpConfig {
    /// Display name.
    pub name: String,
    /// Server host name or address.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Login name.
    pub username: String,
    /// Secret holding the password.
    pub password_key: Option<String>,
    /// Private key file.
    pub key_file: Option<PathBuf>,
    /// Secret holding the private key's passphrase.
    pub key_password_key: Option<String>,
    /// The trusted host key (`SHA256:...`). `None` refuses every server and reports its key.
    pub host_key: Option<String>,
    /// Remote directory; `%` codes allowed; empty is the login directory.
    pub remote_dir: String,
    /// Create missing directories.
    pub create_dirs: bool,
    /// Result URL template (`https://example.com/shots/{filename}`); `None` reports an
    /// `sftp://` URL.
    pub public_url_template: Option<String>,
    /// Limit for the TCP connection and the SSH handshake.
    pub connect_timeout: Duration,
}

impl SftpConfig {
    /// A configuration with defaults: port 22, login directory, create directories.
    pub fn new(
        name: impl Into<String>,
        host: impl Into<String>,
        username: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            host: host.into(),
            port: DEFAULT_PORT,
            username: username.into(),
            password_key: None,
            key_file: None,
            key_password_key: None,
            host_key: None,
            remote_dir: String::new(),
            create_dirs: true,
            public_url_template: None,
            connect_timeout: Duration::from_secs(20),
        }
    }
}

/// Uploads over SFTP. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct SftpUploader {
    cfg: SftpConfig,
}

impl SftpUploader {
    /// Validates `cfg` (no network I/O).
    pub fn new(cfg: SftpConfig) -> Result<Self, UploadError> {
        if cfg.host.trim().is_empty() {
            return Err(UploadError::config("SFTP needs a host"));
        }
        if cfg.host.contains(['/', ' ']) || cfg.host.contains("://") {
            return Err(UploadError::config(format!(
                "host {:?} must be a host name or address, not a URL",
                cfg.host
            )));
        }
        if cfg.port == 0 {
            return Err(UploadError::config("port 0 is not valid"));
        }
        if cfg.username.trim().is_empty() {
            return Err(UploadError::config("SFTP needs a user name"));
        }
        if cfg.password_key.is_none() && cfg.key_file.is_none() {
            return Err(UploadError::config(
                "SFTP needs a password or a private key file (or both)",
            ));
        }
        if cfg.key_password_key.is_some() && cfg.key_file.is_none() {
            return Err(UploadError::config(
                "a key passphrase needs a private key file",
            ));
        }
        if let Some(fp) = &cfg.host_key
            && !is_valid_fingerprint(fp)
        {
            return Err(UploadError::config(format!(
                "host_key {fp:?} is not an OpenSSH SHA256 fingerprint (SHA256: and 43 base64 \
                 characters, as printed by `ssh-keygen -lf`)"
            )));
        }
        // Catch `..` and the like now; codes are expanded again at upload time.
        RemotePath::build(&cfg.remote_dir, "x", &NameParser::default())?;
        Ok(Self { cfg })
    }

    /// The configuration.
    pub fn config(&self) -> &SftpConfig {
        &self.cfg
    }
}

/// What the key check saw, kept for the error message.
#[derive(Debug, Clone)]
struct SeenKey {
    algorithm: String,
    fingerprint: String,
}

struct KeyCheck {
    expected: Option<String>,
    seen: Arc<Mutex<Option<SeenKey>>>,
}

// The trait's methods return futures; this one has nothing to await.
#[allow(clippy::unused_async_trait_impl)]
impl client::Handler for KeyCheck {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let data = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.key_data().clone(),
            PublicKeyOrCertificate::Certificate(c) => c.public_key().clone(),
        };
        let fingerprint = data.fingerprint(HashAlg::Sha256).to_string();
        let algorithm = data.algorithm().as_str().to_owned();
        let ok = self
            .expected
            .as_deref()
            .is_some_and(|e| normalize_fingerprint(e) == normalize_fingerprint(&fingerprint));
        *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(SeenKey {
            algorithm,
            fingerprint,
        });
        Ok(ok)
    }
}

struct Credentials {
    password: Option<String>,
    key: Option<russh::keys::PrivateKey>,
}

impl SftpUploader {
    fn credentials(&self, ctx: &UploadContext) -> Result<Credentials, UploadError> {
        let password = self
            .cfg
            .password_key
            .as_deref()
            .map(|k| ctx.require_secret(k))
            .transpose()?;
        let key = match &self.cfg.key_file {
            None => None,
            Some(path) => {
                let passphrase = self
                    .cfg
                    .key_password_key
                    .as_deref()
                    .map(|k| ctx.require_secret(k))
                    .transpose()?;
                let text = std::fs::read_to_string(path).map_err(|e| UploadError::Auth {
                    message: format!("cannot read the private key file {}: {e}", path.display()),
                })?;
                Some(
                    russh::keys::decode_secret_key(&text, passphrase.as_deref()).map_err(|e| {
                        UploadError::Auth {
                            message: format!(
                                "cannot use the private key {}: {e}{}",
                                path.display(),
                                if passphrase.is_none() {
                                    " (if it is encrypted, set its passphrase)"
                                } else {
                                    ""
                                }
                            ),
                        }
                    })?,
                )
            }
        };
        Ok(Credentials { password, key })
    }

    fn host_key_error(&self, seen: Option<SeenKey>) -> UploadError {
        let Some(seen) = seen else {
            return UploadError::Auth {
                message: "the server's host key was rejected".to_owned(),
            };
        };
        let message = match &self.cfg.host_key {
            None => untrusted_host_key_message(
                &self.cfg.host,
                self.cfg.port,
                &seen.algorithm,
                &seen.fingerprint,
            ),
            Some(expected) => host_key_mismatch_message(
                &self.cfg.host,
                self.cfg.port,
                &seen.algorithm,
                expected,
                &seen.fingerprint,
            ),
        };
        UploadError::Auth { message }
    }

    async fn connect(&self) -> Result<client::Handle<KeyCheck>, UploadError> {
        let addr = (self.cfg.host.as_str(), self.cfg.port);
        let where_ = format!("{}:{}", self.cfg.host, self.cfg.port);
        let seen = Arc::new(Mutex::new(None));
        let handler = KeyCheck {
            expected: self.cfg.host_key.clone(),
            seen: seen.clone(),
        };
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(Duration::from_secs(120)),
            keepalive_interval: Some(Duration::from_secs(30)),
            ..client::Config::default()
        });
        let handshake = async {
            let socket =
                tokio::net::TcpStream::connect(addr)
                    .await
                    .map_err(|e| UploadError::Connect {
                        message: format!("cannot connect to {where_}: {e}"),
                    })?;
            let _ = socket.set_nodelay(true);
            client::connect_stream(config, socket, handler)
                .await
                .map_err(|e| match e {
                    russh::Error::UnknownKey => self
                        .host_key_error(seen.lock().unwrap_or_else(PoisonError::into_inner).take()),
                    russh::Error::NoCommonAlgo { .. } | russh::Error::Version => {
                        UploadError::config(format!(
                            "{where_} does not speak a compatible SSH version or algorithm: {e}"
                        ))
                    }
                    other => UploadError::Connect {
                        message: format!("SSH handshake with {where_} failed: {other}"),
                    },
                })
        };
        match tokio::time::timeout(self.cfg.connect_timeout, handshake).await {
            Ok(r) => r,
            Err(_) => Err(UploadError::Connect {
                message: format!(
                    "no SSH connection to {where_} within {} s",
                    self.cfg.connect_timeout.as_secs()
                ),
            }),
        }
    }

    async fn authenticate(
        &self,
        session: &mut client::Handle<KeyCheck>,
        creds: Credentials,
    ) -> Result<(), UploadError> {
        let user = self.cfg.username.clone();
        let mut tried = Vec::new();
        if let Some(key) = creds.key {
            let hash = if key.algorithm().is_rsa() {
                session
                    .best_supported_rsa_hash()
                    .await
                    .map_err(lost)
                    .ok()
                    .flatten()
                    .flatten()
            } else {
                None
            };
            let r = session
                .authenticate_publickey(
                    user.clone(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .map_err(lost)?;
            if r.success() {
                return Ok(());
            }
            tried.push("the private key");
        }
        if let Some(pw) = creds.password {
            let r = session
                .authenticate_password(user, pw)
                .await
                .map_err(lost)?;
            if r.success() {
                return Ok(());
            }
            tried.push("the password");
        }
        Err(UploadError::Auth {
            message: format!(
                "{} refused {} for user {:?}",
                self.cfg.host,
                tried.join(" and "),
                self.cfg.username
            ),
        })
    }

    async fn transfer(
        &self,
        req: &UploadRequest,
        ctx: &UploadContext,
        names: &NameParser,
    ) -> Result<UploadResult, UploadError> {
        let path = RemotePath::build(&self.cfg.remote_dir, &req.resolved_filename(), names)?;
        let total = req.payload_len().await?;
        let creds = self.credentials(ctx)?;
        let mut session = self.connect().await?;
        self.authenticate(&mut session, creds).await?;
        let channel = session.channel_open_session().await.map_err(lost)?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(lost)?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| sftp_err("starting SFTP", &e))?;

        if self.cfg.create_dirs {
            for dir in path.dir_prefixes() {
                ensure_dir(&sftp, &dir).await?;
            }
        }
        let full = path.full();
        let mut file = sftp
            .open_with_flags(
                full.clone(),
                OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
            )
            .await
            .map_err(|e| match &e {
                russh_sftp::client::error::Error::Status(s)
                    if s.status_code == StatusCode::NoSuchFile =>
                {
                    UploadError::config(format!(
                        "the remote directory {:?} does not exist{}",
                        path.dir(),
                        if self.cfg.create_dirs {
                            ""
                        } else {
                            "; enable create_dirs or create it"
                        }
                    ))
                }
                _ => sftp_err(&format!("opening {full}"), &e),
            })?;
        let write_err = |e: std::io::Error| UploadError::Network {
            message: format!("writing {full} failed: {e}"),
            timed_out: e.kind() == std::io::ErrorKind::TimedOut,
        };
        let sent = copy_payload(req, &mut file, total, ctx, write_err).await?;
        // Closing the handle is when the server confirms the data.
        file.shutdown().await.map_err(|e| UploadError::Network {
            message: format!("finishing {full} failed: {e}"),
            timed_out: false,
        })?;
        let _ = sftp.close().await;
        let _ = session
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;

        let url = match &self.cfg.public_url_template {
            Some(t) => public_url(t, &path, names),
            None => fallback_url("sftp", &self.cfg.host, self.cfg.port, DEFAULT_PORT, &path),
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

/// Creates `dir` unless it exists (tolerating a concurrent creation).
async fn ensure_dir(sftp: &SftpSession, dir: &str) -> Result<(), UploadError> {
    if let Ok(m) = sftp.metadata(dir.to_owned()).await {
        return if m.is_dir() {
            Ok(())
        } else {
            Err(UploadError::config(format!(
                "{dir} exists on the server but is not a directory"
            )))
        };
    }
    match sftp.create_dir(dir.to_owned()).await {
        Ok(()) => Ok(()),
        Err(e) => match sftp.metadata(dir.to_owned()).await {
            Ok(m) if m.is_dir() => Ok(()),
            _ => Err(sftp_err(&format!("creating the directory {dir}"), &e)),
        },
    }
}

/// An SSH-level failure after the handshake: the connection is gone.
fn lost(e: russh::Error) -> UploadError {
    UploadError::Network {
        message: format!("SSH connection failed: {e}"),
        timed_out: false,
    }
}

fn sftp_err(what: &str, e: &russh_sftp::client::error::Error) -> UploadError {
    use russh_sftp::client::error::Error as E;
    match e {
        E::Status(s) => match s.status_code {
            StatusCode::PermissionDenied => UploadError::config(format!(
                "{what}: the server denied permission; check the remote directory and the \
                 account's rights"
            )),
            StatusCode::NoConnection | StatusCode::ConnectionLost => UploadError::Network {
                message: format!("{what}: connection lost"),
                timed_out: false,
            },
            code => {
                let detail = if s.error_message.trim().is_empty() {
                    code.to_string()
                } else {
                    format!("{code}: {}", s.error_message.trim())
                };
                UploadError::config(format!("{what}: the server refused ({detail})"))
            }
        },
        E::Timeout => UploadError::Network {
            message: format!("{what}: timed out"),
            timed_out: true,
        },
        E::IO(m) => UploadError::Network {
            message: format!("{what}: {m}"),
            timed_out: false,
        },
        other => UploadError::invalid_response(format!("{what}: {other}")),
    }
}

#[async_trait]
impl Uploader for SftpUploader {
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
        // One clock for the directory and the URL template.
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

    fn cfg() -> SftpConfig {
        let mut c = SftpConfig::new("box", "example.com", "me");
        c.password_key = Some("pw".into());
        c
    }

    #[test]
    fn validation() {
        assert!(SftpUploader::new(cfg()).is_ok());
        for bad in [
            SftpConfig {
                host: String::new(),
                ..cfg()
            },
            SftpConfig {
                host: "sftp://example.com".into(),
                ..cfg()
            },
            SftpConfig { port: 0, ..cfg() },
            SftpConfig {
                username: " ".into(),
                ..cfg()
            },
            SftpConfig {
                password_key: None,
                ..cfg()
            },
            SftpConfig {
                key_password_key: Some("k".into()),
                ..cfg()
            },
            SftpConfig {
                host_key: Some("MD5:12:34".into()),
                ..cfg()
            },
            SftpConfig {
                remote_dir: "/srv/../etc".into(),
                ..cfg()
            },
        ] {
            assert!(SftpUploader::new(bad.clone()).is_err(), "{bad:?}");
        }
        let ok = SftpConfig {
            password_key: None,
            key_file: Some("/home/me/.ssh/id_ed25519".into()),
            host_key: Some("SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into()),
            ..cfg()
        };
        assert!(SftpUploader::new(ok).is_ok());
    }

    #[test]
    fn everything_but_urls_is_supported() {
        let u = SftpUploader::new(cfg()).unwrap();
        assert!(u.supports(UploadKind::Image) && u.supports(UploadKind::Video));
        assert!(u.supports(UploadKind::Text) && u.supports(UploadKind::File));
        assert!(!u.supports(UploadKind::Url));
    }

    #[test]
    fn host_key_errors_offer_trust_only_without_a_pinned_key() {
        let seen = SeenKey {
            algorithm: "ssh-ed25519".into(),
            fingerprint: "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into(),
        };
        let u = SftpUploader::new(cfg()).unwrap();
        let e = u.host_key_error(Some(seen.clone()));
        assert!(matches!(e, UploadError::Auth { .. }) && !e.is_retryable());
        assert_eq!(
            crate::remote::untrusted_host_key(&e.to_string()),
            Some(seen.fingerprint.clone())
        );
        let pinned = SftpUploader::new(SftpConfig {
            host_key: Some("SHA256:AAAAg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".into()),
            ..cfg()
        })
        .unwrap();
        let e = pinned.host_key_error(Some(seen));
        assert!(e.to_string().contains("CHANGED"), "{e}");
        assert_eq!(crate::remote::untrusted_host_key(&e.to_string()), None);
    }
}
