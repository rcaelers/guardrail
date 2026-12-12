use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum InvitationStatus {
    Active,
    Exhausted,
    Expired,
    Revoked,
}

/// One product/role pair carried on an invitation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvitationGrant {
    pub product_id: String,
    /// One of "readonly" | "readwrite" | "maintainer"
    pub role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invitation {
    pub id: String,
    pub code: String,
    pub created_by: String,
    pub email_to: Option<String>,
    pub accepted_username: Option<String>,
    pub accepted_email: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<u32>,
    pub use_count: u32,
    pub is_admin: bool,
    pub grants: Vec<InvitationGrant>,
    pub status: InvitationStatus,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewInvitation {
    pub created_by: String,
    pub email_to: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<u32>,
    pub is_admin: bool,
    pub grants: Vec<InvitationGrant>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInvitation {
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub max_uses: Option<u32>,
    pub is_admin: bool,
    pub grants: Vec<InvitationGrant>,
}
