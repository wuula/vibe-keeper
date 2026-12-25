//! Local configuration authority; the computer and paired phones edit the same records.
use super::{
    ApiError, ErrorCode, Hello, Request, Response, ServiceState, Value, decode_params,
    internal_error, invalid_request, require_business_client, require_empty_params,
    serialize_result, storage_api_error, success,
};
use vibe_integrations::{model_config_model, preview_model_config};
use vibe_protocol::{
    ModelConfigContent, ModelConfigDetail, ModelConfigList, ModelConfigMode,
    ModelConfigPreviewRequest, ModelConfigReadRequest, ModelConfigRemoveRequest,
    ModelConfigSaveRequest, ModelConfigSummary, Revision,
};
use vibe_storage::{
    ModelConfigCatalog, ModelConfigRepository, SavedModelConfig, SavedModelConfigLaunch,
};

mod diagnostics;

pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage model configurations") {
        return Response::failure(request.request_id, error);
    }
    let result = match request.method.as_str() {
        "model_config.diagnose" => {
            if peer.is_some_and(|hello| hello.component == vibe_protocol::ComponentKind::Desktop) {
                match decode_params::<vibe_protocol::ModelConfigDiagnosticRequest>(request) {
                    Ok(params) => state
                        .diagnose_model_config(params)
                        .await
                        .and_then(serialize_result),
                    Err(error) => Err(error),
                }
            } else {
                Err(ApiError::new(
                    ErrorCode::Forbidden,
                    "connection diagnostics require Desktop",
                    false,
                ))
            }
        }
        "model_config.list" => require_empty_params(request)
            .and_then(|()| state.list_model_configs())
            .and_then(serialize_result),
        "model_config.read" => match decode_params::<ModelConfigReadRequest>(request) {
            Ok(params) => state
                .read_model_config(params.config_id)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "model_config.preview" => match decode_params::<ModelConfigPreviewRequest>(request) {
            Ok(params) => preview(&params).and_then(serialize_result),
            Err(error) => Err(error),
        },
        "model_config.save" => match decode_params::<ModelConfigSaveRequest>(request) {
            Ok(params) => state
                .save_model_config(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "model_config.remove" => match decode_params::<ModelConfigRemoveRequest>(request) {
            Ok(params) => state
                .remove_model_config(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        _ => Err(invalid_request("unknown model configuration method")),
    };
    match result {
        Ok(value) => success(request, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

/// Validates a draft and converts between the simple form and the native file; saves nothing.
pub(super) fn preview(request: &ModelConfigPreviewRequest) -> Result<ModelConfigContent, ApiError> {
    preview_model_config(request).map_err(config_error)
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "model configuration file is unavailable or not private",
        false,
    )
}

fn missing() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "model configuration not found", false)
}

fn config_error(error: vibe_integrations::ModelConfigError) -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest, error.to_string(), false)
}

impl ServiceState {
    pub(super) fn model_config_launches(&self) -> Vec<SavedModelConfigLaunch> {
        self.model_config_catalog()
            .map(|catalog| catalog.launches)
            .unwrap_or_default()
    }

    pub(super) async fn remember_model_config_launch(
        &self,
        home: &std::path::Path,
        summary: ModelConfigSummary,
    ) -> Result<(), ApiError> {
        let config_fingerprint = self
            .observe_config_file(summary.tool, home)
            .await
            .ok()
            .map(|observation| observation.fingerprint);
        let mut catalog = self.model_config_catalog()?;
        catalog.launches.push(SavedModelConfigLaunch {
            home_digest: vibe_integrations::session_home_digest(home),
            summary,
            config_fingerprint,
        });
        let database = self.database.lock().map_err(|_| internal_error())?;
        ModelConfigRepository::new(&database)
            .save(catalog.revision, catalog)
            .map_err(storage_api_error)
    }

    pub(super) fn conversation_launch_config(
        &self,
        tool: vibe_protocol::ToolKind,
        home: &std::path::Path,
        launches: &[SavedModelConfigLaunch],
    ) -> Option<vibe_protocol::ConversationLaunchConfig> {
        use vibe_protocol::ConversationLaunchConfig;
        let home = home.canonicalize().ok()?;
        let digest = vibe_integrations::session_home_digest(&home);
        if let Some(record) = launches
            .iter()
            .find(|record| record.summary.tool == tool && record.home_digest == digest)
        {
            return Some(ConversationLaunchConfig::Saved {
                config_id: record.summary.config_id,
                revision: record.summary.revision,
                name: record.summary.name.clone(),
            });
        }
        let base = self.tool_runtime(tool)?;
        (base.home.canonicalize().ok()? == home).then_some(ConversationLaunchConfig::LocalDefault)
    }

    pub(super) fn model_config_catalog(&self) -> Result<ModelConfigCatalog, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        ModelConfigRepository::new(&database)
            .get()
            .map_err(storage_api_error)
    }

    pub(super) fn model_config_record(&self, id: uuid::Uuid) -> Result<SavedModelConfig, ApiError> {
        self.model_config_catalog()?
            .records
            .into_iter()
            .find(|r| r.summary.config_id == id)
            .ok_or_else(missing)
    }

    pub(super) fn list_model_configs(&self) -> Result<ModelConfigList, ApiError> {
        let catalog = self.model_config_catalog()?;
        let mut configs = catalog
            .records
            .iter()
            .map(|record| record.summary.clone())
            .collect::<Vec<_>>();
        configs.sort_by(|a, b| a.name.cmp(&b.name).then(a.config_id.cmp(&b.config_id)));
        Ok(ModelConfigList { configs })
    }

    pub(super) async fn read_model_config(
        &self,
        id: uuid::Uuid,
    ) -> Result<ModelConfigDetail, ApiError> {
        let _gate = self.project_operations.lock().await;
        let record = self.model_config_record(id)?;
        let config = self
            .model_config_files
            .read(record.content_id)
            .map_err(|_| unavailable())?;
        let content = preview_model_config(&ModelConfigPreviewRequest {
            tool: record.summary.tool,
            config,
            simple: None,
        })
        .map_err(|_| unavailable())?;
        Ok(ModelConfigDetail {
            summary: record.summary,
            content,
        })
    }

    pub(super) async fn save_model_config(
        &self,
        request: ModelConfigSaveRequest,
    ) -> Result<ModelConfigDetail, ApiError> {
        if request.config_id.is_nil()
            || request.name.trim().is_empty()
            || request.name.len() > 160
            || request.name.chars().any(char::is_control)
            || (request.mode == ModelConfigMode::Simple) != request.content.simple.is_some()
        {
            return Err(invalid_request(
                "invalid model configuration name or editing mode",
            ));
        }
        let content = preview_model_config(&request.content).map_err(config_error)?;
        let _gate = self.project_operations.lock().await;
        let mut catalog = self.model_config_catalog()?;
        let previous = catalog
            .records
            .iter()
            .find(|r| r.summary.config_id == request.config_id)
            .cloned();
        if previous.as_ref().map(|r| r.summary.revision) != request.expected_revision {
            return Err(storage_api_error(vibe_storage::StorageError::StaleRevision));
        }
        if previous
            .as_ref()
            .is_some_and(|r| r.summary.tool != request.content.tool)
        {
            return Err(invalid_request("configuration tool cannot be changed"));
        }
        if previous.is_none() && catalog.records.len() >= 128 {
            return Err(invalid_request("model configuration limit reached"));
        }
        let revision = previous.as_ref().map_or(Ok(Revision::INITIAL), |r| {
            r.summary.revision.checked_next().ok_or_else(internal_error)
        })?;
        let summary = ModelConfigSummary {
            config_id: request.config_id,
            revision,
            name: request.name.trim().into(),
            tool: request.content.tool,
            model: model_config_model(request.content.tool, &content.config),
            mode: request.mode,
        };
        let content_id = uuid::Uuid::new_v4();
        self.model_config_files
            .stage(content_id, &content.config)
            .map_err(|_| unavailable())?;
        catalog
            .records
            .retain(|r| r.summary.config_id != request.config_id);
        catalog.records.push(SavedModelConfig {
            summary: summary.clone(),
            content_id,
        });
        let saved = (|| {
            let database = self.database.lock().map_err(|_| internal_error())?;
            ModelConfigRepository::new(&database)
                .save(catalog.revision, catalog)
                .map_err(storage_api_error)
        })();
        if let Err(error) = saved {
            let _ = self.model_config_files.remove(content_id);
            return Err(error);
        }
        if let Some(previous) = previous {
            let _ = self.model_config_files.remove(previous.content_id);
        }
        Ok(ModelConfigDetail { summary, content })
    }

    pub(super) async fn remove_model_config(
        &self,
        request: ModelConfigRemoveRequest,
    ) -> Result<ModelConfigList, ApiError> {
        let _gate = self.project_operations.lock().await;
        let mut catalog = self.model_config_catalog()?;
        let previous = catalog
            .records
            .iter()
            .find(|r| r.summary.config_id == request.config_id)
            .cloned()
            .ok_or_else(missing)?;
        if previous.summary.revision != request.expected_revision {
            return Err(storage_api_error(vibe_storage::StorageError::StaleRevision));
        }
        catalog
            .records
            .retain(|r| r.summary.config_id != request.config_id);
        {
            let database = self.database.lock().map_err(|_| internal_error())?;
            ModelConfigRepository::new(&database)
                .save(catalog.revision, catalog)
                .map_err(storage_api_error)?;
        }
        let _ = self.model_config_files.remove(previous.content_id);
        self.list_model_configs()
    }
}

#[cfg(test)]
mod tests;
