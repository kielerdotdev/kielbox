//! Upload worker: one named thread that owns a current-thread Tokio runtime, takes
//! [`Command`]s from the UI, runs a single upload at a time through the configured
//! [`upload::Uploader`] and reports [`Event`]s back.
//!
//! The UI never touches the network, the keyring or the state file; it sends commands and
//! polls events. Everything here is platform independent so the queue, the state file and the
//! shutdown path are tested on any host (see `uploads_tests.rs`).
//!
//! The destination comes from preferences as `{id, kind, settings}` and is built with the
//! CLI's `[uploaders.NAME]` schema (`toolkit_services::upload::config`), so secrets are
//! `keyring:<name>` references resolved through the secret store at upload time.
//!
//! The state file (`projects/uploads-<id>-<fingerprint>.json`) lives next to
//! `preferences.json` but is a separate file with a single writer, this worker. It must not go
//! through the preferences barrier protocol. It holds only the remote asset id per file; the
//! viewer link contains the share key, so it is rebuilt from the keyring when it is copied.
use crate::preferences::Destination;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::mpsc as tmpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;
use upload::{
    CheckReport, ProgressSink, SecretStore, UploadContext, UploadError, UploadKind,
    UploadRequest, UploadResult, Uploader,
    immich::{self, Credential},
};

/// Folder of the per-destination state files, next to `projects/preferences.json`.
pub const STATE_DIR: &str = "projects";
/// How long the worker waits for in-flight work on shutdown.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(9);
const STATE_VERSION: u32 = 1;
/// The only destination kind the settings page offers today.
pub const IMMICH: &str = "immich";
/// Id of the destination the settings page creates.
pub const DEFAULT_ID: &str = "immich";
const KEYRING_PREFIX: &str = "keyring:";

// ---- local state file -------------------------------------------------------------------

/// Size and modification time of a file: what makes an upload record stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub size: u64,
    pub modified_ms: i64,
}

pub fn unix_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

impl Stamp {
    /// Worker-only: reads the file system.
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        Ok(Self {
            size: metadata.len(),
            modified_ms: unix_ms(metadata.modified()?),
        })
    }
}

/// What the state file remembers about one uploaded file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The id the destination gave the upload (Immich: the asset id).
    pub asset_id: String,
    /// `created` or `duplicate` for Immich; empty when the destination does not say.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub status: String,
    pub size: u64,
    pub modified_ms: i64,
}
impl Entry {
    /// An entry counts as uploaded only while the file is the one that was uploaded.
    pub fn matches(&self, stamp: Stamp) -> bool {
        self.size == stamp.size && self.modified_ms == stamp.modified_ms
    }
}

/// `{version: 1, items: {<path>: {asset_id, status?, size, modified_ms}}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    pub version: u32,
    pub items: BTreeMap<String, Entry>,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            items: BTreeMap::new(),
        }
    }
}
impl StateFile {
    pub fn key(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    /// A missing file is an empty state. An unreadable, corrupt or newer-version file is moved
    /// aside (so a later save cannot destroy it) and reported in the warning.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => {
                return (
                    Self::default(),
                    Some(format!("Upload history could not be read: {e}")),
                );
            }
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(state) if state.version == STATE_VERSION => (state, None),
            _ => {
                let aside = path.with_extension("json.unreadable");
                let moved = std::fs::rename(path, &aside).is_ok();
                (
                    Self::default(),
                    Some(format!(
                        "Upload history was not understood{}; uploaded files may be offered again.",
                        if moved { " and was set aside" } else { "" }
                    )),
                )
            }
        }
    }

    /// Atomic: write a temporary file next to the target, sync it, rename over the target.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        let folder = parent.unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(folder)?;
        let mut temp = tempfile::NamedTempFile::new_in(folder)?;
        serde_json::to_writer_pretty(&mut temp, self).map_err(std::io::Error::other)?;
        temp.flush()?;
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }

    /// The entry for `path`, only while the file still has the uploaded size and mtime.
    pub fn current(&self, path: &Path, stamp: Stamp) -> Option<&Entry> {
        self.items
            .get(&Self::key(path))
            .filter(|entry| entry.matches(stamp))
    }

    /// Entries whose files still match, for the UI. Missing or changed files are left in the
    /// file (a drive may only be disconnected) but not reported.
    pub fn snapshot(&self) -> Vec<(PathBuf, Known)> {
        self.items
            .iter()
            .filter_map(|(key, entry)| {
                let path = PathBuf::from(key);
                let stamp = Stamp::of(&path).ok()?;
                entry.matches(stamp).then(|| (path, Known::from(entry)))
            })
            .collect()
    }
}

/// What the UI knows about an uploaded file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Known {
    pub asset_id: String,
    pub size: u64,
    pub modified_ms: i64,
}
impl From<&Entry> for Known {
    fn from(entry: &Entry) -> Self {
        Self {
            asset_id: entry.asset_id.clone(),
            size: entry.size,
            modified_ms: entry.modified_ms,
        }
    }
}

// ---- destinations -----------------------------------------------------------------------

/// Keyring entry holding the share key (or slug) of destination `id`.
pub fn secret_name(id: &str, credential: &Credential) -> String {
    match credential {
        Credential::Key(_) => format!("kielbox-uploader-{id}-share-key"),
        Credential::Slug(_) => format!("kielbox-uploader-{id}-share-slug"),
    }
}

fn secret_names(id: &str) -> [String; 2] {
    [
        secret_name(id, &Credential::Key(String::new())),
        secret_name(id, &Credential::Slug(String::new())),
    ]
}

/// The Immich destination `id` for a pasted link: the origin in settings, the key or slug
/// only as a keyring reference.
pub fn immich_destination(id: &str, origin: &str, credential: &Credential) -> Destination {
    let mut settings = BTreeMap::new();
    settings.insert("server".to_owned(), origin.to_owned());
    settings.insert(
        credential.config_key().to_owned(),
        format!("{KEYRING_PREFIX}{}", secret_name(id, credential)),
    );
    Destination {
        id: id.to_owned(),
        kind: IMMICH.to_owned(),
        settings,
    }
}

/// The `[uploaders.<id>]` table `toolkit_services::upload::config::build` reads.
pub fn config_table(destination: &Destination) -> toml::Table {
    let mut table = toml::Table::new();
    table.insert("type".into(), toml::Value::String(destination.kind.clone()));
    for (key, value) in &destination.settings {
        table.insert(key.clone(), toml::Value::String(value.clone()));
    }
    table
}

/// User-facing name of a destination kind.
pub fn kind_label(kind: &str) -> &str {
    match kind {
        IMMICH => "Immich",
        other => other,
    }
}

/// Whether `path` can go to a destination of `kind`. Immich has its own list (a `.ssxe`
/// project is refused); anything else takes what the Library calls a capture.
pub fn accepts(kind: &str, path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default();
    match kind {
        IMMICH => immich::accepts_extension(&ext),
        _ => upload_kind(path).is_some(),
    }
}

/// Library category to upload kind: screenshots are images, recordings and replays are video.
pub fn upload_kind(path: &Path) -> Option<UploadKind> {
    use crate::recordings::{CaptureKind, capture_kind};
    match capture_kind(path)? {
        CaptureKind::Screenshot => {
            let project = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ssxe"));
            (!project).then_some(UploadKind::Image)
        }
        CaptureKind::Recording | CaptureKind::Replay => Some(UploadKind::Video),
    }
}

/// The share credential of an Immich destination, read from the secret store.
fn immich_credential(
    destination: &Destination,
    store: &dyn SecretStore,
) -> Result<Option<Credential>, String> {
    let read = |key: &str| -> Result<Option<String>, String> {
        let Some(name) = destination
            .settings
            .get(key)
            .and_then(|v| v.strip_prefix(KEYRING_PREFIX))
        else {
            return Ok(None);
        };
        store
            .get(name.trim())
            .map(|v| v.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()))
            .map_err(|e| e.to_string())
    };
    if let Some(key) = read("share_key")? {
        return Ok(Some(Credential::Key(key)));
    }
    Ok(read("share_slug")?.map(Credential::Slug))
}

/// Keyring entry of the random key that [`fingerprint`] hashes with.
pub const STATE_KEY_NAME: &str = "kielbox-uploader-state-key";

/// The random key of [`fingerprint`], created on first use. Without it a state file's name
/// would be an unsalted hash of a short, guessable slug and the known server. When it cannot
/// be stored, a key for this session only is used (history then starts afresh next time,
/// like the secret itself in a memory-only store).
fn state_key(store: &dyn SecretStore) -> String {
    if let Ok(Some(key)) = store.get(STATE_KEY_NAME)
        && !key.trim().is_empty()
    {
        return key.trim().to_owned();
    }
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let mut bytes = [0u8; 32];
    if getrandom::fill(&mut bytes).is_err() {
        // Not expected on any supported OS; the session key below is still unique per run.
        bytes[..16].copy_from_slice(&std::process::id().to_le_bytes().repeat(4));
    }
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    if store.set(STATE_KEY_NAME, &key).is_ok()
        && store.get(STATE_KEY_NAME).ok().flatten().as_deref() == Some(key.as_str())
    {
        return key;
    }
    SESSION.get_or_init(|| key).clone()
}

/// Identifies one configuration of a destination without revealing its secrets: a SHA-256
/// keyed with [`state_key`] over the kind, the settings and the values of the secrets they
/// reference. A different server, credential kind or share link gives a different state
/// file, and nobody without the keyring can test guesses of a slug against the file name.
pub fn fingerprint(destination: &Destination, store: &dyn SecretStore) -> String {
    let mut hash = Sha256::new();
    hash.update(state_key(store).as_bytes());
    hash.update([0]);
    hash.update(destination.kind.as_bytes());
    for (key, value) in &destination.settings {
        hash.update([0]);
        hash.update(key.as_bytes());
        hash.update([0]);
        hash.update(value.as_bytes());
        if let Some(name) = value.strip_prefix(KEYRING_PREFIX) {
            let secret = store.get(name.trim()).ok().flatten().unwrap_or_default();
            hash.update([0]);
            hash.update(secret.trim().as_bytes());
        }
    }
    format!("{:x}", hash.finalize())[..32].to_owned()
}

fn safe_id(id: &str) -> String {
    id.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// `<dir>/uploads-<id>-<fingerprint>.json`.
pub fn state_path(dir: &Path, destination: &Destination, store: &dyn SecretStore) -> PathBuf {
    dir.join(format!(
        "uploads-{}-{}.json",
        safe_id(&destination.id),
        fingerprint(destination, store)
    ))
}

/// Remove every state file of destination `id` from `dir`.
fn remove_state_files(dir: &Path, id: &str) -> std::io::Result<()> {
    let prefix = format!("uploads-{}-", safe_id(id));
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) && name.contains(".json") {
            std::fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

// ---- Kielbox Cloud cleanup ----------------------------------------------------------------

/// Shown once after the preview build's Cloud settings were removed.
pub const CLOUD_REMOVED_NOTICE: &str =
    "Kielbox Cloud was removed. Uploads now go to destinations you run, such as Immich.";

/// Keyring entry the preview build kept the Cloud service token in, for the origin `url`.
/// The normalisation is the one the removed `normalize_url` applied before hashing, so the
/// hash matches what was stored.
pub fn legacy_cloud_key(url: &str) -> Option<String> {
    let url = url::Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let origin = url.origin().ascii_serialization();
    Some(format!("kielbox-cloud-{:x}", Sha256::digest(origin.as_bytes())))
}

/// Keyring entries of the Cloudflare Access service token that preview builds from
/// 2026-11-11 to 2026-12-03 stored without an origin scope.
pub const LEGACY_CLOUD_UNSCOPED: [&str; 2] =
    ["kielbox-cloud-client-id", "kielbox-cloud-client-secret"];

/// Delete what the preview build's Kielbox Cloud left behind: the service token of
/// `cloud_url` in `store` (and the unscoped one of older previews) and
/// `projects/cloud*.json*` in `dir`. Returns what could not be removed, one sentence each.
pub fn remove_legacy_cloud(cloud_url: &str, dir: &Path, store: &dyn SecretStore) -> Vec<String> {
    let mut problems = Vec::new();
    let scoped = legacy_cloud_key(cloud_url);
    for key in scoped.iter().map(String::as_str).chain(LEGACY_CLOUD_UNSCOPED) {
        // A missing entry is Ok.
        if let Err(e) = store.delete(key) {
            problems.push(format!("The old Cloud token could not be removed: {e}"));
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("cloud")
                && name.contains(".json")
                && let Err(e) = std::fs::remove_file(entry.path())
            {
                problems.push(format!("Could not remove {name}: {e}"));
            }
        }
    }
    problems
}

// ---- queue ------------------------------------------------------------------------------

/// First in, first out; one upload runs at a time.
#[derive(Debug, Default)]
pub struct Queue {
    waiting: VecDeque<PathBuf>,
    active: Option<PathBuf>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// It had not started and is gone.
    Waiting,
    /// It is running; the caller must cancel its token.
    Active,
    Unknown,
}
impl Queue {
    /// False when the path is already running or waiting.
    pub fn enqueue(&mut self, path: PathBuf) -> bool {
        if self.active.as_ref() == Some(&path) || self.waiting.contains(&path) {
            return false;
        }
        self.waiting.push_back(path);
        true
    }
    /// Starts the oldest waiting path unless one is already running.
    pub fn next(&mut self) -> Option<PathBuf> {
        if self.active.is_some() {
            return None;
        }
        self.active = self.waiting.pop_front();
        self.active.clone()
    }
    /// The running upload ended.
    pub fn finish(&mut self) {
        self.active = None;
    }
    pub fn cancel(&mut self, path: &Path) -> Removed {
        if self.active.as_deref() == Some(path) {
            return Removed::Active;
        }
        match self.waiting.iter().position(|p| p == path) {
            Some(index) => {
                self.waiting.remove(index);
                Removed::Waiting
            }
            None => Removed::Unknown,
        }
    }
    #[cfg(test)]
    pub fn active(&self) -> Option<&Path> {
        self.active.as_deref()
    }
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.waiting.len() + usize::from(self.active.is_some())
    }
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---- messages ---------------------------------------------------------------------------

pub enum Command {
    /// Where to upload (`None` = uploads off) and through which proxy. A changed proxy
    /// applies to the next upload or check; a running upload keeps the client it started with.
    Configure {
        destination: Option<Destination>,
        proxy: upload::ProxyConfig,
    },
    /// Store a pasted share link of destination `id`; answered with [`Event::Saved`]. Nothing
    /// switches over yet: uploads wait until the UI answers with [`Command::FinishLink`].
    SaveLink {
        id: String,
        origin: String,
        credential: Credential,
    },
    /// The UI saved preferences with the stored link (`keep`), or could not (`!keep`). Keep:
    /// forget the other credential kind and switch to the link. Otherwise restore what the
    /// keyring held before, and carry on with the previous destination.
    FinishLink {
        keep: bool,
    },
    /// Check the configured destination without uploading anything.
    Check,
    CancelCheck,
    /// Delete the secrets and the upload history of destination `id`.
    Remove(String),
    Upload(PathBuf),
    Cancel(PathBuf),
    /// Rebuild the viewer link of an uploaded file; answered with [`Event::Link`].
    CopyLink(PathBuf),
    Shutdown,
}

/// A share link that was stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedLink {
    pub destination: Destination,
    pub saved_in: String,
    /// False when it is the link already in use (same settings and secret): nothing the UI
    /// knows about uploads changes.
    pub changed: bool,
}

/// A stored link waiting for the UI to save preferences.
struct LinkTxn {
    id: String,
    destination: Destination,
    /// Keyring entry written, and what it held before.
    name: String,
    previous: Option<String>,
    changed: bool,
}

pub enum Event {
    /// The state file was read: files that are still the uploaded version.
    Loaded {
        known: Vec<(PathBuf, Known)>,
        warning: Option<String>,
    },
    /// Whether the destination's secret is saved, and where.
    Credentials {
        saved_in: Option<String>,
    },
    Saved(Result<SavedLink, String>),
    Checked(Result<CheckReport, String>),
    Started {
        path: PathBuf,
    },
    Progress {
        path: PathBuf,
        sent: u64,
        total: Option<u64>,
    },
    Uploaded {
        path: PathBuf,
        asset_id: String,
        size: u64,
        modified_ms: i64,
        /// The viewer link. It may carry the share key: it is for the clipboard only and is
        /// never written to disk.
        link: Option<String>,
    },
    Link {
        path: PathBuf,
        url: String,
    },
    /// The file changed (or vanished) since it was uploaded: the record no longer applies.
    Stale {
        path: PathBuf,
    },
    Cancelled {
        path: PathBuf,
    },
    Failed {
        path: PathBuf,
        message: String,
    },
    /// Something non-fatal, for a notice.
    Warning(String),
}

// ---- worker -----------------------------------------------------------------------------

/// The secret store and a human name for where it keeps secrets.
pub struct Secrets {
    pub store: Arc<dyn SecretStore>,
    pub location: String,
}
impl Secrets {
    /// The OS credential store, or memory for this session when there is none. Probing it can
    /// touch D-Bus or the keychain, so this runs on the worker thread.
    pub fn open_default() -> Self {
        let store = toolkit_services::secrets::LayeredSecretStore::open();
        let location = store
            .status()
            .backend
            .map_or_else(|| "memory (this session only)".to_owned(), str::to_owned);
        Self {
            store: Arc::new(store),
            location,
        }
    }
}

type UploaderFactory = Arc<dyn Fn(&Destination) -> Result<Arc<dyn Uploader>, String> + Send + Sync>;
/// Builds the HTTP client and defaults of uploads and checks for the resolved proxy.
type ContextFactory =
    Arc<dyn Fn(&upload::ResolvedProxy) -> Result<UploadContext, String> + Send + Sync>;

/// The uploader for `destination`, as the CLI builds it: the `[uploaders.<id>]` schema, wrapped
/// in retries (idempotent ones for Immich, which deduplicates on the server).
pub fn build_uploader(destination: &Destination) -> Result<Arc<dyn Uploader>, String> {
    use toolkit_services::upload::{config, wrap_retry};
    let built = config::build(
        &destination.id,
        &config_table(destination),
        Path::new(STATE_DIR),
    )?;
    wrap_retry(built, &upload::RetryPolicy::default())
        .uploader
        .ok_or_else(|| format!("{} cannot upload files.", destination.id))
}

pub struct WorkerConfig {
    /// Folder of the state files.
    pub state_dir: PathBuf,
    /// Built on the worker thread.
    pub secrets: Box<dyn FnOnce() -> Secrets + Send>,
    pub make_uploader: UploaderFactory,
    /// The HTTP client and defaults of every upload, for the configured proxy; built on
    /// first use and again after the proxy changes.
    pub make_context: ContextFactory,
    pub wake: rune::Waker,
    /// How long shutdown waits for the running upload to stop.
    pub grace: Duration,
}
impl WorkerConfig {
    pub fn production(wake: rune::Waker) -> Self {
        Self {
            state_dir: PathBuf::from(STATE_DIR),
            secrets: Box::new(Secrets::open_default),
            make_uploader: Arc::new(build_uploader),
            make_context: Arc::new(|proxy| {
                upload::build_http_client_with(proxy)
                    .map(UploadContext::new)
                    .map_err(|e| e.to_string())
            }),
            wake,
            grace: SHUTDOWN_GRACE,
        }
    }
}

/// UI-side end of the worker.
pub struct Handle {
    commands: tmpsc::UnboundedSender<(tracing::Span, Command)>,
    events: mpsc::Receiver<Event>,
    thread: Option<std::thread::JoinHandle<()>>,
    finished: mpsc::Receiver<()>,
    grace: Duration,
}

impl Handle {
    pub fn spawn(config: WorkerConfig) -> std::io::Result<Self> {
        let (commands, command_rx) = tmpsc::unbounded_channel();
        let (event_tx, events) = mpsc::channel();
        let (finished_tx, finished) = mpsc::channel();
        let grace = config.grace;
        let thread = std::thread::Builder::new()
            .name("kielbox-uploads".into())
            .spawn_traced(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(run(config, command_rx, event_tx)),
                    Err(e) => {
                        let _ = event_tx.send(Event::Warning(format!("Uploads are unavailable: {e}")));
                        (config.wake)();
                    }
                }
                let _ = finished_tx.send(());
            })?;
        Ok(Self {
            commands,
            events,
            thread: Some(thread),
            finished,
            grace,
        })
    }

    /// False when the worker has already stopped.
    pub fn send(&self, command: Command) -> bool {
        self.commands
            .send((tracing::info_span!("uploads.command"), command))
            .is_ok()
    }

    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    pub fn stopped(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    /// Cancel the running upload and wait for the worker to stop. Returns false if it did not
    /// stop in time; the thread is then left behind rather than blocking quit.
    pub fn shutdown(&mut self) -> bool {
        let Some(thread) = self.thread.take() else {
            return true;
        };
        let _ = self
            .commands
            .send((tracing::Span::current(), Command::Shutdown));
        let stopped = matches!(
            self.finished
                .recv_timeout(self.grace + Duration::from_secs(1)),
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected)
        );
        if stopped {
            let _ = thread.join();
        }
        stopped
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handle")
            .field("running", &self.thread.is_some())
            .finish_non_exhaustive()
    }
}

/// Results of spawned tasks, folded into the worker state by its single loop.
enum Done {
    Upload {
        path: PathBuf,
        stamp: Option<Stamp>,
        result: Result<UploadResult, UploadError>,
    },
    /// `generation` is [`Worker::check_generation`] when the check started.
    Check {
        generation: u64,
        result: Result<CheckReport, String>,
    },
}

/// The active destination and what was built from it.
struct Active {
    destination: Destination,
    uploader: Result<Arc<dyn Uploader>, String>,
    state_path: PathBuf,
}

struct Worker {
    state_dir: PathBuf,
    secrets: Arc<Secrets>,
    make_uploader: UploaderFactory,
    make_context: ContextFactory,
    /// Proxy of the HTTP client; [`Command::Configure`] sets it.
    proxy: upload::ProxyConfig,
    /// Built for `proxy` on first use, with the resolved proxy it was built for; dropped when
    /// the proxy changes, and rebuilt when the proxy password in the keyring changes.
    context: Option<(upload::ResolvedProxy, UploadContext)>,
    events: mpsc::Sender<Event>,
    wake: rune::Waker,
    grace: Duration,
    state: StateFile,
    queue: Queue,
    queued_spans: std::collections::HashMap<PathBuf, tracing::Span>,
    active: Option<Active>,
    /// A new destination, applied once the running work has stopped.
    pending: Option<Option<Destination>>,
    check_cancel: Option<CancellationToken>,
    /// Bumped when the destination or its link changes: a check that started before belongs
    /// to the old link and its result is dropped.
    check_generation: u64,
    /// A stored link waiting for [`Command::FinishLink`]; uploads and checks wait for it.
    link: Option<LinkTxn>,
    cancel: Option<CancellationToken>,
    tasks: JoinSet<()>,
    done: tmpsc::UnboundedSender<Done>,
}

async fn run(
    config: WorkerConfig,
    mut commands: tmpsc::UnboundedReceiver<(tracing::Span, Command)>,
    events: mpsc::Sender<Event>,
) {
    let secrets = Arc::new((config.secrets)());
    let (done_tx, mut done_rx) = tmpsc::unbounded_channel();
    let mut worker = Worker {
        state_dir: config.state_dir,
        secrets,
        make_uploader: config.make_uploader,
        make_context: config.make_context,
        proxy: upload::ProxyConfig::default(),
        context: None,
        events,
        wake: config.wake,
        grace: config.grace,
        state: StateFile::default(),
        queue: Queue::default(),
        queued_spans: Default::default(),
        active: None,
        pending: None,
        check_cancel: None,
        check_generation: 0,
        link: None,
        cancel: None,
        tasks: JoinSet::new(),
        done: done_tx,
    };
    loop {
        if worker.tasks.is_empty()
            && done_rx.is_empty()
            && let Some(destination) = worker.pending.take()
        {
            worker.activate(destination);
        }
        worker.start_next();
        tokio::select! {
            command = commands.recv() => match command {
                None | Some((_, Command::Shutdown)) => break,
                Some((span, command)) => span.in_scope(|| worker.command(command)),
            },
            Some(done) = done_rx.recv() => worker.finished(done),
            Some(_) = worker.tasks.join_next(), if !worker.tasks.is_empty() => {}
        }
    }
    // Preferences were not saved with a link still waiting (the UI answers before it shuts
    // down): put the keyring back.
    worker.finish_link(false);
    worker.shut_down(&mut done_rx).await;
}

impl Worker {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        (self.wake)();
    }

    fn activate(&mut self, destination: Option<Destination>) {
        let Some(destination) = destination else {
            self.active = None;
            self.state = StateFile::default();
            self.emit(Event::Loaded {
                known: Vec::new(),
                warning: None,
            });
            self.emit(Event::Credentials { saved_in: None });
            return;
        };
        let state_path = state_path(&self.state_dir, &destination, &*self.secrets.store);
        let (state, warning) = StateFile::load(&state_path);
        self.state = state;
        let saved_in = self.saved_in(&destination);
        self.active = Some(Active {
            uploader: (self.make_uploader)(&destination),
            destination,
            state_path,
        });
        self.emit(Event::Loaded {
            known: self.state.snapshot(),
            warning,
        });
        self.emit(Event::Credentials { saved_in });
    }

    /// Where the destination's secret is, if it has one.
    fn saved_in(&self, destination: &Destination) -> Option<String> {
        let names: Vec<&str> = destination
            .settings
            .values()
            .filter_map(|v| v.strip_prefix(KEYRING_PREFIX))
            .map(str::trim)
            .collect();
        if names.is_empty() {
            return Some(self.secrets.location.clone());
        }
        let from_env = names.iter().all(|name| {
            std::env::var(toolkit_services::secrets::env_var_name(name))
                .is_ok_and(|v| !v.is_empty())
        });
        if from_env {
            return Some("environment".to_owned());
        }
        names
            .iter()
            .all(|name| {
                self.secrets
                    .store
                    .get(name)
                    .ok()
                    .flatten()
                    .is_some_and(|v| !v.trim().is_empty())
            })
            .then(|| self.secrets.location.clone())
    }

    fn save_state(&self) {
        let Some(active) = &self.active else {
            return;
        };
        if let Err(e) = self.state.save(&active.state_path) {
            self.emit(Event::Warning(format!("Upload history could not be saved: {e}")));
        }
    }

    /// Switch to `destination` once the running work has stopped; queued uploads are dropped
    /// and the running one is cancelled.
    fn reconfigure(&mut self, destination: Option<Destination>) {
        for path in self.queue.waiting.drain(..) {
            let _ = self.events.send(Event::Cancelled { path });
        }
        self.queued_spans.clear();
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        self.drop_check();
        self.pending = Some(destination);
    }

    /// Cancel a running check and make sure its result, if already on its way, is dropped.
    fn drop_check(&mut self) {
        if let Some(token) = self.check_cancel.take() {
            token.cancel();
        }
        self.check_generation = self.check_generation.wrapping_add(1);
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Configure { destination, proxy } => {
                if proxy != self.proxy {
                    // The next upload or check builds a client with the new proxy; a running
                    // one keeps the client it started with.
                    self.proxy = proxy;
                    self.context = None;
                }
                let current = match &self.pending {
                    Some(pending) => pending.as_ref(),
                    None => self.active.as_ref().map(|a| &a.destination),
                };
                if current != destination.as_ref() || (self.pending.is_none() && self.active.is_none()) {
                    self.reconfigure(destination);
                }
            }
            Command::SaveLink {
                id,
                origin,
                credential,
            } => {
                // A second paste before the UI answered the first: the first is undone.
                self.finish_link(false);
                let result = self.save_link(&id, &origin, &credential);
                self.emit(Event::Saved(result));
            }
            Command::FinishLink { keep } => self.finish_link(keep),
            Command::Check => self.check(),
            Command::CancelCheck => {
                if let Some(cancel) = &self.check_cancel {
                    cancel.cancel();
                }
            }
            Command::Remove(id) => {
                for name in secret_names(&id) {
                    if let Err(error) = self.secrets.store.delete(&name) {
                        self.emit(Event::Warning(format!(
                            "Could not remove the saved share link: {error}"
                        )));
                    }
                }
                if let Err(error) = remove_state_files(&self.state_dir, &id) {
                    self.emit(Event::Warning(format!(
                        "Could not remove the upload history: {error}"
                    )));
                }
                if self.active.as_ref().is_some_and(|a| a.destination.id == id) {
                    self.state = StateFile::default();
                }
            }
            Command::Upload(path) => {
                if self.pending.is_some() {
                    self.emit(Event::Cancelled { path });
                } else if self.queue.enqueue(path.clone()) {
                    self.queued_spans.insert(path, tracing::Span::current());
                }
            }
            Command::Cancel(path) => match self.queue.cancel(&path) {
                Removed::Waiting => {
                    self.queued_spans.remove(&path);
                    self.emit(Event::Cancelled { path });
                }
                Removed::Active => {
                    if let Some(token) = &self.cancel {
                        token.cancel();
                    }
                }
                Removed::Unknown => {}
            },
            Command::CopyLink(path) => self.copy_link(path),
            Command::Shutdown => {}
        }
    }

    /// Store the link's secret, remembering what the entry held so [`Self::finish_link`] can
    /// put it back. The other credential kind's entry and the active destination stay as
    /// they are until the UI has saved preferences: if that fails, the previous link still
    /// works. Running work is stopped first, since an upload or check of the previous
    /// destination may read the entry being replaced.
    fn save_link(
        &mut self,
        id: &str,
        origin: &str,
        credential: &Credential,
    ) -> Result<SavedLink, String> {
        let destination = immich_destination(id, origin, credential);
        // Fails early on an origin the uploader would refuse, before anything is stored.
        (self.make_uploader)(&destination)?;
        let name = secret_name(id, credential);
        let store = self.secrets.store.clone();
        let previous = store.get(&name).map_err(|e| e.to_string())?;
        let changed = previous.as_deref().map(str::trim) != Some(credential.secret())
            || self.active.as_ref().map(|a| &a.destination) != Some(&destination)
            || self.pending.is_some();
        if changed {
            if let Some(token) = &self.cancel {
                token.cancel();
            }
            self.drop_check();
        }
        store
            .set(&name, credential.secret())
            .map_err(|e| format!("The share link could not be saved: {e}"))?;
        let txn = LinkTxn {
            id: id.to_owned(),
            destination: destination.clone(),
            name: name.clone(),
            previous,
            changed,
        };
        if store.get(&name).map_err(|e| e.to_string())?.as_deref() != Some(credential.secret()) {
            self.link = Some(txn);
            self.finish_link(false);
            return Err("The saved share link is hidden by a credential override.".into());
        }
        self.link = Some(txn);
        Ok(SavedLink {
            destination,
            saved_in: self.secrets.location.clone(),
            changed,
        })
    }

    /// Settle the link [`Self::save_link`] stored: switch to it, or put the keyring back.
    fn finish_link(&mut self, keep: bool) {
        let Some(txn) = self.link.take() else {
            return;
        };
        let store = self.secrets.store.clone();
        if keep {
            for other in secret_names(&txn.id) {
                if other != txn.name {
                    let _ = store.delete(&other);
                }
            }
            if txn.changed {
                // Same settings, new secret: the state file and the uploader change too.
                self.reconfigure(Some(txn.destination));
            }
            return;
        }
        let restored = match &txn.previous {
            Some(value) => store.set(&txn.name, value),
            None => store.delete(&txn.name),
        };
        if let Err(error) = restored {
            self.emit(Event::Warning(format!(
                "The previous share link could not be restored: {error}"
            )));
        }
    }

    fn context(&mut self) -> Result<UploadContext, String> {
        // A manual proxy's password is a keyring reference: a missing one fails the upload
        // with a clear message instead of going out unauthenticated. It is looked up on every
        // upload and check, so a password corrected in the keyring applies without a restart.
        let proxy = self
            .proxy
            .resolve(Some(&*self.secrets.store))
            .map_err(|e| e.to_string())?;
        if let Some((built_for, context)) = &self.context
            && *built_for == proxy
        {
            return Ok(context.clone());
        }
        let context = (self.make_context)(&proxy)?.with_secrets(self.secrets.store.clone());
        self.context = Some((proxy, context.clone()));
        Ok(context)
    }

    fn uploader(&self) -> Result<(Arc<dyn Uploader>, String), String> {
        let active = self
            .active
            .as_ref()
            .ok_or("Paste an Immich share link in Settings, Uploads.")?;
        let uploader = active.uploader.clone()?;
        Ok((uploader, active.destination.kind.clone()))
    }

    fn start_next(&mut self) {
        if self.pending.is_some() || self.link.is_some() {
            return;
        }
        while let Some(path) = self.queue.next() {
            let span = self
                .queued_spans
                .remove(&path)
                .unwrap_or_else(tracing::Span::current);
            let _entered = span.enter();
            let prepared = self.uploader().and_then(|(uploader, kind)| {
                if !accepts(&kind, &path) {
                    return Err(format!(
                        "{} does not accept this file format.",
                        kind_label(&kind)
                    ));
                }
                let upload_kind = upload_kind(&path).unwrap_or(UploadKind::File);
                Ok((uploader, upload_kind, self.context()?))
            });
            match prepared {
                Ok((uploader, kind, context)) => {
                    let token = CancellationToken::new();
                    self.cancel = Some(token.clone());
                    self.emit(Event::Started { path: path.clone() });
                    let sink = Arc::new(Sink {
                        path: path.clone(),
                        events: self.events.clone(),
                        wake: self.wake.clone(),
                    });
                    let context = context.with_progress(sink).with_cancel(token);
                    let done = self.done.clone();
                    self.tasks.spawn(
                        upload_task(uploader, path, kind, context, done).in_current_span(),
                    );
                    return;
                }
                Err(message) => {
                    self.queue.finish();
                    self.emit(Event::Failed { path, message });
                }
            }
        }
    }

    fn check(&mut self) {
        if self.check_cancel.is_some() {
            return;
        }
        if self.pending.is_some() || self.link.is_some() {
            self.emit(Event::Checked(Err(
                "The settings are being applied. Check again in a moment.".into(),
            )));
            return;
        }
        let prepared = self
            .uploader()
            .and_then(|(uploader, _)| Ok((uploader, self.context()?)));
        let (uploader, context) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.emit(Event::Checked(Err(error)));
                return;
            }
        };
        let cancel = CancellationToken::new();
        self.check_cancel = Some(cancel.clone());
        let context = context.with_cancel(cancel.clone());
        let done = self.done.clone();
        let generation = self.check_generation;
        self.tasks.spawn(
            async move {
                let result = tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err("Connection check cancelled.".to_owned()),
                    result = uploader.check(&context) => match result {
                        Ok(Some(report)) => Ok(report),
                        Ok(None) => Ok(CheckReport {
                            summary: "This destination has no connection check; upload a capture to try it.".into(),
                            ..CheckReport::default()
                        }),
                        Err(e) if e.is_cancelled() => Err("Connection check cancelled.".to_owned()),
                        Err(e) => Err(e.to_string()),
                    },
                };
                let _ = done.send(Done::Check { generation, result });
            }
            .in_current_span(),
        );
    }

    fn copy_link(&mut self, path: PathBuf) {
        let current = Stamp::of(&path)
            .ok()
            .and_then(|stamp| self.state.current(&path, stamp))
            .map(|entry| entry.asset_id.clone());
        let Some(asset_id) = current.filter(|id| !id.is_empty()) else {
            self.emit(Event::Stale { path });
            return;
        };
        let link = (|| {
            let active = self
                .active
                .as_ref()
                .ok_or("Paste an Immich share link in Settings, Uploads.")?;
            let destination = &active.destination;
            if destination.kind != IMMICH {
                return Err(format!(
                    "{} has no link to copy.",
                    kind_label(&destination.kind)
                ));
            }
            let origin = destination
                .settings
                .get("server")
                .ok_or("The Immich server address is missing.")?;
            let credential = immich_credential(destination, &*self.secrets.store)?
                .ok_or("The share link is no longer saved. Paste it again in Settings, Uploads.")?;
            Ok::<_, String>(immich::asset_url(origin, &credential, &asset_id))
        })();
        match link {
            Ok(url) => self.emit(Event::Link { path, url }),
            Err(message) => self.emit(Event::Failed { path, message }),
        }
    }

    fn finished(&mut self, done: Done) {
        match done {
            Done::Upload {
                path,
                stamp,
                result,
            } => {
                self.queue.finish();
                self.cancel = None;
                match (result, stamp) {
                    // Switching destinations cancelled this upload; if it finished anyway, it
                    // belongs to the old destination's history, which is no longer loaded.
                    (Ok(_), _) if self.pending.is_some() => self.emit(Event::Cancelled { path }),
                    (Ok(result), Some(stamp)) => {
                        let asset_id = result
                            .extra
                            .get("asset_id")
                            .or_else(|| result.extra.get("id"))
                            .cloned()
                            .unwrap_or_default();
                        let status = result.extra.get("status").cloned().unwrap_or_default();
                        self.state.items.insert(
                            StateFile::key(&path),
                            Entry {
                                asset_id: asset_id.clone(),
                                status,
                                size: stamp.size,
                                modified_ms: stamp.modified_ms,
                            },
                        );
                        self.save_state();
                        self.emit(Event::Uploaded {
                            path,
                            asset_id,
                            size: stamp.size,
                            modified_ms: stamp.modified_ms,
                            link: (!result.url.is_empty()).then_some(result.url),
                        });
                    }
                    (Err(e), _) if e.is_cancelled() => self.emit(Event::Cancelled { path }),
                    (Err(e), _) => self.emit(Event::Failed {
                        path,
                        message: e.to_string(),
                    }),
                    (Ok(_), None) => self.emit(Event::Failed {
                        path,
                        message: "The file could not be read.".into(),
                    }),
                }
            }
            Done::Check { generation, result } => {
                if generation != self.check_generation {
                    // It checked the link that was replaced or removed since; the UI stopped
                    // waiting for it then, and a newer check may be running.
                    return;
                }
                self.check_cancel = None;
                self.emit(Event::Checked(result));
            }
        }
    }

    /// Cancel what is running and give it `grace` to stop.
    async fn shut_down(&mut self, done: &mut tmpsc::UnboundedReceiver<Done>) {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        if let Some(token) = &self.check_cancel {
            token.cancel();
        }
        let _ = tokio::time::timeout(self.grace, async {
            while !self.tasks.is_empty() {
                tokio::select! {
                    Some(result) = done.recv() => self.finished(result),
                    _ = self.tasks.join_next() => {},
                }
            }
        })
        .await;
        while let Ok(result) = done.try_recv() {
            self.finished(result);
        }
        self.tasks.abort_all();
    }
}

struct Sink {
    path: PathBuf,
    events: mpsc::Sender<Event>,
    wake: rune::Waker,
}
impl ProgressSink for Sink {
    fn report(&self, sent: u64, total: Option<u64>) {
        let _ = self.events.send(Event::Progress {
            path: self.path.clone(),
            sent,
            total,
        });
        (self.wake)();
    }
}

async fn upload_task(
    uploader: Arc<dyn Uploader>,
    path: PathBuf,
    kind: UploadKind,
    context: UploadContext,
    done: tmpsc::UnboundedSender<Done>,
) {
    // Taken before the first byte: if the file changes while it uploads, the record will not
    // match the file on disk and the card goes back to "not uploaded".
    let stamp = Stamp::of(&path).ok();
    let result = match stamp {
        Some(_) => {
            let request = UploadRequest::from_path(path.clone(), kind);
            let cancel = context.cancel.clone();
            // An uploader that ignores the token still stops here.
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(UploadError::Cancelled),
                result = uploader.upload(&request, &context) => result,
            }
        }
        None => Err(UploadError::io(
            format!("reading {}", path.display()),
            std::io::Error::from(std::io::ErrorKind::NotFound),
        )),
    };
    let _ = done.send(Done::Upload {
        path,
        stamp,
        result,
    });
}

#[cfg(test)]
#[path = "uploads_tests.rs"]
mod tests;

use telemetry::ThreadBuilderExt as _;

use tracing::Instrument as _;
