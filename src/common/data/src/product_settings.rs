use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct EmailSettings {
    pub invite_subject: Option<String>,
    pub invite_html_template: Option<String>,
    pub invite_text_template: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct ProcessorSettings {
    pub skip_patterns: Option<Vec<String>>,
    pub end_patterns: Option<Vec<String>>,
    pub delimiter: Option<String>,
    pub maximum_frame_count: Option<u64>,
    pub skip_untrusted_frames: Option<bool>,
    pub fold_module_case: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct MinidumpSettings {
    pub mandatory_annotations: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ProductSettings {
    pub id: String,
    pub product_id: String,
    pub email: EmailSettings,
    #[serde(default)]
    pub processor: ProcessorSettings,
    #[serde(default)]
    pub minidump: MinidumpSettings,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl Default for ProductSettings {
    fn default() -> Self {
        Self {
            id: String::new(),
            product_id: String::new(),
            email: EmailSettings::default(),
            processor: ProcessorSettings::default(),
            minidump: MinidumpSettings::default(),
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }
}
