use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

async fn server(status: u16, extra: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut data = Vec::new();
        while !data.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).await.unwrap();
            data.push(byte[0]);
            assert!(data.len() < 8192);
        }
        stream
            .write_all(
                format!("HTTP/1.1 {status} Test\r\nContent-Length: 100000000\r\n{extra}\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        // No body: a reachability check must finish as soon as headers arrive.
        String::from_utf8(data).unwrap()
    });
    (url, task)
}

#[tokio::test]
async fn headers_only_probe_treats_http_errors_as_reachable_and_never_sends_credentials() {
    for status in [200, 401, 403, 503] {
        let (url, task) = server(status, "").await;
        let result = probe(
            safe_url(&url, false).unwrap(),
            &DiagnosticNetwork::Direct {},
            LOCAL_EXCEPTIONS,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert_eq!(
            (result.0, result.1, result.3),
            (ConnectionDiagnosticState::Reachable, Some(status), false)
        );
        let request = task.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("get / http/1.1"));
        for forbidden in ["authorization:", "x-api-key:", "cookie:"] {
            assert!(!request.contains(forbidden));
        }
    }
}

#[tokio::test]
async fn redirects_are_reported_without_following() {
    let (url, task) = server(302, "Location: http://127.0.0.1:1/should-not-follow\r\n").await;
    let result = probe(
        safe_url(&url, false).unwrap(),
        &DiagnosticNetwork::Direct {},
        "",
        Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(result.1, Some(302));
    task.await.unwrap();
}

#[tokio::test]
async fn explicit_proxy_is_used_only_for_non_excluded_destinations() {
    let (url, task) = server(200, "").await;
    let result = probe(
        safe_url("http://diagnostic.invalid/v1", false).unwrap(),
        &DiagnosticNetwork::Proxy { url },
        LOCAL_EXCEPTIONS,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert!(result.3);
    assert!(
        task.await
            .unwrap()
            .starts_with("GET http://diagnostic.invalid/v1 HTTP/1.1")
    );
    let (url, task) = server(200, "").await;
    let result = probe(
        safe_url(&url, false).unwrap(),
        &DiagnosticNetwork::Proxy {
            url: "http://127.0.0.1:1".into(),
        },
        LOCAL_EXCEPTIONS,
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(
        (result.0, result.3),
        (ConnectionDiagnosticState::Reachable, false)
    );
    task.await.unwrap();
    let proxy = safe_url("http://127.0.0.1:7897", true).unwrap();
    for host in [
        "localhost",
        "127.0.0.2",
        "192.168.2.3",
        "10.4.5.6",
        "172.16.4.2",
        "[::1]",
        "[fd00::1234]",
        "example.local",
    ] {
        assert!(
            bypasses(
                &safe_url(&format!("http://{host}"), false).unwrap(),
                &proxy,
                LOCAL_EXCEPTIONS
            ),
            "{host}"
        );
    }
    assert!(bypasses(
        &safe_url("https://sub.example.test", false).unwrap(),
        &proxy,
        &format!("{LOCAL_EXCEPTIONS},.example.test")
    ));
}

#[tokio::test]
async fn timeout_and_refused_connection_are_classified_without_endpoint_details() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = safe_url(&format!("http://{}", listener.local_addr().unwrap()), false).unwrap();
    let result = probe(
        url.clone(),
        &DiagnosticNetwork::Direct {},
        "",
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert_eq!(result.0, ConnectionDiagnosticState::Timeout);
    drop(listener);
    let result = probe(
        url,
        &DiagnosticNetwork::Direct {},
        "",
        // Windows retries a refused connection for about two seconds.
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(result.0, ConnectionDiagnosticState::ConnectionFailed);
}

#[test]
fn diagnostic_urls_reject_credentials_and_non_http_destinations() {
    for raw in [
        "file:///tmp/a",
        "http://user:secret@host",
        "https://host/?token=secret",
        "https://host/#secret",
        "https://host\n",
        " https://host",
        "http://",
    ] {
        let error = safe_url(raw, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(!error.message.contains("secret"));
    }
    assert!(safe_url("http://localhost/proxy", true).is_err());
}
