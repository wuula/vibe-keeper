use super::{GatewayError, GatewaySpec, PreparedGateway, ResolvedRoute};
use crate::{ServiceServer, ServiceState};
use vibe_integrations::{GatewayApi, gateway_connection};
use vibe_model_router::{ApiSupport, Catalog, ConfigRef, Route};
use zeroize::Zeroizing;

impl ServiceServer {
    /// Resolves private saved configurations without changing the current Service runtime.
    /// The returned component only listens when explicitly started by trusted composition code.
    ///
    /// # Errors
    /// Rejects stale/missing/unsafe configurations, unsupported native behavior or invalid policy.
    pub async fn prepare_model_gateway(
        &self,
        spec: GatewaySpec,
        limits: super::Limits,
    ) -> Result<PreparedGateway, GatewayError> {
        self.state.prepare_model_gateway(spec, limits).await
    }
}

impl ServiceState {
    pub(super) async fn prepare_model_gateway(
        &self,
        spec: GatewaySpec,
        limits: super::Limits,
    ) -> Result<PreparedGateway, GatewayError> {
        limits.validate()?;
        if spec.routes.is_empty() || spec.routes.len() > vibe_model_router::MAX_ROUTES {
            return Err(GatewayError::InvalidSnapshot);
        }
        let source_catalog = self
            .model_config_catalog()
            .map_err(|_| GatewayError::ConfigurationUnavailable)?;
        let records: Vec<_> = spec
            .routes
            .iter()
            .map(|route| {
                let record = source_catalog
                    .records
                    .iter()
                    .find(|record| record.summary.config_id == route.config.config_id)
                    .cloned()
                    .ok_or(GatewayError::ConfigurationUnavailable)?;
                if record.summary.revision != route.config.revision
                    || record.summary.tool != route.tool
                {
                    return Err(GatewayError::ConfigurationChanged);
                }
                Ok(record)
            })
            .collect::<Result<_, _>>()?;
        let files = self.model_config_files.clone();
        let selected = spec.routes.clone();
        let captured = records.clone();
        let resolved = tokio::task::spawn_blocking(move || {
            selected
                .iter()
                .zip(&captured)
                .map(|(spec, record)| {
                    let raw = Zeroizing::new(
                        files
                            .read(record.content_id)
                            .map_err(|_| GatewayError::ConfigurationUnavailable)?,
                    );
                    let connection = gateway_connection(spec.tool, &raw)
                        .map_err(|_| GatewayError::UnsupportedConfiguration)?;
                    if record.summary.model.as_deref() != Some(connection.model()) {
                        return Err(GatewayError::ConfigurationChanged);
                    }
                    let api = connection.api();
                    Ok(ResolvedRoute {
                        route: Route {
                            id: spec.id,
                            config: ConfigRef {
                                id: record.summary.config_id.as_u128(),
                                revision: record.summary.revision.get(),
                            },
                            model: connection.model().to_owned(),
                            apis: ApiSupport {
                                responses: api == GatewayApi::Responses,
                                messages: api == GatewayApi::Messages,
                            },
                            capabilities: spec.capabilities,
                        },
                        connection,
                    })
                })
                .collect::<Result<Vec<_>, GatewayError>>()
        })
        .await
        .map_err(|_| GatewayError::Unavailable)??;
        // No database or project-operation lock spans private disk reads/parsing.
        let current = self
            .model_config_catalog()
            .map_err(|_| GatewayError::ConfigurationChanged)?;
        for old in &records {
            if current
                .records
                .iter()
                .find(|record| record.summary.config_id == old.summary.config_id)
                != Some(old)
            {
                return Err(GatewayError::ConfigurationChanged);
            }
        }
        let catalog = Catalog {
            routes: resolved.iter().map(|route| route.route.clone()).collect(),
            groups: spec.groups,
            bindings: spec.bindings,
            max_concurrent_turns: spec.max_concurrent_turns,
        };
        PreparedGateway::new(catalog, resolved, limits)
    }
}
