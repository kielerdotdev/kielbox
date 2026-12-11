//! Form descriptions and edits for the `[uploaders.<name>]` tables.
//!
//! `workflows` keeps these tables opaque and `toolkit-services` owns their schema
//! (`upload::config`). The window therefore edits the raw `toml::Table` through a small list of
//! [`FieldSpec`]s per uploader type, which has three advantages: unknown keys the user typed
//! by hand survive an edit, nothing here can drift from the schema without the "every field
//! is accepted by the real builder" test failing, and secrets have a type of their own
//! ([`FieldKind::Secret`]) so a page cannot accidentally render or store one as text.
//!
//! Whether a table *works* is not decided here: [`check`] runs the real builder
//! (`toolkit_services::upload::config::build`) and returns its message.

use std::path::Path;

use workflows::settings::KEYRING_PREFIX;
use toml::{Table, Value};

/// The kinds of destination the window can create and edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UploaderKind {
    /// Immich, through a shared link with upload permission.
    Immich,
    /// Imgur API v3.
    Imgur,
    /// S3-compatible object storage.
    S3,
    /// A generic HTTP PUT/POST endpoint.
    Http,
    /// Copy into a folder (or do nothing and report `file://` URLs).
    Local,
    /// A URL shortener.
    Shortener,
    /// An SFTP server.
    Sftp,
    /// An FTP or FTPS server.
    Ftp,
}

impl UploaderKind {
    /// The kinds a new destination can be.
    pub const ALL: [UploaderKind; 8] = [
        UploaderKind::Immich,
        UploaderKind::Imgur,
        UploaderKind::S3,
        UploaderKind::Http,
        UploaderKind::Sftp,
        UploaderKind::Ftp,
        UploaderKind::Local,
        UploaderKind::Shortener,
    ];

    /// The `type` value in the table.
    pub const fn type_name(self) -> &'static str {
        match self {
            UploaderKind::Immich => "immich",
            UploaderKind::Imgur => "imgur",
            UploaderKind::S3 => "s3",
            UploaderKind::Http => "http",
            UploaderKind::Local => "local",
            UploaderKind::Shortener => "shortener",
            UploaderKind::Sftp => "sftp",
            UploaderKind::Ftp => "ftp",
        }
    }

    /// The name shown in menus.
    pub const fn label(self) -> &'static str {
        match self {
            UploaderKind::Immich => "Immich",
            UploaderKind::Imgur => "Imgur",
            UploaderKind::S3 => "S3-compatible storage",
            UploaderKind::Http => "HTTP endpoint",
            UploaderKind::Local => "Local folder",
            UploaderKind::Shortener => "URL shortener",
            UploaderKind::Sftp => "SFTP server",
            UploaderKind::Ftp => "FTP / FTPS server",
        }
    }

    /// One line about it.
    pub const fn blurb(self) -> &'static str {
        match self {
            UploaderKind::Immich => {
                "Images and videos into a shared album on your own Immich server."
            }
            UploaderKind::Imgur => "Anonymous or account uploads to imgur.com.",
            UploaderKind::S3 => "AWS S3, Cloudflare R2, Backblaze B2, Wasabi, MinIO and others.",
            UploaderKind::Http => "PUT or POST the file to any URL, with optional authentication.",
            UploaderKind::Local => "Copy files into a folder and report a file:// or web URL.",
            UploaderKind::Shortener => {
                "Turns long URLs into short ones (is.gd, v.gd, TinyURL or your own)."
            }
            UploaderKind::Sftp => {
                "Copy files to your own server over SSH, with a password or a key; links come from a URL template."
            }
            UploaderKind::Ftp => {
                "Copy files to an FTP server, encrypted with TLS (FTPS) unless you turn it off."
            }
        }
    }

    /// Reads the kind from a table's `type` key.
    pub fn of(table: &Table) -> Option<UploaderKind> {
        let t = table.get("type")?.as_str()?;
        Self::ALL.into_iter().find(|k| k.type_name() == t)
    }
}

/// How a field is edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Free text.
    Text,
    /// One of a fixed list (an empty value means "the default").
    Choice(&'static [&'static str]),
    /// A credential: the table holds `keyring:<name>`, the value lives in the secret store.
    Secret,
    /// A `name = "value"` table (headers, extra fields).
    Map,
    /// A folder path.
    Folder,
    /// A yes/no switch stored as a TOML boolean; the value is the default when unset.
    Bool(bool),
    /// A TCP port stored as a TOML integer (unset: the protocol's usual port).
    Port,
}

/// One editable key of an uploader table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSpec {
    /// The TOML key.
    pub key: &'static str,
    /// The label.
    pub label: &'static str,
    /// Help shown under the field.
    pub help: &'static str,
    /// How it is edited.
    pub kind: FieldKind,
    /// The uploader cannot work without it (shown with an asterisk).
    pub required: bool,
    /// Shown only under "Advanced".
    pub advanced: bool,
}

const fn f(
    key: &'static str,
    label: &'static str,
    help: &'static str,
    kind: FieldKind,
) -> FieldSpec {
    FieldSpec { key, label, help, kind, required: false, advanced: false }
}

const fn req(mut s: FieldSpec) -> FieldSpec {
    s.required = true;
    s
}

const fn adv(mut s: FieldSpec) -> FieldSpec {
    s.advanced = true;
    s
}

use FieldKind::{Bool, Choice, Folder, Map, Port, Secret, Text};

const IMMICH: &[FieldSpec] = &[
    req(f(
        "server",
        "Server",
        "The address of the server, e.g. https://photos.example.com (no path).",
        Text,
    )),
    // Exactly one of the two; the builder says so when both or neither are set.
    f(
        "share_key",
        "Share key",
        "For a link like https://photos.example.com/share/<key> with upload permission: paste \
         the link or the part after /share/. Stored in the keyring; anyone with the link can \
         see the whole shared album.",
        Secret,
    ),
    f(
        "share_slug",
        "Share slug",
        "Instead of a share key, for a custom link like https://photos.example.com/s/<slug>: \
         paste the link or the part after /s/.",
        Secret,
    ),
];

const IMGUR: &[FieldSpec] = &[
    f(
        "client_id",
        "Client ID",
        "For anonymous uploads: register an application at api.imgur.com/oauth2/addclient.",
        Text,
    ),
    f(
        "access_token",
        "Access token",
        "For uploads to your account. Used instead of the client ID when set.",
        Secret,
    ),
    f("title", "Title", "Title given to every upload.", Text),
    f("description", "Description", "Description given to every upload.", Text),
    f("album", "Album", "Album (id or delete hash) to add uploads to.", Text),
    f(
        "thumbnail_size",
        "Thumbnail size",
        "Size of the thumbnail URL.",
        Choice(&["small", "thumb", "medium", "large", "huge"]),
    ),
    adv(f("api_base", "API base URL", "For self-hosted or test servers.", Text)),
    adv(f("image_base", "Image base URL", "Where image links point.", Text)),
    adv(f("site_base", "Site base URL", "Where page links point.", Text)),
];

const S3: &[FieldSpec] = &[
    f(
        "preset",
        "Provider",
        "Fills in the endpoint style. `custom` needs an endpoint.",
        Choice(&["aws", "r2", "b2", "wasabi", "minio", "custom"]),
    ),
    req(f("bucket", "Bucket", "The bucket to upload into.", Text)),
    f("region", "Region", "For example us-east-1; Backblaze needs it.", Text),
    f("endpoint", "Endpoint", "Required for `custom` and `minio`: https://host:port.", Text),
    f("account_id", "Account ID", "Cloudflare R2 only.", Text),
    f("access_key_id", "Access key ID", "Stored in the keyring, never in settings.toml.", Secret),
    f(
        "secret_access_key",
        "Secret access key",
        "Stored in the keyring, never in settings.toml.",
        Secret,
    ),
    f("key_prefix", "Key prefix", "Folder inside the bucket, e.g. screenshots/.", Text),
    f(
        "public_url_template",
        "Public URL",
        "How the link is built, e.g. https://cdn.example.com/{key}.",
        Text,
    ),
    adv(f("session_token", "Session token", "Temporary credentials only.", Secret)),
    adv(f(
        "addressing",
        "Addressing",
        "How the bucket appears in the URL.",
        Choice(&["auto", "path", "virtual"]),
    )),
    adv(f("key_template", "Key template", "Object name pattern.", Text)),
    adv(f("acl", "ACL", "For example public-read.", Text)),
    adv(f("storage_class", "Storage class", "For example STANDARD_IA.", Text)),
    adv(f("cache_control", "Cache-Control", "Header stored with the object.", Text)),
    adv(f("content_disposition", "Content-Disposition", "Header stored with the object.", Text)),
    adv(f(
        "payload_signing",
        "Payload signing",
        "Whether request bodies are hashed.",
        Choice(&["auto", "unsigned", "hashed"]),
    )),
    adv(f("headers", "Extra headers", "Sent with every request.", Map)),
];

const HTTP: &[FieldSpec] = &[
    req(f(
        "url",
        "URL",
        "Where to send the file. The file name is appended for raw PUT uploads.",
        Text,
    )),
    f("method", "Method", "Default is put.", Choice(&["put", "post", "patch"])),
    f(
        "body",
        "Body",
        "raw sends the file as the body; multipart sends a form.",
        Choice(&["raw", "multipart"]),
    ),
    f(
        "field",
        "Form field",
        "Multipart only: the field that carries the file (default file).",
        Text,
    ),
    f(
        "auth",
        "Authentication",
        "How to prove who you are.",
        Choice(&["none", "bearer", "basic", "header"]),
    ),
    f("auth_secret", "Token or password", "Stored in the keyring, never in settings.toml.", Secret),
    f("auth_user", "User name", "For basic authentication.", Text),
    f("auth_header", "Header name", "For header authentication, e.g. X-Api-Key.", Text),
    f(
        "result",
        "URL of the result",
        "request_url, body, header:<Name>, json:</pointer> or template:<text>.",
        Text,
    ),
    adv(f("fields", "Extra form fields", "Multipart only.", Map)),
    adv(f("headers", "Extra headers", "Sent with every request.", Map)),
];

const LOCAL: &[FieldSpec] = &[
    f("dir", "Folder", "Copy files here. Empty: do nothing and report file:// URLs.", Folder),
    f("base_url", "Base URL", "If the folder is served by a web server, the link prefix.", Text),
];

const SHORTENER: &[FieldSpec] = &[
    f(
        "service",
        "Service",
        "A built-in service, or leave empty and give an endpoint.",
        Choice(&["is.gd", "v.gd", "tinyurl"]),
    ),
    f("endpoint", "Endpoint", "Your own shortening service.", Text),
    adv(f("method", "Method", "Default is get.", Choice(&["get", "post"]))),
    adv(f(
        "url_param",
        "URL parameter",
        "Name of the parameter that carries the long URL (default url).",
        Text,
    )),
    adv(f("response", "Response", "text, or json:</pointer>.", Text)),
    adv(f("params", "Extra parameters", "Sent with every request.", Map)),
    adv(f("headers", "Extra headers", "Sent with every request.", Map)),
];

const SFTP: &[FieldSpec] = &[
    req(f("host", "Host", "Server name or address, without sftp://.", Text)),
    req(f("username", "User name", "The account to log in as.", Text)),
    f("password", "Password", "Stored in the keyring. Optional when a private key is set.", Secret),
    f(
        "key_file",
        "Private key file",
        "Path to an OpenSSH (id_ed25519) or PuTTY (.ppk) key; tried before the password.",
        Text,
    ),
    f("key_password", "Key passphrase", "Only for an encrypted private key.", Secret),
    f(
        "remote_dir",
        "Remote folder",
        "Where files go, e.g. /var/www/shots/%y-%mo. Empty: the login folder.",
        Text,
    ),
    f(
        "public_url_template",
        "Public URL",
        "The link to copy, e.g. https://example.com/shots/{filename} ({dir}, {path} and % codes work too).",
        Text,
    ),
    f(
        "host_key",
        "Trusted host key",
        "SHA256 fingerprint of the server's key. Run a test upload to see the server's key and trust it.",
        Text,
    ),
    adv(f("port", "Port", "Default 22.", Port)),
    adv(f("create_dirs", "Create missing folders", "Create the remote folder if needed.", Bool(true))),
];

const FTP: &[FieldSpec] = &[
    req(f("host", "Host", "Server name or address, without ftp://.", Text)),
    f("username", "User name", "Empty logs in as anonymous.", Text),
    f("password", "Password", "Stored in the keyring, never in settings.toml.", Secret),
    f(
        "tls",
        "Encryption",
        "explicit (default) secures the normal port with AUTH TLS; implicit uses TLS from the start (port 990); none sends the password in clear text.",
        Choice(&["explicit", "implicit", "none"]),
    ),
    f(
        "remote_dir",
        "Remote folder",
        "Where files go, e.g. public_html/shots/%y. Empty: the login folder.",
        Text,
    ),
    f(
        "public_url_template",
        "Public URL",
        "The link to copy, e.g. https://example.com/shots/{filename} ({dir}, {path} and % codes work too).",
        Text,
    ),
    adv(f("port", "Port", "Default 21, or 990 for implicit TLS.", Port)),
    adv(f("passive", "Passive mode", "Turn off only if the server needs active (PORT) connections.", Bool(true))),
    adv(f("create_dirs", "Create missing folders", "Create the remote folder if needed.", Bool(true))),
];

/// The fields of `kind`.
pub const fn fields(kind: UploaderKind) -> &'static [FieldSpec] {
    match kind {
        UploaderKind::Immich => IMMICH,
        UploaderKind::Imgur => IMGUR,
        UploaderKind::S3 => S3,
        UploaderKind::Http => HTTP,
        UploaderKind::Local => LOCAL,
        UploaderKind::Shortener => SHORTENER,
        UploaderKind::Sftp => SFTP,
        UploaderKind::Ftp => FTP,
    }
}

/// A new table of `kind` with sensible starting values.
pub fn new_table(kind: UploaderKind) -> Table {
    let mut t = Table::new();
    t.insert("type".into(), Value::String(kind.type_name().into()));
    match kind {
        UploaderKind::S3 => {
            t.insert("preset".into(), Value::String("aws".into()));
            t.insert("bucket".into(), Value::String(String::new()));
        }
        UploaderKind::Http => {
            t.insert("url".into(), Value::String(String::new()));
        }
        UploaderKind::Immich => {
            t.insert("server".into(), Value::String(String::new()));
        }
        UploaderKind::Shortener => {
            t.insert("service".into(), Value::String("is.gd".into()));
        }
        UploaderKind::Sftp => {
            t.insert("host".into(), Value::String(String::new()));
            t.insert("username".into(), Value::String(String::new()));
        }
        UploaderKind::Ftp => {
            t.insert("host".into(), Value::String(String::new()));
        }
        UploaderKind::Imgur | UploaderKind::Local => {}
    }
    t
}

/// A boolean key, or `default` when unset or not a boolean.
pub fn get_bool(t: &Table, key: &str, default: bool) -> bool {
    t.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Sets a boolean key; the default value removes the key.
pub fn set_bool(t: &mut Table, key: &str, value: bool, default: bool) {
    if value == default {
        t.remove(key);
    } else {
        t.insert(key.to_owned(), Value::Boolean(value));
    }
}

/// A port key as text for editing (empty when unset).
pub fn get_port(t: &Table, key: &str) -> String {
    match t.get(key) {
        Some(Value::Integer(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Sets a port key from typed text: digits only (anything else is dropped), at most five;
/// empty removes the key. Out-of-range numbers are kept so the builder can name the problem.
pub fn set_port(t: &mut Table, key: &str, text: &str) {
    let digits: String = text.chars().filter(char::is_ascii_digit).take(5).collect();
    match digits.parse::<i64>() {
        Ok(n) => {
            t.insert(key.to_owned(), Value::Integer(n));
        }
        Err(_) => {
            t.remove(key);
        }
    }
}

/// The fingerprint to offer for trust after a failed test of an SFTP destination: the
/// server's key when the error says it is not trusted yet (never for a changed key).
pub fn host_key_to_trust(kind: Option<UploaderKind>, error: &str) -> Option<String> {
    (kind == Some(UploaderKind::Sftp)).then(|| upload::remote::untrusted_host_key(error)).flatten()
}

/// Pins `fingerprint` as the trusted host key of an SFTP table.
pub fn trust_host_key(t: &mut Table, fingerprint: &str) {
    t.insert("host_key".to_owned(), Value::String(fingerprint.to_owned()));
}

/// The string value at `key` (empty if unset or not a string).
pub fn get_text<'a>(t: &'a Table, key: &str) -> &'a str {
    t.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Sets a string key; an empty value removes the key (a missing key means "default").
/// Required keys are kept as empty strings by [`set_required_text`].
pub fn set_text(t: &mut Table, key: &str, value: &str) {
    if value.is_empty() {
        t.remove(key);
    } else {
        t.insert(key.to_owned(), Value::String(value.to_owned()));
    }
}

/// Sets a required key: kept (empty) so the form still shows it.
pub fn set_required_text(t: &mut Table, key: &str, value: &str) {
    t.insert(key.to_owned(), Value::String(value.to_owned()));
}

/// The entries of a map-valued key, in key order.
pub fn get_map(t: &Table, key: &str) -> Vec<(String, String)> {
    t.get(key)
        .and_then(Value::as_table)
        .map(|m| {
            m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned())).collect()
        })
        .unwrap_or_default()
}

/// Replaces a map-valued key; an empty list removes it. Entries with an empty name are
/// dropped.
pub fn set_map(t: &mut Table, key: &str, entries: &[(String, String)]) {
    let mut m = Table::new();
    for (k, v) in entries {
        if !k.trim().is_empty() {
            m.insert(k.trim().to_owned(), Value::String(v.clone()));
        }
    }
    if m.is_empty() {
        t.remove(key);
    } else {
        t.insert(key.to_owned(), Value::Table(m));
    }
}

/// The secret fields of a table that currently hold a reference: `(key, secret name)`.
pub fn secret_refs(kind: UploaderKind, t: &Table) -> Vec<(&'static str, String)> {
    fields(kind)
        .iter()
        .filter(|s| s.kind == Secret)
        .filter_map(|s| {
            let name = crate::secrets::reference_name(get_text(t, s.key))?;
            Some((s.key, name.to_owned()))
        })
        .collect()
}

/// `true` if a secret field holds something that is not a keyring reference (a plain-text
/// secret typed by hand into the file). The window never displays it.
pub fn has_plaintext_secret(kind: UploaderKind, t: &Table) -> Vec<&'static str> {
    fields(kind)
        .iter()
        .filter(|s| s.kind == Secret)
        .filter(|s| {
            let v = get_text(t, s.key);
            !v.is_empty() && !v.starts_with(KEYRING_PREFIX)
        })
        .map(|s| s.key)
        .collect()
}

/// The value to store for the secret field `key` of a `kind` table, from what was typed.
/// Immich takes a pasted share link and keeps only its key or slug; a link of the other form,
/// or a value with a `/` in it, is refused with a message that says where it belongs, since
/// sending a whole URL as the key would only fail later as "invalid, expired or deleted".
/// Messages never repeat the value.
pub fn secret_value(kind: UploaderKind, key: &str, typed: &str) -> Result<String, String> {
    use upload::immich::{Credential, ShareLink};
    if kind != UploaderKind::Immich || !matches!(key, "share_key" | "share_slug") {
        return Ok(typed.to_owned());
    }
    let typed = typed.trim();
    if !typed.contains("://") {
        if typed.contains('/') {
            return Err(format!(
                "paste the whole share link, or only the part after /{}/",
                if key == "share_key" { "share" } else { "s" }
            ));
        }
        return Ok(typed.to_owned());
    }
    let link = ShareLink::parse(typed).map_err(|e| e.to_string())?;
    match (link.credential(), key) {
        (Credential::Key(k), "share_key") => Ok(k.clone()),
        (Credential::Slug(s), "share_slug") => Ok(s.clone()),
        (Credential::Key(_), _) => {
            Err("this is a /share/<key> link: store it under Share key".to_owned())
        }
        (Credential::Slug(_), _) => {
            Err("this is a /s/<slug> link: store it under Share slug".to_owned())
        }
    }
}

/// Asks the real builder whether the table works; the message is a complete sentence.
pub fn check(name: &str, table: &Table, config_dir: &Path) -> Result<(), String> {
    toolkit_services::upload::config::build(name, table, config_dir).map(|_| ())
}

/// The names in a table, for "is this name taken" checks.
pub fn name_problem(name: &str, taken: &[String]) -> Option<String> {
    if name.is_empty() {
        return Some("give the destination a name".to_owned());
    }
    if !toolkit_services::upload::sxcu_files::valid_uploader_name(name) {
        return Some(
            "use letters, digits, '.', '_' or '-' (at most 64 characters), no spaces".to_owned(),
        );
    }
    if taken.iter().any(|t| t == name) {
        return Some(format!("there is already a destination called {name:?}"));
    }
    None
}

/// A free name derived from `base`.
pub fn free_name(base: &str, taken: &[String]) -> String {
    let base = toolkit_services::upload::sxcu_files::sanitize_name(base);
    if !taken.contains(&base) {
        return base;
    }
    (2..=usize::MAX).map(|n| format!("{base}-{n}")).find(|c| !taken.contains(c)).unwrap_or(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        std::path::PathBuf::from("/nonexistent-config-dir")
    }

    fn table(src: &str) -> Table {
        src.parse().unwrap()
    }

    #[test]
    fn kinds_are_read_from_the_type_key() {
        assert_eq!(UploaderKind::of(&table("type = 's3'")), Some(UploaderKind::S3));
        assert_eq!(UploaderKind::of(&table("type = 'sxcu'\nfile='a'")), None);
        assert_eq!(UploaderKind::of(&table("x = 1")), None);
        for k in UploaderKind::ALL {
            assert_eq!(UploaderKind::of(&new_table(k)), Some(k));
            assert!(!k.label().is_empty() && !k.blurb().is_empty());
        }
    }

    #[test]
    fn every_field_the_form_offers_is_accepted_by_the_real_builder() {
        // A value for every field, so `deny_unknown_fields` in the builder would reject a spec
        // that names a key the schema does not have.
        let sample = |kind: UploaderKind, spec: &FieldSpec| -> Value {
            match spec.kind {
                Choice(options) => Value::String(options[0].to_owned()),
                Secret => Value::String("keyring:some-secret".to_owned()),
                Map => Value::Table(
                    [("X-A".to_owned(), Value::String("b".into()))].into_iter().collect(),
                ),
                Folder => Value::String("/tmp/ssx-out".into()),
                Bool(default) => Value::Boolean(!default),
                Port => Value::Integer(2222),
                Text => Value::String(match (kind, spec.key) {
                    (_, "host_key") => "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8".to_owned(),
                    (_, "host") => "files.example.com".to_owned(),
                    (UploaderKind::S3, "endpoint") => "https://s3.example.com".to_owned(),
                    (UploaderKind::Http, "url") => "https://example.com/up".to_owned(),
                    (UploaderKind::Immich, "server") => "https://photos.example.com".to_owned(),
                    (UploaderKind::Shortener, "endpoint") => "https://s.example.com/api".to_owned(),
                    (_, "result") => "body".to_owned(),
                    (_, "response") => "text".to_owned(),
                    (UploaderKind::Imgur, "client_id") => "abc123".to_owned(),
                    (_, k) if k.ends_with("_base") || k == "base_url" => {
                        "https://example.com".to_owned()
                    }
                    (_, "public_url_template") => "https://cdn.example.com/{key}".to_owned(),
                    _ => "x".to_owned(),
                }),
            }
        };
        for kind in UploaderKind::ALL {
            let mut t = new_table(kind);
            for spec in fields(kind) {
                t.insert(spec.key.to_owned(), sample(kind, spec));
            }
            match kind {
                // choose consistent combinations for the fields that exclude each other
                UploaderKind::Http => {
                    t.insert("body".into(), Value::String("multipart".into()));
                    t.insert("auth".into(), Value::String("basic".into()));
                }
                UploaderKind::S3 => {
                    t.insert("preset".into(), Value::String("custom".into()));
                    t.insert("session_token".into(), Value::String("keyring:tok".into()));
                }
                UploaderKind::Shortener => {
                    t.remove("service");
                    t.insert("method".into(), Value::String("get".into()));
                }
                UploaderKind::Immich => {
                    // exactly one of the two; the other is checked on its own below
                    t.remove("share_slug");
                    let mut slug = t.clone();
                    slug.remove("share_key");
                    slug.insert("share_slug".into(), Value::String("keyring:s".into()));
                    if let Err(e) = check("sample", &slug, &dir()) {
                        panic!("{kind:?} with a slug: {e}\n{slug}");
                    }
                }
                _ => {}
            }
            if let Err(e) = check("sample", &t, &dir()) {
                panic!("{kind:?}: {e}\n{t}");
            }
        }
    }

    #[test]
    fn required_fields_are_marked_and_missing_ones_are_reported_by_the_builder() {
        for kind in [UploaderKind::S3, UploaderKind::Http] {
            let required: Vec<_> = fields(kind).iter().filter(|s| s.required).collect();
            assert_eq!(required.len(), 1, "{kind:?}");
        }
        let e = check("s", &new_table(UploaderKind::Imgur), &dir()).unwrap_err();
        assert!(e.contains("client_id"), "{e}");
    }

    #[test]
    fn choices_are_all_valid_values() {
        for kind in UploaderKind::ALL {
            for spec in fields(kind) {
                if let Choice(options) = spec.kind {
                    assert!(options.len() >= 2, "{}", spec.key);
                    for o in options {
                        let mut t = new_table(kind);
                        t.insert(spec.key.into(), Value::String((*o).into()));
                        // satisfy the requirements that are unrelated to the choice
                        match kind {
                            UploaderKind::Imgur => {
                                t.insert("client_id".into(), Value::String("id".into()));
                            }
                            UploaderKind::S3 => {
                                t.insert("bucket".into(), Value::String("b".into()));
                                t.insert(
                                    "endpoint".into(),
                                    Value::String("https://e.example.com".into()),
                                );
                                t.insert("account_id".into(), Value::String("acc".into()));
                                t.insert("region".into(), Value::String("eu-1".into()));
                            }
                            UploaderKind::Http => {
                                t.insert(
                                    "url".into(),
                                    Value::String("https://e.example.com".into()),
                                );
                                if spec.key == "auth" && *o != "none" {
                                    t.insert(
                                        "auth_secret".into(),
                                        Value::String("keyring:s".into()),
                                    );
                                    t.insert("auth_user".into(), Value::String("u".into()));
                                    t.insert("auth_header".into(), Value::String("X-K".into()));
                                }
                            }
                            UploaderKind::Shortener => {
                                if spec.key != "service" {
                                    t.remove("service");
                                    t.insert(
                                        "endpoint".into(),
                                        Value::String("https://e.example.com/api".into()),
                                    );
                                }
                            }
                            UploaderKind::Sftp => {
                                t.insert("host".into(), Value::String("h".into()));
                                t.insert("username".into(), Value::String("me".into()));
                                t.insert("password".into(), Value::String("keyring:p".into()));
                            }
                            UploaderKind::Ftp => {
                                t.insert("host".into(), Value::String("h".into()));
                            }
                            UploaderKind::Local | UploaderKind::Immich => {}
                        }
                        if let Err(e) = check("c", &t, &dir()) {
                            panic!("{kind:?}.{} = {o}: {e}", spec.key);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn immich_secrets_take_a_pasted_link_and_refuse_the_wrong_form() {
        let k = UploaderKind::Immich;
        assert_eq!(secret_value(k, "share_key", " abc ").unwrap(), "abc");
        assert_eq!(secret_value(k, "share_key", "https://h/share/abc/photos/x").unwrap(), "abc");
        assert_eq!(
            secret_value(k, "share_slug", "https://h/s/family%20trip").unwrap(),
            "family trip"
        );
        let e = secret_value(k, "share_key", "https://h/s/secretslug").unwrap_err();
        assert!(e.contains("Share slug") && !e.contains("secretslug"), "{e}");
        let e = secret_value(k, "share_slug", "https://h/share/secretkey").unwrap_err();
        assert!(e.contains("Share key") && !e.contains("secretkey"), "{e}");
        let e = secret_value(k, "share_key", "h/share/secretkey").unwrap_err();
        assert!(e.contains("/share/") && !e.contains("secretkey"), "{e}");
        let e = secret_value(k, "share_key", "https://h/albums/secretkey").unwrap_err();
        assert!(!e.contains("secretkey"), "{e}");
        // Other secrets are stored as typed.
        assert_eq!(secret_value(UploaderKind::S3, "secret_access_key", " a/b ").unwrap(), " a/b ");
    }

    #[test]
    fn text_helpers_keep_unknown_keys_and_drop_empty_values() {
        let mut t = table("type='http'\nurl='https://a'\ncustom_future_key = 5\n");
        set_text(&mut t, "method", "post");
        set_text(&mut t, "field", "");
        set_required_text(&mut t, "url", "");
        assert_eq!(get_text(&t, "method"), "post");
        assert!(t.get("field").is_none());
        assert_eq!(t.get("url").and_then(Value::as_str), Some(""), "required keys stay visible");
        assert_eq!(t.get("custom_future_key").and_then(Value::as_integer), Some(5));
        set_text(&mut t, "method", "");
        assert!(t.get("method").is_none());
    }

    #[test]
    fn bools_and_ports_round_trip() {
        let mut t = Table::new();
        assert!(get_bool(&t, "passive", true));
        set_bool(&mut t, "passive", false, true);
        assert_eq!(t.get("passive").and_then(Value::as_bool), Some(false));
        set_bool(&mut t, "passive", true, true);
        assert!(t.get("passive").is_none(), "the default is not written");
        set_port(&mut t, "port", "22a2");
        assert_eq!(t.get("port").and_then(Value::as_integer), Some(222));
        assert_eq!(get_port(&t, "port"), "222");
        set_port(&mut t, "port", "");
        assert!(t.get("port").is_none());
        set_port(&mut t, "port", "9999999");
        assert_eq!(get_port(&t, "port"), "99999", "at most five digits");
        let mut t = new_table(UploaderKind::Sftp);
        t.insert("username".into(), Value::String("me".into()));
        t.insert("password".into(), Value::String("keyring:p".into()));
        t.insert("host".into(), Value::String("h".into()));
        set_port(&mut t, "port", "99999");
        let e = check("s", &t, &dir()).unwrap_err();
        assert!(e.contains("99999"), "the builder names the bad port: {e}");
    }

    #[test]
    fn only_an_untrusted_sftp_key_is_offered_for_trust() {
        let fp = "SHA256:nThbg6kXUpJWGl7E1IGOCspRomTxdCARLviKw6E5SY8";
        let untrusted = upload::remote::untrusted_host_key_message("h", 22, "ssh-ed25519", fp);
        let changed = upload::remote::host_key_mismatch_message("h", 22, "ssh-ed25519", fp, fp);
        assert_eq!(host_key_to_trust(Some(UploaderKind::Sftp), &untrusted).as_deref(), Some(fp));
        assert_eq!(host_key_to_trust(Some(UploaderKind::Sftp), &changed), None);
        assert_eq!(host_key_to_trust(Some(UploaderKind::Ftp), &untrusted), None);
        let mut t = new_table(UploaderKind::Sftp);
        trust_host_key(&mut t, fp);
        assert_eq!(get_text(&t, "host_key"), fp);
    }

    #[test]
    fn maps_round_trip() {
        let mut t = Table::new();
        set_map(
            &mut t,
            "headers",
            &[
                ("X-A".into(), "1".into()),
                ("  ".into(), "dropped".into()),
                ("X-B".into(), "2".into()),
            ],
        );
        assert_eq!(
            get_map(&t, "headers"),
            [("X-A".to_owned(), "1".to_owned()), ("X-B".into(), "2".into())]
        );
        set_map(&mut t, "headers", &[]);
        assert!(t.get("headers").is_none());
        assert!(get_map(&t, "nothing").is_empty());
    }

    #[test]
    fn secret_references_and_plain_text_are_told_apart() {
        let t = table(
            "type='s3'\nbucket='b'\naccess_key_id='keyring:my-key'\nsecret_access_key='oops-plain'\n",
        );
        assert_eq!(secret_refs(UploaderKind::S3, &t), [("access_key_id", "my-key".to_owned())]);
        assert_eq!(has_plaintext_secret(UploaderKind::S3, &t), ["secret_access_key"]);
        assert!(has_plaintext_secret(UploaderKind::Local, &Table::new()).is_empty());
    }

    #[test]
    fn names_are_checked_like_the_validator_does() {
        let taken = vec!["imgur".to_owned()];
        assert!(name_problem("", &taken).is_some());
        assert!(name_problem("has space", &taken).unwrap().contains("no spaces"));
        assert!(name_problem("imgur", &taken).unwrap().contains("already"));
        assert!(name_problem("my-s3.2", &taken).is_none());
        assert_eq!(free_name("imgur", &taken), "imgur-2");
        assert_eq!(free_name("New Thing!", &taken), "New-Thing");
        assert_eq!(free_name("s3", &[]), "s3");
    }

    #[test]
    fn plaintext_secrets_are_refused_by_the_core_validator_for_every_secret_field() {
        for kind in UploaderKind::ALL {
            for spec in fields(kind).iter().filter(|s| s.kind == Secret) {
                let mut t = new_table(kind);
                t.insert(spec.key.into(), Value::String("plain-text-value".into()));
                let mut s = workflows::settings::Settings::default();
                s.uploaders.insert("u".into(), t);
                let bad = s.validate().into_iter().any(|i| {
                    i.severity == workflows::settings::Severity::Error && i.path.ends_with(spec.key)
                });
                assert!(bad, "{kind:?}.{} would be written in plain text", spec.key);
            }
        }
    }
}
