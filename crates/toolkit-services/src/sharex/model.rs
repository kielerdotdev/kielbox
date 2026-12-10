//! The parts of `ShareX`'s settings files that the importer maps.
//!
//! These are Kielbox's own models of `ShareX`'s JSON (written from the file format, not from
//! `ShareX`'s source). They cover only the fields the importer uses; everything else in the
//! files is ignored. Every field is optional and read leniently: a value of an unexpected
//! type is treated as absent rather than failing the whole file, because a half-understood
//! import is more useful than none and the report says what was not mapped.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;

/// Deserializes `T` if the value has the right shape, else `None`.
fn lenient<'de, D: Deserializer<'de>, T: DeserializeOwned>(d: D) -> Result<Option<T>, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v).ok())
}

/// `ApplicationConfig.json`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ApplicationConfig {
    /// The task settings every hotkey falls back to.
    #[serde(rename = "DefaultTaskSettings", deserialize_with = "lenient")]
    pub default_task_settings: Option<TaskSettings>,
    /// Whether [`custom_screenshots_path`](Self::custom_screenshots_path) is used.
    #[serde(rename = "UseCustomScreenshotsPath", deserialize_with = "lenient")]
    pub use_custom_screenshots_path: Option<bool>,
    /// The screenshots folder chosen by the user.
    #[serde(rename = "CustomScreenshotsPath", deserialize_with = "lenient")]
    pub custom_screenshots_path: Option<String>,
    /// Dated sub-folder pattern, `%y-%mo` by default.
    #[serde(rename = "SaveImageSubFolderPattern", deserialize_with = "lenient")]
    pub save_image_sub_folder_pattern: Option<String>,
    /// `ShareX` version that wrote the file.
    #[serde(rename = "ApplicationVersion", deserialize_with = "lenient")]
    pub application_version: Option<String>,
}

/// `ShareX` "task settings": what a hotkey (or the default task) does.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
#[allow(missing_docs)]
pub struct TaskSettings {
    #[serde(rename = "Description", deserialize_with = "lenient")]
    pub description: Option<String>,
    /// `HotkeyType` name, e.g. `RectangleRegion`. Numbers are kept as numbers.
    #[serde(rename = "Job", deserialize_with = "lenient")]
    pub job: Option<Value>,
    #[serde(rename = "UseDefaultAfterCaptureJob", deserialize_with = "lenient")]
    pub use_default_after_capture_job: Option<bool>,
    /// Flags, e.g. `"CopyImageToClipboard, SaveImageToFile, UploadImageToHost"`.
    #[serde(rename = "AfterCaptureJob", deserialize_with = "lenient")]
    pub after_capture_job: Option<Value>,
    #[serde(rename = "UseDefaultAfterUploadJob", deserialize_with = "lenient")]
    pub use_default_after_upload_job: Option<bool>,
    #[serde(rename = "AfterUploadJob", deserialize_with = "lenient")]
    pub after_upload_job: Option<Value>,
    #[serde(rename = "UseDefaultDestinations", deserialize_with = "lenient")]
    pub use_default_destinations: Option<bool>,
    #[serde(rename = "ImageDestination", deserialize_with = "lenient")]
    pub image_destination: Option<Value>,
    #[serde(rename = "ImageFileDestination", deserialize_with = "lenient")]
    pub image_file_destination: Option<Value>,
    #[serde(rename = "TextDestination", deserialize_with = "lenient")]
    pub text_destination: Option<Value>,
    #[serde(rename = "TextFileDestination", deserialize_with = "lenient")]
    pub text_file_destination: Option<Value>,
    #[serde(rename = "FileDestination", deserialize_with = "lenient")]
    pub file_destination: Option<Value>,
    #[serde(rename = "URLShortenerDestination", deserialize_with = "lenient")]
    pub url_shortener_destination: Option<Value>,
    #[serde(rename = "URLSharingServiceDestination", deserialize_with = "lenient")]
    pub url_sharing_service_destination: Option<Value>,
    #[serde(rename = "OverrideCustomUploader", deserialize_with = "lenient")]
    pub override_custom_uploader: Option<bool>,
    #[serde(rename = "CustomUploaderIndex", deserialize_with = "lenient")]
    pub custom_uploader_index: Option<i64>,
    #[serde(rename = "OverrideFTP", deserialize_with = "lenient")]
    pub override_ftp: Option<bool>,
    #[serde(rename = "OverrideScreenshotsFolder", deserialize_with = "lenient")]
    pub override_screenshots_folder: Option<bool>,
    #[serde(rename = "ScreenshotsFolder", deserialize_with = "lenient")]
    pub screenshots_folder: Option<String>,
    #[serde(rename = "UseDefaultGeneralSettings", deserialize_with = "lenient")]
    pub use_default_general_settings: Option<bool>,
    #[serde(rename = "GeneralSettings", deserialize_with = "lenient")]
    pub general_settings: Option<TaskGeneral>,
    #[serde(rename = "UseDefaultImageSettings", deserialize_with = "lenient")]
    pub use_default_image_settings: Option<bool>,
    #[serde(rename = "ImageSettings", deserialize_with = "lenient")]
    pub image_settings: Option<TaskImage>,
    #[serde(rename = "UseDefaultCaptureSettings", deserialize_with = "lenient")]
    pub use_default_capture_settings: Option<bool>,
    #[serde(rename = "CaptureSettings", deserialize_with = "lenient")]
    pub capture_settings: Option<TaskCapture>,
    #[serde(rename = "UseDefaultUploadSettings", deserialize_with = "lenient")]
    pub use_default_upload_settings: Option<bool>,
    #[serde(rename = "UploadSettings", deserialize_with = "lenient")]
    pub upload_settings: Option<TaskUpload>,
    #[serde(rename = "UseDefaultActions", deserialize_with = "lenient")]
    pub use_default_actions: Option<bool>,
    #[serde(rename = "ExternalPrograms", deserialize_with = "lenient")]
    pub external_programs: Option<Vec<Value>>,
}

/// `TaskSettings.GeneralSettings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct TaskGeneral {
    /// `None`, `Toast`, `BalloonTip`, ...
    #[serde(rename = "PopUpNotification", deserialize_with = "lenient")]
    pub pop_up_notification: Option<String>,
}

/// `TaskSettings.ImageSettings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct TaskImage {
    /// `PNG`, `JPEG`, `GIF`, `BMP`, `TIFF`.
    #[serde(rename = "ImageFormat", deserialize_with = "lenient")]
    pub image_format: Option<String>,
    /// 0-100.
    #[serde(rename = "ImageJPEGQuality", deserialize_with = "lenient")]
    pub image_jpeg_quality: Option<i64>,
}

/// `TaskSettings.CaptureSettings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct TaskCapture {
    /// Draw the cursor into screenshots.
    #[serde(rename = "ShowCursor", deserialize_with = "lenient")]
    pub show_cursor: Option<bool>,
    /// Delay before capturing, in seconds (decimal).
    #[serde(rename = "ScreenshotDelay", deserialize_with = "lenient")]
    pub screenshot_delay: Option<f64>,
}

/// `TaskSettings.UploadSettings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct TaskUpload {
    /// File-name pattern, e.g. `%ra{10}`.
    #[serde(rename = "NameFormatPattern", deserialize_with = "lenient")]
    pub name_format_pattern: Option<String>,
}

/// `HotkeysConfig.json`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    /// One entry per configured hotkey. Kept as raw values so one odd entry does not hide
    /// the others.
    #[serde(rename = "Hotkeys", deserialize_with = "lenient")]
    pub hotkeys: Option<Vec<Value>>,
}

/// One element of `HotkeysConfig.Hotkeys`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HotkeySetting {
    /// The key combination.
    #[serde(rename = "HotkeyInfo", deserialize_with = "lenient")]
    pub hotkey_info: Option<HotkeyInfo>,
    /// What it does.
    #[serde(rename = "TaskSettings", deserialize_with = "lenient")]
    pub task_settings: Option<TaskSettings>,
}

/// `HotkeyInfo`: a .NET `Keys` value (string flags or number) plus the Windows-key flag.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HotkeyInfo {
    /// `"PrintScreen, Control"`, `"None"` or a number.
    #[serde(rename = "Hotkey", deserialize_with = "lenient")]
    pub hotkey: Option<Value>,
    /// Windows key held.
    #[serde(rename = "Win", deserialize_with = "lenient")]
    pub win: Option<bool>,
}

/// `UploadersConfig.json`.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
#[allow(missing_docs)]
pub struct UploadersConfig {
    /// `Anonymous` or `User`.
    #[serde(rename = "ImgurAccountType", deserialize_with = "lenient")]
    pub imgur_account_type: Option<String>,
    #[serde(rename = "ImgurThumbnailType", deserialize_with = "lenient")]
    pub imgur_thumbnail_type: Option<String>,
    #[serde(rename = "ImgurUploadSelectedAlbum", deserialize_with = "lenient")]
    pub imgur_upload_selected_album: Option<bool>,
    #[serde(rename = "ImgurSelectedAlbum", deserialize_with = "lenient")]
    pub imgur_selected_album: Option<Value>,
    #[serde(rename = "AmazonS3Settings", deserialize_with = "lenient")]
    pub amazon_s3_settings: Option<S3Settings>,
    /// Custom uploaders, each the same shape as a `.sxcu` file.
    #[serde(rename = "CustomUploadersList", deserialize_with = "lenient")]
    pub custom_uploaders_list: Option<Vec<Value>>,
    #[serde(rename = "CustomImageUploaderSelected", deserialize_with = "lenient")]
    pub custom_image_uploader_selected: Option<i64>,
    #[serde(rename = "CustomTextUploaderSelected", deserialize_with = "lenient")]
    pub custom_text_uploader_selected: Option<i64>,
    #[serde(rename = "CustomFileUploaderSelected", deserialize_with = "lenient")]
    pub custom_file_uploader_selected: Option<i64>,
    #[serde(rename = "CustomURLShortenerSelected", deserialize_with = "lenient")]
    pub custom_url_shortener_selected: Option<i64>,
}

/// `UploadersConfig.AmazonS3Settings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
#[allow(missing_docs)]
pub struct S3Settings {
    #[serde(rename = "AccessKeyID", deserialize_with = "lenient")]
    pub access_key_id: Option<String>,
    #[serde(rename = "SecretAccessKey", deserialize_with = "lenient")]
    pub secret_access_key: Option<String>,
    /// Host name, e.g. `s3.amazonaws.com` or `s3.eu-central-1.wasabisys.com`.
    #[serde(rename = "Endpoint", deserialize_with = "lenient")]
    pub endpoint: Option<String>,
    #[serde(rename = "Region", deserialize_with = "lenient")]
    pub region: Option<String>,
    #[serde(rename = "UsePathStyle", deserialize_with = "lenient")]
    pub use_path_style: Option<bool>,
    #[serde(rename = "Bucket", deserialize_with = "lenient")]
    pub bucket: Option<String>,
    #[serde(rename = "ObjectPrefix", deserialize_with = "lenient")]
    pub object_prefix: Option<String>,
    #[serde(rename = "UseCustomCNAME", deserialize_with = "lenient")]
    pub use_custom_cname: Option<bool>,
    #[serde(rename = "CustomDomain", deserialize_with = "lenient")]
    pub custom_domain: Option<String>,
    #[serde(rename = "StorageClass", deserialize_with = "lenient")]
    pub storage_class: Option<String>,
    #[serde(rename = "SetPublicACL", deserialize_with = "lenient")]
    pub set_public_acl: Option<bool>,
    #[serde(rename = "SignedPayload", deserialize_with = "lenient")]
    pub signed_payload: Option<bool>,
}

/// One `History.json` entry (or one `History.db` row, read by column name).
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
#[allow(missing_docs)]
pub struct HistoryItem {
    #[serde(rename = "FileName", deserialize_with = "lenient")]
    pub file_name: Option<String>,
    #[serde(rename = "FilePath", deserialize_with = "lenient")]
    pub file_path: Option<String>,
    /// ISO 8601 as written by `Newtonsoft`, e.g. `2024-03-01T10:15:30.1234567+01:00`.
    #[serde(rename = "DateTime", deserialize_with = "lenient")]
    pub date_time: Option<String>,
    /// `Image`, `Text`, `File` or `URL`.
    #[serde(rename = "Type", deserialize_with = "lenient")]
    pub kind: Option<String>,
    /// Uploader display name, e.g. `Imgur`.
    #[serde(rename = "Host", deserialize_with = "lenient")]
    pub host: Option<String>,
    #[serde(rename = "URL", deserialize_with = "lenient")]
    pub url: Option<String>,
    #[serde(rename = "ThumbnailURL", deserialize_with = "lenient")]
    pub thumbnail_url: Option<String>,
    #[serde(rename = "DeletionURL", deserialize_with = "lenient")]
    pub deletion_url: Option<String>,
    #[serde(rename = "ShortenedURL", deserialize_with = "lenient")]
    pub shortened_url: Option<String>,
    /// `WindowTitle`, `ProcessName`, ...
    #[serde(rename = "Tags", deserialize_with = "lenient")]
    pub tags: Option<BTreeMap<String, Option<String>>>,
}

impl HistoryItem {
    /// The tag `name`, if set and not blank.
    pub fn tag(&self, name: &str) -> Option<&str> {
        self.tags
            .as_ref()?
            .get(name)?
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

/// A non-blank string value, or the name of a numeric enum value.
pub fn enum_name(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Splits a .NET flags string (`"A, B"`) into its names. `None` and numbers yield nothing.
pub fn flag_names(v: Option<&Value>) -> Result<Vec<String>, String> {
    match v {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(s
            .split(',')
            .map(str::trim)
            .filter(|f| !f.is_empty() && *f != "None")
            .map(str::to_owned)
            .collect()),
        Some(Value::Number(n)) if n.as_u64() == Some(0) => Ok(Vec::new()),
        Some(other) => Err(format!("numeric flags value {other} is not understood")),
    }
}
