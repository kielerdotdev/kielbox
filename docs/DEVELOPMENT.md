# Development

Kielbox uses Rune for its desktop UI. The current feature inventory and remaining
work are in [Rune status](STATUS.md). Older frontend sources, renderer
vendor code and UI proof scripts have been removed; git history retains them.

## Build and test

Windows builds require the pinned Rust toolchain, Visual Studio C++ Build Tools
and a Windows SDK. Media tests and exports need FFmpeg and FFprobe: every caller goes
through `media_core::tools::program`, which takes `RCR_FFMPEG`/`RCR_FFPROBE`, then an
`ffmpeg` folder beside the executable, then `PATH`. Packages carry the build pinned in
`scripts/ffmpeg-windows.env`, and the Wine tests run against the same one.

```powershell
cargo build --locked -p desktop -j1
cargo test --locked -p desktop -p toolkit -p disk -p clean -j1
./scripts/test-package-windows.ps1
./scripts/verify-rune.ps1 -SkipBuild -GpuAdapter NVIDIA
```

On Linux, run `scripts/ci/build-windows-cross.sh setup test build smoke render`
on a disposable build VM. This cross-compiles Windows binaries and runs tests
and the Rune scene renders (the six pages plus the `uploads-settings-fixture` and `uploads-fixture` scenes) through Wine. The renders use a debug build: Rune leaves `--snap` and `--scene` out of release builds. It does not validate Windows hardware,
physical input, capture, accessibility or game compatibility. See
[validation scope](STATUS.md#validation-limits) and [Windows builds](WINDOWS_BUILDS.md).

Linux CI (`.github/workflows/linux.yml`) builds every crate with
`cargo check --workspace --all-targets`, runs the tests of the crates that pass on
Linux, enforces the dependency rules below, and runs `cargo fmt --check` and
`cargo clippy -D warnings` only for the crates that are already clean. Add a crate
to those lists once it passes. These tests also fail on `main` and are left out
until fixed: the `hotkeys`, `shell` and `cli` golden tests still expect
pre-rename names, and the `recording-tools` integration tests assert real-time
throughput and A/V timing that shared runners cannot guarantee (its unit tests do
run in CI). Native Windows CI tests `desktop`, `toolkit`, `platform`, `ipc`,
`workflows`, `disk` and `clean`.

## Dependency rules

Capture-path crates must stay usable from a headless daemon, a CLI or another UI,
and must not put a runtime or network stack between a capture and its frames.
`scripts/ci/check-dependency-rules.py` enforces the rules in CI. It follows normal
dependency edges, not dev or build edges, transitively and separately for Windows,
Linux and macOS. Keep the script's lists in step with this table.

| Crates | Must not depend on |
| --- | --- |
| `image-types`, `screenshot`, `screenshot-windows`, `screenshot-x11`, `screenshot-wayland`, `screenshot-portal`, `hdr`, `platform`, `session` | `rune` (UI framework); `tokio`, `async-std`, `smol`, `actix-rt` (async runtimes); `reqwest`, `hyper`, `ureq`, `isahc`, `surf`, `attohttpc`, `curl` (HTTP); `ocr`, `ort` (OCR and ONNX Runtime; OCR runs in `toolkit`) |

`async-io` and `futures-lite` are allowed: `zbus` needs a reactor for the portal
backends, which drive it without a runtime.

Known violations, excluded in the script and still reported on every run:

| Crate | Reaches | Through | Fix |
| --- | --- | --- | --- |
| `windows-capture`, `recording-tools` | `reqwest`, `hyper`, `tokio` | `telemetry` → `opentelemetry-otlp` (worker span propagation) | Move the OTLP exporter out of `telemetry` into a crate only the app links |

## Desktop-session detection

`crates/session` detects the session once (`SessionProfile`) and plans an ordered
backend list per feature (`session::plan`). `platform` (capture) and `hotkeys` both use
it; do not parse `XDG_*`, `WAYLAND_DISPLAY` or compositor variables anywhere else. To
plan a new feature, add a `Feature` variant, its backend enum, a `Plan` field and a
planner, then record the expected order in every fixture under
`crates/session/tests/profiles/`. Overrides are `KIELBOX_BACKEND_<FEATURE>`. Export,
redaction and adding a fixture are described in
[setup diagnostics](SETUP_DIAGNOSTICS.md#desktop-session-profile).

## Source layout

- `crates/desktop/src/main.rs` registers the Rune application and scene fixtures.
- `crates/desktop/src/rune_*.rs` implement views, editor, capture, annotations,
  utilities, disk navigation, thumbnails and GPU preview.
- `crates/toolkit` provides screenshot, annotation and utility workers.
- `crates/editor-core` provides media editing, playback, export and recovery.
- `crates/windows-capture` and `crates/recording-tools` provide recording services.
- `crates/disk` and `crates/clean` provide analysis and developer cleanup.

Workers own long-running operations. Keep UI state changes on the UI thread,
preserve cancellation and shutdown ownership, and use synthetic media and isolated
working folders for tests. Do not treat historical native measurements as results
for the current Rune build. See [desktop status](STATUS.md) for remaining acceptance gaps.
