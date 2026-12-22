//! Desktop settings composition; capability selection lives in feature_controls.
use super::*;
/// Each section's name, and what else people call the settings in it, for search.
pub(crate) const SECTIONS: [(&str, &str); 8] = [
    ("Capture", "resolution fps frame rate quality bitrate replay length scrolling video"),
    ("Audio", "microphone desktop sound noise clean up device"),
    ("Shortcuts", "hotkeys keyboard keys bindings print screen"),
    ("Storage", "folder location workspace data import sharex"),
    ("App", "updates version tray startup close network proxy tracing telemetry"),
    ("Uploads", "immich share link album server cloud"),
    ("Diagnostics", "checks ffmpeg ffprobe setup troubleshoot problems"),
    ("Features", "enable disable tools turn off"),
];
pub(super) const SHORTCUTS: [&str; 7] = [
    "Turn replay on or off",
    "Save replay",
    "Start or stop recording",
    "Screenshot region",
    "Screenshot screen",
    "Screenshot window",
    "Quick screencast",
];

pub(super) fn view(s: &State) -> El {
    let mut nav = col()
        .key("settings-nav")
        .role("tablist")
        .label("Settings sections")
        .w(200.0)
        .gap(2.0)
        .child(theme::h1("Settings").px(10.0).pb(14.0));
    for (i, (title, _)) in SECTIONS.iter().enumerate() {
        let on = s.settings_tab == i;
        nav = nav.child(
            row()
                .key(format!("settings-tab-{i}"))
                .role("tab")
                .label(title.to_string())
                .checked(on)
                .focusable(true)
                .h(32.0)
                .px(10.0)
                .center_y()
                .radius(6.0)
                .fill(if on {
                    theme::c(theme::BG3)
                } else {
                    Color::TRANSPARENT
                })
                .hover(theme::white(0.05))
                .on_press(move |s: &mut State| s.settings_tab = i)
                .child(
                    text(title.to_string())
                        .font(rune::TextStyle::new(13.5, 440.0).lh(18.0))
                        .color(theme::c(theme::T1)),
                ),
        );
    }
    let section = match s.settings_tab {
        1 => settings_audio(s),
        2 => settings_shortcuts(s),
        3 => settings_storage(s),
        4 => settings_app(s),
        5 => crate::rune_uploads::settings(s),
        6 => settings_diagnostics(s),
        7 => feature_controls::settings(s),
        _ => settings_capture(s),
    };
    row()
        .grow(1.0)
        .min_h(0.0)
        .pt(22.0)
        .px(32.0)
        .gap(48.0)
        .items_start()
        .child(nav)
        .child(scroll(
            col()
                .grow(1.0)
                .min_w(0.0)
                .max_w(760.0)
                .pt(4.0)
                .pb(40.0)
                .gap(36.0)
                .child(section),
        ))
}

pub(crate) fn settings_header(title: &str, accessory: Option<El>) -> El {
    let mut line = row()
        .w_full()
        .pb(6.0)
        .gap(12.0)
        .center_y()
        .child(theme::h2(title).grow(1.0));
    if let Some(a) = accessory {
        line = line.child(a);
    }
    line
}

fn settings_diagnostics(s: &State) -> El {
    let checks = &s.diagnostics;
    let action = if let Some((cancel, _)) = &checks.running {
        let cancelled = cancel.is_cancelled();
        Btn::new("cancel-setup-checks", if cancelled { "Cancelling…" } else { "Cancel checks" })
            .disabled(cancelled)
            .on(|s, _| {
                if let Some((cancel, _)) = &s.diagnostics.running {
                    cancel.cancel();
                }
            })
            .build()
    } else {
        Btn::new("run-setup-checks", "Run checks").primary()
            .on(|s, _| s.diagnostics.start(
                diagnostics::Config::capture(s.preferences.folder.clone()),
                s.wake.clone(),
            ))
            .build()
    };
    let mut section = col().w_full().gap(12.0)
        .child(settings_header("Installation diagnostics", Some(action)))
        .child(theme::small("Check FFmpeg, FFprobe, and data folders. No media is captured or encoded."));
    if checks.running.is_some() {
        section = section.child(theme::small("Running installation checks…").role("status"));
    }
    if let Some(error) = &checks.error {
        section = section.child(theme::small(error.clone()).role("alert"));
    }
    if let Some(report) = &checks.report {
        for check in &report.checks {
            let (status, tint) = match check.status {
                diagnostics::Status::Ready => ("Ready", theme::ACCENT),
                diagnostics::Status::Warning => ("Check", theme::BUSY),
                diagnostics::Status::Error => ("Needs attention", theme::REC_T),
                diagnostics::Status::NotVerified => ("Not tested", theme::T2),
                diagnostics::Status::Cancelled => ("Cancelled", theme::T2),
            };
            let mut item = col().key(format!("setup-{}", check.id)).gap(4.0).py(8.0)
                .child(theme::small(status).color(theme::c(tint)))
                .child(theme::t1(check.summary.clone()));
            if let Some(path) = &check.path {
                item = item.child(theme::small(path.display().to_string()));
            }
            if let Some(action) = &check.action {
                item = item.child(theme::small(action.clone()));
            }
            section = section.child(item);
        }
    }
    section
}

fn settings_capture(s: &State) -> El {
    let p = &s.preferences;
    let (status, _) = capture_status(s);
    let note = (status != Status::Off).then(|| {
        row()
            .gap(7.0)
            .center_y()
            .child(theme::dot(7.0, theme::c(theme::ACCENT)))
            .child(theme::small(
                "Capture running: changes apply the next time it starts",
            ))
    });
    let seg = |key: &str, name: &str, options: Vec<(String, bool)>, f: fn(&mut State, usize)| {
        theme::segmented(key, name, options, move |s, i| {
            f(s, i);
            s.save_preferences();
        })
    };
    let heights = crate::preferences::CAPTURE_HEIGHTS;
    let rates = [30, 60, 120];
    let bitrates = [15_000_000, 25_000_000, 50_000_000];
    let lengths = [30, 60, 120, 300];
    // Average AV1 output size per hour at the chosen bitrate.
    let per_hour = p.bitrate as f64 * 3_600.0 / 8.0 / 1e9;
    let section = col()
        .w_full()
        .child(settings_header("Capture", note))
        .child(theme::setting(
            "Resolution",
            None,
            seg(
                "height",
                "Resolution",
                heights
                    .iter()
                    .map(|h| (format!("{h}p"), p.height == *h))
                    .collect(),
                |s, i| s.preferences.height = crate::preferences::CAPTURE_HEIGHTS[i],
            ),
            false,
        ))
        .child(theme::setting(
            "Frame rate",
            None,
            seg(
                "fps",
                "Frame rate",
                rates.iter().map(|r| (r.to_string(), p.fps == *r)).collect(),
                |s, i| s.preferences.fps = [30, 60, 120][i],
            ),
            false,
        ))
        .child(theme::setting(
            "Quality",
            Some(&format!("About {per_hour:.1} GB per hour")),
            seg(
                "bitrate",
                "Quality",
                bitrates
                    .iter()
                    .map(|b| (format!("{} Mb/s", b / 1_000_000), p.bitrate == *b))
                    .collect(),
                |s, i| s.preferences.bitrate = [15_000_000, 25_000_000, 50_000_000][i],
            ),
            false,
        ))
        .child(theme::setting(
            "Optimise for",
            None,
            seg(
                "priority",
                "Optimise for",
                [
                    crate::preferences::CapturePriority::ImageQuality,
                    crate::preferences::CapturePriority::EditingSpeed,
                ]
                .iter()
                .map(|c| (c.label().to_string(), p.capture_priority == *c))
                .collect(),
                |s, i| {
                    s.preferences.capture_priority = if i == 0 {
                        crate::preferences::CapturePriority::ImageQuality
                    } else {
                        crate::preferences::CapturePriority::EditingSpeed
                    }
                },
            ),
            false,
        ))
        .child(theme::setting(
            "Replay length",
            Some("How much the instant replay keeps"),
            seg(
                "replay-length",
                "Replay length",
                lengths
                    .iter()
                    .map(|l| {
                        (
                            if *l < 60 {
                                format!("{l} s")
                            } else {
                                format!("{} min", l / 60)
                            },
                            p.replay_seconds == *l,
                        )
                    })
                    .collect(),
                |s, i| s.preferences.replay_seconds = [30, 60, 120, 300][i],
            ),
            true,
        ));
    #[cfg(windows)]
    if s.allows(Feature::Screenshots) {
        return section
            .child(el().h(36.0))
            .child(settings_header("Scrolling capture", None))
            .child(crate::rune_scrolling::options(s));
    }
    section
}


fn pref_switch(
    key: &'static str,
    title: &str,
    on: bool,
    flip: fn(&mut crate::preferences::Preferences),
) -> El {
    theme::switch(key, title, on, move |s, _| {
        if matches!(key, "system-audio" | "microphone" | "clean-mic") && recorder_busy(s) {
            s.notify(
                NoticeKind::Error,
                "Stop capture before changing audio settings.",
            );
            return;
        }
        flip(&mut s.preferences);
        s.save_preferences();
    })
}

fn recorder_busy(s: &State) -> bool {
    #[cfg(windows)]
    {
        s.capture.status().0 != Status::Off
    }
    #[cfg(not(windows))]
    {
        let _ = s;
        false
    }
}
fn settings_audio(s: &State) -> El {
    let p = &s.preferences;
    col()
        .w_full()
        .child(settings_header("Audio", None))
        .child(theme::setting(
            "Desktop audio",
            Some("Saved as its own track"),
            pref_switch("system-audio", "Desktop audio", p.system_audio, |p| {
                p.system_audio = !p.system_audio
            })
            .disabled(recorder_busy(s)),
            false,
        ))
        .child(theme::setting(
            "Microphone",
            Some("Saved as its own track"),
            pref_switch("microphone", "Microphone", p.microphone, |p| {
                p.microphone = !p.microphone
            })
            .disabled(recorder_busy(s)),
            false,
        ))
        .child(theme::setting(
            "Clean up microphone",
            Some("Removes background noise from the microphone in saved replays"),
            pref_switch(
                "clean-mic",
                "Clean up microphone",
                p.clean_microphone,
                |p| p.clean_microphone = !p.clean_microphone,
            )
            .disabled(recorder_busy(s)),
            true,
        ))
}

fn shortcut_status(s: &State, i: usize) -> Option<String> {
    if s.binding_row == Some(i) {
        return Some("Press a shortcut. Esc cancels.".into());
    }
    if s.shortcut_drafts[i] != s.preferences.hotkeys[i] {
        return Some("Not applied".into());
    }
    #[cfg(windows)]
    {
        Some(
            s.hotkeys
                .as_ref()
                .and_then(|h| h.statuses.get(i))
                .map(|v| v.detail.clone())
                .unwrap_or_else(|| "Global shortcuts unavailable".into()),
        )
    }
    #[cfg(not(windows))]
    {
        Some("Global shortcuts require Windows".into())
    }
}

fn settings_shortcuts(s: &State) -> El {
    let restore = Btn::new("restore-hotkeys", "Restore defaults")
        .ghost()
        .on(|s, _| {
            s.set_binding_row(None);
            s.shortcut_drafts = crate::preferences::default_hotkeys();
        })
        .build();
    let mut section = col()
        .w_full()
        .child(settings_header("Shortcuts", Some(restore)));
    for (i, binding) in s.shortcut_drafts.iter().enumerate() {
        if !s.allows(Feature::shortcut(i)) {
            continue;
        }
        let listening = s.binding_row == Some(i);
        let button_label = if listening {
            "Cancel"
        } else if binding.is_empty() {
            "Bind shortcut"
        } else {
            "Rebind"
        };
        let chord = if listening {
            String::new()
        } else {
            binding.replace('+', " + ")
        };
        let bind_label = if chord.is_empty() {
            format!("{button_label} for {}", SHORTCUTS[i])
        } else {
            format!("{button_label} {} ({chord})", SHORTCUTS[i])
        };
        let controls = row()
            .gap(8.0)
            .center_y()
            .child(
                Btn::new(format!("bind-hotkey-{i}"), button_label)
                    .hint(chord)
                    .on(move |s, _| s.set_binding_row((s.binding_row != Some(i)).then_some(i)))
                    .build()
                    .label(bind_label),
            )
            .child(
                Btn::new(format!("clear-hotkey-{i}"), "Clear")
                    .ghost()
                    .disabled(binding.is_empty() || listening)
                    .on(move |s, _| {
                        s.set_binding_row(None);
                        s.shortcut_drafts[i].clear();
                    })
                    .build()
                    .label(format!("Clear {} shortcut", SHORTCUTS[i])),
            );
        section = section.child(theme::setting(
            SHORTCUTS[i],
            shortcut_status(s, i).as_deref(),
            controls,
            false,
        ));
    }
    section.child(
        row().pt(16.0).child(
            Btn::new("save-hotkeys", "Apply shortcuts")
                .primary()
                .disabled(s.binding_row.is_some())
                .on(|s, _| {
                    let bindings = s.shortcut_drafts.clone();
                    #[cfg(windows)]
                    {
                        if let Err(e) = crate::hotkeys::validate(&s.preferences.features.bindings(&bindings)) {
                            s.notice = e;
                            return;
                        }
                        let was_registered: [bool; 7] = std::array::from_fn(|i| {
                            s.hotkeys.as_ref().is_some_and(|keys| keys.statuses[i].registered)
                        });
                        s.hotkeys.take();
                        match crate::hotkeys::Hotkeys::start_with(&s.preferences.features.bindings(&bindings)) {
                            Ok(keys) => {
                                let failures: Vec<_> = keys
                                    .statuses
                                    .iter()
                                    .enumerate()
                                    .filter(|(i, status)| {
                                        !status.registered && !bindings[*i].trim().is_empty()
                                            && (was_registered[*i] || bindings[*i] != s.preferences.hotkeys[*i])
                                    })
                                    .map(|(i, status)| {
                                        format!("{}: {}", SHORTCUTS[i], status.detail)
                                    })
                                    .collect();
                                if !failures.is_empty() {
                                    drop(keys);
                                    s.hotkeys =
                                        crate::hotkeys::Hotkeys::start_with(&s.preferences.features.bindings(&s.preferences.hotkeys))
                                            .ok();
                                    s.notify(
                                        NoticeKind::Error,
                                        format!(
                                            "Shortcuts were not applied. {}",
                                            failures.join("; ")
                                        ),
                                    );
                                    return;
                                }
                                s.hotkeys = Some(keys);
                            }
                            Err(e) => {
                                s.hotkeys =
                                    crate::hotkeys::Hotkeys::start_with(&s.preferences.features.bindings(&s.preferences.hotkeys))
                                        .ok();
                                s.notify(
                                    NoticeKind::Error,
                                    format!("Shortcuts were not changed: {e}"),
                                );
                                return;
                            }
                        }
                    }
                    s.preferences.hotkeys = bindings;
                    if s.save_preferences() {
                        s.notify(NoticeKind::Success, "Shortcuts applied.");
                    } else {
                        #[cfg(windows)]
                        {
                            s.hotkeys.take();
                            s.hotkeys =
                                crate::hotkeys::Hotkeys::start_with(&s.preferences.features.bindings(&s.preferences.hotkeys)).ok();
                        }
                    }
                })
                .build(),
        ),
    )
}

fn settings_storage(s: &State) -> El {
    let mut content = col()
        .w_full()
        .child(settings_header("Storage", None))
        .child(theme::setting(
            "Capture folder",
            Some(&s.preferences.folder.display().to_string()),
            Btn::new("choose-folder", "Choose…")
                .disabled(
                    recorder_busy(s) || !s.jobs.is_empty() || crate::rune_shot::shutdown_blocked(),
                )
                .on(|_, tx| {
                    tx.open_folder(
                        rune::FileDialogOptions::default(),
                        |s: &mut State, result, _| match result {
                            Ok(Some(path)) => {
                                s.preferences.folder = path.clone();
                                if s.save_preferences() {
                                    recordings::set_root(path);
                                    s.scanner = None;
                                    s.refresh();
                                }
                            }
                            Err(e) => s.notice = e.to_string(),
                            _ => {}
                        },
                    )
                })
                .build(),
            true,
        ));
    #[cfg(windows)]
    if let Some(installation) = crate::installation::current() {
        let current = installation.working_directory.display();
        let workspace_summary = if let Some(next) = &s.pending_workspace {
            format!(
                "Current workspace: {current}\nNext launch: {}",
                next.display()
            )
        } else if installation.first_run {
            format!(
                "Current workspace: {current}\nChoose an existing workspace to continue with earlier data. It opens after you restart Kielbox."
            )
        } else {
            current.to_string()
        };
        content = content.child(theme::hr()).child(theme::setting("Data workspace", Some(&workspace_summary),
            Btn::new("use-existing-data", "Use existing data…")
                .disabled(installation.configuration_path.is_none())
                .on(|_, tx| tx.open_folder(rune::FileDialogOptions::default(), |s: &mut State, result, _| {
                    match result {
                        Ok(Some(path)) => {
                            if let Some(installation) = crate::installation::current() {
                                match installation.remember_working_directory(&path) {
                                    Ok(path) => {
                                        s.notify(NoticeKind::Success, format!("Data workspace selected: {}. Quit safely and reopen Kielbox to activate it. Existing files stay in place.", path.display()));
                                        s.pending_workspace = Some(path);
                                    }
                                    Err(error) => s.notify(NoticeKind::Error, error),
                                }
                            }
                        }
                        Err(error) => s.notify(NoticeKind::Error, error.to_string()),
                        _ => {},
                    }
                })).build(), true));
    }
    content.child(theme::hr()).child(crate::rune_sharex::view(s))
}

fn settings_app(s: &State) -> El {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut section = col()
        .w_full()
        .child(settings_header("App", None))
        .child(theme::setting(
            "Keep running in the tray when closed",
            Some("Shortcuts and instant replay keep working"),
            pref_switch(
                "tray-on-close",
                "Keep running in the tray when closed",
                s.preferences.close_to_tray,
                |p| p.close_to_tray = !p.close_to_tray,
            ),
            true,
        ));
    #[cfg(windows)]
    if let Some(updates) = &s.updates {
        section = section
            .child(el().h(36.0))
            .child(settings_header("Updates", None))
            .child(theme::setting(
                &format!("Kielbox {}", updates.current_version()),
                Some(&update_status(updates)),
                update_actions(updates, ""),
                !updates.installed(),
            ));
        if updates.installed() {
            let set = updates.settings.clone();
            section = section
                .child(theme::setting("Check for updates automatically", None, update_switch("update-auto-check", "Check for updates automatically", set.automatic_checks, |u| &mut u.automatic_checks), false))
                .child(theme::setting("Download updates when Kielbox is idle", None, update_switch("update-auto-download", "Download updates when Kielbox is idle", set.automatic_downloads, |u| &mut u.automatic_downloads), false))
                .child(theme::setting("Install downloaded updates when I quit", None, update_switch("update-install-on-quit", "Install downloaded updates when I quit", set.install_on_quit, |u| &mut u.install_on_quit), true));
        }
    }
    section
        .child(el().h(36.0))
        .child(settings_header("Network proxy", None))
        .child(proxy_settings(s))
        .child(el().h(36.0))
        .child(settings_header("Performance tracing", None))
        .child(
            col()
                .w_full()
                .gap(10.0)
                .py(12.0)
                .child(theme::small("For debugging Kielbox: sends operation timings and diagnostic events to an OpenTelemetry collector you run. Leave blank to send nothing. Applies after a restart.").wrap())
                .child(
                    row()
                        .gap(8.0)
                        .child(
                            theme::field_shell(
                                None,
                                theme::input("otel-url", "Collector URL", &s.otel_url, |s| &mut s.otel_url),
                            )
                            .w(320.0),
                        )
                        .child(
                            Btn::new("otel-save", "Save")
                                .on(|s, _| {
                                    let url = s.otel_url.text.trim().to_owned();
                                    if let Err(message) = telemetry::endpoint(&url) {
                                        s.notify(NoticeKind::Error, message);
                                        return;
                                    }
                                    s.preferences.otel_url = url;
                                    if s.save_preferences() {
                                        s.notify(NoticeKind::Success, "Tracing settings saved. Restart Kielbox to apply.");
                                    }
                                })
                                .build(),
                        ),
                ),
        )
}

/// Flips one update setting in both the preferences file and the running updater.
#[cfg(windows)]
fn update_switch(
    key: &'static str,
    title: &str,
    on: bool,
    field: fn(&mut crate::updates::Settings) -> &mut bool,
) -> El {
    theme::switch(key, title, on, move |s, _| {
        let previous = s.preferences.updates.clone();
        let value = field(&mut s.preferences.updates);
        *value = !*value;
        if s.save_preferences() {
            if let Some(u) = &mut s.updates {
                u.settings = s.preferences.updates.clone();
            }
        } else {
            s.preferences.updates = previous;
        }
    })
}

/// Proxy for uploads and update checks. Credentials are not edited here: set
/// `proxy.username` and a `keyring:<name>` `proxy.password` in the preferences file.
fn proxy_settings(s: &State) -> El {
    use upload::ProxyMode;
    const MODES: [(ProxyMode, &str); 3] =
        [(ProxyMode::System, "System"), (ProxyMode::None, "None"), (ProxyMode::Manual, "Manual")];
    let mode = s.proxy_mode;
    let options = MODES.iter().map(|(m, t)| ((*t).to_owned(), *m == mode)).collect();
    let mut section = col().w_full().gap(10.0).py(12.0)
        .child(theme::small("Used for uploads and update checks. System follows Windows and the HTTPS_PROXY and NO_PROXY variables. NTLM and Kerberos proxies are not supported.").wrap())
        .child(row().child(theme::segmented("proxy-mode", "Proxy", options, |s, i| {
            s.proxy_mode = MODES[i].0;
            if MODES[i].0 != ProxyMode::Manual {
                let mut proxy = s.preferences.proxy.clone();
                proxy.mode = MODES[i].0;
                apply_proxy(s, proxy);
            }
        })));
    if mode == ProxyMode::Manual {
        section = section
            .child(
                row()
                    .gap(8.0)
                    .child(
                        theme::field_shell(
                            None,
                            theme::input("proxy-url", "Proxy address", &s.proxy_url, |s| &mut s.proxy_url),
                        )
                        .w(320.0),
                    )
                    .child(
                        Btn::new("proxy-save", "Save")
                            .on(|s, _| {
                                let mut proxy = s.preferences.proxy.clone();
                                proxy.mode = ProxyMode::Manual;
                                proxy.url = s.proxy_url.text.trim().to_owned();
                                apply_proxy(s, proxy);
                            })
                            .build(),
                    ),
            )
            .child(theme::small("Host and port with http://, https://, socks5:// or socks5h://").wrap());
    }
    section
}

/// Validates, saves and hands the proxy to the uploads worker and the updater.
fn apply_proxy(s: &mut State, proxy: upload::ProxyConfig) {
    if let Err(message) = proxy.validate() {
        s.notify(NoticeKind::Error, format!("Proxy not saved: {message}"));
        return;
    }
    s.preferences.proxy = proxy;
    if !s.save_preferences() {
        s.proxy_mode = s.preferences.proxy.mode;
        return;
    }
    s.uploads.configure(&s.preferences);
    #[cfg(windows)]
    if let Some(updates) = &s.updates {
        updates.set_proxy(s.preferences.proxy.clone());
    }
    s.notify(NoticeKind::Success, "Proxy settings saved.");
}

#[cfg(windows)]
fn update_status(updates: &crate::updates::Updates) -> String {
    use crate::updates::Status;
    match updates.status() {
        Status::NotInstalled => "Portable build. Download new versions manually.".into(),
        Status::Idle => "Ready to check for updates.".into(),
        Status::Checking => "Checking for updates…".into(),
        Status::UpToDate => match updates.last_checked().and_then(|at| at.elapsed().ok()) {
            Some(age) => format!("You're up to date (checked {}).", checked_ago(age)),
            None => "You're up to date.".into(),
        },
        Status::NoReleases => "No releases are available on this channel.".into(),
        Status::Available(release) => format!("Kielbox {} is available.", release.version),
        Status::Downloading(release) => {
            format!("Downloading Kielbox {} · {}%", release.version, updates.progress())
        }
        Status::Ready(release) => format!("Restart to install Kielbox {}.", release.version),
        Status::Error(message) => message.clone(),
    }
}

#[cfg(windows)]
pub(super) fn update_dialog(updates: &crate::updates::Updates) -> El {
    let close = |s: &mut State| s.update_dialog_open = false;
    let panel = theme::floating(
        col()
            .key("update-dialog")
            .role("dialog")
            .label("Kielbox updates")
            .modal(true, close)
            .w(420.0)
            .padding(16.0)
            .gap(12.0),
    )
    .on_press(|_: &mut State| {})
    .child(
        row()
            .center_y()
            .justify_between()
            .child(theme::h1("Kielbox updates"))
            .child(Btn::icon_only("close-update-dialog", "Close updates", &icons::CLOSE)
                .on(|s, _| s.update_dialog_open = false)
                .build()),
    )
    .child(theme::small(format!("Installed version {}", updates.current_version())))
    .child(text(update_status(updates)).font(theme::BODY))
    .child(update_actions(updates, "dialog-"));

    el()
        .key("update-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(theme::black(0.45))
        .on_press(close)
        .child(row().w_full().pt(72.0).justify_center().items_start().child(panel))
}

/// "3 min ago", "5 h ago": how long ago the last update check ran.
#[cfg(windows)]
fn checked_ago(age: std::time::Duration) -> String {
    match age.as_secs() / 60 {
        0 => "just now".into(),
        m @ 1..60 => format!("{m} min ago"),
        m @ 60..2880 => format!("{} h ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

/// The next step's button only when it can run (download an offered update, or restart into
/// a downloaded one), so there is never a dimmed primary button that looks pressable.
#[cfg(windows)]
fn update_actions(updates: &crate::updates::Updates, key_prefix: &str) -> El {
    let mut actions = row().gap(8.0).child(
        Btn::new(format!("{key_prefix}check-updates"), "Check for updates")
            .disabled(!updates.can_check())
            .on(|s, _| {
                if let Some(u) = &mut s.updates {
                    u.check_now();
                }
            })
            .build(),
    );
    if updates.ready() {
        actions = actions.child(
            Btn::new(format!("{key_prefix}install-update"), "Restart to update")
                .primary()
                .on(|s, tx| {
                    s.update_dialog_open = false;
                    if s.prepare_shutdown() && s.queue_update(true) {
                        tx.quit();
                    }
                })
                .build(),
        );
    } else if updates.can_download() {
        actions = actions.child(
            Btn::new(format!("{key_prefix}download-update"), "Download")
                .primary()
                .on(|s, _| {
                    if let Some(u) = &mut s.updates {
                        u.download();
                    }
                })
                .build(),
        );
    }
    actions
}

