//! Proxy configuration shared by every HTTP client the app builds (uploads, Kielbox Cloud,
//! updates).
//!
//! * [`ProxyMode::System`] (the default) is reqwest's own behaviour: `HTTP(S)_PROXY` /
//!   `ALL_PROXY` with `NO_PROXY`, and on Windows the system (WinINet) proxy settings.
//! * [`ProxyMode::None`] connects directly, ignoring all of that.
//! * [`ProxyMode::Manual`] sends everything through one proxy: `http://`, `https://`,
//!   `socks5://` or `socks5h://` (DNS resolved by the proxy). Optional Basic credentials:
//!   the user name is plain configuration, the password is only ever a `keyring:<name>`
//!   reference resolved through the [`SecretStore`] when a client is built.
//!
//! NTLM/Negotiate proxy authentication is not supported.

use serde::{Deserialize, Serialize};

use crate::error::UploadError;
use crate::secrets::SecretStore;

/// Prefix of a secret reference (same convention as uploader settings).
pub const KEYRING_PREFIX: &str = "keyring:";

/// URL schemes accepted for [`ProxyMode::Manual`].
pub const PROXY_SCHEMES: &[&str] = &["http", "https", "socks5", "socks5h"];

/// How HTTP clients find their proxy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// Environment variables and the operating system's proxy settings.
    #[default]
    System,
    /// Always connect directly.
    None,
    /// Use [`ProxyConfig::url`].
    Manual,
}

/// The user's proxy settings. Serialised as part of the app's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyConfig {
    /// Which proxy to use.
    pub mode: ProxyMode,
    /// Manual proxy, e.g. `http://proxy.corp:3128` or `socks5h://127.0.0.1:1080`.
    pub url: String,
    /// Basic authentication user name; empty for none.
    pub username: String,
    /// `keyring:<name>` reference to the password; empty for none. Never the password itself.
    pub password: String,
    /// Hosts that bypass the manual proxy, in `NO_PROXY` syntax
    /// (`localhost,.corp.example,10.0.0.0/8`).
    pub bypass: String,
}

impl ProxyConfig {
    /// The key of the password in the secret store, if one is referenced.
    pub fn password_key(&self) -> Option<&str> {
        self.password.strip_prefix(KEYRING_PREFIX).map(str::trim).filter(|k| !k.is_empty())
    }

    /// Why this configuration cannot work, for settings validation. Only the manual mode has
    /// anything to check.
    pub fn validate(&self) -> Result<(), String> {
        if self.mode != ProxyMode::Manual {
            return Ok(());
        }
        let raw = self.url.trim();
        if raw.is_empty() {
            return Err("enter the proxy address, for example http://proxy.example:3128".into());
        }
        let url = url::Url::parse(raw).map_err(|_| {
            format!("{raw:?} is not a valid proxy URL; write it as scheme://host:port, for example http://proxy.example:3128")
        })?;
        if !PROXY_SCHEMES.contains(&url.scheme()) {
            return Err(format!(
                "proxy scheme {:?} is not supported; use one of {}",
                url.scheme(),
                PROXY_SCHEMES.join(", ")
            ));
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err("the proxy URL has no host".into());
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(
                "do not put credentials in the proxy URL; use the user name and password fields"
                    .into(),
            );
        }
        if !self.password.is_empty() && self.password_key().is_none() {
            return Err(format!(
                "the proxy password must be a {KEYRING_PREFIX}<name> reference to the credential store, never the password itself"
            ));
        }
        if self.password_key().is_some() && self.username.trim().is_empty() {
            return Err("a proxy password needs a user name".into());
        }
        Ok(())
    }

    /// Validates and looks up the password. `secrets` is only consulted when a password is
    /// referenced; a missing secret is an error rather than a silent unauthenticated proxy.
    pub fn resolve(&self, secrets: Option<&dyn SecretStore>) -> Result<ResolvedProxy, UploadError> {
        self.validate().map_err(|m| UploadError::config(format!("proxy: {m}")))?;
        let password = match (self.mode, self.password_key()) {
            (ProxyMode::Manual, Some(key)) => {
                let store = secrets.ok_or_else(|| {
                    UploadError::config("proxy: no credential store is available for the password")
                })?;
                let value = store
                    .get(key)
                    .map_err(|e| UploadError::config(format!("proxy: cannot read the password: {e}")))?
                    .ok_or_else(|| {
                        UploadError::config(format!(
                            "proxy: the password {KEYRING_PREFIX}{key} is not in the credential store"
                        ))
                    })?;
                Some(value)
            }
            _ => None,
        };
        Ok(ResolvedProxy { config: self.clone(), password })
    }
}

/// A validated [`ProxyConfig`] with its password looked up, ready to configure clients.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ResolvedProxy {
    config: ProxyConfig,
    password: Option<String>,
}

impl std::fmt::Debug for ResolvedProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProxy")
            .field("mode", &self.config.mode)
            .field("url", &self.config.url)
            .field("username", &self.config.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

impl ResolvedProxy {
    /// The system proxy (reqwest's default).
    pub fn system() -> Self {
        Self::default()
    }

    /// Connect directly.
    pub fn direct() -> Self {
        Self { config: ProxyConfig { mode: ProxyMode::None, ..ProxyConfig::default() }, password: None }
    }

    /// The mode.
    pub fn mode(&self) -> ProxyMode {
        self.config.mode
    }

    /// Configures `builder`. [`ProxyMode::System`] leaves it untouched.
    pub fn apply(&self, builder: reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, UploadError> {
        match self.config.mode {
            ProxyMode::System => Ok(builder),
            ProxyMode::None => Ok(builder.no_proxy()),
            ProxyMode::Manual => {
                let mut proxy = reqwest::Proxy::all(self.config.url.trim())
                    .map_err(|e| UploadError::config(format!("proxy: {e}")))?;
                let user = self.config.username.trim();
                if !user.is_empty() {
                    proxy = proxy.basic_auth(user, self.password.as_deref().unwrap_or_default());
                }
                let bypass = self.config.bypass.trim();
                if !bypass.is_empty() {
                    proxy = proxy.no_proxy(reqwest::NoProxy::from_string(bypass));
                }
                // `proxy()` also turns off the system proxy lookup.
                Ok(builder.proxy(proxy))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::InMemorySecretStore;

    fn manual(url: &str) -> ProxyConfig {
        ProxyConfig { mode: ProxyMode::Manual, url: url.into(), ..ProxyConfig::default() }
    }

    #[test]
    fn system_and_none_need_nothing() {
        assert_eq!(ProxyConfig::default().mode, ProxyMode::System);
        assert!(ProxyConfig::default().validate().is_ok());
        let off = ProxyConfig { mode: ProxyMode::None, url: "garbage".into(), ..Default::default() };
        assert!(off.validate().is_ok(), "the URL only matters in manual mode");
    }

    #[test]
    fn manual_urls_are_checked() {
        for ok in ["http://p:3128", "https://p.example", "socks5://127.0.0.1:1080", "socks5h://p:1"] {
            assert!(manual(ok).validate().is_ok(), "{ok}");
        }
        for (bad, why) in [
            ("", "enter the proxy address"),
            ("proxy:3128", "not supported"),
            ("ftp://p", "not supported"),
            ("socks4://p:1", "not supported"),
            ("http://user:pw@p:1", "credentials"),
            ("not a url", "not a valid proxy URL"),
        ] {
            let e = manual(bad).validate().unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
    }

    #[test]
    fn passwords_must_be_keyring_references() {
        let mut c = manual("http://p:1");
        c.username = "me".into();
        c.password = "hunter2".into();
        assert!(c.validate().unwrap_err().contains("keyring:"));
        c.password = "keyring:proxy".into();
        assert!(c.validate().is_ok());
        c.username.clear();
        assert!(c.validate().unwrap_err().contains("user name"));
    }

    #[test]
    fn resolve_reads_the_password_from_the_store() {
        let store = InMemorySecretStore::default();
        store.set("proxy", "s3cret").unwrap();
        let c = ProxyConfig {
            username: "me".into(),
            password: "keyring:proxy".into(),
            ..manual("http://p:1")
        };
        let r = c.resolve(Some(&store)).unwrap();
        assert_eq!(r.password.as_deref(), Some("s3cret"));
        assert!(!format!("{r:?}").contains("s3cret"), "Debug redacts the password");
        store.delete("proxy").unwrap();
        assert!(c.resolve(Some(&store)).unwrap_err().to_string().contains("not in the credential store"));
        assert!(c.resolve(None).is_err());
        assert!(manual("ftp://p").resolve(None).is_err());
    }

    #[test]
    fn every_mode_builds_a_client() {
        for c in [
            ProxyConfig::default(),
            ProxyConfig { mode: ProxyMode::None, ..Default::default() },
            ProxyConfig { bypass: "localhost,.corp".into(), ..manual("http://p:3128") },
            manual("socks5h://127.0.0.1:1080"),
        ] {
            let r = c.resolve(None).unwrap();
            r.apply(crate::http::client_builder().unwrap()).unwrap().build().unwrap();
        }
    }

    #[test]
    fn serde_defaults_and_names() {
        let c: ProxyConfig = serde_json::from_str(r#"{"mode":"manual","url":"http://p:1"}"#).unwrap();
        assert_eq!(c.mode, ProxyMode::Manual);
        assert!(c.username.is_empty());
        let c: ProxyConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c, ProxyConfig::default());
    }
}
