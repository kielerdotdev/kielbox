# Desktop status

Kielbox uses Rune as its only desktop frontend. This is an experimental Windows
preview with incomplete feature parity. The native backends retain existing
recording, project, settings and installation formats.

## Current Rune implementation

| Area | Rune frontend |
| --- | --- |
| Shell | Six pages, keyboard focus, native file dialogs, existing tray and global shortcut service |
| Library | Background scanning, imports, search, filters, favorites, open, 100-item paging, persistent Trash recovery, visible-page thumbnails with video length |
| Capture | NVIDIA AV1 recording, instant replay/save, display/audio selectors, saved endpoint identities, GPU preview |
| Screencast | Existing WGC/FFmpeg worker with primary display, region, window and screen targets picked on the frozen-screen selector; optional 3/5/10 s countdown (Esc cancels); click-through region outline and capture-excluded floating controls (elapsed time, pause/resume, stop); finalization |
| Screenshots | Full desktop and active window save straight to the library. Region capture freezes the monitor under the pointer in a Rune overlay: drag to select, move/resize it, annotate with the toolbar under the selection, then copy, save or open in the editor. The overlay starts on the previous region; **Last region** (Capture page, command palette) saves that region again without an overlay. Multi-display region selection snaps to windows, client areas and child controls, and supports a keyboard cursor |
| Scrolling capture | **Scrolling capture** (Capture page, command palette) picks a region or window on the frozen screen, hides Kielbox, scrolls it (mouse wheel, scroll messages or Page Down; settle delay, max frames, optional scroll to top) and stitches one tall screenshot. Scrollbar margins, sticky headers/footers and a blinking caret are ignored; frames that do not line up are reused and reported as partial. Esc or Cancel stops it. Saved to the library, optionally opened in the editor. Windows only |
| Screen tools | Screen ruler (rectangle size, diagonal and angle, or edge-to-edge runs of similar colour) and screen colour picker on the frozen desktop; results go to the clipboard |
| Video editor | Load/validate existing edits, preview/playback, frame seeking, split/delete, drag-to-trim grips with ripple (one undo step), audio mute, undo/redo, autosave and MP4 export |
| Images | Existing annotation actor, all tool choices, drag input, text labels, crop, rotate, undo/redo, image/project save. Curved lines/arrows (drag the middle handle), smart eraser, canvas growth past the edges (switchable), smart padding and saved effect presets with text/logo watermarks |
| Disk | Existing cancellable directory/NTFS scanner, progress, directory navigation and size bars |
| Utilities | 17 task-specific forms, capture handoff, result-bound copy/save/reveal and format selection |
| Settings | Capture folder, resolution/FPS, audio flags, replay microphone cleanup, tray behavior, shortcuts and updates |
| Cloud | Background uploads, Cloud settings, library share links and optional auto-upload to a self-hosted Cloudflare library. See [setup](CLOUD.md); Windows and live deployment validation are pending |
| Packaging | Application-owned DPI manifest, Rune/font licenses, embedded shader metadata; no separate FXC build step |

Workers own media/filesystem operations. Screenshot failures retain their
session; Copy is clipboard-only. Image close/replacement/quit waits for an editable
recovery checkpoint. Video saves, utility workers and delivery workers remain
owned through shutdown. Native lifecycle acceptance is still required.

## Remaining parity work

- Custom-name editing, sort controls, grid/list layout,
  and watch queues. Paging and persistent Trash recovery are now implemented.
- Application-audio selectors and capture recovery presentation. Existing
  saved recording display and endpoint identities are still honored. Quick
  screencast targets, countdown, region outline and floating controls are
  implemented but not yet validated on Windows hardware or mixed-DPI layouts.
  A region spanning displays is clipped to the display it overlaps most.
- Dragging/moving timeline pieces, speed/gain controls, waveforms,
  multi-clip joining, export presets, native GPU video playback, watch/share/fullscreen
  windows and editor-session caching. Playback currently uses the existing CPU path.
- Annotation selection overlays, clipboard/IME integration, detailed style controls,
  insert-image/sticker dialogs and configured screenshot/upload workflows. Source
  annotation models remain available, but the full former workflow UI is not wired.
- Scrolling capture is Windows only: Linux and macOS report "not supported yet" (no scroll
  input there). On Windows the stitcher is unit tested with synthetic targets, but synthetic
  input, smooth-scrolling apps, lazy-loaded pages and mixed-DPI layouts are not yet validated
  on hardware. Horizontal scrolling is not implemented.
- Pin-to-screen overlays and radial/treemap disk views. Last region is remembered for the
  current session only (not across restarts) and has no default global shortcut.
  OCR/QR capture handoff and utility-specific forms are implemented. Region
  screenshots already freeze the monitor under the pointer; this is not pending.
- Full setup diagnostics UI. Installed first run now opens Storage guidance and
  Use existing data selects an existing root for the next launch. Portable builds
  retain `--working-directory`. Capture folder is a separate setting.
- Native UI interaction proofs still need broader Rune coverage. Unsupported old proof flags
  must not be interpreted as successful Rune tests.

## Validation limits

Cross-builds, Wine tests and software-rendered scenes do not establish native
Windows behavior. Before treating a build as ready for daily use, verify:

- Install, update and uninstall with existing data; interrupt updates and saves.
- Capture, replay, audio sync, device loss and GPU preview on supported hardware.
- Screenshot clipboard/save failures, editable recovery and quit during delivery.
- Native dialogs, keyboard navigation, IME, screen readers and mixed-DPI monitors.
- Disk accounting and cleanup cancellation on disposable fixtures.

See [Development](DEVELOPMENT.md) for repeatable checks and
[Windows builds](WINDOWS_BUILDS.md) for packaging and installer validation.
