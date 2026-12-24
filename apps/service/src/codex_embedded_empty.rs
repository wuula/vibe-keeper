//! Guard-only identity for an owned in-process Codex that has no shared native endpoint.
use super::{ServiceState, conversations::codex_adapter, internal_error, storage_api_error};
use vibe_platform::{ProcessIdentity, ProcessPlatform};
use vibe_protocol::{
    ApiError, ConversationSummary, HostForeground, HostObserveToolRequest, ToolKind, ToolSessionId,
};
use vibe_storage::WorkspaceRepository;

impl ServiceState {
    pub(super) async fn codex_guards_with_uncertain_disappearance(
        &self,
        sessions: &[ToolSessionId],
    ) -> std::collections::HashSet<ToolSessionId> {
        let mut probes = std::collections::HashMap::new();
        let mut uncertain = std::collections::HashSet::new();
        for session in sessions {
            let Some((source, id)) = session.as_str().rsplit_once(':') else {
                continue;
            };
            let Ok(id) = id.parse::<uuid::Uuid>() else {
                continue;
            };
            if !probes.contains_key(source) {
                match self.session_runtime(ToolKind::Codex, session) {
                    Ok(None) => continue,
                    Err(_) => {
                        uncertain.insert(session.clone());
                        continue;
                    }
                    Ok(Some(runtime)) => {
                        let active = tokio::task::spawn_blocking(move || {
                            codex_adapter(&runtime)?
                                .active_session_ids()
                                .map_err(super::codex_api_error)
                        })
                        .await
                        .ok()
                        .and_then(Result::ok);
                        probes.insert(source.to_owned(), active);
                    }
                }
            }
            if probes
                .get(source)
                .and_then(Option::as_ref)
                .is_none_or(|active| active.contains(&id))
            {
                uncertain.insert(session.clone());
            }
        }
        uncertain
    }

    /// Broader empty-session evidence is private to association, never process termination.
    pub(super) async fn guard_association_process(
        &self,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        if super::session_tool(session)? == ToolKind::Pi {
            return self.pi_session_process(session).await;
        }
        if super::session_tool(session)? == ToolKind::Antigravity {
            return self.agy_session_process(session).await;
        }
        let recorded = if super::session_tool(session)? == ToolKind::Codex {
            self.recorded_codex_association_process(session).await
        } else {
            self.claude_association_process(session).await
        };
        match recorded {
            Ok(process) => return Ok(process),
            Err(error)
                if error.code == vibe_protocol::ErrorCode::NotFound
                    && super::session_tool(session)? == ToolKind::Codex => {}
            Err(error) => return Err(error),
        }
        if let Some((_, process)) = self.embedded_empty_codex(Some(session)).await?.pop() {
            return Ok(process);
        }
        let runtime = self
            .session_runtime(ToolKind::Codex, session)?
            .ok_or_else(internal_error)?;
        let session = session.clone();
        let process = tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let (id, _) = super::conversations::verified_codex_guard_target(&adapter, &session)?;
            adapter
                .session_process(id)
                .map_err(super::codex_api_error)?
                .ok_or_else(|| {
                    ApiError::new(
                        vibe_protocol::ErrorCode::StaleTarget,
                        "session writer changed",
                        false,
                    )
                })
        })
        .await
        .map_err(|_| internal_error())??;
        if vibe_platform::process_identity(process.process_id)
            .await
            .map_err(super::platform_api_error)?
            != process
        {
            return Err(ApiError::new(
                vibe_protocol::ErrorCode::StaleTarget,
                "session writer changed",
                false,
            ));
        }
        Ok(process)
    }

    /// This is only a candidate for Host association; destructive actions keep `conversation_process`.
    async fn recorded_codex_association_process(
        &self,
        session: &ToolSessionId,
    ) -> Result<ProcessIdentity, ApiError> {
        self.reject_owned_codex_process_route(session).await?;
        let runtime = self
            .session_runtime(ToolKind::Codex, session)?
            .ok_or_else(internal_error)?;
        let session = session.clone();
        let process = tokio::task::spawn_blocking(move || {
            let adapter = codex_adapter(&runtime)?;
            let native = adapter
                .association_session_id(&session)
                .map_err(super::codex_api_error)?
                .ok_or_else(|| {
                    ApiError::new(
                        vibe_protocol::ErrorCode::NotFound,
                        "session not found",
                        false,
                    )
                })?;
            adapter
                .session_process(native)
                .map_err(super::codex_api_error)?
                .ok_or_else(|| {
                    ApiError::new(
                        vibe_protocol::ErrorCode::StaleTarget,
                        "session writer changed",
                        false,
                    )
                })
        })
        .await
        .map_err(|_| internal_error())??;
        let current = self
            .hook_processes
            .identity(process.process_id)
            .await
            .map_err(|_| {
                ApiError::new(
                    vibe_protocol::ErrorCode::StaleTarget,
                    "session process changed",
                    true,
                )
            })?;
        if current != process {
            return Err(ApiError::new(
                vibe_protocol::ErrorCode::StaleTarget,
                "session process changed",
                true,
            ));
        }
        Ok(process)
    }

    /// Every call revalidates locks, absent records, shell ancestry and authenticated Host truth.
    /// This evidence authorizes guard intent/association only, never native input or closure.
    pub(super) async fn embedded_empty_codex(
        &self,
        target: Option<&ToolSessionId>,
    ) -> Result<Vec<(ConversationSummary, ProcessIdentity)>, ApiError> {
        let records = {
            let database = self.database.lock().map_err(|_| internal_error())?;
            WorkspaceRepository::new(&database)
                .list()
                .map_err(storage_api_error)?
        };
        if !records.iter().any(eligible_terminal) {
            return Ok(Vec::new());
        }
        let Ok(runtimes) = self.tool_runtimes(ToolKind::Codex) else {
            return Ok(Vec::new());
        };
        let mut verified = Vec::new();
        // Reuse only within this enumeration. Each candidate still gets fresh Host/writer checks.
        let mut scans = std::collections::HashMap::new();
        for record in records.into_iter().filter(eligible_terminal) {
            let (Some(pid), Some(started_at)) =
                (record.child_process_id, record.child_process_started_at)
            else {
                continue;
            };
            let Ok(eligible) = eligible_runtimes(&record, &runtimes) else {
                continue;
            };
            let Ok(terminal) = self.running_terminal(record.terminal_id, record.host_generation)
            else {
                continue;
            };
            let shell = ProcessIdentity {
                process_id: pid,
                started_at,
            };
            let mut scanned = Vec::new();
            let mut incomplete = false;
            for runtime in eligible {
                let key = (runtime.executable.clone(), runtime.home.clone());
                if !scans.contains_key(&key) {
                    let scan = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
                        let adapter = codex_adapter(&runtime)?;
                        let owners =
                            vibe_platform::lock_owners(&adapter.home().join("thread-writer-locks"))
                                .map_err(super::platform_api_error)?;
                        let candidates = empty_writer_candidates(&adapter, &owners)?;
                        Ok((adapter, candidates))
                    })
                    .await
                    .map_err(|_| internal_error())?;
                    scans.insert(key.clone(), scan);
                }
                match scans.get(&key).expect("inserted scan") {
                    Ok(scan) => scanned.push(scan.clone()),
                    Err(_) => incomplete = true,
                }
            }
            if incomplete {
                continue;
            }
            // Choose once across all configured Homes, never one candidate per Home.
            let candidates = scanned
                .iter()
                .flat_map(|(_, items)| items.iter().copied())
                .collect();
            let Some((id, process)) = unique_owned_descendant(candidates, shell).await else {
                continue;
            };
            let Some((adapter, _)) = scanned.into_iter().find(|(_, items)| {
                items
                    .iter()
                    .any(|(candidate, writer, _)| *candidate == id && *writer == process)
            }) else {
                continue;
            };
            let home = adapter.home().to_path_buf();
            let session = ToolSessionId::parse(format!(
                "codex:{}:{id}",
                vibe_integrations::session_home_digest(adapter.home())
            ))
            .map_err(|_| internal_error())?;
            if target.is_some_and(|target| target != &session) {
                continue;
            }
            if !self
                .confirm_embedded_empty(&terminal, adapter, id, process)
                .await?
            {
                continue;
            }
            let mut summary = super::conversations::empty_native_summary(
                ToolKind::Codex,
                &home,
                id,
                terminal.working_directory.into(),
                true,
            );
            summary.actions.send = false;
            // No raw process or fallback is exposed as native send/stop/fork authorization.
            summary.actions.send_unavailable_reason =
                Some(vibe_protocol::ConversationSendUnavailableReason::NativeInputUnavailable);
            verified.push((summary, process));
        }
        Ok(verified)
    }
    async fn confirm_embedded_empty(
        &self,
        terminal: &vibe_storage::TerminalRecord,
        adapter: vibe_integrations::CodexAdapter,
        id: uuid::Uuid,
        process: ProcessIdentity,
    ) -> Result<bool, ApiError> {
        let Ok(client) = self.control_client(terminal).await else {
            return Ok(false);
        };
        let Ok(observation) = client
            .observe_tool(HostObserveToolRequest {
                process_id: process.process_id,
                started_at: process.started_at,
            })
            .await
        else {
            return Ok(false);
        };
        if !observation.verified
            || !observation.status.input_ready
            || observation.status.foreground != HostForeground::Tool
        {
            return Ok(false);
        }
        let still_empty = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
            let active = std::collections::HashSet::from([id]);
            let missing = adapter
                .unrecorded_active_session_ids(&active)
                .map_err(super::codex_api_error)?;
            Ok(missing.contains(&id)
                && adapter
                    .session_process(id)
                    .map_err(super::codex_api_error)?
                    == Some(process))
        })
        .await
        .map_err(|_| internal_error())?;
        Ok(still_empty == Ok(true))
    }
}

type WriterCandidate = (uuid::Uuid, ProcessIdentity, bool);

fn eligible_terminal(record: &vibe_storage::WorkspaceTerminalRecord) -> bool {
    record.integration.is_legacy()
        && record.shell_first
        && record.tool.is_none_or(|tool| tool == ToolKind::Codex)
}

/// A plain Shell has no launch Home; only Service-configured Homes may supply identity.
/// A Codex launch stays pinned to its recorded Home. Duplicated configuration is not ambiguity.
fn eligible_runtimes(
    record: &vibe_storage::WorkspaceTerminalRecord,
    runtimes: &[super::ToolRuntimeConfig],
) -> Result<Vec<super::ToolRuntimeConfig>, ApiError> {
    if !eligible_terminal(record) {
        return Ok(Vec::new());
    }
    let pinned = if record.tool == Some(ToolKind::Codex) {
        match &record.tool_home {
            Some((ToolKind::Codex, home)) => Some(home),
            _ => return Ok(Vec::new()),
        }
    } else {
        None
    };
    let mut homes = std::collections::HashSet::new();
    let mut eligible = Vec::new();
    for runtime in runtimes {
        let home = match runtime.home.canonicalize() {
            Ok(home) => home,
            Err(_) if pinned.is_some() => continue,
            Err(_) => return Err(internal_error()),
        };
        if pinned.is_none_or(|pinned| pinned == &home) && homes.insert(home.clone()) {
            let mut runtime = runtime.clone();
            runtime.home = home;
            eligible.push(runtime);
        }
    }
    Ok(eligible)
}

async fn unique_owned_descendant(
    candidates: Vec<WriterCandidate>,
    shell: ProcessIdentity,
) -> Option<(uuid::Uuid, ProcessIdentity)> {
    let mut selected = None;
    for (id, process, exclusive) in candidates {
        if vibe_platform::process_is_descendant(process, shell)
            .await
            .ok()?
        {
            if !exclusive || selected.is_some() {
                return None;
            }
            selected = Some((id, process));
        }
    }
    selected
}

fn empty_writer_candidates(
    adapter: &vibe_integrations::CodexAdapter,
    owners: &std::collections::HashMap<String, Vec<ProcessIdentity>>,
) -> Result<Vec<WriterCandidate>, ApiError> {
    let active = owners.keys().filter_map(|id| id.parse().ok()).collect();
    let missing = adapter
        .unrecorded_active_session_ids(&active)
        .map_err(super::codex_api_error)?;
    if missing.len() > 32 {
        return Err(incomplete_writer_scan());
    }
    let mut candidates = Vec::new();
    for id in missing {
        let Some([process]) = owners.get(&id.to_string()).map(Vec::as_slice) else {
            return Err(incomplete_writer_scan());
        };
        let exclusive = owners
            .values()
            .filter(|group| group.contains(process))
            .count()
            == 1;
        candidates.push((id, *process, exclusive));
    }
    Ok(candidates)
}

fn incomplete_writer_scan() -> ApiError {
    ApiError::new(
        vibe_protocol::ErrorCode::CapabilityUnavailable,
        "empty writer identity scan is incomplete",
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use uuid::Uuid;

    #[test]
    fn shell_uses_only_configured_homes_and_codex_launch_stays_pinned() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::create_dir(&first).unwrap();
        std::fs::create_dir(&second).unwrap();
        let runtimes = [&first, &second, &first].map(|home| super::super::ToolRuntimeConfig {
            executable: std::env::current_exe().unwrap(),
            home: home.clone(),
        });
        let mut record = vibe_storage::WorkspaceTerminalRecord {
            integration: vibe_protocol::TerminalIntegration::Legacy,
            terminal_id: vibe_protocol::TerminalId::new(),
            host_generation: vibe_protocol::HostGeneration::new(),
            tool: None,
            tool_home: None,
            context_session_id: None,
            child_process_id: None,
            child_process_started_at: None,
            linked_session_id: None,
            shell_first: true,
            active_session_id: None,
            associated_session_ids: Vec::new(),
        };
        let homes = |record: &_| {
            eligible_runtimes(record, &runtimes)
                .unwrap()
                .into_iter()
                .map(|runtime| runtime.home)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            homes(&record),
            vec![
                first.canonicalize().unwrap(),
                second.canonicalize().unwrap()
            ]
        );
        // An inherited context is not a Home pin or evidence that this Shell runs that tool.
        record.tool_home = Some((ToolKind::Claude, root.path().join("unconfigured")));
        assert_eq!(homes(&record).len(), 2);
        record.tool = Some(ToolKind::Codex);
        assert!(homes(&record).is_empty());
        record.tool_home = Some((ToolKind::Codex, second.canonicalize().unwrap()));
        assert_eq!(homes(&record), vec![second.canonicalize().unwrap()]);
        record.tool_home = Some((ToolKind::Codex, root.path().join("unconfigured")));
        assert!(homes(&record).is_empty());
        record.tool = Some(ToolKind::Claude);
        assert!(homes(&record).is_empty());
        record.tool = None;
        record.shell_first = false;
        assert!(homes(&record).is_empty());
        record.shell_first = true;
        record.integration = vibe_protocol::TerminalIntegration::CodexPostPromptV1 {
            runtime_generation: Uuid::new_v4(),
            capabilities: vibe_protocol::PostPromptCapabilities::default(),
            recent: None,
            origins: Vec::new(),
        };
        assert!(homes(&record).is_empty());
        record.integration = vibe_protocol::TerminalIntegration::Legacy;
        std::fs::remove_dir(second).unwrap();
        assert!(eligible_runtimes(&record, &runtimes).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn only_one_exclusive_descendant_across_all_homes_can_be_selected() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let shell = vibe_platform::process_identity(std::process::id())
            .await
            .unwrap();
        let process = vibe_platform::process_identity(child.id().unwrap())
            .await
            .unwrap();
        let id = Uuid::new_v4();
        let candidate = (id, process, true);
        assert_eq!(
            unique_owned_descendant(vec![candidate], shell).await,
            Some((id, process))
        );
        // Includes two Homes with the same UUID/process: duplicated identity is still ambiguous.
        assert_eq!(
            unique_owned_descendant(vec![candidate, candidate], shell).await,
            None
        );
        assert_eq!(
            unique_owned_descendant(vec![candidate, (Uuid::new_v4(), process, true)], shell).await,
            None
        );
        assert_eq!(
            unique_owned_descendant(vec![(id, process, false)], shell).await,
            None
        );
        assert_eq!(
            unique_owned_descendant(vec![(id, shell, true)], shell).await,
            None
        );
        child.kill().await.unwrap();
        assert_eq!(unique_owned_descendant(vec![candidate], shell).await, None);
    }

    #[test]
    fn missing_file_is_not_confused_with_corrupt_record_or_shared_writer() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("sessions")).unwrap();
        let adapter =
            vibe_integrations::CodexAdapter::new(std::env::current_exe().unwrap(), root.path())
                .unwrap();
        let id = Uuid::new_v4();
        let other = Uuid::new_v4();
        let process = ProcessIdentity {
            process_id: 123,
            started_at: 456,
        };
        let mut owners = HashMap::from([(id.to_string(), vec![process])]);
        assert_eq!(
            empty_writer_candidates(&adapter, &owners).unwrap(),
            vec![(id, process, true)]
        );
        owners.insert(other.to_string(), vec![process]);
        assert!(
            empty_writer_candidates(&adapter, &owners)
                .unwrap()
                .iter()
                .all(|candidate| !candidate.2)
        );
        owners.remove(&other.to_string());
        std::fs::write(
            root.path()
                .join("sessions")
                .join(format!("rollout-{id}.jsonl")),
            "broken\n",
        )
        .unwrap();
        assert!(
            empty_writer_candidates(&adapter, &owners)
                .unwrap()
                .is_empty()
        );
        owners
            .get_mut(&id.to_string())
            .unwrap()
            .push(ProcessIdentity {
                process_id: 789,
                started_at: 101,
            });
        std::fs::remove_file(
            root.path()
                .join("sessions")
                .join(format!("rollout-{id}.jsonl")),
        )
        .unwrap();
        assert!(empty_writer_candidates(&adapter, &owners).is_err());
    }

    #[test]
    fn scan_limit_refuses_partial_identity_sets() {
        let root = tempfile::tempdir().unwrap();
        let adapter =
            vibe_integrations::CodexAdapter::new(std::env::current_exe().unwrap(), root.path())
                .unwrap();
        let owners = (1..=33)
            .map(|pid| {
                (
                    Uuid::new_v4().to_string(),
                    vec![ProcessIdentity {
                        process_id: pid,
                        started_at: 123,
                    }],
                )
            })
            .collect();
        assert!(empty_writer_candidates(&adapter, &owners).is_err());
    }
}
