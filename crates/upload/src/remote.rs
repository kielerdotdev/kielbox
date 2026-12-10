//! Pieces shared by the file-transfer destinations ([`crate::sftp`], [`crate::ftp`]).
//!
//! * [`RemotePath`]: where on the server a file goes. The remote directory may contain the
//!   `%` name-pattern codes (`/srv/shots/%y/%mo`), expanded once per upload; `..` is refused
//!   so a pattern can never climb out of the configured tree.
//! * [`public_url`]: the result URL from a template such as
//!   `https://example.com/shots/{filename}`.
//! * [`copy_payload`]: streams an [`UploadRequest`] into any `AsyncWrite` in
//!   [`crate::body::CHUNK`] pieces with progress and cancellation.
//! * Host-key messages: an SFTP server whose key is not pinned yet fails with a message that
//!   carries the fingerprint ([`untrusted_host_key_message`]); [`untrusted_host_key`] reads it
//!   back so a settings UI can offer "trust this key". This lives here (not behind the `sftp`
//!   feature) so callers can parse messages without the SSH stack.

use tokio::io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::body::CHUNK;
use crate::context::UploadContext;
use crate::error::UploadError;
use crate::nameparser::NameParser;
use crate::types::{UploadRequest, UploadSource};
use crate::util::url_encode;

/// Where an upload is written on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePath {
    /// The directory started with `/`.
    pub absolute: bool,
    /// Directory components (no empty, `.` or `..` entries).
    pub dirs: Vec<String>,
    /// The file name (a single component).
    pub file: String,
}

impl RemotePath {
    /// Expands `%` codes in `remote_dir` with `names` and joins the sanitised file name.
    ///
    /// Backslashes count as separators (a Windows-style path typed into the settings), empty and
    /// `.` components are dropped, and `..` is an error. An empty directory means the login
    /// directory.
    pub fn build(
        remote_dir: &str,
        file_name: &str,
        names: &NameParser,
    ) -> Result<Self, UploadError> {
        let rendered = names.parse(remote_dir.trim()).replace('\\', "/");
        let absolute = rendered.starts_with('/');
        let mut dirs = Vec::new();
        for part in rendered.split('/') {
            match part.trim() {
                "" | "." => {}
                ".." => {
                    return Err(UploadError::config(format!(
                        "the remote directory {remote_dir:?} contains `..`; give the full path instead"
                    )));
                }
                p if p.chars().any(char::is_control) => {
                    return Err(UploadError::config(format!(
                        "the remote directory {remote_dir:?} contains control characters"
                    )));
                }
                p => dirs.push(p.to_owned()),
            }
        }
        Ok(Self {
            absolute,
            dirs,
            file: crate::local::safe_name(file_name),
        })
    }

    /// The directory as the server sees it (`""` for the login directory).
    pub fn dir(&self) -> String {
        let joined = self.dirs.join("/");
        if self.absolute {
            format!("/{joined}")
        } else {
            joined
        }
    }

    /// The directory and each of its parents, shortest first (for creating them in order).
    pub fn dir_prefixes(&self) -> Vec<String> {
        (1..=self.dirs.len())
            .map(|n| {
                let joined = self.dirs[..n].join("/");
                if self.absolute {
                    format!("/{joined}")
                } else {
                    joined
                }
            })
            .collect()
    }

    /// The full path of the file.
    pub fn full(&self) -> String {
        match (self.absolute, self.dirs.is_empty()) {
            (true, true) => format!("/{}", self.file),
            (false, true) => self.file.clone(),
            _ => format!("{}/{}", self.dir(), self.file),
        }
    }

    /// The directory, each component percent-encoded, without leading or trailing `/`.
    pub fn encoded_dir(&self) -> String {
        self.dirs
            .iter()
            .map(|d| url_encode(d))
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The directory and file, each component percent-encoded, without a leading `/`.
    pub fn encoded_path(&self) -> String {
        let dir = self.encoded_dir();
        let file = url_encode(&self.file);
        if dir.is_empty() {
            file
        } else {
            format!("{dir}/{file}")
        }
    }
}

/// Renders a public URL template.
///
/// `%` codes are expanded first (with the same `names`, so a date in the URL matches the
/// date in the directory; random codes such as `%rn` are drawn again, use `{dir}` to repeat
/// them), then the placeholders: `{filename}` (the file name), `{dir}` (the remote directory
/// without a leading `/`) and `{path}` (`{dir}/{filename}`). Every component is
/// percent-encoded; the template itself is not.
pub fn public_url(template: &str, path: &RemotePath, names: &NameParser) -> String {
    names
        .parse(template)
        .replace("{filename}", &url_encode(&path.file))
        .replace("{dir}", &path.encoded_dir())
        .replace("{path}", &path.encoded_path())
}

/// A `scheme://host[:port]/path` URL for results when no public URL template is set.
///
/// For `sftp` an absolute path is written after the host and a login-relative one under
/// `/~/`; for `ftp` (RFC 1738) the path after the host is relative to the login directory and
/// an absolute path starts with `%2F`.
pub fn fallback_url(
    scheme: &str,
    host: &str,
    port: u16,
    default_port: u16,
    path: &RemotePath,
) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let authority = if port == default_port {
        host
    } else {
        format!("{host}:{port}")
    };
    let rest = path.encoded_path();
    let rest = match (scheme, path.absolute) {
        ("sftp", false) => format!("~/{rest}"),
        ("sftp", true) | (_, false) => rest,
        (_, true) => format!("%2F{rest}"),
    };
    format!("{scheme}://{authority}/{rest}")
}

/// Streams the request's payload into `out` in [`CHUNK`] pieces, reporting progress after each
/// one and stopping at cancellation. Local read failures are [`UploadError::Io`]; write
/// failures go through `write_err`. Returns the number of bytes written.
pub async fn copy_payload<W>(
    req: &UploadRequest,
    out: &mut W,
    total: u64,
    ctx: &UploadContext,
    write_err: impl Fn(std::io::Error) -> UploadError,
) -> Result<u64, UploadError>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut sent = 0u64;
    ctx.progress.report(0, Some(total));
    match &req.source {
        UploadSource::Bytes { data, .. } => {
            for chunk in data.chunks(CHUNK) {
                ctx.check_cancelled()?;
                out.write_all(chunk).await.map_err(&write_err)?;
                sent += chunk.len() as u64;
                ctx.progress.report(sent, Some(total));
            }
        }
        UploadSource::Path(p) => {
            let mut src = tokio::fs::File::open(p)
                .await
                .map_err(|e| UploadError::io(format!("opening {}", p.display()), e))?;
            let mut buf = vec![0u8; CHUNK];
            loop {
                ctx.check_cancelled()?;
                let n = src
                    .read(&mut buf)
                    .await
                    .map_err(|e| UploadError::io(format!("reading {}", p.display()), e))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).await.map_err(&write_err)?;
                sent += n as u64;
                ctx.progress.report(sent, Some(total.max(sent)));
            }
        }
    }
    out.flush().await.map_err(&write_err)?;
    Ok(sent)
}

/// Marker in the message of an SFTP upload refused because the server's host key is not
/// pinned yet. Stable: [`untrusted_host_key`] looks for it.
pub const UNTRUSTED_HOST_KEY_MARKER: &str = "host key is not trusted yet";

/// The error message for a server whose host key has not been accepted yet.
pub fn untrusted_host_key_message(
    host: &str,
    port: u16,
    algorithm: &str,
    fingerprint: &str,
) -> String {
    format!(
        "the SSH {UNTRUSTED_HOST_KEY_MARKER}: {host}:{port} offered a {algorithm} key with \
         fingerprint {fingerprint}. Compare it with the server's own fingerprint (on the server: \
         `ssh-keygen -lf /etc/ssh/ssh_host_{}_key.pub`) and, if it matches, trust it (set \
         host_key = \"{fingerprint}\")",
        key_file_stem(algorithm)
    )
}

/// The error message for a server whose host key differs from the pinned one.
pub fn host_key_mismatch_message(
    host: &str,
    port: u16,
    algorithm: &str,
    expected: &str,
    seen: &str,
) -> String {
    format!(
        "the SSH host key of {host}:{port} has CHANGED: it offered a {algorithm} key with \
         fingerprint {seen}, but host_key is {expected}. Someone may be intercepting the \
         connection, or the server was reinstalled. Nothing was uploaded; replace host_key only \
         after confirming the new fingerprint with the server's administrator"
    )
}

fn key_file_stem(algorithm: &str) -> &'static str {
    match algorithm {
        a if a.contains("ed25519") => "ed25519",
        a if a.contains("ecdsa") => "ecdsa",
        a if a.contains("rsa") => "rsa",
        _ => "*",
    }
}

/// The fingerprint in an [`untrusted_host_key_message`], or `None` for any other text
/// (including a host-key *mismatch*, which must never be trusted with one click).
pub fn untrusted_host_key(message: &str) -> Option<String> {
    let after =
        &message[message.find(UNTRUSTED_HOST_KEY_MARKER)? + UNTRUSTED_HOST_KEY_MARKER.len()..];
    let start = after.find("SHA256:")?;
    let fp: String = after[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | ':'))
        .collect();
    (fp.len() > "SHA256:".len()).then_some(fp)
}

/// Normalises a host-key fingerprint for comparison: an optional `SHA256:` prefix (any case)
/// and base64 padding are ignored, surrounding whitespace is trimmed.
pub fn normalize_fingerprint(fp: &str) -> String {
    let fp = fp.trim();
    let body = if fp.len() >= 7 && fp[..7].eq_ignore_ascii_case("sha256:") {
        &fp[7..]
    } else {
        fp
    };
    body.trim_end_matches('=').to_owned()
}

/// Whether `fp` looks like an OpenSSH SHA-256 fingerprint (`SHA256:` + 43 base64 characters).
pub fn is_valid_fingerprint(fp: &str) -> bool {
    let body = normalize_fingerprint(fp);
    body.len() == 43
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, TimeZone as _};

    use super::*;

    fn names() -> NameParser {
        let now = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 3, 9, 15, 4, 5)
            .unwrap();
        NameParser {
            now: Some(now),
            ..NameParser::default()
        }
    }

    #[test]
    fn paths_expand_codes_and_normalise() {
        let p = RemotePath::build("/srv/shots/%y/%mo/", "a b.png", &names()).unwrap();
        assert_eq!(p.dir(), "/srv/shots/2026/03");
        assert_eq!(p.full(), "/srv/shots/2026/03/a b.png");
        assert_eq!(
            p.dir_prefixes(),
            [
                "/srv",
                "/srv/shots",
                "/srv/shots/2026",
                "/srv/shots/2026/03"
            ]
        );
        let p = RemotePath::build("public_html\\\\shots/./", "x.png", &names()).unwrap();
        assert!(!p.absolute);
        assert_eq!(p.full(), "public_html/shots/x.png");
        assert_eq!(p.dir_prefixes(), ["public_html", "public_html/shots"]);
        let p = RemotePath::build("", "x.png", &names()).unwrap();
        assert_eq!((p.full(), p.dir()), ("x.png".to_owned(), String::new()));
        assert_eq!(p.dir_prefixes(), Vec::<String>::new());
        let p = RemotePath::build("/", "x.png", &names()).unwrap();
        assert_eq!((p.full(), p.dir()), ("/x.png".to_owned(), "/".to_owned()));
    }

    #[test]
    fn paths_refuse_parent_components_and_sanitise_file_names() {
        assert!(RemotePath::build("/srv/../etc", "x", &names()).is_err());
        assert!(RemotePath::build("a/\u{7}/b", "x", &names()).is_err());
        let p = RemotePath::build("up", "../../etc/passwd", &names()).unwrap();
        assert_eq!(p.full(), "up/passwd");
        let p = RemotePath::build("up", "", &names()).unwrap();
        assert_eq!(p.file, "upload.bin");
        // a `%` code in the *file name* is never expanded
        let p = RemotePath::build("up", "%y.png", &names()).unwrap();
        assert_eq!(p.file, "%y.png");
    }

    #[test]
    fn public_urls_encode_components() {
        let p = RemotePath::build("/var/www/shots/%y", "my shot#1.png", &names()).unwrap();
        let n = names();
        assert_eq!(
            public_url("https://example.com/shots/{filename}", &p, &n),
            "https://example.com/shots/my%20shot%231.png"
        );
        assert_eq!(
            public_url("https://example.com/s/%y/{filename}", &p, &n),
            "https://example.com/s/2026/my%20shot%231.png",
            "dates match the directory"
        );
        assert_eq!(
            public_url("https://cdn.example.com/{path}", &p, &n),
            "https://cdn.example.com/var/www/shots/2026/my%20shot%231.png"
        );
        assert_eq!(
            public_url("https://h/{dir}/", &p, &n),
            "https://h/var/www/shots/2026/"
        );
    }

    #[test]
    fn fallback_urls_follow_the_scheme_conventions() {
        let abs = RemotePath::build("/srv/up", "a.png", &names()).unwrap();
        let rel = RemotePath::build("up", "a.png", &names()).unwrap();
        assert_eq!(
            fallback_url("sftp", "h", 22, 22, &abs),
            "sftp://h/srv/up/a.png"
        );
        assert_eq!(
            fallback_url("sftp", "h", 2222, 22, &rel),
            "sftp://h:2222/~/up/a.png"
        );
        assert_eq!(fallback_url("ftp", "h", 21, 21, &rel), "ftp://h/up/a.png");
        assert_eq!(
            fallback_url("ftp", "h", 21, 21, &abs),
            "ftp://h/%2Fsrv/up/a.png"
        );
        assert_eq!(
            fallback_url("ftp", "::1", 2121, 21, &rel),
            "ftp://[::1]:2121/up/a.png"
        );
    }

    #[test]
    fn host_key_messages_round_trip() {
        let fp = "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8";
        assert!(is_valid_fingerprint(fp));
        let m = untrusted_host_key_message("example.com", 22, "ssh-ed25519", fp);
        assert!(m.contains("ssh_host_ed25519_key.pub"), "{m}");
        assert_eq!(untrusted_host_key(&m).as_deref(), Some(fp));
        // through the service's wrapping ("name: authentication failed: ...")
        assert_eq!(
            untrusted_host_key(&format!("box: authentication failed: {m}. Check")).as_deref(),
            Some(fp)
        );
        let mismatch = host_key_mismatch_message("h", 22, "ssh-ed25519", fp, fp);
        assert_eq!(
            untrusted_host_key(&mismatch),
            None,
            "a mismatch is never one-click trusted"
        );
        assert_eq!(untrusted_host_key("connection refused"), None);
    }

    #[test]
    fn fingerprints_are_normalised() {
        let fp = "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8";
        assert_eq!(
            normalize_fingerprint(fp),
            normalize_fingerprint(" sha256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8= ")
        );
        assert_eq!(
            normalize_fingerprint(fp),
            normalize_fingerprint("nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8")
        );
        assert!(!is_valid_fingerprint("MD5:aa:bb"));
        assert!(!is_valid_fingerprint("SHA256:short"));
    }
}
