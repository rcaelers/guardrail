use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

pub const ENTITLEMENT_INVITATION_CREATE: &str = "invitation-create";

/// Read crash data through the token API, with the report redacted: stack
/// frames, modules, threads and build metadata, but no `guid`, handles or
/// reporter-submitted text.
pub const ENTITLEMENT_CRASH_READ: &str = "crash-read";
/// Read the report unredacted. Separate from `crash-read` so widening what an
/// integration sees is a deliberate grant rather than a code change.
pub const ENTITLEMENT_CRASH_READ_FULL: &str = "crash-read-full";
/// Add notes and set the triage status of a crash group.
pub const ENTITLEMENT_CRASH_ANNOTATE: &str = "crash-annotate";
/// Merge one crash group into another.
pub const ENTITLEMENT_CRASH_MERGE: &str = "crash-merge";

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ApiToken {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub description: String,
    pub token_id: Uuid,
    pub token_hash: String,
    #[serde(default)]
    pub product_id: Option<String>,
    #[serde(default)]
    pub user_id: Option<String>,
    pub entitlements: Vec<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub is_active: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct NewApiToken {
    pub description: String,
    pub token_id: Uuid,
    pub token_hash: String,
    pub product_id: Option<String>,
    pub user_id: Option<String>,
    pub entitlements: Vec<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
    pub is_active: bool,
}

impl ApiToken {
    pub fn has_entitlement(&self, required_entitlement: &str) -> bool {
        tracing::info!(
            "Checking entitlement for token {} {:?} : {}",
            self.id,
            self.entitlements,
            required_entitlement,
        );
        if !self
            .entitlements
            .contains(&required_entitlement.to_string())
        {
            return false;
        }

        tracing::info!("Token {} has required entitlement: {:?}", self.id, required_entitlement,);
        true
    }

    pub fn is_valid(&self) -> bool {
        if !self.is_active {
            return false;
        }

        if let Some(expires_at) = self.expires_at {
            let now = OffsetDateTime::now_utc();
            if expires_at < now {
                return false;
            }
        }

        tracing::info!("Token {} is valid with entitlements: {:?}", self.id, self.entitlements,);

        true
    }
}
