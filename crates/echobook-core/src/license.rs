//! Licence keys for GitHub Sponsors.
//!
//! A key turns on supporter features for **one email address** (the sponsor's, which must match
//! the email on their EchoBook account). It is an Ed25519 signature over:
//!
//! ```text
//! "echobook-license-v1\0" ‖ normalised email ‖ "\0" ‖ mask (u128 LE) ‖ expires (u32 LE)
//! ```
//!
//! - `mask` is a 128-bit number. Bit *n* turns on the feature whose [`Feature::bit`] is *n*.
//!   Unknown bits are ignored, so new features can be granted to keys issued before they existed.
//! - `expires` is the last valid day in days since 1970-01-01 (UTC); `0` means it never expires.
//!
//! The email is *not* stored in the key. The app supplies the signed-in account's email when it
//! checks the key. Another email gives a different message, so the signature fails, which means a
//! key only works on its own account. It also keeps keys short and keeps emails out of them.
//!
//! Key text: `EB1-` + base32 (RFC 4648, no padding) of
//! `version (1) ‖ mask (16) ‖ expires (4) ‖ signature (64)`, in groups of 8. Dashes, spaces,
//! line breaks and letter case are ignored when reading one.
//!
//! EchoBook is MIT licensed, so this is a nudge toward sponsoring, not copy protection.
//!
//! [`Feature::bit`]: crate::features::Feature::bit

use data_encoding::BASE32_NOPAD;
use ed25519_dalek::{Signature, VerifyingKey};

use crate::date;

pub const PREFIX: &str = "EB1";
const VERSION: u8 = 1;
const DOMAIN: &[u8] = b"echobook-license-v1\0";
const BODY_LEN: usize = 1 + 16 + 4;
const KEY_LEN: usize = BODY_LEN + 64;

/// The public half of the project's licence signing key (created 2027-01-01 with
/// `echobook-license keygen`). Hex: 2e0b3c724820d9491fd88bc14f69f203c25a9851974665734797f32833680df0
///
/// The secret half is kept by the maintainer and in the `licensing` environment secret
/// `ECHOBOOK_LICENSE_SIGNING_KEY` of this repository. It never goes in the code.
pub const PUBLIC_KEY: [u8; 32] = [
    0x2e, 0x0b, 0x3c, 0x72, 0x48, 0x20, 0xd9, 0x49, 0x1f, 0xd8, 0x8b, 0xc1, 0x4f, 0x69, 0xf2, 0x03,
    0xc2, 0x5a, 0x98, 0x51, 0x97, 0x46, 0x65, 0x73, 0x47, 0x97, 0xf3, 0x28, 0x33, 0x68, 0x0d, 0xf0,
];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LicenseError {
    #[error("this doesn't look like an EchoBook licence key")]
    Malformed,
    #[error("this licence key needs a newer version of EchoBook")]
    UnsupportedVersion,
    #[error("this licence key isn't valid for {email}")]
    NotForThisAccount { email: String },
    #[error("this licence key expired on {on}")]
    Expired { on: String },
}

/// A licence key that has been read, but not yet checked against an email address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct License {
    pub mask: u128,
    /// Last valid day (days since the epoch), or `None` for a key that never expires.
    pub expires: Option<u32>,
    signature: [u8; 64],
}

/// Trim and lower-case an email address, as both issuing and checking do.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}

fn message(email: &str, mask: u128, expires: Option<u32>) -> Vec<u8> {
    let email = normalize_email(email);
    let mut m = Vec::with_capacity(DOMAIN.len() + email.len() + 1 + 20);
    m.extend_from_slice(DOMAIN);
    m.extend_from_slice(email.as_bytes());
    m.push(0);
    m.extend_from_slice(&mask.to_le_bytes());
    m.extend_from_slice(&expires.unwrap_or(0).to_le_bytes());
    m
}

impl License {
    /// Read a key as the user pasted it.
    pub fn parse(text: &str) -> Result<Self, LicenseError> {
        let cleaned: String = text
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect::<String>()
            .to_ascii_uppercase();
        let body = cleaned
            .strip_prefix(PREFIX)
            .ok_or(LicenseError::Malformed)?;
        let bytes = BASE32_NOPAD
            .decode(body.as_bytes())
            .map_err(|_| LicenseError::Malformed)?;
        match bytes.first() {
            None | Some(0) => return Err(LicenseError::Malformed),
            Some(&v) if v > VERSION => return Err(LicenseError::UnsupportedVersion),
            Some(_) if bytes.len() != KEY_LEN => return Err(LicenseError::Malformed),
            Some(_) => {}
        }
        let mask = u128::from_le_bytes(bytes[1..17].try_into().expect("16 bytes"));
        let expires = u32::from_le_bytes(bytes[17..21].try_into().expect("4 bytes"));
        let signature = bytes[BODY_LEN..].try_into().expect("64 bytes");
        Ok(Self {
            mask,
            expires: (expires != 0).then_some(expires),
            signature,
        })
    }

    /// Check the key for `email` against `public_key` on day `today`.
    pub fn verify(
        &self,
        email: &str,
        public_key: &[u8; 32],
        today: u32,
    ) -> Result<(), LicenseError> {
        let not_ours = || LicenseError::NotForThisAccount {
            email: normalize_email(email),
        };
        let key = VerifyingKey::from_bytes(public_key).map_err(|_| not_ours())?;
        key.verify_strict(
            &message(email, self.mask, self.expires),
            &Signature::from_bytes(&self.signature),
        )
        .map_err(|_| not_ours())?;
        match self.expires {
            Some(last_day) if today > last_day => Err(LicenseError::Expired {
                on: date::format_ymd(last_day),
            }),
            _ => Ok(()),
        }
    }

    /// The key as text to send to the sponsor.
    pub fn to_key_string(&self) -> String {
        let mut bytes = Vec::with_capacity(KEY_LEN);
        bytes.push(VERSION);
        bytes.extend_from_slice(&self.mask.to_le_bytes());
        bytes.extend_from_slice(&self.expires.unwrap_or(0).to_le_bytes());
        bytes.extend_from_slice(&self.signature);
        let encoded = BASE32_NOPAD.encode(&bytes);
        let groups: Vec<&str> = encoded
            .as_bytes()
            .chunks(8)
            .map(|c| std::str::from_utf8(c).expect("base32 is ASCII"))
            .collect();
        format!("{PREFIX}-{}", groups.join("-"))
    }

    /// Sign a new key. Only the maintainer's `echobook-license` tool uses this.
    #[cfg(any(feature = "issuer", test))]
    pub fn issue(secret_key: &[u8; 32], email: &str, mask: u128, expires: Option<u32>) -> Self {
        use ed25519_dalek::{Signer, SigningKey};
        let signature = SigningKey::from_bytes(secret_key).sign(&message(email, mask, expires));
        Self {
            mask,
            expires,
            signature: signature.to_bytes(),
        }
    }
}

/// The public key for a secret key, for `echobook-license keygen`.
#[cfg(any(feature = "issuer", test))]
pub fn public_key_for(secret_key: &[u8; 32]) -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(secret_key)
        .verifying_key()
        .to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: [u8; 32] = [7; 32];

    fn public() -> [u8; 32] {
        public_key_for(&SECRET)
    }

    #[test]
    fn round_trip_through_text() {
        let key = License::issue(&SECRET, "Sponsor@Example.com", 0b1011, Some(20_900));
        let text = key.to_key_string();
        assert!(text.starts_with("EB1-"));
        let pasted = format!("  {}\n", text.to_lowercase().replace('-', " - "));
        let parsed = License::parse(&pasted).unwrap();
        assert_eq!(parsed, key);
        assert_eq!(
            parsed.verify(" sponsor@example.COM ", &public(), 20_900),
            Ok(())
        );
    }

    #[test]
    fn other_email_rejected() {
        let key = License::issue(&SECRET, "a@example.com", 1, None);
        assert_eq!(
            key.verify("b@example.com", &public(), 0),
            Err(LicenseError::NotForThisAccount {
                email: "b@example.com".into()
            })
        );
    }

    #[test]
    fn tampered_mask_rejected() {
        let mut key = License::issue(&SECRET, "a@example.com", 1, None);
        key.mask = u128::MAX;
        assert!(key.verify("a@example.com", &public(), 0).is_err());
    }

    #[test]
    fn forged_key_rejected() {
        let key = License::issue(&[9; 32], "a@example.com", u128::MAX, None);
        assert!(key.verify("a@example.com", &public(), 0).is_err());
    }

    #[test]
    fn expiry_is_inclusive() {
        let key = License::issue(&SECRET, "a@example.com", 1, Some(100));
        assert_eq!(key.verify("a@example.com", &public(), 100), Ok(()));
        assert_eq!(
            key.verify("a@example.com", &public(), 101),
            Err(LicenseError::Expired {
                on: "1970-04-11".into()
            })
        );
    }

    #[test]
    fn test_keys_do_not_verify_against_the_real_public_key() {
        let key = License::issue(&SECRET, "a@example.com", 1, None);
        assert!(key.verify("a@example.com", &PUBLIC_KEY, 0).is_err());
    }

    #[test]
    fn garbage_rejected() {
        assert_eq!(License::parse("hello"), Err(LicenseError::Malformed));
        assert_eq!(License::parse("EB1-"), Err(LicenseError::Malformed));
        assert_eq!(License::parse("EB1-AAAA"), Err(LicenseError::Malformed));
        let v2 = BASE32_NOPAD.encode(&[2u8; KEY_LEN]);
        assert_eq!(
            License::parse(&format!("EB1-{v2}")),
            Err(LicenseError::UnsupportedVersion)
        );
    }
}
