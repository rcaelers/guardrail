use super::common::*;

// ---------------------------------------------------------------------------
// Tests: symbol upload (product-maintainer)
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route                          |
// | ------ | ------------------------------ |
// | POST   | /products/{product_id}/symbols |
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
async fn test_upload_symbol_all_contexts() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    assert_product_maintainer(
        &app,
        &f,
        "POST",
        |pid| format!("/products/{pid}/symbols?version=1.2.3&replace=true"),
        |_| Some(json!(symbol_file("crash.pdb", "B001"))),
        StatusCode::OK,
    )
    .await;
}

// API calls:
// | Method | Route                |
// | ------ | -------------------- |
// | DELETE | /symbols/{symbol_id} |
// Cases:
// | Case                                   | Expected |
// | -------------------------------------- | -------- |
// | no_session                             | 403      |
// | admin with nonexistent symbol          | 404      |
// | non_admin with nonexistent symbol      | 404      |
// | non_admin with read-write product role | 403      |
// | non_admin with maintainer product role | 204      |
#[tokio::test]
async fn test_delete_symbol_requires_session() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    assert_session_only_not_forbidden(&app, &f, "DELETE", "/symbols/nonexistent", None).await;

    let rw_symbol = testware::create_test_symbols(
        &app.db,
        "linux",
        "x86_64",
        "rw-build",
        "rw-module",
        "symbols/rw",
        Some(f.products[1].id.clone()),
    )
    .await;
    assert_eq!(
        app.call("DELETE", &format!("/symbols/{}", rw_symbol.id), None, Some(&f.non_admin))
            .await,
        StatusCode::FORBIDDEN,
        "read-write users cannot delete symbols"
    );

    let maint_symbol = testware::create_test_symbols(
        &app.db,
        "linux",
        "x86_64",
        "maint-build",
        "maint-module",
        "symbols/maint",
        Some(f.products[2].id.clone()),
    )
    .await;
    assert_eq!(
        app.call("DELETE", &format!("/symbols/{}", maint_symbol.id), None, Some(&f.non_admin))
            .await,
        StatusCode::NO_CONTENT,
        "maintainers can delete symbols"
    );
}

// ---------------------------------------------------------------------------
// Tests: symbol read endpoint with filters
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route                                         |
// | ------ | --------------------------------------------- |
// | GET    | /products/{product_id}/symbols                |
// | GET    | /products/{product_id}/symbols?search={query} |
// | GET    | /products/{product_id}/symbols?arch={arch}    |
// | GET    | /products/{product_id}/symbols?sort={sort}    |
// Cases:
// | Case                        | Expected |
// | --------------------------- | -------- |
// | plain list as admin         | 200      |
// | read-only member sees row   | 200      |
// | no-session private product  | empty    |
// | no-session public product   | sees row |
// | search filter as admin      | 200      |
// | arch=x86_64 filter as admin | 200      |
// | arch=all filter as admin    | 200      |
// | sort=name as admin          | 200      |
// | sort=size as admin          | 200      |
#[tokio::test]
async fn test_list_symbols() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id; // maintainer product

    // Seed one symbol
    app.call(
        "POST",
        &format!("/products/{pid}/symbols?version=1.2.3"),
        Some(json!(symbol_file("app.pdb", "ABCD1"))),
        Some(&f.admin),
    )
    .await;

    let base = format!("/products/{pid}/symbols");
    // plain list
    assert_eq!(app.call("GET", &base, None, Some(&f.admin)).await, StatusCode::OK);
    let (status, readonly_symbols) = app.call_json("GET", &base, None, Some(&f.non_admin)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        readonly_symbols
            .as_array()
            .expect("symbols response should be an array")
            .len(),
        1,
        "read-only-or-better user should see private product symbols"
    );
    let (status, anonymous_private_symbols) = app.call_json("GET", &base, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        anonymous_private_symbols
            .as_array()
            .expect("symbols response should be an array")
            .is_empty(),
        "anonymous users must not see private product symbols"
    );

    app.db
        .query("UPDATE type::record('products', $pid) SET public = true")
        .bind(("pid", pid.to_string()))
        .await
        .expect("mark symbol product public failed");
    let (status, anonymous_public_symbols) = app.call_json("GET", &base, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        anonymous_public_symbols
            .as_array()
            .expect("symbols response should be an array")
            .len(),
        1,
        "anonymous users can see public product symbols"
    );
    // search filter
    assert_eq!(
        app.call("GET", &format!("{base}?search=app"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    // arch filter
    assert_eq!(
        app.call("GET", &format!("{base}?arch=x86_64"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    assert_eq!(
        app.call("GET", &format!("{base}?arch=all"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    // sort variants
    assert_eq!(
        app.call("GET", &format!("{base}?sort=name"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    assert_eq!(
        app.call("GET", &format!("{base}?sort=size"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
}

// ---------------------------------------------------------------------------
// Tests: db_api – list_symbols format / sort variants
// ---------------------------------------------------------------------------

// API calls:
// | Method | Route                                          |
// | ------ | ---------------------------------------------- |
// | GET    | /products/{product_id}/symbols?format={format} |
// | GET    | /products/{product_id}/symbols?sort={sort}     |
// | GET    | /products/{product_id}/symbols                 |
// Cases:
// | Case                     | Expected |
// | ------------------------ | -------- |
// | format=Breakpad as admin | 200      |
// | format=unknown as admin  | 200      |
// | sort=name as admin       | 200      |
// | sort=size as admin       | 200      |
// | default sort as admin    | 200      |
#[tokio::test]
async fn test_list_symbols_format_sort() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id; // products[2]: non_admin has maintainer role

    // Create two symbols with the same name but different build IDs so the
    // then_with() comparator in the "name" sort fires (same name → compare version).
    testware::create_test_symbols(
        &app.db,
        "linux",
        "x86_64",
        "build1",
        "libfoo",
        "syms/foo1",
        Some(pid.clone()),
    )
    .await;
    testware::create_test_symbols(
        &app.db,
        "linux",
        "arm64",
        "build2",
        "libfoo",
        "syms/foo2",
        Some(pid.clone()),
    )
    .await;

    let base = format!("/products/{pid}/symbols");

    // format filter ("Breakpad" is the hardcoded format in SYMBOL_PROJ)
    assert_eq!(
        app.call("GET", &format!("{base}?format=Breakpad"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    assert_eq!(
        app.call("GET", &format!("{base}?format=unknown"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );

    // Sort by name (comparator needs 2+ elements)
    assert_eq!(
        app.call("GET", &format!("{base}?sort=name"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    // Sort by size
    assert_eq!(
        app.call("GET", &format!("{base}?sort=size"), None, Some(&f.admin))
            .await,
        StatusCode::OK
    );
    // Default sort (uploadedAt)
    assert_eq!(app.call("GET", &base, None, Some(&f.admin)).await, StatusCode::OK);
}

/// Like `create_test_crash_in_group`, but stamps a `report.modules` entry
/// (debug_file + debug_id, exactly as minidump-processor emits per loaded
/// module) matching a specific symbol upload, so `referencedBy` counts it.
async fn create_test_crash_in_group_with_module(
    db: &Db,
    product_id: &str,
    group_id: &str,
    debug_file: &str,
    debug_id: &str,
) -> String {
    let cid = uuid::Uuid::new_v4().to_string().replace('-', "");
    db.query(
        "CREATE type::record('crashes', $cid) CONTENT {
            product_id: type::record('products', $pid),
            group_id:   type::record('crash_groups', $gid),
            fingerprint: 'test-fp',
            report: {
                title:    'Test crash',
                topFrame: 'main()',
                version:  '1.2.3',
                platform: 'linux',
                modules: [{ debug_file: $debug_file, debug_id: $debug_id }]
            },
            created_at: time::now(),
            updated_at: time::now()
        }",
    )
    .bind(("cid", cid.clone()))
    .bind(("pid", product_id.to_string()))
    .bind(("gid", group_id.to_string()))
    .bind(("debug_file", debug_file.to_string()))
    .bind(("debug_id", debug_id.to_string()))
    .await
    .expect("create_test_crash_in_group_with_module failed");
    cid
}

// API calls:
// | Method | Route                          |
// | ------ | ------------------------------ |
// | GET    | /products/{product_id}/symbols |
// Verifies `referencedBy` reflects the number of distinct crash groups whose
// crashes loaded that exact (debug_file, debug_id) build, not merely a
// hardcoded zero.
#[tokio::test]
async fn test_list_symbols_referenced_by() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id; // maintainer product

    let (_, app_pdb) = app
        .call_json(
            "POST",
            &format!("/products/{pid}/symbols?version=1.2.3"),
            Some(json!(symbol_file("app.pdb", "ABCD1"))),
            Some(&f.admin),
        )
        .await;
    let app_debug_id = app_pdb["debugId"]
        .as_str()
        .expect("app.pdb debugId")
        .to_string();
    app.call(
        "POST",
        &format!("/products/{pid}/symbols?version=1.2.3"),
        Some(json!(symbol_file("unused.pdb", "ABCD2"))),
        Some(&f.admin),
    )
    .await;

    // Two distinct groups loaded this exact build of "app.pdb"; the second
    // has two crashes, which must still count as one referencing group.
    let g1 = create_test_crash_group(&app.db, pid).await;
    create_test_crash_in_group_with_module(&app.db, pid, &g1, r"C:\build\app.pdb", &app_debug_id)
        .await;

    let g2 = create_test_crash_group(&app.db, pid).await;
    create_test_crash_in_group_with_module(&app.db, pid, &g2, "app.pdb", &app_debug_id).await;
    create_test_crash_in_group_with_module(&app.db, pid, &g2, "app.pdb", &app_debug_id).await;

    let (status, symbols_without_references) = app
        .call_json(
            "GET",
            &format!("/products/{pid}/symbols?references=false"),
            None,
            Some(&f.admin),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let app_pdb_without_references = symbols_without_references
        .as_array()
        .expect("symbols response should be an array")
        .iter()
        .find(|s| s["name"] == "app.pdb")
        .expect("app.pdb symbol missing");
    assert_eq!(
        app_pdb_without_references["referencedBy"], 0,
        "the fast list must skip reference counting"
    );

    let (status, symbols) =
        app.call_json("GET", &format!("/products/{pid}/symbols"), None, Some(&f.admin)).await;
    assert_eq!(status, StatusCode::OK);
    let symbols = symbols.as_array().expect("symbols response should be an array");

    let app_pdb = symbols.iter().find(|s| s["name"] == "app.pdb").expect("app.pdb symbol missing");
    assert_eq!(app_pdb["referencedBy"], 2, "two distinct groups loaded this build of app.pdb");

    let unused_pdb = symbols
        .iter()
        .find(|s| s["name"] == "unused.pdb")
        .expect("unused.pdb symbol missing");
    assert_eq!(unused_pdb["referencedBy"], 0, "no crashes reference unused.pdb");
}

// Regression test: two separate uploads can share the same module name
// (e.g. rebuilding "workrave.pdb" without bumping the version) but get
// distinct debug_ids. A crash that loaded only the first build must not be
// counted against the second upload's row just because the names match.
#[tokio::test]
async fn test_list_symbols_referenced_by_distinguishes_same_name_different_build() {
    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id; // maintainer product

    let (_, build_a) = app
        .call_json(
            "POST",
            &format!("/products/{pid}/symbols?version=1.2.3"),
            Some(json!(symbol_file("workrave.pdb", "ABCD3"))),
            Some(&f.admin),
        )
        .await;
    let (_, build_b) = app
        .call_json(
            "POST",
            &format!("/products/{pid}/symbols?version=1.2.3"),
            Some(json!(symbol_file("workrave.pdb", "ABCD4"))),
            Some(&f.admin),
        )
        .await;
    let debug_id_a = build_a["debugId"].as_str().expect("build_a debugId").to_string();
    let debug_id_b = build_b["debugId"].as_str().expect("build_b debugId").to_string();
    assert_ne!(debug_id_a, debug_id_b, "each upload gets its own build id");

    // Only one group loaded build A; build B was never involved in any crash.
    let g1 = create_test_crash_group(&app.db, pid).await;
    create_test_crash_in_group_with_module(&app.db, pid, &g1, "workrave.pdb", &debug_id_a).await;

    let (status, symbols) =
        app.call_json("GET", &format!("/products/{pid}/symbols"), None, Some(&f.admin)).await;
    assert_eq!(status, StatusCode::OK);
    let symbols = symbols.as_array().expect("symbols response should be an array");

    let row_a = symbols
        .iter()
        .find(|s| s["debugId"] == debug_id_a)
        .expect("build_a symbol missing");
    let row_b = symbols
        .iter()
        .find(|s| s["debugId"] == debug_id_b)
        .expect("build_b symbol missing");
    assert_eq!(row_a["referencedBy"], 1, "build_a was loaded by one crash group");
    assert_eq!(
        row_b["referencedBy"], 0,
        "build_b shares a name with build_a but is a different build and was never loaded"
    );
}

#[tokio::test]
async fn upload_stores_real_breakpad_bytes_and_confirms_replacement() {
    use object_store::{ObjectStoreExt, path::Path};

    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id;
    let url = format!(
        "/products/{pid}/symbols?version=1.11.6&channel=stable&commit=3097212&buildTag=release"
    );
    let bytes = include_str!("../../../../../dev/crash.sym");
    let file = Some(json!(bytes));
    let user = Some(f.non_admin.as_str());
    let (status, row) = app.call_json("POST", &url, file, user).await;
    assert_eq!(status, StatusCode::OK);
    let id = row["id"].as_str().unwrap();
    let debug = "EE9E2672A6863B084C4C44205044422E1";
    assert_eq!(row["debugId"], debug);
    assert_eq!(row["name"], "crash.pdb");
    assert_eq!(row["arch"], "x86_64");
    assert_eq!(row["version"], "1.11.6");
    assert_eq!(row["channel"], "stable");
    assert_eq!(row["commit"], "3097212");
    assert_eq!(row["buildTag"], "release");
    let path = Path::from(format!("symbols/by-product/{pid}/crash.pdb/{debug}.sym"));
    let other =
        Path::from(format!("symbols/by-product/{}/crash.pdb/{debug}.sym", f.products[0].id));
    let shared = Path::from(format!("symbols/crash.pdb-{debug}"));
    for key in [&other, &shared] {
        app.storage.put(key, "untouched".into()).await.unwrap();
    }
    let replacement = symbol_file("crash.pdb", debug);
    let body = Some(json!(replacement));
    assert_eq!(app.call("POST", &url, body.clone(), user).await, StatusCode::CONFLICT);
    assert_eq!(app.storage.get(&path).await.unwrap().bytes().await.unwrap(), bytes);
    let (status, new) = app
        .call_json("POST", &format!("{url}&replace=true"), body, user)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(new["id"], id);
    assert_eq!(app.storage.get(&path).await.unwrap().bytes().await.unwrap(), replacement);
    let (_, rows) = app
        .call_json("GET", &format!("/products/{pid}/symbols"), None, user)
        .await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(
        app.call("DELETE", &format!("/symbols/{id}"), None, user)
            .await,
        StatusCode::NO_CONTENT
    );
    assert!(matches!(
        app.storage.head(&path).await,
        Err(object_store::Error::NotFound { .. })
    ));
    for key in [&other, &shared] {
        assert_eq!(app.storage.get(key).await.unwrap().bytes().await.unwrap(), "untouched");
    }
}

#[tokio::test]
async fn invalid_uploads_leave_no_rows_or_files() {
    use futures::StreamExt;
    use object_store::ObjectStore;

    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id;
    let user = Some(f.non_admin.as_str());
    let url = format!("/products/{pid}/symbols");
    let upload = format!("{url}?version=1.11.6");
    assert_eq!(
        app.call("POST", &upload, Some(json!({"name":"workrave.pdb"})), user)
            .await,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        app.call("POST", &url, Some(json!(symbol_file("workrave.pdb", "AB01"))), user)
            .await,
        StatusCode::BAD_REQUEST
    );
    for invalid in [
        "Microsoft C/C++ MSF 7.00".to_owned(),
        "MODULE windows x86_64 AB01 workrave.pdb\n".to_owned(),
        symbol_file("../workrave.pdb", "AB01"),
        symbol_file("workrave.pdb", "invalid"),
    ] {
        assert_eq!(
            app.call("POST", &upload, Some(json!(invalid)), user).await,
            StatusCode::BAD_REQUEST
        );
    }
    // Send a stream without a declared length, as the SvelteKit proxy does.
    let chunk = axum::body::Bytes::from(vec![0u8; 1024 * 1024]);
    let stream =
        futures::stream::iter((0..65).map(move |_| Ok::<_, std::io::Error>(chunk.clone())));
    let request = Request::builder()
        .method("POST")
        .uri(&upload)
        .header("origin", TEST_ORIGIN)
        .header("cookie", f.non_admin.as_str())
        .header("content-type", "application/octet-stream")
        .body(Body::from_stream(stream))
        .unwrap();
    assert_eq!(app.send(request).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(app.storage.list(None).next().await.is_none());
    assert_eq!(app.call_json("GET", &url, None, user).await.1, json!([]));
}

#[tokio::test]
async fn replacing_an_automated_upload_keeps_shared_bytes_intact() {
    use object_store::{ObjectStoreExt, path::Path};

    let app = TestApp::new().await;
    let f = Fixture::setup(&app).await;
    let pid = &f.products[2].id;
    let shared = "symbols/workrave.pdb-AB01";
    let original = testware::create_test_symbols(
        &app.db,
        "windows",
        "x86_64",
        "AB01",
        "workrave.pdb",
        shared,
        Some(pid.clone()),
    )
    .await;
    app.storage
        .put(&Path::from(shared), "shared".into())
        .await
        .unwrap();
    let url = format!("/products/{pid}/symbols?version=1.11.6");
    let file = symbol_file("workrave.pdb", "AB01").replace('\n', "\r\n");
    let user = Some(f.non_admin.as_str());
    assert_eq!(app.call("POST", &url, Some(json!(file)), user).await, StatusCode::CONFLICT);
    let (status, row) = app
        .call_json("POST", &format!("{url}&replace=true"), Some(json!(file)), user)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(row["id"], original.id);
    let new_path = Path::from(format!("symbols/by-product/{pid}/workrave.pdb/AB01.sym"));
    assert_eq!(
        app.storage
            .get(&new_path)
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        file
    );
    assert_eq!(
        app.storage
            .get(&Path::from(shared))
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        "shared"
    );
}
