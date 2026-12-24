//! ADR0567: tools installed while the Service runs become usable without a restart.

use super::{ServiceState, ToolRuntimeConfig, default_tool_runtime};
use std::{ffi::OsStr, path::Path, path::PathBuf, sync::OnceLock};
use vibe_protocol::ToolKind;

/// The program and home for one tool: known at startup, or filled once when it is installed.
/// A filled slot never changes, so running sessions keep the exact program they started with.
#[derive(Debug, Default)]
pub(crate) struct ToolSlot(OnceLock<ToolRuntimeConfig>);

impl From<Option<ToolRuntimeConfig>> for ToolSlot {
    fn from(runtime: Option<ToolRuntimeConfig>) -> Self {
        Self(runtime.map_or_else(OnceLock::new, OnceLock::from))
    }
}

impl ToolSlot {
    pub(crate) fn as_ref(&self) -> Option<&ToolRuntimeConfig> {
        self.0.get()
    }

    pub(crate) fn is_some(&self) -> bool {
        self.as_ref().is_some()
    }

    pub(crate) fn is_none(&self) -> bool {
        self.as_ref().is_none()
    }
}

impl ServiceState {
    const fn tool_slot(&self, tool: ToolKind) -> &ToolSlot {
        match tool {
            ToolKind::Codex => &self.codex,
            ToolKind::Claude => &self.claude,
            ToolKind::Antigravity => &self.antigravity,
            ToolKind::Pi => &self.pi,
        }
    }

    /// Looks again for tools that were missing at startup. Only checks files; runs nothing.
    pub(crate) fn detect_installed_tools(&self) {
        if !self.tool_detection
            || ToolKind::ALL
                .into_iter()
                .all(|tool| self.tool_slot(tool).is_some())
        {
            return;
        }
        let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        else {
            return;
        };
        let mut directories: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        // The already captured login-shell PATH covers custom locations the user's shell knows.
        if let Some(environment) = self
            .shell_login_env
            .current_if_fresh(&self.terminal_executable)
            && let Some((_, path)) = environment.entries().iter().find(|(key, _)| key == "PATH")
        {
            directories.extend(std::env::split_paths(path));
        }
        directories.extend(vibe_platform::standard_tool_directories(&home));
        directories.retain(|directory| directory.is_absolute());
        if let Ok(path) = std::env::join_paths(directories) {
            self.fill_missing_tools(&home, &path);
        }
    }

    pub(crate) fn fill_missing_tools(&self, home: &Path, path: &OsStr) {
        for tool in ToolKind::ALL {
            let slot = self.tool_slot(tool);
            if slot.is_none()
                && let Some(runtime) = default_tool_runtime(tool, home, Some(path))
                && vibe_platform::launch_executable_available(&runtime.executable)
            {
                let _ = slot.0.set(runtime);
            }
        }
    }
}
