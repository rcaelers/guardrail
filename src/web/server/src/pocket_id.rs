use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::provisioner::{
    CreateUserRequest, IdentityProvisioner, ProvisionedUser, ProvisionerError,
};
use crate::settings::PocketIdApiVersion;

pub struct PocketIdProvisioner {
    pub api_url: Url,
    pub public_url: Url,
    pub api_key: String,
    pub api_version: PocketIdApiVersion,
    /// Path prefix for the passkey setup page; token is appended with a `/` separator.
    /// e.g. "/lc/" → "{public_url}/lc/{token}"
    pub setup_path: String,
    /// If set, appended as `?redirect=<url>` so PocketID sends the user here after passkey setup.
    pub post_setup_redirect: Option<String>,
    /// URL of the Guardrail auto-login page served at the PocketID domain via reverse proxy.
    /// When set, the setup URL becomes `{auto_login_url}?token={token}` and the popup page
    /// calls PocketID's one-time-access-token API directly (same-origin), bypassing the
    /// PocketID login UI entirely.
    pub auto_login_url: Option<Url>,
    pub client: reqwest::Client,
}

// --- Pocket ID request / response shapes ---

#[derive(Serialize)]
struct CreateUserBody<'a> {
    username: &'a str,
    email: &'a str,
    #[serde(rename = "firstName", skip_serializing_if = "Option::is_none")]
    first_name: Option<&'a str>,
    #[serde(rename = "lastName", skip_serializing_if = "Option::is_none")]
    last_name: Option<&'a str>,
    #[serde(rename = "isAdmin")]
    is_admin: bool,
}

#[derive(Deserialize)]
struct CreateUserResponse {
    id: String,
}

#[derive(Deserialize)]
struct OneTimeAccessTokenResponse {
    token: String,
}

#[derive(Deserialize)]
struct PocketIdUser {
    id: String,
    username: String,
    email: Option<String>,
}

#[derive(Deserialize)]
struct PocketIdUserList {
    data: Vec<PocketIdUser>,
}

// --- Implementation ---

#[async_trait]
impl IdentityProvisioner for PocketIdProvisioner {
    async fn create_user(
        &self,
        req: CreateUserRequest,
    ) -> Result<ProvisionedUser, ProvisionerError> {
        let user_id = self.create_pocket_id_user(&req).await?;
        let setup_url = self.create_setup_url(&user_id).await?;
        Ok(ProvisionedUser {
            external_id: user_id,
            setup_url,
        })
    }

    async fn create_setup_url(&self, external_id: &str) -> Result<Option<Url>, ProvisionerError> {
        let token = self.create_one_time_token(external_id, "168h").await?;
        if let Some(base) = &self.auto_login_url {
            let mut url = base.clone();
            url.query_pairs_mut().append_pair("token", &token);
            // Never log the URL: it embeds a one-time setup token that, if leaked
            // from logs, lets an attacker complete account/passkey setup.
            tracing::info!(external_id, "built auto-login setup URL");
            return Ok(Some(url));
        }
        let mut url = self
            .public_url
            .join(&format!("{}/{}", self.setup_path.trim_end_matches('/'), token))
            .map_err(|e| ProvisionerError::ApiError(e.to_string()))?;
        if let Some(redirect) = &self.post_setup_redirect {
            url.query_pairs_mut().append_pair("redirect", redirect);
        }
        tracing::info!(external_id, "built PocketID setup URL");
        Ok(Some(url))
    }

    async fn find_user_id(
        &self,
        email: &str,
        username: &str,
    ) -> Result<Option<String>, ProvisionerError> {
        // Search by email first; the search is a LIKE so we verify exact match.
        if let Some(id) = self
            .search_exact(email, |u| {
                u.email.as_deref().map(str::to_lowercase) == Some(email.to_lowercase())
            })
            .await?
        {
            return Ok(Some(id));
        }
        // Fall back to username.
        self.search_exact(username, |u| u.username.to_lowercase() == username.to_lowercase())
            .await
    }

    async fn create_recovery_url(&self, external_id: &str) -> Result<Url, ProvisionerError> {
        self.build_login_code_url(external_id, "15m").await
    }
}

impl PocketIdProvisioner {
    /// Searches Pocket ID users and returns the first result where
    /// `predicate` returns true, or `None` if no match is found.
    async fn search_exact(
        &self,
        term: &str,
        predicate: impl Fn(&PocketIdUser) -> bool,
    ) -> Result<Option<String>, ProvisionerError> {
        let url = self
            .api_url
            .join(self.api_version.users_path())
            .map_err(|e| ProvisionerError::ApiError(e.to_string()))?;

        let response = self
            .client
            .get(url)
            .header("X-API-KEY", &self.api_key)
            .query(&[("search", term), ("pagination[limit]", "10")])
            .send()
            .await
            .map_err(|e| ProvisionerError::HttpError(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ProvisionerError::ApiError(format!(
                "user search returned {status}: {body}"
            )));
        }

        let list: PocketIdUserList = response
            .json()
            .await
            .map_err(|e| ProvisionerError::ApiError(format!("parse user list: {e}")))?;

        Ok(list.data.into_iter().find(|u| predicate(u)).map(|u| u.id))
    }

    async fn build_login_code_url(
        &self,
        user_id: &str,
        ttl: &str,
    ) -> Result<Url, ProvisionerError> {
        let token = self.create_one_time_token(user_id, ttl).await?;
        let path = format!("{}/{}", self.setup_path.trim_end_matches('/'), token);
        let mut url = self
            .public_url
            .join(&path)
            .map_err(|e| ProvisionerError::ApiError(e.to_string()))?;
        if let Some(redirect) = &self.post_setup_redirect {
            url.query_pairs_mut().append_pair("redirect", redirect);
        }
        tracing::info!(user_id, "built PocketID setup URL");
        Ok(url)
    }

    // Performs an outbound Pocket ID API call; invite handlers cover provisioner success/failure through mocks.
    async fn create_pocket_id_user(
        &self,
        req: &CreateUserRequest,
    ) -> Result<String, ProvisionerError> {
        let url = self
            .api_url
            .join(self.api_version.users_path())
            .map_err(|e| ProvisionerError::ApiError(e.to_string()))?;

        let body = CreateUserBody {
            username: &req.username,
            email: &req.email,
            first_name: req.first_name.as_deref(),
            last_name: req.last_name.as_deref(),
            is_admin: false,
        };

        let response = self
            .client
            .post(url)
            .header("X-API-KEY", &self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|e| ProvisionerError::HttpError(e.to_string()))?;

        let status = response.status();
        if status.as_u16() == 409 {
            return Err(ProvisionerError::UserAlreadyExists(req.username.clone()));
        }
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(ProvisionerError::ApiError(format!(
                "create user returned {status}: {body}"
            )));
        }

        let user: CreateUserResponse = response
            .json()
            .await
            .map_err(|e| ProvisionerError::ApiError(format!("parse create-user response: {e}")))?;

        Ok(user.id)
    }

    // Performs an outbound Pocket ID API call; invite handlers cover setup-url behavior through mocks.
    async fn create_one_time_token(
        &self,
        user_id: &str,
        ttl: &str,
    ) -> Result<String, ProvisionerError> {
        let url = self
            .api_url
            .join(&format!("{}/{user_id}/one-time-access-token", self.api_version.users_path()))
            .map_err(|e| ProvisionerError::ApiError(e.to_string()))?;

        tracing::info!(user_id, ttl, endpoint = %url, "requesting one-time access token from PocketID");

        let response = self
            .client
            .post(url.clone())
            .header("X-API-KEY", &self.api_key)
            .json(&serde_json::json!({ "ttl": ttl }))
            .send()
            .await
            .map_err(|e| ProvisionerError::HttpError(e.to_string()))?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            tracing::warn!(user_id, ttl, endpoint = %url, %status, body, "PocketID one-time-access-token request failed");
            return Err(ProvisionerError::ApiError(format!(
                "one-time-access-token returned {status}: {body}"
            )));
        }

        let token_data: OneTimeAccessTokenResponse = response
            .json()
            .await
            .map_err(|e| ProvisionerError::ApiError(format!("parse token response: {e}")))?;

        tracing::info!(user_id, "PocketID one-time access token created successfully");
        Ok(token_data.token)
    }
}
