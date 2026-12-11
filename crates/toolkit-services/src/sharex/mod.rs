//! One-way import of an existing `ShareX` setup.
//!
//! `ShareX` keeps its settings as JSON in `Documents\ShareX` (or wherever an installed `ShareX`'s
//! `PersonalPath.cfg` points): `ApplicationConfig.json`, `UploadersConfig.json`,
//! `HotkeysConfig.json`, and history in `History.json` (newer versions: `History.db`). The
//! importer reads them (falling back to the copies in `Backup\`), maps what Kielbox
//! supports and reports everything else. It never writes to the `ShareX` folder, and
//! Kielbox's settings layout does not depend on `ShareX`'s: the result is ordinary Kielbox
//! workflows, uploaders, keyring secrets and history rows.
//!
//! Two steps, so nothing changes without the user seeing it first:
//!
//! 1. [`preview`] reads and maps, and returns an [`ImportPlan`] with the [`Report`] (what is
//!    mapped, skipped and why, plus a diff-like list of changes). Nothing is written.
//! 2. [`apply`] writes the plan: secrets to the OS credential store, custom uploaders through
//!    the `.sxcu` import, settings through [`Settings::save`] (which keeps a `.bak`), history
//!    rows. It refuses if the settings file changed since the preview.
//!
//! Re-running is idempotent: what an earlier import already added is recognised and left
//! alone ("already present"); a *different* item with a taken name gets a `-2` suffix.

mod dpapi;
mod json;
mod keys;
mod map;
mod model;
mod read;
mod report;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use upload::SecretStore as _;
use workflows::{
    history::History,
    settings::{Settings, Severity},
};

pub use dpapi::{SystemDpapi, Unprotect};
pub use map::Options;
pub use read::{Located, locate};
pub use report::{Area, Outcome, Report, ReportItem};

use crate::{secrets::LayeredSecretStore, upload::sxcu_files};

/// A previewed import, ready for [`apply`].
pub struct ImportPlan {
    /// What was found and what will change.
    pub report: Report,
    base: Settings,
    settings: Settings,
    sxcu: Vec<map::PlannedSxcu>,
    secrets: Vec<map::PlannedSecret>,
    history: Vec<workflows::history::NewEntry>,
}

impl std::fmt::Debug for ImportPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportPlan")
            .field("changes", &self.report.changes)
            .field("secrets", &self.secrets.len())
            .finish_non_exhaustive()
    }
}

impl ImportPlan {
    /// `true` if applying would change anything.
    pub fn has_changes(&self) -> bool {
        self.settings != self.base
            || !self.sxcu.is_empty()
            || self.secrets.iter().any(|s| !s.refresh)
            || !self.history.is_empty()
    }

    /// The settings as they would be saved.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Reasons the resulting settings cannot be saved (validation errors). [`apply`] refuses
    /// while this is not empty.
    pub fn blocking_issues(&self) -> Vec<String> {
        self.settings
            .validate()
            .into_iter()
            .filter(|i| i.severity == Severity::Error)
            .map(|i| i.to_string())
            .collect()
    }
}

/// Reads the `ShareX` folder and maps it onto `base` (the current Kielbox settings). Writes
/// nothing. `history` is the Kielbox history database used to skip entries imported before;
/// `None` skips the history import.
pub fn preview(
    located: &Located,
    base: &Settings,
    config_dir: &Path,
    history: Option<&History>,
    options: Options,
    dpapi: &dyn Unprotect,
) -> ImportPlan {
    let mut report = Report {
        source: located.dir.clone(),
        located_by: located.how.clone(),
        ..Report::default()
    };
    let source = read::read(located, dpapi, &mut report);
    let planned = map::map(&source, base, config_dir, history, options, &mut report);
    ImportPlan {
        report,
        base: base.clone(),
        settings: planned.settings,
        sxcu: planned.sxcu,
        secrets: planned.secrets,
        history: planned.history,
    }
}

/// Removes references to the uploader `name` (which could not be imported): global
/// destinations go back to their value in `base`, workflow overrides are cleared. Returns how
/// many references were removed.
fn unlink_uploader(settings: &mut Settings, base: &Settings, name: &str) -> usize {
    let mut n = 0;
    let d = &mut settings.destinations;
    let b = &base.destinations;
    for (slot, old) in [
        (&mut d.image, &b.image),
        (&mut d.text, &b.text),
        (&mut d.file, &b.file),
        (&mut d.video, &b.video),
        (&mut d.url_shortener, &b.url_shortener),
    ] {
        if slot.as_deref() == Some(name) {
            slot.clone_from(old);
            n += 1;
        }
    }
    for w in &mut settings.workflows {
        let o = &mut w.destination;
        for slot in [
            &mut o.image,
            &mut o.text,
            &mut o.file,
            &mut o.video,
            &mut o.url_shortener,
        ] {
            if slot.as_deref() == Some(name) {
                *slot = None;
                n += 1;
            }
        }
    }
    n
}

/// Where [`apply`] writes.
#[allow(missing_debug_implementations)]
pub struct Target<'a> {
    /// `settings.toml`.
    pub settings_file: PathBuf,
    /// The config directory (`uploaders/*.sxcu` live here).
    pub config_dir: PathBuf,
    /// Kielbox's history database, if history should be imported.
    pub history: Option<&'a History>,
    /// Opens the credential store (the OS keyring in production).
    pub open_store: &'a dyn Fn() -> LayeredSecretStore,
}

/// Why [`apply`] wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// The settings file changed after the preview.
    #[error("the Kielbox settings changed since the preview; preview the import again")]
    Stale,
    /// The result would not pass validation.
    #[error("the imported settings cannot be saved:\n  {}", .0.join("\n  "))]
    Invalid(Vec<String>),
    /// Reading or writing settings failed.
    #[error(transparent)]
    Settings(#[from] workflows::settings::SettingsError),
}

/// Writes `plan`. Returns the report with what actually happened appended. Items that fail
/// individually (one custom uploader, one secret) are reported and do not stop the rest.
pub fn apply(plan: ImportPlan, target: &Target<'_>) -> Result<Report, ApplyError> {
    let ImportPlan {
        mut report,
        base,
        mut settings,
        sxcu,
        secrets,
        history,
    } = plan;
    let current = Settings::load(&target.settings_file)?.settings;
    if current != base {
        return Err(ApplyError::Stale);
    }
    let blocking: Vec<String> = settings
        .validate()
        .into_iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| i.to_string())
        .collect();
    if !blocking.is_empty() {
        return Err(ApplyError::Invalid(blocking));
    }

    if !secrets.is_empty() {
        let store = (target.open_store)();
        let persistent = store.status().persistent;
        for s in &secrets {
            if s.refresh {
                // Earlier import: only fill in what is missing, never prompt about it.
                let missing = persistent && matches!(store.get(&s.key), Ok(None));
                if missing && store.set(&s.key, &s.value).is_ok() {
                    report.push(
                        Area::Secrets,
                        Outcome::Mapped,
                        s.key.clone(),
                        "stored (it was missing)",
                    );
                }
                continue;
            }
            if !persistent {
                report.push(
                    Area::Secrets,
                    Outcome::Skipped,
                    s.key.clone(),
                    format!("no OS credential store is available; set it later with `ssx uploaders secret set {}`", s.key),
                );
            } else if let Err(e) = store.set(&s.key, &s.value) {
                report.push(
                    Area::Secrets,
                    Outcome::Skipped,
                    s.key.clone(),
                    format!("not stored: {e}"),
                );
            }
        }
    }

    for item in &sxcu {
        let result = tempfile::Builder::new()
            .prefix("sharex-import-")
            .tempdir_in(&target.config_dir)
            .or_else(|_| {
                std::fs::create_dir_all(&target.config_dir)?;
                tempfile::Builder::new()
                    .prefix("sharex-import-")
                    .tempdir_in(&target.config_dir)
            })
            .map_err(|e| e.to_string())
            .and_then(|dir| {
                let src = dir.path().join(format!("{}.sxcu", item.name));
                std::fs::write(&src, &item.json).map_err(|e| e.to_string())?;
                sxcu_files::import_with_store(
                    &target.config_dir,
                    &src,
                    Some(&item.name),
                    false,
                    target.open_store,
                )
                .map_err(|e| e.to_string())
            });
        match result {
            Ok(imported) => {
                for w in imported.warnings {
                    report.push(Area::Uploaders, Outcome::Warning, item.name.clone(), w);
                }
            }
            Err(e) => {
                let unlinked = unlink_uploader(&mut settings, &base, &item.name);
                report.push(
                    Area::Uploaders,
                    Outcome::Skipped,
                    item.name.clone(),
                    format!(
                        "could not be written ({e}); {unlinked} destination(s) that would have used it were left as they were"
                    ),
                );
            }
        }
    }

    if settings != base {
        settings.save(&target.settings_file)?;
    }

    if let Some(h) = target.history {
        let mut failed = 0usize;
        for entry in &history {
            if h.insert(entry).is_err() {
                failed += 1;
            }
        }
        if failed > 0 {
            report.push(
                Area::History,
                Outcome::Skipped,
                "history entries",
                format!("{failed} could not be written"),
            );
        }
    }
    report.applied = true;
    Ok(report)
}
