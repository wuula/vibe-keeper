//! Native Codex executable and Home resolution, without shell evaluation.
use std::path::{Path, PathBuf};

/// Resolves only native executables or the known official npm vendor layout.
/// No shell or package script is evaluated while resolving a shim.
#[must_use]
pub fn codex_native_executable(path: &Path) -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        path.canonicalize().ok()
    }
    #[cfg(windows)]
    {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        if name == "codex.exe" {
            return path.is_file().then(|| path.canonicalize().ok()).flatten();
        }
        if !matches!(name.as_str(), "codex.cmd" | "codex.ps1" | "codex") {
            return None;
        }
        let base = path.parent()?.join("node_modules/@openai/codex");
        let mut found = Vec::new();
        for (package, target) in [
            ("codex-win32-x64", "x86_64-pc-windows-msvc"),
            ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
        ] {
            for parent in [
                base.join("node_modules/@openai"),
                base.parent()?.to_path_buf(),
            ] {
                let file = parent
                    .join(package)
                    .join("vendor")
                    .join(target)
                    .join("bin/codex.exe");
                if file.is_file() {
                    let file = file.canonicalize().ok()?;
                    if !found.contains(&file) {
                        found.push(file);
                    }
                }
            }
        }
        if let [file] = found.as_slice() {
            Some(file.clone())
        } else {
            None
        }
    }
}

/// Resolves Codex's native current-user Home without shell-specific assumptions.
#[must_use]
pub fn codex_runtime_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            #[cfg(windows)]
            let user = std::env::var_os("USERPROFILE");
            #[cfg(not(windows))]
            let user = std::env::var_os("HOME");
            user.map(|p| PathBuf::from(p).join(".codex"))
        })
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn native_shim_ambiguity_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let cmd = root.path().join("codex.cmd");
        std::fs::write(&cmd, "@echo off\r\n").unwrap();
        assert!(codex_native_executable(&cmd).is_none());
    }
}
