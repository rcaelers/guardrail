use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Annotation {
    pub id: String,
    pub key: String,
    pub source: String,
    pub value: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub crash_id: String,
    pub product_id: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct NewAnnotation {
    pub key: String,
    pub source: String,
    pub value: String,
    pub crash_id: String,
    pub product_id: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub enum AnnotationSource {
    Submission,
    Script,
    User,
}

impl AnnotationSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            AnnotationSource::Submission => "submission",
            AnnotationSource::Script => "script",
            AnnotationSource::User => "user",
        }
    }
}

impl TryFrom<&str> for AnnotationSource {
    type Error = String;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        match s.to_lowercase().as_str() {
            "submission" => Ok(AnnotationSource::Submission),
            "script" => Ok(AnnotationSource::Script),
            "user" => Ok(AnnotationSource::User),
            _ => Err(format!("Invalid annotation source: {s}")),
        }
    }
}
