//! Native capture/replay ownership, independent of the view tree.
use crate::features::Feature;
use crate::{
    preferences::Preferences,
    quick_recording, recordings,
    rune_uploads::CaptureConsent,
    rune_theme::{self as theme, Btn, icons},
    rune_ui::{self as ui, State as AppState, color},
    tray::QuickState,
};
use rune::row;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use crate::screencast_hud::{self as hud, Phase};
use crate::screencast_layout as layout;
use windows_capture::pipeline::{self, PipelineEvent, RecorderCommand};
type Finalized = (PathBuf, Option<CaptureConsent>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum NativeMode {
    #[default]
    Replay,
    Recording,
}

/// What a quick screencast records, and where its HUD goes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuickTarget {
    pub capture: recording_tools::source::CaptureTarget,
    pub label: String,
    pub placed: Option<hud::Placed>,
}
impl QuickTarget {
    /// The primary display (the shortcut, tray and main button).
    pub fn primary() -> Self {
        Self {
            capture: recording_tools::source::CaptureTarget::Desktop,
            label: "Primary display".into(),
            placed: None,
        }
    }
}

struct Countdown {
    deadline: Instant,
    options: quick_recording::Options,
    consent: Option<CaptureConsent>,
}

#[derive(Default)]
pub struct State {
    worker: Option<JoinHandle<()>>,
    events: Option<mpsc::Receiver<PipelineEvent>>,
    commands: Option<mpsc::SyncSender<RecorderCommand>>,
    stop: Arc<AtomicBool>,
    pub stats: media_core::PipelineStats,
    pub active: bool,
    pub stopping: bool,
    mode: NativeMode,
    recording_consent: Option<CaptureConsent>,
    replay_consent: std::collections::BTreeMap<PathBuf, CaptureConsent>,
    surface: rune::NativeSurface,
    bridge: Option<crate::rune_gpu::Bridge>,
    preview_error: Option<String>,
    quick: Option<quick_recording::Worker>,
    quick_consent: Option<CaptureConsent>,
    quick_state: QuickState,
    quick_stats: recording_tools::stats::StatsSnapshot,
    quick_warnings: Vec<String>,
    quick_countdown: Option<Countdown>,
    quick_target: Option<QuickTarget>,
    hud: Option<hud::Hud>,
    hud_phase: Phase,
    /// The target picker is open.
    pub(crate) picking: bool,
    source_choices: Vec<(Option<crate::preferences::SavedDisplay>, String)>,
    source_events: Option<
        mpsc::Receiver<
            anyhow::Result<(
                Vec<windows_capture::display::Info>,
                Vec<windows_capture::audio_endpoint::AudioEndpoint>,
            )>,
        >,
    >,
    audio_choices: Vec<windows_capture::audio_endpoint::AudioEndpoint>,
    /// Whether the lists above were read, and why the last attempt failed.
    sources_loaded: bool,
    source_error: Option<String>,
    pending: Vec<(pipeline::ReplaySave, Option<CaptureConsent>)>,
    fixture: bool,
}
impl State {
    pub fn cpu_fixture(&mut self) {
        self.fixture = true;
        let _ = self
            .surface
            .push_bytes(rune::native_surface::synthetic(64, 64, 0), 1);
    }
    pub fn gpu_fixture(&mut self) {
        self.fixture = true;
        match crate::rune_gpu::fixture(self.surface.clone()) {
            Ok(mut bridge) => {
                // Only the generated fixture waits; live preview refresh is nonblocking.
                for _ in 0..100 {
                    match bridge.refresh() {
                        Ok(true) => break,
                        Ok(false) => std::thread::sleep(std::time::Duration::from_millis(1)),
                        Err(e) => {
                            self.preview_error = Some(e.to_string());
                            break;
                        }
                    }
                }
                self.bridge = Some(bridge);
            }
            Err(error) => self.preview_error = Some(format!("{error:#}")),
        }
    }
    #[tracing::instrument(skip_all, name = "capture.toggle", fields(mode = ?mode, fps = prefs.fps, height = prefs.height, bitrate = prefs.bitrate))]
    pub fn toggle(
        &mut self,
        mode: NativeMode,
        prefs: &Preferences,
        wake: rune::Waker,
        notice: &mut String,
        consent: Option<CaptureConsent>,
    ) {
        if !prefs.features.allows(Feature::Recording) {
            *notice = "Recording and instant replay are disabled. See Settings > Features.".into();
            return;
        }
        if self.active {
            if self.mode != mode {
                *notice = match self.mode {
                    NativeMode::Recording => "Stop recording before turning on instant replay.",
                    NativeMode::Replay => "Turn off instant replay before starting a recording.",
                }
                .into();
                return;
            }
            self.stop.store(true, Ordering::Release);
            self.stopping = true;
            return;
        }
        if self.worker.is_some() {
            *notice = "The previous recording is still finishing.".into();
            return;
        }
        let mut audio = Vec::new();
        if prefs.system_audio {
            let mut t = media_core::AudioTrack::system();
            t.endpoint_id = prefs.system_audio_device.as_ref().map(|e| e.id.clone());
            audio.push(t);
        }
        if prefs.microphone {
            let mut t = media_core::AudioTrack::microphone();
            t.endpoint_id = prefs.microphone_device.as_ref().map(|e| e.id.clone());
            audio.push(t);
        }
        let display = Some(
            prefs
                .display
                .as_ref()
                .map_or(windows_capture::display::Selection::Primary, |d| {
                    windows_capture::display::Selection::DevicePath(d.id.clone())
                }),
        );
        let options = pipeline::RunOptions {
            video: media_core::VideoConfig {
                width: prefs.height * 16 / 9,
                height: prefs.height,
                fps: prefs.fps,
                bitrate: prefs.bitrate,
                keyframe_interval: prefs.capture_priority.keyframe_interval(prefs.fps),
            },
            display,
            seconds: None,
            output: recordings::new_capture_path(&prefs.folder, "Recording", "mkv"),
            preview: true,
            replay_seconds: prefs.replay_seconds,
            audio,
            record_to_disk: mode == NativeMode::Recording,
            suppress_microphone: prefs.clean_microphone && prefs.microphone,
            ..Default::default()
        };
        let (tx, events) = mpsc::sync_channel(32);
        let (commands, rx) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let fail = tx.clone();
        match std::thread::Builder::new()
            .name("kielbox-native-capture".into())
            .spawn_traced(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pipeline::run_controlled(options, worker_stop, Some(tx), Some(rx))
                }));
                match result {
                    Ok(Err(e)) => {
                        let _ = fail.send(PipelineEvent::Error(format!("{e:#}")));
                    }
                    Err(_) => {
                        let _ = fail.send(PipelineEvent::Error(
                            "Capture worker stopped unexpectedly.".into(),
                        ));
                    }
                    _ => {}
                }
                wake();
            }) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.events = Some(events);
                self.commands = Some(commands);
                self.stop = stop;
                self.active = true;
                self.stopping = false;
                self.mode = mode;
                self.recording_consent = consent.filter(|_| mode == NativeMode::Recording);
                self.stats = Default::default();
                self.preview_error = None;
                *notice = "Starting capture…".into();
            }
            Err(e) => *notice = e.to_string(),
        }
    }
    pub fn can_save_replay(&self) -> bool {
        self.active && !self.stopping && self.stats.encoded > 0
    }
    pub(crate) fn is_active_mode(&self, mode: NativeMode) -> bool {
        self.active && self.mode == mode
    }
    pub(crate) fn can_toggle_mode(&self, mode: NativeMode) -> bool {
        if self.active {
            !self.stopping && self.mode == mode
        } else {
            self.worker.is_none()
        }
    }
    #[tracing::instrument(skip_all, name = "desktop.save_replay")]
    pub fn save_replay(
        &mut self,
        prefs: &Preferences,
        notice: &mut String,
        consent: Option<CaptureConsent>,
    ) {
        if !prefs.features.allows(Feature::Recording) {
            *notice = "Instant replay is disabled. See Settings > Features.".into();
            return;
        }
        if !self.can_save_replay() {
            *notice = if self.active {
                "Wait for the first capture frames before saving a replay."
            } else {
                "Start instant replay before saving a clip."
            }
            .into();
            return;
        }
        let path = recordings::new_capture_path(&prefs.folder, "Replay", "mkv");
        let command = RecorderCommand::SaveReplay {
            path: path.clone(),
            seconds: prefs.replay_seconds,
            suppress_microphone: prefs.microphone && prefs.clean_microphone,
        };
        match self.commands.as_ref().map(|tx| tx.try_send(command)) {
            Some(Ok(())) => {
                if let Some(consent) = consent {
                    self.replay_consent.insert(path, consent);
                }
                *notice = "Saving replay…".into();
            }
            _ => *notice = "Replay is busy. Try again after the current save finishes.".into(),
        }
    }
    pub(crate) fn set_hud(&mut self, hud: Option<hud::Hud>) {
        self.hud = hud;
    }
    /// The screencast shortcut, tray item and main button: cancel a countdown,
    /// stop a running screencast, or record the primary display.
    #[tracing::instrument(skip_all, name = "desktop.quick")]
    pub fn quick(
        &mut self,
        prefs: &Preferences,
        notice: &mut String,
        consent: Option<CaptureConsent>,
    ) {
        if !prefs.features.allows(Feature::Screencasts) {
            *notice = "Screencasts are disabled. See Settings > Features.".into();
            return;
        }
        if self.quick_countdown.is_some() {
            self.cancel_countdown(notice);
            return;
        }
        if let Some(worker) = &self.quick {
            worker.stop();
            self.quick_state = QuickState::Finishing;
            *notice = "Finishing screencast…".into();
            return;
        }
        self.start_quick(QuickTarget::primary(), prefs, notice, consent);
    }
    /// A quick screencast is counting down, starting, running or saving.
    pub(crate) fn quick_busy(&self) -> bool {
        self.quick.is_some() || self.quick_countdown.is_some()
    }
    /// Records `target` after the configured countdown.
    pub(crate) fn start_quick(
        &mut self,
        target: QuickTarget,
        prefs: &Preferences,
        notice: &mut String,
        consent: Option<CaptureConsent>,
    ) {
        if self.quick_busy() {
            *notice = "Finish the current screencast first.".into();
            return;
        }
        let options = quick_recording::Options {
            target: target.capture.clone(),
            cursor: true,
            system_audio: prefs.system_audio,
            microphone: prefs.microphone,
            fps: prefs.fps.min(60),
            folder: prefs.folder.clone(),
        };
        let seconds = layout::normalize_countdown(prefs.screencast_countdown);
        self.quick_target = Some(target);
        self.quick_stats = Default::default();
        self.quick_warnings.clear();
        if seconds == 0 {
            self.show_hud(Phase::Starting);
            if let Err(error) = self.launch_quick(options, consent) {
                *notice = error;
            } else {
                *notice = "Starting screencast…".into();
            }
            return;
        }
        self.quick_countdown = Some(Countdown {
            deadline: Instant::now() + Duration::from_secs(u64::from(seconds)),
            options,
            consent,
        });
        self.quick_state = QuickState::Countdown;
        self.show_hud(Phase::Countdown(seconds));
        *notice = format!("Screencast starts in {seconds} s. Press Esc to cancel.");
    }
    pub(crate) fn cancel_countdown(&mut self, notice: &mut String) {
        if self.quick_countdown.take().is_some() {
            self.quick_state = QuickState::Idle;
            self.quick_target = None;
            self.hide_hud();
            *notice = "Screencast cancelled.".into();
        }
    }
    fn launch_quick(
        &mut self,
        options: quick_recording::Options,
        consent: Option<CaptureConsent>,
    ) -> Result<(), String> {
        match quick_recording::Worker::start(options) {
            Ok(w) => {
                self.quick = Some(w);
                self.quick_consent = consent;
                self.quick_state = QuickState::Starting;
                self.update_hud();
                Ok(())
            }
            Err(e) => {
                self.quick_state = QuickState::Failed;
                self.quick_target = None;
                self.hide_hud();
                Err(format!("{e:#}"))
            }
        }
    }
    fn show_hud(&mut self, phase: Phase) {
        if let Some(hud) = &mut self.hud {
            hud.show(self.quick_target.as_ref().and_then(|t| t.placed.as_ref()), phase.clone());
        }
        self.hud_phase = phase;
    }
    fn hide_hud(&mut self) {
        if self.hud_phase != Phase::Hidden
            && let Some(hud) = &mut self.hud
        {
            hud.hide();
        }
        self.hud_phase = Phase::Hidden;
    }
    /// What the HUD should show for the current screencast phase.
    fn hud_phase_now(&self) -> Phase {
        match self.quick_state {
            QuickState::Countdown => self.quick_countdown.as_ref().map_or(Phase::Hidden, |c| {
                Phase::Countdown(layout::countdown_label(
                    c.deadline.saturating_duration_since(Instant::now()),
                ).max(1))
            }),
            QuickState::Starting => Phase::Starting,
            QuickState::Recording | QuickState::Paused => Phase::Recording {
                elapsed: ui::clock(self.quick_stats.recorded.as_secs_f64()),
                paused: self.quick_state == QuickState::Paused,
            },
            QuickState::Finishing => Phase::Finishing,
            QuickState::Idle | QuickState::Failed => Phase::Hidden,
        }
    }
    /// Pushes a changed HUD phase; unchanged ones cost nothing.
    fn update_hud(&mut self) {
        let phase = self.hud_phase_now();
        if phase == self.hud_phase {
            return;
        }
        if phase == Phase::Hidden {
            self.hide_hud();
        } else if self.hud_phase == Phase::Hidden {
            self.show_hud(phase);
        } else {
            if let Some(hud) = &mut self.hud {
                hud.set_phase(phase.clone());
            }
            self.hud_phase = phase;
        }
    }
    /// Lists displays and audio devices on a worker. Runs whenever the Capture page opens, so
    /// a monitor or headset plugged in since then is there to pick.
    pub(crate) fn refresh_sources(&mut self) {
        if self.source_events.is_some() {
            return;
        }
        self.source_error = None;
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new().name("capture-source-list".into()).spawn_traced(move || {
            let result = (|| {
                use windows_capture::audio_endpoint::{enumerate_audio_endpoints, AudioEndpointKind};
                let displays = windows_capture::display::enumerate()?;
                let mut audio = enumerate_audio_endpoints(AudioEndpointKind::Render)?;
                let microphones = enumerate_audio_endpoints(AudioEndpointKind::Capture)?;
                audio.truncated |= microphones.truncated;
                audio.unavailable_entries += microphones.unavailable_entries;
                audio.endpoints.extend(microphones.endpoints);
                if audio.truncated || audio.unavailable_entries > 0 {
                    anyhow::bail!("Some audio devices could not be listed. Your saved choices are unchanged.");
                }
                Ok((displays, audio.endpoints))
            })();
            let _ = tx.send(result);
        }) {
            Ok(_) => self.source_events = Some(rx),
            Err(error) => self.source_error = Some(format!("Could not list devices: {error}")),
        }
    }
    pub fn quick_tray_state(&self) -> QuickState {
        self.quick_state
    }
    #[tracing::instrument(skip_all, name = "desktop.pause_quick") ]
    pub fn pause_quick(&mut self) {
        if self.quick_state.can_pause() {
            self.quick_state = if self.quick_state == QuickState::Paused {
                QuickState::Recording
            } else {
                QuickState::Paused
            };
            if let Some(worker) = &self.quick {
                worker.pause(self.quick_state == QuickState::Paused);
            }
            self.update_hud();
        }
    }
    pub fn tray_state(&self) -> crate::tray::TrayState {
        crate::tray::TrayState {
            active: self.active,
            stopping: self.stopping,
            native_mode: self.mode,
            replay_ready: self.stats.encoded > 0,
            replay_seconds: self.stats.replay_seconds as u64,
        }
    }
    pub fn poll(
        &mut self,
        notices: &mut Vec<(ui::NoticeKind, String)>,
        finalized: &mut Vec<Finalized>,
    ) -> bool {
        let mut changed = false;
        if let Some(result) = self
            .source_events
            .as_ref()
            .and_then(|rx| match rx.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                    "Listing devices stopped unexpectedly."
                ))),
            })
        {
            self.source_events = None;
            changed = true;
            match result {
                Ok((displays, audio)) => {
                    self.source_choices = displays
                        .into_iter()
                        .filter_map(|d| {
                            if d.unsupported_reason.is_some() {
                                return None;
                            }
                            let id = d.device_path?;
                            let label = format!("{} · {} × {}", d.label, d.width, d.height);
                            Some((
                                Some(crate::preferences::SavedDisplay {
                                    id,
                                    label: label.clone(),
                                }),
                                label,
                            ))
                        })
                        .collect();
                    self.audio_choices = audio;
                    self.sources_loaded = true;
                }
                Err(error) => self.source_error = Some(format!("{error:#}")),
            }
        }
        let (events, native_retired) = self
            .events
            .as_ref()
            .map(|receiver| {
                quick_recording::collect_events(receiver, || {
                    self.worker.as_ref().is_some_and(JoinHandle::is_finished)
                })
            })
            .unwrap_or_default();
        for event in events {
            changed = true;
            match event {
                PipelineEvent::Started(p) => {
                    match crate::rune_gpu::Bridge::new(p.texture, self.surface.clone()) {
                        Ok(b) => self.bridge = Some(b),
                        Err(e) => self.preview_error = Some(format!("{e:#}")),
                    }
                }
                PipelineEvent::Stats(stats) => self.stats = stats,
                PipelineEvent::Finished(stats) => {
                    let empty = stats.encoded == 0;
                    self.stats = stats;
                    self.active = false;
                    self.stopping = false;
                    self.bridge = None;
                    notices.push((
                        ui::NoticeKind::Success,
                        if empty {
                            "Capture cancelled before the first frame."
                        } else {
                            "Capture finished."
                        }
                        .into(),
                    ));
                }
                PipelineEvent::RecordingSaved(path) => {
                    notices.push((ui::NoticeKind::Success, recordings::saved_message(&path)));
                    finalized.push((path, self.recording_consent.take()));
                }
                PipelineEvent::Error(e) => {
                    self.active = false;
                    self.stopping = false;
                    self.bridge = None;
                    notices.push((ui::NoticeKind::Error, e));
                }
                PipelineEvent::Notice(v) => notices.push((ui::NoticeKind::Error, v)),
                PipelineEvent::ReplaySaved(path) => {
                    notices.push((ui::NoticeKind::Success, recordings::saved_message(&path)));
                    let consent = self.replay_consent.remove(&path);
                    finalized.push((path, consent));
                }
                PipelineEvent::ReplayFailed(path, error) => {
                    self.replay_consent.remove(&path);
                    notices.push((ui::NoticeKind::Error, error));
                }
                PipelineEvent::ReplayPending(job) => {
                    let consent = self.replay_consent.remove(job.path());
                    self.pending.push((job, consent));
                }
            }
        }
        if native_retired {
            if let Some(w) = self.worker.take() {
                let _ = w.join();
            }
            self.active = false;
            self.stopping = false;
            self.events = None;
            self.commands = None;
            self.bridge = None;
            self.recording_consent = None;
            self.replay_consent.clear();
            changed = true;
        }
        if let Some(bridge) = &mut self.bridge {
            match bridge.refresh() {
                Ok(fresh) => changed |= fresh,
                Err(e) => {
                    self.preview_error = Some(format!("{e:#}"));
                    self.bridge = None;
                }
            }
        }
        let mut i = 0;
        while i < self.pending.len() {
            if self.pending[i].0.is_finished() {
                let (job, consent) = self.pending.swap_remove(i);
                notices.push(match job.complete() {
                    Ok(path) => {
                        let message = recordings::saved_message(&path);
                        finalized.push((path, consent));
                        (ui::NoticeKind::Success, message)
                    }
                    Err(e) => (ui::NoticeKind::Error, format!("Replay failed: {e:#}")),
                });
                changed = true;
            } else {
                i += 1;
            }
        }
        if self
            .quick_countdown
            .as_ref()
            .is_some_and(|c| Instant::now() >= c.deadline)
        {
            let Countdown { options, consent, .. } = self.quick_countdown.take().unwrap();
            if let Err(error) = self.launch_quick(options, consent) {
                notices.push((ui::NoticeKind::Error, error));
            }
            changed = true;
        }
        let (events, retired) = self.quick.as_ref().map(|w| w.poll()).unwrap_or_default();
        let mut terminal = false;
        for event in events {
            changed = true;
            match event {
                quick_recording::Event::Started => {
                    if self.quick_state == QuickState::Starting {
                        self.quick_state = QuickState::Recording;
                    }
                }
                quick_recording::Event::Progress(stats, warnings) => {
                    self.quick_stats = stats;
                    self.quick_warnings = warnings;
                    if stats.encoded > 0 && self.quick_state == QuickState::Starting {
                        self.quick_state = QuickState::Recording;
                    }
                }
                quick_recording::Event::Saved(path, warnings) => {
                    notices.push((
                        if warnings.is_empty() {
                            ui::NoticeKind::Success
                        } else {
                            ui::NoticeKind::Error
                        },
                        format!("{}{}", recordings::saved_message(&path), warnings.iter().map(|w| format!(" {w}")).collect::<String>()),
                    ));
                    finalized.push((path, self.quick_consent.take()));
                    self.quick_state = QuickState::Idle;
                    terminal = true;
                }
                quick_recording::Event::Failed(e) => {
                    notices.push((ui::NoticeKind::Error, e));
                    self.quick_state = QuickState::Failed;
                    terminal = true;
                }
                quick_recording::Event::Cancelled => {
                    self.quick_state = QuickState::Idle;
                    terminal = true;
                }
                quick_recording::Event::Finishing => {
                    self.quick_state = QuickState::Finishing;
                    notices.push((ui::NoticeKind::Success, "Finishing screencast…".into()));
                }
            }
        }
        if terminal || retired {
            if retired && !terminal {
                self.quick_state = QuickState::Failed;
                notices.push((
                    ui::NoticeKind::Error,
                    "Screencast worker exited without a result. Try again.".into(),
                ));
            }
            self.quick = None;
            self.quick_consent = None;
            self.quick_target = None;
            changed = true;
        }
        let shown = self.hud_phase.clone();
        self.update_hud();
        changed |= shown != self.hud_phase;
        changed
    }
}
impl Drop for State {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.events.take();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        for (job, _) in &self.pending {
            job.cancel();
        }
    }
}
impl State {
    pub fn feature_change_blocked(&self, feature: Feature) -> bool {
        match feature {
            Feature::Recording => self.worker.is_some() || self.source_events.is_some() || !self.pending.is_empty(),
            Feature::Screencasts => self.quick.is_some() || self.quick_countdown.is_some(),
            _ => false,
        }
    }
    /// What the rail light and title bar show, and the time beside it.
    pub fn status(&self) -> (ui::Status, String) {
        if self.stopping || !self.pending.is_empty() || self.quick_state == QuickState::Finishing {
            (ui::Status::Saving, String::new())
        } else if self.quick_state == QuickState::Recording {
            (
                ui::Status::Recording,
                ui::clock(self.quick_stats.recorded.as_secs_f64()),
            )
        } else if self.active && self.stats.encoded == 0 {
            (ui::Status::Starting, "Waiting for first frame".into())
        } else if self.active && self.mode == NativeMode::Recording {
            (ui::Status::Recording, ui::clock(self.stats.elapsed_seconds))
        } else if self.quick_state == QuickState::Countdown {
            let left = self.quick_countdown.as_ref().map_or(0, |c| {
                layout::countdown_label(c.deadline.saturating_duration_since(Instant::now()))
            });
            (ui::Status::Starting, format!("Starting in {left}"))
        } else if self.quick_state == QuickState::Starting {
            (ui::Status::Starting, self.quick_state.label().into())
        } else if self.quick_state == QuickState::Paused {
            (ui::Status::Paused, self.quick_state.label().into())
        } else if self.active {
            (ui::Status::Ready, ui::clock(self.stats.replay_seconds))
        } else {
            (ui::Status::Off, String::new())
        }
    }
}

/// Builds the screencast target from the frozen-screen picker's answer.
/// Regions are clipped to the one display the recorder can capture.
pub(crate) fn target_from_outcome(
    outcome: screenshot_overlay::OverlayOutcome,
    monitors: &[toolkit::types::Monitor],
    monitor_for: impl Fn(toolkit::types::Rect) -> isize,
) -> Result<Option<QuickTarget>, String> {
    use recording_tools::source::CaptureTarget;
    use screenshot_overlay::OverlayOutcome;
    let rects: Vec<_> = monitors.iter().map(|m| m.rect).collect();
    let placed = |index: usize, target: toolkit::types::Rect, outline: bool| {
        let m = &monitors[index];
        hud::Placed {
            monitor: monitor_for(m.rect),
            display: layout::Display { rect: m.rect, scale: m.scale_factor as f32 },
            target,
            outline,
        }
    };
    Ok(Some(match outcome {
        OverlayOutcome::Selected(selection) => {
            let Some((index, region)) = layout::clip_region(selection.rect, &rects) else {
                return Err(format!(
                    "Choose a region of at least {0} × {0} pixels on one display.",
                    layout::MIN_REGION
                ));
            };
            QuickTarget {
                capture: CaptureTarget::Region(region),
                label: format!("Region {} × {}", region.width, region.height),
                placed: Some(placed(index, region, true)),
            }
        }
        OverlayOutcome::Window(window) => {
            let on = rects
                .iter()
                .enumerate()
                .filter_map(|(i, r)| r.intersect(window.rect).map(|part| (i, part)))
                .max_by_key(|(_, p)| u64::from(p.width) * u64::from(p.height));
            QuickTarget {
                capture: CaptureTarget::Window(window.id),
                label: format!("Window: {}", window.title.chars().take(80).collect::<String>()),
                placed: on.map(|(index, part)| placed(index, part, false)),
            }
        }
        OverlayOutcome::Monitor(monitor) => {
            let index = monitors.iter().position(|m| m.id == monitor.id);
            QuickTarget {
                capture: CaptureTarget::Monitor(monitor.id.clone()),
                label: monitor.name.clone(),
                placed: index.map(|i| placed(i, monitor.rect, false)),
            }
        }
        OverlayOutcome::ColorPicked(_)
        | OverlayOutcome::Measured(_)
        | OverlayOutcome::Cancelled => return Ok(None),
    }))
}

/// Opens the frozen-screen picker (the screenshot region selector) to choose
/// what the next quick screencast records, then starts it.
pub(crate) fn pick_target(s: &mut AppState, mode: screenshot_overlay::SelectMode) {
    use screenshot_overlay::SelectMode;
    if s.capture.quick_busy() {
        s.notice = "Finish the current screencast first.".into();
        return;
    }
    if s.capture.picking
        || s.screenshot_pending
        || crate::rune_shot::shutdown_blocked()
    {
        s.notice = "Finish or cancel the current capture first.".into();
        return;
    }
    s.capture.picking = s.try_job(move || {
        let result = (|| {
            let capturer = toolkit::services::ScreenCapturer::detect(
                None,
                toolkit::services::LastRegionStore::none(),
            );
            let monitors = capturer.monitors().map_err(|e| e.to_string())?;
            if mode == SelectMode::Monitor && monitors.len() <= 1 {
                return Ok(Some(QuickTarget::primary()));
            }
            let frame = capturer
                .with(|source| source.capture_desktop(&Default::default()))
                .map_err(|e| e.to_string())?;
            let windows = crate::rune_tools::capturable_windows(&capturer).unwrap_or_default();
            let input = screenshot_overlay::OverlayInput {
                desktop: frame,
                monitors: monitors.clone(),
                windows,
                options: screenshot_overlay::OverlayOptions {
                    show_loupe: false,
                    dim: 0.35,
                    mode,
                    allow_color_pick: false,
                    // A recording has one rectangle.
                    multi_region: false,
                    ..Default::default()
                },
            };
            let outcome = screenshot_overlay::select(input).map_err(|e| e.to_string())?;
            target_from_outcome(outcome, &monitors, hud::monitor_for)
        })();
        Ok(ui::JobResult::ScreencastTarget(result))
    });
}

/// What goes into a recording or replay: a display and up to two audio devices.
fn source_rows(s: &AppState) -> rune::El {
    use windows_capture::audio_endpoint::AudioEndpointKind;
    let c = &s.capture;
    let p = &s.preferences;
    let locked = c.active || c.worker.is_some();
    // A saved device that is gone stays selected and says so: capture never swaps in another.
    let gone = |label: String| {
        if c.sources_loaded { format!("{label} (not connected)") } else { label }
    };
    let row_of = |icon, title: &str, picker: rune::El, switch: Option<rune::El>| {
        let picker = if locked { picker.disabled(true).opacity(0.45) } else { picker };
        row()
            .w_full()
            .h(44.0)
            .gap(12.0)
            .center_y()
            .child(theme::glyph(icon, 16.0, theme::c(theme::T3)))
            .child(theme::t1(title).single_line())
            .child(theme::spacer())
            .child(picker.max_w(280.0).min_w(0.0).shrink())
            // Rows without a switch keep its space, so the pickers line up.
            .child(switch.unwrap_or_else(|| rune::el().w(30.0)))
    };

    let mut displays: Vec<_> = vec![(None, "Primary display".to_string())];
    displays.extend(c.source_choices.iter().cloned());
    if let Some(saved) = &p.display
        && !displays.iter().any(|(d, _)| d.as_ref().is_some_and(|d| d.id == saved.id))
    {
        displays.push((Some(saved.clone()), gone(saved.display_label())));
    }
    let saved = p.display.as_ref().map(|d| &d.id);
    let selected = displays.iter().position(|(d, _)| d.as_ref().map(|d| &d.id) == saved);
    let titles = displays.iter().map(|(_, title)| title.clone()).collect();
    let mut rows = rune::col().w_full().child(row_of(
        &icons::DISPLAY,
        "Display",
        theme::picker("capture-display", "Display", titles, selected, move |s, i| {
            if let Some((display, _)) = displays.get(i) {
                s.preferences.display = display.clone();
                s.save_preferences();
            }
        }),
        None,
    ));
    for (kind, icon, title, key, on) in [
        (AudioEndpointKind::Render, &icons::SPEAKER, "Desktop audio", "system-audio", p.system_audio),
        (AudioEndpointKind::Capture, &icons::MIC, "Microphone", "microphone", p.microphone),
    ] {
        let microphone = kind == AudioEndpointKind::Capture;
        let saved = if microphone { &p.microphone_device } else { &p.system_audio_device };
        let mut devices: Vec<Option<crate::preferences::SavedAudioEndpoint>> = vec![None];
        devices.extend(c.audio_choices.iter().filter(|e| e.kind == kind).map(|e| {
            Some(crate::preferences::SavedAudioEndpoint { id: e.id.clone(), label: e.name.clone() })
        }));
        let mut titles: Vec<_> = devices
            .iter()
            .map(|d| d.as_ref().map_or_else(|| "Windows default".into(), |d| d.display_label()))
            .collect();
        if let Some(saved) = saved
            && !devices.iter().flatten().any(|d| d.id == saved.id)
        {
            titles.push(gone(saved.display_label()));
            devices.push(Some(saved.clone()));
        }
        let id = saved.as_ref().map(|d| &d.id);
        let selected = devices.iter().position(|d| d.as_ref().map(|d| &d.id) == id);
        rows = rows.child(theme::hr()).child(row_of(
            icon,
            title,
            theme::picker(&format!("capture-{key}-device"), title, titles, selected, move |s, i| {
                if let Some(device) = devices.get(i) {
                    let saved = if microphone {
                        &mut s.preferences.microphone_device
                    } else {
                        &mut s.preferences.system_audio_device
                    };
                    *saved = device.clone();
                    s.save_preferences();
                }
            }),
            Some(
                theme::switch(key, title, on, move |s, _| {
                    let on = if microphone {
                        &mut s.preferences.microphone
                    } else {
                        &mut s.preferences.system_audio
                    };
                    *on = !*on;
                    s.save_preferences();
                })
                .disabled(c.active || c.quick_busy()),
            ),
        ));
    }
    if locked {
        rows = rows.child(theme::small("Stop capture to change what it records.").pt(6.0));
    } else if let Some(error) = &c.source_error {
        rows = rows.child(
            row()
                .w_full()
                .gap(12.0)
                .pt(6.0)
                .center_y()
                .child(theme::small(error.clone()).wrap().grow(1.0).min_w(0.0).role("alert"))
                .child(
                    Btn::new("refresh-capture-sources", "Try again")
                        .on(|s, _| s.capture.refresh_sources())
                        .build(),
                ),
        );
    }
    rows
}

/// Below this window width the controls go under the preview instead of beside it.
const SIDE_BY_SIDE: f32 = 980.0;

pub fn view(s: &AppState, window: f32) -> rune::El {
    let c = &s.capture;
    let p = &s.preferences;
    let keys = &p.hotkeys;
    let recording = c.is_active_mode(NativeMode::Recording);
    let starting = c.active && c.stats.encoded == 0;
    // Left: the live preview and what goes into the capture.
    let mut badge = None;
    if c.active {
        badge = Some(
            row()
                .gap(7.0)
                .px(9.0)
                .py(5.0)
                .radius(5.0)
                .fill(theme::black(0.65))
                .center_y()
                .child(theme::dot(
                    7.0,
                    theme::c(if recording { theme::REC } else { theme::ACCENT }),
                ))
                .child(
                    rune::text(if starting {
                        "Starting…".into()
                    } else if recording {
                        format!("REC {}", ui::clock(c.stats.elapsed_seconds))
                    } else {
                        "Live".into()
                    })
                    .font(
                        rune::TextStyle::new(12.0, 600.0)
                            .lh(16.0)
                            .features("'tnum' 1"),
                    )
                    .color(theme::c(theme::T1)),
                )
                .absolute(12.0, 12.0),
        );
    }
    let mut preview = rune::el()
        .key("capture-preview")
        .w_full()
        .aspect_ratio(16.0 / 9.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(color(0x000000))
        .native_surface(&c.surface, rune::SurfaceFit::Fit);
    if recording {
        preview = preview.outline(2.0, 0.0, theme::c(theme::REC));
    }
    if !c.active {
        preview = preview.center().child(
            rune::col()
                .gap(8.0)
                .items_center()
                .child(theme::glyph(&icons::DISPLAY, 28.0, theme::c(theme::T3)))
                .child(theme::small("Preview appears while capture is on")),
        );
    }
    if let Some(badge) = badge {
        preview = preview.child(badge);
    }
    let mut left = rune::col()
        .grow(1.0)
        .min_w(0.0)
        .gap(16.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(theme::h1("Capture").grow(1.0))
                .child(theme::small(format!("{}p · {} fps · AV1", p.height, p.fps)))
                .child(
                    Btn::new("capture-settings", "Change…")
                        .ghost()
                        .on(|s, _| {
                            s.go(ui::Page::Settings);
                            s.settings_tab = 0;
                        })
                        .build(),
                ),
        )
        .child(preview);
    let sources = source_rows(s);
    if s.allows(Feature::Recording) { left = left.child(sources); }
    if c.active && c.stats.missed_deadlines > 0 {
        left = left.child(theme::small(format!(
            "{} of {} frames dropped. Lower the resolution or frame rate if this keeps growing.",
            c.stats.missed_deadlines,
            c.stats.encoded + c.stats.missed_deadlines,
        )).wrap());
    }
    if let Some(e) = &c.preview_error {
        left = left.child(theme::small(format!("Preview unavailable: {e}")));
    }
    if c.fixture {
        left = left.child(theme::small(format!(
            "Generated GPU proof: {:?}; {}",
            c.surface.counts(),
            c.bridge
                .as_ref()
                .map(|b| b.diagnostic())
                .unwrap_or_default()
        )));
    }
    // Right: replay, recording and screenshots, one section each.
    let replay_on = c.is_active_mode(NativeMode::Replay);
    let mut replay = rune::col().w_full().gap(14.0).child(
        row()
            .w_full()
            .gap(10.0)
            .center_y()
            .child(theme::h2("Instant replay").grow(1.0))
            .child(
                theme::switch("toggle-replay", "Instant replay", replay_on, |s, _| {
                    s.toggle_capture(NativeMode::Replay)
                })
                .disabled(!c.can_toggle_mode(NativeMode::Replay)),
            ),
    );
    if recording {
        replay = replay
            .child(
                Btn::new("save-replay", "Save replay")
                    .h(40.0)
                    .wide()
                    .hint(ui::keys(&keys[1]))
                    .disabled(!c.can_save_replay())
                    .on(|s, _| s.save_replay())
                    .build(),
            )
            .child(theme::small("Saves a separate clip. Recording continues."));
    } else {
        replay =
            replay
                .child(
                    row()
                        .gap(10.0)
                        .items_end()
                        .child(
                            rune::text(ui::clock(if replay_on {
                                c.stats.replay_seconds
                            } else {
                                p.replay_seconds as f64
                            }))
                            .font(theme::BIG)
                            .color(theme::c(if replay_on { theme::T1 } else { theme::T3 })),
                        )
                        .child(
                            theme::t1(if c.stopping {
                                "finishing capture…"
                            } else if c.can_save_replay() {
                                "ready to save"
                            } else if replay_on {
                                "waiting for first frame"
                            } else {
                                "off"
                            })
                            .color(theme::c(theme::T2))
                            .pb(4.0),
                        ),
                )
                .child(
                    Btn::new("save-replay", "Save replay")
                        // Green only once there is something to save: dimmed, it still
                        // looked like the button to press.
                        .variant(if c.can_save_replay() {
                            theme::Variant::Primary
                        } else {
                            theme::Variant::Neutral
                        })
                        .h(44.0)
                        .wide()
                        .hint(ui::keys(&keys[1]))
                        .disabled(!c.can_save_replay())
                        .on(|s, _| s.save_replay())
                        .build(),
                );
    }
    let mut record = rune::col().w_full().gap(12.0);
    if recording {
        record = record
            .child(
                theme::h2(if c.stopping {
                    "Finishing recording…"
                } else if starting {
                    "Starting recording…"
                } else {
                    "Recording"
                })
                .color(theme::c(theme::REC_T)),
            )
            .child(
                row()
                    .gap(12.0)
                    .center_y()
                    .child(theme::dot(12.0, theme::c(theme::REC)))
                    .child(
                        rune::text(ui::clock(c.stats.elapsed_seconds))
                            .font(theme::BIG)
                            .color(theme::c(theme::T1)),
                    ),
            )
            .child(
                Btn::new(
                    "start-recording",
                    if c.stopping {
                        "Finishing recording…"
                    } else if starting {
                        "Cancel starting recording"
                    } else {
                        "Stop recording"
                    },
                )
                .rec()
                .h(44.0)
                .wide()
                .lead(
                    rune::el()
                        .size(10.0, 10.0)
                        .radius(2.0)
                        .fill(theme::c(theme::REC_T)),
                )
                .hint(ui::keys(&keys[2]))
                .disabled(!c.can_toggle_mode(NativeMode::Recording))
                .on(|s, _| s.toggle_capture(NativeMode::Recording))
                .build(),
            )
            .child(theme::small(format!(
                "{:.0} MB · {}",
                c.stats.compressed_bytes as f64 / 1e6,
                p.folder.display()
            )));
    } else {
        record = record
            .child(theme::h2("Recording"))
            .child(
                Btn::new("start-recording", "Start recording")
                    .h(40.0)
                    .wide()
                    .lead(theme::dot(9.0, theme::c(theme::REC)))
                    .hint(ui::keys(&keys[2]))
                    .disabled(!c.can_toggle_mode(NativeMode::Recording))
                    .on(|s, _| s.toggle_capture(NativeMode::Recording))
                    .build(),
            )
            .child(theme::small(if c.active {
                "Turn off instant replay to start a recording."
            } else {
                "Records until you stop. You can still save replays meanwhile."
            }).wrap());
    }
    let shot = |key: &'static str, title: &'static str, i, target| {
        Btn::new(key, title)
            .icon(i)
            .wide()
            .on(move |s, _| {
                if target == CaptureTarget::Window {
                    crate::rune_tools::choose_screenshot_window(s);
                } else {
                    crate::rune_tools::screenshot(s, target);
                }
            })
            .build()
    };
    use toolkit::core::workflow::CaptureTarget;
    let screenshots = rune::col()
        .w_full()
        .gap(12.0)
        .child(theme::h2("Screenshot"))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(shot(
                    "screenshot-region",
                    "Region",
                    &icons::REGION,
                    CaptureTarget::Region,
                ))
                .child(shot(
                    "screenshot-window",
                    "Window",
                    &icons::WINDOW,
                    CaptureTarget::Window,
                ))
                .child(shot(
                    "screenshot-screen",
                    "Screen",
                    &icons::DISPLAY,
                    CaptureTarget::Fullscreen,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    shot("screenshot-last-region", "Last region", &icons::HISTORY, CaptureTarget::LastRegion)
                        .help(match s.last_region {
                            Some(r) => format!("Captures the same {} × {} again", r.width, r.height),
                            None => "Asks for a region the first time".into(),
                        }),
                )
                .child(crate::rune_scrolling::button(s)),
        )
        .children(crate::rune_scrolling::status(s).map(|status| {
            theme::small(status).wrap().w_full().min_w(0.0).role("status")
        }));
    let quick_label = c
        .quick_target
        .as_ref()
        .map_or_else(|| "Primary display".to_string(), |t| t.label.clone());
    let pick_locked = c.quick_busy() || c.picking;
    let pick = |key: &'static str, title: &'static str, i, mode| {
        Btn::new(key, title)
            .icon(i)
            .wide()
            .disabled(pick_locked)
            .on(move |s, _| pick_target(s, mode))
            .build()
    };
    use screenshot_overlay::SelectMode;
    let countdown = layout::normalize_countdown(p.screencast_countdown);
    let quick = rune::col()
        .w_full()
        .gap(12.0)
        .child(theme::h2("Screencast"))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(pick("quick-region", "Region", &icons::REGION, SelectMode::Rect))
                .child(pick("quick-window", "Window", &icons::WINDOW, SelectMode::Window))
                .child(pick("quick-screen", "Screen", &icons::DISPLAY, SelectMode::Monitor)),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    Btn::new(
                        "quick-record",
                        if c.quick_state == QuickState::Finishing {
                            "Finishing screencast…"
                        } else if c.quick_state == QuickState::Countdown {
                            "Cancel countdown"
                        } else if c.quick_state == QuickState::Starting {
                            "Cancel starting screencast"
                        } else if c.quick.is_some() {
                            "Stop screencast"
                        } else {
                            "Record primary display"
                        },
                    )
                    .variant(if c.quick_busy() {
                        theme::Variant::Rec
                    } else {
                        theme::Variant::Neutral
                    })
                    .wide()
                    .hint(ui::keys(&keys[6]))
                    .disabled(c.quick_state == QuickState::Finishing || c.picking)
                    .on(|s, _| s.toggle_screencast())
                    .build(),
                )
                .children(c.quick_state.can_pause().then(|| {
                    let paused = c.quick_state == QuickState::Paused;
                    Btn::new("quick-pause", if paused { "Resume" } else { "Pause" })
                        .icon(if paused { &icons::PLAY } else { &icons::PAUSE })
                        .on(|s, _| s.capture.pause_quick())
                        .build()
                })),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(theme::small("Countdown").grow(1.0))
                .child(theme::segmented(
                    "quick-countdown",
                    "Countdown before recording",
                    layout::COUNTDOWN_CHOICES
                        .iter()
                        .map(|&n| {
                            (if n == 0 { "Off".to_string() } else { format!("{n} s") }, n == countdown)
                        })
                        .collect(),
                    |s, i| {
                        s.preferences.screencast_countdown = layout::COUNTDOWN_CHOICES[i];
                        s.save_preferences();
                    },
                )),
        )
        .child(theme::small(if c.quick_busy() {
            format!("{} · {quick_label} · {}", c.quick_state.label(), ui::clock(c.quick_stats.recorded.as_secs_f64()))
        } else {
            "Saves an MP4 of up to 10 minutes with the cursor and your default audio devices.".into()
        }).wrap().w_full().min_w(0.0))
        .children((!c.quick_warnings.is_empty()).then(|| {
            theme::small(c.quick_warnings.join("; ")).wrap().w_full().min_w(0.0).role("alert")
        }));
    let beside = window >= SIDE_BY_SIDE;
    let mut right = rune::col().gap(24.0);
    right = if beside { right.w(340.0).pt(48.0) } else { right.w_full() };
    if s.allows(Feature::Recording) {
        right = right.child(replay).child(theme::hr()).child(record).child(theme::hr());
    }
    if s.allows(Feature::Screenshots) {
        right = right
            .child(screenshots)
            .child(theme::hr());
    }
    if s.allows(Feature::Screencasts) {
        right = right.child(quick);
    }
    if !s.allows(Feature::Recording) {
        left = rune::col().grow(1.0).gap(12.0)
            .child(theme::h1("Capture"))
            .child(theme::small("Take a screenshot or record a screencast. Choose what a screencast hears in Settings > Audio.").wrap())
            .child(theme::small("Recording and instant replay are off, so another recorder can keep running. Turn them on in Settings > Features.").wrap());
    }
    ui::scroll(
        if beside { row().gap(40.0).items_start() } else { rune::col().gap(28.0) }
            .w_full()
            .pt(22.0)
            .px(ui::PAGE_X)
            .pb(32.0)
            .child(if beside { left } else { left.grow(0.0).w_full() })
            .child(right),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_hotkey_does_not_stop_a_recording_or_offer_unready_saves() {
        let mut state = State::default();
        state.active = true;
        state.mode = NativeMode::Recording;
        let mut notice = String::new();
        assert!(!state.can_save_replay());
        state.toggle(
            NativeMode::Replay,
            &Preferences::default(),
            std::sync::Arc::new(|| {}),
            &mut notice,
            None,
        );
        assert!(notice.contains("Stop recording"));
        assert!(!state.stop.load(Ordering::Acquire));
        state.stats.encoded = 1;
        assert!(state.can_save_replay());
    }
    #[test]
    fn disabled_recorders_do_not_start_workers() {
        let mut prefs = Preferences::default();
        prefs.features.set(Feature::Recording, false);
        prefs.features.set(Feature::Screencasts, false);
        let mut state = State::default();
        let mut notice = String::new();
        state.toggle(NativeMode::Replay, &prefs, Arc::new(|| {}), &mut notice, None);
        state.toggle(NativeMode::Recording, &prefs, Arc::new(|| {}), &mut notice, None);
        state.quick(&prefs, &mut notice, None);
        state.save_replay(&prefs, &mut notice, None);
        assert!(state.worker.is_none());
        assert!(state.quick.is_none());
        assert!(!state.active);
        assert!(notice.contains("disabled"));
    }

    #[test]
    fn poll_preserves_error_and_later_success_as_distinct_typed_outcomes() {
        let mut state = State::default();
        let (tx, rx) = mpsc::channel();
        tx.send(PipelineEvent::Error("finalization failed".into()))
            .unwrap();
        tx.send(PipelineEvent::ReplaySaved(PathBuf::from("clip.mkv")))
            .unwrap();
        state.events = Some(rx);
        let mut notices = Vec::new();
        let mut finalized = Vec::new();
        assert!(state.poll(&mut notices, &mut finalized));
        assert_eq!(notices.len(), 2);
        assert!(matches!(notices[0].0, ui::NoticeKind::Error));
        assert_eq!(notices[0].1, "finalization failed");
        assert!(matches!(notices[1].0, ui::NoticeKind::Success));
        assert_eq!(finalized[0].0, PathBuf::from("clip.mkv"));
    }

    #[test]
    fn pause_is_unavailable_outside_a_running_session() {
        let mut state = State::default();
        for phase in [
            QuickState::Idle,
            QuickState::Starting,
            QuickState::Finishing,
            QuickState::Failed,
        ] {
            state.quick_state = phase;
            state.pause_quick();
            assert_eq!(state.quick_tray_state(), phase);
        }
    }

    #[test]
    fn countdown_is_cancellable_and_blocks_a_second_start() {
        let mut state = State::default();
        let prefs = Preferences { screencast_countdown: 5, ..Preferences::default() };
        let mut notice = String::new();
        state.start_quick(QuickTarget::primary(), &prefs, &mut notice, None);
        assert_eq!(state.quick_tray_state(), QuickState::Countdown);
        assert!(state.quick_busy() && state.quick.is_none());
        assert!(matches!(state.status(), (ui::Status::Starting, label) if label == "Starting in 5"));
        assert_eq!(state.hud_phase, Phase::Countdown(5));
        // Pausing does nothing before recording starts.
        state.pause_quick();
        assert_eq!(state.quick_tray_state(), QuickState::Countdown);
        state.start_quick(QuickTarget::primary(), &prefs, &mut notice, None);
        assert!(notice.contains("Finish the current screencast"));
        // The shortcut, tray and main button cancel a countdown instead of starting.
        state.quick(&prefs, &mut notice, None);
        assert_eq!(notice, "Screencast cancelled.");
        assert_eq!(state.quick_tray_state(), QuickState::Idle);
        assert!(!state.quick_busy() && state.quick_target.is_none());
        assert_eq!(state.hud_phase, Phase::Hidden);
        let (mut notices, mut finalized) = (Vec::new(), Vec::new());
        state.poll(&mut notices, &mut finalized);
        assert!(state.quick.is_none() && notices.is_empty());
    }

    #[test]
    fn picker_outcomes_become_clipped_targets() {
        use recording_tools::source::CaptureTarget;
        use screenshot_overlay::{OverlayOutcome, Selection, SelectionShape};
        use toolkit::types::{Monitor, Rect, WindowInfo};
        let monitor = |id: &str, rect, scale| Monitor {
            id: id.into(),
            name: id.into(),
            rect,
            scale_factor: scale,
            primary: id == "A",
            refresh_hz: None,
            hdr: None,
        };
        let monitors = [
            monitor("A", Rect::new(0, 0, 1920, 1080), 1.0),
            monitor("B", Rect::new(1920, 0, 2560, 1440), 1.5),
        ];
        let target = |outcome| target_from_outcome(outcome, &monitors, |r| r.x as isize);
        let region = target(OverlayOutcome::Selected(Selection {
            rect: Rect::new(1800, 100, 400, 300),
            shape: SelectionShape::Rect,
            snapped_window: None,
        }))
        .unwrap()
        .unwrap();
        assert_eq!(region.capture, CaptureTarget::Region(Rect::new(1920, 100, 280, 300)));
        let placed = region.placed.unwrap();
        assert!(placed.outline && placed.monitor == 1920 && placed.display.scale == 1.5);
        let window = target(OverlayOutcome::Window(WindowInfo {
            id: "4242".into(),
            title: "Notes".into(),
            app_name: None,
            rect: Rect::new(100, 100, 800, 600),
            minimized: false,
            focused: false,
        }))
        .unwrap()
        .unwrap();
        assert_eq!(window.capture, CaptureTarget::Window("4242".into()));
        assert!(!window.placed.unwrap().outline);
        let display = target(OverlayOutcome::Monitor(monitors[1].clone())).unwrap().unwrap();
        assert_eq!(display.capture, CaptureTarget::Monitor("B".into()));
        assert!(target(OverlayOutcome::Cancelled).unwrap().is_none());
        assert!(target(OverlayOutcome::Selected(Selection {
            rect: Rect::new(5000, 0, 100, 100),
            shape: SelectionShape::Rect,
            snapped_window: None,
        }))
        .is_err());
    }

    #[test]
    fn quick_lifecycle_does_not_claim_recording_while_starting_paused_or_saving() {
        let mut state = State::default();
        state.quick_state = QuickState::Starting;
        assert!(matches!(state.status().0, ui::Status::Starting));
        state.quick_state = QuickState::Recording;
        assert!(matches!(state.status().0, ui::Status::Recording));
        state.pause_quick();
        assert_eq!(state.quick_tray_state(), QuickState::Paused);
        assert!(matches!(state.status().0, ui::Status::Paused));
        state.pause_quick();
        assert_eq!(state.quick_tray_state(), QuickState::Recording);
        state.quick_state = QuickState::Finishing;
        assert!(matches!(state.status().0, ui::Status::Saving));
        state.quick_state = QuickState::Paused;
        state.active = true;
        state.mode = NativeMode::Recording;
        state.stats.encoded = 1;
        assert!(matches!(state.status().0, ui::Status::Recording));
    }
}

use telemetry::ThreadBuilderExt as _;
