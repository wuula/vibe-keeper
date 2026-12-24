use super::{
    AccessConfigureResult, ApiError, ErrorCode, RemoteAccessRepository, ServiceState,
    decode_receipt, internal_error, platform_api_error, storage_api_error,
};

pub(super) fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "remote listener unavailable; check the selected network interface",
        true,
    )
}
impl ServiceState {
    pub(super) async fn configure_tailscale(
        &self,
        request: vibe_protocol::AccessTailscaleConfigureRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "access.tailscale.configure",
            "remote_access",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let outcome = async {
            {
                let database = self.database.lock().map_err(|_| internal_error())?;
                let repository = RemoteAccessRepository::new(&database);
                let mode = match request.mode {
                    Some(mode) => mode,
                    None if request.enabled => vibe_protocol::AccessTailscaleMode::Https,
                    None => repository.tailscale_mode().map_err(storage_api_error)?,
                };
                repository
                    .update_tailscale(request.expected_revision, request.enabled, mode)
                    .map_err(storage_api_error)?;
            }
            self.refresh_tailscale_route()
                .await
                .map_err(|_| unavailable())?;
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(request.operation_id, outcome)
    }

    pub(super) async fn configure_external(
        &self,
        request: vibe_protocol::AccessExternalConfigureRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "access.external.configure",
            "remote_access",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let outcome = async {
            let origin = normalize_external_origin(request.origin.as_deref())?;
            let (previous_origin, previous_confirmed, updated) = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                let repository = RemoteAccessRepository::new(&database);
                let previous_origin = repository.external_origin().map_err(storage_api_error)?;
                let previous_confirmed = repository
                    .external_https_confirmed()
                    .map_err(storage_api_error)?;
                // Saving through this RPC is the explicit intent that activates an HTTPS origin.
                let updated = repository
                    .update_external_origin(request.expected_revision, origin.as_deref(), true)
                    .map_err(storage_api_error)?;
                (previous_origin, previous_confirmed, updated)
            };
            if self.refresh_remote_routes().await.is_err() {
                {
                    let database = self.database.lock().map_err(|_| internal_error())?;
                    RemoteAccessRepository::new(&database)
                        .update_external_origin(
                            updated.revision,
                            previous_origin.as_deref(),
                            previous_confirmed,
                        )
                        .map_err(storage_api_error)?
                };
                let _ = self.refresh_remote_routes().await;
                return Err(unavailable());
            }
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(request.operation_id, outcome)
    }

    pub(super) async fn configure_lan(
        &self,
        request: vibe_protocol::AccessLanConfigureRequest,
    ) -> Result<AccessConfigureResult, ApiError> {
        let _operation = self.remote_operations.lock().await;
        if let Some(result) = self.begin_or_replay(
            "access.lan.configure",
            "remote_access",
            None,
            request.operation_id,
            &request,
        )? {
            return decode_receipt(result);
        }
        let outcome = async {
            let ip = request
                .address
                .parse::<std::net::Ipv4Addr>()
                .map_err(|_| unavailable())?;
            if !ip.is_private()
                || !vibe_platform::local_network_addresses()
                    .map_err(platform_api_error)?
                    .contains(&ip)
            {
                return Err(unavailable());
            }
            let current = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                RemoteAccessRepository::new(&database)
                    .get()
                    .map_err(storage_api_error)?
            };
            if self.bind_remote_listener(request.port, ip).await.is_err() {
                let _ = self.refresh_remote_routes().await;
                return Err(unavailable());
            }
            let port = self
                .remote
                .lock()
                .await
                .address
                .ok_or_else(internal_error)?
                .port();
            let saved = {
                let database = self.database.lock().map_err(|_| internal_error())?;
                RemoteAccessRepository::new(&database).update_lan(current.revision, port, ip)
            };
            if let Err(error) = saved {
                let _ = self.refresh_remote_routes().await;
                return Err(storage_api_error(error));
            }
            Ok(AccessConfigureResult {
                status: self.access_status().await?,
            })
        }
        .await;
        self.finish_conversation_action(request.operation_id, outcome)
    }
}

pub(super) fn normalize_external_origin(input: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(input) = input.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if input.len() > 512 {
        return Err(invalid_origin());
    }
    let parsed = url::Url::parse(input).map_err(|_| invalid_origin())?;
    // ADR0385: HTTPS is terminated by the user's own server; the Service upstream stays HTTP.
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.host(), Some(url::Host::Domain(domain)) if domain.contains('.'))
    {
        return Err(invalid_origin());
    }
    Ok(Some(parsed.origin().ascii_serialization()))
}

fn invalid_origin() -> ApiError {
    ApiError::new(
        ErrorCode::InvalidRequest,
        "external entry requires an HTTP or HTTPS domain origin",
        false,
    )
}

#[cfg(test)]
mod external_tests {
    use super::normalize_external_origin;

    #[test]
    fn accepts_only_root_http_or_https_domain_origins() {
        assert_eq!(
            normalize_external_origin(Some(" http://vibe.example.com:80/ ")).unwrap(),
            Some("http://vibe.example.com".to_owned())
        );
        assert_eq!(
            normalize_external_origin(Some("https://vibe.example.com:443/")).unwrap(),
            Some("https://vibe.example.com".to_owned())
        );
        assert_eq!(
            normalize_external_origin(Some("https://vibe.example.com:8443")).unwrap(),
            Some("https://vibe.example.com:8443".to_owned())
        );
        for input in [
            "ftp://vibe.example.com",
            "wss://vibe.example.com",
            "https://user@vibe.example.com",
            "https://vibe.example.com/path",
            "https://vibe.example.com/?x=1",
            "https://127.0.0.1",
        ] {
            assert!(normalize_external_origin(Some(input)).is_err(), "{input}");
        }
        assert_eq!(normalize_external_origin(Some(" ")).unwrap(), None);
    }
}
