//! Kielbox Cloud in the Rune UI: the Settings tab, the per-card cloud button, and the UI-side
//! model of what the `cloud` worker reports. Nothing here touches disk, the keyring or the
//! network; it sends commands to the worker and applies its events on the UI thread.
use crate::{
    cloud::{self, Command, Credentials, Event, Known},
    preferences::Preferences,
    rune_theme::{self as theme, Btn, icons},
    rune_ui::{NoticeKind, State as App, settings_header},
};
use rune::{El, TextEdit, Tx, col};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Settings choices for new share links, in days (0 = never).
pub const SHARE_DAYS: [u32; 4] = [1, 7, 30, 0];
fn expiry_label(days: u32) -> String {
    match days {
        0 => "Never".into(),
        1 => "1 day".into(),
        _ => format!("{days} days"),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CaptureConsent {
    origin: String,
    generation: u64,
}

/// What a card's cloud button shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Card {
    NotUploaded,
    Queued,
    /// Percent sent, 0 to 100.
    Uploading(u8),
    Uploaded,
    /// Creating the share link.
    Sharing,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Queued,
    Uploading { sent: u64, total: u64 },
    Sharing,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Test {
    Idle,
    Running,
    Connected(String),
    Failed(String),
}

/// What `poll` asks the application to do with a worker event.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Notice(NoticeKind, String),
    /// Put this share link on the clipboard.
    Copy {
        origin: String,
        url: String,
    },
    VerifiedOrigin(String),
}

pub struct State {
    enabled: bool,
    wake: Option<rune::Waker>,
    handle: Option<cloud::Handle>,
    pub known: HashMap<PathBuf, Known>,
    pub activity: HashMap<PathBuf, Activity>,
    /// Where the service token is saved, once it is.
    pub saved_in: Option<String>,
    pub replacing: bool,
    pub test: Test,
    pub url: TextEdit,
    pub client_id: TextEdit,
    pub client_secret: TextEdit,
    consent_generation: u64,
}

impl State {
    /// `enabled` is false for headless runs: no worker, no network, no keyring.
    pub fn new(preferences: &Preferences, enabled: bool) -> Self {
        Self {
            enabled,
            wake: None,
            handle: None,
            known: HashMap::new(),
            activity: HashMap::new(),
            saved_in: None,
            replacing: false,
            test: Test::Idle,
            url: TextEdit::new(&preferences.cloud_url),
            client_id: TextEdit::new(""),
            client_secret: TextEdit::new("").secure(),
            consent_generation: 0,
        }
    }

    pub fn configured(preferences: &Preferences) -> bool {
        cloud::normalize_url(&preferences.cloud_url).is_ok()
    }

    /// Called from `setup`: remember the waker and start the worker if the cloud is set up.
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
        match cloud::Handle::spawn(cloud::WorkerConfig::production(wake)) {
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

    /// Push the address and share expiry to the worker after a settings change.
    pub fn configure(&mut self, preferences: &Preferences) {
        if self.handle.is_some() || Self::configured(preferences) {
            self.send(preferences, configure(preferences));
        }
    }

    pub fn upload(&mut self, preferences: &Preferences, path: PathBuf) {
        if !Self::configured(preferences)
            || ::cloud::content_type_for(&path).is_none()
            || matches!(
                self.activity.get(&path),
                Some(Activity::Queued | Activity::Uploading { .. } | Activity::Sharing)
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

    pub fn share(&mut self, preferences: &Preferences, path: PathBuf) {
        if !self.activity.contains_key(&path)
            && self.send(preferences, Command::Share(path.clone()))
        {
            self.activity.insert(path, Activity::Sharing);
        }
    }

    /// Test the typed address and token, or the saved token when none was typed.
    pub fn test(&mut self, preferences: &Preferences, url: &str) {
        let id = self.client_id.text.trim().to_owned();
        let secret = self.client_secret.text.clone();
        if id.is_empty() != secret.is_empty() {
            self.test = Test::Failed("Enter both the client ID and the client secret.".into());
            return;
        }
        let credentials = (!id.is_empty()).then_some(Credentials {
            client_id: id,
            client_secret: secret,
        });
        self.test = Test::Running;
        let command = Command::Test {
            url: url.to_owned(),
            credentials,
        };
        if !self.send(preferences, command) {
            self.test = Test::Failed("Kielbox Cloud is not available in this window.".into());
        }
    }

    /// Stop the worker before quitting; see [`cloud::Handle::shutdown`]. Never blocks longer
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
            Some(Activity::Sharing) => return Card::Sharing,
            Some(Activity::Failed(message)) => return Card::Failed(message.clone()),
            None => {}
        }
        match (self.known.get(path), modified) {
            (Some(known), Some(time)) if known.modified_ms != cloud::unix_ms(time) => {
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
            .map(cloud::Handle::poll)
            .unwrap_or_default();
        let stopped = self.handle.as_ref().is_some_and(cloud::Handle::stopped);
        let changed = !events.is_empty() || stopped;
        let mut out = Vec::new();
        for event in events {
            self.apply(event, &mut out);
        }
        if stopped {
            self.handle.take();
            self.activity.clear();
            if self.test == Test::Running {
                self.test =
                    Test::Failed("The Cloud worker stopped. Try the connection again.".into());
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
            Event::Tested(result) => {
                self.test = match result {
                    Ok(tested) => {
                        if tested.saved_in.is_some() {
                            self.client_id.clear();
                            self.client_secret.clear();
                        }
                        out.push(Outcome::VerifiedOrigin(tested.url));
                        Test::Connected(tested.identity)
                    }
                    Err(message) => Test::Failed(message),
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
                item_id,
                size,
                modified_ms,
            } => {
                self.activity.remove(&path);
                self.known.insert(
                    path,
                    Known {
                        item_id,
                        size,
                        modified_ms,
                    },
                );
                out.push(Outcome::Notice(
                    NoticeKind::Success,
                    "Uploaded to the cloud.".into(),
                ));
            }
            Event::Shared { path, origin, url } => {
                self.activity.remove(&path);
                out.push(Outcome::Copy { origin, url });
            }
            Event::Revoked { path } => {
                self.activity.remove(&path);
                out.push(Outcome::Notice(
                    NoticeKind::Success,
                    "Share link revoked.".into(),
                ));
            }
            Event::Cancelled { path } => {
                self.activity.remove(&path);
            }
            Event::Stale { path } => {
                self.activity.remove(&path);
                self.known.remove(&path);
                out.push(Outcome::Notice(
                    NoticeKind::Error,
                    "The file changed since it was uploaded. Upload it again to share it.".into(),
                ));
            }
            Event::MissingItem { path } => {
                self.activity.remove(&path);
                self.known.remove(&path);
                out.push(Outcome::Notice(
                    NoticeKind::Error,
                    "This capture was removed from Cloud. You can upload it again.".into(),
                ));
            }
            Event::Failed { path, message } => {
                let message = format!("Cloud: {message}");
                if matches!(self.activity.get(&path), Some(Activity::Sharing)) {
                    // The upload is still good; only the link failed.
                    self.activity.remove(&path);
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

pub(crate) fn capture_consent(s: &App) -> Option<CaptureConsent> {
    (s.preferences.cloud_auto_upload && s.cloud.saved_in.is_some()).then_some(())?;
    Some(CaptureConsent {
        origin: cloud::normalize_url(&s.preferences.cloud_url).ok()?,
        generation: s.cloud.consent_generation,
    })
}

pub(crate) fn finalized(s: &mut App, path: PathBuf, consent: CaptureConsent) {
    if capture_consent(s).is_some_and(|active| {
        active.origin == consent.origin && active.generation == consent.generation
    }) {
        s.cloud.upload(&s.preferences, path);
    }
}

fn configure(preferences: &Preferences) -> Command {
    Command::Configure {
        url: preferences.cloud_url.clone(),
        share_days: preferences.cloud_share_days,
        proxy: preferences.proxy.clone(),
    }
}

/// Run from `rune_ui::poll`: apply worker events, copy links, queue new captures.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let (changed, outcomes) = s.cloud.poll();
    for outcome in outcomes {
        match outcome {
            Outcome::Notice(kind, message) => s.notify(kind, message),
            Outcome::Copy { origin, url } => {
                if cloud::normalize_url(&s.preferences.cloud_url)
                    .ok()
                    .as_deref()
                    == Some(origin.as_str())
                {
                    tx.copy(url);
                    s.notify(NoticeKind::Success, "Share link copied.");
                }
            }
            Outcome::VerifiedOrigin(url) => {
                if cloud::normalize_url(&s.preferences.cloud_url)
                    .ok()
                    .as_deref()
                    != Some(url.as_str())
                {
                    let previous = std::mem::replace(&mut s.preferences.cloud_url, url);
                    if s.save_preferences() {
                        s.cloud.consent_generation = s.cloud.consent_generation.wrapping_add(1);
                        s.cloud.known.clear();
                        s.cloud.saved_in = None;
                        s.cloud.configure(&s.preferences);
                    } else {
                        s.preferences.cloud_url = previous;
                        s.cloud.test =
                            Test::Failed("Could not save the verified Cloud address.".into());
                    }
                }
            }
        }
    }
    changed
}

// ---- card control -----------------------------------------------------------------------

/// The cloud button before Favorite on a Library card, only when a cloud address is set.
pub fn card_button(s: &App, i: usize, path: &Path) -> Option<El> {
    if !State::configured(&s.preferences) {
        return None;
    }
    let key = format!("cloud-{i}");
    if ::cloud::content_type_for(path).is_none() {
        return Some(
            Btn::icon_only(
                key,
                "This file format cannot be uploaded to Cloud",
                &icons::CLOUD_UP,
            )
            .h(24.0)
            .disabled(true)
            .build(),
        );
    }
    let target = path.to_path_buf();
    let button = match s.cloud.card(path, s.file_times.get(path).copied()) {
        Card::NotUploaded => Btn::icon_only(key, "Upload to cloud", &icons::CLOUD_UP)
            .h(24.0)
            .on(move |s, _| s.cloud.upload(&s.preferences, target.clone())),
        Card::Queued => Btn::new(key, "Queued").h(24.0).on(move |s, _| {
            s.cloud.cancel(&s.preferences, target.clone());
        }),
        Card::Uploading(percent) => Btn::new(key, format!("{percent}%"))
            .h(24.0)
            .on(move |s, _| s.cloud.cancel(&s.preferences, target.clone())),
        Card::Uploaded => Btn::icon_only(key, "Copy share link", &icons::LINK)
            .h(24.0)
            .checked(true)
            .on(move |s, _| s.cloud.share(&s.preferences, target.clone())),
        Card::Sharing => Btn::icon_only(key, "Creating share link", &icons::LINK)
            .h(24.0)
            .disabled(true),
        Card::Failed(_) => Btn::icon_only(key, "Retry upload", &icons::WARNING)
            .h(24.0)
            .rec()
            .on(move |s, _| s.cloud.upload(&s.preferences, target.clone())),
    };
    Some(button.build())
}

// ---- settings tab -----------------------------------------------------------------------

pub fn settings(s: &App) -> El {
    let p = &s.preferences;
    let c = &s.cloud;
    let mut section = col()
        .w_full()
        .child(settings_header("Cloud", None))
        .child(theme::setting(
            "Address",
            Some("Your Kielbox Cloud, for example https://cloud.example.com"),
            theme::field_shell(
                None,
                theme::input("cloud-url", "Cloud address", &c.url, |s| &mut s.cloud.url),
            )
            .w(280.0),
            false,
        ));
    let edited_origin =
        cloud::normalize_url(&c.url.text).ok() != cloud::normalize_url(&p.cloud_url).ok();
    if let (Some(store), false, false) = (&c.saved_in, c.replacing, edited_origin) {
        section = section.child(theme::setting(
            "Service token",
            Some(&format!("Saved in {store}")),
            Btn::new("cloud-replace", "Replace")
                .on(|s, _| s.cloud.replacing = true)
                .build(),
            false,
        ));
    } else {
        section = section
            .child(theme::setting(
                "Client ID",
                Some("From the Cloudflare Access service token"),
                theme::field_shell(
                    None,
                    theme::input("cloud-client-id", "Client ID", &c.client_id, |s| {
                        &mut s.cloud.client_id
                    }),
                )
                .w(280.0),
                false,
            ))
            .child(theme::setting(
                "Client secret",
                Some("Stored in the system credential store, never in settings"),
                theme::field_shell(
                    None,
                    theme::input(
                        "cloud-client-secret",
                        "Client secret",
                        &c.client_secret,
                        |s| &mut s.cloud.client_secret,
                    )
                    .secure(),
                )
                .w(280.0),
                false,
            ));
    }
    let status = match &c.test {
        Test::Idle => "Checks the address and token before applying the connection.".to_owned(),
        Test::Running => "Testing...".to_owned(),
        Test::Connected(identity) => format!("Connected as {identity}"),
        Test::Failed(message) => message.clone(),
    };
    section
        .child(theme::setting(
            "Test connection",
            Some(&status),
            if c.test == Test::Running {
                Btn::new("cloud-cancel-test", "Cancel test")
                    .on(|s, _| { s.cloud.send(&s.preferences, Command::CancelTest); })
                    .build()
            } else {
                Btn::new("cloud-test", "Test connection").on(|s, _| test_connection(s)).build()
            },
            false,
        ))
        .child(theme::setting(
            "Upload new captures automatically",
            Some("Only captures made while this is on. Your existing library is never uploaded in bulk."),
            theme::switch(
                "cloud-auto-upload",
                "Upload new captures automatically",
                p.cloud_auto_upload,
                |s, _| {
                    s.preferences.cloud_auto_upload = !s.preferences.cloud_auto_upload;
                    if s.save_preferences() {
                        s.cloud.consent_generation = s.cloud.consent_generation.wrapping_add(1);
                    } else {
                        s.preferences.cloud_auto_upload = !s.preferences.cloud_auto_upload;
                    }
                },
            ),
            false,
        ))
        .child(theme::setting(
            "Share links expire after",
            None,
            theme::segmented(
                "cloud-share-days",
                "Share links expire after",
                SHARE_DAYS
                    .into_iter()
                    .map(|days| (expiry_label(days), p.cloud_share_days == days))
                    .collect(),
                |s, i| {
                    let previous = std::mem::replace(&mut s.preferences.cloud_share_days, SHARE_DAYS[i]);
                    if s.save_preferences() {
                        s.cloud.configure(&s.preferences);
                    } else {
                        s.preferences.cloud_share_days = previous;
                    }
                },
            ),
            false,
        ))
        .child(theme::setting(
            "Web library",
            Some("Browse everything you uploaded in your browser"),
            Btn::new("cloud-open-web", "Open web library")
                .disabled(!State::configured(p))
                .on(|s, tx| {
                    let url = s.preferences.cloud_url.trim().to_owned();
                    if let Err(e) = tx.open_url(&url) {
                        s.notify(NoticeKind::Error, format!("Could not open the web library: {e}"));
                    }
                })
                .build(),
            false,
        ))
        .child(theme::setting(
            "Disconnect",
            Some("Cancels Cloud work and removes the saved token for this address."),
            Btn::new("cloud-disconnect", "Disconnect")
                .disabled(!State::configured(p) || c.test == Test::Running)
                .on(|s, _| disconnect(s))
                .build(),
            true,
        ))
}

fn test_connection(s: &mut App) {
    let url = match cloud::normalize_url(&s.cloud.url.text) {
        Ok(url) => url,
        Err(message) => {
            s.cloud.test = Test::Failed(message);
            return;
        }
    };
    s.cloud.test(&s.preferences, &url);
}

fn disconnect(s: &mut App) {
    let previous = std::mem::take(&mut s.preferences.cloud_url);
    let auto_upload = std::mem::replace(&mut s.preferences.cloud_auto_upload, false);
    if !s.save_preferences() {
        s.preferences.cloud_url = previous;
        s.preferences.cloud_auto_upload = auto_upload;
        return;
    }
    s.cloud.consent_generation = s.cloud.consent_generation.wrapping_add(1);
    s.cloud.configure(&s.preferences);
    s.cloud.send(&s.preferences, Command::Forget(previous));
    s.cloud.url.clear();
    s.cloud.client_id.clear();
    s.cloud.client_secret.clear();
    s.cloud.known.clear();
    s.cloud.activity.clear();
    s.cloud.saved_in = None;
    s.cloud.test = Test::Idle;
    s.notify(NoticeKind::Success, "Cloud disconnected.");
}

#[cfg(test)]
#[path = "rune_cloud_tests.rs"]
mod tests;
