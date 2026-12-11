# Custom uploaders in Rune, starting with Immich

Status: in progress (2026-12-10). Replaces Kielbox Cloud (`plans/cloud.md`, removed).

Kielbox stops shipping its own backend. Captures go to destinations the user already runs,
ShareX style. The first destination is Immich, configured by pasting an Immich **shared link
with upload permission**. API-key mode comes later.

The uploader engine already exists in `crates/upload` (`Uploader` trait, streaming multipart,
progress, cancel, `RetryingUploader`, `SecretStore`) and its config layer in
`crates/toolkit-services/src/upload/config.rs` (`[uploaders.NAME] type = ...` tables built by
`config::build`). The CLI uses it; Rune did not. This work adds an Immich uploader to that
engine, wires the engine into Rune by retargeting the Cloud worker, and deletes Cloud.

## 1. Decisions

| Topic | Decision | Why |
|---|---|---|
| Cloud | Delete `cloud/`, `crates/cloud`, the Cloud desktop UI, CI, docs and site section. Keep the generic desktop plumbing (worker thread, queue, cancel, shutdown grace, atomic state file, progress sink, capture-consent plumbing, card button hook) by renaming and retargeting it. | Cloud was never validated against a real deployment; the plumbing around it is generic and tested. |
| Preview users | One-time startup cleanup: if the old `cloud_url` preference is present, delete keyring key `kielbox-cloud-<sha256(normalized origin)>` (service `ssx`) and `projects/cloud*.json*`, then show one notice "Kielbox Cloud was removed. Uploads now go to destinations you run, such as Immich." | The preview build shipped Cloud; leave nothing behind. |
| Immich auth (now) | Shared link `https://host/share/<key>` or `https://host/s/<slug>`. The key or slug is a secret: it lives in the keyring, never in preferences, state files, logs or error text. Sent as header `x-immich-share-key` / `x-immich-share-slug`, never as a query parameter. | Immich accepts both; headers keep the secret out of URLs that may be logged. |
| Immich auth (later) | API key (`x-api-key`) with per-capture `INDIVIDUAL` shared links. Not implemented now; config rejects `api_key` with a clear "not supported yet" message. | Only an API key can create private per-asset links. |
| Base URL | Origin of the pasted link (scheme, host, port). Immich does not support a sub-path. | `docs/docs/administration/reverse-proxy.md`. |
| Minimum server | Immich v1.106 (`POST /api/assets`). Checked with public `GET /api/server/version`. | The route was `/api/asset/upload` before. |
| Upload request | Streamed multipart `POST /api/assets`: `assetData` (file part, last), `filename`, `fileCreatedAt`, `fileModifiedAt` (RFC 3339 UTC from the file's mtime), plus `deviceAssetId` (`kielbox-<filename>-<size>-<mtime ms>`) and `deviceId` (`kielbox`) for v2 servers. No `duration`; Immich computes it. | Fields from `server/src/dtos/asset-media.dto.ts` at v3.4.2. |
| Checksum header | Do **not** send `x-immich-checksum` with share-link auth. | With it, a duplicate short-circuits before the asset is added to the link's album. Immich's web client also skips it for shared links. |
| Album | No extra call. Immich adds share-link uploads to the link's album (or to the link itself for `INDIVIDUAL` links). | `asset-media.service.ts` `addToSharedLink`. |
| Retries | `RetryingUploader` with `with_idempotent_requests()`. | Server-side dedupe by checksum makes a replay after the body was sent harmless. |
| Result | `UploadResult.url` = `<origin>/share/<key>/photos/<assetId>` (or `/s/<slug>/photos/<assetId>`); `extra`: `asset_id`, `status` (`created`/`duplicate`), `album_id`, `album_name` when known. No `deletion_url` (a share key cannot delete). `UploadResult.stored_url` = `<origin>/photos/<assetId>` (needs a login, holds no secret): what CLI history keeps. Immich v3.4.2 answers the deep link's server-rendered page with HTTP 404 (it reads the whole tail as the key), so link previews fail while browsers show the asset; accepted, because the bare `/share/<key>` (200) opens the album, not the capture. | The deep link is the only viewer URL a share key can produce. |
| Copy link | Rune: off by default after upload; the card's "Copy link" is always available. The link opens the whole shared album for whoever receives it, and the settings page says so. Rune stores only the asset id per item and rebuilds the link from the keyring when copying. | The album exposure is the user's call; no secret on disk in plain JSON. |
| Check connection | Uploads nothing. `GET /api/server/version` then `GET /api/shared-links/me` with the share header. Report album name, link type, expiry; fail if `allowUpload` is false, the link is expired or invalid, or it is password protected. Exposed as a default-implemented `Uploader::check` method so the CLI `uploaders test` uses it instead of uploading a 1x1 PNG. | A test must not leave junk assets in the album. |
| Password links | Refused with "password-protected share links are not supported yet", by Check connection and by the first upload per credential (which reads `GET /api/shared-links/me` once and also refuses `allowUpload: false` and expired links). | Upload with a share key currently skips the password check server side; do not build on that. |
| Formats | Images png jpg jpeg webp gif avif heic heif tiff bmp; videos mp4 m4v mov mkv webm avi mts m2ts ts 3gp mpg mpeg wmv flv. `.ssxe` and anything else is refused locally. AV1/mkv are accepted and transcoded by Immich. | `server/src/utils/mime-types.ts`. |
| Errors | 401 on `/me` or upload: "the share link is invalid, expired or was deleted"; upload 401 with a valid link: "this share link does not allow uploads"; 400: Immich's `message` (unsupported type, quota, empty file); 413: "the server or a proxy in front of it rejected the file as too large (HTTP 413). Cloudflare Tunnel limits uploads to about 100 MB; raise the proxy limit or use a direct address." | Immich has no chunked or resumable upload (v3.4.2, v4.0.0-rc.1). |
| Rune config | Preferences hold a list of destinations `{id, kind, settings}`, converted to a `toml::Table` and built with `toolkit_services::upload::config::build`. Only Immich is offered in the UI now. Secrets are `keyring:<name>` references with name `kielbox-uploader-<id>-share-key` / `-share-slug`. | Reuses the CLI's config schema; `.sxcu` and other types can be added to the UI later without a new format. |
| Rune behaviour | Settings tab "Uploads" (replaces "Cloud"): paste share link, Check connection, auto-upload screenshots, auto-upload recordings (separate switches), copy link after upload, Remove. Library card: Upload → Queued / N% (click cancels) → Copy link; Failed → Retry. Auto-upload only for captures made while enabled (existing consent/generation mechanism). | Same UX shape as Cloud minus shares. |
| Fixture scenes | `cloud-settings-fixture` → `uploads-settings-fixture`, `cloud-fixture` → `uploads-fixture`. | Kept for the Wine render pass. |

## 2. Immich config table

```toml
[uploaders.photos]
type = "immich"
server = "https://photos.example.com"
share_key = "keyring:photos-share-key"     # exactly one of share_key / share_slug
# share_slug = "keyring:photos-share-slug"
```

`upload::immich::ShareLink::parse(&str)` turns a pasted link into origin plus key or slug
(URL-decoded, trimmed) and rejects anything else with a message that says which form is
expected.

## 3. Work items

1. `crates/upload/src/immich.rs`: `ShareLink`, `ImmichUploader` (`Uploader` + `check`), wiremock tests for every row of the table above.
2. `toolkit-services` config `type = "immich"`; secret-hint list covers `share_key`/`share_slug`; egui settings form entry; CLI `uploaders test` uses `check` when available.
3. Desktop: rename `cloud.rs` → `uploads.rs`, `rune_cloud.rs` → `rune_uploads.rs`; replace `CloudClient` with `Arc<dyn upload::Uploader>`; settings tab, card, auto-upload, migration, fixtures, tests.
4. Delete `cloud/`, `crates/cloud`, `.github/workflows/cloud.yml`, `scripts/ci/check-cloud-client.sh`, `docs/CLOUD.md`, `plans/cloud.md`; update README, STATUS, TELEMETRY (+evidence notes), DEVELOPMENT, THIRD_PARTY, `.gitignore`, site, telemetry `log_policy` test, `check-telemetry.sh`. Add `docs/UPLOADS.md`. Move `crates/upload` CI coverage into an existing workflow.
5. Live test against a real Immich in Docker: share link upload of a PNG and an MP4, duplicate upload, album membership, deep link, check on an upload-disabled and an expired link.

## 4. Later

- API-key mode: private per-capture links, deletion, album picker.
- `.sxcu` import and the other uploader types in Rune settings; several destinations with separate image/video defaults.
- Resumable uploads if Immich ships them (PR #22385).
