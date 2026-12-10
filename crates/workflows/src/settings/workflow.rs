//! The user-configurable description of a workflow (ShareX "task settings").
//!
//! These are *data only*; [`crate::workflow::Engine`] gives them meaning. Step lists are
//! executed **in the order written**, which lets users express things ShareX cannot (for
//! example uploading before copying the image), but [`crate::settings::Settings::validate`]
//! warns about orderings that cannot work (such as `delete_local_file` before `upload`).

use serde::{Deserialize, Serialize};

use std::path::PathBuf;

use super::destinations::DestinationOverride;
use super::model::{CaptureSettings, General, ImageFormatKind};
use crate::workflow::CaptureTarget;

/// What starts a workflow and how it can be addressed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trigger {
    /// Global hotkey, e.g. `"Ctrl+PrintScreen"` (see [`super::Hotkey`] for the syntax).
    pub hotkey: Option<String>,
    /// Name for `ssx run <name>` and the shell-extension shims.
    pub cli_name: Option<String>,
}

/// Where a workflow gets its content from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// Interactive region selection (overlay).
    CaptureRegion,
    /// The whole virtual desktop.
    CaptureFullscreen,
    /// The monitor under the cursor.
    CaptureMonitor,
    /// The active window.
    CaptureWindow,
    /// Repeat the previously selected region without showing the overlay.
    CaptureLastRegion,
    /// Record the screen to a video file; the hotkey toggles start/stop.
    RecordScreen,
    /// Record the screen to an animated GIF; the hotkey toggles start/stop.
    RecordGif,
    /// Existing files handed in by the caller (CLI, shell menu, drag and drop).
    Files,
    /// Whatever is on the clipboard (image, text or file list).
    Clipboard,
}

impl InputKind {
    /// `true` for inputs that produce a still image.
    pub const fn is_still_capture(self) -> bool {
        self.capture_target().is_some()
    }

    /// The screenshot target, if this workflow takes a still capture.
    pub const fn capture_target(self) -> Option<CaptureTarget> {
        match self {
            Self::CaptureRegion => Some(CaptureTarget::Region),
            Self::CaptureFullscreen => Some(CaptureTarget::Fullscreen),
            Self::CaptureMonitor => Some(CaptureTarget::Monitor),
            Self::CaptureWindow => Some(CaptureTarget::Window),
            Self::CaptureLastRegion => Some(CaptureTarget::LastRegion),
            Self::RecordScreen | Self::RecordGif | Self::Files | Self::Clipboard => None,
        }
    }

    /// `true` for inputs that produce a video file.
    pub const fn is_recording(self) -> bool {
        matches!(self, Self::RecordScreen | Self::RecordGif)
    }
}

/// A task run on the captured content before/while it is uploaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterCapture {
    /// Open the image editor; the edited result replaces the capture. Cancelling the editor
    /// cancels the whole workflow (nothing is saved or uploaded), like ShareX.
    OpenEditor,
    /// Put the image on the clipboard.
    CopyImageToClipboard,
    /// Save into the configured save folder using the filename pattern.
    SaveToFile,
    /// Ask where to save. Needs a UI; the engine delegates to the
    /// [`SaveDialog`](crate::workflow::SaveDialog) service. Cancelling the dialog skips only
    /// this step.
    SaveAsDialog,
    /// Show the image in an always-on-top window.
    PinToScreen,
    /// Recognise text and copy it to the clipboard.
    Ocr,
    /// Upload using the resolved image / video / file destination.
    Upload,
    /// Delete the local file this workflow created. Only runs after a *confirmed* upload.
    DeleteLocalFile,
    /// Apply the effect preset named by [`Workflow::effect_preset`] (looked up in
    /// [`crate::settings::Settings::effect_presets`]) to the image. Put it after capture and
    /// before save/copy/upload so they all get the processed image. A failure stops the item,
    /// so an image is never uploaded without its watermark.
    ApplyEffects,
}

/// A task run after a successful upload, working on the resulting URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterUpload {
    /// Copy the current URL (the shortened one after `shorten_url`).
    CopyUrl,
    /// Copy the shortened URL, shortening first if `shorten_url` has not run. Does not change
    /// which URL later steps see.
    CopyShortUrl,
    /// Copy `template` expanded per item (one line per item) with the same variables as
    /// `run_command` (`{url}`, `{short_url}`, `{deletion_url}`, `{file_name}`, ...), e.g.
    /// `![{file_name}]({url})`. Items for which a used variable has no value are left out.
    /// See [`crate::workflow::COPY_TEXT_PRESETS`].
    CopyText {
        /// Text template; `{{` and `}}` for literal braces.
        template: String,
    },
    /// Open the current URL in the default browser.
    OpenUrl,
    /// Shorten the URL; later steps see the short URL as *the* URL.
    ShortenUrl,
    /// Show a QR code for the current URL.
    ShowQrCode,
    /// Show a desktop notification with the result.
    ShowNotification,
    /// Run a program. **No shell is involved**: `program` is executed directly and each entry
    /// of `args` is one argument, with `{path}`, `{url}`, `{file_name}`, `{short_url}`,
    /// `{thumbnail_url}` and `{deletion_url}` substituted inside that argument only.
    RunCommand {
        /// Executable to run (looked up on `PATH` if it has no directory part).
        program: String,
        /// Argument templates.
        #[serde(default)]
        args: Vec<String>,
    },
}

/// Per-workflow replacements for global [`General`] and [`CaptureSettings`] values (ShareX
/// "override task settings"). `None` means "use the global setting". Resolved once per run,
/// in the same place as [`DestinationOverride`], by [`Workflow::effective_general`] and
/// [`Workflow::effective_capture`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkflowOverrides {
    /// Replaces `general.image_format`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_format: Option<ImageFormatKind>,
    /// Replaces `general.image_quality` (1-100).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_quality: Option<u8>,
    /// Replaces `general.save_dir`. Type subfolders and the dated folder still apply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub save_dir: Option<PathBuf>,
    /// Replaces `general.file_name_pattern`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_name_pattern: Option<String>,
    /// Replaces `capture.show_cursor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_cursor: Option<bool>,
    /// Replaces `capture.delay_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u32>,
}

impl WorkflowOverrides {
    /// `true` if nothing is overridden (the table is then not written).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// One user-visible pipeline: input → after-capture tasks → upload → after-upload tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workflow {
    /// Stable identifier (`[a-z0-9._-]+`), used by IPC and history. Never shown.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Hotkey / CLI trigger.
    pub trigger: Trigger,
    /// Content source.
    pub input: InputKind,
    /// Tasks before/around upload, in order.
    pub after_capture: Vec<AfterCapture>,
    /// Per-workflow destination overrides.
    pub destination: DestinationOverride,
    /// Per-workflow format, naming and capture overrides. Omitted from the file when empty,
    /// so settings written before this existed load and save unchanged.
    #[serde(skip_serializing_if = "WorkflowOverrides::is_empty")]
    pub overrides: WorkflowOverrides,
    /// Tasks after a successful upload, in order.
    pub after_upload: Vec<AfterUpload>,
    /// Name of the effect preset the `apply_effects` step runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect_preset: Option<String>,
}

impl Default for Workflow {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            trigger: Trigger::default(),
            input: InputKind::CaptureRegion,
            after_capture: Vec::new(),
            destination: DestinationOverride::default(),
            overrides: WorkflowOverrides::default(),
            after_upload: Vec::new(),
            effect_preset: None,
        }
    }
}

impl Workflow {
    /// `true` if the workflow contains an upload step.
    pub fn uploads(&self) -> bool {
        self.after_capture.contains(&AfterCapture::Upload)
    }

    /// `global` with this workflow's [`WorkflowOverrides`] applied. An empty override string
    /// or path counts as unset.
    pub fn effective_general(&self, global: &General) -> General {
        let o = &self.overrides;
        let mut g = global.clone();
        if let Some(f) = o.image_format {
            g.image_format = f;
        }
        if let Some(q) = o.image_quality {
            g.image_quality = q;
        }
        if let Some(d) = o.save_dir.as_ref().filter(|d| !d.as_os_str().is_empty()) {
            g.save_dir = Some(d.clone());
        }
        if let Some(p) = o.file_name_pattern.as_ref().filter(|p| !p.trim().is_empty()) {
            g.file_name_pattern.clone_from(p);
        }
        g
    }

    /// `global` with this workflow's capture overrides applied.
    pub fn effective_capture(&self, global: &CaptureSettings) -> CaptureSettings {
        let o = &self.overrides;
        CaptureSettings {
            show_cursor: o.show_cursor.unwrap_or(global.show_cursor),
            delay_ms: o.delay_ms.unwrap_or(global.delay_ms),
            ..*global
        }
    }
}

/// The workflows shipped with ssx. Hotkeys mirror ShareX's defaults where the key exists on
/// every platform.
pub fn builtin_workflows() -> Vec<Workflow> {
    use AfterCapture as C;
    use AfterUpload as U;
    let notify_copy = vec![U::CopyUrl, U::ShowNotification];
    let wf = |id: &str,
              name: &str,
              hotkey: Option<&str>,
              cli: &str,
              input: InputKind,
              after_capture: Vec<AfterCapture>,
              after_upload: Vec<AfterUpload>| Workflow {
        id: id.to_owned(),
        name: name.to_owned(),
        trigger: Trigger { hotkey: hotkey.map(str::to_owned), cli_name: Some(cli.to_owned()) },
        input,
        after_capture,
        destination: DestinationOverride::default(),
        overrides: WorkflowOverrides::default(),
        after_upload,
        effect_preset: None,
    };
    vec![
        wf(
            "capture-region",
            "Capture region, save, copy and upload",
            Some("Ctrl+PrintScreen"),
            "region",
            InputKind::CaptureRegion,
            vec![C::SaveToFile, C::CopyImageToClipboard, C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "capture-region-edit",
            "Capture region, edit, save and upload",
            Some("Ctrl+Shift+PrintScreen"),
            "region-edit",
            InputKind::CaptureRegion,
            vec![C::OpenEditor, C::SaveToFile, C::CopyImageToClipboard, C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "capture-fullscreen",
            "Capture screen, save and copy",
            Some("PrintScreen"),
            "screen",
            InputKind::CaptureFullscreen,
            vec![C::SaveToFile, C::CopyImageToClipboard],
            vec![U::ShowNotification],
        ),
        wf(
            "capture-window",
            "Capture active window, save and upload",
            Some("Alt+PrintScreen"),
            "window",
            InputKind::CaptureWindow,
            vec![C::SaveToFile, C::CopyImageToClipboard, C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "capture-monitor",
            "Capture active monitor, save and copy",
            None,
            "monitor",
            InputKind::CaptureMonitor,
            vec![C::SaveToFile, C::CopyImageToClipboard],
            vec![U::ShowNotification],
        ),
        wf(
            "capture-last-region",
            "Repeat last region, save and upload",
            None,
            "last-region",
            InputKind::CaptureLastRegion,
            vec![C::SaveToFile, C::CopyImageToClipboard, C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "record-screen",
            "Record screen and upload",
            Some("Shift+PrintScreen"),
            "record",
            InputKind::RecordScreen,
            vec![C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "record-gif",
            "Record GIF and upload",
            Some("Ctrl+Shift+Alt+PrintScreen"),
            "record-gif",
            InputKind::RecordGif,
            vec![C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "upload-files",
            "Upload files",
            None,
            "upload",
            InputKind::Files,
            vec![C::Upload],
            notify_copy.clone(),
        ),
        wf(
            "upload-clipboard",
            "Upload clipboard contents",
            None,
            "upload-clipboard",
            InputKind::Clipboard,
            vec![C::Upload],
            notify_copy,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_ids_and_cli_names_are_unique() {
        let wfs = builtin_workflows();
        let mut ids: Vec<_> = wfs.iter().map(|w| w.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), wfs.len());
        let mut cli: Vec<_> = wfs.iter().filter_map(|w| w.trigger.cli_name.as_deref()).collect();
        cli.sort_unstable();
        cli.dedup();
        assert_eq!(cli.len(), wfs.len());
    }

    #[test]
    fn overrides_fall_back_to_global() {
        let global = General::default();
        let cap = CaptureSettings { show_cursor: true, delay_ms: 500, ..CaptureSettings::default() };
        let w = Workflow::default();
        assert_eq!(w.effective_general(&global), global);
        assert_eq!(w.effective_capture(&cap), cap);

        let w = Workflow {
            overrides: WorkflowOverrides {
                image_format: Some(ImageFormatKind::Jpg),
                image_quality: Some(70),
                save_dir: Some(PathBuf::from("/shots")),
                file_name_pattern: Some("bug_%y".into()),
                show_cursor: Some(false),
                delay_ms: Some(0),
            },
            ..Workflow::default()
        };
        let g = w.effective_general(&global);
        assert_eq!(g.image_format, ImageFormatKind::Jpg);
        assert_eq!(g.image_quality, 70);
        assert_eq!(g.save_dir, Some(PathBuf::from("/shots")));
        assert_eq!(g.file_name_pattern, "bug_%y");
        assert_eq!(g.folder_pattern, global.folder_pattern, "untouched keys stay global");
        let c = w.effective_capture(&cap);
        assert!(!c.show_cursor);
        assert_eq!(c.delay_ms, 0);
        assert_eq!(c.hdr, cap.hdr);
    }

    #[test]
    fn empty_override_strings_count_as_unset() {
        let w = Workflow {
            overrides: WorkflowOverrides {
                save_dir: Some(PathBuf::new()),
                file_name_pattern: Some("  ".into()),
                ..WorkflowOverrides::default()
            },
            ..Workflow::default()
        };
        let g = w.effective_general(&General::default());
        assert_eq!(g, General::default());
    }

    #[test]
    fn overrides_round_trip_and_stay_out_of_old_files() {
        let plain = toml::to_string(&Workflow::default()).unwrap();
        assert!(!plain.contains("overrides"), "{plain}");
        let src = "id = \"a\"\n[overrides]\nimage_format = \"webp\"\ndelay_ms = 250\n";
        let w: Workflow = toml::from_str(src).unwrap();
        assert_eq!(w.overrides.image_format, Some(ImageFormatKind::Webp));
        assert_eq!(w.overrides.delay_ms, Some(250));
        assert_eq!(w.overrides.image_quality, None);
        let back: Workflow = toml::from_str(&toml::to_string(&w).unwrap()).unwrap();
        assert_eq!(back, w);
    }

    #[test]
    fn input_classification() {
        for (target, wire_name) in [
            (CaptureTarget::Region, "region"),
            (CaptureTarget::Fullscreen, "fullscreen"),
            (CaptureTarget::Monitor, "monitor"),
            (CaptureTarget::Window, "window"),
            (CaptureTarget::LastRegion, "last_region"),
        ] {
            let input = InputKind::from(target);
            assert!(input.is_still_capture());
            assert_eq!(input.capture_target(), Some(target));
            assert_eq!(serde_json::to_value(target).unwrap(), wire_name);
        }
        for input in [
            InputKind::Files,
            InputKind::Clipboard,
            InputKind::RecordScreen,
            InputKind::RecordGif,
        ] {
            assert!(!input.is_still_capture());
        }
        assert!(InputKind::RecordGif.is_recording());
        assert!(!InputKind::Clipboard.is_recording());
    }
}
