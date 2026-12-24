//! Narrow Restart Manager boundary for exact Windows lock-file owner discovery.

use std::{
    collections::{HashMap, HashSet},
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
};

use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, FILETIME},
    System::RestartManager::{
        CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
        RmStartSession,
    },
};

use crate::{PlatformError, ProcessIdentity};

const MAX_LOCK_FILES: usize = 1_024;
const MAX_LOCK_OWNERS: u32 = 1_024;
const MAX_LIST_ATTEMPTS: usize = 3;

/// More files than this in one child count as open instead of costing a longer walk.
const MAX_OPEN_FILES: usize = 20_000;
const OPEN_FILE_BATCH: usize = 1_000;

/// Direct children of `root` that hold a file some process has open (ADR0575). A child that
/// cannot be answered for is reported open, so cleanup leaves it alone.
pub(crate) fn open_paths_under(root: &Path) -> Result<HashSet<PathBuf>, PlatformError> {
    let unavailable = |_| PlatformError::unavailable("open files cannot be inspected");
    let mut open = HashSet::new();
    for entry in std::fs::read_dir(root).map_err(unavailable)? {
        let path = entry.map_err(unavailable)?.path();
        if !child_is_closed(&path).unwrap_or(false) {
            open.insert(path);
        }
    }
    Ok(open)
}

fn child_is_closed(child: &Path) -> Option<bool> {
    const REPARSE_POINT: u32 = 0x400;
    let mut files = Vec::new();
    let mut pending = vec![child.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            continue;
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&path).ok()? {
                pending.push(entry.ok()?.path());
            }
        } else {
            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide.push(0);
            files.push(wide);
        }
        if files.len() + pending.len() > MAX_OPEN_FILES {
            return None;
        }
    }
    for batch in files.chunks(OPEN_FILE_BATCH) {
        let session = start_session().ok()?;
        let names: Vec<*const u16> = batch.iter().map(Vec::as_ptr).collect();
        if unsafe_register_resource(session.0, &names) != ERROR_SUCCESS {
            return None;
        }
        if !query_session(session.0).ok()?.is_empty() {
            return Some(false);
        }
    }
    Some(true)
}

struct RestartManagerSession(u32);

impl Drop for RestartManagerSession {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: the handle came from one successful `RmStartSession` call and is ended once.
        let _ = unsafe { RmEndSession(self.0) };
    }
}

pub(super) fn lock_owners(
    directory: &Path,
) -> Result<HashMap<String, Vec<ProcessIdentity>>, PlatformError> {
    if !directory.exists() {
        return Ok(HashMap::new());
    }
    let metadata = std::fs::symlink_metadata(directory)
        .map_err(|_| PlatformError::unavailable("cannot inspect session lock owners"))?;
    if !directory.is_absolute() || !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(PlatformError::unavailable(
            "session lock owner directory is unsafe",
        ));
    }
    let entries = std::fs::read_dir(directory)
        .map_err(|_| PlatformError::unavailable("cannot inspect session lock owners"))?;
    let mut lock_files = Vec::new();
    for entry in entries {
        let entry =
            entry.map_err(|_| PlatformError::unavailable("cannot inspect session lock owners"))?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("lock") {
            continue;
        }
        if lock_files.len() == MAX_LOCK_FILES {
            return Err(PlatformError::unavailable(
                "session lock owner query exceeded its limit",
            ));
        }
        let file_type = entry
            .file_type()
            .map_err(|_| PlatformError::unavailable("cannot inspect session lock owners"))?;
        if !file_type.is_file() || file_type.is_symlink() {
            return Err(PlatformError::unavailable(
                "session lock owner path is unsafe",
            ));
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            return Err(PlatformError::unavailable(
                "session lock owner path is invalid",
            ));
        };
        lock_files.push((stem.to_owned(), path));
    }

    let mut result = HashMap::new();
    for (stem, path) in lock_files {
        let identities = owners_for_path(&path)?;
        if !identities.is_empty() {
            result.insert(stem, identities);
        }
    }
    Ok(result)
}

fn owners_for_path(path: &Path) -> Result<Vec<ProcessIdentity>, PlatformError> {
    let mut wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(PlatformError::unavailable(
            "session lock owner path is invalid",
        ));
    }
    wide.push(0);
    let session = start_session()?;
    let filenames = [wide.as_ptr()];
    let registered = unsafe_register_resource(session.0, &filenames);
    if registered != ERROR_SUCCESS {
        return Err(PlatformError::unavailable(
            "cannot register session lock owner query",
        ));
    }

    let owners = query_session(session.0)?;
    let mut identities = Vec::new();
    for owner in owners {
        let process_id = owner.Process.dwProcessId;
        if process_id == 0 {
            return Err(PlatformError::unavailable(
                "session lock owner identity is invalid",
            ));
        }
        let reported = ProcessIdentity {
            process_id,
            started_at: file_time_token(owner.Process.ProcessStartTime),
        };
        let current = super::native_window::query_process_identity(process_id)
            .map_err(|_| PlatformError::unavailable("session lock owner changed"))?;
        if current != reported {
            return Err(PlatformError::unavailable("session lock owner changed"));
        }
        if !identities.contains(&current) {
            identities.push(current);
        }
    }
    Ok(identities)
}

#[allow(unsafe_code)]
fn start_session() -> Result<RestartManagerSession, PlatformError> {
    let mut handle = 0_u32;
    let mut key = vec![0_u16; usize::try_from(CCH_RM_SESSION_KEY).unwrap_or(32) + 1];
    // SAFETY: `handle` and the writable key buffer remain live for the synchronous call.
    let result = unsafe { RmStartSession(&raw mut handle, 0, key.as_mut_ptr()) };
    if result == ERROR_SUCCESS {
        Ok(RestartManagerSession(handle))
    } else {
        Err(PlatformError::unavailable(
            "cannot start session lock owner query",
        ))
    }
}

#[allow(unsafe_code)]
fn unsafe_register_resource(handle: u32, filenames: &[*const u16]) -> u32 {
    // SAFETY: every filename points to a live NUL-terminated UTF-16 buffer for this call.
    unsafe {
        RmRegisterResources(
            handle,
            u32::try_from(filenames.len()).unwrap_or(u32::MAX),
            filenames.as_ptr(),
            0,
            ptr::null(),
            0,
            ptr::null(),
        )
    }
}

fn query_session(handle: u32) -> Result<Vec<RM_PROCESS_INFO>, PlatformError> {
    let mut capacity = 0_u32;
    for _ in 0..MAX_LIST_ATTEMPTS {
        let mut needed = 0_u32;
        let mut count = capacity;
        let mut reboot_reasons = 0_u32;
        let mut entries = vec![RM_PROCESS_INFO::default(); capacity as usize];
        let pointer = if entries.is_empty() {
            ptr::null_mut()
        } else {
            entries.as_mut_ptr()
        };
        let status = unsafe_get_list(
            handle,
            &raw mut needed,
            &raw mut count,
            pointer,
            &raw mut reboot_reasons,
        );
        if status == ERROR_SUCCESS {
            entries.truncate(count as usize);
            return Ok(entries);
        }
        if status != ERROR_MORE_DATA || needed > MAX_LOCK_OWNERS {
            return Err(PlatformError::unavailable(
                "cannot enumerate session lock owners",
            ));
        }
        capacity = needed;
    }
    Err(PlatformError::unavailable(
        "session lock owner query did not stabilize",
    ))
}

#[allow(unsafe_code)]
fn unsafe_get_list(
    handle: u32,
    needed: *mut u32,
    count: *mut u32,
    entries: *mut RM_PROCESS_INFO,
    reboot_reasons: *mut u32,
) -> u32 {
    // SAFETY: pointers reference live writable storage sized according to `count`; Restart Manager
    // performs one synchronous query and retains none of them.
    unsafe { RmGetList(handle, needed, count, entries, reboot_reasons) }
}

const fn file_time_token(value: FILETIME) -> u64 {
    (value.dwHighDateTime as u64) << 32 | value.dwLowDateTime as u64
}

#[cfg(test)]
mod tests {
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn open_paths_name_only_children_holding_an_open_file() {
        let root = tempdir().expect("root");
        for name in ["busy/nested", "idle"] {
            std::fs::create_dir_all(root.path().join(name)).expect("child");
        }
        std::fs::write(root.path().join("idle/file"), b"x").expect("idle file");
        let held = std::fs::File::create(root.path().join("busy/nested/held")).expect("held");
        let busy = HashSet::from([root.path().join("busy")]);
        assert_eq!(open_paths_under(root.path()).expect("scan"), busy);
        drop(held);
        assert!(open_paths_under(root.path()).expect("scan").is_empty());
    }

    #[test]
    fn restart_manager_reports_only_the_live_exact_lock_owner() {
        let directory = tempdir().expect("temporary directory");
        let lock_path = directory.path().join("session.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&lock_path)
            .expect("exclusive lock file");

        let owners = lock_owners(directory.path()).expect("lock owners");
        let owner = owners
            .get("session")
            .and_then(|owners| owners.as_slice().first())
            .copied()
            .expect("current owner");
        assert_eq!(owner.process_id, std::process::id());
        assert_eq!(owners["session"].len(), 1);

        drop(lock);
        assert!(
            lock_owners(directory.path())
                .expect("released owners")
                .is_empty()
        );
    }
}
