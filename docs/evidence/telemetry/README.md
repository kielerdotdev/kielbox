# Maple end-to-end verification, 2026-12-01

Ran the actual Linux desktop under Xvfb at 1280×900, using Mesa's software Vulkan
driver. Mouse and keyboard input came through XTest/xdotool, not headless Rune
fixtures. The scratch workspace contained a three-second generated H.264/AAC clip.
Personal preferences and recordings were not used.

Maple Local v0.6.2 ran offline on loopback port 14318, with its own telemetry and
update checks disabled. Verified the official Linux bundle's SHA-256:
`020782d1b1ce918c0b03d76e8f1d448c5700fb054578a992313cfbe761c730ad`.
The dashboard was inspected using local Chromium/Playwright after the shared
browser's AppArmor sandbox failed, including after its host setup command.

Verified through the native UI:

- Entered and saved the collector URL in Settings, then restarted.
- Opened a real video and sought the timeline. Maple stored the operation spans.
- Submitted an export through the GTK save dialog. NVENC is unavailable on this
  machine, so export failed. After the fix, Maple stored an Error span with an
  exception event, and its Errors page displayed the failure.
- Used the command palette to open Disk usage, selected the fixture folder with
  the native folder picker, and completed its scan. Maple stored `disk.scan`.
- Cleared and saved the collector URL through Settings, closed normally using
  WM_DELETE_WINDOW, then restarted and interacted again. Both `RUNE_PERF=1` and
  `OTEL_EXPORTER_OTLP_ENDPOINT` remained set as adversarial environment inputs.
  Maple's trace count remained **207 before and 207 after** this disabled run.

Also ran the real Cloudflare Worker dispatcher in its Worker test runtime,
with an explicitly configured local Maple endpoint. `/api/me` returned 200 and
Maple stored a `kielbox-cloud` server span with route and response status.
The separate Rust client integration test verifies outgoing W3C parentage.

The queries in `spans.json` and `signals.json` are direct results from Maple's
embedded store. The PNGs show the corrected native settings section and Maple's
Errors page. Older spans from the initial implementation are retained in this
isolated verification store, including earlier export failures that lacked status.

Findings fixed during this run:

1. Rune's separate environment-triggered exporter could bypass the desktop's
   blank setting. Disable that independent exporter before application threads
   start; the settings-controlled exporter owns remote export.
2. Passing live submitting spans into long-lived worker threads delayed their
   closure. Pass OTEL parent identity instead. A regression test waits for the
   submitter to close while its worker is still blocked.
3. Export errors did not produce error status/events. Instrument the Result with
   error events and verify Maple's stored Error status and exception.
4. The long settings description overlapped its controls. Stack the label,
   explanation and controls, then inspect the native rendered result.
5. Default DBus instrumentation exported internal handshake arguments. Quiet
   DBus and HTTP dependency instrumentation by default; explicit debug filters
   remain available.

Limits: this Linux host has no NVIDIA GPU or Windows runtime. Successful NVENC
encoding, Windows screen capture/replay and a native Windows cloud-upload flow
were not certified by this run. Traces and correlated span events were verified;
this feature does not currently export separate OTLP metrics or log streams.

## Repeat

Start an isolated Maple Local store (`MAPLE_TELEMETRY=off`, `maple start --offline
--port 14318 --data-dir <scratch>/maple-data`). Launch `target/debug/desktop` under
Xvfb with a scratch working directory and follow the UI steps above. Normal
window startup is required; headless Rune fixtures deliberately disable export.

Run the automated checks:

```sh
scripts/ci/check-telemetry.sh
cargo test -p desktop --bin desktop tracing_settings
KIELBOX_MAPLE_ENDPOINT=http://127.0.0.1:14318 npm --prefix cloud test -- test/telemetry.test.ts
```

The live Maple test is skipped unless `KIELBOX_MAPLE_ENDPOINT` is supplied.
Stop the application and Maple normally to flush pending spans, then stop Xvfb.
