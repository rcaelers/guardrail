use super::*;
use axum::body::{Bytes, to_bytes};
use common::symbols::product_path;
use minidump_unwind::SymbolFile;
use repos::symbols::SymbolsRepo;
use tokio::sync::{Mutex, Semaphore};

type Error = (StatusCode, String);
const MAX_FILE: usize = 64 * 1024 * 1024;
// The parser builds in-memory symbol tables. Bound concurrent large files
// across tabs, including requests waiting for their turn to write.
static UPLOADS: Semaphore = Semaphore::const_new(2);

// Serialize manual mutations in the web service. In particular two browser
// tabs must not both pass the duplicate check, or race a replacement rollback.
static WRITE: Mutex<()> = Mutex::const_new(());

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Metadata {
    version: String,
    channel: String,
    commit: String,
    build_tag: String,
    replace: bool,
}

struct Module {
    os: String,
    arch: String,
    name: String,
    debug_id: String,
}

fn parse_file(bytes: &Bytes) -> Result<Module, Error> {
    let line = bytes.split(|&b| b == b'\n').next().unwrap_or_default();
    let fields: Vec<_> = std::str::from_utf8(line)
        .ok()
        .filter(|s| s.len() <= 512)
        .unwrap_or_default()
        .split_ascii_whitespace()
        .collect();
    let ["MODULE", os, arch, id, name] = fields.as_slice() else {
        return Err(bad("Expected a Breakpad .sym file starting with MODULE."));
    };
    if [os, arch].iter().any(|s| {
        s.len() > 32
            || !s
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
    }) {
        return Err(bad("Invalid platform or architecture."));
    }
    let file = SymbolFile::from_bytes(bytes).map_err(|_| bad("Invalid Breakpad symbol data."))?;
    if file.debug_file != *name || file.module_id != *id {
        return Err(bad("Invalid Breakpad module header."));
    }
    if file.publics.is_empty()
        && file.functions.is_empty()
        && file.cfi_stack_info.is_empty()
        && file.win_stack_framedata_info.is_empty()
        && file.win_stack_fpo_info.is_empty()
    {
        return Err(bad("This file contains no usable symbols or unwind information."));
    }
    Ok(Module {
        os: os.to_string(),
        arch: arch.to_string(),
        name: name.to_string(),
        debug_id: id.to_ascii_uppercase(),
    })
}

pub(super) async fn upload_symbol(
    State(s): State<AppState>,
    session: Session,
    Path(pid): Path<String>,
    Query(meta): Query<Metadata>,
    request: Request,
) -> Result<Json<Value>, Error> {
    crate::access::require_product_maintainer(&session, request.headers(), &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    if request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some("application/octet-stream")
    {
        return Err((StatusCode::UNSUPPORTED_MEDIA_TYPE, "Send a Breakpad .sym file.".into()));
    }
    if meta.version.trim().is_empty() {
        return Err(bad("Version is required."));
    }
    for value in [&meta.version, &meta.channel, &meta.commit, &meta.build_tag] {
        if value.len() > 256 || value.chars().any(char::is_control) {
            return Err(bad("Invalid build metadata."));
        }
    }
    let db = s.user_db(&session).await?;
    if run_value(&db, "SELECT id FROM type::record('products', $pid)", vec![("pid", json!(pid))])
        .await?
        .is_empty()
    {
        return Err(not_found("product"));
    }
    let _slot = UPLOADS.acquire().await.map_err(server_error)?;
    let bytes = to_bytes(request.into_body(), MAX_FILE).await.map_err(|_| {
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Cannot read file. Maximum size is 64 MiB.".into(),
        )
    })?;
    // Use the same parser as the crash processor, off the async executor.
    let (module, bytes) = tokio::task::spawn_blocking(move || (parse_file(&bytes), bytes))
        .await
        .map_err(server_error)?;
    let module = module?;
    let key = product_path(&pid, &module.name, &module.debug_id)
        .ok_or_else(|| bad("Invalid module name or debug ID."))?;
    let path = ObjectPath::from(key.as_str());
    let _guard = WRITE.lock().await;
    let mut existing =
        SymbolsRepo::get_all_by_module_and_build_id(&db, &pid, &module.debug_id, &module.name)
            .await
            .map_err(server_error)?;
    // Prefer updating a previous manual upload if there are also legacy CI rows.
    existing.sort_by_key(|row| (row.storage_path == key, row.created_at));
    let previous = existing.last();
    if previous.is_some() && !meta.replace {
        return Err((StatusCode::CONFLICT, "This module and debug ID already exist.".into()));
    }
    let old = match s.storage.get(&path).await {
        Ok(_) if !meta.replace => {
            return Err((StatusCode::CONFLICT, "This file already exists.".into()));
        }
        Ok(object) => Some(object.bytes().await.map_err(server_error)?),
        Err(object_store::Error::NotFound { .. }) => None,
        Err(err) => return Err(server_error(err)),
    };
    let (statement, id) = match previous {
        Some(row) => ("UPDATE", row.id.clone()),
        None => ("CREATE", uuid::Uuid::new_v4().to_string()),
    };
    s.storage
        .put(&path, bytes.into())
        .await
        .map_err(server_error)?;
    let result = run_value(
        &db,
        &format!(
            "{statement} type::record('symbols', $id) CONTENT {{
            product_id: type::record('products', $pid),
            os: $os, arch: $arch, build_id: $debug_id, module_id: $module,
            storage_path: $path, version: $version, channel: $channel,
            commit: $commit, build_tag: $tag, created_at: time::now(), updated_at: time::now()
        }} RETURN {SYMBOL_PROJ}"
        ),
        vec![
            ("id", json!(id)),
            ("pid", json!(pid)),
            ("os", json!(module.os)),
            ("arch", json!(module.arch)),
            ("debug_id", json!(module.debug_id)),
            ("module", json!(module.name)),
            ("path", json!(key)),
            ("version", json!(meta.version.trim())),
            ("channel", json!(meta.channel.trim())),
            ("commit", json!(meta.commit.trim())),
            ("tag", json!(meta.build_tag.trim())),
        ],
    )
    .await
    .and_then(|rows| {
        rows.into_iter()
            .next()
            .ok_or_else(|| bad("Could not save symbol."))
    });
    if result.is_err() {
        // Never remove a shared CI object when undoing a failed manual upload.
        let rollback = match old {
            Some(data) => s.storage.put(&path, data.into()).await.map(|_| ()),
            None => s.storage.delete(&path).await,
        };
        if let Err(err) = rollback {
            tracing::error!(%err, %path, "Failed to roll back symbol upload");
        }
    }
    result.map(Json)
}

pub(super) async fn delete_symbol(
    State(s): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<StatusCode, Error> {
    crate::access::require_session(&session)
        .await
        .map_err(access_err)?;
    let pid = product_id_for_symbol(&s.repo.db, &id).await?;
    crate::access::require_product_maintainer(&session, &headers, &s.repo.db, &pid)
        .await
        .map_err(access_err)?;
    let db = s.user_db(&session).await?;
    let _guard = WRITE.lock().await;
    let row = SymbolsRepo::get_by_id(&db, &id)
        .await
        .map_err(server_error)?
        .filter(|r| r.product_id == pid)
        .ok_or_else(|| not_found("symbol"))?;
    if product_path(&pid, &row.module_id, &row.build_id).as_deref() == Some(&row.storage_path)
        && SymbolsRepo::count_by_storage_path(&db, &row.storage_path)
            .await
            .map_err(server_error)?
            == 1
        && let Err(err) = s.storage.delete(&ObjectPath::from(row.storage_path)).await
        && !delete_error_is_not_found(&err)
    {
        return Err(server_error(err));
    }
    run_value(&db, "DELETE type::record('symbols', $id)", vec![("id", json!(id))]).await?;
    Ok(StatusCode::NO_CONTENT)
}
