#[test]
fn blank_settings_ignore_otel_environment_and_never_contact_a_collector() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    std::env::set_var(
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        format!("http://{}", listener.local_addr().unwrap()),
    );
    let guard = telemetry::init("").unwrap();
    tracing::info_span!("local.only").in_scope(|| {
        assert!(telemetry::traceparent().is_none());
        tracing::info!("local diagnostic");
    });
    drop(guard);
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock)
    );
}
