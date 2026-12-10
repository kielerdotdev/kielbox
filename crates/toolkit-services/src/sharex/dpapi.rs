//! Secrets `ShareX` stored encrypted with DPAPI.
//!
//! When `ShareX` encrypts a secret in its settings, the string is `$DPAPIEncrypted$` followed by
//! the base64 of a DPAPI blob protected for the current Windows user. Only that user, on that
//! machine (or a domain-roaming profile), can decrypt it, so the importer decrypts with
//! `CryptUnprotectData` on Windows and elsewhere leaves the value empty and reports it.

/// The marker in front of an encrypted value.
pub const PREFIX: &str = "$DPAPIEncrypted$";

/// Decrypts a DPAPI blob. Tests substitute a fake.
pub trait Unprotect {
    /// Returns the plain bytes, or why they cannot be recovered.
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, String>;
}

/// The real DPAPI on Windows; an explanatory error elsewhere.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDpapi;

impl Unprotect for SystemDpapi {
    fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
        imp::unprotect(blob)
    }
}

/// Decrypts `value` if it carries the DPAPI marker. `Ok(None)` means it was not encrypted.
pub fn decrypt(value: &str, dpapi: &dyn Unprotect) -> Result<Option<String>, String> {
    let Some(b64) = value.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    let blob = base64_decode(b64.trim()).ok_or("the encrypted value is not valid base64")?;
    let plain = dpapi.unprotect(&blob)?;
    String::from_utf8(plain)
        .map(Some)
        .map_err(|_| "the decrypted value is not UTF-8 text".to_owned())
}

/// Standard base64 (with or without padding).
pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let data = bytes
        .strip_suffix(b"==")
        .or_else(|| bytes.strip_suffix(b"="))
        .unwrap_or(&bytes);
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    for chunk in data.chunks(4) {
        let mut acc = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= val(c)? << (18 - 6 * i);
        }
        let n = chunk.len() - 1;
        for i in 0..n {
            out.push(u8::try_from((acc >> (16 - 8 * i)) & 0xFF).ok()?);
        }
    }
    Some(out)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use windows::Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
        },
    };

    pub(super) fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(blob.len()).map_err(|_| "the encrypted value is too large")?,
            pbData: blob.as_ptr().cast_mut(),
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: `input` points at `blob`, which outlives the call and is only read. On
        // success DPAPI allocates `output.pbData` with LocalAlloc; it is copied and freed
        // exactly once below.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| format!("Windows could not decrypt it for this user: {e}"))?;
            let plain = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            LocalFree(Some(HLOCAL(output.pbData.cast())));
            Ok(plain)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn unprotect(_blob: &[u8]) -> Result<Vec<u8>, String> {
        Err("it is encrypted with Windows DPAPI, which can only be decrypted by the same Windows user; run the import on that Windows account".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Reverse;
    impl Unprotect for Reverse {
        fn unprotect(&self, blob: &[u8]) -> Result<Vec<u8>, String> {
            Ok(blob.iter().rev().copied().collect())
        }
    }

    #[test]
    fn base64_round_trips() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert!(base64_decode("a$==").is_none());
    }

    #[test]
    fn decrypts_only_marked_values() {
        assert_eq!(decrypt("plain", &Reverse).unwrap(), None);
        // "olleh" reversed is "hello".
        assert_eq!(
            decrypt("$DPAPIEncrypted$b2xsZWg=", &Reverse)
                .unwrap()
                .as_deref(),
            Some("hello")
        );
        assert!(decrypt("$DPAPIEncrypted$!!", &Reverse).is_err());
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_explains() {
        let e = decrypt("$DPAPIEncrypted$aGk=", &SystemDpapi).unwrap_err();
        assert!(e.contains("DPAPI"), "{e}");
    }
}
