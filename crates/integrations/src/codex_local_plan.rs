//! Limited argument translation for a future local launcher, with no execution authority.
use std::ffi::OsString;

/// A parameter plan, NOT configuration, Hook, policy, ownership or restore admission.
/// Intentionally lacks Debug: callers must not log command values indiscriminately.
pub struct CodexLocalArgvPlan {
    engine_args: Vec<OsString>,
}

impl CodexLocalArgvPlan {
    #[must_use]
    pub fn engine_args(&self) -> &[OsString] {
        &self.engine_args
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexLocalPlanError {
    ProfileUnsupported,
    UnsupportedArguments,
    InvalidValue,
    NonUnicode,
    TooLarge,
}

/// Translates only the tested interactive subset; original arguments remain untouched.
///
/// The future caller must independently validate Home/cwd, native configuration,
/// hooks, settings and authenticated Host ownership BEFORE launching anything.
/// On refusal, only a caller that has not started any native runtime may pass the
/// original argv to the official executable. Never reconstruct profile layers.
///
/// # Errors
/// Returns fixed reasons without paths, argument values or secret material.
pub fn codex_local_argv_plan(args: &[OsString]) -> Result<CodexLocalArgvPlan, CodexLocalPlanError> {
    use CodexLocalPlanError as Error;
    if args.len() > 128
        || args
            .iter()
            .map(|v| v.as_encoded_bytes().len())
            .sum::<usize>()
            > 64 * 1024
    {
        return Err(Error::TooLarge);
    }
    let text: Vec<_> = args
        .iter()
        .map(|v| v.to_str().ok_or(Error::NonUnicode))
        .collect::<Result<_, _>>()?;
    let mut engine_args = Vec::new();
    let mut dedicated = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut index = 0;
    while index < text.len() {
        let flag = text[index];
        if flag == "-p" || flag == "--profile" || flag.starts_with("--profile=") {
            return Err(Error::ProfileUnsupported);
        }
        if matches!(flag, "resume" | "fork") {
            let valid = text.get(index + 1).is_some_and(|value| {
                uuid::Uuid::parse_str(value)
                    .is_ok_and(|id| !id.is_nil() && id.hyphenated().to_string() == *value)
            });
            if !valid || index + 2 != text.len() {
                return Err(Error::UnsupportedArguments);
            }
            break;
        }
        if matches!(flag, "--no-alt-screen" | "--strict-config") {
            if !seen.insert(flag) {
                return Err(Error::UnsupportedArguments);
            }
            if flag == "--strict-config" {
                engine_args.push(flag.into());
            }
            index += 1;
            continue;
        }
        let key = match flag {
            "-c" | "--config" => None,
            "-m" | "--model" => Some("model"),
            "-a" | "--ask-for-approval" => Some("approval_policy"),
            "-s" | "--sandbox" => Some("sandbox_mode"),
            _ => return Err(Error::UnsupportedArguments),
        };
        let value = *text.get(index + 1).ok_or(Error::InvalidValue)?;
        if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_control) {
            return Err(Error::InvalidValue);
        }
        if let Some(key) = key {
            if !seen.insert(key) {
                return Err(Error::UnsupportedArguments);
            }
            if (key == "approval_policy" && !matches!(value, "never" | "on-request"))
                || (key == "sandbox_mode"
                    && !matches!(
                        value,
                        "read-only" | "workspace-write" | "danger-full-access"
                    ))
            {
                return Err(Error::InvalidValue);
            }
            // Dedicated CLI fields override config -c values independently of
            // their positions. Keep them after the ordered raw -c list.
            dedicated.push(OsString::from("-c"));
            let quoted = serde_json::to_string(value).map_err(|_| Error::InvalidValue)?;
            dedicated.push(format!("{key}={quoted}").into());
        } else {
            let document = value
                .parse::<toml_edit::DocumentMut>()
                .map_err(|_| Error::UnsupportedArguments)?;
            if document.len() != 1 || document.get("model").and_then(|v| v.as_str()).is_none() {
                return Err(Error::UnsupportedArguments);
            }
            engine_args.extend([OsString::from("-c"), OsString::from(value)]);
        }
        index += 2;
    }
    engine_args.extend(dedicated);
    Ok(CodexLocalArgvPlan { engine_args })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn argv(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }
    fn flags(values: &[&str]) -> Vec<OsString> {
        codex_local_argv_plan(&argv(values)).unwrap().engine_args
    }

    #[test]
    fn dedicated_model_wins_over_ordered_config_values() {
        assert_eq!(
            flags(&[
                "-c",
                "model=\"first\"",
                "-m",
                "chosen",
                "-c",
                "model=\"last\""
            ]),
            argv(&[
                "-c",
                "model=\"first\"",
                "-c",
                "model=\"last\"",
                "-c",
                "model=\"chosen\""
            ])
        );
    }

    #[test]
    fn settings_are_quoted_data_and_ui_flags_do_not_enter_engine() {
        let values = [
            "--model",
            "quote\"$(literal)`text`",
            "-a",
            "never",
            "-s",
            "read-only",
            "--no-alt-screen",
        ];
        let flags = flags(&values);
        let model = flags[1]
            .to_str()
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        assert_eq!(model["model"].as_str(), Some(values[1]));
        assert!(!flags.iter().any(|v| v == "--no-alt-screen"));
        assert!(flags.iter().any(|v| v == "approval_policy=\"never\""));
        assert!(flags.iter().any(|v| v == "sandbox_mode=\"read-only\""));
    }

    #[test]
    fn refusal_keeps_entire_original_command_intact() {
        for values in [
            vec!["-p", "owned"],
            vec!["--profile=owned"],
            vec!["--remote", "unix://original"],
            vec!["--no-daemon"],
            vec!["exec", "prompt"],
            vec!["--help"],
            vec!["--cd", "/work"],
            vec!["-c", "model=\"x\"\nhooks={}"],
            vec!["-c", "model_provider=\"secret-provider\""],
            vec!["initial prompt"],
            vec!["resume", "--last"],
            vec!["--enable", "hooks"],
        ] {
            let args = argv(&values);
            let original = args.clone();
            assert!(codex_local_argv_plan(&args).is_err());
            assert_eq!(args, original);
        }
    }

    #[test]
    fn errors_never_contain_original_secret_or_value() {
        let error = codex_local_argv_plan(&argv(&["-c", "api_key=\"private-value\""]))
            .err()
            .unwrap();
        assert_eq!(format!("{error:?}"), "UnsupportedArguments");
    }

    #[test]
    fn missing_invalid_and_duplicate_dedicated_values_are_refused() {
        for values in [
            vec!["-m"],
            vec!["-a", "always"],
            vec!["-s", "other"],
            vec!["-m", "one", "--model", "two"],
            vec!["-m", "--help"],
            vec!["-m", ""],
            vec!["-m", "line\nbreak"],
        ] {
            assert!(codex_local_argv_plan(&argv(&values)).is_err());
        }
    }

    #[test]
    fn fixed_resume_and_fork_need_canonical_non_nil_ids_and_no_extra_args() {
        for command in ["resume", "fork"] {
            assert!(
                codex_local_argv_plan(&argv(&[command, "01a1cef4-3a72-7b80-a238-983d9422eec7"]))
                    .is_ok()
            );
            for target in [
                "bad",
                "00000000-0000-0000-0000-000000000000",
                "01a1cef43a727b80a238983d9422eec7",
            ] {
                assert!(codex_local_argv_plan(&argv(&[command, target])).is_err());
            }
        }
    }

    #[test]
    fn bounds_are_checked_before_planning() {
        assert_eq!(
            codex_local_argv_plan(&vec![OsString::from("x"); 129]).err(),
            Some(CodexLocalPlanError::TooLarge)
        );
        assert_eq!(
            codex_local_argv_plan(&[OsString::from("x".repeat(65537))]).err(),
            Some(CodexLocalPlanError::TooLarge)
        );
    }
}
