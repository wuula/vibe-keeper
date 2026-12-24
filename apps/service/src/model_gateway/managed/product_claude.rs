//! Product Claude console: one bounded, independently journaled operation per user turn.
use super::product::{conflict, public_choice, selection};
use super::{Frontend, ManagedClaudeRequest, ManagedRuntime, ServiceState, unavailable};
use crate::model_gateway::{ClaudeRoutingSpec, Limits, catalog};
use std::sync::Arc;
use vibe_model_router::TurnRequest;
use vibe_protocol::{
    ApiError, HostGeneration, HostResizeRequest, RoutingCatalog, RoutingClaudeAttach,
    RoutingClaudeQuery, RoutingClaudeSend, RoutingClaudeTurn, RoutingClaudeTurnState,
    RoutingTerminalLaunch, RoutingTerminalQuery, RoutingTerminalStatus, RoutingTerminalSwitch,
    RoutingWriter, TerminalCreateRequest, TerminalId, ToolKind,
};

pub(super) struct Product {
    policy: Arc<RoutingCatalog>,
    session_id: uuid::Uuid,
    terminal: Option<RoutingTerminalQuery>,
    routing: TurnRequest,
    generation: u64,
    active: bool,
    last: Option<RoutingClaudeTurn>,
    writer: Option<RoutingWriter>,
    changed: tokio::sync::watch::Sender<()>,
    waiter: Arc<tokio::sync::Semaphore>,
}
impl Product {
    pub(super) fn matches(&self, id: TerminalId, generation: HostGeneration) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|t| t.terminal_id == id && t.host_generation == generation)
    }
}
fn session(runtime: &ManagedRuntime, terminal: &RoutingTerminalQuery) -> Option<uuid::Uuid> {
    runtime
        .claude
        .iter()
        .find(|(_, s)| {
            s.product
                .as_ref()
                .is_some_and(|p| p.matches(terminal.terminal_id, terminal.host_generation))
        })
        .map(|(id, _)| *id)
}
fn view(owner: &super::claude::Session) -> Result<RoutingTerminalStatus, ApiError> {
    let p = owner.product.as_ref().ok_or_else(unavailable)?;
    Ok(RoutingTerminalStatus {
        tool: ToolKind::Claude,
        terminal: p.terminal.clone().ok_or_else(unavailable)?,
        catalog: p.policy.as_ref().clone(),
        policy_generation: p.generation,
        choice: public_choice(&p.routing),
        busy: p.active || owner.owner.try_lock().is_err(),
        connected: !owner.control.is_closed(),
        closed: owner.control.is_closed(),
        thread_id: Some(p.session_id),
        last_writer: p.writer.clone(),
        last_outcome: p.last.as_ref().map(|t| {
            match t.state {
                RoutingClaudeTurnState::Pending => "pending",
                RoutingClaudeTurnState::Completed => "completed",
                RoutingClaudeTurnState::Failed => "failed",
                RoutingClaudeTurnState::OutcomeUnknown | RoutingClaudeTurnState::ResultExpired => {
                    "unknown"
                }
            }
            .into()
        }),
    })
}
pub(super) fn terminal_status(
    runtime: &ManagedRuntime,
    query: &RoutingTerminalQuery,
) -> Result<Option<RoutingTerminalStatus>, ApiError> {
    session(runtime, query)
        .map(|id| view(&runtime.claude[&id]))
        .transpose()
}
impl ServiceState {
    pub(super) async fn launch_routing_claude(
        &self,
        request: RoutingTerminalLaunch,
        policy: RoutingCatalog,
    ) -> Result<(), ApiError> {
        let routing = selection(&policy, ToolKind::Claude, &request.choice)?;
        let directory = crate::projects::local_launch_directory(&request.directory)
            .map_err(|_| crate::invalid_request("Claude routing directory is unavailable"))?;
        let executable = self
            .claude
            .as_ref()
            .ok_or_else(unavailable)?
            .executable
            .clone();
        let helper = self.claude_hook_executable.clone();
        let root = self.state_root.clone();
        let helper =
            tokio::task::spawn_blocking(move || vibe_platform::stage_claude_hook(&helper, &root))
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?;
        let id = self
            .start_managed_claude(ManagedClaudeRequest {
                gateway: catalog::gateway_spec(&policy),
                limits: Limits::default(),
                native: ClaudeRoutingSpec {
                    executable,
                    working_directory: directory.clone(),
                    operation: request.operation_id,
                    catalog: catalog::claude_catalog(&policy)?,
                    trust_directory: request.trust_directory,
                },
            })
            .await?;
        let mut runtime = self.managed_routing.lock().await;
        let owner = runtime.claude.get_mut(&id).ok_or_else(unavailable)?;
        let home = owner
            .owner
            .lock()
            .await
            .as_ref()
            .and_then(|s| s.home())
            .ok_or_else(unavailable)?
            .to_owned();
        owner.product = Some(Product {
            session_id: id,
            policy: Arc::new(policy),
            terminal: None,
            routing,
            generation: 0,
            active: false,
            last: None,
            writer: None,
            changed: tokio::sync::watch::channel(()).0,
            waiter: Arc::new(tokio::sync::Semaphore::new(1)),
        });
        let frontend = console_frontend(
            helper,
            home.clone(),
            directory.clone(),
            self.claude_hook_endpoint.clone(),
            id,
        );
        let plan = crate::workspace::TerminalSpawnPlan {
            codex_runtime: None,
            executable: frontend.executable.clone(),
            arguments: frontend.arguments.clone(),
            working_directory: directory.clone(),
            tool_home: Some((ToolKind::Claude, home)),
            workspace: Some((Some(ToolKind::Claude), None)),
            shell_first: false,
            shell_only: false,
            shell: None,
        };
        let result = self
            .spawn_terminal_routed(
                console_create(request.operation_id, directory),
                plan,
                Some(&frontend),
            )
            .await;
        match result {
            Ok(result) => {
                runtime
                    .claude
                    .get_mut(&id)
                    .and_then(|s| s.product.as_mut())
                    .ok_or_else(unavailable)?
                    .terminal = Some(RoutingTerminalQuery {
                    terminal_id: result.terminal.terminal_id,
                    host_generation: result.terminal.host_generation,
                });
                Ok(())
            }
            Err(error) => {
                if let Some(owner) = runtime.claude.remove(&id) {
                    owner.stop().await;
                }
                Err(error)
            }
        }
    }
    pub(crate) async fn attach_routing_claude(
        &self,
        request: RoutingClaudeAttach,
    ) -> Result<RoutingTerminalStatus, ApiError> {
        let runtime = self.managed_routing.lock().await;
        view(
            runtime
                .claude
                .get(&request.session_id)
                .ok_or_else(unavailable)?,
        )
    }
    pub(super) fn switch_routing_claude(
        &self,
        runtime: &mut ManagedRuntime,
        request: &RoutingTerminalSwitch,
    ) -> Result<RoutingTerminalStatus, ApiError> {
        let id = session(runtime, &request.terminal).ok_or_else(unavailable)?;
        let owner = runtime.claude.get_mut(&id).ok_or_else(unavailable)?;
        let p = owner.product.as_mut().ok_or_else(unavailable)?;
        let routing = selection(&p.policy, ToolKind::Claude, &request.choice)?;
        if let Some(receipt) = self.begin_or_replay(
            "model_routing.terminal.switch",
            &request.terminal.terminal_id.to_string(),
            Some(request.terminal.host_generation),
            request.operation_id,
            request,
        )? {
            let applied: u64 = crate::decode_receipt(receipt)?;
            if p.generation < applied {
                return Err(ApiError::outcome_unknown(
                    "Claude routing switch is unconfirmed",
                ));
            }
            return view(owner);
        }
        if p.active
            || owner.control.is_closed()
            || owner.owner.try_lock().is_err()
            || p.generation != request.expected_policy_generation
            || p.generation == u64::MAX
        {
            self.resolve_failed(request.operation_id, "conflict")?;
            return Err(conflict());
        }
        let gateway = &runtime.snapshot.as_ref().ok_or_else(unavailable)?.gateway;
        if gateway.shared.routing.begin(&routing).is_err() {
            self.resolve_failed(request.operation_id, "capability_unavailable")?;
            return Err(unavailable());
        }
        self.resolve_unknown(request.operation_id)?;
        p.routing = routing;
        p.generation += 1;
        self.resolve_succeeded(request.operation_id, &p.generation)?;
        view(owner)
    }
    pub(crate) async fn send_routing_claude(
        &self,
        request: RoutingClaudeSend,
    ) -> Result<RoutingClaudeTurn, ApiError> {
        if request.prompt.trim().is_empty()
            || request.prompt.len() > 64 * 1024
            || request.prompt.contains('\0')
        {
            return Err(crate::invalid_request(
                "Claude routing prompt is empty or exceeds its budget",
            ));
        }
        self.running_terminal(
            request.terminal.terminal_id,
            request.terminal.host_generation,
        )?;
        let state = self.self_weak.upgrade().ok_or_else(unavailable)?;
        let mut runtime = self.managed_routing.lock().await;
        let id = session(&runtime, &request.terminal).ok_or_else(unavailable)?;
        let owner = runtime.claude.get_mut(&id).ok_or_else(unavailable)?;
        let p = owner.product.as_mut().ok_or_else(unavailable)?;
        // The digest includes the input but the receipt never stores that input or its result text.
        if self
            .begin_or_replay(
                "model_routing.claude.send",
                &request.terminal.terminal_id.to_string(),
                Some(request.terminal.host_generation),
                request.operation_id,
                &request,
            )?
            .is_some()
        {
            return self.claude_result(
                p,
                &RoutingClaudeQuery {
                    operation_id: request.operation_id,
                    terminal: request.terminal,
                    wait_ms: 0,
                },
            );
        }
        let native = match owner.owner.clone().try_lock_owned() {
            Ok(native)
                if !p.active
                    && !owner.control.is_closed()
                    && p.generation == request.expected_policy_generation =>
            {
                native
            }
            _ => {
                self.resolve_failed(request.operation_id, "conflict")?;
                return Err(conflict());
            }
        };
        if native.is_none() {
            self.resolve_failed(request.operation_id, "capability_unavailable")?;
            return Err(unavailable());
        }
        self.resolve_unknown(request.operation_id)?;
        let pending = RoutingClaudeTurn {
            operation_id: request.operation_id,
            state: RoutingClaudeTurnState::Pending,
            text: None,
            truncated: false,
        };
        p.active = true;
        p.last = Some(pending.clone());
        let routing = p.routing.clone();
        tokio::spawn(state.complete_claude_turn(id, request, native, routing));
        Ok(pending)
    }
    async fn complete_claude_turn(
        self: Arc<Self>,
        id: uuid::Uuid,
        request: RoutingClaudeSend,
        mut native: tokio::sync::OwnedMutexGuard<
            Option<crate::model_gateway::ClaudeRoutingSession>,
        >,
        routing: TurnRequest,
    ) {
        let result = native.as_mut().ok_or_else(unavailable);
        let result = match result {
            Ok(native) => native
                .run_turn(&request.prompt, &routing)
                .await
                .map_err(|_| unavailable()),
            Err(error) => Err(error),
        };
        // Drop the input before publishing a result. Nothing below serializes conversation text to SQLite.
        drop(request.prompt);
        drop(native);
        let mut runtime = self.managed_routing.lock().await;
        let Some(owner) = runtime.claude.get_mut(&id) else {
            return;
        };
        let Some(p) = owner.product.as_mut() else {
            return;
        };
        let mut response = RoutingClaudeTurn {
            operation_id: request.operation_id,
            state: RoutingClaudeTurnState::OutcomeUnknown,
            text: None,
            truncated: false,
        };
        if let Ok(result) = result
            && self
                .resolve_succeeded(request.operation_id, &"completed")
                .is_ok()
        {
            response.state = RoutingClaudeTurnState::Completed;
            let (text, truncated) = bounded_text(result.text);
            response.text = Some(text);
            response.truncated = truncated;
            p.writer = result.receipt.writer.map(|w| RoutingWriter {
                route_id: uuid::Uuid::from_u128(w.route.0),
                config: vibe_protocol::ModelConfigSelection {
                    config_id: uuid::Uuid::from_u128(w.config.id),
                    revision: vibe_protocol::Revision::new(w.config.revision),
                },
                model: w.model,
            });
        }
        p.last = Some(response);
        p.active = false;
        p.changed.send_replace(());
    }
    fn claude_result(
        &self,
        p: &Product,
        request: &RoutingClaudeQuery,
    ) -> Result<RoutingClaudeTurn, ApiError> {
        let database = self.database.lock().map_err(|_| unavailable())?;
        let receipt = vibe_storage::ReceiptRepository::new(&database)
            .get(request.operation_id)
            .map_err(crate::storage_api_error)?;
        if receipt.method.as_str() != "model_routing.claude.send"
            || receipt.target_id != request.terminal.terminal_id.to_string()
            || receipt.target_generation != Some(request.terminal.host_generation)
        {
            return Err(conflict());
        }
        if let Some(last) = &p.last
            && last.operation_id == request.operation_id
        {
            return Ok(last.clone());
        }
        let state = match receipt.state {
            vibe_storage::ReceiptState::Succeeded => RoutingClaudeTurnState::ResultExpired,
            vibe_storage::ReceiptState::Failed => RoutingClaudeTurnState::Failed,
            vibe_storage::ReceiptState::Pending | vibe_storage::ReceiptState::OutcomeUnknown => {
                RoutingClaudeTurnState::OutcomeUnknown
            }
        };
        Ok(RoutingClaudeTurn {
            operation_id: request.operation_id,
            state,
            text: None,
            truncated: false,
        })
    }
    pub(crate) async fn query_routing_claude(
        &self,
        request: RoutingClaudeQuery,
    ) -> Result<RoutingClaudeTurn, ApiError> {
        if request.wait_ms > 25_000 {
            return Err(crate::invalid_request(
                "Claude result wait exceeds its budget",
            ));
        }
        let waiting = {
            let runtime = self.managed_routing.lock().await;
            let id = session(&runtime, &request.terminal).ok_or_else(unavailable)?;
            let p = runtime.claude[&id]
                .product
                .as_ref()
                .ok_or_else(unavailable)?;
            let result = self.claude_result(p, &request)?;
            if request.wait_ms == 0 || result.state != RoutingClaudeTurnState::Pending {
                return Ok(result);
            }
            let permit = p
                .waiter
                .clone()
                .try_acquire_owned()
                .map_err(|_| conflict())?;
            (p.changed.subscribe(), permit)
        };
        let (mut changed, _permit) = waiting;
        // Wait outside both management and native locks. One waiter per session, no polling worker.
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(u64::from(request.wait_ms)),
            changed.changed(),
        )
        .await;
        let runtime = self.managed_routing.lock().await;
        let id = session(&runtime, &request.terminal).ok_or_else(unavailable)?;
        let p = runtime.claude[&id]
            .product
            .as_ref()
            .ok_or_else(unavailable)?;
        self.claude_result(p, &request)
    }
}
fn bounded_text(mut text: String) -> (String, bool) {
    let truncated = text.len() > 64 * 1024;
    if truncated {
        let mut end = 64 * 1024;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (text, truncated)
}

fn console_frontend(
    helper: std::path::PathBuf,
    home: std::path::PathBuf,
    directory: std::path::PathBuf,
    endpoint: String,
    id: uuid::Uuid,
) -> Frontend {
    Frontend {
        executable: helper,
        arguments: vec![
            "claude-routing".into(),
            id.to_string(),
            "--service-endpoint".into(),
            endpoint,
        ],
        environment: vec![
            ("HOME".into(), home.to_string_lossy().into_owned()),
            ("TERM".into(), "xterm-256color".into()),
        ],
        directory,
        home,
    }
}

fn console_create(
    operation_id: vibe_protocol::OperationId,
    directory: std::path::PathBuf,
) -> TerminalCreateRequest {
    TerminalCreateRequest {
        operation_id,
        display_name: Some("Claude · Vibe Keeper routing console".into()),
        working_directory: Some(directory),
        initial_size: HostResizeRequest {
            rows: 40,
            columns: 120,
            pixel_width: 0,
            pixel_height: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_budget_truncates_on_utf8_boundaries_and_reports_loss() {
        let input = "中文".repeat(12000);
        let (shown, truncated) = bounded_text(input.clone());
        assert!(truncated && shown.len() <= 64 * 1024 && input.starts_with(&shown));
        assert_eq!(bounded_text("small".into()), ("small".into(), false));
    }
    #[test]
    fn prompt_and_result_debug_never_disclose_text() {
        let value = serde_json::json!({"operation_id":uuid::Uuid::new_v4(), "terminal":{"terminal_id":uuid::Uuid::new_v4(),"host_generation":uuid::Uuid::new_v4()}, "expected_policy_generation":0,"prompt":"synthetic-private-prompt"});
        let send: RoutingClaudeSend = serde_json::from_value(value).unwrap();
        assert!(!format!("{send:?}").contains("synthetic-private"));
        let result = RoutingClaudeTurn {
            operation_id: send.operation_id,
            state: RoutingClaudeTurnState::Completed,
            text: Some("synthetic-private-answer".into()),
            truncated: false,
        };
        assert!(!format!("{result:?}").contains("synthetic-private"));
    }
}
