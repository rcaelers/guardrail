use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Crash {
    pub id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub minidump: Option<uuid::Uuid>,
    pub report: Option<serde_json::Value>,
    pub fingerprint: Option<String>,
    pub group_id: Option<String>,
    pub product_id: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct NewCrash {
    pub id: Option<String>,
    pub minidump: Option<uuid::Uuid>,
    pub report: Option<serde_json::Value>,
    pub fingerprint: Option<String>,
    pub group_id: Option<String>,
    pub product_id: String,
}
