//! Feature gates. **The only place** in EchoBook where features are gated.
//!
//! EchoBook is MIT licensed, so these gates are a nudge toward supporting the project, not copy
//! protection. An entitlement is a token signed with the project's Ed25519 key, which the server
//! stores on the user's account and hands to each of their devices:
//!
//! ```text
//! base64url(payload JSON) "." base64url(64-byte signature over the payload bytes)
//! payload = {"sub": "<user id>", "features": ["offline_series", ...], "exp": <unix seconds>}
//! ```

use std::collections::BTreeSet;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;

/// Features that need an entitlement. Anything not listed here is free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    /// Download a whole series, and download the next book automatically.
    OfflineSeries,
    /// More than [`FREE_DEVICE_LIMIT`] devices signed in at once.
    UnlimitedDevices,
    /// Desktop app serves its offline cache to TVs over DLNA.
    DlnaCast,
    /// Extra themes.
    Themes,
    /// Listening and reading statistics.
    Stats,
}

pub const FREE_DEVICE_LIMIT: usize = 2;

/// Public half of the project's entitlement signing key.
/// TODO(M9): replace this placeholder with the real key before the first release that gates.
pub const ENTITLEMENT_PUBLIC_KEY: [u8; 32] = [0; 32];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EntitlementError {
    #[error("malformed entitlement")]
    Malformed,
    #[error("entitlement signature is not valid")]
    BadSignature,
    #[error("entitlement has expired")]
    Expired,
}

#[derive(Debug, Deserialize)]
struct Payload {
    sub: String,
    #[serde(default)]
    features: Vec<Feature>,
    exp: u64,
}

/// What the signed-in user is entitled to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entitlements {
    pub user: Option<String>,
    features: BTreeSet<Feature>,
}

impl Entitlements {
    /// The free tier.
    pub fn free() -> Self {
        Self::default()
    }

    /// Check a token against `key` at time `now` (unix seconds).
    pub fn verify(token: &str, key: &[u8; 32], now: u64) -> Result<Self, EntitlementError> {
        let (payload_b64, sig_b64) = token.split_once('.').ok_or(EntitlementError::Malformed)?;
        let payload = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| EntitlementError::Malformed)?;
        let sig: [u8; 64] = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .ok()
            .and_then(|s| s.try_into().ok())
            .ok_or(EntitlementError::Malformed)?;
        let key = VerifyingKey::from_bytes(key).map_err(|_| EntitlementError::BadSignature)?;
        key.verify_strict(&payload, &Signature::from_bytes(&sig))
            .map_err(|_| EntitlementError::BadSignature)?;
        let payload: Payload =
            serde_json::from_slice(&payload).map_err(|_| EntitlementError::Malformed)?;
        if payload.exp <= now {
            return Err(EntitlementError::Expired);
        }
        Ok(Self {
            user: Some(payload.sub),
            features: payload.features.into_iter().collect(),
        })
    }

    pub fn allows(&self, feature: Feature) -> bool {
        self.features.contains(&feature)
    }

    pub fn device_limit(&self) -> Option<usize> {
        (!self.allows(Feature::UnlimitedDevices)).then_some(FREE_DEVICE_LIMIT)
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    const SECRET: [u8; 32] = [7; 32];

    fn token(payload: &str, signer: &SigningKey) -> String {
        let sig = signer.sign(payload.as_bytes());
        format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(payload),
            URL_SAFE_NO_PAD.encode(sig.to_bytes())
        )
    }

    fn public() -> [u8; 32] {
        SigningKey::from_bytes(&SECRET).verifying_key().to_bytes()
    }

    #[test]
    fn free_tier_gates_everything() {
        let free = Entitlements::free();
        assert!(!free.allows(Feature::OfflineSeries));
        assert_eq!(free.device_limit(), Some(FREE_DEVICE_LIMIT));
    }

    #[test]
    fn valid_token_unlocks_listed_features() {
        let t = token(
            r#"{"sub":"u1","features":["offline_series","unlimited_devices"],"exp":2000}"#,
            &SigningKey::from_bytes(&SECRET),
        );
        let e = Entitlements::verify(&t, &public(), 1000).unwrap();
        assert!(e.allows(Feature::OfflineSeries));
        assert!(!e.allows(Feature::DlnaCast));
        assert_eq!(e.device_limit(), None);
    }

    #[test]
    fn expired_token_rejected() {
        let t = token(
            r#"{"sub":"u1","features":[],"exp":10}"#,
            &SigningKey::from_bytes(&SECRET),
        );
        assert_eq!(
            Entitlements::verify(&t, &public(), 11),
            Err(EntitlementError::Expired)
        );
    }

    #[test]
    fn forged_token_rejected() {
        let t = token(
            r#"{"sub":"u1","features":["themes"],"exp":2000}"#,
            &SigningKey::from_bytes(&[9; 32]),
        );
        assert_eq!(
            Entitlements::verify(&t, &public(), 1000),
            Err(EntitlementError::BadSignature)
        );
    }

    #[test]
    fn garbage_rejected() {
        assert_eq!(
            Entitlements::verify("nope", &public(), 0),
            Err(EntitlementError::Malformed)
        );
    }
}
