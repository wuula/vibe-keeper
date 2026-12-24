//! Narrow native executable selection for managed model routing; never evaluates an npm shim.
use crate::PlatformError;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Product admission remains limited to the measured development platform. Native probe tests
/// exercise other platforms separately; they never enable a release entry point.
#[must_use]
pub const fn model_routing_product_supported() -> bool {
    cfg!(all(debug_assertions, target_os = "macos"))
}

fn refused() -> PlatformError {
    PlatformError::unavailable("managed Codex executable is unavailable or changed")
}

#[derive(PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}
fn stamp(path: &Path) -> Result<Stamp, PlatformError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(refused());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(refused());
        }
    }
    Ok(Stamp {
        length: metadata.len(),
        modified: metadata.modified().map_err(|_| refused())?,
        created: metadata.created().ok(),
        #[cfg(unix)]
        device: metadata.dev(),
        #[cfg(unix)]
        inode: metadata.ino(),
    })
}

pub struct NativeRoutingExecutable {
    path: PathBuf,
    stamp: Stamp,
}
/// Backwards-compatible name for the original Codex launch contract.
pub type CodexRoutingExecutable = NativeRoutingExecutable;

impl std::fmt::Debug for NativeRoutingExecutable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeRoutingExecutable([REDACTED])")
    }
}
impl NativeRoutingExecutable {
    /// Observes an explicitly selected native Claude binary without evaluating package shims.
    /// # Errors
    /// Refuses relative paths, scripts, reparse points and changing native files.
    pub fn observe_claude(path: &Path) -> Result<Self, PlatformError> {
        if !path.is_absolute() {
            return Err(refused());
        }
        let path = path.canonicalize().map_err(|_| refused())?;
        Self::observe_native(path)
    }
    /// Resolves a native executable or the known official npm layout without running package code.
    /// # Errors
    /// Refuses relative/unknown script paths, missing native files and unstable observations.
    pub fn observe(path: &Path) -> Result<Self, PlatformError> {
        if !path.is_absolute() {
            return Err(refused());
        }
        let path = crate::codex_native_executable(path).ok_or_else(refused)?;
        #[cfg(target_os = "macos")]
        let path = if path.file_name().is_some_and(|name| name == "codex.js") {
            let package = path.parent().and_then(Path::parent).ok_or_else(refused)?;
            let candidates = [
                package.join(
                    "node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex",
                ),
                package.join(
                    "node_modules/@openai/codex-darwin-x64/vendor/x86_64-apple-darwin/bin/codex",
                ),
            ];
            let found: Vec<_> = candidates
                .into_iter()
                .filter(|file| file.is_file())
                .collect();
            let [file] = found.as_slice() else {
                return Err(refused());
            };
            file.canonicalize().map_err(|_| refused())?
        } else {
            path
        };
        Self::observe_native(path)
    }
    fn observe_native(path: PathBuf) -> Result<Self, PlatformError> {
        let before = stamp(&path)?;
        let mut magic = [0; 4];
        fs::File::open(&path)
            .and_then(|mut file| file.read_exact(&mut magic))
            .map_err(|_| refused())?;
        #[cfg(target_os = "macos")]
        let native = matches!(
            magic,
            [0xcf | 0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xca, 0xfe, 0xba, 0xbe | 0xbf]
        );
        #[cfg(windows)]
        let native = magic[..2] == *b"MZ";
        #[cfg(not(any(target_os = "macos", windows)))]
        let native = false;
        if !native || stamp(&path)? != before {
            return Err(refused());
        }
        Ok(Self {
            path,
            stamp: before,
        })
    }
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    /// # Errors
    /// Metadata changes or replaced files invalidate the earlier version probe.
    pub fn verify(&self) -> Result<(), PlatformError> {
        if stamp(&self.path)? != self.stamp {
            return Err(refused());
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    #[test]
    fn rejects_arbitrary_scripts_and_detects_native_replacement() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("native");
        fs::write(&file, b"#!/bin/sh\n").unwrap();
        assert!(CodexRoutingExecutable::observe(&file).is_err());
        fs::write(&file, [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
        let executable = CodexRoutingExecutable::observe(&file).unwrap();
        assert!(!format!("{executable:?}").contains(root.path().to_str().unwrap()));
        fs::write(&file, [0xcf, 0xfa, 0xed, 0xfe, 1]).unwrap();
        assert!(executable.verify().is_err());
    }
    #[test]
    fn known_npm_layout_resolves_native_file_without_evaluating_script() {
        let root = tempfile::tempdir().unwrap();
        let package = root.path().join("codex");
        fs::create_dir_all(package.join("bin")).unwrap();
        let shim = package.join("bin/codex.js");
        fs::write(&shim, b"synthetic script that must never execute").unwrap();
        let file = package
            .join("node_modules/@openai/codex-darwin-arm64/vendor/aarch64-apple-darwin/bin/codex");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, [0xcf, 0xfa, 0xed, 0xfe]).unwrap();
        assert_eq!(
            CodexRoutingExecutable::observe(&shim).unwrap().path(),
            file.canonicalize().unwrap()
        );
    }
}
