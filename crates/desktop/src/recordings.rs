use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

static ROOT: std::sync::OnceLock<std::sync::RwLock<PathBuf>> = std::sync::OnceLock::new();
pub fn root() -> PathBuf {
    ROOT.get_or_init(|| std::sync::RwLock::new(PathBuf::from("recordings")))
        .read()
        .unwrap()
        .clone()
}
pub fn set_root(path: PathBuf) {
    *ROOT
        .get_or_init(|| std::sync::RwLock::new(PathBuf::from("recordings")))
        .write()
        .unwrap() = path;
}
// Shell actions are dispatched by Rune background jobs.

/// Run on a worker: directory preparation and shell startup may block on a drive.
pub(crate) fn try_open_folder(path: &Path) -> Result<(), String> {
    open_folder_with(path, |path| {
        std::process::Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
}
fn open_folder_with(
    path: &Path,
    launch: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("Could not prepare capture folder: {error}"))?;
    let path = path
        .canonicalize()
        .map_err(|error| format!("Could not locate capture folder: {error}"))?;
    launch(&path).map_err(|error| format!("Could not open capture folder: {error}"))
}
pub(crate) const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "gif", "ssxe"];
pub(crate) const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "webm", "ivf", "mov", "m4v", "avi", "wmv", "mpeg", "mpg", "m2ts", "mts", "ts",
    "ogv", "flv",
];

fn extension_matches(path: &Path, choices: &[&str]) -> bool {
    path.extension().is_some_and(|extension| {
        choices.iter().any(|choice| extension.eq_ignore_ascii_case(choice))
    })
}

pub fn is_image(path: &Path) -> bool {
    extension_matches(path, IMAGE_EXTENSIONS)
}
pub fn is_supported(path: &Path) -> bool {
    is_image(path) || extension_matches(path, VIDEO_EXTENSIONS)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureKind {
    Replay,
    Recording,
    Screenshot,
}

pub(crate) fn capture_kind(path: &Path) -> Option<CaptureKind> {
    if is_image(path) {
        return Some(CaptureKind::Screenshot);
    }
    if !extension_matches(path, VIDEO_EXTENSIONS) {
        return None;
    }
    let replay = path.file_name().is_some_and(|name| {
        name.to_string_lossy().to_ascii_lowercase().starts_with("replay")
    });
    Some(if replay { CaptureKind::Replay } else { CaptureKind::Recording })
}

// Synchronous compatibility API; UI uses LibraryScanner instead.
#[allow(dead_code)]
pub fn list() -> Vec<PathBuf> {
    list_in(root())
}
fn list_in(root: PathBuf) -> Vec<PathBuf> {
    scan_in(root, || false)
        .and_then(Result::ok)
        .unwrap_or_default()
        .into_iter()
        .map(|capture| capture.path)
        .collect()
}

pub(crate) struct ScannedCapture {
    pub path: PathBuf,
    pub modified: Option<std::time::SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootScanError {
    pub root: PathBuf,
    pub kind: std::io::ErrorKind,
}
fn scan_entry<T>(
    entry: std::io::Result<T>,
    folder: &Path,
    depth: usize,
) -> Result<Option<T>, RootScanError> {
    match entry {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if depth == 0 => Err(RootScanError {
            root: folder.to_owned(),
            kind: error.kind(),
        }),
        Err(_) => Ok(None),
    }
}

/// The caller controls cancellation and thread placement; no media is opened.
pub(crate) fn scan_in(
    root: PathBuf,
    cancelled: impl Fn() -> bool,
) -> Option<Result<Vec<ScannedCapture>, RootScanError>> {
    let mut paths = vec![];
    let mut directories = vec![(root, 0)];
    let mut visited = std::collections::BTreeSet::new();
    while let Some((folder, depth)) = directories.pop() {
        if cancelled() {
            return None;
        }
        let identity = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        if !visited.insert(identity) {
            continue;
        }
        if cancelled() {
            return None;
        }
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if depth == 0 => {
                return if cancelled() {
                    None
                } else {
                    Some(Err(RootScanError {
                        root: folder,
                        kind: error.kind(),
                    }))
                };
            }
            Err(_) => continue,
        };
        for entry in entries {
            if cancelled() {
                return None;
            }
            let entry = match scan_entry(entry, &folder, depth) {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(error) => return if cancelled() { None } else { Some(Err(error)) },
            };
            let path = entry.path();
            if entry.file_name().to_string_lossy().starts_with('.') || is_image_recovery(&path) {
                continue;
            }
            let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() || (metadata.is_dir() && is_redirect(&metadata)) {
                continue;
            }
            if cancelled() {
                return None;
            }
            if metadata.is_dir() {
                if depth < 5 {
                    directories.push((path, depth + 1));
                }
                continue;
            }
            if metadata.is_file() && is_supported(&path) {
                paths.push(ScannedCapture {
                    path: path.canonicalize().unwrap_or(path),
                    modified: metadata.modified().ok(),
                });
            }
        }
    }
    if cancelled() {
        return None;
    }
    paths.sort_by(|a, b| {
        b.modified
            .cmp(&a.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    Some(Ok(paths))
}

/// What a capture is called until it is renamed. Names Kielbox generated read as their kind
/// and time; every other file keeps its own name. Touches no disk: this runs for every visible
/// card on every frame, and for every file while searching.
pub fn title(path: &Path) -> String {
    match generated(path) {
        Some((kind, Some(t))) => {
            format!("{kind} · {} {} {:02}:{:02}", t.day, t.month_name(), t.hour, t.minute)
        }
        Some((kind, None)) => kind.into(),
        None => path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
    }
}

const KINDS: [&str; 4] = ["Recording", "Replay", "Screencast", "Screenshot"];

/// The kind and local time in a file name Kielbox generated: `Replay 2026-12-22 14-02-11.mkv`
/// (see [`new_capture_path`]) or, from earlier builds, `replay-<Unix nanoseconds>.mkv`.
pub fn generated(path: &Path) -> Option<(&'static str, Option<LocalTime>)> {
    let stem = path.file_stem()?.to_str()?;
    let split = stem.find([' ', '-'])?;
    let kind = KINDS.into_iter().find(|kind| kind.eq_ignore_ascii_case(&stem[..split]))?;
    let rest = &stem[split + 1..];
    if rest.len() == 19 && rest.bytes().all(|b| b.is_ascii_digit()) {
        let stamp = UNIX_EPOCH + std::time::Duration::from_nanos(rest.parse().ok()?);
        return Some((kind, local_time(stamp)));
    }
    // `YYYY-MM-DD HH-MM-SS`, then perhaps ` (2)`.
    let (stamp, copy) = rest.split_at_checked(19)?;
    let copy = copy.strip_prefix(" (").and_then(|c| c.strip_suffix(')'));
    if rest.len() > 19 && !copy.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let shape = |i: usize, b: u8| match i {
        4 | 7 | 13 | 16 => b == b'-',
        10 => b == b' ',
        _ => b.is_ascii_digit(),
    };
    if !stamp.bytes().enumerate().all(|(i, b)| shape(i, b)) {
        return None;
    }
    let number = |from: usize, to: usize| stamp[from..to].parse::<u32>().ok();
    let time = LocalTime {
        year: number(0, 4)? as i32,
        month: number(5, 7)?,
        day: number(8, 10)?,
        hour: number(11, 13)?,
        minute: number(14, 16)?,
        second: number(17, 19)?,
    };
    ((1..=12).contains(&time.month) && (1..=31).contains(&time.day) && time.hour < 24)
        .then_some((kind, Some(time)))
}

/// Where a new capture goes: `Screenshot 2026-12-22 14-02-11.png` in local time, with ` (2)`
/// and so on for more of a kind within one second. `kind` is one of [`KINDS`]. Replays are
/// written in the background, so names already handed out count as taken before their file exists.
pub fn new_capture_path(folder: &Path, kind: &str, extension: &str) -> PathBuf {
    static ISSUED: std::sync::Mutex<(String, std::collections::BTreeSet<PathBuf>)> =
        std::sync::Mutex::new((String::new(), std::collections::BTreeSet::new()));
    let stamp = local_time(std::time::SystemTime::now()).map_or_else(String::new, |t| {
        format!(
            " {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        )
    });
    let mut issued = ISSUED.lock().unwrap_or_else(|e| e.into_inner());
    if issued.0 != stamp {
        *issued = (stamp.clone(), Default::default());
    }
    let path = (1..)
        .map(|n| match n {
            1 => folder.join(format!("{kind}{stamp}.{extension}")),
            n => folder.join(format!("{kind}{stamp} ({n}).{extension}")),
        })
        .find(|path| !issued.1.contains(path) && !path.exists())
        .expect("an unused capture name");
    issued.1.insert(path.clone());
    path
}

/// The notice for a finished capture. The Library toast recognises it to offer the file.
pub fn saved_message(path: &Path) -> String {
    format!("Saved {}", title(path))
}

/// A path as people write it: without the `\\?\` prefix Windows puts on canonical paths, which
/// Explorer, terminals and file dialogs refuse.
pub fn plain_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{share}");
    }
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

/// A wall-clock moment in the user's time zone (UTC where the zone is unavailable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}
impl LocalTime {
    pub fn month_name(&self) -> &'static str {
        [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ][(self.month.saturating_sub(1) as usize).min(11)]
    }
    pub fn month_long(&self) -> &'static str {
        [
            "January", "February", "March", "April", "May", "June", "July", "August",
            "September", "October", "November", "December",
        ][(self.month.saturating_sub(1) as usize).min(11)]
    }
    /// Days since 1970-01-01, for counting whole days between two dates (Howard Hinnant's
    /// `days_from_civil`).
    pub fn day_number(&self) -> i64 {
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let yoe = year - era * 400;
        let shifted = (i64::from(self.month) + 9) % 12;
        let doy = (153 * shifted + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }
}

pub fn local_time(stamp: std::time::SystemTime) -> Option<LocalTime> {
    let since = stamp.duration_since(UNIX_EPOCH).ok()?;
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{FILETIME, SYSTEMTIME},
            System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        };
        let ticks = (since.as_nanos() / 100) as u64 + 116_444_736_000_000_000;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if unsafe {
            FileTimeToSystemTime(&ft, &mut utc)
                .and_then(|_| SystemTimeToTzSpecificLocalTime(None, &utc, &mut local))
        }
        .is_ok()
        {
            return Some(LocalTime {
                year: i32::from(local.wYear),
                month: u32::from(local.wMonth),
                day: u32::from(local.wDay),
                hour: u32::from(local.wHour),
                minute: u32::from(local.wMinute),
                second: u32::from(local.wSecond),
            });
        }
    }
    Some(utc_time(since.as_secs()))
}

/// Civil date from Unix seconds (Howard Hinnant's `civil_from_days`).
fn utc_time(seconds: u64) -> LocalTime {
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    LocalTime {
        year,
        month,
        day,
        hour: (rest / 3_600) as u32,
        minute: (rest % 3_600 / 60) as u32,
        second: (rest % 60) as u32,
    }
}

pub fn edit_path(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    hashed_edit_path(&path, Path::new("projects/clips"))
}
fn hashed_edit_path(path: &Path, folder: &Path) -> PathBuf {
    let key = format!("{:x}", Sha256::digest(path.to_string_lossy().as_bytes()));
    folder.join(format!("{key}.json"))
}

/// Worker-only lookup: offline Windows sources lose canonical verbatim prefixes,
/// but their existing sidecars must still reach source validation and recovery.
/// Keep the established hash scheme and only inspect exact compatibility keys.
pub fn edit_path_for_open(path: &Path) -> PathBuf {
    edit_path_for_open_in(path, Path::new("projects/clips"))
}
fn edit_path_for_open_in(path: &Path, folder: &Path) -> PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return hashed_edit_path(&canonical, folder);
    }
    let preferred = hashed_edit_path(path, folder);
    // Preserve an unreadable or otherwise damaged preferred entry for normal
    // error reporting; never hide it by selecting another version.
    if preferred.try_exists().unwrap_or(true) {
        return preferred;
    }
    for variant in offline_edit_path_variants(path) {
        let candidate = hashed_edit_path(&variant, folder);
        if candidate.try_exists().unwrap_or(false) {
            return candidate;
        }
    }
    preferred
}
#[cfg(windows)]
fn offline_edit_path_variants(path: &Path) -> Vec<PathBuf> {
    use std::path::{Component, Prefix};
    // Preserve every case-sensitive byte used by the historical hash. In
    // particular, session-key normalization must not change these names.
    let text = path.to_string_lossy();
    let ordinary = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{rest}"))
    } else {
        PathBuf::from(text.strip_prefix("\\\\?\\").unwrap_or(&text))
    };
    let ordinary = if ordinary.is_absolute() {
        ordinary
    } else {
        std::env::current_dir().unwrap_or_default().join(ordinary)
    };
    let text = ordinary.to_string_lossy();
    let verbatim = match ordinary.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => Some(PathBuf::from(format!("\\\\?\\{text}"))),
            Prefix::UNC(_, _) => text
                .strip_prefix("\\\\")
                .map(|rest| PathBuf::from(format!("\\\\?\\UNC\\{rest}"))),
            _ => None,
        },
        _ => None,
    };
    std::iter::once(ordinary).chain(verbatim).collect()
}
#[cfg(not(windows))]
fn offline_edit_path_variants(path: &Path) -> Vec<PathBuf> {
    vec![path.to_owned()]
}

/// Preserve an unreadable edit sidecar before the explicit Open original action.
pub fn backup_edits(media: &Path) -> anyhow::Result<Option<PathBuf>> {
    backup_sidecar(&edit_path_for_open(media))
}
/// Move an unreadable or intentionally reset edit to adjacent recovery storage.
/// The move is no-clobber so a prior recovery and the source media stay intact.
pub(crate) fn quarantine_edit_sidecar(sidecar: &Path) -> anyhow::Result<Option<PathBuf>> {
    let metadata = match std::fs::symlink_metadata(sidecar) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "The edit sidecar is not a regular file"
    );
    let parent = sidecar.parent().unwrap_or(Path::new("."));
    let recovery = tempfile::Builder::new()
        .prefix(".kielbox-edit-recovery-")
        .tempdir_in(parent)?;
    let destination = recovery.path().join(sidecar.file_name().unwrap());
    move_file_noclobber(sidecar, &destination)?;
    recovery.keep();
    Ok(Some(destination))
}
/// Worker-only recovery copy of the newest unsaved edits. Never publishes over
/// either the source or its existing sidecar, even if autosave is unavailable.
pub fn backup_pending_edits(
    media: &Path,
    project: &editor_core::Project,
) -> anyhow::Result<PathBuf> {
    backup_pending_sidecar(&edit_path_for_open(media), project)
}
fn backup_pending_sidecar(
    sidecar: &Path,
    project: &editor_core::Project,
) -> anyhow::Result<PathBuf> {
    use std::io::Write;
    project.validate()?;
    let folder = sidecar.parent().unwrap_or(Path::new(".")).join("recovery");
    std::fs::create_dir_all(&folder)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&folder)?;
    serde_json::to_writer_pretty(&mut temporary, project)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos();
    let stem = sidecar.file_stem().unwrap_or_default().to_string_lossy();
    let destination = folder.join(format!("{stem}-{stamp}-unsaved.json"));
    temporary.persist_noclobber(&destination)?;
    Ok(destination)
}
fn backup_sidecar(sidecar: &Path) -> anyhow::Result<Option<PathBuf>> {
    use std::io::Write;
    let mut source = match std::fs::File::open(sidecar) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let folder = sidecar.parent().unwrap_or(Path::new(".")).join("recovery");
    std::fs::create_dir_all(&folder)?;
    let mut temporary = tempfile::NamedTempFile::new_in(&folder)?;
    std::io::copy(&mut source, &mut temporary)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos();
    let stem = sidecar.file_stem().unwrap_or_default().to_string_lossy();
    let destination = folder.join(format!("{stem}-{stamp}.json"));
    temporary.persist_noclobber(&destination)?;
    Ok(Some(destination))
}

fn is_redirect(metadata: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.file_type().is_symlink()
}

fn ensure_trash_directory(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.is_dir() && !is_redirect(&metadata) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "Expected a regular Trash directory at {}",
            path.display(),
        )))
    }
}

fn is_trash_name(name: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    return name.as_encoded_bytes().eq_ignore_ascii_case(b".trash");
    #[cfg(not(windows))]
    return name == ".trash";
}

fn is_inside_trash(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).ok().and_then(|path| path.components().next())
        .is_some_and(|component| is_trash_name(component.as_os_str()))
}

/// Reversible removal. Originals remain in this library's .trash directory.
pub fn trash(paths: &[PathBuf], root: &Path) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
    use anyhow::ensure;
    let root = root.canonicalize()?;
    let mut sources = paths
        .iter()
        .map(|path| {
            let metadata = std::fs::symlink_metadata(path)?;
            ensure!(
                metadata.is_file() && !is_redirect(&metadata),
                "Expected a regular source file",
            );
            Ok(path.canonicalize()?)
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    for source in sources.clone() {
        let recovery = image_recovery_path(&source);
        match std::fs::symlink_metadata(&recovery) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_file() && !is_redirect(&metadata),
                    "Invalid image recovery sidecar"
                );
                sources.push(recovery.canonicalize()?);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    sources.sort();
    sources.dedup();
    for source in &sources {
        ensure!(
            source.starts_with(&root)
                && source.is_file()
                && !is_inside_trash(source, &root),
            "File is outside this Library"
        );
    }
    let trash_root = root.join(".trash");
    match std::fs::create_dir(&trash_root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    ensure_trash_directory(&trash_root)?;
    let trash_root = trash_root.canonicalize()?;
    let folder = tempfile::Builder::new()
        .prefix("batch-")
        .tempdir_in(&trash_root)?
        .keep();
    let planned = sources
        .into_iter()
        .enumerate()
        .map(|(index, source)| {
            let mut name = std::ffi::OsString::from(format!("{index}-"));
            name.push(source.file_name().unwrap());
            let destination = folder.join(name);
            (source, destination)
        })
        .collect::<Vec<_>>();
    // Journal the original paths before moving any media. A crash can discard
    // session Undo, but must not discard the path needed to recover nested files.
    // A private directory and create_new avoid replacing another batch's journal.
    let mut manifest = std::fs::File::create_new(folder.join("recovery.json"))?;
    serde_json::to_writer_pretty(
        &mut manifest,
        &serde_json::json!({
            "version": 1,
            "moves": planned,
        }),
    )?;
    std::io::Write::flush(&mut manifest)?;
    manifest.sync_all()?;
    drop(manifest);
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    for (source, destination) in planned {
        if let Err(error) = move_file_noclobber(&source, &destination) {
            for (from, to) in moved.iter().rev() {
                let _ = move_file_noclobber(to, from);
            }
            return Err(error.context(format!(
                "Trash operation did not finish; recovery paths are recorded in {}",
                folder.join("recovery.json").display(),
            )));
        }
        moved.push((source, destination));
    }
    Ok(moved)
}
pub fn image_recovery_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".rune-recovery.ssxe");
    PathBuf::from(name)
}
fn is_image_recovery(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().ends_with(".rune-recovery.ssxe"))
}
#[derive(Default)]
pub struct TrashRecovery {
    pub moves: Vec<(PathBuf, PathBuf)>,
    pub warnings: Vec<String>,
}
pub(crate) type TrashEntry = Vec<(PathBuf, PathBuf)>;

impl TrashRecovery {
    pub(crate) fn entries(self) -> Vec<TrashEntry> {
        let mut associated = std::collections::BTreeMap::new();
        for (source, destination) in &self.moves {
            if !is_image_recovery(source) {
                associated.insert(
                    (
                        destination.parent().map(Path::to_owned),
                        image_recovery_path(source),
                    ),
                    source.clone(),
                );
            }
        }
        let mut grouped: std::collections::BTreeMap<_, TrashEntry> =
            std::collections::BTreeMap::new();
        for (source, destination) in self.moves {
            let batch = destination.parent().map(Path::to_owned);
            let original = associated
                .get(&(batch.clone(), source.clone()))
                .unwrap_or(&source);
            grouped
                .entry((original.clone(), batch))
                .or_default()
                .push((source, destination));
        }
        grouped
            .into_values()
            .map(|mut entry| {
                entry.sort_by_key(|(source, _)| is_image_recovery(source));
                entry
            })
            .collect()
    }
}
fn safe_restore_parent(source: &Path, root: &Path) -> bool {
    if !source.starts_with(root)
        || is_inside_trash(source, root)
        || source
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    source
        .parent()
        .and_then(|p| p.ancestors().find(|a| a.exists()))
        .and_then(|p| p.canonicalize().ok())
        .is_some_and(|p| p.starts_with(root) && !is_inside_trash(&p, root))
}
/// A bad or obsolete batch never prevents recovery of unrelated captures.
pub fn trash_recovery(root: &Path) -> anyhow::Result<TrashRecovery> {
    trash_recovery_with_cancel(root, || false)
}
pub(crate) fn trash_recovery_with_cancel(
    root: &Path,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<TrashRecovery> {
    let mut result = TrashRecovery::default();
    let root = match root.canonicalize() {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(e) => return Err(e.into()),
    };
    let trash = root.join(".trash");
    match ensure_trash_directory(&trash) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(error) => return Err(error.into()),
    }
    let trash = trash.canonicalize()?;
    let entries = match std::fs::read_dir(&trash) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        anyhow::ensure!(!cancelled(), "Trash scan cancelled");
        let batch_result = (|| -> anyhow::Result<()> {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                return Ok(());
            }
            let entry_path = entry.path();
            ensure_trash_directory(&entry_path)?;
            let batch = entry_path.canonicalize()?;
            anyhow::ensure!(batch.starts_with(&trash), "Trash batch escaped Library");
            let journal = batch.join("recovery.json");
            let metadata = std::fs::symlink_metadata(&journal)?;
            anyhow::ensure!(
                metadata.is_file()
                    && !is_redirect(&metadata)
                    && metadata.len() <= 4 * 1024 * 1024,
                "Invalid journal {}",
                journal.display()
            );
            #[derive(serde::Deserialize)]
            struct Journal {
                version: u32,
                moves: Vec<(PathBuf, PathBuf)>,
            }
            let record: Journal = serde_json::from_reader(std::fs::File::open(&journal)?)?;
            anyhow::ensure!(
                record.version == 1,
                "Unsupported journal {}",
                journal.display()
            );
            for (source, destination) in record.moves {
                if cancelled() {
                    break;
                }
                let item = (|| -> anyhow::Result<()> {
                    anyhow::ensure!(
                        destination.parent() == Some(batch.as_path()),
                        "Invalid destination in {}",
                        journal.display()
                    );
                    let metadata = match std::fs::symlink_metadata(&destination) {
                        Ok(metadata) => metadata,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                        Err(e) => return Err(e.into()),
                    };
                    anyhow::ensure!(
                        metadata.is_file()
                            && !is_redirect(&metadata)
                            && safe_restore_parent(&source, &root),
                        "Unsafe recovery path in {}",
                        journal.display()
                    );
                    result.moves.push((source, destination));
                    Ok(())
                })();
                if let Err(error) = item {
                    result.warnings.push(format!("{error:#}"));
                }
            }
            Ok(())
        })();
        if let Err(error) = batch_result {
            result.warnings.push(format!("{error:#}"));
        }
    }
    Ok(result)
}
#[cfg(test)]
pub fn recoverable_trash(root: &Path) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
    Ok(trash_recovery(root)?.moves)
}

fn validate_restore(source: &Path, destination: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !source.try_exists()?,
        "A file already exists at the original location"
    );
    let batch = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid Trash batch"))?;
    let trash = batch
        .parent()
        .filter(|path| path.file_name().is_some_and(is_trash_name))
        .ok_or_else(|| anyhow::anyhow!("Invalid Trash location"))?;
    ensure_trash_directory(trash)?;
    ensure_trash_directory(batch)?;
    let root = trash
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid Library location"))?
        .canonicalize()?;
    anyhow::ensure!(
        safe_restore_parent(source, &root),
        "Unsafe restore destination"
    );
    let metadata = std::fs::symlink_metadata(destination)?;
    anyhow::ensure!(
        metadata.is_file() && !is_redirect(&metadata),
        "The trashed file is unavailable"
    );
    Ok(root)
}

pub fn restore(moved: &mut TrashEntry) -> anyhow::Result<()> {
    for (source, destination) in moved.iter() {
        validate_restore(source, destination)?;
    }
    let mut restored: TrashEntry = Vec::new();
    while let Some((source, destination)) = moved.last() {
        let result = (|| {
            let root = validate_restore(source, destination)?;
            std::fs::create_dir_all(source.parent().unwrap())?;
            anyhow::ensure!(safe_restore_parent(source, &root), "Restore parent changed");
            move_file_noclobber(destination, source)
        })();
        if let Err(error) = result {
            let mut rollback_error = None;
            for (source, destination) in restored.into_iter().rev() {
                match move_file_noclobber(&source, &destination) {
                    Ok(()) => moved.push((source, destination)),
                    Err(error) => rollback_error = Some(error),
                }
            }
            return Err(match rollback_error {
                Some(rollback) => error.context(format!(
                    "Partial restore could not be rolled back: {rollback:#}"
                )),
                None => error,
            });
        }
        restored.push(moved.pop().unwrap());
    }
    Ok(())
}

fn move_file_noclobber(source: &Path, destination: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let mut source_path = tempfile::TempPath::try_from_path(source)?;
    // This wrapper owns no deletion rights: on failure both files stay intact.
    source_path.disable_cleanup(true);
    source_path
        .persist_noclobber(destination)
        .with_context(|| {
            format!(
                "could not move {} to {} without replacing a file",
                source.display(),
                destination.display(),
            )
        })?;
    Ok(())
}

/// Build CF_HDROP without converting Windows paths through lossy UTF-8.
#[cfg(any(windows, test))]
fn dropfiles_payload(path: &[u16]) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        !path.is_empty() && path.len() <= 32768 && !path.contains(&0),
        "Invalid or oversized clipboard file path"
    );
    let mut names = if let Some(rest) = path.strip_prefix(&[92, 92, 63, 92, 85, 78, 67, 92]) {
        [vec![92, 92], rest.to_vec()].concat()
    } else {
        path.strip_prefix(&[92, 92, 63, 92])
            .unwrap_or(path)
            .to_vec()
    };
    names.extend([0, 0]);
    // DROPFILES: byte offset, POINT, fNC, fWide, then double-NUL UTF-16.
    let mut bytes = vec![0u8; 20 + names.len() * 2];
    bytes[..4].copy_from_slice(&20u32.to_le_bytes());
    bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
    for (out, value) in bytes[20..].as_chunks_mut::<2>().0.iter_mut().zip(names) {
        out.copy_from_slice(&value.to_le_bytes());
    }
    Ok(bytes)
}

#[cfg(windows)]
fn copy_file_with(
    path: &Path,
    owner: isize,
    write: impl FnOnce(isize, &[u8]) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    anyhow::ensure!(owner != 0, "The editor window is no longer available");
    let resolved = path
        .canonicalize()
        .map_err(|error| anyhow::anyhow!("Could not locate {}: {error}", path.display()))?;
    let payload = dropfiles_payload(&resolved.as_os_str().encode_wide().collect::<Vec<_>>())?;
    write(owner, &payload)
}

/// Worker-only: copy an owned source using the HWND captured from its UI window.
#[cfg(windows)]
pub(crate) fn copy_file_owned(path: &Path, owner: isize) -> anyhow::Result<()> {
    copy_file_with(path, owner, write_file_clipboard)
}
#[cfg(windows)]
fn write_file_clipboard(owner: isize, bytes: &[u8]) -> anyhow::Result<()> {
    write_clipboard_owned(owner, 15, bytes)
}
/// Worker-only, immediate transfer of a prepared CF_HDROP/CF_UNICODETEXT buffer.
#[cfg(windows)]
pub(crate) fn write_clipboard_owned(owner: isize, format: u32, bytes: &[u8]) -> anyhow::Result<()> {
    anyhow::ensure!(owner != 0, "The editor window is no longer available");
    anyhow::ensure!(
        matches!(format, 13 | 15) && !bytes.is_empty(),
        "Unsupported clipboard payload"
    );
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    struct Memory(Option<HGLOBAL>);
    impl Drop for Memory {
        fn drop(&mut self) {
            if let Some(memory) = self.0.take() {
                let _ = unsafe { GlobalFree(Some(memory)) };
            }
        }
    }
    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            let _ = unsafe { CloseClipboard() };
        }
    }
    // Allocate before EmptyClipboard; transfer allocation ownership only after
    // Windows actually accepts the prepared format. No retries or UI waits.
    unsafe {
        let mut memory = Memory(Some(GlobalAlloc(
            GMEM_MOVEABLE | GMEM_ZEROINIT,
            bytes.len(),
        )?));
        let data = GlobalLock(memory.0.unwrap());
        if data.is_null() {
            anyhow::bail!("Could not lock clipboard memory");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
        let _ = GlobalUnlock(memory.0.unwrap());
        OpenClipboard(Some(HWND(owner as *mut std::ffi::c_void))).map_err(|error| {
            anyhow::anyhow!("Clipboard is busy or the editor window closed: {error}")
        })?;
        let clipboard = Clipboard;
        EmptyClipboard().map_err(|error| anyhow::anyhow!("Could not clear clipboard: {error}"))?;
        SetClipboardData(format, Some(HANDLE(memory.0.unwrap().0)))
            .map_err(|error| anyhow::anyhow!("Could not transfer clipboard data: {error}"))?;
        memory.0 = None;
        let result = CloseClipboard()
            .map_err(|error| anyhow::anyhow!("Could not finish clipboard copy: {error}"));
        std::mem::forget(clipboard);
        result?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_dates_follow_the_civil_calendar() {
        let t = utc_time(1_794_067_639);
        assert_eq!((t.year, t.month, t.day), (2026, 11, 7));
        let date = |t: LocalTime| (t.year, t.month, t.day);
        assert_eq!(date(utc_time(0)), (1970, 1, 1));
        assert_eq!(date(utc_time(951_782_400)), (2000, 2, 29));
        assert_eq!((utc_time(86_399).hour, utc_time(86_399).minute), (23, 59));
        // `day_number` undoes the conversion, across leap days and centuries.
        for day in (0..60_000).step_by(17) {
            assert_eq!(utc_time(day * 86_400).day_number(), day as i64);
        }
    }

    #[test]
    fn generated_names_read_as_kind_and_time_and_other_files_keep_their_name() {
        let time = |hour, minute, second| LocalTime { year: 2026, month: 12, day: 22, hour, minute, second };
        for (name, kind) in [
            ("Replay 2026-12-22 14-02-11.mkv", "Replay"),
            ("Screenshot 2026-12-22 14-02-11.png", "Screenshot"),
            ("Recording 2026-12-22 14-02-11 (2).mkv", "Recording"),
            ("screencast 2026-12-22 14-02-11.mp4", "Screencast"),
        ] {
            assert_eq!(generated(Path::new(name)), Some((kind, Some(time(14, 2, 11)))), "{name}");
            assert_eq!(title(Path::new(name)), format!("{kind} · 22 Dec 14:02"));
        }
        // Names from earlier builds carry the capture time in nanoseconds.
        let (kind, old) = generated(Path::new("screenshot-1794067639000000000.png")).unwrap();
        assert_eq!((kind, old), ("Screenshot", local_time(UNIX_EPOCH + std::time::Duration::from_secs(1_794_067_639))));
        for name in [
            "shadowplay.mp4", "Replay of the final.mkv", "recording-7.mkv", "Screenshot.png",
            "Screenshot 2026-13-22 14-02-11.png", "Screenshot 2026-12-22 14-02-11 copy.png",
            "Screenshot 2026-12-22 14-02-é.png", "日本語 2026.png",
        ] {
            assert_eq!(generated(Path::new(name)), None, "{name}");
            assert_eq!(title(Path::new(name)), name);
        }
    }

    #[test]
    fn captures_within_one_second_never_share_a_path() {
        let directory = tempfile::tempdir().unwrap();
        let paths: Vec<_> =
            (0..40).map(|_| new_capture_path(directory.path(), "Replay", "mkv")).collect();
        let unique: std::collections::BTreeSet<_> = paths.iter().collect();
        assert_eq!(unique.len(), paths.len(), "names are reserved before their files exist");
        for path in &paths {
            assert_eq!(generated(path).map(|(kind, _)| kind), Some("Replay"), "{}", path.display());
            assert!(capture_kind(path) == Some(CaptureKind::Replay));
        }
    }

    #[test]
    fn plain_paths_drop_the_verbatim_prefix() {
        for (path, plain) in [
            (r"\\?\C:\clips\a.mkv", r"C:\clips\a.mkv"),
            (r"\\?\UNC\server\share\a.mkv", r"\\server\share\a.mkv"),
            (r"D:\a.mkv", r"D:\a.mkv"),
            ("/home/me/a.mkv", "/home/me/a.mkv"),
        ] {
            assert_eq!(plain_path(Path::new(path)), plain);
        }
    }

    #[test]
    fn dropfiles_payload_preserves_utf16_unc_and_exact_double_terminator() {
        for (input, expected) in [
            (r"\\?\C:\clips\game.mp4", r"C:\clips\game.mp4"),
            (r"\\?\UNC\Server\Share\clip.mp4", r"\\Server\Share\clip.mp4"),
            (
                r"C:\clips\spaces, commas.mp4",
                r"C:\clips\spaces, commas.mp4",
            ),
        ] {
            let payload = dropfiles_payload(&input.encode_utf16().collect::<Vec<_>>()).unwrap();
            assert_eq!(&payload[..4], &20u32.to_le_bytes());
            assert_eq!(&payload[16..20], &1u32.to_le_bytes());
            assert!(payload[4..16].iter().all(|byte| *byte == 0));
            let units = payload[20..]
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>();
            assert_eq!(
                units,
                expected.encode_utf16().chain([0, 0]).collect::<Vec<_>>()
            );
        }
        let unpaired = [67, 58, 92, 0xd800, 46, 109, 112, 52];
        let payload = dropfiles_payload(&unpaired).unwrap();
        assert_eq!(
            &payload[26..28],
            &0xd800u16.to_le_bytes(),
            "Unpaired Windows UTF-16 was replaced"
        );
        assert!(dropfiles_payload(&[67, 0, 92]).is_err());
        assert!(dropfiles_payload(&vec![65; 32769]).is_err());
        assert!(dropfiles_payload(&[]).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn file_clipboard_preparation_retains_owned_window_source_and_real_sink_error() {
        use std::os::windows::ffi::OsStrExt;
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("owned clip, with spaces.mp4");
        std::fs::write(&source, b"original media").unwrap();
        let expected = dropfiles_payload(
            &source
                .canonicalize()
                .unwrap()
                .as_os_str()
                .encode_wide()
                .collect::<Vec<_>>(),
        )
        .unwrap();
        let error = copy_file_with(&source, 42, |owner, payload| {
            assert_eq!(owner, 42, "Captured HWND changed during worker preparation");
            assert_eq!(payload, expected.as_slice());
            anyhow::bail!("Injected clipboard ownership failure")
        })
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Injected clipboard ownership failure")
        );
        assert_eq!(std::fs::read(&source).unwrap(), b"original media");
        assert!(
            copy_file_with(&source, 0, |_, _| panic!("Invalid owner reached clipboard")).is_err()
        );
        assert!(
            copy_file_with(&directory.path().join("missing.mp4"), 42, |_, _| panic!(
                "Missing source reached clipboard"
            ))
            .is_err()
        );
    }

    #[test]
    fn root_iteration_errors_are_typed_while_nested_errors_remain_scoped() {
        let root = Path::new("owned-root");
        let error = scan_entry::<()>(Err(std::io::ErrorKind::PermissionDenied.into()), root, 0)
            .unwrap_err();
        assert_eq!(error.root, root);
        assert_eq!(error.kind, std::io::ErrorKind::PermissionDenied);
        assert!(
            scan_entry::<()>(Err(std::io::ErrorKind::NotFound.into()), root, 1)
                .unwrap()
                .is_none()
        );
        assert_eq!(scan_entry(Ok(42), root, 0).unwrap(), Some(42));
    }

    #[test]
    fn folder_open_preparation_and_launcher_errors_preserve_owned_original() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.mp4");
        std::fs::write(&original, b"preserved original").unwrap();
        let called = std::cell::Cell::new(false);
        let result = open_folder_with(&original, |_| {
            called.set(true);
            Ok(())
        });
        assert!(result.unwrap_err().contains("prepare capture folder"));
        assert!(
            !called.get(),
            "A failed directory preparation must not invoke the shell"
        );
        assert_eq!(std::fs::read(&original).unwrap(), b"preserved original");
        let folder = directory.path().join("new-capture-folder");
        let result = open_folder_with(&folder, |resolved| {
            assert!(resolved.is_absolute());
            assert_eq!(resolved, folder.canonicalize().unwrap());
            Err("owned injected launch failure".into())
        });
        assert!(
            result
                .unwrap_err()
                .contains("owned injected launch failure")
        );
        assert!(folder.is_dir());
        assert_eq!(std::fs::read(original).unwrap(), b"preserved original");
    }
    #[cfg(windows)]
    #[test]
    fn offline_sidecar_variants_preserve_disk_and_unc_path_case() {
        for (ordinary, verbatim) in [
            (
                r"C:\Users\MixedCase\Clip.MKV",
                r"\\?\C:\Users\MixedCase\Clip.MKV",
            ),
            (
                r"\\Server\Share\MixedCase\Clip.MKV",
                r"\\?\UNC\Server\Share\MixedCase\Clip.MKV",
            ),
        ] {
            let expected = vec![PathBuf::from(ordinary), PathBuf::from(verbatim)];
            assert_eq!(offline_edit_path_variants(Path::new(ordinary)), expected);
            assert_eq!(offline_edit_path_variants(Path::new(verbatim)), expected);
        }
    }
    #[cfg(windows)]
    #[test]
    fn offline_source_finds_existing_canonical_sidecar_without_changing_bytes() {
        let folder = tempfile::tempdir().unwrap();
        let media = folder.path().join("MixedCaseRecording.MKV");
        std::fs::write(&media, b"source fixture").unwrap();
        let canonical = media.canonicalize().unwrap();
        let ordinary = offline_edit_path_variants(&canonical).remove(0);
        let sidecars = folder.path().join("edits");
        std::fs::create_dir(&sidecars).unwrap();
        let canonical_sidecar = hashed_edit_path(&canonical, &sidecars);
        let exact_bytes = b"{damaged edits still need recovery\0\xff";
        std::fs::write(&canonical_sidecar, exact_bytes).unwrap();
        std::fs::rename(&media, folder.path().join("temporarily-offline.MKV")).unwrap();

        assert_eq!(
            edit_path_for_open_in(&ordinary, &sidecars),
            canonical_sidecar
        );
        assert_eq!(std::fs::read(&canonical_sidecar).unwrap(), exact_bytes);
        let ordinary_sidecar = hashed_edit_path(&ordinary, &sidecars);
        assert_ne!(ordinary_sidecar, canonical_sidecar);
        assert!(!ordinary_sidecar.exists());
        // A distinct preferred version must never be hidden by compatibility lookup.
        std::fs::write(&ordinary_sidecar, b"preferred edits").unwrap();
        assert_eq!(
            edit_path_for_open_in(&ordinary, &sidecars),
            ordinary_sidecar
        );
        assert_eq!(std::fs::read(canonical_sidecar).unwrap(), exact_bytes);
    }
    #[test]
    fn pending_recovery_keeps_disk_bytes_and_separate_unsaved_versions() {
        let folder = tempfile::tempdir().unwrap();
        let sidecar = folder.path().join("saved.json");
        let bytes = b"old disk version";
        std::fs::write(&sidecar, bytes).unwrap();
        let mut project = editor_core::Project::default();
        let first = backup_pending_sidecar(&sidecar, &project).unwrap();
        project.width = 1280;
        let second = backup_pending_sidecar(&sidecar, &project).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&sidecar).unwrap(), bytes);
        assert_eq!(editor_core::Project::load(&first).unwrap().width, 2560);
        assert_eq!(editor_core::Project::load(&second).unwrap().width, 1280);
    }
    #[test]
    fn recovering_unreadable_edits_keeps_exact_bytes_and_never_replaces_backups() {
        let folder = tempfile::tempdir().unwrap();
        let sidecar = folder.path().join("damaged.json");
        assert!(backup_sidecar(&sidecar).unwrap().is_none());
        let bytes = b"{unreadable original edits\0\xff";
        std::fs::write(&sidecar, bytes).unwrap();
        let first = backup_sidecar(&sidecar).unwrap().unwrap();
        let second = backup_sidecar(&sidecar).unwrap().unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&sidecar).unwrap(), bytes);
        assert_eq!(std::fs::read(first).unwrap(), bytes);
        assert_eq!(std::fs::read(second).unwrap(), bytes);
    }
    #[test]
    fn library_discovers_nested_images_and_video_but_omits_trash() {
        let dir = tempfile::tempdir().unwrap();
        for relative in [
            "Screenshots/2026/screen.PNG",
            "exports/clip.mp4",
            ".trash/deleted.png",
            "preferences.json",
        ] {
            let path = dir.path().join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"fixture").unwrap();
        }
        let found = list_in(dir.path().to_owned());
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|p| p.file_name().unwrap() == "screen.PNG"));
        assert!(found.iter().any(|p| p.file_name().unwrap() == "clip.mp4"));
    }
    #[test]
    fn library_removal_is_reversible_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("clip.mkv");
        std::fs::write(&original, b"original").unwrap();
        let mut moved = trash(std::slice::from_ref(&original), dir.path()).unwrap();
        assert!(!original.exists());
        assert_eq!(std::fs::read(&moved[0].1).unwrap(), b"original");
        std::fs::write(&original, b"replacement").unwrap();
        assert!(restore(&mut moved).is_err());
        assert_eq!(moved.len(), 1);
        assert_eq!(std::fs::read(&original).unwrap(), b"replacement");
        std::fs::remove_file(&original).unwrap();
        restore(&mut moved).unwrap();
        assert_eq!(std::fs::read(&original).unwrap(), b"original");
        assert!(moved.is_empty());
        let outside = tempfile::NamedTempFile::new().unwrap();
        assert!(trash(&[outside.path().to_owned()], dir.path()).is_err());
    }

    #[test]
    fn trash_journals_nested_original_paths_before_session_undo_can_be_lost() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("Screenshots/2026/日本語.png");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, b"original screenshot").unwrap();
        let canonical_original = original.canonicalize().unwrap();
        let moved = trash(std::slice::from_ref(&original), directory.path()).unwrap();
        let manifest_path = moved[0].1.parent().unwrap().join("recovery.json");
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["version"], 1);
        let journaled: Vec<(PathBuf, PathBuf)> =
            serde_json::from_value(manifest["moves"].clone()).unwrap();
        assert_eq!(journaled, moved);
        assert_eq!(journaled[0].0, canonical_original);
        assert_eq!(
            std::fs::read(&journaled[0].1).unwrap(),
            b"original screenshot"
        );
    }

    #[test]
    fn no_clobber_move_preserves_both_files_when_destination_exists() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("recoverable.mkv");
        let destination = directory.path().join("new-recording.mkv");
        std::fs::write(&source, b"recoverable original").unwrap();
        std::fs::write(&destination, b"new recording").unwrap();
        assert!(move_file_noclobber(&source, &destination).is_err());
        assert_eq!(std::fs::read(&source).unwrap(), b"recoverable original");
        assert_eq!(std::fs::read(&destination).unwrap(), b"new recording");
    }

    #[cfg(unix)]
    #[test]
    fn library_and_trash_skip_redirected_paths() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let capture = directory.path().join("capture.png");
        let linked_file = directory.path().join("alias.png");
        let outside_capture = elsewhere.path().join("other.png");
        std::fs::write(&capture, b"original").unwrap();
        std::fs::write(&outside_capture, b"other").unwrap();
        symlink(&capture, &linked_file).unwrap();
        symlink(elsewhere.path(), directory.path().join("linked")).unwrap();
        assert_eq!(list_in(directory.path().to_owned()), vec![capture.clone()]);
        assert!(trash(&[linked_file], directory.path()).is_err());

        symlink(elsewhere.path(), directory.path().join(".trash")).unwrap();
        assert!(trash(std::slice::from_ref(&capture), directory.path()).is_err());
        assert!(trash_recovery(directory.path()).is_err());
        assert_eq!(std::fs::read(capture).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 1);
    }
    #[test]
    fn image_trash_includes_recovery_and_stale_batches_do_not_block_others() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let image = nested.join("capture.png");
        std::fs::write(&image, b"image").unwrap();
        let recovery = image_recovery_path(&image);
        std::fs::write(&recovery, b"editable original").unwrap();
        let mut moved = trash(&[image.clone()], dir.path()).unwrap();
        assert_eq!(moved.len(), 2);
        assert!(!image.exists() && !recovery.exists());
        std::fs::remove_dir(&nested).unwrap();
        restore(&mut moved).unwrap();
        assert_eq!(std::fs::read(&recovery).unwrap(), b"editable original");
        std::fs::remove_dir_all(&nested).unwrap();
        let other = dir.path().join("other.png");
        std::fs::write(&other, b"other").unwrap();
        trash(&[other], dir.path()).unwrap();
        std::fs::create_dir(dir.path().join(".trash/incomplete-batch")).unwrap();
        let recovered = trash_recovery(dir.path()).unwrap();
        assert_eq!(recovered.moves.len(), 1);
        assert_eq!(recovered.warnings.len(), 1);
    }

    #[test]
    fn journal_recovery_survives_session_loss_and_preserves_collision() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("capture.png");
        std::fs::write(&original, b"capture").unwrap();
        drop(trash(std::slice::from_ref(&original), directory.path()).unwrap());
        let mut recovered = recoverable_trash(directory.path()).unwrap();
        assert_eq!(recovered.len(), 1);
        std::fs::write(&original, b"new capture").unwrap();
        assert!(restore(&mut recovered).is_err());
        assert_eq!(std::fs::read(&original).unwrap(), b"new capture");
        assert_eq!(recoverable_trash(directory.path()).unwrap().len(), 1);
        std::fs::remove_file(&original).unwrap();
        restore(&mut recovered).unwrap();
        assert_eq!(std::fs::read(&original).unwrap(), b"capture");
        assert!(recoverable_trash(directory.path()).unwrap().is_empty());
    }

    #[test]
    fn persistent_restore_groups_editable_recovery_and_preflights_conflicts() {
        let directory = tempfile::tempdir().unwrap();
        let image = directory.path().join("capture.png");
        let editable = image_recovery_path(&image);
        std::fs::write(&image, b"original").unwrap();
        std::fs::write(&editable, b"edit").unwrap();
        trash(std::slice::from_ref(&image), directory.path()).unwrap();
        let mut entries = trash_recovery(directory.path()).unwrap().entries();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].len(), 2);

        std::fs::write(&image, b"conflict").unwrap();
        assert!(restore(&mut entries[0]).is_err());
        assert!(!editable.exists());
        std::fs::remove_file(&image).unwrap();
        restore(&mut entries[0]).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), b"original");
        assert_eq!(std::fs::read(&editable).unwrap(), b"edit");
    }
}
