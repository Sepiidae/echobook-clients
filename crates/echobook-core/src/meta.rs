//! `GET /api/v1/meta`: what a client checks before it talks to a server.

use serde::Deserialize;

use crate::SUPPORTED_API;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ApiRange {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct MinClient {
    pub web: String,
    pub desktop: String,
    pub mobile: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ServerMeta {
    pub version: String,
    pub api: ApiRange,
    pub min_client: MinClient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Desktop,
    Mobile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    Ok,
    /// The server no longer serves our API version.
    ApiUnsupported,
    /// The server requires a newer client. Progress sync must stop until the user updates,
    /// so an old client can't overwrite newer data.
    ClientTooOld {
        required: String,
    },
    /// The server is older than this app can talk to (another kind of server, such as an old
    /// Audiobookshelf). Nothing is synced with it.
    ServerTooOld {
        server: &'static str,
        found: String,
        minimum: String,
    },
}

impl ServerMeta {
    pub fn compatibility(&self, platform: Platform, client_version: &str) -> Compatibility {
        if !(self.api.min..=self.api.max).contains(&SUPPORTED_API) {
            return Compatibility::ApiUnsupported;
        }
        let required = match platform {
            Platform::Desktop => &self.min_client.desktop,
            Platform::Mobile => &self.min_client.mobile,
        };
        if parse_version(client_version) < parse_version(required) {
            return Compatibility::ClientTooOld {
                required: required.clone(),
            };
        }
        Compatibility::Ok
    }
}

/// Whether dotted version `found` is at least `minimum` ("2.26.0" ≥ "2.9.1"). A leading `v` and
/// anything after `-` or `+` are ignored.
pub fn version_at_least(found: &str, minimum: &str) -> bool {
    parse_version(found.trim().trim_start_matches('v')) >= parse_version(minimum)
}

pub(crate) fn parse_version(v: &str) -> Vec<u64> {
    v.split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(min: u32, max: u32, desktop: &str) -> ServerMeta {
        serde_json::from_value(serde_json::json!({
            "version": "1.0.0",
            "api": {"min": min, "max": max},
            "min_client": {"web": "0.1.0", "desktop": desktop, "mobile": "0.1.0"}
        }))
        .unwrap()
    }

    #[test]
    fn compatible() {
        assert_eq!(
            meta(1, 1, "0.1.0").compatibility(Platform::Desktop, "0.1.0"),
            Compatibility::Ok
        );
    }

    #[test]
    fn api_dropped() {
        assert_eq!(
            meta(2, 2, "0.1.0").compatibility(Platform::Desktop, "0.1.0"),
            Compatibility::ApiUnsupported
        );
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(version_at_least("3.0.1", "2.26.0"));
        assert!(version_at_least("v2.26.0", "2.26.0"));
        assert!(!version_at_least("2.9.0", "2.26.0"));
        assert!(!version_at_least("", "2.26.0"));
    }

    #[test]
    fn client_too_old() {
        assert_eq!(
            meta(1, 1, "0.10.0").compatibility(Platform::Desktop, "0.9.5"),
            Compatibility::ClientTooOld {
                required: "0.10.0".into()
            }
        );
    }
}
