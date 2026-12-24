//! Read-only compatibility for previously materialized tool homes.
use std::{
    fs,
    path::{Path, PathBuf},
};
use vibe_protocol::ProfileId;

#[derive(Debug, Clone)]
pub(crate) struct PrivateProfileStore {
    root: PathBuf,
}

impl PrivateProfileStore {
    pub(crate) const fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub(crate) fn materialized_homes(
        &self,
        profile_id: ProfileId,
    ) -> Result<Vec<PathBuf>, PrivateProfileError> {
        let root = self.root.join(profile_id.to_string());
        verify_private_directory(&self.root)?;
        verify_private_directory(&root)?;
        let mut homes = Vec::new();
        for entry in fs::read_dir(root)
            .map_err(|_| PrivateProfileError::Io)?
            .take(1024)
        {
            let entry = entry.map_err(|_| PrivateProfileError::Io)?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|value| value.strip_prefix("home-"))
                .and_then(|value| value.parse::<u64>().ok())
                .is_none()
            {
                continue;
            }
            let path = entry.path();
            verify_private_directory(&path)?;
            homes.push(path);
        }
        homes.sort();
        Ok(homes)
    }
}

fn verify_private_directory(path: &Path) -> Result<(), PrivateProfileError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| PrivateProfileError::Io)?;
    if unsafe_link(&metadata) || !metadata.is_dir() {
        return Err(PrivateProfileError::UnsafePath);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.permissions().mode() & 0o777 != 0o700
            || metadata.uid() != nix::unistd::Uid::effective().as_raw()
        {
            return Err(PrivateProfileError::UnsafePath);
        }
    }
    Ok(())
}

fn unsafe_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum PrivateProfileError {
    #[error("private profile path is unsafe")]
    UnsafePath,
    #[error("private profile I/O failed")]
    Io,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_homes_remain_discoverable_without_writing_configuration() {
        let directory = tempfile::tempdir().expect("temp");
        let root = directory.path().join("profiles");
        let id = ProfileId::new();
        fs::create_dir(&root).expect("root");
        fs::create_dir(root.join(id.to_string())).expect("profile");
        fs::create_dir(root.join(id.to_string()).join("home-1")).expect("home");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                &root,
                &root.join(id.to_string()),
                &root.join(id.to_string()).join("home-1"),
            ] {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("permissions");
            }
        }
        let homes = PrivateProfileStore::new(root)
            .materialized_homes(id)
            .expect("homes");
        assert_eq!(homes.len(), 1);
        assert!(homes[0].ends_with("home-1"));
    }
}
