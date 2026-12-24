use super::{
    MAX_HOMES, ModelConfigFiles, private_directory, read_private, unsafe_config, verify_private,
    write_new,
};
use crate::PlatformError;
use std::{fs, path::PathBuf};
use vibe_protocol::OperationId;

/// Retained command-level model metadata, outside the native Home discovery tree.
pub struct MaterializedCodexCatalog {
    root: PathBuf,
    directory: PathBuf,
    encoded: String,
}
impl std::fmt::Debug for MaterializedCodexCatalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MaterializedCodexCatalog([REDACTED])")
    }
}
impl MaterializedCodexCatalog {
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.directory.join("model-catalog.json")
    }

    /// # Errors
    /// Rejects changed bytes, permissions, links and directory substitutions.
    pub fn verify(&self) -> Result<(), PlatformError> {
        for path in [
            &self.root,
            &self.root.join("codex-overrides"),
            &self.directory,
        ] {
            verify_private(path, true)?;
        }
        if self.directory.canonicalize().map_err(|_| unsafe_config())? != self.directory
            || read_private(&self.path())? != self.encoded
        {
            return Err(unsafe_config());
        }
        Ok(())
    }
}

impl ModelConfigFiles {
    /// Materializes a new keyless catalog without registering or changing a native Home.
    /// # Errors
    /// Rejects unsafe/private-file violations, capacity, reused operations and I/O failures.
    pub fn materialize_codex_override(
        &self,
        operation: OperationId,
        encoded: &str,
    ) -> Result<MaterializedCodexCatalog, PlatformError> {
        let overrides = self.directory("codex-overrides", true)?;
        if fs::read_dir(&overrides)
            .map_err(|_| unsafe_config())?
            .take(MAX_HOMES)
            .count()
            >= MAX_HOMES
        {
            return Err(unsafe_config());
        }
        let directory = overrides.join(operation.to_string());
        if fs::symlink_metadata(&directory).is_ok() {
            return Err(unsafe_config());
        }
        private_directory(&directory)?;
        write_new(&directory.join("model-catalog.json"), encoded)?;
        let result = MaterializedCodexCatalog {
            root: self.root.canonicalize().map_err(|_| unsafe_config())?,
            directory: directory.canonicalize().map_err(|_| unsafe_config())?,
            encoded: encoded.to_owned(),
        };
        result.verify()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vibe_protocol::ToolKind;

    #[test]
    fn codex_override_is_private_not_a_home_and_rejects_tampering_and_reuse() {
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "source")
            .unwrap();
        let operation = OperationId::new();
        let catalog = files
            .materialize_codex_override(operation, "selected metadata")
            .unwrap();
        assert_eq!(files.homes(ToolKind::Codex).unwrap(), [home.path()]);
        assert!(
            files
                .materialize_codex_override(operation, "other")
                .is_err()
        );
        catalog.verify().unwrap();
        fs::write(catalog.path(), "changed").unwrap();
        assert!(catalog.verify().is_err());
        assert_eq!(
            fs::read_to_string(home.path().join("config.toml")).unwrap(),
            "source"
        );
        fs::write(catalog.path(), "selected metadata").unwrap();
        catalog.verify().unwrap();
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::set_permissions(catalog.path(), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(catalog.verify().is_err());
            fs::set_permissions(catalog.path(), fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(catalog.path(), catalog.directory.join("original")).unwrap();
            symlink(catalog.directory.join("original"), catalog.path()).unwrap();
            assert!(catalog.verify().is_err());
        }
    }
}
