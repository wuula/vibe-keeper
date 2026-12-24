//! ADR0439: scratch texts kept in the Service's application directory, and "save as" to a path
//! the user chose in the Desktop's system save panel. Content is never logged.
use super::{
    ApiError, ErrorCode, PathBuf, ServiceState, internal_error, invalid_request, platform_api_error,
};
use vibe_protocol::{
    SCRATCH_MAX_ITEMS, ScratchContent, ScratchDeleteResult, ScratchItem, ScratchList,
    ScratchRequest, ScratchWriteRequest, ScratchWriteResult, WORKSPACE_WRITE_MAX_BYTES,
    WorkspaceSaveAsRequest, WorkspaceSaveAsResult,
};

/// One scratch or save-as write at a time.
static SCRATCH_WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const SCRATCH_DIRECTORY: &str = "scratch";

fn scratch_name(index: u32) -> String {
    format!("untitled-{index}.txt")
}

fn checked_index(index: u32) -> Result<u32, ApiError> {
    if (1..=SCRATCH_MAX_ITEMS).contains(&index) {
        Ok(index)
    } else {
        Err(invalid_request("scratch index is out of range"))
    }
}

/// UTF-8 text without NUL within the editor's save limit.
fn decoded_text(content_base64: &str) -> Result<Vec<u8>, ApiError> {
    use base64::Engine as _;
    let content = base64::engine::general_purpose::STANDARD
        .decode(content_base64)
        .map_err(|_| invalid_request("content is not valid base64"))?;
    if content.len() > WORKSPACE_WRITE_MAX_BYTES
        || content.contains(&0)
        || std::str::from_utf8(&content).is_err()
    {
        return Err(invalid_request(
            "content must be UTF-8 text within the save limit",
        ));
    }
    Ok(content)
}

fn not_found() -> ApiError {
    ApiError::new(ErrorCode::NotFound, "scratch text was not found", false)
}

impl ServiceState {
    fn scratch_directory(&self) -> PathBuf {
        self.state_root.join(SCRATCH_DIRECTORY)
    }

    /// ADR0440: the scratch folder as a workspace root path, created on first use.
    pub(in crate::workspace) fn scratch_root_path(&self) -> Result<PathBuf, ApiError> {
        let directory = self.scratch_directory();
        Self::ensure_scratch_directory(&directory)?;
        let canonical = directory.canonicalize().map_err(|_| internal_error())?;
        vibe_platform::workspace_file_path(&canonical, "").map_err(platform_api_error)
    }

    /// ADR0440: the pinned scratch root shown first in the workspace.
    pub(in crate::workspace) fn scratch_root(&self) -> vibe_protocol::WorkspaceRoot {
        let resolved = self.scratch_root_path();
        vibe_protocol::WorkspaceRoot {
            id: vibe_protocol::SCRATCH_ROOT_ID,
            available: resolved.is_ok(),
            path: resolved.unwrap_or_else(|_| self.scratch_directory()),
            added_at_ms: 0,
            scratch: true,
        }
    }

    /// Creates the private scratch folder; a symbolic link or non-folder there is refused.
    fn ensure_scratch_directory(directory: &std::path::Path) -> Result<(), ApiError> {
        match std::fs::symlink_metadata(directory) {
            Ok(metadata) if metadata.is_dir() => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = std::fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    builder.mode(0o700);
                }
                builder.create(directory).map_err(|_| internal_error())
            }
            // A link, a file or an unreadable entry is never used as the scratch folder.
            Ok(_) | Err(_) => Err(internal_error()),
        }
    }

    pub(in crate::workspace) async fn scratch_list(&self) -> Result<ScratchList, ApiError> {
        let directory = self.scratch_directory();
        tokio::task::spawn_blocking(move || {
            let entries = match std::fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(ScratchList { items: Vec::new() });
                }
                Err(_) => return Err(internal_error()),
            };
            let mut items = Vec::new();
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(index) = name
                    .to_str()
                    .and_then(|name| name.strip_prefix("untitled-"))
                    .and_then(|rest| rest.strip_suffix(".txt"))
                    .and_then(|digits| digits.parse::<u32>().ok())
                    .filter(|index| {
                        checked_index(*index).is_ok()
                            && scratch_name(*index) == name.to_string_lossy()
                    })
                else {
                    continue;
                };
                // Only regular files count; links and folders are ignored.
                let Ok(metadata) = std::fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if metadata.is_file() {
                    items.push(ScratchItem {
                        index,
                        size: metadata.len(),
                    });
                }
            }
            items.sort_by_key(|item| item.index);
            Ok(ScratchList { items })
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(in crate::workspace) async fn scratch_read(
        &self,
        request: ScratchRequest,
    ) -> Result<ScratchContent, ApiError> {
        use base64::Engine as _;
        let index = checked_index(request.index)?;
        let path = self.scratch_directory().join(scratch_name(index));
        tokio::task::spawn_blocking(move || {
            let metadata = std::fs::symlink_metadata(&path).map_err(|_| not_found())?;
            if !metadata.is_file() {
                return Err(not_found());
            }
            if metadata.len() > WORKSPACE_WRITE_MAX_BYTES as u64 {
                return Err(invalid_request("scratch text exceeds the save limit"));
            }
            let content = std::fs::read(&path).map_err(|_| not_found())?;
            Ok(ScratchContent {
                index,
                content_base64: base64::engine::general_purpose::STANDARD.encode(content),
            })
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(in crate::workspace) async fn scratch_write(
        &self,
        request: ScratchWriteRequest,
    ) -> Result<ScratchWriteResult, ApiError> {
        let index = checked_index(request.index)?;
        let content = decoded_text(&request.content_base64)?;
        let directory = self.scratch_directory();
        let _writing = SCRATCH_WRITES.lock().await;
        tokio::task::spawn_blocking(move || {
            Self::ensure_scratch_directory(&directory)?;
            vibe_platform::write_file_atomic_creating(
                &directory.join(scratch_name(index)),
                &content,
                true,
            )
            .map_err(platform_api_error)?;
            Ok(ScratchWriteResult {
                size: content.len() as u64,
            })
        })
        .await
        .map_err(|_| internal_error())?
    }

    pub(in crate::workspace) async fn scratch_delete(
        &self,
        request: ScratchRequest,
    ) -> Result<ScratchDeleteResult, ApiError> {
        let index = checked_index(request.index)?;
        let path = self.scratch_directory().join(scratch_name(index));
        let _writing = SCRATCH_WRITES.lock().await;
        tokio::task::spawn_blocking(move || match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_file() => std::fs::remove_file(&path)
                .map(|()| ScratchDeleteResult { deleted: true })
                .map_err(|_| internal_error()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ScratchDeleteResult { deleted: false })
            }
            Ok(_) | Err(_) => Err(internal_error()),
        })
        .await
        .map_err(|_| internal_error())?
    }

    /// ADR0439: the path comes from the Desktop's system save panel, which already confirmed
    /// replacing an existing file.
    pub(in crate::workspace) async fn workspace_save_as(
        &self,
        request: WorkspaceSaveAsRequest,
    ) -> Result<WorkspaceSaveAsResult, ApiError> {
        let content = decoded_text(&request.content_base64)?;
        let path = request.path;
        if !path.is_absolute() || path.file_name().is_none() {
            return Err(invalid_request("save path must be an absolute file path"));
        }
        let _writing = SCRATCH_WRITES.lock().await;
        tokio::task::spawn_blocking(move || {
            vibe_platform::write_file_atomic_creating(&path, &content, false)
                .map_err(platform_api_error)?;
            Ok(WorkspaceSaveAsResult {
                path,
                size: content.len() as u64,
            })
        })
        .await
        .map_err(|_| internal_error())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;

    async fn server(temporary: &tempfile::TempDir, name: &str) -> crate::ServiceServer {
        let config = crate::ServiceConfig::isolated(
            temporary.path().join("state"),
            crate::LocalEndpoint::parse(name).unwrap(),
        );
        crate::ServiceServer::bind(
            std::sync::Arc::new(vibe_platform::testing::FakePlatform::new()),
            &config,
        )
        .await
        .unwrap()
    }
    fn encode(text: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(text)
    }

    #[tokio::test]
    async fn scratch_texts_write_read_list_and_delete_privately() {
        let temporary = tempfile::tempdir().unwrap();
        let server = server(&temporary, "scratch-texts").await;
        let state = &server.state;
        assert_eq!(state.scratch_list().await.unwrap().items, vec![]);
        let write = |index: u32, text: &[u8]| ScratchWriteRequest {
            index,
            content_base64: encode(text),
        };
        assert_eq!(
            state
                .scratch_write(write(3, "第三".as_bytes()))
                .await
                .unwrap()
                .size,
            6
        );
        state.scratch_write(write(1, b"one")).await.unwrap();
        state.scratch_write(write(1, b"one, again")).await.unwrap();
        let list = state.scratch_list().await.unwrap().items;
        assert_eq!(
            list,
            vec![
                ScratchItem { index: 1, size: 10 },
                ScratchItem { index: 3, size: 6 }
            ]
        );
        let read = state
            .scratch_read(ScratchRequest { index: 1 })
            .await
            .unwrap();
        assert_eq!(read.content_base64, encode(b"one, again"));
        let directory = temporary.path().join("state").join("scratch");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                std::fs::metadata(directory.join("untitled-1.txt"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        // Unrelated or malformed names are not scratch texts.
        std::fs::write(directory.join("untitled-01.txt"), "x").unwrap();
        std::fs::write(directory.join("notes.txt"), "x").unwrap();
        std::fs::write(directory.join("untitled-1001.txt"), "x").unwrap();
        assert_eq!(state.scratch_list().await.unwrap().items.len(), 2);
        assert!(
            state
                .scratch_delete(ScratchRequest { index: 3 })
                .await
                .unwrap()
                .deleted
        );
        assert!(
            !state
                .scratch_delete(ScratchRequest { index: 3 })
                .await
                .unwrap()
                .deleted
        );
        assert_eq!(
            state
                .scratch_read(ScratchRequest { index: 3 })
                .await
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        // Out-of-range indexes and non-text content are refused without writing.
        for index in [0, SCRATCH_MAX_ITEMS + 1] {
            assert_eq!(
                state
                    .scratch_write(write(index, b"x"))
                    .await
                    .unwrap_err()
                    .code,
                ErrorCode::InvalidRequest
            );
        }
        for bad in [
            &b"a\0b"[..],
            &[0xff, 0xfe][..],
            &vec![b'a'; WORKSPACE_WRITE_MAX_BYTES + 1][..],
        ] {
            assert_eq!(
                state.scratch_write(write(2, bad)).await.unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
        assert!(!directory.join("untitled-2.txt").exists());
    }

    #[tokio::test]
    async fn scratch_folder_is_a_pinned_browsable_root_that_cannot_be_removed() {
        let temporary = tempfile::tempdir().unwrap();
        let server = server(&temporary, "scratch-root").await;
        let state = &server.state;
        let roots = state.workspace_roots().unwrap().roots;
        assert_eq!(roots.len(), 1);
        let scratch = &roots[0];
        assert!(scratch.scratch && scratch.available);
        assert_eq!(scratch.id, vibe_protocol::SCRATCH_ROOT_ID);
        assert_eq!(
            scratch.path,
            temporary
                .path()
                .join("state/scratch")
                .canonicalize()
                .unwrap()
        );
        state
            .scratch_write(ScratchWriteRequest {
                index: 2,
                content_base64: encode(b"listed"),
            })
            .await
            .unwrap();
        let target = vibe_protocol::WorkspaceTarget::Root {
            root_id: vibe_protocol::SCRATCH_ROOT_ID,
        };
        let files = state
            .workspace_files(vibe_protocol::WorkspaceFileRequest {
                target,
                relative_path: String::new(),
                offset: None,
                limit: None,
                hide_noise: None,
                refresh: Some(true),
                snapshot_id: None,
            })
            .await
            .unwrap();
        assert_eq!(
            files
                .entries
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>(),
            vec!["untitled-2.txt"]
        );
        assert_eq!(
            state
                .workspace_root_remove(vibe_protocol::SCRATCH_ROOT_ID)
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        assert!(state.workspace_roots().unwrap().roots[0].scratch);
    }

    #[tokio::test]
    async fn save_as_creates_or_replaces_only_regular_files_at_absolute_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let server = server(&temporary, "scratch-save-as").await;
        let state = &server.state;
        let folder = temporary.path().join("out");
        std::fs::create_dir_all(&folder).unwrap();
        let save = |path: PathBuf, text: &[u8]| WorkspaceSaveAsRequest {
            path,
            content_base64: encode(text),
        };
        let target = folder.join("note.txt");
        let saved = state
            .workspace_save_as(save(target.clone(), b"hello"))
            .await
            .unwrap();
        assert_eq!((saved.path.clone(), saved.size), (target.clone(), 5));
        state
            .workspace_save_as(save(target.clone(), b"replaced"))
            .await
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"replaced");
        assert_eq!(
            state
                .workspace_save_as(save("relative.txt".into(), b"x"))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        assert!(
            state
                .workspace_save_as(save(folder.join("missing/a.txt"), b"x"))
                .await
                .is_err()
        );
        assert!(
            state
                .workspace_save_as(save(folder.clone(), b"x"))
                .await
                .is_err()
        );
        assert_eq!(
            state
                .workspace_save_as(save(folder.join("b.txt"), b"a\0"))
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        #[cfg(unix)]
        {
            let outside = temporary.path().join("outside.txt");
            std::fs::write(&outside, "keep").unwrap();
            std::os::unix::fs::symlink(&outside, folder.join("link.txt")).unwrap();
            assert!(
                state
                    .workspace_save_as(save(folder.join("link.txt"), b"x"))
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        }
    }
}
