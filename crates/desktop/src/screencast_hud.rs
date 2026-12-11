//! The quick screencast's on-screen HUD, as two Rune overlays.
//!
//! * The **frame** is fully click-through. It draws the outline around a recorded
//!   region (outside the recorded pixels, see `screencast_layout::frame_layout`) and
//!   the large countdown number over the target.
//! * The **controls** pill shows the countdown or elapsed time with stop and
//!   pause/resume buttons. Only the buttons take the pointer
//!   (`OverlayInput::Regions` with `El::hit`); the rest passes clicks through.
//!
//! Both are excluded from capture (`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`
//! through Rune's `exclude_from_capture`), never take keyboard focus, and only
//! mirror state owned by `rune_capture::State`. Buttons forward to the app thread.
use crate::{
    rune_theme::{self as theme, c, icons},
    rune_ui::State as AppState,
    screencast_layout::{self as layout, Points},
};
use rune::{
    Align, AppHandle, Cursor, Cx, DisplayTarget, El, NativeDisplayId, OverlayHandle,
    OverlayInput, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, Tx, el, row, text,
};
use toolkit::types::Rect;

/// What the HUD shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Phase {
    #[default]
    Hidden,
    Countdown(u32),
    Starting,
    Recording { elapsed: String, paused: bool },
    Finishing,
}

/// Where the target is. Without one (the primary-display hotkey), the HUD uses
/// the primary display: a full-display countdown and controls at its bottom.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    /// `HMONITOR` of the display holding the target.
    pub monitor: isize,
    pub display: layout::Display,
    /// Recorded rectangle in desktop pixels.
    pub target: Rect,
    /// Draw the region outline (regions only; windows move and displays have no outside).
    pub outline: bool,
}

/// `HMONITOR` of the display containing most of `r`.
pub fn monitor_for(r: Rect) -> isize {
    use windows::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect},
    };
    let rect = RECT {
        left: r.x,
        top: r.y,
        right: r.x.saturating_add(r.width as i32),
        bottom: r.y.saturating_add(r.height as i32),
    };
    // SAFETY: reads a stack rectangle; returns the nearest monitor, never null.
    unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) }.0 as isize
}

#[derive(Default)]
pub struct Frame {
    layout: layout::FrameLayout,
    phase: Phase,
}

#[derive(Default)]
pub struct Controls {
    phase: Phase,
    app: Option<AppHandle<AppState>>,
    escape_down: bool,
}

#[derive(Clone)]
pub struct Hud {
    frame: OverlayHandle<Frame>,
    controls: OverlayHandle<Controls>,
    /// The frame draws an outline, so it stays up after the countdown.
    outline: bool,
    frame_shown: bool,
}

pub fn install(app: &mut rune::App<AppState>) -> Hud {
    let frame = app.overlay(
        OverlaySpec {
            name: "Kielbox recording frame",
            size: (320.0, 200.0),
            edge: ScreenEdge::Top,
            margin: 0.0,
            align: Align::Center,
            inset: 0.0,
            interactive: false,
            view: frame_view,
        }
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            display: DisplayTarget::Primary,
            input: OverlayInput::None,
            level: rune::OverlayLevel::AboveOverlays,
            exclude_from_capture: true,
            ..Default::default()
        }),
        Frame::default(),
    );
    let (w, h) = layout::CONTROLS;
    let controls = app.overlay(
        OverlaySpec {
            name: "Kielbox recording controls",
            size: (w, h),
            edge: ScreenEdge::Bottom,
            margin: 24.0,
            align: Align::Center,
            inset: 0.0,
            interactive: true,
            view: controls_view,
        }
        .options(OverlayOptions {
            display: DisplayTarget::Primary,
            input: OverlayInput::Regions,
            level: rune::OverlayLevel::AboveOverlays,
            exclude_from_capture: true,
            ..Default::default()
        })
        .poll(controls_poll),
        Controls::default(),
    );
    let main = app.handle();
    controls.update(move |s, _| s.app = Some(main));
    Hud { frame, controls, outline: false, frame_shown: false }
}

fn rect(p: Points) -> OverlayPlacement {
    OverlayPlacement::Rect { x: p.x, y: p.y, width: p.w.max(1.0), height: p.h.max(1.0) }
}

impl Hud {
    /// Places both overlays for `target` and shows `phase`.
    pub fn show(&mut self, target: Option<&Placed>, phase: Phase) {
        let (display, frame, controls) = match target {
            Some(t) => {
                let frame = layout::frame_layout(t.target, t.display, t.outline);
                let controls = layout::controls_placement(t.target, t.display);
                (
                    DisplayTarget::Native(NativeDisplayId::Windows(t.monitor)),
                    (Some(rect(frame.overlay)), frame),
                    Some(rect(controls)),
                )
            }
            None => (
                DisplayTarget::Primary,
                (Some(OverlayPlacement::FullScreen), layout::FrameLayout::default()),
                Some(OverlayPlacement::Edge {
                    edge: ScreenEdge::Bottom,
                    margin: 24.0,
                    align: Align::Center,
                    inset: 0.0,
                }),
            ),
        };
        let (placement, frame_layout) = frame;
        self.outline = !frame_layout.bars.is_empty();
        self.frame.set_display(display.clone());
        self.frame.set_placement(placement);
        self.controls.set_display(display);
        self.controls.set_placement(controls);
        let p = phase.clone();
        self.frame.update(move |s, _| {
            s.layout = frame_layout;
            s.phase = p;
        });
        self.frame_shown = false;
        self.set_phase(phase);
        self.controls.show();
    }

    pub fn set_phase(&mut self, phase: Phase) {
        let p = phase.clone();
        self.frame.update(move |s, _| s.phase = p);
        // Without an outline the frame only carries the countdown number.
        let frame = self.outline || matches!(phase, Phase::Countdown(_));
        if frame != self.frame_shown {
            if frame {
                self.frame.show();
            } else {
                self.frame.hide();
            }
            self.frame_shown = frame;
        }
        self.controls.update(move |s, tx| {
            if matches!(phase, Phase::Countdown(_)) && !matches!(s.phase, Phase::Countdown(_)) {
                // Esc held while the countdown appears must not cancel it.
                s.escape_down = escape_pressed();
            }
            s.phase = phase;
            tx.instant();
        });
    }

    pub fn hide(&mut self) {
        self.frame.update(|s, _| s.phase = Phase::Hidden);
        self.controls.update(|s, _| s.phase = Phase::Hidden);
        self.frame_shown = false;
        self.frame.hide();
        self.controls.hide();
    }
}

fn escape_pressed() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
    // SAFETY: VK_ESCAPE is a valid virtual-key code and the call only reads key state.
    (unsafe { GetAsyncKeyState(VK_ESCAPE.0.into()) }) < 0
}

/// The overlays never take keyboard focus, so Esc is read globally, and only
/// while counting down: the recording itself is stopped with a button or hotkey.
fn controls_poll(s: &mut Controls, _: f64, tx: &mut Tx) -> bool {
    if !matches!(s.phase, Phase::Countdown(_)) {
        return false;
    }
    let down = escape_pressed();
    let pressed = down && !s.escape_down;
    s.escape_down = down;
    if pressed && let Some(app) = &s.app {
        app.update(|a, _| a.cancel_screencast_countdown());
    }
    tx.wake_after(std::time::Duration::from_millis(30));
    pressed
}

fn frame_view(s: &Frame, _: &mut Cx<Frame>) -> El {
    let mut root = el().key("recording-frame").w_full().h_full().a11y_hidden();
    if s.phase == Phase::Hidden {
        return root;
    }
    for bar in &s.layout.bars {
        root = root.child(el().absolute(bar.x, bar.y).size(bar.w, bar.h).fill(c(theme::REC)));
    }
    if let Phase::Countdown(n) = s.phase {
        let size = 132.0;
        let t = s.layout.target;
        let child = el()
            .size(size, size)
            .radius(28.0)
            .fill(theme::black(0.62))
            .center()
            .child(
                text(n.to_string())
                    .font(rune::TextStyle::new(72.0, 650.0).lh(80.0).features("'tnum' 1"))
                    .color(c(theme::T1)),
            );
        root = if t.w > 0.0 && t.h > 0.0 {
            root.child(child.absolute(t.x + t.w / 2.0 - size / 2.0, t.y + t.h / 2.0 - size / 2.0))
        } else {
            root.center().child(child)
        };
    }
    root
}

fn hud_button(
    key: &'static str,
    label: &'static str,
    mark: El,
    press: impl Fn(&mut AppState) + Send + Sync + Clone + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .size(30.0, 30.0)
        .radius(7.0)
        .center()
        .cursor(Cursor::Pointer)
        .hover(theme::white(0.1))
        .hit()
        .on_press(move |s: &mut Controls| {
            if let Some(app) = &s.app {
                let press = press.clone();
                app.update(move |a, _| press(a));
            }
        })
        .child(mark)
}

fn stop_mark() -> El {
    el().size(11.0, 11.0).radius(2.0).fill(c(theme::REC)).a11y_hidden()
}

fn controls_view(s: &Controls, _: &mut Cx<Controls>) -> El {
    let root = el().key("recording-controls").w_full().h_full();
    let mut pill = theme::floating(row().w_full().h_full().px(12.0).gap(8.0).center_y())
        .role("toolbar")
        .label("Screencast controls");
    let status = |dot: u32, value: String| {
        row()
            .gap(8.0)
            .center_y()
            .grow(1.0)
            .child(theme::dot(8.0, c(dot)))
            .child(text(value).font(theme::NUM).color(c(theme::T1)).single_line())
    };
    pill = match &s.phase {
        Phase::Hidden => return root,
        Phase::Countdown(n) => pill
            .child(status(theme::BUSY, format!("Starting in {n}")))
            .child(theme::kbd("Esc"))
            .child(hud_button(
                "hud-cancel",
                "Cancel screencast (Esc)",
                theme::glyph(&icons::CLOSE, 16.0, c(theme::T1)),
                |a| a.cancel_screencast_countdown(),
            )),
        Phase::Starting => pill
            .child(status(theme::BUSY, "Starting…".into()))
            .child(hud_button("hud-stop", "Cancel starting screencast", stop_mark(), |a| {
                a.toggle_screencast()
            })),
        Phase::Recording { elapsed, paused } => pill
            .child(status(
                if *paused { theme::BUSY } else { theme::REC },
                if *paused { format!("{elapsed} · Paused") } else { elapsed.clone() },
            ))
            .child(hud_button(
                "hud-pause",
                if *paused { "Resume screencast" } else { "Pause screencast" },
                theme::glyph(
                    if *paused { &icons::PLAY } else { &icons::PAUSE },
                    16.0,
                    c(theme::T1),
                ),
                |a| a.capture.pause_quick(),
            ))
            .child(hud_button("hud-stop", "Stop screencast", stop_mark(), |a| {
                a.toggle_screencast()
            })),
        Phase::Finishing => pill.child(status(theme::BUSY, "Saving screencast…".into())),
    };
    root.child(pill)
}
