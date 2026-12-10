# Importing a ShareX setup

Moving from ShareX? Kielbox can bring your hotkeys, uploaders, credentials and history
over. The import is one way: ShareX's files are only read, never changed, and the result is
ordinary Kielbox settings, so nothing in Kielbox depends on ShareX's file layout afterwards.

## Running it

- **Desktop:** Settings → Storage → **Import from ShareX…** finds ShareX's settings. Use
  **Choose folder…** for a portable copy or a backup. The report appears first. Nothing
  changes until you choose **Apply import**.
- **Command line:**

  ```text
  ssx import sharex --dry-run          # report only
  ssx import sharex                    # report, then ask before applying
  ssx import sharex --path D:\ShareX   # a specific folder (or one with PersonalPath.cfg)
  ssx import sharex --take-hotkeys     # move hotkeys from Kielbox's built-in workflows
  ssx import sharex --no-history --json
  ```

  Without a terminal, applying needs `--yes`.

Both write to the shared workflow settings: `settings.toml`, `uploaders/*.sxcu`, the OS
credential store and the history database. The `ssx` command line and background app use
these. Kielbox desktop shortcuts and preferences are **not** changed yet.

Applying saves through the normal settings path, so the previous `settings.toml` is kept as
`settings.toml.bak`. If the settings changed after the preview, applying refuses and asks
for a new preview. You can run the import again at any time: what an earlier import added
is recognised and left alone. A different item whose name is already taken gets a `-2`
suffix.

## Where the settings are found

1. `--path` (or **Choose folder…**). This can be the folder holding `ApplicationConfig.json`,
   a folder holding `PersonalPath.cfg`, or that `.cfg` file itself.
2. `PersonalPath.cfg` next to an installed ShareX (`%ProgramFiles%\ShareX`). `%VAR%`
   references and paths relative to the `.cfg` are followed.
3. `%USERPROFILE%\Documents\ShareX` (also `%OneDrive%\Documents\ShareX`).

If a file is missing or unreadable, the newest copy of it in `Backup\` is used instead, and
the report says so. Files are parsed the way ShareX's JSON library reads them: a byte-order
mark, comments and trailing commas are accepted.

## What is mapped

| ShareX | Kielbox |
| --- | --- |
| Hotkey with region (all rectangle modes), full screen, active window, active monitor or last region capture | Workflow with that input |
| Screen recording / GIF recording hotkeys | `record_screen` / `record_gif` workflow (the area is picked when recording starts) |
| Clipboard upload | `clipboard` workflow |
| Key combination (`.NET Keys`: `"D4, Shift, Control"` or a number, plus `Win`) | `Ctrl+Shift+4` |
| After capture: annotate, copy image, pin, save, save as, OCR, upload, delete file | `open_editor`, `copy_image_to_clipboard`, `pin_to_screen`, `save_to_file`, `save_as_dialog`, `ocr`, `upload`, `delete_local_file` |
| After upload: shorten, copy URL, open URL, QR code; pop-up notification | `shorten_url`, `copy_url`, `open_url`, `show_qr_code`; `show_notification` |
| Per-hotkey image format/quality, cursor, delay, file-name pattern, screenshots folder | `[workflows.overrides]` |
| Per-hotkey destinations, custom uploader override | `[workflows.destination]` |
| Default task settings: destinations, naming, format, cursor, delay; screenshots folder, sub-folder pattern | `[destinations]`, `[general]`, `[capture]` |
| Custom uploaders (`CustomUploadersList`) | `uploaders/sharex-<name>.sxcu`, through the same import as `ssx uploaders import` (credentials go to the keyring) |
| Amazon S3 (and S3-compatible endpoints) | `[uploaders.sharex-s3]`; keys in the keyring as `sharex-s3-access-key-id` / `-secret-access-key` |
| is.gd, v.gd, TinyURL; custom URL shortener | Built-in `is.gd`, `v.gd`, `tinyurl`; the imported `.sxcu` |
| `History.json` entries | History rows (dated, with URLs, window title and process). Entries already imported are skipped |

Hotkeys that Kielbox's built-in workflows already use (Print Screen and friends, by default)
are imported without the hotkey. The report says which workflow holds it. Use
`--take-hotkeys` to move the hotkey to the imported workflow; the built-in one stays,
without a hotkey.

Secrets that ShareX stored encrypted (`$DPAPIEncrypted$…`, Windows DPAPI for the current
user) are decrypted with `CryptUnprotectData`. That works only on Windows, under the same
user account. Elsewhere the value is left empty, and the report names the field and the
`ssx uploaders secret set` command to fill it in. Secret values never appear in the report.

## What is not mapped (and reported)

- **Imgur.** ShareX uploads with its own registered Imgur application. Kielbox must not
  reuse that application's client ID or tokens. Register your own client ID and add an
  `[uploaders.imgur]` table.
- Hosts with no Kielbox uploader (Dropbox, Google Drive, FTP, Pastebin, and others). The
  Kielbox default stays.
- Image effects, external-program actions, after-capture tasks such as "show after capture
  window", share URL, and the FTP account override.
- Scrolling capture, colour picker, ruler and other tool hotkeys. These are Kielbox desktop
  actions, not workflows.
- Keys Kielbox cannot bind (media keys, numpad operators).
- `History.xml` from very old ShareX versions.

## Limits

- The models were written from the documented file format, and the tests use hand-written,
  synthetic fixtures (`crates/toolkit-services/tests/fixtures/sharex`). The import has not
  yet run against a real ShareX installation.
- `History.db` (newer ShareX) is recognised by its SQLite header. Rows are read by column
  name from the first table that has `DateTime` and `FilePath`/`URL` columns. That layout is
  an assumption that has not been checked against a real database; the report marks it as
  best effort.
- History dates without a time zone are read as UTC.
- ShareX name-pattern codes in file names and the S3 object prefix are copied as they are.
  Kielbox warns about codes it does not know.
