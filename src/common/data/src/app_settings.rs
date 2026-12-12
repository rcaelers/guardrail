use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct AppEmailSettings {
    pub recovery_subject: Option<String>,
    pub recovery_html_template: Option<String>,
    pub recovery_text_template: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct AppSettings {
    pub id: String,
    pub email: AppEmailSettings,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            id: String::new(),
            email: AppEmailSettings::default(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }
}
