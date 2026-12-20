use apalis::prelude::Data;
use bytes::Bytes;
use object_store::{ObjectStore, ObjectStoreExt, path::Path};
use serde_json::Value;
use std::sync::Arc;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;
use tracing::{error, info, instrument};

use crate::error::JobError;
use crate::import_failure;
use crate::jobs::ImportSymbolJob;
use crate::state::AppState;
use data::symbols::NewSymbols;
use repos::symbols::SymbolsRepo;

pub struct ImportSymbolProcessor {
    storage: Arc<dyn ObjectStore>,
    repo: Arc<repos::Repo>,
}

impl ImportSymbolProcessor {
    pub fn new(s: Data<AppState>) -> ImportSymbolProcessor {
        ImportSymbolProcessor {
            storage: s.storage.clone(),
            repo: s.repo.clone(),
        }
    }

    #[instrument(skip(self))]
    async fn get_processed_symbol(&self, symbol_upload_id: &str) -> Result<Bytes, JobError> {
        let path = format!("processed-symbols/{symbol_upload_id}.json");
        let object = self
            .storage
            .get(&Path::from(path.as_str()))
            .await
            .map_err(|err| {
                error!("Failed to get processed symbol object from {}: {err}", path);
                JobError::Failure("Failed to retrieve processed symbol".to_string())
            })?;
        let data = object.bytes().await.map_err(|err| {
            error!("Failed to read processed symbol object: {err}");
            JobError::Failure("Failed to read processed symbol".to_string())
        })?;
        Ok(data)
    }

    #[instrument(skip(self), fields(symbol_upload_id = %symbol_upload_id))]
    async fn handle_job(&self, symbol_upload_id: String) -> Result<(), JobError> {
        info!("ImportSymbolProcessor handling job: {}", symbol_upload_id);

        // The processed file is deleted after a successful import, so a missing
        // file means the stalled-work sweeper requeued a job that already ran.
        let path = Path::from(format!("processed-symbols/{symbol_upload_id}.json"));
        match self.storage.head(&path).await {
            Ok(_) => {}
            Err(object_store::Error::NotFound { .. }) => {
                info!("Symbol upload {} is already imported, skipping", symbol_upload_id);
                return Ok(());
            }
            Err(e) => {
                error!("Failed to check processed symbol {path}: {e}");
                return Err(JobError::Failure("failed to check processed symbol".to_string()));
            }
        }

        let data = self.get_processed_symbol(&symbol_upload_id).await?;
        let symbol_info: Value = serde_json::from_slice(&data).map_err(|e| {
            error!("Failed to parse processed symbol JSON: {:?}", e);
            JobError::Failure("failed to parse processed symbol JSON".to_string())
        })?;

        Self::create_symbol(&self.repo.db, &symbol_info).await?;
        info!("Imported symbol metadata for upload: {:?}", symbol_upload_id);

        self.cleanup_processed_symbol(symbol_upload_id).await;

        Ok(())
    }

    #[instrument(skip(db, symbol_info))]
    async fn create_symbol(
        db: &Surreal<Any>,
        symbol_info: &serde_json::Value,
    ) -> Result<String, JobError> {
        let product_id = symbol_info["product_id"]
            .as_str()
            .ok_or_else(|| JobError::Failure("product_id is missing".to_string()))?
            .to_string();

        let os = symbol_info["os"]
            .as_str()
            .ok_or_else(|| JobError::Failure("os is missing".to_string()))?
            .to_string();
        let arch = symbol_info["arch"]
            .as_str()
            .ok_or_else(|| JobError::Failure("arch is missing".to_string()))?
            .to_string();
        let build_id = symbol_info["build_id"]
            .as_str()
            .ok_or_else(|| JobError::Failure("build_id is missing".to_string()))?
            .to_string();
        let module_id = symbol_info["module_id"]
            .as_str()
            .ok_or_else(|| JobError::Failure("module_id is missing".to_string()))?
            .to_string();
        let storage_path = symbol_info["storage_path"]
            .as_str()
            .ok_or_else(|| JobError::Failure("storage_path is missing".to_string()))?
            .to_string();

        let version = symbol_info["version"].as_str().unwrap_or("").to_string();
        let channel = symbol_info["channel"].as_str().unwrap_or("").to_string();
        let commit = symbol_info["commit"].as_str().unwrap_or("").to_string();
        let build_tag = symbol_info["build_tag"].as_str().unwrap_or("").to_string();

        let new_symbols = NewSymbols {
            os,
            arch,
            build_id,
            module_id,
            storage_path,
            product_id,
            version,
            channel,
            commit,
            build_tag,
        };

        let id = SymbolsRepo::create(db, new_symbols).await.map_err(|e| {
            error!("Failed to store symbol metadata: {:?}", e);
            JobError::Failure(format!("failed to store symbol metadata: {e}"))
        })?;

        info!("Created symbol record with ID: {}", id);
        Ok(id)
    }

    #[instrument(skip(self), fields(symbol_upload_id = %symbol_upload_id))]
    async fn cleanup_processed_symbol(&self, symbol_upload_id: String) {
        let path = format!("processed-symbols/{symbol_upload_id}.json");
        if let Err(e) = self.storage.delete(&Path::from(path.as_str())).await {
            error!(symbol_upload_id = %symbol_upload_id, path = %path, error = ?e, "Failed to delete processed symbol file");
        } else {
            info!(symbol_upload_id = %symbol_upload_id, path = %path, "Successfully deleted processed symbol file");
        }
    }

    #[instrument(skip(job, state), fields(symbol_upload_id = %job.symbol_upload_id))]
    pub async fn process(job: ImportSymbolJob, state: Data<AppState>) -> Result<(), JobError> {
        let _writer = common::backup::wait_for_writer(&state.settings.valkey.uri)
            .await
            .map_err(|error| JobError::Failure(error.to_string()))?;
        info!("Incoming import symbol job");
        let processor = ImportSymbolProcessor::new(state.clone());
        match processor.handle_job(job.symbol_upload_id.clone()).await {
            Ok(()) => {
                import_failure::clear(
                    &processor.storage,
                    common::import_failure::ImportKind::Symbol,
                    &job.symbol_upload_id,
                )
                .await;
                info!("Successfully imported symbol upload: {}", job.symbol_upload_id);
                Ok(())
            }
            Err(error) => {
                if let Err(marker_error) = import_failure::record(
                    &processor.storage,
                    common::import_failure::ImportKind::Symbol,
                    &job.symbol_upload_id,
                    &error.to_string(),
                )
                .await
                {
                    tracing::error!(
                        symbol_upload_id = %job.symbol_upload_id,
                        error = %marker_error,
                        "Failed to persist symbol import failure"
                    );
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object_store::PutPayload;

    async fn memory_repo() -> repos::Repo {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("test").await.unwrap();
        repos::Repo::new(db)
    }

    #[tokio::test]
    async fn get_processed_symbol_reads_bytes_and_reports_missing_objects() {
        let storage = Arc::new(object_store::memory::InMemory::new());
        storage
            .put(
                &Path::from("processed-symbols/upload-1.json"),
                PutPayload::from_static(br#"{"ok":true}"#),
            )
            .await
            .unwrap();
        let processor = ImportSymbolProcessor {
            storage: storage.clone(),
            repo: Arc::new(memory_repo().await),
        };

        let bytes = processor.get_processed_symbol("upload-1").await.unwrap();
        assert_eq!(bytes.as_ref(), br#"{"ok":true}"#);

        assert!(matches!(
            processor.get_processed_symbol("missing").await,
            Err(JobError::Failure(message)) if message == "Failed to retrieve processed symbol"
        ));
    }

    #[tokio::test]
    async fn cleanup_processed_symbol_deletes_object_when_present() {
        let storage = Arc::new(object_store::memory::InMemory::new());
        storage
            .put(
                &Path::from("processed-symbols/upload-1.json"),
                PutPayload::from_static(br#"{"ok":true}"#),
            )
            .await
            .unwrap();
        let processor = ImportSymbolProcessor {
            storage: storage.clone(),
            repo: Arc::new(memory_repo().await),
        };

        processor
            .cleanup_processed_symbol("upload-1".to_string())
            .await;
        assert!(
            storage
                .get(&Path::from("processed-symbols/upload-1.json"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn create_symbol_validates_required_fields_before_database_write() {
        let repo = memory_repo().await;
        let mut symbol_info = serde_json::json!({});
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "product_id is missing"
        ));

        symbol_info["product_id"] = "products:test".into();
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "os is missing"
        ));

        symbol_info["os"] = "linux".into();
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "arch is missing"
        ));

        symbol_info["arch"] = "x86_64".into();
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "build_id is missing"
        ));

        symbol_info["build_id"] = "build".into();
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "module_id is missing"
        ));

        symbol_info["module_id"] = "app.pdb".into();
        assert!(matches!(
            ImportSymbolProcessor::create_symbol(&repo.db, &symbol_info).await,
            Err(JobError::Failure(message)) if message == "storage_path is missing"
        ));
    }
}
