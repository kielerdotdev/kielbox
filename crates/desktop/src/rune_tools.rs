use crate::features::Feature;
use crate::{
    rune_theme::{self as theme, Btn, c, icons},
    rune_ui::{self as ui, JobResult, State as AppState},
};
use rune::{El, NativeSurface, TextEdit, col, el, row};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
};
use toolkit::{core::workflow::CancelToken, utilities as util};
pub struct State {
    tool: util::Tool,
    generation: u64,
    files: Vec<PathBuf>,
    text: TextEdit,
    a: TextEdit,
    b: TextEdit,
    color: TextEdit,
    mode: usize,
    /// A tool page is open (its tab shows in the title bar).
    pub open: bool,
    pub search: TextEdit,
    pub message: String,
    output: Option<PathBuf>,
    result: Option<util::Output>,
    job: Option<mpsc::Receiver<Result<util::Output, String>>>,
    worker: Option<std::thread::JoinHandle<()>>,
    retired_workers: Vec<std::thread::JoinHandle<()>>,
    save_failed: bool,
    saving: bool,
    result_changed: bool,
    job_error: Option<String>,
    cancel: CancelToken,
    surface: NativeSurface,
}
impl Default for State {
    fn default() -> Self {
        Self {
            tool: util::Tool::Color,
            generation: 0,
            files: vec![],
            text: TextEdit::new("#3ecf8e"),
            a: TextEdit::new("1024"),
            b: TextEdit::new("768"),
            color: TextEdit::new("#131417"),
            mode: 0,
            open: false,
            search: TextEdit::new(""),
            message: String::new(),
            output: None,
            result: None,
            job: None,
            worker: None,
            retired_workers: Vec::new(),
            save_failed: false,
            saving: false,
            result_changed: false,
            job_error: None,
            cancel: CancelToken::new(),
            surface: NativeSurface::new(),
        }
    }
}
impl State {
    #[tracing::instrument(skip_all, name = "desktop.run") ]
    fn run(&mut self, wake: rune::Waker) {
        self.run_frame(wake, None);
    }
    fn run_frame(&mut self, wake: rune::Waker, frame: Option<toolkit::types::Frame>) {
        if self.job.is_some() {
            return;
        }
        self.save_failed = false;
        self.job_error = None;
        let (a_spec, b_spec) = parameter_specs(self.tool, self.mode);
        let (a, b) = match (
            parse_parameter(&self.a, a_spec),
            parse_parameter(&self.b, b_spec),
        ) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(error), _) | (_, Err(error)) => {
                self.job_error = Some(error);
                return;
            }
        };
        if (self.tool.accepts_files() || self.tool == util::Tool::Index)
            && self.files.is_empty()
            && frame.is_none()
        {
            self.job_error = Some(
                if self.tool == util::Tool::Index {
                    "Choose a folder before running."
                } else {
                    "Choose an input file before running."
                }
                .into(),
            );
            return;
        }
        if matches!(self.tool, util::Tool::Split | util::Tool::VideoConvert)
            && self.output.is_none()
        {
            self.job_error = Some("Choose a destination before running.".into());
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        let request = util::Request {
            tool: self.tool,
            files: self.files.clone(),
            text: self.text.text.clone(),
            mode: self.mode,
            a,
            b,
            color: self.color.text.clone(),
            output: self.output.clone(),
        };
        let cancel = CancelToken::new();
        self.cancel = cancel.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("kielbox-utility".into())
            .spawn_traced(move || {
                let result = util::with_pool(|| util::run_with_frame(request, frame, &cancel))
                    .and_then(|v| v)
                    .map_err(|e| format!("{e:#}"));
                let _ = tx.send(result);
                wake();
            }) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.job = Some(rx);
                self.saving = false;
                self.message = "Working…".into();
            }
            Err(e) => self.job_error = Some(e.to_string()),
        }
    }
    fn save_result(&mut self, path: PathBuf, wake: rune::Waker) {
        if self.job.is_some() {
            return;
        }
        let Some(output) = &self.result else {
            return;
        };
        let mut output = util::Output {
            text: output.text.clone(),
            image: output.image.clone(),
            preview: None,
            files: output.files.clone(),
            ocr: None,
        };
        // Keep the generated result available for retry if publication fails.
        self.save_failed = false;
        self.job_error = None;
        self.generation = self.generation.wrapping_add(1);
        let cancel = CancelToken::new();
        self.cancel = cancel.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("utility-save".into())
            .spawn_traced(move || {
                let result = (|| {
                    if let Some(frame) = &output.image {
                        util::save_image_cancellable(&path, frame, &cancel)?;
                    } else {
                        util::save_new_cancellable(&path, output.text.as_bytes(), &cancel)?;
                    }
                    output.files.push(path);
                    Ok::<_, anyhow::Error>(output)
                })()
                .map_err(|e| format!("{e:#}"));
                let _ = tx.send(result);
                wake();
            }) {
            Ok(worker) => {
                self.worker = Some(worker);
                self.job = Some(rx);
                self.saving = true;
                self.message = "Saving…".into();
            }
            Err(e) => {
                self.save_failed = true;
                self.job_error = Some(e.to_string());
            }
        }
    }
    fn reset(&mut self, tool: util::Tool) {
        self.cancel.cancel();
        self.job = None;
        // Retain ownership without blocking navigation on a cancelled OCR call.
        if let Some(worker) = self.worker.take() {
            self.retired_workers.push(worker);
        }
        self.save_failed = false;
        self.saving = false;
        self.job_error = None;
        self.result_changed = false;
        self.generation = self.generation.wrapping_add(1);
        self.tool = tool;
        self.files.clear();
        self.output = None;
        self.result = None;
        self.message.clear();
        self.mode = 0;
        self.text = TextEdit::new(if tool == util::Tool::Color {
            "#3ecf8e"
        } else {
            ""
        });
        let (a, b) = match tool {
            util::Tool::Beautify => ("32", "16"),
            util::Tool::Split => ("2", "2"),
            util::Tool::Thumbnail => ("1024", "768"),
            util::Tool::VideoThumbnail => ("0", "1024"),
            util::Tool::VideoConvert => ("15", "1024"),
            util::Tool::Effects => ("10", "0"),
            _ => ("0", "0"),
        };
        self.a = TextEdit::new(a);
        self.b = TextEdit::new(b);
    }
    fn input_changed(&mut self) {
        self.result_changed = self.result.is_some();
        self.job_error = None;
        self.save_failed = false;
    }
    #[cfg(test)]
    pub(crate) fn set_result_for_test(&mut self, output: util::Output) {
        self.result = Some(output);
    }
    pub(crate) fn busy(&self) -> bool {
        self.job.is_some() || !self.retired_workers.is_empty()
    }
    /// Capture integrations must retain this ticket and return it with the selected pixels.
    pub fn capture_ticket(&self) -> (u64, util::Tool) {
        (self.generation, self.tool)
    }
    /// A colour picked on the frozen screen: shows it in the Color picker if that is still
    /// the open tool from `ticket`, and converts it.
    pub(crate) fn show_picked_color(
        &mut self,
        ticket: (u64, util::Tool),
        hex: String,
        wake: rune::Waker,
    ) {
        if self.capture_ticket() != ticket || !self.open || self.job.is_some() {
            return;
        }
        self.text = TextEdit::new(&hex);
        self.input_changed();
        self.run(wake);
    }
    pub fn accept_capture(
        &mut self,
        ticket: (u64, util::Tool),
        frame: toolkit::types::Frame,
        wake: rune::Waker,
    ) -> bool {
        if self.capture_ticket() != ticket || !self.open || self.job.is_some() {
            return false;
        }
        self.run_frame(wake, Some(frame));
        true
    }
    fn capture_region(&mut self, wake: rune::Waker) {
        #[cfg(windows)]
        {
            if self.job.is_some() {
                return;
            }
            self.result = None;
            self.generation = self.generation.wrapping_add(1);
            let tool = self.tool;
            let cancel = CancelToken::new();
            self.cancel = cancel.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            match std::thread::Builder::new()
                .name("utility-region".into())
                .spawn_traced(move || {
                    let result = (|| -> Result<util::Output, String> {
                        let capturer = toolkit::services::ScreenCapturer::detect(
                            None,
                            toolkit::services::LastRegionStore::none(),
                        );
                        let frame = capturer
                            .with(|source| source.capture_desktop(&Default::default()))
                            .map_err(|e| e.to_string())?;
                        let monitors = capturer.monitors().unwrap_or_default();
                        let windows = snap_targets(&capturer);
                        let Some(frame) = select_frozen_region(frame, monitors, windows)? else {
                            return Err("Capture cancelled.".into());
                        };
                        let request = util::Request {
                            tool,
                            files: vec![],
                            text: String::new(),
                            mode: 0,
                            a: 0,
                            b: 0,
                            color: String::new(),
                            output: None,
                        };
                        util::with_pool(|| util::run_with_frame(request, Some(frame), &cancel))
                            .and_then(|r| r)
                            .map_err(|e| format!("{e:#}"))
                    })();
                    let _ = tx.send(result);
                    wake();
                }) {
                Ok(worker) => {
                    self.worker = Some(worker);
                    self.job = Some(rx);
                    self.message = "Select a region…".into();
                }
                Err(e) => self.message = e.to_string(),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = wake;
            self.message = "Screen capture is available on Windows.".into();
        }
    }
    pub fn poll(&mut self) -> bool {
        let mut i = 0;
        while i < self.retired_workers.len() {
            if self.retired_workers[i].is_finished() {
                let _ = self.retired_workers.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
        let Some(rx) = &self.job else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.job = None;
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
                match result {
                    Ok(mut output) => {
                        if !self.saving {
                            self.result_changed = false;
                        }
                        self.job_error = None;
                        self.message = output.text.clone();
                        if let Some((w, h, bytes)) = output.preview.take() {
                            if let Err(e) = self.surface.push_bytes(
                                rune::native_surface::ByteFrame {
                                    width: w,
                                    height: h,
                                    format: rune::native_surface::Format::Bgra,
                                    color: Default::default(),
                                    planes: [bytes, vec![]],
                                },
                                0,
                            ) {
                                self.message = e;
                            }
                        }
                        self.result = Some(output);
                    }
                    Err(e) => {
                        self.save_failed = self.saving;
                        self.job_error = Some(e.clone());
                        self.message = e;
                    }
                }
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.job = None;
                self.save_failed = self.saving;
                self.message = "Utility worker stopped unexpectedly.".into();
                self.job_error = Some(self.message.clone());
                true
            }
            _ => false,
        }
    }
}

fn parse_parameter(text: &TextEdit, spec: Option<NumericOption>) -> Result<u32, String> {
    let Some((label, min, max)) = spec else {
        return Ok(0);
    };
    text.text
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|value| (min..=max).contains(value))
        .ok_or_else(|| format!("{label} requires a whole number from {min} to {max}."))
}
impl Drop for State {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.job = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        for worker in self.retired_workers.drain(..) {
            let _ = worker.join();
        }
    }
}
#[derive(Default)]
pub struct Disk {
    pub(crate) drives: Option<Vec<String>>,
    tree: Option<disk::disk_usage::DiskUsage>,
    root: usize,
    page: usize,
    partial_ranking: std::cell::RefCell<Option<(usize, Vec<usize>)>>,
    job: Option<mpsc::Receiver<Result<disk::disk_usage::DiskUsage, String>>>,
    progress: Arc<Mutex<Option<disk::disk_usage::ScanProgress>>>,
    cancel: CancelToken,
    message: String,
}
impl Disk {
    /// Cancels a scan and forgets its result (storage analysis turned off).
    pub fn close(&mut self) {
        self.cancel.cancel();
        self.job = None;
        self.tree = None;
        self.root = 0;
        self.message.clear();
    }
    fn start(&mut self, path: PathBuf, wake: rune::Waker) {
        self.cancel.cancel();
        self.tree = None;
        self.root = 0;
        self.page = 0;
        self.partial_ranking.get_mut().take();
        self.cancel = CancelToken::new();
        let cancel = self.cancel.clone();
        let progress = Arc::new(Mutex::new(None));
        self.progress = progress.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        match std::thread::Builder::new()
            .name("kielbox-disk-scan".into())
            .spawn_traced(move || {
                let result = disk::disk_usage::scan(path, &cancel, |p| {
                    *progress.lock().unwrap() = Some(p);
                    wake();
                })
                .map_err(|e| e.to_string());
                let _ = tx.send(result);
                wake();
            }) {
            Ok(_) => {
                self.job = Some(rx);
                self.message = "Scanning…".into();
            }
            Err(e) => self.message = e.to_string(),
        }
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(p) = self.progress.lock().unwrap().take() {
            self.message = format!("{} · {} files · {}", p.stage, p.files, bytes(p.bytes));
            changed = true;
        }
        if let Some(rx) = &self.job {
            match rx.try_recv() {
                Ok(result) => {
                    self.job = None;
                    changed = true;
                    match result {
                        Ok(tree) => {
                            self.message = format!(
                                "{} files · {} · {} errors{}",
                                tree.nodes[0].files,
                                bytes(tree.nodes[0].bytes),
                                tree.nodes[0].errors,
                                if tree.cancelled { " · Cancelled" } else { "" }
                            );
                            self.tree = Some(tree);
                            self.root = 0;
                            self.page = 0;
                        }
                        Err(e) => self.message = e,
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.message = "Disk worker stopped unexpectedly.".into();
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }
}
impl Drop for Disk {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
fn bytes(v: u64) -> String {
    if v >= 1 << 30 {
        format!("{:.2} GiB", v as f64 / (1u64 << 30) as f64)
    } else if v >= 1 << 20 {
        format!("{:.1} MiB", v as f64 / (1u64 << 20) as f64)
    } else if v >= 1024 {
        format!("{:.1} KiB", v as f64 / 1024.0)
    } else {
        format!("{v} B")
    }
}
/// The task-first name a tool goes by in lists and tabs.
pub fn tool_title(tool: util::Tool) -> &'static str {
    use util::Tool::*;
    match tool {
        Color => "Color picker",
        Viewer => "Image viewer",
        Beautify => "Beautify",
        Effects => "Effects",
        Combine => "Combine",
        Split => "Split",
        Thumbnail => "Thumbnails",
        Convert => "Convert",
        VideoConvert => "Convert video",
        VideoThumbnail => "Video thumbnails",
        Ocr => "Text from image",
        QrEncode => "Make QR code",
        QrDecode => "Read QR code",
        Hash => "File hash",
        Index => "Folder index",
        Clipboard => "Clipboard viewer",
        Windows => "Window inspector",
    }
}
pub fn tool_icon(tool: util::Tool) -> &'static rune::Icon {
    use util::Tool::*;
    match tool {
        Color => &icons::PICKER,
        Viewer => &icons::IMAGE,
        Beautify => &icons::BEAUTIFY,
        Effects => &icons::EFFECTS,
        Combine => &icons::COMBINE,
        Split => &icons::GRID_SPLIT,
        Thumbnail => &icons::THUMBNAILS,
        Convert => &icons::CONVERT,
        VideoConvert => &icons::CONVERT,
        VideoThumbnail => &icons::FILM,
        Ocr => &icons::TEXT_SCAN,
        QrEncode => &icons::QR,
        QrDecode => &icons::QR,
        Hash => &icons::HASH,
        Index => &icons::INDEX,
        Clipboard => &icons::CLIPBOARD,
        Windows => &icons::WINDOW,
    }
}
/// Tools grouped by the task they serve.
const GROUPS: [(&str, &[util::Tool]); 5] = [
    (
        "Screen",
        &[util::Tool::Color, util::Tool::Windows],
    ),
    (
        "Read",
        &[
            util::Tool::Ocr,
            util::Tool::QrDecode,
            util::Tool::Clipboard,
        ],
    ),
    (
        "Images",
        &[
            util::Tool::Viewer,
            util::Tool::Beautify,
            util::Tool::Effects,
            util::Tool::Combine,
            util::Tool::Split,
            util::Tool::Convert,
            util::Tool::Thumbnail,
        ],
    ),
    (
        "Video",
        &[
            util::Tool::VideoConvert,
            util::Tool::VideoThumbnail,
        ],
    ),
    (
        "Files",
        &[
            util::Tool::QrEncode,
            util::Tool::Hash,
            util::Tool::Index,
        ],
    ),
];

pub fn open_tool(s: &mut AppState, tool: util::Tool) {
    if !s.require(Feature::Utilities) { return; }
    if s.tools.tool != tool || !s.tools.open {
        s.tools.reset(tool);
    }
    s.tools.tool = tool;
    s.tools.open = true;
    s.page = ui::Page::Tools;
}
impl State {
    pub fn open_tool(&self) -> Option<util::Tool> {
        self.open.then_some(self.tool)
    }
    pub fn close(&mut self) {
        self.reset(self.tool);
        self.open = false;
    }
}

pub fn view(s: &AppState) -> El {
    if s.tools.open {
        return tool_page(s);
    }
    let query = s.tools.search.text.trim().to_lowercase();
    let mut columns = row().w_full().flex_wrap().gaps(8.0, 32.0).items_start();
    // Four columns, short groups stacked: Screen and Files share the first.
    let mut stacks: Vec<El> = (0..4).map(|_| col().w(220.0)).collect();
    for (index, (group, tools)) in GROUPS.into_iter().enumerate() {
        let mut section = col()
            .w(220.0)
            .gap(0.0)
            .child(theme::section_label(group).px(10.0).pb(6.0));
        let mut any = false;
        for &tool in tools {
            if !s.allows(Feature::Utilities) {
                continue;
            }
            let key = format!("tools-{tool:?}");
            let i = tool_icon(tool);
            let title = tool_title(tool);
            if !query.is_empty() && !title.to_lowercase().contains(&query) {
                continue;
            }
            any = true;
            section = section.child(
                row()
                    .key(key)
                    .role("link")
                    .label(title)
                    .focusable(true)
                    .h(32.0)
                    .px(10.0)
                    .gap(10.0)
                    .center_y()
                    .radius(6.0)
                    .hover(theme::white(0.05))
                    .on_press(move |s: &mut AppState| open_tool(s, tool))
                    .child(theme::glyph(i, 17.0, c(theme::T3)))
                    .child(
                        rune::text(title)
                            .font(rune::TextStyle::new(13.5, 440.0).lh(18.0))
                            .color(c(theme::T1)),
                    ),
            );
        }
        // The ruler has no form: it opens straight onto the frozen screen.
        if index == 0 && (query.is_empty() || "screen ruler".contains(&query)) {
            any = true;
            section = section.child(
                row()
                    .key("tools-ruler")
                    .role("button")
                    .label("Screen ruler")
                    .focusable(true)
                    .h(32.0)
                    .px(10.0)
                    .gap(10.0)
                    .center_y()
                    .radius(6.0)
                    .hover(theme::white(0.05))
                    .on_press(|s: &mut AppState| crate::rune_screen_tools::ruler(s))
                    .child(theme::glyph(&icons::RULER, 17.0, c(theme::T3)))
                    .child(
                        rune::text("Screen ruler")
                            .font(rune::TextStyle::new(13.5, 440.0).lh(18.0))
                            .color(c(theme::T1)),
                    ),
            );
        }
        if any {
            let slot = if index == 4 { 0 } else { index };
            let stack = std::mem::replace(&mut stacks[slot], col());
            stacks[slot] = stack.child(section.mb(24.0));
        }
    }
    for stack in stacks {
        columns = columns.child(stack);
    }
    ui::page()
        .gap(22.0)
        .child(
            row()
                .w_full()
                .gap(24.0)
                .center_y()
                .child(theme::h1("Tools"))
                .child(
                    theme::field_lead(
                        Some(theme::glyph(&icons::SEARCH, 15.0, c(theme::T3))),
                        "tools-search",
                        "Search tools",
                        &s.tools.search,
                        |s| &mut s.tools.search,
                    )
                    .h(36.0)
                    .grow(1.0)
                    .max_w(520.0),
                ),
        )
        .child(ui::scroll(col().w_full().child(columns)))
}

fn back(key: &str, title: &str, action: impl Fn(&mut AppState, &mut rune::Tx) + 'static) -> El {
    Btn::new(key, title)
        .ghost()
        .icon(&icons::BACK)
        .on(action)
        .build()
}

/// Routes the reviewed screenshot overlay back to the originating utility, never the editor.
fn capture_utility(s: &mut AppState) {
    if !s.require(Feature::Utilities) { return; }
    #[cfg(windows)]
    if let Some(overlay) = s.shot.clone() {
        let ticket = s.tools.capture_ticket();
        let folder = s.preferences.folder.clone();
        let app = s.handle.clone();
        s.feature_job(Feature::Utilities, move || {
            let capturer = toolkit::services::ScreenCapturer::detect(None, toolkit::services::LastRegionStore::none());
            let frame = capturer.with(|source| source.capture_desktop(&Default::default())).map_err(|e| e.to_string())?;
            let monitors = capturer.monitors().unwrap_or_default();
            let complete = move |s: &mut AppState, path: std::path::PathBuf| {
                if !s.tools.open || s.tools.capture_ticket() != ticket || s.tools.job.is_some() {
                    return Err("The originating utility changed. Open the saved image in the intended tool.".into());
                }
                s.tools.files = vec![path];
                s.tools.run(s.wake.clone());
                s.page = ui::Page::Tools;
                Ok(())
            };
            let windows = snap_targets(&capturer);
            match crate::rune_shot::inline_capture(frame, monitors, crate::rune_shot::display_under_pointer()) {
                Ok(capture) => crate::rune_shot::begin_for_utility(&overlay, capture, folder, windows, complete),
                Err((frame, monitors)) => {
                    let app = app.ok_or("The utility window is unavailable.")?;
                    let Some(frame) = select_frozen_region(frame, monitors, windows)? else {
                        return Ok(JobResult::Notice("Capture cancelled.".into()));
                    };
                    let path = save_screenshot(&folder, &frame)?;
                    app.update(move |s, _| {
                        s.refresh();
                        if let Err(message) = complete(s, path) {
                            s.notice = message;
                        }
                    });
                }
            }
            Ok(JobResult::Quiet)
        });
        return;
    }
    s.tools.capture_region(s.wake.clone());
}

fn effect_default(mode: usize) -> &'static str {
    match mode {
        6 | 7 | 8 | 10 => "100",
        9 => "0",
        11 => "128",
        _ => "10",
    }
}
type NumericOption = (&'static str, u32, u32);
fn parameter_specs(
    tool: util::Tool,
    mode: usize,
) -> (Option<NumericOption>, Option<NumericOption>) {
    use util::Tool::*;
    match tool {
        Beautify => (
            Some(("Padding (px)", 0, 512)),
            Some(("Corner radius (px)", 0, 256)),
        ),
        Split => (Some(("Columns", 1, 1000)), Some(("Rows", 1, 1000))),
        Thumbnail => (
            Some(("Maximum width (px)", 1, 8192)),
            Some(("Maximum height (px)", 1, 8192)),
        ),
        Combine => (Some(("Gap (px)", 0, 1024)), None),
        Index => (Some(("Depth (0 = all)", 0, 64)), None),
        VideoThumbnail => (
            Some(("Timestamp (seconds)", 0, u32::MAX)),
            Some(("Maximum width (px)", 32, 4096)),
        ),
        VideoConvert if mode == 2 => (
            Some(("GIF frame rate (fps)", 1, 30)),
            Some(("GIF maximum width (px)", 32, 1920)),
        ),
        Effects => (
            match mode {
                3 => Some(("Blur sigma (px)", 1, 100)),
                4 => Some(("Block size (px)", 1, 256)),
                5 => Some(("Sharpen (tenths)", 0, 100)),
                6 | 7 => Some(("Level (100 = unchanged)", 0, 200)),
                8 => Some(("Saturation (%)", 0, 300)),
                9 => Some(("Hue rotation (degrees)", 0, 360)),
                10 => Some(("Gamma (hundredths)", 1, 400)),
                11 => Some(("Threshold", 0, 255)),
                12 | 13 => Some(("Radius / width (px)", 0, 512)),
                _ => None,
            },
            None,
        ),
        _ => (None, None),
    }
}

fn utility_field(
    key: &str,
    label: &str,
    edit: &TextEdit,
    t: &State,
    access: impl for<'a> Fn(&'a mut AppState) -> &'a mut TextEdit + 'static,
) -> El {
    theme::field_shell(
        None,
        theme::input(key, label, edit, access)
            .disabled(t.job.is_some())
            .on_input_change(|s: &mut AppState, _| s.tools.input_changed()),
    )
}
fn path_actions(key: String, path: PathBuf) -> El {
    let copy = path.clone();
    row()
        .gap(6.0)
        .flex_wrap()
        .child(
            rune::text(path.to_string_lossy())
                .font(theme::MONO)
                .color(c(theme::T2))
                .single_line()
                .truncate_head()
                .min_w(0.0)
                .grow(1.0),
        )
        .child(
            Btn::new(format!("{key}-copy"), "Copy path")
                .on(move |s, _| {
                    let path = copy.clone();
                    s.job(move || {
                        use toolkit::core::workflow::Clipboard;
                        toolkit::services::SystemClipboard::new(Default::default())
                            .set_text(&path.to_string_lossy())
                            .map(|_| JobResult::Notice("Copied path.".into()))
                            .map_err(|e| e.to_string())
                    });
                })
                .build(),
        )
        .child(
            Btn::new(format!("{key}-reveal"), "Reveal")
                .on(move |s, _| {
                    let path = path.clone();
                    s.job(move || {
                        let mut command;
                        #[cfg(windows)]
                        {
                            command = std::process::Command::new("explorer.exe");
                            if path.is_dir() {
                                command.arg(&path);
                            } else {
                                command.arg(format!("/select,{}", path.display()));
                            }
                        }
                        #[cfg(not(windows))]
                        {
                            command = std::process::Command::new("xdg-open");
                            command.arg(if path.is_dir() {
                                path.as_path()
                            } else {
                                path.parent().unwrap_or(&path)
                            });
                        }
                        command
                            .spawn()
                            .map(|_| JobResult::Quiet)
                            .map_err(|e| e.to_string())
                    });
                })
                .build(),
        )
}

fn tool_page(s: &AppState) -> El {
    let t = &s.tools;
    let column_label = |name: &str| theme::section_label(name.to_string());
    let tool = t.tool;
    let ticket = t.generation;
    let mut input = col()
        .key("tool-input")
        .grow(1.3)
        .min_w(0.0)
        .gap(12.0)
        .pr(24.0)
        .child(column_label("Input"));
    if tool.accepts_files() || tool == util::Tool::Index {
        input = input.child(
            Btn::new(
                "utility-input",
                if tool == util::Tool::Index {
                    "Choose folder…"
                } else {
                    "Add file…"
                },
            )
            .icon(&icons::FILE)
            .disabled(t.job.is_some())
            .on(move |_, tx| {
                let selected =
                    move |s: &mut AppState, result: rune::FileDialogResult, _: &mut rune::Tx| {
                        if s.tools.generation != ticket || s.tools.tool != tool {
                            return;
                        }
                        match result {
                            Ok(Some(path)) => {
                                s.tools.input_changed();
                                if tool != util::Tool::Combine && tool != util::Tool::Hash {
                                    s.tools.files.clear();
                                }
                                s.tools.files.push(path);
                            }
                            Err(e) => s.notice = e.to_string(),
                            _ => {}
                        }
                    };
                if tool == util::Tool::Index {
                    tx.open_folder(Default::default(), selected);
                } else {
                    tx.open_file(Default::default(), selected);
                }
            })
            .build(),
        );
        for (i, path) in t.files.iter().enumerate() {
            input = input.child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        rune::text(path.to_string_lossy())
                            .font(theme::MONO)
                            .color(c(theme::T1))
                            .single_line()
                            .truncate_head()
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        Btn::new(format!("remove-input-{i}"), "Remove")
                            .disabled(t.job.is_some())
                            .on(move |s, _| {
                                if i < s.tools.files.len() {
                                    s.tools.files.remove(i);
                                    s.tools.input_changed();
                                }
                            })
                            .build(),
                    ),
            );
            if tool == util::Tool::Combine && i > 0 {
                input = input.child(
                    Btn::new(format!("move-input-{i}"), "Move up")
                        .disabled(t.job.is_some())
                        .on(move |s, _| {
                            if i < s.tools.files.len() {
                                s.tools.files.swap(i, i - 1);
                                s.tools.input_changed();
                            }
                        })
                        .build(),
                );
            }
        }
    }
    if matches!(
        tool,
        util::Tool::Ocr | util::Tool::QrDecode | util::Tool::Viewer
    ) {
        input = input.child(
            Btn::new("utility-capture", "Capture region")
                .disabled(t.job.is_some())
                .on(|s, _| capture_utility(s))
                .build(),
        );
    }
    if tool == util::Tool::Color {
        input = input.child(
            Btn::new("utility-pick-screen", "Pick from screen")
                .icon(&icons::PICKER)
                .disabled(t.job.is_some())
                .on(|s, _| crate::rune_screen_tools::pick_color(s))
                .build(),
        );
    }
    let text_label = match tool {
        util::Tool::Color => Some("Color (#RRGGBB or #RRGGBBAA)"),
        util::Tool::QrEncode => Some("Text or URL"),
        util::Tool::Hash => Some("Expected digest (optional)"),
        _ => None,
    };
    if let Some(label) = text_label {
        input = input.child(theme::small(label)).child(utility_field(
            "utility-text",
            label,
            &t.text,
            t,
            |s| &mut s.tools.text,
        ));
    }
    if matches!(tool, util::Tool::Windows | util::Tool::Clipboard) {
        input = input.child(theme::small(
            "Run to read the current value. Nothing is collected in the background.",
        ));
    }
    let mut options = col()
        .key("tool-options")
        .w(260.0)
        .gap(12.0)
        .px(24.0)
        .child(column_label("Options"));
    let modes: &[&str] = match tool {
        util::Tool::Effects => &[
            "Grayscale",
            "Sepia",
            "Invert",
            "Blur",
            "Pixelate",
            "Sharpen",
            "Brightness",
            "Contrast",
            "Saturation",
            "Hue",
            "Gamma",
            "Threshold",
            "Rounded corners",
            "Border",
            "Drop shadow",
        ],
        util::Tool::Combine => &["Vertical", "Horizontal"],
        util::Tool::VideoConvert => &["MP4", "WebM", "GIF"],
        util::Tool::Index => &["Text", "HTML", "JSON", "XML"],
        _ => &[],
    };
    for (mode, title) in modes.iter().enumerate() {
        options = options.child(
            Btn::new(
                format!("utility-mode-{mode}"),
                format!("{}{}", if t.mode == mode { "✓ " } else { "" }, title),
            )
            .disabled(t.job.is_some())
            .on(move |s, _| {
                s.tools.generation = s.tools.generation.wrapping_add(1);
                s.tools.mode = mode;
                s.tools.output = None;
                s.tools.input_changed();
                if s.tools.tool == util::Tool::Effects {
                    s.tools.a = TextEdit::new(effect_default(mode));
                }
            })
            .build(),
        );
    }
    let (a_label, b_label) = parameter_specs(tool, t.mode);
    if let Some((label, min, max)) = a_label {
        options = options
            .child(theme::small(format!("{label}, {min}–{max}")).wrap())
            .child(utility_field("utility-a", label, &t.a, t, |s| {
                &mut s.tools.a
            }));
    }
    if let Some((label, min, max)) = b_label {
        options = options
            .child(theme::small(format!("{label}, {min}–{max}")).wrap())
            .child(utility_field("utility-b", label, &t.b, t, |s| {
                &mut s.tools.b
            }));
    }
    if matches!(tool, util::Tool::Beautify | util::Tool::Combine)
        || (tool == util::Tool::Effects && t.mode == 13)
    {
        options = options
            .child(theme::small("Background / border color"))
            .child(utility_field(
                "utility-color",
                "Color (#RRGGBBAA)",
                &t.color,
                t,
                |s| &mut s.tools.color,
            ));
    }
    if matches!(tool, util::Tool::Split | util::Tool::VideoConvert) {
        options = options
            .child(theme::small(
                t.output
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Choose a destination before running".into()),
            ))
            .child(
                Btn::new("utility-output", "Choose destination…")
                    .disabled(t.job.is_some())
                    .on(move |_, tx| {
                        let selected =
                            move |s: &mut AppState,
                                  result: rune::FileDialogResult,
                                  _: &mut rune::Tx| {
                                if s.tools.generation != ticket || s.tools.tool != tool {
                                    return;
                                }
                                match result {
                                    Ok(Some(path)) => {
                                        s.tools.output = Some(path);
                                        s.tools.input_changed();
                                    }
                                    Err(e) => s.notice = e.to_string(),
                                    _ => {}
                                }
                            };
                        if tool == util::Tool::Split {
                            tx.open_folder(Default::default(), selected);
                        } else {
                            tx.save_file(
                                rune::FileDialogOptions::default()
                                    .filter("Video", &["mp4", "webm", "gif"]),
                                selected,
                            );
                        }
                    })
                    .build(),
            );
    }
    // Result: what the tool produced.
    let status = if t.job.is_some() {
        Some((
            theme::BUSY,
            if t.cancel.is_cancelled() {
                "Cancelling…"
            } else if t.saving {
                "Saving…"
            } else {
                "Working…"
            },
        ))
    } else if t.save_failed {
        Some((theme::T1, "Save failed · result retained"))
    } else if t.result_changed || (t.job_error.is_some() && t.result.is_some()) {
        Some((theme::T2, "Previous result"))
    } else if t.result.is_some() {
        Some((theme::ACCENT, "Done"))
    } else {
        None
    };
    let mut head = row()
        .w_full()
        .gap(10.0)
        .center_y()
        .child(column_label("Result").grow(1.0));
    if let Some((tint, word)) = status {
        head = head.child(
            row()
                .role("status")
                .gap(6.0)
                .center_y()
                .child(theme::dot(7.0, c(tint)))
                .child(rune::text(word).font(theme::UI).color(c(theme::T1))),
        );
    }
    let mut result = col()
        .key("tool-result")
        .grow(1.3)
        .min_w(0.0)
        .gap(12.0)
        .pl(24.0)
        .child(head);
    let mut output_box = col()
        .w_full()
        .grow(1.0)
        .min_h(200.0)
        .padding(16.0)
        .gap(12.0)
        .radius(6.0)
        .fill(c(theme::BG2));
    if let Some(error) = &t.job_error {
        output_box = output_box.child(theme::small(error.clone()).wrap().role("alert"));
    }
    if t.message.is_empty() && t.result.is_none() && t.job_error.is_none() {
        output_box = output_box.child(theme::small("Run the tool to see its result here."));
    } else if let Some(copy) = t
        .result
        .as_ref()
        .map(|result| &result.text)
        .filter(|text| !text.is_empty())
    {
        output_box = output_box.child(
            rune::text(copy.clone())
                .font(theme::MONO)
                .color(c(theme::T1))
                .wrap()
                .selectable(true),
        );
    }
    if let Some(ocr) = t.result.as_ref().and_then(|o| o.ocr.as_ref()) {
        output_box = output_box.child(ocr_lines(ocr));
    }
    if let Some(output) = &t.result
        && output.image.is_some()
    {
        output_box = output_box.child(
            el().w_full()
                .h(if t.tool == util::Tool::Viewer { 420.0 } else { 220.0 })
                .radius(4.0)
                .native_surface(&t.surface, rune::SurfaceFit::Fit),
        );
    }
    let mut actions = row()
        .gap(8.0)
        .child(
            Btn::new("utility-run", "Run")
                .primary()
                .disabled(t.job.is_some())
                .on(|s, _| { if s.require(Feature::Utilities) { s.tools.run(s.wake.clone()); } })
                .build(),
        )
        .child(
            Btn::new("utility-cancel", "Cancel")
                .disabled(t.job.is_none() || t.cancel.is_cancelled())
                .on(|s, _| s.tools.cancel.cancel())
                .build(),
        );
    if t.result.as_ref().is_some_and(|o| o.image.is_some()) {
        actions = actions.child(
            Btn::new("utility-save-image", "Save image…")
                .disabled(t.job.is_some())
                .on(move |_, tx| {
                    tx.save_file(
                        rune::FileDialogOptions::default()
                            .filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"]),
                        move |s: &mut AppState, result, _| {
                            if s.tools.generation != ticket || s.tools.tool != tool {
                                return;
                            }
                            match result {
                                Ok(Some(path)) => s.tools.save_result(path, s.wake.clone()),
                                Err(e) => s.notice = e.to_string(),
                                _ => {}
                            }
                        },
                    );
                })
                .build(),
        );
    }
    if let Some(output) = &t.result {
        let image = output.image.clone();
        let text = output.text.clone();
        actions = actions.child(
            Btn::new(
                "utility-copy",
                if image.is_some() {
                    "Copy image"
                } else {
                    "Copy text"
                },
            )
            .on(move |s, _| {
                let image = image.clone();
                let text = text.clone();
                s.feature_job(Feature::Utilities, move || {
                    use toolkit::core::workflow::Clipboard;
                    let clipboard = toolkit::services::SystemClipboard::new(Default::default());
                    if let Some(frame) = image {
                        clipboard.set_image(&frame)
                    } else {
                        clipboard.set_text(&text)
                    }
                    .map(|_| JobResult::Notice("Copied result.".into()))
                    .map_err(|e| e.to_string())
                });
            })
            .build(),
        );
        if output.image.is_none() {
            actions = actions.child(
                Btn::new("utility-save-text", "Save text…")
                    .disabled(t.job.is_some())
                    .on(move |_, tx| {
                        tx.save_file(
                            rune::FileDialogOptions::default()
                                .filter("Reports", &["txt", "html", "json", "xml"]),
                            move |s: &mut AppState, result, _| {
                                if s.tools.generation != ticket || s.tools.tool != tool {
                                    return;
                                }
                                match result {
                                    Ok(Some(path)) => s.tools.save_result(path, s.wake.clone()),
                                    Err(e) => s.notice = e.to_string(),
                                    _ => {}
                                }
                            },
                        );
                    })
                    .build(),
            );
        }
        for (i, path) in output.files.iter().enumerate() {
            output_box = output_box.child(path_actions(format!("utility-file-{i}"), path.clone()));
        }
    }
    result = result.child(output_box).child(actions.flex_wrap());
    let divider = || el().w(1.0).self_stretch().fill(theme::line());
    col()
        .grow(1.0)
        .min_h(0.0)
        .pt(14.0)
        .px(32.0)
        .pb(32.0)
        .gap(18.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(back("tool-back", "Tools", |s, _| {
                    s.tools.close();
                    s.go(ui::Page::Tools);
                }))
                .child(theme::h1(tool_title(t.tool)))
                .child(
                    theme::small(t.tool.description())
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                ),
        )
        .child(ui::scroll(
            row()
                .w_full()
                .items_stretch()
                .child(input)
                .child(divider())
                .child(options)
                .child(divider())
                .child(result),
        ))
}

/// Treemap colours from the design, cycled over the largest entries.
const TINTS: [u32; 5] = [0x3987e5, 0x9085e9, 0x199e70, 0xd95926, 0xd55181];

/// Most lines listed under an OCR result; the full text stays above.
const OCR_LINES_SHOWN: usize = 200;

/// The engine, why the offline engine was not used, and one row per recognised line
/// with its confidence and position in the source image.
fn ocr_lines(ocr: &util::Recognized) -> El {
    let mut list = col().key("ocr-lines").w_full().gap(4.0);
    let mut head = format!("{} · {} lines", ocr.engine.label(), ocr.lines.len());
    if ocr.lines.len() > OCR_LINES_SHOWN {
        head.push_str(&format!(" (first {OCR_LINES_SHOWN} listed)"));
    }
    list = list.child(theme::small(head));
    if let Some(reason) = &ocr.fallback_reason {
        list = list.child(theme::small(reason.clone()).wrap());
    }
    for (i, line) in ocr.lines.iter().take(OCR_LINES_SHOWN).enumerate() {
        let (x0, y0, x1, y1) = line.bbox.bounds();
        let confidence = line
            .confidence
            .map_or_else(|| "  –".to_owned(), |c| format!("{:>3.0}%", c * 100.));
        list = list.child(
            row()
                .key(format!("ocr-line-{i}"))
                .w_full()
                .gap(10.0)
                .child(
                    rune::text(confidence)
                        .font(theme::MONO)
                        .color(c(theme::T2)),
                )
                .child(
                    rune::text(line.text.clone())
                        .font(theme::MONO)
                        .color(c(theme::T1))
                        .wrap()
                        .selectable(true)
                        .grow(1.0),
                )
                .child(
                    rune::text(format!(
                        "{:.0},{:.0} {:.0}×{:.0}",
                        x0,
                        y0,
                        x1 - x0,
                        y1 - y0
                    ))
                    .font(theme::MONO)
                    .color(c(theme::T2)),
                ),
        );
    }
    list
}

pub fn disk_view(s: &AppState) -> El {
    let d = &s.disk;
    #[cfg(windows)]
    let offer_elevation = d.drives.is_none() && !s.headless && !crate::elevated_disk::is_elevated();
    let mut header = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .flex_wrap()
        .child(theme::h1("Disk usage"))
        .child(theme::spacer())
        .child(theme::small(d.message.clone()));
    if d.job.is_some() {
        header = header.child(
            Btn::new("disk-cancel", "Cancel scan")
                .ghost()
                .on(|s, _| s.disk.cancel.cancel())
                .build(),
        );
    }
    if let Some(drives) = &d.drives {
        header = header.children(drives.iter().map(|drive| {
            let path = PathBuf::from(drive);
            Btn::new(format!("disk-drive-{drive}"), drive.clone())
                .disabled(d.job.is_some())
                .on(move |s, _| {
                    if s.require(Feature::StorageAnalysis) {
                        s.disk.start(path.clone(), s.wake.clone());
                    }
                })
                .build()
        }));
    } else {
        #[cfg(windows)]
        if offer_elevation {
            header = header.child(
                Btn::new("disk-elevate", "Run as administrator…")
                    .ghost()
                    .on(|s, _| {
                        if let Err(error) = crate::elevated_disk::launch() {
                            s.notice = format!("Could not open administrator Disk Usage: {error}");
                        }
                    })
                    .build(),
            );
        }
        header = header.child(
            Btn::new(
                "disk-scan",
                if d.tree.is_some() {
                    "Scan another…"
                } else {
                    "Scan folder…"
                },
            )
            .icon(&icons::FOLDER)
            .on(|_, tx| {
                tx.open_folder(
                    Default::default(),
                    |s: &mut AppState, result, _| match result {
                        Ok(Some(path)) => {
                            if s.require(Feature::StorageAnalysis) {
                                s.disk.start(path, s.wake.clone());
                            }
                        }
                        Err(e) => s.notice = e.to_string(),
                        _ => {}
                    },
                )
            })
            .build(),
        );
    }
    let page = col()
        .grow(1.0)
        .min_h(0.0)
        .pt(14.0)
        .px(32.0)
        .pb(28.0)
        .gap(18.0)
        .child(header);
    let Some(tree) = &d.tree else {
        return page.child(
            col()
                .w_full()
                .grow(1.0)
                .gap(8.0)
                .center()
                .child(theme::glyph(&icons::DISK, 28.0, c(theme::T3)))
                .child(theme::h2(if d.job.is_some() {
                    "Scanning…"
                } else if let Some(drives) = &d.drives {
                    if drives.is_empty() {
                        "No drives found"
                    } else {
                        "Pick a drive"
                    }
                } else {
                    "Pick a drive or folder"
                }))
                .child(theme::small(
                    "Logical file sizes. Links and offline files are skipped; allocated space can differ.",
                ))
                .children({
                    #[cfg(windows)]
                    {
                        offer_elevation
                            .then(|| theme::small("Run as administrator to scan NTFS drives faster."))
                    }
                    #[cfg(not(windows))]
                    None
                }),
        );
    };
    let node = &tree.nodes[d.root];
    let ranking = if tree.cancelled {
        if !d
            .partial_ranking
            .borrow()
            .as_ref()
            .is_some_and(|(root, _)| *root == d.root)
        {
            let mut ids = node.children.clone();
            ids.sort_unstable_by_key(|&id| (std::cmp::Reverse(tree.nodes[id].bytes), id));
            *d.partial_ranking.borrow_mut() = Some((d.root, ids));
        }
        Some(std::cell::Ref::map(d.partial_ranking.borrow(), |ranking| {
            ranking.as_ref().unwrap().1.as_slice()
        }))
    } else {
        None
    };
    let children = ranking.as_deref().unwrap_or(&node.children);
    let total = node.bytes.max(1);
    let mut summary = row()
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            rune::text(format!("{} ", bytes(node.bytes)))
                .font(theme::H2)
                .color(c(theme::T1)),
        )
        .child(
            rune::text(tree.path(d.root).to_string_lossy())
                .font(theme::SMALL)
                .color(c(theme::T2))
                .single_line()
                .truncate_head()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(parent) = node.parent {
        summary = summary.child(
            Btn::new("disk-up", "Up one level")
                .ghost()
                .icon(&icons::CHEVRON_UP)
                .on(move |s, _| {
                    s.disk.root = parent;
                    s.disk.page = 0;
                })
                .build(),
        );
    }
    // A one-level treemap: the largest entries side by side, sized by bytes.
    let mut map = row()
        .key("disk-map")
        .w_full()
        .grow(1.0)
        .min_h(260.0)
        .gap(2.0);
    let shown: Vec<usize> = children.iter().copied().take(8).collect();
    let rest = node
        .bytes
        .saturating_sub(shown.iter().map(|&id| tree.nodes[id].bytes).sum());
    for (rank, &id) in shown.iter().enumerate() {
        let n = &tree.nodes[id];
        if n.bytes == 0 {
            continue;
        }
        let tint = c(TINTS[rank % TINTS.len()]);
        let directory = n.is_directory;
        map = map.child(
            col()
                .key(format!("disk-block-{id}"))
                .role(if directory { "button" } else { "listitem" })
                .label(format!("{}, {}", n.name.to_string_lossy(), bytes(n.bytes)))
                .focusable(directory)
                .grow(n.bytes as f32 / total as f32)
                .min_w(0.0)
                .radius(4.0)
                .padding(10.0)
                .justify_between()
                .fill(tint.alpha(0.34))
                .hover(tint.alpha(0.46))
                .clip_rounded(4.0)
                .on_press(move |s: &mut AppState| {
                    if directory {
                        s.disk.root = id;
                        s.disk.page = 0;
                    }
                })
                .child(
                    rune::text(n.name.to_string_lossy())
                        .font(rune::TextStyle::new(13.0, 600.0).lh(16.0))
                        .color(c(theme::T1))
                        .single_line()
                        .truncate(),
                )
                .child(
                    rune::text(bytes(n.bytes))
                        .font(theme::NUM)
                        .color(c(theme::T2))
                        .single_line(),
                ),
        );
    }
    if rest > 0 {
        map = map.child(
            col()
                .grow(rest as f32 / total as f32)
                .min_w(0.0)
                .radius(4.0)
                .padding(10.0)
                .justify_end()
                .fill(c(0x2a2b2f))
                .child(
                    rune::text(bytes(rest))
                        .font(theme::NUM)
                        .color(c(theme::T2))
                        .single_line(),
                ),
        );
    }
    let mut largest = col()
        .w_full()
        .gap(0.0)
        .child(theme::section_label("Largest").pb(8.0));
    let pages = children.len().div_ceil(100).max(1);
    let current = d.page.min(pages - 1);
    largest = largest
        .child(theme::small(format!(
            "{}–{} of {} entries · page {} / {}",
            if children.is_empty() {
                0
            } else {
                current * 100 + 1
            },
            ((current + 1) * 100).min(children.len()),
            children.len(),
            current + 1,
            pages
        )))
        .child(
            row()
                .gap(8.0)
                .child(
                    Btn::new("disk-previous", "Previous")
                        .disabled(current == 0)
                        .on(|s, _| s.disk.page = s.disk.page.saturating_sub(1))
                        .build(),
                )
                .child(
                    Btn::new("disk-next", "Next")
                        .disabled(current + 1 >= pages)
                        .on(move |s, _| s.disk.page = (current + 1).min(pages - 1))
                        .build(),
                ),
        );
    for (rank, &id) in children.iter().enumerate().skip(current * 100).take(100) {
        let n = &tree.nodes[id];
        let fraction = n.bytes as f32 / total as f32;
        let directory = n.is_directory;
        let line = row()
            .key(format!("disk-node-{id}"))
            .role(if directory { "button" } else { "listitem" })
            .label(format!("{}, {}", n.name.to_string_lossy(), bytes(n.bytes)))
            .focusable(directory)
            .w_full()
            .h(32.0)
            .px(6.0)
            .gap(12.0)
            .center_y()
            .radius(5.0)
            .child(
                rune::text(n.name.to_string_lossy())
                    .font(rune::TextStyle::new(13.0, 440.0).lh(16.0))
                    .color(c(theme::T1))
                    .single_line()
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(theme::meter(
                120.0,
                fraction,
                if rank < 8 {
                    c(TINTS[rank % TINTS.len()])
                } else {
                    c(theme::T3)
                },
            ))
            .child(
                rune::text(bytes(n.bytes))
                    .font(theme::NUM)
                    .color(c(theme::T2))
                    .single_line()
                    .w(80.0)
                    .align(rune::Align::End),
            );
        let line = if directory {
            line.hover(theme::white(0.05)).on_press(move |s: &mut AppState| {
                s.disk.root = id;
                s.disk.page = 0;
            })
        } else {
            line
        };
        largest = largest.child(line).children(
            d.drives.is_none().then(|| path_actions(format!("disk-entry-{id}"), tree.path(id))),
        );
    }
    let mut details = col().w_full().gap(6.0)
        .child(theme::small(format!("{} · {:.1}s · {} files · {} folders · {} skipped · {} errors", tree.method.label(), tree.elapsed.as_secs_f64(), node.files, node.directories, node.skipped, node.errors)))
        .child(theme::small("Logical file sizes, not allocated disk space. Hard links count once per path. Sparse/compressed files can differ. Links and offline entries are skipped."));
    if tree.cancelled || tree.nodes[0].errors > 0 || tree.nodes[0].skipped > 0 {
        details = details.child(theme::small("Partial totals: cancelled, skipped or unreadable entries are omitted. Resolve access errors and rescan to include readable entries."));
    }
    if let Some(reason) = &tree.fallback_reason {
        details = details.child(theme::small(format!("Backend fallback: {reason}")));
    }
    for (i, error) in tree.errors.iter().enumerate() {
        details = details
            .child(
                rune::text(format!("{}: {}", error.path.display(), error.message))
                    .font(theme::SMALL)
                    .color(c(theme::T2))
                    .wrap()
                    .selectable(true),
            )
            .children(
                d.drives
                    .is_none()
                    .then(|| path_actions(format!("disk-error-{i}"), error.path.clone())),
            );
    }
    if d.drives.is_none() {
        details = details.child(path_actions("disk-current".into(), tree.path(d.root)));
    }
    let mut crumbs = row().gap(6.0).flex_wrap();
    let mut ancestors = vec![d.root];
    while let Some(parent) = tree.nodes[*ancestors.last().unwrap()].parent {
        ancestors.push(parent);
    }
    for id in ancestors.into_iter().rev() {
        crumbs = crumbs.child(
            Btn::new(
                format!("disk-crumb-{id}"),
                tree.nodes[id].name.to_string_lossy().to_string(),
            )
            .ghost()
            .on(move |s, _| {
                s.disk.root = id;
                s.disk.page = 0;
            })
            .build(),
        );
    }
    page.child(crumbs)
        .child(ui::scroll(details).max_h(180.0))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .gap(32.0)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(12.0)
                        .child(summary)
                        .child(map),
                )
                .child(ui::scroll(largest).w(360.0).grow(0.0)),
        )
}

#[cfg(windows)]
#[tracing::instrument(skip_all, name = "desktop.screenshot") ]
pub fn screenshot(s: &mut AppState, target: toolkit::core::workflow::CaptureTarget) {
    screenshot_with_window(s, target, None);
}

#[cfg(windows)]
pub(crate) fn choose_screenshot_window(s: &mut AppState) {
    let revision = s.begin_window_picker();
    s.feature_job(Feature::Screenshots, move || {
        let capturer = toolkit::services::ScreenCapturer::detect(
            None,
            toolkit::services::LastRegionStore::none(),
        );
        let windows = capturable_windows(&capturer);
        Ok(JobResult::WindowTargets(revision, windows))
    });
}

/// Visible, titled windows other than Kielbox's own.
#[cfg(windows)]
pub(crate) fn capturable_windows(
    capturer: &toolkit::services::ScreenCapturer,
) -> Result<Vec<toolkit::types::WindowInfo>, String> {
    capturer.with(|source| source.windows()).map_err(|e| e.to_string()).map(|windows| {
        windows
            .into_iter()
            .filter(|window| !window.minimized && !window.title.is_empty())
            .filter(|window| {
                !window.app_name.as_deref().is_some_and(|app| {
                    app.eq_ignore_ascii_case("kielbox.exe") || app.eq_ignore_ascii_case("desktop.exe")
                })
            })
            .collect()
    })
}

#[cfg(windows)]
pub(crate) fn screenshot_with_window(
    s: &mut AppState,
    target: toolkit::core::workflow::CaptureTarget,
    window_id: Option<String>,
) {
    use crate::rune_ui::ScreenshotResult;
    use toolkit::core::workflow::CaptureTarget;
    if s.screenshot_pending || s.selected_region.is_some() || crate::rune_shot::shutdown_blocked() {
        s.notice = "Finish or cancel the current screenshot first.".into();
        return;
    }
    let folder = s.preferences.folder.clone();
    let overlay = s.shot.clone();
    let consent = crate::rune_uploads::capture_consent(s);
    // Without a remembered region, "Last region" asks for one like Region does.
    let last_region = s.last_region.filter(|_| target == CaptureTarget::LastRegion);
    s.screenshot_pending = s.try_feature_job(Feature::Screenshots, move || {
        let result = (|| {
            let capturer = toolkit::services::ScreenCapturer::detect(
                None,
                toolkit::services::LastRegionStore::none(),
            );
            let frame = capturer
                .with(|source| {
                    if target == CaptureTarget::Window {
                        match &window_id {
                            Some(id) => source.capture_window(id, &Default::default()),
                            None => source
                                .capture_active_window(&Default::default())
                                .map(|(frame, _)| frame),
                        }
                    } else {
                        source.capture_desktop(&Default::default())
                    }
                })
                .map_err(|error| error.to_string())?;
            if let Some(rect) = last_region {
                let frame = last_region_frame(&frame, rect)?;
                return save_screenshot(&folder, &frame)
                    .map(|path| ScreenshotResult::Saved(path, consent));
            }
            if matches!(target, CaptureTarget::Region | CaptureTarget::LastRegion) {
                let monitors = capturer.monitors().unwrap_or_default();
                // Select and annotate in place, like ShareX; the picker is the fallback.
                let (frame, monitors) = match overlay {
                    Some(overlay) => match crate::rune_shot::inline_capture(
                        frame,
                        monitors,
                        crate::rune_shot::display_under_pointer(),
                    ) {
                        Ok(capture) => {
                            let windows = snap_targets(&capturer);
                            crate::rune_shot::begin(&overlay, capture, folder, windows, consent);
                            return Ok(ScreenshotResult::OverlayOpened);
                        }
                        Err(inputs) => inputs,
                    },
                    None => (frame, monitors),
                };
                return match select_frozen_region(frame, monitors, snap_targets(&capturer))? {
                    Some(frame) => Ok(ScreenshotResult::Region(frame, folder, consent)),
                    None => Ok(ScreenshotResult::Cancelled),
                };
            }
            save_screenshot(&folder, &frame).map(|path| ScreenshotResult::Saved(path, consent))
        })();
        Ok(JobResult::ScreenshotFinished(result))
    });
}

#[cfg(windows)]
pub(crate) fn deliver_selected_region(s: &mut AppState, action: RegionDelivery) {
    if s.region_delivery_pending {
        return;
    }
    let Some((frame, folder, consent)) = s.selected_region.clone() else {
        return;
    };
    s.region_delivery_pending = s.try_feature_job(Feature::Screenshots, move || {
        let deliver = || match &action {
            RegionDelivery::Copy => crate::rune_shot::copy_capture(&frame).map(|()| None),
            RegionDelivery::Save | RegionDelivery::Edit => {
                save_screenshot(&folder, &frame).map(|path| {
                    Some((
                        path,
                        consent.clone(),
                        matches!(action, RegionDelivery::Edit),
                    ))
                })
            }
            RegionDelivery::SaveAs(path) => util::save_image(path, &frame)
                .map(|()| Some((path.clone(), consent.clone(), false)))
                .map_err(|error| error.to_string()),
        };
        Ok(match deliver() {
            Ok(output) => JobResult::RegionDelivered(output),
            Err(error) => JobResult::RegionDeliveryFailed(error),
        })
    });
}

#[cfg(windows)]
pub(crate) enum RegionDelivery {
    Copy,
    Save,
    Edit,
    SaveAs(PathBuf),
}

/// Windows, client areas and controls the multi-display picker snaps to. Best effort: a
/// failed enumeration only loses snapping.
#[cfg(windows)]
fn snap_targets(
    capturer: &toolkit::services::ScreenCapturer,
) -> Vec<toolkit::types::WindowInfo> {
    capturer.with(|source| source.snap_targets()).unwrap_or_default()
}

/// Crops the frozen desktop to a selection from the multi-display overlay. A multi-region
/// selection keeps only its regions; the rest of the bounding box becomes transparent.
#[cfg_attr(not(windows), allow(dead_code))]
fn masked_selection(
    frame: &toolkit::types::Frame,
    selection: &screenshot_overlay::Selection,
) -> Result<toolkit::types::Frame, String> {
    use screenshot_overlay::{SelectionShape, model::regions};
    let mut crop = frame.crop_desktop(selection.rect).map_err(|e| e.to_string())?;
    let SelectionShape::Regions(parts) = &selection.shape else {
        return Ok(crop);
    };
    if !matches!(crop.format(), toolkit::types::PixelFormat::Rgba8 | toolkit::types::PixelFormat::Bgra8) {
        crop = crop.into_rgba8().map_err(|e| e.to_string())?;
    }
    let (w, h, stride) = (crop.width(), crop.height(), crop.stride());
    let mask = regions::coverage_mask(parts, selection.rect, (w, h));
    if regions::apply_coverage_rgba8(crop.data_mut(), w, h, stride, &mask, regions::REGION_FILL) {
        Ok(crop)
    } else {
        Err("Could not combine the selected regions; try selecting them again.".into())
    }
}

#[cfg(windows)]
fn select_frozen_region(
    frame: toolkit::types::Frame,
    monitors: Vec<toolkit::types::Monitor>,
    windows: Vec<toolkit::types::WindowInfo>,
) -> Result<Option<toolkit::types::Frame>, String> {
    let input = screenshot_overlay::OverlayInput {
        desktop: frame.clone(),
        monitors,
        windows,
        options: screenshot_overlay::OverlayOptions {
            show_loupe: false,
            dim: 0.35,
            ..Default::default()
        },
    };
    match screenshot_overlay::select(input).map_err(|e| e.to_string())? {
        screenshot_overlay::OverlayOutcome::Selected(selection) => {
            masked_selection(&frame, &selection).map(Some)
        }
        _ => Ok(None),
    }
}

/// The remembered region cut from a fresh desktop capture (both in desktop pixels).
pub(crate) fn last_region_frame(
    desktop: &toolkit::types::Frame,
    rect: toolkit::types::Rect,
) -> Result<toolkit::types::Frame, String> {
    let region = rect
        .intersect(desktop.rect())
        .filter(|r| r.width >= 2 && r.height >= 2)
        .ok_or("The last region is no longer on screen. Capture a new region.")?;
    desktop.crop_desktop(region).map_err(|e| e.to_string())
}

#[tracing::instrument(skip_all, name = "desktop.save_screenshot") ]

pub(crate) fn save_screenshot(
    folder: &std::path::Path,
    frame: &toolkit::types::Frame,
) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let path = folder.join(format!(
        "screenshot-{}.png",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    util::save_image(&path, frame).map_err(|e| format!("{e:#}"))?;
    Ok(path)
}

#[cfg(test)]
mod utility_form_tests {
    use super::*;
    #[test]
    fn multi_display_multi_region_selection_is_masked_transparent() {
        use screenshot_overlay::{Selection, SelectionShape};
        use toolkit::types::{Frame, Point, Rect};
        let mut desktop = Frame::from_rgba8(40, 30, vec![200; 40 * 30 * 4]).unwrap();
        desktop.origin = Point::new(-20, -10);
        let parts = vec![Rect::new(-20, -10, 2, 2), Rect::new(-16, -8, 2, 2)];
        let selection = Selection {
            rect: Rect::new(-20, -10, 6, 4),
            shape: SelectionShape::Regions(parts),
            snapped_window: None,
        };
        let frame = masked_selection(&desktop, &selection).unwrap();
        assert_eq!((frame.width(), frame.height()), (6, 4));
        let alpha = |x: usize, y: usize| frame.data()[(y * 6 + x) * 4 + 3];
        assert_eq!((alpha(0, 0), alpha(1, 1), alpha(4, 2), alpha(5, 3)), (200, 200, 200, 200));
        assert_eq!((alpha(3, 0), alpha(0, 3), alpha(2, 2)), (0, 0, 0), "gaps are transparent");
        let plain = Selection { shape: SelectionShape::Rect, ..selection };
        assert!(masked_selection(&desktop, &plain).unwrap().data().iter().all(|v| *v == 200));
    }
    #[test]
    fn last_region_is_cut_from_the_desktop_in_desktop_pixels() {
        use toolkit::types::{Frame, Point, Rect};
        let mut desktop = Frame::from_rgba8(40, 30, (0..40 * 30 * 4).map(|i| i as u8).collect())
            .unwrap();
        desktop.origin = Point::new(-20, -10);
        let frame = last_region_frame(&desktop, Rect::new(-15, -5, 10, 8)).unwrap();
        assert_eq!(frame.rect(), Rect::new(-15, -5, 10, 8));
        let clipped = last_region_frame(&desktop, Rect::new(10, 10, 50, 50)).unwrap();
        assert_eq!(clipped.rect(), Rect::new(10, 10, 10, 10), "clipped to the desktop");
        assert!(last_region_frame(&desktop, Rect::new(100, 100, 10, 10)).is_err());
        assert!(last_region_frame(&desktop, Rect::new(19, 0, 5, 5)).is_err(), "1 px left");
    }
    #[test]
    fn failed_save_keeps_output_and_cancelled_workers_remain_owned() {
        let mut state = State::default();
        state.result = Some(util::Output {
            text: "generated report".into(),
            image: None,
            preview: None,
            files: vec![],
            ocr: None,
        });
        let (tx, rx) = mpsc::sync_channel(1);
        tx.send(Err("destination exists".into())).unwrap();
        state.job = Some(rx);
        state.saving = true;
        assert!(state.poll());
        assert!(state.save_failed);
        assert_eq!(state.result.as_ref().unwrap().text, "generated report");
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let (release, wait) = mpsc::channel();
        state.worker = Some(std::thread::spawn(move || {
            wait.recv().unwrap();
            flag.store(true, std::sync::atomic::Ordering::Release);
        }));
        state.reset(util::Tool::Hash);
        assert_eq!(state.retired_workers.len(), 1);
        release.send(()).unwrap();
        drop(state);
        assert!(done.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn task_defaults_and_stale_capture_ownership() {
        let mut state = State::default();
        state.reset(util::Tool::Hash);
        assert!(state.text.text.is_empty());
        assert_eq!(parameter_specs(util::Tool::Hash, 0), (None, None));
        let old = state.capture_ticket();
        state.reset(util::Tool::VideoThumbnail);
        assert_ne!(state.capture_ticket(), old);
        assert_eq!(state.a.text, "0");
        assert_eq!(state.b.text, "1024");
        state.reset(util::Tool::Split);
        assert_eq!((&*state.a.text, &*state.b.text), ("2", "2"));
        state.close();
        assert!(!state.open);
        assert_eq!(bytes(0), "0 B");
    }
}

use telemetry::ThreadBuilderExt as _;
