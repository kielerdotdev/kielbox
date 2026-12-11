//! Load/save/migration behaviour of [`Settings`].

use super::*;

fn custom() -> Settings {
    let mut s = Settings::default();
    s.general.save_dir = Some(PathBuf::from("/data/shots"));
    s.general.image_format = ImageFormatKind::Jpg;
    s.general.image_quality = 75;
    s.general.file_name_pattern = "%t_%y%mo%d-%i{3}".into();
    s.capture.show_cursor = true;
    s.capture.delay_ms = 1500;
    s.capture.hdr = HdrConfig {
        operator: TonemapOperator::Bt2390,
        peak: 6.5,
        knee: 0.6,
        dither: false,
        exposure: -0.5,
    };
    s.destinations.image = Some("imgur".into());
    s.destinations.video = Some("my-s3".into());
    s.destinations.extension_overrides.insert("zip".into(), "my-s3".into());
    s.uploaders.insert(
        "my-s3".into(),
        toml::from_str(
            r#"
            bucket = "shots"
            region = "eu-west-1"
            secret_key = "keyring:ssx/my-s3"
            [tags]
            team = "core"
            "#,
        )
        .unwrap(),
    );
    s.history.max_entries = 500;
    s.post_file.folders = FolderPolicy::Error;
    s.hotkeys.open_history = Some("Ctrl+Shift+H".into());
    s.workflows.push(Workflow {
        id: "custom".into(),
        name: "Custom".into(),
        trigger: Trigger { hotkey: Some("Ctrl+Alt+F9".into()), cli_name: Some("custom".into()) },
        input: InputKind::CaptureMonitor,
        after_capture: vec![AfterCapture::ApplyEffects, AfterCapture::OpenEditor, AfterCapture::Upload],
        destination: DestinationOverride { image: Some("imgur".into()), ..Default::default() },
        effect_preset: Some("Share".into()),
        overrides: crate::settings::WorkflowOverrides {
            image_format: Some(ImageFormatKind::Jpg),
            image_quality: Some(80),
            show_cursor: Some(true),
            ..Default::default()
        },
        after_upload: vec![
            AfterUpload::ShortenUrl,
            AfterUpload::CopyUrl,
            AfterUpload::CopyText { template: "![{file_name}]({url})".into() },
            AfterUpload::RunCommand {
                program: "notify-send".into(),
                args: vec!["Uploaded".into(), "{url}".into()],
            },
            AfterUpload::RunCommand { program: "true".into(), args: vec![] },
        ],
    });
    s.effect_presets = vec![image_effects::EffectPreset::new(
        "Share",
        vec![
            image_effects::Effect::Border { width: 4, color: [10, 20, 30, 255] },
            image_effects::Effect::Grayscale,
            image_effects::Effect::TextWatermark(image_effects::TextWatermark {
                text: "© Kielbox".into(),
                background: Some([0, 0, 0, 128]),
                ..Default::default()
            }),
            image_effects::Effect::ImageWatermark(image_effects::ImageWatermark {
                path: "/data/logo.png".into(),
                placement: image_effects::WatermarkPlacement {
                    anchor: image_effects::Anchor::TopLeft,
                    ..Default::default()
                },
            }),
        ],
    )];
    s
}

#[test]
fn defaults_round_trip_without_warnings() {
    let s = Settings::default();
    let text = s.to_toml_string().unwrap();
    let loaded = Settings::from_toml_str(&text).unwrap();
    assert_eq!(loaded.settings, s);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.migrated_from, None);
}

#[test]
fn customised_settings_round_trip() {
    let s = custom();
    assert!(s.validate().iter().all(|i| i.severity != Severity::Error), "{:?}", s.validate());
    let text = s.to_toml_string().unwrap();
    let loaded = Settings::from_toml_str(&text).unwrap();
    assert_eq!(loaded.settings, s, "\n{text}");
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
}

#[test]
fn serialised_file_is_readable_toml() {
    let text = Settings::default().to_toml_string().unwrap();
    assert!(text.contains("version = 1"));
    assert!(text.contains("[general]"));
    assert!(text.contains("[[workflows]]"));
    assert!(text.contains("after_capture = ["), "{text}");
    assert!(text.contains("hotkey = \"Ctrl+PrintScreen\""));
}

#[test]
fn empty_file_gives_defaults_with_builtin_workflows() {
    let loaded = Settings::from_toml_str("").unwrap();
    assert_eq!(loaded.settings, Settings::default());
    assert_eq!(loaded.migrated_from, Some(0), "unversioned files are v0");
    assert!(!loaded.settings.workflows.is_empty());
}

#[test]
fn missing_keys_default_individually() {
    let loaded = Settings::from_toml_str(
        "version = 1\n[general]\nimage_quality = 50\n[capture.hdr]\npeak = 8.0\n",
    )
    .unwrap();
    let s = loaded.settings;
    assert_eq!(s.general.image_quality, 50);
    assert_eq!(s.general.file_name_pattern, General::default().file_name_pattern);
    assert!((s.capture.hdr.peak - 8.0).abs() < 1e-6);
    assert!((s.capture.hdr.knee - HdrConfig::default().knee).abs() < 1e-6);
    assert_eq!(s.history, HistorySettings::default());
    assert!(loaded.warnings.is_empty());
}

#[test]
fn explicit_empty_workflow_list_is_respected() {
    let loaded = Settings::from_toml_str("version = 1\nworkflows = []\n").unwrap();
    assert!(loaded.settings.workflows.is_empty());
}

#[test]
fn workflow_missing_fields_default() {
    let loaded = Settings::from_toml_str(
        "version = 1\n[[workflows]]\nid = \"a\"\nname = \"A\"\ninput = \"clipboard\"\n",
    )
    .unwrap();
    let w = &loaded.settings.workflows[0];
    assert_eq!(w.input, InputKind::Clipboard);
    assert!(w.after_capture.is_empty() && w.after_upload.is_empty());
    assert_eq!(w.trigger, Trigger::default());
}

#[test]
fn unknown_keys_warn_with_full_path() {
    let loaded = Settings::from_toml_str(
        r#"
        version = 1
        surprise = 1
        [general]
        image_quality = 80
        colour_theme = "dark"
        [capture.hdr]
        gamma = 2.2
        [[workflows]]
        id = "a"
        name = "A"
        bogus = true
        [uploaders.imgur]
        anything = "goes"
        "#,
    )
    .unwrap();
    let w = loaded.warnings.join("\n");
    for key in
        ["`surprise`", "`general.colour_theme`", "`capture.hdr.gamma`", "`workflows[0].bogus`"]
    {
        assert!(w.contains(key), "missing {key} in:\n{w}");
    }
    assert!(!w.contains("uploaders"), "uploader tables are opaque: {w}");
    assert_eq!(loaded.settings.general.image_quality, 80, "known keys still applied");
}

#[test]
fn opaque_uploader_tables_survive_round_trip() {
    let loaded = Settings::from_toml_str(
        "version = 1\n[uploaders.custom]\nurl = \"https://x\"\nnums = [1, 2]\n[uploaders.custom.deep]\nk = 1.5\n",
    )
    .unwrap();
    let again = Settings::from_toml_str(&loaded.settings.to_toml_string().unwrap()).unwrap();
    assert_eq!(again.settings.uploaders, loaded.settings.uploaders);
    assert_eq!(again.settings.uploaders["custom"]["deep"]["k"].as_float(), Some(1.5));
}

#[test]
fn type_errors_report_line_and_key() {
    let e =
        Settings::from_toml_str("version = 1\n[general]\nimage_quality = \"high\"\n").unwrap_err();
    let msg = e.to_string();
    assert!(msg.contains("image_quality"), "{msg}");
    assert!(msg.contains("delete the file"), "{msg}");
    let e =
        Settings::from_toml_str("version = 1\n[[workflows]]\ninput = \"telepathy\"\n").unwrap_err();
    assert!(e.to_string().contains("telepathy"), "{e}");
}

#[test]
fn syntax_errors_are_reported() {
    let e = Settings::from_toml_str("[general\nx = ").unwrap_err();
    assert!(matches!(e, SettingsError::Parse { .. }));
    assert!(e.to_string().contains("line 1"), "{e}");
}

#[test]
fn v0_fixture_migrates() {
    let v0 = r#"
        [general]
        jpg_quality = 66
        image_format = "jpg"
        [capture]
        cursor = true
        [destinations]
        image = "imgur"
        videos = "yt"
    "#;
    let loaded = Settings::from_toml_str(v0).unwrap();
    assert_eq!(loaded.migrated_from, Some(0));
    let s = &loaded.settings;
    assert_eq!(s.version, CURRENT_VERSION);
    assert_eq!(s.general.image_quality, 66);
    assert!(s.capture.show_cursor);
    assert_eq!(s.destinations.video.as_deref(), Some("yt"));
    assert!(loaded.warnings.iter().any(|w| w.contains("migrated")));
    assert!(!loaded.warnings.iter().any(|w| w.contains("unknown")), "{:?}", loaded.warnings);
}

#[test]
fn newer_file_is_refused_and_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    let text = "version = 42\n[general]\nfuture = true\n";
    std::fs::write(&p, text).unwrap();
    let e = Settings::load(&p).unwrap_err();
    assert!(matches!(e, SettingsError::Migrate(MigrateError::TooNew { found: 42, .. })), "{e}");
    let e2 = Settings::load_or_recover(&p).unwrap_err();
    assert!(matches!(e2, SettingsError::Migrate(_)), "newer files must never be recovered over");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), text);
}

#[test]
fn load_missing_file_gives_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let l = Settings::load(&tmp.path().join("nope.toml")).unwrap();
    assert!(!l.existed);
    assert_eq!(l.settings, Settings::default());
}

#[test]
fn load_migrates_in_place_and_keeps_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    let v0 = "[general]\njpg_quality = 33\n";
    std::fs::write(&p, v0).unwrap();
    let l = Settings::load(&p).unwrap();
    assert_eq!(l.migrated_from, Some(0));
    assert_eq!(std::fs::read_to_string(tmp.path().join("settings.toml.v0.bak")).unwrap(), v0);
    // second load: already current, nothing to migrate
    let l2 = Settings::load(&p).unwrap();
    assert_eq!(l2.migrated_from, None);
    assert_eq!(l2.settings.general.image_quality, 33);
    assert_eq!(l2.settings, l.settings);
}

#[test]
fn corrupt_file_recovery_moves_it_aside() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    std::fs::write(&p, "this is = = not toml").unwrap();
    assert!(Settings::load(&p).is_err(), "plain load reports the error");
    let l = Settings::load_or_recover(&p).unwrap();
    assert_eq!(l.settings, Settings::default());
    assert!(l.warnings[0].contains("moved to"));
    assert!(!p.exists());
    let aside: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(aside.len(), 1);
    assert!(aside[0].starts_with("settings.toml.corrupt-"));
}

#[test]
fn save_and_load_round_trip_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("nested/dir/settings.toml");
    let s = custom();
    s.save(&p).unwrap();
    let l = Settings::load(&p).unwrap();
    assert!(l.existed);
    assert_eq!(l.settings, s);
    assert!(l.warnings.is_empty());
}

#[test]
fn save_refuses_invalid_settings_and_keeps_old_file() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    Settings::default().save(&p).unwrap();
    let before = std::fs::read(&p).unwrap();
    let mut bad = Settings::default();
    bad.general.image_quality = 0;
    bad.uploaders.insert("x".into(), toml::from_str("api_key = \"hunter2\"").unwrap());
    let e = bad.save(&p).unwrap_err();
    let SettingsError::Invalid { issues } = &e else { panic!("{e}") };
    assert_eq!(issues.len(), 2);
    let msg = e.to_string();
    assert!(msg.contains("general.image_quality") && msg.contains("uploaders.x.api_key"), "{msg}");
    assert_eq!(std::fs::read(&p).unwrap(), before);
}

#[test]
fn warnings_do_not_block_saving() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Settings::default();
    s.general.file_name_pattern = "%zzz".into();
    assert_eq!(s.validate().len(), 1);
    s.save(&tmp.path().join("s.toml")).unwrap();
}

#[test]
fn secrets_never_reach_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("s.toml");
    let mut s = Settings::default();
    s.uploaders.insert("x".into(), toml::from_str("password = \"hunter2\"").unwrap());
    assert!(s.save(&p).is_err());
    assert!(!p.exists(), "nothing written at all");
    s.uploaders.insert("x".into(), toml::from_str("password = \"keyring:ssx/x\"").unwrap());
    s.save(&p).unwrap();
    assert!(!std::fs::read_to_string(&p).unwrap().contains("hunter2"));
}

#[test]
fn workflow_lookup() {
    let s = Settings::default();
    assert_eq!(
        s.workflow_by_id("capture-region").unwrap().trigger.cli_name.as_deref(),
        Some("region")
    );
    assert_eq!(s.workflow_by_cli_name("screen").unwrap().id, "capture-fullscreen");
    assert_eq!(s.find_workflow("record").unwrap().id, "record-screen");
    assert_eq!(
        s.find_workflow("CAPTURE ACTIVE WINDOW, SAVE AND UPLOAD").unwrap().id,
        "capture-window"
    );
    assert!(s.find_workflow("nope").is_none());
    let hk: Hotkey = "printscreen".parse().unwrap();
    assert_eq!(s.workflow_for_hotkey(&hk).unwrap().id, "capture-fullscreen");
    let hk: Hotkey = "shift+ctrl+printscreen".parse().unwrap();
    assert_eq!(s.workflow_for_hotkey(&hk).unwrap().id, "capture-region-edit");
    let hk: Hotkey = "F1".parse().unwrap();
    assert!(s.workflow_for_hotkey(&hk).is_none());
}

#[test]
fn env_override_drives_file_locations() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let paths =
        Paths::discover_with(|k| (k == CONFIG_DIR_ENV).then(|| root.clone().into_os_string()))
            .unwrap();
    paths.ensure().unwrap();
    Settings::default().save(&paths.settings_file()).unwrap();
    assert!(root.join("settings.toml").is_file());
}

#[test]
fn every_builtin_workflow_validates_cleanly() {
    for w in builtin_workflows() {
        let s = Settings { workflows: vec![w.clone()], ..Settings::default() };
        assert!(s.validate().is_empty(), "{}: {:?}", w.id, s.validate());
    }
}

#[test]
fn hdr_default_is_faithful_and_presets_validate() {
    let d = HdrConfig::default();
    assert_eq!(d, HdrConfig::faithful());
    assert!((d.knee - 1.0).abs() < f32::EPSILON, "default must leave SDR content untouched");
    let mut s = Settings::default();
    for preset in [HdrConfig::faithful(), HdrConfig::preserve_highlights()] {
        s.capture.hdr = preset;
        let issues = s.validate();
        assert!(issues.is_empty(), "{preset:?} must be a valid configuration: {issues:?}");
    }
    assert!(HdrConfig::preserve_highlights().knee < 1.0);
}

// ---- backups ---------------------------------------------------------------------------

fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn with_quality(q: u8) -> Settings {
    let mut s = Settings::default();
    s.general.image_quality = q;
    s
}

fn set_age(path: &Path, age: std::time::Duration) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - age).unwrap();
}

#[test]
fn first_save_makes_no_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    assert_eq!(names_in(tmp.path()), ["settings.toml"]);
}

#[test]
fn save_keeps_the_previous_file_as_bak() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    with_quality(20).save(&p).unwrap();
    with_quality(30).save(&p).unwrap();
    let bak = Settings::load(&backup::bak_path(&p)).unwrap().settings;
    assert_eq!(bak.general.image_quality, 20, ".bak is the version just replaced");
    assert_eq!(Settings::load(&p).unwrap().settings.general.image_quality, 30);
    // Saving the same content again does not throw the older version away.
    with_quality(30).save(&p).unwrap();
    assert_eq!(Settings::load(&backup::bak_path(&p)).unwrap().settings.general.image_quality, 20);
    assert_eq!(names_in(tmp.path()), ["settings.toml", "settings.toml.bak", "settings.toml.weekly"]);
}

#[test]
fn weekly_copy_is_only_replaced_when_older_than_a_week() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    let weekly = backup::weekly_path(&p);
    let quality = |path: &Path| Settings::load(path).unwrap().settings.general.image_quality;
    with_quality(10).save(&p).unwrap();
    with_quality(20).save(&p).unwrap();
    assert_eq!(quality(&weekly), 10, "created on the first save that replaces a file");
    with_quality(30).save(&p).unwrap();
    assert_eq!(quality(&weekly), 10, "a fresh weekly copy is kept");
    set_age(&weekly, std::time::Duration::from_secs(6 * 24 * 3600));
    with_quality(40).save(&p).unwrap();
    assert_eq!(quality(&weekly), 10, "six days old is still fresh");
    set_age(&weekly, backup::WEEKLY_MAX_AGE + std::time::Duration::from_secs(60));
    with_quality(50).save(&p).unwrap();
    assert_eq!(quality(&weekly), 40, "replaced with the version just overwritten");
}

#[test]
fn a_broken_file_never_overwrites_a_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    with_quality(20).save(&p).unwrap();
    std::fs::write(&p, "= broken").unwrap();
    with_quality(30).save(&p).unwrap();
    assert_eq!(Settings::load(&backup::bak_path(&p)).unwrap().settings.general.image_quality, 10);
    assert_eq!(Settings::load(&p).unwrap().settings.general.image_quality, 30);
}

#[test]
fn backup_failure_does_not_block_saving() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    // A non-empty directory where the backup goes: writing it must fail.
    std::fs::create_dir(backup::bak_path(&p)).unwrap();
    std::fs::write(backup::bak_path(&p).join("x"), "").unwrap();
    with_quality(20).save(&p).unwrap();
    assert_eq!(Settings::load(&p).unwrap().settings.general.image_quality, 20);
}

#[test]
fn unreadable_file_is_kept_aside_and_bak_is_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    with_quality(20).save(&p).unwrap();
    std::fs::write(&p, "this is = = not toml").unwrap();
    let l = Settings::load_or_recover(&p).unwrap();
    assert_eq!(l.settings.general.image_quality, 10);
    assert!(l.warnings[0].contains("moved to") && l.warnings[0].contains(".bak"), "{:?}", l.warnings);
    assert_eq!(Settings::load(&p).unwrap().settings.general.image_quality, 10, "restored on disk");
    let corrupt: Vec<_> =
        names_in(tmp.path()).into_iter().filter(|n| n.contains(".corrupt-")).collect();
    assert_eq!(corrupt.len(), 1);
    assert_eq!(std::fs::read_to_string(tmp.path().join(&corrupt[0])).unwrap(), "this is = = not toml");
}

#[test]
fn weekly_copy_is_used_when_bak_is_unreadable_too() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    with_quality(10).save(&p).unwrap();
    with_quality(20).save(&p).unwrap();
    std::fs::write(&p, "[general\n").unwrap();
    std::fs::write(backup::bak_path(&p), "[general]\nimage_quality = \"loud\"").unwrap();
    let l = Settings::load_or_recover(&p).unwrap();
    assert_eq!(l.settings.general.image_quality, 10);
    assert!(l.warnings[0].contains(".weekly"), "{:?}", l.warnings);
    assert!(backup::bak_path(&p).exists(), "an unreadable backup is left alone");
}

#[test]
fn defaults_when_no_backup_is_readable() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    std::fs::write(&p, "[[[").unwrap();
    std::fs::write(backup::bak_path(&p), "[[[").unwrap();
    let l = Settings::load_or_recover(&p).unwrap();
    assert_eq!(l.settings, Settings::default());
    assert!(l.warnings[0].contains("no readable backup"), "{:?}", l.warnings);
    assert!(!p.exists(), "nothing is written until the next save");
}

#[test]
fn repeated_corruption_never_overwrites_an_earlier_aside_file() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    for i in 0..3 {
        std::fs::write(&p, format!("broken {i} = =")).unwrap();
        Settings::load_or_recover(&p).unwrap();
    }
    let corrupt: Vec<_> =
        names_in(tmp.path()).into_iter().filter(|n| n.contains(".corrupt-")).collect();
    assert_eq!(corrupt.len(), 3, "{corrupt:?}");
}

#[test]
fn an_older_version_backup_is_migrated_when_restored() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("settings.toml");
    std::fs::write(&p, "not = = toml").unwrap();
    std::fs::write(backup::bak_path(&p), "[general]\njpg_quality = 33\n").unwrap();
    let l = Settings::load_or_recover(&p).unwrap();
    assert_eq!(l.settings.general.image_quality, 33);
    assert_eq!(l.migrated_from, Some(0));
}

#[test]
fn proxy_settings_round_trip_and_stay_out_of_default_files() {
    assert!(!Settings::default().to_toml_string().unwrap().contains("network"));
    let mut s = Settings::default();
    s.network.proxy = ProxySettings {
        mode: ProxyMode::Manual,
        url: "socks5h://127.0.0.1:1080".into(),
        username: "me".into(),
        password: "keyring:proxy".into(),
        bypass: "localhost".into(),
    };
    let text = s.to_toml_string().unwrap();
    assert!(text.contains("[network.proxy]"), "{text}");
    let back = Settings::from_toml_str(&text).unwrap();
    assert!(back.warnings.is_empty(), "{:?}", back.warnings);
    assert_eq!(back.settings.network, s.network);
}
