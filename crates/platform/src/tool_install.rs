//! Where AI tools get installed and how to install them (ADR0567).

use std::path::{Path, PathBuf};
use vibe_protocol::ToolKind;

/// The vendor's own install command for this platform's built-in shell. Shown and copied for the
/// user; Vibe never runs it.
#[must_use]
pub const fn tool_install_command(tool: ToolKind) -> &'static str {
    #[cfg(not(target_os = "windows"))]
    {
        match tool {
            ToolKind::Codex => "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
            ToolKind::Claude => "curl -fsSL https://claude.ai/install.sh | bash",
            ToolKind::Antigravity => "curl -fsSL https://antigravity.google/cli/install.sh | bash",
            ToolKind::Pi => "curl -fsSL https://pi.dev/install.sh | sh",
        }
    }
    #[cfg(target_os = "windows")]
    {
        match tool {
            ToolKind::Codex => {
                "powershell -ExecutionPolicy ByPass -c \"irm https://chatgpt.com/codex/install.ps1 | iex\""
            }
            ToolKind::Claude => "irm https://claude.ai/install.ps1 | iex",
            ToolKind::Antigravity => "irm https://antigravity.google/cli/install.ps1 | iex",
            ToolKind::Pi => "powershell -c \"irm https://pi.dev/install.ps1 | iex\"",
        }
    }
}

/// Usual install directories under and outside `home`, in search order. Only existing
/// directories are returned, so call this again after an installer may have created one.
#[must_use]
pub fn standard_tool_directories(home: &Path) -> Vec<PathBuf> {
    #[cfg(target_os = "windows")]
    let mut paths = {
        let local = home.join("AppData").join("Local");
        vec![
            home.join(".local").join("bin"),
            local.join("agy").join("bin"),
            local
                .join("Programs")
                .join("OpenAI")
                .join("Codex")
                .join("bin"),
            home.join(".pi").join("agent").join("bin"),
        ]
    };
    #[cfg(not(target_os = "windows"))]
    let mut paths = {
        let mut paths = vec![
            home.join(".local/bin"),
            home.join(".volta/bin"),
            home.join(".npm-global/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
        ];
        paths.extend(nvm_directories(home));
        paths.push(home.join(".pi/agent/bin"));
        paths
    };
    paths.retain(|path| path.is_absolute() && path.is_dir());
    paths
}

/// Installed NVM Node versions, newest first.
#[cfg(not(target_os = "windows"))]
fn nvm_directories(home: &Path) -> Vec<PathBuf> {
    let mut versions = Vec::new();
    if let Ok(entries) = std::fs::read_dir(home.join(".nvm/versions/node")) {
        for entry in entries.take(128).flatten() {
            let name = entry.file_name();
            let version: Option<Vec<u64>> = name
                .to_str()
                .and_then(|name| name.strip_prefix('v'))
                .and_then(|version| {
                    version
                        .split('.')
                        .map(str::parse)
                        .collect::<Result<Vec<_>, _>>()
                        .ok()
                });
            if let Some(version) = version {
                versions.push((version, entry.path().join("bin")));
            }
        }
    }
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    versions.into_iter().map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_use_vendor_https_origins() {
        for (tool, origin) in [
            (ToolKind::Codex, "https://chatgpt.com/codex/"),
            (ToolKind::Claude, "https://claude.ai/"),
            (ToolKind::Antigravity, "https://antigravity.google/cli/"),
            (ToolKind::Pi, "https://pi.dev/"),
        ] {
            let command = tool_install_command(tool);
            assert!(command.contains(origin), "{command}");
            assert!(!command.contains("http://") && !command.contains('\n'));
        }
    }

    #[test]
    fn directories_created_after_the_first_look_are_found() {
        let home = tempfile::tempdir().expect("home");
        let bin = home.path().join(".local").join("bin");
        assert!(!standard_tool_directories(home.path()).contains(&bin));
        std::fs::create_dir_all(&bin).expect("bin");
        assert_eq!(standard_tool_directories(home.path()).first(), Some(&bin));
    }
}
