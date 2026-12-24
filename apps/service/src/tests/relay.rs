//! ADR0385 relay RPCs: validation happens before any Cloudflare request or credential write.
use super::*;
use vibe_protocol::{
    AccessRelayConfigureRequest, AccessRelayDeployRequest, AccessRelayState, OperationId,
};

async fn server() -> (tempfile::TempDir, ServiceServer) {
    let (directory, transport, config) = isolated_transport_and_config();
    let server = ServiceServer::bind(Arc::new(transport), &config)
        .await
        .expect("bind");
    (directory, server)
}

#[tokio::test]
async fn relay_status_is_off_until_deployed_and_cannot_be_enabled_without_a_host() {
    let (_directory, server) = server().await;
    let state = &server.state;
    let status = state.access_status().await.expect("status");
    let relay = status.relay.expect("relay status reported");
    assert!(!relay.enabled);
    assert_eq!(relay.state, AccessRelayState::Off);
    assert!(relay.url.is_none());
    assert!(!relay.has_api_token);
    let refused = state
        .configure_relay(AccessRelayConfigureRequest {
            operation_id: OperationId::new(),
            expected_revision: status.revision,
            enabled: true,
        })
        .await
        .expect_err("not deployed");
    assert!(
        refused.message.contains("尚未部署") || refused.message.contains("not deployed"),
        "{}",
        refused.message
    );
    assert!(!state.access_status().await.unwrap().relay.unwrap().enabled);
}

#[tokio::test]
async fn relay_deploy_validates_token_and_domain_before_contacting_cloudflare() {
    let (_directory, server) = server().await;
    let state = &server.state;
    let deploy = |api_token: Option<&str>, custom_domain: Option<&str>| AccessRelayDeployRequest {
        operation_id: OperationId::new(),
        api_token: api_token.map(str::to_owned),
        custom_domain: custom_domain.map(str::to_owned),
        reset_identity: false,
    };
    // No stored token and none provided.
    let missing = state
        .deploy_relay(deploy(None, None))
        .await
        .expect_err("token required");
    assert!(missing.message.contains("API Token"), "{}", missing.message);
    let spaced = state
        .deploy_relay(deploy(Some("has space"), None))
        .await
        .expect_err("invalid token");
    assert!(!spaced.retryable);
    let domain = state
        .deploy_relay(deploy(Some("token"), Some("demo.example.workers.dev")))
        .await
        .expect_err("workers.dev is not a custom domain");
    assert!(
        domain.message.contains("域名") || domain.message.contains("domain"),
        "{}",
        domain.message
    );
    // Nothing was enabled or stored by the refused requests.
    let relay = state.access_status().await.unwrap().relay.unwrap();
    assert!(!relay.enabled);
    assert!(!relay.has_api_token);
}

#[test]
fn deploy_requests_never_print_the_api_token() {
    let request = AccessRelayDeployRequest {
        operation_id: OperationId::new(),
        api_token: Some("cf-secret-token".into()),
        custom_domain: None,
        reset_identity: false,
    };
    assert!(!format!("{request:?}").contains("cf-secret-token"));
}
