use super::*;
use serde_json::json;

fn node_value() -> Value {
    json!({"BackendState":"Running", "Self":{"ID":"node1", "DNSName":"mac.tail123.ts.net.","TailscaleIPs":["100.64.1.2"]}})
}

#[test]
fn http_node_requires_a_connected_identity_but_no_dns_or_https_authorization() {
    let mut value = node_value();
    value["Self"].as_object_mut().unwrap().remove("DNSName");
    assert_eq!(
        parse_http_node(&value).unwrap().ipv4.to_string(),
        "100.64.1.2"
    );
    assert!(parse_node(&value).is_err());
    for ip in [
        "127.0.0.1",
        "0.0.0.0",
        "192.168.1.2",
        "8.8.8.8",
        "100.128.0.1",
    ] {
        value["Self"]["TailscaleIPs"] = json!([ip]);
        assert!(parse_http_node(&value).is_err(), "{ip}");
    }
    value = node_value();
    value["Self"]["ID"] = json!("");
    assert_eq!(
        parse_http_node(&value),
        Err(TailscaleHttpsError::InvalidState)
    );
    for state in [
        "Stopped",
        "NeedsLogin",
        "NeedsMachineAuth",
        "Starting",
        "unknown",
    ] {
        value = node_value();
        value["BackendState"] = json!(state);
        assert!(parse_http_node(&value).is_err(), "{state}");
    }
}

#[test]
fn node_identity_requires_connected_cgnat_and_full_valid_dns_name() {
    let mut value = node_value();
    let node = parse_node(&value).unwrap();
    assert_eq!(node.origin(), "https://mac.tail123.ts.net");
    for dns in [
        "evil.example",
        "mac",
        "a.ts.net",
        "a..ts.net",
        "-mac.tail.ts.net",
        "mac.tail.ts.net/",
        "mac.tail.ts.net@evil.com",
    ] {
        value["Self"]["DNSName"] = json!(dns);
        assert!(parse_node(&value).is_err(), "{dns}");
    }
    value = node_value();
    value["BackendState"] = json!("Stopped");
    assert_eq!(parse_node(&value), Err(TailscaleHttpsError::Disconnected));
    value = node_value();
    value["Self"]["TailscaleIPs"] = json!(["192.168.1.2"]);
    assert!(parse_node(&value).is_err());
}

#[test]
fn node_connection_errors_do_not_treat_cached_identity_as_a_live_connection() {
    for (state, expected) in [
        ("Stopped", TailscaleHttpsError::Disconnected),
        ("NeedsLogin", TailscaleHttpsError::LoginRequired),
        (
            "NeedsMachineAuth",
            TailscaleHttpsError::DeviceApprovalRequired,
        ),
        ("Starting", TailscaleHttpsError::Unavailable),
        ("unknown", TailscaleHttpsError::InvalidState),
    ] {
        let mut value = node_value();
        value["BackendState"] = json!(state);
        assert_eq!(parse_node(&value), Err(expected));
        value["Self"] = Value::Null;
        assert_eq!(parse_node(&value), Err(expected));
    }
}

#[test]
fn authorization_links_reject_foreign_domains_credentials_and_fragments() {
    let good = "https://login.tailscale.com/f/serve?node=abc";
    assert!(valid_tailscale_authorization_url(good));
    assert_eq!(
        authorization_url(format!("Enable at:\n{good}\n").as_bytes()).as_deref(),
        Some(good)
    );
    for value in [
        "http://login.tailscale.com/f/serve",
        "https://evil.com/f/serve",
        "https://login.tailscale.com.evil.com/f/x",
        "https://user@login.tailscale.com/f/x",
        "https://login.tailscale.com:8443/f/x",
        "https://login.tailscale.com/f/x#y",
        "https://login.tailscale.com/admin",
    ] {
        assert!(!valid_tailscale_authorization_url(value), "{value}");
    }
}

fn foreground() -> Value {
    json!({"Foreground":{"session1":{
        "TCP":{"443":{"HTTPS":true}},
        "Web":{"mac.tail123.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:42834"}}}}
    }}})
}

#[test]
fn exact_foreground_route_rejects_other_owners_funnel_and_modified_handlers() {
    let node = parse_node(&node_value()).unwrap();
    assert!(!port_claimed(&json!({})).unwrap());
    assert!(port_claimed(&foreground()).unwrap());
    assert!(exact_foreground(&foreground(), &node, 42834).unwrap());
    assert!(exact_foreground(&foreground(), &node, 42835).is_err());
    for extra in [
        json!({"TCP":{"443":{"HTTPS":true}}}),
        json!({"AllowFunnel":{"mac.tail123.ts.net:443":true}}),
    ] {
        let mut value = foreground();
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(exact_foreground(&value, &node, 42834).is_err());
    }
    let mut duplicate = foreground();
    duplicate["Foreground"]["session2"] = duplicate["Foreground"]["session1"].clone();
    assert!(exact_foreground(&duplicate, &node, 42834).is_err());
    let mut changed = foreground();
    changed["Foreground"]["session1"]["AllowFunnel"] = json!({"mac.tail123.ts.net:443":true});
    assert!(exact_foreground(&changed, &node, 42834).is_err());
    assert!(port_claimed(&json!({"Foreground":[]})).is_err());
    assert!(port_claimed(&json!({"TCP":"unknown"})).is_err());
    let other = json!({"TCP":{"8443":{"HTTPS":true}},"Web":{"other.tail.ts.net:8443":{}}});
    assert!(!port_claimed(&other).unwrap());
}

#[cfg(target_os = "macos")]
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn trusted_tls_probe_rejects_unknown_ca_wrong_host_body_and_redirects() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let directory = tempfile::tempdir().unwrap();
    let cert = directory.path().join("cert.pem");
    let key = directory.path().join("key.pem");
    let bundle = directory.path().join("identity.p12");
    let config = directory.path().join("openssl.cnf");
    std::fs::write(&config, "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n[dn]\nCN=mac.tail123.ts.net\n[ext]\nsubjectAltName=DNS:mac.tail123.ts.net\nbasicConstraints=critical,CA:TRUE\nextendedKeyUsage=serverAuth\n").unwrap();
    let output = std::process::Command::new("/usr/bin/openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-config",
        ])
        .arg(&config)
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "test TLS certificate generation failed"
    );
    let output = std::process::Command::new("/usr/bin/openssl")
        .args(["pkcs12", "-export", "-passout", "pass:test-only", "-inkey"])
        .arg(&key)
        .arg("-in")
        .arg(&cert)
        .arg("-out")
        .arg(&bundle)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "test TLS identity generation failed"
    );
    let identity =
        native_tls::Identity::from_pkcs12(&std::fs::read(&bundle).unwrap(), "test-only").unwrap();
    let acceptor =
        tokio_native_tls::TlsAcceptor::from(native_tls::TlsAcceptor::new(identity).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Ok(mut stream) = acceptor.accept(stream).await else {
                continue;
            };
            let mut request = [0; 4096];
            let Ok(count) = stream.read(&mut request).await else {
                continue;
            };
            let request = String::from_utf8_lossy(&request[..count]);
            let response = if request.starts_with("GET /redirect ") {
                "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
            } else {
                let body = if request.starts_with("GET /large ") {
                    "x".repeat(129)
                } else {
                    "nonce".to_owned()
                };
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    let root = reqwest::Certificate::from_pem(&std::fs::read(cert).unwrap()).unwrap();
    let client = |host: &str, trusted: bool| {
        let builder = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(3))
            .resolve(host, address);
        if trusted {
            builder.add_root_certificate(root.clone())
        } else {
            builder
        }
        .build()
        .unwrap()
    };
    let host = "mac.tail123.ts.net";
    let url = format!("https://{host}:{}", address.port());
    assert_eq!(
        verify_response(client(host, true), &format!("{url}/ok"), "nonce").await,
        Ok(())
    );
    assert_eq!(
        verify_response(client(host, false), &format!("{url}/ok"), "nonce").await,
        Err(TailscaleHttpsError::TlsVerification)
    );
    assert_eq!(
        verify_response(client(host, true), &format!("{url}/ok"), "wrong-nonce").await,
        Err(TailscaleHttpsError::TlsVerification)
    );
    for path in ["redirect", "large"] {
        assert_eq!(
            verify_response(client(host, true), &format!("{url}/{path}"), "nonce").await,
            Err(TailscaleHttpsError::TlsVerification)
        );
    }
    let wrong = "other.tail123.ts.net";
    assert_eq!(
        verify_response(
            client(wrong, true),
            &format!("https://{wrong}:{}/ok", address.port()),
            "nonce"
        )
        .await,
        Err(TailscaleHttpsError::TlsVerification)
    );
    server.abort();
    let _ = server.await;
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn cli_installed_after_service_start_is_discovered_without_restarting() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    let directory = tempfile::tempdir().unwrap();
    let installed_cli = directory.path().join("installed-tailscale");
    std::fs::write(
        &installed_cli,
        format!("#!/bin/sh\nprintf '%s' '{}'\n", node_value()),
    )
    .unwrap();
    std::fs::set_permissions(&installed_cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let installed = Arc::new(AtomicBool::new(false));
    let available = Arc::clone(&installed);
    let missing = directory.path().join("missing-tailscale");
    let platform =
        SystemTailscaleHttps::with_cli_resolver(PathBuf::from("unused-worker"), move || {
            if available.load(Ordering::SeqCst) {
                installed_cli.clone()
            } else {
                missing.clone()
            }
        });
    assert_eq!(platform.node().await, Err(TailscaleHttpsError::Unavailable));
    installed.store(true, Ordering::SeqCst);
    assert_eq!(
        platform.node().await.unwrap(),
        parse_node(&node_value()).unwrap()
    );
    assert_eq!(
        platform.http_node().await.unwrap(),
        parse_http_node(&node_value()).unwrap()
    );
    assert_eq!(platform.config().await.unwrap(), node_value());
}
