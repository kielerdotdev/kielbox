//! Application state and Rune views. Media and filesystem jobs run on workers.
#[cfg(windows)]
use crate::rune_capture::NativeMode;
use crate::features::Feature;
#[path = "feature_controls.rs"]
mod feature_controls;
#[path = "rune_settings.rs"]
mod settings;
pub(crate) use settings::settings_header;
use crate::rune_theme::{self as theme, Btn, icons};
use crate::{
    library_scan::{LibraryScanner, ScanRequest},
    preferences::Preferences,
    recordings,
    setup_diagnostics as diagnostics,
};
use rune::{AppHandle, Color, Cx, El, Key, KeyEvent, TextEdit, Tx, col, el, row, text};
use toolkit::core::workflow::CancelToken;
use std::{
    cell::{Ref, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, SystemTime},
};
pub const BG: u32 = theme::BG;
pub const LINE: u32 = 0x2e2e2e;
pub const ACCENT: u32 = theme::ACCENT;
pub const TEXT: u32 = theme::T1;
pub fn color(hex: u32) -> Color {
    let channel = |shift| rune::color::srgb_decode(((hex >> shift) & 255u32) as f32 / 255.0);
    Color {
        r: channel(16),
        g: channel(8),
        b: channel(0),
        a: 1.0,
    }
}
pub fn label(value: impl Into<String>) -> El {
    theme::t1(value)
}
pub fn muted(value: impl Into<String>) -> El {
    theme::small(value)
}
pub fn heading(value: impl Into<String>) -> El {
    theme::h1(value)
}
pub fn button(
    key: impl Into<String>,
    title: impl Into<String>,
    action: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    Btn::new(key, title).on(action).build()
}
pub fn field(
    key: &str,
    edit: &TextEdit,
    access: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    theme::field(key, key, edit, access)
}
/// Shortcut text as the design writes it: `Ctrl+Shift+F10` → `Ctrl Shift F10`.
pub fn keys(binding: &str) -> String {
    binding.replace('+', " ").replace("PrintScreen", "PrtSc")
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Library,
    Capture,
    Editor,
    Disk,
    Tools,
    Settings,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeKind {
    Success,
    Error,
}

pub enum JobResult {
    Notice(String),
    Trash(Vec<(PathBuf, PathBuf)>),
    Restored(Vec<(PathBuf, PathBuf)>, String),
    EditBackup(PathBuf, u64, u64),
    /// A screenshot saved straight to the library.
    Saved(PathBuf, Option<crate::rune_uploads::CaptureConsent>),
    #[cfg(windows)]
    WindowTargets(u64, Result<Vec<toolkit::types::WindowInfo>, String>),
    #[cfg(windows)]
    RegionDelivered(Option<(PathBuf, Option<crate::rune_uploads::CaptureConsent>, bool)>),
    #[cfg(windows)]
    RegionDeliveryFailed(String),
    #[cfg(windows)]
    ScreenshotFinished(Result<ScreenshotResult, String>),
    /// The quick screencast target picker closed (`None`: cancelled).
    #[cfg(windows)]
    ScreencastTarget(Result<Option<crate::rune_capture::QuickTarget>, String>),
    /// A scrolling capture finished, was cancelled or failed.
    #[cfg(windows)]
    ScrollingFinished(Result<crate::rune_scrolling::Outcome, String>),
    /// Work that reports elsewhere (the screenshot overlay).
    Quiet,
}
#[cfg(windows)]
pub(crate) enum ScreenshotResult {
    Saved(PathBuf, Option<crate::rune_uploads::CaptureConsent>),
    Region(
        toolkit::types::Frame,
        PathBuf,
        Option<crate::rune_uploads::CaptureConsent>,
    ),
    Cancelled,
    OverlayOpened,
}
struct FileJob {
    feature: Option<Feature>,
    result: mpsc::Receiver<Result<JobResult, String>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for FileJob {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
struct Diagnostics {
    running: Option<(CancelToken, mpsc::Receiver<diagnostics::Report>)>,
    report: Option<diagnostics::Report>,
    error: Option<String>,
}

impl Diagnostics {
    fn start(&mut self, config: diagnostics::Config, wake: rune::Waker) {
        if self.running.is_some() {
            return;
        }
        let cancel = CancelToken::new();
        let token = cancel.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        self.error = None;
        self.report = None;
        match std::thread::Builder::new().name("kielbox-setup-checks".into()).spawn_traced(move || {
            let _ = tx.send(diagnostics::collect(config, &token));
            wake();
        }) {
            Ok(_) => self.running = Some((cancel, rx)),
            Err(error) => self.error = Some(format!("Could not start diagnostics. Try again. {error}")),
        }
    }

    fn poll(&mut self) -> bool {
        let Some((_, rx)) = &self.running else { return false };
        match rx.try_recv() {
            Ok(report) => self.report = Some(report),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.error = Some("Diagnostics stopped unexpectedly. Try again.".into());
            }
            Err(mpsc::TryRecvError::Empty) => return false,
        }
        self.running = None;
        true
    }
}

impl Drop for Diagnostics {
    fn drop(&mut self) {
        if let Some((cancel, _)) = &self.running {
            cancel.cancel();
        }
    }
}

pub struct State {
    pub page: Page,
    /// The rail section the first title-bar tab returns to.
    pub section: Page,
    filter: LibraryFilter,
    pub library_page: usize,
    library_results: RefCell<Option<LibraryResults>>,
    pub trash_open: bool,
    recovery: Vec<recordings::TrashEntry>,
    trash_scan: Option<(
        CancelToken,
        mpsc::Receiver<anyhow::Result<recordings::TrashRecovery>>,
    )>,
    trash_error: Option<String>,
    trash_page: usize,
    saved_preferences: Preferences,
    pub file_times: BTreeMap<PathBuf, SystemTime>,
    pub library_width: f32,
    pub settings_tab: usize,
    diagnostics: Diagnostics,
    pub sharex: crate::rune_sharex::SharexImport,
    pub palette: Option<crate::rune_palette::Palette>,
    pub preferences: Preferences,
    pub otel_url: TextEdit,
    /// Manual proxy address being edited (applied with "Save proxy settings").
    pub proxy_url: TextEdit,
    /// Proxy mode chosen on the page; Manual applies only once its address is saved.
    pub proxy_mode: upload::ProxyMode,
    pub notice: String,
    notice_kind: NoticeKind,
    notice_explicit: String,
    notice_queue: std::collections::VecDeque<(NoticeKind, String)>,
    pub search: TextEdit,
    rename_path: Option<PathBuf>,
    rename_text: TextEdit,
    rename_error: Option<&'static str>,
    pub files: Vec<PathBuf>,
    scanner: Option<LibraryScanner>,
    library_scan_error: Option<String>,
    pub editor: crate::rune_editor::State,
    pub tools: crate::rune_tools::State,
    pub disk: crate::rune_tools::Disk,
    jobs: Vec<FileJob>,
    removed: Vec<(PathBuf, PathBuf)>,
    /// The notice as last seen by `poll`, and when it appeared, for auto-dismissal.
    notice_seen: String,
    notice_since: Option<std::time::Instant>,
    pub thumbs: crate::rune_thumbs::Thumbs,
    pub uploads: crate::rune_uploads::State,
    #[cfg(windows)]
    pub shot: Option<rune::OverlayHandle<crate::rune_shot::Shot>>,
    #[cfg(windows)]
    window_picker: Option<Result<Vec<toolkit::types::WindowInfo>, String>>,
    #[cfg(windows)]
    window_picker_revision: u64,
    #[cfg(windows)]
    window_picker_open: bool,
    /// The last delivered region screenshot in desktop pixels, for "Last region". Kept for
    /// this session only.
    pub(crate) last_region: Option<toolkit::types::Rect>,
    #[cfg(windows)]
    pub(crate) selected_region: Option<(
        std::sync::Arc<toolkit::types::Frame>,
        PathBuf,
        Option<crate::rune_uploads::CaptureConsent>,
    )>,
    #[cfg(windows)]
    pub(crate) region_delivery_pending: bool,
    #[cfg(windows)]
    region_delivery_error: Option<String>,
    #[cfg(windows)]
    region_save_dialog: bool,
    #[cfg(windows)]
    pub(crate) screenshot_pending: bool,
    #[cfg(windows)]
    pub(crate) scrolling: crate::rune_scrolling::Scrolling,
    pub handle: Option<AppHandle<State>>,
    pub wake: rune::Waker,
    pub headless: bool,
    /// Tests: headless saves fail with this message.
    #[cfg(test)]
    pub(crate) failing_saves: Option<&'static str>,
    shortcut_drafts: [String; 7],
    binding_row: Option<usize>,
    #[cfg(windows)]
    pub capture: crate::rune_capture::State,
    #[cfg(windows)]
    pub updates: Option<crate::updates::Updates>,
    #[cfg(windows)]
    update_dialog_open: bool,
    #[cfg(windows)]
    pending_workspace: Option<PathBuf>,
    #[cfg(windows)]
    hotkeys: Option<crate::hotkeys::Hotkeys>,
    #[cfg(windows)]
    tray: Option<crate::tray::Tray>,
}
impl State {
    pub fn new() -> Self {
        Self::with_headless(rune::tooling::is_headless())
    }
    pub(crate) fn with_headless(headless: bool) -> Self {
        let preferences = if headless {
            Preferences::default()
        } else {
            Preferences::load()
        };
        if !headless {
            recordings::set_root(preferences.folder.clone());
        }
        let shortcut_drafts = preferences.hotkeys.clone();
        let uploads = crate::rune_uploads::State::new(!headless);
        Self {
            page: Page::Library,
            section: Page::Library,
            filter: LibraryFilter::All,
            library_page: 0,
            library_results: RefCell::new(None),
            trash_open: false,
            recovery: vec![],
            trash_scan: None,
            trash_error: None,
            trash_page: 0,
            saved_preferences: preferences.clone(),
            file_times: BTreeMap::new(),
            library_width: 0.0,
            settings_tab: 0,
            diagnostics: Diagnostics::default(),
            sharex: Default::default(),
            palette: None,
            otel_url: TextEdit::new(&preferences.otel_url),
            proxy_url: TextEdit::new(&preferences.proxy.url),
            proxy_mode: preferences.proxy.mode,
            preferences,
            notice: String::new(),
            notice_kind: NoticeKind::Error,
            notice_explicit: String::new(),
            notice_queue: Default::default(),
            search: TextEdit::new(""),
            rename_path: None,
            rename_text: TextEdit::new(""),
            rename_error: None,
            files: vec![],
            scanner: None,
            library_scan_error: None,
            editor: Default::default(),
            tools: Default::default(),
            disk: Default::default(),
            jobs: vec![],
            removed: vec![],
            notice_seen: String::new(),
            notice_since: None,
            thumbs: Default::default(),
            uploads,
            #[cfg(windows)]
            shot: None,
            #[cfg(windows)]
            window_picker: None,
            #[cfg(windows)]
            window_picker_revision: 0,
            #[cfg(windows)]
            window_picker_open: false,
            last_region: None,
            #[cfg(windows)]
            selected_region: None,
            #[cfg(windows)]
            region_delivery_pending: false,
            #[cfg(windows)]
            region_delivery_error: None,
            #[cfg(windows)]
            region_save_dialog: false,
            #[cfg(windows)]
            screenshot_pending: false,
            #[cfg(windows)]
            scrolling: Default::default(),
            handle: None,
            wake: std::sync::Arc::new(|| {}),
            headless,
            #[cfg(test)]
            failing_saves: None,
            shortcut_drafts,
            binding_row: None,
            #[cfg(windows)]
            capture: Default::default(),
            #[cfg(windows)]
            updates: None,
            #[cfg(windows)]
            update_dialog_open: false,
            #[cfg(windows)]
            pending_workspace: None,
            #[cfg(windows)]
            hotkeys: None,
            #[cfg(windows)]
            tray: None,
        }
    }
    pub fn has_tray(&self) -> bool {
        #[cfg(windows)]
        {
            self.tray.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
    pub fn refresh(&mut self) {
        if self.scanner.is_none() && !self.headless {
            match LibraryScanner::new() {
                Ok(scanner) => self.scanner = Some(scanner),
                Err(error) => {
                    self.library_scan_error =
                        Some(format!("Could not start Library scan: {error}"));
                    return;
                }
            }
        }
        if let Some(scanner) = &mut self.scanner {
            self.library_scan_error = None;
            scanner.request(ScanRequest {
                root: self.preferences.folder.clone(),
                toolkit_files: vec![],
                imported_files: self.preferences.imported_files.clone(),
            });
        }
    }
    pub(crate) fn finalized_capture(
        &mut self,
        path: PathBuf,
        consent: Option<crate::rune_uploads::CaptureConsent>,
    ) {
        self.refresh();
        if let Some(consent) = consent
            && crate::preferences::lookup_key(&path)
                .starts_with(crate::preferences::lookup_key(&self.preferences.folder))
        {
            crate::rune_uploads::finalized(self, path, consent);
        }
    }
    #[cfg(windows)]
    pub(crate) fn toggle_capture(&mut self, mode: NativeMode) {
        let consent = crate::rune_uploads::capture_consent(self);
        self.capture.toggle(
            mode,
            &self.preferences,
            self.wake.clone(),
            &mut self.notice,
            consent,
        );
    }
    #[cfg(windows)]
    pub(crate) fn save_replay(&mut self) {
        let consent = crate::rune_uploads::capture_consent(self);
        self.capture
            .save_replay(&self.preferences, &mut self.notice, consent);
    }
    #[cfg(windows)]
    pub(crate) fn toggle_screencast(&mut self) {
        let consent = crate::rune_uploads::capture_consent(self);
        self.capture
            .quick(&self.preferences, &mut self.notice, consent);
    }
    #[cfg(windows)]
    pub(crate) fn cancel_screencast_countdown(&mut self) {
        self.capture.cancel_countdown(&mut self.notice);
    }
    #[cfg(windows)]
    pub(crate) fn begin_window_picker(&mut self) -> u64 {
        self.window_picker_open = true;
        self.window_picker = None;
        self.window_picker_revision = self.window_picker_revision.wrapping_add(1);
        self.window_picker_revision
    }
    fn rename_clip(&mut self) {
        let Some(path) = self.rename_path.as_ref() else { return };
        self.rename_error = self.preferences.set_display_name(path, &self.rename_text.text).err();
        if self.rename_error.is_none() && self.save_preferences() {
            self.rename_path = None;
        }
    }
    pub fn save_preferences(&mut self) -> bool {
        let headless = self.headless;
        #[cfg(test)]
        if let Some(error) = self.failing_saves {
            return self.persist_preferences(|_| Err(anyhow::anyhow!(error)));
        }
        self.persist_preferences(|preferences| if headless { Ok(()) } else { preferences.save() })
    }
    fn persist_preferences(
        &mut self,
        save: impl FnOnce(&Preferences) -> anyhow::Result<()>,
    ) -> bool {
        self.library_results.get_mut().take();
        if let Err(error) = save(&self.preferences) {
            self.preferences = self.saved_preferences.clone();
            self.notify(
                NoticeKind::Error,
                format!("Settings could not be saved; previous settings restored: {error:#}"),
            );
            return false;
        }
        self.saved_preferences = self.preferences.clone();
        true
    }
    pub fn load_trash(&mut self) {
        if let Some((cancel, _)) = self.trash_scan.take() {
            cancel.cancel();
        }
        self.trash_error = None;
        let root = self.preferences.folder.clone();
        let cancel = CancelToken::new();
        let scan_cancel = cancel.clone();
        let wake = self.wake.clone();
        let (sender, receiver) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("kielbox-trash-scan".into())
            .spawn_traced(move || {
                let _ = sender.send(recordings::trash_recovery_with_cancel(&root, || {
                    scan_cancel.is_cancelled()
                }));
                wake();
            }) {
            Ok(_) => self.trash_scan = Some((cancel, receiver)),
            Err(error) => self.trash_error = Some(format!("Could not start Trash scan: {error}")),
        }
    }
    pub(crate) fn close_trash(&mut self) {
        if let Some((cancel, _)) = self.trash_scan.take() {
            cancel.cancel();
        }
        self.trash_open = false;
        self.trash_page = 0;
        self.recovery.clear();
    }
    fn poll_trash(&mut self) -> bool {
        let Some((_, receiver)) = &self.trash_scan else {
            return false;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("Trash scan stopped unexpectedly"))
            }
        };
        self.trash_scan = None;
        match result {
            Ok(recovery) => {
                if !recovery.warnings.is_empty() {
                    self.trash_error = Some(format!(
                        "Some Trash entries need manual recovery: {}",
                        recovery.warnings.join("; ")
                    ));
                }
                self.recovery = recovery.entries();
            }
            Err(error) => self.trash_error = Some(format!("Could not read Trash: {error:#}")),
        }
        true
    }
    pub fn request_quit(&mut self, tx: &mut Tx) {
        if !self.prepare_shutdown() {
            if let Some(handle) = &self.handle {
                handle.open();
            }
        } else {
            #[cfg(windows)]
            if self.updates.as_ref().is_some_and(|u| u.settings.install_on_quit) {
                self.queue_update(false);
            }
            tx.quit();
        }
    }

    /// Hand the downloaded, verified update to `main` to start after shutdown.
    /// Call only after [`Self::prepare_shutdown`] succeeded.
    #[cfg(windows)]
    fn queue_update(&mut self, restart: bool) -> bool {
        let Some(update) = self.updates.as_ref().and_then(|u| u.prepare_ready()) else {
            return false;
        };
        match std::env::current_dir() {
            Ok(root) => {
                *crate::PENDING_UPDATE.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((update, root, restart));
                true
            }
            Err(e) => {
                self.notify(NoticeKind::Error, format!("Cannot install the update: {e}"));
                false
            }
        }
    }
    pub fn prepare_shutdown(&mut self) -> bool {
        if !self.editor.prepare_to_leave() {
            self.page = Page::Editor;
            return false;
        }
        if self.tools.busy() {
            self.go(Page::Tools);
            self.notify(
                NoticeKind::Error,
                "Finish or cancel the current utility task, then try again.",
            );
            return false;
        }
        #[cfg(windows)]
        {
            if self.capture.status().0 != Status::Off {
                self.go(Page::Capture);
                self.notify(
                    NoticeKind::Error,
                    "Stop recording or replay and wait for saves to finish, then try again.",
                );
                return false;
            }
            if self.selected_region.is_some() || crate::rune_shot::shutdown_blocked() {
                self.notify(
                    NoticeKind::Error,
                    "Finish or cancel the screenshot, then try again.",
                );
                return false;
            }
        }
        if !self.jobs.is_empty() {
            self.notify(
                NoticeKind::Error,
                "Wait for the current file operation to finish, then try again.",
            );
            return false;
        }
        // An upload in flight never blocks quitting: cancel it and let the request wind
        // down within the worker's grace period.
        self.uploads.shutdown();
        true
    }
    pub fn shutdown_blocked(&self) -> bool {
        let mut blocked = !self.jobs.is_empty()
            || self.tools.busy()
            || self.editor.annotation.as_ref().is_some_and(|a| a.dirty())
            || crate::rune_shot::shutdown_blocked();
        #[cfg(windows)]
        {
            blocked |= self.capture.status().0 != Status::Off || self.selected_region.is_some();
        }
        blocked
    }
    pub fn job(&mut self, work: impl FnOnce() -> Result<JobResult, String> + Send + 'static) {
        self.try_job(work);
    }
    pub fn feature_job(&mut self, feature: Feature, work: impl FnOnce() -> Result<JobResult, String> + Send + 'static) {
        if self.require(feature) {
            self.spawn_job(Some(feature), work);
        }
    }
    pub(crate) fn try_job(
        &mut self,
        work: impl FnOnce() -> Result<JobResult, String> + Send + 'static,
    ) -> bool {
        self.spawn_job(None, work)
    }
    /// [`Self::try_job`] owned by `feature`: refused (with a notice) when it is disabled.
    pub(crate) fn try_feature_job(
        &mut self,
        feature: Feature,
        work: impl FnOnce() -> Result<JobResult, String> + Send + 'static,
    ) -> bool {
        self.require(feature) && self.spawn_job(Some(feature), work)
    }
    fn spawn_job(
        &mut self,
        feature: Option<Feature>,
        work: impl FnOnce() -> Result<JobResult, String> + Send + 'static,
    ) -> bool {
        let (tx, rx) = mpsc::sync_channel(1);
        let wake = self.wake.clone();
        match std::thread::Builder::new()
            .name("kielbox-file-job".into())
            .spawn_traced(move || {
                let _ = tx.send(work());
                wake();
            }) {
            Ok(worker) => {
                self.jobs.push(FileJob {
                feature,
                result: rx,
                worker: Some(worker),
                });
                true
            }
            Err(e) => {
                self.notice = e.to_string();
                false
            }
        }
    }
    fn set_binding_row(&mut self, row: Option<usize>) {
        self.binding_row = None;
        #[cfg(windows)]
        if let Some(hotkeys) = &self.hotkeys {
            match hotkeys.capture_binding(row) {
                Ok(()) => {
                    self.binding_row = row;
                    return;
                }
                Err(error) => {
                    self.notify(NoticeKind::Error, format!("Could not listen for shortcut: {error}"));
                    return;
                }
            }
        }
        if row.is_some() {
            self.notify(NoticeKind::Error, "Shortcut capture is unavailable.");
        }
    }

    /// Go to a rail section.
    pub fn go(&mut self, page: Page) {
        if !self.page_available(page) {
            self.notify(NoticeKind::Error, "This page is disabled. See Settings > Features.");
            return;
        }
        if page != Page::Library && self.trash_open {
            self.close_trash();
        }
        if page != Page::Settings && self.binding_row.is_some() {
            self.set_binding_row(None);
        }
        self.page = page;
        if matches!(
            page,
            Page::Library | Page::Capture | Page::Tools | Page::Disk | Page::Settings
        ) {
            self.section = page;
        }
    }
    pub fn go_disk(&mut self) {
        if self.require(Feature::StorageAnalysis) {
            self.go(Page::Disk);
        }
    }
    pub fn open(&mut self, path: PathBuf) {
        if !self.require(if recordings::is_image(&path) { Feature::ImageEditing } else { Feature::VideoEditing }) { return; }
        if !self.editor.prepare_to_leave() {
            self.page = Page::Editor;
            return;
        }
        self.page = Page::Editor;
        self.editor.open(path, self.wake.clone());
    }
    /// A pending undo for the library fixture's toast.
    pub(crate) fn fixture_trash(&mut self) {
        self.removed = vec![(PathBuf::from("trashed.mkv"), PathBuf::from("trashed.mkv"))];
    }
    /// Legacy producers write `notice` directly; those outcomes remain persistent
    /// until explicitly dismissed. Only declared success outcomes auto-dismiss.
    pub fn notify(&mut self, kind: NoticeKind, message: impl Into<String>) {
        let message = message.into();
        if !self.notice.is_empty() && self.notice != message {
            self.notice_queue.push_back((kind, message));
        } else {
            self.notice = message.clone();
            self.notice_explicit = message;
            self.notice_kind = kind;
        }
    }
    pub fn dismiss_notice(&mut self) {
        self.notice_seen.clear();
        self.notice.clear();
        if let Some((kind, message)) = self.notice_queue.pop_front() {
            self.notice = message.clone();
            self.notice_explicit = message;
            self.notice_kind = kind;
        }
    }
    fn notice_kind(&self) -> NoticeKind {
        if self.notice == self.notice_explicit {
            self.notice_kind
        } else {
            NoticeKind::Error
        }
    }
    pub fn undo_trash(&mut self) {
        let mut moved = std::mem::take(&mut self.removed);
        if moved.is_empty() {
            return;
        }
        self.notice.clear();
        self.job(move || {
            let message = match recordings::restore(&mut moved) {
                Ok(()) => "Restored captures.".into(),
                Err(e) => format!("Restore incomplete: {e:#}"),
            };
            Ok(JobResult::Restored(moved, message))
        });
    }
    /// Success toasts leave by themselves; failures stay until dismissed.
    fn expire_notice(&mut self) -> bool {
        if self.notice != self.notice_seen {
            if !self.notice_seen.is_empty()
                && self.notice_kind == NoticeKind::Error
                && !self
                    .notice_queue
                    .iter()
                    .any(|(_, message)| message == &self.notice_seen)
            {
                self.notice_queue
                    .push_front((NoticeKind::Error, self.notice_seen.clone()));
            }
            if self.notice != self.notice_explicit {
                self.notice_kind = NoticeKind::Error;
            }
            self.notice_seen = self.notice.clone();
            self.notice_since = (!self.notice.is_empty()).then(std::time::Instant::now);
            return false;
        }
        let Some(since) = self.notice_since else {
            return false;
        };
        let keep = if self.removed.is_empty() { 5 } else { 10 };
        if self.notice_kind() == NoticeKind::Error || since.elapsed() < Duration::from_secs(keep) {
            return false;
        }
        self.dismiss_notice();
        self.notice_since = None;
        true
    }
    pub fn browse(&mut self, tx: &mut Tx) {
        if !self.page_available(Page::Editor) {
            self.notify(NoticeKind::Error, "Enable image or video editing in Settings > Features before opening a file.");
            return;
        }
        let extensions = [recordings::IMAGE_EXTENSIONS, recordings::VIDEO_EXTENSIONS].concat();
        tx.open_file(
            rune::FileDialogOptions::default().filter("Media and image projects", &extensions),
            |s: &mut State, result, _| match result {
                Ok(Some(path)) => {
                    if !s.require(if recordings::is_image(&path) { Feature::ImageEditing } else { Feature::VideoEditing }) { return; }
                    if s.preferences.imported_files.len() < crate::preferences::MAX_IMPORTED_FILES
                        || s.preferences.imported_files.contains(&path)
                    {
                        s.preferences.imported_files.insert(path.clone());
                        if s.save_preferences() {
                            s.refresh();
                        }
                    } else {
                        s.notify(
                            NoticeKind::Error,
                            format!(
                                "Opened without adding to Library. The import limit is {} files.",
                                crate::preferences::MAX_IMPORTED_FILES,
                            ),
                        );
                    }
                    s.open(path);
                }
                Err(e) => s.notice = e.to_string(),
                _ => {}
            },
        );
    }
}
#[tracing::instrument(skip_all, name = "app.setup")]
pub fn setup(s: &mut State, wake: rune::Waker) {
    s.wake = wake;
    if s.headless {
        return;
    }
    #[cfg(windows)]
    if crate::installation::current().is_some_and(|i| i.first_run) {
        s.go(Page::Settings);
        s.settings_tab = 3;
        s.notice = "Welcome to Kielbox. Choose Use existing data to open an earlier workspace on your next launch, or keep the current data folder and start capturing.".into();
    }
    if let Some(error) = &crate::features::policy().error {
        s.notify(NoticeKind::Error, error.clone());
    }
    s.refresh();
    s.uploads.start(s.wake.clone(), &s.preferences);
    if let Some(notice) = crate::preferences::take_startup_notice() {
        s.notice = notice;
    }
    crate::rune_uploads::remove_legacy_cloud(s);
    #[cfg(windows)]
    {
        let mut updates = crate::updates::Updates::new(std::time::Instant::now());
        updates.settings = s.preferences.updates.clone();
        updates.set_proxy(s.preferences.proxy.clone());
        s.updates = Some(updates);
        let bindings = s.preferences.features.bindings(&s.preferences.hotkeys);
        match crate::hotkeys::Hotkeys::start_with(&bindings) {
            Ok(keys) => {
                let conflicts = keys.statuses.iter().zip(&bindings)
                    .enumerate()
                    .filter(|(_, (status, binding))| !status.registered && !binding.trim().is_empty())
                    .map(|(i, _)| settings::SHORTCUTS[i])
                    .collect::<Vec<_>>();
                if !conflicts.is_empty() {
                    s.notify(NoticeKind::Error, format!(
                        "Unavailable shortcuts: {}. See Settings → Shortcuts.",
                        conflicts.join(", "),
                    ));
                }
                s.hotkeys = Some(keys);
            }
            Err(e) => s.notice = e.to_string(),
        }
        match crate::tray::Tray::new(&s.preferences.features) {
            Ok(tray) => s.tray = Some(tray),
            Err(e) => s.notice = e.to_string(),
        }
    }
}
pub fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    let mut changed = s.diagnostics.poll();
    changed |= s.sharex.poll();
    changed |= s.poll_trash();
    if let Some(scanner) = &mut s.scanner {
        if let Some(mut result) = scanner.poll() {
            s.library_results.get_mut().take();
            s.thumbs
                .invalidate(|path| s.file_times.get(path) != result.modified.get(path));
            if result.root_error.is_some() {
                s.file_times.append(&mut result.modified);
            } else {
                s.file_times = std::mem::take(&mut result.modified);
            }
            s.library_scan_error = result
                .apply(&mut s.files)
                .map(|e| format!("Could not scan {}: {:?}", e.root.display(), e.kind));
            if s.rename_path.as_ref().is_some_and(|path| !s.files.contains(path)) {
                s.rename_path = None;
            }

            changed = true;
        }
    }
    let mut completed = Vec::new();
    s.jobs.retain(|job| match job.result.try_recv() {
        Ok(result) => {
            completed.push(result);
            false
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            completed.push(Err("File worker stopped unexpectedly.".into()));
            false
        }
        _ => true,
    });
    for result in completed {
        changed = true;
        match result {
            Ok(JobResult::Notice(v)) => s.notify(NoticeKind::Success, v),
            Ok(JobResult::Trash(moved)) => {
                let before = s.preferences.imported_files.len();
                s.preferences.imported_files.retain(|imported| {
                    !moved.iter().any(|(source, _)| {
                        crate::preferences::lookup_key(source)
                            == crate::preferences::lookup_key(imported)
                    })
                });
                if s.preferences.imported_files.len() != before {
                    s.save_preferences();
                }
                s.removed = moved;
                s.notify(NoticeKind::Success, "Moved to capture trash.");
                s.refresh();
            }
            Ok(JobResult::Restored(remaining, message)) => {
                s.removed = remaining;
                if s.trash_open {
                    s.load_trash();
                }
                s.notify(
                    if s.removed.is_empty() {
                        NoticeKind::Success
                    } else {
                        NoticeKind::Error
                    },
                    message,
                );
                s.refresh();
            }
            Ok(JobResult::EditBackup(path, session, revision)) => {
                s.editor.edit_backup_saved(&path, session, revision);
                s.notify(
                    NoticeKind::Success,
                    format!("Editable backup saved to {}.", path.display()),
                );
            }
            Ok(JobResult::Saved(path, consent)) => {
                let message = format!("Saved {}.", path.display());
                s.finalized_capture(path, consent);
                s.notify(NoticeKind::Success, message);
            }
            #[cfg(windows)]
            Ok(JobResult::WindowTargets(revision, windows)) => {
                if s.window_picker_open && s.window_picker_revision == revision {
                    s.window_picker = Some(windows);
                }
            }
            #[cfg(windows)]
            Ok(JobResult::RegionDelivered(output)) => {
                if let Some((frame, ..)) = s.selected_region.take() {
                    s.last_region = Some(frame.rect());
                }
                s.region_delivery_pending = false;
                if let Some((path, consent, open)) = output {
                    s.finalized_capture(path.clone(), consent);
                    s.notify(
                        NoticeKind::Success,
                        format!("Screenshot saved to {}.", path.display()),
                    );
                    if open {
                        s.open(path);
                    }
                } else {
                    s.notify(NoticeKind::Success, "Screenshot copied.");
                }
            }
            #[cfg(windows)]
            Ok(JobResult::RegionDeliveryFailed(error)) => {
                s.region_delivery_pending = false;
                s.region_delivery_error = Some(error);
            }
            #[cfg(windows)]
            Ok(JobResult::ScreenshotFinished(outcome)) => {
                s.screenshot_pending = false;
                match outcome {
                    Ok(ScreenshotResult::Saved(path, consent)) => {
                        let message = format!("Screenshot saved to {}.", path.display());
                        s.finalized_capture(path, consent);
                        s.notify(NoticeKind::Success, message);
                    }
                    Ok(ScreenshotResult::Region(frame, folder, consent)) => {
                        s.selected_region = Some((std::sync::Arc::new(frame), folder, consent));
                        s.region_delivery_error = None;
                        if let Some(handle) = &s.handle {
                            handle.open();
                        }
                    }
                    Ok(ScreenshotResult::Cancelled) => {
                        s.notify(NoticeKind::Success, "Capture cancelled.")
                    }
                    Ok(ScreenshotResult::OverlayOpened) => {}
                    Err(error) => s.notify(NoticeKind::Error, error),
                }
            }
            #[cfg(windows)]
            Ok(JobResult::ScreencastTarget(outcome)) => {
                s.capture.picking = false;
                match outcome {
                    Ok(Some(target)) => {
                        let consent = crate::rune_uploads::capture_consent(s);
                        s.capture
                            .start_quick(target, &s.preferences, &mut s.notice, consent);
                    }
                    Ok(None) => s.notify(NoticeKind::Success, "Screencast cancelled."),
                    Err(error) => s.notify(NoticeKind::Error, error),
                }
            }
            #[cfg(windows)]
            Ok(JobResult::ScrollingFinished(outcome)) => {
                crate::rune_scrolling::finished(s, outcome);
            }
            Ok(JobResult::Quiet) => {}
            Err(e) => s.notify(NoticeKind::Error, e),
        }
    }
    #[cfg(windows)]
    if s.jobs.is_empty() && s.screenshot_pending {
        s.screenshot_pending = false;
        changed = true;
    }
    #[cfg(windows)]
    if s.jobs.is_empty() && s.region_delivery_pending {
        s.region_delivery_pending = false;
        s.region_delivery_error = Some(
            "Screenshot delivery stopped unexpectedly. Your selection is still available.".into(),
        );
        changed = true;
    }
    #[cfg(windows)]
    if s.jobs.is_empty() && crate::rune_scrolling::job_lost(s) {
        s.notify(NoticeKind::Error, "Scrolling capture stopped unexpectedly.");
        changed = true;
    }
    #[cfg(windows)]
    if s.jobs.is_empty() && s.capture.picking {
        s.capture.picking = false;
        changed = true;
    }
    #[cfg(windows)]
    if s.jobs.is_empty() && s.window_picker_open && s.window_picker.is_none() {
        s.window_picker = Some(Err("Could not list windows. Refresh to try again.".into()));
        changed = true;
    }
    changed |= crate::rune_uploads::poll(s, tx);
    changed |= s.editor.poll();
    if let Some(a) = &mut s.editor.annotation {
        a.sync_auto_expand(s.preferences.annotation_auto_expand);
    }
    if let Some((path, consent)) = s.editor.take_exported() {
        s.finalized_capture(path, consent);
    }
    let visible = visible_thumbnail_paths(s);
    s.thumbs.sync(&visible, &s.wake);
    changed |= s.thumbs.poll();
    if s.binding_row.is_some() && (s.page != Page::Settings || s.settings_tab != 2) {
        s.set_binding_row(None);
        changed = true;
    }
    changed |= s.expire_notice();
    changed |= s.tools.poll();
    changed |= s.disk.poll();
    crate::rune_annotation::flush_save(s);
    #[cfg(windows)]
    {
        let mut capture_notices = Vec::new();
        let mut finalized = Vec::new();
        changed |= s.capture.poll(&mut capture_notices, &mut finalized);
        for (path, consent) in finalized {
            s.finalized_capture(path, consent);
        }
        for (kind, message) in capture_notices {
            s.notify(kind, message);
        }
        let update_safe = !s.shutdown_blocked();
        if let Some(updates) = &mut s.updates {
            changed |= updates.poll(std::time::Instant::now(), update_safe);
        }
        let events: Vec<_> = s
            .hotkeys
            .as_ref()
            .map(|h| h.events.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            let span = tracing::info_span!(parent: None, "desktop.command");
            let _entered = span.enter();
            changed = true;
            use crate::hotkeys::Event;
            match event {
                Event::ToggleReplay => s.toggle_capture(NativeMode::Replay),
                Event::ToggleRecord => s.toggle_capture(NativeMode::Recording),
                Event::SaveReplay => s.save_replay(),
                Event::ToggleQuickRecord => s.toggle_screencast(),
                Event::Screenshot(target) => crate::rune_tools::screenshot(s, target),
                Event::BindingCaptured(row, result) => {
                    if s.binding_row == Some(row) {
                        s.binding_row = None;
                        match result {
                            Ok(Some(binding)) => s.shortcut_drafts[row] = binding,
                            Ok(None) => {}
                            Err(error) => s.notify(NoticeKind::Error, error),
                        }
                    }
                }
            }
        }
        let events: Vec<_> = s
            .tray
            .as_ref()
            .map(|t| t.take_events())
            .unwrap_or_default();
        for event in events {
            let span = tracing::info_span!(parent: None, "desktop.command");
            let _entered = span.enter();
            changed = true;
            match event.as_str() {
                "quit" => s.request_quit(tx),
                "library" | "settings" => {
                    s.go(if event == "library" {
                        Page::Library
                    } else {
                        Page::Settings
                    });
                    if let Some(handle) = &s.handle {
                        handle.open();
                    }
                }
                "open" | "show" => {
                    if let Some(h) = &s.handle {
                        h.open();
                    }
                }
                "toggle-replay" => s.toggle_capture(NativeMode::Replay),
                "record" => s.toggle_capture(NativeMode::Recording),
                "replay" => s.save_replay(),
                "quick-record" => s.toggle_screencast(),
                "fullscreen" => crate::rune_tools::screenshot(
                    s,
                    toolkit::core::workflow::CaptureTarget::Fullscreen,
                ),
                "region" => {
                    crate::rune_tools::screenshot(s, toolkit::core::workflow::CaptureTarget::Region)
                }
                _ => s.go(Page::Tools),
            }
        }
        if let Some(tray) = &mut s.tray {
            tray.update_quick_state(s.capture.quick_tray_state(), &s.preferences.hotkeys[6]);
            let _ = tray.update(s.capture.tray_state(), &s.preferences.hotkeys);
        }
    }
    let mut animate = s.editor.playing();
    #[cfg(windows)]
    {
        animate |= s.capture.active;
    }
    if !s.headless {
        tx.wake_after(Duration::from_millis(if animate { 16 } else { 100 }));
    }
    changed
}

#[cfg(windows)]
fn window_picker(s: &State) -> El {
    use toolkit::core::workflow::CaptureTarget;
    let close = |s: &mut State| s.window_picker_open = false;
    let mut list = col().w_full().gap(6.0);
    match &s.window_picker {
        None => list = list.child(theme::small("Looking for windows…").role("status")),
        Some(Err(error)) => list = list.child(theme::small(error.clone()).wrap().role("alert")),
        Some(Ok(windows)) if windows.is_empty() => {
            list = list.child(
                theme::small("No other visible windows. Open an app and refresh this list.").wrap(),
            )
        }
        Some(Ok(windows)) => {
            for window in windows {
                let id = window.id.clone();
                list = list.child(
                    Btn::new(format!("capture-window-{id}"), window.title.clone())
                        .wide()
                        .on(move |s, _| {
                            close(s);
                            crate::rune_tools::screenshot_with_window(
                                s,
                                CaptureTarget::Window,
                                Some(id.clone()),
                            );
                        })
                        .build(),
                );
            }
        }
    }
    let panel = theme::floating(
        col()
            .key("screenshot-window-picker")
            .role("dialog")
            .label("Choose window to capture")
            .modal(true, close)
            .w(510.0)
            .padding(16.0)
            .gap(12.0),
    )
    .on_press(|_: &mut State| {})
    .child(theme::h1("Choose window to capture"))
    .child(scroll(list).max_h(310.0))
    .child(
        row()
            .gap(8.0)
            .child(
                Btn::new("refresh-screenshot-windows", "Refresh windows")
                    .disabled(s.window_picker.is_none())
                    .on(|s, _| crate::rune_tools::choose_screenshot_window(s))
                    .build(),
            )
            .child(
                Btn::new("close-screenshot-windows", "Cancel")
                    .on(move |s, _| close(s))
                    .build(),
            ),
    );
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::black(0.45))
        .on_press(close)
        .child(row().w_full().pt(60.0).justify_center().child(panel))
}

#[cfg(windows)]
fn region_delivery(s: &State) -> El {
    use crate::rune_tools::{RegionDelivery, deliver_selected_region};
    let close = |s: &mut State| {
        if !s.region_delivery_pending && !s.region_save_dialog {
            s.selected_region = None;
        }
    };
    let frame = &s.selected_region.as_ref().unwrap().0;
    let busy = s.region_delivery_pending || s.region_save_dialog;
    let mut panel = theme::floating(
        col()
            .key("screenshot-region-delivery")
            .role("dialog")
            .label("Finish screenshot")
            .modal(true, close)
            .w(480.0)
            .padding(16.0)
            .gap(12.0),
    )
    .on_press(|_: &mut State| {})
    .child(theme::h1("Finish screenshot"))
    .child(theme::small(format!(
        "{} × {} px selected",
        frame.width(),
        frame.height()
    )));
    if let Some(error) = &s.region_delivery_error {
        panel = panel.child(theme::small(error.clone()).wrap().role("alert"));
    }
    if busy {
        panel = panel.child(theme::small("Finishing screenshot…").role("status"));
    }
    panel = panel.child(
        row()
            .gap(8.0)
            .flex_wrap()
            .child(
                Btn::new("region-delivery-copy", "Copy only")
                    .disabled(busy)
                    .on(|s, _| deliver_selected_region(s, RegionDelivery::Copy))
                    .build(),
            )
            .child(
                Btn::new("region-delivery-save", "Save")
                    .disabled(busy)
                    .on(|s, _| deliver_selected_region(s, RegionDelivery::Save))
                    .build(),
            )
            .child(
                Btn::new("region-delivery-save-as", "Save elsewhere…")
                    .disabled(busy)
                    .on(|s, tx| {
                        if s.region_save_dialog {
                            return;
                        }
                        s.region_save_dialog = true;
                        tx.save_file(
                            rune::FileDialogOptions::default().filter("PNG", &["png"]),
                            |s: &mut State, answer, _| {
                                s.region_save_dialog = false;
                                match answer {
                                    Ok(Some(path)) => {
                                        deliver_selected_region(s, RegionDelivery::SaveAs(path))
                                    }
                                    Err(error) => s.region_delivery_error = Some(error.to_string()),
                                    _ => {}
                                }
                            },
                        );
                    })
                    .build(),
            )
            .child(
                Btn::new("region-delivery-edit", "Save and edit")
                    .primary()
                    .disabled(busy)
                    .on(|s, _| deliver_selected_region(s, RegionDelivery::Edit))
                    .build(),
            )
            .child(
                Btn::new("region-delivery-cancel", "Cancel")
                    .ghost()
                    .disabled(busy)
                    .on(move |s, _| close(s))
                    .build(),
            ),
    );
    el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::black(0.45))
        .on_press(close)
        .child(row().w_full().pt(60.0).justify_center().child(panel))
}
#[tracing::instrument(skip_all, parent = None, name = "ui.keyboard")]
pub fn on_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    #[cfg(windows)]
    if let Some(row) = s.binding_row {
        match event.key {
            Key::Modifier { .. } => {}
            Key::Escape => s.set_binding_row(None),
            _ => {
                s.set_binding_row(None);
                match crate::hotkeys::binding_from_event(event) {
                    Ok(binding) => s.shortcut_drafts[row] = binding,
                    Err(error) => s.notify(NoticeKind::Error, error),
                }
            }
        }
        return true;
    }
    #[cfg(windows)]
    if s.window_picker_open || s.selected_region.is_some() || s.update_dialog_open {
        return false;
    }
    if matches!(event.key, Key::Command('k')) {
        crate::rune_palette::toggle(s);
        return true;
    }
    if s.palette.is_some() {
        return crate::rune_palette::key(s, event, tx);
    }
    if matches!(event.key, Key::Command('o')) {
        s.browse(tx);
        return true;
    }
    if tx.focused().is_some() {
        return false;
    }
    if s.page == Page::Editor && s.page_available(Page::Editor) {
        return s.editor.key(event);
    }
    false
}
/// Title-bar height; on Windows the caption buttons sit over its trailing edge.
pub const TITLEBAR: f32 = 40.0;

pub fn clip_title(s: &State, path: &std::path::Path) -> String {
    s.preferences
        .custom_display_name(path)
        .map(str::to_owned)
        .unwrap_or_else(|| recordings::title(path))
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.foreground(theme::c(theme::T1));
    cx.caption_color(theme::c(theme::T2));
    let trailing = cx.chrome_insets().trailing;
    let content = if !s.page_available(s.page) {
        page()
            .child(heading("Feature disabled"))
            .child(theme::small("Choose your tools in Settings > Features."))
    } else {
        match s.page {
            Page::Library => library(s),
            Page::Capture => capture(s),
            Page::Editor => crate::rune_editor::view(s),
            Page::Disk => crate::rune_tools::disk_view(s),
            Page::Tools => crate::rune_tools::view(s),
            Page::Settings => settings::view(s),
        }
    };
    let mut card = col()
        .key("content")
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .fill(theme::c(theme::BG))
        .corners([10.0, 0.0, 0.0, 0.0])
        .clip_corners([10.0, 0.0, 0.0, 0.0])
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: theme::white(0.08),
            ..rune::Shadow::default()
        })
        .child(content);
    if !s.notice.is_empty() {
        // Floats over the page's bottom-right corner; it never takes layout space.
        card = card.child(
            row()
                .justify_end()
                .pin(Some(24.0), None, Some(24.0), Some(16.0))
                .child(notice(s)),
        );
    }
    let mut root = col().w_full().h_full().fill(theme::c(theme::DEEP)).child(
        row().w_full().grow(1.0).min_h(0.0).child(rail(s)).child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .child(titlebar(s, trailing))
                .child(card),
        ),
    );
    #[cfg(windows)]
    if s.update_dialog_open && let Some(updates) = &s.updates {
        root = root.child(settings::update_dialog(updates));
    }
    #[cfg(windows)]
    if s.window_picker_open {
        root = root.child(window_picker(s));
    }
    #[cfg(windows)]
    if s.selected_region.is_some() {
        root = root.child(region_delivery(s));
    }
    if let Some(palette) = crate::rune_palette::view(s) {
        root = root.child(palette);
    }
    root
}

/// Capture state as the rail, tray and toasts show it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Off,
    Starting,
    Paused,
    Ready,
    Recording,
    Saving,
}
pub fn capture_status(s: &State) -> (Status, String) {
    #[cfg(windows)]
    {
        s.capture.status()
    }
    #[cfg(not(windows))]
    {
        let _ = s;
        (Status::Off, String::new())
    }
}
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    if total >= 3_600 {
        format!("{}:{:02}:{:02}", total / 3_600, total / 60 % 60, total % 60)
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

fn rail(s: &State) -> El {
    let mut nav = col()
        .key("rail")
        .role("tablist")
        .label("Main")
        .w(72.0)
        .h_full()
        .pt(10.0)
        .pb(12.0)
        .gap(4.0)
        .items_center()
        .window_drag()
        .child(el().h(30.0).mb(10.0).center().child(theme::glyph(
            &icons::LOGO,
            22.0,
            theme::c(theme::T1),
        )));
    for (page, key, i, title) in [
        (Page::Library, "library", &icons::LIBRARY, "Library"),
        (Page::Capture, "capture", &icons::CAPTURE, "Capture"),
        (Page::Tools, "tools", &icons::TOOLS, "Tools"),
        (Page::Disk, "disk", &icons::DISK, "Disk usage"),
    ] {
        if !s.page_available(page) { continue; }
        let on = s.page == page;
        nav = nav.child(
            theme::rail_item(&format!("nav-{key}"), i, title, on, move |s, _| s.go(page))
                .no_window_drag(),
        );
    }
    let (status, time) = capture_status(s);
    let (tint, word, name) = match status {
        Status::Off => (theme::T3, "Off", "Capture off"),
        Status::Starting => (theme::BUSY, "Starting", "Starting capture"),
        Status::Paused => (theme::BUSY, "Paused", "Screencast paused"),
        Status::Ready => (theme::ACCENT, "Ready", "Replay ready"),
        Status::Recording => (theme::REC, "REC", "Recording"),
        Status::Saving => (theme::BUSY, "Saving", "Saving capture"),
    };
    let mut light = col()
        .key("nav-status")
        .role("button")
        .label(if time.is_empty() {
            name.to_string()
        } else {
            format!("{name}, {time}")
        })
        .focusable(true)
        .w(56.0)
        .pt(8.0)
        .pb(7.0)
        .gap(4.0)
        .items_center()
        .radius(8.0)
        .hover(theme::white(0.04))
        .no_window_drag()
        .on_press(|s: &mut State| s.go(Page::Capture))
        .child(theme::status_light(theme::c(tint)))
        .child(
            text(word)
                .font(theme::RAIL)
                .color(theme::c(match status {
                    Status::Recording => theme::REC_T,
                    Status::Off => theme::T3,
                    _ => theme::T1,
                }))
                .single_line(),
        );
    if !time.is_empty() {
        light = light.child(
            text(time)
                .font(theme::KBD.features("'tnum' 1"))
                .color(theme::c(theme::T3))
                .single_line(),
        );
    }
    nav = nav.child(theme::spacer());
    #[cfg(windows)]
    if let Some(updates) = &s.updates {
        use crate::updates::Status;
        let label = match updates.status() {
            Status::Available(_) => Some("Update available"),
            Status::Downloading(_) => Some("Downloading update"),
            Status::Ready(_) => Some("Update ready"),
            _ => None,
        };
        if let Some(label) = label {
            nav = nav.child(
                col()
                    .key("nav-updates")
                    .role("button")
                    .label(label)
                    .focusable(true)
                    .w(56.0)
                    .py(7.0)
                    .gap(4.0)
                    .items_center()
                    .radius(8.0)
                    .hover(theme::white(0.04))
                    .no_window_drag()
                    .on_press(|s: &mut State| s.update_dialog_open = true)
                    .child(theme::glyph(&icons::DOWNLOAD, 20.0, theme::c(theme::ACCENT)))
                    .child(text("Update").font(theme::RAIL).color(theme::c(theme::T1))),
            );
        }
    }
    let nav = if s.page_available(Page::Capture) { nav.child(light) } else { nav };
    nav
        .child(el().h(4.0))
        .child(
            theme::rail_item(
                "nav-settings",
                &icons::SETTINGS,
                "Settings",
                s.page == Page::Settings,
                |s, _| s.go(Page::Settings),
            )
            .no_window_drag(),
        )
}

fn section_tab(page: Page) -> (&'static rune::Icon, &'static str) {
    match page {
        Page::Capture => (&icons::CAPTURE, "Capture"),
        Page::Tools => (&icons::TOOLS, "Tools"),
        Page::Disk => (&icons::DISK, "Disk usage"),
        Page::Settings => (&icons::SETTINGS, "Settings"),
        _ => (&icons::LIBRARY, "Library"),
    }
}

fn titlebar(s: &State, trailing: f32) -> El {
    let (i, title) = section_tab(s.section);
    let mut tabs = row()
        .key("tabs")
        .role("tablist")
        .label("Open")
        .gap(4.0)
        .min_w(0.0)
        .center_y()
        .child(theme::tab(
            "tab-section",
            theme::glyph(i, 15.0, theme::c(theme::T3)),
            title,
            s.page == s.section,
            |s, _| s.page = s.section,
            None,
        ));
    if let Some(path) = &s.editor.path {
        let kind = if recordings::is_image(path) {
            &icons::IMAGE
        } else {
            &icons::FILM
        };
        tabs = tabs.child(theme::tab(
            "tab-editor",
            theme::glyph(kind, 15.0, theme::c(theme::T3)),
            &clip_title(s, path),
            s.page == Page::Editor,
            |s, _| s.page = Page::Editor,
            Some(Box::new(|s: &mut State, _| {
                if s.editor.close() && s.page == Page::Editor {
                    s.page = s.section;
                }
            })),
        ));
    }
    if let Some(tool) = s.tools.open_tool() {
        tabs = tabs.child(theme::tab(
            "tab-tool",
            theme::glyph(
                crate::rune_tools::tool_icon(tool),
                15.0,
                theme::c(theme::T3),
            ),
            crate::rune_tools::tool_title(tool),
            s.page == Page::Tools && s.section != Page::Tools,
            move |s, _| crate::rune_tools::open_tool(s, tool),
            Some(Box::new(|s: &mut State, _| {
                s.tools.close();
                if s.page == Page::Tools && s.section != Page::Tools {
                    s.page = s.section;
                }
            })),
        ));
    }
    let search = row()
        .key("search")
        .role("button")
        .label("Search")
        .focusable(true)
        .no_window_drag()
        .w(220.0)
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(theme::white(0.03))
        .hover(theme::white(0.06))
        .box_shadow(rune::Shadow {
            spread: 0.5,
            color: theme::white(0.16),
            ..rune::Shadow::default()
        })
        .on_press(crate::rune_palette::toggle)
        .child(theme::glyph(&icons::SEARCH, 14.0, theme::c(theme::T3)))
        .child(
            text("Search")
                .font(theme::UI)
                .color(theme::c(theme::T3))
                .grow(1.0),
        )
        .child(theme::kbd("Ctrl K"));
    let mut bar = row()
        .key("titlebar")
        .h(TITLEBAR)
        .w_full()
        .pl(2.0)
        .pr(trailing.max(8.0))
        .gap(4.0)
        .center_y()
        .window_drag()
        .child(tabs)
        .child(el().grow(1.0).min_w(12.0))
        .child(search);
    #[cfg(windows)]
    if s.capture.can_save_replay() && s.page != Page::Capture {
        bar = bar.child(el().w(6.0)).child(
            Btn::new("titlebar-save-replay", "Save replay")
                .primary()
                .on(|s, _| {
                    #[cfg(windows)]
                    s.save_replay();
                    #[cfg(not(windows))]
                    let _ = s;
                })
                .build()
                .no_window_drag(),
        );
    }
    bar
}

fn notice(s: &State) -> El {
    let failed = s.notice_kind() == NoticeKind::Error;
    let mut toast = theme::floating(
        row()
            .key("notice")
            .role("status")
            .max_w(560.0)
            .shrink()
            .pl(14.0)
            .pr(6.0)
            .py(6.0)
            .gap(10.0)
            .center_y(),
    )
    .child(theme::glyph(
        if failed {
            &icons::WARNING
        } else {
            &icons::CHECK
        },
        16.0,
        theme::c(if failed { theme::REC_T } else { theme::ACCENT }),
    ))
    .child(
        text(s.notice.clone())
            .font(theme::SMALL)
            .color(theme::c(theme::T1))
            .wrap()
            .wrap_anywhere()
            .shrink(),
    );
    if !s.removed.is_empty() {
        toast = toast.child(
            Btn::new("undo-trash", "Undo")
                .icon(&icons::UNDO)
                .h(26.0)
                .on(|s, _| s.undo_trash())
                .build(),
        );
    }
    toast.child(
        Btn::icon_only("dismiss-notice", "Dismiss", &icons::CLOSE)
            .h(26.0)
            .on(|s, _| s.dismiss_notice())
            .build(),
    )
}

/// Page padding and the header line every page starts with.
pub fn page() -> El {
    col()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .pt(22.0)
        .px(32.0)
        .pb(32.0)
        .gap(18.0)
}
pub fn scroll(e: El) -> El {
    e.scroll(rune::ScrollSpec {
        stick_bottom: false,
    })
    .grow(1.0)
    .min_h(0.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryFilter {
    All,
    Kind(recordings::CaptureKind),
    Favorites,
}

const FILTERS: [(LibraryFilter, &str); 5] = [
    (LibraryFilter::All, "All"),
    (LibraryFilter::Kind(recordings::CaptureKind::Replay), "Replays"),
    (LibraryFilter::Kind(recordings::CaptureKind::Recording), "Recordings"),
    (LibraryFilter::Kind(recordings::CaptureKind::Screenshot), "Screenshots"),
    (LibraryFilter::Favorites, "Favorites"),
];

fn shown(s: &State, path: &std::path::Path) -> bool {
    match s.filter {
        LibraryFilter::Kind(kind) => recordings::capture_kind(path) == Some(kind),
        LibraryFilter::Favorites => s.preferences.favorites.contains(path),
        LibraryFilter::All => true,
    }
}

const LIBRARY_PAGE_SIZE: usize = 100;
struct LibraryResults {
    query: String,
    filter: LibraryFilter,
    indices: Vec<usize>,
}

fn scan_library(s: &State, query: &str) -> Vec<usize> {
    s.files
        .iter()
        .enumerate()
        .filter(|(_, path)| {
            shown(s, path)
                && (query.is_empty()
                    || clip_title(s, path).to_lowercase().contains(query)
                    || path.to_string_lossy().to_lowercase().contains(query))
        })
        .map(|(i, _)| i)
        .collect()
}

fn library_matches(s: &State) -> Ref<'_, [usize]> {
    let query = s.search.text.to_lowercase();
    let cached = s.library_results.borrow().as_ref()
        .is_some_and(|results| results.query == query && results.filter == s.filter);
    if !cached {
        let indices = scan_library(s, &query);
        *s.library_results.borrow_mut() = Some(LibraryResults { query, filter: s.filter, indices });
    }
    Ref::map(s.library_results.borrow(), |results| results.as_ref().unwrap().indices.as_slice())
}

fn library_offset(s: &State, total: usize) -> usize {
    s.library_page.min(total.saturating_sub(1) / LIBRARY_PAGE_SIZE) * LIBRARY_PAGE_SIZE
}

fn visible_thumbnail_paths(s: &State) -> Vec<PathBuf> {
    if s.page != Page::Library || s.trash_open {
        return Vec::new();
    }
    let matches = library_matches(s);
    let offset = library_offset(s, matches.len());
    matches.iter().skip(offset).take(LIBRARY_PAGE_SIZE).map(|&i| s.files[i].clone()).collect()
}

fn library(s: &State) -> El {
    if s.trash_open {
        return trash_view(s);
    }
    let pending = s.scanner.as_ref().is_some_and(LibraryScanner::is_pending);
    let header = row()
        .w_full()
        .gap(28.0)
        .center_y()
        .flex_wrap()
        .child(theme::h1("Library"))
        .child(theme::chips(
            "library-filter",
            &FILTERS.map(|(_, label)| label),
            FILTERS.iter().position(|(filter, _)| *filter == s.filter).unwrap_or_default(),
            |s, i| {
                if let Some((filter, _)) = FILTERS.get(i) {
                    s.filter = *filter;
                    s.library_page = 0;
                }
            },
        ))
        .child(theme::spacer())
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(
                    theme::field_shell(
                        Some(theme::glyph(&icons::SEARCH, 14.0, theme::c(theme::T3))),
                        theme::input("library-search", "Search clips", &s.search, |s| &mut s.search)
                            .on_input_change(|s: &mut State, _| s.library_page = 0),
                    )
                    .w(220.0),
                )
                .child(
                    Btn::icon_only("refresh", if pending { "Cancel Library scan" } else { "Refresh Library" }, if pending { &icons::CLOSE } else { &icons::RESCAN })
                        .on(move |s, _| {
                            if pending {
                                s.scanner = None;
                                s.library_scan_error = Some("Library scan cancelled. Refresh when your capture folder is available.".into());
                            } else {
                                s.thumbs.invalidate(|_| true);
                                s.refresh();
                            }
                        })
                        .build(),
                )
                .child(
                    Btn::new("import", "Import")
                        .hint("Ctrl O")
                        .disabled(!s.page_available(Page::Editor))
                        .on(|s, tx| s.browse(tx))
                        .build(),
                ),
        );
    let matches = library_matches(s);
    let total = matches.len();
    let offset = library_offset(s, total);
    let now = recordings::local_time(SystemTime::now());
    let yesterday = recordings::local_time(SystemTime::now() - Duration::from_secs(86_400));
    let columns = (((s.library_width + 16.0) / (280.0 + 16.0)).floor() as usize).max(1);
    let mut groups: Vec<(String, Vec<El>)> = Vec::new();
    let mut count = 0;
    for &i in matches.iter().skip(offset).take(LIBRARY_PAGE_SIZE) {
        let path = &s.files[i];
        let title = clip_title(s, path);
        count += 1;
        let when = s
            .file_times
            .get(path)
            .and_then(|t| recordings::local_time(*t));
        let group = match when {
            Some(t) if Some(t.date()) == now.map(|n| n.date()) => "Today".to_string(),
            Some(t) if Some(t.date()) == yesterday.map(|n| n.date()) => "Yesterday".to_string(),
            _ => "Earlier".to_string(),
        };
        let stamp = match when {
            Some(t) if group != "Earlier" => format!("{:02}:{:02}", t.hour, t.minute),
            Some(t) => format!("{} {}", t.day, t.month_name()),
            None => String::new(),
        };
        let card = clip_card(s, i, path, title, stamp);
        match groups.last_mut() {
            Some((name, cards)) if *name == group => cards.push(card),
            _ => groups.push((group, vec![card])),
        }
    }
    let mut body = col()
        .key("library-grid")
        .w_full()
        .gap(18.0)
        .on_layout(|s: &mut State, r| {
            if (s.library_width - r[2]).abs() > 0.5 {
                s.library_width = r[2];
            }
        });
    for (name, cards) in groups {
        body = body.child(
            text(name.clone())
                .font(TextStyleBold::GROUP)
                .color(theme::c(theme::T2))
                .role("heading")
                .level(2)
                .mt(6.0),
        );
        let mut grid = col().w_full().gap(26.0);
        let mut cards = cards.into_iter().peekable();
        while cards.peek().is_some() {
            let mut line = row().w_full().gap(16.0).items_start();
            for _ in 0..columns {
                line = line.child(match cards.next() {
                    Some(card) => card,
                    None => el().grow(1.0).min_w(0.0),
                });
            }
            grid = grid.child(line);
        }
        body = body.child(grid);
    }
    if count == 0 && !pending && s.library_scan_error.is_none() {
        body = body.child(empty_library(s));
    }
    page()
        .child(header)
        .children(pending.then(|| theme::small(if s.files.is_empty() {
            "Scanning your capture folder…"
        } else {
            "Refreshing Library… Showing the previous results."
        }).wrap().role("status")))
        .children(s.library_scan_error.as_ref().map(|error| theme::small(error.clone()).wrap().role("alert")))
        .child(
            row()
                .gap(12.0)
                .child(theme::small(format!(
                    "{}–{} of {total} matches",
                    if total == 0 { 0 } else { offset + 1 },
                    offset + count
                )))
                .child(
                    Btn::new("library-previous", "Previous")
                        .disabled(offset == 0)
                        .on(move |s, _| s.library_page = (offset / LIBRARY_PAGE_SIZE).saturating_sub(1))
                        .build(),
                )
                .child(
                    Btn::new("library-next", "Next")
                        .disabled(offset + count >= total)
                        .on(move |s, _| s.library_page = offset / LIBRARY_PAGE_SIZE + 1)
                        .build(),
                )
                .child(
                    Btn::new("library-trash", "Trash")
                        .on(|s, _| {
                            s.load_trash();
                            s.trash_open = true;
                        })
                        .build(),
                ),
        )
        .child(scroll(body))
}

struct TextStyleBold;
impl TextStyleBold {
    const GROUP: rune::TextStyle = rune::TextStyle::new(12.0, 600.0).lh(16.0);
}

fn empty_library(s: &State) -> El {
    let (title, copy) = if s.files.is_empty() {
        (
            "No captures yet",
            "Captured and imported media appear here. Choose the tools you use in Settings > Features.",
        )
    } else {
        ("Nothing matches", "Try another filter or search.")
    };
    col()
        .w_full()
        .py(64.0)
        .gap(8.0)
        .items_center()
        .child(theme::glyph(&icons::LIBRARY, 28.0, theme::c(theme::T3)))
        .child(theme::h2(title))
        .child(theme::small(copy))
}

fn clip_card(s: &State, i: usize, path: &std::path::Path, title: String, stamp: String) -> El {
    let open = path.to_path_buf();
    let favorite = path.to_path_buf();
    let remove = path.to_path_buf();
    let remove_reference = !crate::preferences::lookup_key(path)
        .starts_with(crate::preferences::lookup_key(&s.preferences.folder));
    let rename = path.to_path_buf();
    let rename_title = title.clone();
    let image = recordings::is_image(path);
    let extension = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_uppercase();
    let starred = s.preferences.favorites.contains(path);
    let selected = s.editor.path.as_deref() == Some(path);
    let mut meta = row()
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            text(title.clone())
                .font(TextStyle500::TITLE)
                .color(theme::c(theme::T1))
                .single_line()
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(stamp)
                .font(TextStyle500::STAMP)
                .color(theme::c(theme::T2))
                .single_line(),
        );
    if let Some(button) = crate::rune_uploads::card_button(s, i, path) {
        meta = meta.child(button);
    }
    if s.rename_path.as_deref() == Some(path) {
        meta = meta.child(
            Btn::new(format!("cancel-rename-{i}"), "Cancel")
                .on(|s, _| s.rename_path = None)
                .build(),
        );
    } else {
        meta = meta.child(
            Btn::new(format!("rename-{i}"), "Rename")
                .h(24.0)
                .on(move |s, tx| {
                    s.rename_path = Some(rename.clone());
                    s.rename_text = TextEdit::new(&rename_title);
                    s.rename_error = None;
                    tx.focus("clip-name", true);
                })
                .build(),
        );
    }
    let rename_field = s.rename_path.as_deref().filter(|target| *target == path).map(|_| {
        let input = theme::input("clip-name", "Clip name", &s.rename_text, |s| &mut s.rename_text)
            .on_key(|s: &mut State, event, _| match event.key {
                Key::Enter => { s.rename_clip(); true }
                Key::Escape => { s.rename_path = None; true }
                _ => false,
            });
        let controls = row().gap(6.0).center_y().w_full()
            .child(theme::field_shell(None, input).grow(1.0).min_w(0.0))
            .child(Btn::new(format!("save-rename-{i}"), "Save name")
                .on(|s, _| s.rename_clip())
                .build());
        let mut field = col().w_full().gap(4.0).child(controls);
        if let Some(error) = s.rename_error {
            field = field.child(theme::small(error).role("alert").color(theme::c(theme::REC_T)));
        }
        field
    });
    let mut card = col()
        .key(format!("capture-{i}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(9.0)
        .child(
            col()
                .key("open")
                .role("button")
                .label(format!("Open {title}"))
                .focusable(true)
                .w_full()
                .on_press(move |s: &mut State| s.open(open.clone()))
                .child(match s.thumbs.get(path) {
                    Some(thumb) => theme::thumb_tile(
                        &thumb.pixels,
                        thumb.duration.map(clock).as_deref(),
                        selected,
                    ),
                    None => theme::tile(
                        if image { &icons::IMAGE } else { &icons::FILM },
                        &extension,
                        selected,
                    ),
                }),
        )
        .child(
            meta.child(
                    Btn::icon_only(
                        format!("favorite-{i}"),
                        if starred { "Unfavorite" } else { "Favorite" },
                        if starred {
                            &icons::STAR_FILLED
                        } else {
                            &icons::STAR
                        },
                    )
                    .h(24.0)
                    .checked(starred)
                    .on(move |s, _| {
                        if !s.preferences.favorites.remove(&favorite) {
                            s.preferences.favorites.insert(favorite.clone());
                        }
                        s.save_preferences();
                    })
                    .build(),
                )
                .child(
                    Btn::icon_only(format!("trash-{i}"), if remove_reference { "Remove from Library" } else { "Move to trash" }, &icons::TRASH)
                        .h(24.0)
                        .on(move |s, _| {
                            let path = remove.clone();
                            if remove_reference {
                                let identity = crate::preferences::lookup_key(&path);
                                s.preferences.imported_files.retain(|imported| crate::preferences::lookup_key(imported) != identity);
                                if s.save_preferences() {
                                    s.files.retain(|file| file != &path);
                                    s.file_times.remove(&path);
                                    s.library_results.get_mut().take();
                                    s.notify(NoticeKind::Success, "Removed from Library. The source file is still in its original location.");
                                    s.refresh();
                                }
                                return;
                            }
                            // Close/checkpoint the selected document before moving its recovery.
                            if s.editor.path.as_ref() == Some(&path) && !s.editor.close() {
                                s.page = Page::Editor;
                                return;
                            }
                            let root = s.preferences.folder.clone();
                            s.job(move || {
                                recordings::trash(&[path], &root)
                                    .map(JobResult::Trash)
                                    .map_err(|e| format!("{e:#}"))
                            });
                        })
                        .build(),
                ),
        );
    if let Some(field) = rename_field {
        card = card.child(field);
    }
    card
}

struct TextStyle500;
impl TextStyle500 {
    const TITLE: rune::TextStyle = rune::TextStyle::new(14.0, 500.0).lh(20.0);
    const STAMP: rune::TextStyle = rune::TextStyle::new(12.0, 440.0)
        .lh(16.0)
        .features("'tnum' 1");
}

fn capture(s: &State) -> El {
    #[cfg(windows)]
    {
        crate::rune_capture::view(s)
    }
    #[cfg(not(windows))]
    {
        let _ = s;
        page()
            .child(theme::h1("Capture"))
            .child(theme::small("Native recording is available on Windows."))
    }
}

fn trash_view(s: &State) -> El {
    let total = s.recovery.len();
    let page_size = 100;
    let offset = s.trash_page.min(total.saturating_sub(1) / page_size) * page_size;
    let mut body = col().gap(12.0);
    if s.trash_scan.is_some() {
        body = body.child(theme::small("Looking for recoverable captures…").role("status"));
    }
    if let Some(error) = &s.trash_error {
        body = body.child(theme::small(error.clone()).wrap().role("alert"));
    }
    if total == 0 && s.trash_scan.is_none() && s.trash_error.is_none() {
        body = body.child(theme::small("Trash is empty."));
    }
    for (i, entry) in s.recovery.iter().enumerate().skip(offset).take(page_size) {
        let Some((source, _)) = entry.first() else {
            continue;
        };
        let entry = entry.clone();
        let label = if entry.len() > 1 {
            "Restore capture and editable work"
        } else {
            "Restore"
        };
        body = body.child(
            row()
                .gap(12.0)
                .child(
                    theme::small(source.display().to_string())
                        .wrap()
                        .wrap_anywhere()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    Btn::new(format!("restore-{i}"), label)
                        .disabled(s.trash_scan.is_some() || !s.jobs.is_empty())
                        .on(move |s, _| {
                            let mut moves = entry.clone();
                            s.job(move || {
                                let message = match recordings::restore(&mut moves) {
                                    Ok(()) => "Restored capture.".into(),
                                    Err(error) => format!("Restore incomplete: {error:#}"),
                                };
                                Ok(JobResult::Restored(moves, message))
                            });
                        })
                        .build(),
                ),
        );
    }
    page()
        .child(heading("Trash"))
        .child(
            row()
                .gap(8.0)
                .flex_wrap()
                .child(
                    Btn::new("trash-back", "Back to Library")
                        .on(|s, _| s.close_trash())
                        .build(),
                )
                .child(
                    Btn::new("trash-refresh", "Refresh Trash")
                        .disabled(s.trash_scan.is_some())
                        .on(|s, _| s.load_trash())
                        .build(),
                )
                .child(
                    Btn::new("trash-previous", "Previous")
                        .disabled(offset == 0)
                        .on(move |s, _| s.trash_page = (offset / page_size).saturating_sub(1))
                        .build(),
                )
                .child(
                    Btn::new("trash-next", "Next")
                        .disabled(offset + page_size >= total)
                        .on(move |s, _| s.trash_page = offset / page_size + 1)
                        .build(),
                ),
        )
        .child(scroll(body))
}

#[cfg(test)]
mod rune_tests {
    use super::*;
    use rune::{Env, Runtime};
    fn runtime() -> Runtime<State> {
        let mut rt = Runtime::new(
            State::with_headless(true),
            view,
            (1200.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    }
    #[test]
    fn administrator_disk_view_offers_drive_scans() {
        let mut rt = runtime();
        rt.state.go(Page::Disk);
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("disk-scan").is_some());

        rt.state.disk.drives = Some(vec!["C:\\".into()]);
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("disk-drive-C:\\").is_some());
        assert!(rt.find("disk-scan").is_none());
    }
    #[test]
    fn feature_combinations_keep_core_pages_and_imported_media() {
        let mut state = State::with_headless(true);
        let imported = PathBuf::from("shadowplay.mp4");
        state.preferences.imported_files.insert(imported.clone());
        state.save_preferences();
        // Directly: set_feature also waits on the process-wide screenshot overlay counter.
        for f in Feature::ALL { state.preferences.features.set(f, false); }
        assert!(state.page_available(Page::Library));
        assert!(state.page_available(Page::Settings));
        for p in [Page::Capture, Page::Tools, Page::Disk, Page::Editor] { assert!(!state.page_available(p)); }
        state.go_disk();
        assert!(state.page == Page::Library);
        state.open(imported.clone());
        assert!(state.editor.path.is_none());
        assert!(!state.editor.feature_change_blocked());
        assert!(state.preferences.imported_files.contains(&imported));
        state.set_feature(Feature::StorageAnalysis, true);
        state.go_disk();
        assert!(state.page == Page::Disk);
        // Disk usage has its own sidebar page; Tools holds the utilities only.
        assert!(!state.page_available(Page::Tools));
        assert!(!state.page_available(Page::Capture));
        state.set_feature(Feature::VideoEditing, true);
        assert!(state.page_available(Page::Editor));
        assert!(!state.allows(Feature::Recording));
        assert_eq!(state.preferences.hotkeys, crate::preferences::default_hotkeys());
    }
    #[test]
    fn disabled_features_disappear_from_navigation_and_remain_reachable_in_settings() {
        let mut rt = runtime();
        for f in Feature::ALL { rt.state.preferences.features.set(f, false); }
        rt.frame(0.0);
        assert!(rt.find("nav-capture").is_none());
        assert!(rt.find("nav-tools").is_none());
        click(&mut rt, "nav-settings");
        click(&mut rt, "settings-tab-7");
        assert!(rt.find("feature-screenshots").is_some());
        click(&mut rt, "feature-screenshots");
        assert!(rt.state.allows(Feature::Screenshots));
        assert!(rt.find("nav-capture").is_some());
    }
    #[test]
    fn storage_analysis_works_without_the_utility_bundle() {
        let mut rt = runtime();
        for f in Feature::ALL { rt.state.preferences.features.set(f, false); }
        rt.state.preferences.features.set(Feature::StorageAnalysis, true);
        rt.frame(0.0);
        assert!(rt.find("nav-tools").is_none());
        click(&mut rt, "nav-disk");
        assert!(rt.state.page == Page::Disk);
        assert!(rt.find("disk-scan").is_some());
    }
    #[cfg(windows)]
    #[test]
    fn capture_view_retains_its_native_surface_draw() {
        let mut state = State::with_headless(true);
        state.page = Page::Capture;
        state.capture.cpu_fixture();
        let mut rt = Runtime::new(state, view, (1200.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(
            rt.surfaces.len(),
            1,
            "Capture must submit a Rune surface draw"
        );
        assert!(rt.surfaces[0].rect[2] > 0.0 && rt.surfaces[0].rect[3] > 0.0);
    }
    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt
            .find(key)
            .unwrap_or_else(|| panic!("Missing clickable element: {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }
    #[cfg(windows)]
    #[test]
    fn sidebar_update_button_opens_and_dismisses_the_dialog() {
        use crate::updates::{Release, Status, Updates};
        use std::time::Instant;

        let mut rt = runtime();
        rt.state.updates = Some(Updates::presentation_fixture(Status::UpToDate, Instant::now()));
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("nav-updates").is_none());

        let release = Release {
            version: "0.1.0-ci.101".into(),
            bytes: 1,
            notes: String::new(),
        };
        for status in [
            Status::Available(release.clone()),
            Status::Downloading(release.clone()),
            Status::Ready(release),
        ] {
            rt.state.updates = Some(Updates::presentation_fixture(status, Instant::now()));
            rt.invalidate();
            rt.frame(0.0);
            click(&mut rt, "nav-updates");
            assert!(rt.state.update_dialog_open);
            assert!(rt.find("update-dialog").is_some());
            click(&mut rt, "close-update-dialog");
            assert!(!rt.state.update_dialog_open);
            assert!(rt.find("update-dialog").is_none());
        }
    }

    #[test]
    fn all_primary_pages_are_reachable_with_pointer_input() {
        let mut rt = runtime();
        for (page, key) in [
            (Page::Capture, "nav-capture"),
            (Page::Tools, "nav-tools"),
            (Page::Disk, "nav-disk"),
            (Page::Settings, "nav-settings"),
            (Page::Library, "nav-library"),
        ] {
            click(&mut rt, key);
            assert!(rt.state.page == page, "{key} did not open its page");
            assert!(rt.state.section == page, "{key} did not select its section");
        }
        click(&mut rt, "nav-status");
        assert!(
            rt.state.page == Page::Capture,
            "The capture light opens Capture"
        );
        assert!(
            rt.state.scanner.is_none(),
            "Headless UI must not scan personal captures"
        );
        assert!(
            !rt.state.has_tray(),
            "Headless UI must not register global OS hooks"
        );
    }
    #[test]
    fn tools_open_as_title_bar_tabs_and_close() {
        let mut rt = runtime();
        click(&mut rt, "nav-tools");
        click(&mut rt, "tools-Ocr");
        assert!(rt.state.tools.open_tool() == Some(toolkit::utilities::Tool::Ocr));
        click(&mut rt, "nav-library");
        assert!(rt.find("tab-tool").is_some(), "An open tool keeps its tab");
        click(&mut rt, "tab-tool");
        assert!(rt.state.page == Page::Tools);
        click(&mut rt, "tab-tool/close");
        assert!(rt.state.tools.open_tool().is_none());
    }
    #[test]
    fn ocr_result_lists_lines_with_confidence() {
        use toolkit::utilities::{OcrEngine, OcrLine, OcrQuad, Output, Recognized};
        let mut rt = runtime();
        click(&mut rt, "nav-tools");
        click(&mut rt, "tools-Ocr");
        let line = |text: &str, row| OcrLine {
            text: text.into(),
            bbox: OcrQuad::from_rect(10., 20. + row as f32 * 30., 120., 24.),
            confidence: Some(0.97),
            row,
        };
        rt.state.tools.set_result_for_test(Output {
            text: "Hello\nWorld".into(),
            image: None,
            preview: None,
            files: vec![],
            ocr: Some(Recognized {
                engine: OcrEngine::Offline,
                lines: vec![line("Hello", 0), line("World", 1)],
                fallback_reason: None,
            }),
        });
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("ocr-lines").is_some(), "OCR results list their lines");
        assert!(rt.find("ocr-line-1").is_some());
        assert!(rt.find("ocr-line-2").is_none());
    }
    #[test]
    fn search_palette_runs_page_commands() {
        let mut rt = runtime();
        click(&mut rt, "search");
        assert!(rt.state.palette.is_some());
        rt.key(KeyEvent {
            key: Key::Text("disk".into()),
            mods: Default::default(),
        });
        rt.frame(0.0);
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Default::default(),
        });
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.palette.is_none());
        assert!(rt.state.page == Page::Disk);
    }
    #[test]
    fn search_edits_bind_to_the_owned_text_model() {
        let mut rt = runtime();
        click(&mut rt, "library-search");
        rt.key(KeyEvent {
            key: Key::Text("日本語 clip".into()),
            mods: Default::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.search.text, "日本語 clip");
    }
    #[test]
    fn tracing_settings_validate_and_can_be_cleared_without_enabling_export() {
        let mut rt = runtime();
        rt.state.page = Page::Settings;
        rt.state.settings_tab = 4;
        rt.frame(0.0);
        assert!(rt.find("otel-url").is_some());
        rt.state.otel_url.text = "https://user:secret@collector".into();
        click(&mut rt, "otel-save");
        assert!(rt.state.preferences.otel_url.is_empty());
        rt.state.otel_url.text = "http://localhost:4318".into();
        click(&mut rt, "otel-save");
        assert_eq!(rt.state.preferences.otel_url, "http://localhost:4318");
        rt.state.otel_url.text.clear();
        click(&mut rt, "otel-save");
        assert!(rt.state.preferences.otel_url.is_empty());
    }

    #[test]
    fn proxy_settings_validate_before_saving() {
        // Tall enough that the proxy section, last on the App tab, is on screen.
        let mut rt =
            Runtime::new(State::with_headless(true), view, (1200.0, 1600.0), Env::new(true, 1.0));
        rt.state.page = Page::Settings;
        rt.state.settings_tab = 4;
        rt.frame(0.0);
        assert!(rt.find("proxy-url").is_none(), "System needs no address");
        click(&mut rt, "proxy-mode-2");
        assert_eq!(rt.state.preferences.proxy.mode, upload::ProxyMode::System, "not before saving");
        rt.state.proxy_url.text = "ftp://proxy".into();
        click(&mut rt, "proxy-save");
        assert_eq!(rt.state.preferences.proxy, upload::ProxyConfig::default(), "rejected");
        rt.state.proxy_url.text = " socks5h://127.0.0.1:1080 ".into();
        click(&mut rt, "proxy-save");
        assert_eq!(rt.state.preferences.proxy.mode, upload::ProxyMode::Manual);
        assert_eq!(rt.state.preferences.proxy.url, "socks5h://127.0.0.1:1080");
        click(&mut rt, "proxy-mode-1");
        assert_eq!(rt.state.preferences.proxy.mode, upload::ProxyMode::None);
    }

    #[test]
    fn settings_changes_do_not_write_user_preferences_in_headless_mode() {
        let mut rt = runtime();
        click(&mut rt, "nav-settings");
        click(&mut rt, "settings-tab-1");
        let before = rt.state.preferences.microphone;
        click(&mut rt, "microphone");
        assert_ne!(rt.state.preferences.microphone, before);
    }
    #[test]
    fn library_card_rename_validates_cancels_and_round_trips_without_moving_media() {
        let dir = tempfile::tempdir().unwrap();
        let clip = dir.path().join("capture.mp4");
        let sidecar = dir.path().join("capture.project.json");
        std::fs::write(&clip, b"recording").unwrap();
        std::fs::write(&sidecar, b"project").unwrap();
        let mut state = State::with_headless(true);
        assert!(state.page == Page::Library);
        state.files.push(clip.clone());
        let mut rt = Runtime::new(state, view, (1200.0, 800.0), Env::new(true, 1.0));
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        click(&mut rt, "rename-0");
        assert_eq!(rt.state.rename_path.as_ref(), Some(&clip));
        rt.state.rename_text = TextEdit::new("Discard this");
        click(&mut rt, "cancel-rename-0");
        assert_eq!(rt.state.preferences.custom_display_name(&clip), None);

        click(&mut rt, "rename-0");
        rt.state.rename_text = TextEdit::new("   ");
        click(&mut rt, "save-rename-0");
        assert!(rt.state.rename_path.is_some());
        assert_eq!(rt.state.preferences.custom_display_name(&clip), None);

        rt.state.rename_text = TextEdit::new("Match highlight");
        click(&mut rt, "save-rename-0");
        assert!(rt.state.rename_path.is_none());
        rt.state.search = TextEdit::new("highlight");
        rt.invalidate();
        rt.frame(0.0);
        assert_eq!(&*library_matches(&rt.state), &[0]);

        let preferences = dir.path().join("preferences.json");
        rt.state.preferences.save_to(&preferences).unwrap();
        let reloaded: Preferences = serde_json::from_slice(&std::fs::read(preferences).unwrap()).unwrap();
        assert_eq!(reloaded.custom_display_name(&clip), Some("Match highlight"));
        assert_eq!(std::fs::read(clip).unwrap(), b"recording");
        assert_eq!(std::fs::read(sidecar).unwrap(), b"project");
    }

    #[test]
    fn diagnostics_view_shows_an_actionable_error_and_unverified_gpu_and_supports_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("my captures");
        let mut rt = runtime();
        click(&mut rt, "nav-settings");
        click(&mut rt, "settings-tab-6");
        assert!(rt.find("run-setup-checks").is_some());

        let mut config = diagnostics::Config::capture(folder.clone());
        config.ffmpeg = dir.path().join("missing-ffmpeg.exe").into_os_string();
        config.ffprobe = dir.path().join("missing-ffprobe.exe").into_os_string();
        config.ffmpeg_override = true;
        config.ffprobe_override = true;
        rt.state.diagnostics.start(config, rt.state.wake.clone());
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("cancel-setup-checks").is_some());

        let start = std::time::Instant::now();
        while !rt.state.diagnostics.poll() {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(1));
        }
        let report = rt.state.diagnostics.report.as_ref().unwrap();
        assert!(report.checks.iter().any(|c| c.id == "ffmpeg" && c.status == diagnostics::Status::Error && c.action.is_some()));
        assert!(report.checks.iter().any(|c| c.id == "gpu_capture" && c.status == diagnostics::Status::NotVerified && !c.blocking));
        assert!(report.checks.iter().any(|c| c.id == "recording_folder" && c.path.as_ref() == Some(&folder)));
        rt.invalidate();
        rt.frame(0.0);
        assert!(rt.find("setup-ffmpeg").is_some());
        assert!(rt.find("setup-gpu_capture").is_some());

        let cancel = CancelToken::new();
        let (_tx, rx) = mpsc::sync_channel(1);
        rt.state.diagnostics.running = Some((cancel.clone(), rx));
        rt.invalidate();
        rt.frame(0.0);
        click(&mut rt, "cancel-setup-checks");
        assert!(cancel.is_cancelled());
        assert!(!rt.state.diagnostics.poll());
    }

    #[test]
    fn library_ten_thousand_paths_share_one_scan_and_only_queue_the_visible_page() {
        use std::{hint::black_box, time::Instant};

        let mut state = State::with_headless(true);
        state.files = (0..10_000).map(|i| PathBuf::from(format!("recording-{i}.mp4"))).collect();
        state.search = TextEdit::new("recording-");
        state.library_page = 99;
        let query = state.search.text.clone();
        let start = Instant::now();
        // Before K9, each of the view and thumbnail paths scanned for results and again for the offset.
        for _ in 0..4 {
            black_box(scan_library(&state, &query));
        }
        let before = start.elapsed();

        let start = Instant::now();
        let count = library_matches(&state).len();
        let offset = library_offset(&state, count);
        let cached = library_matches(&state).as_ptr();
        let visible = visible_thumbnail_paths(&state);
        assert_eq!(cached, library_matches(&state).as_ptr());
        let after = start.elapsed();
        println!("K9 (10,000 paths): 4 scans {before:?}, 1 scan {after:?}");
        assert_eq!(visible, state.files[offset..]);
        assert_eq!(visible.len(), LIBRARY_PAGE_SIZE);

        state.search = TextEdit::new("special");
        let renamed = state.files.last().unwrap().clone();
        assert!(visible_thumbnail_paths(&state).is_empty());
        state.rename_path = Some(renamed.clone());
        state.rename_text = TextEdit::new("Special capture");
        state.rename_clip();
        assert_eq!(visible_thumbnail_paths(&state), [renamed]);
        assert_eq!(library_offset(&state, library_matches(&state).len()), 0);

        state.files.pop();
        state.library_results.get_mut().take(); // LibraryScanner's replacement invalidates the indices.
        assert!(visible_thumbnail_paths(&state).is_empty());
        assert_eq!(library_offset(&state, library_matches(&state).len()), 0);
    }

    #[test]
    fn library_paging_reaches_filtered_old_files_and_clamps_page() {
        let mut state = State::with_headless(true);
        state.files = (0..701)
            .map(|i| PathBuf::from(format!("recording-{i}.mp4")))
            .collect();
        state.library_page = 6;
        assert_eq!(library_offset(&state, library_matches(&state).len()), 600);
        state.search = TextEdit::new("recording-700");
        assert_eq!(library_matches(&state).len(), 1);
        assert_eq!(library_offset(&state, library_matches(&state).len()), 0);
        assert_eq!(
            &state.files[library_matches(&state)[0]],
            &PathBuf::from("recording-700.mp4")
        );
    }
    #[test]
    fn long_notice_can_be_dismissed_at_wide_and_narrow_widths() {
        for width in [1200.0, 640.0] {
            let mut state = State::with_headless(true);
            state.notify(NoticeKind::Error, "A long shortcut warning with several details. ".repeat(8));
            state.notify(NoticeKind::Success, "Saved");
            let mut rt = Runtime::new(state, view, (width, 800.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let (x, y) = rt.find("dismiss-notice").expect("dismiss button");
            assert!(x > 0.0 && x < width && y > 0.0 && y < 800.0, "button outside window: {x}, {y}");
            click(&mut rt, "dismiss-notice");
            assert_eq!(rt.state.notice, "Saved");
        }
    }

    #[test]
    fn notices_use_explicit_outcomes_and_retain_queued_errors() {
        let mut state = State::with_headless(true);
        state.notify(
            NoticeKind::Error,
            "Permission denied. Choose another folder.",
        );
        state.notify(NoticeKind::Success, "Saved");
        assert!(state.notice_kind() == NoticeKind::Error);
        assert_eq!(state.notice_queue.len(), 1);
        state.dismiss_notice();
        assert_eq!(state.notice, "Saved");
        assert!(state.notice_kind() == NoticeKind::Success);
        state.notice = "Disk is full".into();
        assert!(state.notice_kind() == NoticeKind::Error);
    }
    #[test]
    fn failed_preference_write_rolls_back_live_snapshot_and_retains_error() {
        let mut state = State::with_headless(true);
        let folder = state.preferences.folder.clone();
        let microphone = state.preferences.microphone;
        state.preferences.folder = PathBuf::from("another-folder");
        state.preferences.microphone = !microphone;
        state.preferences.features.set(Feature::Recording, false);
        assert!(!state.persist_preferences(|_| anyhow::bail!("Disk full")));
        assert_eq!(state.preferences.folder, folder);
        assert_eq!(state.preferences.microphone, microphone);
        assert!(state.preferences.features.selected(Feature::Recording));
        assert!(state.notice_kind() == NoticeKind::Error);
        state.notify(NoticeKind::Success, "Unrelated task finished");
        assert!(state.notice.contains("Disk full"));
        assert_eq!(state.notice_queue.len(), 1);
    }
}

use telemetry::ThreadBuilderExt as _;
