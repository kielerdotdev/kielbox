//! Kielbox Cloud worker: one named thread that owns a current-thread Tokio runtime, takes
//! [`Command`]s from the UI, runs a single upload at a time and reports [`Event`]s back.
//!
//! The UI never touches the network, the keyring or `cloud.json`; it sends commands and polls
//! events. Everything here is platform independent so the queue, the state file and the
//! shutdown path are tested on any host (see `cloud_tests.rs`).
//!
//! `cloud.json` lives next to `preferences.json` but is a separate file with a single
//! writer, this worker. It must not go through the preferences barrier protocol.
use bytes::Bytes;
use cloud::{CloudClient, CloudConfig, CloudError, ItemKind, NewUpload, ShareRequest};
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
use upload::{ProgressSink, SecretStore};

/// Secret-store key of the Access service token's client id.
const CLIENT_ID_KEY: &str = "kielbox-cloud-client-id";
/// Secret-store key of the Access service token's client secret.
const CLIENT_SECRET_KEY: &str = "kielbox-cloud-client-secret";
/// Base name for per-origin state files, next to `projects/preferences.json`.
pub const STATE_FILE: &str = "projects/cloud.json";
/// How long the worker waits for in-flight work, including the abort call, on shutdown.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(9);
const STATE_VERSION: u32 = 1;
/// A stored share link this close to its expiry is replaced rather than copied.
const SHARE_EXPIRY_MARGIN_MS: i64 = 60_000;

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

/// A share link created for an uploaded item. `Debug` hides the link: it carries the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRecord {
    pub id: String,
    pub url: String,
    /// Unix milliseconds; `None` = never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}
impl std::fmt::Debug for ShareRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareRecord")
            .field("id", &self.id)
            .field("url", &"<redacted>")
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}
impl ShareRecord {
    fn usable(&self, now_ms: i64) -> bool {
        self.expires_at_ms
            .is_none_or(|at| at.saturating_sub(SHARE_EXPIRY_MARGIN_MS) > now_ms)
    }
}

/// What the state file remembers about one uploaded file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub item_id: String,
    pub size: u64,
    pub modified_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<ShareRecord>,
}
impl Entry {
    /// An entry counts as uploaded only while the file is the one that was uploaded.
    pub fn matches(&self, stamp: Stamp) -> bool {
        self.size == stamp.size && self.modified_ms == stamp.modified_ms
    }
}

/// `cloud.json`: `{version: 1, items: {<path>: {item_id, size, modified_ms, share?}}}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateFile {
    pub version: u32,
    pub items: BTreeMap<String, Entry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending: BTreeMap<String, PendingUpload>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pending_shares: BTreeMap<String, PendingShare>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingShare {
    item_id: String,
    request: ShareRequest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingUpload {
    item_id: String,
    size: u64,
    modified_ms: i64,
}

impl Default for StateFile {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            items: BTreeMap::new(),
            pending: BTreeMap::new(),
            pending_shares: BTreeMap::new(),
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
                    Some(format!("Cloud upload history could not be read: {e}")),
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
                        "Cloud upload history was not understood{}; uploaded files may be offered again.",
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
    pub item_id: String,
    pub size: u64,
    pub modified_ms: i64,
}
impl From<&Entry> for Known {
    fn from(entry: &Entry) -> Self {
        Self {
            item_id: entry.item_id.clone(),
            size: entry.size,
            modified_ms: entry.modified_ms,
        }
    }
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

/// Access service token. `Debug` never prints the secret.
#[derive(Clone, Deserialize, Serialize)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: String,
}
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .finish()
    }
}

pub enum Command {
    /// Where to upload and how long new share links live (0 = never expire).
    Configure {
        url: String,
        share_days: u32,
        /// Proxy for both the API and storage connections.
        proxy: upload::ProxyConfig,
    },
    /// Call `/api/me`. With `credentials`, those are tried first and saved if they work;
    /// without, the saved ones are used.
    Test {
        url: String,
        credentials: Option<Credentials>,
    },
    CancelTest,
    Forget(String),
    Upload(PathBuf),
    Cancel(PathBuf),
    Share(PathBuf),
    /// Revoke the share link of a file. The Library has no button for it yet.
    #[allow(
        dead_code,
        reason = "no UI control sends it yet; covered by the worker tests"
    )]
    Revoke(PathBuf),
    Shutdown,
}

/// A successful connection test.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tested {
    pub url: String,
    pub identity: String,
    /// Where the credentials were saved, when this test saved them.
    pub saved_in: Option<String>,
}

pub enum Event {
    /// The state file was read: files that are still the uploaded version.
    Loaded {
        known: Vec<(PathBuf, Known)>,
        warning: Option<String>,
    },
    /// Whether a service token is saved, and where.
    Credentials {
        saved_in: Option<String>,
    },
    Tested(Result<Tested, String>),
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
        item_id: String,
        size: u64,
        modified_ms: i64,
    },
    Shared {
        path: PathBuf,
        origin: String,
        url: String,
    },
    Revoked {
        path: PathBuf,
    },
    /// The file changed (or vanished) since it was uploaded: the record no longer applies.
    Stale {
        path: PathBuf,
    },
    MissingItem {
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

type ClientFactory = Arc<dyn Fn(CloudConfig) -> Result<CloudClient, CloudError> + Send + Sync>;

pub struct WorkerConfig {
    pub state_path: PathBuf,
    /// Built on the worker thread.
    pub secrets: Box<dyn FnOnce() -> Secrets + Send>,
    pub make_client: ClientFactory,
    pub wake: rune::Waker,
    /// How long shutdown waits for the running upload to abort.
    pub grace: Duration,
}
impl WorkerConfig {
    pub fn production(wake: rune::Waker) -> Self {
        Self {
            state_path: PathBuf::from(STATE_FILE),
            secrets: Box::new(Secrets::open_default),
            make_client: Arc::new(CloudClient::new),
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
            .name("kielbox-cloud".into())
            .spawn_traced(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime.block_on(run(config, command_rx, event_tx)),
                    Err(e) => {
                        let _ = event_tx
                            .send(Event::Warning(format!("Kielbox Cloud is unavailable: {e}")));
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
            .send((tracing::info_span!("cloud.command"), command))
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

    /// Cancel the running upload, let it ask the server to discard the half-finished item, and
    /// wait for the worker to stop. Returns false if it did not stop in time; the thread is
    /// then left behind rather than blocking quit.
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
    UploadStarted {
        path: PathBuf,
        stamp: Stamp,
        item_id: String,
        recorded: tokio::sync::oneshot::Sender<std::io::Result<()>>,
    },
    Upload {
        path: PathBuf,
        stamp: Option<Stamp>,
        result: Result<cloud::Item, CloudError>,
    },
    ShareStarted {
        path: PathBuf,
        pending: PendingShare,
        recorded: tokio::sync::oneshot::Sender<std::io::Result<()>>,
    },
    Share {
        path: PathBuf,
        item_id: String,
        result: Result<ShareRecord, CloudError>,
    },
    Revoke {
        path: PathBuf,
        result: Result<(), CloudError>,
    },
    Test {
        result: Result<Tested, String>,
        saved: bool,
    },
}

struct Settings {
    url: String,
    share_days: u32,
}

struct Worker {
    state_path: PathBuf,
    secrets: Arc<Secrets>,
    make_client: ClientFactory,
    events: mpsc::Sender<Event>,
    wake: rune::Waker,
    grace: Duration,
    state: StateFile,
    legacy: Option<StateFile>,
    queue: Queue,
    queued_spans: std::collections::HashMap<PathBuf, tracing::Span>,
    settings: Settings,
    pending_settings: Option<Settings>,
    proxy: upload::ProxyConfig,
    test_cancel: Option<CancellationToken>,
    client: Option<Arc<CloudClient>>,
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
    // Keep unscoped legacy receipts intact. Reuse an item only if an authenticated
    // request confirms that it exists on the deployment the user just selected.
    let legacy = std::fs::read(&config.state_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<StateFile>(&bytes).ok())
        .filter(|file| file.version == STATE_VERSION);
    let (done_tx, mut done_rx) = tmpsc::unbounded_channel();
    let mut worker = Worker {
        state_path: config.state_path,
        secrets,
        make_client: config.make_client,
        events,
        wake: config.wake,
        grace: config.grace,
        state: StateFile::default(),
        legacy,
        queue: Queue::default(),
        queued_spans: Default::default(),
        settings: Settings {
            url: String::new(),
            share_days: 7,
        },
        pending_settings: None,
        proxy: upload::ProxyConfig::default(),
        test_cancel: None,
        client: None,
        cancel: None,
        tasks: JoinSet::new(),
        done: done_tx,
    };
    loop {
        if worker.tasks.is_empty()
            && done_rx.is_empty()
            && let Some(settings) = worker.pending_settings.take()
        {
            worker.activate(settings);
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
    worker.shut_down(&mut done_rx).await;
}

impl Worker {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        (self.wake)();
    }

    fn activate(&mut self, settings: Settings) {
        self.settings = settings;
        self.client = None;
        let (state, warning) = if self.settings.url.is_empty() {
            (StateFile::default(), None)
        } else {
            StateFile::load(&profile_state_path(&self.state_path, &self.settings.url))
        };
        self.state = state;
        self.emit(Event::Loaded {
            known: self.state.snapshot(),
            warning,
        });
        self.emit(Event::Credentials {
            saved_in: self.saved_credentials(&self.settings.url).ok().map(|_| {
                if environment_credentials(&self.settings.url).is_some() {
                    "environment".to_owned()
                } else {
                    self.secrets.location.clone()
                }
            }),
        });
    }

    fn persist_state(&self) -> std::io::Result<()> {
        let path = profile_state_path(&self.state_path, &self.settings.url);
        self.state.save(&path)
    }

    fn save_state(&self) {
        if let Err(e) = self.persist_state() {
            self.emit(Event::Warning(format!(
                "Cloud upload history could not be saved: {e}"
            )));
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Configure { url, share_days, proxy } => {
                if proxy != self.proxy {
                    // The next request builds a client with the new proxy; a running upload
                    // keeps the client it started with.
                    self.proxy = proxy;
                    self.client = None;
                }
                let url = normalize_url(&url).unwrap_or_default();
                if self.pending_settings.is_none() && self.settings.url == url {
                    self.settings.share_days = share_days;
                    return;
                }
                for path in self.queue.waiting.drain(..) {
                    let _ = self.events.send(Event::Cancelled { path });
                }
                self.queued_spans.clear();
                if let Some(token) = &self.cancel {
                    token.cancel();
                }
                self.pending_settings = Some(Settings { url, share_days });
            }
            Command::Test { url, credentials } => self.test(&url, credentials),
            Command::CancelTest => {
                if let Some(cancel) = &self.test_cancel {
                    cancel.cancel();
                }
            }
            Command::Forget(url) => {
                if let Ok(url) = normalize_url(&url)
                    && let Err(error) = self.secrets.store.delete(&credential_key(&url))
                {
                    self.emit(Event::Warning(format!(
                        "Could not remove the Cloud credential: {error}"
                    )));
                }
                self.client = None;
            }
            Command::Upload(path) => {
                if self.pending_settings.is_some() {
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
            Command::Share(path) | Command::Revoke(path) if self.pending_settings.is_some() => {
                self.emit(Event::Cancelled { path });
            }
            Command::Share(path) => self.share(path),
            Command::Revoke(path) => self.revoke(path),
            Command::Shutdown => {}
        }
    }

    /// Credentials from the secret store plus the configured address.
    fn client(&mut self) -> Result<Arc<CloudClient>, String> {
        if let Some(client) = &self.client {
            return Ok(client.clone());
        }
        let creds = self.saved_credentials(&self.settings.url)?;
        let client = Arc::new(build_client(
            &self.make_client,
            &self.settings.url,
            creds,
            &self.proxy,
            &*self.secrets.store,
        )?);
        self.client = Some(client.clone());
        Ok(client)
    }

    fn saved_credentials(&self, url: &str) -> Result<Credentials, String> {
        if url.is_empty() {
            return Err("Add the cloud address in Settings, Cloud.".into());
        }
        if let Some(credentials) = environment_credentials(url) {
            return Ok(credentials);
        }
        let value = self
            .secrets
            .store
            .get(&credential_key(url))
            .map_err(|e| e.to_string())?;
        value
            .and_then(|value| serde_json::from_str::<Credentials>(&value).ok())
            .filter(|pair| !pair.client_id.is_empty() && !pair.client_secret.is_empty())
            .ok_or_else(|| {
                "Enter the Access service token for this Cloud address in Settings.".into()
            })
    }

    fn start_next(&mut self) {
        if self.pending_settings.is_some() {
            return;
        }
        while let Some(path) = self.queue.next() {
            let span = self
                .queued_spans
                .remove(&path)
                .unwrap_or_else(tracing::Span::current);
            let _entered = span.enter();
            match self.client() {
                Ok(client) => {
                    let token = CancellationToken::new();
                    self.cancel = Some(token.clone());
                    self.emit(Event::Started { path: path.clone() });
                    let sink = Arc::new(Sink {
                        path: path.clone(),
                        events: self.events.clone(),
                        wake: self.wake.clone(),
                    });
                    let done = self.done.clone();
                    let legacy = self
                        .legacy
                        .as_ref()
                        .and_then(|state| state.items.get(&StateFile::key(&path)))
                        .cloned();
                    let pending = self.state.pending.get(&StateFile::key(&path)).cloned();
                    self.tasks.spawn(
                        upload_task(client, path, legacy, pending, sink, token, done)
                            .in_current_span(),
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

    fn test(&mut self, url: &str, credentials: Option<Credentials>) {
        if self.test_cancel.is_some() {
            return;
        }
        let checked = (|| {
            let url = normalize_url(url)?;
            let typed = credentials.is_some();
            if typed && environment_credentials(&url).is_some() {
                return Err(
                    "Change or remove the environment credentials for this address first.".into(),
                );
            }
            let credentials = credentials.map_or_else(|| self.saved_credentials(&url), Ok)?;
            Ok::<_, String>((url, credentials, typed))
        })();
        let (url, credentials, typed) = match checked {
            Ok(checked) => checked,
            Err(error) => {
                self.emit(Event::Tested(Err(error)));
                return;
            }
        };
        let make = self.make_client.clone();
        let proxy = self.proxy.clone();
        let secrets = self.secrets.clone();
        let done = self.done.clone();
        let cancel = CancellationToken::new();
        self.test_cancel = Some(cancel.clone());
        self.tasks.spawn(
            async move {
                let checked = async {
                    let client =
                        build_client(&make, &url, credentials.clone(), &proxy, &*secrets.store)?;
                    client.me().await.map_err(|e| e.to_string())
                };
                let result = tokio::select! {
                    biased;
                    () = cancel.cancelled() => Err("Connection test cancelled.".to_owned()),
                    result = checked => result,
                };
                let result = result.and_then(|me| {
                    let saved_in = if typed {
                        let value = serde_json::to_string(&credentials)
                            .map_err(|_| "Could not encode the service token.")?;
                        let key = credential_key(&url);
                        secrets.store.set(&key, &value).map_err(|e| {
                            format!("Connected, but the token could not be saved: {e}")
                        })?;
                        if secrets
                            .store
                            .get(&key)
                            .map_err(|e| e.to_string())?
                            .as_deref()
                            != Some(&value)
                        {
                            return Err(
                                "The saved service token is hidden by a credential override."
                                    .into(),
                            );
                        }
                        Some(secrets.location.clone())
                    } else {
                        None
                    };
                    Ok(Tested {
                        url,
                        identity: me.identity,
                        saved_in,
                    })
                });
                let saved = result
                    .as_ref()
                    .is_ok_and(|tested| tested.saved_in.is_some());
                let _ = done.send(Done::Test { result, saved });
            }
            .in_current_span(),
        );
    }

    fn share(&mut self, path: PathBuf) {
        let Ok(stamp) = Stamp::of(&path) else {
            self.emit(Event::Stale { path });
            return;
        };
        let Some(entry) = self.state.current(&path, stamp) else {
            self.emit(Event::Stale { path });
            return;
        };
        let cached = entry.share.clone();
        let item_id = entry.item_id.clone();
        let pending = self
            .state
            .pending_shares
            .get(&StateFile::key(&path))
            .filter(|pending| pending.item_id == item_id)
            .cloned();
        let client = match self.client() {
            Ok(client) => client,
            Err(message) => {
                self.emit(Event::Failed { path, message });
                return;
            }
        };
        let expires = (self.settings.share_days > 0)
            .then(|| Duration::from_secs(u64::from(self.settings.share_days) * 86_400));
        let done = self.done.clone();
        self.tasks.spawn(
            async move {
                let result = async {
                    // A missing item updates the local card. Only reuse a cached token whose
                    // record is still live on this verified deployment.
                    let shares = client.list_shares(&item_id).await?;
                    if let Some(record) = cached.filter(|cached| {
                        cached.usable(unix_ms(SystemTime::now()))
                            && shares
                                .iter()
                                .any(|share| share.id == cached.id && share.revoked_at.is_none())
                    }) {
                        return Ok(record);
                    }
                    let request = match pending {
                        Some(pending) => pending.request,
                        None => {
                            let request = ShareRequest::new(expires)?;
                            let (recorded, reply) = tokio::sync::oneshot::channel();
                            done.send(Done::ShareStarted {
                                path: path.clone(),
                                pending: PendingShare {
                                    item_id: item_id.clone(),
                                    request: request.clone(),
                                },
                                recorded,
                            })
                            .map_err(|_| receipt_unavailable())?;
                            reply
                                .await
                                .map_err(|_| receipt_unavailable())?
                                .map_err(|source| CloudError::Io {
                                    context: "saving the pending Cloud share receipt".into(),
                                    source,
                                })?;
                            request
                        }
                    };
                    let share = client.create_share_with_request(&item_id, &request).await?;
                    let url = share.url.ok_or_else(|| CloudError::InvalidResponse {
                        why: "the server returned no share link".into(),
                    })?;
                    Ok(ShareRecord {
                        id: share.id,
                        url,
                        expires_at_ms: share.expires_at,
                    })
                }
                .await;
                let _ = done.send(Done::Share {
                    path,
                    item_id,
                    result,
                });
            }
            .in_current_span(),
        );
    }

    fn revoke(&mut self, path: PathBuf) {
        let share = self
            .state
            .items
            .get(&StateFile::key(&path))
            .and_then(|entry| entry.share.clone());
        let Some(share) = share else {
            self.emit(Event::Revoked { path });
            return;
        };
        let client = match self.client() {
            Ok(client) => client,
            Err(message) => {
                self.emit(Event::Failed { path, message });
                return;
            }
        };
        let done = self.done.clone();
        self.tasks.spawn(
            async move {
                let result = client.revoke_share(&share.id).await;
                let _ = done.send(Done::Revoke { path, result });
            }
            .in_current_span(),
        );
    }

    fn finished(&mut self, done: Done) {
        match done {
            Done::UploadStarted {
                path,
                stamp,
                item_id,
                recorded,
            } => {
                self.state.pending.insert(
                    StateFile::key(&path),
                    PendingUpload {
                        item_id,
                        size: stamp.size,
                        modified_ms: stamp.modified_ms,
                    },
                );
                let _ = recorded.send(self.persist_state());
            }
            Done::Upload {
                path,
                stamp,
                result,
            } => {
                self.queue.finish();
                self.cancel = None;
                match (result, stamp) {
                    (Ok(item), Some(stamp)) => {
                        self.state.pending.remove(&StateFile::key(&path));
                        self.state.pending_shares.remove(&StateFile::key(&path));
                        self.state.items.insert(
                            StateFile::key(&path),
                            Entry {
                                item_id: item.id.clone(),
                                size: stamp.size,
                                modified_ms: stamp.modified_ms,
                                share: None,
                            },
                        );
                        self.save_state();
                        self.emit(Event::Uploaded {
                            path,
                            item_id: item.id,
                            size: stamp.size,
                            modified_ms: stamp.modified_ms,
                        });
                    }
                    (Err(CloudError::Cancelled), _) => self.emit(Event::Cancelled { path }),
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
            Done::ShareStarted {
                path,
                pending,
                recorded,
            } => {
                self.state
                    .pending_shares
                    .insert(StateFile::key(&path), pending);
                let _ = recorded.send(self.persist_state());
            }
            Done::Share {
                path,
                item_id,
                result,
            } => match result {
                Ok(record) => {
                    let url = record.url.clone();
                    self.state.pending_shares.remove(&StateFile::key(&path));
                    if let Some(entry) = self.state.items.get_mut(&StateFile::key(&path))
                        && entry.item_id == item_id
                    {
                        entry.share = Some(record);
                        self.save_state();
                    }
                    self.emit(Event::Shared {
                        path,
                        origin: self.settings.url.clone(),
                        url,
                    });
                }
                Err(CloudError::Http { status: 404, .. }) => {
                    self.state.items.remove(&StateFile::key(&path));
                    self.state.pending_shares.remove(&StateFile::key(&path));
                    self.save_state();
                    self.emit(Event::MissingItem { path });
                }
                Err(
                    e @ CloudError::Http {
                        status: 400 | 409, ..
                    },
                ) => {
                    self.state.pending_shares.remove(&StateFile::key(&path));
                    self.save_state();
                    self.emit(Event::Failed {
                        path,
                        message: e.to_string(),
                    });
                }
                Err(e) => self.emit(Event::Failed {
                    path,
                    message: e.to_string(),
                }),
            },
            Done::Revoke { path, result } => match result {
                Ok(()) => {
                    if let Some(entry) = self.state.items.get_mut(&StateFile::key(&path)) {
                        entry.share = None;
                        self.save_state();
                    }
                    self.emit(Event::Revoked { path });
                }
                Err(e) => self.emit(Event::Failed {
                    path,
                    message: e.to_string(),
                }),
            },
            Done::Test { result, saved } => {
                self.test_cancel = None;
                if saved
                    && result
                        .as_ref()
                        .is_ok_and(|tested| tested.url == self.settings.url)
                {
                    self.client = None;
                    self.emit(Event::Credentials {
                        saved_in: Some(self.secrets.location.clone()),
                    });
                }
                self.emit(Event::Tested(result));
            }
        }
    }

    /// Cancel what is running and give it `grace` to tell the server to discard the item.
    async fn shut_down(&mut self, done: &mut tmpsc::UnboundedReceiver<Done>) {
        if let Some(token) = &self.cancel {
            token.cancel();
        }
        if let Some(token) = &self.test_cancel {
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

pub(crate) fn normalize_url(value: &str) -> Result<String, String> {
    let url = url::Url::parse(value.trim())
        .map_err(|_| "Enter a Cloud origin such as https://cloud.example.com.".to_owned())?;
    cloud::validate_base(&url).map_err(|e| e.to_string())?;
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err("Enter the Cloud origin without a path, query or fragment.".into());
    }
    Ok(url.origin().ascii_serialization())
}

fn credential_key(url: &str) -> String {
    format!("kielbox-cloud-{:x}", Sha256::digest(url.as_bytes()))
}

fn profile_state_path(path: &Path, url: &str) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}-{:x}.json", Sha256::digest(url.as_bytes())))
}

fn environment_credentials(url: &str) -> Option<Credentials> {
    let configured = std::env::var("KIELBOX_CLOUD_CREDENTIAL_ORIGIN").ok()?;
    if normalize_url(&configured).ok()?.as_str() != url {
        return None;
    }
    let read = |key| {
        std::env::var(toolkit_services::secrets::env_var_name(key))
            .ok()
            .filter(|v| !v.is_empty())
    };
    Some(Credentials {
        client_id: read(CLIENT_ID_KEY)?,
        client_secret: read(CLIENT_SECRET_KEY)?,
    })
}

fn build_client(
    make: &ClientFactory,
    url: &str,
    credentials: Credentials,
    proxy: &upload::ProxyConfig,
    secrets: &dyn upload::SecretStore,
) -> Result<CloudClient, String> {
    if url.trim().is_empty() {
        return Err("Add the cloud address in Settings, Cloud.".into());
    }
    let base_url = url::Url::parse(url.trim())
        .map_err(|_| "The cloud address is not a valid URL.".to_owned())?;
    let proxy = proxy.resolve(Some(secrets)).map_err(|e| e.to_string())?;
    make(CloudConfig {
        base_url,
        client_id: credentials.client_id,
        client_secret: credentials.client_secret,
    })
    .and_then(|client| client.with_proxy(&proxy))
    .map_err(|e| e.to_string())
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
    client: Arc<CloudClient>,
    path: PathBuf,
    legacy: Option<Entry>,
    pending: Option<PendingUpload>,
    sink: Arc<Sink>,
    cancel: CancellationToken,
    done: tmpsc::UnboundedSender<Done>,
) {
    // Taken before the first byte: if the file changes while it uploads, the record will not
    // match the file on disk and the card goes back to "not uploaded".
    let stamp = Stamp::of(&path).ok();
    let result = match stamp {
        Some(stamp) => {
            let work = async {
                if let Some(pending) = pending {
                    match client.get_item(&pending.item_id).await {
                        Ok(item)
                            if pending.size == stamp.size
                                && pending.modified_ms == stamp.modified_ms =>
                        {
                            return Ok(item);
                        }
                        Ok(_) => {}
                        Err(CloudError::Http { status: 404, .. }) => {
                            if let Err(error) = client.discard_pending(&pending.item_id).await {
                                if matches!(error, CloudError::Http { status: 409, .. })
                                    && pending.size == stamp.size
                                    && pending.modified_ms == stamp.modified_ms
                                {
                                    return client.get_item(&pending.item_id).await;
                                }
                                return Err(error);
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
                if let Some(legacy) = legacy.filter(|receipt| receipt.matches(stamp)) {
                    match client.get_item(&legacy.item_id).await {
                        Ok(item) if item.size == stamp.size => return Ok(item),
                        Ok(_) | Err(CloudError::Http { status: 404, .. }) => {}
                        Err(error) => return Err(error),
                    }
                }
                let new = new_upload(&path, stamp, &cancel).await;
                if Stamp::of(&path).ok() != Some(stamp) {
                    return Err(CloudError::SourceChanged);
                }
                let receipt_path = path.clone();
                let event = done.clone();
                client
                    .upload_with_receipt(new, sink, cancel, move |item_id| async move {
                        let (recorded, reply) = tokio::sync::oneshot::channel();
                        event
                            .send(Done::UploadStarted {
                                path: receipt_path,
                                stamp,
                                item_id,
                                recorded,
                            })
                            .map_err(|_| receipt_unavailable())?;
                        reply
                            .await
                            .map_err(|_| receipt_unavailable())?
                            .map_err(|source| CloudError::Io {
                                context: "saving the pending Cloud upload receipt".into(),
                                source,
                            })
                    })
                    .await
            };
            work.await
        }
        None => Err(CloudError::Io {
            context: format!("reading {}", path.display()),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        }),
    };
    let _ = done.send(Done::Upload {
        path,
        stamp,
        result,
    });
}

fn receipt_unavailable() -> CloudError {
    CloudError::Config {
        message: "Cloud receipt worker stopped".into(),
    }
}

/// Library category: screenshots are images, `replay*` videos are replays, other videos
/// are recordings (the filters in the Library), anything else is `other`.
pub fn kind_for(path: &Path) -> ItemKind {
    use crate::recordings::{CaptureKind, capture_kind};
    match capture_kind(path) {
        Some(CaptureKind::Screenshot) => ItemKind::Screenshot,
        Some(CaptureKind::Replay) => ItemKind::Replay,
        Some(CaptureKind::Recording) => ItemKind::Recording,
        None => ItemKind::Other,
    }
}

async fn new_upload(path: &Path, stamp: Stamp, cancel: &CancellationToken) -> NewUpload {
    let source = path.to_owned();
    let thumbnail_cancel = cancel.child_token();
    let thread_cancel = thumbnail_cancel.clone();
    let (send, receive) = tokio::sync::oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("kielbox-cloud-thumbnail".into())
        .spawn(move || {
            let thumb = crate::rune_thumbs::cached(&source).or_else(|| {
                crate::rune_thumbs::for_upload(&source, &|| thread_cancel.is_cancelled())
            });
            let _ = send.send(thumb);
        });
    let thumb = tokio::select! {
        () = cancel.cancelled() => None,
        result = tokio::time::timeout(Duration::from_secs(30), receive) => result.ok().and_then(Result::ok).flatten(),
    };
    thumbnail_cancel.cancel();
    let duration_ms = thumb
        .as_ref()
        .and_then(|(_, seconds)| *seconds)
        .map(|seconds| (seconds * 1000.0).round() as u64);
    NewUpload {
        path: path.to_path_buf(),
        kind: kind_for(path),
        title: None,
        captured_at_ms: stamp.modified_ms,
        width: None,
        height: None,
        duration_ms,
        thumbnail_jpeg: thumb.and_then(|((w, h, rgba), _)| encode_jpeg(w, h, &rgba)),
    }
}

/// JPEG quality 80, as the plan asks. `None` if the pixels are not a valid image.
pub fn encode_jpeg(width: u32, height: u32, rgba: &[u8]) -> Option<Bytes> {
    if rgba.len() != width as usize * height as usize * 4 || width == 0 || height == 0 {
        return None;
    }
    let rgb: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[r, g, b, _]| [*r, *g, *b])
        .collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(Bytes::from(out))
}

#[cfg(test)]
#[path = "cloud_tests.rs"]
mod tests;

use telemetry::ThreadBuilderExt as _;

use tracing::Instrument as _;
