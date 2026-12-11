//! A log directory that cannot be created leaves stderr logging working. A separate test
//! binary: the subscriber is process-global.
#[test]
fn an_unusable_log_directory_falls_back_to_stderr() {
    let not_a_dir =
        std::env::temp_dir().join(format!("kielbox-telemetry-file-{}", std::process::id()));
    std::fs::write(&not_a_dir, b"a file").unwrap();
    let guard = telemetry::init_with_log_dir("", Some(&not_a_dir)).unwrap();
    assert!(guard.log_file().is_none());
    assert!(guard
        .log_file_error()
        .unwrap()
        .contains("Cannot write a log file"));
    tracing::info_span!("fallback").in_scope(|| tracing::info!("still logs to stderr"));
    drop(guard);
    std::fs::remove_file(&not_a_dir).unwrap();
}
