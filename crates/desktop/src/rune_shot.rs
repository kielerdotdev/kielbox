//! Region screenshots in place: the desktop freezes, a drag selects, and
//! the tools sit right under the selection. Annotate, then copy, save or open in the editor
//! without leaving the overlay. The annotation actor works on the whole frozen desktop, so
//! the selection can still move or resize after drawing; accepting crops to it.
//!
//! Hovering highlights the window, client area or child control under the pointer (the
//! platform's snap targets) and a click selects it. Before a selection exists the arrow keys
//! move a keyboard cursor (Shift: 10 px) and Space/Enter start and end a pixel-exact rectangle.
//! Shift at the press (or the toolbar's add-regions toggle) keeps the current selection and
//! adds another region; Delete/Backspace removes the last one. A multi-region capture is the
//! bounding box with everything outside the regions transparent ([`regions::REGION_FILL`]).
//! Geometry is shared with the multi-display overlay through `screenshot_overlay::model::regions`.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::{
    rune_annotation::{Annotation, tool_icon, tool_name},
    rune_theme::{self as theme, c, icons},
    rune_ui::State as AppState,
};
use screenshot_overlay::model::regions::{self, CursorToggle, KeyboardCursor};
use rune::{
    Align, AppHandle, Cursor, Cx, DisplayTarget, El, Key, KeyEvent, KeyPolicy, OverlayHandle,
    OverlayInput, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, Tx, col, el, row,
    text,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

static OPEN_CAPTURES: AtomicUsize = AtomicUsize::new(0);

/// Guard quit/restart while a frozen capture or its delivery is still owned.
pub fn shutdown_blocked() -> bool {
    OPEN_CAPTURES.load(Ordering::Acquire) != 0
}
use toolkit::{
    annotation as a,
    image_editor::Command,
    types::{Frame, Monitor, PixelFormat, Point, Rect, WindowInfo},
};

/// Tools offered under the selection, in toolbar order. `Select` edits drawn annotations
/// (an arrow's or line's middle handle curves it). Canvas growth stays off here: the crop is
/// in canvas coordinates.
const TOOLS: [a::Tool; 11] = [
    a::Tool::Select,
    a::Tool::Rectangle,
    a::Tool::Ellipse,
    a::Tool::Arrow,
    a::Tool::Freehand,
    a::Tool::Text,
    a::Tool::Step,
    a::Tool::Highlight,
    a::Tool::Blur,
    a::Tool::SmartEraser,
    a::Tool::Magnify,
];
const BAR_H: f32 = 44.0;
const GAP: f32 = 10.0;
/// Grab distance for selection edges and corners, in points.
const GRAB: f32 = 8.0;
/// A new-selection press that moves less than this (desktop pixels) each way is a click: it
/// selects the snap target under the pointer.
const CLICK: f32 = 4.0;

#[derive(Clone, Copy, PartialEq)]
enum Finish {
    Copy,
    SaveAndCopy,
    Save,
    Edit,
}

#[derive(Clone, Copy)]
enum Gesture {
    /// Dragging out a new selection from this corner (desktop-local pixels). `target` is the
    /// snap target a click selects; `added` says the previous selection became a region.
    New {
        x: f32,
        y: f32,
        target: Option<Rect>,
        added: bool,
    },
    /// Moving the selection; the grab point and the selection when it started.
    Move(f32, f32, [f32; 4]),
    /// Resizing: which edges move (left, top, right, bottom) and the starting selection.
    Resize([bool; 4], [f32; 4]),
    /// Drawing with the active tool.
    Draw,
}

struct Session {
    annotation: Annotation,
    /// The frozen desktop, drawn under the annotation preview until the first one arrives.
    frozen: rune::Pixels,
    /// Desktop size in pixels.
    size: (f32, f32),
    /// Overlay size in points, from layout.
    view: (f32, f32),
    /// Selection in desktop-local pixels: x, y, width, height.
    selection: Option<[f32; 4]>,
    /// Multi-region capture: regions kept before the current selection, oldest first.
    regions: Vec<[f32; 4]>,
    /// Every new selection adds a region (toolbar toggle); Shift at the press does it once.
    multi: bool,
    /// Windows, client areas and child controls (desktop-local), innermost first.
    targets: Vec<Rect>,
    /// The snap target under the pointer, highlighted until a click selects it.
    hover: Option<Rect>,
    /// The arrow-key cursor used before a selection exists.
    cursor: KeyboardCursor,
    /// Regions of the accepted capture relative to its bounding box (multi-region only).
    accepted_parts: Option<Vec<Rect>>,
    desktop: Option<Rect>,
    displays: Vec<Rect>,
    accepted_region: Option<Rect>,
    gesture: Option<Gesture>,
    /// The drawing tool, or `None` while the pointer moves and resizes the selection.
    tool: Option<a::Tool>,
    bar_width: f32,
    finishing: Option<Finish>,
    folder: PathBuf,
    output_path: Option<PathBuf>,
    choosing_path: bool,
    error: String,
    destination: CaptureDestination,
    consent: Option<crate::rune_uploads::CaptureConsent>,
}

/// Utility callers capture their request/session identity in this callback and reject
/// delivery if that origin has disappeared. Called once, on the main app thread.
pub enum CaptureDestination {
    Library,
    Utility(Box<dyn FnOnce(&mut AppState, PathBuf) -> Result<(), String> + Send>),
}

type Delivery = Result<(Option<PathBuf>, Option<String>), String>;

struct DeliveryWorker(std::thread::JoinHandle<Delivery>);
impl Drop for Core {
    fn drop(&mut self) {
        // The worker never queues UI updates or waits for the UI thread.
        if let Some(worker) = self.worker.take() {
            let _ = worker.0.join();
        }
        if self.session.is_some() {
            OPEN_CAPTURES.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Capture state shared by every pane: the session, delivery and the panes themselves.
#[derive(Default)]
pub struct Core {
    app: Option<AppHandle<AppState>>,
    /// Wakes pane 0, which polls the session (annotation actor, delivery, Escape).
    wake: Option<rune::Waker>,
    session: Option<Session>,
    /// Scripted fixture runs wait for the annotation worker each frame, so virtual time
    /// never outruns it.
    patient: bool,
    worker: Option<DeliveryWorker>,
    last_region: Option<(Rect, Rect)>,
    #[cfg(windows)]
    escape_down: bool,
    /// One overlay per monitor, pane 0 first; extra panes are created as needed and reused.
    panes: Vec<OverlayHandle<Shot>>,
    /// Each pane's waker, by pane index, so a change in one redraws the others.
    wakers: Vec<Option<rune::Waker>>,
    /// Bumped on every change; a pane redraws when it differs from what it last drew.
    generation: u64,
}

impl Core {
    /// Marks the shared state changed and wakes every pane except `from`.
    fn changed(&mut self, from: usize) {
        self.generation = self.generation.wrapping_add(1);
        for (i, wake) in self.wakers.iter().enumerate() {
            if i != from
                && let Some(wake) = wake
            {
                wake();
            }
        }
    }
}

std::thread_local! {
    /// The core of the installed overlay, for panes created later on the UI thread.
    static INSTALLED: std::cell::RefCell<Option<Rc<RefCell<Core>>>> = const { std::cell::RefCell::new(None) };
}

/// One overlay window. Every pane shows the same capture: the whole desktop laid out in this
/// pane's points and shifted so its own monitor fills the window (as ShareX does, one window
/// per monitor). Pointer positions are element-local, so they arrive in desktop points.
pub struct Shot {
    core: Rc<RefCell<Core>>,
    pane: usize,
    /// This pane's monitor in desktop-local pixels; `None` fits the whole desktop to the
    /// window (the fixture app).
    monitor: Option<Rect>,
    /// The window's size in points, from layout (estimated from the monitor's scale first).
    window: (f32, f32),
    /// The core generation this pane last drew.
    seen: u64,
    /// This pane's slice of the frozen desktop.
    frozen: rune::Pixels,
}

impl Default for Shot {
    fn default() -> Self {
        Self::pane(Rc::default(), 0)
    }
}

impl Shot {
    fn pane(core: Rc<RefCell<Core>>, pane: usize) -> Self {
        Self { core, pane, monitor: None, window: (0.0, 0.0), seen: u64::MAX, frozen: rune::Pixels::new() }
    }

    /// Points per desktop pixel in this pane, if its monitor and window size are known.
    fn pane_k(&self) -> Option<f32> {
        let m = self.monitor?;
        (m.width > 0 && self.window.0 > 0.0).then(|| self.window.0 / m.width as f32)
    }

    /// Sets the session's view to the whole desktop in this pane's points, so
    /// [`Session::k`] is this pane's scale.
    fn apply(&self, core: &mut Core) {
        let Some(session) = &mut core.session else {
            return;
        };
        session.view = match (self.monitor, self.pane_k()) {
            (Some(_), Some(k)) => (session.size.0 * k, session.size.1 * k),
            (Some(_), None) => (0.0, 0.0),
            (None, _) => self.window,
        };
    }

    /// Runs `f` on the shared core with this pane's geometry, then redraws the other panes.
    fn with<R>(&self, f: impl FnOnce(&mut Core) -> R) -> R {
        let mut core = self.core.borrow_mut();
        self.apply(&mut core);
        let result = f(&mut core);
        core.changed(self.pane);
        result
    }
}

fn spec(display: DisplayTarget) -> rune::ConfiguredOverlay<Shot> {
    OverlaySpec {
        name: "Kielbox screenshot",
        size: (640.0, 480.0),
        edge: ScreenEdge::Top,
        margin: 0.0,
        align: Align::Center,
        inset: 0.0,
        interactive: true,
        view,
    }
    .options(OverlayOptions {
        placement: Some(OverlayPlacement::FullScreen),
        display,
        keys: KeyPolicy::OnDemand,
        input: OverlayInput::All,
        level: rune::OverlayLevel::AboveOverlays,
        exclude_from_capture: true,
        ..Default::default()
    })
    .on_key(pane_key)
    .poll(pane_poll)
    .setup(pane_setup)
}

fn pane_setup(s: &mut Shot, wake: rune::Waker) {
    let mut core = s.core.borrow_mut();
    if core.wakers.len() <= s.pane {
        core.wakers.resize(s.pane + 1, None);
    }
    core.wakers[s.pane] = Some(wake.clone());
    if s.pane == 0 {
        core.wake = Some(wake);
    }
}

fn pane_key(s: &mut Shot, event: &KeyEvent, tx: &mut Tx) -> bool {
    s.with(|core| on_key(core, event, tx))
}

/// Pane 0 polls the session; every pane redraws when the shared state moved on.
fn pane_poll(s: &mut Shot, t: f64, tx: &mut Tx) -> bool {
    let mut core = s.core.borrow_mut();
    s.apply(&mut core);
    if s.pane == 0 && poll(&mut core, t, tx) {
        core.changed(0);
    }
    let changed = s.seen != core.generation;
    s.seen = core.generation;
    changed
}

/// Adds the first pane, hidden until a region capture starts.
pub fn install(app: &mut rune::App<AppState>) -> OverlayHandle<Shot> {
    let shot = Shot::default();
    let core = shot.core.clone();
    INSTALLED.with(|installed| *installed.borrow_mut() = Some(core.clone()));
    let overlay = app.overlay(spec(DisplayTarget::Primary), shot);
    let mut c = core.borrow_mut();
    c.app = Some(app.handle());
    c.panes.push(overlay.clone());
    overlay
}

/// Overlay surfaces stay within these limits, per monitor.
fn fits_inline(width: u32, height: u32) -> bool {
    width <= 8192 && height <= 8192 && u64::from(width) * u64::from(height) * 4 <= 128 * 1024 * 1024
}

/// One monitor's pane: its bounds in desktop pixels, its native display and its UI scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneDisplay {
    pub rect: Rect,
    pub display: rune::NativeDisplayId,
    pub scale: f32,
}

/// The frozen desktop and one pane per monitor, the pane under the pointer first.
pub struct InlineCapture {
    pub frame: Frame,
    pub panes: Vec<PaneDisplay>,
}

/// Plans one pane per monitor, the monitor under `pointer` first. `None` (use the full-desktop
/// picker): no monitors, a monitor without a native display (`natives`, by monitor) or
/// outside the captured desktop, or one larger than an overlay surface.
fn plan_panes(
    desktop: Rect,
    monitors: &[Monitor],
    natives: &[Option<rune::NativeDisplayId>],
    pointer: Option<Point>,
) -> Option<Vec<PaneDisplay>> {
    if monitors.is_empty() || natives.len() != monitors.len() {
        return None;
    }
    let mut panes = monitors
        .iter()
        .zip(natives)
        .map(|(monitor, native)| {
            let r = monitor.rect;
            let inside = desktop.intersect(r) == Some(r);
            (inside && fits_inline(r.width, r.height)).then_some(PaneDisplay {
                rect: r,
                display: (*native)?,
                scale: monitor.scale_factor as f32,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let first = pointer
        .and_then(|p| panes.iter().position(|pane| pane.rect.contains(p)))
        .or_else(|| monitors.iter().position(|m| m.primary))
        .unwrap_or(0);
    let pointed = panes.remove(first);
    panes.insert(0, pointed);
    Some(panes)
}

/// Annotate in place on every monitor, as ShareX does: one overlay per monitor, all showing
/// one capture, so a selection can cross monitors and each renders at its own scale. `Err`
/// returns the inputs for the full-desktop picker.
#[cfg(windows)]
pub fn inline_capture(frame: Frame, monitors: Vec<Monitor>) -> Result<InlineCapture, (Frame, Vec<Monitor>)> {
    let natives: Vec<_> = monitors.iter().map(|m| native_display(m.rect)).collect();
    match plan_panes(frame.rect(), &monitors, &natives, pointer_position()) {
        Some(panes) => Ok(InlineCapture { frame, panes }),
        None => Err((frame, monitors)),
    }
}

/// The HMONITOR whose bounds are exactly `rect` (desktop pixels).
#[cfg(windows)]
fn native_display(rect: Rect) -> Option<rune::NativeDisplayId> {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect},
    };
    let r = RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width as i32,
        bottom: rect.y + rect.height as i32,
    };
    // SAFETY: plain Win32 queries with valid in/out pointers; the HMONITOR is only read.
    unsafe {
        let monitor = MonitorFromRect(&r, MONITOR_DEFAULTTONULL);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() || info.rcMonitor != r {
            return None;
        }
        Some(rune::NativeDisplayId::Windows(monitor.0 as isize))
    }
}

#[cfg(windows)]
fn pointer_position() -> Option<Point> {
    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes to a valid POINT.
    unsafe { GetCursorPos(&mut point).ok()? };
    Some(Point::new(point.x, point.y))
}

/// Freeze the complete desktop and start selecting. Any thread.
pub fn begin(
    handle: &OverlayHandle<Shot>,
    capture: InlineCapture,
    folder: PathBuf,
    windows: Vec<WindowInfo>,
    consent: Option<crate::rune_uploads::CaptureConsent>,
) {
    begin_with_destination(handle, capture, folder, windows, CaptureDestination::Library, consent);
}

pub fn begin_for_utility(
    handle: &OverlayHandle<Shot>,
    capture: InlineCapture,
    folder: PathBuf,
    windows: Vec<WindowInfo>,
    complete: impl FnOnce(&mut AppState, PathBuf) -> Result<(), String> + Send + 'static,
) {
    begin_with_destination(
        handle,
        capture,
        folder,
        windows,
        CaptureDestination::Utility(Box::new(complete)),
        None,
    );
}

/// Each pane's slice of the frozen desktop, as tightly packed RGBA.
type Slice = Option<(u32, u32, Vec<u8>)>;

fn begin_with_destination(
    handle: &OverlayHandle<Shot>,
    capture: InlineCapture,
    folder: PathBuf,
    windows: Vec<WindowInfo>,
    destination: CaptureDestination,
    consent: Option<crate::rune_uploads::CaptureConsent>,
) {
    let InlineCapture { frame, panes } = capture;
    let slices: Vec<Slice> = panes
        .iter()
        .map(|pane| {
            frame
                .crop_desktop(pane.rect)
                .ok()
                .and_then(|f| f.into_rgba8().ok())
                .map(|f| (f.width(), f.height(), f.into_data()))
        })
        .collect();
    handle.update(move |s, tx| {
        let desktop = frame.rect();
        let shared = s.core.clone();
        let mut core = shared.borrow_mut();
        if !start(&mut core, frame, None, folder, Some(desktop)) {
            return;
        }
        let session = core.session.as_mut().unwrap();
        session.destination = destination;
        session.consent = consent;
        session.displays = panes.iter().map(|pane| pane.rect).collect();
        session.targets = regions::local_snap_targets(&windows, desktop);
        #[cfg(windows)]
        {
            core.escape_down = escape_pressed();
        }
        let count = panes.len();
        for (i, (pane, slice)) in panes.into_iter().zip(slices).enumerate() {
            let local = pane.rect.translate(-desktop.x, -desktop.y);
            let window = (pane.rect.width as f32 / pane.scale.max(0.1), pane.rect.height as f32 / pane.scale.max(0.1));
            let setup = move |p: &mut Shot| {
                p.monitor = Some(local);
                p.window = window;
                p.seen = u64::MAX;
                p.frozen = rune::Pixels::new();
                if let Some((w, h, rgba)) = slice {
                    p.frozen.set(w, h, rgba);
                }
            };
            let overlay = if i == 0 {
                setup(s);
                core.panes[0].clone()
            } else {
                if core.panes.len() <= i {
                    let Some(app) = core.app.clone() else { break };
                    let pane_index = i;
                    let created = app.overlay(move || {
                        let core = INSTALLED.with(|installed| installed.borrow().clone()).unwrap_or_default();
                        (spec(DisplayTarget::Primary), Shot::pane(core, pane_index))
                    });
                    core.panes.push(created);
                }
                let overlay = core.panes[i].clone();
                overlay.update(move |p, _| setup(p));
                overlay
            };
            overlay.set_display(DisplayTarget::Native(pane.display));
            overlay.set_placement(Some(OverlayPlacement::FullScreen));
            overlay.show();
            if i == 0 {
                // The pane under the pointer takes the keyboard; keys from any pane reach the core.
                overlay.request_keys();
            }
        }
        // Panes left over from a capture with more monitors stay hidden and empty.
        for (i, overlay) in core.panes.iter().enumerate().skip(count) {
            overlay.update(|p, _| p.monitor = None);
            if i > 0 {
                overlay.hide();
            }
        }
        core.changed(0);
        tx.instant();
    });
}

#[cfg(windows)]
fn escape_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    // SAFETY: VK_ESCAPE is a valid virtual-key code and the call only reads key state.
    (unsafe { GetAsyncKeyState(VK_ESCAPE.0.into()) }) < 0
}

fn start(
    s: &mut Core,
    frame: Frame,
    rgba: Option<(u32, u32, Vec<u8>)>,
    folder: PathBuf,
    desktop: Option<Rect>,
) -> bool {
    if s.session.is_some() || s.worker.is_some() {
        notify(s, "Finish or cancel the current screenshot first.".into());
        return false;
    }
    let Some(wake) = s.wake.clone() else {
        return false;
    };
    let size = (frame.width() as f32, frame.height() as f32);
    let frozen = rune::Pixels::new();
    if let Some((w, h, rgba)) = rgba {
        frozen.set(w, h, rgba);
    }
    match Annotation::desktop(frame, wake) {
        Ok(annotation) => {
            OPEN_CAPTURES.fetch_add(1, Ordering::AcqRel);
            s.session = Some(Session {
                annotation,
                frozen,
                size,
                view: (0.0, 0.0),
                selection: recalled_selection(s.last_region.as_ref(), desktop, size),
                regions: Vec::new(),
                multi: false,
                targets: Vec::new(),
                hover: None,
                cursor: KeyboardCursor::default(),
                accepted_parts: None,
                desktop,
                displays: Vec::new(),
                accepted_region: None,
                gesture: None,
                tool: None,
                bar_width: 560.0,
                finishing: None,
                folder,
                output_path: None,
                choosing_path: false,
                error: String::new(),
                destination: CaptureDestination::Library,
                consent: None,
            });
            true
        }
        Err(e) => {
            notify(s, format!("Screenshot failed: {e:#}"));
            false
        }
    }
}

/// `--shot-fixture`: the overlay as a headless app over `KIELBOX_SHOT_FRAME` (a PNG standing
/// in for the frozen desktop). Saves land in `KIELBOX_FIXTURES/saved`.
pub fn run_fixture() {
    let spec = rune::AppSpec {
        setup: Some(|s: &mut Shot, wake| {
            let mut core = s.core.borrow_mut();
            core.wake = Some(wake);
            core.patient = true;
            let path = std::env::var_os("KIELBOX_SHOT_FRAME").map(PathBuf::from);
            let Some(image) = path.and_then(|p| image::open(p).ok()) else {
                tracing::error!("Set KIELBOX_SHOT_FRAME to a PNG.");
                return;
            };
            let rgba = image.to_rgba8();
            let raw = (rgba.width(), rgba.height(), rgba.as_raw().clone());
            let frame = Frame::from_image(rgba);
            let folder = std::env::var_os("KIELBOX_FIXTURES")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir)
                .join("saved");
            start(&mut core, frame, Some(raw), folder, None);
        }),
        poll: Some(pane_poll),
        on_key: Some(pane_key),
        ..rune::AppSpec::new("Kielbox screenshot", (1200.0, 800.0), Shot::default, view)
    };
    rune::App::new(spec).run();
}

fn notify(s: &Core, message: String) {
    if let Some(app) = &s.app {
        app.update(move |s, _| s.notice = message);
    }
}

fn clamp_selection(r: [f32; 4], size: (f32, f32)) -> [f32; 4] {
    let w = r[2].clamp(1.0, size.0);
    let h = r[3].clamp(1.0, size.1);
    [
        r[0].clamp(0.0, size.0 - w),
        r[1].clamp(0.0, size.1 - h),
        w,
        h,
    ]
}

/// A selection in whole desktop pixels (at least one pixel each way).
fn px_rect([x, y, w, h]: [f32; 4]) -> Rect {
    Rect::new(
        x.round() as i32,
        y.round() as i32,
        w.round().max(1.0) as u32,
        h.round().max(1.0) as u32,
    )
}

fn rect_px(r: Rect) -> [f32; 4] {
    [r.x as f32, r.y as f32, r.width as f32, r.height as f32]
}

fn px_point(x: f32, y: f32) -> Point {
    Point::new(x.floor() as i32, y.floor() as i32)
}

/// A multi-region capture keeps only its regions (`parts`, relative to the bounding box);
/// the rest of the box becomes [`regions::REGION_FILL`]. Single regions pass through.
fn mask_regions(frame: Frame, parts: Option<&[Rect]>) -> Result<Frame, String> {
    let Some(parts) = parts else {
        return Ok(frame);
    };
    let Some(bbox) = regions::bounding(parts) else {
        return Ok(frame);
    };
    let mut frame = match frame.format() {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => frame,
        PixelFormat::Rgba16F => frame.into_rgba8().map_err(|e| format!("Could not combine regions: {e}"))?,
    };
    let fill = match frame.format() {
        PixelFormat::Bgra8 => {
            let [r, g, b, a] = regions::REGION_FILL;
            [b, g, r, a]
        }
        _ => regions::REGION_FILL,
    };
    let (w, h, stride) = (frame.width(), frame.height(), frame.stride());
    let mask = regions::coverage_mask(parts, bbox, (w, h));
    if !regions::apply_coverage_rgba8(frame.data_mut(), w, h, stride, &mask, fill) {
        return Err("Could not combine the selected regions; try selecting them again.".into());
    }
    Ok(frame)
}

fn recalled_selection(
    last: Option<&(Rect, Rect)>,
    desktop: Option<Rect>,
    size: (f32, f32),
) -> Option<[f32; 4]> {
    let (bounds, rect) = last?;
    if desktop != Some(*bounds) || size.0 < 2.0 || size.1 < 2.0 {
        return None;
    }
    Some(clamp_selection(
        [
            rect.x as f32,
            rect.y as f32,
            rect.width as f32,
            rect.height as f32,
        ],
        size,
    ))
}

impl Session {
    /// Points per desktop pixel.
    fn k(&self) -> f32 {
        if self.size.0 > 0.0 && self.view.0 > 0.0 {
            self.view.0 / self.size.0
        } else {
            1.0
        }
    }
    /// The display that holds the controls, in desktop-local pixels: the one with most of
    /// the capture region, else the first (the pane under the pointer). `None` without displays.
    fn controls_display(&self) -> Option<Rect> {
        let desktop = self.desktop?;
        let display = match self.region() {
            Some(region) => {
                let region = Rect::new(
                    desktop.x + region.x,
                    desktop.y + region.y,
                    region.width,
                    region.height,
                );
                self.displays.iter().max_by_key(|display| {
                    display.intersect(region).map_or(0, |overlap| {
                        u64::from(overlap.width) * u64::from(overlap.height)
                    })
                })
            }
            None => self.displays.first(),
        }?;
        Some(display.translate(-desktop.x, -desktop.y))
    }
    /// Keep controls on a physical screen, even where the desktop bounds include gaps.
    fn controls_area(&self) -> [f32; 4] {
        let Some(display) = self.desktop.map(|desktop| {
            self.controls_display().unwrap_or(Rect::new(0, 0, desktop.width, desktop.height))
        }) else {
            return [0.0, 0.0, self.view.0, self.view.1];
        };
        let k = self.k();
        [
            display.x as f32 * k,
            display.y as f32 * k,
            display.width as f32 * k,
            display.height as f32 * k,
        ]
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        self.selection
            .is_some_and(|[sx, sy, w, h]| x >= sx && y >= sy && x <= sx + w && y <= sy + h)
    }
    /// The edges near a pixel point, as grabbed for resizing.
    fn edges(&self, x: f32, y: f32) -> Option<[bool; 4]> {
        let [sx, sy, w, h] = self.selection?;
        let g = GRAB / self.k();
        let inside_x = x > sx - g && x < sx + w + g;
        let inside_y = y > sy - g && y < sy + h + g;
        let edges = [
            inside_y && (x - sx).abs() < g,
            inside_x && (y - sy).abs() < g,
            inside_y && (x - sx - w).abs() < g,
            inside_x && (y - sy - h).abs() < g,
        ];
        edges.iter().any(|e| *e).then_some(edges)
    }
    fn clamp(&self, r: [f32; 4]) -> [f32; 4] {
        clamp_selection(r, self.size)
    }
    /// The current selection in whole pixels, if it is large enough to capture.
    fn current(&self) -> Option<Rect> {
        self.selection.map(px_rect).filter(|r| r.width >= 2 && r.height >= 2)
    }
    /// Every region of the capture (kept regions, then the current selection).
    fn parts(&self) -> Vec<Rect> {
        self.regions.iter().copied().chain(self.selection).map(px_rect).collect()
    }
    /// What accepting captures: the selection, or the bounding box of all regions.
    fn region(&self) -> Option<Rect> {
        if self.regions.is_empty() {
            return self.current();
        }
        regions::bounding(&self.parts()).filter(|r| r.width >= 2 && r.height >= 2)
    }
    fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.size.0 as u32, self.size.1 as u32)
    }
    /// The snap target a press or Enter at this pixel would select: none over the selection.
    /// The window or control a click at this pixel would select. Like ShareX, snapping
    /// stops once there is a selection, unless a press would add another region.
    fn snap_at(&self, x: f32, y: f32, adding: bool) -> Option<Rect> {
        if (self.selection.is_some() && !adding) || self.contains(x, y) || self.edges(x, y).is_some() {
            return None;
        }
        regions::snap_target_at(&self.targets, px_point(x, y))
    }
    /// Keeps the current selection as a region (if it is big enough to capture).
    fn commit(&mut self) {
        if let Some(sel) = self.selection.take()
            && self.current_of(sel)
        {
            self.regions.push(sel);
        }
    }
    fn current_of(&self, r: [f32; 4]) -> bool {
        let r = px_rect(r);
        r.width >= 2 && r.height >= 2
    }
    /// Delete/Backspace: drop the current selection; the previous region becomes current.
    fn remove_last(&mut self) {
        self.selection = self.regions.pop();
    }
    /// The kept region under a pixel, newest first.
    fn region_at(&self, x: f32, y: f32) -> Option<usize> {
        self.regions
            .iter()
            .rposition(|&[rx, ry, w, h]| x >= rx && y >= ry && x <= rx + w && y <= ry + h)
    }
    /// A press outside the selection starts a new one. With `add` the old selection is kept
    /// as a region; otherwise every region is dropped.
    fn begin_new(&mut self, x: f32, y: f32, add: bool) -> Gesture {
        let target = self.snap_at(x, y, add);
        let added = add && self.selection.is_some_and(|r| self.current_of(r));
        if added {
            self.commit();
        } else {
            self.regions.clear();
        }
        self.selection = None;
        self.hover = None;
        Gesture::New { x, y, target, added }
    }
    /// The release of a new-selection press: a click selects the snap target under it; a
    /// press that added nothing gives the previous region back.
    fn end_new(&mut self, target: Option<Rect>, added: bool) {
        let click = self.selection.is_none_or(|[_, _, w, h]| w < CLICK && h < CLICK);
        if click && let Some(t) = target {
            self.selection = Some(rect_px(t));
        } else if added && self.current().is_none() {
            self.selection = self.regions.pop();
        }
    }
    /// Space/Enter on the keyboard cursor: start a rectangle (keeping the selection as a
    /// region when `add`), or end the one being made.
    fn keyboard_toggle(&mut self, add: bool) {
        if self.cursor.position().is_none() {
            self.cursor.nudge(0, 0, self.bounds());
        }
        let adding = self.selection.is_some();
        match self.cursor.toggle() {
            CursorToggle::Started => {
                if adding && add {
                    self.commit();
                } else {
                    self.regions.clear();
                }
                self.selection = None;
                self.hover = None;
            }
            CursorToggle::Finished(r) => {
                self.selection = if r.width >= 2 && r.height >= 2 {
                    Some(rect_px(r))
                } else {
                    self.regions.pop()
                };
            }
            CursorToggle::Ignored => {}
        }
    }
    /// Arrow keys before a selection exists (or while the keyboard makes one).
    fn keyboard_nudge(&mut self, dx: i32, dy: i32) {
        self.cursor.nudge(dx, dy, self.bounds());
        self.hover = None;
        if self.cursor.dragging() {
            self.selection = self.cursor.rect().filter(|r| !r.is_empty()).map(rect_px);
        }
    }
    fn choose(&mut self, tool: Option<a::Tool>) {
        self.tool = if self.tool == tool { None } else { tool };
        self.annotation
            .send(Command::Tool(self.tool.unwrap_or(a::Tool::Select)));
    }
}

/// Main-window shutdown/restart integration should defer while this is true.
pub fn busy(s: &Core) -> bool {
    s.worker.is_some()
        || s.session
            .as_ref()
            .is_some_and(|session| session.finishing.is_some() || session.choosing_path)
}

fn close(s: &mut Core) {
    if busy(s) {
        return;
    }
    if s.session
        .as_ref()
        .is_some_and(|session| matches!(&session.destination, CaptureDestination::Utility(_)))
    {
        notify(
            s,
            "Screenshot cancelled. No utility input was added.".into(),
        );
    }
    if s.session.take().is_some() {
        OPEN_CAPTURES.fetch_sub(1, Ordering::AcqRel);
    }
    for pane in &s.panes {
        pane.update(|p, _| p.frozen = rune::Pixels::new());
        pane.hide();
    }
}

fn finish(s: &mut Core, how: Finish) {
    let Some(session) = &mut s.session else {
        return;
    };
    let Some(region) = session.region() else {
        return;
    };
    if session.finishing.is_none() {
        session.annotation.message.clear();
        session.error.clear();
        session.finishing = Some(how);
        session.accepted_region = Some(region);
        session.accepted_parts = (!session.regions.is_empty()).then(|| {
            session
                .parts()
                .into_iter()
                .filter_map(|part| part.intersect(region))
                .map(|part| part.translate(-region.x, -region.y))
                .collect()
        });
        session.annotation.send(Command::AcceptRegion(region));
    }
}

fn poll(s: &mut Core, _: f64, tx: &mut Tx) -> bool {
    #[cfg(windows)]
    if !s.panes.is_empty() && s.session.is_some() {
        // A global capture shortcut may open the overlay without foreground permission.
        let down = escape_pressed();
        let newly_pressed = down && !s.escape_down;
        s.escape_down = down;
        if newly_pressed && !busy(s) {
            close(s);
            return true;
        }
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    if s.worker.as_ref().is_some_and(|w| w.0.is_finished()) {
        let result = s
            .worker
            .take()
            .unwrap()
            .0
            .join()
            .unwrap_or_else(|_| Err("Screenshot delivery worker stopped unexpectedly.".into()));
        let Some(session) = s.session.as_mut() else {
            return true;
        };
        let how = session.finishing.take().unwrap_or(Finish::Save);
        match result {
            Ok((path, clipboard_error)) => {
                if let (Some(desktop), Some(region)) =
                    (session.desktop.take(), session.accepted_region.take())
                {
                    s.last_region = Some((desktop, region));
                }
                let destination =
                    std::mem::replace(&mut session.destination, CaptureDestination::Library);
                let consent = session.consent.take();
                let recalled = s
                    .last_region
                    .map(|(desktop, region)| region.translate(desktop.x, desktop.y));
                if let Some(app) = &s.app {
                    app.update(move |s, _| {
                        if recalled.is_some() {
                            s.last_region = recalled;
                        }
                        if let Some(path) = path {
                            s.finalized_capture(path.clone(), consent);
                            match destination {
                                _ if how == Finish::Edit => {
                                    s.open(path);
                                    if let Some(h) = &s.handle {
                                        h.open();
                                    }
                                }
                                CaptureDestination::Utility(complete) => {
                                    if let Err(e) = complete(s, path.clone()) {
                                        s.notice =
                                            format!("Screenshot saved at {}. {e}", path.display());
                                    }
                                }
                                _ if how == Finish::SaveAndCopy => {
                                    s.notice = "Screenshot saved and copied.".into();
                                }
                                _ => s.notice = "Screenshot saved.".into(),
                            }
                            if let Some(error) = clipboard_error {
                                s.notice = format!("Screenshot saved. {error}");
                            }
                        } else {
                            s.notice = "Screenshot copied. No file was saved.".into();
                        }
                    });
                }
                close(s);
            }
            Err(e) => {
                session.error = format!(
                    "{e} Your capture and edits are still here. Retry Save, Save elsewhere, or Copy."
                );
                notify(s, s.session.as_ref().unwrap().error.clone());
            }
        }
        return true;
    }
    let Some(session) = &mut s.session else {
        return false;
    };
    if s.patient {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let changed = session.annotation.poll();
    if !session.annotation.message.is_empty() && session.finishing.is_some() && s.worker.is_none() {
        session.error = std::mem::take(&mut session.annotation.message);
        session.finishing = None;
        return true;
    }
    if s.worker.is_none() {
        if let (Some(how), Some(frame)) = (session.finishing, session.annotation.take_accepted()) {
            let folder = session.folder.clone();
            let path = session.output_path.clone();
            let parts = session.accepted_parts.clone();
            match std::thread::Builder::new()
                .name("kielbox-screenshot-delivery".into())
                .spawn_traced(move || {
                    deliver(mask_regions(frame, parts.as_deref())?, how, folder, path)
                })
            {
                Ok(worker) => s.worker = Some(DeliveryWorker(worker)),
                Err(e) => {
                    session.finishing = None;
                    session.error = format!(
                        "Could not start delivery: {e}. Your capture and edits are still here."
                    );
                }
            }
        }
    }
    if session.finishing.is_some() {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    changed
}

/// Copy deliberately performs no filesystem operations. Save uses the shared
/// no-clobber publisher; errors leave the original annotation actor alive.
fn deliver(frame: Frame, how: Finish, folder: PathBuf, path: Option<PathBuf>) -> Delivery {
    deliver_with_clipboard(frame, how, folder, path, copy_capture)
}

pub(crate) fn copy_capture(frame: &Frame) -> Result<(), String> {
    use toolkit::core::workflow::Clipboard;
    toolkit::services::SystemClipboard::new(Default::default())
        .set_image(frame)
        .map_err(|e| format!("Clipboard unavailable: {e}"))
}

fn deliver_with_clipboard(
    frame: Frame,
    how: Finish,
    folder: PathBuf,
    path: Option<PathBuf>,
    copy: impl FnOnce(&Frame) -> Result<(), String>,
) -> Delivery {
    if how == Finish::Copy {
        copy(&frame)?;
        return Ok((None, None));
    }
    let path = match path {
        Some(path) => path,
        None => {
            std::fs::create_dir_all(&folder)
                .map_err(|e| format!("Could not create capture folder: {e}"))?;
            folder.join(format!(
                "screenshot-{}.png",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ))
        }
    };
    toolkit::utilities::save_image(&path, &frame)
        .map_err(|e| format!("Could not save screenshot: {e:#}"))?;
    let clipboard_error = if how == Finish::SaveAndCopy { copy(&frame).err() } else { None };
    Ok((Some(path), clipboard_error))
}

/// Arrows create/move a region; Alt+arrows resize its right/bottom edge.
fn keyboard_region(
    selection: Option<[f32; 4]>,
    size: (f32, f32),
    dx: f32,
    dy: f32,
    resize: bool,
) -> [f32; 4] {
    let [mut x, mut y, mut w, mut h] =
        selection.unwrap_or([0.0, 0.0, size.0.min(100.0), size.1.min(100.0)]);
    if resize {
        w = (w + dx).clamp(2.0, size.0.max(2.0));
        h = (h + dy).clamp(2.0, size.1.max(2.0));
    } else {
        x += dx;
        y += dy;
    }
    [
        x.clamp(0.0, (size.0 - w).max(0.0)),
        y.clamp(0.0, (size.1 - h).max(0.0)),
        w,
        h,
    ]
}

fn on_key(s: &mut Core, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(session) = &mut s.session else {
        return false;
    };
    if session.finishing.is_some() || session.choosing_path {
        return true;
    }
    if matches!(event.key, Key::Escape) {
        close(s);
        return true;
    }
    if session.annotation.text_editing {
        return session.annotation.key(event);
    }
    if session.tool.is_some()
        && matches!(
            event.key,
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End | Key::Enter
        )
    {
        return session.annotation.key(event);
    }
    if session.tool.is_none() {
        let add = session.multi || event.mods.shift;
        match &event.key {
            Key::Left | Key::Right | Key::Up | Key::Down
                if session.selection.is_none() || session.cursor.dragging() =>
            {
                let step = KeyboardCursor::step(event.mods.shift);
                let (dx, dy) = match event.key {
                    Key::Left => (-step, 0),
                    Key::Right => (step, 0),
                    Key::Up => (0, -step),
                    _ => (0, step),
                };
                session.keyboard_nudge(dx, dy);
                return true;
            }
            Key::Text(t)
                if t == " "
                    && (session.cursor.dragging() || session.selection.is_none() || add) =>
            {
                session.keyboard_toggle(add);
                return true;
            }
            Key::Enter
                if session.cursor.dragging()
                    || (session.selection.is_none() && session.cursor.is_keyboard()) =>
            {
                session.keyboard_toggle(add);
                return true;
            }
            Key::Delete | Key::Backspace if session.selection.is_some() => {
                session.remove_last();
                return true;
            }
            _ => {}
        }
    }
    if let Key::Text(text) = &event.key {
        if matches!(text.as_str(), "[" | "]") {
            session.tool = Some(a::Tool::Select);
            session.annotation.send(Command::Tool(a::Tool::Select));
            session
                .annotation
                .send(Command::CycleSelection(text == "["));
            return true;
        }
    }
    match &event.key {
        Key::Left | Key::Right | Key::Up | Key::Down if session.tool.is_none() => {
            let step = if event.mods.shift { 10.0 } else { 1.0 };
            let (dx, dy) = match event.key {
                Key::Left => (-step, 0.0),
                Key::Right => (step, 0.0),
                Key::Up => (0.0, -step),
                _ => (0.0, step),
            };
            session.selection = Some(keyboard_region(
                session.selection,
                session.size,
                dx,
                dy,
                event.mods.alt,
            ));
        }
        Key::Enter => finish(s, Finish::SaveAndCopy),
        Key::Command('c') => finish(s, Finish::Copy),
        Key::Command('s') if event.mods.shift => save_elsewhere(s, tx),
        Key::Command('s') => finish(s, Finish::Save),
        Key::Command('e') => finish(s, Finish::Edit),
        Key::Command('a') => {
            session.regions.clear();
            session.cursor.cancel();
            session.selection = Some([0.0, 0.0, session.size.0, session.size.1]);
        }
        Key::Command('z') => session.annotation.send(if event.mods.shift {
            Command::Redo
        } else {
            Command::Undo
        }),
        Key::Command('y') => session.annotation.send(Command::Redo),
        Key::Delete | Key::Backspace => session.annotation.send(Command::Delete),
        Key::Text(t) => {
            let tool = match t.as_str() {
                "v" => Some(None),
                "s" => Some(Some(a::Tool::Select)),
                "x" => Some(Some(a::Tool::SmartEraser)),
                "r" => Some(Some(a::Tool::Rectangle)),
                "e" | "c" => Some(Some(a::Tool::Ellipse)),
                "a" => Some(Some(a::Tool::Arrow)),
                "f" | "l" | "p" => Some(Some(a::Tool::Freehand)),
                "t" => Some(Some(a::Tool::Text)),
                "n" => Some(Some(a::Tool::Step)),
                "h" => Some(Some(a::Tool::Highlight)),
                "b" => Some(Some(a::Tool::Blur)),
                "m" => Some(Some(a::Tool::Magnify)),
                _ => None,
            };
            match tool {
                Some(None) => {
                    session.tool = None;
                    session.annotation.send(Command::Tool(a::Tool::Select));
                }
                Some(tool) if session.selection.is_some() => {
                    session.tool = None;
                    session.choose(tool);
                }
                _ => return false,
            }
        }
        _ => return false,
    }
    true
}

fn pointer(s: &mut Core, d: &mut rune::Drag, tx: &mut Tx) {
    tx.instant();
    let Some(session) = &mut s.session else {
        return;
    };
    if session.finishing.is_some() || session.choosing_path {
        return;
    }
    let k = session.k();
    let (px, py) = (d.x / k, d.y / k);
    let mods = tx.mods();
    let m = a::Modifiers {
        ctrl: mods.cmd,
        shift: mods.shift,
        alt: mods.alt,
    };
    match d.phase {
        rune::Phase::Down => {
            // A press takes over from a keyboard rectangle (which stays as made so far).
            session.cursor.cancel();
            session.hover = None;
            session.gesture = if session.tool.is_some() && session.contains(px, py) {
                let p = a::PointF::new(px, py);
                session.annotation.send(Command::Down(p, m));
                Some(Gesture::Draw)
            } else if session.tool.is_some() {
                None
            } else if let Some(edges) = session.edges(px, py) {
                Some(Gesture::Resize(
                    edges,
                    session.selection.unwrap_or_default(),
                ))
            } else if session.contains(px, py) {
                Some(Gesture::Move(px, py, session.selection.unwrap_or_default()))
            } else if let Some(i) = session.region_at(px, py) {
                // A kept region becomes the current selection again, to move or resize.
                let picked = session.regions.remove(i);
                session.commit();
                session.selection = Some(picked);
                Some(Gesture::Move(px, py, picked))
            } else {
                Some(session.begin_new(px, py, session.multi || mods.shift))
            };
        }
        rune::Phase::Move | rune::Phase::Up => {
            let up = d.phase == rune::Phase::Up;
            match session.gesture {
                Some(Gesture::Draw) => {
                    let p = a::PointF::new(px, py);
                    session.annotation.send(if up {
                        Command::Up(p, m)
                    } else {
                        Command::Move(p, m)
                    });
                }
                Some(Gesture::New { x: x0, y: y0, .. }) => {
                    let (x1, y1) = (px.clamp(0.0, session.size.0), py.clamp(0.0, session.size.1));
                    let r = [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()];
                    session.selection = (r[2] >= 1.0 && r[3] >= 1.0).then_some(r);
                }
                Some(Gesture::Move(gx, gy, r)) => {
                    session.selection =
                        Some(session.clamp([r[0] + px - gx, r[1] + py - gy, r[2], r[3]]));
                }
                Some(Gesture::Resize(edges, r)) => {
                    let (mut l, mut t, mut rr, mut b) = (r[0], r[1], r[0] + r[2], r[1] + r[3]);
                    let (x, y) = (px.clamp(0.0, session.size.0), py.clamp(0.0, session.size.1));
                    if edges[0] {
                        l = x;
                    }
                    if edges[1] {
                        t = y;
                    }
                    if edges[2] {
                        rr = x;
                    }
                    if edges[3] {
                        b = y;
                    }
                    session.selection = Some([
                        l.min(rr),
                        t.min(b),
                        (rr - l).abs().max(1.0),
                        (b - t).abs().max(1.0),
                    ]);
                }
                None => {}
            }
            if up {
                if let Some(Gesture::New { target, added, .. }) = session.gesture.take() {
                    session.end_new(target, added);
                }
                session.gesture = None;
                if session.current().is_none() && session.tool.is_none() {
                    session.selection = None;
                }
            }
        }
    }
}

/// The pointer moving with no button held: highlight the snap target under it, and let the
/// arrow keys continue from here.
fn hover(s: &mut Core, p: rune::PointerEvent, tx: &mut Tx) {
    let Some(session) = &mut s.session else {
        return;
    };
    if p.pressing || session.gesture.is_some() || session.finishing.is_some() {
        return;
    }
    let k = session.k();
    let (px, py) = (p.x / k, p.y / k);
    let was_keyboard = session.cursor.is_keyboard();
    session.cursor.follow_pointer(px_point(px, py));
    let adding = session.multi || tx.mods().shift;
    let hover = if session.tool.is_none() { session.snap_at(px, py, adding) } else { None };
    if hover != session.hover || was_keyboard != session.cursor.is_keyboard() {
        session.hover = hover;
        tx.instant();
    }
}

fn icon_button(
    key: String,
    label: String,
    icon: &'static rune::Icon,
    on: bool,
    press: impl Fn(&mut Core) + 'static,
) -> El {
    let mut b = el()
        .key(key)
        .role("button")
        .label(label)
        .checked(on)
        .focusable(true)
        .size(32.0, 32.0)
        .radius(7.0)
        .center()
        .cursor(Cursor::Pointer)
        .hover(theme::white(0.08))
        .on_press(move |s: &mut Shot| s.with(|c| press(c)))
        .child(theme::glyph(
            icon,
            17.0,
            c(if on { theme::INK } else { theme::T1 }),
        ));
    if on {
        b = b.fill(c(theme::ACCENT)).hover(c(theme::ACCENT_HOVER));
    }
    b
}

fn text_button(
    key: &str,
    label: &str,
    icon: &'static rune::Icon,
    primary: bool,
    how: Finish,
) -> El {
    let fg = c(if primary { theme::INK } else { theme::T1 });
    let mut b = row()
        .key(key.to_string())
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .radius(7.0)
        .center_y()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut Shot| s.with(|c| finish(c, how)))
        .child(theme::glyph(icon, 15.0, fg))
        .child(
            text(label.to_string())
                .font(theme::UI)
                .color(fg)
                .single_line(),
        );
    b = if primary {
        b.fill(c(theme::ACCENT)).hover(c(theme::ACCENT_HOVER))
    } else {
        b.hover(theme::white(0.08))
    };
    b
}

fn shot_tool_name(tool: a::Tool) -> String {
    match tool {
        a::Tool::Select => {
            "Select annotations (S). Drag an arrow's or line's middle handle to curve it".into()
        }
        a::Tool::SmartEraser => format!("{} (X)", tool_name(tool)),
        _ => tool_name(tool),
    }
}

fn divider() -> El {
    el().w(1.0).h(20.0).mx(4.0).fill(theme::white(0.14))
}

fn save_elsewhere_button() -> El {
    el().role("button")
        .label("Save screenshot elsewhere (Ctrl+Shift+S)")
        .focusable(true)
        .h(32.0)
        .px(10.0)
        .cursor(Cursor::Pointer)
        .hover(theme::white(0.08))
        .child(theme::small("Save elsewhere…"))
        .on_press_tx(|s: &mut Shot, tx| s.with(|c| save_elsewhere(c, tx)))
}

fn save_elsewhere(s: &mut Core, tx: &mut Tx) {
    if busy(s) {
        return;
    }
    if let Some(session) = &mut s.session {
        session.choosing_path = true;
    }
    tx.save_file(
        rune::FileDialogOptions::default().filter("PNG", &["png"]),
        |s: &mut Shot, result, _| {
            s.with(|s| {
                if let Some(session) = &mut s.session {
                    session.choosing_path = false;
                }
                match result {
                    Ok(Some(path)) => {
                        if let Some(session) = &mut s.session {
                            session.output_path = Some(path);
                        }
                        finish(s, Finish::Save);
                    }
                    Err(e) => {
                        if let Some(session) = &mut s.session {
                            session.error = format!("Could not choose destination: {e}");
                        }
                    }
                    _ => {}
                }
            })
        },
    );
}

fn toolbar(session: &Session) -> El {
    let mut bar = row()
        .key("shot-toolbar")
        .role("toolbar")
        .label("Screenshot tools")
        .h(BAR_H)
        .px(6.0)
        .gap(2.0)
        .center_y()
        // Only this pane shows the toolbar, so its width needs no redraw elsewhere.
        .on_layout(|s: &mut Shot, r| {
            if let Some(session) = &mut s.core.borrow_mut().session
                && (session.bar_width - r[2]).abs() > 0.5
            {
                session.bar_width = r[2];
            }
        })
        // Presses between buttons stay on the bar, not the selection under it.
        .on_press(|_: &mut Shot| {});
    bar = bar.child(icon_button(
        "shot-move".into(),
        "Move and resize the selection (V)".into(),
        &icons::REGION,
        session.tool.is_none(),
        |s| {
            if busy(s) {
                return;
            }
            if let Some(session) = &mut s.session {
                session.tool = None;
                session.annotation.send(Command::Tool(a::Tool::Select));
            }
        },
    ));
    bar = bar.child(icon_button(
        "shot-add-regions".into(),
        "Add regions: keep each selection and add another (or hold Shift while dragging). Delete removes the last".into(),
        &icons::COMBINE,
        session.multi,
        |s| {
            if busy(s) {
                return;
            }
            if let Some(session) = &mut s.session {
                session.multi = !session.multi;
            }
        },
    ));
    for tool in TOOLS {
        bar = bar.child(icon_button(
            format!("shot-{tool:?}"),
            shot_tool_name(tool),
            tool_icon(tool),
            session.tool == Some(tool),
            move |s| {
                if busy(s) {
                    return;
                }
                if let Some(session) = &mut s.session {
                    session.choose(Some(tool));
                }
            },
        ));
    }
    bar.child(divider())
        .child(icon_button(
            "shot-undo".into(),
            "Undo (Ctrl+Z)".into(),
            &icons::UNDO,
            false,
            |s| {
                if busy(s) {
                    return;
                }
                if let Some(session) = &mut s.session {
                    session.annotation.send(Command::Undo);
                }
            },
        ))
        .child(icon_button(
            "shot-redo".into(),
            "Redo (Ctrl+Y)".into(),
            &icons::REDO,
            false,
            |s| {
                if busy(s) {
                    return;
                }
                if let Some(session) = &mut s.session {
                    session.annotation.send(Command::Redo);
                }
            },
        ))
        .child(divider())
        .child(text_button(
            "shot-edit",
            "Edit",
            &icons::EXTERNAL,
            false,
            Finish::Edit,
        ))
        .child(text_button(
            "shot-save",
            if !session.error.is_empty() {
                "Retry Save"
            } else if matches!(&session.destination, CaptureDestination::Utility(_)) {
                "Use capture"
            } else {
                "Save"
            },
            &icons::DOWNLOAD,
            false,
            Finish::Save,
        ))
        .child(text_button(
            "shot-copy",
            "Copy",
            &icons::CLIPBOARD,
            true,
            Finish::Copy,
        ))
        .child(icon_button(
            "shot-close".into(),
            "Cancel (Esc)".into(),
            &icons::CLOSE,
            false,
            close,
        ))
}

pub fn view(s: &Shot, _: &mut Cx<Shot>) -> El {
    let window = el()
        .key("shot")
        .w_full()
        .h_full()
        .on_layout(|s: &mut Shot, r| s.window = (r[2], r[3]));
    let mut core = s.core.borrow_mut();
    s.apply(&mut core);
    match &core.session {
        // A pane without a monitor this capture (more panes than monitors) stays empty.
        Some(session) if s.monitor.is_some() || s.pane == 0 => window.child(render(session, s)),
        _ => window,
    }
}

/// The whole desktop in this pane's points, shifted so the pane's monitor fills its window.
/// Controls (hint, size label, toolbar, errors) render only in the pane whose monitor holds
/// them, so they can't be pressed through another pane.
fn render(session: &Session, pane: &Shot) -> El {
    let k = session.k();
    let canvas = el().key("shot-canvas");
    let (root, controls_here) = match pane.monitor {
        Some(m) => (
            canvas.absolute(-(m.x as f32) * k, -(m.y as f32) * k).size(session.view.0, session.view.1),
            session.controls_display().is_none_or(|d| d == m),
        ),
        None => (canvas.w_full().h_full(), true),
    };
    let mut root = root
        .cursor(match session.tool {
            Some(a::Tool::Text) => Cursor::Text,
            Some(a::Tool::Select) => Cursor::Default,
            Some(_) => Cursor::Crosshair,
            None if session.selection.is_none() => Cursor::Crosshair,
            None => Cursor::Default,
        })
        .on_drag(|s: &mut Shot, d: &mut rune::Drag, tx: &mut Tx| s.with(|c| pointer(c, d, tx)))
        .on_pointer_move_local(|s: &mut Shot, p, tx: &mut Tx| s.with(|c| hover(c, p, tx)));
    let background = el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0));
    root = root.child(match pane.monitor {
        // Every pane reads the same retained preview frame (the surface keeps its latest
        // frame for any renderer), drawn over the whole desktop and clipped by the window.
        // Pixel-exact like the frozen slices when it can be, so the first annotation doesn't
        // rescale the screens.
        _ if session.annotation.has_objects => background
            .native_surface(&session.annotation.surface, rune::SurfaceFit::Fit)
            .surface_unscaled(pane.monitor.is_some() && session.annotation.pixel_exact()),
        Some(m) => el()
            .absolute(m.x as f32 * k, m.y as f32 * k)
            .size(m.width as f32 * k, m.height as f32 * k)
            .pixels_fit(&pane.frozen, rune::SurfaceFit::Fit)
            .surface_unscaled(true),
        None => background
            .pixels_fit(&session.frozen, rune::SurfaceFit::Fit)
            .surface_unscaled(session.desktop.is_some()),
    });
    let dim = theme::black(0.35);
    let [screen_x, screen_y, screen_w, screen_h] = session.controls_area();
    let points = |r: Rect| (r.x as f32 * k, r.y as f32 * k, r.width as f32 * k, r.height as f32 * k);
    // Dim everything outside the regions (and the highlighted snap target).
    let hover = session.hover.filter(|_| session.tool.is_none() && session.gesture.is_none());
    let mut bright = session.parts();
    bright.extend(hover);
    for d in regions::outside(session.bounds(), &bright) {
        let (x, y, w, h) = points(d);
        root = root.child(el().absolute(x, y).size(w, h).fill(dim).a11y_hidden());
    }
    if let Some(h) = hover {
        let (x, y, w, h) = points(h);
        root = root.child(
            el().absolute(x, y)
                .size(w, h)
                .border(2.0, c(theme::ACCENT))
                .a11y_hidden(),
        );
    }
    for &kept in &session.regions {
        let (x, y, w, h) = points(px_rect(kept));
        root = root.child(
            el().absolute(x - 1.0, y - 1.0)
                .size(w + 2.0, h + 2.0)
                .border(1.0, c(theme::ACCENT))
                .a11y_hidden(),
        );
    }
    if session.tool.is_none()
        && let Some(p) = session.cursor.position().filter(|_| session.cursor.is_keyboard())
    {
        let (cx, cy) = (p.x as f32 * k, p.y as f32 * k);
        root = root
            .child(el().absolute(screen_x, cy).size(screen_w, 1.0).fill(c(theme::ACCENT)).a11y_hidden())
            .child(el().absolute(cx, screen_y).size(1.0, screen_h).fill(c(theme::ACCENT)).a11y_hidden());
    }
    let Some([sx, sy, sw, sh]) = session.selection.map(|r| r.map(|v| v * k)) else {
        if !controls_here {
            return root;
        }
        return root
            .child(
                row().absolute(screen_x, screen_y + 28.0).w(screen_w).justify_center().items_start().child(
                    theme::floating(row().px(14.0).py(8.0).gap(10.0).center_y())
                        .child(theme::glyph(&icons::REGION, 16.0, c(theme::ACCENT)))
                        .child(theme::small("Drag, or click a highlighted window. Arrows move the cursor (Shift: 10 px); Space starts and ends a selection.").color(c(theme::T1)))
                        .child(theme::kbd("Ctrl A"))
                        .child(theme::small("whole desktop"))
                        .child(theme::kbd("Esc"))
                        .child(icon_button(
                            "shot-cancel-empty".into(),
                            "Cancel screenshot (Esc)".into(),
                            &icons::CLOSE,
                            false,
                            close,
                        )),
                ),
            );
    };
    root = root
        .child(
            el().absolute(sx - 1.0, sy - 1.0)
                .size(sw + 2.0, sh + 2.0)
                .border(1.0, c(theme::ACCENT))
                .a11y_hidden(),
        );
    if session.tool.is_none() {
        for (hx, hy) in [
            (sx, sy),
            (sx + sw / 2.0, sy),
            (sx + sw, sy),
            (sx, sy + sh / 2.0),
            (sx + sw, sy + sh / 2.0),
            (sx, sy + sh),
            (sx + sw / 2.0, sy + sh),
            (sx + sw, sy + sh),
        ] {
            root = root.child(
                el().absolute(hx - 4.0, hy - 4.0)
                    .size(8.0, 8.0)
                    .radius(2.0)
                    .fill(c(theme::T1))
                    .border(1.0, c(theme::ACCENT))
                    .a11y_hidden(),
            );
        }
    }
    // The size, just above the selection's corner (inside it when there's no room).
    let [_, _, pw, ph] = session.selection.unwrap_or_default();
    let label_y = if sy >= screen_y + 30.0 { sy - 28.0 } else { sy + 6.0 };
    let label_y = label_y.clamp(screen_y, (screen_y + screen_h - 24.0).max(screen_y));
    let label_x = sx.clamp(screen_x + 4.0, (screen_x + screen_w - 300.0).max(screen_x + 4.0));
    let count = session.regions.len() + 1;
    let regions_note = if count > 1 {
        format!(" · {count} regions · Del removes the last")
    } else {
        " · Shift+drag adds a region".to_string()
    };
    if !controls_here {
        return finishing_note(root, session, [sx, sy, sw, sh]);
    }
    root = root.child(
        text(format!("{} × {}{regions_note} · Arrows move region · Alt resizes · Tool + Enter draws · [ / ] select annotations", pw.round(), ph.round()))
            .font(theme::NUM)
            .color(c(theme::T1))
            .px(7.0)
            .py(2.0)
            .radius(5.0)
            .fill(theme::black(0.7))
            .absolute(label_x, label_y)
            .label(format!("Region width {} height {} pixels. Arrows move; Alt arrows resize; Shift increases step.", pw.round(), ph.round())),
    );
    if session.gesture.is_some_and(|g| !matches!(g, Gesture::Draw)) && session.tool.is_none() {
        return root;
    }
    // The toolbar: under the selection, else above it, else inside its bottom edge.
    let bw = session.bar_width;
    let bx = (sx + sw / 2.0 - bw / 2.0)
        .clamp(screen_x + 8.0, (screen_x + screen_w - bw - 8.0).max(screen_x + 8.0));
    let top = screen_y + 8.0;
    let bottom = (screen_y + screen_h - BAR_H - 8.0).max(top);
    let by = if sy + sh + GAP <= bottom {
        sy + sh + GAP
    } else if sy - GAP - BAR_H >= top {
        sy - GAP - BAR_H
    } else {
        sy + sh - GAP - BAR_H
    };
    let by = by.clamp(top, bottom);
    root = root.child(theme::floating(toolbar(session)).absolute(bx, by));
    if !session.error.is_empty() {
        root = root.child(
            theme::floating(
                col()
                    .px(14.0)
                    .py(10.0)
                    .child(
                        theme::small(session.error.clone())
                            .color(c(theme::T1))
                            .role("status"),
                    )
                    .child(save_elsewhere_button()),
            )
            .absolute(screen_x + 16.0, screen_y + 16.0),
        );
    }
    finishing_note(root, session, [sx, sy, sw, sh])
}

/// "Copying…" or "Saving…" over the selection while delivery runs (`r` in points).
fn finishing_note(root: El, session: &Session, [sx, sy, sw, sh]: [f32; 4]) -> El {
    if session.finishing.is_none() {
        return root;
    }
    root.child(
        col().absolute(sx, sy).size(sw, sh).center().child(
            theme::small(if session.finishing == Some(Finish::Copy) {
                "Copying…"
            } else {
                "Saving…"
            })
            .color(c(theme::T1)),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use toolkit::image_editor::{Actor, Event, Source};

    fn frame() -> Frame {
        Frame::from_image(image::RgbaImage::from_pixel(
            32,
            24,
            image::Rgba([20, 40, 60, 255]),
        ))
    }

    fn monitor(rect: Rect, scale: f64, primary: bool) -> Monitor {
        Monitor {
            id: format!("{rect:?}"),
            name: String::new(),
            rect,
            scale_factor: scale,
            primary,
            refresh_hz: None,
            hdr: None,
        }
    }

    #[test]
    fn plans_one_pane_per_monitor_with_the_pointer_monitor_first() {
        let desktop = Rect::new(-16, 0, 48, 24);
        let left = monitor(Rect::new(-16, 0, 16, 24), 1.5, false);
        let primary = monitor(Rect::new(0, 0, 32, 24), 1.0, true);
        let id = |n| Some(rune::NativeDisplayId::Windows(n));
        let monitors = [primary.clone(), left.clone()];
        let natives = [id(1), id(2)];

        let panes = plan_panes(desktop, &monitors, &natives, Some(Point::new(-3, 5))).unwrap();
        assert_eq!(panes.iter().map(|p| p.rect).collect::<Vec<_>>(), vec![left.rect, primary.rect]);
        assert_eq!(panes[0].display, rune::NativeDisplayId::Windows(2));
        assert_eq!(panes[0].scale, 1.5);
        // No pointer: the primary monitor first.
        let panes = plan_panes(desktop, &[left.clone(), primary.clone()], &[id(2), id(1)], None).unwrap();
        assert_eq!(panes[0].rect, primary.rect);
        // One monitor is the same path with one pane.
        assert_eq!(plan_panes(primary.rect, std::slice::from_ref(&primary), &[id(1)], None).unwrap().len(), 1);

        // The desktop picker: a monitor without a native display, outside the desktop,
        // too large for an overlay surface, or no monitors.
        assert!(plan_panes(desktop, &monitors, &[id(1), None], None).is_none());
        let outside = monitor(Rect::new(100, 0, 16, 24), 1.0, false);
        assert!(plan_panes(desktop, &[primary.clone(), outside], &natives, None).is_none());
        let huge = monitor(Rect::new(0, 0, 9000, 24), 1.0, true);
        assert!(plan_panes(Rect::new(0, 0, 9000, 24), &[huge], &[id(1)], None).is_none());
        assert!(plan_panes(desktop, &[], &[], None).is_none());
    }

    #[test]
    fn each_pane_maps_its_own_scale_into_shared_desktop_pixels() {
        // 32x24 desktop: left monitor 16 px at 1x, right monitor 16 px at 2x.
        let core: Rc<RefCell<Core>> = Rc::default();
        {
            let mut c = core.borrow_mut();
            c.wake = Some(std::sync::Arc::new(|| {}));
            assert!(start(&mut c, frame(), None, PathBuf::new(), Some(frame().rect())));
            let session = c.session.as_mut().unwrap();
            session.selection = None;
            session.displays = vec![Rect::new(0, 0, 16, 24), Rect::new(16, 0, 16, 24)];
        }
        let mut left = Shot::pane(core.clone(), 0);
        left.monitor = Some(Rect::new(0, 0, 16, 24));
        left.window = (16.0, 24.0);
        let mut right = Shot::pane(core.clone(), 1);
        right.monitor = Some(Rect::new(16, 0, 16, 24));
        right.window = (8.0, 12.0);

        // The right pane's canvas is the desktop at 0.5 pt/px, shifted left by its monitor.
        right.with(|c| {
            let session = c.session.as_ref().unwrap();
            assert_eq!(session.k(), 0.5);
            assert_eq!(session.view, (16.0, 12.0));
        });
        // A canvas-local point in the right pane is a desktop pixel on the right monitor.
        let mut p = rune::PointerEvent::default();
        (p.x, p.y) = (10.0, 3.0);
        right.with(|c| hover(c, p, &mut Tx::default()));
        assert_eq!(
            core.borrow().session.as_ref().unwrap().cursor.position(),
            Some(Point::new(20, 6))
        );
        // The same desktop pixel from the 1x pane.
        (p.x, p.y) = (20.0, 6.0);
        left.with(|c| {
            assert_eq!(c.session.as_ref().unwrap().k(), 1.0);
            hover(c, p, &mut Tx::default());
        });
        assert_eq!(
            core.borrow().session.as_ref().unwrap().cursor.position(),
            Some(Point::new(20, 6))
        );
        // Controls go to the monitor holding most of the selection.
        core.borrow_mut().session.as_mut().unwrap().selection = Some([12.0, 2.0, 10.0, 6.0]);
        assert_eq!(
            core.borrow().session.as_ref().unwrap().controls_display(),
            Some(Rect::new(16, 0, 16, 24))
        );
        // A change in one pane is news to the others.
        let before = core.borrow().generation;
        left.with(|_| {});
        assert_ne!(core.borrow().generation, before);
    }

    #[test]
    fn escape_cancels_even_with_a_drawing_tool_active() {
        let mut shot = Core::default();
        shot.wake = Some(std::sync::Arc::new(|| {}));
        assert!(start(&mut shot, frame(), None, PathBuf::new(), None));
        shot.session.as_mut().unwrap().choose(Some(a::Tool::Freehand));
        assert!(on_key(
            &mut shot,
            &KeyEvent { key: Key::Escape, mods: Default::default() },
            &mut Tx::default()
        ));
        assert!(shot.session.is_none());
    }

    #[test]
    fn save_and_copy_uses_the_saved_pixels_and_reports_clipboard_failure() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("capture.png");
        let original = frame();
        let result = deliver_with_clipboard(
            original.clone(),
            Finish::SaveAndCopy,
            temp.path().into(),
            Some(path.clone()),
            |copied| {
                let saved = Frame::decode(&std::fs::read(&path).unwrap()).unwrap();
                assert_eq!(copied.data(), saved.data());
                Err("Clipboard busy".into())
            },
        );
        assert_eq!(result.unwrap(), (Some(path), Some("Clipboard busy".into())));
    }

    #[test]
    fn clipboard_success_and_failure_never_touch_disk() {
        let temp = tempfile::tempdir().unwrap();
        let blocked_folder = temp.path().join("a-file");
        std::fs::write(&blocked_folder, b"unchanged").unwrap();
        let output = temp.path().join("must-not-exist.png");
        let result = deliver_with_clipboard(
            frame(),
            Finish::Copy,
            blocked_folder.clone(),
            Some(output.clone()),
            |_| Ok(()),
        );
        assert_eq!(result.unwrap(), (None, None));
        let result = deliver_with_clipboard(
            frame(),
            Finish::Copy,
            blocked_folder.clone(),
            Some(output.clone()),
            |_| Err("clipboard busy".into()),
        );
        assert_eq!(result.unwrap_err(), "clipboard busy");
        assert!(!output.exists());
        assert_eq!(std::fs::read(blocked_folder).unwrap(), b"unchanged");
        assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    fn accepted(actor: &Actor, rect: Rect) -> Frame {
        actor.send(Command::AcceptRegion(rect)).unwrap();
        loop {
            match actor
                .events
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
            {
                Event::Accepted(frame) => return frame,
                Event::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }

    #[test]
    fn png_delivery_preserves_the_original_crop_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sharp.png");
        let original = Frame::from_image(image::RgbaImage::from_fn(32, 24, |x, y| {
            let contrast = if (x + y) % 2 == 0 { 0 } else { 255 };
            image::Rgba([contrast, x as u8, y as u8, 255])
        }));
        let actor = Actor::desktop(original.clone()).unwrap();
        let region = Rect::new(3, 5, 23, 16);
        let selected = accepted(&actor, region);
        deliver(selected, Finish::Save, dir.path().into(), Some(path.clone())).unwrap();
        let decoded = Frame::decode(&std::fs::read(path).unwrap()).unwrap();
        let expected = original.crop(region).unwrap();
        assert_eq!(decoded.size(), expected.size());
        assert_eq!(decoded.data(), expected.data());
    }

    #[test]
    fn failed_save_preserves_annotation_actor_for_retry_elsewhere() {
        let temp = tempfile::tempdir().unwrap();
        let existing = temp.path().join("existing.png");
        std::fs::write(&existing, b"keep existing file").unwrap();
        let original = frame();
        let actor = Actor::new(Source::Image(original.clone())).unwrap();
        actor.send(Command::Tool(a::Tool::Rectangle)).unwrap();
        actor
            .send(Command::Down(
                a::PointF::new(4.0, 4.0),
                a::Modifiers::default(),
            ))
            .unwrap();
        actor
            .send(Command::Up(
                a::PointF::new(20.0, 18.0),
                a::Modifiers::default(),
            ))
            .unwrap();
        let rect = Rect::new(0, 0, 32, 24);
        let edited = accepted(&actor, rect);
        assert_ne!(edited.data(), original.data());
        assert!(
            deliver(
                edited.clone(),
                Finish::Save,
                temp.path().into(),
                Some(existing.clone())
            )
            .is_err()
        );
        assert_eq!(std::fs::read(existing).unwrap(), b"keep existing file");
        let retry = accepted(&actor, rect);
        assert_eq!(retry.data(), edited.data());
        let elsewhere = temp.path().join("elsewhere.png");
        assert_eq!(
            deliver(
                retry,
                Finish::Save,
                temp.path().into(),
                Some(elsewhere.clone())
            )
            .unwrap(),
            (Some(elsewhere.clone()), None)
        );
        assert_eq!(
            image::open(elsewhere)
                .unwrap()
                .to_rgba8()
                .as_raw()
                .as_slice(),
            edited.data()
        );
    }

    #[test]
    fn keyboard_region_can_be_created_moved_and_resized_within_monitor() {
        let first = keyboard_region(None, (640.0, 480.0), 1.0, 0.0, false);
        assert_eq!(first, [1.0, 0.0, 100.0, 100.0]);
        let edge = keyboard_region(Some(first), (640.0, 480.0), 1000.0, -10.0, false);
        assert_eq!(edge, [540.0, 0.0, 100.0, 100.0]);
        let resized = keyboard_region(Some(edge), (640.0, 480.0), 10.0, -1000.0, true);
        assert_eq!(resized, [530.0, 0.0, 110.0, 2.0]);
    }

    #[test]
    fn only_successful_delivery_updates_the_last_region() {
        let mut shot = Core::default();
        shot.wake = Some(std::sync::Arc::new(|| {}));
        assert!(start(
            &mut shot,
            frame(),
            None,
            PathBuf::new(),
            Some(frame().rect())
        ));
        shot.session.as_mut().unwrap().selection = Some([3.0, 4.0, 20.0, 12.0]);
        finish(&mut shot, Finish::Copy);
        assert!(shot.last_region.is_none());
        shot.worker = Some(DeliveryWorker(std::thread::spawn(|| Ok((None, None)))));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while shot.session.is_some() {
            assert!(std::time::Instant::now() < deadline);
            poll(&mut shot, 0.0, &mut Tx::default());
            std::thread::yield_now();
        }
        assert_eq!(
            shot.last_region,
            Some((frame().rect(), Rect::new(3, 4, 20, 12)))
        );
    }

    #[test]
    fn last_region_is_local_to_its_desktop_and_survives_cancellation() {
        let desktop = Rect::new(-1600, -900, 1600, 900);
        let saved = Rect::new(-350 - desktop.x, -100 - desktop.y, 240, 160);
        let mut shot = Core::default();
        shot.wake = Some(std::sync::Arc::new(|| {}));
        shot.last_region = Some((frame().rect(), saved));
        assert!(start(
            &mut shot,
            frame(),
            None,
            PathBuf::new(),
            Some(frame().rect())
        ));
        let session = shot.session.as_mut().unwrap();
        let width = session.size.0;
        let height = session.size.1;
        assert_eq!(session.selection, Some([0.0, 0.0, width, height]));
        session.view = (width / 1.5, height / 1.5);
        assert!((session.k() - 2.0 / 3.0).abs() < 0.0001);
        assert_eq!(
            session.region(),
            Some(Rect::new(0, 0, width as u32, height as u32))
        );
        session.selection = Some([2.0, 2.0, 4.0, 4.0]);
        close(&mut shot);
        assert_eq!(
            shot.last_region.as_ref().map(|(_, rect)| *rect),
            Some(saved)
        );

        assert_eq!(
            recalled_selection(shot.last_region.as_ref(), Some(frame().rect()), (1280.0, 720.0)),
            Some([1040.0, 560.0, 240.0, 160.0])
        );
        assert_eq!(
            recalled_selection(shot.last_region.as_ref(), Some(desktop), (1280.0, 720.0)),
            None
        );
        assert_eq!(
            recalled_selection(shot.last_region.as_ref(), None, (1280.0, 720.0)),
            None
        );
    }

    fn session_shot() -> Core {
        let mut shot = Core::default();
        shot.wake = Some(std::sync::Arc::new(|| {}));
        assert!(start(&mut shot, frame(), None, PathBuf::new(), Some(frame().rect())));
        shot
    }

    fn press(shot: &mut Core, key: Key, shift: bool) {
        let mods = rune::Mods { shift, ..Default::default() };
        on_key(shot, &KeyEvent { key, mods }, &mut Tx::default());
    }

    #[test]
    fn hover_and_click_select_the_innermost_snap_target() {
        let mut shot = session_shot();
        let session = shot.session.as_mut().unwrap();
        session.targets = regions::local_snap_targets(
            &[
                WindowInfo {
                    id: "button".into(),
                    title: "App".into(),
                    app_name: None,
                    rect: Rect::new(4, 4, 6, 4),
                    minimized: false,
                    focused: false,
                },
                WindowInfo {
                    id: "app".into(),
                    title: "App".into(),
                    app_name: None,
                    rect: Rect::new(2, 2, 20, 16),
                    minimized: false,
                    focused: false,
                },
            ],
            frame().rect(),
        );
        assert_eq!(session.snap_at(5.0, 5.0, false), Some(Rect::new(4, 4, 6, 4)));
        assert_eq!(session.snap_at(15.0, 15.0, false), Some(Rect::new(2, 2, 20, 16)));
        assert_eq!(session.snap_at(30.0, 20.0, false), None);
        // A click (press and release in place) selects the control under it.
        let Gesture::New { target, added, .. } = session.begin_new(5.0, 5.0, false) else {
            unreachable!()
        };
        session.end_new(target, added);
        assert_eq!(session.selection, Some([4.0, 4.0, 6.0, 4.0]));
        // Over the selection there is nothing to snap to.
        assert_eq!(session.snap_at(5.0, 5.0, true), None);
        // Once there is a selection, snapping stops elsewhere too, unless adding a region.
        assert_eq!(session.snap_at(21.0, 17.5, false), None);
        assert_eq!(session.snap_at(21.0, 17.5, true), Some(Rect::new(2, 2, 20, 16)));
        // A real drag ignores the target.
        let Gesture::New { target, added, .. } = session.begin_new(15.0, 15.0, false) else {
            unreachable!()
        };
        session.selection = Some([15.0, 15.0, 10.0, 6.0]);
        session.end_new(target, added);
        assert_eq!(session.selection, Some([15.0, 15.0, 10.0, 6.0]));
    }

    #[test]
    fn multi_region_selection_crops_to_the_bounding_box_with_transparent_gaps() {
        let mut shot = session_shot();
        let session = shot.session.as_mut().unwrap();
        session.selection = Some([2.0, 2.0, 4.0, 4.0]);
        // Shift (add) keeps it and starts another; without add the regions go away.
        let Gesture::New { target, added, .. } = session.begin_new(20.0, 10.0, true) else {
            unreachable!()
        };
        assert!(added);
        session.selection = Some([20.0, 10.0, 6.0, 8.0]);
        session.end_new(target, added);
        assert_eq!(session.regions, vec![[2.0, 2.0, 4.0, 4.0]]);
        assert_eq!(session.region(), Some(Rect::new(2, 2, 24, 16)));
        // An adding click on nothing gives the previous region back.
        let Gesture::New { target, added, .. } = session.begin_new(28.0, 22.0, true) else {
            unreachable!()
        };
        session.end_new(target, added);
        assert_eq!(session.selection, Some([20.0, 10.0, 6.0, 8.0]));
        assert_eq!(session.regions.len(), 1);
        finish(&mut shot, Finish::Copy);
        let session = shot.session.as_ref().unwrap();
        assert_eq!(session.accepted_region, Some(Rect::new(2, 2, 24, 16)));
        let parts = session.accepted_parts.clone().unwrap();
        assert_eq!(parts, vec![Rect::new(0, 0, 4, 4), Rect::new(18, 8, 6, 8)]);
        let masked = mask_regions(
            Frame::from_image(image::RgbaImage::from_pixel(24, 16, image::Rgba([9, 9, 9, 255]))),
            Some(&parts),
        )
        .unwrap();
        let px = |x: u32, y: u32| masked.data()[((y * 24 + x) * 4) as usize..][..4].to_vec();
        assert_eq!(px(1, 1), vec![9, 9, 9, 255]);
        assert_eq!(px(20, 12), vec![9, 9, 9, 255]);
        assert_eq!(px(10, 2), regions::REGION_FILL.to_vec(), "the gap is transparent");
        let single = frame();
        assert_eq!(mask_regions(single.clone(), None).unwrap().data(), single.data());
    }

    #[test]
    fn delete_removes_the_last_region_and_a_plain_press_drops_them_all() {
        let mut shot = session_shot();
        {
            let session = shot.session.as_mut().unwrap();
            session.regions = vec![[1.0, 1.0, 4.0, 4.0], [10.0, 1.0, 4.0, 4.0]];
            session.selection = Some([20.0, 1.0, 4.0, 4.0]);
        }
        press(&mut shot, Key::Delete, false);
        let session = shot.session.as_mut().unwrap();
        assert_eq!(session.selection, Some([10.0, 1.0, 4.0, 4.0]));
        assert_eq!(session.regions.len(), 1);
        assert_eq!(session.region_at(2.0, 2.0), Some(0));
        session.begin_new(28.0, 20.0, false);
        assert!(session.regions.is_empty() && session.selection.is_none());
    }

    #[test]
    fn keyboard_cursor_makes_pixel_exact_selections_and_adds_regions_with_shift() {
        let mut shot = session_shot();
        shot.session.as_mut().unwrap().selection = None;
        // 32x24 desktop: the cursor starts in the middle (16, 12).
        press(&mut shot, Key::Left, true);
        press(&mut shot, Key::Up, false);
        press(&mut shot, Key::Text(" ".into()), false);
        for _ in 0..3 {
            press(&mut shot, Key::Right, false);
        }
        press(&mut shot, Key::Right, true);
        press(&mut shot, Key::Down, false);
        press(&mut shot, Key::Down, false);
        assert_eq!(shot.session.as_ref().unwrap().selection, Some([6.0, 11.0, 13.0, 2.0]));
        press(&mut shot, Key::Enter, false);
        let session = shot.session.as_ref().unwrap();
        assert!(!session.cursor.dragging());
        assert_eq!(session.selection, Some([6.0, 11.0, 13.0, 2.0]));
        assert!(session.finishing.is_none(), "Enter ended the keyboard selection, not the capture");
        // Shift+Space keeps it and starts the next region at the cursor.
        press(&mut shot, Key::Text(" ".into()), true);
        assert_eq!(shot.session.as_ref().unwrap().regions.len(), 1);
        press(&mut shot, Key::Down, true);
        press(&mut shot, Key::Right, false);
        press(&mut shot, Key::Right, false);
        press(&mut shot, Key::Text(" ".into()), false);
        let session = shot.session.as_ref().unwrap();
        assert_eq!(session.selection, Some([19.0, 13.0, 2.0, 10.0]));
        assert_eq!(session.region(), Some(Rect::new(6, 11, 15, 12)));
        // With a selection, arrows still move it.
        press(&mut shot, Key::Left, false);
        assert_eq!(shot.session.as_ref().unwrap().selection, Some([18.0, 13.0, 2.0, 10.0]));
    }

    #[test]
    fn overlay_toolbar_offers_curve_editing_and_the_smart_eraser() {
        assert!(TOOLS.contains(&a::Tool::Select) && TOOLS.contains(&a::Tool::SmartEraser));
        assert!(shot_tool_name(a::Tool::Select).contains("curve"));
        let mut shot = session_shot();
        shot.session.as_mut().unwrap().selection = Some([2.0, 2.0, 10.0, 10.0]);
        press(&mut shot, Key::Text("x".into()), false);
        assert_eq!(shot.session.as_ref().unwrap().tool, Some(a::Tool::SmartEraser));
        press(&mut shot, Key::Text("s".into()), false);
        assert_eq!(shot.session.as_ref().unwrap().tool, Some(a::Tool::Select));
    }

    #[test]
    fn dropping_shot_joins_owned_delivery() {
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_done = done.clone();
        let worker = std::thread::spawn(move || {
            worker_done.store(true, Ordering::Release);
            Ok((None, None))
        });
        let mut shot = Core::default();
        shot.worker = Some(DeliveryWorker(worker));
        drop(shot);
        assert!(done.load(Ordering::Acquire));
    }
}

use telemetry::ThreadBuilderExt as _;
