//! What an import found, mapped and left out.

use std::{fmt::Write as _, path::PathBuf};

use serde::Serialize;

/// Which part of the `ShareX` setup an item is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// Reading the `ShareX` files.
    Files,
    /// Hotkeys and their task settings.
    Hotkeys,
    /// Upload destinations.
    Uploaders,
    /// Credentials.
    Secrets,
    /// Global settings (folders, naming, formats, default destinations).
    Settings,
    /// Capture/upload history.
    History,
}

impl Area {
    fn title(self) -> &'static str {
        match self {
            Self::Files => "Files",
            Self::Hotkeys => "Hotkeys",
            Self::Uploaders => "Uploaders",
            Self::Secrets => "Secrets",
            Self::Settings => "Settings",
            Self::History => "History",
        }
    }
}

/// What happened to one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Will be (or was) brought over.
    Mapped,
    /// Already present from an earlier import; nothing to do.
    Unchanged,
    /// Not brought over; `detail` says why.
    Skipped,
    /// Brought over with a caveat, or something to check.
    Warning,
}

impl Outcome {
    fn mark(self) -> &'static str {
        match self {
            Self::Mapped => "+",
            Self::Unchanged => "=",
            Self::Skipped => "-",
            Self::Warning => "!",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportItem {
    /// Section.
    pub area: Area,
    /// Outcome.
    pub outcome: Outcome,
    /// What it is about (`hotkey "Capture region"`, `ApplicationConfig.json`, ...).
    pub subject: String,
    /// Why / what it became. Never contains a secret value.
    pub detail: String,
}

/// The import report: findings plus a diff-like list of the changes to Kielbox's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The `ShareX` folder that was read.
    pub source: PathBuf,
    /// How it was found (`--path`, `PersonalPath.cfg`, default location).
    pub located_by: String,
    /// Findings, in the order they were made.
    pub items: Vec<ReportItem>,
    /// Changes the import makes: `+` added, `~` changed (`old -> new`).
    pub changes: Vec<String>,
    /// `true` once [`super::apply`] has written the changes.
    pub applied: bool,
}

impl Report {
    pub(crate) fn push(
        &mut self,
        area: Area,
        outcome: Outcome,
        subject: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.items.push(ReportItem {
            area,
            outcome,
            subject: subject.into(),
            detail: detail.into(),
        });
    }

    pub(crate) fn change(&mut self, line: impl Into<String>) {
        self.changes.push(line.into());
    }

    /// Number of items with `outcome`.
    pub fn count(&self, outcome: Outcome) -> usize {
        self.items.iter().filter(|i| i.outcome == outcome).count()
    }

    /// Plain-text rendering for the CLI and the desktop dialog.
    pub fn render(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "ShareX folder: {} ({})",
            self.source.display(),
            self.located_by
        );
        let mut areas: Vec<Area> = self.items.iter().map(|i| i.area).collect();
        areas.sort_unstable();
        areas.dedup();
        for area in areas {
            let _ = writeln!(s, "\n{}:", area.title());
            for i in self.items.iter().filter(|i| i.area == area) {
                if i.detail.is_empty() {
                    let _ = writeln!(s, "  {} {}", i.outcome.mark(), i.subject);
                } else {
                    let _ = writeln!(s, "  {} {}: {}", i.outcome.mark(), i.subject, i.detail);
                }
            }
        }
        let _ = writeln!(s, "\nChanges to Kielbox:");
        if self.changes.is_empty() {
            let _ = writeln!(
                s,
                "  (none; everything is already imported or nothing could be mapped)"
            );
        }
        for c in &self.changes {
            let _ = writeln!(s, "  {c}");
        }
        let _ = writeln!(
            s,
            "\n{} mapped, {} already present, {} skipped, {} warnings.",
            self.count(Outcome::Mapped),
            self.count(Outcome::Unchanged),
            self.count(Outcome::Skipped),
            self.count(Outcome::Warning)
        );
        s
    }
}
