//! ADR0358: terminal-title thread-id prefixes as context-source hints only.
//!
//! A hint never authorizes stop/send/guard/resume operations and is never persisted. It only
//! pre-selects which conversation's context a new window may carry, and is rechecked against
//! the live Host title immediately before a continuation is prepared.
use super::{
    ApiError, ErrorCode, Hello, HostProcessClient, Request, Response, ServiceState, TerminalRecord,
    Value, decode_params, internal_error, require_empty_params, serialize_result,
};
use std::{path::PathBuf, sync::Arc};
use vibe_protocol::{
    CodexTitleConfigEnable, CodexTitleConfigStatus, CodexTitleState, ComponentKind,
    ConversationSummary, HostForeground, HostStatus, ToolKind, ToolSessionId, WorkspaceTerminal,
};

/// Shortest prefix official Codex 0.169 writes (`8-4-4-4-5`).
const MIN_PREFIX_LEN: usize = 29;

fn valid_prefix(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    if bytes.len() < MIN_PREFIX_LEN || bytes.len() > 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| {
        if matches!(index, 8 | 13 | 18 | 23) {
            *byte == b'-'
        } else {
            byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)
        }
    })
}

/// The one discovered Codex session whose native UUID starts with `prefix`; else `None`.
pub(super) fn resolve_title_prefix<'a>(
    prefix: &str,
    sessions: impl IntoIterator<Item = (&'a ToolSessionId, ToolKind)>,
) -> Option<ToolSessionId> {
    if !valid_prefix(prefix) {
        return None;
    }
    let mut matches = sessions
        .into_iter()
        .filter(|(id, tool)| *tool == ToolKind::Codex && native_matches(id, prefix));
    let (first, _) = matches.next()?;
    matches.next().is_none().then(|| first.clone())
}

fn native_matches(session: &ToolSessionId, prefix: &str) -> bool {
    valid_prefix(prefix)
        && session.as_str().starts_with("codex:")
        && session
            .as_str()
            .rsplit(':')
            .next()
            .is_some_and(|native| native.starts_with(prefix))
}

impl ServiceState {
    /// Refreshes one terminal's hint during the shell-first association pass.
    pub(super) async fn refresh_title_hint(
        &self,
        terminal: &TerminalRecord,
        client: Option<&Arc<HostProcessClient>>,
        status: Option<HostStatus>,
        sessions: &[ConversationSummary],
    ) {
        let key = (terminal.terminal_id, terminal.host_generation);
        let resolved = match (client, status) {
            (Some(client), Some(status)) if status.foreground != HostForeground::Shell => client
                .title_hint()
                .await
                .ok()
                .and_then(|hint| hint.prefix)
                .and_then(|prefix| {
                    resolve_title_prefix(&prefix, sessions.iter().map(|s| (&s.session_id, s.tool)))
                }),
            _ => None,
        };
        if let Ok(mut hints) = self.title_hints.lock() {
            match resolved {
                Some(session) => {
                    hints.insert(key, session);
                }
                None => {
                    hints.remove(&key);
                }
            }
        }
    }

    /// Projects current hints onto listed terminals and forgets generations no longer listed.
    pub(super) fn apply_title_hints(&self, terminals: &mut [WorkspaceTerminal]) {
        let Ok(mut hints) = self.title_hints.lock() else {
            return;
        };
        hints.retain(|key, _| {
            terminals
                .iter()
                .any(|t| (t.terminal.terminal_id, t.terminal.host_generation) == *key)
        });
        for terminal in terminals {
            terminal.title_session_id = hints
                .get(&(
                    terminal.terminal.terminal_id,
                    terminal.terminal.host_generation,
                ))
                .cloned();
        }
    }

    /// True only when the last unique resolution and the live Host title both name `source`.
    pub(super) async fn title_source_matches(
        &self,
        terminal: vibe_protocol::TerminalId,
        generation: vibe_protocol::HostGeneration,
        source: &ToolSessionId,
    ) -> bool {
        let remembered = self
            .title_hints
            .lock()
            .ok()
            .and_then(|hints| hints.get(&(terminal, generation)).cloned());
        if remembered.as_ref() != Some(source) {
            return false;
        }
        let Ok(record) = self.running_terminal(terminal, generation) else {
            return false;
        };
        let Ok(client) = self.control_client(&record).await else {
            return false;
        };
        let Ok(status) = client.status().await else {
            return false;
        };
        if status.foreground == HostForeground::Shell {
            return false;
        }
        client
            .title_hint()
            .await
            .ok()
            .and_then(|hint| hint.prefix)
            .is_some_and(|prefix| native_matches(source, &prefix))
    }
}

/// Desktop-only `codex.title_config.*`: reads or adds the one `thread-id` title item.
pub(super) async fn dispatch(
    request: &Request<Value>,
    peer: Option<&Hello>,
    state: &ServiceState,
) -> Response<Value> {
    let result = if peer.is_some_and(|p| p.component == ComponentKind::Desktop) {
        match request.method.as_str() {
            "codex.title_config.status" => match require_empty_params(request) {
                Ok(()) => state.codex_title_config_status().await,
                Err(error) => Err(error),
            },
            "codex.title_config.enable" => match decode_params::<CodexTitleConfigEnable>(request) {
                Ok(params) => state.enable_codex_title_config(params).await,
                Err(error) => Err(error),
            },
            _ => Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "unknown codex title config method",
                false,
            )),
        }
    } else {
        Err(ApiError::new(
            ErrorCode::Forbidden,
            "codex title config requires local main window",
            false,
        ))
    };
    match result.and_then(serialize_result) {
        Ok(value) => Response::success(request.request_id, value),
        Err(error) => Response::failure(request.request_id, error),
    }
}

fn status_dto(config: vibe_integrations::CodexTitleConfig) -> CodexTitleConfigStatus {
    CodexTitleConfigStatus {
        state: match config.state {
            vibe_integrations::CodexTitleConfigState::Configured => CodexTitleState::Configured,
            vibe_integrations::CodexTitleConfigState::Missing => CodexTitleState::Missing,
            vibe_integrations::CodexTitleConfigState::Unavailable => CodexTitleState::Unavailable,
        },
        revision: config.revision,
        path: config.path,
    }
}

impl ServiceState {
    fn codex_title_home(&self) -> Result<PathBuf, ApiError> {
        self.codex
            .as_ref()
            .map(|codex| codex.home.clone())
            .or_else(vibe_platform::codex_runtime_home)
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::CapabilityUnavailable,
                    "codex_home_unavailable",
                    false,
                )
            })
    }

    async fn codex_title_config_status(&self) -> Result<CodexTitleConfigStatus, ApiError> {
        let home = self.codex_title_home()?;
        tokio::task::spawn_blocking(move || vibe_integrations::codex_title_config(&home))
            .await
            .map(status_dto)
            .map_err(|_| internal_error())
    }

    async fn enable_codex_title_config(
        &self,
        params: CodexTitleConfigEnable,
    ) -> Result<CodexTitleConfigStatus, ApiError> {
        let home = self.codex_title_home()?;
        let result = tokio::task::spawn_blocking(move || {
            vibe_integrations::enable_codex_title_thread_id(&home, &params.expected_revision)
        })
        .await
        .map_err(|_| internal_error())?;
        match result {
            Ok(config) => Ok(status_dto(config)),
            Err(vibe_integrations::CodexTitleConfigError::Conflict) => Err(ApiError::new(
                ErrorCode::Conflict,
                "codex_title_config_changed",
                false,
            )),
            Err(vibe_integrations::CodexTitleConfigError::Unavailable) => Err(ApiError::new(
                ErrorCode::CapabilityUnavailable,
                "codex_title_config_unavailable",
                false,
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(tool: &str, native: &str) -> (ToolSessionId, ToolKind) {
        let kind = if tool == "codex" {
            ToolKind::Codex
        } else {
            ToolKind::Claude
        };
        (
            ToolSessionId::parse(format!("{tool}:012345abcdef:{native}")).expect("session"),
            kind,
        )
    }

    fn refs(
        rows: &[(ToolSessionId, ToolKind)],
    ) -> impl Iterator<Item = (&ToolSessionId, ToolKind)> {
        rows.iter().map(|(id, tool)| (id, *tool))
    }

    const PREFIX: &str = "01a1dab5-a75e-76d3-b833-df6d9";

    #[test]
    fn unique_codex_prefix_resolves_and_ambiguity_or_other_tools_do_not() {
        let target = session("codex", "01a1dab5-a75e-76d3-b833-df6d9aaaaaaa");
        let other = session("codex", "01a1dab5-b079-7010-8379-589b4bbbbbbb");
        let claude = session("claude", "01a1dab5-a75e-76d3-b833-df6d9ccccccc");
        let rows = [target.clone(), other.clone(), claude.clone()];
        assert_eq!(
            resolve_title_prefix(PREFIX, refs(&rows)),
            Some(target.0.clone())
        );
        let twin = session("codex", "01a1dab5-a75e-76d3-b833-df6d9ddddddd");
        assert_eq!(
            resolve_title_prefix(PREFIX, refs(&[target.clone(), twin])),
            None
        );
        assert_eq!(resolve_title_prefix(PREFIX, refs(&[claude, other])), None);
        assert!(native_matches(&target.0, PREFIX));
    }

    #[test]
    fn short_or_malformed_prefixes_never_resolve() {
        let rows = [session("codex", "01a1dab5-a75e-76d3-b833-df6d9aaaaaaa")];
        for prefix in [
            "01a1dab5-a75e-76d3-b833",
            "01A1DAB5-A75E-76D3-B833-DF6D9",
            "01a1dab5xa75e-76d3-b833-df6d9",
            "",
        ] {
            assert_eq!(resolve_title_prefix(prefix, refs(&rows)), None, "{prefix}");
            assert!(!native_matches(&rows[0].0, prefix));
        }
    }
}
