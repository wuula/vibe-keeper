//! Local policy authority. Saving a catalog neither enrolls a terminal nor sends model requests.
use super::{GatewaySpec, Limits, RouteSpec};
use crate::{
    ApiError, Hello, Request, Response, ServiceState, Value, decode_params, internal_error,
    invalid_request, require_business_client, require_empty_params, serialize_result,
    storage_api_error, success,
};
use vibe_integrations::{
    CLAUDE_ROUTING_VERSION, CODEX_ROUTING_VERSION, ClaudeCatalogSource, ClaudeModelProfile,
    ClaudeRoutingCatalog, CodexCatalogSource, CodexModelProfile, CodexRoutingCatalog,
};
use vibe_model_router::{Capabilities, FallbackPolicy, Group, GroupId, RouteId};
use vibe_protocol::{RoutingCatalog, RoutingCatalogSave, ToolKind};
use vibe_storage::RoutingCatalogRepository;

pub(crate) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    if let Err(error) = require_business_client(peer, "manage model routing") {
        return Response::failure(request.request_id, error);
    }
    if !matches!(
        request.method.as_str(),
        "model_routing.terminal.status" | "model_routing.claude.query"
    ) {
        return Response::failure(
            request.request_id,
            ApiError::new(
                vibe_protocol::ErrorCode::CapabilityUnavailable,
                "model_routing_retired",
                false,
            ),
        );
    }
    let result = match request.method.as_str() {
        "model_routing.catalog.read" => require_empty_params(request)
            .and_then(|()| state.routing_catalog())
            .and_then(serialize_result),
        "model_routing.catalog.save" => match decode_params::<RoutingCatalogSave>(request) {
            Ok(params) => state
                .save_routing_catalog(params)
                .await
                .and_then(serialize_result),
            Err(error) => Err(error),
        },
        "model_routing.terminal.launch" => {
            match decode_params::<vibe_protocol::RoutingTerminalLaunch>(request) {
                Ok(params) => state
                    .launch_routing_terminal(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "model_routing.terminal.status" => {
            match decode_params::<vibe_protocol::RoutingTerminalQuery>(request) {
                Ok(params) => state
                    .routing_terminal_status(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "model_routing.terminal.switch" => {
            match decode_params::<vibe_protocol::RoutingTerminalSwitch>(request) {
                Ok(params) => state
                    .switch_routing_terminal(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "model_routing.claude.attach" => {
            match decode_params::<vibe_protocol::RoutingClaudeAttach>(request) {
                Ok(params) => state
                    .attach_routing_claude(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "model_routing.claude.send" => {
            match decode_params::<vibe_protocol::RoutingClaudeSend>(request) {
                Ok(params) => state
                    .send_routing_claude(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        "model_routing.claude.query" => {
            match decode_params::<vibe_protocol::RoutingClaudeQuery>(request) {
                Ok(params) => state
                    .query_routing_claude(params)
                    .await
                    .and_then(serialize_result),
                Err(error) => Err(error),
            }
        }
        _ => Err(invalid_request("unknown model routing method")),
    };
    match result {
        Ok(value) => success(request, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

impl ServiceState {
    pub(crate) fn routing_catalog(&self) -> Result<RoutingCatalog, ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        RoutingCatalogRepository::new(&database)
            .get()
            .map_err(storage_api_error)
    }

    pub(crate) async fn save_routing_catalog(
        &self,
        request: RoutingCatalogSave,
    ) -> Result<RoutingCatalog, ApiError> {
        if !request.catalog.is_valid() {
            return Err(invalid_request(
                "model routing catalog is invalid or exceeds its limits",
            ));
        }
        if request.catalog.revision != request.expected_revision {
            return Err(invalid_request(
                "model routing catalog revision is inconsistent",
            ));
        }
        // Serialize against candidate edits; no native/network activity and no running snapshot mutation.
        let _gate = self.project_operations.lock().await;
        self.validate_routing_sources(&request.catalog).await?;
        let database = self.database.lock().map_err(|_| internal_error())?;
        RoutingCatalogRepository::new(&database)
            .save(request.expected_revision, request.catalog)
            .map_err(storage_api_error)
    }

    pub(crate) async fn validate_routing_sources(
        &self,
        catalog: &RoutingCatalog,
    ) -> Result<(), ApiError> {
        if !catalog.is_valid() {
            return Err(invalid_request("model routing catalog is invalid"));
        }
        let sources = self.model_config_catalog()?;
        for route in &catalog.routes {
            if !sources.records.iter().any(|r| {
                r.summary.config_id == route.config.config_id
                    && r.summary.revision == route.config.revision
                    && r.summary.tool == route.tool
                    && r.summary.model.as_deref() == Some(route.model.as_str())
            }) {
                return Err(ApiError::new(
                    vibe_protocol::ErrorCode::Conflict,
                    "model routing source changed or was removed",
                    false,
                ));
            }
        }
        if !catalog.routes.is_empty() {
            self.prepare_model_gateway(gateway_spec(catalog), Limits::default())
                .await
                .map_err(|_| {
                    invalid_request(
                        "model routing source configuration is unsupported or unavailable",
                    )
                })?;
        }
        if catalog.routes.iter().any(|r| r.tool == ToolKind::Codex) {
            codex_catalog(catalog)?;
        }
        if catalog.routes.iter().any(|r| r.tool == ToolKind::Claude) {
            claude_catalog(catalog)?;
        }
        Ok(())
    }
}

pub(super) fn gateway_spec(catalog: &RoutingCatalog) -> GatewaySpec {
    GatewaySpec {
        routes: catalog
            .routes
            .iter()
            .map(|r| RouteSpec {
                id: RouteId(r.id.as_u128()),
                config: r.config.clone(),
                tool: r.tool,
                capabilities: Capabilities {
                    tools: r.contract.function_tools,
                    images: false,
                },
            })
            .collect(),
        groups: catalog
            .groups
            .iter()
            .map(|g| Group {
                id: GroupId(g.id.as_u128()),
                members: g.members.iter().map(|id| RouteId(id.as_u128())).collect(),
                fallback: FallbackPolicy {
                    quota: g.fallback.quota,
                    rate_limit: g.fallback.rate_limit,
                    balance: g.fallback.balance,
                    cooldown: std::time::Duration::from_secs(u64::from(
                        g.fallback.cooldown_seconds,
                    )),
                    overload: false,
                    connect_before_send: false,
                },
            })
            .collect(),
        // Per-tool function bindings resolve in the trusted control plane before granting a turn.
        bindings: vec![],
        max_concurrent_turns: 16,
    }
}
pub(super) fn codex_catalog(catalog: &RoutingCatalog) -> Result<CodexRoutingCatalog, ApiError> {
    CodexRoutingCatalog::compile(
        CODEX_ROUTING_VERSION,
        "vk-routing-managed",
        catalog
            .routes
            .iter()
            .filter(|r| r.tool == ToolKind::Codex)
            .map(|r| CodexModelProfile {
                source: CodexCatalogSource {
                    route: r.id.as_u128(),
                    config: r.config.config_id.as_u128(),
                    revision: r.config.revision.get(),
                    model: r.model.clone(),
                },
                client_version: CODEX_ROUTING_VERSION.into(),
                instructions: catalog.codex_instructions.clone(),
                context_window: r.contract.context_window,
                output_truncation_bytes: r.contract.output_truncation_bytes,
                function_tools: r.contract.function_tools,
                images: false,
                parallel_tools: false,
                reasoning_efforts: None,
            })
            .collect(),
    )
    .map_err(|_| invalid_request("Codex routing source contracts are incompatible"))
}
pub(super) fn claude_catalog(catalog: &RoutingCatalog) -> Result<ClaudeRoutingCatalog, ApiError> {
    ClaudeRoutingCatalog::compile(
        catalog
            .routes
            .iter()
            .filter(|r| r.tool == ToolKind::Claude)
            .map(|r| ClaudeModelProfile {
                source: ClaudeCatalogSource {
                    route: r.id.as_u128(),
                    config: r.config.config_id.as_u128(),
                    revision: r.config.revision.get(),
                    model: r.model.clone(),
                },
                client_version: CLAUDE_ROUTING_VERSION.into(),
                instructions: catalog.claude_instructions.clone(),
                function_tools: r.contract.function_tools,
            })
            .collect(),
    )
    .map_err(|_| invalid_request("Claude routing source contracts are incompatible"))
}

#[cfg(test)]
mod tests;
