use time::{Duration, OffsetDateTime};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use surrealdb::types::{RecordId, ToSql};

use crate::settings::Settings;

pub const SURREAL_ACCESS_METHOD: &str = "guardrail_api";

#[derive(Debug, Serialize, Deserialize)]
pub struct JwtClaims {
    pub username: String,
    pub user_id: Option<String>,
    pub is_admin: bool,
    pub sub: String,
    pub iss: String,
    pub aud: String,
    pub exp: i64,
    pub iat: i64,
    pub ac: String,
    pub ns: String,
    pub db: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

fn user_record_id(username: &str, user_id: Option<&str>) -> String {
    let id = user_id.unwrap_or(username);
    let record = if let Some(key) = id.strip_prefix("users:") {
        RecordId::parse_simple(id).unwrap_or_else(|_| RecordId::new("users", key))
    } else {
        RecordId::new("users", id)
    };
    record.to_sql()
}

pub fn make_jwt(
    username: &str,
    user_id: Option<&str>,
    is_admin: bool,
    settings: &Settings,
) -> Result<String, jsonwebtoken::errors::Error> {
    let validity = settings.database.jwk.token_validity_in_minutes;
    let validity = if validity > 0 { validity } else { 60 };
    let now = OffsetDateTime::now_utc();
    let claims = JwtClaims {
        username: username.to_string(),
        user_id: user_id.map(String::from),
        is_admin,
        sub: username.to_string(),
        iss: "guardrail".to_string(),
        aud: "guardrail".to_string(),
        exp: (now + Duration::minutes(validity)).unix_timestamp(),
        iat: now.unix_timestamp(),
        ac: SURREAL_ACCESS_METHOD.to_string(),
        ns: settings.database.namespace.clone(),
        db: settings.database.database.clone(),
        id: Some(user_record_id(username, user_id)),
    };
    let key = EncodingKey::from_ed_pem(settings.database.jwk.private_key.as_bytes())?;
    encode(&Header::new(Algorithm::EdDSA), &claims, &key)
}

pub fn make_anon_jwt(settings: &Settings) -> Result<String, jsonwebtoken::errors::Error> {
    make_jwt("anonymous", None, false, settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_record_id_preserves_full_record_ids() {
        assert_eq!(user_record_id("ignored", Some("users:already")), "users:already");
        assert_eq!(user_record_id("alice", None), "users:alice");
        assert_eq!(user_record_id("alice", Some("plain")), "users:plain");
    }

    #[test]
    fn user_record_id_quotes_uuid_string_keys() {
        let key = "14aca2ba-e88b-4e47-bc38-e5fd84c34019";
        let full_id = format!("users:`{key}`");
        assert_eq!(user_record_id("alice", Some(key)), full_id);
        assert_eq!(user_record_id("alice", Some(&format!("users:{key}"))), full_id);
        assert_eq!(user_record_id("alice", Some(&full_id)), full_id);
    }

    #[test]
    fn jwt_uses_default_validity_when_config_is_zero() {
        let mut settings = crate::settings::Settings::test_default();
        settings.database.jwk.token_validity_in_minutes = 0;

        let token = make_anon_jwt(&settings).expect("jwt should be created");
        assert!(!token.is_empty());
    }
}
