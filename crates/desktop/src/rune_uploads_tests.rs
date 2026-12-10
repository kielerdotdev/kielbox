use super::*;
use crate::{preferences::Uploads, rune_ui};
use rune::{Env, Key, KeyEvent, Runtime};
use std::time::{Duration, UNIX_EPOCH};
use upload::immich::Credential;

const ORIGIN: &str = "https://photos.example.com";

fn destination() -> Destination {
    uploads::immich_destination(uploads::DEFAULT_ID, ORIGIN, &Credential::Key("k".into()))
}

fn prefs(configured: bool, screenshots: bool, recordings: bool) -> Preferences {
    Preferences {
        uploads: Uploads {
            destinations: if configured { vec![destination()] } else { vec![] },
            auto_upload_screenshots: screenshots,
            auto_upload_recordings: recordings,
            copy_link_after_upload: false,
        },
        ..Preferences::default()
    }
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn known(modified_seconds: u64) -> Known {
    Known {
        asset_id: "asset".into(),
        size: 10,
        modified_ms: uploads::unix_ms(at(modified_seconds)),
    }
}

fn apply(state: &mut State, event: Event) -> Vec<Outcome> {
    let mut out = Vec::new();
    state.apply(event, &mut out);
    out
}

#[test]
fn a_card_shows_activity_first_then_whether_the_file_is_still_the_uploaded_one() {
    let mut state = State::new(false);
    let clip = PathBuf::from("clip.mp4");
    assert_eq!(state.card(&clip, Some(at(100))), Card::NotUploaded);

    state.known.insert(clip.clone(), known(100));
    assert_eq!(state.card(&clip, Some(at(100))), Card::Uploaded);
    assert_eq!(state.card(&clip, None), Card::Uploaded, "not scanned yet");
    assert_eq!(
        state.card(&clip, Some(at(101))),
        Card::NotUploaded,
        "edited since the upload"
    );

    state.activity.insert(clip.clone(), Activity::Queued);
    assert_eq!(state.card(&clip, Some(at(100))), Card::Queued);
    state
        .activity
        .insert(clip.clone(), Activity::Uploading { sent: 0, total: 0 });
    assert_eq!(state.card(&clip, None), Card::Uploading(0));
    state.activity.insert(
        clip.clone(),
        Activity::Uploading {
            sent: 421,
            total: 1000,
        },
    );
    assert_eq!(state.card(&clip, None), Card::Uploading(42));
    state.activity.insert(
        clip.clone(),
        Activity::Uploading {
            sent: 2000,
            total: 1000,
        },
    );
    assert_eq!(state.card(&clip, None), Card::Uploading(100));
    state
        .activity
        .insert(clip.clone(), Activity::Failed("boom".into()));
    assert_eq!(state.card(&clip, None), Card::Failed("boom".into()));
}

#[test]
fn worker_events_drive_the_card_and_the_notices() {
    let mut state = State::new(false);
    let clip = PathBuf::from("clip.mp4");
    state.activity.insert(clip.clone(), Activity::Queued);

    apply(&mut state, Event::Started { path: clip.clone() });
    apply(
        &mut state,
        Event::Progress {
            path: clip.clone(),
            sent: 50,
            total: Some(100),
        },
    );
    assert_eq!(state.card(&clip, None), Card::Uploading(50));
    // A late progress report after the upload ended must not resurrect the spinner.
    let out = apply(
        &mut state,
        Event::Uploaded {
            path: clip.clone(),
            asset_id: "asset".into(),
            size: 100,
            modified_ms: uploads::unix_ms(at(7)),
            link: Some("https://photos.example.com/share/k/photos/asset".into()),
        },
    );
    assert_eq!(
        out,
        vec![Outcome::Uploaded {
            link: Some("https://photos.example.com/share/k/photos/asset".into())
        }]
    );
    apply(
        &mut state,
        Event::Progress {
            path: clip.clone(),
            sent: 100,
            total: Some(100),
        },
    );
    assert_eq!(state.card(&clip, Some(at(7))), Card::Uploaded);
    assert_eq!(state.known[&clip].asset_id, "asset");

    // Copy link: the worker answers with the link, the UI copies it.
    let out = apply(
        &mut state,
        Event::Link {
            path: clip.clone(),
            url: "https://photos.example.com/share/k/photos/asset".into(),
        },
    );
    assert_eq!(
        out,
        vec![Outcome::Copy("https://photos.example.com/share/k/photos/asset".into())]
    );

    // A failed copy leaves the upload alone; a failed upload offers a retry.
    let out = apply(
        &mut state,
        Event::Failed {
            path: clip.clone(),
            message: "the share link is no longer saved".into(),
        },
    );
    assert!(matches!(&out[..], [Outcome::Notice(NoticeKind::Error, m)] if m == "Upload: The share link is no longer saved."));
    assert_eq!(state.card(&clip, Some(at(7))), Card::Uploaded);
    let other = PathBuf::from("other.mp4");
    state.activity.insert(other.clone(), Activity::Queued);
    apply(
        &mut state,
        Event::Failed {
            path: other.clone(),
            message: "network".into(),
        },
    );
    assert!(matches!(state.card(&other, None), Card::Failed(m) if m.contains("Network")));

    // A cancelled upload returns to "not uploaded"; a changed file forgets its upload.
    state.activity.insert(other.clone(), Activity::Queued);
    apply(
        &mut state,
        Event::Cancelled {
            path: other.clone(),
        },
    );
    assert_eq!(state.card(&other, None), Card::NotUploaded);
    let out = apply(&mut state, Event::Stale { path: clip.clone() });
    assert!(matches!(&out[..], [Outcome::Notice(NoticeKind::Error, _)]));
    assert_eq!(state.card(&clip, None), Card::NotUploaded);
}

#[test]
fn a_saved_link_clears_the_field_and_a_check_remembers_the_album() {
    let mut state = State::new(false);
    state.link = TextEdit::new("https://photos.example.com/share/k").secure();
    let saved = uploads::SavedLink {
        destination: destination(),
        saved_in: "Windows Credential Manager".into(),
        changed: true,
    };
    let out = apply(&mut state, Event::Saved(Ok(saved.clone())));
    assert_eq!(out, vec![Outcome::Saved(saved)]);
    assert!(state.link.text.is_empty() && state.link.is_secure());
    apply(
        &mut state,
        Event::Credentials {
            saved_in: Some("Windows Credential Manager".into()),
        },
    );
    assert_eq!(state.saved_in.as_deref(), Some("Windows Credential Manager"));

    // A result nobody waits for (a check of a link replaced since) is ignored.
    let report = upload::CheckReport {
        summary: "Immich v3.4.2: uploads go to album \"Old\".".into(),
        album_name: Some("Old".into()),
        ..Default::default()
    };
    apply(&mut state, Event::Checked(Ok(report)));
    assert_eq!(state.check, Check::Idle);
    assert_eq!(state.album, None);

    state.check = Check::Running;
    apply(
        &mut state,
        Event::Checked(Ok(upload::CheckReport {
            summary: "Immich v3.4.2: uploads go to album \"Trip\".".into(),
            album_name: Some("Trip".into()),
            ..Default::default()
        })),
    );
    assert!(matches!(&state.check, Check::Connected(s) if s.contains("Trip")));
    assert_eq!(state.album.as_deref(), Some("Trip"));
    state.check = Check::Running;
    let out = apply(
        &mut state,
        Event::Checked(Err("this share link does not allow uploads".into())),
    );
    assert!(out.is_empty());
    assert_eq!(
        state.check,
        Check::Failed("This share link does not allow uploads.".into())
    );
}

#[test]
fn a_link_that_does_not_parse_is_rejected_before_anything_is_saved() {
    let p = prefs(false, false, false);
    let mut state = State::new(false);
    for bad in ["", "photos.example.com", "https://photos.example.com/albums/1"] {
        state.link = TextEdit::new(bad);
        state.save_link(&p);
        assert!(matches!(&state.check, Check::Failed(m) if m.contains("shared link")), "{bad}");
    }
    // A good link with no worker (headless) fails to reach the worker, nothing else.
    state.link = TextEdit::new("https://photos.example.com/share/abc");
    state.save_link(&p);
    assert!(matches!(&state.check, Check::Failed(m) if m.contains("not available")));
}

#[test]
fn capture_consent_is_bound_to_the_destination_kind_and_current_opt_in() {
    let mut rt = runtime(|_| {});
    rt.state.preferences = prefs(true, true, false);
    assert!(capture_consent(&rt.state).is_none(), "no saved key yet");
    rt.state.uploads.saved_in = Some("fixture keyring".into());
    let original = capture_consent(&rt.state).unwrap();
    assert_eq!(original.destination, destination());

    // Screenshots only: a recording made with this consent is not uploaded.
    assert!(!consent_covers(&rt.state, Path::new("recording.mp4"), &original));
    assert!(consent_covers(&rt.state, Path::new("shot.png"), &original));
    assert!(!consent_covers(&rt.state, Path::new("notes.txt"), &original));

    rt.state.preferences.uploads.auto_upload_screenshots = false;
    assert!(capture_consent(&rt.state).is_none());
    rt.state.preferences.uploads.auto_upload_recordings = true;
    let recordings = capture_consent(&rt.state).unwrap();
    assert!(!recordings.screenshots && recordings.recordings);

    // Another destination: consent given for the old one no longer applies.
    let mut other = destination();
    other.settings.insert("server".into(), "https://other.example.com".into());
    rt.state.preferences.uploads.destinations = vec![other];
    let current = capture_consent(&rt.state).unwrap();
    assert_ne!(original.destination, current.destination);
}

#[test]
fn a_consent_from_an_older_settings_generation_covers_nothing() {
    let mut rt = runtime(|_| {});
    rt.state.preferences = prefs(true, true, true);
    rt.state.uploads.saved_in = Some("fixture keyring".into());
    let consent = capture_consent(&rt.state).unwrap();
    assert!(consent_covers(&rt.state, Path::new("recording.mp4"), &consent));
    // Turning recordings off and on again bumps the generation: the capture that started
    // before keeps no consent.
    rt.state.uploads.consent_generation = rt.state.uploads.consent_generation.wrapping_add(1);
    assert!(!consent_covers(&rt.state, Path::new("recording.mp4"), &consent));
    assert!(!consent_covers(&rt.state, Path::new("shot.png"), &consent));
    let current = capture_consent(&rt.state).unwrap();
    assert!(consent_covers(&rt.state, Path::new("shot.png"), &current));
}

#[test]
fn a_disabled_state_never_starts_a_worker() {
    let p = prefs(true, true, true);
    let mut state = State::new(false);
    state.start(std::sync::Arc::new(|| {}), &p);
    state.upload(&p, PathBuf::from("clip.mp4"));
    assert!(state.activity.is_empty(), "nothing queued without a worker");
    state.check(&p);
    assert!(matches!(state.check, Check::Failed(_)));
    state.shutdown();
}

#[test]
fn unsupported_formats_are_never_queued() {
    let p = prefs(true, false, false);
    assert!(State::accepts(&p, Path::new("shot.png")));
    assert!(!State::accepts(&p, Path::new("edit.ssxe")));
    assert!(!State::accepts(&prefs(false, false, false), Path::new("shot.png")));
}

#[test]
fn engine_messages_become_sentences() {
    assert_eq!(sentence("the share link is invalid"), "The share link is invalid.");
    assert_eq!(sentence("Already one."), "Already one.");
    assert_eq!(sentence("  "), "");
}

// ---- rendered UI ------------------------------------------------------------------------

fn runtime(configure: impl FnOnce(&mut rune_ui::State)) -> Runtime<rune_ui::State> {
    let mut state = rune_ui::State::with_headless(true);
    configure(&mut state);
    let mut rt = Runtime::new(state, rune_ui::view, (1200.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn click(rt: &mut Runtime<rune_ui::State>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("Missing clickable element: {key}"));
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn with_library(s: &mut rune_ui::State, configured: bool) {
    s.preferences = prefs(configured, false, false);
    s.files = ["a.png", "b.mp4", "c.mp4", "d.mp4", "e.mp4", "f.ssxe"]
        .map(PathBuf::from)
        .to_vec();
}

#[test]
fn cards_show_an_upload_button_only_when_a_destination_is_configured() {
    let rt = runtime(|s| with_library(s, false));
    assert!(rt.find("capture-0").is_some());
    assert!(rt.find("upload-0").is_none());
    drop(rt);

    let mut rt = runtime(|s| {
        with_library(s, true);
        let p = &s.files;
        s.uploads.activity.insert(p[1].clone(), Activity::Queued);
        s.uploads.activity.insert(
            p[2].clone(),
            Activity::Uploading {
                sent: 42,
                total: 100,
            },
        );
        s.uploads.known.insert(p[3].clone(), known(1));
        s.uploads
            .activity
            .insert(p[4].clone(), Activity::Failed("nope".into()));
    });
    for i in 0..6 {
        assert!(
            rt.find(&format!("upload-{i}")).is_some(),
            "card {i} has its upload button"
        );
    }
    // Pressing the idle button with no worker leaves the card as it was.
    click(&mut rt, "upload-0");
    assert_eq!(
        rt.state.uploads.card(&PathBuf::from("a.png"), None),
        Card::NotUploaded
    );
    // The project card's button is disabled: pressing it queues nothing.
    click(&mut rt, "upload-5");
    assert!(!rt.state.uploads.activity.contains_key(&PathBuf::from("f.ssxe")));
}

#[test]
fn the_uploads_settings_tab_is_reachable_and_edits_preferences() {
    let mut rt = runtime(|_| {});
    click(&mut rt, "nav-settings");
    click(&mut rt, "settings-tab-5");
    assert_eq!(rt.state.settings_tab, 5);
    for key in [
        "uploads-link",
        "uploads-save",
        "uploads-check",
        "uploads-auto-screenshots",
        "uploads-auto-recordings",
        "uploads-copy-link",
        "uploads-remove",
    ] {
        assert!(rt.find(key).is_some(), "{key} is on the tab");
    }
    let u = || Uploads::default();
    assert_eq!(rt.state.preferences.uploads, u());
    click(&mut rt, "uploads-auto-screenshots");
    assert!(rt.state.preferences.uploads.auto_upload_screenshots);
    assert!(!rt.state.preferences.uploads.auto_upload_recordings);
    click(&mut rt, "uploads-auto-recordings");
    assert!(rt.state.preferences.uploads.auto_upload_recordings);
    click(&mut rt, "uploads-copy-link");
    assert!(rt.state.preferences.uploads.copy_link_after_upload);

    // Typing a link that is not a share link and saving: rejected, nothing persisted.
    click(&mut rt, "uploads-link");
    rt.key(KeyEvent {
        key: Key::Text("https://photos.example.com/albums/1".into()),
        mods: Default::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.uploads.link.is_secure());
    assert!(!format!("{:?}", rt.state.uploads.link).contains("albums"));
    click(&mut rt, "uploads-save");
    assert!(matches!(&rt.state.uploads.check, Check::Failed(m) if m.contains("shared link")));
    assert!(rt.state.preferences.uploads.destinations.is_empty());
}

#[test]
fn a_saved_link_hides_the_field_until_replace_and_remove_forgets_it() {
    let mut rt = runtime(|s| {
        s.preferences = prefs(true, true, true);
        s.uploads.saved_in = Some("Windows Credential Manager".into());
        s.uploads.known.insert(PathBuf::from("a.png"), known(1));
    });
    click(&mut rt, "nav-settings");
    click(&mut rt, "settings-tab-5");
    assert!(rt.find("uploads-link").is_none());
    assert!(rt.find("uploads-replace").is_some());
    click(&mut rt, "uploads-replace");
    assert!(rt.find("uploads-link").is_some());

    let generation = rt.state.uploads.consent_generation;
    click(&mut rt, "uploads-remove");
    assert!(rt.state.preferences.uploads.destinations.is_empty());
    let u = &rt.state.preferences.uploads;
    assert!(
        !u.auto_upload_screenshots && !u.auto_upload_recordings,
        "a link saved later needs a new opt-in"
    );
    assert!(rt.state.uploads.saved_in.is_none() && rt.state.uploads.known.is_empty());
    assert_ne!(rt.state.uploads.consent_generation, generation);
    assert!(capture_consent(&rt.state).is_none());
}

fn saved(changed: bool) -> uploads::SavedLink {
    uploads::SavedLink {
        destination: destination(),
        saved_in: "test".into(),
        changed,
    }
}

#[test]
fn a_saved_link_becomes_the_destination_through_poll() {
    let mut rt = runtime(|s| s.preferences = prefs(false, true, false));
    rt.state.uploads.known.insert(PathBuf::from("old.png"), known(1));
    rt.state.uploads.replacing = true;
    let generation = rt.state.uploads.consent_generation;
    let mut out = Vec::new();
    rt.state.uploads.apply(Event::Saved(Ok(saved(true))), &mut out);
    let [Outcome::Saved(link)] = &out[..] else {
        panic!("{out:?}")
    };
    link_saved(&mut rt.state, link.clone());
    assert_eq!(rt.state.preferences.uploads.active(), Some(&destination()));
    assert!(rt.state.uploads.known.is_empty());
    assert_ne!(rt.state.uploads.consent_generation, generation);
    assert_eq!(rt.state.uploads.saved_in.as_deref(), Some("test"));
    assert!(!rt.state.uploads.replacing);

    // The same link pasted again: what was uploaded is still known.
    rt.state.uploads.known.insert(PathBuf::from("old.png"), known(1));
    let generation = rt.state.uploads.consent_generation;
    link_saved(&mut rt.state, saved(false));
    assert_eq!(rt.state.uploads.known.len(), 1);
    assert_eq!(rt.state.uploads.consent_generation, generation);
}

#[test]
fn a_link_whose_preferences_cannot_be_saved_leaves_everything_as_it_was() {
    let mut rt = runtime(|s| {
        s.preferences = prefs(false, true, false);
        assert!(s.save_preferences());
    });
    rt.state.uploads.known.insert(PathBuf::from("old.png"), known(1));
    let generation = rt.state.uploads.consent_generation;
    rt.state.failing_saves = Some("Disk full");
    link_saved(&mut rt.state, saved(true));
    assert!(rt.state.preferences.uploads.destinations.is_empty());
    assert!(rt.state.preferences.uploads.auto_upload_screenshots, "the rest is restored too");
    assert_eq!(rt.state.uploads.known.len(), 1);
    assert_eq!(rt.state.uploads.consent_generation, generation);
    assert!(matches!(&rt.state.uploads.check, Check::Failed(m) if m.contains("Could not save")));
}

#[test]
fn switches_whose_save_fails_keep_the_saved_value() {
    let mut rt = runtime(|s| {
        s.preferences = prefs(true, false, false);
        assert!(s.save_preferences());
    });
    rt.state.uploads.saved_in = Some("test".into());
    click(&mut rt, "nav-settings");
    click(&mut rt, "settings-tab-5");
    let generation = rt.state.uploads.consent_generation;
    rt.state.failing_saves = Some("Disk full");
    for key in ["uploads-auto-screenshots", "uploads-auto-recordings", "uploads-copy-link"] {
        click(&mut rt, key);
    }
    let u = &rt.state.preferences.uploads;
    assert!(!u.auto_upload_screenshots && !u.auto_upload_recordings && !u.copy_link_after_upload);
    assert!(capture_consent(&rt.state).is_none(), "nothing is uploaded on an unsaved opt-in");
    assert_eq!(rt.state.uploads.consent_generation, generation);

    rt.state.failing_saves = None;
    click(&mut rt, "uploads-auto-screenshots");
    assert!(rt.state.preferences.uploads.auto_upload_screenshots);
    assert!(capture_consent(&rt.state).is_some());
}

#[test]
fn the_wine_fixture_scenes_cover_the_tab_and_every_card_state() {
    let rt = runtime(crate::rune_fixtures::uploads_settings);
    assert_eq!(rt.state.settings_tab, 5);
    assert!(rt.find("uploads-replace").is_some() && rt.find("uploads-check").is_some());

    let rt = runtime(crate::rune_fixtures::uploads_cards);
    let s = &rt.state;
    let states: Vec<Card> = s
        .files
        .iter()
        .map(|p| s.uploads.card(p, s.file_times.get(p).copied()))
        .collect();
    assert_eq!(
        states,
        vec![
            Card::NotUploaded,
            Card::Queued,
            Card::Uploading(42),
            Card::Uploaded,
            Card::Failed("Upload: network error.".into()),
            Card::NotUploaded,
        ]
    );
    assert!(!State::accepts(&s.preferences, &s.files[5]), "the project card is disabled");
    for i in 0..states.len() {
        assert!(rt.find(&format!("upload-{i}")).is_some(), "card {i}");
    }
}
