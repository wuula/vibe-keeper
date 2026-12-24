//! Local product control. All execution paths and history permissions are Service-owned.
use super::{ManagedCodexRequest, ServiceState, unavailable};
use crate::model_gateway::{CodexLaunchSpec, Limits, TransportPhase, TurnOutcome, catalog};
use std::sync::Arc;
use vibe_model_router::{
    Capabilities, Function, GroupId, History, RouteId, Target, TurnRequest, WireApi,
};
use vibe_protocol::{
    ApiError, ErrorCode, HostResizeRequest, RoutingCatalog, RoutingChoice, RoutingFunction,
    RoutingTarget, RoutingTerminalLaunch, RoutingTerminalQuery, RoutingTerminalStatus,
    RoutingTerminalSwitch, RoutingWriter, TerminalCreateRequest, ToolKind, WorkspaceOperation,
};

pub(super) fn conflict() -> ApiError {
    ApiError::new(
        ErrorCode::Conflict,
        "model routing selection or revision changed",
        false,
    )
}

fn function(value: RoutingFunction) -> Function {
    match value {
        RoutingFunction::Coding => Function::Coding,
        RoutingFunction::Planning => Function::Planning,
        RoutingFunction::Review => Function::Review,
        RoutingFunction::Summary => Function::Summary,
    }
}
fn public_function(value: Function) -> RoutingFunction {
    match value {
        Function::Coding => RoutingFunction::Coding,
        Function::Planning => RoutingFunction::Planning,
        Function::Review => RoutingFunction::Review,
        Function::Summary => RoutingFunction::Summary,
    }
}
pub(crate) fn selection(
    catalog: &RoutingCatalog,
    tool: ToolKind,
    choice: &RoutingChoice,
) -> Result<TurnRequest, ApiError> {
    if !catalog.has_target(tool, choice.target) {
        return Err(conflict());
    }
    let selected = choice
        .function
        .and_then(|f| {
            catalog
                .bindings
                .iter()
                .find(|b| b.tool == tool && b.function == f)
        })
        .map_or(choice.target, |b| b.target);
    if !catalog.has_target(tool, selected) {
        return Err(conflict());
    }
    Ok(TurnRequest {
        target: match selected {
            RoutingTarget::Route { id } => Target::Route(RouteId(id.as_u128())),
            RoutingTarget::Group { id } => Target::Group(GroupId(id.as_u128())),
        },
        function: choice.function.map(function),
        api: if tool == ToolKind::Codex {
            WireApi::Responses
        } else {
            WireApi::Messages
        },
        required: Capabilities {
            tools: true,
            images: false,
        },
        history: History::Portable,
    })
}
pub(super) fn public_choice(routing: &TurnRequest) -> RoutingChoice {
    RoutingChoice {
        target: match routing.target {
            Target::Route(id) => RoutingTarget::Route {
                id: uuid::Uuid::from_u128(id.0),
            },
            Target::Group(id) => RoutingTarget::Group {
                id: uuid::Uuid::from_u128(id.0),
            },
        },
        function: routing.function.map(public_function),
    }
}

impl ServiceState {
    pub(crate) async fn launch_routing_terminal(
        &self,
        request: RoutingTerminalLaunch,
    ) -> Result<WorkspaceOperation, ApiError> {
        let state = self.self_weak.upgrade().ok_or_else(unavailable)?;
        tokio::spawn(async move { state.launch_routing_terminal_inner(request).await })
            .await
            .map_err(|_| {
                ApiError::outcome_unknown(
                    "model routing launch was interrupted; query the original operation",
                )
            })?
    }
    async fn launch_routing_terminal_inner(
        &self,
        request: RoutingTerminalLaunch,
    ) -> Result<WorkspaceOperation, ApiError> {
        let operation = request.operation_id;
        if self
            .begin_or_replay(
                "workspace.routing.launch",
                "model-routing",
                None,
                operation,
                &request,
            )?
            .is_some()
        {
            return self.workspace_operation(operation);
        }
        if let Err(error) = self.launch_routing_terminal_once(request).await {
            let mut runtime = self.managed_routing.lock().await;
            if runtime.active_count() == 0
                && let Some(snapshot) = runtime.snapshot.take()
                && let Ok(gateway) = Arc::try_unwrap(snapshot.gateway)
            {
                gateway.shutdown().await;
            }
            drop(runtime);
            let database = self.database.lock().map_err(|_| unavailable())?;
            let repo = vibe_storage::ReceiptRepository::new(&database);
            let receipt = repo.get(operation).map_err(crate::storage_api_error)?;
            if receipt.state == vibe_storage::ReceiptState::Pending {
                repo.resolve(
                    operation,
                    receipt.revision,
                    &vibe_storage::ReceiptResolution::Failed {
                        error_code: if !vibe_platform::model_routing_product_supported()
                            && !cfg!(test)
                        {
                            "model_routing_unavailable".into()
                        } else {
                            crate::error_code_text(&error).into()
                        },
                    },
                )
                .map_err(crate::storage_api_error)?;
            }
        }
        self.workspace_operation(operation)
    }
    async fn launch_routing_terminal_once(
        &self,
        request: RoutingTerminalLaunch,
    ) -> Result<(), ApiError> {
        if !vibe_platform::model_routing_product_supported() && !cfg!(test) {
            return Err(unavailable());
        }
        if !request.trust_directory {
            return Err(crate::invalid_request(
                "explicit directory trust is required for managed routing",
            ));
        }
        let policy = self.routing_catalog()?;
        if policy.revision != request.catalog_revision {
            return Err(conflict());
        }
        self.validate_routing_sources(&policy).await?;
        if request.tool == ToolKind::Claude {
            return self.launch_routing_claude(request, policy).await;
        }
        let routing = selection(&policy, ToolKind::Codex, &request.choice)?;
        let directory = crate::projects::local_launch_directory(&request.directory)
            .map_err(|_| crate::invalid_request("model routing directory is unavailable"))?;
        let runtime = self.codex.as_ref().ok_or_else(unavailable)?;
        let native_catalog = catalog::codex_catalog(&policy)?;
        let result = self
            .start_managed_codex_once(ManagedCodexRequest {
                create: TerminalCreateRequest {
                    operation_id: request.operation_id,
                    display_name: Some("Codex · model routing".into()),
                    working_directory: Some(directory.clone()),
                    initial_size: HostResizeRequest {
                        rows: 40,
                        columns: 120,
                        pixel_width: 0,
                        pixel_height: 0,
                    },
                },
                gateway: catalog::gateway_spec(&policy),
                limits: Limits::default(),
                native: CodexLaunchSpec {
                    executable: runtime.executable.clone(),
                    working_directory: directory,
                    user_home: self.terminal_working_directory.clone(),
                    model: native_catalog.model().into(),
                    catalog: native_catalog,
                    operation: request.operation_id,
                },
                routing,
                trust_directory: true,
            })
            .await?;
        let mut managed = self.managed_routing.lock().await;
        let session = managed
            .sessions
            .get_mut(&(result.terminal.terminal_id, result.terminal.host_generation))
            .ok_or_else(unavailable)?;
        // An idempotent replay never replaces an already registered launch snapshot.
        if session.policy.is_none() {
            session.policy = Some(Arc::new(policy));
        }
        drop(managed);
        Ok(())
    }

    pub(crate) async fn routing_terminal_status(
        &self,
        request: RoutingTerminalQuery,
    ) -> Result<Option<RoutingTerminalStatus>, ApiError> {
        let runtime = self.managed_routing.lock().await;
        let Some(session) = runtime
            .sessions
            .get(&(request.terminal_id, request.host_generation))
        else {
            return super::product_claude::terminal_status(&runtime, &request);
        };
        let Some(catalog) = session.policy.as_ref() else {
            return Ok(None);
        };
        let status = session.control.status();
        let routing = status.routing.as_ref().ok_or_else(unavailable)?;
        let last_writer = status
            .last_receipt
            .as_ref()
            .and_then(|r| r.writer.as_ref())
            .map(|w| RoutingWriter {
                route_id: uuid::Uuid::from_u128(w.route.0),
                config: vibe_protocol::ModelConfigSelection {
                    config_id: uuid::Uuid::from_u128(w.config.id),
                    revision: vibe_protocol::Revision::new(w.config.revision),
                },
                model: w.model.clone(),
            });
        let last_outcome = status.last_receipt.as_ref().map(|r| {
            match r.phase {
                TransportPhase::Finished(TurnOutcome::Completed) => "completed",
                TransportPhase::Finished(TurnOutcome::Failed) => "failed",
                TransportPhase::Finished(TurnOutcome::Cancelled) => "cancelled",
                _ => "unknown",
            }
            .to_owned()
        });
        Ok(Some(RoutingTerminalStatus {
            tool: ToolKind::Codex,
            terminal: request,
            catalog: catalog.as_ref().clone(),
            policy_generation: status.policy_generation,
            choice: public_choice(routing),
            busy: status.active,
            connected: status.connected,
            closed: status.closed,
            thread_id: status.thread,
            last_writer,
            last_outcome,
        }))
    }

    pub(crate) async fn switch_routing_terminal(
        &self,
        request: RoutingTerminalSwitch,
    ) -> Result<RoutingTerminalStatus, ApiError> {
        // The immutable scope is checked even on receipt replay; never infer an owned terminal.
        self.running_terminal(
            request.terminal.terminal_id,
            request.terminal.host_generation,
        )?;
        let mut runtime = self.managed_routing.lock().await;
        let Some(session) = runtime.sessions.get(&(
            request.terminal.terminal_id,
            request.terminal.host_generation,
        )) else {
            return self.switch_routing_claude(&mut runtime, &request);
        };
        let policy = session.policy.as_ref().ok_or_else(unavailable)?;
        let routing = selection(policy, ToolKind::Codex, &request.choice)?;
        let target = request.terminal.terminal_id.to_string();
        if let Some(receipt) = self.begin_or_replay(
            "model_routing.terminal.switch",
            &target,
            Some(request.terminal.host_generation),
            request.operation_id,
            &request,
        )? {
            let applied: u64 = crate::decode_receipt(receipt)?;
            drop(runtime);
            let current = self
                .routing_terminal_status(request.terminal)
                .await?
                .ok_or_else(unavailable)?;
            return if current.policy_generation >= applied {
                Ok(current)
            } else {
                Err(ApiError::outcome_unknown(
                    "model routing switch could not be confirmed",
                ))
            };
        }
        let status = session.control.status();
        if status.active
            || status.closed
            || !status.connected
            || status.policy_generation != request.expected_policy_generation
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
        let result = session
            .control
            .switch_generation(routing, Some(request.expected_policy_generation))
            .await;
        match result {
            Ok(()) => self.resolve_succeeded(
                request.operation_id,
                &session.control.status().policy_generation,
            )?,
            Err(crate::model_gateway::CodexTuiError::Busy) => {
                self.resolve_failed(request.operation_id, "conflict")?;
                return Err(conflict());
            }
            Err(_) => {
                return Err(ApiError::outcome_unknown(
                    "model routing switch could not be confirmed; read status without replay",
                ));
            }
        }
        drop(runtime);
        self.routing_terminal_status(request.terminal)
            .await?
            .ok_or_else(unavailable)
    }
}

#[cfg(test)]
mod tests;
