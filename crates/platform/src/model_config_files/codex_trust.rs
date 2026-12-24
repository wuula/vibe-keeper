//! Read-only access to generated Codex homes for exact-directory trust continuity (ADR0367).
use super::{ModelConfigFiles, read_private};
use crate::PlatformError;
use std::path::Path;
use vibe_protocol::ToolKind;

impl ModelConfigFiles {
    /// Reads the native `config.toml` of a generated `homes/codex/<UUID>` directory.
    /// Callers must pass only homes registered for the selected saved configuration; real
    /// `~/.codex` and any other location are rejected here.
    /// # Errors
    /// Rejects non-generated/unsafe locations, links, permissive or oversized files.
    pub fn read_codex_home_config(
        &self,
        home: &Path,
    ) -> Result<zeroize::Zeroizing<String>, PlatformError> {
        self.verify_generated_home(ToolKind::Codex, home)?;
        read_private(&home.join("config.toml")).map(zeroize::Zeroizing::new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use vibe_protocol::OperationId;

    #[test]
    fn reads_only_generated_codex_homes() {
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let home = files
            .materialize(ToolKind::Codex, OperationId::new(), "model = \"m\"\n")
            .unwrap();
        assert_eq!(
            files.read_codex_home_config(&home).unwrap().as_str(),
            "model = \"m\"\n"
        );
        let claude = files
            .materialize(ToolKind::Claude, OperationId::new(), "{}")
            .unwrap();
        assert!(files.read_codex_home_config(&claude).is_err());
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("config.toml"), "model = \"m\"\n").unwrap();
        assert!(files.read_codex_home_config(&outside).is_err());
        let named = home.parent().unwrap().join("not-a-uuid");
        fs::create_dir(&named).unwrap();
        assert!(files.read_codex_home_config(&named).is_err());
        // Joining onto a canonical Windows path already resolves `..`.
        #[cfg(unix)]
        assert!(
            files
                .read_codex_home_config(&home.join("..").join(home.file_name().unwrap()))
                .is_err()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let config = home.join("config.toml");
            fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(files.read_codex_home_config(&home).is_err());
            fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(&config, home.join("original.toml")).unwrap();
            symlink(home.join("original.toml"), &config).unwrap();
            assert!(files.read_codex_home_config(&home).is_err());
        }
    }
}
