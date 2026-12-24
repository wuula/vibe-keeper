//! Owner-private native configuration files and immutable per-launch homes.
use crate::PlatformError;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;
use vibe_protocol::{MAX_MODEL_CONFIG_BYTES, OperationId, ToolKind};

const MAX_HOMES: usize = 1024;

mod claude_preferences;
mod codex_catalog;
mod codex_trust;
pub use codex_catalog::MaterializedCodexCatalog;

/// Private command-level settings, deliberately outside native Home discovery.
pub struct MaterializedClaudeSettings {
    root: PathBuf,
    directory: PathBuf,
    config: zeroize::Zeroizing<String>,
}
impl std::fmt::Debug for MaterializedClaudeSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MaterializedClaudeSettings([REDACTED])")
    }
}
impl MaterializedClaudeSettings {
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.directory.join("settings.json")
    }

    /// # Errors
    /// Rejects modified bytes, unsafe permissions, links and directory replacements.
    pub fn verify(&self) -> Result<(), PlatformError> {
        for directory in [
            &self.root,
            &self.root.join("claude-overrides"),
            &self.directory,
        ] {
            verify_private(directory, true)?;
        }
        if self.directory.canonicalize().map_err(|_| unsafe_config())? != self.directory {
            return Err(unsafe_config());
        }
        let actual = zeroize::Zeroizing::new(read_private(&self.path())?);
        if actual.as_str() != self.config.as_str() {
            return Err(unsafe_config());
        }
        Ok(())
    }
}

/// Owner-private, generated native home with expected configuration bytes. It never deletes history.
pub struct MaterializedModelHome {
    root: PathBuf,
    home: PathBuf,
    tool: ToolKind,
    config: zeroize::Zeroizing<String>,
    catalog: Option<zeroize::Zeroizing<String>>,
    operation: OperationId,
}
impl std::fmt::Debug for MaterializedModelHome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MaterializedModelHome([REDACTED])")
    }
}
impl MaterializedModelHome {
    #[must_use]
    pub const fn operation(&self) -> OperationId {
        self.operation
    }

    /// Binds the retained bytes and canonical location, without exporting configuration content.
    /// # Errors
    /// Rejects changed private files and non-UTF-8 locations.
    pub fn recovery_digest(&self) -> Result<[u8; 32], PlatformError> {
        use sha2::{Digest, Sha256};
        self.verify()?;
        let location = self.home.to_str().ok_or_else(unsafe_config)?;
        let bytes = zeroize::Zeroizing::new(
            serde_json::to_vec(&(
                "vk-stopped-home-v1",
                location,
                self.config.as_str(),
                self.catalog.as_deref().map(String::as_str),
            ))
            .map_err(|_| unsafe_config())?,
        );
        Ok(Sha256::digest(&*bytes).into())
    }
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.home
    }

    /// # Errors
    /// Rejects changed directories, links/permissions or configuration bytes before a native spawn.
    pub fn verify(&self) -> Result<(), PlatformError> {
        for path in [
            &self.root,
            &self.root.join("homes"),
            &self.root.join("homes").join(tool_directory(self.tool)),
            &self.home,
        ] {
            verify_private(path, true)?;
        }
        if self.home.canonicalize().map_err(|_| unsafe_config())? != self.home {
            return Err(unsafe_config());
        }
        let actual =
            zeroize::Zeroizing::new(read_private(&self.home.join(config_filename(self.tool)))?);
        if actual.as_str() != self.config.as_str() {
            return Err(unsafe_config());
        }
        if let Some(expected) = &self.catalog {
            let actual =
                zeroize::Zeroizing::new(read_private(&self.home.join("model-catalog.json"))?);
            if actual.as_str() != expected.as_str() {
                return Err(unsafe_config());
            }
        }
        Ok(())
    }

    /// Adds the fixed-name, keyless catalog before native spawn; existing files are never replaced.
    /// # Errors
    /// Rejects non-Codex homes, changed/unsafe files and oversized or already-present attachments.
    pub fn with_codex_catalog(mut self, catalog: &str) -> Result<Self, PlatformError> {
        self.verify()?;
        if self.tool != ToolKind::Codex || self.catalog.is_some() {
            return Err(unsafe_config());
        }
        write_new(&self.home.join("model-catalog.json"), catalog)?;
        self.catalog = Some(zeroize::Zeroizing::new(catalog.to_owned()));
        self.verify()?;
        Ok(self)
    }
}

#[derive(Debug, Clone)]
pub struct ModelConfigFiles {
    root: PathBuf,
}

impl ModelConfigFiles {
    /// Creates settings for native --settings without registering another native Home.
    /// # Errors
    /// Rejects unsafe paths, reused operations, capacity and private I/O failures.
    pub fn materialize_claude_override(
        &self,
        operation: OperationId,
        config: &str,
    ) -> Result<MaterializedClaudeSettings, PlatformError> {
        let overrides = self.directory("claude-overrides", true)?;
        if fs::read_dir(&overrides)
            .map_err(|_| unsafe_config())?
            .take(MAX_HOMES)
            .count()
            >= MAX_HOMES
        {
            return Err(unsafe_config());
        }
        let directory = overrides.join(operation.to_string());
        // A settings artifact cannot reuse a previous operation's directory.
        if fs::symlink_metadata(&directory).is_ok() {
            return Err(unsafe_config());
        }
        private_directory(&directory)?;
        write_new(&directory.join("settings.json"), config)?;
        let result = MaterializedClaudeSettings {
            root: self.root.canonicalize().map_err(|_| unsafe_config())?,
            directory: directory.canonicalize().map_err(|_| unsafe_config())?,
            config: zeroize::Zeroizing::new(config.to_owned()),
        };
        result.verify()?;
        Ok(result)
    }

    /// Creates a fresh private home retaining expected bytes for subsequent spawn verification.
    /// # Errors
    /// Rejects unsafe sources, reused operations and all ordinary materialization failures.
    pub fn materialize_checked(
        &self,
        tool: ToolKind,
        operation: OperationId,
        config: &str,
    ) -> Result<MaterializedModelHome, PlatformError> {
        let home = self.materialize(tool, operation, config)?;
        let result = MaterializedModelHome {
            root: self.root.canonicalize().map_err(|_| unsafe_config())?,
            home,
            tool,
            config: zeroize::Zeroizing::new(config.to_owned()),
            catalog: None,
            operation,
        };
        result.verify()?;
        Ok(result)
    }
    #[must_use]
    pub const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// Reopens only a registered stopped Codex home, preserving all native history.
    /// # Errors
    /// Refuses missing/unsafe files, location changes and any retained-byte mismatch.
    pub fn reopen_codex_checked(
        &self,
        operation: OperationId,
        expected: [u8; 32],
    ) -> Result<MaterializedModelHome, PlatformError> {
        verify_private(&self.root, true)?;
        let root = self.root.canonicalize().map_err(|_| unsafe_config())?;
        let home = root.join("homes").join("codex").join(operation.to_string());
        // Check every directory before reading through the path.
        for directory in [&root.join("homes"), &root.join("homes/codex"), &home] {
            verify_private(directory, true)?;
        }
        let result = MaterializedModelHome {
            root,
            config: zeroize::Zeroizing::new(read_private(&home.join("config.toml"))?),
            catalog: Some(zeroize::Zeroizing::new(read_private(
                &home.join("model-catalog.json"),
            )?)),
            home,
            tool: ToolKind::Codex,
            operation,
        };
        if result.recovery_digest()? != expected {
            return Err(unsafe_config());
        }
        Ok(result)
    }

    /// Predicts only the fixed attachment location; materialization still verifies the private root.
    #[must_use]
    pub fn codex_catalog_path(&self, operation: OperationId) -> PathBuf {
        self.root
            .join("homes")
            .join("codex")
            .join(operation.to_string())
            .join("model-catalog.json")
    }

    fn directory(&self, name: &str, create: bool) -> Result<PathBuf, PlatformError> {
        if !self.root.is_absolute() {
            return Err(unsafe_config());
        }
        if create {
            private_directory(&self.root)?;
        } else {
            verify_private(&self.root, true)?;
        }
        let directory = self.root.join(name);
        if create {
            private_directory(&directory)?;
        } else {
            verify_private(&directory, true)?;
        }
        Ok(directory)
    }

    /// Writes a new immutable source before its metadata can be committed.
    /// # Errors
    /// Rejects unsafe paths, existing files, oversized data or private I/O failures.
    pub fn stage(&self, id: Uuid, config: &str) -> Result<(), PlatformError> {
        let path = self.directory("files", true)?.join(id.to_string());
        write_new(&path, config)
    }

    /// Reads only a generated source identifier; callers cannot supply paths.
    /// # Errors
    /// Rejects non-private files, links/reparse points, oversized or invalid UTF-8 data.
    pub fn read(&self, id: Uuid) -> Result<String, PlatformError> {
        let path = self.directory("files", false)?.join(id.to_string());
        read_private(&path)
    }

    /// Removes only a private source file, never a running tool's home.
    /// # Errors
    /// Rejects changed paths or failed removal.
    pub fn remove(&self, id: Uuid) -> Result<(), PlatformError> {
        let path = self.directory("files", false)?.join(id.to_string());
        verify_private(&path, false)?;
        fs::remove_file(path).map_err(|_| unsafe_config())
    }

    /// Creates a fresh home for this operation. No existing native file is overwritten.
    /// # Errors
    /// Rejects reused operations, unsafe paths, capacity and private I/O failures.
    pub fn materialize(
        &self,
        tool: ToolKind,
        operation: OperationId,
        config: &str,
    ) -> Result<PathBuf, PlatformError> {
        let homes = self.directory("homes", true)?;
        let tool_root = homes.join(tool_directory(tool));
        private_directory(&tool_root)?;
        if fs::read_dir(&tool_root)
            .map_err(|_| unsafe_config())?
            .take(MAX_HOMES)
            .count()
            >= MAX_HOMES
        {
            return Err(unsafe_config());
        }
        let home = tool_root.join(operation.to_string());
        if fs::symlink_metadata(&home).is_ok() {
            return Err(unsafe_config());
        }
        private_directory(&home)?;
        if let Err(error) = write_new(&home.join(config_filename(tool)), config) {
            let _ = fs::remove_dir(&home);
            return Err(error);
        }
        home.canonicalize().map_err(|_| unsafe_config())
    }

    /// Returns retained homes, independently of deleted source configuration metadata.
    /// # Errors
    /// Rejects unsafe roots or directory enumeration failures.
    pub fn homes(&self, tool: ToolKind) -> Result<Vec<PathBuf>, PlatformError> {
        let path = self.root.join("homes").join(tool_directory(tool));
        if fs::symlink_metadata(&self.root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || fs::symlink_metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(Vec::new());
        }
        // Discovery reads no credentials. A path must still be a real directory at every level.
        for directory in [&self.root, &self.root.join("homes"), &path] {
            verify_real(directory, true)?;
        }
        let mut result = Vec::new();
        for entry in fs::read_dir(path)
            .map_err(|_| unsafe_config())?
            .take(MAX_HOMES + 1)
        {
            let entry = entry.map_err(|_| unsafe_config())?;
            if entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<Uuid>().ok())
                .is_none()
            {
                continue;
            }
            let home = entry.path();
            verify_real(&home, true)?;
            result.push(home.canonicalize().map_err(|_| unsafe_config())?);
        }
        if result.len() > MAX_HOMES {
            return Err(unsafe_config());
        }
        result.sort();
        Ok(result)
    }
}

pub(crate) const fn tool_directory(tool: ToolKind) -> &'static str {
    tool.as_str()
}

#[must_use]
pub const fn config_filename(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::Codex => "config.toml",
        ToolKind::Claude | ToolKind::Antigravity => "settings.json",
        ToolKind::Pi => "models.json",
    }
}

fn unsafe_config() -> PlatformError {
    PlatformError::unavailable("model configuration file is unavailable or not private")
}

pub(crate) fn verify_real(path: &Path, directory: bool) -> Result<fs::Metadata, PlatformError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| unsafe_config())?;
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(unsafe_config());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(unsafe_config());
        }
    }
    Ok(metadata)
}

pub(crate) fn verify_private(path: &Path, directory: bool) -> Result<(), PlatformError> {
    #[cfg(unix)]
    let metadata = verify_real(path, directory)?;
    #[cfg(unix)]
    verify_owner_mode(&metadata, directory)?;
    #[cfg(not(unix))]
    verify_real(path, directory)?;
    #[cfg(target_os = "windows")]
    windows_acl(path, false)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn verify_owner_mode(
    metadata: &fs::Metadata,
    directory: bool,
) -> Result<(), PlatformError> {
    use std::os::unix::fs::MetadataExt;
    if metadata.uid() != nix::unistd::Uid::effective().as_raw()
        || metadata.mode() & 0o777 != if directory { 0o700 } else { 0o600 }
        || (!directory && metadata.nlink() != 1)
    {
        return Err(unsafe_config());
    }
    Ok(())
}

pub(crate) fn private_directory(path: &Path) -> Result<(), PlatformError> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {
            #[cfg(target_os = "windows")]
            windows_acl(path, true)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unsafe_config()),
    }
    verify_private(path, true)
}

pub(crate) fn write_new(path: &Path, config: &str) -> Result<(), PlatformError> {
    if config.len() > MAX_MODEL_CONFIG_BYTES {
        return Err(unsafe_config());
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|_| unsafe_config())?;
    let result = (|| {
        #[cfg(target_os = "windows")]
        crate::windows::private_files::claim_from_administrators(path)?;
        verify_private(path, false)?;
        file.write_all(config.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| unsafe_config())
    })();
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(path);
    }
    result
}

pub(crate) fn read_private(path: &Path) -> Result<String, PlatformError> {
    verify_private(path, false)?;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NOFOLLOW);
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).map_err(|_| unsafe_config())?;
    let metadata = file.metadata().map_err(|_| unsafe_config())?;
    #[cfg(unix)]
    verify_owner_mode(&metadata, false)?;
    if !metadata.is_file() || metadata.len() > MAX_MODEL_CONFIG_BYTES as u64 {
        return Err(unsafe_config());
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(unsafe_config());
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_MODEL_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unsafe_config())?;
    if bytes.len() > MAX_MODEL_CONFIG_BYTES {
        return Err(unsafe_config());
    }
    String::from_utf8(bytes).map_err(|_| unsafe_config())
}

#[cfg(target_os = "windows")]
pub(crate) fn windows_acl(path: &Path, create: bool) -> Result<(), PlatformError> {
    use base64::Engine;
    let path = path.to_str().ok_or_else(unsafe_config)?.replace('\'', "''");
    let prefix = format!(
        "$ErrorActionPreference='Stop'; $p='{path}'; $sid=[System.Security.Principal.WindowsIdentity]::GetCurrent().User;"
    );
    let body = if create {
        "$a=New-Object System.Security.AccessControl.DirectorySecurity; $a.SetOwner($sid); $a.SetAccessRuleProtection($true,$false); foreach($s in @($sid,[System.Security.Principal.SecurityIdentifier]::new('S-1-5-18'))){ $r=[System.Security.AccessControl.FileSystemAccessRule]::new($s,'FullControl','ContainerInherit,ObjectInherit','None','Allow'); $a.AddAccessRule($r) }; Set-Acl -LiteralPath $p -AclObject $a;"
    } else {
        "$a=Get-Acl -LiteralPath $p; if($a.GetOwner([System.Security.Principal.SecurityIdentifier]).Value -ne $sid.Value){exit 2}; $ok=$false; foreach($r in $a.GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier])){ if($r.AccessControlType -eq 'Allow'){if($r.IdentityReference.Value -notin @($sid.Value,'S-1-5-18')){exit 2}; if($r.IdentityReference.Value -eq $sid.Value){$ok=$true}} }; if(-not $ok){exit 2};"
    };
    let script = format!("{prefix}{body}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    let executable = PathBuf::from(std::env::var_os("SystemRoot").ok_or_else(unsafe_config)?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let mut command = std::process::Command::new(executable);
    crate::configure_background_command(&mut command);
    let status = command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|_| unsafe_config())?;
    if status.success() {
        Ok(())
    } else {
        Err(unsafe_config())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_override_is_not_discovered_as_a_home_and_rejects_tampering() {
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let original = files
            .materialize_checked(ToolKind::Claude, OperationId::new(), "original")
            .unwrap();
        let operation = OperationId::new();
        let settings = files
            .materialize_claude_override(operation, "private-target")
            .unwrap();
        assert_eq!(files.homes(ToolKind::Claude).unwrap(), [original.path()]);
        assert!(!format!("{settings:?}").contains("private-target"));
        assert!(
            files
                .materialize_claude_override(operation, "replacement")
                .is_err()
        );
        settings.verify().unwrap();
        fs::write(settings.path(), "changed").unwrap();
        assert!(settings.verify().is_err());
        fs::write(settings.path(), "private-target").unwrap();
        settings.verify().unwrap();
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::set_permissions(settings.path(), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(settings.verify().is_err());
            fs::set_permissions(settings.path(), fs::Permissions::from_mode(0o600)).unwrap();
            fs::rename(settings.path(), settings.directory.join("original")).unwrap();
            symlink(settings.directory.join("original"), settings.path()).unwrap();
            assert!(settings.verify().is_err());
        }
    }

    #[test]
    fn durable_reopen_requires_registered_bytes_and_never_creates_or_copies_a_home() {
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let operation = OperationId::new();
        let home = files
            .materialize_checked(ToolKind::Codex, operation, "synthetic keyless config")
            .unwrap()
            .with_codex_catalog("synthetic catalog")
            .unwrap();
        fs::write(
            home.path().join("native-history"),
            "untouched synthetic history",
        )
        .unwrap();
        let path = home.path().to_owned();
        let digest = home.recovery_digest().unwrap();
        drop(home);
        let reopened = files.reopen_codex_checked(operation, digest).unwrap();
        assert_eq!(reopened.path(), path);
        assert!(
            files
                .reopen_codex_checked(OperationId::new(), digest)
                .is_err()
        );
        assert!(files.reopen_codex_checked(operation, [0; 32]).is_err());
        fs::write(path.join("model-catalog.json"), "changed").unwrap();
        assert!(files.reopen_codex_checked(operation, digest).is_err());
        assert_eq!(
            fs::read_to_string(path.join("native-history")).unwrap(),
            "untouched synthetic history"
        );
    }
    #[cfg(unix)]
    #[test]
    fn durable_reopen_rejects_permission_link_and_location_drift() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let operation = OperationId::new();
        let home = files
            .materialize_checked(ToolKind::Codex, operation, "synthetic")
            .unwrap()
            .with_codex_catalog("catalog")
            .unwrap();
        let digest = home.recovery_digest().unwrap();
        let path = home.path().to_owned();
        drop(home);
        let config = path.join("config.toml");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(files.reopen_codex_checked(operation, digest).is_err());
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        let original = path.join("original-config");
        fs::rename(&config, &original).unwrap();
        symlink(&original, &config).unwrap();
        assert!(files.reopen_codex_checked(operation, digest).is_err());
        fs::remove_file(&config).unwrap();
        fs::rename(original, config).unwrap();
        let moved = root.path().join("moved");
        fs::rename(root.path().join("configs"), &moved).unwrap();
        let moved = ModelConfigFiles::new(moved);
        assert!(moved.reopen_codex_checked(operation, digest).is_err());
    }

    #[test]
    fn checked_catalog_uses_fixed_private_path_and_detects_changes_without_deleting_history() {
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().canonicalize().unwrap().join("configs"));
        let operation = OperationId::new();
        let home = files
            .materialize_checked(ToolKind::Codex, operation, "synthetic")
            .unwrap()
            .with_codex_catalog("synthetic catalog")
            .unwrap();
        assert_eq!(
            files.codex_catalog_path(operation),
            home.path().join("model-catalog.json")
        );
        home.verify().unwrap();
        fs::write(home.path().join("native-history"), "synthetic history").unwrap();
        fs::write(home.path().join("model-catalog.json"), "changed").unwrap();
        assert!(home.verify().is_err());
        let path = home.path().to_path_buf();
        drop(home);
        assert_eq!(
            fs::read_to_string(path.join("native-history")).unwrap(),
            "synthetic history"
        );
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "synthetic")
            .unwrap();
        let path = home.path().join("model-catalog.json");
        fs::write(&path, "existing attachment").unwrap();
        assert!(home.with_codex_catalog("replacement").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), "existing attachment");
    }

    #[cfg(unix)]
    #[test]
    fn checked_catalog_rejects_links_public_permissions_and_oversized_content() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(root.path().join("configs"));
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "synthetic")
            .unwrap()
            .with_codex_catalog("synthetic catalog")
            .unwrap();
        let path = home.path().join("model-catalog.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(home.verify().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        home.verify().unwrap();
        let original = root.path().join("original-catalog");
        fs::rename(&path, &original).unwrap();
        symlink(&original, &path).unwrap();
        assert!(home.verify().is_err());
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "synthetic")
            .unwrap();
        let path = home.path().join("model-catalog.json");
        assert!(
            home.with_codex_catalog(&"a".repeat(MAX_MODEL_CONFIG_BYTES + 1))
                .is_err()
        );
        assert!(!path.exists());
    }

    #[test]
    fn checked_home_detects_changed_bytes_and_retains_native_history_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("configs"));
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "synthetic config")
            .unwrap();
        let path = home.path().to_path_buf();
        home.verify().unwrap();
        fs::write(path.join("native-history"), "synthetic history").unwrap();
        fs::write(path.join("config.toml"), "changed").unwrap();
        assert!(home.verify().is_err());
        assert!(!format!("{home:?}").contains("synthetic"));
        drop(home);
        assert_eq!(
            fs::read_to_string(path.join("native-history")).unwrap(),
            "synthetic history"
        );
    }

    #[cfg(unix)]
    #[test]
    fn checked_home_rejects_configuration_links_permissions_and_home_links() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("configs"));
        let home = files
            .materialize_checked(ToolKind::Codex, OperationId::new(), "synthetic")
            .unwrap();
        let path = home.path().join("config.toml");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(home.verify().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let original = dir.path().join("original");
        fs::rename(&path, &original).unwrap();
        symlink(&original, &path).unwrap();
        assert!(home.verify().is_err());
        fs::remove_file(&path).unwrap();
        fs::rename(&original, &path).unwrap();
        home.verify().unwrap();
        let moved = dir.path().join("moved-home");
        fs::rename(home.path(), &moved).unwrap();
        symlink(&moved, home.path()).unwrap();
        assert!(home.verify().is_err());
    }

    #[test]
    fn per_launch_homes_are_independent_and_survive_source_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("configs"));
        let id = Uuid::new_v4();
        files.stage(id, "private config").unwrap();
        assert_eq!(files.read(id).unwrap(), "private config");
        let operation = OperationId::new();
        let home = files
            .materialize(ToolKind::Codex, operation, "private config")
            .unwrap();
        assert!(
            files
                .materialize(ToolKind::Codex, operation, "changed")
                .is_err()
        );
        files.remove(id).unwrap();
        assert_eq!(files.homes(ToolKind::Codex).unwrap(), vec![home.clone()]);
        assert_eq!(
            fs::read_to_string(home.join("config.toml")).unwrap(),
            "private config"
        );
        assert!(files.homes(ToolKind::Claude).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn public_files_symlinks_hardlinks_and_replaced_roots_are_rejected() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let files = ModelConfigFiles::new(dir.path().join("configs"));
        let id = Uuid::new_v4();
        files.stage(id, "secret").unwrap();
        let path = files.root.join("files").join(id.to_string());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(files.read(id).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fs::hard_link(&path, dir.path().join("hardlink")).unwrap();
        assert!(files.read(id).is_err());
        fs::remove_file(dir.path().join("hardlink")).unwrap();
        let target = dir.path().join("target");
        fs::rename(&path, &target).unwrap();
        symlink(&target, &path).unwrap();
        assert!(files.read(id).is_err());
        assert!(files.remove(id).is_err());
        let other = dir.path().join("moved");
        fs::rename(&files.root, &other).unwrap();
        symlink(&other, &files.root).unwrap();
        assert!(files.stage(Uuid::new_v4(), "changed").is_err());
        assert_eq!(fs::read_to_string(target).unwrap(), "secret");
    }
}
