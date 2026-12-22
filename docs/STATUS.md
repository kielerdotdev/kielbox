# Desktop status

Kielbox uses Rune as its only desktop frontend. This is an experimental Windows
preview with incomplete feature parity. The native backends retain existing
recording, project, settings and installation formats.

## Current Rune implementation

| Area | Rune frontend |
| --- | --- |
| Shell | Six pages, keyboard focus, native file dialogs, existing tray and global shortcut service |
| Library | Background scanning, imports (dialog or files dropped on the page), search, filters, sorting, favorites, rename, open, 100-item paging, persistent Trash recovery, visible-page thumbnails with video length. Right-click or **…** on a capture copies the file or its path, shows it in its folder or opens it in its default app; arrows, F2, Delete and Ctrl+C work on the focused capture |
| Capture | NVIDIA AV1 recording, instant replay/save, display/audio menus listed when the page opens, saved endpoint identities, GPU preview |
| Screencast | Existing WGC/FFmpeg worker with primary display, region, window and screen targets picked on the frozen-screen selector; optional 3/5/10 s countdown (Esc cancels); click-through region outline and capture-excluded floating controls (elapsed time, pause/resume, stop); finalization |
| Screenshots | Full desktop and active window save straight to the library. Region capture freezes the desktop in Rune overlays, one per monitor at that monitor's scale, sharing one selection that can cross monitors: drag to select or click the highlighted window, client area or child control, move/resize it, annotate with the toolbar under the selection (including annotation select with curve handles and the smart eraser), then copy, save or open in the editor. Before a selection, arrows move a keyboard cursor (Shift: 10 px) and Space/Enter start and end a pixel-exact selection. Shift at the press (or the add-regions toggle) keeps the selection and adds another region; Delete/Backspace removes the last; the capture is the regions' bounding box with everything else transparent. The overlay starts on the previous region; **Last region** (Capture page, command palette) saves that region again without an overlay. The full-desktop picker (fallback when a monitor can't be matched to its display) has the same snapping, keyboard cursor and multi-region capture (Shift at the press or `M`), then saves and copies the region with no dialog. Full-screen and window captures still work while a region overlay is open; screencast target picking stays single-region |
| Scrolling capture | **Scrolling capture** (Capture page, command palette) picks a region or window on the frozen screen, hides Kielbox, scrolls it (mouse wheel, scroll messages or Page Down; settle delay, max frames, optional scroll to top) and stitches one tall screenshot. Scrollbar margins, sticky headers/footers and a blinking caret are ignored; frames that do not line up are reused and reported as partial. Esc or Cancel stops it. Saved to the library, optionally opened in the editor. Windows only |
| Screen tools | Screen ruler (rectangle size, diagonal and angle, or edge-to-edge runs of similar colour) and screen colour picker on the frozen desktop; results go to the clipboard |
| Video editor | Load/validate existing edits, preview/playback, frame seeking, split/delete, drag-to-trim grips with ripple (one undo step), audio mute, undo/redo, autosave and MP4 export |
| Images | Existing annotation actor, all tool choices, drag input, text labels, crop, rotate, undo/redo, image/project save. Curved lines/arrows (drag the middle handle), smart eraser, canvas growth past the edges (switchable), smart padding and saved effect presets with text/logo watermarks |
| Disk | Existing cancellable directory/NTFS scanner, progress, directory navigation and size bars |
| Utilities | 17 task-specific forms, capture handoff, result-bound copy/save/reveal and format selection |
| Settings | Capture folder, resolution/FPS, audio flags, replay microphone cleanup, tray behavior, shortcuts, updates and network proxy (uploads and update checks) |
| Uploads | Background uploads to your own Immich server through a shared link: Uploads settings with Check connection, separate auto-upload switches for screenshots and recordings, library Upload/cancel/Retry and Copy link; uploads use the network proxy setting. See [Uploads](UPLOADS.md); Windows validation is pending. Other uploader types are set up in the CLI or the ssx settings window, not in Rune. The former Cloud companion was removed |
| Packaging | Application-owned DPI manifest, Rune/font licenses, embedded shader metadata; no separate FXC build step |

Workers own media/filesystem operations. Screenshot failures retain their
session; Copy is clipboard-only. Image close/replacement/quit waits for an editable
recovery checkpoint. Video saves, utility workers and delivery workers remain
owned through shutdown. Native lifecycle acceptance is still required.

## Platform support

"Backend only" means a library or the legacy `screenshot-app` daemon/CLI has an
implementation with Linux tests (Xvfb, headless sway or fixtures), but the Kielbox
desktop app does not use it. Nothing has been built or run on macOS.

| Feature | Windows | macOS | Linux X11 | Linux Wayland |
| --- | --- | --- | --- | --- |
| Desktop app (Rune shell, library, settings) | Preview | Not started | Builds; capture, tray and shortcuts are Windows-only | Same as X11 |
| Game/desktop recording, instant replay | NVIDIA AV1 (NVENC) | Not started | Backend only (MIT-SHM source) | Backend only (wlroots and portal/PipeWire sources) |
| Screencast | WGC + FFmpeg | Not started | Backend only | Backend only |
| Screenshots (screen, window, region) | Yes | Not started | Backend only | Backend only (wlroots screencopy protocols; portal for other compositors) |
| Region overlay | Yes | Not started | Backend only (`screenshot-overlay`) | Backend only (`screenshot-overlay`, wlroots compositors) |
| Global shortcuts | Yes | Not started | Backend only (X11 grabs; GNOME/KDE bindings) | Backend only (GlobalShortcuts portal; GNOME/KDE bindings) |
| Tray | Yes | Not started | Backend only (StatusNotifierItem) | Backend only (StatusNotifierItem) |
| Image annotation editor | Rune | Not started | Not wired | Not wired |
| Video editor and export | Yes (FFmpeg) | Not started | Not wired; editor-core tests pass | Not wired |
| OCR (Text from image) | Offline engine ([PaddleOCR + ONNX Runtime](OCR.md), models installed separately; not yet run on Windows), else Windows OCR | Not started; engine code is portable but never built | Offline engine tested end to end (library only); desktop utility not validated | Same as X11 |
| Disk usage | Directory and NTFS scanner | Not started | Directory scanner; not wired in a UI | Same as X11 |
| ShareX settings import ([details](IMPORT_SHAREX.md)) | Yes, CLI and Settings → Storage; DPAPI secrets decrypted; not yet run against a real ShareX install | Not started | Builds and tests with synthetic fixtures; DPAPI secrets reported, not decrypted | Same as X11 |
| Developer cleanup CLI (`clean`) | Yes | Not started | Builds and tests | Same as X11 |
| Immich uploads ([details](UPLOADS.md)) | Settings → Uploads, auto-upload and library actions; unvalidated on Windows | Not started | Library and CLI only | Library and CLI only |
| Upload destinations library (Imgur, S3, HTTP, `.sxcu`, SFTP, FTP/FTPS) | Library and ssx settings window; not wired in the Rune app; SFTP/FTP cross-compile only | Not started | Library tests (SFTP and FTP against in-process servers; FTPS not automated) | Same as X11 |
| File-manager integration | Backend only (Send To, sparse package) | Code only, never built | Backend only (Nautilus, Dolphin, Nemo, Thunar) | Same as X11 |
| Installer and updates | Inno installer with FFmpeg, preview channel | Not started | Not started | Not started |
| Local log file and panic record | Yes (`logs/kielbox.log`) | Not started | Daemon only (`logs/panic.log`) | Same as X11 |

## Remaining parity work

- Grid/list layout, multi-selection and watch queues. Dragging a capture out into another app
  waits for Rune, which starts such drags on macOS only.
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
- Region overlay snapping, keyboard cursor and multi-region capture are covered by unit tests
  only; they still need validation on Windows hardware and mixed-DPI layouts. The
  multi-region fill is always transparent (no setting yet), and apps that ignore clipboard
  alpha may show the gaps as black.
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
