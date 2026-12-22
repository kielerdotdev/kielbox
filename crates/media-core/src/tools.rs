//! Where FFmpeg's programs are run from.
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The folder beside the application that Windows packages install FFmpeg in.
const BUNDLED_FOLDER: &str = "ffmpeg";

/// What to launch for `name` (`ffmpeg`, `ffprobe` or `ffplay`): the program its `RCR_*`
/// variable names, else the copy installed with the application, else the bare name, which the
/// system looks up on `PATH`. A variable naming a missing program is not replaced by another
/// copy, so the choice fails where it can be seen.
pub fn program(name: &str) -> OsString {
    choose(name, override_for(name), bundled_folder().as_deref())
}

/// The program chosen explicitly through `RCR_FFMPEG`, `RCR_FFPROBE` or `RCR_FFPLAY`.
pub fn override_for(name: &str) -> Option<OsString> {
    std::env::var_os(format!("RCR_{}", name.to_ascii_uppercase()))
}

/// Where this application's own copy is, whether or not it was installed with one.
pub fn bundled_folder() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join(BUNDLED_FOLDER))
}

fn choose(name: &str, overridden: Option<OsString>, bundled: Option<&Path>) -> OsString {
    overridden
        .or_else(|| {
            let program = bundled?.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            program.is_file().then(|| program.into_os_string())
        })
        .unwrap_or_else(|| name.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_override_wins_then_the_bundled_copy_then_path() {
        let folder = std::env::temp_dir().join(format!("kielbox-tools-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let bundled = folder.join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&bundled, b"fixture only; never executed").unwrap();

        assert_eq!(choose("ffmpeg", None, Some(&folder)), bundled.as_os_str());
        assert_eq!(choose("ffprobe", None, Some(&folder)), "ffprobe", "each program on its own");
        assert_eq!(choose("ffmpeg", None, None), "ffmpeg");
        let missing = OsString::from("missing/ffmpeg");
        assert_eq!(
            choose("ffmpeg", Some(missing.clone()), Some(&folder)),
            missing,
            "a broken override is not silently replaced"
        );
        std::fs::remove_file(bundled).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
