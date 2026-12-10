//! Settings -> Storage -> "Import from ShareX…": preview the import report, then apply it.
//!
//! The import itself lives in `toolkit_services::sharex`; this is only the minimal UI. It
//! imports into the shared workflow settings (`settings.toml`, the uploaders folder, the OS
//! credential store and the history database) used by the `ssx` CLI and background app. It
//! does not change Kielbox desktop shortcuts or preferences.

use std::{path::PathBuf, sync::mpsc};

use rune::{El, col, row};
use telemetry::ThreadBuilderExt as _;
use toolkit::{
    core::{
        history::History,
        settings::{Paths, Settings},
    },
    services::{
        LayeredSecretStore,
        sharex::{self, ImportPlan, Options, Report, SystemDpapi, Target},
    },
};

use crate::{
    rune_theme::{self as theme, Btn},
    rune_ui::State,
};

enum Msg {
    Preview(Result<ImportPlan, String>),
    Applied(Result<Report, String>),
}

/// The import's UI state.
#[derive(Default)]
pub struct SharexImport {
    running: Option<mpsc::Receiver<Msg>>,
    plan: Option<ImportPlan>,
    /// The report text being shown (preview or result).
    text: Option<String>,
    error: Option<String>,
    applied: bool,
}

fn paths() -> Result<Paths, String> {
    Paths::discover().map_err(|e| e.to_string())
}

fn build_preview(dir: Option<PathBuf>) -> Result<ImportPlan, String> {
    let located = sharex::locate(dir.as_deref())?;
    let paths = paths()?;
    let settings = Settings::load(&paths.settings_file())
        .map_err(|e| e.to_string())?
        .settings;
    // Preview writes nothing: an existing history is opened for de-duplication only.
    let history = if paths.history_db().is_file() {
        History::open(&paths.history_db()).map_err(|e| e.to_string())?
    } else {
        History::open_in_memory().map_err(|e| e.to_string())?
    };
    Ok(sharex::preview(
        &located,
        &settings,
        &paths.config_dir,
        Some(&history),
        Options::default(),
        &SystemDpapi,
    ))
}

fn run_apply(plan: ImportPlan) -> Result<Report, String> {
    let paths = paths()?;
    paths.ensure().map_err(|e| e.to_string())?;
    let history = History::open(&paths.history_db()).map_err(|e| e.to_string())?;
    let open_store = LayeredSecretStore::open;
    sharex::apply(
        plan,
        &Target {
            settings_file: paths.settings_file(),
            config_dir: paths.config_dir.clone(),
            history: Some(&history),
            open_store: &open_store,
        },
    )
    .map_err(|e| e.to_string())
}

impl SharexImport {
    fn spawn(&mut self, wake: rune::Waker, job: impl FnOnce() -> Msg + Send + 'static) {
        if self.running.is_some() {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        self.error = None;
        match std::thread::Builder::new()
            .name("kielbox-sharex-import".into())
            .spawn_traced(move || {
                let _ = tx.send(job());
                wake();
            }) {
            Ok(_) => self.running = Some(rx),
            Err(e) => self.error = Some(format!("Could not start the import. Try again. {e}")),
        }
    }

    /// Reads the ShareX folder (`None`: find it) and shows the report. Writes nothing.
    pub fn preview(&mut self, dir: Option<PathBuf>, wake: rune::Waker) {
        self.plan = None;
        self.text = None;
        self.applied = false;
        self.spawn(wake, move || Msg::Preview(build_preview(dir)));
    }

    /// Applies the previewed plan.
    pub fn apply(&mut self, wake: rune::Waker) {
        if let Some(plan) = self.plan.take() {
            self.spawn(wake, move || Msg::Applied(run_apply(plan)));
        }
    }

    /// Forgets the preview.
    pub fn discard(&mut self) {
        self.plan = None;
        self.text = None;
        self.error = None;
        self.applied = false;
    }

    /// Picks up a finished preview/apply. `true` if the view changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.running else {
            return false;
        };
        match rx.try_recv() {
            Ok(Msg::Preview(Ok(plan))) => {
                self.text = Some(plan.report.render());
                let blocking = plan.blocking_issues();
                if !blocking.is_empty() {
                    self.error = Some(format!(
                        "This import cannot be applied: {}",
                        blocking.join("; ")
                    ));
                } else if plan.has_changes() {
                    self.plan = Some(plan);
                }
            }
            Ok(Msg::Applied(Ok(report))) => {
                self.text = Some(report.render());
                self.applied = true;
            }
            Ok(Msg::Preview(Err(e)) | Msg::Applied(Err(e))) => self.error = Some(e),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.error = Some("The import stopped unexpectedly. Try again.".into());
            }
            Err(mpsc::TryRecvError::Empty) => return false,
        }
        self.running = None;
        true
    }
}

/// The Storage-page section.
pub fn view(s: &State) -> El {
    let im = &s.sharex;
    let busy = im.running.is_some();
    let buttons = row()
        .gap(8.0)
        .child(
            Btn::new("sharex-find", "Import from ShareX…")
                .disabled(busy)
                .on(|s, _| s.sharex.preview(None, s.wake.clone()))
                .build(),
        )
        .child(
            Btn::new("sharex-choose", "Choose folder…")
                .disabled(busy)
                .on(|_, tx| {
                    tx.open_folder(
                        rune::FileDialogOptions::default(),
                        |s: &mut State, result, _| match result {
                            Ok(Some(path)) => s.sharex.preview(Some(path), s.wake.clone()),
                            Ok(None) => {}
                            Err(e) => s.sharex.error = Some(e.to_string()),
                        },
                    )
                })
                .build(),
        );
    let mut section = col().w_full().gap(8.0).child(theme::setting(
        "ShareX settings",
        Some(
            "Bring hotkeys, uploaders, credentials and history over from ShareX. ShareX's files are only read; you see a report before anything changes. Imports into the shared workflow settings used by the ssx command line; desktop shortcuts are not changed.",
        ),
        buttons,
        true,
    ));
    if busy {
        section = section.child(theme::small("Reading ShareX settings…").role("status"));
    }
    if let Some(error) = &im.error {
        section = section.child(theme::small(error.clone()).role("alert"));
    }
    if let Some(text) = &im.text {
        let mut report = col().key("sharex-report").gap(2.0).py(8.0);
        for line in text.lines().take(400) {
            report = report.child(theme::small(line.to_owned()));
        }
        section = section.child(report);
        let mut actions = row().gap(8.0);
        if im.plan.is_some() {
            actions = actions.child(
                Btn::new("sharex-apply", "Apply import")
                    .primary()
                    .disabled(busy)
                    .on(|s, _| s.sharex.apply(s.wake.clone()))
                    .build(),
            );
        }
        actions = actions.child(
            Btn::new(
                "sharex-discard",
                if im.applied || im.plan.is_none() {
                    "Close"
                } else {
                    "Discard"
                },
            )
            .disabled(busy)
            .on(|s, _| s.sharex.discard())
            .build(),
        );
        if im.applied {
            section = section.child(
                theme::small(
                    "Import applied. The previous settings file was kept as settings.toml.bak.",
                )
                .role("status"),
            );
        }
        section = section.child(actions);
    }
    section
}
