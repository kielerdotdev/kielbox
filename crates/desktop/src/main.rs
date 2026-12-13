#![cfg_attr(not(test), deny(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro))]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod diagnostics_io;
mod features;
#[cfg(windows)]
mod elevated_disk;
#[cfg(windows)]
mod hotkeys;
#[cfg(windows)]
mod installation;
#[cfg(windows)]
mod installer_smoke;
mod library_scan;
mod preferences;
mod preferences_io;
#[cfg(windows)]
mod quick_recording;
mod recordings;
mod rune_annotation;
#[cfg(windows)]
mod rune_capture;
mod rune_editor;
mod rune_fixtures;
#[cfg(windows)]
mod rune_gpu;
#[cfg(windows)]
/// The verified installer to start once the GUI has shut down: (update, data folder,
/// relaunch Kielbox afterwards).
static PENDING_UPDATE: std::sync::Mutex<
    Option<(updates::PreparedUpdate, std::path::PathBuf, bool)>,
> = std::sync::Mutex::new(None);
mod rune_palette;
mod rune_screen_tools;
#[cfg(windows)]
mod rune_scrolling;
mod rune_sharex;
mod rune_shot;
mod rune_theme;
mod rune_thumbs;
mod rune_tools;
mod rune_ui;
mod rune_uploads;
#[cfg(windows)]
mod screencast_hud;
#[cfg_attr(not(windows), allow(dead_code))]
mod screencast_layout;
mod setup_diagnostics;
#[cfg(windows)]
mod single_instance;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod update_handoff;
#[cfg(windows)]
mod updates;
mod uploads;

fn main() {
    // Rune has an independent environment-triggered exporter. Kielbox owns consent
    // and exports through its settings-controlled pipeline instead.
    // SAFETY: this is the first action in main, before any application workers start.
    unsafe { std::env::set_var("RUNE_PERF", "0"); }
    #[cfg(windows)]
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(elevated_disk::ARG)) {
        elevated_disk::run();
        return;
    }
    let startup_started = std::time::Instant::now();
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--smoke-installed-status" | "--smoke-installed-check" | "--smoke-installed-update"
        )
    }) {
        if let Err(e) = installer_smoke::run(&args) {
            telemetry::startup_error(&e.to_string());
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| {
        a.starts_with("--smoke-")
            || a.starts_with("--eval-")
            || matches!(
                a.as_str(),
                "--ui-snapshot" | "--proof-seconds" | "--exit-after-proof"
            )
    }) {
        telemetry::startup_error("This retired desktop proof is unsupported. Use scripts/verify-rune.ps1 for Rune validation.");
        std::process::exit(2);
    }
    if args.iter().any(|a| a == "--shot-fixture") {
        let _guard = telemetry::init("").expect("Install fixture tracing");
        tracing::info_span!("app.fixture").in_scope(rune_shot::run_fixture);
        return;
    }
    let headless = rune::tooling::is_headless();
    #[cfg(windows)]
    let _instance = if headless || args.iter().any(|a| a == "--diagnose") {
        None
    } else {
        match single_instance::Guard::acquire() {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                single_instance::activate_existing();
                return;
            }
            Err(error) => {
                telemetry::startup_error(&error.to_string());
                show_windows_error("Kielbox could not start", &error.to_string());
                std::process::exit(1);
            }
        }
    };
    #[cfg(windows)]
    let mut startup_notice = None;
    #[cfg(windows)]
    if !headless {
        let mut workspace_selection = false;
        let startup = (|| -> Result<(), String> {
            let version = updates::installed_version()?;
            if let Some(notice) = update_handoff::check_startup(version.as_deref())? {
                startup_notice = Some(notice);
            }
            let managed = version.is_some();
            if let Err(error) = installation::initialize(managed, &args) {
                workspace_selection = installation::can_choose_workspace(managed);
                return Err(error);
            }
            Ok(())
        })();
        if let Err(error) = startup {
            telemetry::startup_error(&error.to_string());
            if !args.iter().any(|arg| arg == "--diagnose") {
                let retry = startup_recovery(error, workspace_selection);
                drop(_instance);
                if let Some(selected) = retry {
                    let launch = std::env::current_exe().and_then(|exe| {
                        let mut command = std::process::Command::new(exe);
                        if let Some(path) = selected {
                            command.arg("--working-directory").arg(path);
                        } else {
                            command.args(args.iter().skip(1));
                        }
                        command.spawn()
                    });
                    if let Err(error) = launch {
                        show_windows_error("Kielbox could not reopen", &error.to_string());
                    }
                }
                return;
            }
            std::process::exit(1);
        }
    }
    // Installation may change the workspace; load preferences only after that decision.
    let endpoint = if headless { String::new() } else { preferences::Preferences::load().otel_url };
    // The workspace is the current directory by now. Headless verification runs from
    // arbitrary folders, and --diagnose promises not to create folders: both keep stderr only.
    let file_logs = !headless && !args.iter().any(|a| a == "--diagnose");
    let log_dir = file_logs.then(|| std::path::absolute("logs").ok()).flatten();
    let (telemetry_guard, telemetry_failed) =
        match telemetry::init_with_log_dir(&endpoint, log_dir.as_deref()) {
            Ok(guard) => (guard, false),
            Err(_) => (
                telemetry::init_with_log_dir("", log_dir.as_deref()).expect("Install local tracing"),
                true,
            ),
        };
    telemetry::install_panic_hook(telemetry_guard.log_file().map(Into::into), |_| {});
    let session = tracing::info_span!("app.session");
    let entered = session.enter();
    tracing::info!(
        elapsed_ms = startup_started.elapsed().as_millis() as u64,
        log_file = ?telemetry_guard.log_file(),
        "startup initialized"
    );
    if telemetry_failed {
        tracing::warn!("Tracing unavailable; check the OTEL collector URL in Settings");
    }
    if let Some(error) = telemetry_guard.log_file_error() {
        tracing::warn!("{error}");
    }
    #[cfg(windows)]
    if let Some(notice) = &startup_notice {
        tracing::info!("{notice}");
    }
    if args.iter().any(|a| a == "--diagnose") {
        if args.iter().any(|a| a == "--export-profile") {
            // Every OS: the session profile needs no Windows-only checks.
            print_profile();
            return;
        }
        #[cfg(windows)]
        {
            let report = setup_diagnostics::collect(
                setup_diagnostics::Config::capture(recordings::root()),
                &toolkit::core::workflow::CancelToken::new(),
            );
            if args.iter().any(|a| a == "--human") {
                print_report(report.human_summary());
            } else {
                print_report(serde_json::to_string_pretty(&report).expect("Serialize diagnostics"));
            }
            if report.has_blocking_issues() {
                std::process::exit(1);
            }
        }
        return;
    }
    rune::tooling::set_app_id("dev.kielbox.Kielbox");
    let spec = rune::AppSpec {
        setup: Some(rune_ui::setup),
        poll: Some(rune_ui::poll),
        on_key: Some(rune_ui::on_key),
        scenes: &[
            ("cpu-fixture", |s| {
                s.go(rune_ui::Page::Capture);
                #[cfg(windows)]
                if s.headless {
                    s.capture.cpu_fixture();
                }
            }),
            ("gpu-fixture", |s| {
                s.go(rune_ui::Page::Capture);
                #[cfg(windows)]
                if s.headless {
                    s.capture.gpu_fixture();
                }
            }),
            ("library", |s| s.go(rune_ui::Page::Library)),
            ("library-fixture", rune_fixtures::library),
            ("editor-fixture", rune_fixtures::editor),
            ("uploads-settings-fixture", rune_fixtures::uploads_settings),
            ("uploads-fixture", rune_fixtures::uploads_cards),
            ("capture", |s| s.go(rune_ui::Page::Capture)),
            ("editor", |s| s.page = rune_ui::Page::Editor),
            ("disk", |s| s.go(rune_ui::Page::Disk)),
            ("tools", |s| s.go(rune_ui::Page::Tools)),
            ("settings", |s| s.go(rune_ui::Page::Settings)),
        ],
        min_size: Some((760.0, 540.0)),
        ..rune::AppSpec::new(
            "Kielbox",
            (1200.0, 800.0),
            rune_ui::State::new,
            rune_ui::view,
        )
    };
    let app = rune::App::new(spec)
        .titlebar(rune::Titlebar::new(rune_ui::TITLEBAR))
        .keep_running()
        .on_close(|s, tx| {
            if !s.preferences.close_to_tray || !s.has_tray() {
                s.request_quit(tx);
            }
        });
    let mut app = if headless {
        app.compositor(DesktopCompositor {
            logged: false,
            surface: None,
        })
    } else {
        app
    };
    let handle = app.handle();
    #[cfg(windows)]
    let shot = (!headless).then(|| rune_shot::install(&mut app));
    #[cfg(windows)]
    let recording_hud = (!headless).then(|| screencast_hud::install(&mut app));
    app.init(move || {
        let mut s = rune_ui::State::new();
        s.handle = Some(handle);
        #[cfg(windows)]
        {
            s.shot = shot;
            s.capture.set_hud(recording_hud);
            if let Some(notice) = startup_notice {
                s.notify(rune_ui::NoticeKind::Error, notice);
            }
        }
        s
    })
    .run();
    if let Err(error) = preferences::finish_pending() {
        tracing::error!("Settings shutdown: {error}");
        #[cfg(windows)]
        show_windows_error("Kielbox could not finish saving settings", &error);
        return;
    }
    #[cfg(windows)]
    if let Some((update, root, restart)) = PENDING_UPDATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    {
        if let Err(error) = update.apply_after_shutdown(restart, &root) {
            tracing::error!("Could not apply update: {error}");
            show_windows_error(
                "Kielbox update could not start",
                &format!("{error}\n\nReopen Kielbox to retry the update."),
            );
        }
    }
    drop(entered);
    drop(session);
    drop(telemetry_guard);
}

#[cfg(windows)]
fn show_windows_error(title: &str, message: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
        core::PCWSTR,
    };
    let title: Vec<_> = title.encode_utf16().chain([0]).collect();
    let message: Vec<_> = message.encode_utf16().chain([0]).collect();
    // Both strings are owned and terminated for the duration of the synchronous call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

#[cfg(windows)]
fn startup_recovery(error: String, allow_workspace: bool) -> Option<Option<std::path::PathBuf>> {
    use std::sync::{Arc, Mutex};
    struct Recovery {
        error: String,
        allow_workspace: bool,
        result: Arc<Mutex<Option<Option<std::path::PathBuf>>>>,
    }
    let result = Arc::new(Mutex::new(None));
    let receipt = result.clone();
    let spec = rune::AppSpec::new(
        "Kielbox startup recovery",
        (600.0, 330.0),
        || unreachable!("The recovery session supplies its initial state"),
        |s: &Recovery, _| {
            let mut actions = rune::row().gap(12.0).flex_wrap().child(
                rune::text("Retry")
                    .key("retry")
                    .role("button")
                    .focusable(true)
                    .padding(10.0)
                    .on_press_tx(|s: &mut Recovery, tx| {
                        *s.result.lock().unwrap() = Some(None);
                        tx.quit();
                    }),
            );
            if s.allow_workspace {
                actions = actions.child(
                    rune::text("Choose existing workspace…")
                        .key("workspace")
                        .role("button")
                        .focusable(true)
                        .padding(10.0)
                        .on_press_tx(|_: &mut Recovery, tx| {
                            tx.open_folder(
                                rune::FileDialogOptions::default(),
                                |s: &mut Recovery, outcome, tx| match outcome {
                                    Ok(Some(path)) => {
                                        *s.result.lock().unwrap() = Some(Some(path));
                                        tx.quit();
                                    }
                                    Err(error) => {
                                        s.error = format!("Could not choose a workspace: {error}")
                                    }
                                    _ => {}
                                },
                            );
                        }),
                );
            }
            rune::col()
                .w_full()
                .h_full()
                .padding(24.0)
                .gap(16.0)
                .child(
                    rune::text("Kielbox could not start")
                        .role("heading")
                        .level(1),
                )
                .child(
                    rune::text(s.error.clone())
                        .wrap()
                        .wrap_anywhere()
                        .role("alert"),
                )
                .child(actions)
        },
    );
    rune::App::new(spec).args([]).init(move || Recovery {
        error,
        allow_workspace,
        result: receipt,
    }).run();
    let response = result.lock().unwrap().take();
    response
}

#[cfg(windows)]
#[allow(clippy::print_stdout, reason = "--diagnose writes a requested report, not a log")]
fn print_report(report: impl std::fmt::Display) {
    println!("{report}");
}

/// `--diagnose --export-profile`: the detected desktop-session profile and backend plan as
/// redacted JSON (see docs/SETUP_DIAGNOSTICS.md). Probes Wayland globals; captures nothing.
#[allow(clippy::print_stdout, reason = "--diagnose writes a requested report, not a log")]
fn print_profile() {
    let mut profile = platform::session::SessionProfile::detect();
    platform::probe_capabilities(&mut profile);
    println!("{}", platform::session::ProfileExport::new(&profile).to_json());
}

struct DesktopCompositor {
    logged: bool,
    surface: Option<rune::NativeSurface>,
}
impl rune::Compositor<rune_ui::State> for DesktopCompositor {
    fn render(&mut self, f: &mut rune::Frame<'_, rune_ui::State>) {
        if f.rt.state.headless && !self.logged {
            self.surface = f.rt.surfaces.first().map(|d| d.surface.clone());
            self.logged = true;
        }
        f.draw_ui();
    }
}
impl Drop for DesktopCompositor {
    fn drop(&mut self) {
        if let Some(surface) = &self.surface {
            tracing::error!(
                "Kielbox native surface proof: {:?}; error={:?}",
                surface.counts(),
                surface.last_error()
            );
        }
    }
}
