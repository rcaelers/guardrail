// Regression tests for the auth-hardening work:
//   - the `username = "admin"` RLS backdoor is gone (admin is the flag only),
//   - SurrealDB RLS isolates crash data between products,
//   - public products expose crash metadata but gate attachments (PII).

use super::common::*;
use object_store::ObjectStoreExt as _;
use testware::create_test_crash;

// A user literally named "admin" who is NOT a DB admin must gain no privilege:
// neither admin-only endpoints nor RLS-protected private data. This is the
// regression guard for the removed `fn::auth::username() = "admin"` shortcut.
#[tokio::test]
async fn username_admin_grants_no_privilege() {
    let app = TestApp::new().await;
    let private = create_test_product(&app.db).await; // public defaults to false
    let evil = create_test_user(&app.db, "admin", false).await;
    let session = app
        .make_session(json!({ "user_id": evil.id, "name": "admin", "is_admin": false }))
        .await;

    // Admin-only endpoint is refused (require_admin uses the persisted flag).
    assert_eq!(
        app.call("GET", "/users", None, Some(&session)).await,
        StatusCode::FORBIDDEN
    );

    // RLS must hide a private product from this user (with the old backdoor the
    // "admin" username would have made it visible).
    assert_eq!(
        app.call("GET", &format!("/products/{}", private.id), None, Some(&session))
            .await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn anonymous_sessions_have_no_account_privileges() {
    let app = TestApp::new().await;
    let private = create_test_product(&app.db).await;
    let account = create_test_user(&app.db, "anonymous", true).await;
    let account_session = app.make_session(json!({ "user_id": account.id })).await;
    let path = format!("/products/{}", private.id);

    assert_eq!(app.call("GET", &path, None, None).await, StatusCode::NOT_FOUND);
    assert_eq!(
        app.call("GET", &path, None, Some(&account_session)).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn demoting_an_admin_revokes_cached_private_read_access() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let target = create_test_user(&app.db, "demoted", true).await;
    let session = app.make_session(json!({ "user_id": target.id })).await;
    let private = format!("/products/{}", f.products[3].id);
    assert_eq!(app.call("GET", &private, None, Some(&session)).await, StatusCode::OK);
    assert_eq!(
        app.call(
            "POST",
            &format!("/users/{}/admin", target.id),
            Some(json!({ "isAdmin": false })),
            Some(&f.admin),
        ).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.call("GET", &private, None, Some(&session)).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn demoting_the_real_admin_ends_impersonated_access() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let real_admin = create_test_user(&app.db, "real-operator", true).await;
    let session = app.make_session(json!({
        "user_id": f.admin_id,
        "real_user_id": real_admin.id,
        "real_user_is_admin": true
    })).await;
    let private = format!("/products/{}", f.products[3].id);
    assert_eq!(app.call("GET", &private, None, Some(&session)).await, StatusCode::OK);
    assert_eq!(
        app.call(
            "POST",
            &format!("/users/{}/admin", real_admin.id),
            Some(json!({ "isAdmin": false })),
            Some(&f.admin),
        ).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        app.call("GET", &private, None, Some(&session)).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(app.call("GET", "/me", None, Some(&session)).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn ingestion_token_is_confined_to_product_maintainers() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let readonly_product = &f.products[0].id;
    let maintained_product = &f.products[2].id;
    set_product_public(&app.db, readonly_product).await;
    let product_url = format!("/products/{readonly_product}");
    for session in [None, Some(f.non_admin.as_str()), Some(f.admin.as_str())] {
        let (status, data) = app.call_json("GET", &product_url, None, session).await;
        assert_eq!(status, StatusCode::OK);
        assert!(data.get("productToken").is_none());
    }
    let (status, data) = app.call_json("GET", "/products?scope=public", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = data.as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|product| product.get("productToken").is_none()));

    let token_url = format!("{product_url}/product-token");
    for session in [None, Some(f.non_admin.as_str())] {
        assert_eq!(app.call("GET", &token_url, None, session).await, StatusCode::FORBIDDEN);
    }
    let (status, token) = app.call_json(
        "GET", &format!("/products/{maintained_product}/product-token"), None, Some(&f.non_admin)
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert!(token["productToken"].as_str().is_some());
}

#[tokio::test]
async fn product_token_deletion_is_scoped_to_the_requested_product() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let product = &f.products[0].id;
    let other = &f.products[1].id;
    let (_, token) = create_test_token(
        &app.db, "scoped", Some(product.clone()), None, &["symbol-upload"]
    ).await;
    let delete_path = format!("/products/{other}/api-tokens/{}", token.id);
    assert_eq!(
        app.call("DELETE", &delete_path, None, Some(&f.admin)).await,
        StatusCode::NO_CONTENT
    );
    let (status, tokens) = app.call_json(
        "GET", &format!("/products/{product}/api-tokens"), None, Some(&f.admin)
    ).await;
    assert_eq!(status, StatusCode::OK);
    assert!(tokens.as_array().unwrap().iter().any(|row| row["id"] == token.id));
}

// A user with a role on product A cannot read product B's product record or
// crashes through the RLS-scoped handlers.
#[tokio::test]
async fn rls_isolates_crash_data_between_products() {
    let app = TestApp::new().await;
    let prod_a = create_test_product(&app.db).await;
    let prod_b = create_test_product(&app.db).await;
    let user = create_test_user(&app.db, "iso_user", false).await;
    grant_product_role(&app.db, &user.id, &prod_a.id, "readonly").await;

    let crash_b = create_test_crash(&app.db, Some("fp-b"), Some(prod_b.id.clone())).await;
    let session = app
        .make_session(json!({ "user_id": user.id, "is_admin": false }))
        .await;

    // Can read the product it has a role on...
    assert_eq!(
        app.call("GET", &format!("/products/{}", prod_a.id), None, Some(&session))
            .await,
        StatusCode::OK
    );
    // ...but not the other product, nor that product's crash.
    assert_eq!(
        app.call("GET", &format!("/products/{}", prod_b.id), None, Some(&session))
            .await,
        StatusCode::NOT_FOUND
    );
    assert_ne!(
        app.call("GET", &format!("/crashes/by-crash/{}", crash_b.id), None, Some(&session))
            .await,
        StatusCode::OK
    );
}

// Even when a product is public, attachments (which can carry PII) are gated to
// product members: anonymous gets 404, a readonly member gets the object.
#[tokio::test]
async fn public_product_gates_attachments_from_anonymous() {
    let app = TestApp::new().await;
    let product = create_test_product(&app.db).await;
    set_product_public(&app.db, &product.id).await;

    let crash = create_test_crash(&app.db, Some("fp-pub"), Some(product.id.clone())).await;
    let att = create_test_attachment(
        &app.db,
        "log",
        "text/plain",
        5,
        "log.txt",
        Some(product.id.clone()),
        Some(crash.id.clone()),
    )
    .await;
    app.storage
        .put(
            &object_store::path::Path::from(att.storage_path.as_str()),
            object_store::PutPayload::from_static(b"hello"),
        )
        .await
        .expect("seed object");

    // Anonymous is gated even though the product is public (404, not disclosing
    // existence).
    assert_eq!(
        app.call("GET", &format!("/attachments/{}/download", att.id), None, None)
            .await,
        StatusCode::NOT_FOUND
    );

    // A readonly member of the product can download it — proving the gate is
    // role-based, not a blanket block.
    let member = create_test_user(&app.db, "ro_member", false).await;
    grant_product_role(&app.db, &member.id, &product.id, "readonly").await;
    let session = app
        .make_session(json!({ "user_id": member.id, "is_admin": false }))
        .await;
    assert_eq!(
        app.call("GET", &format!("/attachments/{}/download", att.id), None, Some(&session))
            .await,
        StatusCode::OK
    );
}
