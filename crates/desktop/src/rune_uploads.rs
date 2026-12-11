//! Uploads in the Rune UI: the Settings tab, the per-card upload button, auto-upload consent,
//! and the UI-side model of what the `uploads` worker reports. Nothing here touches disk, the
//! keyring or the network; it sends commands to the worker and applies its events on the UI
//! thread. The pasted share link is parsed here but its key goes straight to the worker.
use crate::{
    preferences::{Destination, Preferences},
    recordings::{CaptureKind, capture_kind},
    rune_theme::{self as theme, Btn, icons},
    rune_ui::{NoticeKind, State as App, settings_header},
    uploads::{self, Command, Event, Known, SavedLink},
};
use rune::{El, TextEdit, Tx, col, row};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};
use upload::immich::ShareLink;

/// What the user agreed to when a capture started: auto-upload to this destination, for
/// these kinds of capture, as of this settings generation.
#[derive(Clone, Debug)]
pub(crate) struct CaptureConsent {
    destination: Destination,
    generation: u64,
    screenshots: bool,
    recordings: bool,
}

/// What a card's upload button shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Card {
    NotUploaded,
    Queued,
    /// Percent sent, 0 to 100.
    Uploading(u8),
    Uploaded,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Queued,
    Uploading { sent: u64, total: u64 },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Idle,
    Running,
    Connected(String),
    Failed(String),
}

/// What `poll` asks the application to do with a worker event.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Notice(NoticeKind, String),
    /// Put this link on the clipboard (a "Copy link" press).
    Copy(String),
    /// An upload finished; copy `link` if the user asked for that.
    Uploaded { link: Option<String> },
    /// A share link was stored in the keyring; make it the destination and tell the worker
    /// whether that was saved.
    Saved(SavedLink),
}

pub struct State {
    enabled: bool,
    wake: Option<rune::Waker>,
    handle: Option<uploads::Handle>,
    pub known: HashMap<PathBuf, Known>,
    pub activity: HashMap<PathBuf, Activity>,
    /// Where the share link's key is saved, once it is.
    pub saved_in: Option<String>,
    pub replacing: bool,
    pub check: Check,
    /// Album name from the last successful check, for the upload notice.
    pub album: Option<String>,
    pub link: TextEdit,
    consent_generation: u64,
}

impl State {
    /// `enabled` is false for headless runs: no worker, no network, no keyring.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            wake: None,
            handle: None,
            known: HashMap::new(),
            activity: HashMap::new(),
            saved_in: None,
            replacing: false,
            check: Check::Idle,
            album: None,
            link: TextEdit::new("").secure(),
            consent_generation: 0,
        }
    }

    pub fn configured(preferences: &Preferences) -> bool {
        preferences.uploads.active().is_some()
    }

    /// Called from `setup`: remember the waker and start the worker if a destination is set.
    pub fn start(&mut self, wake: rune::Waker, preferences: &Preferences) {
        self.wake = Some(wake);
        if Self::configured(preferences) {
            self.ensure(preferences);
        }
    }

    /// Start the worker if it is not running (after the first use, or after a shutdown that
    /// did not end the program).
    fn ensure(&mut self, preferences: &Preferences) -> bool {
        if !self.enabled {
            return false;
        }
        if self.handle.is_some() {
            return true;
        }
        let Some(wake) = self.wake.clone() else {
            return false;
        };
        match uploads::Handle::spawn(uploads::WorkerConfig::production(wake)) {
            Ok(handle) => {
                handle.send(configure(preferences));
                self.handle = Some(handle);
                true
            }
            Err(_) => false,
        }
    }

    fn send(&mut self, preferences: &Preferences, command: Command) -> bool {
        self.ensure(preferences)
            && self
                .handle
                .as_ref()
                .is_some_and(|handle| handle.send(command))
    }

    /// Push the destination to the worker after a settings change.
    pub fn configure(&mut self, preferences: &Preferences) {
        if self.handle.is_some() || Self::configured(preferences) {
            self.send(preferences, configure(preferences));
        }
    }

    /// Whether the configured destination takes `path`.
    pub fn accepts(preferences: &Preferences, path: &Path) -> bool {
        preferences
            .uploads
            .active()
            .is_some_and(|d| uploads::accepts(&d.kind, path))
    }

    pub fn upload(&mut self, preferences: &Preferences, path: PathBuf) {
        if !Self::accepts(preferences, &path)
            || matches!(
                self.activity.get(&path),
                Some(Activity::Queued | Activity::Uploading { .. })
            )
        {
            return;
        }
        let previous = self.activity.insert(path.clone(), Activity::Queued);
        if !self.send(preferences, Command::Upload(path.clone())) {
            match previous {
                Some(old) => self.activity.insert(path, old),
                None => self.activity.remove(&path),
            };
        }
    }

    pub fn cancel(&mut self, preferences: &Preferences, path: PathBuf) {
        self.send(preferences, Command::Cancel(path));
    }

    pub fn copy_link(&mut self, preferences: &Preferences, path: PathBuf) {
        self.send(preferences, Command::CopyLink(path));
    }

    /// Check the saved destination without uploading anything.
    pub fn check(&mut self, preferences: &Preferences) {
        if !Self::configured(preferences) {
            self.check = Check::Failed("Save an Immich share link first.".into());
            return;
        }
        self.check = Check::Running;
        if !self.send(preferences, Command::Check) {
            self.check = Check::Failed("Uploads are not available in this window.".into());
        }
    }

    /// Parse the pasted link and hand it to the worker to store. Nothing is persisted when
    /// the link does not parse.
    pub fn save_link(&mut self, preferences: &Preferences) {
        let link = match ShareLink::parse(&self.link.text) {
            Ok(link) => link,
            Err(e) => {
                self.check = Check::Failed(sentence(&e.to_string()));
                return;
            }
        };
        let id = preferences
            .uploads
            .active()
            .map_or_else(|| uploads::DEFAULT_ID.to_owned(), |d| d.id.clone());
        let command = Command::SaveLink {
            id,
            origin: link.origin().to_owned(),
            credential: link.credential().clone(),
        };
        if self.send(preferences, command) {
            self.check = Check::Idle;
        } else {
            self.check = Check::Failed("Uploads are not available in this window.".into());
        }
    }

    /// Stop the worker before quitting; see [`uploads::Handle::shutdown`]. Never blocks longer
    /// than the worker's grace period, and uploads do not block quitting.
    pub fn shutdown(&mut self) {
        if let Some(mut handle) = self.handle.take() {
            handle.shutdown();
        }
        self.activity
            .retain(|_, a| matches!(a, Activity::Failed(_)));
    }

    /// How the card for `path` should look. `modified` is its mtime from the last scan.
    pub fn card(&self, path: &Path, modified: Option<SystemTime>) -> Card {
        match self.activity.get(path) {
            Some(Activity::Queued) => return Card::Queued,
            Some(Activity::Uploading { sent, total }) => {
                let percent = if *total == 0 {
                    0
                } else {
                    sent.saturating_mul(100) / total
                };
                return Card::Uploading(percent.min(100) as u8);
            }
            Some(Activity::Failed(message)) => return Card::Failed(message.clone()),
            None => {}
        }
        match (self.known.get(path), modified) {
            (Some(known), Some(time)) if known.modified_ms != uploads::unix_ms(time) => {
                Card::NotUploaded
            }
            (Some(_), _) => Card::Uploaded,
            _ => Card::NotUploaded,
        }
    }

    /// Apply the worker's events. Returns whether anything changed, and what to show or copy.
    pub fn poll(&mut self) -> (bool, Vec<Outcome>) {
        let events = self
            .handle
            .as_ref()
            .map(uploads::Handle::poll)
            .unwrap_or_default();
        let stopped = self.handle.as_ref().is_some_and(uploads::Handle::stopped);
        let changed = !events.is_empty() || stopped;
        let mut out = Vec::new();
        for event in events {
            self.apply(event, &mut out);
        }
        if stopped {
            self.handle.take();
            self.activity.clear();
            if self.check == Check::Running {
                self.check =
                    Check::Failed("The upload worker stopped. Check the connection again.".into());
            }
        }
        (changed, out)
    }

    pub fn apply(&mut self, event: Event, out: &mut Vec<Outcome>) {
        match event {
            Event::Loaded { known, warning } => {
                self.known = known.into_iter().collect();
                if let Some(warning) = warning {
                    out.push(Outcome::Notice(NoticeKind::Error, warning));
                }
            }
            Event::Credentials { saved_in } => {
                self.saved_in = saved_in;
                self.replacing = false;
            }
            Event::Saved(result) => match result {
                Ok(saved) => {
                    self.link.clear();
                    out.push(Outcome::Saved(saved));
                }
                Err(message) => self.check = Check::Failed(message),
            },
            // Only the check the UI is waiting for: after a new link was saved or removed, a
            // late answer is about the old one.
            Event::Checked(_) if self.check != Check::Running => {}
            Event::Checked(result) => {
                self.check = match result {
                    Ok(report) => {
                        self.album = report.album_name.clone();
                        Check::Connected(report.summary)
                    }
                    Err(message) => Check::Failed(sentence(&message)),
                };
            }
            Event::Started { path } => {
                self.activity
                    .insert(path, Activity::Uploading { sent: 0, total: 0 });
            }
            Event::Progress { path, sent, total } => {
                if let Some(Activity::Uploading { .. }) = self.activity.get(&path) {
                    self.activity.insert(
                        path,
                        Activity::Uploading {
                            sent,
                            total: total.unwrap_or(0),
                        },
                    );
                }
            }
            Event::Uploaded {
                path,
                asset_id,
                size,
                modified_ms,
                link,
            } => {
                self.activity.remove(&path);
                self.known.insert(
                    path,
                    Known {
                        asset_id,
                        size,
                        modified_ms,
                    },
                );
                out.push(Outcome::Uploaded { link });
            }
            // Only for a file the UI still shows as uploaded.
            Event::Link { path, url } if self.known.contains_key(&path) => {
                out.push(Outcome::Copy(url));
            }
            Event::Link { .. } => {}
            Event::Cancelled { path } => {
                self.activity.remove(&path);
            }
            Event::Stale { path } => {
                self.activity.remove(&path);
                self.known.remove(&path);
                out.push(Outcome::Notice(
                    NoticeKind::Error,
                    "The file changed since it was uploaded. Upload it again to get a link."
                        .into(),
                ));
            }
            Event::Failed { path, message } => {
                let message = format!("Upload: {}", sentence(&message));
                if self.known.contains_key(&path) && !self.activity.contains_key(&path) {
                    // Copying the link failed; the upload itself is still good.
                } else {
                    self.activity
                        .insert(path, Activity::Failed(message.clone()));
                }
                out.push(Outcome::Notice(NoticeKind::Error, message));
            }
            Event::Warning(message) => out.push(Outcome::Notice(NoticeKind::Error, message)),
        }
    }
}

/// Engine errors are lower-case clauses; the UI shows sentences.
fn sentence(message: &str) -> String {
    let message = message.trim();
    let mut chars = message.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

pub(crate) fn capture_consent(s: &App) -> Option<CaptureConsent> {
    let p = &s.preferences.uploads;
    let (screenshots, recordings) = (p.auto_upload_screenshots, p.auto_upload_recordings);
    ((screenshots || recordings) && s.uploads.saved_in.is_some()).then_some(())?;
    Some(CaptureConsent {
        destination: p.active()?.clone(),
        generation: s.uploads.consent_generation,
        screenshots,
        recordings,
    })
}

/// Whether a capture at `path` that started with `consent` is uploaded now: auto-upload must
/// still apply to the same destination, at the same settings generation, for its kind.
pub(crate) fn consent_covers(s: &App, path: &Path, consent: &CaptureConsent) -> bool {
    let Some(active) = capture_consent(s) else {
        return false;
    };
    if active.destination != consent.destination || active.generation != consent.generation {
        return false;
    }
    match capture_kind(path) {
        Some(CaptureKind::Screenshot) => consent.screenshots && active.screenshots,
        Some(CaptureKind::Recording | CaptureKind::Replay) => {
            consent.recordings && active.recordings
        }
        None => false,
    }
}

/// A capture that started with `consent` was saved: upload it if the consent still covers it.
pub(crate) fn finalized(s: &mut App, path: PathBuf, consent: CaptureConsent) {
    if consent_covers(s, &path, &consent) {
        s.uploads.upload(&s.preferences, path);
    }
}

fn configure(preferences: &Preferences) -> Command {
    Command::Configure {
        destination: preferences.uploads.active().cloned(),
        proxy: preferences.proxy.clone(),
    }
}

/// The destination changed: captures already running no longer have consent, and what the UI
/// knew about the old one no longer applies.
fn destination_changed(s: &mut App) {
    let u = &mut s.uploads;
    u.consent_generation = u.consent_generation.wrapping_add(1);
    u.known.clear();
    u.activity.clear();
    u.album = None;
}

/// Run from `rune_ui::poll`: apply worker events, copy links, store a saved link.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (changed, outcomes) = s.uploads.poll();
    for outcome in outcomes {
        match outcome {
            Outcome::Notice(kind, message) => s.notify(kind, message),
            Outcome::Copy(url) => {
                tx.copy(url);
                s.notify(NoticeKind::Success, "Link copied.");
            }
            Outcome::Uploaded { link } => {
                let name = s
                    .preferences
                    .uploads
                    .active()
                    .map_or("Immich", |d| uploads::kind_label(&d.kind))
                    .to_owned();
                let mut message = match &s.uploads.album {
                    Some(album) => format!("Uploaded to {name} album \u{201c}{album}\u{201d}."),
                    None => format!("Uploaded to {name}."),
                };
                if s.preferences.uploads.copy_link_after_upload
                    && let Some(link) = link
                {
                    tx.copy(link);
                    message.push_str(" Link copied.");
                }
                s.notify(NoticeKind::Success, message);
            }
            Outcome::Saved(saved) => link_saved(s, saved),
        }
    }
    changed
}

/// The worker stored a pasted link: make it the destination. The worker switches to it (and
/// the keyring forgets the other credential kind) only once preferences are saved; if saving
/// fails it restores the previous secret instead, so the keyring, the worker and the restored
/// preferences all stay on the old link.
fn link_saved(s: &mut App, saved: SavedLink) {
    s.preferences.uploads.destinations = vec![saved.destination];
    let kept = s.save_preferences();
    s.uploads.send(&s.preferences, Command::FinishLink { keep: kept });
    if kept {
        if saved.changed {
            destination_changed(s);
        }
        s.uploads.saved_in = Some(saved.saved_in);
        s.uploads.replacing = false;
        s.notify(NoticeKind::Success, "Share link saved.");
    } else {
        // `save_preferences` already restored the previous settings.
        s.uploads.check = Check::Failed("Could not save the upload settings.".into());
    }
}

// ---- card control -----------------------------------------------------------------------

/// The upload button before Favorite on a Library card, only when a destination is set.
pub fn card_button(s: &App, i: usize, path: &Path) -> Option<El> {
    let destination = s.preferences.uploads.active()?;
    let name = uploads::kind_label(&destination.kind);
    let key = format!("upload-{i}");
    if !uploads::accepts(&destination.kind, path) {
        return Some(
            Btn::icon_only(
                key,
                format!("{name} does not accept this file format"),
                &icons::CLOUD_UP,
            )
            .h(24.0)
            .disabled(true)
            .build(),
        );
    }
    let target = path.to_path_buf();
    let button = match s.uploads.card(path, s.file_times.get(path).copied()) {
        Card::NotUploaded => Btn::icon_only(key, format!("Upload to {name}"), &icons::CLOUD_UP)
            .h(24.0)
            .on(move |s, _| s.uploads.upload(&s.preferences, target.clone())),
        Card::Queued => Btn::new(key, "Queued").h(24.0).on(move |s, _| {
            s.uploads.cancel(&s.preferences, target.clone());
        }),
        Card::Uploading(percent) => Btn::new(key, format!("{percent}%"))
            .h(24.0)
            .on(move |s, _| s.uploads.cancel(&s.preferences, target.clone())),
        Card::Uploaded => Btn::icon_only(key, "Copy link", &icons::LINK)
            .h(24.0)
            .checked(true)
            .on(move |s, _| s.uploads.copy_link(&s.preferences, target.clone())),
        Card::Failed(_) => Btn::icon_only(key, "Retry upload", &icons::WARNING)
            .h(24.0)
            .rec()
            .on(move |s, _| s.uploads.upload(&s.preferences, target.clone())),
    };
    Some(button.build())
}

// ---- settings tab -----------------------------------------------------------------------

pub fn settings(s: &App) -> El {
    let p = &s.preferences;
    let u = &s.uploads;
    let configured = State::configured(p);
    let server = p
        .uploads
        .active()
        .and_then(|d| d.settings.get("server"))
        .map(String::as_str);
    let mut section = col().w_full().child(settings_header("Uploads", None));
    if let (Some(store), Some(server), false) = (&u.saved_in, server, u.replacing) {
        section = section.child(theme::setting(
            "Immich share link",
            Some(&format!("{server}. Saved in {store}")),
            Btn::new("uploads-replace", "Replace")
                .on(|s, _| s.uploads.replacing = true)
                .build(),
            false,
        ));
    } else {
        section = section.child(theme::setting(
            "Immich share link",
            Some(
                "Paste a shared link with upload permission, such as \
                 https://photos.example.com/share/... Its key is stored in the system \
                 credential store, never in settings",
            ),
            row()
                .gap(8.0)
                .center_y()
                .child(
                    theme::field_shell(
                        None,
                        theme::input("uploads-link", "Immich share link", &u.link, |s| {
                            &mut s.uploads.link
                        })
                        .secure(),
                    )
                    .w(280.0),
                )
                .child(
                    Btn::new("uploads-save", "Save")
                        .disabled(u.link.text.trim().is_empty())
                        .on(|s, _| {
                            s.uploads.save_link(&s.preferences);
                        })
                        .build(),
                ),
            false,
        ));
    }
    let status = match &u.check {
        Check::Idle => "Reads the album and permissions without uploading anything.".to_owned(),
        Check::Running => "Checking...".to_owned(),
        Check::Connected(summary) => summary.clone(),
        Check::Failed(message) => message.clone(),
    };
    // A failed save already restored the previous settings: flipping back would leave the
    // unsaved value in memory, where `capture_consent` reads it.
    let auto = |key: &'static str, title: &'static str, on: bool, flip: fn(&mut Preferences)| {
        theme::switch(key, title, on, move |s, _| {
            flip(&mut s.preferences);
            if s.save_preferences() {
                s.uploads.consent_generation = s.uploads.consent_generation.wrapping_add(1);
            }
        })
    };
    section
        .child(theme::setting(
            "Check connection",
            Some(&status),
            if u.check == Check::Running {
                Btn::new("uploads-cancel-check", "Cancel")
                    .on(|s, _| {
                        s.uploads.send(&s.preferences, Command::CancelCheck);
                    })
                    .build()
            } else {
                Btn::new("uploads-check", "Check connection")
                    .disabled(!configured)
                    .on(|s, _| {
                        s.uploads.check(&s.preferences);
                    })
                    .build()
            },
            false,
        ))
        .child(theme::setting(
            "Upload new screenshots automatically",
            Some("Only screenshots taken while this is on. Your existing library is never uploaded in bulk."),
            auto(
                "uploads-auto-screenshots",
                "Upload new screenshots automatically",
                p.uploads.auto_upload_screenshots,
                |p| p.uploads.auto_upload_screenshots = !p.uploads.auto_upload_screenshots,
            ),
            false,
        ))
        .child(theme::setting(
            "Upload new recordings automatically",
            Some("Recordings and saved replays made while this is on."),
            auto(
                "uploads-auto-recordings",
                "Upload new recordings automatically",
                p.uploads.auto_upload_recordings,
                |p| p.uploads.auto_upload_recordings = !p.uploads.auto_upload_recordings,
            ),
            false,
        ))
        .child(theme::setting(
            "Copy link after upload",
            Some("The copied link opens the whole shared album for anyone who has it, not just this capture."),
            theme::switch(
                "uploads-copy-link",
                "Copy link after upload",
                p.uploads.copy_link_after_upload,
                |s, _| {
                    let u = &mut s.preferences.uploads;
                    u.copy_link_after_upload = !u.copy_link_after_upload;
                    // On failure the previous settings are already restored.
                    s.save_preferences();
                },
            ),
            false,
        ))
        .child(theme::setting(
            "Remove",
            Some("Cancels uploads, removes the saved share link, forgets what was uploaded and turns auto-upload off."),
            Btn::new("uploads-remove", "Remove")
                .disabled(!configured || u.check == Check::Running)
                .on(|s, _| remove(s))
                .build(),
            true,
        ))
}

fn remove(s: &mut App) {
    let u = &mut s.preferences.uploads;
    let Some(id) = u.active().map(|d| d.id.clone()) else {
        return;
    };
    u.destinations.clear();
    // The opt-in was for the removed destination; a link saved later must be opted into
    // again.
    u.auto_upload_screenshots = false;
    u.auto_upload_recordings = false;
    if !s.save_preferences() {
        // `save_preferences` restored the previous settings.
        return;
    }
    destination_changed(s);
    s.uploads.configure(&s.preferences);
    s.uploads.send(&s.preferences, Command::Remove(id));
    s.uploads.link.clear();
    s.uploads.saved_in = None;
    s.uploads.replacing = false;
    s.uploads.check = Check::Idle;
    s.notify(NoticeKind::Success, "Upload destination removed.");
}

/// One-time startup cleanup after the preview build's Kielbox Cloud: delete its keyring
/// token and state files (on a background thread, as the keyring can be slow), drop the old
/// settings from `preferences.json` and say so once.
pub fn remove_legacy_cloud(s: &mut App) {
    let url = std::mem::take(&mut s.preferences.legacy_cloud_url);
    if url.trim().is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("kielbox-cloud-cleanup".into())
        .spawn(move || {
            let secrets = uploads::Secrets::open_default();
            for problem in uploads::remove_legacy_cloud(
                &url,
                Path::new(uploads::STATE_DIR),
                &*secrets.store,
            ) {
                tracing::warn!("{problem}");
            }
        });
    // Saving writes the file without the Cloud keys, so this runs once.
    s.save_preferences();
    s.notify(NoticeKind::Success, uploads::CLOUD_REMOVED_NOTICE);
}

#[cfg(test)]
#[path = "rune_uploads_tests.rs"]
mod tests;
