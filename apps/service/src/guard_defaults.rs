//! Default guard intent is local policy; explicit stops persist independently of snapshots.
use super::{
    ApiError, CodexTurn, CodexTurnStatus, ConversationGuardRepository, ConversationSummary,
    ErrorCode, GuardConfig, GuardCoordinator, GuardExecutorKind, ProcessIdentity, ServiceState,
    TerminalRecord, internal_error, storage_api_error,
};
use vibe_integrations::ClaudeSessionStatus;
use vibe_protocol::{
    GuardRetryPolicy, HostForeground, HostObserveToolRequest, HostObserveToolResult, ToolSessionId,
};
use vibe_storage::{WorkspaceRepository, WorkspaceTerminalRecord};

use std::collections::{HashMap, HashSet};

/// One catalog pass only. A proposed candidate is independently re-read before recording a link.
#[derive(Default)]
struct AssociationObservations {
    processes: HashMap<ToolSessionId, Result<ProcessIdentity, ApiError>>,
}

impl AssociationObservations {
    async fn process(
        &mut self,
        state: &ServiceState,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        if let Some(result) = self.processes.get(session) {
            return result.clone();
        }
        let result = state.guard_association_process(session).await;
        self.processes.insert(session.clone(), result.clone());
        result
    }

    async fn confirm(
        &mut self,
        state: &ServiceState,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        let initial = self.process(state, session).await?;
        let current = state.guard_association_process(session).await?;
        if initial != current {
            return Err(ApiError::new(
                ErrorCode::StaleTarget,
                "association process changed",
                false,
            ));
        }
        Ok(current)
    }
}

/// Outcome of scanning live sessions for one exact shell ancestor.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CandidateScan {
    /// Every session was inspected; these are the verified descendants.
    Known(Vec<ToolSessionId>),
    /// At least one identity or ancestry query could not be resolved; no binding is safe.
    Indeterminate,
}

impl ServiceState {
    /// A missing transcript does not make an authenticated native Claude peer external.
    /// Keep this fallback private to association; action/guard identity stays unchanged.
    pub(super) async fn claude_association_process(
        &self,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        match self.conversation_process(session.clone()).await {
            Ok(process) => return Ok(process),
            Err(error) if error.code == ErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, session)?
            .ok_or_else(internal_error)?;
        let target = session.clone();
        let (adapter, agent) = tokio::task::spawn_blocking(move || {
            let adapter = super::conversations::claude_adapter(&runtime)?;
            if !adapter.owns_session(&target) {
                return Err(internal_error());
            }
            let native = target
                .as_str()
                .rsplit(':')
                .next()
                .and_then(|id| id.parse::<uuid::Uuid>().ok())
                .ok_or_else(internal_error)?;
            let agents = adapter.agents().map_err(super::claude_api_error)?;
            let candidates = agents
                .iter()
                .filter(|agent| agent.session_id == native)
                .collect::<Vec<_>>();
            let [agent] = candidates.as_slice() else {
                return Err(association_unavailable());
            };
            if agent.kind != vibe_integrations::ClaudeAgentKind::Interactive
                || agents
                    .iter()
                    .filter(|a| a.process_id == agent.process_id)
                    .count()
                    != 1
            {
                return Err(association_unavailable());
            }
            Ok((adapter, (*agent).clone()))
        })
        .await
        .map_err(|_| internal_error())??;
        let process = adapter
            .empty_agent_process(&agent)
            .await
            .map_err(super::claude_api_error)?;
        tokio::task::spawn_blocking(move || {
            let current = adapter.agents().map_err(super::claude_api_error)?;
            if !current.contains(&agent)
                || current
                    .iter()
                    .filter(|a| a.process_id == agent.process_id)
                    .count()
                    != 1
            {
                return Err(association_unavailable());
            }
            Ok(process)
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(super) async fn ensure_default_guards(
        &self,
        sessions: &[ConversationSummary],
    ) -> Result<(), ApiError> {
        {
            let _association = self.terminal_association_operations.lock().await;
            self.link_embedded_terminals(sessions).await?;
        }
        // Host/native identity reads can be slow; they must not block unrelated explicit closes.
        let _operation = self.guard_operations.lock().await;
        let preferences = self.workspace_preferences()?;
        let locale = self.locale();
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ConversationGuardRepository::new(&database);
        for session in sessions {
            // ADR0389: tools without guard support never receive a default guard record.
            if !super::conversations::conversation_guard_available(session.tool, true) {
                continue;
            }
            if session.not_started
                && (session.tool != vibe_protocol::ToolKind::Codex || !session.actions.guard)
            {
                continue;
            }
            if preferences
                .guard_exclusions
                .contains(session.session_id.as_str())
            {
                continue;
            }
            let coordinator = GuardCoordinator::new(GuardConfig {
                executor: GuardExecutorKind::NativeTool,
                managed_terminal: None,
                continuation: preferences
                    .guard_continuations
                    .get(session.session_id.as_str())
                    .cloned()
                    .unwrap_or_else(|| {
                        vibe_i18n::platform::guard_default_continuation(locale).to_owned()
                    }),
                retry_delay_ms: 1000,
                max_attempts: 1,
                retry_policy: Some(GuardRetryPolicy::default()),
            })
            .map_err(super::guards::guard_api_error)?;
            let mut snapshot = coordinator.snapshot().clone();
            // An aborted pi reply is listed as idle; it predates the guard (ADR0390 §6).
            if matches!(
                session.tool,
                vibe_protocol::ToolKind::Codex
                    | vibe_protocol::ToolKind::Pi
                    | vibe_protocol::ToolKind::Antigravity
            ) && session.status == vibe_protocol::ConversationRuntimeStatus::Idle
            {
                snapshot
                    .native_turn_at_enable
                    .clone_from(&session.native_turn_id);
            }
            repository
                .create_default(
                    &session.session_id,
                    &serde_json::to_string(&snapshot).map_err(|_| internal_error())?,
                )
                .map_err(super::guard_storage_api_error)?;
        }
        Ok(())
    }

    async fn link_embedded_terminals(
        &self,
        sessions: &[ConversationSummary],
    ) -> Result<(), ApiError> {
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
        };
        // Legacy (non-shell-first) terminals keep historical "claim once" exclusion; shell-first
        // terminals prove foreground ownership live through Host observation and only exclude
        // sessions already claimed active by another running shell-first terminal in this pass
        // (ADR0545), so an ended or shell-returned terminal never blocks a reopened session.
        let mut legacy_linked = records
            .iter()
            .flat_map(WorkspaceTerminalRecord::authenticated_session_ids)
            .collect::<HashSet<_>>();
        let mut active_claimed = HashSet::new();
        let mut observations = AssociationObservations::default();
        for record in records {
            if !record.integration.is_legacy() {
                continue;
            }
            let (Some(child_process_id), Some(child_started_at)) =
                (record.child_process_id, record.child_process_started_at)
            else {
                continue;
            };
            let Ok(terminal) = self.running_terminal(record.terminal_id, record.host_generation)
            else {
                continue;
            };
            let ancestor = ProcessIdentity {
                process_id: child_process_id,
                started_at: child_started_at,
            };
            if record.shell_first {
                self.reconcile_shell_first_association(
                    &record,
                    &terminal,
                    sessions,
                    ancestor,
                    &mut active_claimed,
                    &mut legacy_linked,
                    &mut observations,
                )
                .await?;
            } else {
                self.link_legacy_terminal_session(
                    &record,
                    sessions,
                    ancestor,
                    &mut legacy_linked,
                    &mut observations,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Scans live sessions whose process is the shell itself or a verified descendant.
    ///
    /// `strict` is used for shell-first terminals: any identity or ancestry query that cannot be
    /// resolved yields [`CandidateScan::Indeterminate`] instead of silently dropping a candidate.
    /// A stale target is a definite "not running" answer and is never treated as unknown.
    async fn descendant_session_candidates(
        &self,
        sessions: &[ConversationSummary],
        ancestor: ProcessIdentity,
        excluded: &HashSet<ToolSessionId>,
        tool: Option<vibe_protocol::ToolKind>,
        strict: bool,
        observations: &mut AssociationObservations,
    ) -> CandidateScan {
        let mut candidates = Vec::new();
        for session in sessions {
            if (session.not_started
                && session.tool == vibe_protocol::ToolKind::Codex
                && !session.actions.guard)
                || excluded.contains(&session.session_id)
                || tool.is_some_and(|tool| tool != session.tool)
            {
                continue;
            }
            let process = match observations.process(self, &session.session_id).await {
                Ok(process) => process,
                Err(error) if !strict || error.code == ErrorCode::StaleTarget => continue,
                Err(_) => return CandidateScan::Indeterminate,
            };
            let is_descendant = if process == ancestor {
                true
            } else {
                match vibe_platform::process_is_descendant(process, ancestor).await {
                    Ok(value) => value,
                    Err(_) if strict => return CandidateScan::Indeterminate,
                    Err(_) => false,
                }
            };
            if is_descendant {
                candidates.push(session.session_id.clone());
            }
        }
        CandidateScan::Known(candidates)
    }

    /// Reconciles the active association for a shell-first terminal from Host truth.
    ///
    /// A unique native descendant is proposed even when the initial foreground is unknown.
    /// Only a fresh Host verification may set `active`; failures and ambiguous candidates clear
    /// the projection without guessing or dropping historical links.
    #[allow(clippy::too_many_arguments)]
    async fn reconcile_shell_first_association(
        &self,
        record: &WorkspaceTerminalRecord,
        terminal: &TerminalRecord,
        sessions: &[ConversationSummary],
        ancestor: ProcessIdentity,
        active_claimed: &mut HashSet<ToolSessionId>,
        legacy_linked: &mut HashSet<ToolSessionId>,
        observations: &mut AssociationObservations,
    ) -> Result<(), ApiError> {
        let client = self.control_client(terminal).await.ok();
        let status = match &client {
            Some(client) => {
                if let Ok(status) = client.status().await {
                    Some(status)
                } else {
                    self.invalidate_host_session(terminal);
                    None
                }
            }
            None => None,
        };
        self.refresh_title_hint(terminal, client.as_ref(), status, sessions)
            .await;
        // ADR0545: only exclude sessions already claimed active by another running shell-first
        // terminal in this pass. Ended or shell-returned history must not block a reopened session.
        let scan = if status
            .is_some_and(|status| status.input_ready && status.foreground != HostForeground::Shell)
        {
            self.descendant_session_candidates(
                sessions,
                ancestor,
                active_claimed,
                None,
                true,
                observations,
            )
            .await
        } else {
            CandidateScan::Known(Vec::new())
        };
        let observation =
            if let (Some(client), Some(candidate)) = (client, unique_session_candidate(&scan)) {
                match observations.confirm(self, candidate).await {
                    Ok(process) => {
                        match client
                            .observe_tool(HostObserveToolRequest {
                                process_id: process.process_id,
                                started_at: process.started_at,
                            })
                            .await
                        {
                            Ok(result) => Some(result),
                            Err(super::TerminalHostClientError::Remote(_)) => None,
                            Err(_) => {
                                self.invalidate_host_session(terminal);
                                None
                            }
                        }
                    }
                    Err(_) => None,
                }
            } else {
                None
            };
        let active = active_session_from_observation(observation, scan);
        let known = record.authenticated_session_ids();
        let newly = active
            .as_ref()
            .filter(|session| !known.contains(session))
            .cloned()
            .into_iter()
            .collect::<Vec<_>>();
        if record.active_session_id == active && newly.is_empty() {
            if let Some(active) = active {
                active_claimed.insert(active.clone());
                legacy_linked.insert(active);
            }
            return Ok(());
        }
        let database = self.database.lock().map_err(|_| internal_error())?;
        WorkspaceRepository::new(&database)
            .record_session_association(
                record.terminal_id,
                record.host_generation,
                active.as_ref(),
                &newly,
            )
            .map_err(storage_api_error)?;
        drop(database);
        if let Some(active) = active {
            active_claimed.insert(active.clone());
            legacy_linked.insert(active);
        }
        Ok(())
    }

    /// Legacy terminals keep ancestry-only linking; their Host does not report foreground state.
    async fn link_legacy_terminal_session(
        &self,
        record: &WorkspaceTerminalRecord,
        sessions: &[ConversationSummary],
        ancestor: ProcessIdentity,
        linked: &mut HashSet<ToolSessionId>,
        observations: &mut AssociationObservations,
    ) -> Result<(), ApiError> {
        // Legacy terminals have no Host foreground truth; keep the historical "link once" rule.
        if record.tool.is_none() || !record.authenticated_session_ids().is_empty() {
            return Ok(());
        }
        let CandidateScan::Known(candidates) = self
            .descendant_session_candidates(
                sessions,
                ancestor,
                linked,
                record.tool,
                false,
                observations,
            )
            .await
        else {
            return Ok(());
        };
        let [session_id] = candidates.as_slice() else {
            return Ok(());
        };
        if observations.confirm(self, session_id).await.is_err() {
            return Ok(());
        }
        let database = self.database.lock().map_err(|_| internal_error())?;
        WorkspaceRepository::new(&database)
            .record_session_association(
                record.terminal_id,
                record.host_generation,
                None,
                std::slice::from_ref(session_id),
            )
            .map_err(storage_api_error)?;
        linked.insert(session_id.clone());
        Ok(())
    }

    pub(super) async fn claude_guard_turn(
        &self,
        session: &ToolSessionId,
    ) -> Result<Option<CodexTurn>, ApiError> {
        let observation = self.claude_automation_observation(session).await?;
        if self.conversation_process(session.clone()).await? != observation.process {
            return Ok(None);
        }
        let Some(event) = observation.event_id else {
            return Ok(None);
        };
        let status = match observation.status {
            ClaudeSessionStatus::Failed => CodexTurnStatus::Failed,
            ClaudeSessionStatus::Completed => CodexTurnStatus::Completed,
            ClaudeSessionStatus::InProgress => CodexTurnStatus::InProgress,
            ClaudeSessionStatus::Idle | ClaudeSessionStatus::Closed => return Ok(None),
            ClaudeSessionStatus::Interrupted => CodexTurnStatus::Interrupted,
        };
        Ok(Some(CodexTurn {
            id: format!(
                "claude:{}:{}:{event}",
                observation.process.process_id, observation.process.started_at
            ),
            status,
            error_detail: None,
        }))
    }
    pub(super) async fn submit_claude_guard(
        &self,
        session: &ToolSessionId,
        text: &str,
        failure: vibe_protocol::OperationId,
    ) -> Result<(), ApiError> {
        let before = self.claude_automation_observation(session).await?;
        if before.status != ClaudeSessionStatus::Failed
            || self.conversation_process(session.clone()).await? != before.process
        {
            return Err(hook_unavailable());
        }
        let event = before.event_id.ok_or_else(hook_unavailable)?;
        let native_turn = format!(
            "claude:{}:{}:{event}",
            before.process.process_id, before.process.started_at
        );
        if super::guards::native_failure_id(session, &native_turn) != failure {
            return Err(hook_unavailable());
        }
        let runtime = self
            .session_runtime(vibe_protocol::ToolKind::Claude, session)?
            .ok_or_else(internal_error)?;
        let native = session
            .as_str()
            .rsplit(':')
            .next()
            .and_then(|id| id.parse().ok())
            .ok_or_else(hook_unavailable)?;
        let mut registries = self.claude_hooks.lock().await;
        let registry = registries
            .get_mut(&runtime.home)
            .ok_or_else(hook_unavailable)?;
        // The exact still-live Hook is the only executor. Never fall back to a peer
        // socket or window input, even if the user enabled those other capabilities.
        registry
            .enqueue_failure(
                native,
                event,
                &failure.to_string(),
                text,
                &self.hook_processes,
            )
            .await
            .map_err(super::claude_api_error)
    }
}

/// Chooses the active session from Host truth and exact ancestry candidates.
fn active_session_from_foreground(
    foreground: Option<HostForeground>,
    scan: CandidateScan,
) -> Option<ToolSessionId> {
    if foreground != Some(HostForeground::Tool) {
        return None;
    }
    match scan {
        CandidateScan::Indeterminate => None,
        CandidateScan::Known(candidates) => match candidates.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        },
    }
}

fn unique_session_candidate(scan: &CandidateScan) -> Option<&ToolSessionId> {
    if let CandidateScan::Known(candidates) = scan
        && let [only] = candidates.as_slice()
    {
        Some(only)
    } else {
        None
    }
}

fn active_session_from_observation(
    observation: Option<HostObserveToolResult>,
    scan: CandidateScan,
) -> Option<ToolSessionId> {
    let status = observation
        .filter(|result| result.verified && result.status.input_ready)?
        .status;
    active_session_from_foreground(Some(status.foreground), scan)
}

fn hook_unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "the original authenticated failure Hook must still be waiting",
        false,
    )
}

fn association_unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "native association identity is unavailable",
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn association_observations_are_per_pass_and_confirmation_rechecks_bad_headers_and_writers()
     {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        std::fs::create_dir(home.join("thread-writer-locks")).unwrap();
        let executable = std::env::current_exe().unwrap();
        let adapter = vibe_integrations::CodexAdapter::new(&executable, &home).unwrap();
        let native = uuid::Uuid::new_v4();
        let id = ToolSessionId::parse(format!(
            "codex:{}:{native}",
            vibe_integrations::session_home_digest(adapter.home())
        ))
        .unwrap();
        let rollout = home
            .join("sessions")
            .join(format!("rollout-{native}.jsonl"));
        let valid = format!(
            "{}\n",
            serde_json::json!({"type":"session_meta","payload":{"id":native,"cwd":root.path()}})
        );
        std::fs::write(&rollout, &valid).unwrap();
        let lock = std::fs::File::create(
            home.join("thread-writer-locks")
                .join(format!("{native}.lock")),
        )
        .unwrap();
        let config = crate::ServiceConfig::isolated(
            root.path().join("state"),
            vibe_platform::LocalEndpoint::parse("association-observations").unwrap(),
        )
        .with_tool_programs(Some((executable, home)), None);
        let server = crate::ServiceServer::bind(
            std::sync::Arc::new(vibe_platform::testing::FakePlatform::new()),
            &config,
        )
        .await
        .unwrap();
        let state = &server.state;
        let mut pass = AssociationObservations::default();
        let initial = pass.process(state, &id).await.unwrap();
        assert_eq!(initial.process_id, std::process::id());
        assert_eq!(pass.confirm(state, &id).await.unwrap(), initial);
        let shared = std::fs::File::create(
            adapter
                .home()
                .join("thread-writer-locks")
                .join(format!("{}.lock", uuid::Uuid::new_v4())),
        )
        .unwrap();
        assert!(pass.confirm(state, &id).await.is_err());
        drop(shared);
        assert_eq!(pass.confirm(state, &id).await.unwrap(), initial);
        // Reuse within this pass does not authorize a changed or unreadable candidate.
        std::fs::write(&rollout, "broken\n").unwrap();
        assert_eq!(pass.process(state, &id).await.unwrap(), initial);
        assert!(pass.confirm(state, &id).await.is_err());
        let mut next = AssociationObservations::default();
        let failed = next.process(state, &id).await.unwrap_err();
        std::fs::write(&rollout, valid).unwrap();
        assert_eq!(next.process(state, &id).await.unwrap_err(), failed);
        let mut recovered = AssociationObservations::default();
        assert_eq!(recovered.confirm(state, &id).await.unwrap(), initial);
        // A dead writer cannot be revived by a previous successful observation.
        drop(lock);
        assert!(recovered.confirm(state, &id).await.is_err());
        assert!(
            AssociationObservations::default()
                .process(state, &id)
                .await
                .is_err()
        );
    }

    fn session(native: &str) -> ToolSessionId {
        ToolSessionId::parse(format!("codex:012345abcdef:{native}")).expect("session id")
    }

    #[test]
    fn unknown_foreground_can_propose_a_unique_candidate_but_only_host_confirmation_binds() {
        let only = session("55555555-5555-5555-5555-555555555555");
        let scan = CandidateScan::Known(vec![only.clone()]);
        assert_eq!(unique_session_candidate(&scan), Some(&only));
        assert_eq!(active_session_from_observation(None, scan.clone()), None);
        let mut observation = HostObserveToolResult {
            verified: false,
            status: vibe_protocol::HostStatus {
                foreground: HostForeground::Tool,
                input_ready: true,
                ..Default::default()
            },
            input_sequence: None,
        };
        assert_eq!(
            active_session_from_observation(Some(observation), scan.clone()),
            None
        );
        observation.verified = true;
        assert_eq!(
            active_session_from_observation(Some(observation), scan.clone()),
            Some(only)
        );
        observation.status.foreground = HostForeground::Unknown;
        assert_eq!(
            active_session_from_observation(Some(observation), scan.clone()),
            None
        );
        observation.status.foreground = HostForeground::Tool;
        observation.status.input_ready = false;
        assert_eq!(
            active_session_from_observation(Some(observation), scan),
            None
        );
        assert_eq!(
            unique_session_candidate(&CandidateScan::Indeterminate),
            None
        );
        assert_eq!(
            unique_session_candidate(&CandidateScan::Known(Vec::new())),
            None
        );
    }

    #[test]
    fn active_requires_tool_foreground_and_exactly_one_known_candidate() {
        let only = session("11111111-1111-1111-1111-111111111111");
        assert_eq!(
            active_session_from_foreground(
                Some(HostForeground::Tool),
                CandidateScan::Known(vec![only.clone()]),
            ),
            Some(only)
        );
    }

    #[test]
    fn non_tool_foreground_never_binds() {
        let only = session("22222222-2222-2222-2222-222222222222");
        for foreground in [
            None,
            Some(HostForeground::Shell),
            Some(HostForeground::Unknown),
        ] {
            assert_eq!(
                active_session_from_foreground(
                    foreground,
                    CandidateScan::Known(vec![only.clone()]),
                ),
                None,
                "foreground {foreground:?} must not bind"
            );
        }
    }

    #[test]
    fn ambiguous_or_indeterminate_scan_never_binds() {
        let first = session("33333333-3333-3333-3333-333333333333");
        let second = session("44444444-4444-4444-4444-444444444444");
        assert_eq!(
            active_session_from_foreground(
                Some(HostForeground::Tool),
                CandidateScan::Known(Vec::new()),
            ),
            None
        );
        assert_eq!(
            active_session_from_foreground(
                Some(HostForeground::Tool),
                CandidateScan::Known(vec![first, second]),
            ),
            None
        );
        assert_eq!(
            active_session_from_foreground(
                Some(HostForeground::Tool),
                CandidateScan::Indeterminate,
            ),
            None
        );
    }
}
