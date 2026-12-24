//! Conservative admission before a managed launch; never installs shared hooks or copies auth.
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Creates per-runtime flags and grants trust only to the exact owned command definitions.
/// # Errors
/// Rejects unreadable or explicitly disabled Hook configuration; never edits the shared Home.
pub fn owned_codex_hook_flags(
    home: &Path,
    helper: &Path,
    context: &Path,
) -> Result<Vec<String>, &'static str> {
    use sha2::{Digest, Sha256};
    let config = home.join("config.toml");
    let document = if config.exists() {
        let metadata =
            std::fs::symlink_metadata(&config).map_err(|_| "post_prompt_config_unavailable")?;
        if crate::is_unsafe_link(&metadata) || !metadata.is_file() || metadata.len() > 1024 * 1024 {
            return Err("post_prompt_config_unavailable");
        }
        std::fs::read_to_string(config)
            .map_err(|_| "post_prompt_config_unavailable")?
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| "post_prompt_config_unavailable")?
    } else {
        toml_edit::DocumentMut::new()
    };
    if document
        .get("features")
        .and_then(|v| v.get("hooks"))
        .and_then(toml_edit::Item::as_bool)
        == Some(false)
    {
        return Err("post_prompt_hooks_disabled");
    }
    let quote =
        |value: &str| serde_json::to_string(value).map_err(|_| "post_prompt_config_unavailable");
    let shell_quote = |value: &Path| -> Result<String, &'static str> {
        let text = value
            .to_str()
            .filter(|s| !s.chars().any(char::is_control))
            .ok_or("post_prompt_helper_unavailable")?;
        Ok(format!("'{}'", text.replace('\'', "'\\''")))
    };
    let command = format!(
        "{} {} {}",
        shell_quote(helper)?,
        vibe_platform::CODEX_OBSERVE_ARGUMENT,
        shell_quote(context)?
    );
    // Only UserPromptSubmit is consumed by the recent-observation projection.
    // Provenance and failed-turn guards use independently verified native RPCs;
    // adding hooks to /new or completion would start unused synchronous helpers.
    let key = "/<session-flags>/config.toml:user_prompt_submit:0:0";
    if document
        .get("hooks")
        .and_then(|v| v.get("state"))
        .and_then(|v| v.get(key))
        .and_then(|v| v.get("enabled"))
        .and_then(toml_edit::Item::as_bool)
        == Some(false)
    {
        return Err("post_prompt_owned_hook_disabled");
    }
    let command = format!("{command} UserPromptSubmit");
    let normalized = serde_json::json!({"event_name": "user_prompt_submit",
        "hooks": [{"type":"command", "command": command, "timeout":2, "async":false}]});
    let digest = format!(
        "sha256:{:x}",
        Sha256::digest(
            serde_json::to_vec(&normalized).map_err(|_| "post_prompt_config_unavailable")?
        )
    );
    let flags = vec![
        "-c".to_owned(),
        format!(
            "hooks.UserPromptSubmit=[{{hooks=[{{type=\"command\",command={},timeout=2}}]}}]",
            quote(&command)?
        ),
        "-c".to_owned(),
        format!(
            "hooks.state={{{}={{trusted_hash={}}}}}",
            quote(key)?,
            quote(&digest)?
        ),
    ];
    Ok(flags)
}

pub struct OwnedCodexOriginPage {
    pub native_ids: Vec<uuid::Uuid>,
    pub next_cursor: Option<String>,
}

/// Reads one bounded page of loaded main-session provenance, never a TUI selection.
/// # Errors
/// Refuses malformed/cyclic cursors, duplicate IDs or incompatible metadata; no mutation/resume.
pub async fn owned_codex_origin_page(
    client: &crate::LiveCodex,
    cursor: Option<&str>,
) -> Result<OwnedCodexOriginPage, crate::LiveCodexError> {
    use crate::LiveCodexError as Error;
    use serde_json::{Value, json};
    let page = client
        .call("thread/loaded/list", json!({"limit":32,"cursor":cursor}))
        .await?;
    let data = page["data"]
        .as_array()
        .filter(|data| data.len() <= 32)
        .ok_or(Error::Incompatible)?;
    let mut seen = std::collections::HashSet::new();
    let mut native_ids = Vec::new();
    for value in data {
        let id = value
            .as_str()
            .and_then(|text| uuid::Uuid::parse_str(text).ok())
            .filter(|id| !id.is_nil())
            .ok_or(Error::Incompatible)?;
        if !seen.insert(id) {
            return Err(Error::Incompatible);
        }
        let metadata = client
            .call("thread/read", json!({"threadId":id,"includeTurns":false}))
            .await?;
        let thread = &metadata["thread"];
        if thread["id"]
            .as_str()
            .and_then(|text| uuid::Uuid::parse_str(text).ok())
            != Some(id)
        {
            return Err(Error::Incompatible);
        }
        if thread["ephemeral"] == false
            && matches!(
                thread["source"].as_str(),
                Some("cli" | "vscode" | "appServer")
            )
        {
            native_ids.push(id);
        }
    }
    let next_cursor = match page.get("nextCursor") {
        None | Some(Value::Null) => None,
        Some(Value::String(next))
            if !next.is_empty() && next.len() <= 4096 && Some(next.as_str()) != cursor =>
        {
            Some(next.clone())
        }
        _ => return Err(Error::Incompatible),
    };
    Ok(OwnedCodexOriginPage {
        native_ids,
        next_cursor,
    })
}

/// Verifies the supported native version and effective hook feature in the same Home/cwd.
/// Profile mapping is deliberately unavailable until every selected field has admission.
/// # Errors
/// Returns a stable, non-sensitive reason. No fallback process is started on failure.
pub fn prepare_owned_codex(
    executable: &Path,
    home: &Path,
    cwd: &Path,
) -> Result<PathBuf, &'static str> {
    if !vibe_platform::owned_codex_runtime_supported() {
        return Err("post_prompt_platform_unsupported");
    }
    let executable = vibe_platform::owned_codex_executable(executable)
        .ok_or("post_prompt_executable_unsupported")?;
    let config = home.join("config.toml");
    if config.exists() {
        let metadata =
            std::fs::symlink_metadata(&config).map_err(|_| "post_prompt_config_unavailable")?;
        if crate::is_unsafe_link(&metadata) || !metadata.is_file() || metadata.len() > 1024 * 1024 {
            return Err("post_prompt_config_unavailable");
        }
        let text = std::fs::read_to_string(config).map_err(|_| "post_prompt_config_unavailable")?;
        let document = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|_| "post_prompt_config_unavailable")?;
        if document.get("profile").is_some() || document.get("profiles").is_some() {
            return Err("post_prompt_profile_unsupported");
        }
    }
    let probe = |args: &[&str]| -> Result<String, &'static str> {
        let mut command = Command::new(&executable);
        command.args(args).env("CODEX_HOME", home).current_dir(cwd);
        vibe_platform::configure_background_command(&mut command);
        let output =
            vibe_platform::command_output_with_timeout(&mut command, Duration::from_secs(3))
                .map_err(|_| "post_prompt_probe_unavailable")?;
        if !output.status.success() || output.stdout.len() > 64 * 1024 {
            return Err("post_prompt_probe_unavailable");
        }
        String::from_utf8(output.stdout).map_err(|_| "post_prompt_probe_unavailable")
    };
    if !matches!(
        probe(&["--version"])?.trim(),
        "codex-cli 0.165.0" | "codex-cli 0.166.0"
    ) {
        return Err("post_prompt_version_unsupported");
    }
    let features = probe(&["features", "list"])?;
    let enabled = features.lines().any(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        fields.first() == Some(&"hooks") && fields.last() == Some(&"true")
    });
    if !enabled {
        return Err("post_prompt_hooks_disabled");
    }
    Ok(executable)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn owned_observation_installs_only_the_consumed_prompt_event() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path();
        let existing = r#"[hooks]
SessionStart=[{hooks=[{type="command",command="user-session-start"}]}]
Stop=[{hooks=[{type="command",command="user-stop"}]}]
[hooks.state."user-hook"]
enabled=false
"#;
        let config = home.join("config.toml");
        std::fs::write(&config, existing).unwrap();
        let flags =
            owned_codex_hook_flags(home, &home.join("helper"), &home.join("context")).unwrap();
        let overrides = flags
            .chunks_exact(2)
            .map(|pair| {
                assert_eq!(pair[0], "-c");
                pair[1].as_str()
            })
            .collect::<Vec<_>>();
        assert_eq!(overrides.len(), 2, "one event and its exact trust grant");
        assert!(overrides[0].starts_with("hooks.UserPromptSubmit="));
        assert!(overrides[1].starts_with("hooks.state="));
        assert!(overrides[1].contains(":user_prompt_submit:0:0"));
        assert!(
            !flags
                .iter()
                .any(|flag| flag.contains("SessionStart") || flag.contains("Stop"))
        );
        assert_eq!(std::fs::read_to_string(config).unwrap(), existing);
    }

    #[test]
    fn prompt_only_observation_still_respects_feature_and_owned_prompt_disable() {
        let root = tempfile::tempdir().unwrap();
        for (config, reason) in [
            ("[features]\nhooks=false\n", "post_prompt_hooks_disabled"),
            (
                "[hooks.state.\"/<session-flags>/config.toml:user_prompt_submit:0:0\"]\nenabled=false\n",
                "post_prompt_owned_hook_disabled",
            ),
        ] {
            std::fs::write(root.path().join("config.toml"), config).unwrap();
            assert_eq!(
                owned_codex_hook_flags(
                    root.path(),
                    &root.path().join("helper"),
                    &root.path().join("context")
                )
                .unwrap_err(),
                reason
            );
            assert_eq!(
                std::fs::read_to_string(root.path().join("config.toml")).unwrap(),
                config
            );
        }
    }

    #[test]
    #[ignore = "requires VIBE_NATIVE_CODEX_BINARY; uses a disposable Home, no model requests"]
    fn native_owned_admission_preserves_disabled_hooks_and_rejects_profiles() {
        let executable = PathBuf::from(
            std::env::var_os("VIBE_NATIVE_CODEX_BINARY").expect("selected native binary"),
        );
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let selected = prepare_owned_codex(&executable, &home, &home).unwrap();
        assert_eq!(selected, executable.canonicalize().unwrap());
        let config = home.join("config.toml");
        let disabled = "[features]\nhooks=false\n";
        std::fs::write(&config, disabled).unwrap();
        assert_eq!(
            prepare_owned_codex(&executable, &home, &home).unwrap_err(),
            "post_prompt_hooks_disabled"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), disabled);
        let profile = "[profiles.selected]\nmodel=\"synthetic\"\n";
        std::fs::write(&config, profile).unwrap();
        assert_eq!(
            prepare_owned_codex(&executable, &home, &home).unwrap_err(),
            "post_prompt_profile_unsupported"
        );
        assert_eq!(std::fs::read_to_string(&config).unwrap(), profile);
        assert!(!home.join("auth.json").exists());
    }
}
