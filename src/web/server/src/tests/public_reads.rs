//! Public REST responses may contain diagnostic summaries, while private records
//! and reporter data require a product role.

use super::common::*;
use object_store::{ObjectStoreExt, path::Path};
use serde_json::Value;
use testware::create_test_symbols;

const PRIVATE_MARKER: &str = "fixture-sensitive";
const PUBLIC_VERSION: &str = "1.2.3";
const PRIVATE_VERSION: &str = "4.5.6";
const MEMBER_VERSION: &str = "7.8.9";

fn sensitive_value(version: &str, field: &str) -> String {
    format!("{PRIVATE_MARKER}-{version}-{field}")
}

struct Records {
    group: String,
    crash: String,
    symbol: String,
    user_text: String,
    log: String,
}

async fn seed_records(app: &TestApp, product: &str, version: &str) -> Records {
    let group = create_test_crash_group(&app.db, product).await;
    let crash = create_test_crash_in_group(&app.db, product, &group).await;
    app.db
        .query(
            "UPDATE type::record('crashes', $cid) SET report.version = $version,
                report.user = $reporter, report.logs = $logs, report.userText = $text,
                report.crash_info = { type: 'SIGSEGV', assertion: $note },
                report.mac_boot_args = $note;
             UPDATE type::record('crash_groups', $gid) SET count = 1;
             CREATE annotations CONTENT {
                source: 'submission', key: 'Email', value: $reporter,
                crash_id: type::record('crashes', $cid), product_id: type::record('products', $pid)
             };
             CREATE annotations CONTENT {
                source: 'user', author: 'Fixture', value: $note,
                group_id: type::record('crash_groups', $gid), product_id: type::record('products', $pid)
             };",
        )
        .bind(("cid", crash.clone()))
        .bind(("gid", group.clone()))
        .bind(("pid", product.to_owned()))
        .bind(("version", version.to_owned()))
        .bind(("reporter", sensitive_value(version, "reporter@example.test")))
        .bind(("logs", sensitive_value(version, "log")))
        .bind(("text", sensitive_value(version, "user-text")))
        .bind(("note", sensitive_value(version, "note")))
        .await
        .unwrap()
        .check()
        .unwrap();
    let mut attachments = Vec::new();
    for (name, filename, field) in [
        ("user-text", "comment.txt", "user-text"),
        ("workrave.log", "workrave.log", "log"),
    ] {
        let content = sensitive_value(version, field);
        let attachment = create_test_attachment(
            &app.db,
            name,
            "text/plain",
            i64::try_from(content.len()).unwrap(),
            &sensitive_value(version, filename),
            Some(product.to_owned()),
            Some(crash.clone()),
        )
        .await;
        app.storage
            .put(&Path::from(attachment.storage_path.as_str()), content.into())
            .await
            .unwrap();
        attachments.push(attachment.id.to_string());
    }
    let symbol = create_test_symbols(
        &app.db,
        "windows",
        "x86_64",
        "fixture-build",
        "workrave.pdb",
        &sensitive_value(version, "symbol-path"),
        Some(product.to_owned()),
    )
    .await;
    let [user_text, log] = attachments.try_into().unwrap();
    Records {
        group,
        crash,
        symbol: symbol.id.to_string(),
        user_text,
        log,
    }
}

struct ReadProbe {
    path: String,
    status: StatusCode,
    fields: Vec<(String, Value)>,
}

impl ReadProbe {
    fn with_fields(path: String, fields: &[(&str, Value)]) -> Self {
        Self {
            path,
            status: StatusCode::OK,
            fields: fields
                .iter()
                .map(|(key, value)| ((*key).into(), value.clone()))
                .collect(),
        }
    }

    fn hidden(path: String) -> Self {
        Self {
            path,
            status: StatusCode::NOT_FOUND,
            fields: Vec::new(),
        }
    }
}

fn hidden_project_probes(product: &str, records: &Records, visible_group: &str) -> Vec<ReadProbe> {
    let group = &records.group;
    let crash = &records.crash;
    let mut metadata = ReadProbe::with_fields(
        format!("/crashes/metadata?productId={product}&groups={visible_group},{group}"),
        &[("/versions", json!([]))],
    );
    for group in [visible_group, group] {
        metadata
            .fields
            .push((format!("/trends/{group}"), json!(vec![0; 14])));
    }
    let mut probes = vec![
        ReadProbe::hidden(format!("/products/{product}")),
        ReadProbe::hidden(format!("/crashes/{group}")),
        metadata,
    ];
    for options in ["", "&details=false&previews=true&sort=recent&limit=1"] {
        probes.push(ReadProbe::with_fields(
            format!("/crashes?productId={product}{options}"),
            &[
                ("/total", json!(0)),
                ("/groups", json!([])),
                ("/versions", json!([])),
            ],
        ));
    }
    for query in ["", "?preview=true&limit=1&offset=0"] {
        probes.push(ReadProbe::with_fields(
            format!("/crashes/{group}/crashes{query}"),
            &[("/total", json!(0)), ("/crashes", json!([]))],
        ));
    }
    for query in ["", "?compact=true"] {
        probes.push(ReadProbe::hidden(format!("/crashes/by-crash/{crash}{query}")));
    }
    for query in ["?references=false", "?references=true&search=workrave"] {
        probes.push(ReadProbe::with_fields(
            format!("/products/{product}/symbols{query}"),
            &[("", json!([]))],
        ));
    }
    for attachment in [&records.log, &records.user_text] {
        probes.push(ReadProbe::hidden(format!("/attachments/{attachment}/download")));
    }
    probes
}

struct PublicReads {
    app: TestApp,
    probes: Vec<ReadProbe>,
    restricted_values: Vec<String>,
    outsider: String,
    impersonated_outsider: String,
    member: String,
    member_probes: Vec<ReadProbe>,
    member_restricted_values: Vec<String>,
    member_project: Records,
    public: Records,
    private: Records,
    admin: String,
}

impl PublicReads {
    async fn new() -> Self {
        let app = TestApp::new().await;
        let product = create_test_product(&app.db).await;
        let private_product = create_test_product(&app.db).await;
        let member_product = create_test_product(&app.db).await;
        set_product_public(&app.db, &product.id).await;
        let public = seed_records(&app, &product.id, PUBLIC_VERSION).await;
        let private = seed_records(&app, &private_product.id, PRIVATE_VERSION).await;
        let member_project = seed_records(&app, &member_product.id, MEMBER_VERSION).await;
        let outsider = create_test_user(&app.db, "read_outsider", false).await;
        let member = create_test_user(&app.db, "read_member", false).await;
        let admin = create_test_user(&app.db, "read_admin", true).await;
        grant_product_role(&app.db, &member.id, &member_product.id, "readonly").await;
        let impersonated_outsider = app
            .make_session(json!({"user_id": outsider.id, "real_user_id": admin.id}))
            .await;
        let outsider = app.make_session(json!({"user_id": outsider.id})).await;
        let member_id = member.id;
        let member = app.make_session(json!({"user_id": member_id})).await;
        let admin = app
            .make_session(json!({"user_id": admin.id, "is_admin": true}))
            .await;

        let pid = &product.id;
        let gid = &public.group;
        let cid = &public.crash;
        let private_id = &private_product.id;
        let private_group = &private.group;
        let list_fields = [
            ("/0/id", json!(pid)),
            ("/0/public", json!(true)),
            ("/1", Value::Null),
        ];
        let mut probes = vec![
            ReadProbe::with_fields("/products".into(), &list_fields),
            ReadProbe::with_fields("/products?scope=public".into(), &list_fields),
            ReadProbe::with_fields(format!("/products/{pid}"), &[("/id", json!(pid))]),
            ReadProbe::with_fields(
                format!("/crashes/{gid}"),
                &[
                    ("/id", json!(gid)),
                    ("/crashes/0/id", json!(cid)),
                    ("/notes", json!([])),
                ],
            ),
        ];
        for options in ["", "&details=false&previews=true&sort=recent&limit=1"] {
            probes.push(ReadProbe::with_fields(
                format!("/crashes?productId={pid}{options}"),
                &[
                    ("/total", json!(1)),
                    ("/groups/0/id", json!(gid)),
                    ("/groups/0/crashes/0/id", json!(cid)),
                ],
            ));
        }
        probes.push(ReadProbe::with_fields(
            format!("/crashes?productId={pid}&hasUserText=true"),
            &[("/total", json!(0)), ("/groups", json!([]))],
        ));
        let mut metadata = ReadProbe::with_fields(
            format!("/crashes/metadata?productId={pid}&groups={gid},{private_group}"),
            &[("/versions", json!([PUBLIC_VERSION]))],
        );
        // The metadata response echoes requested group IDs as keys.
        metadata
            .fields
            .push((format!("/trends/{private_group}"), json!(vec![0; 14])));
        probes.push(metadata);
        for query in ["", "?preview=true&limit=1&offset=0"] {
            probes.push(ReadProbe::with_fields(
                format!("/crashes/{gid}/crashes{query}"),
                &[
                    ("/total", json!(1)),
                    ("/crashes/0/id", json!(cid)),
                    ("/crashes/0/hasUserText", json!(false)),
                ],
            ));
        }
        probes.push(ReadProbe::with_fields(
            format!("/crashes/{gid}/crashes?hasUserText=true"),
            &[("/total", json!(0)), ("/crashes", json!([]))],
        ));
        for query in ["", "?compact=true"] {
            probes.push(ReadProbe::with_fields(
                format!("/crashes/by-crash/{cid}{query}"),
                &[
                    ("/crash/id", json!(cid)),
                    ("/crash/version", json!(PUBLIC_VERSION)),
                    ("/crash/exceptionType", json!("SIGSEGV")),
                    ("/crash/attachments", json!([])),
                    ("/crash/userText", Value::Null),
                    ("/crash/annotations", json!({})),
                    ("/group/notes", json!([])),
                ],
            ));
        }
        for query in ["?references=false", "?references=true&search=workrave"] {
            probes.push(ReadProbe::with_fields(
                format!("/products/{pid}/symbols{query}"),
                &[("/0/id", json!(public.symbol)), ("/1", Value::Null)],
            ));
        }
        for attachment in [&public.log, &public.user_text] {
            probes.push(ReadProbe::hidden(format!("/attachments/{attachment}/download")));
        }
        probes.extend(hidden_project_probes(private_id, &private, gid));
        probes.extend(hidden_project_probes(&member_product.id, &member_project, gid));

        let member_pid = &member_product.id;
        let member_gid = &member_project.group;
        let member_cid = &member_project.crash;
        let mut visible_products = [&product, &member_product];
        visible_products.sort_by(|a, b| a.name.cmp(&b.name));
        let mut member_metadata = ReadProbe::with_fields(
            format!("/crashes/metadata?productId={member_pid}&groups={member_gid},{private_group}"),
            &[("/versions", json!([MEMBER_VERSION]))],
        );
        member_metadata
            .fields
            .push((format!("/trends/{private_group}"), json!(vec![0; 14])));
        let mut member_probes = vec![
            ReadProbe::with_fields(
                "/products".into(),
                &[
                    ("/0/id", json!(visible_products[0].id)),
                    ("/1/id", json!(visible_products[1].id)),
                    ("/2", Value::Null),
                ],
            ),
            ReadProbe::with_fields(
                format!("/products?scope=mine&user={member_id}"),
                &[("/0/id", json!(member_pid)), ("/1", Value::Null)],
            ),
            ReadProbe::with_fields(
                format!("/products/{member_pid}"),
                &[("/id", json!(member_pid)), ("/public", json!(false))],
            ),
            ReadProbe::with_fields(
                format!("/crashes?productId={member_pid}"),
                &[("/total", json!(1)), ("/groups/0/id", json!(member_gid))],
            ),
            member_metadata,
            ReadProbe::with_fields(
                format!("/crashes/{member_gid}"),
                &[
                    ("/id", json!(member_gid)),
                    ("/notes/0/body", json!(sensitive_value(MEMBER_VERSION, "note"))),
                    ("/related", json!([])),
                ],
            ),
            ReadProbe::with_fields(
                format!("/crashes/{member_gid}/crashes"),
                &[("/total", json!(1)), ("/crashes/0/id", json!(member_cid))],
            ),
            ReadProbe::with_fields(
                format!("/crashes/by-crash/{member_cid}"),
                &[
                    ("/crash/id", json!(member_cid)),
                    ("/crash/userText/attachmentId", json!(member_project.user_text)),
                    ("/group/related", json!([])),
                ],
            ),
            ReadProbe::with_fields(
                format!("/products/{member_pid}/symbols"),
                &[("/0/id", json!(member_project.symbol)), ("/1", Value::Null)],
            ),
        ];
        member_probes.extend(hidden_project_probes(private_id, &private, member_gid));
        let member_restricted_values = vec![
            format!("{PRIVATE_MARKER}-{PRIVATE_VERSION}"),
            format!("{PRIVATE_MARKER}-{PUBLIC_VERSION}"),
            PRIVATE_VERSION.to_owned(),
            private_product.id.clone(),
            private_product.name.clone(),
            private_product.product_token.clone(),
            private.crash.clone(),
            private.symbol.clone(),
            private.log.clone(),
            private.user_text.clone(),
            product.product_token.clone(),
            member_product.product_token.clone(),
        ];
        let restricted_values = vec![
            PRIVATE_MARKER.into(),
            PRIVATE_VERSION.into(),
            MEMBER_VERSION.into(),
            product.product_token,
            private_product.product_token,
            private_product.id,
            private_product.name,
            private.crash.clone(),
            private.symbol.clone(),
            public.log.clone(),
            public.user_text.clone(),
            private.log.clone(),
            private.user_text.clone(),
            member_product.id,
            member_product.name,
            member_product.product_token,
            member_project.crash.clone(),
            member_project.symbol.clone(),
            member_project.log.clone(),
            member_project.user_text.clone(),
        ];
        assert!(
            restricted_values
                .iter()
                .chain(&member_restricted_values)
                .all(|value| !value.is_empty())
        );
        Self {
            app,
            probes,
            restricted_values,
            outsider,
            impersonated_outsider,
            member,
            member_probes,
            member_restricted_values,
            member_project,
            public,
            private,
            admin,
        }
    }

    fn public_sessions(&self) -> [Option<&str>; 3] {
        [
            None,
            Some(&self.outsider),
            Some(&self.impersonated_outsider),
        ]
    }

    #[cfg(test)]
    async fn check(&self, probe: &ReadProbe, session: Option<&str>, restricted_values: &[String]) {
        let (status, bytes) = self.app.call_full("GET", &probe.path, None, session).await;
        assert_eq!(status, probe.status, "{}", probe.path);
        let body = std::str::from_utf8(&bytes).unwrap();
        if status == StatusCode::NOT_FOUND {
            // The error can repeat the requested ID, but must never contain a record or attachment body.
            assert!(
                !body.contains(PRIVATE_MARKER),
                "restricted content in a missing-record response"
            );
            return;
        }
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        for (pointer, value) in &probe.fields {
            assert_eq!(
                response.pointer(pointer).unwrap_or(&Value::Null),
                value,
                "{} {pointer}",
                probe.path
            );
        }
        for value in restricted_values {
            assert!(!body.contains(value), "restricted fixture data in {}", probe.path);
        }
    }

    #[cfg(test)]
    async fn check_authorized_report(&self, records: &Records, cookie: &str, version: &str) {
        let (status, response) = self
            .app
            .call_json("GET", &format!("/crashes/by-crash/{}", records.crash), None, Some(cookie))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(response["crash"]["version"], version);
        assert_eq!(response["crash"]["user"], sensitive_value(version, "reporter@example.test"));
        assert_eq!(
            response["crash"]["annotations"]["Email"],
            sensitive_value(version, "reporter@example.test")
        );
        assert_eq!(response["group"]["notes"][0]["body"], sensitive_value(version, "note"));
        for (attachment, field) in [(&records.log, "log"), (&records.user_text, "user-text")] {
            let (status, bytes) = self
                .app
                .call_full(
                    "GET",
                    &format!("/attachments/{attachment}/download"),
                    None,
                    Some(cookie),
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(bytes.as_ref(), sensitive_value(version, field).as_bytes());
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn public_read_routes_preserve_project_and_report_privacy() {
    let fixture = PublicReads::new().await;
    for session in fixture.public_sessions() {
        for probe in &fixture.probes {
            fixture
                .check(probe, session, &fixture.restricted_values)
                .await;
        }
    }

    // Verify that the restricted records and object bodies exist and authorized users can still read them.
    fixture
        .check_authorized_report(&fixture.public, &fixture.admin, PUBLIC_VERSION)
        .await;
    fixture
        .check_authorized_report(&fixture.private, &fixture.admin, PRIVATE_VERSION)
        .await;
}

#[cfg(test)]
#[tokio::test]
async fn signed_in_reader_is_scoped_to_private_project_membership() {
    let fixture = PublicReads::new().await;
    for probe in &fixture.member_probes {
        fixture
            .check(probe, Some(&fixture.member), &fixture.member_restricted_values)
            .await;
    }
    fixture
        .check_authorized_report(&fixture.member_project, &fixture.member, MEMBER_VERSION)
        .await;
}

#[cfg(feature = "rest-fuzz")]
pub fn fuzz_public_reads(route: u8, actor: u8, parameters: Option<(u8, u8, u8)>) {
    thread_local! {
        static STATE: std::cell::LazyCell<(tokio::runtime::Runtime, PublicReads)> = std::cell::LazyCell::new(|| {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let fixture = runtime.block_on(PublicReads::new());
            (runtime, fixture)
        });
    }
    STATE.with(|state| {
        let (runtime, fixture) = &**state;
        let sessions = fixture.public_sessions();
        let actor = usize::from(actor) % (sessions.len() + 1);
        let (session, probes, restricted_values) = if actor == sessions.len() {
            (
                Some(fixture.member.as_str()),
                &fixture.member_probes,
                &fixture.member_restricted_values,
            )
        } else {
            (sessions[actor], &fixture.probes, &fixture.restricted_values)
        };
        let probe = &probes[usize::from(route) % probes.len()];
        let mut path = probe.path.clone();
        // Keep identifiers from the fixture, vary only supported query options.
        if let Some((flags, limit, offset)) = parameters {
            let sort = ["recent", "version", "similarity", "count"][usize::from(flags & 3)];
            if path.starts_with("/crashes?productId=") && !path.contains('&') {
                path.push_str(&format!("&sort={sort}&limit={limit}&offset={offset}"));
                if flags & 4 != 0 {
                    path.push_str("&search=main&status=new");
                }
                if flags & 8 != 0 {
                    path.push_str("&hasUserText=true");
                }
                if flags & 32 != 0 {
                    let version = if actor == sessions.len() {
                        MEMBER_VERSION
                    } else {
                        PUBLIC_VERSION
                    };
                    path.push_str(&format!("&version={version}&details=false"));
                } else if flags & 16 != 0 {
                    path.push_str("&details=false&previews=true");
                }
            } else if path.ends_with("/crashes") {
                let version = if flags & 1 == 0 {
                    PUBLIC_VERSION
                } else {
                    MEMBER_VERSION
                };
                path.push_str(&format!("?version={version}&limit={limit}&offset={offset}"));
            }
        }
        let (status, bytes) = runtime.block_on(fixture.app.call_full("GET", &path, None, session));
        assert!(!status.is_server_error(), "{path}");
        if probe.status == StatusCode::NOT_FOUND {
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        let body = std::str::from_utf8(&bytes).unwrap();
        for marker in restricted_values {
            // Missing-record messages can echo the requested identifier.
            if status != StatusCode::NOT_FOUND || !path.contains(marker) {
                assert!(!body.contains(marker), "restricted data in {path}");
            }
        }
        if status.is_success() {
            let response: Value = serde_json::from_slice(&bytes).unwrap();
            // Counts and trends can reveal private crashes even without a row.
            // Positive field values are checked separately by the regular tests.
            for (pointer, value) in &probe.fields {
                if pointer == "/crashes/0/hasUserText" {
                    // Version filters and pagination can produce an empty page.
                    // Every occurrence actually returned must hide this flag.
                    for crash in response["crashes"].as_array().expect("expected a crash list") {
                        assert_eq!(&crash["hasUserText"], value, "{path} {pointer}");
                    }
                    continue;
                }
                if value == 0
                    || value == false
                    || value.is_null()
                    || value
                        .as_array()
                        .is_some_and(|items| items.iter().all(|v| v == 0))
                {
                    assert_eq!(
                        response.pointer(pointer).unwrap_or(&Value::Null),
                        value,
                        "{path} {pointer}"
                    );
                }
            }
        }
    });
}
