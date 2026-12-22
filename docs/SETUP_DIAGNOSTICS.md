# Read-only installation check

The installation check explains missing media tools and data-location problems without starting recording, encoding, playback, or an audio endpoint. It does not upload, copy to the clipboard, save settings, create data folders, or load optional FFmpeg DLLs.

## Running it

The full diagnostics UI is not wired in Rune. Run the command-line check before the graphical application starts:

```powershell
.\rcr.exe --diagnose
.\rcr.exe --diagnose --human
.\rcr.exe --diagnose --data-folder D:\Captures
.\rcr.exe --diagnose --export-profile
```

`--export-profile` prints only the [desktop-session profile](#desktop-session-profile) and works on every OS.

JSON is the default; `--human` prints concise summaries and actions. JSON also includes version, build profile, executable/working-directory paths, per-check status, bounded diagnostic details, and elapsed times. Review paths before sharing a report.

The CLI does not load saved preferences. Its capture-folder check defaults to `recordings` relative to the launch folder; pass `--data-folder` to inspect another location. Projects/settings remain relative to the launch folder.

Exit status is 1 for a blocking missing/unusable dependency, incompatible listed encoder support, conflicting data path, missing required debug shaders, or output failure. Warnings and unverified hardware/DLL checks alone do not make the command fail.

## What each result establishes

| Check | Establishes | Does not establish |
| --- | --- | --- |
| FFmpeg / FFprobe | An explicit `RCR_FFMPEG` / `RCR_FFPROBE` override, the copy installed with Kielbox, or a PATH candidate exists and successfully identifies itself with `-version`. A broken explicit override is not silently replaced. | Every filter/codec works, media can be decoded, or a GPU encoder can initialize. |
| AV1 NVENC listing | `ffmpeg -hide_banner -encoders` lists the exact video encoder token `av1_nvenc`. A description mentioning that name is insufficient. | GPU model/driver compatibility, encoder availability under load, or successful recording/export. These remain explicitly **Not tested**. |
| Data locations | The folder can be inspected, is missing, conflicts with a file, or is unavailable. | Write permission, free-space sufficiency, or successful saving. No write probe is performed. |
| Development shaders | Required shader source files exist at the build-time checkout location. Release builds report embedded shaders. | Cross-machine portability of a development executable or successful GPU rendering. |
| Optional native FFmpeg runtime | A configured library directory can be included as report context. | DLL presence, ABI compatibility, successful DLL loading, native playback eligibility, or a GPU test. Compatibility stays **Not tested**. |

Only `-version` and the encoder-list command are permitted tool operations. Windows tool candidates must be executable `.exe` files; no shell or script wrapper is invoked. The reused toolkit subprocess supervisor closes stdin, hides child console windows, caps stdout at 64 KiB and stderr at 4 KiB, and stops each command after three seconds. Encoder listings that hit the capture cap without finding the requested token are reported as inconclusive, not falsely missing. Cancellation stops outstanding tool work and skips subsequent data-location checks.

The timeout applies to subprocesses. Filesystem metadata/directory operations remain read-only worker operations; a disconnected or stalled filesystem can impose OS-level latency. The report does not promise a hard wall-clock bound for such filesystem calls.

## Desktop-session profile

Capture and hotkeys choose their backends from one detected session profile (the
`session` crate): OS, session type (X11, Wayland or unknown), desktop or compositor
(GNOME, KDE Plasma, sway, Hyprland, niri, COSMIC, Xfce, other wlroots compositors,
other), sandbox (Flatpak, Snap or none) and the environment variables these came from.
A pure planner turns the profile into an ordered backend list per feature.

To see what was detected and planned:

```text
<desktop executable> --diagnose --export-profile   # desktop app (`desktop` in a source build), any OS
cli doctor --export-profile                        # command-line tool
```

Both print the same JSON: `profile` (with the compositor's advertised Wayland globals
when `WAYLAND_DISPLAY` is set) and `plan` (`capture` and `hotkeys`, each with
`backends` in order, plus `overridden_by`, `error` and `notes` when they apply). Probing
connects to the compositor, lists its globals and disconnects. It captures nothing and
writes nothing. Portal interfaces are not probed yet.

The export is redacted. `WAYLAND_DISPLAY`, `DISPLAY`, `SWAYSOCK` and
`HYPRLAND_INSTANCE_SIGNATURE` become `<redacted>`, since the planner only checks whether
they are set. Desktop names, the session type, the Flatpak/Snap app name and override
values that look like backend names are kept. No home paths, user names or host names
are included. Still read the output before you share it.

### Overrides

| Variable | Values |
| --- | --- |
| `KIELBOX_BACKEND_CAPTURE` | `windows`, `wayland`, `portal`, `x11`; a comma-separated list sets the order |
| `KIELBOX_BACKEND_HOTKEYS` | `global-hotkey`, `portal`, `sway-config`, `hyprland-config`, `gnome-gsettings`, `kde-shortcuts`, `cli-only`; comma-separated for an order |
| `SSX_BACKEND` | Deprecated alias of `KIELBOX_BACKEND_CAPTURE`, which wins when both are set |

An invalid capture override is an error, as `SSX_BACKEND` always was. An invalid hotkey
override is ignored with a note, because hotkeys always fall back to binding CLI commands.
A `--backend` flag beats both variables.

### Recorded profiles

`crates/session/tests/profiles/*.json` are exported profiles with the plan they must
produce. `cargo test -p session --test profiles` replays each one. It checks that the
derived fields still follow from `env`, that the file is redacted, and that the plan
matches. To add a desktop:

1. On that desktop, run `cli doctor --export-profile > crates/session/tests/profiles/<name>.json`
   (or the desktop app's `--diagnose --export-profile`). Hand-written profiles are fine too; use
   `<redacted>` for socket and display values.
2. Add a `"comment"` naming the distribution, desktop version and session.
3. Check the `plan` against what should happen on that desktop. If the planner is wrong,
   fix `session::plan` and update the plans with
   `KIELBOX_UPDATE_PROFILES=1 cargo test -p session --test profiles`, then review the diff.

The current fixtures were written by hand from typical sessions, not exported from real
machines. Their Wayland globals are representative lists. `macos.json` is a placeholder:
nothing has run on macOS, and it records today's plan (no capture backend).
