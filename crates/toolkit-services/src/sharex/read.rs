//! Finding a `ShareX` settings folder and reading its files.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::{
    dpapi::{self, Unprotect},
    json,
    model::{ApplicationConfig, HistoryItem, HotkeysConfig, UploadersConfig},
    report::{Area, Outcome, Report},
};

/// The settings files the importer reads.
pub const APPLICATION_CONFIG: &str = "ApplicationConfig.json";
/// See [`APPLICATION_CONFIG`].
pub const UPLOADERS_CONFIG: &str = "UploadersConfig.json";
/// See [`APPLICATION_CONFIG`].
pub const HOTKEYS_CONFIG: &str = "HotkeysConfig.json";
const CONFIG_FILES: [&str; 3] = [APPLICATION_CONFIG, UPLOADERS_CONFIG, HOTKEYS_CONFIG];

/// A `ShareX` settings folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// The folder holding `ApplicationConfig.json` and friends.
    pub dir: PathBuf,
    /// How it was found, for the report.
    pub how: String,
}

fn looks_like_sharex(dir: &Path) -> bool {
    CONFIG_FILES.iter().any(|f| dir.join(f).is_file())
        || dir.join("History.json").is_file()
        || dir.join("History.db").is_file()
}

/// Expands `%NAME%` environment references, as `ShareX` does for `PersonalPath.cfg`.
fn expand_env(text: &str, env: &dyn Fn(&str) -> Option<OsString>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                if let Some(v) = env(name) {
                    out.push_str(&v.to_string_lossy());
                } else {
                    out.push('%');
                    out.push_str(name);
                    out.push('%');
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Reads a `PersonalPath.cfg` (one line: the data folder, absolute or relative to the
/// folder of the `.cfg`).
fn personal_path(cfg: &Path, env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let text = std::fs::read_to_string(cfg).ok()?;
    let line = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())?;
    let expanded = PathBuf::from(expand_env(line, env));
    Some(if expanded.is_absolute() {
        expanded
    } else {
        cfg.parent().unwrap_or(Path::new(".")).join(expanded)
    })
}

/// Finds the `ShareX` folder: `explicit` (a data folder, a folder holding `PersonalPath.cfg`, or
/// the `.cfg` itself), else the installed `ShareX`'s `PersonalPath.cfg`, else
/// `Documents\ShareX` in the user profile.
pub fn locate(explicit: Option<&Path>) -> Result<Located, String> {
    locate_with(explicit, &|k| std::env::var_os(k))
}

pub(crate) fn locate_with(
    explicit: Option<&Path>,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Result<Located, String> {
    if let Some(p) = explicit {
        let cfg = if p.is_file() {
            Some(p.to_path_buf())
        } else {
            Some(p.join("PersonalPath.cfg"))
        };
        if p.is_dir() && looks_like_sharex(p) {
            return Ok(Located {
                dir: p.to_path_buf(),
                how: "--path".into(),
            });
        }
        if let Some(cfg) = cfg.filter(|c| c.is_file())
            && let Some(dir) = personal_path(&cfg, env)
        {
            if looks_like_sharex(&dir) {
                return Ok(Located {
                    dir,
                    how: format!("PersonalPath.cfg in {}", p.display()),
                });
            }
            return Err(format!(
                "{} points to {}, which has no ShareX settings files",
                cfg.display(),
                dir.display()
            ));
        }
        if p.join("ShareX").is_dir() && looks_like_sharex(&p.join("ShareX")) {
            return Ok(Located {
                dir: p.join("ShareX"),
                how: "--path".into(),
            });
        }
        return Err(format!(
            "{} does not contain ShareX settings ({}); pass the folder that holds them",
            p.display(),
            CONFIG_FILES.join(", ")
        ));
    }
    let mut tried = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
        if let Some(base) = env(var) {
            let cfg = PathBuf::from(base).join("ShareX").join("PersonalPath.cfg");
            if cfg.is_file()
                && let Some(dir) = personal_path(&cfg, env)
                && looks_like_sharex(&dir)
            {
                return Ok(Located {
                    dir,
                    how: format!("{}", cfg.display()),
                });
            }
        }
    }
    for var in ["USERPROFILE", "HOME", "OneDrive"] {
        if let Some(home) = env(var) {
            let dir = PathBuf::from(home).join("Documents").join("ShareX");
            if looks_like_sharex(&dir) {
                return Ok(Located {
                    dir,
                    how: "default location".into(),
                });
            }
            tried.push(dir.display().to_string());
        }
    }
    Err(format!(
        "no ShareX settings found (looked in {}); pass the folder with --path",
        if tried.is_empty() {
            "no known location".to_owned()
        } else {
            tried.join(", ")
        }
    ))
}

/// Everything read from the folder.
#[derive(Debug, Default)]
pub struct Source {
    /// `ApplicationConfig.json`.
    pub app: Option<ApplicationConfig>,
    /// `UploadersConfig.json`.
    pub uploaders: Option<UploadersConfig>,
    /// `HotkeysConfig.json`.
    pub hotkeys: Option<HotkeysConfig>,
    /// History entries (`History.json` or `History.db`).
    pub history: Vec<HistoryItem>,
}

/// Decrypts every `DPAPI-marked` string in place. Failures are blanked and reported by path.
fn decrypt_tree(v: &mut Value, path: &str, dpapi: &dyn Unprotect, file: &str, report: &mut Report) {
    match v {
        Value::String(s) if s.starts_with(dpapi::PREFIX) => match dpapi::decrypt(s, dpapi) {
            Ok(Some(plain)) => {
                *s = plain;
                report.push(
                    Area::Secrets,
                    Outcome::Mapped,
                    format!("{file}: {path}"),
                    "decrypted (DPAPI)",
                );
            }
            Ok(None) => {}
            Err(why) => {
                s.clear();
                report.push(
                    Area::Secrets,
                    Outcome::Skipped,
                    format!("{file}: {path}"),
                    format!("left empty: {why}"),
                );
            }
        },
        Value::Array(items) => {
            for (i, item) in items.iter_mut().enumerate() {
                decrypt_tree(item, &format!("{path}[{i}]"), dpapi, file, report);
            }
        }
        Value::Object(map) => {
            for (k, item) in map.iter_mut() {
                let p = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                decrypt_tree(item, &p, dpapi, file, report);
            }
        }
        _ => {}
    }
}

/// Backup copies of `name` in `<dir>/Backup`, newest first.
fn backups(dir: &Path, name: &str) -> Vec<PathBuf> {
    let stem = name.trim_end_matches(".json").to_ascii_lowercase();
    let Ok(rd) = std::fs::read_dir(dir.join("Backup")) else {
        return Vec::new();
    };
    let mut found: Vec<(std::time::SystemTime, PathBuf)> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            let n = p
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            n.starts_with(&stem)
                && p.extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json"))
                && p.is_file()
        })
        .map(|p| {
            (
                p.metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH),
                p,
            )
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    found.into_iter().map(|(_, p)| p).collect()
}

fn parse_file<T: DeserializeOwned>(
    path: &Path,
    file: &str,
    dpapi: &dyn Unprotect,
    report: &mut Report,
) -> Result<T, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut value = json::parse(&text)?;
    if !value.is_object() {
        return Err("not a JSON object".into());
    }
    decrypt_tree(&mut value, "", dpapi, file, report);
    serde_json::from_value(value).map_err(|e| e.to_string())
}

fn read_config<T: DeserializeOwned>(
    dir: &Path,
    name: &str,
    dpapi: &dyn Unprotect,
    report: &mut Report,
) -> Option<T> {
    let main = dir.join(name);
    let problem = if main.is_file() {
        match parse_file(&main, name, dpapi, report) {
            Ok(v) => {
                report.push(Area::Files, Outcome::Mapped, name, "read");
                return Some(v);
            }
            Err(e) => format!("unreadable ({e})"),
        }
    } else {
        "not found".to_owned()
    };
    for backup in backups(dir, name) {
        let shown = format!(
            "Backup/{}",
            backup.file_name().unwrap_or_default().to_string_lossy()
        );
        if let Ok(v) = parse_file(&backup, &shown, dpapi, report) {
            report.push(
                Area::Files,
                Outcome::Warning,
                name,
                format!("{problem}; used {shown} instead"),
            );
            return Some(v);
        }
    }
    report.push(Area::Files, Outcome::Skipped, name, problem);
    None
}

/// Reads the settings and history files in `located.dir`. Problems go into `report`; this
/// never fails, so a partial setup still imports what it can.
pub fn read(located: &Located, dpapi: &dyn Unprotect, report: &mut Report) -> Source {
    let dir = &located.dir;
    let mut source = Source {
        app: read_config(dir, APPLICATION_CONFIG, dpapi, report),
        uploaders: read_config(dir, UPLOADERS_CONFIG, dpapi, report),
        hotkeys: read_config(dir, HOTKEYS_CONFIG, dpapi, report),
        history: Vec::new(),
    };
    read_history(dir, dpapi, report, &mut source.history);
    source
}

fn item_from(mut v: Value, dpapi: &dyn Unprotect, report: &mut Report) -> Option<HistoryItem> {
    if !v.is_object() {
        return None;
    }
    decrypt_tree(&mut v, "", dpapi, "History", report);
    serde_json::from_value(v).ok()
}

fn read_history(
    dir: &Path,
    dpapi: &dyn Unprotect,
    report: &mut Report,
    out: &mut Vec<HistoryItem>,
) {
    let db = dir.join("History.db");
    let json_file = dir.join("History.json");
    if db.is_file() {
        match sqlite_history(&db) {
            Ok((rows, table)) => {
                let n = rows.len();
                out.extend(rows.into_iter().filter_map(|r| item_from(r, dpapi, report)));
                report.push(
                    Area::Files,
                    Outcome::Warning,
                    "History.db",
                    format!("read {n} rows from SQLite table {table:?} by column name (best effort: this format is not verified against a real ShareX database)"),
                );
            }
            Err(e) => report.push(Area::Files, Outcome::Skipped, "History.db", e),
        }
    }
    if json_file.is_file() {
        match std::fs::read_to_string(&json_file) {
            Ok(text) => {
                let (values, problem) = json::parse_sequence(&text);
                let n = values.len();
                out.extend(
                    values
                        .into_iter()
                        .filter_map(|v| item_from(v, dpapi, report)),
                );
                match problem {
                    None => report.push(
                        Area::Files,
                        Outcome::Mapped,
                        "History.json",
                        format!("read {n} entries"),
                    ),
                    Some(e) => report.push(
                        Area::Files,
                        Outcome::Warning,
                        "History.json",
                        format!("read {n} entries, then stopped at an unreadable entry ({e})"),
                    ),
                }
            }
            Err(e) => report.push(Area::Files, Outcome::Skipped, "History.json", e.to_string()),
        }
    }
    if dir.join("History.xml").is_file() {
        report.push(
            Area::Files,
            Outcome::Skipped,
            "History.xml",
            "the XML history of very old ShareX versions is not supported",
        );
    }
    if !db.is_file() && !json_file.is_file() {
        report.push(
            Area::Files,
            Outcome::Skipped,
            "History",
            "no History.json or History.db",
        );
    }
}

/// Reads a `History.db`. The file is recognised by the SQLite header; the table is the first
/// one with a `DateTime` column and a `FilePath` or `URL` column, and rows are read by column
/// name into the same shape as `History.json` entries.
fn sqlite_history(path: &Path) -> Result<(Vec<Value>, String), String> {
    let mut header = [0u8; 16];
    {
        use std::io::Read as _;
        let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
        f.read_exact(&mut header)
            .map_err(|_| "too short to be a database".to_owned())?;
    }
    if &header != b"SQLite format 3\0" {
        return Err("not an SQLite database (unknown History.db format)".into());
    }
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("cannot open: {e}"))?;
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .map_err(|e| format!("cannot list tables: {e}"))?;
    for table in tables {
        let quoted = format!("\"{}\"", table.replace('"', "\"\""));
        let columns: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info({quoted})"))
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(1))?.collect())
            .map_err(|e| e.to_string())?;
        let has = |c: &str| columns.iter().any(|x| x.eq_ignore_ascii_case(c));
        if !(has("DateTime") && (has("FilePath") || has("URL"))) {
            continue;
        }
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {quoted}"))
            .map_err(|e| e.to_string())?;
        let names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
        let rows = stmt
            .query_map([], |r| {
                let mut obj = Map::new();
                for (i, name) in names.iter().enumerate() {
                    use rusqlite::types::ValueRef;
                    let v = match r.get_ref(i)? {
                        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
                        ValueRef::Integer(n) => Value::from(n),
                        ValueRef::Real(f) => Value::from(f),
                        ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                    };
                    // Columns are matched to the JSON names case-insensitively.
                    let key = [
                        "FileName",
                        "FilePath",
                        "DateTime",
                        "Type",
                        "Host",
                        "URL",
                        "ThumbnailURL",
                        "DeletionURL",
                        "ShortenedURL",
                        "Tags",
                    ]
                    .into_iter()
                    .find(|k| k.eq_ignore_ascii_case(name))
                    .map_or_else(|| name.clone(), str::to_owned);
                    // Tags may be stored as JSON text.
                    let v = match (key.as_str(), v) {
                        ("Tags", Value::String(s)) => json::parse(&s).unwrap_or(Value::Null),
                        (_, v) => v,
                    };
                    obj.insert(key, v);
                }
                Ok(Value::Object(obj))
            })
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .map_err(|e| format!("cannot read table {table:?}: {e}"))?;
        return Ok((rows, table));
    }
    Err("no table with DateTime and FilePath/URL columns (unknown History.db layout)".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_environment_references() {
        let env = |k: &str| (k == "USERPROFILE").then(|| OsString::from("C:\\Users\\a"));
        assert_eq!(
            expand_env("%USERPROFILE%\\ShareX", &env),
            "C:\\Users\\a\\ShareX"
        );
        assert_eq!(expand_env("%MISSING%\\x", &env), "%MISSING%\\x");
        assert_eq!(expand_env("100%", &env), "100%");
    }
}
