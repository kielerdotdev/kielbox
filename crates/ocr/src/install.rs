//! Finding the models and the ONNX Runtime library.
//!
//! An OCR folder holds `det.onnx`, `rec.onnx` and normally `dict.txt` (see
//! `docs/OCR.md`). Folders are searched in order:
//!
//! 1. `KIELBOX_OCR_DIR`, when set to an absolute path;
//! 2. `ocr` next to the executable;
//! 3. the per-user data folder: `%LOCALAPPDATA%\Kielbox\ocr` on Windows,
//!    `~/Library/Application Support/Kielbox/ocr` on macOS and
//!    `$XDG_DATA_HOME/kielbox/ocr` (default `~/.local/share/kielbox/ocr`) elsewhere.
//!
//! The runtime library is looked up in the chosen OCR folder, then next to the
//! executable, and is only ever loaded by absolute path: a bare `onnxruntime.dll` would
//! let Windows pick up an unrelated (often older) copy from `System32`.

use crate::OcrError;
use std::path::{Path, PathBuf};

pub const DET_MODEL: &str = "det.onnx";
pub const REC_MODEL: &str = "rec.onnx";
pub const DICTIONARY: &str = "dict.txt";
pub const DIR_ENV: &str = "KIELBOX_OCR_DIR";

/// Runtime library file names for this platform, most specific first.
pub fn runtime_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["onnxruntime.dll"]
    } else if cfg!(target_os = "macos") {
        &["libonnxruntime.dylib"]
    } else {
        &["libonnxruntime.so", "libonnxruntime.so.1"]
    }
}

/// A complete installation: every path is absolute and existed when it was located.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub dir: PathBuf,
    pub det: PathBuf,
    pub rec: PathBuf,
    /// `None` when the recognition model embeds its dictionary (`character` metadata).
    pub dict: Option<PathBuf>,
    pub runtime: PathBuf,
}

/// The folders searched by default, in order. Relative `KIELBOX_OCR_DIR` values are
/// ignored.
pub fn default_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![];
    if let Some(dir) = std::env::var_os(DIR_ENV).map(PathBuf::from)
        && dir.is_absolute()
    {
        dirs.push(dir);
    }
    if let Some(exe) = exe_dir() {
        dirs.push(exe.join("ocr"));
    }
    if let Some(data) = user_data_dir() {
        dirs.push(data);
    }
    dirs
}

pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// The per-user OCR folder for this platform (the one documented for installs).
pub fn user_data_dir() -> Option<PathBuf> {
    let abs = |p: PathBuf| p.is_absolute().then_some(p);
    if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .and_then(abs)
            .map(|p| p.join("Kielbox").join("ocr"))
    } else {
        let home = std::env::var_os("HOME").map(PathBuf::from).and_then(abs);
        if cfg!(target_os = "macos") {
            home.map(|h| h.join("Library/Application Support/Kielbox/ocr"))
        } else {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .and_then(abs)
                .or_else(|| home.map(|h| h.join(".local/share")))
                .map(|d| d.join("kielbox").join("ocr"))
        }
    }
}

/// Picks the first folder with both models, then finds the runtime library in that
/// folder or `exe_dir`. The error lists what was searched.
pub fn locate(dirs: &[PathBuf], exe_dir: Option<&Path>) -> Result<Install, OcrError> {
    let mut searched = vec![];
    for dir in dirs {
        if !dir.is_absolute() {
            continue;
        }
        let det = dir.join(DET_MODEL);
        let rec = dir.join(REC_MODEL);
        if !(det.is_file() && rec.is_file()) {
            searched.push(dir.display().to_string());
            continue;
        }
        let dict = Some(dir.join(DICTIONARY)).filter(|p| p.is_file());
        let mut lib_dirs = vec![dir.as_path()];
        lib_dirs.extend(exe_dir.filter(|d| d.is_absolute()));
        let runtime = lib_dirs
            .iter()
            .flat_map(|d| runtime_names().iter().map(move |n| d.join(n)))
            .find(|p| p.is_file());
        let Some(runtime) = runtime else {
            return Err(OcrError::NotInstalled(format!(
                "models found in {} but no ONNX Runtime library ({}) there{}",
                dir.display(),
                runtime_names().join(" or "),
                exe_dir.map_or(String::new(), |d| format!(" or in {}", d.display()))
            )));
        };
        return Ok(Install {
            dir: dir.clone(),
            det,
            rec,
            dict,
            runtime,
        });
    }
    Err(OcrError::NotInstalled(if searched.is_empty() {
        "no OCR folder configured".into()
    } else {
        format!(
            "{DET_MODEL} and {REC_MODEL} not found in {}",
            searched.join(", ")
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kielbox-ocr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn missing_models_list_the_searched_folders() {
        let d = scratch("missing");
        let err = locate(&[d.join("a"), PathBuf::from("relative")], None).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, OcrError::NotInstalled(_)));
        assert!(msg.starts_with("OCR engine not installed"), "{msg}");
        assert!(
            msg.contains(&d.join("a").display().to_string()) && !msg.contains("relative"),
            "{msg}"
        );
        assert!(
            locate(&[], None)
                .unwrap_err()
                .to_string()
                .contains("no OCR folder")
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn models_without_runtime_are_not_installed() {
        let d = scratch("noruntime");
        touch(&d.join(DET_MODEL));
        touch(&d.join(REC_MODEL));
        let err = locate(std::slice::from_ref(&d), Some(&d.join("exe"))).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, OcrError::NotInstalled(_)), "{msg}");
        assert!(
            msg.contains("no ONNX Runtime library") && msg.contains(runtime_names()[0]),
            "{msg}"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn first_complete_folder_wins_and_runtime_may_sit_next_to_the_exe() {
        let d = scratch("found");
        let (a, b, exe) = (d.join("a"), d.join("b"), d.join("exe"));
        touch(&a.join(DET_MODEL)); // incomplete
        touch(&b.join(DET_MODEL));
        touch(&b.join(REC_MODEL));
        touch(&exe.join(runtime_names()[0]));
        let found = locate(&[a, b.clone()], Some(&exe)).unwrap();
        assert_eq!(found.dir, b);
        assert_eq!(found.dict, None);
        assert_eq!(found.runtime, exe.join(runtime_names()[0]));
        assert!(found.runtime.is_absolute());
        // A runtime in the OCR folder takes precedence, and a dictionary is picked up.
        touch(&b.join(runtime_names()[0]));
        touch(&b.join(DICTIONARY));
        let found = locate(std::slice::from_ref(&b), Some(&exe)).unwrap();
        assert_eq!(found.runtime, b.join(runtime_names()[0]));
        assert_eq!(found.dict, Some(b.join(DICTIONARY)));
        std::fs::remove_dir_all(d).unwrap();
    }
}
