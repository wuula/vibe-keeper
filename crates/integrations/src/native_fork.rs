//! Keyless native fork arguments. Saved credentials stay in a private child environment.
use crate::GatewayConnection;
use zeroize::Zeroize;

pub struct NativeConfigResume {
    pub arguments: Vec<String>,
    pub environment: Vec<(String, String)>,
}
impl std::fmt::Debug for NativeConfigResume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeConfigResume([REDACTED])")
    }
}
impl Drop for NativeConfigResume {
    fn drop(&mut self) {
        for (_, value) in &mut self.environment {
            value.zeroize();
        }
    }
}

/// Creates a new native fork in the source Home with one private saved connection.
/// # Errors
/// Rejects invalid source provider identities or an empty source UUID.
pub fn codex_fork_with_config(
    _version: &str,
    session: uuid::Uuid,
    original: &[u8],
    connection: &GatewayConnection,
) -> Result<NativeConfigResume, crate::GatewayConfigError> {
    if session.is_nil() {
        return Err(crate::GatewayConfigError::Unsupported);
    }
    let mut result = NativeConfigResume {
        arguments: Vec::new(),
        environment: Vec::new(),
    };
    codex_connection_overrides(original, connection, &mut result)?;
    result
        .arguments
        .extend(["fork".into(), session.to_string()]);
    Ok(result)
}

fn codex_connection_overrides(
    original: &[u8],
    connection: &GatewayConnection,
    result: &mut NativeConfigResume,
) -> Result<(), crate::GatewayConfigError> {
    use crate::GatewayConfigError::Unsupported;
    let first = original.split(|b| *b == b'\n').next().ok_or(Unsupported)?;
    let record: serde_json::Value = serde_json::from_slice(first).map_err(|_| Unsupported)?;
    let provider = record["payload"]["model_provider"]
        .as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 160
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .ok_or(Unsupported)?;
    let mut table = toml_edit::InlineTable::new();
    table.insert("name", "Selected conversation configuration".into());
    table.insert("base_url", connection.base_url().as_str().into());
    table.insert("wire_api", "responses".into());
    table.insert("env_key", "VIBE_CURRENT_CONFIG_API_KEY".into());
    table.insert("requires_openai_auth", false.into());
    result.arguments.extend([
        "-c".into(),
        format!("model={}", serde_json::json!(connection.model())),
        "-c".into(),
        format!("model_provider={}", serde_json::json!(provider)),
        "-c".into(),
        format!("model_providers.{provider}={table}"),
    ]);
    result.environment.push((
        "VIBE_CURRENT_CONFIG_API_KEY".into(),
        connection.api_key().into(),
    ));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::ToolKind;
    #[test]
    fn fork_connection_is_private_accepts_any_version_and_keeps_native_provider() {
        let key = "private-fork-target-key";
        let raw = format!(
            "model='selected-model'\nmodel_provider='target'\n[model_providers.target]\nbase_url='https://target.test/v1'\nwire_api='responses'\nexperimental_bearer_token='{key}'\n"
        );
        let connection = crate::gateway_connection(ToolKind::Codex, &raw).unwrap();
        let id = uuid::Uuid::new_v4();
        let source = br#"{"type":"session_meta","payload":{"model_provider":"original"}}"#;
        for version in [
            "0.166.0",
            "0.167.0",
            "",
            "0.165.0",
            "0.167.1",
            "0.999.0",
            "0.168.0-beta",
        ] {
            let fork = codex_fork_with_config(version, id, source, &connection).unwrap();
            assert_eq!(
                &fork.arguments[fork.arguments.len() - 2..],
                &["fork".to_owned(), id.to_string()]
            );
            assert!(
                fork.arguments
                    .iter()
                    .any(|a| a == "model_provider=\"original\"")
            );
            assert!(
                fork.arguments
                    .iter()
                    .any(|a| a.contains("https://target.test/v1"))
            );
            assert!(!fork.arguments.join(" ").contains(key));
            assert!(!format!("{fork:?}").contains(key));
            assert_eq!(
                fork.environment,
                [("VIBE_CURRENT_CONFIG_API_KEY".to_owned(), key.to_owned())]
            );
        }
        for source in [
            b"{}".as_slice(),
            br#"{"payload":{"model_provider":"bad.dot"}}"#,
        ] {
            assert!(codex_fork_with_config("0.167.0", id, source, &connection).is_err());
        }
        assert!(codex_fork_with_config("0.167.0", uuid::Uuid::nil(), source, &connection).is_err());
        // Current-conversation resume retains its separate, previously verified version gate.
    }
}
