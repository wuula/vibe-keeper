//! Observed onboarding, appearance and exact-directory trust in generated Claude homes.
use super::{
    ModelConfigFiles, read_private, tool_directory, unsafe_config, verify_private, write_new,
};
use crate::PlatformError;
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Path, PathBuf},
};
use vibe_protocol::{MAX_MODEL_CONFIG_BYTES, OperationId, ToolKind};

const MAX_CANDIDATES: usize = 16;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeState {
    #[serde(default)]
    has_completed_onboarding: bool,
    last_onboarding_version: Option<String>,
    theme: Option<String>,
}

#[derive(Deserialize)]
struct NativeTheme {
    theme: Option<String>,
}

#[derive(Deserialize)]
struct NativeTrust {
    #[serde(default, deserialize_with = "unique_projects")]
    projects: HashMap<String, ProjectTrust>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectTrust {
    has_trust_dialog_accepted: Option<bool>,
}

fn unique_projects<'de, D: Deserializer<'de>>(
    value: D,
) -> Result<HashMap<String, ProjectTrust>, D::Error> {
    struct Projects;
    impl<'de> serde::de::Visitor<'de> for Projects {
        type Value = HashMap<String, ProjectTrust>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique project paths")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut projects = HashMap::new();
            while let Some((key, value)) = map.next_entry::<String, ProjectTrust>()? {
                if projects.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate project path"));
                }
            }
            Ok(projects)
        }
    }
    value.deserialize_map(Projects)
}

#[derive(Default, Deserialize)]
struct ThemePresence {
    #[serde(default, deserialize_with = "present")]
    theme: bool,
}

fn present<'de, D: Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(value).map(|_| true)
}

impl ModelConfigFiles {
    /// Creates a new isolated home with observed UI preferences and exact-directory trust.
    /// Sources must be registered by the caller; no default/global home is searched.
    /// # Errors
    /// Rejects unsafe target paths, reused operations and private-file write failures.
    pub fn materialize_claude_with_preferences(
        &self,
        directory: Option<&Path>,
        operation: OperationId,
        config: &str,
        candidates: &[PathBuf],
    ) -> Result<PathBuf, PlatformError> {
        let directory = directory.filter(|path| {
            path.is_absolute()
                && path.is_dir()
                && path.canonicalize().is_ok_and(|real| real == *path)
        });
        let mut preferences = None;
        let mut trust = None;
        for source in candidates.iter().take(MAX_CANDIDATES) {
            match self.completed_claude_preferences(source, directory) {
                Ok((state, decision)) => {
                    if preferences.is_none() {
                        preferences = Some(state);
                    }
                    if trust.is_none() {
                        trust = decision;
                    }
                }
                // An unreadable/newer state might contain a revocation. Never look
                // past it to authorize a directory from older records.
                Err(_) if trust.is_none() => trust = Some(false),
                Err(_) => {}
            }
            if preferences.is_some() && (directory.is_none() || trust.is_some()) {
                break;
            }
        }
        let config = preferences
            .as_ref()
            .and_then(|p| p.theme.as_deref())
            .map_or(Cow::Borrowed(config), |theme| with_theme(config, theme));
        let home = self.materialize(ToolKind::Claude, operation, &config)?;
        if let Some(preferences) = preferences {
            self.verify_claude_preference_home(&home)?;
            let mut state = serde_json::json!({"hasCompletedOnboarding": true});
            if let Some(version) = preferences.last_onboarding_version {
                state["lastOnboardingVersion"] = serde_json::Value::String(version);
            }
            if trust == Some(true)
                && let Some(directory) = directory.and_then(Path::to_str)
            {
                state["projects"] =
                    serde_json::json!({directory: {"hasTrustDialogAccepted": true}});
            }
            write_new(&home.join(".claude.json"), &state.to_string())?;
        }
        Ok(home)
    }

    /// Accepts only a generated `homes/<tool>/<UUID>` directory under this private root.
    pub(super) fn verify_generated_home(
        &self,
        tool: ToolKind,
        home: &Path,
    ) -> Result<(), PlatformError> {
        let tool_root = self.root.join("homes").join(tool_directory(tool));
        for directory in [&self.root, &self.root.join("homes"), &tool_root] {
            verify_private(directory, true)?;
        }
        let expected = self
            .root
            .canonicalize()
            .map_err(|_| unsafe_config())?
            .join("homes")
            .join(tool_directory(tool));
        if home.parent() != Some(expected.as_path())
            || home
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.parse::<uuid::Uuid>().ok())
                .is_none()
        {
            return Err(unsafe_config());
        }
        verify_private(home, true)?;
        if home.canonicalize().map_err(|_| unsafe_config())? != home {
            return Err(unsafe_config());
        }
        Ok(())
    }

    fn verify_claude_preference_home(&self, home: &Path) -> Result<(), PlatformError> {
        self.verify_generated_home(ToolKind::Claude, home)
    }

    fn completed_claude_preferences(
        &self,
        home: &Path,
        directory: Option<&Path>,
    ) -> Result<(NativeState, Option<bool>), PlatformError> {
        self.verify_claude_preference_home(home)?;
        let bytes = zeroize::Zeroizing::new(read_private(&home.join(".claude.json"))?);
        let mut state: NativeState = serde_json::from_str(&bytes).map_err(|_| unsafe_config())?;
        if !state.has_completed_onboarding
            || state
                .last_onboarding_version
                .as_deref()
                .is_some_and(|v| !valid_version(v))
        {
            return Err(unsafe_config());
        }
        let trust =
            directory.and_then(Path::to_str).and_then(|directory| {
                match serde_json::from_str::<NativeTrust>(&bytes) {
                    Ok(trust) => trust
                        .projects
                        .get(directory)
                        .map(|project| project.has_trust_dialog_accepted == Some(true)),
                    Err(_) => Some(false),
                }
            });
        let bytes = zeroize::Zeroizing::new(read_private(&home.join("settings.json"))?);
        let settings: NativeTheme = serde_json::from_str(&bytes).map_err(|_| unsafe_config())?;
        state.theme = settings
            .theme
            .filter(|v| valid_theme(v))
            .or_else(|| state.theme.filter(|v| valid_theme(v)));
        Ok((state, trust))
    }
}

fn valid_version(version: &str) -> bool {
    version.len() <= 32
        && version.split('.').count() == 3
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_theme(theme: &str) -> bool {
    matches!(
        theme,
        "dark" | "light" | "dark-daltonized" | "light-daltonized" | "dark-ansi" | "light-ansi"
    )
}

fn with_theme<'a>(config: &'a str, theme: &str) -> Cow<'a, str> {
    // Preserve every original byte, including unknown native fields and number spellings.
    // Even an explicit null theme is a target choice and must not be overwritten.
    let Ok(presence) = serde_json::from_str::<ThemePresence>(config) else {
        return Cow::Borrowed(config);
    };
    if presence.theme {
        return Cow::Borrowed(config);
    }
    let prefix = config.len() - config.trim_start().len() + 1;
    let (start, tail) = config.split_at(prefix);
    let comma = if tail.trim_start().starts_with('}') {
        ""
    } else {
        ","
    };
    let updated = format!("{start}\"theme\":\"{theme}\"{comma}{tail}");
    if updated.len() > MAX_MODEL_CONFIG_BYTES {
        Cow::Borrowed(config)
    } else {
        Cow::Owned(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn source(files: &ModelConfigFiles, state: &str, settings: &str) -> PathBuf {
        let home = files
            .materialize(ToolKind::Claude, OperationId::new(), settings)
            .unwrap();
        write_new(&home.join(".claude.json"), state).unwrap();
        home
    }

    #[test]
    fn copies_only_completed_onboarding_and_theme_into_an_independent_home() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        let state = json!({"hasCompletedOnboarding":true,"lastOnboardingVersion":"2.1.319",
            "projects":{"/other":{"hasTrustDialogAccepted":true}},"customApiKeyResponses":{"approved":["SECRET"]},
            "oauthAccount":{"accessToken":"SECRET"},"machineID":"OTHER_MACHINE","userID":"OTHER_USER",
            "permissions":{"defaultMode":"bypassPermissions"},"mcpOAuth":{"token":"SECRET"}}).to_string();
        let original = source(
            &files,
            &state,
            r#"{"theme":"light","env":{"KEY":"SOURCE_SECRET"}}"#,
        );
        let config =
            " \n{ \"model\":\"target\", \"unknown\":123.00000,\"env\":{\"KEY\":\"TARGET_KEY\"}}\n";
        let target = files
            .materialize_claude_with_preferences(
                None,
                OperationId::new(),
                config,
                std::slice::from_ref(&original),
            )
            .unwrap();
        let copied = read_private(&target.join(".claude.json")).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&copied).unwrap(),
            json!({"hasCompletedOnboarding":true,"lastOnboardingVersion":"2.1.319"})
        );
        let settings = read_private(&target.join("settings.json")).unwrap();
        assert_eq!(settings, with_theme(config, "light"));
        assert!(settings.contains("123.00000") && !settings.contains("SOURCE_SECRET"));
        assert_eq!(read_private(&original.join(".claude.json")).unwrap(), state);
        assert_ne!(target, original);
        assert!(!target.join("projects").exists());
    }

    #[test]
    fn copies_only_the_exact_confirmed_project_boolean_and_keeps_other_directories_untrusted() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        let project = dir.path().join("work");
        std::fs::create_dir_all(project.join("child")).unwrap();
        let project = project.canonicalize().unwrap();
        let text = json!({"hasCompletedOnboarding":true,"projects":{
            project.to_str().unwrap(): {"hasTrustDialogAccepted":true,"allowedTools":["Bash"],
                "mcpServers":{"secret":"SECRET"},"hasClaudeMdExternalIncludesApproved":true,"lastSessionId":"OLD"},
            "/unrelated": {"hasTrustDialogAccepted":true}}}).to_string();
        let original = source(&files, &text, "{}");
        for directory in [
            project.clone(),
            project.join("child"),
            project.parent().unwrap().to_owned(),
            project.join("child/.."),
        ] {
            let target = files
                .materialize_claude_with_preferences(
                    Some(&directory),
                    OperationId::new(),
                    "{}",
                    std::slice::from_ref(&original),
                )
                .unwrap();
            let actual: Value =
                serde_json::from_str(&read_private(&target.join(".claude.json")).unwrap()).unwrap();
            if directory == project {
                assert_eq!(
                    actual,
                    json!({"hasCompletedOnboarding":true,
                    "projects":{project.to_str().unwrap(): {"hasTrustDialogAccepted":true}}})
                );
            } else {
                assert!(actual.get("projects").is_none());
            }
        }
        assert_eq!(read_private(&original.join(".claude.json")).unwrap(), text);
    }

    #[test]
    fn latest_rejection_or_invalid_state_blocks_older_trust_but_other_projects_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        let project = dir.path().canonicalize().unwrap();
        let key = project.to_str().unwrap();
        let trusted = source(
            &files,
            &json!({"hasCompletedOnboarding":true,
            "projects":{key:{"hasTrustDialogAccepted":true}}})
            .to_string(),
            "{}",
        );
        let mut newer = vec![
            "{".to_owned(),
            json!({"hasCompletedOnboarding":false}).to_string(),
        ];
        for flag in [json!(false), Value::Null, json!("true")] {
            newer.push(json!({"hasCompletedOnboarding":true,"projects":{key:{"hasTrustDialogAccepted":flag}}}).to_string());
        }
        newer.push(json!({"hasCompletedOnboarding":true,"projects":{key:{}}}).to_string());
        let quoted_key = serde_json::to_string(key).unwrap();
        newer.push(format!("{{\"hasCompletedOnboarding\":true,\"projects\":{{{quoted_key}:{{\"hasTrustDialogAccepted\":false}},{quoted_key}:{{\"hasTrustDialogAccepted\":true}}}}}}"));
        for text in newer {
            let newer = source(&files, &text, "{}");
            let target = files
                .materialize_claude_with_preferences(
                    Some(&project),
                    OperationId::new(),
                    "{}",
                    &[newer, trusted.clone()],
                )
                .unwrap();
            let actual: Value =
                serde_json::from_str(&read_private(&target.join(".claude.json")).unwrap()).unwrap();
            assert!(
                actual.get("projects").is_none(),
                "older trust resurrected after {text}"
            );
        }
        let unrelated = source(
            &files,
            r#"{"hasCompletedOnboarding":true,"projects":{"/other":{"hasTrustDialogAccepted":true}}}"#,
            "{}",
        );
        let target = files
            .materialize_claude_with_preferences(
                Some(&project),
                OperationId::new(),
                "{}",
                &[unrelated.clone(), trusted.clone()],
            )
            .unwrap();
        let actual: Value =
            serde_json::from_str(&read_private(&target.join(".claude.json")).unwrap()).unwrap();
        assert_eq!(actual["projects"][key]["hasTrustDialogAccepted"], true);
        let mut candidates = vec![unrelated; MAX_CANDIDATES];
        candidates.push(trusted);
        let target = files
            .materialize_claude_with_preferences(
                Some(&project),
                OperationId::new(),
                "{}",
                &candidates,
            )
            .unwrap();
        let actual: Value =
            serde_json::from_str(&read_private(&target.join(".claude.json")).unwrap()).unwrap();
        assert!(
            actual.get("projects").is_none(),
            "trust lookup exceeded candidate budget"
        );
    }

    #[test]
    fn missing_incomplete_bad_or_external_states_do_not_claim_onboarding() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        for text in [
            "{}",
            "{",
            r#"{"hasCompletedOnboarding":false}"#,
            r#"{"hasCompletedOnboarding":"true"}"#,
            r#"{"hasCompletedOnboarding":true,"hasCompletedOnboarding":false}"#,
            r#"{"hasCompletedOnboarding":true,"lastOnboardingVersion":"UNTRUSTED"}"#,
        ] {
            let original = source(&files, text, "{}");
            let target = files
                .materialize_claude_with_preferences(None, OperationId::new(), "{}", &[original])
                .unwrap();
            assert!(!target.join(".claude.json").exists());
            assert_eq!(read_private(&target.join("settings.json")).unwrap(), "{}");
        }
        let outside = tempfile::tempdir().unwrap();
        write_new(
            &outside.path().join(".claude.json"),
            r#"{"hasCompletedOnboarding":true}"#,
        )
        .unwrap();
        let target = files
            .materialize_claude_with_preferences(
                None,
                OperationId::new(),
                "{}",
                &[outside.path().to_path_buf()],
            )
            .unwrap();
        assert!(!target.join(".claude.json").exists());
        let original = source(&files, "{}", "{}");
        std::fs::write(
            original.join(".claude.json"),
            " ".repeat(MAX_MODEL_CONFIG_BYTES + 1),
        )
        .unwrap();
        let target = files
            .materialize_claude_with_preferences(None, OperationId::new(), "{}", &[original])
            .unwrap();
        assert!(!target.join(".claude.json").exists());
    }

    #[test]
    fn respects_explicit_theme_verbatim_bytes_and_size_and_candidate_budgets() {
        for config in [r#"{"theme":"dark","number":2.0000}"#, r#"{ "theme":null }"#] {
            assert_eq!(with_theme(config, "light"), config);
        }
        assert_eq!(with_theme("{}", "light"), r#"{"theme":"light"}"#);
        assert_eq!(
            with_theme("{\"x\":1.0000}", "light"),
            "{\"theme\":\"light\",\"x\":1.0000}"
        );
        let config = format!(
            "{{\"padding\":\"{}\"}}",
            "a".repeat(MAX_MODEL_CONFIG_BYTES - 14)
        );
        assert!(config.len() <= MAX_MODEL_CONFIG_BYTES);
        assert_eq!(with_theme(&config, "light"), config);
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        let mut candidates = (0..MAX_CANDIDATES)
            .map(|_| source(&files, "{}", "{}"))
            .collect::<Vec<_>>();
        let completed = source(
            &files,
            r#"{"hasCompletedOnboarding":true,"theme":"light"}"#,
            "{}",
        );
        candidates.push(completed.clone());
        let target = files
            .materialize_claude_with_preferences(None, OperationId::new(), "{}", &candidates)
            .unwrap();
        assert!(!target.join(".claude.json").exists());
        let target = files
            .materialize_claude_with_preferences(
                None,
                OperationId::new(),
                "{}",
                &[candidates[0].clone(), completed],
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&read_private(&target.join("settings.json")).unwrap())
                .unwrap()["theme"],
            "light"
        );
    }

    #[cfg(unix)]
    #[test]
    fn does_not_reuse_linked_or_nonprivate_state_or_overwrite_an_existing_home() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("store"));
        let original = source(&files, r#"{"hasCompletedOnboarding":true}"#, "{}");
        let state = original.join(".claude.json");
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o644)).unwrap();
        let target = files
            .materialize_claude_with_preferences(
                None,
                OperationId::new(),
                "{}",
                std::slice::from_ref(&original),
            )
            .unwrap();
        assert!(!target.join(".claude.json").exists());
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o600)).unwrap();
        let real = original.join("state-original");
        std::fs::rename(&state, &real).unwrap();
        symlink(&real, &state).unwrap();
        let target = files
            .materialize_claude_with_preferences(
                None,
                OperationId::new(),
                "{}",
                std::slice::from_ref(&original),
            )
            .unwrap();
        assert!(!target.join(".claude.json").exists());
        std::fs::remove_file(&state).unwrap();
        std::fs::hard_link(&real, &state).unwrap();
        let operation = OperationId::new();
        let target = files
            .materialize_claude_with_preferences(
                None,
                operation,
                "{}",
                std::slice::from_ref(&original),
            )
            .unwrap();
        assert!(!target.join(".claude.json").exists());
        assert!(
            files
                .materialize_claude_with_preferences(None, operation, "replacement", &[])
                .is_err()
        );
        assert_eq!(read_private(&target.join("settings.json")).unwrap(), "{}");
    }
}
