use super::{
    ApiError, ContinuationFailure, ContinuationLaunch, ContinuationMode, ContinuationPrepare,
    ErrorCode, NativeSessionLaunch, PathBuf, Prepared, ServiceState, ToolKind,
    native_id_from_session,
};

impl ServiceState {
    pub(super) async fn prepare_claude_import_launch(
        &self,
        p: &Prepared,
        request: &ContinuationLaunch,
        launch: &mut NativeSessionLaunch,
    ) -> Result<bool, ApiError> {
        let source = p.request.source.session_id.as_str();
        if request.mode == ContinuationMode::NativeFork
            && p.request.tool == ToolKind::Codex
            && (source.starts_with("claude:")
                || source.starts_with("pi:")
                || source.starts_with("antigravity:"))
        {
            match self.import_selected_claude(p, request.plan_id).await {
                Ok(id) => launch.arguments = vec!["resume".into(), id.to_string()],
                Err(vibe_integrations::ClaudeCodexImportError::Unavailable) => {
                    self.resolve_failed(request.operation_id, "native_import_unavailable")?;
                    return Ok(false);
                }
                Err(vibe_integrations::ClaudeCodexImportError::OutcomeUnknown) => {
                    self.resolve_unknown(request.operation_id)?;
                    return Ok(false);
                }
            }
            if let Err(error) = self
                .revalidate_continuation(p, request.mode, Some(request.operation_id))
                .await
            {
                self.resolve_failed(request.operation_id, &error.message)?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn prepare_codex_import_snapshot(
        &self,
        request: &ContinuationPrepare,
        version: Option<&str>,
        id: uuid::Uuid,
        raw: Option<&[u8]>,
        reason: &mut Option<ContinuationFailure>,
    ) -> Result<Option<PathBuf>, ApiError> {
        let source = request.source.session_id.as_str();
        // ADR0400 (pi) and ADR0413 (agy) use the same Claude-shaped selection with their own marker.
        let from_pi = source.starts_with("pi:");
        let from_agy = source.starts_with("antigravity:");
        if request.tool != ToolKind::Codex
            || !(source.starts_with("claude:") || from_pi || from_agy)
        {
            return Ok(None);
        }
        let snapshot = match raw.map(|raw| {
            let id = native_id_from_session(&request.source.session_id)
                .ok_or(ContinuationFailure::SourceUnverified)?;
            if from_pi {
                vibe_integrations::pi_codex_snapshot(raw, id, &request.directory)
            } else if from_agy {
                vibe_integrations::agy_codex_snapshot(raw, id, &request.directory)
            } else {
                vibe_integrations::claude_codex_snapshot(
                    raw,
                    id,
                    &request.directory,
                    version.unwrap_or_default(),
                )
            }
        }) {
            Some(Ok(snapshot)) => snapshot,
            Some(Err(failure)) => {
                *reason = Some(failure);
                return Ok(None);
            }
            None => return Ok(None),
        };
        let path = vibe_platform::stage_continuation_snapshot(&self.snapshot_root(), id, &snapshot)
            .map_err(|_| {
                ApiError::new(
                    ErrorCode::CapacityExceeded,
                    "native snapshot storage unavailable",
                    false,
                )
            })?;
        *reason = None;
        Ok(Some(path))
    }

    /// ADR0400: a Codex/Claude source carried into pi becomes a private pi session snapshot
    /// (header ID = plan) that stock `pi --fork` copies into a new session.
    pub(super) fn prepare_pi_import_snapshot(
        &self,
        request: &ContinuationPrepare,
        id: uuid::Uuid,
        raw: Option<&[u8]>,
        reason: &mut Option<ContinuationFailure>,
    ) -> Result<Option<PathBuf>, ApiError> {
        let source = request.source.session_id.as_str();
        let convert: fn(&[u8], uuid::Uuid, &std::path::Path, uuid::Uuid) -> _ =
            if source.starts_with("codex:") {
                vibe_integrations::codex_pi_snapshot
            } else if source.starts_with("claude:") {
                vibe_integrations::claude_pi_snapshot
            } else if source.starts_with("antigravity:") {
                vibe_integrations::agy_pi_snapshot
            } else {
                return Ok(None);
            };
        if request.tool != ToolKind::Pi {
            return Ok(None);
        }
        let snapshot = match raw.map(|raw| {
            convert(
                raw,
                native_id_from_session(&request.source.session_id)
                    .ok_or(ContinuationFailure::SourceUnverified)?,
                &request.directory,
                id,
            )
        }) {
            Some(Ok(snapshot)) => snapshot,
            Some(Err(failure)) => {
                *reason = Some(failure);
                return Ok(None);
            }
            None => return Ok(None),
        };
        let path = vibe_platform::stage_continuation_snapshot(&self.snapshot_root(), id, &snapshot)
            .map_err(|_| {
                ApiError::new(
                    ErrorCode::CapacityExceeded,
                    "native snapshot storage unavailable",
                    false,
                )
            })?;
        *reason = None;
        Ok(Some(path))
    }

    pub(super) async fn import_selected_claude(
        &self,
        p: &Prepared,
        plan: uuid::Uuid,
    ) -> Result<uuid::Uuid, vibe_integrations::ClaudeCodexImportError> {
        use vibe_integrations::ClaudeCodexImportError::{OutcomeUnknown, Unavailable};
        let source = native_id_from_session(&p.request.source.session_id).ok_or(Unavailable)?;
        let snapshot = p.snapshot.clone().ok_or(Unavailable)?;
        let snapshot_root = self.snapshot_root();
        let root = self
            .state_root
            .canonicalize()
            .map_err(|_| Unavailable)?
            .join("continuation-imports");
        let launch = p.launch.clone();
        let source_text = p.request.source.session_id.as_str();
        let evidence = if source_text.starts_with("pi:") {
            vibe_integrations::pi_codex_import_evidence
        } else if source_text.starts_with("antigravity:") {
            vibe_integrations::agy_codex_import_evidence
        } else {
            vibe_integrations::claude_codex_import_evidence
        };
        tokio::task::spawn_blocking(move || {
            let bytes = vibe_platform::read_continuation_record(&snapshot_root, &snapshot)
                .map_err(|_| Unavailable)?;
            let staged = vibe_platform::stage_claude_import_source(&root, source, &bytes)
                .map_err(|_| Unavailable)?;
            let adapter = vibe_integrations::CodexAdapter::new(&launch.executable, &launch.home)
                .map_err(|_| Unavailable)?;
            let target = adapter.import_claude_context(&staged, plan, source)?;
            let session = format!(
                "codex:{}:{target}",
                vibe_integrations::session_home_digest(&launch.home)
            )
            .parse()
            .map_err(|_| OutcomeUnknown)?;
            let imported = adapter
                .continuation_record(&session)
                .map_err(|_| OutcomeUnknown)?;
            if !evidence(source, target, &bytes, &imported) {
                return Err(OutcomeUnknown);
            }
            Ok(target)
        })
        .await
        .map_err(|_| OutcomeUnknown)?
    }
}
