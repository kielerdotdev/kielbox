//! Existing annotation actor, with Rune pointer/key input and a bounded raster preview.
use crate::{
    rune_theme::{self as theme, Btn, c, icons},
    rune_ui::{JobResult, NoticeKind, State as AppState, color},
};
use rune::{El, Key, KeyEvent, NativeSurface, TextEdit, col, el, row};
use std::{path::PathBuf, sync::mpsc};
use toolkit::{
    annotation as a,
    effects::{self as fx, Effect, EffectPreset},
    image_editor::{Actor, Command, Event, Source},
    types::Frame,
};
pub struct Annotation {
    actor: Actor,
    pub surface: NativeSurface,
    raster: Vec<u8>,
    size: (u32, u32),
    viewport: (u32, u32),
    device_scale: f32,
    actual_size: bool,
    pub has_objects: bool,
    active: a::Tool,
    save_path: Option<PathBuf>,
    export_dialog_open: bool,
    export_consent: Option<crate::rune_uploads::CaptureConsent>,
    pub message: String,
    pub text: TextEdit,
    serial: u64,
    accepted: Option<Frame>,
    /// The last preview's mapping from raster pixels to image pixels.
    geometry: Geometry,
    pub text_editing: bool,
    pub can_undo: bool,
    revision: u64,
    saved_revision: u64,
    recovered_revision: u64,
    checkpoint_pending: bool,
    recovery_failed: bool,
    confirm_discard: bool,
    recovery_path: PathBuf,
    cursor: a::PointF,
    anchor: bool,
    image_size: (u32, u32),
    checkpoints: Vec<(u64, PathBuf, bool, mpsc::Receiver<Result<(), String>>)>,
    /// The auto-expand setting last sent to the actor.
    auto_expand_sent: Option<bool>,
    /// Effect preset builder: open state, name, watermark text and the effects so far.
    pub presets_open: bool,
    pub preset_name: TextEdit,
    pub watermark_text: TextEdit,
    pub draft: Vec<Effect>,
}
#[derive(Clone, Copy, Default)]
struct Geometry {
    raster: (f32, f32),
    offset: (f32, f32),
    padding: (f32, f32),
    scale: f32,
    density: f32,
    raster_offset: (f32, f32),
}
impl Annotation {
    pub fn new(source: Source, wake: rune::Waker) -> anyhow::Result<Self> {
        static NEXT_RECOVERY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = NEXT_RECOVERY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Reserve a session name without writing: opening/viewing still works when the
        // capture folder is unwritable, so Save editable elsewhere remains available.
        let recovery_path = crate::recordings::root()
            .join("image-recovery")
            .join(format!(
                "image-{time}-{}-{sequence}.ssxe",
                std::process::id()
            ));
        Self::with_recovery(Actor::new(source), wake, recovery_path, 1)
    }
    pub fn desktop(frame: Frame, wake: rune::Waker) -> anyhow::Result<Self> {
        Self::with_recovery(Actor::desktop(frame), wake, PathBuf::new(), 0)
    }

    fn with_recovery(
        actor: anyhow::Result<Actor>,
        wake: rune::Waker,
        recovery_path: PathBuf,
        saved_revision: u64,
    ) -> anyhow::Result<Self> {
        let actor = actor?;
        actor.set_waker(move || wake());
        Ok(Self {
            actor,
            surface: NativeSurface::new(),
            raster: vec![],
            size: (0, 0),
            viewport: (0, 0),
            device_scale: 1.0,
            actual_size: false,
            has_objects: false,
            active: a::Tool::Select,
            save_path: None,
            export_dialog_open: false,
            export_consent: None,
            message: String::new(),
            text: TextEdit::new(""),
            serial: 0,
            accepted: None,
            geometry: Geometry::default(),
            text_editing: false,
            can_undo: false,
            revision: 1,
            saved_revision,
            recovered_revision: 0,
            checkpoint_pending: false,
            recovery_failed: false,
            confirm_discard: false,
            recovery_path,
            cursor: a::PointF::new(0.0, 0.0),
            anchor: false,
            image_size: (1, 1),
            checkpoints: vec![],
            auto_expand_sent: None,
            presets_open: false,
            preset_name: TextEdit::new(""),
            watermark_text: TextEdit::new(""),
            draft: vec![],
        })
    }
    /// Whether the latest preview is the image at exactly one raster pixel per image pixel.
    pub fn pixel_exact(&self) -> bool {
        let g = self.geometry;
        g.scale == 1.0 && g.density == 1.0 && g.raster_offset == (0.0, 0.0)
    }
    /// Maps a point in the displayed raster back to the original image coordinates.
    pub fn image_point(&self, x: f32, y: f32, element: (f32, f32)) -> a::PointF {
        let g = self.geometry;
        let (w, h) = (g.raster.0.max(1.0), g.raster.1.max(1.0));
        let k = if self.viewport != (0, 0) && g.density == 1.0 {
            self.device_scale.recip()
        } else {
            (element.0 / w).min(element.1 / h).max(1e-6)
        };
        let view = (
            (x - (element.0 - w * k) / 2.0) / k,
            (y - (element.1 - h * k) / 2.0) / k,
        );
        let scale = if g.scale > 0.0 { g.scale } else { 1.0 };
        let density = if g.density > 0.0 { g.density } else { 1.0 };
        a::PointF::new(
            (view.0 / density + g.raster_offset.0 + g.offset.0) / scale - g.padding.0,
            (view.1 / density + g.raster_offset.1 + g.offset.1) / scale - g.padding.1,
        )
    }
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn take_accepted(&mut self) -> Option<Frame> {
        self.accepted.take()
    }
    /// Tells the actor whether to grow the canvas under annotations drawn past the edge.
    pub fn sync_auto_expand(&mut self, on: bool) {
        if self.auto_expand_sent != Some(on) {
            self.auto_expand_sent = Some(on);
            self.send(Command::AutoExpand(on));
        }
    }
    pub fn set_recovery_path(&mut self, path: PathBuf) {
        self.recovery_path = path;
    }
    pub fn mark_recovered(&mut self) {
        self.saved_revision = 0;
    }
    pub fn dirty(&self) -> bool {
        self.revision != self.saved_revision
    }
    /// Returns true only when the current editable revision is on disk.
    /// Call again after poll has processed the checkpoint acknowledgement.
    pub fn prepare_to_leave(&mut self) -> bool {
        if self.export_dialog_open || self.save_path.is_some() {
            self.message = "Finish choosing where to export the image before closing.".into();
            return false;
        }
        if !self.finish_placement() {
            return false;
        }
        if !self.dirty() || self.recovered_revision == self.revision {
            return true;
        }
        if !self.checkpoint_pending {
            self.checkpoint_pending = true;
            self.checkpoint(self.recovery_path.clone(), true);
            self.message = "Saving editable recovery before leaving. Retry close or quit when recovery is saved.".into();
        }
        false
    }
    fn save_editable(&mut self, path: PathBuf) {
        self.checkpoint(path, false);
    }
    fn checkpoint(&mut self, path: PathBuf, recovery: bool) {
        if !self.finish_placement() {
            return;
        }
        let (reply, result) = mpsc::channel();
        self.checkpoints
            .push((self.revision, path.clone(), recovery, result));
        self.send(Command::Checkpoint {
            path,
            recovery,
            reply,
        });
    }
    fn finish_placement(&mut self) -> bool {
        if self.anchor {
            if !self.queue(Command::Up(self.cursor, a::Modifiers::NONE)) {
                return false;
            }
            self.anchor = false;
        }
        true
    }
    pub(crate) fn send(&mut self, command: Command) {
        self.queue(command);
    }
    fn queue(&mut self, command: Command) -> bool {
        let reset_anchor = matches!(&command, Command::Tool(..) | Command::Undo | Command::Redo);
        // Conservatively retain every operation that can alter editable work, including
        // commands queued ahead of the next actor preview. Selection/view changes are clean.
        if !matches!(
            &command,
            Command::Viewport(..)
                | Command::Zoom(..)
                | Command::Pan(..)
                | Command::Tool(..)
                | Command::Label(..)
                | Command::Project(..)
                | Command::Checkpoint { .. }
                | Command::CycleSelection(..)
                | Command::Copy
                | Command::ClearSelection
        ) {
            self.revision = self.revision.saturating_add(1);
        }
        if let Err(e) = self.actor.send(command) {
            self.checkpoint_pending = false;
            self.message = format!("{e:#}");
            return false;
        }
        if reset_anchor {
            self.anchor = false;
        }
        true
    }
    pub fn key(&mut self, event: &KeyEvent) -> bool {
        let mods = a::Modifiers {
            shift: event.mods.shift,
            ctrl: event.mods.cmd,
            alt: event.mods.alt,
        };
        match &event.key {
            Key::Command('z') => self.send(if event.mods.shift {
                Command::Redo
            } else {
                Command::Undo
            }),
            Key::Command('y') => self.send(Command::Redo),
            Key::Left | Key::Right | Key::Up | Key::Down if !self.text_editing => {
                if self.active == a::Tool::Select {
                    let key = match event.key {
                        Key::Left => a::Key::Left,
                        Key::Right => a::Key::Right,
                        Key::Up => a::Key::Up,
                        _ => a::Key::Down,
                    };
                    self.send(Command::Key(key, mods));
                } else {
                    let step = if event.mods.shift { 10.0 } else { 1.0 };
                    match event.key {
                        Key::Left => self.cursor.x -= step,
                        Key::Right => self.cursor.x += step,
                        Key::Up => self.cursor.y -= step,
                        _ => self.cursor.y += step,
                    }
                    self.cursor.x = self
                        .cursor
                        .x
                        .clamp(0.0, self.image_size.0.saturating_sub(1) as f32);
                    self.cursor.y = self
                        .cursor
                        .y
                        .clamp(0.0, self.image_size.1.saturating_sub(1) as f32);
                    if self.anchor {
                        self.send(Command::Move(self.cursor, mods));
                    }
                    self.message = format!(
                        "Placement X {:.0}, Y {:.0}. Enter sets {}.",
                        self.cursor.x,
                        self.cursor.y,
                        if self.anchor { "end" } else { "start" }
                    );
                }
            }
            Key::Home if !self.text_editing => {
                self.cursor = a::PointF::new(0.0, 0.0);
            }
            Key::Enter if self.active == a::Tool::Select || self.text_editing => {
                self.send(Command::Key(a::Key::Enter, mods))
            }
            Key::Enter => {
                if self.queue(if self.anchor {
                    Command::Up(self.cursor, mods)
                } else {
                    Command::Down(self.cursor, mods)
                }) {
                    self.anchor = !self.anchor;
                }
            }
            Key::Escape => {
                self.anchor = false;
                self.send(Command::Key(a::Key::Escape, mods));
            }
            Key::Left | Key::Right | Key::Up | Key::Down | Key::Home | Key::End
                if self.text_editing =>
            {
                let key = match event.key {
                    Key::Left => a::Key::Left,
                    Key::Right => a::Key::Right,
                    Key::Up => a::Key::Up,
                    Key::Down => a::Key::Down,
                    Key::Home => a::Key::Home,
                    _ => a::Key::End,
                };
                self.send(Command::Key(key, mods));
            }
            Key::Delete | Key::Backspace => self.send(Command::Key(
                if matches!(event.key, Key::Delete) {
                    a::Key::Delete
                } else {
                    a::Key::Backspace
                },
                mods,
            )),
            Key::Text(text) => self.send(Command::Text(text.clone())),
            _ => return false,
        }
        true
    }
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(preview) = self.actor.take_preview() {
            changed = true;
            self.active = preview.active_tool;
            self.image_size = preview.canvas;
            self.text_editing = preview.text_editing;
            self.can_undo = preview.can_undo;
            self.has_objects = preview.objects > 0;
            self.geometry = Geometry {
                raster: (preview.raster_size.0 as f32, preview.raster_size.1 as f32),
                offset: preview.offset,
                padding: (preview.padding.0 as f32, preview.padding.1 as f32),
                scale: preview.scale,
                density: preview.raster_density,
                raster_offset: preview.raster_offset,
            };
            let size = preview.raster_size;
            if preview.reset || self.size != size {
                self.size = size;
                self.raster = vec![0; size.0 as usize * size.1 as usize * 4];
            }
            for tile in preview.tiles {
                let r = tile.rect;
                for y in 0..r.height as usize {
                    let source = y * r.width as usize * 4;
                    let destination = ((r.y as usize + y) * size.0 as usize + r.x as usize) * 4;
                    let len = r.width as usize * 4;
                    if source + len <= tile.bgra.len() && destination + len <= self.raster.len() {
                        self.raster[destination..destination + len]
                            .copy_from_slice(&tile.bgra[source..source + len]);
                    }
                }
            }
            self.serial += 1;
            if size.0 > 0 && size.1 > 0 {
                if let Err(e) = self.surface.push_bytes(
                    rune::native_surface::ByteFrame {
                        width: size.0,
                        height: size.1,
                        format: rune::native_surface::Format::Bgra,
                        color: Default::default(),
                        planes: [self.raster.clone(), vec![]],
                    },
                    self.serial,
                ) {
                    self.message = e;
                }
            }
        }
        let mut pending = Vec::new();
        for (revision, path, recovery, rx) in std::mem::take(&mut self.checkpoints) {
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => {
                    pending.push((revision, path, recovery, rx));
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("Image worker stopped before saving".into())
                }
            };
            changed = true;
            if recovery {
                self.checkpoint_pending = false;
            }
            match result {
                Ok(()) if recovery => {
                    self.recovery_failed = false;
                    self.confirm_discard = false;
                    self.recovered_revision = revision;
                    self.message = format!(
                        "Editable recovery saved at {}. Close or quit again to leave. Recovery retains original pixels.",
                        path.display()
                    );
                }
                Ok(()) => {
                    self.recovery_failed = false;
                    self.confirm_discard = false;
                    self.saved_revision = revision;
                    self.message = format!(
                        "Editable project saved at {}. Original pixels are retained.",
                        path.display()
                    );
                    if !self.dirty() {
                        let _ = std::fs::remove_file(&self.recovery_path);
                    }
                }
                Err(error) => {
                    self.recovery_failed |= recovery;
                    self.message = format!(
                        "Editable save failed: {error}. Your work is still open. Retry Save editable or close to retry recovery."
                    )
                }
            }
        }
        self.checkpoints = pending;
        for event in self.actor.events.try_iter() {
            changed = true;
            match event {
                Event::Accepted(frame) | Event::Copied(frame) => self.accepted = Some(frame),
                Event::Saved(path) => self.message = format!("Saved {}", path.display()),
                Event::Error(e) => {
                    self.save_path = None;
                    self.export_consent = None;
                    self.message = e;
                }
                _ => {}
            }
        }
        changed
    }
    pub fn take_save(
        &mut self,
    ) -> Option<(PathBuf, Frame, Option<crate::rune_uploads::CaptureConsent>)> {
        let frame = self.accepted.take()?;
        Some((self.save_path.take()?, frame, self.export_consent.take()))
    }
}
pub(crate) fn tool_icon(tool: a::Tool) -> &'static rune::Icon {
    use a::Tool::*;
    match tool {
        Select | Cursor => &icons::SELECT,
        Rectangle => &icons::RECT,
        Ellipse | CropEllipse => &icons::ELLIPSE,
        Line => &icons::LINE,
        Arrow => &icons::ARROW,
        Freehand | FreehandArrow | CropFreeform => &icons::FREEHAND,
        Text | Balloon => &icons::TEXT,
        Step => &icons::STEP,
        Magnify => &icons::SEARCH,
        Spotlight => &icons::EFFECTS,
        Blur | Pixelate => &icons::BLUR,
        Highlight | HighlightPen => &icons::HIGHLIGHT,
        Image => &icons::IMAGE,
        Sticker => &icons::STAR,
        Grid => &icons::THUMBNAILS,
        Eraser => &icons::TRASH,
        SmartEraser => &icons::ERASER,
        Crop => &icons::CROP,
        CutOut => &icons::SPLIT,
    }
}
pub(crate) fn tool_name(tool: a::Tool) -> String {
    if tool == a::Tool::Freehand {
        return "Pen (hold Shift for a straight stroke)".into();
    }
    if tool == a::Tool::SmartEraser {
        return "Smart eraser (covers an area with the colour around it)".into();
    }
    // `HighlightPen` → `Highlight pen`.
    let raw = format!("{tool:?}");
    let mut name = String::new();
    for (i, ch) in raw.chars().enumerate() {
        if i > 0 && ch.is_uppercase() {
            name.push(' ');
            name.extend(ch.to_lowercase());
        } else {
            name.push(ch);
        }
    }
    name
}
fn send(command: fn() -> Command) -> impl Fn(&mut AppState, &mut rune::Tx) + 'static {
    move |s, _| {
        if let Some(a) = &mut s.editor.annotation {
            a.send(command());
        }
    }
}
pub fn view(s: &AppState) -> El {
    let Some(a) = &s.editor.annotation else {
        return col();
    };
    let title = s
        .editor
        .path
        .as_deref()
        .map(|p| crate::rune_ui::clip_title(s, p))
        .unwrap_or_else(|| "Image".into());
    let bar = row()
        .w_full()
        .px(24.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .child(
            Btn::new("annotation-back", "Library")
                .ghost()
                .icon(&icons::BACK)
                .on(|s, _| s.go(crate::rune_ui::Page::Library))
                .build(),
        )
        .child(
            rune::text(title)
                .font(theme::H2)
                .color(c(theme::T1))
                .role("heading")
                .level(1)
                .single_line()
                .truncate()
                .min_w(0.0),
        )
        .child(theme::small(if a.dirty() {
            "Unsaved editable work"
        } else {
            "No unsaved edits"
        }))
        .child(theme::spacer())
        .child(
            Btn::new("annotation-zoom", if a.actual_size { "Fit" } else { "100%" })
                .ghost()
                .on(|s, _| {
                    if let Some(a) = &mut s.editor.annotation {
                        a.actual_size = !a.actual_size;
                        a.send(Command::Zoom(a.actual_size.then_some(1.0)));
                    }
                })
                .build(),
        )
        .child(
            Btn::icon_only("annotation-undo", "Undo", &icons::UNDO)
                .on(send(|| Command::Undo))
                .build(),
        )
        .child(
            Btn::icon_only("annotation-redo", "Redo", &icons::REDO)
                .on(send(|| Command::Redo))
                .build(),
        )
        .child(
            Btn::new("annotation-rotate", "Rotate")
                .ghost()
                .icon(&icons::ROTATE)
                .on(send(|| Command::Rotate))
                .build(),
        )
        .child(
            Btn::new("annotation-crop", "Apply crop")
                .ghost()
                .icon(&icons::CROP)
                .on(send(|| Command::ApplyCrop))
                .build(),
        )
        .child(
            Btn::new("annotation-project", "Save editable…")
                .on(|_, tx| {
                    tx.save_file(
                        rune::FileDialogOptions::default().filter("Annotation project", &["ssxe"]),
                        |s: &mut AppState, result, _| match result {
                            Ok(Some(path)) => {
                                if let Some(a) = &mut s.editor.annotation {
                                    a.save_editable(path);
                                }
                            }
                            Err(error) => s.notify(
                                NoticeKind::Error,
                                format!("Could not choose an editable project destination: {error}"),
                            ),
                            Ok(None) => {}
                        },
                    )
                })
                .build(),
        )
        .child(
            Btn::new("annotation-save", "Export PNG…")
                .primary()
                .disabled(a.export_dialog_open || a.save_path.is_some())
                .on(|s, tx| {
                    let consent = crate::rune_uploads::capture_consent(s);
                    let Some(a) = &mut s.editor.annotation else {
                        return;
                    };
                    if a.export_dialog_open || a.save_path.is_some() {
                        return;
                    }
                    a.export_dialog_open = true;
                    tx.save_file(
                        rune::FileDialogOptions::default().filter("PNG", &["png"]),
                        move |s: &mut AppState, result, _| {
                            let Some(a) = &mut s.editor.annotation else {
                                return;
                            };
                            a.export_dialog_open = false;
                            match result {
                                Ok(Some(path)) if a.queue(Command::Accept) => {
                                    a.save_path = Some(path);
                                    a.export_consent = consent;
                                }
                                Err(e) => a.message = e.to_string(),
                                _ => {}
                            }
                        },
                    )
                })
                .build(),
        );
    let mut tools = row()
        .key("annotation-tools")
        .role("toolbar")
        .label("Annotation tools")
        .gap(2.0)
        .padding(5.0)
        .center_y();
    for tool in a::Tool::ALL {
        if matches!(tool, a::Tool::Line | a::Tool::Pixelate) {
            continue;
        }
        let on = a.active == tool;
        let mut b = Btn::icon_only(
            format!("annotation-{tool:?}"),
            tool_name(tool),
            tool_icon(tool),
        )
        .checked(on)
        .on(move |s, _| {
            if let Some(a) = &mut s.editor.annotation {
                a.send(Command::Tool(tool));
            }
        });
        if on {
            b = b.variant(theme::Variant::Neutral);
        }
        tools = tools.child(b.build());
    }
    let label = theme::field_shell(
        Some(theme::glyph(&icons::TEXT, 14.0, c(theme::T3))),
        theme::input("annotation-label", "Label text", &a.text, |s| {
            &mut s.editor.annotation.as_mut().unwrap().text
        })
        .on_input_change(|s: &mut AppState, _| {
            if let Some(a) = &mut s.editor.annotation {
                a.send(Command::Label(a.text.text.clone()));
            }
        }),
    )
    .w(240.0);
    let dock = row()
        .w_full()
        .px(24.0)
        .gap(12.0)
        .center_y()
        .child(
            theme::floating(tools.radius(9.0))
                .scroll_x()
                .min_w(0.0)
                .grow(1.0),
        )
        .child(label);
    let canvas = el()
        .key("annotation-canvas")
        .role("group")
        .label("Annotation canvas. Arrow keys position the active tool; Enter starts or finishes placement.")
        .focusable(true)
        .on_key(|s: &mut AppState, event, _| s.editor.annotation.as_mut().is_some_and(|a| a.key(event)))
        .grow(1.0)
        .min_h(100.0)
        .w_full()
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(color(0x121316))
        .native_surface(&a.surface, rune::SurfaceFit::Fit)
        .surface_unscaled(a.geometry.density == 1.0)
        .on_layout_tx(|s: &mut AppState, r, tx| {
            if let Some(a) = &mut s.editor.annotation {
                a.device_scale = tx.scale();
                let size = (
                    (r[2] * a.device_scale).round().max(1.0) as u32,
                    (r[3] * a.device_scale).round().max(1.0) as u32,
                );
                if a.viewport != size {
                    a.viewport = size;
                    a.send(Command::Viewport(size.0, size.1));
                }
            }
        })
        .on_wheel(|s: &mut AppState, event, tx| {
            let Some(a) = &mut s.editor.annotation else { return false };
            if !a.actual_size {
                return false;
            }
            let scale = tx.scale();
            let (dx, dy) = if event.mods.shift && event.dx == 0.0 {
                (event.dy, 0.0)
            } else {
                (event.dx, event.dy)
            };
            a.send(Command::Pan(-dx * scale, -dy * scale));
            true
        })
        .on_drag(|s: &mut AppState, d, tx| {
            if let Some(a) = &mut s.editor.annotation {
                let p = a.image_point(d.x, d.y, (d.w, d.h));
                a.cursor = p;
                let mods = tx.mods();
                let m = a::Modifiers {
                    ctrl: mods.cmd,
                    shift: mods.shift,
                    alt: mods.alt,
                };
                let command = match d.phase {
                    rune::Phase::Down => Command::Down(p, m),
                    rune::Phase::Move => Command::Move(p, m),
                    rune::Phase::Up => Command::Up(p, m),
                };
                if a.queue(command) { a.anchor = !matches!(d.phase, rune::Phase::Up); }
            }
        });
    let mut page = col()
        .grow(1.0)
        .min_h(0.0)
        .child(bar)
        .child(dock)
        .child(canvas_and_presets(s, a))
        .child(theme::small("Editable projects and recovery retain original pixels, including cropped or covered areas. Export PNG for flattened sharing; export does not save editable work.").px(24.0).pt(8.0))
        .child(row().px(24.0).gap(8.0).center_y()
            .child(Btn::new("annotation-select-next", "Select next annotation")
                .on(send(|| Command::CycleSelection(false))).build())
            .child(Btn::new("annotation-select-previous", "Select previous annotation")
                .on(send(|| Command::CycleSelection(true))).build())
            .child(theme::small("Tab to canvas. Arrows move selection or placement; Shift moves 10 px. Enter sets start/end; Home resets placement.")))
        .child(col().grow(1.0).min_h(0.0).px(24.0).pt(14.0).pb(18.0).child(canvas));
    if !a.message.is_empty() {
        page = page.child(theme::small(a.message.clone()).px(24.0).pb(14.0));
    }
    if a.recovery_failed && a.dirty() {
        page = page.child(
            row().px(24.0).pb(12.0).child(
                Btn::new(
                    "annotation-discard",
                    if a.confirm_discard {
                        "Confirm discard and close"
                    } else {
                        "Discard unsaved edits…"
                    },
                )
                .on(|s, _| {
                    let Some(a) = s.editor.annotation.as_mut() else {
                        return;
                    };
                    if a.confirm_discard && !a.checkpoint_pending {
                        a.saved_revision = a.revision;
                        if s.editor.close() {
                            s.go(crate::rune_ui::Page::Library);
                        }
                    } else {
                        a.confirm_discard = true;
                    }
                })
                .build(),
            ),
        );
    }
    page
}
/// The steps a preset can be built from in the editor.
fn preset_steps() -> [(&'static str, &'static str, fn(&Annotation) -> Effect); 5] {
    [
        ("border", "Border", |_| Effect::Border { width: 8, color: [255, 255, 255, 255] }),
        ("rounded", "Rounded corners", |_| Effect::RoundedCorners { radius: 12.0 }),
        ("shadow", "Shadow", |_| Effect::DropShadow { params: fx::ShadowParams::default() }),
        ("grayscale", "Grayscale", |_| Effect::Grayscale),
        ("text", "Text watermark", |a| {
            let text = a.watermark_text.text.trim();
            Effect::TextWatermark(fx::TextWatermark {
                text: if text.is_empty() { "©".into() } else { text.into() },
                ..fx::TextWatermark::default()
            })
        }),
    ]
}
fn effect_names(effects: &[Effect]) -> String {
    if effects.is_empty() {
        return "No effects yet".into();
    }
    effects
        .iter()
        .enumerate()
        .map(|(i, e)| format!("{}. {}", i + 1, e.label()))
        .collect::<Vec<_>>()
        .join("  ·  ")
}
/// Canvas growth, smart padding and effect presets (apply, build, delete).
fn canvas_and_presets(s: &AppState, a: &Annotation) -> El {
    let auto = s.preferences.annotation_auto_expand;
    let mut line = row()
        .key("annotation-canvas-tools")
        .px(24.0)
        .pt(8.0)
        .gap(8.0)
        .center_y()
        .child(theme::switch_line(
            "annotation-auto-expand",
            "Grow canvas past edges",
            auto,
            |s, _| {
                s.preferences.annotation_auto_expand = !s.preferences.annotation_auto_expand;
                if !s.save_preferences() {
                    return;
                }
                let on = s.preferences.annotation_auto_expand;
                if let Some(a) = &mut s.editor.annotation {
                    a.sync_auto_expand(on);
                }
            },
        ))
        .child(
            Btn::new("annotation-smart-padding", "Smart padding")
                .ghost()
                .on(send(|| Command::SmartPadding(24)))
                .build(),
        )
        .child(theme::small("Presets"));
    for (i, preset) in s.preferences.effect_presets.iter().enumerate() {
        let name = preset.name.clone();
        line = line
            .child(
                Btn::new(format!("annotation-preset-{i}"), name.clone())
                    .ghost()
                    .icon(&icons::EFFECTS)
                    .on(move |s, _| {
                        let preset = s.preferences.effect_presets.get(i).cloned();
                        if let (Some(a), Some(p)) = (&mut s.editor.annotation, preset) {
                            a.send(Command::Preset(p));
                        }
                    })
                    .build(),
            )
            .child(
                Btn::icon_only(
                    format!("annotation-preset-delete-{i}"),
                    format!("Delete preset {name}"),
                    &icons::CLOSE,
                )
                .on(move |s, _| {
                    if i < s.preferences.effect_presets.len() {
                        s.preferences.effect_presets.remove(i);
                        s.save_preferences();
                    }
                })
                .build(),
            );
    }
    line = line.child(
        Btn::new(
            "annotation-preset-new",
            if a.presets_open { "Close preset builder" } else { "New preset…" },
        )
        .ghost()
        .on(|s, _| {
            if let Some(a) = &mut s.editor.annotation {
                a.presets_open = !a.presets_open;
            }
        })
        .build(),
    );
    let mut out = col().child(line.scroll_x().min_w(0.0));
    if !a.presets_open {
        return out;
    }
    let mut add = row().gap(6.0).center_y().child(theme::small("Add"));
    for (key, title, make) in preset_steps() {
        add = add.child(
            Btn::new(format!("annotation-preset-add-{key}"), title)
                .ghost()
                .on(move |s, _| {
                    if let Some(a) = &mut s.editor.annotation {
                        let e = make(a);
                        a.draft.push(e);
                    }
                })
                .build(),
        );
    }
    add = add.child(
        Btn::new("annotation-preset-add-logo", "Logo watermark…")
            .ghost()
            .on(|_, tx| {
                tx.open_file(
                    rune::FileDialogOptions::default()
                        .filter("Images", &["png", "jpg", "jpeg", "webp", "bmp"]),
                    |s: &mut AppState, result, _| match result {
                        Ok(Some(path)) => {
                            if let Some(a) = &mut s.editor.annotation {
                                a.draft.push(Effect::ImageWatermark(fx::ImageWatermark {
                                    path: path.to_string_lossy().into_owned(),
                                    ..fx::ImageWatermark::default()
                                }));
                            }
                        }
                        Err(e) => s.notify(NoticeKind::Error, format!("Could not choose a logo: {e}")),
                        Ok(None) => {}
                    },
                )
            })
            .build(),
    );
    let name = theme::field_shell(
        None,
        theme::input("annotation-preset-name", "Preset name", &a.preset_name, |s| {
            &mut s.editor.annotation.as_mut().unwrap().preset_name
        }),
    )
    .w(180.0);
    let watermark = theme::field_shell(
        None,
        theme::input("annotation-watermark-text", "Watermark text", &a.watermark_text, |s| {
            &mut s.editor.annotation.as_mut().unwrap().watermark_text
        }),
    )
    .w(200.0);
    let can_save = !a.draft.is_empty() && !a.preset_name.text.trim().is_empty();
    let actions = row()
        .gap(8.0)
        .center_y()
        .child(name)
        .child(watermark)
        .child(theme::small(effect_names(&a.draft)).min_w(0.0))
        .child(theme::spacer())
        .child(
            Btn::new("annotation-preset-undo-step", "Remove last")
                .ghost()
                .disabled(a.draft.is_empty())
                .on(|s, _| {
                    if let Some(a) = &mut s.editor.annotation {
                        a.draft.pop();
                    }
                })
                .build(),
        )
        .child(
            Btn::new("annotation-preset-try", "Apply to image")
                .ghost()
                .disabled(a.draft.is_empty())
                .on(|s, _| {
                    if let Some(a) = &mut s.editor.annotation {
                        let preset = EffectPreset::new(a.preset_name.text.trim(), a.draft.clone());
                        a.send(Command::Preset(preset));
                    }
                })
                .build(),
        )
        .child(
            Btn::new("annotation-preset-save", "Save preset")
                .primary()
                .disabled(!can_save)
                .on(|s, _| {
                    let Some(a) = &mut s.editor.annotation else { return };
                    let name = a.preset_name.text.trim().to_owned();
                    if name.is_empty() || a.draft.is_empty() {
                        return;
                    }
                    let preset = EffectPreset::new(name.clone(), std::mem::take(&mut a.draft));
                    a.presets_open = false;
                    let presets = &mut s.preferences.effect_presets;
                    match presets.iter_mut().find(|p| p.name.eq_ignore_ascii_case(&name)) {
                        Some(existing) => *existing = preset,
                        None => presets.push(preset),
                    }
                    s.save_preferences();
                })
                .build(),
        );
    out = out.child(
        col()
            .key("annotation-preset-builder")
            .role("group")
            .label("Effect preset builder")
            .px(24.0)
            .pt(8.0)
            .gap(6.0)
            .child(add.scroll_x().min_w(0.0))
            .child(actions),
    );
    out
}
pub fn flush_save(s: &mut AppState) {
    if let Some((path, frame, consent)) =
        s.editor.annotation.as_mut().and_then(Annotation::take_save)
    {
        s.job(move || {
            toolkit::utilities::save_image(&path, &frame)
                .map(|_| JobResult::Saved(path, consent))
                .map_err(|e| format!("{e:#}"))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn settle_checkpoints(a: &mut Annotation) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !a.checkpoints.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "Checkpoint worker did not reply"
            );
            a.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    #[test]
    fn native_size_preview_maps_device_pixels_to_image_pixels() {
        let frame = toolkit::effects::solid_frame(32, 24, [255; 4]);
        let mut a = Annotation::new(Source::Image(frame), std::sync::Arc::new(|| {})).unwrap();
        a.viewport = (800, 600);
        a.device_scale = 2.0;
        a.geometry = Geometry {
            raster: (400.0, 200.0),
            offset: (12.0, 20.0),
            scale: 1.0,
            density: 1.0,
            ..Geometry::default()
        };
        assert_eq!(
            a.image_point(110.0, 120.0, (400.0, 300.0)),
            a::PointF::new(32.0, 60.0)
        );
    }

    #[test]
    fn leaving_requires_current_durable_editable_revision_and_exports_do_not_clean_it() {
        let dir = tempfile::tempdir().unwrap();
        let recovery = dir.path().join("recovery.ssxe");
        let frame = toolkit::effects::solid_frame(32, 24, [255; 4]);
        let mut a = Annotation::with_recovery(
            Actor::new(Source::Image(frame)),
            std::sync::Arc::new(|| {}),
            recovery.clone(),
            0,
        )
        .unwrap();
        assert!(a.dirty());
        assert!(!a.prepare_to_leave());
        settle_checkpoints(&mut a);
        assert!(a.prepare_to_leave());
        assert!(toolkit::annotation::project::load(&recovery).is_ok());
        a.send(Command::Rotate);
        assert!(
            !a.prepare_to_leave(),
            "An older recovery cannot cover a later edit"
        );
        settle_checkpoints(&mut a);
        let project = dir.path().join("saved.ssxe");
        a.save_editable(project.clone());
        settle_checkpoints(&mut a);
        assert!(!a.dirty());
        a.send(Command::Accept);
        assert!(
            a.dirty(),
            "Flattened export must not mark editable work saved"
        );
        a.save_editable(project.clone());
        settle_checkpoints(&mut a);
        assert!(
            a.dirty(),
            "A failed no-clobber save must not clean editable work"
        );
        assert!(toolkit::annotation::project::load(&project).is_ok());
        // Failed recovery also leaves the dirty session open for retry or Save elsewhere.
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"existing").unwrap();
        a.set_recovery_path(blocked.join("recovery.ssxe"));
        assert!(!a.prepare_to_leave());
        settle_checkpoints(&mut a);
        assert!(!a.prepare_to_leave());
        assert!(a.dirty());
    }
}
