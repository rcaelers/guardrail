//! Exercise the real HTTP clients against a local identity provider.
//! The provider, browser session, mailbox and database belong to one case.
use super::common::*;
use crate::{pocket_id::PocketIdProvisioner, settings::PocketIdApiVersion};
use axum::{
    Json, Router,
    http::HeaderMap,
    routing::{get, post},
};
use common::settings::Oidc;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use url::Url;

const EMAIL: &str = "reader@example.test";
const ISSUER: &str = "https://identity.example.test";

#[derive(Default)]
struct Mailbox(Mutex<Vec<email::Email>>);

#[async_trait::async_trait]
impl email::EmailSender for Mailbox {
    async fn send(&self, mail: email::Email) -> Result<(), email::EmailError> {
        self.0.lock().unwrap().push(mail);
        Ok(())
    }
}

struct Provider {
    app: TestApp,
    mail: Arc<Mailbox>,
    requests: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Provider {
    async fn new(variant: u8, failure: u8) -> Self {
        let version = if variant & 1 == 0 {
            PocketIdApiVersion::V3
        } else {
            PocketIdApiVersion::V2
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let created = requests.clone();
        let issued = requests.clone();
        let sub = if variant & 2 == 0 {
            "reader-id"
        } else {
            "unknown-id"
        };
        let provider = Router::new()
            .route("/.well-known/openid-configuration", get(move || async move {
                Json(json!({
                    "authorization_endpoint": format!("{ISSUER}/authorize"),
                    "token_endpoint": format!("{ISSUER}/token"),
                    "userinfo_endpoint": format!("{ISSUER}/userinfo"),
                    "end_session_endpoint": format!("{ISSUER}/logout"),
                }))
            }))
            .route("/token", post(move || async move {
                if failure == 1 { return (StatusCode::BAD_REQUEST, Json(json!({}))); }
                (StatusCode::OK, Json(json!({"access_token":"fixture-access","id_token":"fixture-id-token"})))
            }))
            .route("/userinfo", get(move |headers: HeaderMap| async move {
                if failure == 2 || headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer fixture-access") {
                    return (StatusCode::UNAUTHORIZED, Json(json!({})));
                }
                (StatusCode::OK, Json(json!({"sub":sub,"preferred_username":"reader","email":EMAIL})))
            }))
            .route(version.users_path(), get(move || async move {
                Json(json!({"data":[
                    {"id":"unrelated-id","username":"reader2","email":"other@example.test"},
                    {"id":"reader-id","username":"reader","email":if variant & 4 == 0 {Some(EMAIL)} else {None}}
                ]}))
            }).post(move |Json(body): Json<Value>| async move {
                created.lock().unwrap().push(("create".into(),body));
                (if failure == 3 {StatusCode::CONFLICT} else {StatusCode::OK}, Json(json!({"id":"reader-id"})))
            }))
            .route(&format!("{}/{{id}}/one-time-access-token", version.users_path()),
                post(move |axum::extract::Path(id): axum::extract::Path<String>, Json(body): Json<Value>| async move {
                    issued.lock().unwrap().push((id,body));
                    (if failure == 4 {StatusCode::BAD_REQUEST} else {StatusCode::OK}, Json(json!({"token":"fixture-onetime"})))
                }));
        let internal = "http://internal.example.test".to_owned();
        let http = crate::identity_http::IdentityHttp::local(provider);
        let mail = Arc::new(Mailbox::default());
        let provisioner = PocketIdProvisioner {
            api_url: internal.parse().unwrap(),
            public_url: ISSUER.parse().unwrap(),
            api_key: "fixture-api-key".into(),
            api_version: version,
            setup_path: "/lc/".into(),
            post_setup_redirect: Some(TEST_ORIGIN.into()),
            auto_login_url: (variant & 8 != 0).then(|| format!("{ISSUER}/auto").parse().unwrap()),
            client: http.clone(),
        };
        let app = TestApp::with_services(
            Some(Arc::new(provisioner)),
            Some(mail.clone()),
            http,
            |settings| {
                settings.oidc = Some(Oidc {
                    issuer_url: ISSUER.into(),
                    internal_issuer_url: Some(internal),
                    client_id: "fixture".into(),
                    client_secret: "fixture-secret".into(),
                    callback_url: format!("{TEST_ORIGIN}/auth/oidc/callback"),
                    logout_callback_url: TEST_ORIGIN.into(),
                    self_service_url: Some(format!("{ISSUER}/account")),
                    pkce: Some(variant & 16 == 0),
                    ..Default::default()
                });
            },
        )
        .await;
        Self {
            app,
            mail,
            requests,
        }
    }

    async fn reader(&self) -> String {
        repos::user::UserRepo::create(
            &self.app.db,
            data::user::NewUser {
                username: "reader".into(),
                name: Some("Reader".into()),
                email: Some(EMAIL.into()),
                is_admin: false,
                sub: Some("reader-id".into()),
            },
        )
        .await
        .unwrap()
    }
}

fn location(response: &axum::response::Response) -> &str {
    response
        .headers()
        .get("location")
        .map_or("", |v| v.to_str().unwrap())
}

async fn login(app: &TestApp, scenario: u8, next: &str) -> (String, String) {
    let start = app
        .response(
            Request::get(format!("/auth/login/start?prompt=login&next={next}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let url = Url::parse(location(&start)).unwrap();
    assert_eq!(url.origin().ascii_serialization(), ISSUER);
    assert!(!url.as_str().contains("fixture-secret"));
    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
    let cookie = start.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let query = match scenario {
        1 => "state=unrelated&code=fixture".into(),
        2 => "error=cancelled".into(),
        3 => "code=fixture".into(),
        4 => format!("state={state}"),
        _ => format!("state={state}&code=fixture"),
    };
    let callback = app
        .response(
            Request::get(format!("/auth/oidc/callback?{query}"))
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let redirect = location(&callback);
    assert!(!redirect.contains("fixture-access") && !redirect.contains("fixture-secret"));
    assert!(redirect.is_empty() || (redirect.starts_with('/') && !redirect.starts_with("//")));
    (cookie, redirect.into())
}

#[cfg(test)]
#[tokio::test]
async fn oidc_round_trip_and_logout() {
    let provider = Provider::new(0, 0).await;
    let id = provider.reader().await;
    let app = &provider.app;
    let (_, config) = app.call_json("GET", "/auth/config", None, None).await;
    assert_eq!(config, json!({"self_service_url":format!("{ISSUER}/account")}));
    let (cookie, redirect) = login(app, 0, "/reports").await;
    assert_eq!(redirect, "/reports");
    let (status, me) = app.call_json("GET", "/me", None, Some(&cookie)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["id"], id);
    let response = app
        .response(
            Request::post("/auth/logout")
                .header("cookie", &cookie)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let url = Url::parse(location(&response)).unwrap();
    assert_eq!(url.path(), "/logout");
    assert!(
        url.query_pairs()
            .any(|(key, value)| key == "id_token_hint" && value == "fixture-id-token")
    );
    assert_eq!(app.call("GET", "/me", None, Some(&cookie)).await, StatusCode::FORBIDDEN);
}

#[cfg(test)]
#[tokio::test]
async fn recovery_uses_saved_template_and_short_lived_token() {
    let provider = Provider::new(4, 0).await;
    provider.reader().await;
    let app = &provider.app;
    let f = Fixture::setup(app).await;
    let settings = json!({"recovery_subject":"Recover","recovery_html_template":"<p>{{recovery_url}}</p>","recovery_text_template":"Link: {{recovery_url}}"});
    let (status, saved) = app
        .call_json("POST", "/settings/email", Some(settings.clone()), Some(&f.admin))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved, settings);
    let (_, loaded) = app
        .call_json("GET", "/settings/email", None, Some(&f.admin))
        .await;
    assert_eq!(loaded["recovery_subject"], "Recover");
    for email in [EMAIL, "missing@example.test"] {
        let (status, body) = app
            .call_json("POST", "/auth/recovery", Some(json!({"email":email})), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"ok":true,"login_url":null}));
    }
    assert_eq!(*provider.requests.lock().unwrap(), [("reader-id".into(), json!({"ttl":"15m"}))]);
    let messages = provider.mail.0.lock().unwrap();
    assert_eq!(messages.len(), 1);
    let message = &messages[0];
    assert_eq!(message.to, EMAIL);
    assert_eq!(message.subject, "Recover");
    let link = message
        .text
        .as_deref()
        .unwrap()
        .strip_prefix("Link: ")
        .unwrap();
    assert!(link.starts_with(&format!("{ISSUER}/lc/fixture-onetime?redirect=")));
    assert_eq!(message.html, format!("<p>{link}</p>"));
}

async fn invite(app: &TestApp, f: &Fixture, custom: bool) -> String {
    let pid = &f.products[2].id;
    if custom {
        let template = json!({"invite_subject":"Role {{product_role}}", "invite_html_template":"<p>{{invite_url}}</p>", "invite_text_template":"{{product_name}} {{invite_url}}"});
        let status = app
            .call(
                "POST",
                &format!("/products/{pid}/email-settings"),
                Some(template),
                Some(&f.non_admin),
            )
            .await;
        assert!(status.is_success());
    }
    let body = json!({"is_admin":false,"to":EMAIL,"grants":[{"product_id":pid,"role":"readonly"}]});
    let (_, invitation) = app
        .call_json("POST", "/invitations", Some(body), Some(&f.non_admin))
        .await;
    invitation["code"].as_str().unwrap().into()
}

fn reader_body() -> Value {
    json!({"username":"reader","email":EMAIL,"first_name":"New","last_name":"Reader"})
}

#[cfg(test)]
#[tokio::test]
async fn invitation_provisions_reader_and_applies_role_at_first_login() {
    let provider = Provider::new(8, 0).await;
    let app = &provider.app;
    let f = Fixture::setup(app).await;
    let code = invite(app, &f, true).await;
    {
        let mail = provider.mail.0.lock().unwrap();
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].to, EMAIL);
        assert_eq!(mail[0].subject, "Role Read-only");
        assert_eq!(mail[0].html, format!("<p>{TEST_ORIGIN}/invite/{code}</p>"));
    }
    let (status, body) = app
        .call_json("POST", &format!("/invitations/redeem/{code}"), Some(reader_body()), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["setup_url"], format!("{ISSUER}/auto?token=fixture-onetime"));
    {
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].1,
            json!({"username":"reader","email":EMAIL,"firstName":"New","lastName":"Reader","isAdmin":false})
        );
        assert_eq!(requests[1], ("reader-id".into(), json!({"ttl":"168h"})));
    }
    let (cookie, redirect) = login(app, 0, "/").await;
    assert_eq!(redirect, "/");
    let (_, products) = app.call_json("GET", "/products", None, Some(&cookie)).await;
    assert_eq!(products.as_array().unwrap().len(), 1);
    assert_eq!(products[0]["id"], f.products[2].id);
    assert!(
        repos::pending_access::PendingAccessRepo::get_by_sub(&app.db, "reader-id")
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "rest-fuzz")]
pub(super) async fn exercise(route: u8, variant: u8, scenario: u8, failure: u8) {
    let provider = Provider::new(variant, failure).await;
    let app = &provider.app;
    match route % 4 {
        0 => {
            let id = provider.reader().await;
            let next = if variant & 4 == 0 {
                "/projects"
            } else {
                "//outside.example.test"
            };
            let (cookie, _) = login(app, scenario, next).await;
            let session = Some(cookie.as_str());
            let (status, me) = app.call_json("GET", "/me", None, session).await;
            if status.is_success() {
                assert!(variant & 2 == 0 && scenario == 0 && !matches!(failure, 1 | 2));
                assert_eq!(me["id"], id);
                assert_eq!(me["isAdmin"], false);
            }
            for path in ["/", "/auth/config", "/auth/login/start?next=/"] {
                let (_, bytes) = app.call_full("GET", path, None, session).await;
                let body = String::from_utf8_lossy(&bytes);
                for marker in [
                    "fixture-secret",
                    "fixture-id-token",
                    "fixture-access",
                    "fixture-api-key",
                ] {
                    assert!(!body.contains(marker));
                }
            }
            app.call("POST", "/auth/logout", None, session).await;
            assert!(!app.call("GET", "/me", None, session).await.is_success());
        }
        1 => {
            provider.reader().await;
            let known = variant & 1 == 0;
            let email = if known { EMAIL } else { "missing@example.test" };
            let (_, body) = app
                .call_json("POST", "/auth/recovery", Some(json!({"email":email})), None)
                .await;
            assert_eq!(
                body,
                json!({"ok":true,"login_url":null}),
                "recovery must not disclose account existence or a login URL"
            );
            for mail in provider.mail.0.lock().unwrap().iter() {
                assert!(known && mail.to == EMAIL && failure != 4);
            }
            for (id, body) in provider.requests.lock().unwrap().iter() {
                assert!(known && id == "reader-id" && body["ttl"] == "15m");
            }
        }
        2 => {
            let f = Fixture::setup(app).await;
            let code = invite(app, &f, variant & 4 != 0).await;
            let valid = scenario != 1;
            let code = if valid { &code } else { "unknown" };
            let path = format!("/invitations/redeem/{code}");
            let form = format!("/invite/{code}");
            app.call("GET", "/invite/auto-login", None, None).await;
            app.call("GET", &form, None, None).await;
            if variant & 1 == 0 {
                let (status, bytes) = app
                    .call_full("POST", &path, Some(reader_body()), None)
                    .await;
                if !valid || !status.is_success() {
                    assert!(!String::from_utf8_lossy(&bytes).contains("fixture-onetime"));
                }
            } else {
                let req = Request::post(&form).header("content-type","application/x-www-form-urlencoded")
                    .body(Body::from("username=reader&email=reader%40example.test&first_name=New&last_name=Reader")).unwrap();
                let (status, bytes, _) = app.send(req).await;
                if !valid || !status.is_redirection() {
                    assert!(!String::from_utf8_lossy(&bytes).contains("fixture-onetime"));
                }
            }
            for (method, uri, body) in [
                ("GET", path.clone(), None),
                ("GET", form, None),
                ("POST", format!("{path}/setup-url"), None),
                ("POST", path, Some(reader_body())),
            ] {
                let (status, bytes) = app.call_full(method, &uri, body, None).await;
                let response = String::from_utf8_lossy(&bytes);
                if !valid {
                    assert!(!status.is_success());
                }
                if !valid || method == "GET" || matches!(failure, 3 | 4) {
                    assert!(!response.contains("fixture-onetime"));
                }
                assert!(!response.contains("fixture-api-key"));
            }
            for (id, body) in provider.requests.lock().unwrap().iter() {
                assert!(valid);
                if id == "create" {
                    assert_eq!(body["isAdmin"], false);
                } else {
                    assert_eq!(id, "reader-id");
                }
            }
            if let Some(grant) =
                repos::pending_access::PendingAccessRepo::get_by_sub(&app.db, "reader-id")
                    .await
                    .unwrap()
            {
                assert!(valid && !matches!(failure, 3 | 4) && !grant.is_admin);
                assert!(
                    grant
                        .grants
                        .iter()
                        .all(|g| g.product_id == f.products[2].id && g.role == "readonly")
                );
            }
            let (cookie, _) = login(app, 0, "/").await;
            let session = Some(cookie.as_str());
            let (status, me) = app.call_json("GET", "/me", None, session).await;
            if status.is_success() {
                assert!(valid && variant & 2 == 0 && failure == 0);
                assert_eq!(me["isAdmin"], false);
                let (_, products) = app.call_json("GET", "/products", None, session).await;
                assert!(
                    products
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|p| p["id"] == f.products[2].id)
                );
                assert!(
                    !app.call(
                        "GET",
                        &format!("/products/{}/product-token", f.products[2].id),
                        None,
                        session
                    )
                    .await
                    .is_success()
                );
            }
        }
        _ => {
            let f = Fixture::setup(app).await;
            let admin = variant & 1 == 0;
            let session = Some(if admin {
                f.admin.as_str()
            } else {
                f.non_admin.as_str()
            });
            let target = match scenario {
                1 => &f.admin_id,
                2 => "missing",
                _ => &f.non_admin_id,
            };
            let mut req = Request::post(format!("/auth/impersonate/{target}"))
                .header("cookie", session.unwrap());
            req = match failure {
                1 => req.header("origin", "http://outside.example.test"),
                2 => req.header("referer", format!("{TEST_ORIGIN}/page")),
                3 => req,
                _ => req.header("origin", TEST_ORIGIN),
            };
            app.send(req.body(Body::empty()).unwrap()).await;
            let allowed = admin && target == f.non_admin_id && !matches!(failure, 1 | 3);
            let (_, me) = app.call_json("GET", "/me", None, session).await;
            let original = if admin { &f.admin_id } else { &f.non_admin_id };
            assert_eq!(me["id"], if allowed { target } else { original });
            if !admin || allowed {
                assert!(!app.call("GET", "/users", None, session).await.is_success());
            }
            assert_eq!(
                app.call("GET", "/auth/real-user", None, session)
                    .await
                    .is_success(),
                allowed
            );
            app.call("POST", "/auth/impersonate/stop", None, session)
                .await;
            let (_, me) = app.call_json("GET", "/me", None, session).await;
            assert_eq!(me["id"], *original);
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn failed_provisioning_keeps_provider_body_private() {
    let provider = Provider::new(0, 4).await;
    let app = &provider.app;
    let f = Fixture::setup(app).await;
    let code = invite(app, &f, false).await;
    let (status, bytes) = app
        .call_full("POST", &format!("/invitations/redeem/{code}"), Some(reader_body()), None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(
        bytes.as_ref(),
        b"general failure: Unable to set up the account. Please try again later."
    );
    assert!(
        repos::pending_access::PendingAccessRepo::get_by_sub(&app.db, "reader-id")
            .await
            .unwrap()
            .is_none()
    );
}
