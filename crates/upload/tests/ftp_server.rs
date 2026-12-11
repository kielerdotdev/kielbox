//! The FTP uploader against a minimal in-process FTP server (plain FTP; passive and active data
//! connections). FTPS is not covered here: it would need a TLS server with a certificate the
//! platform verifier trusts. See the README for the manual check against a real server.
#![cfg(feature = "ftp")]

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{Recorder, ctx};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use upload::ftp::{FtpConfig, FtpTls, FtpUploader};
use upload::{
    InMemorySecretStore, SecretStore, UploadContext, UploadError, UploadKind, UploadRequest,
    Uploader,
};

const PASSWORD: &str = "ftp pass";

/// Commands the server received, passwords masked.
type Log = Arc<Mutex<Vec<String>>>;

/// Serves `root` on loopback: `/x` is `<root>/x`, relative paths start in `<root>/home`.
async fn start(root: &Path) -> (u16, Log) {
    std::fs::create_dir_all(root.join("home")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: Log = Arc::default();
    let (root, log2) = (root.to_path_buf(), log.clone());
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(session(socket, root.clone(), log2.clone()));
        }
    });
    (port, log)
}

enum Data {
    None,
    Passive(TcpListener),
    Active(String),
}

async fn session(socket: TcpStream, root: PathBuf, log: Log) {
    let (read, mut write) = socket.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut cwd = PathBuf::from("/home");
    let mut user = String::new();
    let mut authed = false;
    let mut data = Data::None;
    let local = |cwd: &Path, p: &str| -> (PathBuf, PathBuf) {
        let virt = if p.starts_with('/') {
            PathBuf::from(p)
        } else {
            cwd.join(p)
        };
        let rel = virt.strip_prefix("/").unwrap_or(&virt).to_path_buf();
        (virt, root.join(rel))
    };
    let _ = write.write_all(b"220 test server ready\r\n").await;
    while let Ok(Some(line)) = lines.next_line().await {
        let (cmd, arg) = line.split_once(' ').unwrap_or((line.as_str(), ""));
        let cmd = cmd.to_ascii_uppercase();
        log.lock().unwrap().push(if cmd == "PASS" {
            "PASS ***".into()
        } else {
            line.clone()
        });
        let reply: String = match cmd.as_str() {
            "USER" => {
                user = arg.to_owned();
                "331 password please".into()
            }
            "PASS" => {
                authed = user == "me" && arg == PASSWORD;
                if authed {
                    "230 logged in".into()
                } else {
                    "530 Login incorrect.".into()
                }
            }
            "QUIT" => {
                let _ = write.write_all(b"221 bye\r\n").await;
                return;
            }
            "AUTH" => "502 TLS not available".into(),
            _ if !authed => "530 log in first".into(),
            "TYPE" => "200 type set".into(),
            "PWD" => format!("257 \"{}\"", cwd.display()),
            "MKD" => {
                let (virt, path) = local(&cwd, arg);
                if virt.starts_with("/readonly") {
                    "550 Permission denied.".into()
                } else {
                    match std::fs::create_dir(&path) {
                        Ok(()) => format!("257 \"{}\" created", virt.display()),
                        Err(_) => "550 Create directory operation failed.".into(),
                    }
                }
            }
            "CWD" => {
                let (virt, path) = local(&cwd, arg);
                if path.is_dir() {
                    cwd = virt;
                    "250 ok".into()
                } else {
                    "550 Failed to change directory.".into()
                }
            }
            "PASV" => {
                let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let p = l.local_addr().unwrap().port();
                data = Data::Passive(l);
                format!(
                    "227 Entering Passive Mode (127,0,0,1,{},{})",
                    p >> 8,
                    p & 0xff
                )
            }
            "PORT" => {
                let n: Vec<u16> = arg
                    .split(',')
                    .filter_map(|x| x.trim().parse().ok())
                    .collect();
                if n.len() == 6 {
                    data = Data::Active(format!(
                        "{}.{}.{}.{}:{}",
                        n[0],
                        n[1],
                        n[2],
                        n[3],
                        n[4] * 256 + n[5]
                    ));
                    "200 PORT ok".into()
                } else {
                    "501 bad PORT".into()
                }
            }
            "STOR" => {
                let (_, path) = local(&cwd, arg);
                let mut conn = match std::mem::replace(&mut data, Data::None) {
                    Data::Passive(l) => {
                        let _ = write.write_all(b"150 send it\r\n").await;
                        l.accept().await.unwrap().0
                    }
                    Data::Active(addr) => {
                        let _ = write.write_all(b"150 connecting\r\n").await;
                        TcpStream::connect(addr).await.unwrap()
                    }
                    Data::None => {
                        let _ = write.write_all(b"425 use PASV or PORT first\r\n").await;
                        continue;
                    }
                };
                let mut buf = Vec::new();
                let _ = conn.read_to_end(&mut buf).await;
                match std::fs::write(&path, &buf) {
                    Ok(()) => "226 Transfer complete.".into(),
                    Err(_) => "553 Could not create file.".into(),
                }
            }
            _ => "502 not implemented".into(),
        };
        if write
            .write_all(format!("{reply}\r\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
    }
}

fn context() -> UploadContext {
    let s = InMemorySecretStore::new();
    s.set("pw", PASSWORD).unwrap();
    s.set("wrong", "nope").unwrap();
    ctx().with_secrets(Arc::new(s) as Arc<dyn SecretStore>)
}

fn config(port: u16) -> FtpConfig {
    let mut c = FtpConfig::new("ftp", "127.0.0.1", "me");
    c.port = Some(port);
    c.password_key = Some("pw".into());
    c.tls = FtpTls::None;
    c.connect_timeout = Duration::from_secs(10);
    c
}

fn up(c: FtpConfig) -> FtpUploader {
    FtpUploader::new(c).expect("valid config")
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 253) as u8).collect()
}

#[tokio::test]
async fn passive_upload_creates_directories_and_builds_the_url() {
    let root = tempfile::tempdir().unwrap();
    let (port, log) = start(root.path()).await;
    let mut c = config(port);
    c.remote_dir = "/www/shots/%y".into();
    c.public_url_template = Some("https://example.com/{dir}/{filename}".into());
    let data = payload(150_000);
    let rec = Recorder::new();
    let res = up(c)
        .upload(
            &UploadRequest::from_bytes(data.clone(), "a b.png", UploadKind::Image),
            &context().with_progress(rec.clone()),
        )
        .await
        .expect("upload");
    let year = chrono::Local::now().format("%Y").to_string();
    assert_eq!(
        res.url,
        format!("https://example.com/www/shots/{year}/a%20b.png")
    );
    assert_eq!(
        std::fs::read(root.path().join(format!("www/shots/{year}/a b.png"))).unwrap(),
        data
    );
    assert_eq!(rec.events().last(), Some(&(150_000, Some(150_000))));
    let log = log.lock().unwrap().clone();
    assert!(
        log.contains(&"TYPE I".to_owned()),
        "binary transfers: {log:?}"
    );
    assert!(
        log.contains(&"MKD /www".to_owned()) && log.contains(&format!("CWD /www/shots/{year}")),
        "{log:?}"
    );
    assert!(log.contains(&"PASV".to_owned()), "{log:?}");
    assert!(log.contains(&"PASS ***".to_owned()));
}

#[tokio::test]
async fn active_mode_uploads_a_file_from_disk_to_the_login_directory() {
    let root = tempfile::tempdir().unwrap();
    let (port, log) = start(root.path()).await;
    let src = root.path().join("clip.mp4");
    std::fs::write(&src, payload(90_000)).unwrap();
    let mut c = config(port);
    c.passive = false;
    let res = up(c)
        .upload(
            &UploadRequest::from_path(&src, UploadKind::Video),
            &context(),
        )
        .await
        .expect("upload");
    assert_eq!(res.url, format!("ftp://127.0.0.1:{port}/clip.mp4"));
    assert_eq!(
        std::fs::read(root.path().join("home/clip.mp4")).unwrap(),
        payload(90_000)
    );
    assert!(log.lock().unwrap().iter().any(|l| l.starts_with("PORT ")));
}

#[tokio::test]
async fn a_refused_login_is_an_auth_error() {
    let root = tempfile::tempdir().unwrap();
    let (port, _) = start(root.path()).await;
    let mut c = config(port);
    c.password_key = Some("wrong".into());
    let e = up(c)
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Auth { message } if message.contains("530")),
        "{e}"
    );
    assert!(!e.is_retryable());
}

#[tokio::test]
async fn explicit_tls_against_a_plain_server_explains_the_choice() {
    let root = tempfile::tempdir().unwrap();
    let (port, log) = start(root.path()).await;
    let mut c = config(port);
    c.tls = FtpTls::Explicit;
    let e = up(c)
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(&e, UploadError::Config { message } if message.contains("tls = \"none\"")),
        "{e}"
    );
    assert!(
        !log.lock().unwrap().iter().any(|l| l.starts_with("PASS")),
        "no password sent in clear"
    );
}

#[tokio::test]
async fn missing_or_forbidden_directories_are_configuration_errors() {
    let root = tempfile::tempdir().unwrap();
    let (port, _) = start(root.path()).await;
    let mut c = config(port);
    c.remote_dir = "nope/deeper".into();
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
        matches!(&e, UploadError::Config { message } if message.contains("550")),
        "{e}"
    );
}

#[tokio::test]
async fn an_unreachable_server_is_a_retryable_connect_error() {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let e = up(config(port))
        .upload(&UploadRequest::text("hi"), &context())
        .await
        .unwrap_err();
    assert!(
        matches!(e, UploadError::Connect { .. }) && e.is_retryable(),
        "{e:?}"
    );
}
