use super::*;
use serde_json::Value;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use upload::InMemorySecretStore;

const ORIGIN: &str = "https://photos.example.com";
const KEY: &str = "share-key-SECRET-123";

// ---- state file -------------------------------------------------------------------------

#[test]
fn state_file_round_trips_through_an_atomic_save() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("projects").join("uploads-immich-abc.json");
    let mut state = StateFile::default();
    state.items.insert(
        "C:\\captures\\a.mp4".into(),
        Entry {
            asset_id: "asset-1".into(),
            status: "created".into(),
            size: 42,
            modified_ms: 1_700_000_000_123,
        },
    );
    state.items.insert(
        "b.png".into(),
        Entry {
            asset_id: "asset-2".into(),
            status: String::new(),
            size: 7,
            modified_ms: 5,
        },
    );
    state.save(&file).unwrap();
    let (loaded, warning) = StateFile::load(&file);
    assert_eq!(warning, None);
    assert_eq!(loaded, state);
    // Overwriting leaves exactly one file behind: no temporary file survives the rename.
    state.items.remove("b.png");
    state.save(&file).unwrap();
    assert_eq!(StateFile::load(&file).0, state);
    let names: Vec<_> = std::fs::read_dir(file.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("uploads-immich-abc.json")]);
    // The documented shape.
    let json: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["items"]["C:\\captures\\a.mp4"]["asset_id"], "asset-1");
    assert_eq!(json["items"]["C:\\captures\\a.mp4"]["status"], "created");
}

#[test]
fn a_missing_state_file_is_empty_and_an_unreadable_one_is_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("uploads.json");
    let (state, warning) = StateFile::load(&file);
    assert!(state.items.is_empty() && warning.is_none());

    std::fs::write(&file, b"{ not json").unwrap();
    let (state, warning) = StateFile::load(&file);
    assert!(state.items.is_empty());
    assert!(warning.unwrap().contains("set aside"));
    assert!(!file.exists());
    assert_eq!(
        std::fs::read(dir.path().join("uploads.json.unreadable")).unwrap(),
        b"{ not json"
    );

    // A file from a newer Kielbox is kept, not overwritten by the next save.
    std::fs::write(&file, br#"{"version":2,"items":{}}"#).unwrap();
    let (_, warning) = StateFile::load(&file);
    assert!(warning.is_some());
    assert!(dir.path().join("uploads.json.unreadable").exists());
}

#[test]
fn an_entry_is_uploaded_only_while_size_and_mtime_still_match() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    std::fs::write(&clip, b"0123456789").unwrap();
    let uploaded = Stamp::of(&clip).unwrap();
    assert_eq!(uploaded.size, 10);

    let mut state = StateFile::default();
    state.items.insert(
        StateFile::key(&clip),
        Entry {
            asset_id: "asset".into(),
            status: String::new(),
            size: uploaded.size,
            modified_ms: uploaded.modified_ms,
        },
    );
    assert!(state.current(&clip, uploaded).is_some());
    assert_eq!(state.snapshot().len(), 1);

    // Same size, different mtime (a rewrite in place, an annotation save).
    let file = std::fs::OpenOptions::new().write(true).open(&clip).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(120))
        .unwrap();
    let touched = Stamp::of(&clip).unwrap();
    assert_eq!(touched.size, uploaded.size);
    assert_ne!(touched.modified_ms, uploaded.modified_ms);
    assert!(state.current(&clip, touched).is_none());
    assert!(state.snapshot().is_empty());

    // Different size, original mtime restored.
    std::fs::write(&clip, b"0123456789 and more").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&clip).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_millis(uploaded.modified_ms as u64))
        .unwrap();
    let grown = Stamp::of(&clip).unwrap();
    assert_eq!(grown.modified_ms, uploaded.modified_ms);
    assert!(state.current(&clip, grown).is_none());

    // A missing file is not reported, but its record stays in the state.
    std::fs::remove_file(&clip).unwrap();
    assert!(state.snapshot().is_empty());
    assert_eq!(state.items.len(), 1);
}

// ---- queue ------------------------------------------------------------------------------

#[test]
fn queue_runs_in_order_one_at_a_time_and_ignores_duplicates() {
    let mut queue = Queue::default();
    let (a, b, c) = (PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c"));
    assert!(queue.enqueue(a.clone()));
    assert!(queue.enqueue(b.clone()));
    assert!(queue.enqueue(c.clone()));
    assert!(!queue.enqueue(b.clone()), "already waiting");
    assert_eq!(queue.next(), Some(a.clone()));
    assert!(!queue.enqueue(a.clone()), "already running");
    assert_eq!(queue.next(), None, "one at a time");
    assert_eq!(queue.len(), 3);
    queue.finish();
    assert_eq!(queue.next(), Some(b));
    queue.finish();
    assert_eq!(queue.next(), Some(c));
    queue.finish();
    assert_eq!(queue.next(), None);
    assert!(queue.is_empty());
    assert!(queue.enqueue(a), "a finished path can be queued again");
}

#[test]
fn queue_cancel_removes_waiting_work_and_flags_the_running_upload() {
    let mut queue = Queue::default();
    let (a, b, c) = (PathBuf::from("a"), PathBuf::from("b"), PathBuf::from("c"));
    for p in [&a, &b, &c] {
        queue.enqueue(p.clone());
    }
    queue.next();
    assert_eq!(queue.cancel(&b), Removed::Waiting);
    assert_eq!(queue.cancel(&b), Removed::Unknown);
    assert_eq!(queue.cancel(&a), Removed::Active);
    assert_eq!(
        queue.active(),
        Some(a.as_path()),
        "stays active until it ends"
    );
    queue.finish();
    assert_eq!(queue.next(), Some(c));
}

// ---- destinations -----------------------------------------------------------------------

#[test]
fn kinds_follow_the_library_filters_and_immich_refuses_projects() {
    assert_eq!(upload_kind(Path::new("shot.png")), Some(UploadKind::Image));
    assert_eq!(upload_kind(Path::new("Replay 2026.MKV")), Some(UploadKind::Video));
    assert_eq!(upload_kind(Path::new("recording-1.mp4")), Some(UploadKind::Video));
    assert_eq!(upload_kind(Path::new("edit.ssxe")), None);
    assert_eq!(upload_kind(Path::new("notes.txt")), None);

    assert!(accepts(IMMICH, Path::new("shot.PNG")));
    assert!(accepts(IMMICH, Path::new("clip.mkv")));
    assert!(!accepts(IMMICH, Path::new("edit.ssxe")));
    assert!(!accepts(IMMICH, Path::new("raw.ivf")), "a Library format Immich refuses");
    assert!(!accepts(IMMICH, Path::new("notes.txt")));
    assert!(!accepts(IMMICH, Path::new("no-extension")));
}

#[test]
fn a_destination_holds_only_keyring_references_and_builds_like_the_cli() {
    let key = immich_destination("immich", ORIGIN, &Credential::Key(KEY.into()));
    assert_eq!(key.kind, "immich");
    assert_eq!(key.settings["server"], ORIGIN);
    assert_eq!(
        key.settings["share_key"],
        "keyring:kielbox-uploader-immich-share-key"
    );
    assert!(!format!("{key:?}").contains(KEY));
    let table = config_table(&key);
    assert_eq!(table["type"].as_str(), Some("immich"));
    let uploader = build_uploader(&key).unwrap();
    assert_eq!(uploader.name(), "immich");

    let slug = immich_destination("immich", ORIGIN, &Credential::Slug("trip".into()));
    assert_eq!(
        slug.settings["share_slug"],
        "keyring:kielbox-uploader-immich-share-slug"
    );
    assert!(!slug.settings.contains_key("share_key"));
    build_uploader(&slug).unwrap();

    let mut bad = key.clone();
    bad.settings.insert("server".into(), "https://photos.example.com/immich".into());
    assert!(build_uploader(&bad).err().unwrap().contains("sub-path"));
}

#[test]
fn the_state_file_follows_server_credential_kind_and_link_but_never_names_the_secret() {
    let store = InMemorySecretStore::new();
    let dir = Path::new("projects");
    let key = immich_destination("immich", ORIGIN, &Credential::Key(KEY.into()));
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    let first = state_path(dir, &key, &store);
    let name = first.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with("uploads-immich-") && name.ends_with(".json"), "{name}");
    assert!(!name.contains(KEY));
    assert_eq!(state_path(dir, &key, &store), first, "stable");

    store.set("kielbox-uploader-immich-share-key", "another-key").unwrap();
    assert_ne!(state_path(dir, &key, &store), first, "a new link starts fresh");
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();

    let mut moved = key.clone();
    moved.settings.insert("server".into(), "https://other.example.com".into());
    assert_ne!(state_path(dir, &moved, &store), first);
    let slug = immich_destination("immich", ORIGIN, &Credential::Slug(KEY.into()));
    store.set("kielbox-uploader-immich-share-slug", KEY).unwrap();
    assert_ne!(state_path(dir, &slug, &store), first);

    // The hash is keyed with a random value from the keyring, so the name of the file cannot
    // be matched against guessed slugs.
    let state_key = store.get(STATE_KEY_NAME).unwrap().expect("created on first use");
    assert_eq!(state_key.len(), 64, "{state_key}");
    let unkeyed = {
        // What the name was before it was keyed: anyone could recompute it.
        let mut hash = Sha256::new();
        hash.update(b"immich");
        for (k, v) in &key.settings {
            hash.update([0]);
            hash.update(k.as_bytes());
            hash.update([0]);
            hash.update(v.as_bytes());
            if v.starts_with("keyring:") {
                hash.update([0]);
                hash.update(KEY.as_bytes());
            }
        }
        format!("{:x}", hash.finalize())
    };
    assert!(!name.contains(&unkeyed[..32]), "{name}");
    let other = InMemorySecretStore::new();
    other.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    assert_ne!(state_path(dir, &key, &other), first, "another keyring, another name");
}

#[test]
fn the_preview_cloud_token_and_state_files_are_removed() {
    // What the removed `normalize_url` + `credential_key` computed for this origin.
    let expected = format!(
        "kielbox-cloud-{:x}",
        Sha256::digest(b"https://cloud.example.com")
    );
    assert_eq!(
        legacy_cloud_key("https://cloud.example.com").as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        legacy_cloud_key(" https://CLOUD.example.com:443/ ").as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(legacy_cloud_key("not a url"), None);

    let dir = tempfile::tempdir().unwrap();
    for name in [
        "cloud.json",
        "cloud-0123abcd.json",
        "cloud-0123abcd.json.unreadable",
        "preferences.json",
        "uploads-immich-abc.json",
    ] {
        std::fs::write(dir.path().join(name), b"{}").unwrap();
    }
    let store = InMemorySecretStore::new();
    store.set(&expected, r#"{"client_id":"a","client_secret":"b"}"#).unwrap();
    // Previews before 9a93366 kept the token unscoped.
    store.set("kielbox-cloud-client-id", "id").unwrap();
    store.set("kielbox-cloud-client-secret", "secret").unwrap();
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    let problems = remove_legacy_cloud("https://cloud.example.com", dir.path(), &store);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(store.get(&expected).unwrap(), None);
    assert_eq!(store.get("kielbox-cloud-client-id").unwrap(), None);
    assert_eq!(store.get("kielbox-cloud-client-secret").unwrap(), None);
    assert_eq!(
        store.get("kielbox-uploader-immich-share-key").unwrap().as_deref(),
        Some(KEY)
    );
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["preferences.json", "uploads-immich-abc.json"]);
    // Running it again is harmless.
    assert!(remove_legacy_cloud("https://cloud.example.com", dir.path(), &store).is_empty());
}

// ---- worker -----------------------------------------------------------------------------

/// What the fake does for one file name.
#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    Succeed,
    /// Waits for cancellation (or a minute).
    Stall,
    /// Ignores cancellation for a minute.
    Ignore,
    Fail,
}

/// An uploader that records calls and answers like Immich.
struct Fake {
    behaviour: Mutex<std::collections::HashMap<String, Behaviour>>,
    calls: Mutex<Vec<String>>,
    running: AtomicUsize,
    max_running: AtomicUsize,
    /// `check` takes this long and ignores cancellation.
    check_delay: Mutex<Duration>,
}

impl Fake {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            behaviour: Mutex::default(),
            calls: Mutex::default(),
            running: AtomicUsize::new(0),
            max_running: AtomicUsize::new(0),
            check_delay: Mutex::new(Duration::ZERO),
        })
    }
    fn set(&self, name: &str, behaviour: Behaviour) {
        self.behaviour.lock().unwrap().insert(name.into(), behaviour);
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Uploader for Fake {
    fn name(&self) -> &str {
        "fake"
    }

    fn supports(&self, _kind: UploadKind) -> bool {
        true
    }

    async fn upload(
        &self,
        req: &UploadRequest,
        ctx: &UploadContext,
    ) -> Result<UploadResult, UploadError> {
        let name = req.resolved_filename();
        self.calls.lock().unwrap().push(name.clone());
        let behaviour = self
            .behaviour
            .lock()
            .unwrap()
            .get(&name)
            .copied()
            .unwrap_or(Behaviour::Succeed);
        let running = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_running.fetch_max(running, Ordering::SeqCst);
        // The share key comes from the secret store at upload time, as Immich's does.
        let key = ctx.require_secret("kielbox-uploader-immich-share-key");
        let len = req.payload_len().await?;
        ctx.progress.report(len / 2, Some(len));
        let result = match behaviour {
            Behaviour::Succeed => {
                tokio::time::sleep(Duration::from_millis(30)).await;
                ctx.progress.report(len, Some(len));
                let key = key?;
                let asset = format!("asset-{name}");
                Ok(UploadResult {
                    url: immich::asset_url(ORIGIN, &Credential::Key(key), &asset),
                    uploader_name: "fake".into(),
                    extra: [
                        ("asset_id".to_owned(), asset),
                        ("status".to_owned(), "created".to_owned()),
                    ]
                    .into(),
                    ..UploadResult::default()
                })
            }
            Behaviour::Stall => {
                tokio::select! {
                    () = ctx.cancel.cancelled() => Err(UploadError::Cancelled),
                    () = tokio::time::sleep(Duration::from_secs(60)) => Err(UploadError::Cancelled),
                }
            }
            Behaviour::Ignore => {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Err(UploadError::Cancelled)
            }
            Behaviour::Fail => Err(UploadError::config("the server said no")),
        };
        self.running.fetch_sub(1, Ordering::SeqCst);
        result
    }

    async fn check(&self, ctx: &UploadContext) -> Result<Option<CheckReport>, UploadError> {
        let delay = *self.check_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        ctx.require_secret("kielbox-uploader-immich-share-key")?;
        Ok(Some(CheckReport {
            summary: "Immich v3.4.2: uploads go to album \"Trip\".".into(),
            album_name: Some("Trip".into()),
            ..CheckReport::default()
        }))
    }
}

struct Rig {
    handle: Handle,
    fake: Arc<Fake>,
    store: Arc<InMemorySecretStore>,
    seen: Vec<Event>,
    dir: tempfile::TempDir,
}

fn destination() -> Destination {
    immich_destination(DEFAULT_ID, ORIGIN, &Credential::Key(KEY.into()))
}

/// A worker with a saved share key and the fake uploader, keeping state in `state_dir` (or a
/// fresh folder of its own).
fn rig_at(grace: Duration, state_dir: Option<&Path>, store: Option<Arc<InMemorySecretStore>>) -> Rig {
    rig_with(
        grace,
        state_dir,
        store,
        Arc::new(|_| {
            upload::build_http_client()
                .map(UploadContext::new)
                .map_err(|e| e.to_string())
        }),
    )
}

/// [`rig_at`] with its own HTTP context factory.
fn rig_with(
    grace: Duration,
    state_dir: Option<&Path>,
    store: Option<Arc<InMemorySecretStore>>,
    make_context: ContextFactory,
) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = state_dir.map_or_else(|| dir.path().join("projects"), Path::to_path_buf);
    let store = store.unwrap_or_else(|| {
        let store = Arc::new(InMemorySecretStore::new());
        store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
        store
    });
    let fake = Fake::new();
    let (secrets, uploader) = (store.clone(), fake.clone());
    let handle = Handle::spawn(WorkerConfig {
        state_dir,
        secrets: Box::new(move || Secrets {
            store: secrets,
            location: "test store".into(),
        }),
        make_uploader: Arc::new(move |_| Ok(uploader.clone() as Arc<dyn Uploader>)),
        make_context,
        wake: Arc::new(|| {}),
        grace,
    })
    .unwrap();
    assert!(handle.send(Command::Configure { destination: Some(destination()), proxy: Default::default() }));
    Rig {
        handle,
        fake,
        store,
        seen: Vec::new(),
        dir,
    }
}

fn rig() -> Rig {
    rig_at(SHUTDOWN_GRACE, None, None)
}

impl Rig {
    fn file(&self, name: &str, len: usize) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, vec![b'x'; len]).unwrap();
        path
    }

    fn state_dir(&self) -> PathBuf {
        self.dir.path().join("projects")
    }

    fn state(&self) -> StateFile {
        StateFile::load(&state_path(&self.state_dir(), &destination(), &*self.store)).0
    }

    /// Wait for the first not-yet-consumed event that satisfies `want`.
    async fn wait(&mut self, what: &str, want: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.seen.extend(self.handle.poll());
            if let Some(i) = self.seen.iter().position(&want) {
                return self.seen.remove(i);
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn uploaded(&mut self, path: &Path) -> Event {
        let path = path.to_path_buf();
        self.wait(
            "Uploaded",
            move |e| matches!(e, Event::Uploaded { path: p, .. } if *p == path),
        )
        .await
    }

    async fn loaded(&mut self) -> usize {
        match self.wait("Loaded", |e| matches!(e, Event::Loaded { .. })).await {
            Event::Loaded { known, .. } => known.len(),
            _ => unreachable!(),
        }
    }
}

async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_reports_progress_records_the_asset_and_survives_a_restart() {
    let mut rig = rig();
    let clip = rig.file("clip.mp4", 200_000);
    assert_eq!(rig.loaded().await, 0);
    rig.wait(
        "Credentials",
        |e| matches!(e, Event::Credentials { saved_in: Some(s) } if s == "test store"),
    )
    .await;
    assert!(rig.handle.send(Command::Upload(clip.clone())));
    rig.wait("Started", |e| matches!(e, Event::Started { .. }))
        .await;
    let Event::Uploaded {
        asset_id,
        size,
        modified_ms,
        link,
        ..
    } = rig.uploaded(&clip).await
    else {
        unreachable!()
    };
    assert_eq!((asset_id.as_str(), size), ("asset-clip.mp4", 200_000));
    assert_eq!(
        link.as_deref(),
        Some(format!("{ORIGIN}/share/{KEY}/photos/asset-clip.mp4").as_str())
    );
    assert!(
        rig.seen
            .iter()
            .any(|e| matches!(e, Event::Progress { sent, .. } if *sent > 0)),
        "progress is reported"
    );

    let state = rig.state();
    let entry = &state.items[&StateFile::key(&clip)];
    assert_eq!(
        (entry.asset_id.as_str(), entry.status.as_str(), entry.size, entry.modified_ms),
        ("asset-clip.mp4", "created", 200_000, modified_ms)
    );
    // Neither the file nor its name holds the share key.
    for file in std::fs::read_dir(rig.state_dir()).unwrap() {
        let file = file.unwrap();
        assert!(!file.file_name().to_string_lossy().contains(KEY));
        assert!(!std::fs::read_to_string(file.path()).unwrap().contains(KEY));
    }

    // A fresh worker reads the file and reports the upload; changing the file hides it.
    let state_dir = rig.state_dir();
    let mut again = rig_at(SHUTDOWN_GRACE, Some(&state_dir), Some(rig.store.clone()));
    assert_eq!(again.loaded().await, 1);
    drop(again);
    std::fs::write(&clip, b"edited in place").unwrap();
    let mut third = rig_at(SHUTDOWN_GRACE, Some(&state_dir), Some(rig.store.clone()));
    assert_eq!(third.loaded().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_run_one_at_a_time_in_the_order_they_were_requested() {
    let mut rig = rig();
    let names = ["a.mp4", "b.png", "c.mp4", "d.png"];
    let files: Vec<_> = names.iter().map(|n| rig.file(n, 1000)).collect();
    for file in &files {
        rig.handle.send(Command::Upload(file.clone()));
    }
    let mut finished = Vec::new();
    for _ in 0..files.len() {
        if let Event::Uploaded { path, .. } = rig
            .wait("an upload", |e| matches!(e, Event::Uploaded { .. }))
            .await
        {
            finished.push(path);
        }
    }
    assert_eq!(finished, files, "first in, first out");
    assert_eq!(rig.fake.calls(), names);
    assert_eq!(rig.fake.max_running.load(Ordering::SeqCst), 1, "never two in flight");
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_the_running_upload_and_drops_queued_ones() {
    let mut rig = rig();
    rig.fake.set("slow.mp4", Behaviour::Stall);
    let (slow, waiting, last) = (
        rig.file("slow.mp4", 5000),
        rig.file("waiting.mp4", 5000),
        rig.file("last.mp4", 5000),
    );
    for f in [&slow, &waiting, &last] {
        rig.handle.send(Command::Upload(f.clone()));
    }
    let fake = rig.fake.clone();
    until("the slow upload to start", || fake.calls() == ["slow.mp4"]).await;

    // Cancel a queued one first: it leaves without ever reaching the uploader.
    rig.handle.send(Command::Cancel(waiting.clone()));
    let queued = waiting.clone();
    rig.wait(
        "queued upload cancelled",
        move |e| matches!(e, Event::Cancelled { path } if *path == queued),
    )
    .await;

    // Then the running one: the queue moves on.
    rig.handle.send(Command::Cancel(slow.clone()));
    let running = slow.clone();
    rig.wait(
        "running upload cancelled",
        move |e| matches!(e, Event::Cancelled { path } if *path == running),
    )
    .await;
    rig.uploaded(&last).await;
    assert_eq!(rig.fake.calls(), ["slow.mp4", "last.mp4"]);
    assert!(!rig.seen.iter().any(|e| matches!(e, Event::Failed { .. })));
    let state = rig.state();
    assert_eq!(state.items.len(), 1);
    assert!(state.items.contains_key(&StateFile::key(&last)));
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_with_an_upload_in_flight_cancels_it_and_returns_promptly() {
    let mut rig = rig();
    rig.fake.set("big.mp4", Behaviour::Stall);
    let big = rig.file("big.mp4", 50_000);
    rig.handle.send(Command::Upload(big.clone()));
    let fake = rig.fake.clone();
    until("the upload to start", || !fake.calls().is_empty()).await;

    let started = Instant::now();
    let stopped = rig.handle.shutdown();
    let took = started.elapsed();
    assert!(stopped, "the worker thread ended and was joined");
    assert!(took < Duration::from_secs(5), "shutdown took {took:?}");
    rig.seen.extend(rig.handle.poll());
    assert!(!rig.seen.iter().any(|e| matches!(e, Event::Uploaded { .. })));
    assert!(rig.state().items.is_empty(), "a cancelled upload is not recorded");
    // Shutting down again is harmless.
    assert!(rig.handle.shutdown());
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_does_not_wait_for_an_uploader_that_ignores_cancellation() {
    let mut rig = rig_at(Duration::from_millis(400), None, None);
    rig.fake.set("big.mp4", Behaviour::Ignore);
    let big = rig.file("big.mp4", 50_000);
    rig.handle.send(Command::Upload(big));
    let fake = rig.fake.clone();
    until("the upload to start", || !fake.calls().is_empty()).await;
    let started = Instant::now();
    assert!(rig.handle.shutdown());
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn copy_link_rebuilds_the_link_from_the_keyring_and_notices_a_changed_file() {
    let mut rig = rig();
    let shot = rig.file("shot.png", 3000);

    // Not uploaded yet: nothing to copy.
    rig.handle.send(Command::CopyLink(shot.clone()));
    rig.wait("stale", |e| matches!(e, Event::Stale { .. })).await;

    rig.handle.send(Command::Upload(shot.clone()));
    rig.uploaded(&shot).await;
    rig.handle.send(Command::CopyLink(shot.clone()));
    let Event::Link { url, .. } = rig.wait("Link", |e| matches!(e, Event::Link { .. })).await else {
        unreachable!()
    };
    assert_eq!(url, format!("{ORIGIN}/share/{KEY}/photos/asset-shot.png"));

    // Without the key in the keyring there is no link, and the error does not invent one.
    rig.store.delete("kielbox-uploader-immich-share-key").unwrap();
    rig.handle.send(Command::CopyLink(shot.clone()));
    let Event::Failed { message, .. } = rig.wait("Failed", |e| matches!(e, Event::Failed { .. })).await else {
        unreachable!()
    };
    assert!(message.contains("no longer saved"), "{message}");

    std::fs::write(&shot, b"changed").unwrap();
    rig.handle.send(Command::CopyLink(shot));
    rig.wait("stale after edit", |e| matches!(e, Event::Stale { .. }))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_a_link_stores_only_its_secret_and_a_new_link_starts_a_fresh_history() {
    let store = Arc::new(InMemorySecretStore::new());
    store.set("kielbox-uploader-immich-share-slug", "old-slug").unwrap();
    let mut rig = rig_at(SHUTDOWN_GRACE, None, Some(store.clone()));
    rig.wait("no key yet", |e| matches!(e, Event::Credentials { saved_in: None }))
        .await;

    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: ORIGIN.into(),
        credential: Credential::Key(KEY.into()),
    });
    let Event::Saved(result) = rig.wait("Saved", |e| matches!(e, Event::Saved(_))).await else {
        unreachable!()
    };
    let saved = result.unwrap();
    assert_eq!(saved.destination, destination());
    assert_eq!(saved.saved_in, "test store");
    assert!(saved.changed);
    assert_eq!(
        store.get("kielbox-uploader-immich-share-key").unwrap().as_deref(),
        Some(KEY)
    );
    assert_eq!(
        store.get("kielbox-uploader-immich-share-slug").unwrap().as_deref(),
        Some("old-slug"),
        "kept until the UI has saved preferences"
    );
    rig.handle.send(Command::FinishLink { keep: true });
    rig.wait("key saved", |e| {
        matches!(e, Event::Credentials { saved_in: Some(_) })
    })
    .await;
    assert_eq!(
        store.get("kielbox-uploader-immich-share-slug").unwrap(),
        None,
        "the other kind of link is forgotten"
    );

    let shot = rig.file("shot.png", 10);
    rig.handle.send(Command::Upload(shot.clone()));
    rig.uploaded(&shot).await;
    let first = state_path(&rig.state_dir(), &destination(), &*store);
    assert!(first.exists());

    // Another link on the same server: same settings, a different history.
    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: ORIGIN.into(),
        credential: Credential::Key("second-key".into()),
    });
    rig.wait("Saved again", |e| matches!(e, Event::Saved(Ok(_)))).await;
    rig.handle.send(Command::FinishLink { keep: true });
    assert_eq!(rig.loaded().await, 0);
    assert_ne!(state_path(&rig.state_dir(), &destination(), &*store), first);

    // The same link again changes nothing: the history stays.
    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: ORIGIN.into(),
        credential: Credential::Key("second-key".into()),
    });
    let Event::Saved(Ok(again)) = rig.wait("Saved", |e| matches!(e, Event::Saved(_))).await else {
        unreachable!()
    };
    assert!(!again.changed);
    rig.handle.send(Command::FinishLink { keep: true });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_whose_preferences_were_not_saved_is_rolled_back() {
    let store = Arc::new(InMemorySecretStore::new());
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    let mut rig = rig_at(SHUTDOWN_GRACE, None, Some(store.clone()));
    assert_eq!(rig.loaded().await, 0);
    let first = rig.file("first.png", 10);
    rig.handle.send(Command::Upload(first.clone()));
    rig.uploaded(&first).await;

    // A slug link: stored, but nothing else changes until the UI answers.
    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: "https://other.example.com".into(),
        credential: Credential::Slug("new-slug".into()),
    });
    rig.wait("Saved", |e| matches!(e, Event::Saved(Ok(_)))).await;
    let held = rig.file("held.png", 10);
    rig.handle.send(Command::Upload(held.clone()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(rig.fake.calls(), ["first.png"], "uploads wait for the UI's answer");

    // Saving preferences failed: the keyring and the worker stay on the old link.
    rig.handle.send(Command::FinishLink { keep: false });
    rig.uploaded(&held).await;
    assert_eq!(store.get("kielbox-uploader-immich-share-key").unwrap().as_deref(), Some(KEY));
    assert_eq!(store.get("kielbox-uploader-immich-share-slug").unwrap(), None, "undone");
    assert_eq!(rig.state().items.len(), 2, "both went to the old destination's history");
    assert!(
        !rig.seen.iter().any(|e| matches!(e, Event::Loaded { .. })),
        "the old destination was never unloaded"
    );

    // A key link replacing a key: the old key comes back.
    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: ORIGIN.into(),
        credential: Credential::Key("replacement".into()),
    });
    rig.wait("Saved", |e| matches!(e, Event::Saved(Ok(_)))).await;
    assert_eq!(
        store.get("kielbox-uploader-immich-share-key").unwrap().as_deref(),
        Some("replacement")
    );
    rig.handle.send(Command::FinishLink { keep: false });
    rig.handle.send(Command::CopyLink(first.clone()));
    let Event::Link { url, .. } = rig.wait("Link", |e| matches!(e, Event::Link { .. })).await else {
        unreachable!()
    };
    assert_eq!(url, format!("{ORIGIN}/share/{KEY}/photos/asset-first.png"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_check_of_a_replaced_link_is_not_reported() {
    let mut rig = rig();
    assert_eq!(rig.loaded().await, 0);
    *rig.fake.check_delay.lock().unwrap() = Duration::from_millis(300);
    rig.handle.send(Command::Check);
    tokio::time::sleep(Duration::from_millis(50)).await;
    rig.handle.send(Command::SaveLink {
        id: DEFAULT_ID.into(),
        origin: ORIGIN.into(),
        credential: Credential::Key("another".into()),
    });
    rig.wait("Saved", |e| matches!(e, Event::Saved(Ok(_)))).await;
    rig.handle.send(Command::FinishLink { keep: true });
    rig.loaded().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    rig.seen.extend(rig.handle.poll());
    assert!(
        !rig.seen.iter().any(|e| matches!(e, Event::Checked(_))),
        "the old link's check result is dropped"
    );
    // A new check works.
    *rig.fake.check_delay.lock().unwrap() = Duration::ZERO;
    rig.handle.send(Command::Check);
    let Event::Checked(result) = rig.wait("Checked", |e| matches!(e, Event::Checked(_))).await
    else {
        unreachable!()
    };
    assert!(result.is_ok(), "{:?}", result.err());
}

#[tokio::test(flavor = "multi_thread")]
async fn check_reports_the_album_and_remove_forgets_secrets_and_history() {
    let mut rig = rig();
    rig.handle.send(Command::Check);
    let Event::Checked(result) = rig.wait("Checked", |e| matches!(e, Event::Checked(_))).await else {
        unreachable!()
    };
    assert_eq!(result.unwrap().album_name.as_deref(), Some("Trip"));
    assert!(rig.fake.calls().is_empty(), "a check uploads nothing");

    let shot = rig.file("shot.png", 10);
    rig.handle.send(Command::Upload(shot.clone()));
    rig.uploaded(&shot).await;
    assert!(rig.state_dir().read_dir().unwrap().next().is_some());

    rig.handle.send(Command::Configure { destination: None, proxy: Default::default() });
    rig.handle.send(Command::Remove(DEFAULT_ID.into()));
    rig.wait("disconnected", |e| matches!(e, Event::Credentials { saved_in: None }))
        .await;
    assert_eq!(rig.store.get("kielbox-uploader-immich-share-key").unwrap(), None);
    assert!(rig.state_dir().read_dir().unwrap().next().is_none());

    rig.handle.send(Command::Check);
    let Event::Checked(result) = rig.wait("Checked", |e| matches!(e, Event::Checked(_))).await else {
        unreachable!()
    };
    assert!(result.unwrap_err().contains("share link"));
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_formats_and_missing_destinations_fail_without_uploading() {
    let mut rig = rig();
    let project = rig.file("edit.ssxe", 10);
    rig.handle.send(Command::Upload(project));
    let Event::Failed { message, .. } = rig.wait("Failed", |e| matches!(e, Event::Failed { .. })).await else {
        unreachable!()
    };
    assert!(message.contains("does not accept"), "{message}");

    let broken = rig.file("broken.png", 10);
    rig.fake.set("broken.png", Behaviour::Fail);
    rig.handle.send(Command::Upload(broken));
    let Event::Failed { message, .. } = rig.wait("Failed", |e| matches!(e, Event::Failed { .. })).await else {
        unreachable!()
    };
    assert!(message.contains("the server said no"), "{message}");

    rig.handle.send(Command::Configure { destination: None, proxy: Default::default() });
    rig.wait("disconnected", |e| matches!(e, Event::Credentials { saved_in: None }))
        .await;
    let clip = rig.file("clip.mp4", 10);
    rig.handle.send(Command::Upload(clip));
    let Event::Failed { message, .. } = rig.wait("Failed", |e| matches!(e, Event::Failed { .. })).await else {
        unreachable!()
    };
    assert!(message.contains("share link"), "{message}");
    assert_eq!(rig.fake.calls(), ["broken.png"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_production_uploader_sends_the_key_from_the_keyring_as_a_header() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .and(header("x-immich-share-key", KEY))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"id": "asset-9", "status": "created"})),
        )
        .mount(&server)
        .await;
    // Read before the first upload; a password-protected link would be refused here.
    Mock::given(method("GET"))
        .and(path("/api/shared-links/me"))
        .and(header("x-immich-share-key", KEY))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"type": "ALBUM", "allowUpload": true})),
        )
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(InMemorySecretStore::new());
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    let secrets = store.clone();
    let mut handle = Handle::spawn(WorkerConfig {
        state_dir: dir.path().join("projects"),
        secrets: Box::new(move || Secrets {
            store: secrets,
            location: "test store".into(),
        }),
        make_uploader: Arc::new(build_uploader),
        make_context: Arc::new(|_| {
            upload::http::client_builder()
                .map_err(|e| e.to_string())?
                .no_proxy()
                .build()
                .map(UploadContext::new)
                .map_err(|e| e.to_string())
        }),
        wake: Arc::new(|| {}),
        grace: SHUTDOWN_GRACE,
    })
    .unwrap();
    let destination =
        immich_destination(DEFAULT_ID, &server.uri(), &Credential::Key(KEY.into()));
    handle.send(Command::Configure { destination: Some(destination), proxy: Default::default() });
    let shot = dir.path().join("shot.png");
    std::fs::write(&shot, b"\x89PNG fake").unwrap();
    handle.send(Command::Upload(shot.clone()));
    let deadline = Instant::now() + Duration::from_secs(20);
    let (asset_id, link) = loop {
        let found = handle.poll().into_iter().find_map(|e| match e {
            Event::Uploaded { asset_id, link, .. } => Some(Ok((asset_id, link))),
            Event::Failed { message, .. } => Some(Err(message)),
            _ => None,
        });
        if let Some(found) = found {
            break found.unwrap();
        }
        assert!(Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(asset_id, "asset-9");
    assert_eq!(
        link.as_deref(),
        Some(format!("{}/share/{KEY}/photos/asset-9", server.uri()).as_str())
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2, "the link, then the upload");
    assert!(requests.iter().all(|r| !r.url.as_str().contains(KEY)), "never in the URL");
    handle.shutdown();
}

// ---- proxy ------------------------------------------------------------------------------

fn manual_proxy(url: &str) -> upload::ProxyConfig {
    upload::ProxyConfig {
        mode: upload::ProxyMode::Manual,
        url: url.to_owned(),
        ..upload::ProxyConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_change_applies_to_the_next_upload_and_spares_the_running_one() {
    let built = Arc::new(Mutex::new(Vec::<upload::ProxyMode>::new()));
    let seen = built.clone();
    let mut rig = rig_with(
        SHUTDOWN_GRACE,
        None,
        None,
        Arc::new(move |proxy| {
            seen.lock().unwrap().push(proxy.mode());
            upload::build_http_client_with(proxy)
                .map(UploadContext::new)
                .map_err(|e| e.to_string())
        }),
    );
    rig.loaded().await;
    let first = rig.file("first.png", 10);
    rig.handle.send(Command::Upload(first.clone()));
    rig.uploaded(&first).await;
    // The same proxy again is not a change: the client is reused.
    rig.handle.send(Command::Configure {
        destination: Some(destination()),
        proxy: Default::default(),
    });
    rig.fake.set("slow.mp4", Behaviour::Stall);
    let slow = rig.file("slow.mp4", 10);
    rig.handle.send(Command::Upload(slow.clone()));
    let fake = rig.fake.clone();
    until("the slow upload to start", || fake.calls().len() == 2).await;
    assert_eq!(*built.lock().unwrap(), [upload::ProxyMode::System]);

    // A new proxy neither cancels the running upload nor touches the destination.
    rig.handle.send(Command::Configure {
        destination: Some(destination()),
        proxy: manual_proxy("http://127.0.0.1:9"),
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    rig.seen.extend(rig.handle.poll());
    assert!(
        !rig.seen.iter().any(|e| matches!(e, Event::Cancelled { .. } | Event::Loaded { .. })),
        "the running upload keeps going"
    );
    assert_eq!(rig.fake.running.load(Ordering::SeqCst), 1);
    rig.handle.send(Command::Cancel(slow.clone()));
    rig.wait("cancelled", |e| matches!(e, Event::Cancelled { .. })).await;

    // The next upload builds a client for the new proxy.
    let next = rig.file("next.png", 10);
    rig.handle.send(Command::Upload(next.clone()));
    rig.uploaded(&next).await;
    assert_eq!(
        *built.lock().unwrap(),
        [upload::ProxyMode::System, upload::ProxyMode::Manual]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_password_fixed_in_the_keyring_applies_without_a_restart() {
    let built = Arc::new(AtomicUsize::new(0));
    let count = built.clone();
    let mut rig = rig_with(
        SHUTDOWN_GRACE,
        None,
        None,
        Arc::new(move |proxy| {
            count.fetch_add(1, Ordering::SeqCst);
            upload::build_http_client_with(proxy)
                .map(UploadContext::new)
                .map_err(|e| e.to_string())
        }),
    );
    rig.loaded().await;
    rig.store.set("corp-proxy", "wrong").unwrap();
    rig.handle.send(Command::Configure {
        destination: Some(destination()),
        proxy: upload::ProxyConfig {
            username: "me".into(),
            password: "keyring:corp-proxy".into(),
            ..manual_proxy("http://127.0.0.1:9")
        },
    });
    let first = rig.file("first.png", 10);
    rig.handle.send(Command::Upload(first.clone()));
    rig.uploaded(&first).await;
    let second = rig.file("second.png", 10);
    rig.handle.send(Command::Upload(second.clone()));
    rig.uploaded(&second).await;
    assert_eq!(built.load(Ordering::SeqCst), 1, "same password: the client is reused");

    // The configuration still names only `keyring:corp-proxy`; the secret behind it changes.
    rig.store.set("corp-proxy", "right").unwrap();
    let third = rig.file("third.png", 10);
    rig.handle.send(Command::Upload(third.clone()));
    rig.uploaded(&third).await;
    assert_eq!(built.load(Ordering::SeqCst), 2, "a new password builds a new client");
}

/// Upload a new file `name` in `dir` and wait for the asset id or the failure message.
async fn outcome(handle: &Handle, dir: &Path, name: &str) -> Result<String, String> {
    let shot = dir.join(name);
    std::fs::write(&shot, b"\x89PNG fake").unwrap();
    handle.send(Command::Upload(shot));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let found = handle.poll().into_iter().find_map(|e| match e {
            Event::Uploaded { asset_id, .. } => Some(Ok(asset_id)),
            Event::Failed { message, .. } => Some(Err(message)),
            _ => None,
        });
        if let Some(found) = found {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn immich_uploads_go_through_the_configured_proxy_with_its_keyring_password() {
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    // The mock plays the proxy; the Immich server's own name does not resolve.
    let proxy = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/shared-links/me"))
        .and(header("x-immich-share-key", KEY))
        // base64("me:pw")
        .and(header("proxy-authorization", "Basic bWU6cHc="))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"type": "ALBUM", "allowUpload": true})),
        )
        .mount(&proxy)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/assets"))
        .and(header("proxy-authorization", "Basic bWU6cHc="))
        .respond_with(
            ResponseTemplate::new(201)
                .set_body_json(serde_json::json!({"id": "asset-9", "status": "created"})),
        )
        .mount(&proxy)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(InMemorySecretStore::new());
    store.set("kielbox-uploader-immich-share-key", KEY).unwrap();
    store.set("corp-proxy", "pw").unwrap();
    let secrets = store.clone();
    // The production client factory, so the proxy goes the way the app sends it; the state
    // lives in a temporary folder.
    let mut handle = Handle::spawn(WorkerConfig {
        state_dir: dir.path().join("projects"),
        secrets: Box::new(move || Secrets {
            store: secrets,
            location: "test store".into(),
        }),
        ..WorkerConfig::production(Arc::new(|| {}))
    })
    .unwrap();
    let destination = immich_destination(
        DEFAULT_ID,
        "http://immich.invalid:2283",
        &Credential::Key(KEY.into()),
    );
    let through = upload::ProxyConfig {
        username: "me".into(),
        password: "keyring:corp-proxy".into(),
        ..manual_proxy(&proxy.uri())
    };
    let configure = |proxy: &upload::ProxyConfig| Command::Configure {
        destination: Some(destination.clone()),
        proxy: proxy.clone(),
    };
    handle.send(configure(&through));
    assert_eq!(outcome(&handle, dir.path(), "a.png").await.unwrap(), "asset-9");
    let posts = |reqs: Vec<wiremock::Request>| {
        reqs.iter().filter(|r| r.method.as_str() == "POST").count()
    };
    assert_eq!(posts(proxy.received_requests().await.unwrap()), 1);

    // Direct: the same destination, a new client; the name does not resolve.
    let direct = upload::ProxyConfig { mode: upload::ProxyMode::None, ..Default::default() };
    handle.send(configure(&direct));
    assert!(outcome(&handle, dir.path(), "b.png").await.is_err(), "no proxy, no host");
    assert_eq!(posts(proxy.received_requests().await.unwrap()), 1);

    // A missing proxy password fails clearly instead of going out unauthenticated.
    store.delete("corp-proxy").unwrap();
    handle.send(configure(&through));
    let message = outcome(&handle, dir.path(), "c.png").await.unwrap_err();
    assert!(message.contains("not in the credential store"), "{message}");
    assert_eq!(posts(proxy.received_requests().await.unwrap()), 1);
    handle.shutdown();
}
