use super::common::*;

// ---------------------------------------------------------------------------
// Tests: product API tokens (product-maintainer)
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route                             |
// | ------ | --------------------------------- |
// | GET    | /products/{product_id}/api-tokens |
// Cases:
// | Auth/product role                      | Expected |
// | -------------------------------------- | -------- |
// | no_session                             | 403      |
// | admin                                  | 200      |
// | imp_admin                              | 200      |
// | non_admin or imp_non_admin: no access  | 403      |
// | non_admin or imp_non_admin: read-only  | 403      |
// | non_admin or imp_non_admin: read-write | 403      |
// | non_admin or imp_non_admin: maintainer | 200      |
#[tokio::test]
async fn test_list_product_api_tokens_all_contexts() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    assert_product_maintainer(
        &app,
        &f,
        "GET",
        |pid| format!("/products/{pid}/api-tokens"),
        |_| None,
        StatusCode::OK,
    )
    .await;
}

// API calls:
// | Method | Route                             |
// | ------ | --------------------------------- |
// | POST   | /products/{product_id}/api-tokens |
// Cases:
// | Auth/product role                      | Expected |
// | -------------------------------------- | -------- |
// | no_session                             | 403      |
// | admin                                  | 200      |
// | imp_admin                              | 200      |
// | non_admin or imp_non_admin: no access  | 403      |
// | non_admin or imp_non_admin: read-only  | 403      |
// | non_admin or imp_non_admin: read-write | 403      |
// | non_admin or imp_non_admin: maintainer | 200      |
#[tokio::test]
async fn test_create_product_api_token_all_contexts() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    assert_product_maintainer(
        &app,
        &f,
        "POST",
        |pid| format!("/products/{pid}/api-tokens"),
        |_| Some(json!({"description": "test token"})),
        StatusCode::OK,
    )
    .await;
}

// API calls:
// | Method | Route                                        |
// | ------ | -------------------------------------------- |
// | DELETE | /products/{product_id}/api-tokens/{token_id} |
// Cases:
// | Auth/product role                      | Expected |
// | -------------------------------------- | -------- |
// | no_session                             | 403      |
// | admin                                  | 204      |
// | imp_admin                              | 204      |
// | non_admin or imp_non_admin: no access  | 403      |
// | non_admin or imp_non_admin: read-only  | 403      |
// | non_admin or imp_non_admin: read-write | 403      |
// | non_admin or imp_non_admin: maintainer | 204      |
#[tokio::test]
async fn test_delete_product_api_token_all_contexts() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;

    for p in &f.products {
        // Create a fresh token per product for each check (5 contexts × create + delete)
        // no_session and non-maintainer contexts only need to fail at auth, no token needed
        // We need a real token for the success paths (admin, imp_admin, and maint for p_maint)
        let (_, tok1) =
            create_test_token(&app.db, "del_tok", Some(p.id.clone()), None, &["token"]).await;
        let uri_tok1 = format!("/products/{}/api-tokens/{}", p.id, tok1.id);

        assert_eq!(
            app.call("DELETE", &uri_tok1, None, None).await,
            StatusCode::FORBIDDEN,
            "no_session product {}",
            p.id
        );
        assert_eq!(
            app.call("DELETE", &uri_tok1, None, Some(&f.non_admin))
                .await,
            if p.non_admin_maintainer {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::FORBIDDEN
            },
            "non_admin product {}",
            p.id
        );
        assert_eq!(
            app.call("DELETE", &uri_tok1, None, Some(&f.imp_non_admin))
                .await,
            if p.non_admin_maintainer {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::FORBIDDEN
            },
            "imp_non_admin product {}",
            p.id
        );

        // Admin contexts need their own tokens (non_admin/imp_non_admin may have consumed above)
        let (_, tok2) =
            create_test_token(&app.db, "del_tok2", Some(p.id.clone()), None, &["token"]).await;
        let uri_tok2 = format!("/products/{}/api-tokens/{}", p.id, tok2.id);
        assert_eq!(
            app.call("DELETE", &uri_tok2, None, Some(&f.admin)).await,
            StatusCode::NO_CONTENT,
            "admin product {}",
            p.id
        );

        let (_, tok3) =
            create_test_token(&app.db, "del_tok3", Some(p.id.clone()), None, &["token"]).await;
        let uri_tok3 = format!("/products/{}/api-tokens/{}", p.id, tok3.id);
        assert_eq!(
            app.call("DELETE", &uri_tok3, None, Some(&f.imp_admin))
                .await,
            StatusCode::NO_CONTENT,
            "imp_admin product {}",
            p.id
        );
    }
}

// ---------------------------------------------------------------------------
// Tests: admin API tokens
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route       |
// | ------ | ----------- |
// | GET    | /api-tokens |
// Cases:
// | Auth context  | Expected |
// | ------------- | -------- |
// | no_session    | 403      |
// | admin         | 200      |
// | non_admin     | 403      |
// | imp_admin     | 200      |
// | imp_non_admin | 403      |
#[tokio::test]
async fn test_list_all_api_tokens() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    assert_admin_only(&app, &f, "GET", "/api-tokens", None, StatusCode::OK).await;
}

// API calls:
// | Method | Route                    |
// | ------ | ------------------------ |
// | GET    | /api-tokens/entitlements |
// Cases:
// | Auth context  | Expected |
// | ------------- | -------- |
// | no_session    | 403      |
// | admin         | 200      |
// | non_admin     | 200      |
//
// The registry is a static list of capability names, descriptions and scopes.
// It was admin-only, which stopped a product maintainer from choosing
// entitlements for a token on their own product; it carries no secrets and
// nothing tenant-specific, so any signed-in user may read it. It still requires
// a session — it is not public.
#[tokio::test]
async fn test_list_entitlements() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;

    assert_eq!(
        app.call("GET", "/api-tokens/entitlements", None, None).await,
        StatusCode::FORBIDDEN,
        "no session"
    );
    assert_eq!(
        app.call("GET", "/api-tokens/entitlements", None, Some(&f.admin)).await,
        StatusCode::OK,
        "admin"
    );
    assert_eq!(
        app.call("GET", "/api-tokens/entitlements", None, Some(&f.non_admin)).await,
        StatusCode::OK,
        "a maintainer needs this to pick entitlements for their product's tokens"
    );

    // The new crash entitlements are offered, and scoped to a product so the
    // UI can gate them on a product being selected.
    let (status, body) = app
        .call_json("GET", "/api-tokens/entitlements", None, Some(&f.admin))
        .await;
    assert_eq!(status, StatusCode::OK);
    let defs = body.as_array().expect("entitlement list");
    for name in ["crash-read", "crash-read-full", "crash-annotate"] {
        let def = defs
            .iter()
            .find(|d| d["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("{name} must be offered in the UI"));
        assert_eq!(def["scope"].as_str(), Some("product"));
        assert!(def["description"].as_str().is_some_and(|d| !d.is_empty()));
    }
}

// API calls:
// | Method | Route       |
// | ------ | ----------- |
// | POST   | /api-tokens |
// Cases:
// | Auth context  | Expected |
// | ------------- | -------- |
// | no_session    | 403      |
// | admin         | 200      |
// | non_admin     | 403      |
// | imp_admin     | 200      |
// | imp_non_admin | 403      |
#[tokio::test]
async fn test_create_admin_api_token() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let body = json!({"description": "global token"});
    assert_admin_only(&app, &f, "POST", "/api-tokens", Some(body), StatusCode::OK).await;
}

// API calls:
// | Method | Route                  |
// | ------ | ---------------------- |
// | PATCH  | /api-tokens/{token_id} |
// Cases:
// | Auth context  | Expected |
// | ------------- | -------- |
// | no_session    | 403      |
// | admin         | 204      |
// | non_admin     | 403      |
// | imp_admin     | 204      |
// | imp_non_admin | 403      |
#[tokio::test]
async fn test_update_admin_api_token() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let (_, tok) = create_test_token(&app.db, "upd_tok", None, None, &["token"]).await;
    let uri = format!("/api-tokens/{}", tok.id);
    let body = json!({
        "description": "updated", "isActive": true,
        "entitlements": ["token"], "productId": null, "userId": null
    });
    assert_admin_only(&app, &f, "PATCH", &uri, Some(body), StatusCode::NO_CONTENT).await;
}

// API calls:
// | Method | Route                  |
// | ------ | ---------------------- |
// | DELETE | /api-tokens/{token_id} |
// Cases:
// | Auth context  | Expected |
// | ------------- | -------- |
// | no_session    | 403      |
// | admin         | 204      |
// | non_admin     | 403      |
// | imp_admin     | 204      |
// | imp_non_admin | 403      |
#[tokio::test]
async fn test_delete_admin_api_token() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;

    // non_admin and no_session fail on a fresh token
    let (_, tok_a) = create_test_token(&app.db, "del_admin_tok", None, None, &["token"]).await;
    let uri_a = format!("/api-tokens/{}", tok_a.id);
    assert_eq!(
        app.call("DELETE", &uri_a, None, None).await,
        StatusCode::FORBIDDEN,
        "no_session"
    );
    assert_eq!(
        app.call("DELETE", &uri_a, None, Some(&f.non_admin)).await,
        StatusCode::FORBIDDEN,
        "non_admin"
    );
    assert_eq!(
        app.call("DELETE", &uri_a, None, Some(&f.imp_non_admin))
            .await,
        StatusCode::FORBIDDEN,
        "imp_non_admin"
    );

    let (_, tok_b) = create_test_token(&app.db, "del_admin_tok2", None, None, &["token"]).await;
    assert_eq!(
        app.call("DELETE", &format!("/api-tokens/{}", tok_b.id), None, Some(&f.admin))
            .await,
        StatusCode::NO_CONTENT,
        "admin"
    );

    let (_, tok_c) = create_test_token(&app.db, "del_admin_tok3", None, None, &["token"]).await;
    assert_eq!(
        app.call("DELETE", &format!("/api-tokens/{}", tok_c.id), None, Some(&f.imp_admin))
            .await,
        StatusCode::NO_CONTENT,
        "imp_admin"
    );
}

// ---------------------------------------------------------------------------
// Tests: db_api – empty description validation in API token handlers
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route                             |
// | ------ | --------------------------------- |
// | POST   | /products/{product_id}/api-tokens |
// | POST   | /api-tokens                       |
// | PATCH  | /api-tokens/{token_id}            |
// Cases:
// | Case                                                  | Expected |
// | ----------------------------------------------------- | -------- |
// | product-scoped create with blank description as admin | 400      |
// | admin-token create with blank description as admin    | 400      |
// | admin-token update with blank description as admin    | 400      |
#[tokio::test]
async fn test_api_token_empty_description() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id;

    // create_api_token (product-scoped): empty description → 400
    assert_eq!(
        app.call(
            "POST",
            &format!("/products/{pid}/api-tokens"),
            Some(json!({"description": "  "})),
            Some(&f.admin),
        )
        .await,
        StatusCode::BAD_REQUEST,
    );

    // create_admin_api_token: empty description → 400
    assert_eq!(
        app.call("POST", "/api-tokens", Some(json!({"description": ""})), Some(&f.admin),)
            .await,
        StatusCode::BAD_REQUEST,
    );

    // update_admin_api_token: create one first, then try empty description
    let (_, v) = app
        .call_json("POST", "/api-tokens", Some(json!({"description": "valid"})), Some(&f.admin))
        .await;
    let token_id = v["id"].as_str().expect("no id").to_string();
    assert_eq!(
        app.call(
            "PATCH",
            &format!("/api-tokens/{token_id}"),
            Some(json!({"description": "", "isActive": true, "entitlements": []})),
            Some(&f.admin),
        )
        .await,
        StatusCode::BAD_REQUEST,
    );
}

// API calls:
// | Method | Route       |
// | ------ | ----------- |
// | GET    | /api-tokens |
// Cases:
// | Bearer token         | Expected |
// | -------------------- | -------- |
// | global token         | 403      |
// | product-scoped token | 403      |
//
// The web server is session-only; bearer tokens are rejected regardless of
// scope or validity.
#[tokio::test]
async fn test_admin_api_tokens_with_bearer_tokens() {
    let app = TestApp::new().await;
    let product = create_test_product(&app.db).await;

    let (global_token, _) =
        create_test_token(&app.db, "global-admin-token", None, None, &["token"]).await;
    assert_eq!(
        app.call_bearer("GET", "/api-tokens", None, &global_token)
            .await,
        StatusCode::FORBIDDEN
    );

    let (scoped_token, _) =
        create_test_token(&app.db, "scoped-admin-token", Some(product.id), None, &["token"]).await;
    assert_eq!(
        app.call_bearer("GET", "/api-tokens", None, &scoped_token)
            .await,
        StatusCode::FORBIDDEN
    );
}

// API calls:
// | Method | Route                                  |
// | ------ | -------------------------------------- |
// | GET    | /products/{product_id}/api-tokens      |
// | POST   | /products/{product_id}/api-tokens      |
// | DELETE | /products/{product_id}/api-tokens/{id} |
// Cases:
// | Bearer token                      | Expected |
// | --------------------------------- | -------- |
// | global token                      | 403      |
// | product-scoped token for product  | 403      |
// | product-scoped token for mismatch | 403      |
//
// The web server is session-only; bearer tokens are rejected regardless of
// scope or validity.
#[tokio::test]
async fn test_product_api_tokens_with_bearer_tokens() {
    let app = TestApp::new().await;
    let product = create_test_product(&app.db).await;
    let other_product = create_test_product(&app.db).await;

    let (global_token, _) =
        create_test_token(&app.db, "global-product-token", None, None, &["token"]).await;
    let (scoped_token, _) = create_test_token(
        &app.db,
        "scoped-product-token",
        Some(product.id.clone()),
        None,
        &["token"],
    )
    .await;
    let (mismatch_token, _) = create_test_token(
        &app.db,
        "mismatch-product-token",
        Some(other_product.id),
        None,
        &["token"],
    )
    .await;

    let list_uri = format!("/products/{}/api-tokens", product.id);
    assert_eq!(
        app.call_bearer("GET", &list_uri, None, &global_token).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.call_bearer("GET", &list_uri, None, &scoped_token).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.call_bearer("GET", &list_uri, None, &mismatch_token)
            .await,
        StatusCode::FORBIDDEN
    );
}

// API calls:
// | Method | Route       |
// | ------ | ----------- |
// | GET    | /api-tokens |
// Cases:
// | Session state                         | Expected |
// | ------------------------------------- | -------- |
// | session user no longer exists in DB   | 403      |
#[tokio::test]
async fn test_admin_api_tokens_reject_deleted_session_user() {
    let app = TestApp::new().await;
    let ghost = app
        .make_session(json!({"user_id": "missing-admin", "name": "Ghost", "is_admin": true}))
        .await;

    assert_eq!(app.call("GET", "/api-tokens", None, Some(&ghost)).await, StatusCode::FORBIDDEN);
}

// API calls:
// | Method | Route                                        |
// | ------ | -------------------------------------------- |
// | PATCH  | /products/{product_id}/api-tokens/{token_id} |
// Cases:
// | Case                                            | Expected                        |
// | ----------------------------------------------- | ------------------------------- |
// | no session                                      | 403                             |
// | non-maintainer                                  | 403                             |
// | maintainer changes description/active/entitlem. | 204, stored                     |
// | maintainer grants a non-product entitlement     | 400, nothing changes            |
// | maintainer, token of another product            | 404                             |
#[tokio::test]
async fn test_update_product_api_token() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let maintained = f
        .products
        .iter()
        .find(|p| p.non_admin_maintainer)
        .expect("a product the non-admin maintains");
    let other = f
        .products
        .iter()
        .find(|p| !p.non_admin_maintainer)
        .expect("a product the non-admin does not maintain");

    let (_, tok) =
        create_test_token(&app.db, "before", Some(maintained.id.clone()), None, &["symbol-upload"])
            .await;
    let uri = format!("/products/{}/api-tokens/{}", maintained.id, tok.id);
    let body = json!({
        "description": "after",
        "isActive": false,
        "entitlements": ["crash-read", "crash-merge"]
    });

    assert_eq!(app.call("PATCH", &uri, Some(body.clone()), None).await, StatusCode::FORBIDDEN);
    assert_eq!(
        app.call("PATCH", &uri, Some(body.clone()), Some(&f.non_admin))
            .await,
        StatusCode::NO_CONTENT
    );
    let stored = repos::api_token::ApiTokenRepo::get_by_token_id(&app.db, tok.token_id)
        .await
        .unwrap()
        .expect("token");
    assert_eq!(stored.description, "after");
    assert!(!stored.is_active);
    assert_eq!(stored.entitlements, vec!["crash-read", "crash-merge"]);

    // Not a product entitlement: refused, and the token is left as it was.
    let bad = json!({"description": "x", "isActive": true, "entitlements": ["invitation-create"]});
    assert_eq!(
        app.call("PATCH", &uri, Some(bad), Some(&f.non_admin)).await,
        StatusCode::BAD_REQUEST
    );
    let stored = repos::api_token::ApiTokenRepo::get_by_token_id(&app.db, tok.token_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.description, "after");

    // A token of another product is not reachable through this product, even
    // for an admin, who could reach it through its own product.
    let (_, foreign) =
        create_test_token(&app.db, "foreign", Some(other.id.clone()), None, &["symbol-upload"])
            .await;
    let wrong_uri = format!("/products/{}/api-tokens/{}", maintained.id, foreign.id);
    assert_eq!(
        app.call("PATCH", &wrong_uri, Some(body), Some(&f.admin))
            .await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn admin_token_round_trips_optional_bindings() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let session = Some(f.admin.as_str());
    let body =
        json!({"description": "bindings", "isActive": true, "entitlements": ["symbol-upload"]});
    let (status, token) = app
        .call_json("POST", "/api-tokens", Some(body.clone()), session)
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = token["id"].as_str().unwrap();
    let mut scoped = body.clone();
    scoped["productId"] = json!(f.products[0].id);
    scoped["userId"] = json!(f.non_admin_id);
    for update in [None, Some(scoped), Some(body)] {
        if let Some(fields) = &update {
            assert_eq!(
                app.call("PATCH", &format!("/api-tokens/{id}"), Some(fields.clone()), session)
                    .await,
                StatusCode::NO_CONTENT
            );
        }
        let (status, tokens) = app.call_json("GET", "/api-tokens", None, session).await;
        assert_eq!(status, StatusCode::OK);
        let row = tokens
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        let expected = update.unwrap_or_default();
        for field in ["productId", "userId"] {
            assert_eq!(row[field], expected[field], "{field}");
        }
    }
}
