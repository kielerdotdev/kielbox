//! `ShareX` setup -> Kielbox settings, uploaders, secrets and history.
//!
//! Mapping is pure: it reads the parsed `ShareX` files and the current Kielbox state and
//! produces the new settings plus the files, secrets and history rows to write. Nothing is
//! written here (see [`super::apply`]).

use std::{
    collections::{BTreeSet, HashSet},
    fmt::Write as _,
    path::{Path, PathBuf},
};

use serde_json::Value;
use upload::sxcu::CustomUploader;
use workflows::{
    history::{EntryKind, History, NewEntry, Query},
    settings::{
        AfterCapture, AfterUpload, DestinationOverride, Hotkey, ImageFormatKind, InputKind,
        KEYRING_PREFIX, Settings, Severity, Trigger, Workflow, WorkflowOverrides,
    },
};

use super::{
    keys,
    model::{HotkeySetting, S3Settings, TaskSettings, UploadersConfig, enum_name, flag_names},
    read::Source,
    report::{Area, Outcome, Report},
};
use crate::upload::sxcu_files::{sanitize_name, sxcu_dir};

/// Choices that change what an import does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// When a `ShareX` hotkey is already bound to a Kielbox workflow, move it to the imported
    /// workflow (the other workflow keeps working without a hotkey). Off: the imported
    /// workflow is added without that hotkey.
    pub take_over_hotkeys: bool,
    /// Import `History.json` / `History.db` entries.
    pub history: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            take_over_hotkeys: false,
            history: true,
        }
    }
}

/// A custom uploader to import as `<config>/uploaders/<name>.sxcu`.
#[derive(Clone)]
pub(crate) struct PlannedSxcu {
    pub name: String,
    pub json: String,
}

/// A secret to store in the OS credential store under `key`.
#[derive(Clone)]
pub(crate) struct PlannedSecret {
    pub key: String,
    pub value: String,
    /// For an uploader imported earlier: written only if the store does not already have
    /// it (an earlier import could not store it), and not counted as a change.
    pub refresh: bool,
}

/// The result of mapping.
pub(crate) struct Planned {
    pub settings: Settings,
    pub sxcu: Vec<PlannedSxcu>,
    pub secrets: Vec<PlannedSecret>,
    pub history: Vec<NewEntry>,
}

/// Default `ShareX` task settings, used when `ApplicationConfig.json` is missing them.
const SHAREX_DEFAULT_AFTER_CAPTURE: &str =
    "CopyImageToClipboard, SaveImageToFile, UploadImageToHost";
const SHAREX_DEFAULT_AFTER_UPLOAD: &str = "CopyURLToClipboard";

struct Ctx<'a> {
    settings: Settings,
    config_dir: &'a Path,
    uploaders: Option<&'a UploadersConfig>,
    /// Kielbox name per `CustomUploadersList` index (`None`: not importable).
    custom: Vec<Option<String>>,
    s3: Option<String>,
    sxcu: Vec<PlannedSxcu>,
    secrets: Vec<PlannedSecret>,
    report: &'a mut Report,
}

pub(crate) fn map(
    source: &Source,
    base: &Settings,
    config_dir: &Path,
    history: Option<&History>,
    options: Options,
    report: &mut Report,
) -> Planned {
    let mut cx = Ctx {
        settings: base.clone(),
        config_dir,
        uploaders: source.uploaders.as_ref(),
        custom: Vec::new(),
        s3: None,
        sxcu: Vec::new(),
        secrets: Vec::new(),
        report,
    };
    map_custom_uploaders(&mut cx);
    map_s3(&mut cx);
    map_imgur(&mut cx);

    let default_ts = source
        .app
        .as_ref()
        .and_then(|a| a.default_task_settings.clone());
    if default_ts.is_none() {
        cx.report.push(
            Area::Settings,
            Outcome::Warning,
            "default task settings",
            "not found in ApplicationConfig.json; ShareX's defaults are assumed for hotkeys that use them",
        );
    }
    let default_ts = default_ts.unwrap_or_default();
    map_global(&mut cx, source, &default_ts);
    map_hotkeys(&mut cx, source, &default_ts, options);
    validate(&mut cx);

    let history_rows = if options.history {
        map_history(source, history, cx.report)
    } else {
        if !source.history.is_empty() {
            cx.report
                .push(Area::History, Outcome::Skipped, "history", "not requested");
        }
        Vec::new()
    };
    Planned {
        settings: cx.settings,
        sxcu: cx.sxcu,
        secrets: cx.secrets,
        history: history_rows,
    }
}

// ---- uploaders ---------------------------------------------------------------------------

/// The canonical `.sxcu` form without credential-bearing maps, for "same uploader?" checks.
/// Imported files have their credentials replaced by keyring references, so those maps
/// never compare equal.
fn sxcu_identity(def: &CustomUploader) -> Value {
    let mut v: Value = serde_json::from_str(&def.to_json_string()).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut v {
        for k in ["Headers", "Parameters", "Arguments", "Version"] {
            map.remove(k);
        }
    }
    v
}

fn map_custom_uploaders(cx: &mut Ctx<'_>) {
    let Some(list) = cx.uploaders.and_then(|u| u.custom_uploaders_list.clone()) else {
        return;
    };
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (i, item) in list.iter().enumerate() {
        let shown = item
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let subject = if shown.is_empty() {
            format!("custom uploader #{}", i + 1)
        } else {
            format!("custom uploader {shown:?}")
        };
        let def = match CustomUploader::from_json_str(&item.to_string()) {
            Ok(d) => d,
            Err(e) => {
                cx.report.push(
                    Area::Uploaders,
                    Outcome::Skipped,
                    subject,
                    format!("not a valid custom uploader: {e}"),
                );
                cx.custom.push(None);
                continue;
            }
        };
        let check = def.check();
        if !check.errors.is_empty() {
            cx.report.push(
                Area::Uploaders,
                Outcome::Skipped,
                subject,
                check.errors.join("; "),
            );
            cx.custom.push(None);
            continue;
        }
        let base_name = sanitize_name(&format!(
            "sharex-{}",
            if def.name.trim().is_empty() {
                format!("custom-{}", i + 1)
            } else {
                def.name.clone()
            }
        ));
        let identity = sxcu_identity(&def);
        let mut chosen = None;
        for n in 1..=50 {
            let name = if n == 1 {
                base_name.clone()
            } else {
                format!("{base_name}-{n}")
            };
            if taken.contains(&name) || cx.settings.uploaders.contains_key(&name) {
                continue;
            }
            let path = sxcu_dir(cx.config_dir).join(format!("{name}.sxcu"));
            if let Ok(text) = std::fs::read_to_string(&path) {
                if CustomUploader::from_json_str(&text).is_ok_and(|d| sxcu_identity(&d) == identity)
                {
                    chosen = Some((name, false));
                    break;
                }
            } else {
                chosen = Some((name, true));
                break;
            }
        }
        let Some((name, new)) = chosen else {
            cx.report.push(
                Area::Uploaders,
                Outcome::Skipped,
                subject,
                "too many uploaders with this name",
            );
            cx.custom.push(None);
            continue;
        };
        taken.insert(name.clone());
        if new {
            let mut detail = format!("imported as {name} (uploaders/{name}.sxcu)");
            for w in &check.warnings {
                detail.push_str("; ");
                detail.push_str(w);
            }
            cx.report
                .push(Area::Uploaders, Outcome::Mapped, subject, detail);
            cx.report
                .change(format!("+ uploaders/{name}.sxcu ({})", def.display_name()));
            cx.sxcu.push(PlannedSxcu {
                name: name.clone(),
                json: def.to_json_string(),
            });
        } else {
            cx.report.push(
                Area::Uploaders,
                Outcome::Unchanged,
                subject,
                format!("already imported as {name}"),
            );
        }
        cx.custom.push(Some(name));
    }
}

/// Adds `[uploaders.<base>]` (or `<base>-N` if a different table has that name). `build`
/// gets the final name, so secret references can include it. Returns the name and whether
/// it is new.
fn add_table(
    cx: &mut Ctx<'_>,
    base: &str,
    build: impl Fn(&str) -> toml::Table,
) -> Option<(String, bool)> {
    for n in 1..=50 {
        let name = if n == 1 {
            base.to_owned()
        } else {
            format!("{base}-{n}")
        };
        let table = build(&name);
        match cx.settings.uploaders.get(&name) {
            Some(existing) if *existing == table => return Some((name, false)),
            Some(_) => {}
            None if sxcu_dir(cx.config_dir)
                .join(format!("{name}.sxcu"))
                .exists() => {}
            None => {
                cx.settings.uploaders.insert(name.clone(), table);
                return Some((name, true));
            }
        }
    }
    None
}

fn secret_key(table: &str, field: &str) -> String {
    format!("{table}-{}", field.replace('_', "-"))
}

fn map_s3(cx: &mut Ctx<'_>) {
    let Some(s3) = cx.uploaders.and_then(|u| u.amazon_s3_settings.clone()) else {
        return;
    };
    let bucket = s3.bucket.clone().unwrap_or_default();
    if bucket.trim().is_empty() {
        if s3.access_key_id.as_deref().is_some_and(|k| !k.is_empty()) {
            cx.report.push(
                Area::Uploaders,
                Outcome::Skipped,
                "Amazon S3",
                "no bucket configured",
            );
        }
        return;
    }
    let mut notes = Vec::new();
    let build = |name: &str| s3_table(&s3, name, &mut Vec::new());
    let Some((name, new)) = add_table(cx, "sharex-s3", build) else {
        cx.report.push(
            Area::Uploaders,
            Outcome::Skipped,
            "Amazon S3",
            "too many uploaders with this name",
        );
        return;
    };
    s3_table(&s3, &name, &mut notes);
    if new {
        cx.report
            .change(format!("+ [uploaders.{name}] (s3, bucket {bucket})"));
        let mut detail = format!("imported as [uploaders.{name}]");
        for n in &notes {
            detail.push_str("; ");
            detail.push_str(n);
        }
        cx.report
            .push(Area::Uploaders, Outcome::Mapped, "Amazon S3", detail);
        for (field, value) in [
            ("access_key_id", s3.access_key_id.as_deref()),
            ("secret_access_key", s3.secret_access_key.as_deref()),
        ] {
            let key = secret_key(&name, field);
            match value.map(str::trim).filter(|v| !v.is_empty()) {
                Some(v) => {
                    cx.report.push(
                        Area::Secrets,
                        Outcome::Mapped,
                        format!("S3 {field}"),
                        format!("stored in the OS credential store as {key}"),
                    );
                    cx.secrets.push(PlannedSecret {
                        key,
                        value: v.to_owned(),
                        refresh: false,
                    });
                }
                None => cx.report.push(
                    Area::Secrets,
                    Outcome::Skipped,
                    format!("S3 {field}"),
                    format!("not available from ShareX (empty, or could not be decrypted); set it with `ssx uploaders secret set {key}`"),
                ),
            }
        }
    } else {
        cx.report.push(
            Area::Uploaders,
            Outcome::Unchanged,
            "Amazon S3",
            format!("already imported as [uploaders.{name}]"),
        );
        for (field, value) in [
            ("access_key_id", s3.access_key_id.as_deref()),
            ("secret_access_key", s3.secret_access_key.as_deref()),
        ] {
            if let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) {
                cx.secrets.push(PlannedSecret {
                    key: secret_key(&name, field),
                    value: v.to_owned(),
                    refresh: true,
                });
            }
        }
    }
    cx.s3 = Some(name);
}

fn s3_table(s3: &S3Settings, name: &str, notes: &mut Vec<String>) -> toml::Table {
    let mut t = toml::Table::new();
    let put = |t: &mut toml::Table, k: &str, v: &str| {
        t.insert(k.to_owned(), toml::Value::String(v.to_owned()));
    };
    put(&mut t, "type", "s3");
    put(
        &mut t,
        "bucket",
        s3.bucket.as_deref().unwrap_or_default().trim(),
    );
    let endpoint = s3
        .endpoint
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .trim_end_matches('/');
    let region = s3
        .region
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty());
    let host = endpoint.split_once("://").map_or(endpoint, |(_, h)| h);
    if endpoint.is_empty() || host.ends_with("amazonaws.com") {
        put(&mut t, "preset", "aws");
    } else {
        put(&mut t, "preset", "custom");
        let url = if endpoint.contains("://") {
            endpoint.to_owned()
        } else {
            format!("https://{endpoint}")
        };
        put(&mut t, "endpoint", &url);
    }
    if let Some(r) = region {
        put(&mut t, "region", r);
    }
    if s3.use_path_style == Some(true) {
        put(&mut t, "addressing", "path");
    }
    put(
        &mut t,
        "access_key_id",
        &format!("{KEYRING_PREFIX}{}", secret_key(name, "access_key_id")),
    );
    put(
        &mut t,
        "secret_access_key",
        &format!("{KEYRING_PREFIX}{}", secret_key(name, "secret_access_key")),
    );
    let prefix = s3
        .object_prefix
        .as_deref()
        .map(|p| p.trim().trim_matches('/'))
        .unwrap_or_default();
    if !prefix.is_empty() {
        put(&mut t, "key_template", &format!("{prefix}/{{filename}}"));
        if prefix.contains('%') {
            notes.push(format!(
                "object prefix {prefix:?} uses ShareX name codes; check them against Kielbox's"
            ));
        }
    }
    if s3.use_custom_cname == Some(true)
        && let Some(domain) = s3
            .custom_domain
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
    {
        let domain = domain.trim_end_matches('/');
        let base = if domain.contains("://") {
            domain.to_owned()
        } else {
            format!("https://{domain}")
        };
        if base.contains('$') || base.contains('%') {
            notes.push(
                "custom domain contains ShareX variables; public_url_template was not set".into(),
            );
        } else {
            put(&mut t, "public_url_template", &format!("{base}/{{key}}"));
        }
    }
    if let Some(class) = s3
        .storage_class
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("STANDARD"))
    {
        put(&mut t, "storage_class", class);
    }
    if s3.set_public_acl == Some(true) {
        put(&mut t, "acl", "public-read");
    }
    match s3.signed_payload {
        Some(true) => put(&mut t, "payload_signing", "hashed"),
        Some(false) => put(&mut t, "payload_signing", "unsigned"),
        None => {}
    }
    t
}

fn map_imgur(cx: &mut Ctx<'_>) {
    let Some(u) = cx.uploaders else { return };
    if u.imgur_account_type.is_none() {
        return;
    }
    let account = u.imgur_account_type.as_deref().unwrap_or("Anonymous");
    let mut detail = String::from(
        "not imported: ShareX uploads to Imgur with ShareX's own registered application, which \
         Kielbox must not reuse. Register a client ID at https://api.imgur.com/oauth2/addclient \
         and add [uploaders.imgur] with type = \"imgur\" and client_id",
    );
    if account.eq_ignore_ascii_case("User") {
        detail.push_str(
            "; the signed-in account's token belongs to ShareX's application and is not copied",
        );
    }
    if u.imgur_upload_selected_album == Some(true)
        && let Some(id) = u
            .imgur_selected_album
            .as_ref()
            .and_then(|a| a.get("id"))
            .and_then(Value::as_str)
    {
        let _ = write!(detail, "; album = {id:?}");
    }
    cx.report
        .push(Area::Uploaders, Outcome::Skipped, "Imgur", detail);
}

// ---- destinations ------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Image,
    Text,
    File,
    Shortener,
}

impl Slot {
    fn key(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Text => "text",
            Self::File => "file",
            Self::Shortener => "url_shortener",
        }
    }
}

/// Kielbox uploader name for a `ShareX` destination, or why there is none.
fn resolve(
    cx: &Ctx<'_>,
    ts: &TaskSettings,
    slot: Slot,
    custom_override: Option<i64>,
) -> Result<String, String> {
    let custom = |sel: Option<i64>| -> Result<String, String> {
        let idx = custom_override
            .or(sel)
            .ok_or("no custom uploader is selected")?;
        usize::try_from(idx)
            .ok()
            .and_then(|i| cx.custom.get(i).cloned())
            .flatten()
            .ok_or_else(|| {
                format!(
                    "the selected custom uploader (#{}) was not imported",
                    idx + 1
                )
            })
    };
    let u = cx.uploaders;
    let file_dest = |v: Option<&Value>| -> Result<String, String> {
        match enum_name(v).as_deref() {
            None => Err("no file destination is set".into()),
            Some("AmazonS3") => cx
                .s3
                .clone()
                .ok_or_else(|| "Amazon S3 was not imported".into()),
            Some("CustomFileUploader") => custom(u.and_then(|u| u.custom_file_uploader_selected)),
            Some(other) => Err(format!("{other} has no Kielbox uploader")),
        }
    };
    match slot {
        Slot::Image => match enum_name(ts.image_destination.as_ref())
            .as_deref()
            .unwrap_or("Imgur")
        {
            "FileUploader" => file_dest(ts.image_file_destination.as_ref()),
            "CustomImageUploader" => custom(u.and_then(|u| u.custom_image_uploader_selected)),
            "Imgur" => Err("Imgur was not imported".into()),
            other => Err(format!("{other} has no Kielbox uploader")),
        },
        Slot::Text => match enum_name(ts.text_destination.as_ref()).as_deref() {
            None => Err("no text destination is set".into()),
            Some("FileUploader") => file_dest(ts.text_file_destination.as_ref()),
            Some("CustomTextUploader") => custom(u.and_then(|u| u.custom_text_uploader_selected)),
            Some(other) => Err(format!("{other} has no Kielbox uploader")),
        },
        Slot::File => file_dest(ts.file_destination.as_ref()),
        Slot::Shortener => match enum_name(ts.url_shortener_destination.as_ref()).as_deref() {
            None => Err("no URL shortener is set".into()),
            Some("ISGD") => Ok("is.gd".into()),
            Some("VGD") => Ok("v.gd".into()),
            Some("TINYURL") => Ok("tinyurl".into()),
            Some("CustomURLShortener") => custom(u.and_then(|u| u.custom_url_shortener_selected)),
            Some(other) => Err(format!("{other} has no Kielbox shortener")),
        },
    }
}

fn global_slot(settings: &mut Settings, slot: Slot) -> &mut Option<String> {
    let d = &mut settings.destinations;
    match slot {
        Slot::Image => &mut d.image,
        Slot::Text => &mut d.text,
        Slot::File => &mut d.file,
        Slot::Shortener => &mut d.url_shortener,
    }
}

fn override_slot(o: &mut DestinationOverride, slot: Slot) -> &mut Option<String> {
    match slot {
        Slot::Image => &mut o.image,
        Slot::Text => &mut o.text,
        Slot::File => &mut o.file,
        Slot::Shortener => &mut o.url_shortener,
    }
}

const SLOTS: [Slot; 4] = [Slot::Image, Slot::Text, Slot::File, Slot::Shortener];

fn show(v: Option<&str>) -> String {
    v.map_or_else(|| "(unset)".to_owned(), |s| format!("{s:?}"))
}

fn set_global<T: PartialEq + std::fmt::Debug>(
    report: &mut Report,
    path: &str,
    slot: &mut T,
    value: T,
) {
    if *slot != value {
        report.change(format!("~ {path}: {slot:?} -> {value:?}"));
        *slot = value;
    }
}

// ---- global settings ---------------------------------------------------------------------

fn image_format(name: &str) -> Option<ImageFormatKind> {
    match name.to_ascii_uppercase().as_str() {
        "PNG" => Some(ImageFormatKind::Png),
        "JPEG" | "JPG" => Some(ImageFormatKind::Jpg),
        _ => None,
    }
}

fn notifications_on(ts: &TaskSettings) -> Option<bool> {
    let p = ts
        .general_settings
        .as_ref()?
        .pop_up_notification
        .as_deref()?;
    Some(!p.eq_ignore_ascii_case("None"))
}

fn delay_ms(seconds: f64) -> Option<u32> {
    (seconds.is_finite() && (0.0..=600.0).contains(&seconds))
        .then(|| (seconds * 1000.0).round() as u32)
}

fn map_global(cx: &mut Ctx<'_>, source: &Source, ts: &TaskSettings) {
    for slot in SLOTS {
        match resolve(cx, ts, slot, None) {
            Ok(name) => {
                let path = format!("destinations.{}", slot.key());
                let current = global_slot(&mut cx.settings, slot).clone();
                if current.as_deref() == Some(name.as_str()) {
                    cx.report
                        .push(Area::Settings, Outcome::Unchanged, path, name);
                } else {
                    cx.report.change(format!(
                        "~ {path}: {} -> {name:?}",
                        show(current.as_deref())
                    ));
                    cx.report
                        .push(Area::Settings, Outcome::Mapped, path, name.clone());
                    *global_slot(&mut cx.settings, slot) = Some(name);
                }
            }
            Err(why) => cx.report.push(
                Area::Settings,
                Outcome::Skipped,
                format!("default {} destination", slot.key().replace('_', " ")),
                format!(
                    "{why}; Kielbox keeps {}",
                    show(global_slot(&mut cx.settings, slot).as_deref())
                ),
            ),
        }
    }
    let report = &mut *cx.report;
    let s = &mut cx.settings;
    if let Some(app) = &source.app {
        if app.use_custom_screenshots_path == Some(true)
            && let Some(dir) = app
                .custom_screenshots_path
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
        {
            let dir = PathBuf::from(dir);
            if !dir.is_dir() {
                report.push(
                    Area::Settings,
                    Outcome::Warning,
                    "screenshots folder",
                    format!("{} does not exist on this machine", dir.display()),
                );
            }
            set_global(
                report,
                "general.save_dir",
                &mut s.general.save_dir,
                Some(dir),
            );
        }
        if let Some(p) = app.save_image_sub_folder_pattern.as_deref() {
            set_global(
                report,
                "general.folder_pattern",
                &mut s.general.folder_pattern,
                p.trim().to_owned(),
            );
        }
    }
    if let Some(p) = ts
        .upload_settings
        .as_ref()
        .and_then(|u| u.name_format_pattern.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        set_global(
            report,
            "general.file_name_pattern",
            &mut s.general.file_name_pattern,
            p.to_owned(),
        );
    }
    if let Some(img) = &ts.image_settings {
        if let Some(f) = img.image_format.as_deref() {
            match image_format(f) {
                Some(k) => set_global(
                    report,
                    "general.image_format",
                    &mut s.general.image_format,
                    k,
                ),
                None => report.push(
                    Area::Settings,
                    Outcome::Skipped,
                    "image format",
                    format!("{f} is not supported; Kielbox saves PNG, JPEG or WebP"),
                ),
            }
        }
        if let Some(q) = img
            .image_jpeg_quality
            .and_then(|q| u8::try_from(q.clamp(1, 100)).ok())
        {
            set_global(
                report,
                "general.image_quality",
                &mut s.general.image_quality,
                q,
            );
        }
    }
    if let Some(cap) = &ts.capture_settings {
        if let Some(c) = cap.show_cursor {
            set_global(report, "capture.show_cursor", &mut s.capture.show_cursor, c);
        }
        if let Some(d) = cap.screenshot_delay.and_then(delay_ms) {
            set_global(report, "capture.delay_ms", &mut s.capture.delay_ms, d);
        }
    }
    if let Some(on) = notifications_on(ts) {
        set_global(
            report,
            "general.show_notifications",
            &mut s.general.show_notifications,
            on,
        );
    }
}

// ---- hotkeys -----------------------------------------------------------------------------

/// Kielbox input and a label for a `ShareX` `HotkeyType`, or why it is not supported.
fn job(name: &str) -> Result<(InputKind, &'static str, Option<&'static str>), &'static str> {
    use InputKind as I;
    Ok(match name {
        "RectangleRegion" | "RectangleLight" | "RectangleTransparent" | "CustomRegion" => {
            (I::CaptureRegion, "Capture region", None)
        }
        "PrintScreen" => (I::CaptureFullscreen, "Capture screen", None),
        "ActiveWindow" => (I::CaptureWindow, "Capture active window", None),
        "ActiveMonitor" => (I::CaptureMonitor, "Capture active monitor", None),
        "LastRegion" => (I::CaptureLastRegion, "Capture last region", None),
        "ScreenRecorder" | "StartScreenRecorder" => (I::RecordScreen, "Record screen", None),
        "ScreenRecorderActiveWindow" | "ScreenRecorderCustomRegion" => (
            I::RecordScreen,
            "Record screen",
            Some("the recording area is chosen when recording starts, not fixed in advance"),
        ),
        "ScreenRecorderGIF" | "StartScreenRecorderGIF" => (I::RecordGif, "Record GIF", None),
        "ScreenRecorderGIFActiveWindow" | "ScreenRecorderGIFCustomRegion" => (
            I::RecordGif,
            "Record GIF",
            Some("the recording area is chosen when recording starts, not fixed in advance"),
        ),
        "ClipboardUpload" | "ClipboardUploadWithContentViewer" => {
            (I::Clipboard, "Upload clipboard", None)
        }
        "ScrollingCapture" => {
            return Err(
                "scrolling capture is a Kielbox desktop action (Capture page or command palette), not a workflow",
            );
        }
        "FileUpload" | "FolderUpload" | "DragDropUpload" => {
            return Err(
                "Kielbox uploads files from the command line and the file manager's Send To menu, not from a hotkey",
            );
        }
        "ColorPicker" | "ScreenColorPicker" | "Ruler" => {
            return Err("screen tools are Kielbox desktop actions, not workflows");
        }
        "StopScreenRecording" | "PauseScreenRecording" | "AbortScreenRecording" => {
            return Err(
                "Kielbox recording hotkeys toggle recording; there is no separate stop hotkey",
            );
        }
        _ => return Err("this ShareX task has no Kielbox equivalent"),
    })
}

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    out.chars()
        .take(48)
        .collect::<String>()
        .trim_end_matches('-')
        .to_owned()
}

fn after_capture(names: &[String], input: InputKind, notes: &mut Vec<String>) -> Vec<AfterCapture> {
    use AfterCapture as C;
    let mut set = HashSet::new();
    for n in names {
        let step = match n.as_str() {
            "AnnotateImage" => Some(C::OpenEditor),
            "CopyImageToClipboard" => Some(C::CopyImageToClipboard),
            "PinToScreen" => Some(C::PinToScreen),
            "SaveImageToFile" => Some(C::SaveToFile),
            "SaveImageToFileWithDialog" => Some(C::SaveAsDialog),
            "DoOCR" => Some(C::Ocr),
            "UploadImageToHost" => Some(C::Upload),
            "DeleteFile" => Some(C::DeleteLocalFile),
            "AddImageEffects" => {
                notes.push("image effects are not converted (add an effect preset and an apply_effects step)".into());
                None
            }
            other => {
                notes.push(format!("after-capture task {other} has no Kielbox step"));
                None
            }
        };
        if let Some(s) = step {
            set.insert(s);
        }
    }
    let order = [
        C::OpenEditor,
        C::SaveToFile,
        C::SaveAsDialog,
        C::CopyImageToClipboard,
        C::PinToScreen,
        C::Ocr,
        C::Upload,
        C::DeleteLocalFile,
    ];
    let mut steps: Vec<_> = order.into_iter().filter(|s| set.contains(s)).collect();
    if input.is_recording() || input == InputKind::Clipboard {
        let before = steps.len();
        steps.retain(|s| {
            matches!(s, C::Upload | C::DeleteLocalFile)
                || (input == InputKind::Clipboard && *s == C::SaveToFile)
        });
        if steps.len() != before {
            notes.push("image-only after-capture tasks were left out for this input".into());
        }
        if input == InputKind::Clipboard && !steps.contains(&C::Upload) {
            steps.push(C::Upload);
        }
    }
    steps
}

fn after_upload(names: &[String], notify: bool, notes: &mut Vec<String>) -> Vec<AfterUpload> {
    use AfterUpload as U;
    let has = |n: &str| names.iter().any(|x| x == n);
    let mut steps = Vec::new();
    if has("UseURLShortener") {
        steps.push(U::ShortenUrl);
    }
    if has("CopyURLToClipboard") {
        steps.push(U::CopyUrl);
    }
    if has("OpenURL") {
        steps.push(U::OpenUrl);
    }
    if has("ShowQRCode") {
        steps.push(U::ShowQrCode);
    }
    for n in names {
        if !matches!(
            n.as_str(),
            "UseURLShortener" | "CopyURLToClipboard" | "OpenURL" | "ShowQRCode"
        ) {
            notes.push(format!("after-upload task {n} has no Kielbox step"));
        }
    }
    if notify {
        steps.push(U::ShowNotification);
    }
    steps
}

fn pick<'a, T>(
    use_default: Option<bool>,
    own: Option<&'a T>,
    default: Option<&'a T>,
) -> Option<&'a T> {
    if use_default == Some(false) {
        own
    } else {
        default
    }
}

fn hotkey_holder(
    settings: &Settings,
    hotkey: &Hotkey,
    except: Option<usize>,
) -> Option<(Option<usize>, String)> {
    for (i, w) in settings.workflows.iter().enumerate() {
        if Some(i) != except
            && w.trigger
                .hotkey
                .as_deref()
                .and_then(|h| h.parse::<Hotkey>().ok())
                .as_ref()
                == Some(hotkey)
        {
            return Some((Some(i), format!("workflow {:?}", w.name)));
        }
    }
    settings
        .hotkeys
        .entries()
        .find(|(_, h)| h.parse::<Hotkey>().ok().as_ref() == Some(hotkey))
        .map(|(name, _)| (None, format!("the {name} hotkey")))
}

fn map_hotkeys(cx: &mut Ctx<'_>, source: &Source, def: &TaskSettings, options: Options) {
    let Some(list) = source.hotkeys.as_ref().and_then(|h| h.hotkeys.as_ref()) else {
        return;
    };
    let mut used_ids: HashSet<String> =
        cx.settings.workflows.iter().map(|w| w.id.clone()).collect();
    for (i, raw) in list.iter().enumerate() {
        let Ok(setting) = serde_json::from_value::<HotkeySetting>(raw.clone()) else {
            cx.report.push(
                Area::Hotkeys,
                Outcome::Skipped,
                format!("hotkey #{}", i + 1),
                "not understood",
            );
            continue;
        };
        let ts = setting.task_settings.unwrap_or_default();
        let job_name = enum_name(ts.job.as_ref()).unwrap_or_else(|| "None".into());
        let description = ts.description.clone().filter(|d| !d.trim().is_empty());
        let info = setting.hotkey_info.unwrap_or_default();
        let hotkey = keys::convert(info.hotkey.as_ref(), info.win == Some(true));
        let hk_text = match &hotkey {
            Ok(Some(h)) => h.clone(),
            Ok(None) => "no hotkey".into(),
            Err(_) => "unsupported hotkey".into(),
        };
        let subject = format!(
            "{} ({hk_text})",
            description.as_deref().unwrap_or(&job_name)
        );
        if job_name == "None" {
            cx.report.push(
                Area::Hotkeys,
                Outcome::Skipped,
                subject,
                "no task is assigned",
            );
            continue;
        }
        let (input, label, job_note) = match job(&job_name) {
            Ok(j) => j,
            Err(why) => {
                cx.report.push(
                    Area::Hotkeys,
                    Outcome::Skipped,
                    subject,
                    format!("{job_name}: {why}"),
                );
                continue;
            }
        };
        let mut notes: Vec<String> = job_note.map(str::to_owned).into_iter().collect();
        let hotkey = match hotkey {
            Ok(h) => h,
            Err(why) => {
                notes.push(format!("imported without a hotkey: {why}"));
                None
            }
        };

        // Task settings: the hotkey's own section where it does not use the default.
        let ac_names = pick(
            ts.use_default_after_capture_job,
            ts.after_capture_job.as_ref(),
            def.after_capture_job.as_ref(),
        )
        .cloned()
        .unwrap_or_else(|| Value::String(SHAREX_DEFAULT_AFTER_CAPTURE.into()));
        let au_names = pick(
            ts.use_default_after_upload_job,
            ts.after_upload_job.as_ref(),
            def.after_upload_job.as_ref(),
        )
        .cloned()
        .unwrap_or_else(|| Value::String(SHAREX_DEFAULT_AFTER_UPLOAD.into()));
        let ac_names = flag_names(Some(&ac_names)).unwrap_or_else(|e| {
            notes.push(format!("after-capture tasks: {e}"));
            Vec::new()
        });
        let au_names = flag_names(Some(&au_names)).unwrap_or_else(|e| {
            notes.push(format!("after-upload tasks: {e}"));
            Vec::new()
        });
        let steps = after_capture(&ac_names, input, &mut notes);
        let general_ts = if ts.use_default_general_settings == Some(false) {
            &ts
        } else {
            def
        };
        let notify = notifications_on(general_ts).unwrap_or(true);
        let uploads = steps.contains(&AfterCapture::Upload);
        let upload_steps = if uploads {
            after_upload(&au_names, notify, &mut notes)
        } else {
            Vec::new()
        };

        let mut overrides = WorkflowOverrides::default();
        if ts.use_default_image_settings == Some(false)
            && let Some(img) = &ts.image_settings
        {
            overrides.image_format = img.image_format.as_deref().and_then(image_format);
            if overrides.image_format == Some(ImageFormatKind::Jpg) {
                overrides.image_quality = img
                    .image_jpeg_quality
                    .and_then(|q| u8::try_from(q.clamp(1, 100)).ok());
            }
        }
        if ts.use_default_capture_settings == Some(false)
            && let Some(cap) = &ts.capture_settings
        {
            overrides.show_cursor = cap.show_cursor;
            overrides.delay_ms = cap.screenshot_delay.and_then(delay_ms);
        }
        if ts.use_default_upload_settings == Some(false) {
            overrides.file_name_pattern = ts
                .upload_settings
                .as_ref()
                .and_then(|u| u.name_format_pattern.clone())
                .filter(|p| !p.trim().is_empty());
        }
        if ts.override_screenshots_folder == Some(true) {
            overrides.save_dir = ts
                .screenshots_folder
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .map(PathBuf::from);
        }
        if ts.use_default_actions == Some(false)
            && ts.external_programs.as_ref().is_some_and(|p| !p.is_empty())
        {
            notes.push("ShareX actions (external programs) are not converted; add run_command steps if needed".into());
        }
        if ts.override_ftp == Some(true) {
            notes.push("the FTP account override is not supported".into());
        }

        let mut destination = DestinationOverride::default();
        let custom_override = (ts.override_custom_uploader == Some(true))
            .then_some(ts.custom_uploader_index)
            .flatten();
        if uploads && (ts.use_default_destinations == Some(false) || custom_override.is_some()) {
            let dest_ts = if ts.use_default_destinations == Some(false) {
                &ts
            } else {
                def
            };
            for slot in SLOTS {
                match resolve(cx, dest_ts, slot, custom_override) {
                    Ok(name)
                        if global_slot(&mut cx.settings, slot).as_deref()
                            != Some(name.as_str()) =>
                    {
                        *override_slot(&mut destination, slot) = Some(name);
                    }
                    Err(why) if slot == Slot::Image && input.is_still_capture() => {
                        notes.push(format!(
                            "image destination: {why}; the Kielbox default is used"
                        ));
                    }
                    Ok(_) | Err(_) => {}
                }
            }
        }

        let mut base_slug = slug(description.as_deref().unwrap_or(&job_name));
        if base_slug.is_empty() {
            base_slug = slug(&job_name);
        }
        let base_id = format!(
            "sharex-{}",
            if base_slug.is_empty() {
                "hotkey"
            } else {
                &base_slug
            }
        );
        let name = description
            .clone()
            .unwrap_or_else(|| format!("{label} (from ShareX)"));
        let candidate = Workflow {
            id: String::new(),
            name,
            trigger: Trigger {
                hotkey: hotkey.clone(),
                cli_name: None,
            },
            input,
            after_capture: steps,
            destination,
            overrides,
            after_upload: upload_steps,
            effect_preset: None,
        };
        let detail_notes = |extra: &str, notes: &[String]| {
            let mut d = extra.to_owned();
            for n in notes {
                d.push_str("; ");
                d.push_str(n);
            }
            d
        };

        // Already imported? Same workflow apart from its id (and possibly its hotkey).
        let same = |w: &Workflow| {
            Workflow {
                id: String::new(),
                trigger: Trigger {
                    hotkey: None,
                    ..w.trigger.clone()
                },
                ..w.clone()
            } == Workflow {
                trigger: Trigger {
                    hotkey: None,
                    ..candidate.trigger.clone()
                },
                ..candidate.clone()
            }
        };
        let existing = cx.settings.workflows.iter().position(same);
        let parsed = hotkey.as_deref().and_then(|h| h.parse::<Hotkey>().ok());
        let index = match existing {
            Some(idx)
                if cx.settings.workflows[idx]
                    .trigger
                    .hotkey
                    .as_deref()
                    .and_then(|h| h.parse::<Hotkey>().ok())
                    == parsed =>
            {
                let id = cx.settings.workflows[idx].id.clone();
                cx.report.push(
                    Area::Hotkeys,
                    Outcome::Unchanged,
                    subject,
                    detail_notes(&format!("already imported as workflow {id}"), &notes),
                );
                continue;
            }
            Some(idx) => idx,
            None => {
                let mut id = base_id.clone();
                let mut n = 2;
                while used_ids.contains(&id) {
                    id = format!("{base_id}-{n}");
                    n += 1;
                }
                used_ids.insert(id.clone());
                let mut w = candidate.clone();
                w.id = id;
                w.trigger.hotkey = None;
                cx.settings.workflows.push(w);
                cx.settings.workflows.len() - 1
            }
        };
        let id = cx.settings.workflows[index].id.clone();
        let was_new = existing.is_none();

        // Bind the hotkey unless something else holds it.
        let mut bound = None;
        if let Some(hk) = &parsed {
            match hotkey_holder(&cx.settings, hk, Some(index)) {
                None => bound = Some(hk.to_string()),
                Some((Some(other), who)) if options.take_over_hotkeys => {
                    let other_id = cx.settings.workflows[other].id.clone();
                    cx.settings.workflows[other].trigger.hotkey = None;
                    cx.report.change(format!(
                        "~ workflow {other_id}: hotkey {hk} removed (taken over by {id})"
                    ));
                    notes.push(format!("{hk} was taken over from {who}"));
                    bound = Some(hk.to_string());
                }
                Some((_, who)) => notes.push(format!(
                    "imported without its hotkey: {hk} is already used by {who}{}",
                    if options.take_over_hotkeys {
                        ""
                    } else {
                        " (use --take-hotkeys to move it)"
                    }
                )),
            }
        }
        cx.settings.workflows[index]
            .trigger
            .hotkey
            .clone_from(&bound);
        let w = &cx.settings.workflows[index];
        let summary = format!(
            "{}input {:?}, steps {:?}{}",
            if was_new {
                format!("workflow {id}: ")
            } else {
                format!("existing workflow {id}: ")
            },
            w.input,
            w.after_capture,
            if w.after_upload.is_empty() {
                String::new()
            } else {
                format!(", after upload {:?}", w.after_upload)
            }
        );
        if was_new {
            cx.report.change(format!(
                "+ workflow {id} {:?}{}",
                w.name,
                bound
                    .as_ref()
                    .map(|h| format!(" [{h}]"))
                    .unwrap_or_default()
            ));
        } else if let Some(h) = &bound {
            cx.report.change(format!("~ workflow {id}: hotkey -> {h}"));
        }
        let outcome = if notes.is_empty() {
            Outcome::Mapped
        } else {
            Outcome::Warning
        };
        if !was_new && bound.is_none() {
            cx.report.push(
                Area::Hotkeys,
                Outcome::Unchanged,
                subject,
                detail_notes(&format!("already imported as workflow {id}"), &notes),
            );
        } else {
            cx.report.push(
                Area::Hotkeys,
                outcome,
                subject,
                detail_notes(&summary, &notes),
            );
        }
    }
}

/// Runs Kielbox's validator on the result. Errors make the plan unusable (apply refuses);
/// warnings are passed on.
fn validate(cx: &mut Ctx<'_>) {
    for issue in cx.settings.validate() {
        let imported = issue.path.starts_with("destinations")
            || issue.path.starts_with("general")
            || issue.path.starts_with("capture")
            || issue.path.starts_with("uploaders.sharex")
            || workflow_index(&issue.path)
                .and_then(|i| cx.settings.workflows.get(i))
                .is_some_and(|w| w.id.starts_with("sharex-"));
        if issue.severity == Severity::Error {
            cx.report.push(
                Area::Settings,
                Outcome::Skipped,
                issue.path.clone(),
                format!("cannot be saved: {}", issue.message),
            );
        } else if imported && !issue.message.contains("has no [uploaders.") {
            cx.report.push(
                Area::Settings,
                Outcome::Warning,
                issue.path.clone(),
                issue.message.clone(),
            );
        }
    }
}

fn workflow_index(path: &str) -> Option<usize> {
    path.strip_prefix("workflows[")?
        .split(']')
        .next()?
        .parse()
        .ok()
}

// ---- history -----------------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses the date formats `Newtonsoft` writes: ISO 8601 with optional fraction and offset
/// (`2024-03-01T10:15:30.1234567+01:00`, `...Z`, or no offset = local time, read as UTC), and
/// the old `/Date(ms)/`. Returns Unix milliseconds and whether the offset was missing.
pub(crate) fn parse_datetime(s: &str) -> Option<(i64, bool)> {
    let s = s.trim();
    if let Some(inner) = s.strip_prefix("/Date(").and_then(|r| r.strip_suffix(")/")) {
        let digits: String = inner
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        return digits.parse().ok().map(|ms| (ms, false));
    }
    let b = s.as_bytes();
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (
        num(0..4)?,
        num(5..7)?,
        num(8..10)?,
        num(11..13)?,
        num(14..16)?,
        num(17..19)?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    let mut ms = 0;
    if let Some(frac) = rest.strip_prefix('.') {
        let digits: String = frac.chars().take_while(char::is_ascii_digit).collect();
        rest = &frac[digits.len()..];
        let padded = format!("{digits:0<3}");
        ms = padded[..3].parse::<i64>().ok()?;
    }
    let (offset_min, missing) = match rest {
        "" => (0, true),
        "Z" | "z" => (0, false),
        o if o.len() == 6 && matches!(&o[..1], "+" | "-") && &o[3..4] == ":" => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            (
                sign * (o[1..3].parse::<i64>().ok()? * 60 + o[4..6].parse::<i64>().ok()?),
                false,
            )
        }
        _ => return None,
    };
    let secs = days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset_min * 60;
    Some((secs * 1000 + ms, missing))
}

const VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "webm", "mkv", "avi", "mov", "wmv"];

fn map_history(source: &Source, history: Option<&History>, report: &mut Report) -> Vec<NewEntry> {
    if source.history.is_empty() {
        return Vec::new();
    }
    let Some(history) = history else {
        report.push(
            Area::History,
            Outcome::Skipped,
            "history",
            "Kielbox's history database is not available (history disabled?)",
        );
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen: HashSet<(i64, Option<String>, Option<String>)> = HashSet::new();
    let (mut duplicates, mut bad_dates, mut local_times, mut empty) =
        (0usize, 0usize, 0usize, 0usize);
    for item in &source.history {
        let blank = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let path = blank(&item.file_path);
        let url = blank(&item.url);
        if path.is_none() && url.is_none() {
            empty += 1;
            continue;
        }
        let Some((created_at, local)) = item.date_time.as_deref().and_then(parse_datetime) else {
            bad_dates += 1;
            continue;
        };
        local_times += usize::from(local);
        let key = (created_at, path.clone(), url.clone());
        if !seen.insert(key) {
            duplicates += 1;
            continue;
        }
        let exists = history
            .list(&Query {
                since: Some(created_at),
                until: Some(created_at + 1),
                limit: 1000,
                ..Query::default()
            })
            .map(|rows| {
                rows.iter().any(|e| {
                    e.local_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        == path
                        && e.upload_url == url
                })
            })
            .is_ok_and(|found| found);
        if exists {
            duplicates += 1;
            continue;
        }
        let ext = path
            .as_deref()
            .and_then(|p| p.rsplit(['/', '\\']).next())
            .and_then(|f| f.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase());
        let kind = match item.kind.as_deref().unwrap_or("File") {
            "Image" => EntryKind::Image,
            "Text" => EntryKind::Text,
            "URL" | "Url" => EntryKind::Url,
            _ if ext
                .as_deref()
                .is_some_and(|e| VIDEO_EXTENSIONS.contains(&e)) =>
            {
                EntryKind::Video
            }
            _ => EntryKind::File,
        };
        let mut entry = NewEntry::new(kind);
        entry.created_at = created_at;
        entry.local_path = path.map(PathBuf::from);
        entry.upload_url = url;
        entry.thumbnail_url = blank(&item.thumbnail_url);
        entry.deletion_url = blank(&item.deletion_url);
        entry.uploader = blank(&item.host);
        entry.window_title = item.tag("WindowTitle").map(str::to_owned);
        entry.process_name = item.tag("ProcessName").map(str::to_owned);
        entry.note = Some(match blank(&item.shortened_url) {
            Some(short) => format!("Imported from ShareX; short URL {short}"),
            None => "Imported from ShareX".to_owned(),
        });
        out.push(entry);
    }
    if !out.is_empty() {
        report.change(format!("+ {} history entries", out.len()));
        report.push(
            Area::History,
            Outcome::Mapped,
            "history entries",
            format!("{} to add", out.len()),
        );
    }
    if duplicates > 0 {
        report.push(
            Area::History,
            Outcome::Unchanged,
            "history entries",
            format!("{duplicates} already in Kielbox's history"),
        );
    }
    if bad_dates > 0 {
        report.push(
            Area::History,
            Outcome::Skipped,
            "history entries",
            format!("{bad_dates} without a readable date"),
        );
    }
    if empty > 0 {
        report.push(
            Area::History,
            Outcome::Skipped,
            "history entries",
            format!("{empty} with neither a file nor a URL"),
        );
    }
    if local_times > 0 {
        report.push(
            Area::History,
            Outcome::Warning,
            "history dates",
            format!("{local_times} dates have no time zone and were read as UTC"),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_newtonsoft_dates() {
        assert_eq!(parse_datetime("1970-01-01T00:00:00Z"), Some((0, false)));
        assert_eq!(
            parse_datetime("1970-01-01T01:00:00+01:00"),
            Some((0, false))
        );
        assert_eq!(
            parse_datetime("2024-03-01T10:15:30.1234567+01:00"),
            Some((1_709_284_530_123, false))
        );
        assert_eq!(
            parse_datetime("2024-03-01T09:15:30.5"),
            Some((1_709_284_530_500, true))
        );
        assert_eq!(
            parse_datetime("/Date(1709284530123)/"),
            Some((1_709_284_530_123, false))
        );
        assert_eq!(parse_datetime("yesterday"), None);
        assert_eq!(parse_datetime("2024-13-01T00:00:00"), None);
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Capture region → Imgur!"), "capture-region-imgur");
        assert_eq!(slug("RectangleRegion"), "rectangleregion");
        assert_eq!(slug("***"), "");
    }
}
