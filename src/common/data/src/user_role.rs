use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::invitation::Role;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserRole {
    pub id: String,
    pub sub: String,
    pub roles: Vec<Role>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewUserRole {
    pub sub: String,
    pub roles: Vec<Role>,
}
