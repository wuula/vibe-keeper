use std::sync::{Arc, Mutex};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};

use super::*;

#[derive(Default)]
struct Mock {
    calls: Vec<(String, String, String)>,
    migrated: bool,
}

async fn handle(
    State(mock): State<Arc<Mutex<Mock>>>,
    method: Method,
    uri: Uri,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let ok = |result: Value| {
        Json(json!({ "success": true, "errors": [], "result": result })).into_response()
    };
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer good-token") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "success": false, "errors": [{ "code": 10000 }] })),
        )
            .into_response();
    }
    let path = uri.path().to_owned();
    let mut mock = mock.lock().unwrap();
    mock.calls.push((
        method.to_string(),
        uri.to_string(),
        String::from_utf8_lossy(&body).into_owned(),
    ));
    match (method.as_str(), path.as_str()) {
        ("GET", "/accounts") => ok(json!([{ "id": "acc123", "name": "Demo" }])),
        ("GET", "/accounts/acc123/workers/subdomain") => ok(json!({ "subdomain": "demo" })),
        ("GET", "/accounts/acc123/workers/scripts") => ok(if mock.migrated {
            json!([{ "id": WORKER_NAME, "migration_tag": "v1" }])
        } else {
            json!([])
        }),
        ("PUT", "/accounts/acc123/workers/scripts/vibe-keeper-relay") => {
            mock.migrated = true;
            ok(json!({ "id": WORKER_NAME }))
        }
        ("POST", "/accounts/acc123/workers/scripts/vibe-keeper-relay/subdomain") => ok(json!({})),
        ("GET", "/zones") => ok(
            if query.get("name").map(String::as_str) == Some("example.com") {
                json!([{ "id": "zone1" }])
            } else {
                json!([])
            },
        ),
        ("PUT", "/accounts/acc123/workers/domains") => ok(json!({ "id": "domain1" })),
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({ "success": false, "errors": [{ "code": 7003 }] })),
        )
            .into_response(),
    }
}

async fn mock() -> (String, Arc<Mutex<Mock>>) {
    let state = Arc::new(Mutex::new(Mock::default()));
    let router = Router::new()
        .fallback(any(handle))
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    (format!("http://{address}"), state)
}

fn client(base: &str, token: &str) -> Cloudflare {
    Cloudflare::with_base(base.to_owned(), Zeroizing::new(token.to_owned()), false).unwrap()
}

#[tokio::test]
async fn workers_dev_deploy_creates_the_durable_object_once_and_enables_the_route() {
    let (base, state) = mock().await;
    let deployed = client(&base, "good-token")
        .deploy("desk-secret", None)
        .await
        .unwrap();
    assert_eq!(
        deployed,
        Deployed {
            account_id: "acc123".into(),
            host: "vibe-keeper-relay.demo.workers.dev".into()
        }
    );
    let upload = |state: &Mock| {
        state
            .calls
            .iter()
            .rev()
            .find(|(method, path, _)| {
                method == "PUT" && path.ends_with("/scripts/vibe-keeper-relay")
            })
            .map(|(_, _, body)| body.clone())
            .unwrap()
    };
    let first = upload(&state.lock().unwrap());
    assert!(first.contains("new_sqlite_classes"));
    assert!(first.contains(r#""name":"DESKTOP_TOKEN","text":"desk-secret""#));
    assert!(first.contains("export class Relay"));
    assert!(
        state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(m, p, b)| m == "POST"
                && p.ends_with("/subdomain")
                && b.contains(r#""enabled":true"#))
    );
    client(&base, "good-token")
        .deploy("rotated", None)
        .await
        .unwrap();
    let second = upload(&state.lock().unwrap());
    assert!(
        !second.contains("new_sqlite_classes"),
        "the migration runs only once"
    );
    assert!(second.contains(r#""text":"rotated""#));
}

#[tokio::test]
async fn custom_domain_deploy_finds_the_parent_zone_and_skips_workers_dev() {
    let (base, state) = mock().await;
    let deployed = client(&base, "good-token")
        .deploy("t", Some("relay.example.com"))
        .await
        .unwrap();
    assert_eq!(deployed.host, "relay.example.com");
    let calls = state.lock().unwrap().calls.clone();
    assert!(
        !calls
            .iter()
            .any(|(_, path, _)| path.contains("/workers/subdomain"))
    );
    assert!(calls.iter().any(|(m, p, b)| m == "PUT"
        && p.ends_with("/workers/domains")
        && b.contains(r#""zone_id":"zone1""#)
        && b.contains(r#""hostname":"relay.example.com""#)));
    assert_eq!(
        client(&base, "good-token")
            .deploy("t", Some("relay.unknown.test"))
            .await,
        Err(DeployError::ZoneNotFound)
    );
}

#[tokio::test]
async fn rejected_tokens_and_unreachable_api_are_classified() {
    let (base, _) = mock().await;
    assert_eq!(
        client(&base, "bad").deploy("t", None).await,
        Err(DeployError::InvalidToken)
    );
    assert_eq!(
        client("http://127.0.0.1:9", "good-token")
            .deploy("t", None)
            .await,
        Err(DeployError::Unreachable)
    );
}

#[test]
fn custom_domains_must_be_full_lowercase_names_outside_workers_dev() {
    for valid in ["relay.example.com", "a-b.example.co.uk"] {
        assert!(valid_custom_domain(valid), "{valid}");
    }
    for invalid in [
        "example",
        "Relay.example.com",
        "-a.example.com",
        "a..b.com",
        "x.demo.workers.dev",
        "a.com/path",
        "",
    ] {
        assert!(!valid_custom_domain(invalid), "{invalid}");
    }
}
