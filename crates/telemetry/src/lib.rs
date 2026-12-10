//! Opt-in OTLP/HTTP export. A blank endpoint never constructs an exporter or HTTP client.
//! Local JSON logs go to stderr and, when a log directory is given, a size-bounded file.
pub mod log_file;
pub use log_file::install_panic_hook;

use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::WithExportConfig;
use opentelemetry_sdk::{trace::SdkTracerProvider, Resource};
use std::{
    io,
    path::{Path, PathBuf},
    thread::{Builder, JoinHandle},
    time::Duration,
};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// Validates a collector base URL or explicit trace endpoint. No credentials in URLs.
pub fn endpoint(value: &str) -> Result<Option<String>, &'static str> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let mut url =
        url::Url::parse(value).map_err(|_| "Enter an HTTP or HTTPS OTLP collector URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Use an HTTP or HTTPS URL without credentials, query or fragment");
    }
    let path = url.path().trim_end_matches('/');
    let path = if path.ends_with("/v1/traces") {
        path.to_owned()
    } else {
        format!("{path}/v1/traces")
    };
    url.set_path(&path);
    Ok(Some(url.to_string()))
}

/// Own until all operations have stopped; dropping flushes the bounded SDK queue.
pub struct Guard {
    provider: Option<SdkTracerProvider>,
    _logs: tracing_appender::non_blocking::WorkerGuard,
    _file_logs: Option<tracing_appender::non_blocking::WorkerGuard>,
    log_file: Result<Option<PathBuf>, String>,
}
impl Guard {
    /// The active local log file, when one was requested and could be opened.
    pub fn log_file(&self) -> Option<&Path> {
        self.log_file.as_ref().ok().and_then(Option::as_deref)
    }
    /// Why a requested log file could not be opened. Logging continues on stderr.
    pub fn log_file_error(&self) -> Option<&str> {
        self.log_file.as_ref().err().map(String::as_str)
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(provider) = &self.provider {
            let _ = provider.shutdown_with_timeout(Duration::from_secs(3));
        }
    }
}

/// Local logs on stderr only; see [`init_with_log_dir`].
pub fn init(url: &str) -> Result<Guard, String> {
    init_with_log_dir(url, None)
}

/// Like [`init`], and also writes the same JSON lines to `<log_dir>/kielbox.log`, rotated at
/// [`log_file::MAX_BYTES`] with [`log_file::KEEP`] files kept. A log file that cannot be opened
/// is reported through [`Guard::log_file_error`], never as an initialization failure.
pub fn init_with_log_dir(url: &str, log_dir: Option<&Path>) -> Result<Guard, String> {
    let provider = endpoint(url)
        .map_err(str::to_owned)?
        .map(|endpoint| {
            let exporter = opentelemetry_otlp::SpanExporter::builder()
                .with_http()
                .with_endpoint(endpoint)
                .with_timeout(Duration::from_secs(2))
                .build()
                .map_err(|_| "Could not initialize OTLP exporter".to_owned())?;
            let processor = opentelemetry_sdk::trace::BatchSpanProcessor::builder(exporter)
                .with_batch_config(
                    opentelemetry_sdk::trace::BatchConfigBuilder::default()
                        .with_max_queue_size(1024)
                        .with_max_export_batch_size(256)
                        .build(),
                )
                .build();
            Ok::<_, String>(
                SdkTracerProvider::builder()
                    .with_resource(Resource::builder().with_service_name("kielbox").build())
                    .with_span_processor(processor)
                    .build(),
            )
        })
        .transpose()?;
    let otel = provider
        .as_ref()
        .map(|provider| tracing_opentelemetry::layer().with_tracer(provider.tracer("kielbox")));
    let contextual = tracing_subscriber::filter::filter_fn(|metadata| {
        metadata.is_span() || Span::current().id().is_some()
    });
    let level = tracing_subscriber::EnvFilter::try_from_env("KIELBOX_LOG")
        .unwrap_or_else(|_| "info,zbus=warn,reqwest=warn,hyper=warn,h2=warn".into());
    let (writer, log_guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
        .buffered_lines_limit(1024)
        .lossy(true)
        .finish(io::stderr());
    let file = log_dir
        .map(|dir| {
            log_file::RotatingFile::open(dir, "kielbox", log_file::MAX_BYTES, log_file::KEEP)
                .map_err(|error| format!("Cannot write a log file in {}: {error}", dir.display()))
        })
        .transpose();
    let (file_layer, file_guard, log_file) = match file {
        Ok(Some(file)) => {
            let path = file.path();
            let (writer, guard) = tracing_appender::non_blocking::NonBlockingBuilder::default()
                .buffered_lines_limit(1024)
                .lossy(true)
                .thread_name("kielbox-log-file")
                .finish(file);
            let layer = tracing_subscriber::fmt::layer()
                .event_format(CorrelatedJson)
                .with_writer(writer);
            (Some(layer), Some(guard), Ok(Some(path)))
        }
        Ok(None) => (None, None, Ok(None)),
        Err(error) => (None, None, Err(error)),
    };
    tracing_subscriber::registry()
        .with(otel)
        .with(
            tracing_subscriber::fmt::layer()
                .event_format(CorrelatedJson)
                .with_writer(writer),
        )
        .with(file_layer)
        .with(contextual)
        .with(level)
        .try_init()
        .map_err(|_| "Tracing subscriber is already installed".to_owned())?;
    Ok(Guard {
        provider,
        _logs: log_guard,
        _file_logs: file_guard,
        log_file,
    })
}

/// Fatal startup diagnostics before the data workspace and settings are available.
/// Only used on paths that immediately exit; initialization is local and opt-out safe.
pub fn startup_error(message: &str) {
    if let Ok(_guard) = init("") {
        tracing::error_span!("app.startup").in_scope(|| tracing::error!(message));
    }
}

/// Capture context before crossing a thread boundary, enter only on that thread.
pub fn in_current<F, T>(work: F) -> impl FnOnce() -> T + Send + 'static
where
    F: FnOnce() -> T + Send + 'static,
{
    let parent = Span::current();
    move || parent.in_scope(work)
}

/// Equivalent to `Builder::spawn`, preserving the submitting operation's context.
pub trait ThreadBuilderExt {
    fn spawn_traced<F, T>(self, work: F) -> io::Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static;
}
impl ThreadBuilderExt for Builder {
    fn spawn_traced<F, T>(self, work: F) -> io::Result<JoinHandle<T>>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        // A live tracing Span would keep its submitting operation open for the
        // entire worker lifetime. Carry only the OTEL parent identity instead.
        let parent = Span::current().context();
        let origin = Span::current().id().map(|id| id.into_u64());
        self.spawn(move || {
            let thread = std::thread::current();
            let worker = tracing::info_span!(parent: None, "worker.execute",
                thread.name = thread.name().unwrap_or("unnamed"), origin.local_span_id = origin);
            let _ = worker.set_parent(parent);
            worker.in_scope(work)
        })
    }
}

/// Only forward to the configured application's API, never presigned storage URLs.
pub fn traceparent() -> Option<String> {
    use opentelemetry::trace::TraceContextExt;
    let context = Span::current().context();
    let span = context.span();
    let sc = span.span_context();
    sc.is_valid().then(|| {
        format!(
            "00-{}-{}-{:02x}",
            sc.trace_id(),
            sc.span_id(),
            sc.trace_flags().to_u8()
        )
    })
}

/// Both local JSON and exported span events identify the same trace and span.
struct CorrelatedJson;
impl<S, N> tracing_subscriber::fmt::FormatEvent<S, N> for CorrelatedJson
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    N: for<'a> tracing_subscriber::fmt::FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &tracing_subscriber::fmt::FmtContext<'_, S, N>,
        mut writer: tracing_subscriber::fmt::format::Writer<'_>,
        event: &tracing::Event<'_>,
    ) -> std::fmt::Result {
        use opentelemetry::trace::TraceContextExt;
        struct Fields(serde_json::Map<String, serde_json::Value>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if self.0.len() < 64 {
                    let value: String = format!("{value:?}").chars().take(4096).collect();
                    self.0.insert(field.name().into(), value.into());
                }
            }
        }
        let mut fields = Fields(Default::default());
        event.record(&mut fields);
        let context = Span::current().context();
        let span = context.span();
        let sc = span.span_context();
        let scopes: Vec<_> = ctx
            .event_scope()
            .into_iter()
            .flat_map(|scope| scope.from_root())
            .map(|span| span.metadata().name())
            .collect();
        let json = serde_json::json!({
            "time_unix_ms": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis(),
            "level": event.metadata().level().as_str(), "target": event.metadata().target(),
            "trace_id": sc.is_valid().then(|| sc.trace_id().to_string()),
            "span_id": sc.is_valid().then(|| sc.span_id().to_string()),
            "local_span_id": Span::current().id().map(|id| id.into_u64()),
            "spans": scopes, "fields": fields.0,
        });
        writeln!(writer, "{json}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn submitting_span_closes_while_its_worker_is_still_waiting() {
        use tracing_subscriber::Layer;
        struct Closed(std::sync::mpsc::Sender<()>);
        impl<S: tracing::Subscriber> Layer<S> for Closed {
            fn on_close(&self, _: tracing::span::Id, _: tracing_subscriber::layer::Context<'_, S>) {
                let _ = self.0.send(());
            }
        }
        let (closed, received) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let worker = tracing::subscriber::with_default(
            tracing_subscriber::registry().with(Closed(closed)),
            || {
                let span = tracing::info_span!("short.operation");
                let worker = span
                    .in_scope(|| Builder::new().spawn_traced(move || gate.recv().unwrap()))
                    .unwrap();
                drop(span);
                worker
            },
        );
        let closed_before_worker = received.recv_timeout(Duration::from_secs(1)).is_ok();
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(
            closed_before_worker,
            "Worker retained and stretched the submitting span"
        );
    }

    #[test]
    fn endpoint_is_explicit_and_opt_in() {
        assert_eq!(endpoint(" \n"), Ok(None));
        assert_eq!(
            endpoint("http://localhost:4318"),
            Ok(Some("http://localhost:4318/v1/traces".into()))
        );
        assert_eq!(
            endpoint("https://host/otel/v1/traces"),
            Ok(Some("https://host/otel/v1/traces".into()))
        );
        for bad in [
            "grpc://host",
            "https://user:secret@host",
            "https://host?key=secret",
            "https://host/#x",
            "invalid",
        ] {
            assert!(endpoint(bad).is_err());
        }
    }
    #[test]
    fn threads_keep_the_submitting_span() {
        let subscriber = tracing_subscriber::registry();
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("operation");
            let expected = span.id();
            let work = span.in_scope(|| in_current(|| Span::current().id()));
            // A scoped dispatch is not global; explicitly carry it in this isolated test.
            let dispatch = tracing::dispatcher::get_default(Clone::clone);
            let found =
                std::thread::spawn(move || tracing::dispatcher::with_default(&dispatch, work))
                    .join()
                    .unwrap();
            assert_eq!(expected, found);
        });
    }
}
