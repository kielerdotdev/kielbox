//! End-to-end tests of the `ShareX` import against the synthetic fixtures in
//! `tests/fixtures/sharex` (see the README there).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use workflows::{
    history::{EntryKind, History, Query},
    settings::{AfterCapture as C, AfterUpload as U, ImageFormatKind, InputKind, Settings},
};

use super::*;
use crate::secrets::SecretBackend;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sharex/basic")
}

/// "Decrypts" by reversing the bytes, matching the fixture's fake DPAPI value.
struct ReverseDpapi;
impl Unprotect for ReverseDpapi {
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
        Ok(blob.iter().rev().copied().collect())
    }
}

type Vault = Arc<Mutex<HashMap<String, String>>>;

struct TestVault(Vault);
impl SecretBackend for TestVault {
    fn name(&self) -> &'static str {
        "test vault"
    }
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

struct Env {
    _dir: tempfile::TempDir,
    config: PathBuf,
    settings_file: PathBuf,
    history: History,
    vault: Vault,
}

impl Env {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        let settings_file = config.join("settings.toml");
        Settings::default().save(&settings_file).unwrap();
        Self {
            history: History::open(&config.join("history.sqlite3")).unwrap(),
            _dir: dir,
            config,
            settings_file,
            vault: Vault::default(),
        }
    }

    fn settings(&self) -> Settings {
        Settings::load(&self.settings_file).unwrap().settings
    }

    fn preview_dir(&self, dir: &Path, options: Options) -> ImportPlan {
        let located = locate(Some(dir)).unwrap();
        preview(
            &located,
            &self.settings(),
            &self.config,
            Some(&self.history),
            options,
            &ReverseDpapi,
        )
    }

    fn preview(&self, options: Options) -> ImportPlan {
        self.preview_dir(&fixture(), options)
    }

    fn apply(&self, plan: ImportPlan) -> Result<Report, ApplyError> {
        let vault = Arc::clone(&self.vault);
        let open =
            move || LayeredSecretStore::with_backend(Box::new(TestVault(Arc::clone(&vault))));
        apply(
            plan,
            &Target {
                settings_file: self.settings_file.clone(),
                config_dir: self.config.clone(),
                history: Some(&self.history),
                open_store: &open,
            },
        )
    }
}

fn item<'a>(report: &'a Report, subject: &str) -> &'a ReportItem {
    report
        .items
        .iter()
        .find(|i| i.subject.contains(subject))
        .unwrap_or_else(|| panic!("no report item for {subject:?}:\n{}", report.render()))
}

fn workflow<'a>(s: &'a Settings, name: &str) -> &'a workflows::settings::Workflow {
    s.workflows
        .iter()
        .find(|w| w.name == name)
        .unwrap_or_else(|| panic!("no workflow {name:?}"))
}

#[test]
fn preview_maps_the_fixture() {
    let env = Env::new();
    let plan = env.preview(Options::default());
    let r = &plan.report;
    let s = plan.settings();
    assert!(
        plan.blocking_issues().is_empty(),
        "{:?}",
        plan.blocking_issues()
    );

    // Files: all read, BOM and trailing commas tolerated.
    for f in [
        "ApplicationConfig.json",
        "UploadersConfig.json",
        "HotkeysConfig.json",
        "History.json",
    ] {
        assert_eq!(item(r, f).outcome, Outcome::Mapped, "{}", r.render());
    }

    // S3 table: keyring references only, prefix and CNAME carried over.
    let t = &s.uploaders["sharex-s3"];
    assert_eq!(t["type"].as_str(), Some("s3"));
    assert_eq!(t["preset"].as_str(), Some("aws"));
    assert_eq!(t["region"].as_str(), Some("eu-central-1"));
    assert_eq!(t["bucket"].as_str(), Some("synthetic-shots"));
    assert_eq!(t["key_template"].as_str(), Some("ShareX/%y/%mo/{filename}"));
    assert_eq!(
        t["public_url_template"].as_str(),
        Some("https://cdn.example.com/{key}")
    );
    assert_eq!(t["acl"].as_str(), Some("public-read"));
    assert_eq!(t["payload_signing"].as_str(), Some("unsigned"));
    assert_eq!(
        t["secret_access_key"].as_str(),
        Some("keyring:sharex-s3-secret-access-key")
    );
    assert!(t.get("storage_class").is_none(), "STANDARD is the default");
    let built = crate::upload::config::build("sharex-s3", t, &env.config);
    assert!(built.is_ok(), "the table builds: {:?}", built.err());

    // Custom uploaders: two importable, the broken one reported.
    let names: Vec<_> = plan.sxcu.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["sharex-Example-Paste", "sharex-Example-Host"]);
    assert_eq!(
        item(r, "custom uploader \"Broken\"").outcome,
        Outcome::Skipped
    );
    assert_eq!(item(r, "Imgur").outcome, Outcome::Skipped);

    // Global destinations from the default task settings.
    assert_eq!(s.destinations.image.as_deref(), Some("sharex-s3"));
    assert_eq!(s.destinations.file.as_deref(), Some("sharex-s3"));
    assert_eq!(s.destinations.text.as_deref(), Some("sharex-Example-Paste"));
    assert_eq!(s.destinations.url_shortener.as_deref(), Some("is.gd"));
    assert_eq!(s.general.file_name_pattern, "%y-%mo-%d_%h-%mi-%s");
    assert!(!s.capture.show_cursor);
    assert_eq!(s.capture.delay_ms, 500);

    // Hotkeys. The defaults collide with Kielbox's built-in workflows, so those are imported
    // without their hotkey unless asked to take them over.
    let region = workflow(s, "Capture region (from ShareX)");
    assert_eq!(region.input, InputKind::CaptureRegion);
    assert_eq!(region.trigger.hotkey, None);
    assert_eq!(
        region.after_capture,
        [C::SaveToFile, C::CopyImageToClipboard, C::Upload]
    );
    assert_eq!(region.after_upload, [U::CopyUrl, U::ShowNotification]);
    assert!(
        item(r, "RectangleRegion (Ctrl+PrintScreen)")
            .detail
            .contains("already used by workflow"),
        "{}",
        r.render()
    );

    let screen = workflow(s, "Capture screen (from ShareX)");
    assert_eq!(
        screen.after_capture,
        [C::SaveToFile, C::CopyImageToClipboard]
    );
    assert_eq!(screen.after_upload, []);

    let window = workflow(s, "Window to my host");
    assert_eq!(window.overrides.image_format, Some(ImageFormatKind::Jpg));
    assert_eq!(window.overrides.image_quality, Some(80));
    assert_eq!(
        window.destination.image.as_deref(),
        Some("sharex-Example-Host")
    );
    assert_eq!(
        window.destination.url_shortener, None,
        "same as the global default"
    );

    let edit = workflow(s, "Edit region");
    assert_eq!(edit.id, "sharex-edit-region");
    assert_eq!(edit.trigger.hotkey.as_deref(), Some("Ctrl+Shift+3"));
    assert_eq!(
        edit.after_capture,
        [C::OpenEditor, C::SaveToFile, C::Upload]
    );
    assert_eq!(
        edit.after_upload,
        [U::ShortenUrl, U::CopyUrl, U::ShowNotification]
    );
    assert_eq!(edit.overrides.show_cursor, Some(true));
    assert_eq!(edit.overrides.delay_ms, Some(1500));
    let edit_item = item(r, "Edit region");
    assert_eq!(edit_item.outcome, Outcome::Warning);
    assert!(edit_item.detail.contains("image effects") && edit_item.detail.contains("ShareURL"));

    let record = workflow(s, "Record screen (from ShareX)");
    assert_eq!(record.input, InputKind::RecordScreen);
    assert_eq!(record.after_capture, [C::Upload]);

    let last = workflow(s, "Capture last region (from ShareX)");
    assert_eq!(last.trigger.hotkey, None);
    assert!(item(r, "LastRegion").detail.contains("VolumeUp"));
    assert_eq!(item(r, "ScrollingCapture").outcome, Outcome::Skipped);
    assert_eq!(item(r, "ScreenColorPicker").outcome, Outcome::Skipped);

    // History: three usable entries, the empty one skipped, the offset-less date flagged.
    assert_eq!(plan.history.len(), 3);
    let video = plan
        .history
        .iter()
        .find(|e| e.kind == EntryKind::Video)
        .unwrap();
    assert!(
        video
            .local_path
            .as_ref()
            .unwrap()
            .to_string_lossy()
            .ends_with("clip.mp4")
    );
    let image = plan
        .history
        .iter()
        .find(|e| e.kind == EntryKind::Image)
        .unwrap();
    assert_eq!(image.created_at, 1_709_284_530_123);
    assert_eq!(image.window_title.as_deref(), Some("Example window"));
    assert_eq!(image.process_name.as_deref(), Some("notepad"));
    assert!(
        image
            .note
            .as_deref()
            .unwrap()
            .contains("https://is.gd/synthetic")
    );
    assert!(item(r, "history dates").detail.contains("1 dates"));

    // Secrets: decrypted and planned, never printed.
    assert_eq!(
        item(r, "AmazonS3Settings.SecretAccessKey").outcome,
        Outcome::Mapped
    );
    let text = r.render();
    for secret in [
        "synthetic-secret-key",
        "AKIASYNTHETIC",
        "synthetic-paste-token",
    ] {
        assert!(
            !text.contains(secret),
            "{secret} leaked into the report:\n{text}"
        );
        assert!(!format!("{plan:?}").contains(secret));
    }
    assert!(text.contains("+ [uploaders.sharex-s3]"), "{text}");
    assert!(plan.has_changes());
}

#[test]
fn apply_writes_everything_and_a_second_import_changes_nothing() {
    let env = Env::new();
    let plan = env.preview(Options::default());
    let report = env.apply(plan).unwrap();
    assert!(report.applied);
    assert!(
        !report.items.iter().any(|i| i.area == Area::Uploaders
            && i.outcome == Outcome::Skipped
            && i.subject.starts_with("sharex-")),
        "{}",
        report.render()
    );

    let saved = env.settings();
    assert!(saved.uploaders.contains_key("sharex-s3"));
    assert!(
        env.settings_file
            .with_file_name("settings.toml.bak")
            .exists(),
        "the save path kept a backup"
    );
    let vault = env.vault.lock().unwrap().clone();
    assert_eq!(
        vault.get("sharex-s3-secret-access-key").map(String::as_str),
        Some("synthetic-secret-key")
    );
    assert_eq!(
        vault.get("sharex-s3-access-key-id").map(String::as_str),
        Some("AKIASYNTHETIC0000000")
    );
    assert!(
        vault.values().any(|v| v == "Bearer synthetic-paste-token"),
        "the .sxcu import stored the header"
    );
    let paste =
        std::fs::read_to_string(env.config.join("uploaders/sharex-Example-Paste.sxcu")).unwrap();
    assert!(!paste.contains("synthetic-paste-token"));
    assert!(
        env.config
            .join("uploaders/sharex-Example-Host.sxcu")
            .is_file()
    );
    assert_eq!(env.history.count(&Query::default()).unwrap(), 3);

    // Every destination the settings reference can be built.
    let service = crate::upload::UploadService::new(
        &saved,
        &env.config,
        Arc::new(LayeredSecretStore::with_backend(Box::new(TestVault(
            Arc::clone(&env.vault),
        )))),
        &upload::RetryPolicy::default(),
    );
    for info in service
        .list()
        .iter()
        .filter(|i| i.name.starts_with("sharex-"))
    {
        assert!(
            info.error.is_none(),
            "{} is broken: {:?}",
            info.name,
            info.error
        );
    }

    let again = env.preview(Options::default());
    assert!(!again.has_changes(), "{}", again.report.render());
    assert_eq!(again.report.changes, Vec::<String>::new());
    assert_eq!(
        item(&again.report, "Edit region").outcome,
        Outcome::Unchanged
    );
    assert_eq!(item(&again.report, "Amazon S3").outcome, Outcome::Unchanged);
    assert_eq!(
        item(&again.report, "custom uploader \"Example Host\"").outcome,
        Outcome::Unchanged
    );
    assert!(
        item(&again.report, "history entries")
            .detail
            .contains("3 already")
    );
    env.apply(again).unwrap();
    assert_eq!(env.settings(), saved);
    assert_eq!(env.history.count(&Query::default()).unwrap(), 3);
}

#[test]
fn taking_over_hotkeys_moves_them_from_builtin_workflows() {
    let env = Env::new();
    let plain = env.apply(env.preview(Options::default())).unwrap();
    assert!(plain.applied);
    // A later import with take-over binds the hotkeys to the already imported workflows
    // instead of adding copies.
    let count = env.settings().workflows.len();
    let plan = env.preview(Options {
        take_over_hotkeys: true,
        ..Options::default()
    });
    let s = plan.settings().clone();
    assert_eq!(s.workflows.len(), count, "{}", plan.report.render());
    assert_eq!(
        workflow(&s, "Capture region (from ShareX)")
            .trigger
            .hotkey
            .as_deref(),
        Some("Ctrl+PrintScreen")
    );
    assert_eq!(
        s.workflow_by_id("capture-region").unwrap().trigger.hotkey,
        None
    );
    assert_eq!(
        workflow(&s, "Record screen (from ShareX)")
            .trigger
            .hotkey
            .as_deref(),
        Some("Shift+PrintScreen")
    );
    assert!(
        plan.report
            .changes
            .iter()
            .any(|c| c.contains("capture-region: hotkey Ctrl+PrintScreen removed"))
    );
    assert_eq!(plan.blocking_issues(), Vec::<String>::new());
    env.apply(plan).unwrap();
}

#[test]
fn apply_refuses_when_settings_changed_after_preview() {
    let env = Env::new();
    let plan = env.preview(Options::default());
    let mut s = env.settings();
    s.general.image_quality = 42;
    s.save(&env.settings_file).unwrap();
    assert!(matches!(env.apply(plan), Err(ApplyError::Stale)));
    assert!(
        !env.config.join("uploaders").exists(),
        "nothing was written"
    );
    assert!(env.vault.lock().unwrap().is_empty());
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

#[test]
fn falls_back_to_backups_and_follows_personal_path() {
    let env = Env::new();
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("Data");
    copy_dir(&fixture(), &data);
    std::fs::create_dir_all(data.join("Backup")).unwrap();
    std::fs::copy(
        data.join("HotkeysConfig.json"),
        data.join("Backup/HotkeysConfig-2024-03-W1.json"),
    )
    .unwrap();
    std::fs::write(data.join("HotkeysConfig.json"), "{ truncated").unwrap();
    std::fs::write(root.path().join("PersonalPath.cfg"), "Data\r\n").unwrap();

    let located = locate(Some(root.path())).unwrap();
    assert_eq!(located.dir, data);
    assert!(located.how.contains("PersonalPath.cfg"));
    let plan = env.preview_dir(root.path(), Options::default());
    let hk = item(&plan.report, "HotkeysConfig.json");
    assert_eq!(hk.outcome, Outcome::Warning);
    assert!(
        hk.detail.contains("Backup/HotkeysConfig-2024-03-W1.json"),
        "{}",
        hk.detail
    );
    assert!(
        plan.settings()
            .workflows
            .iter()
            .any(|w| w.name == "Edit region")
    );

    assert!(locate(Some(&root.path().join("nothing"))).is_err());
}

#[test]
fn reads_sqlite_history_by_column_name() {
    let env = Env::new();
    let dir = tempfile::tempdir().unwrap();
    let conn = rusqlite::Connection::open(dir.path().join("History.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE History (Id INTEGER PRIMARY KEY, FileName TEXT, FilePath TEXT, DateTime TEXT,
            Type TEXT, Host TEXT, URL TEXT, Tags TEXT);
         INSERT INTO History VALUES (1, 'a.png', 'C:\\a.png', '2024-05-01T12:00:00Z', 'Image', 'Imgur',
            'https://i.example.com/a.png', '{\"WindowTitle\":\"Browser\"}');
         INSERT INTO History VALUES (2, 'b.txt', NULL, '2024-05-01T12:01:00Z', 'Text', 'Paste',
            'https://paste.example.com/b', NULL);",
    )
    .unwrap();
    drop(conn);
    let plan = env.preview_dir(dir.path(), Options::default());
    assert_eq!(plan.history.len(), 2, "{}", plan.report.render());
    assert_eq!(plan.history[0].window_title.as_deref(), Some("Browser"));
    assert_eq!(item(&plan.report, "History.db").outcome, Outcome::Warning);
    for f in ["ApplicationConfig.json", "HotkeysConfig.json"] {
        assert_eq!(item(&plan.report, f).outcome, Outcome::Skipped);
    }

    std::fs::write(dir.path().join("History.db"), b"not a database at all").unwrap();
    let plan = env.preview_dir(dir.path(), Options::default());
    assert!(
        item(&plan.report, "History.db")
            .detail
            .contains("not an SQLite database")
    );
}

#[test]
fn undecryptable_secrets_are_left_empty_and_reported() {
    struct Refuse;
    impl Unprotect for Refuse {
        fn unprotect(&self, _: &[u8]) -> Result<Vec<u8>, String> {
            Err("wrong user".into())
        }
    }
    let env = Env::new();
    let located = locate(Some(&fixture())).unwrap();
    let plan = preview(
        &located,
        &env.settings(),
        &env.config,
        None,
        Options::default(),
        &Refuse,
    );
    let r = &plan.report;
    assert!(
        item(r, "AmazonS3Settings.SecretAccessKey")
            .detail
            .contains("wrong user")
    );
    let missing = item(r, "S3 secret_access_key");
    assert_eq!(missing.outcome, Outcome::Skipped);
    assert!(
        missing
            .detail
            .contains("ssx uploaders secret set sharex-s3-secret-access-key")
    );
    assert_eq!(plan.history.len(), 0, "no history database given");
}

#[test]
fn history_can_be_left_out() {
    let env = Env::new();
    let plan = env.preview(Options {
        history: false,
        ..Options::default()
    });
    assert_eq!(plan.history.len(), 0);
    assert_eq!(item(&plan.report, "history").outcome, Outcome::Skipped);
}

#[test]
fn without_a_credential_store_nothing_points_at_missing_uploaders_and_secrets_are_retried() {
    let env = Env::new();
    let plan = env.preview(Options::default());
    let locked = || LayeredSecretStore::without_backend("locked");
    let report = apply(
        plan,
        &Target {
            settings_file: env.settings_file.clone(),
            config_dir: env.config.clone(),
            history: Some(&env.history),
            open_store: &locked,
        },
    )
    .unwrap();
    let paste = item(&report, "sharex-Example-Paste");
    assert_eq!(paste.outcome, Outcome::Skipped);
    assert!(
        paste.detail.contains("1 destination(s)"),
        "{}",
        paste.detail
    );
    let saved = env.settings();
    assert_eq!(saved.destinations.text, None, "back to the previous value");
    assert_eq!(saved.destinations.image.as_deref(), Some("sharex-s3"));
    assert!(
        env.config
            .join("uploaders/sharex-Example-Host.sxcu")
            .is_file(),
        "no credentials needed"
    );
    assert!(
        item(&report, "sharex-s3-access-key-id")
            .detail
            .contains("no OS credential store")
    );

    // Later, with a working store: the missing uploader and the secrets are filled in.
    let again = env.preview(Options::default());
    assert!(again.has_changes(), "the paste uploader is still to import");
    let report = env.apply(again).unwrap();
    assert!(
        env.config
            .join("uploaders/sharex-Example-Paste.sxcu")
            .is_file()
    );
    assert_eq!(
        env.settings().destinations.text.as_deref(),
        Some("sharex-Example-Paste")
    );
    let vault = env.vault.lock().unwrap().clone();
    assert_eq!(
        vault.get("sharex-s3-secret-access-key").map(String::as_str),
        Some("synthetic-secret-key")
    );
    assert!(
        item(&report, "sharex-s3-secret-access-key")
            .detail
            .contains("was missing")
    );
}
