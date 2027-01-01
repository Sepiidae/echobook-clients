//! Request and response bodies from `echobook-server/openapi/v1.json`. Only what the read-only
//! clients use. Unknown fields are ignored, so additive server changes within v1 don't break us.

use serde::{Deserialize, Serialize};

use crate::secret::Secret;

/// `GET /api/v1/setup`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SetupStatus {
    pub needs_setup: bool,
}

/// `POST /api/v1/auth/login`.
#[derive(Debug, Serialize)]
pub struct LoginRequest<'a> {
    pub username: &'a str,
    pub password: &'a Secret,
    pub device_name: &'a str,
}

/// Either tokens, or `mfa_required` with a ticket for `POST /auth/login/mfa`.
#[derive(Debug, Deserialize)]
pub struct LoginResult {
    #[serde(default)]
    pub mfa_required: bool,
    #[serde(default)]
    pub mfa_token: Option<Secret>,
    #[serde(default)]
    pub tokens: Option<Tokens>,
}

/// `POST /api/v1/auth/login/mfa`.
#[derive(Debug, Serialize)]
pub struct MfaRequest<'a> {
    pub mfa_token: &'a Secret,
    pub code: &'a str,
    pub device_name: &'a str,
}

/// An access token (short-lived) and a refresh token (works once, then rotates).
#[derive(Debug, Clone, Deserialize)]
pub struct Tokens {
    pub access_token: Secret,
    pub refresh_token: Secret,
    /// Seconds until the access token expires.
    pub expires_in: u64,
}

/// `POST /api/v1/auth/refresh` and `/auth/logout`.
#[derive(Debug, Serialize)]
pub struct RefreshRequest<'a> {
    pub refresh_token: &'a Secret,
}

/// `GET /api/v1/me`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UserOut {
    pub id: String,
    pub username: String,
    pub email: Option<String>,
    pub display_name: String,
    pub is_admin: bool,
    pub is_active: bool,
    pub mfa_enabled: bool,
    pub created_at: String,
}

/// One signed-in device, from `GET /api/v1/me/sessions`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SessionOut {
    pub id: String,
    pub device_name: String,
    pub last_refreshed_at: String,
    pub expires_at: String,
}

/// What the signed-in user may do with a repo.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Read,
    Write,
    Manage,
}

impl Permission {
    pub fn label(self) -> &'static str {
        match self {
            Permission::Read => "Can read",
            Permission::Write => "Can add books",
            Permission::Manage => "Manages",
        }
    }
}

/// A repo (a library), from `GET /api/v1/repos` and `/repos/{id}`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RepoOut {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub owner_user_id: Option<String>,
    pub owner_org_id: Option<String>,
    pub my_permission: Permission,
    pub created_at: String,
}

/// FastAPI's error body: `{"detail": "text"}`, or a list of validation errors for 422.
#[derive(Debug, Deserialize)]
pub(crate) struct ErrorBody {
    pub detail: serde_json::Value,
}

impl ErrorBody {
    /// The server's message as one line.
    pub fn message(&self) -> Option<String> {
        match &self.detail {
            serde_json::Value::String(s) if !s.is_empty() => Some(s.clone()),
            serde_json::Value::Array(items) => {
                let msgs: Vec<&str> = items
                    .iter()
                    .filter_map(|i| i.get("msg").and_then(|m| m.as_str()))
                    .collect();
                (!msgs.is_empty()).then(|| msgs.join("; "))
            }
            _ => None,
        }
    }
}
