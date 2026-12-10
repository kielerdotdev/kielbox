//! The local log file receives the same correlated JSON as stderr. A separate test binary:
//! the subscriber is process-global.
#[test]
fn events_reach_the_log_file_and_panics_are_recorded_directly() {
    let dir = std::env::temp_dir().join(format!("kielbox-telemetry-init-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let guard = telemetry::init_with_log_dir("", Some(&dir)).unwrap();
    let path = guard.log_file().unwrap().to_path_buf();
    assert_eq!(path, dir.join("kielbox.log"));
    assert!(guard.log_file_error().is_none());
    tracing::info_span!("file.check").in_scope(|| tracing::info!(answer = 42, "to the file"));
    telemetry::install_panic_hook(Some(path.clone()), |_| {});
    let _ = std::thread::Builder::new()
        .name("doomed".into())
        .spawn(|| panic!("deliberate test panic"))
        .unwrap()
        .join();
    drop(guard);
    let text = std::fs::read_to_string(&path).unwrap();
    let records: Vec<serde_json::Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = records
        .iter()
        .find(|r| r["fields"]["message"] == "to the file")
        .expect("logged event in the file");
    assert_eq!(event["fields"]["answer"], "42");
    assert_eq!(event["spans"][0], "file.check");
    let panic = records
        .iter()
        .find(|r| r["target"] == "panic")
        .expect("panic record in the file");
    assert_eq!(panic["fields"]["message"], "deliberate test panic");
    assert_eq!(panic["fields"]["thread"], "doomed");
    std::fs::remove_dir_all(&dir).unwrap();
}
