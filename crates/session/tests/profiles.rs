//! Replays every recorded profile in `tests/profiles/` and asserts its plan.
//!
//! Each fixture is a `ProfileExport` (the `--diagnose --export-profile` output). The test
//! checks three things: the derived fields (`session_type`, `desktop`, `sandbox`) still
//! follow from `env`, the file is already redacted, and `plan(profile)` equals the recorded
//! `plan`. Set `KIELBOX_UPDATE_PROFILES=1` to rewrite the recorded plans after an intended
//! change, then review the diff. See `docs/SETUP_DIAGNOSTICS.md` for adding a fixture.

use std::path::{Path, PathBuf};

use session::{ProfileExport, SessionProfile, plan};

fn fixtures() -> Vec<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/profiles");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
}

#[test]
fn recorded_profiles_replay_to_their_plans() {
    let update = std::env::var_os("KIELBOX_UPDATE_PROFILES").is_some();
    let files = fixtures();
    assert!(
        files.len() >= 9,
        "expected the recorded desktops, found {files:?}"
    );
    let mut failures = Vec::new();
    for path in files {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let mut fixture: ProfileExport =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(fixture.schema, session::PROFILE_SCHEMA, "{name}");

        let derived = SessionProfile {
            capabilities: fixture.profile.capabilities.clone(),
            ..SessionProfile::from_env(fixture.profile.os, fixture.profile.env.clone())
        };
        assert_eq!(
            derived, fixture.profile,
            "{name}: derived fields disagree with env"
        );
        assert_eq!(
            fixture.profile.redacted(),
            fixture.profile,
            "{name}: fixture is not redacted"
        );

        let got = plan(&fixture.profile);
        if got != fixture.plan {
            if update {
                fixture.plan = got;
                std::fs::write(&path, fixture.to_json() + "\n").unwrap();
            } else {
                failures.push(format!(
                    "{name}:\n  recorded {}\n  planned  {}",
                    serde_json::to_string(&fixture.plan).unwrap(),
                    serde_json::to_string(&got).unwrap()
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "plans changed (KIELBOX_UPDATE_PROFILES=1 to accept):\n{}",
        failures.join("\n")
    );
}
