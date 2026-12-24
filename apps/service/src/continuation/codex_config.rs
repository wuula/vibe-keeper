//! Native forks share the source history Home while only the new Host gets a saved connection.
use super::{
    ApiError, ContinuationFailure, ContinuationPrepare, NativeSessionLaunch, ReceiptRepository,
    RequestDigest, ServiceState, ToolKind, ToolRuntimeConfig, WorkspaceTarget, executable_digest,
    internal_error, native_id_from_session, storage_api_error,
};

pub(super) struct CodexConfigFork {
    pub launch: NativeSessionLaunch,
    pub connection: vibe_integrations::NativeConfigResume,
    pub config: Option<String>,
    pub executable: RequestDigest,
    pub version: Option<String>,
    pub selected: vibe_protocol::ModelConfigSummary,
}

impl ServiceState {
    pub(super) fn fork_saved_selection(
        &self,
        request: &ContinuationPrepare,
    ) -> Result<Option<vibe_protocol::ModelConfigSelection>, ApiError> {
        if request.model_config.is_some() {
            return Ok(request.model_config.clone());
        }
        if request.tool == ToolKind::Codex
            && let Some(WorkspaceTarget::Terminal {
                terminal_id,
                host_generation,
            }) = &request.config_source
        {
            let db = self.database.lock().map_err(|_| internal_error())?;
            return Ok(ReceiptRepository::new(&db)
                .native_config_for_terminal(*terminal_id, *host_generation)
                .map_err(storage_api_error)?
                .map(|s| vibe_protocol::ModelConfigSelection {
                    config_id: s.config_id,
                    revision: s.revision,
                }));
        }
        Ok(None)
    }

    pub(super) async fn prepare_saved_codex_fork(
        &self,
        request: &ContinuationPrepare,
        source: &ToolRuntimeConfig,
        raw: Option<&[u8]>,
    ) -> Result<Option<CodexConfigFork>, ContinuationFailure> {
        if request.tool != ToolKind::Codex
            || super::super::conversations::session_tool(&request.source.session_id).ok()
                != Some(ToolKind::Codex)
        {
            return Ok(None);
        }
        let Some(selection) = self
            .fork_saved_selection(request)
            .map_err(|_| ContinuationFailure::ConfigUnavailable)?
        else {
            return Ok(None);
        };
        let raw = raw.ok_or(ContinuationFailure::NativeContinuationUnavailable)?;
        let version = self
            .continuation_version(ToolKind::Codex, source)
            .await
            .ok();
        if let Some(reason) = vibe_integrations::native_continuation_capability(
            ToolKind::Codex,
            ToolKind::Codex,
            version.as_deref(),
            true,
            true,
        ) {
            return Err(reason);
        }
        let record = self
            .model_config_record(selection.config_id)
            .map_err(|_| ContinuationFailure::ConfigUnavailable)?;
        if record.summary.tool != ToolKind::Codex || record.summary.revision != selection.revision {
            return Err(ContinuationFailure::ConfigChanged);
        }
        let target = self
            .model_config_files
            .read(record.content_id)
            .map_err(|_| ContinuationFailure::ConfigUnavailable)?;
        let connection = vibe_integrations::gateway_connection(ToolKind::Codex, &target)
            .map_err(|_| ContinuationFailure::TargetConfigUnsupported)?;
        let session = native_id_from_session(&request.source.session_id)
            .ok_or(ContinuationFailure::SourceUnverified)?;
        let connection = vibe_integrations::codex_fork_with_config(
            version.as_deref().unwrap_or_default(),
            session,
            raw,
            &connection,
        )
        .map_err(|_| ContinuationFailure::NativeContinuationUnavailable)?;
        let source_home = source
            .home
            .canonicalize()
            .map_err(|_| ContinuationFailure::ConfigUnavailable)?;
        Ok(Some(CodexConfigFork {
            launch: NativeSessionLaunch {
                tool: ToolKind::Codex,
                executable: source.executable.clone(),
                home: source_home.clone(),
                directory: request.directory.clone(),
                arguments: connection.arguments.clone(),
            },
            connection,
            config: vibe_platform::native_config_fingerprint(&source_home, ToolKind::Codex)
                .map_err(|_| ContinuationFailure::ConfigUnavailable)?,
            executable: executable_digest(&source.executable)
                .map_err(|_| ContinuationFailure::LaunchPreflightFailed)?,
            version,
            selected: record.summary,
        }))
    }
}
