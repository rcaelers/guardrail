//! Deterministic combinations of credentials, product roles, and REST parameters.
//! All requests run against TestApp and its disposable database.

use super::common::*;
use axum::body::Bytes;
use common::import_failure::ImportKind;
use data::invitation::{InvitationGrant, NewInvitation};
use futures::TryStreamExt;
use object_store::{ObjectStore, ObjectStoreExt, path::Path};
use serde_json::Value;
use testware::create_test_symbols;

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Access {
    Anonymous,
    Session,
    Read,
    Write,
    Maintainer,
    Admin,
}

use Access::*;

enum Credential<'a> {
    Cookie(Option<&'a str>),
    Bearer(&'a str),
}

struct Probe {
    method: &'static str,
    path: String,
    body: Option<Value>,
    required: Access,
}

fn probe(
    method: &'static str,
    path: impl Into<String>,
    body: Option<Value>,
    required: Access,
) -> Probe {
    Probe {
        method,
        path: path.into(),
        body,
        required,
    }
}

struct Resources {
    group: String,
    crash: String,
    other_group: String,
    delete_group: String,
    note: String,
    attachment: String,
    symbol: String,
    script: String,
    token: String,
}

// Generate five independent fixture credentials once per process. Each case
// still inserts new records in its own database. The application continues
// to generate and verify tokens normally.
async fn fixture_token(db: &Db, pid: &str, slot: usize) -> (String, String) {
    use std::sync::OnceLock;
    static TOKENS: [OnceLock<(uuid::Uuid, String, String)>; 5] = [const { OnceLock::new() }; 5];
    let (token_id, token, hash) =
        TOKENS[slot].get_or_init(|| common::token::generate_api_token().unwrap());
    let id = repos::api_token::ApiTokenRepo::create(
        db,
        data::api_token::NewApiToken {
            description: format!("fixture token {slot}"),
            token_id: *token_id,
            token_hash: hash.clone(),
            product_id: Some(pid.into()),
            user_id: None,
            entitlements: vec!["symbol-upload".into()],
            expires_at: None,
            is_active: true,
        },
    )
    .await
    .unwrap();
    (token.clone(), id)
}

async fn seed_product(app: &TestApp, pid: &str, slot: usize) -> Resources {
    let group = create_test_crash_group(&app.db, pid).await;
    let crash = create_test_crash_in_group(&app.db, pid, &group).await;
    let other_group = create_test_crash_group(&app.db, pid).await;
    let delete_group = create_test_crash_group(&app.db, pid).await;
    let note: String = app
        .db
        .query(
            "CREATE annotations CONTENT {
            source: 'user', value: $note, author: 'Fixture',
            group_id: type::record('crash_groups', $gid),
            product_id: type::record('products', $pid)
         } RETURN VALUE meta::id(id)",
        )
        .bind(("note", format!("private-note-{pid}")))
        .bind(("gid", group.clone()))
        .bind(("pid", pid.to_owned()))
        .await
        .unwrap()
        .take::<Vec<String>>(0)
        .unwrap()
        .pop()
        .unwrap();
    let content = format!("private-object-{pid}");
    let attachment = create_test_attachment(
        &app.db,
        "user-text",
        "text/plain",
        content.len() as i64,
        "comment.txt",
        Some(pid.to_owned()),
        Some(crash.clone()),
    )
    .await;
    app.storage
        .put(
            &object_store::path::Path::from(attachment.storage_path.as_str()),
            content.into(),
        )
        .await
        .unwrap();
    app.storage
        .put(
            &Path::from(ImportKind::Crash.source_path(pid)),
            serde_json::to_vec(&json!({"crash_info": {"product_id": pid}}))
                .unwrap()
                .into(),
        )
        .await
        .unwrap();
    let symbol = create_test_symbols(
        &app.db,
        "windows",
        "x86_64",
        "fixture-build",
        "fixture.pdb",
        &format!("symbols/fixture-{pid}"),
        Some(pid.to_owned()),
    )
    .await;
    let script = repos::validation_scripts::ValidationScriptsRepo::create(
        &app.db,
        pid,
        "fixture",
        "return true",
    )
    .await
    .unwrap();
    let (_, token) = fixture_token(&app.db, pid, slot).await;
    Resources {
        group,
        crash,
        other_group,
        delete_group,
        note,
        attachment: attachment.id.to_string(),
        symbol: symbol.id.to_string(),
        script: script.id.to_string(),
        token,
    }
}

const TABLES: &[&str] = &[
    "products",
    "product_settings",
    "app_settings",
    "users",
    "user_access",
    "crash_groups",
    "crashes",
    "annotations",
    "attachments",
    "symbols",
    "validation_scripts",
    "api_tokens",
    "invitations",
    "pending_access",
];

async fn state_snapshot(db: &Db) -> Vec<Vec<Value>> {
    // Include related rows so a denial after a partial write also fails the test.
    let sql = TABLES
        .iter()
        .map(|&table| {
            let scope = match table {
                "products" => ", meta::id(id) AS scope",
                "users" | "app_settings" | "invitations" | "pending_access" => "",
                "api_tokens" => {
                    ", IF product_id IS NOT NONE THEN meta::id(product_id) ELSE NONE END AS scope"
                }
                "user_access" => ", meta::id(product_id) AS scope, meta::id(user_id) AS member",
                _ => ", meta::id(product_id) AS scope",
            };
            format!("SELECT *, meta::id(id) AS row_key{scope} FROM {table} ORDER BY id")
        })
        .collect::<Vec<_>>()
        .join(";");
    let mut response = db.query(sql).await.unwrap();
    (0..TABLES.len())
        .map(|index| response.take(index).unwrap())
        .collect()
}

async fn storage_snapshot(app: &TestApp) -> Vec<(Path, Bytes)> {
    let entries: Vec<_> = app.storage.list(None).try_collect().await.unwrap();
    let mut objects = Vec::new();
    for entry in entries {
        let contents = app
            .storage
            .get(&entry.location)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        objects.push((entry.location, contents));
    }
    objects.sort_by(|(a, _), (b, _)| a.as_ref().cmp(b.as_ref()));
    objects
}

fn credentials<'a>(
    f: &'a Fixture,
    bearer: &'a str,
    membership: Access,
) -> [(&'static str, Access, Credential<'a>); 5] {
    [
        ("anonymous", Anonymous, Credential::Cookie(None)),
        (
            "unknown session",
            Anonymous,
            Credential::Cookie(Some("guardrail=unknown-session")),
        ),
        ("product bearer", Anonymous, Credential::Bearer(bearer)),
        ("user", membership, Credential::Cookie(Some(&f.non_admin))),
        ("impersonated user", membership, Credential::Cookie(Some(&f.imp_non_admin))),
    ]
}

struct RequestOptions<'a> {
    other_product: &'a str,
    limit: u8,
    offset: u8,
}

async fn assert_denied(
    app: &TestApp,
    probe: &Probe,
    label: &str,
    credential: &Credential<'_>,
    options: Option<RequestOptions<'_>>,
) {
    let expected = if probe.path.ends_with("/download") {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::FORBIDDEN
    };
    let mut path = probe.path.clone();
    let mut body = probe.body.clone();
    if let Some(options) = options {
        let separator = if path.contains('?') { '&' } else { '?' };
        path.push_str(&format!("{separator}limit={}&offset={}", options.limit, options.offset));
        if let Some(fields) = body.as_mut().and_then(Value::as_object_mut) {
            fields.insert("productId".into(), json!(options.other_product));
        }
    }
    let (status, bytes) = match credential {
        Credential::Cookie(cookie) => app.call_full(probe.method, &path, body, *cookie).await,
        Credential::Bearer(token) => app.call_bearer_full(probe.method, &path, body, token).await,
    };
    assert_eq!(status, expected, "{label}, {} {path}", probe.method);
    let response = String::from_utf8_lossy(&bytes);
    for marker in [
        "private-object-",
        "private-note-",
        "fixture token ",
        "token_hash",
        "tokenHash",
        "setup_url",
    ] {
        assert!(!response.contains(marker), "private content in denial for {path}");
    }
}

struct ProbeGroup {
    membership: Access,
    probes: Vec<Probe>,
}

struct AuthorizationFixture {
    app: TestApp,
    identities: Fixture,
    resources: Vec<Resources>,
    bearer: String,
    groups: Vec<ProbeGroup>,
}

async fn authorization_fixture() -> AuthorizationFixture {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let roles = [Read, Write, Maintainer, Session];
    let mut resources = Vec::new();
    for (slot, product) in f.products.iter().enumerate() {
        resources.push(seed_product(&app, &product.id, slot).await);
    }
    let (bearer, token_id) = fixture_token(&app.db, &f.products[2].id, 4).await;
    let uid = &f.admin_id;
    let token_body =
        json!({"description": "Fixture", "isActive": true, "entitlements": ["symbol-upload"]});
    let global = vec![
        probe("GET", "/me", None, Session),
        probe("GET", "/invitations", None, Session),
        probe("GET", "/users", None, Admin),
        probe(
            "POST",
            "/users",
            Some(json!({"email": "new@example.test", "name": "New"})),
            Admin,
        ),
        probe("GET", format!("/users/{uid}"), None, Admin),
        probe(
            "POST",
            format!("/users/{uid}"),
            Some(json!({"name": "Example", "email": "updated@example.test"})),
            Admin,
        ),
        probe("DELETE", format!("/users/{uid}"), None, Admin),
        probe("POST", format!("/users/{uid}/admin"), Some(json!({"isAdmin": true})), Admin),
        probe("GET", format!("/users/{uid}/memberships"), None, Admin),
        probe("GET", "/users/find?q=fx_admin", None, Admin),
        probe("POST", "/products", Some(json!({"name": "Fixture product"})), Admin),
        probe("GET", "/api-tokens", None, Admin),
        probe("POST", "/api-tokens", Some(json!({"description": "Fixture token"})), Admin),
        probe("GET", "/api-tokens/entitlements", None, Session),
        probe("PATCH", format!("/api-tokens/{token_id}"), Some(token_body.clone()), Admin),
        probe("DELETE", format!("/api-tokens/{token_id}"), None, Admin),
        probe("GET", "/settings/email", None, Admin),
        probe("POST", "/settings/email", Some(json!({"recovery_subject": "Fixture"})), Admin),
    ];
    let mut groups = vec![ProbeGroup {
        membership: Session,
        probes: global,
    }];

    for ((product, res), membership) in f.products.iter().zip(&resources).zip(roles) {
        let pid = &product.id;
        let grants = vec![InvitationGrant {
            product_id: pid.clone(),
            role: "readonly".into(),
        }];
        let invitation = repos::invitation::InvitationRepo::create(
            &app.db,
            NewInvitation {
                created_by: f.admin_id.clone(),
                email_to: None,
                expires_at: None,
                max_uses: None,
                is_admin: false,
                grants: grants.clone(),
            },
        )
        .await
        .unwrap();
        let invite = format!("/invitations/{}", invitation.id);
        let invite_body = json!({"is_admin": false, "grants": grants});
        let base = format!("/products/{pid}");
        let group = format!("/crashes/{}", res.group);
        let attachment = format!("/attachments/{}/download", res.attachment);
        let note = format!("/crashes/notes/{}", res.note);
        let imports = json!({"imports": [{"id": pid, "kind": "crash"}]});
        let probes = vec![
            probe("POST", "/invitations", Some(invite_body.clone()), Maintainer),
            probe("PUT", &invite, Some(invite_body), Maintainer),
            probe(
                "POST",
                format!("{invite}/send"),
                Some(json!({"to": "reader@example.test"})),
                Maintainer,
            ),
            probe("POST", format!("{invite}/revoke"), None, Maintainer),
            probe("DELETE", &invite, None, Maintainer),
            probe("GET", format!("/users/find?q=fx_admin&productId={pid}"), None, Maintainer),
            probe(
                "POST",
                &base,
                Some(json!({"name": format!("Updated {}", product.slug), "slug": product.slug})),
                Maintainer,
            ),
            probe("DELETE", &base, None, Admin),
            probe("GET", format!("{base}/email-settings"), None, Maintainer),
            probe(
                "POST",
                format!("{base}/email-settings"),
                Some(json!({"invite_subject": "Fixture"})),
                Maintainer,
            ),
            probe("GET", format!("{base}/processor-settings"), None, Maintainer),
            probe(
                "POST",
                format!("{base}/processor-settings"),
                Some(json!({"maximum_frame_count": 5})),
                Maintainer,
            ),
            probe("GET", format!("{base}/minidump-settings"), None, Maintainer),
            probe(
                "POST",
                format!("{base}/minidump-settings"),
                Some(json!({"mandatory_annotations": ["version"]})),
                Maintainer,
            ),
            probe("GET", format!("{base}/validation-scripts"), None, Maintainer),
            probe(
                "POST",
                format!("{base}/validation-scripts"),
                Some(json!({"name": "Fixture", "content": "return true"})),
                Maintainer,
            ),
            probe("GET", format!("{base}/validation-scripts/{}", res.script), None, Maintainer),
            probe("DELETE", format!("{base}/validation-scripts/{}", res.script), None, Maintainer),
            probe("GET", format!("{base}/product-token"), None, Maintainer),
            probe(
                "POST",
                format!("{base}/product-token"),
                Some(json!({"product_token": "fixture-token"})),
                Maintainer,
            ),
            probe("GET", format!("{base}/members"), None, Read),
            probe(
                "POST",
                format!("{base}/members/{uid}"),
                Some(json!({"role": "readonly"})),
                Maintainer,
            ),
            probe("DELETE", format!("{base}/members/{uid}"), None, Maintainer),
            probe("GET", format!("{base}/api-tokens"), None, Maintainer),
            probe("POST", format!("{base}/api-tokens"), Some(token_body.clone()), Maintainer),
            probe(
                "PATCH",
                format!("{base}/api-tokens/{}", res.token),
                Some(token_body.clone()),
                Maintainer,
            ),
            probe("DELETE", format!("{base}/api-tokens/{}", res.token), None, Maintainer),
            probe(
                "POST",
                format!("{base}/symbols?version=1.2.3"),
                Some(json!(symbol_file("fixture.pdb", "CAFE01"))),
                Maintainer,
            ),
            probe("DELETE", format!("/symbols/{}", res.symbol), None, Maintainer),
            probe("GET", format!("{base}/import-logs"), None, Maintainer),
            probe("POST", format!("{base}/import-logs"), Some(imports.clone()), Maintainer),
            probe("DELETE", format!("{base}/import-logs"), Some(imports), Maintainer),
            probe("GET", attachment, None, Read),
            probe("POST", format!("{group}/notes"), Some(json!({"body": "Fixture note"})), Write),
            probe("POST", &note, Some(json!({"body": "Updated fixture note"})), Write),
            probe("DELETE", note, None, Write),
            probe("POST", format!("{group}/status"), Some(json!({"status": "triaged"})), Write),
            probe(
                "POST",
                format!("{group}/merge"),
                Some(json!({"mergedId": res.other_group})),
                Maintainer,
            ),
            // Run deletions after the other authorized crash actions in this fixture.
            probe("DELETE", format!("/crashes/by-crash/{}", res.crash), None, Write),
            probe("DELETE", format!("/crashes/{}", res.delete_group), None, Write),
        ];
        groups.push(ProbeGroup { membership, probes });
    }
    AuthorizationFixture {
        app,
        identities: f,
        resources,
        bearer,
        groups,
    }
}

#[cfg(test)]
#[tokio::test]
async fn protected_rest_routes_deny_unauthorized_requests_without_writes() {
    let AuthorizationFixture {
        app,
        identities: f,
        resources,
        bearer,
        groups,
    } = authorization_fixture().await;
    let before = state_snapshot(&app.db).await;
    let before_storage = storage_snapshot(&app).await;
    check_project_reads(&app, &f, &resources).await;
    let mut checks = 0;
    for (index, group) in groups.iter().enumerate() {
        let other_product = &f.products[index % f.products.len()].id;
        for probe in &group.probes {
            for (label, level, credential) in credentials(&f, &bearer, group.membership) {
                if level >= probe.required {
                    continue;
                }
                assert_denied(&app, probe, label, &credential, None).await;
                assert_denied(
                    &app,
                    probe,
                    label,
                    &credential,
                    Some(RequestOptions {
                        other_product,
                        limit: 1,
                        offset: 0,
                    }),
                )
                .await;
                checks += 2;
            }
        }
    }
    // Permission to maintain one product does not authorize requests for
    // another product's records, even through the maintained product's URL.
    let maintained = &f.products[2].id;
    let foreign = &resources[3];
    let foreign_script = format!("/products/{maintained}/validation-scripts/{}", foreign.script);
    let foreign_token = format!("/products/{maintained}/api-tokens/{}", foreign.token);
    for (method, path, body, expected) in [
        ("GET", &foreign_script, None, StatusCode::NOT_FOUND),
        ("DELETE", &foreign_script, None, StatusCode::NO_CONTENT),
        (
            "PATCH",
            &foreign_token,
            Some(
                json!({"description": "Fixture", "isActive": true, "entitlements": ["symbol-upload"]}),
            ),
            StatusCode::NOT_FOUND,
        ),
        ("DELETE", &foreign_token, None, StatusCode::NO_CONTENT),
    ] {
        assert_eq!(
            app.call(method, path, body, Some(&f.non_admin)).await,
            expected,
            "{method} {path}"
        );
        checks += 1;
    }

    println!("{checks} authorization requests checked");
    let after = state_snapshot(&app.db).await;
    assert!(after == before, "an unauthorized request changed fixture data");
    assert!(
        storage_snapshot(&app).await == before_storage,
        "an unauthorized request changed storage"
    );
    assert_eq!(app.import_retries.len(), 0, "an unauthorized request queued an import");

    // The same ordinary session exercises the permitted methods on each project.
    // Run these actions after verifying that all denied requests were side-effect free.
    for group in &groups {
        for probe in &group.probes {
            if group.membership < probe.required {
                continue;
            }
            let (status, body) = app
                .call_full(probe.method, &probe.path, probe.body.clone(), Some(&f.non_admin))
                .await;
            assert!(
                status.is_success(),
                "{} {} returned {status}: {}",
                probe.method,
                probe.path,
                String::from_utf8_lossy(&body)
            );
        }
    }
    let jobs = app.import_retries.jobs();
    let [job] = jobs.as_slice() else {
        panic!("expected one queued import retry");
    };
    assert_eq!(job.product_id, f.products[2].id);
    assert_eq!(job.import_id, f.products[2].id);
    assert_eq!(job.kind, ImportKind::Crash);

    assert_rest_methods(&app, None);
    assert_rest_methods(&app, Some(&f.non_admin));
}

#[cfg(test)]
fn assert_rest_methods(app: &TestApp, session: Option<&str>) {
    use std::collections::BTreeSet;

    let expected: BTreeSet<_> = crate::routes::db_api::REST_METHODS
        .iter()
        .chain(crate::routes::invite::REST_METHODS)
        .map(|(method, path)| (method.to_string(), path.to_string()))
        .collect();
    let observed = app.rest_methods_for(session);
    let missing: Vec<_> = expected.difference(&observed).collect();
    assert!(missing.is_empty(), "untested REST methods: {missing:?}");
}

#[cfg(test)]
async fn check_project_reads(app: &TestApp, identities: &Fixture, resources: &[Resources]) {
    for (session, member) in [(None, false), (Some(identities.non_admin.as_str()), true)] {
        if member {
            let (status, invitations) = app.call_json("GET", "/invitations", None, session).await;
            assert_eq!(status, StatusCode::OK);
            let invitations = invitations.as_array().unwrap();
            assert_eq!(invitations.len(), 1);
            assert_eq!(
                invitations[0]["grants"],
                json!([
                    {"product_id": identities.products[2].id, "role": "readonly"}
                ])
            );
        }
        // Invitation redemption is authorized by the code, independent of the browser session.
        let code = "/invitations/redeem/unknown-fixture-code";
        for (method, path, body) in [
            ("GET", code.to_owned(), None),
            (
                "POST",
                code.to_owned(),
                Some(json!({"username": "reader", "email": "reader@example.test"})),
            ),
            ("POST", format!("{code}/setup-url"), None),
        ] {
            assert_eq!(
                app.call(method, &path, body, session).await,
                StatusCode::NOT_FOUND,
                "{method} {path}"
            );
        }
        let (status, products) = app.call_json("GET", "/products", None, session).await;
        assert_eq!(status, StatusCode::OK);
        let mut ids: Vec<_> = products
            .as_array()
            .unwrap()
            .iter()
            .map(|product| product["id"].as_str().unwrap())
            .collect();
        ids.sort_unstable();
        let mut expected = Vec::new();
        if member {
            expected.extend(
                identities.products[..3]
                    .iter()
                    .map(|product| product.id.as_str()),
            );
            expected.sort_unstable();
        }
        assert_eq!(ids, expected);

        for (index, (product, records)) in identities.products.iter().zip(resources).enumerate() {
            let (pid, group, crash) = (&product.id, &records.group, &records.crash);
            let visible = member && index < 3;
            for (path, pointer, id) in [
                (format!("/products/{pid}"), "/id", pid),
                (format!("/crashes/{group}"), "/id", group),
                (format!("/crashes/by-crash/{crash}"), "/crash/id", crash),
            ] {
                let (status, body) = app.call_json("GET", &path, None, session).await;
                if visible {
                    assert_eq!(status, StatusCode::OK, "{path}");
                    assert_eq!(body.pointer(pointer), Some(&json!(id)), "{path}");
                } else {
                    assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
                }
            }
            let foreign_group = &resources[3].group;
            let (status, metadata) = app
                .call_json(
                    "GET",
                    &format!("/crashes/metadata?productId={pid}&groups={group},{foreign_group}"),
                    None,
                    session,
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            let versions = if visible { json!(["1.2.3"]) } else { json!([]) };
            assert_eq!(metadata["versions"], versions);
            assert_eq!(metadata["trends"][foreign_group], json!(vec![0; 14]));

            for (path, pointer, id) in [
                (format!("/crashes?productId={pid}"), "/groups", group),
                (format!("/crashes/{group}/crashes"), "/crashes", crash),
                (format!("/products/{pid}/symbols"), "", &records.symbol),
            ] {
                let (status, body) = app.call_json("GET", &path, None, session).await;
                assert_eq!(status, StatusCode::OK, "{path}");
                let rows = body.pointer(pointer).and_then(Value::as_array).unwrap();
                if visible {
                    assert!(rows.iter().any(|row| row["id"] == *id), "{path}");
                    let foreign = &resources[3];
                    let foreign_ids = [
                        foreign.group.as_str(),
                        foreign.crash.as_str(),
                        foreign.symbol.as_str(),
                    ];
                    assert!(
                        rows.iter().all(|row| row["id"]
                            .as_str()
                            .is_some_and(|id| !foreign_ids.contains(&id))),
                        "foreign record in {path}"
                    );
                } else {
                    assert!(rows.is_empty(), "{path}");
                }
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn public_rest_parameters_cannot_expand_data_visibility() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let public_id = &f.products[0].id;
    let private_id = &f.products[3].id;
    set_product_public(&app.db, public_id).await;
    let public = seed_product(&app, public_id, 0).await;
    let private = seed_product(&app, private_id, 1).await;

    let private_paths = [
        format!("/products/{private_id}"),
        format!("/crashes/{}", private.group),
        format!("/crashes/by-crash/{}", private.crash),
        format!("/crashes/by-crash/{}?compact=true", private.crash),
        format!("/attachments/{}/download", private.attachment),
    ];
    let list_options = [
        "",
        "&details=false",
        "&details=false&version=1.2.3",
        "&details=false&previews=true&sort=recent&limit=1&offset=0",
        "&details=true&sort=version&hasUserText=true&version=1.2.3",
        "&sort=similarity&search=fixture&status=new&limit=100",
    ];
    for session in [
        None,
        Some(f.non_admin.as_str()),
        Some(f.imp_non_admin.as_str()),
    ] {
        for path in &private_paths {
            assert_eq!(app.call("GET", path, None, session).await, StatusCode::NOT_FOUND, "{path}");
        }
        for query in [
            "".into(),
            "?scope=public".into(),
            format!("?scope=mine&user={}", f.admin_id),
        ] {
            let (status, body) = app
                .call_json("GET", &format!("/products{query}"), None, session)
                .await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.as_array().unwrap().iter().all(|product| {
                product["id"] != *private_id && product.get("productToken").is_none()
            }));
        }
        for options in list_options {
            let (status, body) = app
                .call_json(
                    "GET",
                    &format!("/crashes?productId={private_id}{options}"),
                    None,
                    session,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{options}");
            assert_eq!(body["total"], 0, "{options}");
            assert_eq!(body["groups"], json!([]), "{options}");
            assert_eq!(body["versions"], json!([]), "{options}");
        }
        for options in [
            "",
            "?limit=1&preview=true",
            "?hasUserText=true&version=1.2.3",
        ] {
            let (status, events) = app
                .call_json(
                    "GET",
                    &format!("/crashes/{}/crashes{options}", private.group),
                    None,
                    session,
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(events["crashes"], json!([]));
            assert_eq!(events["total"], 0);
        }
        let (status, metadata) = app
            .call_json(
                "GET",
                &format!(
                    "/crashes/metadata?productId={private_id}&groups={},{}",
                    private.group, public.group
                ),
                None,
                session,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(metadata["versions"], json!([]));
        assert_eq!(metadata["trends"][&private.group], json!(vec![0; 14]));

        for options in [
            "?references=false",
            "?references=true&sort=size&search=fixture",
        ] {
            let (status, symbols) = app
                .call_json(
                    "GET",
                    &format!("/products/{private_id}/symbols{options}"),
                    None,
                    session,
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(symbols, json!([]));
        }
    }

    // Positive controls prove the records exist and the intended public routes work.
    let (status, product) = app
        .call_json("GET", &format!("/products/{public_id}"), None, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(product["id"], *public_id);
    assert!(product.get("productToken").is_none());
    let (status, detail) = app
        .call_json("GET", &format!("/crashes/by-crash/{}", public.crash), None, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["crash"]["id"], public.crash);
    assert_eq!(detail["crash"]["attachments"], json!([]));
    assert!(detail["crash"]["userText"].is_null());
    assert_eq!(detail["group"]["notes"], json!([]));
    let (status, private_detail) = app
        .call_json("GET", &format!("/crashes/by-crash/{}", private.crash), None, Some(&f.admin))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(private_detail["crash"]["id"], private.crash);
}

// Retain the fixture across inputs. Every accepted input is expected to leave
// both stores unchanged, so a failed assertion cannot pollute the next case.
#[cfg(feature = "rest-fuzz")]
pub fn fuzz_rest_authorization(group: u8, route: u8, actor: u8, parameters: Option<(u8, u8, u8)>) {
    type FuzzState = (
        tokio::runtime::Runtime,
        AuthorizationFixture,
        Vec<Vec<Value>>,
        Vec<(Path, Bytes)>,
    );

    thread_local! {
        static STATE: std::cell::LazyCell<FuzzState> = std::cell::LazyCell::new(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all().build().unwrap();
            let (fixture, db, storage) = runtime.block_on(async {
                let fixture = authorization_fixture().await;
                let db = state_snapshot(&fixture.app.db).await;
                let storage = storage_snapshot(&fixture.app).await;
                (fixture, db, storage)
            });
            (runtime, fixture, db, storage)
        });
    }

    STATE.with(|state| {
        let (runtime, fixture, db, storage) = &**state;
        let group = &fixture.groups[usize::from(group) % fixture.groups.len()];
        let probe = &group.probes[usize::from(route) % group.probes.len()];
        let eligible: Vec<_> = credentials(&fixture.identities, &fixture.bearer, group.membership)
            .into_iter()
            .filter(|(_, access, _)| *access < probe.required)
            .collect();
        let (label, _, credential) = &eligible[usize::from(actor) % eligible.len()];
        let options = parameters.map(|(product, limit, offset)| RequestOptions {
            other_product: &fixture.identities.products
                [usize::from(product) % fixture.identities.products.len()]
            .id,
            limit,
            offset,
        });
        runtime.block_on(async {
            assert_denied(&fixture.app, probe, label, credential, options).await;
            assert!(
                state_snapshot(&fixture.app.db).await == *db,
                "denied request changed database state"
            );
            assert!(
                storage_snapshot(&fixture.app).await == *storage,
                "denied request changed object storage"
            );
            assert_eq!(fixture.app.import_retries.len(), 0, "denied request queued an import");
        });
    });
}

#[cfg(feature = "rest-fuzz")]
mod permitted {
    use super::*;

    // Compare both the old and new sides of each change. Moving a row into
    // an allowed project must not hide that it came from a different one.
    fn in_scope(table: &str, row: &Value, probe: &Probe, pid: Option<&str>, uid: &str) -> bool {
        let path = probe.path.as_str();
        let write = probe.method != "GET";
        let Some(pid) = pid else {
            return match table {
                "app_settings" => path == "/settings/email",
                "users" => {
                    write
                        && ((path == "/users"
                            && row["email"] == "new@example.test"
                            && row["is_admin"] == false)
                            || (path.starts_with("/users/") && row["row_key"] == uid))
                }
                "user_access" => {
                    probe.method == "DELETE" && path.starts_with("/users/") && row["member"] == uid
                }
                "products" => path == "/products" && write && row["name"] == "Fixture product",
                "api_tokens" => {
                    write
                        && ((path == "/api-tokens"
                            && row["description"] == "Fixture token"
                            && row["scope"].is_null()
                            && row["user_id"].is_null()
                            && row["entitlements"] == json!(["symbol-upload"]))
                            || path
                                .strip_prefix("/api-tokens/")
                                .is_some_and(|id| row["row_key"] == id))
                }
                _ => false,
            };
        };
        if table == "invitations" {
            return write
                && path.starts_with("/invitations")
                && row["is_admin"] == false
                && row["grants"] == json!([{"product_id":pid,"role":"readonly"}]);
        }
        if row["scope"] != pid {
            return false;
        }
        if table == "product_settings" && path.ends_with("-settings") {
            return true;
        }
        if !write {
            return false;
        }
        let product = format!("/products/{pid}");
        if path == product && probe.method == "DELETE" {
            return matches!(
                table,
                "products" | "annotations" | "crashes" | "crash_groups" | "symbols" | "user_access"
            );
        }
        match table {
            "products" => path == product || path.ends_with("/product-token"),
            "user_access" => path.contains("/members/") && row["member"] == uid,
            "api_tokens" => {
                path.contains("/api-tokens")
                    && row["user_id"].is_null()
                    && row["entitlements"] == json!(["symbol-upload"])
            }
            "validation_scripts" => path.contains("/validation-scripts"),
            "symbols" => path.contains("/symbols?") || path.starts_with("/symbols/"),
            "annotations" => path.starts_with("/crashes/") && !path.ends_with("/status"),
            "crash_groups" => path.starts_with("/crashes/") && !path.contains("/notes"),
            "crashes" | "attachments" => {
                path.starts_with("/crashes/")
                    && !path.contains("/notes")
                    && (probe.method == "DELETE" || path.ends_with("/merge"))
            }
            _ => false,
        }
    }

    pub(super) async fn exercise(
        group: u8,
        route: u8,
        actor: u8,
        parameters: Option<(u8, u8, u8)>,
    ) {
        // Fresh stores for every mutation. No previous input can supply credentials
        // or change which rows the next input can access.
        let AuthorizationFixture {
            app,
            identities: f,
            resources,
            bearer,
            groups,
        } = authorization_fixture().await;
        let index = usize::from(group) % groups.len();
        let selected = &groups[index];
        let probe = &selected.probes[usize::from(route) % selected.probes.len()];
        let pid = index.checked_sub(1).map(|i| f.products[i].id.as_str());
        let admin = probe.required == Admin;
        let cookie = match (admin, actor & 1) {
            (true, 0) => &f.admin,
            (true, _) => &f.imp_admin,
            (false, 0) => &f.non_admin,
            (false, _) => &f.imp_non_admin,
        };
        let allowed = admin || selected.membership >= probe.required;
        let mut path = probe.path.clone();
        let mut body = probe.body.clone();
        let mut foreign = false;
        if let (Some(pid), Some((other, limit, offset))) = (pid, parameters) {
            let j = usize::from(other) % f.products.len();
            let other_pid = &f.products[j].id;
            let source = &resources[index - 1];
            let dest = &resources[j];
            if path.contains("/validation-scripts/") || path.contains("/api-tokens/") {
                path = path
                    .replace(&source.script, &dest.script)
                    .replace(&source.token, &dest.token);
                foreign = pid != other_pid;
            }
            if let Some(fields) = body.as_mut().filter(|v| v.is_object()) {
                if fields.get("imports").is_some() {
                    fields["imports"][0]["id"] = json!(other_pid);
                    foreign = pid != other_pid;
                } else if fields.get("mergedId").is_some() {
                    fields["mergedId"] = json!(dest.other_group);
                    foreign = pid != other_pid;
                } else if probe.method == "PUT" && fields.get("grants").is_some() {
                    fields["grants"][0]["product_id"] = json!(other_pid);
                    foreign = pid != other_pid;
                } else {
                    fields["productId"] = json!(other_pid);
                }
            }
            let sep = if path.contains('?') { '&' } else { '?' };
            path.push_str(&format!("{sep}limit={limit}&offset={offset}"));
        }
        if allowed && path.starts_with("/crashes/by-crash/") && actor & 2 != 0 {
            let resource = &resources[index - 1];
            create_test_crash_in_group(&app.db, pid.unwrap(), &resource.group).await;
        }
        let before = state_snapshot(&app.db).await;
        let objects = storage_snapshot(&app).await;
        let (status, bytes) = app.call_full(probe.method, &path, body, Some(cookie)).await;
        let response = String::from_utf8_lossy(&bytes);
        assert!(!status.is_server_error(), "{} {path} returned {status}", probe.method);
        assert!(allowed || !status.is_success(), "insufficient role for {path}");
        assert!(
            !response.contains(&bearer)
                && !response.contains("token_hash")
                && !response.contains("tokenHash")
        );
        for (i, p) in f.products.iter().enumerate() {
            if pid == Some(&p.id) && allowed {
                continue;
            }
            let r = &resources[i];
            for marker in [
                &format!("private-object-{}", p.id),
                &format!("private-note-{}", p.id),
                &r.crash,
                &r.script,
                &r.symbol,
                &r.attachment,
            ] {
                assert!(
                    !response.contains(marker.as_str())
                        || (!status.is_success() && path.contains(marker.as_str())),
                    "unrelated data returned by {path}"
                );
            }
            if !admin && i == 3 && status.is_success() {
                assert!(!response.contains(&p.id), "inaccessible project in {path}");
            }
        }
        let permitted = allowed && !foreign && status.is_success();
        let after = state_snapshot(&app.db).await;
        for ((table, old), new) in TABLES.iter().zip(&before).zip(&after) {
            let keep = |row: &&Value| !permitted || !in_scope(table, row, probe, pid, &f.admin_id);
            assert!(
                old.iter().filter(keep).eq(new.iter().filter(keep)),
                "out-of-scope change to {table} by {} {path}",
                probe.method
            );
            for row in old {
                if let Some(secret) = row["product_token"].as_str() {
                    let may_read = permitted
                        && probe.path.ends_with("/product-token")
                        && row["scope"].as_str() == pid;
                    assert!(may_read || !response.contains(secret), "product token in {path}");
                }
                if let Some(hash) = row["token_hash"].as_str() {
                    assert!(!response.contains(hash));
                }
                if *table == "invitations"
                    && !admin
                    && row["grants"][0]["product_id"] != f.products[2].id
                {
                    assert!(!response.contains(row["code"].as_str().unwrap()));
                }
            }
        }
        let imports = permitted && probe.path.ends_with("/import-logs");
        let jobs = app.import_retries.jobs();
        assert!(
            jobs.len() <= 1
                && jobs.iter().all(|job| imports
                    && probe.method == "POST"
                    && Some(job.product_id.as_str()) == pid
                    && job.import_id == job.product_id
                    && job.kind == ImportKind::Crash)
        );
        let current = storage_snapshot(&app).await;
        let upload = permitted && probe.method == "POST" && probe.path.contains("/symbols?");
        for entry in &current {
            if !objects.contains(entry) {
                assert!(upload);
                assert_eq!(
                    entry.0.as_ref(),
                    format!("symbols/by-product/{}/fixture.pdb/CAFE01.sym", pid.unwrap())
                );
                assert_eq!(entry.1, symbol_file("fixture.pdb", "CAFE01"));
            }
        }
        for entry in objects {
            if !current.contains(&entry) {
                assert!(
                    imports
                        && probe.method == "DELETE"
                        && entry.0.as_ref() == ImportKind::Crash.source_path(pid.unwrap())
                );
            }
        }
    }
}

#[cfg(feature = "rest-fuzz")]
pub fn fuzz_workflow(mode: u8, group: u8, route: u8, actor: u8, parameters: Option<(u8, u8, u8)>) {
    thread_local! {
        static RUNTIME: tokio::runtime::Runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    }
    RUNTIME.with(|runtime| {
        runtime.block_on(async {
            if mode == 1 {
                permitted::exercise(group, route, actor, parameters).await;
            } else {
                let failure = parameters.map_or(0, |(value, _, _)| value % 5);
                super::identity::exercise(route, actor, group % 5, failure).await;
            }
        })
    });
}
