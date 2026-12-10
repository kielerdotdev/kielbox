//! The plain settings sections. Every struct is `#[serde(default)]`, so a file that omits
//! a key (older version, hand-written) silently gets the default for exactly that key.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use image_types::{EncodeOptions, ImageFormat};

/// Image container used when ssx saves a screenshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormatKind {
    /// Lossless PNG.
    Png,
    /// JPEG (`image_quality` applies).
    #[serde(alias = "jpeg")]
    Jpg,
    /// Lossless WebP.
    Webp,
}

impl ImageFormatKind {
    /// Extension without the dot.
    pub const fn extension(self) -> &'static str {
        self.to_types().extension()
    }

    /// The equivalent [`image_types::ImageFormat`].
    pub const fn to_types(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::WebP,
        }
    }
}

/// Names of the per-type subfolders of the save folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypeSubfolders {
    /// Screenshots.
    pub image: String,
    /// Recordings.
    pub video: String,
    /// Text snippets.
    pub text: String,
    /// Other files.
    pub file: String,
}

impl Default for TypeSubfolders {
    fn default() -> Self {
        Self {
            image: "Screenshots".to_owned(),
            video: "Recordings".to_owned(),
            text: "Text".to_owned(),
            file: "Files".to_owned(),
        }
    }
}

/// Saving, naming and formats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    /// Root save folder. `None` = `<Pictures>/ssx` (resolved at runtime, see
    /// [`General::resolve_save_dir`]).
    pub save_dir: Option<PathBuf>,
    /// Put files into per-type subfolders ([`TypeSubfolders`]).
    pub use_type_subfolders: bool,
    /// Names of those subfolders.
    pub subfolders: TypeSubfolders,
    /// Pattern for an extra dated sub-folder (`%y-%mo`); empty for none.
    pub folder_pattern: String,
    /// File-name pattern without extension.
    pub file_name_pattern: String,
    /// Maximum stem length in characters (grapheme clusters); 0 = only the OS limit.
    pub max_file_name_len: usize,
    /// Maximum `%t` (window title) length in characters; 0 = unlimited.
    pub max_title_len: usize,
    /// Format for screenshots.
    pub image_format: ImageFormatKind,
    /// JPEG quality, 1-100 (ignored for lossless formats).
    pub image_quality: u8,
    /// Show desktop notifications for finished workflows.
    pub show_notifications: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            save_dir: None,
            use_type_subfolders: true,
            subfolders: TypeSubfolders::default(),
            folder_pattern: "%y-%mo".to_owned(),
            file_name_pattern: "Screenshot_%y-%mo-%d_%h-%mi-%s".to_owned(),
            max_file_name_len: 100,
            max_title_len: 50,
            image_format: ImageFormatKind::Png,
            image_quality: 90,
            show_notifications: true,
        }
    }
}

impl General {
    /// The save folder: the configured one, else `<Pictures>/ssx`, else `<home>/ssx`,
    /// else `./ssx`.
    pub fn resolve_save_dir(&self) -> PathBuf {
        if let Some(d) = self.save_dir.as_ref().filter(|d| !d.as_os_str().is_empty()) {
            return d.clone();
        }
        let user = directories::UserDirs::new();
        user.as_ref()
            .and_then(|u| u.picture_dir().map(std::path::Path::to_path_buf))
            .or_else(|| user.as_ref().map(|u| u.home_dir().to_path_buf()))
            .unwrap_or_default()
            .join("ssx")
    }

    /// Encoder options for saved screenshots.
    pub fn encode_options(&self) -> EncodeOptions {
        EncodeOptions {
            format: self.image_format.to_types(),
            jpeg_quality: self.image_quality.clamp(1, 100),
            // Screenshot completion should not wait for maximum PNG compression.
            // Fast encoding is still lossless; it trades file size for latency.
            png_fast: true,
        }
    }
}

/// HDR to SDR tone-mapping operator (see PLAN.md §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TonemapOperator {
    /// Hard clip: the exact SDR look, blows highlights.
    Clip,
    /// Extended Reinhard; the default.
    ReinhardExtended,
    /// ITU-R BT.2390 EETF.
    Bt2390,
    /// ACES filmic curve fit.
    AcesFit,
}

/// Tone-mapping parameters. A plain struct on purpose: `workflows` must not depend on
/// `hdr`; the app converts this into the HDR crate's own configuration type.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HdrConfig {
    /// Roll-off curve.
    pub operator: TonemapOperator,
    /// Scene peak that maps to display white, as a multiple of SDR white (1.0 = SDR white,
    /// 5.0 = five times brighter, e.g. 1000 nits on a 200-nit SDR white level). `>= 1`.
    pub peak: f32,
    /// Where the highlight roll-off starts, as a fraction (0-1) of SDR white.
    pub knee: f32,
    /// Dither before quantising to 8 bit to avoid banding.
    pub dither: bool,
    /// Exposure adjustment in stops (EV), -10..=10.
    pub exposure: f32,
}

impl Default for HdrConfig {
    /// The **faithful** preset: everything at or below SDR white (all normal desktop and UI
    /// content) is byte-identical to an SDR screenshot, and only values *above* SDR white are
    /// rolled off. SDR white is also the top of 8-bit output, so there is no headroom above
    /// it: highlights keep their colour but lose detail. See [`HdrConfig::preserve_highlights`].
    fn default() -> Self {
        Self::faithful()
    }
}

impl HdrConfig {
    /// Matches SDR screenshots exactly (knee at SDR white); highlights clip hue-preservingly.
    pub fn faithful() -> Self {
        Self {
            operator: TonemapOperator::ReinhardExtended,
            peak: 4.0,
            knee: 1.0,
            dither: true,
            exposure: 0.0,
        }
    }

    /// Keeps highlight detail by starting the roll-off below SDR white. The cost is that the
    /// top of the SDR range is compressed, so UI white lands slightly below 255.
    pub fn preserve_highlights() -> Self {
        Self { knee: 0.8, ..Self::faithful() }
    }
}

/// Capture behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct CaptureSettings {
    /// Include the mouse cursor.
    pub show_cursor: bool,
    /// Delay before capturing, in milliseconds (max one minute).
    pub delay_ms: u32,
    /// Default HDR tone mapping.
    pub hdr: HdrConfig,
}

/// What `post_file` does with folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderPolicy {
    /// Zip the folder (through the [`Zipper`](crate::workflow::Zipper) service) and upload
    /// the archive.
    Zip,
    /// Fail that entry with an explanatory error; other entries proceed.
    Error,
}

/// `post_file` behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostFileSettings {
    /// Send image files through the editor first (only if the workflow has `open_editor`).
    pub images_through_editor: bool,
    /// Folder handling.
    pub folders: FolderPolicy,
    /// Maximum simultaneous uploads for multi-file posts (1-16).
    pub max_parallel_uploads: u32,
}

impl Default for PostFileSettings {
    fn default() -> Self {
        Self { images_through_editor: false, folders: FolderPolicy::Zip, max_parallel_uploads: 3 }
    }
}

/// History database behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistorySettings {
    /// Record finished workflows.
    pub enabled: bool,
    /// Keep at most this many entries (0 = unlimited).
    pub max_entries: u32,
    /// Drop entries older than this many days (0 = keep forever).
    pub max_age_days: u32,
    /// Longest edge of stored thumbnails in pixels (16-1024).
    pub thumbnail_max_edge: u32,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self { enabled: true, max_entries: 10_000, max_age_days: 0, thumbnail_max_edge: 256 }
    }
}

/// How HTTP clients find their proxy (see `upload::proxy`, which this mirrors so that this
/// crate stays free of networking code).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Environment variables (`HTTPS_PROXY`, `NO_PROXY`, ...) and the OS proxy settings.
    #[default]
    System,
    /// Always connect directly.
    None,
    /// Use [`ProxySettings::url`].
    Manual,
}

/// Proxy for uploads, URL shortening and every other request ssx makes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxySettings {
    /// Which proxy to use.
    pub mode: ProxyMode,
    /// Manual proxy: `http://`, `https://`, `socks5://` or `socks5h://` with host and port.
    pub url: String,
    /// Basic authentication user name; empty for none.
    pub username: String,
    /// `keyring:<name>` reference to the password; never the password itself.
    pub password: String,
    /// Hosts that skip the manual proxy, `NO_PROXY` syntax (`localhost,.corp.example`).
    pub bypass: String,
}

/// Network behaviour.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSettings {
    /// Proxy settings.
    pub proxy: ProxySettings,
}

/// Global hotkeys that are not tied to a workflow. Workflows carry their own hotkey in
/// [`Trigger`](super::Trigger).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Open the history window.
    pub open_history: Option<String>,
    /// Open the settings window.
    pub open_settings: Option<String>,
    /// Pause / resume a running recording.
    pub pause_recording: Option<String>,
}

impl Hotkeys {
    /// `(setting name, accelerator)` for every hotkey that is set.
    pub fn entries(&self) -> impl Iterator<Item = (&'static str, &str)> {
        [
            ("hotkeys.open_history", self.open_history.as_deref()),
            ("hotkeys.open_settings", self.open_settings.as_deref()),
            ("hotkeys.pause_recording", self.pause_recording.as_deref()),
        ]
        .into_iter()
        .filter_map(|(n, v)| v.map(|v| (n, v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_mapping() {
        assert_eq!(ImageFormatKind::Png.extension(), "png");
        assert_eq!(ImageFormatKind::Jpg.extension(), "jpg");
        assert_eq!(ImageFormatKind::Webp.extension(), "webp");
        let g =
            General { image_format: ImageFormatKind::Jpg, image_quality: 0, ..General::default() };
        let o = g.encode_options();
        assert_eq!(o.format, ImageFormat::Jpeg);
        assert_eq!(o.jpeg_quality, 1, "clamped");
    }

    #[test]
    fn saved_screenshots_use_fast_lossless_png() {
        let options = General::default().encode_options();
        assert_eq!(options.format, ImageFormat::Png);
        assert!(options.png_fast);
        let pixels: Vec<u8> = (0..257 * 4).map(|index| (index * 71 % 256) as u8).collect();
        let frame = image_types::Frame::from_rgba8(257, 1, pixels).unwrap();
        let encoded = frame.encode(options).unwrap();
        assert_eq!(image_types::Frame::decode(&encoded).unwrap().data(), frame.data());
    }

    /// Synthetic pixels only; prints PNG size/latency tradeoff while requiring
    /// identical decoded pixels for both the old and new encoder options.
    #[test]
    #[ignore = "synthetic screenshot PNG timing; run with --nocapture"]
    fn timing_screenshot_png_compression() {
        use std::time::Instant;
        let (width, height) = (1280u32, 720u32);
        for noise in [false, true] {
            let mut pixels = Vec::with_capacity((width * height * 4) as usize);
            let mut random = 11u32;
            for y in 0..height {
                for x in 0..width {
                    random ^= random << 13;
                    random ^= random >> 17;
                    random ^= random << 5;
                    let rgb = if noise { random.to_le_bytes() } else {
                        let tile = (x / 100 + y / 60) as u8;
                        [tile * 7, tile * 5, tile * 3, 255]
                    };
                    pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
            let frame = image_types::Frame::from_rgba8(width, height, pixels).unwrap();
            for fast in [false, true] {
                let options = EncodeOptions { png_fast: fast, ..General::default().encode_options() };
                let mut times = Vec::new();
                let mut size = 0;
                for _ in 0..3 {
                    let start = Instant::now();
                    let bytes = frame.encode(options).unwrap();
                    times.push(start.elapsed().as_secs_f64() * 1000.);
                    size = bytes.len();
                    assert_eq!(image_types::Frame::decode(&bytes).unwrap().data(), frame.data());
                }
                times.sort_by(f64::total_cmp);
                println!("PNG synthetic {width}x{height} fixture={} fast={fast} median_ms={:.3} bytes={size} identical_pixels=true",
                    if noise { "noise" } else { "desktop-ui" }, times[1]);
            }
        }
    }

    #[test]
    fn save_dir_resolution() {
        let g = General { save_dir: Some(PathBuf::from("/tmp/x")), ..General::default() };
        assert_eq!(g.resolve_save_dir(), PathBuf::from("/tmp/x"));
        let g = General { save_dir: Some(PathBuf::new()), ..General::default() };
        assert!(g.resolve_save_dir().ends_with("ssx"));
        assert!(General::default().resolve_save_dir().ends_with("ssx"));
    }

    #[test]
    fn jpeg_alias_accepted() {
        let g: General = toml::from_str("image_format = \"jpeg\"").unwrap();
        assert_eq!(g.image_format, ImageFormatKind::Jpg);
    }
}
