//! The Immich uploader against a real Immich server. Ignored by default (CI has no Immich);
//! run it against a throwaway server:
//!
//! ```text
//! IMMICH_E2E_LINK=http://127.0.0.1:2283/share/<key>   # ALBUM link, uploads allowed (required)
//! IMMICH_E2E_SLUG_LINK=http://127.0.0.1:2283/s/<slug> # same kind of link, by slug
//! IMMICH_E2E_NOUPLOAD_LINK=...                        # a link without upload permission
//! IMMICH_E2E_EXPIRED_LINK=...                         # a link whose expiry has passed
//! IMMICH_E2E_PASSWORD_LINK=...                        # a password-protected link
//! IMMICH_E2E_ADMIN_TOKEN=<access token of the album owner, to verify album membership>
//! IMMICH_E2E_WORK_DIR=<where generated videos go; default: a temporary directory>
//! cargo test -p upload --test immich_live -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Every variable except `IMMICH_E2E_LINK` is optional; the parts that need a missing one
//! are skipped with a note. Videos are generated with `ffmpeg` when it is on `PATH`.
//! Each run uploads a fresh PNG (a random pixel and nonce), so "created" then "duplicate"
//! holds on a server that already has assets from earlier runs.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use common::{Recorder, ctx};
use serde_json::Value;
use upload::immich::{Credential, ImmichConfig, ImmichUploader, ShareLink};
use upload::{
    InMemorySecretStore, SecretStore as _, UploadContext, UploadError, UploadKind, UploadRequest,
    UploadResult, Uploader,
};

const SECRET: &str = "immich-e2e";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// The uploader and a context holding the link's key or slug.
fn from_link(link: &str) -> (ImmichUploader, UploadContext, ShareLink) {
    let l = ShareLink::parse(link).expect("share link");
    let cfg = match l.credential() {
        Credential::Key(_) => ImmichConfig::share_key(l.origin(), SECRET),
        Credential::Slug(_) => ImmichConfig::share_slug(l.origin(), SECRET),
    };
    let store = InMemorySecretStore::new();
    store.set(SECRET, l.credential().secret()).expect("set secret");
    let up = ImmichUploader::new(cfg).expect("uploader");
    (up, ctx().with_secrets(Arc::new(store)), l)
}

fn assert_secret_free(text: &str, l: &ShareLink) {
    assert!(!text.contains(l.credential().secret()), "secret leaked: {text}");
}

// ---- a small valid PNG, unique per call ----

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// A 1x1 RGB PNG with a random colour and a random `tEXt` nonce.
fn unique_png() -> Vec<u8> {
    let rgb: [u8; 3] = rand::random();
    let nonce: u64 = rand::random();
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, *b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
    chunk(&mut png, *b"tEXt", format!("Comment\0kielbox-e2e-{nonce:016x}").as_bytes());
    // zlib stream with one stored block holding the scanline (filter byte 0, then RGB).
    let raw = [0, rgb[0], rgb[1], rgb[2]];
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    let mut z = vec![0x78, 0x01, 0x01, 4, 0, 0xFB, 0xFF];
    z.extend_from_slice(&raw);
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    chunk(&mut png, *b"IDAT", &z);
    chunk(&mut png, *b"IEND", &[]);
    png
}

// ---- admin-side verification ----

struct Admin {
    origin: String,
    token: String,
    http: reqwest::Client,
}

impl Admin {
    fn from_env(origin: &str) -> Option<Self> {
        let token = env("IMMICH_E2E_ADMIN_TOKEN")?;
        let http = upload::http::client_builder().unwrap().no_proxy().build().unwrap();
        Some(Self { origin: origin.to_owned(), token, http })
    }

    async fn get(&self, path: &str) -> Value {
        let resp = self
            .http
            .get(format!("{}/api{path}", self.origin))
            .bearer_auth(&self.token)
            .send()
            .await
            .expect("admin GET");
        assert!(resp.status().is_success(), "GET {path}: {}", resp.status());
        serde_json::from_str(&resp.text().await.unwrap()).expect("JSON")
    }

    async fn post(&self, path: &str, body: &Value) -> Value {
        let resp = self
            .http
            .post(format!("{}/api{path}", self.origin))
            .bearer_auth(&self.token)
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .expect("admin POST");
        assert!(resp.status().is_success(), "POST {path}: {}", resp.status());
        serde_json::from_str(&resp.text().await.unwrap()).expect("JSON")
    }

    /// `GET /api/albums/<id>` no longer lists assets (v3), so ask the search instead.
    async fn album_has(&self, album_id: &str, asset_id: &str) -> bool {
        let found = self
            .post("/search/metadata", &serde_json::json!({"albumIds": [album_id], "id": asset_id}))
            .await;
        found["assets"]["items"]
            .as_array()
            .expect("search items")
            .iter()
            .any(|a| a["id"].as_str() == Some(asset_id))
    }

    async fn asset_type(&self, asset_id: &str) -> String {
        self.get(&format!("/assets/{asset_id}")).await["type"].as_str().unwrap_or("").to_owned()
    }
}

/// What a recipient of the deep link sees: the web page, and the asset through the API.
async fn assert_deep_link_works(r: &UploadResult, l: &ShareLink) {
    let http = upload::http::client_builder().unwrap().no_proxy().build().unwrap();
    let html = |resp: &reqwest::Response| {
        let ct = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("");
        ct.starts_with("text/html")
    };
    let page = http.get(l.link()).send().await.expect("GET share link");
    assert_eq!(page.status().as_u16(), 200, "share link page");
    assert!(html(&page));
    // Immich's server-side render (v3.4.2 `ApiService.ssr`) takes everything after `/share/`
    // as the key, fails to find `<key>/photos/<id>` and answers the deep link with 404 plus
    // the ordinary web app page; the app's own route `share/[key]/[[photos]]/[[assetId]]`
    // then shows the asset. So 404 is accepted as long as the body is the web app.
    let page = http.get(&r.url).send().await.expect("GET deep link");
    let code = page.status().as_u16();
    assert!(matches!(code, 200 | 404) && html(&page), "deep link answered HTTP {code}");
    let body = page.text().await.unwrap();
    assert!(body.contains("<html") && body.contains("/_app/"), "deep link is not the web app");
    let id = &r.extra["asset_id"];
    let asset = http
        .get(format!("{}/api/assets/{id}", l.origin()))
        .header(l.credential().header_name(), l.credential().secret())
        .send()
        .await
        .expect("GET asset");
    assert_eq!(asset.status().as_u16(), 200, "asset through the share link");
}

fn status(r: &UploadResult) -> &str {
    r.extra.get("status").map_or("", String::as_str)
}

// ---- videos ----

fn ffmpeg(out: &Path, args: &[&str]) -> bool {
    let ok = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(args)
        .arg(out)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("note: ffmpeg could not make {}", out.display());
    }
    ok
}

/// A random-pixel testsrc variant so each run's video is new to the server.
fn make_video(dir: &Path, name: &str, codec: &[&str], seconds: u32, size: &str) -> Option<PathBuf> {
    let out = dir.join(name);
    // ffmpeg's `all_seed` is a non-negative `int`.
    let seed = rand::random::<u32>() >> 1;
    let src = if seconds > 5 {
        // Noise compresses badly, which is the point: a large file from a short render.
        format!(
            "nullsrc=s={size}:d={seconds},geq=random(1)*255:128:128,noise=alls=1:all_seed={seed}"
        )
    } else {
        format!("testsrc=duration={seconds}:size={size}:rate=30,noise=alls=20:all_seed={seed}")
    };
    let mut args = vec!["-f", "lavfi", "-i", &src, "-pix_fmt", "yuv420p"];
    args.extend_from_slice(codec);
    ffmpeg(&out, &args).then_some(out)
}

// ---- the test ----

#[tokio::test]
#[ignore = "needs a live Immich server; see the module docs"]
async fn live_immich_round_trip() {
    let Some(link) = env("IMMICH_E2E_LINK") else {
        eprintln!("IMMICH_E2E_LINK is not set; nothing to do");
        return;
    };
    let (up, cx, l) = from_link(&link);
    let admin = Admin::from_env(l.origin());

    // check() on the good link reports the album and uploads nothing.
    let report = up.check(&cx).await.expect("check").expect("Immich implements check");
    eprintln!("check: {}", report.summary);
    assert_secret_free(&format!("{report:?}"), &l);
    assert!(report.server_version.as_deref().is_some_and(|v| v.starts_with('v')));
    assert_eq!(report.link_type.as_deref(), Some("ALBUM"));
    let album_id = report.album_id.clone().expect("album id");
    assert!(report.album_name.is_some());

    // PNG: created, in the album, viewable through the deep link; again: duplicate.
    let png = unique_png();
    let req = UploadRequest::from_bytes(png.clone(), "kielbox-e2e.png", UploadKind::Image);
    let r = up.upload(&req, &cx).await.expect("PNG upload");
    assert_eq!(status(&r), "created", "{r:?}");
    assert_eq!(r.url, l.asset_url(&r.extra["asset_id"]));
    assert_secret_free(&r.raw_response, &l);
    assert_deep_link_works(&r, &l).await;
    if let Some(a) = &admin {
        assert!(a.album_has(&album_id, &r.extra["asset_id"]).await, "PNG not in album");
        assert_eq!(a.asset_type(&r.extra["asset_id"]).await, "IMAGE");
    }
    let again = up.upload(&req, &cx).await.expect("PNG re-upload");
    assert_eq!(status(&again), "duplicate", "{again:?}");
    assert_eq!(again.extra["asset_id"], r.extra["asset_id"]);
    if let Some(a) = &admin {
        assert!(a.album_has(&album_id, &r.extra["asset_id"]).await, "duplicate left the album");
    }

    // A file Immich would refuse never leaves the machine.
    let e = up
        .upload(&UploadRequest::from_bytes(b"x".to_vec(), "p.ssxe", UploadKind::File), &cx)
        .await
        .unwrap_err();
    assert!(matches!(e, UploadError::UnsupportedFormat { .. }), "{e:?}");

    // Videos.
    let tmp;
    let dir = if let Some(d) = env("IMMICH_E2E_WORK_DIR") {
        PathBuf::from(d)
    } else {
        tmp = tempfile::tempdir().unwrap();
        tmp.path().to_owned()
    };
    let h264: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast"];
    let mut videos = Vec::new();
    if let Some(p) = make_video(&dir, "kielbox-e2e.mp4", h264, 3, "640x360") {
        videos.push(p);
    }
    if let Some(p) = make_video(&dir, "kielbox-e2e-av1.mkv", &["-c:v", "libsvtav1"], 3, "640x360") {
        videos.push(p);
    }
    let big_codec: &[&str] = &["-c:v", "libx264", "-preset", "ultrafast", "-b:v", "25M"];
    let big = make_video(&dir, "kielbox-e2e-big.mp4", big_codec, 20, "1280x720");
    for p in videos.iter().chain(big.iter()) {
        let size = std::fs::metadata(p).unwrap().len();
        let progress = Recorder::new();
        let vcx = cx.clone().with_progress(progress.clone());
        let started = std::time::Instant::now();
        let r = up
            .upload(&UploadRequest::from_path(p, UploadKind::Video), &vcx)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        eprintln!(
            "{}: {size} bytes, {} in {:.1}s",
            p.display(),
            status(&r),
            started.elapsed().as_secs_f64()
        );
        assert_eq!(status(&r), "created", "{}", p.display());
        let last = progress.events().last().copied();
        assert!(last.is_some_and(|(sent, total)| total.is_some_and(|t| sent == t && t > size)));
        if let Some(a) = &admin {
            assert!(a.album_has(&album_id, &r.extra["asset_id"]).await, "video not in album");
            assert_eq!(a.asset_type(&r.extra["asset_id"]).await, "VIDEO", "{}", p.display());
        }
        if Some(p) == big.as_ref() {
            assert!(size > 50_000_000, "the large video is only {size} bytes");
        }
        std::fs::remove_file(p).ok();
    }
    if videos.is_empty() {
        eprintln!("note: no ffmpeg, video uploads skipped");
    }

    // Slug link: check and upload.
    if let Some(slug) = env("IMMICH_E2E_SLUG_LINK") {
        let (sup, scx, sl) = from_link(&slug);
        assert!(matches!(sl.credential(), Credential::Slug(_)));
        let rep = sup.check(&scx).await.expect("slug check").unwrap();
        // Immich echoes the link's random key in `/shared-links/me`; it must not surface.
        assert_secret_free(&format!("{rep:?}"), &l);
        assert_secret_free(&format!("{rep:?}"), &sl);
        let req =
            UploadRequest::from_bytes(unique_png(), "kielbox-e2e-slug.png", UploadKind::Image);
        let r = sup.upload(&req, &scx).await.expect("slug upload");
        assert_eq!(status(&r), "created");
        assert!(r.url.contains("/s/"), "{}", r.url);
        assert_secret_free(&r.raw_response, &sl);
        assert_deep_link_works(&r, &sl).await;
    }

    // Links that must fail, with the engine's messages.
    let bad = |e: &UploadError, l: &ShareLink, want: &str| {
        assert!(matches!(e, UploadError::Auth { .. }), "{e:?}");
        assert!(e.to_string().contains(want), "want {want:?}, got {e}");
        assert!(!e.is_retryable());
        assert_secret_free(&format!("{e} {e:?}"), l);
    };
    let garbage = format!("{}/share/not-a-real-key-{:x}", l.origin(), rand::random::<u32>());
    let mut cases = vec![(garbage, "invalid, expired or was deleted", "invalid, expired")];
    if let Some(x) = env("IMMICH_E2E_NOUPLOAD_LINK") {
        cases.push((x, "does not allow uploads", "does not allow uploads"));
    }
    if let Some(x) = env("IMMICH_E2E_EXPIRED_LINK") {
        cases.push((x, "invalid, expired or was deleted", "invalid, expired"));
    }
    for (link, check_msg, upload_msg) in cases {
        let (bup, bcx, bl) = from_link(&link);
        let e = bup.check(&bcx).await.expect_err("check must fail");
        bad(&e, &bl, check_msg);
        let req = UploadRequest::from_bytes(unique_png(), "kielbox-e2e-bad.png", UploadKind::Image);
        let e = bup.upload(&req, &bcx).await.expect_err("upload must fail");
        bad(&e, &bl, upload_msg);
    }
    if let Some(x) = env("IMMICH_E2E_PASSWORD_LINK") {
        // Immich itself would accept the upload without the password; the uploader's
        // pre-flight link lookup must refuse it before any bytes are sent.
        let (pup, pcx, pl) = from_link(&x);
        let e = pup.check(&pcx).await.expect_err("password link check");
        bad(&e, &pl, "password-protected share links are not supported yet");
        let req = UploadRequest::from_bytes(unique_png(), "kielbox-e2e-pw.png", UploadKind::Image);
        let e = pup.upload(&req, &pcx).await.expect_err("password link upload");
        bad(&e, &pl, "password-protected share links are not supported yet");
    }
}
