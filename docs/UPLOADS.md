# Uploads

Kielbox can send captures to a server you already run. The first destination is
[Immich](https://immich.app): you paste a shared link with upload permission, and
screenshots and recordings land in that link's album. More destinations will follow.

This is new and has not yet been validated in a native Windows build.

## Requirements

- Immich v1.106 or newer. Older servers use a different upload route and are refused.
- Immich reachable at the root of its address (`https://photos.example.com`, not
  `https://example.com/immich`). Immich does not support a sub-path.
- A shared link on an album with **Allow public user to upload** turned on.

## Create the shared link in Immich

1. Open the album the captures should go to (or create one).
2. Choose **Share**, then **Create link**.
3. Turn on **Allow public user to upload**. Leave **Require password** off; see
   [limits](#limits).
4. Set an expiry if you want one, create the link and copy it.

The link looks like `https://photos.example.com/share/<key>`, or
`https://photos.example.com/s/<name>` if you gave it a custom URL. Both work.

The part after `/share/` or `/s/` is a password for that album. Anyone who has it can
view the album and upload to it.

## Set it up in Kielbox

Open **Settings → Uploads** and paste the link. Kielbox keeps the server address in its
preferences and stores the key in the Windows Credential Manager. It is not written to
preference or state files, logs or error messages.

**Check connection** asks the server for its version and for the link's details. It uploads
nothing. On success it shows the album name, the link type (an album link or an individual
one) and its expiry. It fails if the link is invalid, expired or deleted, does not allow
uploads, or is password protected.

You do not have to run the check first: the first upload with a link reads the same details
and refuses a password-protected link, one that does not allow uploads and an expired one
before it sends anything.

The switches:

- **Auto-upload screenshots** and **Auto-upload recordings** are separate. They apply only to
  captures made while the switch is on; turning one on does not upload your existing library.
- **Copy link after upload** is off by default.

**Remove** forgets the destination, deletes its stored key and turns both auto-upload
switches off, so a link you save later starts with auto-upload off.

You can also upload by hand from the library. A card's **Upload** button shows Queued, then
the upload progress; click it while it runs to cancel. When it finishes the button becomes
**Copy link**. A failed upload shows **Retry**.

## What a copied link shows

Immich has no private per-photo link for shared-link uploads. **Copy link** gives
`<server>/share/<key>/photos/<asset id>`: it opens your capture, but it contains the album's
key, so whoever receives it can browse **the whole album** and upload to it. Share it only
with people who may see everything in that album, or use a separate album for captures you
share.

Kielbox stores only the Immich asset id for each item and rebuilds the link from the stored
key when you copy it. The CLI's history keeps `<server>/photos/<asset id>` instead, which
holds no key and opens the capture for someone logged in to Immich.

Immich answers that deep link with HTTP 404 to anything that does not run its web app, so
chat apps that fetch a link preview (Slack, Discord, iMessage) show no preview or an error.
The link still opens the capture in a browser. The bare `<server>/share/<key>` link does not
have this problem, but it opens the album rather than your capture.

## Supported formats

- Images: png, jpg, jpeg, webp, gif, avif, heic, heif, tiff, bmp.
- Videos: mp4, m4v, mov, mkv, webm, avi, mts, m2ts, ts, 3gp, mpg, mpeg, wmv, flv.

Anything else, including `.ssxe` editor projects, is refused before upload. Immich
transcodes AV1 and mkv recordings for playback itself.

Uploading the same file twice does not create a second copy: Immich reports it as a
duplicate and Kielbox treats that as success.

## Limits

- **Large files.** Immich has no resumable or chunked upload, so each file goes in one
  request. A reverse proxy in front of Immich may reject big recordings with HTTP 413.
  Cloudflare Tunnel limits a request to about 100 MB. Raise your proxy's limit, or point
  Kielbox at an address that does not go through the tunnel.
- **Password-protected links** are not supported yet. Check connection and the first upload
  with such a link refuse it. (Immich currently accepts uploads through a password-protected
  link without the password; Kielbox does not rely on that.)
- **API keys** are not supported yet. API-key mode, with private per-capture links,
  deletion and an album picker, is planned.
- Only Immich can be set up in Rune. The other uploader types below are set up in the CLI
  or the ssx settings window.
- **Proxy.** Uploads and Check connection use Settings → App → Network proxy
  (System, None or Manual). A change applies to the next upload; one already running
  finishes through the proxy it started with. The CLI reads `[network.proxy]` from its
  `settings.toml` instead.

## From the command line

The `cli` tool (`cargo run --locked -p cli -- ...` from a source checkout) reads
`[uploaders.NAME]` tables from its `settings.toml` (`cli config path` prints where that is;
`cli config edit` opens it). An Immich destination:

```toml
[uploaders.photos]
type = "immich"
server = "https://photos.example.com"
share_key = "keyring:photos-share-key"     # exactly one of share_key / share_slug
# share_slug = "keyring:photos-share-slug" # for https://photos.example.com/s/<name>
```

`server` is the link's origin. The key or custom name never goes in the file, only a
`keyring:` reference. Store the value; it is read from standard input, never from the
command line:

```sh
cli uploaders secret set photos-share-key
cli uploaders secret status photos-share-key
```

On machines without a credential store (CI, containers), set `SSX_SECRET_<NAME>` instead,
with the name upper-cased and other characters replaced by `_`:
`SSX_SECRET_PHOTOS_SHARE_KEY`.

Then:

```sh
cli uploaders test photos      # the same check as Check connection; uploads nothing
cli upload --to photos shot.png clip.mp4
```

`cli uploaders list` shows every destination and why one failed to load. The other types
(`imgur`, `s3`, `http`, `sftp`, `ftp`, `local`, `sxcu` and `shortener`) are described in the
[toolkit-services README](../crates/toolkit-services/README.md#uploader-configuration).
