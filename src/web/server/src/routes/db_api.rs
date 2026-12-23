// REST API backed by SurrealDB. Returns JSON shapes consumed by
// the SvelteKit http adapter.
//
// Handlers generate a short-lived JWT from the authenticated tower session so
// SurrealDB row-level security (RLS) rules are enforced on every query.  When
// no session is present, an anonymous JWT is used, which grants access only to
// public data.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::auth_user::AuthenticatedUser;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::Response,
    routing::{delete, get, patch, post},
};
use common::import_failure::{
    ACTIVE_IMPORT_RETRY_SECONDS, ImportFailure, ImportFailureStatus, ImportKind,
    STALLED_IMPORT_AGE_SECONDS,
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use data::crash_group::{MergeSide, merge_blocker};
use futures::StreamExt;
use object_store::{ObjectStoreExt, path::Path as ObjectPath};
use repos::crash_group::{CrashGroupRepo, MergeError};
use repos::user::avatar_initials;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use surrealdb::types::RecordId;
use tower_sessions::Session;

use crate::AppState;
use crate::crash_activity::{Activity, VersionMatch};

const ANON_CACHE_KEY: &str = "__anon__";

pub fn router(state: &AppState) -> Router<AppState> {
    rest_router().route_layer(from_fn_with_state(state.clone(), verify_impersonator))
}

define_rest_routes! {
    "/api-tokens" => get(list_all_api_tokens).post(create_admin_api_token),
    "/api-tokens/{id}" => patch(update_admin_api_token).delete(delete_admin_api_token),
    "/api-tokens/entitlements" => get(list_entitlements_handler),
    "/attachments/{id}/download" => get(download_attachment),
    "/crashes" => get(list_groups),
    "/crashes/metadata" => get(crash_list_metadata),
    "/crashes/{id}" => get(get_group).delete(delete_group),
    "/crashes/{id}/crashes" => get(list_group_crashes),
    "/crashes/{id}/merge" => post(merge_groups),
    "/crashes/{id}/notes" => post(add_note),
    "/crashes/notes/{note_id}" => post(update_note).delete(delete_note),
    "/crashes/{id}/status" => post(set_status),
    "/crashes/by-crash/{crash_id}" => get(get_crash).delete(delete_crash),
    "/products" => get(list_products).post(create_product),
    "/products/{id}" => get(get_product).post(update_product).delete(delete_product),
    "/products/{id}/email-settings" => get(get_product_email_settings).post(update_product_email_settings),
    "/products/{id}/processor-settings" => get(get_product_processor_settings).post(update_product_processor_settings),
    "/products/{id}/minidump-settings" => get(get_product_minidump_settings).post(update_product_minidump_settings),
    "/products/{id}/validation-scripts" => get(list_validation_scripts).post(upload_validation_script),
    "/products/{id}/validation-scripts/{sid}" => get(get_validation_script).delete(delete_validation_script),
    "/products/{id}/product-token" => get(get_product_token).post(update_product_token),
    "/products/{pid}/api-tokens" => get(list_api_tokens).post(create_api_token),
    "/products/{pid}/api-tokens/{id}" => patch(update_api_token).delete(delete_api_token),
    "/products/{pid}/members" => get(list_members),
    "/products/{pid}/members/{uid}" => post(grant_access).delete(revoke_access),
    "/products/{pid}/symbols" => get(list_symbols).post(upload_symbol),
    "/products/{pid}/import-logs" => get(list_import_logs).post(retry_imports).delete(delete_imports),
    "/symbols/{id}" => delete(delete_symbol),
    "/users" => get(list_users).post(create_user),
    "/users/{id}" => get(get_user).post(update_user).delete(delete_user),
    "/users/{id}/admin" => post(set_admin),
    "/users/{id}/memberships" => get(memberships_for),
    "/users/find" => get(find_user),
    "/me" => get(get_me),
    "/settings/email" => get(get_app_email_settings).post(update_app_email_settings),
}

async fn verify_impersonator(
    State(s): State<AppState>,
    session: Session,
    request: Request,
    next: Next,
) -> Result<Response, (StatusCode, String)> {
    let impersonator = session
        .get::<AuthenticatedUser>(crate::access::SESSION_KEY)
        .await
        .map_err(server_error)?
        .and_then(|auth| auth.real_user);
    if let Some(user) = impersonator {
        let rows = run_value(
            &s.repo.db,
            "SELECT is_admin FROM ONLY type::record('users', $uid)",
            vec![("uid", json!(repos::record_key(&user.id)))],
        )
        .await?;
        if !rows.first().is_some_and(|row| row["is_admin"] == true) {
            session.remove::<AuthenticatedUser>(crate::access::SESSION_KEY)
                .await
                .map_err(server_error)?;
            return Err((StatusCode::FORBIDDEN, "impersonation is no longer authorized".into()));
        }
    }
    Ok(next.run(request).await)
}

// --------------------------------------------------------------------
// per-request authenticated DB
// --------------------------------------------------------------------

impl AppState {
    /// Returns a SurrealDB handle authenticated as the current tower session
    /// user. Falls back to an anonymous JWT (public data only) when no session
    /// user exists or the user cannot be found. Returns 503 if the anonymous
    /// JWT itself cannot be issued or authenticated — never falls back to root.
    pub async fn user_db(
        &self,
        session: &Session,
    ) -> Result<Arc<Surreal<Any>>, (StatusCode, String)> {
        let session_user = session
            .get::<AuthenticatedUser>(crate::access::SESSION_KEY)
            .await
            .ok()
            .flatten();
        let Some(session_user) = session_user else {
            return self.anon_db().await;
        };
        let Some(active) = session_user.user.as_ref() else {
            return self.anon_db().await;
        };
        let uid = repos::record_key(&active.id);

        let user_row = self
            .repo
            .db
            .query(
                "SELECT username, is_admin \
                 FROM ONLY type::record('users', $id)",
            )
            .bind(("id", uid.clone()))
            .await
            .ok()
            .and_then(|mut r| r.take::<Option<Value>>(0).ok().flatten());

        let Some(row) = user_row else {
            tracing::debug!(user_id = %uid, "db_auth: user not found in DB, falling back to anon");
            return self.anon_db().await;
        };

        let username = row
            .get("username")
            .and_then(|v| v.as_str())
            .unwrap_or("anonymous");
        let is_admin = row
            .get("is_admin")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // Check the persisted identity before reusing a handle. A renamed,
        // demoted or deleted user must not retain the old DB claims.
        let cache_key = format!("{uid}\0{username}\0{is_admin}");
        if let Some(cached) = self.auth_cache.get(&cache_key).await {
            return Ok(cached);
        }

        let jwt = match crate::jwt::make_jwt(username, Some(&uid), is_admin, &self.settings)
        {
            Ok(jwt) => jwt,
            Err(_) => {
                tracing::error!(user_id = %uid, "db_auth: JWT generation failed, falling back to anon");
                return self.anon_db().await;
            }
        };

        tracing::debug!(user_id = %uid, username, is_admin, "db_auth: issuing new JWT for SurrealDB");

        match self.repo.authenticated(&jwt).await {
            Ok(db) => {
                let handle = Arc::new(db);
                self.auth_cache
                    .insert(cache_key, Arc::clone(&handle))
                    .await;
                Ok(handle)
            }
            Err(e) => {
                tracing::error!(user_id = %uid, "db_auth: SurrealDB authentication failed: {e}, falling back to anon");
                self.anon_db().await
            }
        }
    }

    /// Returns an anonymous (public-only) SurrealDB handle. Returns 503 if the
    /// anonymous JWT cannot be created or authenticated — never falls back to root.
    async fn anon_db(&self) -> Result<Arc<Surreal<Any>>, (StatusCode, String)> {
        if let Some(cached) = self.auth_cache.get(ANON_CACHE_KEY).await {
            tracing::trace!("db_auth: using cached anonymous connection");
            return Ok(cached);
        }

        tracing::debug!("db_auth: issuing new anonymous JWT for SurrealDB");

        let jwt = crate::jwt::make_anon_jwt(&self.settings).map_err(|e| {
            tracing::error!("db_auth: anonymous JWT generation failed: {e}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "database authentication unavailable".to_string(),
            )
        })?;

        match self.repo.authenticated(&jwt).await {
            Ok(db) => {
                let handle = Arc::new(db);
                self.auth_cache
                    .insert(ANON_CACHE_KEY.to_string(), Arc::clone(&handle))
                    .await;
                Ok(handle)
            }
            Err(e) => {
                tracing::error!("db_auth: anonymous SurrealDB authentication failed: {e}");
                Err((
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database authentication unavailable".to_string(),
                ))
            }
        }
    }
}

// --------------------------------------------------------------------
// helpers
// --------------------------------------------------------------------

fn bad(msg: impl Into<String>) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, msg.into())
}
fn not_found(what: &str) -> (StatusCode, String) {
    (StatusCode::NOT_FOUND, format!("not found: {what}"))
}
fn server_error(e: impl std::fmt::Display) -> (StatusCode, String) {
    // Keep full detail in the server log, but never leak DB internals (query
    // structure, record ids, driver errors) to the client.
    tracing::error!("db_api: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string())
}

/// Converts an `access` module error into the `(StatusCode, String)` tuple
/// used by db_api handlers.
fn access_err(e: crate::error::AppError) -> (StatusCode, String) {
    use crate::error::AppError;
    match e {
        AppError::Forbidden => (StatusCode::FORBIDDEN, "forbidden".to_string()),
        AppError::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string()),
    }
}

fn storage_error(err: object_store::Error) -> (StatusCode, String) {
    match err {
        object_store::Error::NotFound { .. } => not_found("attachment object"),
        other => {
            tracing::error!("db_api storage: {other}");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string())
        }
    }
}

async fn product_id_for_user_note(
    db: &Surreal<Any>,
    note_id: &str,
) -> Result<String, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(product_id) AS productId, source
         FROM ONLY type::record('annotations', $id)",
        vec![("id", Value::String(note_id.to_string()))],
    )
    .await?;
    let row = rows
        .into_iter()
        .next()
        .filter(|v| !v.is_null())
        .ok_or_else(|| not_found(note_id))?;
    if row.get("source").and_then(|v| v.as_str()) != Some("user") {
        return Err(not_found(note_id));
    }
    row.get("productId")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| not_found(note_id))
}

async fn product_id_for_crash_group(
    db: &Surreal<Any>,
    group_id: &str,
) -> Result<String, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(product_id) AS productId
         FROM ONLY type::record('crash_groups', $id)",
        vec![("id", Value::String(group_id.to_string()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .filter(|v| !v.is_null())
        .and_then(|row| {
            row.get("productId")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .ok_or_else(|| not_found(group_id))
}

async fn crash_product_and_group(
    db: &Surreal<Any>,
    crash_id: &str,
) -> Result<(String, Option<String>), (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(product_id) AS productId,
                IF group_id != NONE THEN meta::id(group_id) ELSE NONE END AS groupId
         FROM ONLY type::record('crashes', $id)",
        vec![("id", Value::String(crash_id.to_string()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .filter(|v| !v.is_null())
        .and_then(|row| {
            let product_id = row
                .get("productId")
                .and_then(|v| v.as_str())
                .map(String::from)?;
            let group_id = row
                .get("groupId")
                .and_then(|v| v.as_str())
                .map(String::from);
            Some((product_id, group_id))
        })
        .ok_or_else(|| not_found(crash_id))
}

async fn product_id_for_attachment(
    db: &Surreal<Any>,
    attachment_id: &str,
) -> Result<String, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(product_id) AS productId
         FROM ONLY type::record('attachments', $id)",
        vec![("id", Value::String(attachment_id.to_string()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .filter(|v| !v.is_null())
        .and_then(|row| {
            row.get("productId")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .ok_or_else(|| not_found(attachment_id))
}

async fn product_id_for_symbol(
    db: &Surreal<Any>,
    symbol_id: &str,
) -> Result<String, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(product_id) AS productId
         FROM ONLY type::record('symbols', $id)",
        vec![("id", Value::String(symbol_id.to_string()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .filter(|v| !v.is_null())
        .and_then(|row| {
            row.get("productId")
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .ok_or_else(|| not_found(symbol_id))
}

/// Reduce an untrusted string to a safe single object-storage path segment:
/// keep only `[A-Za-z0-9._-]`, replace anything else (including `/` and `\`)
/// with `_`, and never allow a `..` traversal or an empty result.
fn sanitize_path_segment(input: &str) -> String {
    let out: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    // One pass suffices: replacing ".." with "_" can never form a new "..".
    let out = out.replace("..", "_");
    let trimmed = out.trim_matches('.').to_string();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed
    }
}

async fn run_value(
    db: &Surreal<Any>,
    sql: &str,
    binds: Vec<(&'static str, Value)>,
) -> Result<Vec<Value>, (StatusCode, String)> {
    let mut q = db.query(sql);
    for (k, v) in binds {
        q = q.bind((k, v));
    }
    let mut resp = q.await.map_err(server_error)?;
    let out: Vec<Value> = resp.take(0).map_err(server_error)?;
    Ok(out)
}

const USER_PROJ: &str =
    "meta::id(id) AS id, username, email, name, avatar, is_admin AS isAdmin, created_at AS joinedAt";
const PRODUCT_PROJ: &str =
    "meta::id(id) AS id, name, slug, description, color, public";
const SYMBOL_PROJ: &str = "meta::id(id) AS id, meta::id(product_id) AS productId, \
    module_id AS name, version, arch, 'Breakpad' AS format, '' AS size, \
    build_id AS debugId, '' AS codeId, channel, commit, build_tag AS buildTag, \
    created_at AS uploadedAt, '' AS uploadedBy, 0 AS referencedBy";

/// Member crashes shipped inline with each group in the list response, so the
/// UI can expand a group row without a round trip.
const GROUP_CRASH_PREVIEW: usize = 5;

const CRASH_SUMMARIES_SELECT: &str = "
    SELECT
        group_id,
        created_at,
        meta::id(id) AS id,
        IF group_id != NONE THEN meta::id(group_id) ELSE NONE END AS groupId,
        meta::id(product_id) AS productId,
        report.{ title, topFrame, file, line, version, build, address, platform,
                 os, at, commit, signal, exceptionTypeShort, similarity } AS r,
        (report.exceptionType ?? report.crash_info.type) AS exceptionType
    FROM crashes
";

/// Lightweight member-crash projection (no minidump blob) shared by
/// list previews, compose_group and the paged /crashes/{id}/crashes endpoint. Binds $gid.
const GROUP_CRASHES_SELECT: &str = "
    SELECT
        created_at,
        meta::id(id)             AS id,
        meta::id(group_id)       AS groupId,
        meta::id(product_id)     AS productId,
        report.{ version, os, at, similarity, commit, signal, title, topFrame,
                 file, line, address, platform, build, exceptionTypeShort } AS r,
        (report.exceptionType ?? report.crash_info.type) AS exceptionType
    FROM crashes
    WHERE group_id = type::record('crash_groups', $gid)
";

const GROUP_PROJ: &str = "
        meta::id(id)         AS id,
        meta::id(product_id) AS productId,
        fingerprint,
        signal,
        count,
        status,
        fixed_in_version     AS fixedInVersion,
        IF assignee != NONE THEN meta::id(assignee) ELSE NONE END AS assignee,
        first_seen           AS firstSeen,
        last_seen            AS lastSeen
";

/// Moves the fields of a `report.{ ... } AS r` destructure up to the row's top
/// level, leaving the row shaped the way callers expect.
///
/// SurrealDB charges per projection expression, not per byte: `report.a,
/// report.b, ...` re-materialises the record once per field — measured at
/// ~0.5ms per row per field against 200KB reports, and identical whether the
/// fields differ or the same one is aliased sixteen times — while
/// `report.{ a, b }` walks it once. Same output, and the crash list query drops
/// from ~1.2s to ~0.3s.
fn lift_report_fields(row: &mut Value) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    let Some(Value::Object(fields)) = obj.remove("r") else {
        return;
    };
    for (key, value) in fields {
        obj.entry(key).or_insert(value);
    }
}

fn extract_short_id(s: &str) -> String {
    let after = s.split_once(':').map(|(_, r)| r).unwrap_or(s);
    after
        .trim_matches(|c: char| c == '⟨' || c == '⟩' || c == '`')
        .to_string()
}

fn crash_time(created_at: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(created_at.as_str()?, &Rfc3339).ok()
}

fn trend_bucket(ts: OffsetDateTime, now: OffsetDateTime) -> Option<usize> {
    let days_ago = (now - ts).whole_days();
    (0..28).contains(&days_ago).then(|| (13 - days_ago / 2) as usize)
}

fn apply_rep(mut group: Value, rep: Option<&Value>) -> Value {
    if let (Some(obj), Some(rep_obj)) = (group.as_object_mut(), rep.and_then(|v| v.as_object())) {
        for key in [
            "title",
            "topFrame",
            "file",
            "line",
            "address",
            "platform",
            "version",
            "build",
            "exceptionType",
            "exceptionTypeShort",
            "similarity",
        ] {
            if !obj.contains_key(key)
                && let Some(val) = rep_obj.get(key)
            {
                obj.insert(key.into(), val.clone());
            }
        }
    }
    group
}

fn attachment_filename(name: Option<&str>, filename: Option<&str>) -> String {
    filename
        .filter(|value| !value.is_empty())
        .or(name.filter(|value| !value.is_empty()))
        .unwrap_or("attachment.bin")
        .to_string()
}

fn quoted_header_value(prefix: &str, value: &str) -> Option<HeaderValue> {
    let sanitized = value.replace(['"', '\n', '\r'], "_");
    HeaderValue::from_str(&format!("{prefix}\"{sanitized}\"")).ok()
}

/// Crash ids with a user description attached. `user-text` is the reserved
/// attachment name the ingest pipeline gives the reporter's own words, and
/// `idx_attachments_unique` (name, crash_id) means there is at most one per
/// crash. Scoped by whichever of product/crash/group the caller binds.
async fn user_text_crash_ids(
    db: &Surreal<Any>,
    scope_sql: &str,
    binds: Vec<(&'static str, Value)>,
) -> Result<HashMap<String, String>, (StatusCode, String)> {
    let rows = run_value(
        db,
        &format!(
            "SELECT meta::id(crash_id) AS crash, storage_path AS path FROM attachments
             WHERE name = 'user-text' AND {scope_sql}"
        ),
        binds,
    )
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let crash = row.get("crash").and_then(|v| v.as_str())?;
            let path = row.get("path").and_then(|v| v.as_str())?;
            Some((extract_short_id(crash), path.to_string()))
        })
        .collect())
}

/// Whether each object is still in storage, probed concurrently so a page costs
/// one round trip rather than one per crash. Only a genuine NotFound counts as
/// gone: a storage outage must not relabel readable descriptions as lost.
async fn objects_present(storage: &Arc<dyn object_store::ObjectStore>, paths: &[String]) -> Vec<bool> {
    let probes = paths.iter().map(|path| async move {
        !matches!(
            storage.head(&ObjectPath::from(path.as_str())).await,
            Err(object_store::Error::NotFound { .. })
        )
    });
    futures::future::join_all(probes).await
}

/// Flags each listed crash whose user description exists as a row but whose
/// stored object is gone, so the list can mark it unreadable rather than
/// promising text that cannot be opened. Probing covers only the crashes being
/// returned that actually have a description — a handful per page.
async fn mark_user_text_availability(
    storage: &Arc<dyn object_store::ObjectStore>,
    crashes: &mut [Value],
    user_text: &HashMap<String, String>,
) {
    let targets: Vec<(usize, String)> = crashes
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let id = c.get("id").and_then(|v| v.as_str())?;
            user_text.get(id).map(|path| (i, path.clone()))
        })
        .collect();
    let paths: Vec<String> = targets.iter().map(|(_, p)| p.clone()).collect();

    for ((i, _), present) in targets.iter().zip(objects_present(storage, &paths).await) {
        if let Some(obj) = crashes[*i].as_object_mut() {
            obj.insert("userTextAvailable".into(), json!(present));
        }
    }
}

async fn load_attachment_rows(
    db: &Surreal<Any>,
    crash_id: &str,
) -> Result<Vec<Value>, (StatusCode, String)> {
    run_value(
        db,
        "SELECT
            meta::id(id) AS id,
            name,
            mime_type AS mimeType,
            size,
            filename,
            storage_path AS storagePath,
            created_at AS createdAt
         FROM attachments
         WHERE crash_id = type::record('crashes', $cid)
         ORDER BY created_at",
        vec![("cid", Value::String(crash_id.to_string()))],
    )
    .await
}

// Returns attachment metadata for the crash. "user-text" attachments are split
// out and returned as the second element (metadata only, no S3 fetch). Their
// content is served on-demand via the download-attachment endpoint.
/// Storage paths whose object is gone. Rows are deliberately kept when the
/// object is deleted — the row is the only surviving record that the reporter
/// sent something — so the UI has to say the file was lost rather than offer a
/// download that 404s. Only a genuine NotFound counts: a storage outage must
/// not relabel every attachment as lost.
async fn missing_attachment_objects(
    storage: &Arc<dyn object_store::ObjectStore>,
    rows: &[Value],
) -> HashSet<String> {
    let paths: Vec<String> = rows
        .iter()
        .filter_map(|row| row.get("storagePath").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    paths
        .iter()
        .zip(objects_present(storage, &paths).await)
        .filter(|(_, present)| !present)
        .map(|(path, _)| path.clone())
        .collect()
}

fn split_crash_attachments(
    rows: Vec<Value>,
    missing: &HashSet<String>,
) -> (Vec<Value>, Option<Value>) {
    let mut attachments = Vec::new();
    let mut user_text = None;

    for row in rows {
        let name = row.get("name").and_then(|v| v.as_str()).unwrap_or_default();
        let available = !row
            .get("storagePath")
            .and_then(|v| v.as_str())
            .is_some_and(|path| missing.contains(path));
        if name == "user-text" {
            if user_text.is_none() {
                user_text = Some(json!({
                    "attachmentId": row.get("id").and_then(|v| v.as_str()).map(extract_short_id).unwrap_or_default(),
                    "filename": attachment_filename(
                        row.get("name").and_then(|v| v.as_str()),
                        row.get("filename").and_then(|v| v.as_str())
                    ),
                    "createdAt": row.get("createdAt").cloned().unwrap_or(Value::Null),
                    "available": available,
                }));
            }
            continue;
        }

        attachments.push(json!({
            "available": available,
            "id": row.get("id").and_then(|v| v.as_str()).map(extract_short_id).unwrap_or_default(),
            "name": name,
            "filename": attachment_filename(
                row.get("name").and_then(|v| v.as_str()),
                row.get("filename").and_then(|v| v.as_str())
            ),
            "mimeType": row.get("mimeType").cloned().unwrap_or(Value::String("application/octet-stream".into())),
            "size": row.get("size").cloned().unwrap_or(Value::Null),
            "createdAt": row.get("createdAt").cloned().unwrap_or(Value::Null),
        }));
    }

    (attachments, user_text)
}

// --------------------------------------------------------------------
// auth / users
// --------------------------------------------------------------------

async fn get_me(
    State(s): State<AppState>,
    session: Session,
) -> Result<Json<Value>, (StatusCode, String)> {
    let user = crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let rows = run_value(
        &s.repo.db,
        &format!("SELECT {USER_PROJ} FROM ONLY type::record('users', $id)"),
        vec![("id", Value::String(user.active().id.clone()))],
    )
    .await?;
    rows.into_iter()
        .find(Value::is_object)
        .map(Json)
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, "not authenticated".into()))
}

async fn list_users(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows =
        run_value(&db, &format!("SELECT {USER_PROJ} FROM users ORDER BY created_at"), vec![])
            .await?;
    Ok(Json(Value::Array(rows)))
}

async fn get_user(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        &format!("SELECT {USER_PROJ} FROM ONLY type::record('users', $id)"),
        vec![("id", Value::String(id.clone()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| not_found(&id))
}

#[derive(Deserialize)]
struct FindUserQuery {
    q: String,
    #[serde(rename = "productId")]
    product_id: Option<String>,
}

async fn find_user(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Query(q): Query<FindUserQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    if let Some(pid) = &q.product_id {
        crate::access::require_product_maintainer(&session, &headers, &s.repo.db, pid)
            .await
            .map_err(access_err)?;
    } else {
        crate::access::require_admin(&session, &headers, &s.repo.db)
            .await
            .map_err(access_err)?;
    }
    let name = q.q.trim().to_lowercase();
    let rows = run_value(
        &s.repo.db,
        "SELECT meta::id(id) AS id FROM users \
             WHERE string::lowercase(username) = $q OR string::lowercase(email) = $q \
             LIMIT 1",
        vec![("q", Value::String(name.clone()))],
    )
    .await?;
    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| not_found(&name))
}

#[derive(Deserialize)]
struct CreateUserBody {
    email: String,
    name: Option<String>,
    is_admin: Option<bool>,
}

#[derive(Deserialize)]
struct UpdateUserBody {
    email: Option<String>,
    name: Option<String>,
}

async fn create_user(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<CreateUserBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let email = body.email.trim().to_lowercase();
    if email.is_empty() {
        return Err(bad("Email required."));
    }
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .unwrap_or(&email)
        .to_string();
    let slug: String = email
        .split('@')
        .next()
        .unwrap_or("u")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let avatar = avatar_initials(&name);
    let rows = run_value(
        &db,
        &format!(
            "CREATE type::record('users', $id) CONTENT {{
            username: $email, email: $email, name: $name, avatar: $avatar,
            is_admin: $is_admin, created_at: time::now(), updated_at: time::now()
        }} RETURN {USER_PROJ}"
        ),
        vec![
            ("id", Value::String(format!("u-{slug}"))),
            ("email", Value::String(email)),
            ("name", Value::String(name)),
            ("avatar", Value::String(avatar)),
            ("is_admin", Value::Bool(body.is_admin.unwrap_or(false))),
        ],
    )
    .await?;
    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| bad("create failed"))
}

async fn update_user(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateUserBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let email = body
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .ok_or_else(|| bad("Email required."))?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Name required."))?
        .to_string();
    let avatar = avatar_initials(&name);

    let rows = run_value(
        &db,
        &format!(
            "UPDATE type::record('users', $id) SET
            username = $email,
            email = $email,
            name = $name,
            avatar = $avatar,
            updated_at = time::now()
            RETURN {USER_PROJ}"
        ),
        vec![
            ("id", Value::String(id.clone())),
            ("email", Value::String(email)),
            ("name", Value::String(name)),
            ("avatar", Value::String(avatar)),
        ],
    )
    .await?;

    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| not_found(&id))
}

async fn delete_user(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE user_access WHERE user_id = type::record('users', $id)",
        vec![("id", Value::String(id.clone()))],
    )
    .await?;
    run_value(&db, "DELETE type::record('users', $id)", vec![("id", Value::String(id))]).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SetAdminBody {
    #[serde(rename = "isAdmin")]
    is_admin: bool,
}

async fn set_admin(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SetAdminBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "UPDATE type::record('users', $id) SET is_admin = $v, updated_at = time::now()",
        vec![("id", Value::String(id)), ("v", Value::Bool(body.is_admin))],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn memberships_for(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_user_or_admin(&session, &headers, &s.repo.db, &user_id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        "SELECT
            meta::id(user_id)    AS userId,
            meta::id(product_id) AS productId,
            role,
            {
              id: meta::id(product_id),
              name: product_id.name,
              slug: product_id.slug,
              description: product_id.description,
              color: product_id.color
            } AS product
         FROM user_access WHERE user_id = type::record('users', $uid)",
        vec![("uid", Value::String(user_id))],
    )
    .await?;
    Ok(Json(Value::Array(rows)))
}

// --------------------------------------------------------------------
// products
// --------------------------------------------------------------------

#[derive(Deserialize)]
struct ListProductsQuery {
    scope: Option<String>,
    user: Option<String>,
}

async fn list_products(
    State(s): State<AppState>,
    session: Session,
    Query(q): Query<ListProductsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    match q.scope.as_deref() {
        Some("mine") => {
            let db = s.user_db(&session).await?;
            let Some(uid) = q.user.as_deref() else {
                return Ok(Json(Value::Array(vec![])));
            };
            let rows = run_value(
                &db,
                &format!(
                    "SELECT {PRODUCT_PROJ} FROM products
                    WHERE id IN (SELECT VALUE product_id FROM user_access
                        WHERE user_id = type::record('users', $uid))"
                ),
                vec![("uid", Value::String(uid.into()))],
            )
            .await?;
            Ok(Json(Value::Array(rows)))
        }
        Some("public") => {
            let rows = run_value(
                &s.repo.db,
                &format!("SELECT {PRODUCT_PROJ} FROM products WHERE public = true ORDER BY name"),
                vec![],
            )
            .await?;
            Ok(Json(Value::Array(rows)))
        }
        _ => {
            let db = s.user_db(&session).await?;
            let rows = run_value(
                &db,
                &format!("SELECT {PRODUCT_PROJ} FROM products ORDER BY name"),
                vec![],
            )
            .await?;
            Ok(Json(Value::Array(rows)))
        }
    }
}

async fn get_product(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        &format!("SELECT {PRODUCT_PROJ} FROM ONLY type::record('products', $id)"),
        vec![("id", Value::String(id.clone()))],
    )
    .await?;
    rows.into_iter()
        .find(|v| !v.is_null())
        .map(Json)
        .ok_or_else(|| not_found(&id))
}

#[derive(Deserialize)]
struct CreateProductBody {
    name: String,
    slug: Option<String>,
    description: Option<String>,
}

#[derive(Deserialize)]
struct UpdateProductBody {
    name: Option<String>,
    slug: Option<String>,
    description: Option<String>,
    color: Option<String>,
    public: Option<bool>,
}

async fn create_product(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<CreateProductBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let slug = body
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            body.name
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string()
        });
    let product_token = common::token::generate_product_token();
    let rows = run_value(
        &db,
        &format!(
            "CREATE type::record('products', $id) CONTENT {{
            name: $name, slug: $slug, description: $description,
            color: '#6b7280', public: false, accepting_crashes: true,
            product_token: $product_token, metadata: {{}}
        }} RETURN {PRODUCT_PROJ}, product_token AS productToken"
        ),
        vec![
            ("id", Value::String(slug.clone())),
            ("name", Value::String(body.name)),
            ("slug", Value::String(slug)),
            ("description", Value::String(body.description.unwrap_or_default())),
            ("product_token", Value::String(product_token)),
        ],
    )
    .await?;
    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| bad("create failed"))
}

async fn update_product(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateProductBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let name = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Name required."))?
        .to_string();
    let slug = body
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("Slug required."))?
        .to_string();
    let description = body.description.unwrap_or_default();
    let color = body.color.unwrap_or_else(|| "#6b7280".into());

    let mut set_clauses = vec![
        "name = $name",
        "slug = $slug",
        "description = $description",
        "color = $color",
    ];
    if body.public.is_some() {
        set_clauses.push("public = $public");
    }
    let set_sql = set_clauses.join(", ");

    let mut args = vec![
        ("id", Value::String(id.clone())),
        ("name", Value::String(name)),
        ("slug", Value::String(slug)),
        ("description", Value::String(description)),
        ("color", Value::String(color)),
    ];
    if let Some(public) = body.public {
        args.push(("public", Value::Bool(public)));
    }

    let rows = run_value(
        &db,
        &format!("UPDATE type::record('products', $id) SET {set_sql} RETURN {PRODUCT_PROJ}"),
        args,
    )
    .await?;

    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| not_found(&id))
}

async fn delete_product(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let args = vec![("id", Value::String(id))];
    for sql in [
        "DELETE annotations WHERE product_id = type::record('products', $id)",
        "DELETE crashes     WHERE product_id = type::record('products', $id)",
        "DELETE crash_groups WHERE product_id = type::record('products', $id)",
        "DELETE symbols     WHERE product_id = type::record('products', $id)",
        "DELETE user_access WHERE product_id = type::record('products', $id)",
        "DELETE type::record('products', $id)",
    ] {
        run_value(&db, sql, args.clone()).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_product_email_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let settings = repos::product_settings::ProductSettingsRepo::get_or_create(&db, &id)
        .await
        .map_err(server_error)?;
    let email = settings.email;
    Ok(Json(json!({
        "invite_subject": email.invite_subject.unwrap_or_default(),
        "invite_html_template": email.invite_html_template.unwrap_or_default(),
        "invite_text_template": email.invite_text_template.unwrap_or_default(),
        "default_invite_html_template": crate::routes::invite::DEFAULT_INVITE_HTML,
        "default_invite_text_template": crate::routes::invite::DEFAULT_INVITE_TEXT,
    })))
}

#[derive(Deserialize)]
struct UpdateEmailSettingsBody {
    invite_subject: Option<String>,
    invite_html_template: Option<String>,
    invite_text_template: Option<String>,
}

async fn update_product_email_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateEmailSettingsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let email = data::product_settings::EmailSettings {
        invite_subject: body.invite_subject.filter(|s| !s.is_empty()),
        invite_html_template: body.invite_html_template.filter(|s| !s.is_empty()),
        invite_text_template: body.invite_text_template.filter(|s| !s.is_empty()),
    };
    let saved = repos::product_settings::ProductSettingsRepo::upsert_email(&db, &id, email)
        .await
        .map_err(server_error)?;
    Ok(Json(json!({
        "invite_subject": saved.email.invite_subject.unwrap_or_default(),
        "invite_html_template": saved.email.invite_html_template.unwrap_or_default(),
        "invite_text_template": saved.email.invite_text_template.unwrap_or_default(),
    })))
}

// --------------------------------------------------------------------
// Product processor settings
// --------------------------------------------------------------------

async fn get_product_processor_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let settings = repos::product_settings::ProductSettingsRepo::get_or_create(&db, &id)
        .await
        .map_err(server_error)?;
    let p = settings.processor;
    let d = &s.settings.processor;
    Ok(Json(json!({
        "skip_patterns": p.skip_patterns,
        "end_patterns": p.end_patterns,
        "delimiter": p.delimiter,
        "maximum_frame_count": p.maximum_frame_count,
        "skip_untrusted_frames": p.skip_untrusted_frames,
        "fold_module_case": p.fold_module_case,
        "default_skip_patterns": d.skip_patterns,
        "default_end_patterns": d.end_patterns,
        "default_delimiter": d.delimiter.clone().unwrap_or_else(|| "|".to_string()),
        "default_maximum_frame_count": d.maximum_frame_count.unwrap_or(20),
        "default_skip_untrusted_frames": d.skip_untrusted_frames.unwrap_or(false),
        "default_fold_module_case": d.fold_module_case.unwrap_or(false),
    })))
}

#[derive(Deserialize)]
struct UpdateProcessorSettingsBody {
    skip_patterns: Option<Vec<String>>,
    end_patterns: Option<Vec<String>>,
    delimiter: Option<String>,
    maximum_frame_count: Option<u64>,
    skip_untrusted_frames: Option<bool>,
    fold_module_case: Option<bool>,
}

async fn update_product_processor_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateProcessorSettingsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let processor = data::product_settings::ProcessorSettings {
        skip_patterns: body.skip_patterns,
        end_patterns: body.end_patterns,
        delimiter: body.delimiter.filter(|s| !s.is_empty()),
        maximum_frame_count: body.maximum_frame_count,
        skip_untrusted_frames: body.skip_untrusted_frames,
        fold_module_case: body.fold_module_case,
    };
    let saved = repos::product_settings::ProductSettingsRepo::upsert_processor(&db, &id, processor)
        .await
        .map_err(server_error)?;
    let p = saved.processor;
    Ok(Json(json!({
        "skip_patterns": p.skip_patterns,
        "end_patterns": p.end_patterns,
        "delimiter": p.delimiter,
        "maximum_frame_count": p.maximum_frame_count,
        "skip_untrusted_frames": p.skip_untrusted_frames,
        "fold_module_case": p.fold_module_case,
    })))
}

// --------------------------------------------------------------------
// Product minidump settings
// --------------------------------------------------------------------

async fn get_product_minidump_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let settings = repos::product_settings::ProductSettingsRepo::get_or_create(&db, &id)
        .await
        .map_err(server_error)?;
    Ok(Json(json!({
        "mandatory_annotations": settings.minidump.mandatory_annotations.unwrap_or_default(),
    })))
}

#[derive(Deserialize)]
struct UpdateMinidumpSettingsBody {
    mandatory_annotations: Vec<String>,
}

async fn update_product_minidump_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateMinidumpSettingsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let annotations: Vec<String> = body
        .mandatory_annotations
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let minidump = data::product_settings::MinidumpSettings {
        mandatory_annotations: if annotations.is_empty() {
            None
        } else {
            Some(annotations)
        },
    };
    let saved = repos::product_settings::ProductSettingsRepo::upsert_minidump(&db, &id, minidump)
        .await
        .map_err(server_error)?;
    Ok(Json(json!({
        "mandatory_annotations": saved.minidump.mandatory_annotations.unwrap_or_default(),
    })))
}

// --------------------------------------------------------------------
// Validation scripts
// --------------------------------------------------------------------

async fn list_validation_scripts(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let scripts = repos::validation_scripts::ValidationScriptsRepo::list(&db, &id)
        .await
        .map_err(server_error)?;

    let result: Vec<Value> = scripts
        .into_iter()
        .map(|s| json!({ "id": s.id, "name": s.name, "created_at": s.created_at }))
        .collect();
    Ok(Json(Value::Array(result)))
}

#[derive(Deserialize)]
struct UploadValidationScriptBody {
    name: String,
    content: String,
}

async fn upload_validation_script(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UploadValidationScriptBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "name is required".to_string()));
    }
    if body.content.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "content is required".to_string()));
    }

    let script =
        repos::validation_scripts::ValidationScriptsRepo::create(&db, &id, &name, &body.content)
            .await
            .map_err(server_error)?;
    Ok(Json(
        json!({ "id": script.id, "name": script.name, "created_at": script.created_at }),
    ))
}

async fn get_validation_script(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((id, sid)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let script = repos::validation_scripts::ValidationScriptsRepo::get(&db, &sid, &id)
        .await
        .map_err(server_error)?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "Script not found".to_string()))?;

    Ok(Json(json!({
        "id": script.id,
        "name": script.name,
        "content": script.content,
        "created_at": script.created_at,
    })))
}

async fn delete_validation_script(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((id, sid)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    repos::validation_scripts::ValidationScriptsRepo::delete(&db, &sid, &id)
        .await
        .map_err(server_error)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct UpdateProductTokenBody {
    product_token: Option<String>,
}

async fn get_product_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<([(header::HeaderName, &'static str); 1], Json<Value>), (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        "SELECT product_token AS productToken FROM ONLY type::record('products', $id)",
        vec![("id", json!(id))],
    )
    .await?;
    rows.into_iter()
        .find(Value::is_object)
        .map(|row| ([(header::CACHE_CONTROL, "private, no-store")], Json(row)))
        .ok_or_else(|| not_found(&id))
}

async fn update_product_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateProductTokenBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let token = body
        .product_token
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(common::token::generate_product_token);

    let rows = run_value(
        &db,
        &format!("UPDATE type::record('products', $id) SET product_token = $new_token RETURN {PRODUCT_PROJ}, product_token AS productToken"),
        vec![("id", Value::String(id.clone())), ("new_token", Value::String(token))],
    )
    .await?;

    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| not_found(&id))
}

// --------------------------------------------------------------------
// Global app settings (admin-only)
// --------------------------------------------------------------------

async fn get_app_email_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;

    let settings = repos::app_settings::AppSettingsRepo::get_or_create(&s.repo.db)
        .await
        .map_err(server_error)?;
    let email = settings.email;
    Ok(Json(json!({
        "recovery_subject": email.recovery_subject.unwrap_or_default(),
        "recovery_html_template": email.recovery_html_template.unwrap_or_default(),
        "recovery_text_template": email.recovery_text_template.unwrap_or_default(),
        "default_recovery_html_template": crate::routes::auth::DEFAULT_RECOVERY_HTML,
        "default_recovery_text_template": crate::routes::auth::DEFAULT_RECOVERY_TEXT,
    })))
}

#[derive(Deserialize)]
struct UpdateAppEmailSettingsBody {
    recovery_subject: Option<String>,
    recovery_html_template: Option<String>,
    recovery_text_template: Option<String>,
}

async fn update_app_email_settings(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<UpdateAppEmailSettingsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;

    let email = data::app_settings::AppEmailSettings {
        recovery_subject: body.recovery_subject.filter(|s| !s.is_empty()),
        recovery_html_template: body.recovery_html_template.filter(|s| !s.is_empty()),
        recovery_text_template: body.recovery_text_template.filter(|s| !s.is_empty()),
    };
    let saved = repos::app_settings::AppSettingsRepo::upsert_email(&s.repo.db, email)
        .await
        .map_err(server_error)?;
    Ok(Json(json!({
        "recovery_subject": saved.email.recovery_subject.unwrap_or_default(),
        "recovery_html_template": saved.email.recovery_html_template.unwrap_or_default(),
        "recovery_text_template": saved.email.recovery_text_template.unwrap_or_default(),
    })))
}

// --------------------------------------------------------------------
// memberships
// --------------------------------------------------------------------

async fn list_members(
    State(s): State<AppState>,
    session: Session,
    Path(pid): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    // Viewing the member list is open to any member of the product (mutations
    // require maintainer, enforced on grant/revoke). RLS on user_access is the
    // backstop; this explicit check rejects non-members with a clean 403.
    crate::access::require_session_product_role(&session, &s.repo.db, &pid, "readonly")
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        "SELECT
            meta::id(user_id)    AS userId,
            meta::id(product_id) AS productId,
            role,
            {
              id: meta::id(user_id),
              email: user_id.email,
              name: user_id.name,
              avatar: user_id.avatar,
              isAdmin: user_id.is_admin,
              joinedAt: user_id.created_at
            } AS user
         FROM user_access WHERE product_id = type::record('products', $pid)",
        vec![("pid", Value::String(pid))],
    )
    .await?;
    Ok(Json(Value::Array(rows)))
}

#[derive(Deserialize)]
struct GrantBody {
    role: String,
}

async fn grant_access(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
    Json(body): Json<GrantBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE user_access WHERE user_id = type::record('users', $uid)
                              AND product_id = type::record('products', $pid)",
        vec![
            ("uid", Value::String(uid.clone())),
            ("pid", Value::String(pid.clone())),
        ],
    )
    .await?;
    run_value(
        &db,
        "CREATE user_access CONTENT {
            user_id: type::record('users', $uid),
            product_id: type::record('products', $pid),
            role: $role,
            created_at: time::now(),
            updated_at: time::now()
        }",
        vec![
            ("uid", Value::String(uid)),
            ("pid", Value::String(pid)),
            ("role", Value::String(body.role)),
        ],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_access(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((pid, uid)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE user_access WHERE user_id = type::record('users', $uid)
                              AND product_id = type::record('products', $pid)",
        vec![("uid", Value::String(uid)), ("pid", Value::String(pid))],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------------
// crashes
// --------------------------------------------------------------------

#[derive(Deserialize)]
struct CrashListMetadataQuery {
    #[serde(rename = "productId")]
    product_id: String,
    #[serde(default)]
    groups: String,
}

async fn product_groups(
    db: &Surreal<Any>,
    product: &str,
) -> Result<Vec<Value>, (StatusCode, String)> {
    let sql = format!(
        "SELECT {GROUP_PROJ} FROM crash_groups
         WHERE product_id = type::record('products', $pid)
         ORDER BY count DESC, id ASC"
    );
    run_value(db, &sql, vec![("pid", json!(product))]).await
}

async fn load_activity(db: &Surreal<Any>, product: &str) -> Result<Activity, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT report.version AS version, created_at, group_id, id
         FROM crashes WHERE product_id = type::record('products', $pid)",
        vec![("pid", json!(product))],
    )
    .await?;
    let now = OffsetDateTime::now_utc();
    let mut activity = Activity::default();
    for row in rows {
        let version = row["version"].as_str().filter(|v| !v.is_empty());
        if let Some(version) = version {
            activity.versions.insert(version.to_owned());
        }
        let Some(gid) = row["group_id"].as_str() else {
            continue;
        };
        let group = activity.groups.entry(extract_short_id(gid)).or_default();
        group.count += 1;
        let Some(at) = crash_time(&row["created_at"]) else {
            continue;
        };
        if let Some(bucket) = trend_bucket(at, now) {
            group.trend[bucket] += 1;
        }
        if let (Some(version), Some(id)) = (version, row["id"].as_str()) {
            VersionMatch::record(group, version, extract_short_id(id), at);
        }
    }
    Ok(activity)
}

async fn crash_list_metadata(
    State(s): State<AppState>,
    session: Session,
    Query(q): Query<CrashListMetadataQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    let groups = product_groups(&db, &q.product_id).await?;
    let activity = s
        .activity_cache
        .get_or_load(
            &db,
            &q.product_id,
            &groups,
            load_activity(&db, &q.product_id),
        )
        .await?;
    let trends: HashMap<_, _> = q
        .groups
        .split(',')
        .filter(|id| !id.is_empty())
        .take(100)
        .map(|id| (id, activity.groups.get(id).map_or([0; 14], |g| g.trend)))
        .collect();
    Ok(Json(json!({
        "versions": activity.versions.iter().rev().collect::<Vec<_>>(),
        "trends": trends,
    })))
}

#[derive(Deserialize)]
struct ListGroupsQuery {
    #[serde(rename = "productId")]
    product_id: String,
    version: Option<String>,
    status: Option<String>,
    search: Option<String>,
    sort: Option<String>,
    /// Keep only groups with at least one crash carrying a user description.
    #[serde(rename = "hasUserText")]
    has_user_text: Option<bool>,
    /// Skip crash-level enrichment when the caller only needs the group rows.
    details: Option<bool>,
    /// Include bounded member previews for the returned page, without trends.
    previews: Option<bool>,
    limit: Option<usize>,
    offset: Option<usize>,
}

fn can_list_groups_without_details(q: &ListGroupsQuery) -> bool {
    q.details == Some(false)
        && (q.previews != Some(true)
            || q.version
                .as_deref()
                .is_none_or(|v| v.is_empty() || v == "all"))
        && !q.has_user_text.unwrap_or(false)
        && q.search
            .as_deref()
            .is_none_or(|search| search.trim().is_empty())
        && matches!(
            q.sort.as_deref(),
            None | Some("") | Some("count") | Some("recent")
        )
}

async fn list_groups_without_details(
    state: &AppState,
    db: &Arc<Surreal<Any>>,
    q: &ListGroupsQuery,
) -> Result<Json<Value>, (StatusCode, String)> {
    let mut groups = product_groups(db, &q.product_id).await?;
    if let Some(version) = q
        .version
        .as_deref()
        .filter(|v| !v.is_empty() && *v != "all")
    {
        let activity = state
            .activity_cache
            .get_or_load(db, &q.product_id, &groups, load_activity(db, &q.product_id))
            .await?;
        groups.retain_mut(|group| {
            let id = extract_short_id(group["id"].as_str().unwrap_or_default());
            let Some(stats) = activity.groups.get(&id) else {
                return false;
            };
            let Some(matching) = stats.versions.get(version) else {
                return false;
            };
            group["count"] = json!(stats.count);
            group["matchingCount"] = json!(matching.count);
            group["latestMatchingCrashId"] = json!(matching.latest_id);
            true
        });
    }

    if let Some(status) = q
        .status
        .as_deref()
        .filter(|status| *status != "all" && !status.is_empty())
    {
        groups.retain(|group| group.get("status").and_then(Value::as_str) == Some(status));
    }
    if q.sort.as_deref() == Some("recent") {
        groups.sort_by(|a, b| {
            b.get("lastSeen")
                .and_then(Value::as_str)
                .cmp(&a.get("lastSeen").and_then(Value::as_str))
        });
    }

    let total = groups.len();
    let offset = q.offset.unwrap_or(0);
    let limit = q.limit.unwrap_or(groups.len());
    let mut groups: Vec<Value> = groups.into_iter().skip(offset).take(limit).collect();

    if q.previews == Some(true) && !groups.is_empty() {
        let ids: Vec<String> = groups
            .iter()
            .map(|group| extract_short_id(group["id"].as_str().unwrap_or_default()))
            .collect();
        // Avoid running a separate SELECT for every group inside the database.
        // That query shape stalled the production datastore during rollout.
        let group_records: Vec<_> = ids
            .iter()
            .map(|id| RecordId::new("crash_groups", id.clone()))
            .collect();
        let query = db
            .query(format!(
                "{CRASH_SUMMARIES_SELECT}
                 WHERE product_id = type::record('products', $pid) AND group_id IN $ids
                 ORDER BY created_at DESC, id ASC TIMEOUT 3s"
            ))
            .bind(("pid", q.product_id.clone()))
            .bind(("ids", group_records));
        let previews = async {
            let mut response = query.await.map_err(server_error)?;
            response.take::<Vec<Value>>(0).map_err(server_error)
        };
        // A preview failure should still leave the list usable. The UI can
        // fall back to the existing single-group occurrence lookup.
        if let Ok(rows) = previews.await {
            let mut previews: HashMap<String, Vec<Value>> = HashMap::new();
            for mut crash in rows {
                let Some(id) = crash["groupId"].as_str().map(extract_short_id) else {
                    continue;
                };
                let preview = previews.entry(id).or_default();
                if preview.len() < GROUP_CRASH_PREVIEW {
                    lift_report_fields(&mut crash);
                    if let Some(obj) = crash.as_object_mut() {
                        obj.remove("group_id");
                    }
                    preview.push(crash);
                }
            }
            for (group, id) in groups.iter_mut().zip(ids) {
                let preview = previews.remove(&id).unwrap_or_default();
                *group = apply_rep(std::mem::take(group), preview.first());
                group["crashes"] = Value::Array(preview);
            }
        }
    }

    Ok(Json(json!({
        "groups": groups,
        "total": total,
        "versions": [],
    })))
}

async fn list_groups(
    State(s): State<AppState>,
    session: Session,
    Query(q): Query<ListGroupsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    if can_list_groups_without_details(&q) {
        return list_groups_without_details(&s, &db, &q).await;
    }
    // Projects the same per-crash fields as compose_group's member list, so the
    // rows double as the expanded-row preview (`crashes`) on each group — the
    // UI expands a group without a round trip.
    let reps_sql = format!(
        "{CRASH_SUMMARIES_SELECT}
        WHERE product_id = type::record('products', $pid)
        ORDER BY created_at DESC, id ASC"
    );
    let (base_res, reps_res, user_text_res) = tokio::join!(
        product_groups(&db, &q.product_id),
        run_value(&db, &reps_sql, vec![("pid", Value::String(q.product_id.clone()))]),
        user_text_crash_ids(
            &db,
            "product_id = type::record('products', $pid)",
            vec![("pid", Value::String(q.product_id.clone()))],
        ),
    );
    let base = base_res?;
    let mut rep_rows = reps_res?;
    for row in &mut rep_rows {
        lift_report_fields(row);
    }
    let user_text_crashes = user_text_res?;

    let mut reps: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut previews: std::collections::HashMap<String, Vec<Value>> =
        std::collections::HashMap::new();
    let mut counts: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut trends: std::collections::HashMap<String, [u64; 14]> = std::collections::HashMap::new();
    let mut versions_set = std::collections::BTreeSet::new();
    let mut groups_with_user_text: HashSet<String> = HashSet::new();
    // Member crashes matching the crash-level filters, which is what the
    // expanded row lists — not the group's total, which stays in `count`.
    let mut matching_counts: std::collections::HashMap<String, u64> =
        std::collections::HashMap::new();
    let only_user_text = q.has_user_text.unwrap_or(false);
    // Crash-level filters select individual crashes; a group survives when it
    // holds at least one match. A group's crashes can span several versions —
    // matching on the group's representative crash used to hide a group that
    // genuinely contains crashes of the requested version.
    let version_filter = q
        .version
        .as_deref()
        .filter(|v| *v != "all" && !v.is_empty());
    let crash_level_filter = only_user_text || version_filter.is_some();
    let now = OffsetDateTime::now_utc();

    for r in rep_rows {
        if let Some(v) = r.get("version").and_then(|v| v.as_str())
            && !v.is_empty()
        {
            versions_set.insert(v.to_string());
        }
        let Some(gid_raw) = r.get("group_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let gid = extract_short_id(gid_raw);

        *counts.entry(gid.clone()).or_insert(0) += 1;

        let has_user_text = r
            .get("id")
            .and_then(|v| v.as_str())
            .is_some_and(|id| user_text_crashes.contains_key(id));
        if has_user_text {
            groups_with_user_text.insert(gid.clone());
        }

        // With the filter on, a group's member list is narrowed to the crashes
        // that actually match, so expanding a row shows only those rather than
        // every crash in the group. Only the member list narrows: `count` and
        // the trend below stay the group's real activity, which is what the
        // Events column and the sparkline report.
        let matches_version = version_filter
            .is_none_or(|want| r.get("version").and_then(|v| v.as_str()) == Some(want));
        if (!only_user_text || has_user_text) && matches_version {
            *matching_counts.entry(gid.clone()).or_insert(0) += 1;

            // Newest-first preview of the group's member crashes. The full list
            // is available from /crashes/{id}/crashes when the user asks for more.
            let preview = previews.entry(gid.clone()).or_default();
            if preview.len() < GROUP_CRASH_PREVIEW {
                let mut c = r.clone();
                if let Some(obj) = c.as_object_mut() {
                    obj.remove("group_id");
                    obj.insert("hasUserText".into(), json!(has_user_text));
                }
                preview.push(c);
            }
        }

        // 30D trend: 14 two-day buckets; bucket 0 = oldest, 13 = most recent
        if let Some(bucket) = crash_time(&r["created_at"]).and_then(|at| trend_bucket(at, now)) {
            trends.entry(gid.clone()).or_insert([0u64; 14])[bucket] += 1;
        }

        reps.entry(gid).or_insert(r);
    }
    let versions_list: Vec<String> = versions_set.into_iter().rev().collect();

    let mut groups: Vec<Value> = base
        .into_iter()
        .map(|g| {
            // meta::id() can return "⟨uuid⟩" with angle brackets; normalise so
            // the lookup into counts/trends/reps (keyed by plain UUID) always works.
            let gid = extract_short_id(g.get("id").and_then(|v| v.as_str()).unwrap_or_default());
            let mut merged = apply_rep(g, reps.get(&gid));
            if let Some(obj) = merged.as_object_mut() {
                if let Some(&actual) = counts.get(&gid) {
                    obj.insert("count".into(), json!(actual));
                }
                let trend = trends
                    .get(&gid)
                    .map(|t| t.iter().map(|&c| json!(c)).collect::<Vec<_>>())
                    .unwrap_or_else(|| vec![json!(0u64); 14]);
                obj.insert("trend".into(), json!(trend));
                let preview = previews.remove(&gid).unwrap_or_default();
                obj.insert("crashes".into(), Value::Array(preview));
                obj.insert(
                    "hasUserText".into(),
                    json!(groups_with_user_text.contains(&gid)),
                );
                obj.insert(
                    "matchingCount".into(),
                    json!(matching_counts.get(&gid).copied().unwrap_or(0)),
                );
            }
            merged
        })
        .collect();

    if crash_level_filter {
        groups.retain(|g| {
            g.get("matchingCount")
                .and_then(|v| v.as_u64())
                .is_some_and(|n| n > 0)
        });
    }
    if let Some(st) = q.status.as_deref().filter(|x| *x != "all" && !x.is_empty()) {
        groups.retain(|g| g.get("status").and_then(|v| v.as_str()) == Some(st));
    }
    if let Some(search) = q.search.as_deref().filter(|s| !s.trim().is_empty()) {
        let needle = search.to_lowercase();
        groups.retain(|g| {
            let t = g
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_lowercase();
            let f = g
                .get("topFrame")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_lowercase();
            t.contains(&needle) || f.contains(&needle)
        });
    }

    match q.sort.as_deref() {
        Some("recent") => groups.sort_by(|a, b| {
            b.get("lastSeen")
                .and_then(|v| v.as_str())
                .cmp(&a.get("lastSeen").and_then(|v| v.as_str()))
        }),
        Some("similarity") => groups.sort_by(|a, b| {
            b.get("similarity")
                .and_then(|v| v.as_f64())
                .partial_cmp(&a.get("similarity").and_then(|v| v.as_f64()))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        Some("version") => groups.sort_by(|a, b| {
            b.get("version")
                .and_then(|v| v.as_str())
                .cmp(&a.get("version").and_then(|v| v.as_str()))
        }),
        _ => {}
    }

    let total = groups.len();
    let off = q.offset.unwrap_or(0);
    let lim = q.limit.unwrap_or(groups.len());
    let mut slice: Vec<Value> = groups.into_iter().skip(off).take(lim).collect();

    // Only the previews on this page are worth probing; everything filtered or
    // paged away is never rendered. Collect across the whole page so the probes
    // go out together instead of a round trip per group.
    let mut targets: Vec<(usize, usize, String)> = Vec::new();
    for (gi, group) in slice.iter().enumerate() {
        let Some(preview) = group.get("crashes").and_then(|v| v.as_array()) else {
            continue;
        };
        for (ci, crash) in preview.iter().enumerate() {
            if let Some(id) = crash.get("id").and_then(|v| v.as_str())
                && let Some(path) = user_text_crashes.get(id)
            {
                targets.push((gi, ci, path.clone()));
            }
        }
    }
    let paths: Vec<String> = targets.iter().map(|(_, _, p)| p.clone()).collect();
    for ((gi, ci, _), present) in targets.iter().zip(objects_present(&s.storage, &paths).await) {
        if let Some(obj) = slice[*gi]
            .get_mut("crashes")
            .and_then(|v| v.as_array_mut())
            .and_then(|a| a.get_mut(*ci))
            .and_then(|v| v.as_object_mut())
        {
            obj.insert("userTextAvailable".into(), json!(present));
        }
    }
    let versions: Vec<Value> = versions_list.into_iter().map(Value::String).collect();

    Ok(Json(json!({
        "groups": slice,
        "total": total,
        "versions": versions,
    })))
}

async fn get_group(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    let g = compose_group(&db, &id, true).await?;
    match g {
        Some(v) => Ok(Json(v)),
        None => Err(not_found(&id)),
    }
}

#[derive(Deserialize)]
struct GroupCrashesQuery {
    /// Mirror the list's crash-level filters, so "load more" stays within the
    /// same subset the expanded row was showing.
    #[serde(rename = "hasUserText")]
    has_user_text: Option<bool>,
    version: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    /// Fetch event summaries without waiting for attachment availability.
    preview: Option<bool>,
}

/// Paged member crashes of one group. Cheaper than GET /crashes/{id}, which
/// also composes notes, related groups and the representative crash — this is
/// what the list view calls when a user expands past the inline preview.
async fn list_group_crashes(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Query(q): Query<GroupCrashesQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;

    let only_user_text = q.has_user_text.unwrap_or(false);
    // Narrowing has to happen in the query, or LIMIT/START would page over rows
    // that are then filtered away and `total` would not match what is listed.
    let mut filter_clause = String::new();
    if only_user_text {
        filter_clause
            .push_str(" AND id IN (SELECT VALUE crash_id FROM attachments WHERE name = 'user-text')");
    }
    let version_filter = q
        .version
        .as_deref()
        .filter(|v| *v != "all" && !v.is_empty());
    if version_filter.is_some() {
        filter_clause.push_str(" AND report.version = $version");
    }
    let user_text_clause = filter_clause.as_str();

    let offset = q.offset.unwrap_or(0);
    let mut sql = format!("{GROUP_CRASHES_SELECT}{user_text_clause} ORDER BY created_at DESC, id ASC");
    if let Some(limit) = q.limit {
        sql.push_str(&format!(" LIMIT {limit}"));
    }
    if offset > 0 {
        sql.push_str(&format!(" START {offset}"));
    }

    let preview = q.preview == Some(true);
    let count_sql = if preview && user_text_clause.is_empty() {
        "SELECT count AS total FROM ONLY type::record('crash_groups', $gid)".to_string()
    } else {
        format!(
            "SELECT count() AS total FROM crashes
             WHERE group_id = type::record('crash_groups', $gid){user_text_clause}
             GROUP ALL"
        )
    };
    let mut binds = vec![("gid", Value::String(id.clone()))];
    if let Some(version) = version_filter {
        binds.push(("version", Value::String(version.to_string())));
    }
    let (crashes, totals) = tokio::try_join!(
        run_value(&db, &sql, binds.clone()),
        run_value(&db, &count_sql, binds),
    )?;
    let mut crashes = crashes;
    for crash in &mut crashes {
        lift_report_fields(crash);
    }
    let total = totals
        .first()
        .and_then(|v| v.get("total"))
        .and_then(|v| v.as_u64())
        .unwrap_or(crashes.len() as u64);

    if crashes.is_empty() {
        return Ok(Json(json!({ "crashes": crashes, "total": total })));
    }

    let ids: Vec<_> = crashes
        .iter()
        .filter_map(|row| row["id"].as_str())
        .map(|id| RecordId::new("crashes", extract_short_id(id)))
        .collect();
    let mut response = db
        .query("SELECT meta::id(crash_id) AS crash, storage_path AS path
                FROM attachments WHERE name = 'user-text' AND crash_id IN $ids")
        .bind(("ids", ids))
        .await
        .map_err(server_error)?;
    let rows: Vec<Value> = response.take(0).map_err(server_error)?;
    let user_text_crashes: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| {
            let id = extract_short_id(row["crash"].as_str()?);
            Some((id, row["path"].as_str()?.to_owned()))
        })
        .collect();
    // Same marker the list response puts on its inline previews, so a row keeps
    // its user-description flag after "load more" replaces the preview.
    for crash in &mut crashes {
        let has = crash
            .get("id")
            .and_then(|v| v.as_str())
            .is_some_and(|cid| user_text_crashes.contains_key(cid));
        if let Some(obj) = crash.as_object_mut() {
            obj.insert("hasUserText".into(), json!(has));
        }
    }
    if !preview {
        mark_user_text_availability(&s.storage, &mut crashes, &user_text_crashes).await;
    }

    Ok(Json(json!({ "crashes": crashes, "total": total })))
}

#[derive(Deserialize)]
struct CrashDetailQuery {
    compact: Option<bool>,
}

async fn get_crash(
    State(s): State<AppState>,
    session: Session,
    Path(crash_id): Path<String>,
    Query(q): Query<CrashDetailQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    // Public readers get the same diagnostic summary as the crash lists.
    // The full processed report can contain reporter details and machine state.
    let crashes = run_value(
        &db,
        "SELECT id, product_id, group_id, created_at,
            (report.exceptionType ?? report.crash_info.type) AS exception_type,
            IF fn::auth::has_product_role(product_id, 'readonly') THEN report
            ELSE report.{ title, topFrame, file, line, version, build, address, platform,
                          os, at, commit, signal, exceptionType, exceptionTypeShort, similarity }
            END AS report
         FROM ONLY type::record('crashes', $cid)",
        vec![("cid", Value::String(crash_id.clone()))],
    )
    .await?;
    let Some(row) = crashes.into_iter().find(|v| !v.is_null()) else {
        return Err(not_found(&crash_id));
    };

    let group_id = row
        .get("group_id")
        .and_then(|v| v.as_str())
        .map(extract_short_id)
        .unwrap_or_default();
    let attachments = async {
        let rows = load_attachment_rows(&db, &crash_id).await?;
        let missing = missing_attachment_objects(&s.storage, &rows).await;
        Ok(split_crash_attachments(rows, &missing))
    };
    let ((attachments, user_text), annotation_rows, group) = tokio::try_join!(
        attachments,
        run_value(
            &db,
            "SELECT key, value, source
             FROM annotations
             WHERE crash_id = type::record('crashes', $cid)
             ORDER BY source, key",
            vec![("cid", Value::String(crash_id.clone()))],
        ),
        compose_group(&db, &group_id, !q.compact.unwrap_or(false)),
    )?;
    let annotations = build_annotations_map(annotation_rows);

    let mut crash_value = hydrate_crash(&row, attachments, user_text);
    if let Some(obj) = crash_value.as_object_mut() {
        obj.insert("annotations".into(), Value::Object(annotations));
        if let Some(exception) = row.get("exception_type").and_then(Value::as_str) {
            obj.insert("exceptionType".into(), json!(exception));
        }
    }

    let Some(mut group) = group else {
        return Err(not_found(&crash_id));
    };
    if q.compact == Some(true) {
        group = apply_rep(group, Some(&crash_value));
        group["crashes"] = json!([]);
    }
    Ok(Json(json!({ "crash": crash_value, "group": group })))
}

async fn delete_crash(
    State(s): State<AppState>,
    session: Session,
    Path(crash_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let (product_id, group_id) = crash_product_and_group(&s.repo.db, &crash_id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;

    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE annotations WHERE crash_id = type::record('crashes', $cid)",
        vec![("cid", Value::String(crash_id.clone()))],
    )
    .await?;
    run_value(
        &db,
        "DELETE attachments WHERE crash_id = type::record('crashes', $cid)",
        vec![("cid", Value::String(crash_id.clone()))],
    )
    .await?;
    run_value(
        &db,
        "DELETE type::record('crashes', $cid)",
        vec![("cid", Value::String(crash_id))],
    )
    .await?;

    if let Some(group_id) = group_id {
        refresh_or_delete_group_after_crash_delete(&db, &group_id).await?;
    }

    Ok(StatusCode::NO_CONTENT)
}

async fn delete_group(
    State(s): State<AppState>,
    session: Session,
    Path(group_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let product_id = product_id_for_crash_group(&s.repo.db, &group_id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;

    let db = s.user_db(&session).await?;
    delete_group_contents(&db, &group_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_group_contents(
    db: &Surreal<Any>,
    group_id: &str,
) -> Result<(), (StatusCode, String)> {
    let args = vec![("gid", Value::String(group_id.to_string()))];
    for sql in [
        "DELETE annotations WHERE group_id = type::record('crash_groups', $gid)",
        "DELETE annotations WHERE crash_id IN (
            SELECT VALUE id FROM crashes WHERE group_id = type::record('crash_groups', $gid)
        )",
        "DELETE attachments WHERE crash_id IN (
            SELECT VALUE id FROM crashes WHERE group_id = type::record('crash_groups', $gid)
        )",
        "DELETE crashes WHERE group_id = type::record('crash_groups', $gid)",
        "DELETE type::record('crash_groups', $gid)",
    ] {
        run_value(db, sql, args.clone()).await?;
    }
    Ok(())
}

async fn refresh_or_delete_group_after_crash_delete(
    db: &Surreal<Any>,
    group_id: &str,
) -> Result<(), (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT created_at
         FROM crashes
         WHERE group_id = type::record('crash_groups', $gid)
         ORDER BY created_at ASC",
        vec![("gid", Value::String(group_id.to_string()))],
    )
    .await?;
    if rows.is_empty() {
        delete_group_contents(db, group_id).await?;
        return Ok(());
    }

    let first_seen = rows
        .first()
        .and_then(|r| r.get("created_at"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| server_error("remaining crash is missing created_at"))?
        .to_string();
    let last_seen = rows
        .last()
        .and_then(|r| r.get("created_at"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| server_error("remaining crash is missing created_at"))?
        .to_string();
    run_value(
        db,
        "UPDATE type::record('crash_groups', $gid) SET
            count = $count,
            first_seen = <datetime>$first_seen,
            last_seen = <datetime>$last_seen,
            updated_at = time::now()",
        vec![
            ("gid", Value::String(group_id.to_string())),
            ("count", Value::Number((rows.len() as i64).into())),
            ("first_seen", Value::String(first_seen)),
            ("last_seen", Value::String(last_seen)),
        ],
    )
    .await?;
    Ok(())
}

fn build_annotations_map(rows: Vec<Value>) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    for row in rows {
        if let (Some(key), Some(value)) = (
            row.get("key").and_then(|v| v.as_str()),
            row.get("value").and_then(|v| v.as_str()),
        ) {
            // script source wins over submission for the same key
            let source = row
                .get("source")
                .and_then(|v| v.as_str())
                .unwrap_or("submission");
            if source == "script" || !map.contains_key(key) {
                map.insert(key.to_string(), Value::String(value.to_string()));
            }
        }
    }
    map
}

fn hydrate_crash(row: &Value, attachments: Vec<Value>, user_text: Option<Value>) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(id) = row.get("id").and_then(|v| v.as_str()) {
        out.insert("id".into(), Value::String(extract_short_id(id)));
    }
    if let Some(gid) = row.get("group_id").and_then(|v| v.as_str()) {
        out.insert("groupId".into(), Value::String(extract_short_id(gid)));
    }
    if let Some(pid) = row.get("product_id").and_then(|v| v.as_str()) {
        out.insert("productId".into(), Value::String(extract_short_id(pid)));
    }
    if let Some(report) = row.get("report").and_then(|v| v.as_object()) {
        for (k, v) in report {
            out.insert(k.clone(), v.clone());
        }
    }
    // Fall back to the DB record timestamp when submission_timestamp was not stored.
    if out
        .get("at")
        .and_then(|v| v.as_str())
        .map(|s| s.is_empty())
        .unwrap_or(true)
        && let Some(ts) = row.get("created_at")
    {
        out.insert("at".into(), ts.clone());
    }
    out.insert("attachments".into(), Value::Array(attachments));
    out.insert("userText".into(), user_text.unwrap_or(Value::Null));
    Value::Object(out)
}

/// How many of the two crash groups the UI offers as related.
const RELATED_LIMIT: usize = 10;

/// How alike two fingerprints are, from 0.0 to 1.0.
///
/// Two measures, and the better of the two wins.
///
/// The leading run of identical frames says the two crashes happened in the
/// same place. That alone is not enough here: an uncaught C++ exception unwinds
/// through KERNELBASE and libc++ before it reaches our code, and those frames
/// vary between dumps of the same bug, so the run often breaks at the first
/// frame. Measured against production, the exercises crash scored 6% against
/// its own duplicate that way, below an unrelated configuration crash at 31%.
///
/// Sharing frames anywhere is the more robust signal when the top of the stack
/// is noise, so the second measure is how much of the two frame sets overlap.
/// The same pair scores 88% that way, and all three exercises groups sort above
/// everything unrelated.
///
/// Frames are compared case-insensitively. Windows records whatever case the
/// loader used for a module, so Workrave.exe and workrave.exe are the same
/// binary and must not read as different crashes.
pub(crate) fn fingerprint_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let a: Vec<String> = a.split('|').map(|f| f.to_lowercase()).collect();
    let b: Vec<String> = b.split('|').map(|f| f.to_lowercase()).collect();

    let longest = a.len().max(b.len()) as f64;
    let shared_prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let prefix_score = shared_prefix as f64 / longest;

    let set_a: std::collections::HashSet<&String> = a.iter().collect();
    let set_b: std::collections::HashSet<&String> = b.iter().collect();
    let union = set_a.union(&set_b).count();
    let overlap_score = if union == 0 {
        0.0
    } else {
        set_a.intersection(&set_b).count() as f64 / union as f64
    };

    prefix_score.max(overlap_score)
}

async fn compose_group(
    db: &Surreal<Any>,
    id: &str,
    include_events: bool,
) -> Result<Option<Value>, (StatusCode, String)> {
    let rows = run_value(
        db,
        &format!("SELECT {GROUP_PROJ} FROM ONLY type::record('crash_groups', $id)"),
        vec![("id", Value::String(id.into()))],
    )
    .await?;
    let Some(base) = rows.into_iter().find(Value::is_object) else {
        return Ok(None);
    };

    let mut group = base;
    if include_events {
        let rep_rows = run_value(
            db,
            "SELECT
            created_at,
            report.title              AS title,
            report.topFrame           AS topFrame,
            report.file               AS file,
            report.line               AS line,
            report.address            AS address,
            report.platform           AS platform,
            report.version            AS version,
            report.build              AS build,
            (report.exceptionType     ?? report.crash_info.type) AS exceptionType,
            report.exceptionTypeShort AS exceptionTypeShort,
            report.similarity         AS similarity
         FROM crashes
         WHERE group_id = type::record('crash_groups', $gid)
         ORDER BY created_at DESC, id ASC LIMIT 1",
            vec![("gid", Value::String(id.into()))],
        )
        .await?;
        group = apply_rep(group, rep_rows.first());
        let mut crash_rows = run_value(
            db,
            &format!("{GROUP_CRASHES_SELECT} ORDER BY created_at DESC, id ASC"),
            vec![("gid", Value::String(id.into()))],
        )
        .await?;
        for row in &mut crash_rows {
            lift_report_fields(row);
        }
        group["count"] = json!(crash_rows.len());
        group["crashes"] = Value::Array(crash_rows);
    }

    let notes = run_value(
        db,
        "SELECT meta::id(id) AS id, author, value AS body, created_at AS at
         FROM annotations
         WHERE source = 'user' AND group_id = type::record('crash_groups', $gid)
         ORDER BY created_at",
        vec![("gid", Value::String(id.into()))],
    );

    let group_obj = group.as_object_mut().unwrap();
    let product_id = group_obj
        .get("productId")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let own_side = MergeSide {
        status: group_obj
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("new")
            .to_string(),
        fixed_in_version: group_obj
            .get("fixedInVersion")
            .and_then(|v| v.as_str())
            .map(String::from),
        assignee: group_obj
            .get("assignee")
            .and_then(|v| v.as_str())
            .map(String::from),
    };
    let own_fingerprint = group_obj
        .get("fingerprint")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    // Every group in the product, ranked by how much of its stack matches this
    // one. Products hold tens of groups, not thousands, so this stays cheap.
    let candidates = run_value(
        db,
        "SELECT meta::id(id) AS id, count, status, signal, fingerprint, fixed_in_version,
                IF assignee != NONE THEN meta::id(assignee) ELSE NONE END AS assignee
         FROM crash_groups
         WHERE product_id = type::record('products', $pid)
           AND id != type::record('crash_groups', $gid)",
        vec![
            ("pid", Value::String(product_id.clone())),
            ("gid", Value::String(id.into())),
        ],
    );
    let (notes, candidates) = tokio::try_join!(notes, candidates)?;

    let mut scored: Vec<(f64, Value)> = Vec::new();
    for g in candidates {
        let other = g.get("fingerprint").and_then(|v| v.as_str()).unwrap_or_default();
        let similarity = fingerprint_similarity(&own_fingerprint, other);
        if similarity <= 0.0 {
            continue;
        }
        // Why the two cannot be merged, so the UI can say so instead of
        // offering a button that the server would refuse.
        let merge_blocker = merge_blocker(&own_side, &merge_side_from(&g));
        scored.push((
            similarity,
            json!({
                "id": g.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                "title": g.get("fingerprint").cloned().unwrap_or(Value::Null),
                "count": g.get("count").cloned().unwrap_or(Value::Null),
                "status": g.get("status").cloned().unwrap_or(Value::Null),
                "signal": g.get("signal").cloned().unwrap_or(Value::Null),
                "similarity": similarity,
                "mergeBlocker": merge_blocker,
            }),
        ));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let related: Vec<Value> = scored.into_iter().take(RELATED_LIMIT).map(|(_, v)| v).collect();
    group_obj.insert("notes".into(), Value::Array(notes));
    group_obj.insert("related".into(), Value::Array(related));

    Ok(Some(group))
}

async fn download_attachment(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    // Attachments may contain PII and are never exposed for public products.
    // Enforce the readonly product role explicitly (defense in depth on top of
    // the RLS gate) before reading the object. Map an authz failure to 404 so we
    // don't disclose the existence of attachments the caller can't access.
    let product_id = product_id_for_attachment(&s.repo.db, &id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readonly")
        .await
        .map_err(|_| not_found(&id))?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        "SELECT
            meta::id(id) AS id,
            name,
            filename,
            mime_type AS mimeType,
            storage_path AS storagePath
         FROM ONLY type::record('attachments', $id)",
        vec![("id", Value::String(id.clone()))],
    )
    .await?;
    let row = rows.into_iter().next().filter(|v| v.is_object());
    let Some(row) = row else {
        return Err(not_found(&id));
    };

    let storage_path = row
        .get("storagePath")
        .and_then(|v| v.as_str())
        .ok_or_else(|| bad("attachment missing storage path"))?;
    let object = s
        .storage
        .get(&ObjectPath::from(storage_path))
        .await
        .map_err(storage_error)?;
    let bytes = object.bytes().await.map_err(storage_error)?;

    let filename = attachment_filename(
        row.get("name").and_then(|v| v.as_str()),
        row.get("filename").and_then(|v| v.as_str()),
    );
    let mime_type = row
        .get("mimeType")
        .and_then(|v| v.as_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("application/octet-stream");

    let mut response = Response::new(Body::from(bytes));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(value) = quoted_header_value("attachment; filename=", &filename) {
        response
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // Attachments carry attacker-controlled content and MIME type. Combined with
    // the forced `attachment` disposition above, prevent the browser from
    // MIME-sniffing the body into an executable/HTML type.
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct UpdateNoteBody {
    body: String,
}

async fn update_note(
    State(s): State<AppState>,
    session: Session,
    Path(note_id): Path<String>,
    Json(payload): Json<UpdateNoteBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let body = payload.body.trim();
    if body.is_empty() {
        return Err(bad("note body is empty"));
    }
    let product_id = product_id_for_user_note(&s.repo.db, &note_id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;

    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "UPDATE type::record('annotations', $id)
         SET value = $body, updated_at = time::now()
         WHERE source = 'user'",
        vec![
            ("id", Value::String(note_id)),
            ("body", Value::String(body.to_string())),
        ],
    )
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn delete_note(
    State(s): State<AppState>,
    session: Session,
    Path(note_id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let product_id = product_id_for_user_note(&s.repo.db, &note_id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;

    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE type::record('annotations', $id) WHERE source = 'user'",
        vec![("id", Value::String(note_id))],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SetStatusBody {
    status: String,
    #[serde(rename = "fixedInVersion")]
    fixed_in_version: Option<String>,
}

async fn set_status(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Json(body): Json<SetStatusBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let product_id = product_id_for_crash_group(&s.repo.db, &id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;
    if !matches!(
        body.status.as_str(),
        "new" | "triaged" | "resolved" | "wontfix" | "regressed" | "obsolete"
    ) {
        return Err(bad("unknown status"));
    }
    let fixed = body.fixed_in_version.as_deref().map(str::trim).filter(|v| !v.is_empty());
    if let Some(version) = fixed
        && semver::Version::parse(version).is_err()
    {
        return Err(bad("fixedInVersion must be a semantic version such as 1.11.2"));
    }

    let db = s.user_db(&session).await?;
    // Recorded unconditionally: reopening without a version clears it, so a
    // stale value cannot reopen the group again.
    let fixed_value = match fixed {
        Some(version) => Value::String(version.to_string()),
        None => Value::Null,
    };
    run_value(
        &db,
        "UPDATE type::record('crash_groups', $id)
         SET status = $st,
             fixed_in_version = IF $fixed = NULL THEN NONE ELSE $fixed END,
             updated_at = time::now()",
        vec![
            ("id", Value::String(id)),
            ("st", Value::String(body.status)),
            ("fixed", fixed_value),
        ],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AddNoteBody {
    body: String,
}

async fn add_note(
    State(s): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    Json(payload): Json<AddNoteBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let user = crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let product_id = product_id_for_crash_group(&s.repo.db, &id).await?;
    crate::access::require_session_product_role(&session, &s.repo.db, &product_id, "readwrite")
        .await
        .map_err(access_err)?;
    let author = user.active().name.clone();
    let db = s.user_db(&session).await?;
    let prod_rows = run_value(
        &db,
        "SELECT meta::id(product_id) AS pid FROM ONLY type::record('crash_groups', $id)",
        vec![("id", Value::String(id.clone()))],
    )
    .await?;
    let pid = prod_rows
        .into_iter()
        .next()
        .and_then(|r| r.get("pid").and_then(|v| v.as_str()).map(String::from))
        .ok_or_else(|| not_found(&id))?;

    let now = common::datetime::now_rfc3339();
    run_value(
        &db,
        "CREATE annotations CONTENT {
            source: 'user',
            value: $body,
            author: $author,
            group_id: type::record('crash_groups', $gid),
            product_id: type::record('products', $pid),
            created_at: <datetime>$at,
            updated_at: <datetime>$at
         }",
        vec![
            ("body", Value::String(payload.body.clone())),
            ("author", Value::String(author.clone())),
            ("gid", Value::String(id)),
            ("pid", Value::String(pid)),
            ("at", Value::String(now.clone())),
        ],
    )
    .await?;

    Ok(Json(json!({
        "author": author,
        "body": payload.body,
        "at": now,
    })))
}

#[derive(Deserialize)]
struct MergeBody {
    #[serde(rename = "mergedId")]
    merged_id: String,
}

fn merge_side_from(row: &Value) -> MergeSide {
    let text = |k: &str| row.get(k).and_then(|v| v.as_str()).map(String::from);
    MergeSide {
        status: text("status").unwrap_or_else(|| "new".into()),
        fixed_in_version: text("fixed_in_version").filter(|v| !v.is_empty()),
        assignee: text("assignee").filter(|v| !v.is_empty()),
    }
}

async fn merge_groups(
    State(s): State<AppState>,
    session: Session,
    Path(primary_id): Path<String>,
    Json(body): Json<MergeBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    let user = crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    if primary_id == body.merged_id {
        return Err(bad("Cannot merge a crash group with itself."));
    }
    let primary_product_id = product_id_for_crash_group(&s.repo.db, &primary_id).await?;
    let merged_product_id = product_id_for_crash_group(&s.repo.db, &body.merged_id).await?;
    if merged_product_id != primary_product_id {
        return Err(bad("Cannot merge crash groups from different products."));
    }
    crate::access::require_product_maintainer(
        &session,
        &HeaderMap::new(),
        &s.repo.db,
        &primary_product_id,
    )
    .await
    .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let author = user.user.map(|u| u.name).unwrap_or_else(|| "system".into());
    CrashGroupRepo::merge(&db, &primary_product_id, &primary_id, &body.merged_id, &author)
        .await
        .map_err(|e| match e {
            MergeError::Conflict(why) => (StatusCode::CONFLICT, format!("Cannot merge: {why}.")),
            MergeError::NotFound => not_found(&body.merged_id),
            MergeError::Repo(e) => server_error(e),
        })?;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------------
// import logging and retry
// --------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImportLogEntry {
    id: String,
    kind: ImportKind,
    product_id: String,
    subject: String,
    version: String,
    status: String,
    error: String,
    attempts: u32,
    first_failed_at: String,
    last_failed_at: String,
    retryable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryImportRef {
    id: String,
    kind: ImportKind,
}

#[derive(Deserialize)]
struct RetryImportsBody {
    imports: Vec<RetryImportRef>,
}

async fn read_storage_json(
    storage: &Arc<dyn object_store::ObjectStore>,
    path: &str,
) -> Result<Value, (StatusCode, String)> {
    let object = storage
        .get(&ObjectPath::from(path))
        .await
        .map_err(|error| server_error(format!("read {path}: {error}")))?;
    let bytes = object
        .bytes()
        .await
        .map_err(|error| server_error(format!("read {path}: {error}")))?;
    serde_json::from_slice(&bytes).map_err(|error| server_error(format!("parse {path}: {error}")))
}

fn import_context(kind: ImportKind, id: &str, value: &Value) -> Option<(String, String)> {
    let (product_id, subject) = match kind {
        ImportKind::Crash => (
            value["crash_info"]["product_id"].as_str(),
            value["report"]["title"].as_str().unwrap_or(id),
        ),
        ImportKind::Symbol => {
            (value["product_id"].as_str(), value["module_id"].as_str().unwrap_or(id))
        }
    };
    product_id
        .filter(|value| !value.is_empty())
        .map(|product_id| (product_id.to_string(), subject.to_string()))
}

fn import_version(kind: ImportKind, value: &Value) -> String {
    let version = match kind {
        ImportKind::Crash => value["report"]["version"]
            .as_str()
            .or_else(|| value["crash_info"]["version"].as_str())
            .or_else(|| value["crash_info"]["annotations"]["version"]["value"].as_str())
            .or_else(|| value["crash_info"]["annotations"]["version"].as_str())
            .or_else(|| value["crash_info"]["annotations"]["product_version"]["value"].as_str())
            .or_else(|| value["crash_info"]["annotations"]["product_version"].as_str()),
        ImportKind::Symbol => value["version"].as_str(),
    };
    version.unwrap_or_default().to_string()
}

fn import_object_id(path: &ObjectPath) -> Option<String> {
    path.to_string()
        .rsplit('/')
        .next()
        .and_then(|name| name.strip_suffix(".json"))
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn import_retry_active(failure: &ImportFailure, now: OffsetDateTime) -> bool {
    let Ok(last_failure) = OffsetDateTime::parse(&failure.last_failed_at, &Rfc3339) else {
        return false;
    };
    let grace = match failure.status {
        // Curator's automatic retry policy finishes in roughly 30 seconds.
        ImportFailureStatus::Failed => ACTIVE_IMPORT_RETRY_SECONDS,
        // Manual retries get longer in case the worker queue is briefly backed up.
        ImportFailureStatus::Retrying => STALLED_IMPORT_AGE_SECONDS,
    };
    last_failure > now - Duration::seconds(grace)
}

async fn import_failures(
    storage: &Arc<dyn object_store::ObjectStore>,
    product_id: &str,
) -> Result<Vec<ImportLogEntry>, (StatusCode, String)> {
    let mut failures = HashMap::<(ImportKind, String), ImportFailure>::new();
    let mut failure_stream = storage.list(Some(&ObjectPath::from("import-failures/")));
    while let Some(result) = failure_stream.next().await {
        let meta =
            result.map_err(|error| server_error(format!("list import failures: {error}")))?;
        let path = meta.location.to_string();
        match read_storage_json(storage, &path).await {
            Ok(value) => match serde_json::from_value::<ImportFailure>(value) {
                Ok(failure) => {
                    failures.insert((failure.kind, failure.id.clone()), failure);
                }
                Err(error) => {
                    tracing::error!(path, error = %error, "Invalid import failure marker")
                }
            },
            Err((_, error)) => tracing::error!(path, error, "Failed to read import failure marker"),
        }
    }

    let product_key = repos::record_key(product_id);
    let now = OffsetDateTime::now_utc();
    let stalled_before = now - Duration::seconds(STALLED_IMPORT_AGE_SECONDS);
    let mut entries = Vec::new();
    for (kind, prefix) in [
        (ImportKind::Crash, "processed-crashes/"),
        (ImportKind::Symbol, "processed-symbols/"),
    ] {
        let mut source_stream = storage.list(Some(&ObjectPath::from(prefix)));
        while let Some(result) = source_stream.next().await {
            let meta = result.map_err(|error| server_error(format!("list {prefix}: {error}")))?;
            let Some(id) = import_object_id(&meta.location) else {
                continue;
            };
            let path = meta.location.to_string();
            let source = match read_storage_json(storage, &path).await {
                Ok(source) => source,
                Err((_, error)) => {
                    tracing::error!(path, error, "Failed to read processed import");
                    continue;
                }
            };
            let Some((source_product_id, subject)) = import_context(kind, &id, &source) else {
                tracing::error!(path, "Processed import has no product_id");
                continue;
            };
            if repos::record_key(&source_product_id) != product_key {
                continue;
            }
            let version = import_version(kind, &source);

            if let Some(failure) = failures.remove(&(kind, id.clone())) {
                let retrying = import_retry_active(&failure, now);
                let stale_retry = failure.status == ImportFailureStatus::Retrying && !retrying;
                entries.push(ImportLogEntry {
                    id,
                    kind,
                    product_id: source_product_id,
                    subject,
                    version,
                    status: if retrying {
                        "retrying"
                    } else if stale_retry {
                        "stalled"
                    } else {
                        "failed"
                    }
                    .to_string(),
                    error: if stale_retry {
                        format!(
                            "The queued retry did not complete within five minutes. Previous error: {}",
                            failure.error
                        )
                    } else {
                        failure.error
                    },
                    attempts: failure.attempts,
                    first_failed_at: failure.first_failed_at,
                    last_failed_at: failure.last_failed_at,
                    retryable: !retrying,
                });
            } else if common::datetime::object_modified_at_nanos(&meta)
                <= stalled_before.unix_timestamp_nanos()
            {
                let at = meta.last_modified.to_rfc3339();
                entries.push(ImportLogEntry {
                    id,
                    kind,
                    product_id: source_product_id,
                    subject,
                    version,
                    status: "stalled".to_string(),
                    error: "The processed import was not committed to the database.".to_string(),
                    attempts: 0,
                    first_failed_at: at.clone(),
                    last_failed_at: at,
                    retryable: true,
                });
            }
        }
    }
    entries.sort_by_cached_key(|entry| {
        std::cmp::Reverse(OffsetDateTime::parse(&entry.last_failed_at, &Rfc3339).ok())
    });
    Ok(entries)
}

async fn list_import_logs(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<Vec<ImportLogEntry>>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    Ok(Json(import_failures(&s.storage, &pid).await?))
}

fn safe_import_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn delete_error_is_not_found(error: &object_store::Error) -> bool {
    matches!(error, object_store::Error::NotFound { .. })
        // Garage returns a missing key from S3 DeleteObjects as a generic
        // error instead of the object_store NotFound variant.
        || error.to_string().contains("code: NoSuchKey")
}

async fn retry_imports(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(body): Json<RetryImportsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    if body.imports.is_empty() || body.imports.len() > 200 {
        return Err(bad("select between 1 and 200 imports"));
    }

    let product_key = repos::record_key(&pid);
    let mut queued = 0usize;
    for import in body.imports {
        if !safe_import_id(&import.id) {
            return Err(bad("invalid import id"));
        }
        let source_path = import.kind.source_path(&import.id);
        let source = read_storage_json(&s.storage, &source_path).await?;
        let Some((source_product_id, _subject)) = import_context(import.kind, &import.id, &source)
        else {
            return Err(bad("processed import has no product_id"));
        };
        if repos::record_key(&source_product_id) != product_key {
            return Err((StatusCode::FORBIDDEN, "import belongs to another product".to_string()));
        }

        if let Err(error) = s
            .retry_request_queue
            .enqueue(&pid, import.kind, &import.id)
            .await
        {
            return Err(server_error(error));
        }
        queued += 1;
    }
    Ok(Json(json!({ "queued": queued })))
}

async fn delete_imports(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(body): Json<RetryImportsBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    if body.imports.is_empty() || body.imports.len() > 200 {
        return Err(bad("select between 1 and 200 imports"));
    }

    // Validate every object before deleting anything, so a malformed or
    // cross-product request cannot cause a partial deletion.
    let product_key = repos::record_key(&pid);
    let mut paths = Vec::with_capacity(body.imports.len());
    for import in body.imports {
        if !safe_import_id(&import.id) {
            return Err(bad("invalid import id"));
        }
        let source_path = import.kind.source_path(&import.id);
        let source = read_storage_json(&s.storage, &source_path).await?;
        let Some((source_product_id, _subject)) = import_context(import.kind, &import.id, &source)
        else {
            return Err(bad("processed import has no product_id"));
        };
        if repos::record_key(&source_product_id) != product_key {
            return Err((StatusCode::FORBIDDEN, "import belongs to another product".to_string()));
        }
        paths.push((source_path, import.kind.failure_path(&import.id)));
    }

    let mut deleted = 0usize;
    for (source_path, failure_path) in paths {
        // Remove the marker first. If deleting the source then fails, the
        // retained source remains visible as a stalled import and can be
        // retried or deleted again.
        for path in [&failure_path, &source_path] {
            if let Err(error) = s.storage.delete(&ObjectPath::from(path.as_str())).await
                && !delete_error_is_not_found(&error)
            {
                return Err(server_error(format!("delete {path}: {error}")));
            }
        }
        deleted += 1;
    }

    Ok(Json(json!({ "deleted": deleted })))
}

// --------------------------------------------------------------------
// symbols
// --------------------------------------------------------------------

#[derive(Deserialize)]
struct SymbolsQuery {
    search: Option<String>,
    arch: Option<String>,
    format: Option<String>,
    sort: Option<String>,
    references: Option<bool>,
}

/// Key identifying one build of one module: its debug file name (e.g.
/// `workrave.pdb`) plus its Breakpad debug id (e.g.
/// `E69F6CFEB918EAB84C4C44205044422E1`). This is the exact pair a symbol row
/// is uploaded under (`module_id` + `build_id`), and the exact pair
/// minidump-processor reports per loaded module -- unlike a frame's
/// `module` (the loaded *binary's* filename, e.g. `workrave.exe`, which
/// differs from the debug file name on PE/PDB targets and carries no build
/// identity), matching on this pair distinguishes different uploads of the
/// same module instead of crediting every version of a symbol with every
/// crash group that ever loaded any build of it.
fn debug_key(debug_file: &str, debug_id: &str) -> (String, String) {
    (debug_file.to_lowercase(), debug_id.to_uppercase())
}

/// Maps (debug_file, debug_id) -> set of crash-group ids whose crashes
/// loaded that exact module build, for every grouped crash in the product.
/// Used to derive `referencedBy` per symbol.
async fn symbol_module_group_counts(
    db: &Surreal<Any>,
    product_id: &str,
) -> Result<HashMap<(String, String), HashSet<String>>, (StatusCode, String)> {
    let rows = run_value(
        db,
        "SELECT meta::id(group_id) AS groupId,
                report.modules.{ debug_file, debug_id } AS modules
         FROM crashes
         WHERE product_id = type::record('products', $pid) AND group_id != NONE",
        vec![("pid", Value::String(product_id.to_string()))],
    )
    .await?;

    let mut map: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for row in rows {
        let Some(group_id) = row.get("groupId").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(modules) = row.get("modules").and_then(|v| v.as_array()) else {
            continue;
        };
        for module in modules {
            let debug_file = module.get("debug_file").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let debug_id = module.get("debug_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            if let (Some(debug_file), Some(debug_id)) = (debug_file, debug_id) {
                map.entry(debug_key(debug_file, debug_id))
                    .or_default()
                    .insert(group_id.to_string());
            }
        }
    }
    Ok(map)
}

async fn list_symbols(
    State(s): State<AppState>,
    session: Session,
    Path(pid): Path<String>,
    Query(q): Query<SymbolsQuery>,
) -> Result<Json<Value>, (StatusCode, String)> {
    let db = s.user_db(&session).await?;
    let symbols_sql = format!(
        "SELECT {SYMBOL_PROJ} FROM symbols
              WHERE product_id = type::record('products', $pid)"
    );
    let mut rows = if q.references == Some(false) {
        run_value(&db, &symbols_sql, vec![("pid", Value::String(pid.clone()))]).await?
    } else {
        let (rows_res, module_groups_res) = tokio::join!(
            run_value(&db, &symbols_sql, vec![("pid", Value::String(pid.clone()))]),
            symbol_module_group_counts(&db, &pid),
        );
        let mut rows = rows_res?;
        let module_groups = module_groups_res?;
        for row in rows.iter_mut() {
            let name = row.get("name").and_then(|v| v.as_str());
            let debug_id = row.get("debugId").and_then(|v| v.as_str());
            let referenced_by = name
                .zip(debug_id)
                .and_then(|(name, debug_id)| module_groups.get(&debug_key(name, debug_id)))
                .map(|groups| groups.len())
                .unwrap_or(0);
            if let Some(obj) = row.as_object_mut() {
                obj.insert("referencedBy".into(), json!(referenced_by));
            }
        }
        rows
    };

    if let Some(search) = q.search.as_deref().filter(|s| !s.trim().is_empty()) {
        let needle = search.to_lowercase();
        rows.retain(|r| {
            let n = r
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_lowercase();
            let d = r
                .get("debugId")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_lowercase();
            n.contains(&needle) || d.contains(&needle)
        });
    }
    if let Some(a) = q.arch.as_deref().filter(|v| *v != "all" && !v.is_empty()) {
        rows.retain(|r| r.get("arch").and_then(|v| v.as_str()) == Some(a));
    }
    if let Some(f) = q.format.as_deref().filter(|v| *v != "all" && !v.is_empty()) {
        rows.retain(|r| r.get("format").and_then(|v| v.as_str()) == Some(f));
    }
    match q.sort.as_deref() {
        Some("name") => rows.sort_by(|a, b| {
            let an = a.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            let bn = b.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            an.cmp(bn).then_with(|| {
                b.get("version")
                    .and_then(|v| v.as_str())
                    .cmp(&a.get("version").and_then(|v| v.as_str()))
            })
        }),
        Some("size") => rows.sort_by(|a, b| {
            let parse = |v: &Value| {
                v.get("size")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|n| n.parse::<f64>().ok())
                    .unwrap_or(0.0)
            };
            parse(b)
                .partial_cmp(&parse(a))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        _ => rows.sort_by(|a, b| {
            b.get("uploadedAt")
                .and_then(|v| v.as_str())
                .cmp(&a.get("uploadedAt").and_then(|v| v.as_str()))
        }),
    }
    Ok(Json(Value::Array(rows)))
}

#[derive(Deserialize)]
struct UploadSymbolBody {
    name: String,
    arch: Option<String>,
}

async fn upload_symbol(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(body): Json<UploadSymbolBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let id = uuid::Uuid::new_v4().to_string();
    let module_id = body.name;
    let build_id = uuid::Uuid::new_v4().to_string();
    // `module_id` is client-supplied; never interpolate it raw into a storage
    // key or it could escape the `symbols/` prefix via `/` or `..`.
    let storage_path = format!("symbols/{}-{build_id}", sanitize_path_segment(&module_id));

    let rows = run_value(
        &db,
        &format!(
            "CREATE type::record('symbols', $id) CONTENT {{
            product_id: type::record('products', $pid),
            os: '',
            arch: $arch,
            build_id: $build_id,
            module_id: $module_id,
            storage_path: $storage_path,
            version: '',
            channel: '',
            commit: '',
            build_tag: '',
            created_at: time::now(),
            updated_at: time::now()
        }} RETURN {SYMBOL_PROJ}"
        ),
        vec![
            ("id", Value::String(id)),
            ("pid", Value::String(pid)),
            ("arch", Value::String(body.arch.unwrap_or_else(|| "x86_64".into()))),
            ("build_id", Value::String(build_id)),
            ("module_id", Value::String(module_id)),
            ("storage_path", Value::String(storage_path)),
        ],
    )
    .await?;
    rows.into_iter()
        .next()
        .map(Json)
        .ok_or_else(|| bad("create failed"))
}

async fn delete_symbol(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let product_id = product_id_for_symbol(&s.repo.db, &id).await?;
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &product_id)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(&db, "DELETE type::record('symbols', $id)", vec![("id", Value::String(id))]).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------------
// API tokens
// --------------------------------------------------------------------

const API_TOKEN_PROJ: &str = "meta::id(id) AS id, description, entitlements, is_active AS isActive, last_used_at AS lastUsedAt, expires_at AS expiresAt, created_at AS createdAt";

async fn list_api_tokens(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        &format!(
            "SELECT {API_TOKEN_PROJ} FROM api_tokens \
             WHERE product_id = type::record('products', $pid) \
             ORDER BY created_at DESC"
        ),
        vec![("pid", Value::String(pid))],
    )
    .await?;
    Ok(Json(Value::Array(rows)))
}

#[derive(Deserialize)]
struct CreateApiTokenBody {
    description: String,
    entitlements: Option<Vec<String>>,
}

async fn create_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(pid): Path<String>,
    Json(body): Json<CreateApiTokenBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let description = body.description.trim().to_string();
    if description.is_empty() {
        return Err(bad("description required"));
    }
    let entitlements = product_entitlements(
        body.entitlements
            .unwrap_or_else(|| vec!["symbol-upload".into()]),
    )?;

    let (token_id, token, token_hash) = common::token::generate_api_token()
        .map_err(|e| server_error(format!("token generation failed: {e}")))?;

    let id = uuid::Uuid::new_v4().to_string();
    run_value(
        &db,
        "CREATE type::record('api_tokens', $id) CONTENT {
            description: $description,
            token_id: type::uuid($token_id),
            token_hash: $token_hash,
            product_id: type::record('products', $pid),
            user_id: NONE,
            entitlements: $entitlements,
            expires_at: NONE,
            is_active: true,
            created_at: time::now(),
            updated_at: time::now()
        }",
        vec![
            ("id", Value::String(id.clone())),
            ("description", Value::String(description.clone())),
            ("token_id", Value::String(token_id.to_string())),
            ("token_hash", Value::String(token_hash)),
            ("pid", Value::String(pid)),
            (
                "entitlements",
                Value::Array(entitlements.into_iter().map(Value::String).collect()),
            ),
        ],
    )
    .await?;

    Ok(Json(json!({
        "id": id,
        "description": description,
        "token": token,
    })))
}

/// Entitlements a product maintainer may hand out: the product-scoped ones
/// from the registry, nothing general or user-bound. Unknown names are refused
/// rather than stored, so a typo cannot become a silent no-op grant.
fn product_entitlements(requested: Vec<String>) -> Result<Vec<String>, (StatusCode, String)> {
    let mut out = Vec::with_capacity(requested.len());
    for name in requested {
        let known = ENTITLEMENT_DEFS
            .iter()
            .find(|(n, _, _)| *n == name)
            .ok_or_else(|| bad(format!("unknown entitlement '{name}'")))?;
        if known.2 != "product" {
            return Err(bad(format!("'{name}' is not a product entitlement")));
        }
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(out)
}

#[derive(Deserialize)]
struct UpdateApiTokenBody {
    description: String,
    #[serde(rename = "isActive")]
    is_active: bool,
    entitlements: Vec<String>,
}

async fn update_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((pid, id)): Path<(String, String)>,
    Json(body): Json<UpdateApiTokenBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let description = body.description.trim().to_string();
    if description.is_empty() {
        return Err(bad("description required"));
    }
    let entitlements = product_entitlements(body.entitlements)?;

    // Only this product's tokens: a maintainer of one product must not be able
    // to reach another's by id, whatever RLS would say.
    let rows = run_value(
        &db,
        "UPDATE api_tokens SET
            description = $description,
            is_active = $is_active,
            entitlements = $entitlements,
            updated_at = time::now()
         WHERE meta::id(id) = $id AND product_id = type::record('products', $pid)
         RETURN meta::id(id) AS id",
        vec![
            ("id", Value::String(id.clone())),
            ("pid", Value::String(pid)),
            ("description", Value::String(description)),
            ("is_active", Value::Bool(body.is_active)),
            (
                "entitlements",
                Value::Array(entitlements.into_iter().map(Value::String).collect()),
            ),
        ],
    )
    .await?;
    if rows.is_empty() {
        return Err(not_found(&id));
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn delete_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((pid, id)): Path<(String, String)>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(
        &db,
        "DELETE api_tokens WHERE id = type::record('api_tokens', $id)
          AND product_id = type::record('products', $pid)",
        vec![("id", json!(id)), ("pid", json!(pid))],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// --------------------------------------------------------------------
// Admin API tokens (product-optional)
// --------------------------------------------------------------------

async fn list_all_api_tokens(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let rows = run_value(
        &db,
        &format!(
            "SELECT {API_TOKEN_PROJ}, \
             IF product_id IS NOT NONE THEN meta::id(product_id) ELSE NONE END AS productId, \
             product_id.name AS productName, \
             IF user_id IS NOT NONE THEN meta::id(user_id) ELSE NONE END AS userId, \
             user_id.name AS userName \
             FROM api_tokens \
             ORDER BY created_at DESC"
        ),
        vec![],
    )
    .await?;
    Ok(Json(Value::Array(rows)))
}

const ENTITLEMENT_DEFS: &[(&str, &str, &str)] = &[
    ("symbol-upload", "Upload debug symbols", "product"),
    ("crash-read", "Read crashes (report redacted)", "product"),
    ("crash-read-full", "Read crashes including the full report", "product"),
    ("crash-annotate", "Add notes and set crash group status", "product"),
    ("crash-merge", "Merge crash groups", "product"),
    ("invitation-create", "Create user invitations", "general"),
    ("token", "Generate JWT tokens as the bound user", "user"),
];

/// The registry is a static list of capability names, descriptions and scopes —
/// no secrets and nothing tenant-specific — so any signed-in user may read it.
/// Product maintainers need it to choose entitlements for their own tokens, and
/// they are not admins.
async fn list_entitlements_handler(
    session: Session,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let defs: Vec<Value> = ENTITLEMENT_DEFS
        .iter()
        .map(|(name, description, scope)| json!({"name": name, "description": description, "scope": scope}))
        .collect();
    Ok(Json(Value::Array(defs)))
}

#[derive(Deserialize)]
struct CreateAdminApiTokenBody {
    description: String,
    entitlements: Option<Vec<String>>,
    #[serde(rename = "productId")]
    product_id: Option<String>,
    #[serde(rename = "userId")]
    user_id: Option<String>,
}

async fn create_admin_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Json(body): Json<CreateAdminApiTokenBody>,
) -> Result<Json<Value>, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let description = body.description.trim().to_string();
    if description.is_empty() {
        return Err(bad("description required"));
    }
    let entitlements = body
        .entitlements
        .unwrap_or_else(|| vec!["symbol-upload".into()]);

    let (token_id, token, token_hash) = common::token::generate_api_token()
        .map_err(|e| server_error(format!("token generation failed: {e}")))?;

    let id = uuid::Uuid::new_v4().to_string();

    run_value(
        &db,
        "CREATE type::record('api_tokens', $id) CONTENT {
            description: $description,
            token_id: type::uuid($token_id),
            token_hash: $token_hash,
            product_id: IF $pid != NULL AND $pid != NONE THEN type::record('products', $pid) ELSE NONE END,
            user_id: IF $uid != NULL AND $uid != NONE THEN type::record('users', $uid) ELSE NONE END,
            entitlements: $entitlements,
            expires_at: NONE,
            is_active: true,
            created_at: time::now(),
            updated_at: time::now()
        }",
        vec![
            ("id", Value::String(id.clone())),
            ("description", Value::String(description.clone())),
            ("token_id", Value::String(token_id.to_string())),
            ("token_hash", Value::String(token_hash)),
            ("pid", body.product_id.map(Value::String).unwrap_or(Value::Null)),
            ("uid", body.user_id.map(Value::String).unwrap_or(Value::Null)),
            (
                "entitlements",
                Value::Array(entitlements.into_iter().map(Value::String).collect()),
            ),
        ],
    )
    .await?;

    Ok(Json(json!({
        "id": id,
        "description": description,
        "token": token,
    })))
}

#[derive(Deserialize)]
struct UpdateAdminApiTokenBody {
    description: String,
    #[serde(rename = "isActive")]
    is_active: bool,
    entitlements: Vec<String>,
    #[serde(rename = "productId")]
    product_id: Option<String>,
    #[serde(rename = "userId")]
    user_id: Option<String>,
}

async fn update_admin_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<UpdateAdminApiTokenBody>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;

    let description = body.description.trim().to_string();
    if description.is_empty() {
        return Err(bad("description required"));
    }

    run_value(
        &db,
        "UPDATE type::record('api_tokens', $id) SET \
            description = $description, \
            is_active = $is_active, \
            entitlements = $entitlements, \
            product_id = IF $pid != NULL AND $pid != NONE THEN type::record('products', $pid) ELSE NONE END, \
            user_id = IF $uid != NULL AND $uid != NONE THEN type::record('users', $uid) ELSE NONE END, \
            updated_at = time::now()",
        vec![
            ("id", Value::String(id)),
            ("description", Value::String(description)),
            ("is_active", Value::Bool(body.is_active)),
            (
                "entitlements",
                Value::Array(body.entitlements.into_iter().map(Value::String).collect()),
            ),
            ("pid", body.product_id.map(Value::String).unwrap_or(Value::Null)),
            ("uid", body.user_id.map(Value::String).unwrap_or(Value::Null)),
        ],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_admin_api_token(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, String)> {
    crate::access::require_admin(&session, &headers, &s.repo.db)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    run_value(&db, "DELETE type::record('api_tokens', $id)", vec![("id", Value::String(id))])
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_error_helpers_return_expected_statuses() {
        assert_eq!(bad("bad"), (StatusCode::BAD_REQUEST, "bad".to_string()));
        assert_eq!(not_found("thing"), (StatusCode::NOT_FOUND, "not found: thing".to_string()));
        // Detail is logged, not returned: clients get a generic message.
        assert_eq!(
            server_error("boom"),
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string())
        );
        assert_eq!(
            access_err(crate::error::AppError::Forbidden),
            (StatusCode::FORBIDDEN, "forbidden".to_string())
        );
        assert_eq!(
            access_err(crate::error::AppError::NotFound("gone".to_string())),
            (StatusCode::NOT_FOUND, "gone".to_string())
        );
        assert_eq!(
            access_err(crate::error::AppError::failure("bad")),
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error".to_string())
        );
    }

    #[test]
    fn garage_no_such_key_is_treated_as_an_idempotent_delete() {
        let error = object_store::Error::Generic {
            store: "S3",
            source: Box::new(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "DeleteObjects request failed: Key not found (code: NoSuchKey)",
            )),
        };
        assert!(delete_error_is_not_found(&error));

        let error = object_store::Error::Generic {
            store: "S3",
            source: Box::new(std::io::Error::other("connection reset")),
        };
        assert!(!delete_error_is_not_found(&error));
    }

    #[test]
    fn sanitize_path_segment_blocks_traversal_and_separators() {
        assert_eq!(sanitize_path_segment("libfoo.so"), "libfoo.so");
        assert_eq!(sanitize_path_segment("ABC123-_."), "ABC123-_");
        // Path separators and traversal are neutralized.
        assert!(!sanitize_path_segment("../../etc/passwd").contains('/'));
        assert!(!sanitize_path_segment("../../etc/passwd").contains(".."));
        assert!(!sanitize_path_segment("a/b\\c").contains(['/', '\\']));
        // Never empty, never a traversal.
        assert_eq!(sanitize_path_segment(""), "unknown");
        let dots = sanitize_path_segment("...");
        assert!(!dots.is_empty() && !dots.contains(".."));
    }

    #[test]
    fn avatar_initials_use_name_initials_or_default() {
        assert_eq!(avatar_initials("Ada Lovelace"), "AL");
        assert_eq!(avatar_initials("single"), "S");
        assert_eq!(avatar_initials("   "), "U");
    }

    #[test]
    fn split_crash_attachments_keeps_first_user_text_metadata_and_regular_files() {
        let rows = vec![
            json!({
                "id": "attachments:usertext1",
                "name": "user-text",
                "filename": "user1.txt",
                "storagePath": "user-text/one.txt",
                "createdAt": "2026-01-01T00:00:00Z",
            }),
            json!({
                "id": "attachments:usertext2",
                "name": "user-text",
                "filename": "user2.txt",
                "storagePath": "user-text/two.txt",
                "createdAt": "2026-01-01T00:00:01Z",
            }),
            json!({
                "id": "attachments:minidump",
                "name": "minidump",
                "filename": "crash.dmp",
                "mimeType": "application/octet-stream",
                "size": 10,
                "createdAt": "2026-01-01T00:00:02Z",
            }),
        ];

        // Nothing reported missing: everything is available.
        let (attachments, user_text) = split_crash_attachments(rows.clone(), &HashSet::new());

        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0]["id"], "minidump");
        assert_eq!(attachments[0]["available"], true);
        let user_text = user_text.expect("first user-text attachment should be present");
        assert_eq!(user_text["attachmentId"], "usertext1");
        assert_eq!(user_text["available"], true);
        assert!(user_text.get("body").is_none(), "body must not be eagerly fetched");

        // A storage path reported gone marks that row, and only that row.
        let missing = HashSet::from(["user-text/one.txt".to_string()]);
        let (attachments, user_text) = split_crash_attachments(rows, &missing);
        assert_eq!(attachments[0]["available"], true);
        assert_eq!(
            user_text.expect("row is kept even when the object is gone")["available"],
            false
        );
    }
}
