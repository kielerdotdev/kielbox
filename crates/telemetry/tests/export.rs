use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};
use telemetry::ThreadBuilderExt as _;

#[test]
fn exports_real_otlp_with_thread_parentage_and_only_correlated_events() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut bytes = Vec::new();
        let (head_end, length) = loop {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&chunk[..n]);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                assert!(head.starts_with("post /v1/traces "));
                assert!(head.contains("application/x-protobuf"));
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                break (end + 4, length);
            }
        };
        while bytes.len() < head_end + length {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&chunk[..n]);
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        ExportTraceServiceRequest::decode(&bytes[head_end..head_end + length]).unwrap()
    });
    let guard = telemetry::init(&format!("http://{address}")).unwrap();
    tracing::error!("orphan must not be exported");
    let operation = tracing::info_span!("test.upload");
    let parent_header = operation.in_scope(|| {
        let header = telemetry::traceparent().unwrap();
        std::thread::Builder::new()
            .spawn_traced(|| {
                tracing::info!(bytes = 42, "upload completed");
            })
            .unwrap()
            .join()
            .unwrap();
        header
    });
    drop(operation);
    drop(guard);
    let request = server.join().unwrap();
    let spans: Vec<_> = request
        .resource_spans
        .iter()
        .flat_map(|r| &r.scope_spans)
        .flat_map(|s| &s.spans)
        .collect();
    let root = spans.iter().find(|s| s.name == "test.upload").unwrap();
    let worker = spans.iter().find(|s| s.name == "worker.execute").unwrap();
    assert_eq!(worker.trace_id, root.trace_id);
    assert_eq!(worker.parent_span_id, root.span_id);
    assert!(root.end_time_unix_nano >= root.start_time_unix_nano);
    assert!(parent_header.contains(
        &root
            .trace_id
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ));
    assert!(worker.events.iter().any(|e| e.name == "upload completed"));
    assert!(!spans
        .iter()
        .flat_map(|s| &s.events)
        .any(|e| e.name.contains("orphan")));
}
