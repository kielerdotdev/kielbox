//! A size-bounded local log file and a panic hook that writes to it without the tracing
//! pipeline. Release desktop builds have no console, so this file is their only log.
use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Name of the active log file inside the log directory.
pub const FILE_NAME: &str = "kielbox.log";
/// Rotate the active file once it would grow past this many bytes.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Files kept in total: the active one plus `KEEP - 1` rotated ones (`kielbox.1.log`, ...).
pub const KEEP: usize = 4;

/// Appends whole records to `<dir>/<stem>.log` and rotates it to `<stem>.1.log` (shifting
/// older files up, deleting the oldest) before a record would exceed `max_bytes`.
/// Only the non-blocking log worker writes through this, so it needs no lock.
#[derive(Debug)]
pub struct RotatingFile {
    dir: PathBuf,
    stem: String,
    max_bytes: u64,
    keep: usize,
    file: Option<File>,
    written: u64,
}

impl RotatingFile {
    /// Creates the directory and opens (appends to) the active file.
    pub fn open(dir: &Path, stem: &str, max_bytes: u64, keep: usize) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut this = Self {
            dir: dir.to_path_buf(),
            stem: stem.to_owned(),
            max_bytes: max_bytes.max(1),
            keep: keep.max(1),
            file: None,
            written: 0,
        };
        this.reopen()?;
        Ok(this)
    }

    /// The active file's path.
    pub fn path(&self) -> PathBuf {
        self.numbered(0)
    }

    fn numbered(&self, index: usize) -> PathBuf {
        if index == 0 {
            self.dir.join(format!("{}.log", self.stem))
        } else {
            self.dir.join(format!("{}.{index}.log", self.stem))
        }
    }

    fn reopen(&mut self) -> io::Result<()> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path())?;
        self.written = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        // Close first: Windows cannot rename a file this handle still holds open for writing
        // in every sharing mode, and a closed handle costs nothing.
        self.file = None;
        let _ = std::fs::remove_file(self.numbered(self.keep - 1));
        for index in (0..self.keep - 1).rev() {
            let from = self.numbered(index);
            if from.exists() {
                std::fs::rename(&from, self.numbered(index + 1))?;
            }
        }
        if self.keep == 1 {
            let _ = std::fs::remove_file(self.path());
        }
        self.reopen()
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            // A failed rotation keeps appending to whatever is open rather than losing logs.
            if self.rotate().is_err() && self.file.is_none() {
                self.reopen()?;
            }
        }
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                self.reopen()?;
                self.file.as_mut().expect("reopened log file")
            }
        };
        file.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), File::flush)
    }
}

/// A file the panic hook appends to. Past this size it is moved aside to `<name>.old` first,
/// so a separate panic file stays bounded; above the rotating log's own threshold, so it never
/// fires for the active `kielbox.log`.
const PANIC_FILE_LIMIT: u64 = 2 * MAX_BYTES;

/// Installs a panic hook that appends the panic, its location, thread and a forced backtrace
/// as one JSON line to `log` (when given), calls `notify` with the panic text, then runs the
/// previously installed hook (by default: the standard stderr message, then abort/unwind).
///
/// The record is written synchronously with its own file handle: the non-blocking tracing
/// writer would lose it when `panic = "abort"` ends the process, and going through the
/// subscriber could re-enter whatever just panicked. No application lock is taken.
pub fn install_panic_hook<F>(log: Option<PathBuf>, notify: F)
where
    F: Fn(&str) + Send + Sync + 'static,
{
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let text = info.to_string();
        if let Some(path) = &log {
            let _ = append_record(path, &panic_record(info, &backtrace));
        }
        notify(&text);
        previous(info);
    }));
}

fn panic_record(
    info: &std::panic::PanicHookInfo<'_>,
    backtrace: &std::backtrace::Backtrace,
) -> String {
    let payload = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "Box<dyn Any>".to_owned());
    let thread = std::thread::current();
    serde_json::json!({
        "time_unix_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
        "level": "ERROR", "target": "panic",
        "spans": ["app.panic"],
        "fields": {
            "message": payload,
            "location": info.location().map(ToString::to_string),
            "thread": thread.name().unwrap_or("unnamed"),
            "backtrace": backtrace.to_string(),
        },
    })
    .to_string()
}

fn append_record(path: &Path, line: &str) -> io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > PANIC_FILE_LIMIT) {
        let mut old = path.as_os_str().to_owned();
        old.push(".old");
        let _ = std::fs::rename(path, old);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    // One write call per record keeps concurrent appenders from interleaving inside a line.
    let mut record = String::with_capacity(line.len() + 1);
    record.push_str(line);
    record.push('\n');
    file.write_all(record.as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kielbox-telemetry-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn rotation_keeps_a_bounded_number_of_whole_records() {
        let dir = temp_dir("rotate");
        let mut file = RotatingFile::open(&dir, "app", 25, 3).unwrap();
        for index in 0..10 {
            file.write_all(format!("record {index:02}\n").as_bytes())
                .unwrap();
        }
        file.flush().unwrap();
        assert_eq!(names(&dir), ["app.1.log", "app.2.log", "app.log"]);
        // 10 bytes per record, 25-byte limit: two records per file, newest in app.log.
        assert_eq!(
            std::fs::read_to_string(dir.join("app.log")).unwrap(),
            "record 08\nrecord 09\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("app.1.log")).unwrap(),
            "record 06\nrecord 07\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("app.2.log")).unwrap(),
            "record 04\nrecord 05\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reopening_appends_and_counts_existing_bytes() {
        let dir = temp_dir("reopen");
        RotatingFile::open(&dir, "app", 25, 2)
            .unwrap()
            .write_all(b"first 01\n")
            .unwrap();
        let mut file = RotatingFile::open(&dir, "app", 25, 2).unwrap();
        file.write_all(b"second 2\n").unwrap();
        assert_eq!(names(&dir), ["app.log"]);
        file.write_all(b"third 03\n").unwrap();
        assert_eq!(names(&dir), ["app.1.log", "app.log"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("app.1.log")).unwrap(),
            "first 01\nsecond 2\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_oversized_record_is_written_whole() {
        let dir = temp_dir("oversized");
        let mut file = RotatingFile::open(&dir, "app", 4, 2).unwrap();
        file.write_all(b"longer than the limit\n").unwrap();
        file.write_all(b"next\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("app.1.log")).unwrap(),
            "longer than the limit\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("app.log")).unwrap(),
            "next\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_in_place_of_the_directory_is_an_error() {
        let dir = temp_dir("not-a-dir");
        std::fs::write(&dir, b"file").unwrap();
        assert!(RotatingFile::open(&dir, "app", 10, 2).is_err());
        std::fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn panic_records_are_appended_as_json_lines() {
        let dir = temp_dir("panic");
        let path = dir.join("panic.log");
        // Build a record from a real PanicHookInfo by panicking under a temporary hook.
        let backtrace = std::backtrace::Backtrace::force_capture();
        let (tx, rx) = std::sync::mpsc::channel();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = tx.send(panic_record(info, &backtrace));
        }));
        let _ = std::panic::catch_unwind(|| panic!("worker {} failed", 7));
        std::panic::set_hook(previous);
        let result = rx.recv().unwrap();
        append_record(&path, &result).unwrap();
        append_record(&path, &result).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let value: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(value["level"], "ERROR");
        assert_eq!(value["fields"]["message"], "worker 7 failed");
        assert!(value["fields"]["location"]
            .as_str()
            .unwrap()
            .contains("log_file.rs"));
        assert!(value["fields"]["backtrace"].is_string());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_oversized_panic_file_is_moved_aside() {
        let dir = temp_dir("panic-limit");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("panic.log");
        std::fs::write(&path, vec![b'x'; PANIC_FILE_LIMIT as usize + 1]).unwrap();
        append_record(&path, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}\n");
        assert!(dir.join("panic.log.old").is_file());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
