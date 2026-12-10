# Optional tracing

Open **Settings → App → Performance tracing**, enter an OTLP/HTTP collector URL,
click **Save tracing settings**, and restart Kielbox. For a local collector use
`http://localhost:4318`. A base URL gets `/v1/traces` appended; an explicit
`/v1/traces` URL is accepted too. gRPC port 4317 is not supported.

The URL is saved as `otel_url` in the active workspace's
`projects/preferences.json`. It defaults to blank, including when loading older
settings. Clear it, save, and restart to disable remote export. Headless UI
verification always disables export. An OTEL environment variable alone cannot
opt the application into sending telemetry.

No collector client or export worker is created when the setting is blank.
Local structured diagnostics still work. When enabled, export runs on an SDK
background thread with a 1,024-span queue, batches of at most 256, a two-second
HTTP timeout, and a bounded shutdown flush. A slow or unreachable collector
cannot block a capture or export job. A full queue drops telemetry rather than
blocking the application. Changes take effect after restart, not during capture.

## What the traces cover

The `kielbox` service records UI actions, recording/capture stages, replay saves,
editor open/seek/play/export, project saves, preferences writes, library scans,
disk scans, utility jobs, and cloud API calls. Named media worker threads carry
the submitting span. Library, seek, settings, editor-save and upload queues
carry the request's context, and async cloud tasks enter it only while polled.
Long-running worker spans represent worker lifetime; operation spans below them
show individual work. Hot pixel, packet and audio-sample loops are not spanned.

For the optional cloud companion, set the server-side `OTEL_URL` binding to the
collector URL as well. This is separate from the desktop setting: a desktop
cannot enable telemetry on a server. Unset it to disable server export.
`kielbox-cloud` continues the W3C `traceparent` supplied by the desktop and
records API response status and correlated diagnostic events. Concurrent
requests have isolated async context. Export finishes through `waitUntil`.
Trace headers go only to the configured cloud API, never presigned storage URLs.
The server ignores incoming baggage.

Remote export includes span names, timing, diagnostic events and their fields.
Automatic instrumentation skips function arguments: no capture pixels, audio,
clipboard contents, request bodies, service tokens or signed URLs are captured.
Explicit diagnostic errors can include local paths or details from an underlying
tool. Use a collector you trust. Collector URLs cannot contain credentials,
query strings or fragments; use a local collector/relay for authenticated backends.

## Local log file

The desktop app writes its local JSON log to `logs/kielbox.log` in the active
workspace (the data folder chosen in **Settings → Storage**; for installed builds
`%LOCALAPPDATA%\KielboxData\workspace` by default, for portable builds the
launch folder or `--working-directory`). Release builds have no console, so this
file is their only log. The file rotates at 4 MiB to `kielbox.1.log`, then
`kielbox.2.log` and `kielbox.3.log`; at most four files (16 MiB plus one record)
are kept. The same lines still go to stderr in every build. Headless verification
and `--diagnose` write no log file. Startup failures that happen before the
workspace is resolved are reported on stderr and in the error dialog only.

A panic appends one JSON record (`"target": "panic"`, with message, location,
thread name and a backtrace) to the same file before the process exits. It is
written directly with its own file handle rather than through the non-blocking
writer, so it survives `panic = "abort"`, and the hook takes no application lock.
The legacy screenshot daemon (`screenshot-app`) uses the same hook and writes
`logs/panic.log` beside its daily logs in its data directory.

Logs can contain local paths and error details. Review them before sharing.

## Logging rule

Use `tracing` inside an operation span in Rust and `tracedLog` inside a request
or scheduled-operation span in the cloud. Events outside a span are rejected by
the sink. Rust JSON includes trace/span IDs when export is enabled, plus local
span identity and scope names for offline diagnostics. Events are also exported
as OTEL span events. Logs use a bounded, nonblocking local writer. The default level is `info`;
set `KIELBOX_LOG=debug` for additional diagnostic events.

Raw `print!`, `eprint!`, `println!`, `eprintln!` and `dbg!` are forbidden in the
shipped app and media libraries. Requested CLI report output and test diagnostics
are explicit exceptions. The old editor text log and raw seek stderr output now
use tracing. External FFmpeg stderr remains a diagnostic artifact owned by its
job; it is not an application logging API.

`cargo test -p telemetry` enforces this policy on Windows-only sources even from
Linux, checks worker parentage against a real local OTLP receiver, and verifies
that disabled export ignores environment endpoints.
`cargo test -p cloud --test tracing` verifies the outgoing HTTP trace header.
`npm --prefix cloud test`
checks Worker HTTP export, incoming parentage, log correlation and concurrent
context isolation. The legacy screenshot daemon and standalone CLI retain their
own entry-point subscribers; these settings belong to the current desktop app.

Run `scripts/ci/check-telemetry.sh` for both Rust tracing checks locally or in CI.
