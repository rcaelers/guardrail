//! Shared transport for OIDC and provisioning. Test providers only handle
//! requests made with their own client, including when tests run in parallel.
#[derive(Clone)]
pub(crate) struct IdentityHttp {
    client: reqwest::Client,
    #[cfg(any(test, feature = "rest-fuzz"))]
    provider: Option<axum::Router>,
}

impl From<reqwest::Client> for IdentityHttp {
    fn from(client: reqwest::Client) -> Self {
        Self {
            client,
            #[cfg(any(test, feature = "rest-fuzz"))]
            provider: None,
        }
    }
}

impl IdentityHttp {
    #[cfg(any(test, feature = "rest-fuzz"))]
    pub(crate) fn local(provider: axum::Router) -> Self {
        Self {
            client: reqwest::Client::new(),
            provider: Some(provider),
        }
    }

    pub(crate) fn get(&self, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.client.get(url)
    }

    pub(crate) fn post(&self, url: impl reqwest::IntoUrl) -> reqwest::RequestBuilder {
        self.client.post(url)
    }

    pub(crate) async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> reqwest::Result<reqwest::Response> {
        #[cfg(any(test, feature = "rest-fuzz"))]
        if let Some(provider) = &self.provider {
            use tower::ServiceExt;
            let request: http::Request<reqwest::Body> = request.build()?.try_into()?;
            assert_eq!(request.uri().host(), Some("internal.example.test"));
            let response = provider
                .clone()
                .oneshot(request.map(axum::body::Body::new))
                .await
                .unwrap();
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
            return Ok(http::Response::from_parts(parts, bytes).into());
        }
        request.send().await
    }
}
