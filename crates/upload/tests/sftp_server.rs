//! The SFTP uploader against an in-process SSH server (russh's server half and russh-sftp's
//! server handler over a temporary directory). No network beyond loopback.
#![cfg(feature = "sftp")]
// The server traits return futures; most of these handlers have nothing to await.
#![allow(clippy::unused_async_trait_impl)]

mod common;

use std::collections::HashMap;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{Recorder, ctx};
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode,
    Version,
};
use tokio::sync::Mutex;
use upload::sftp::{SftpConfig, SftpUploader};
use upload::{
    InMemorySecretStore, SecretStore, UploadContext, UploadError, UploadKind, UploadRequest,
    Uploader, remote,
};

const HOST_KEY: &str = include_str!("fixtures/ssh/host_ed25519");
/// `ssh-keygen -lf fixtures/ssh/host_ed25519`.
const HOST_FP: &str = "SHA256:v8CXgiIBHmA+JTRdwNQKALS+3b5DF/fFfOyfetiNmcg";
const CLIENT_PUB: &str = include_str!("fixtures/ssh/client_ed25519.pub");
const PASSWORD: &str = "s3cret pass";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ssh")
        .join(name)
}

// ---------------------------------------------------------------- server

#[derive(Clone)]
struct Server {
    root: PathBuf,
    client_key: russh::keys::PublicKey,
}

struct Conn {
    srv: Server,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl russh::server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if user == "me" && password == PASSWORD {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let ok = user == "me" && key.public_key.key_data() == self.srv.client_key.key_data();
        Ok(if ok { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let channel = self.channels.lock().await.remove(&channel_id);
        match channel {
            Some(channel) if name == "sftp" => {
                session.channel_success(channel_id)?;
                let fs = Fs {
                    root: self.srv.root.clone(),
                    open: HashMap::new(),
                    next: 0,
                };
                russh_sftp::server::run(channel.into_stream(), fs).await;
            }
            _ => session.channel_failure(channel_id)?,
        }
        Ok(())
    }
}

/// A tiny SFTP file system: `/x` is `<root>/x`, relative paths are under `<root>/home/me`.
/// Writing below `/readonly` is refused with "permission denied".
struct Fs {
    root: PathBuf,
    open: HashMap<String, std::fs::File>,
    next: u32,
}

impl Fs {
    fn local(&self, path: &SftpString) -> PathBuf {
        let p = path.as_str();
        match p.strip_prefix('/') {
            Some(abs) => self.root.join(abs),
            None => self.root.join("home/me").join(p),
        }
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en".into(),
        }
    }
}

impl russh_sftp::server::Handler for Fs {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _v: u32, _e: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, _path: SftpString) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![russh_sftp::protocol::File::dummy("/home/me")],
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let meta = std::fs::metadata(self.local(&path)).map_err(|_| StatusCode::NoSuchFile)?;
        let mut attrs = FileAttributes {
            size: Some(meta.len()),
            ..FileAttributes::default()
        };
        if meta.is_dir() {
            attrs.set_dir(true);
        } else {
            attrs.set_regular(true);
        }
        Ok(Attrs { id, attrs })
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _a: FileAttributes,
    ) -> Result<Status, Self::Error> {
        if path.starts_with("/readonly") {
            return Err(StatusCode::PermissionDenied);
        }
        std::fs::create_dir(self.local(&path)).map_err(|_| StatusCode::Failure)?;
        Ok(Self::ok(id))
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if filename.starts_with("/readonly") {
            return Err(StatusCode::PermissionDenied);
        }
        let local = self.local(&filename);
        if !local.parent().is_some_and(Path::is_dir) {
            return Err(StatusCode::NoSuchFile);
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(flags.contains(OpenFlags::CREATE))
            .truncate(flags.contains(OpenFlags::TRUNCATE))
            .open(local)
            .map_err(|_| StatusCode::Failure)?;
        self.next += 1;
        let handle = self.next.to_string();
        self.open.insert(handle.clone(), file);
        Ok(Handle {
            id,
            handle: SftpHandle::from(handle),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let key = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let f = self.open.get_mut(&key).ok_or(StatusCode::Failure)?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|_| StatusCode::Failure)?;
        f.write_all(&data).map_err(|_| StatusCode::Failure)?;
        Ok(Self::ok(id))
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.open
            .remove(&*String::from_utf8_lossy(handle.as_bytes()));
        Ok(Self::ok(id))
    }
}

/// Starts the server on loopback; returns its port. The server lives as long as the runtime.
async fn start(root: &Path) -> u16 {
    std::fs::create_dir_all(root.join("home/me")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let config = Arc::new(russh::server::Config {
        keys: vec![PrivateKey::from_openssh(HOST_KEY).unwrap()],
        auth_rejection_time: Duration::from_millis(1),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..russh::server::Config::default()
    });
    let srv = Server {
        root: root.to_path_buf(),
        client_key: russh::keys::PublicKey::from_openssh(CLIENT_PUB.trim()).unwrap(),
    };
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let conn = Conn {
                srv: srv.clone(),
                channels: Arc::default(),
            };
            let config = config.clone();
            tokio::spawn(async move {
                if let Ok(running) = russh::server::run_stream(config, socket, conn).await {
                    let _ = running.await;
                }
            });
        }
    });
    port
}

// ---------------------------------------------------------------- helpers

fn secrets() -> Arc<dyn SecretStore> {
    let s = InMemorySecretStore::new();
    s.set("pw", PASSWORD).unwrap();
    s.set("wrong", "nope").unwrap();
    s.set("pass", "correct horse").unwrap();
    Arc::new(s)
}

fn context() -> UploadContext {
    ctx().with_secrets(secrets())
}

fn config(port: u16) -> SftpConfig {
    let mut c = SftpConfig::new("box", "127.0.0.1", "me");
    c.port = port;
    c.password_key = Some("pw".into());
    c.host_key = Some(HOST_FP.into());
    c.connect_timeout = Duration::from_secs(10);
    c
}

fn up(c: SftpConfig) -> SftpUploader {
    SftpUploader::new(c).expect("valid config")
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

// ---------------------------------------------------------------- tests

#[tokio::test]
async fn uploads_with_a_password_creates_directories_and_builds_the_url() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.remote_dir = "/srv/shots/%y".into();
    c.public_url_template = Some("https://example.com/shots/%y/{filename}".into());
    let data = payload(200_000);
    let rec = Recorder::new();
    let cx = context().with_progress(rec.clone());
    let res = up(c)
        .upload(
            &UploadRequest::from_bytes(data.clone(), "my shot.png", UploadKind::Image),
            &cx,
        )
        .await
        .expect("upload");
    let year = chrono::Local::now().format("%Y").to_string();
    assert_eq!(
        res.url,
        format!("https://example.com/shots/{year}/my%20shot.png")
    );
    assert_eq!(res.delivery, upload::Delivery::Remote);
    assert_eq!(
        res.extra["remote_path"],
        format!("/srv/shots/{year}/my shot.png")
    );
    let written = std::fs::read(root.path().join(format!("srv/shots/{year}/my shot.png"))).unwrap();
    assert_eq!(written, data);
    let ev = rec.events();
    assert_eq!(ev.last(), Some(&(200_000, Some(200_000))));
    assert!(ev.len() >= 4, "progress per 64 KiB chunk: {ev:?}");
}

#[tokio::test]
async fn uploads_a_file_from_disk_with_a_key_to_the_login_directory() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let src = root.path().join("source.bin");
    std::fs::write(&src, payload(70_000)).unwrap();
    let mut c = config(port);
    c.password_key = None;
    c.key_file = Some(fixture("client_ed25519"));
    c.remote_dir = "uploads".into();
    let res = up(c)
        .upload(
            &UploadRequest::from_path(&src, UploadKind::File),
            &context(),
        )
        .await
        .expect("upload");
    assert_eq!(
        res.url,
        format!("sftp://127.0.0.1:{port}/~/uploads/source.bin")
    );
    assert_eq!(
        std::fs::read(root.path().join("home/me/uploads/source.bin")).unwrap(),
        payload(70_000)
    );
}

#[tokio::test]
async fn an_encrypted_key_needs_its_passphrase() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.password_key = None;
    c.key_file = Some(fixture("client_encrypted_ed25519"));
    let req = UploadRequest::from_bytes(payload(10), "a.png", UploadKind::Image);
    let e = up(c.clone()).upload(&req, &context()).await.unwrap_err();
    assert!(
        matches!(&e, UploadError::Auth { message } if message.contains("passphrase")),
        "{e}"
    );
    // The key itself is not the one the server accepts, so with the passphrase the server
    // refuses it; the password then succeeds.
    c.key_password_key = Some("pass".into());
    let e = up(c.clone()).upload(&req, &context()).await.unwrap_err();
    assert!(
        matches!(&e, UploadError::Auth { message } if message.contains("refused the private key")),
        "{e}"
    );
    c.password_key = Some("pw".into());
    up(c)
        .upload(&req, &context())
        .await
        .expect("falls back to the password");
}

#[tokio::test]
async fn an_unpinned_host_key_is_refused_with_its_fingerprint() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.host_key = None;
    let req = UploadRequest::from_bytes(payload(10), "a.png", UploadKind::Image);
    let e = up(c.clone()).upload(&req, &context()).await.unwrap_err();
    assert!(
        matches!(e, UploadError::Auth { .. }) && !e.is_retryable(),
        "{e:?}"
    );
    assert_eq!(
        remote::untrusted_host_key(&e.to_string()).as_deref(),
        Some(HOST_FP),
        "{e}"
    );
    assert!(
        !root.path().join("home/me/a.png").exists(),
        "nothing is written before trust"
    );

    // Trusting the reported fingerprint makes the next upload work.
    c.host_key = remote::untrusted_host_key(&e.to_string());
    up(c).upload(&req, &context()).await.expect("trusted now");
    assert!(root.path().join("home/me/a.png").exists());
}

#[tokio::test]
async fn a_changed_host_key_is_refused_and_not_offered_for_trust() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.host_key = Some("SHA256:z/a3ySyUHObETu6sBhS2YXFl0K9k9gDj3dI7M/N+iAM".into());
    let e = up(c)
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    let text = e.to_string();
    assert!(text.contains("CHANGED") && text.contains(HOST_FP), "{text}");
    assert_eq!(remote::untrusted_host_key(&text), None);
}

#[tokio::test]
async fn a_wrong_password_is_an_auth_error() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.password_key = Some("wrong".into());
    let e = up(c.clone())
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Auth { message } if message.contains("refused the password")),
        "{e}"
    );
    c.password_key = Some("missing".into());
    let e = up(c)
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Auth { message } if message.contains("not set")),
        "{e}"
    );
}

#[tokio::test]
async fn missing_and_forbidden_directories_are_configuration_errors() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let mut c = config(port);
    c.remote_dir = "/nope/deeper".into();
    c.create_dirs = false;
    let e = up(c.clone())
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Config { message } if message.contains("create_dirs")),
        "{e}"
    );
    c.remote_dir = "/readonly/x".into();
    c.create_dirs = true;
    let e = up(c)
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Config { message } if message.contains("permission")),
        "{e}"
    );
}

#[tokio::test]
async fn an_unreachable_server_is_a_retryable_connect_error() {
    // Bind and drop: nothing listens there any more.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let e = up(config(port))
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(matches!(e, UploadError::Connect { .. }), "{e:?}");
    assert!(e.is_retryable() && e.can_retry_without_idempotency());
}

#[tokio::test]
async fn a_cancelled_upload_stops() {
    let root = tempfile::tempdir().unwrap();
    let port = start(root.path()).await;
    let cx = context();
    cx.cancel.cancel();
    let e = up(config(port))
        .upload(&UploadRequest::text("hi"), &cx)
        .await
        .unwrap_err();
    assert!(e.is_cancelled());
}
