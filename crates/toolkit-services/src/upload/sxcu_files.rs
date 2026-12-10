//! `.sxcu` files in the config directory: discovery, import and removal.
//!
//! `ShareX` users bring their custom uploaders as `.sxcu` files. ssx keeps imported copies in
//! `<config dir>/uploaders/<name>.sxcu`, so the set of destinations is visible, backed up
//! and hand-editable together with `settings.toml`; the file stem is the uploader name.

use std::{
    io::Write,
    path::{Path, PathBuf},
};

use upload::{SecretStore, sxcu::{CustomUploader, KEYRING_TEMPLATE_PREFIX}};

use super::config::{self, Built};
use crate::secrets::LayeredSecretStore;

/// The folder that holds imported `.sxcu` files.
pub fn sxcu_dir(config_dir: &Path) -> PathBuf {
    config_dir.join("uploaders")
}

/// The characters an uploader name may use (same rule as `workflows`'s validator).
pub fn valid_uploader_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Turns arbitrary text (a file stem, an uploader's display name) into a valid uploader name.
pub fn sanitize_name(raw: &str) -> String {
    let mut s: String = raw
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect();
    while s.starts_with(['.', '-']) {
        s.remove(0);
    }
    s.truncate(64);
    let s = s.trim_end_matches(['.', '-']).to_owned();
    if s.is_empty() { "custom".to_owned() } else { s }
}

/// Loads every `*.sxcu` file, sorted by file name. Returns `(name, path, result)`; a file
/// that cannot be loaded is reported, never skipped silently and never fatal.
pub fn load_dir(config_dir: &Path) -> Vec<(String, PathBuf, Result<Built, String>)> {
    let dir = sxcu_dir(config_dir);
    let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sxcu")) && p.is_file())
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let stem =
                path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let name = sanitize_name(&stem);
            let built = config::load_sxcu_file(&path);
            (name, path, built)
        })
        .collect()
}

/// Why an import failed.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    /// The source file could not be read or is not a usable `.sxcu`.
    #[error("{0}")]
    Invalid(String),
    /// `--name` is not a valid uploader name.
    #[error(
        "{0:?} is not a valid uploader name; use letters, digits, '.', '_' or '-' (at most 64 characters)"
    )]
    BadName(String),
    /// A file with this name is already imported.
    #[error("{} already exists; choose another --name, remove it first or pass --force", .0.display())]
    Exists(PathBuf),
    /// The new definition would contain credentials and the OS store could not save them.
    #[error("{0}")]
    CredentialStore(String),
    /// A failed import also left new credentials in the OS store.
    #[error("{cause}. Remove the remaining credentials from the OS credential store: {keys}")]
    CredentialRollback {
        /// Why the import did not complete.
        #[source]
        cause: Box<ImportError>,
        /// Names of entries that the credential store could not remove.
        keys: String,
    },
    /// Writing the copy failed.
    #[error("cannot write {}: {source}", path.display())]
    Write {
        /// Destination file.
        path: PathBuf,
        /// The OS error.
        #[source]
        source: std::io::Error,
    },
}

/// A successful import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    /// Name to use in settings and `--to`.
    pub name: String,
    /// Where the copy was written.
    pub path: PathBuf,
    /// The uploader's display name from the file.
    pub display_name: String,
    /// Non-fatal findings from the `.sxcu` checker.
    pub warnings: Vec<String>,
}

fn is_credential_field(field: &str) -> bool {
    let name: String = field
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    matches!(
        name.as_str(),
        "authorization" | "proxyauthorization" | "cookie" | "key" | "accesskey" | "auth"
            | "authkey" | "session" | "signature"
    ) || ["apikey", "token", "secret", "password"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn credential_fields(
    definition: &mut CustomUploader,
) -> impl Iterator<Item = (&'static str, &str, &mut String)> {
    [
        ("Headers", &mut definition.headers),
        ("Parameters", &mut definition.parameters),
        ("Arguments", &mut definition.arguments),
    ]
    .into_iter()
    .flat_map(|(group, fields)| {
        fields.iter_mut().filter_map(move |(field, value)| {
            (is_credential_field(field) && !value.is_empty()).then_some((group, field.as_str(), value))
        })
    })
}

fn credential_reference(value: &str) -> Option<&str> {
    value.strip_prefix(config::KEYRING_PREFIX)
        .or_else(|| value.strip_prefix(KEYRING_TEMPLATE_PREFIX))
}

/// Validates a definition for a new import and reports credential fields without their values.
pub fn read_import(path: &Path) -> Result<(CustomUploader, Vec<String>), String> {
    let mut definition = config::parse_sxcu(path)?;
    let authority = definition
        .request_url
        .split_once("://")
        .map_or(&definition.request_url[..], |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if authority.contains('@') {
        return Err("The request URL contains embedded credentials. Move authentication into a header with a keyring reference before importing.".into());
    }
    // The ShareX parser already moves URL query arguments into `parameters`.
    let mut credentials = Vec::new();
    let mut protected_fields = Vec::new();
    for (group, field, value) in credential_fields(&mut definition) {
        let name = format!("{group}.{field}");
        if let Some(name) = credential_reference(value) {
            if !valid_uploader_name(name) {
                return Err(format!("{group}.{field} has an invalid credential reference."));
            }
        } else {
            credentials.push(name.clone());
        }
        protected_fields.push(name);
    }
    let report = definition.check();
    if !report.errors.is_empty() {
        let messages: Vec<_> = report.errors.into_iter().map(|message| {
            if let Some(field) = protected_fields.iter().find(|field| {
                message.strip_prefix(field.as_str()).is_some_and(|suffix| suffix.starts_with(':'))
            }) {
                format!("{field} contains an invalid request template")
            } else if message.starts_with("RequestURL:") || message.starts_with("RequestURL scheme") {
                "RequestURL contains an invalid URL or template".to_owned()
            } else {
                message
            }
        }).collect();
        return Err(format!("{}: {}", path.display(), messages.join("; ")));
    }
    let mut warnings = report.warnings;
    if !credentials.is_empty() {
        warnings.push(format!(
            "Credentials in {} are managed by the OS credential store.", credentials.join(", ")
        ));
    }
    if !definition.data.is_empty() || !definition.extra.is_empty() {
        warnings.push(
            "Review custom body data and additional settings for credentials before import.".into(),
        );
    }
    Ok((definition, warnings))
}

/// Validates `source` and copies it to `<config dir>/uploaders/<name>.sxcu`.
///
/// The name is `name` if given, else derived from the file's `Name` (or its file stem). An
/// existing file is only replaced with `overwrite`.
pub fn import_sxcu(
    config_dir: &Path,
    source: &Path,
    name: Option<&str>,
    overwrite: bool,
) -> Result<Imported, ImportError> {
    import_with_store(config_dir, source, name, overwrite, LayeredSecretStore::open)
}

pub(crate) fn import_with_store(
    config_dir: &Path,
    source: &Path,
    name: Option<&str>,
    overwrite: bool,
    open_store: impl FnOnce() -> LayeredSecretStore,
) -> Result<Imported, ImportError> {
    let (mut def, warnings) = read_import(source).map_err(ImportError::Invalid)?;
    let display_name = def.display_name();
    let name = match name {
        Some(n) if valid_uploader_name(n) => n.to_owned(),
        Some(n) => return Err(ImportError::BadName(n.to_owned())),
        None => {
            let stem = source.file_stem().map(|s| s.to_string_lossy().into_owned());
            sanitize_name(&if def.name.trim().is_empty() {
                stem.unwrap_or_default()
            } else {
                def.name.clone()
            })
        }
    };
    let dest = sxcu_dir(config_dir).join(format!("{name}.sxcu"));
    if dest.exists() && !overwrite {
        return Err(ImportError::Exists(dest));
    }
    let write = |source| ImportError::Write {
        path: dest.clone(),
        source,
    };
    let folder = sxcu_dir(config_dir);
    std::fs::create_dir_all(&folder).map_err(write)?;
    let mut temporary = tempfile::Builder::new()
        .prefix("sxcu-")
        .rand_bytes(24)
        .tempfile_in(&folder)
        .map_err(write)?;
    let secret_prefix = temporary.path().file_name().unwrap_or_default().to_string_lossy().into_owned();
    let store = if let Some((group, field, _)) = credential_fields(&mut def)
        .find(|(_, _, value)| credential_reference(value).is_none())
    {
        let store = open_store();
        if !store.status().persistent {
            return Err(ImportError::CredentialStore(format!(
                "Unlock or set up the OS credential store before importing {group}.{field}."
            )));
        }
        Some(store)
    } else {
        None
    };
    let mut written = Vec::new();
    let publish = || -> Result<(), ImportError> {
        if let Some(store) = &store {
            for (group, field, value) in credential_fields(&mut def)
                .filter(|(_, _, value)| credential_reference(value).is_none())
            {
                let key = format!("{secret_prefix}-{}", written.len());
                written.push(key.clone());
                store.set(&key, value).map_err(|_| {
                    ImportError::CredentialStore(format!(
                        "The OS credential store could not save {group}.{field}. Unlock it and retry the import."
                    ))
                })?;
                let prefix = if value.contains(['{', '\\', '%']) {
                    KEYRING_TEMPLATE_PREFIX
                } else {
                    config::KEYRING_PREFIX
                };
                *value = format!("{prefix}{key}");
            }
        }
        // Re-serialize the sanitized definition in canonical ShareX form.
        temporary.write_all(def.to_json_string().as_bytes()).map_err(write)?;
        temporary.as_file().sync_all().map_err(write)?;
        if overwrite {
            temporary.persist(&dest).map_err(|error| write(error.error))?;
        } else {
            temporary.persist_noclobber(&dest).map_err(|error| {
                if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                    ImportError::Exists(dest.clone())
                } else {
                    write(error.error)
                }
            })?;
        }
        Ok(())
    };
    if let Err(cause) = publish() {
        let remaining: Vec<_> = written.into_iter().filter(|key| {
            store.as_ref().is_some_and(|store| store.delete(key).is_err())
        }).collect();
        if remaining.is_empty() {
            return Err(cause);
        }
        return Err(ImportError::CredentialRollback { cause: Box::new(cause), keys: remaining.join(", ") });
    }
    Ok(Imported {
        name,
        path: dest,
        display_name,
        warnings,
    })
}

/// Removes the imported `.sxcu` called `name`. Returns `false` if there was none.
pub fn remove_sxcu(config_dir: &Path, name: &str) -> std::io::Result<bool> {
    if !valid_uploader_name(name) {
        return Ok(false);
    }
    match std::fs::remove_file(sxcu_dir(config_dir).join(format!("{name}.sxcu"))) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::SecretBackend;
    use std::{collections::HashMap, sync::{Arc, Mutex}};

    const GOOD: &str = r#"{"Version":"14.0.0","Name":"My Host!","DestinationType":"ImageUploader",
        "RequestMethod":"POST","RequestURL":"http://127.0.0.1:9/up","Body":"MultipartFormData",
        "FileFormName":"file","URL":"{json:url}"}"#;

    type TestSecrets = Arc<Mutex<HashMap<String, String>>>;

    struct TestVault {
        entries: TestSecrets,
        collision: Option<PathBuf>,
    }

    impl SecretBackend for TestVault {
        fn name(&self) -> &'static str { "test vault" }

        fn get(&self, key: &str) -> Result<Option<String>, String> {
            Ok(self.entries.lock().unwrap().get(key).cloned())
        }

        fn set(&self, key: &str, value: &str) -> Result<(), String> {
            self.entries.lock().unwrap().insert(key.into(), value.into());
            if let Some(collision) = &self.collision {
                std::fs::write(collision, "competing import").unwrap();
            }
            Ok(())
        }

        fn delete(&self, key: &str) -> Result<(), String> {
            self.entries.lock().unwrap().remove(key);
            Ok(())
        }
    }

    fn credential_source(dir: &Path) -> PathBuf {
        let source = dir.join("source.sxcu");
        let text = GOOD
            .replace("/up\"", "/up?api_key=fixture-query\"")
            .replace(
                r#""RequestMethod""#,
                r#""Headers":{"Authorization":"Bearer fixture-token"},"Arguments":{"client_secret":"fixture-{input}"},"RequestMethod""#,
            );
        std::fs::write(&source, &text).unwrap();
        source
    }

    #[test]
    fn names_are_sanitised_and_validated() {
        assert_eq!(sanitize_name("My Host!"), "My-Host");
        assert_eq!(sanitize_name("../../etc/passwd"), "etc-passwd");
        assert_eq!(sanitize_name("  "), "custom");
        assert_eq!(sanitize_name("é"), "custom");
        assert!(sanitize_name(&"a".repeat(200)).len() <= 64);
        assert!(valid_uploader_name("a.b_c-d"));
        for bad in ["", "a b", "a/b", "a\\b", &"x".repeat(65)] {
            assert!(!valid_uploader_name(bad), "{bad}");
        }
    }

    #[test]
    fn imports_move_credentials_to_the_os_store() {
        let config = tempfile::tempdir().unwrap();
        let source = credential_source(config.path());
        let error = import_with_store(config.path(), &source, None, false, || {
            LayeredSecretStore::without_backend("locked")
        }).unwrap_err();
        assert!(error.to_string().contains("Headers.Authorization"));
        assert!(!error.to_string().contains("fixture-token"));
        assert!(load_dir(config.path()).is_empty());

        let entries = TestSecrets::default();
        let imported = import_with_store(config.path(), &source, None, false, || {
            LayeredSecretStore::with_backend(Box::new(TestVault {
                entries: Arc::clone(&entries),
                collision: None,
            }))
        }).unwrap();
        let serialized = std::fs::read_to_string(&imported.path).unwrap();
        assert!(!serialized.contains("fixture-"));
        let imported_def = CustomUploader::from_json_str(&serialized).unwrap();
        let values = entries.lock().unwrap();
        for (reference, expected) in [
            (&imported_def.headers["Authorization"], "Bearer fixture-token"),
            (&imported_def.parameters["api_key"], "fixture-query"),
            (&imported_def.arguments["client_secret"], "fixture-{input}"),
        ] {
            assert_eq!(values[credential_reference(reference).unwrap()], expected);
        }
        assert!(imported_def.arguments["client_secret"].starts_with(KEYRING_TEMPLATE_PREFIX));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                imported.path.metadata().unwrap().permissions().mode() & 0o077,
                0
            );
        }
    }

    #[test]
    fn publication_conflicts_roll_back_new_credentials() {
        let config = tempfile::tempdir().unwrap();
        let source = credential_source(config.path());
        let collision = sxcu_dir(config.path()).join("My-Host.sxcu");
        let entries = TestSecrets::default();
        let result = import_with_store(config.path(), &source, None, false, || {
            LayeredSecretStore::with_backend(Box::new(TestVault {
                entries: Arc::clone(&entries),
                collision: Some(collision.clone()),
            }))
        });
        assert!(matches!(result, Err(ImportError::Exists(path)) if path == collision));
        assert!(entries.lock().unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(collision).unwrap(), "competing import");
    }

    #[test]
    fn existing_references_do_not_require_a_new_vault_write() {
        let config = tempfile::tempdir().unwrap();
        let source = credential_source(config.path());
        let text = std::fs::read_to_string(&source).unwrap()
            .replace("Bearer fixture-token", "keyring:auth")
            .replace("fixture-query", "keyring:query")
            .replace("fixture-{input}", "keyring-template:template");
        std::fs::write(&source, text).unwrap();
        import_with_store(config.path(), &source, None, false, || panic!("the store is not needed")).unwrap();
    }

    #[test]
    fn import_errors_keep_embedded_and_invalid_credentials_private() {
        let config = tempfile::tempdir().unwrap();
        let source = credential_source(config.path());
        let text = std::fs::read_to_string(&source).unwrap();
        std::fs::write(&source, text.replace("fixture-{input}", "{unknown-fixture}")).unwrap();
        let error = read_import(&source).unwrap_err();
        assert!(error.contains("Arguments.client_secret"));
        assert!(!error.contains("unknown-fixture"));

        std::fs::write(&source, text.replace("://127.0.0.1", "://fixture-user:fixture-password@127.0.0.1")).unwrap();
        let error = read_import(&source).unwrap_err();
        assert!(error.contains("Move authentication into a header"));
        assert!(!error.contains("fixture-password"));
    }

    #[test]
    fn import_list_and_remove_round_trip() {
        let cfg = tempfile::tempdir().unwrap();
        let src = cfg.path().join("download.sxcu");
        std::fs::write(&src, GOOD).unwrap();

        let imp = import_sxcu(cfg.path(), &src, None, false).unwrap();
        assert_eq!(imp.name, "My-Host", "derived from the Name field");
        assert_eq!(imp.display_name, "My Host!");
        assert!(imp.path.ends_with("uploaders/My-Host.sxcu"));

        let dir = load_dir(cfg.path());
        assert_eq!(dir.len(), 1);
        assert_eq!(dir[0].0, "My-Host");
        assert!(dir[0].2.is_ok());

        let again = import_sxcu(cfg.path(), &src, None, false).unwrap_err();
        assert!(matches!(again, ImportError::Exists(_)), "{again}");
        assert!(import_sxcu(cfg.path(), &src, None, true).is_ok(), "--force replaces");
        let named = import_sxcu(cfg.path(), &src, Some("other"), false).unwrap();
        assert_eq!(named.name, "other");
        assert!(matches!(
            import_sxcu(cfg.path(), &src, Some("a/b"), false),
            Err(ImportError::BadName(_))
        ));

        assert!(remove_sxcu(cfg.path(), "My-Host").unwrap());
        assert!(!remove_sxcu(cfg.path(), "My-Host").unwrap());
        assert!(!remove_sxcu(cfg.path(), "../evil").unwrap(), "no path traversal");
        assert_eq!(load_dir(cfg.path()).len(), 1);
    }

    #[test]
    fn invalid_files_are_rejected_and_broken_ones_are_reported() {
        let cfg = tempfile::tempdir().unwrap();
        let bad = cfg.path().join("bad.sxcu");
        std::fs::write(&bad, "{nope").unwrap();
        assert!(matches!(import_sxcu(cfg.path(), &bad, None, false), Err(ImportError::Invalid(_))));
        assert!(!sxcu_dir(cfg.path()).exists(), "nothing was created for a rejected import");

        std::fs::create_dir_all(sxcu_dir(cfg.path())).unwrap();
        std::fs::write(sxcu_dir(cfg.path()).join("broken.sxcu"), "{nope").unwrap();
        std::fs::write(sxcu_dir(cfg.path()).join("fine.SXCU"), GOOD).unwrap();
        std::fs::write(sxcu_dir(cfg.path()).join("notes.txt"), "ignored").unwrap();
        let dir = load_dir(cfg.path());
        assert_eq!(dir.len(), 2, "only .sxcu files, any case");
        assert!(dir.iter().find(|d| d.0 == "broken").unwrap().2.is_err());
        assert!(dir.iter().find(|d| d.0 == "fine").unwrap().2.is_ok());
        assert!(load_dir(&cfg.path().join("missing")).is_empty());
    }
}
