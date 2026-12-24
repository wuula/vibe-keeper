//! Narrow read-only Windows parent snapshot and live creation-time verification.
use super::native_window::query_process_identity;
use crate::{PlatformError, ProcessIdentity};
use std::{
    collections::{HashMap, HashSet},
    mem::size_of,
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    },
};

struct Snapshot(HANDLE);
impl Drop for Snapshot {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns a successful snapshot handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// One row of the process snapshot.
pub(super) struct ProcessRow {
    pub(super) parent: u32,
    /// Executable file name, lower case.
    pub(super) name: String,
}

pub(super) fn parents() -> Result<HashMap<u32, u32>, PlatformError> {
    Ok(processes()?
        .into_iter()
        .map(|(process_id, row)| (process_id, row.parent))
        .collect())
}

/// The nearest live ancestor of `child` that is not a `cmd.exe` (ADR0575).
pub(super) fn hook_host(child: u32) -> Option<u32> {
    let rows = processes().ok()?;
    let mut current = query_process_identity(child).ok()?;
    for _ in 0..4 {
        let parent = rows.get(&current.process_id)?.parent;
        let identity = query_process_identity(parent).ok()?;
        // A parent PID reused after this child started is somebody else.
        if parent == current.process_id || identity.started_at > current.started_at {
            return None;
        }
        if rows.get(&parent)?.name != "cmd.exe" {
            return Some(parent);
        }
        current = identity;
    }
    None
}

#[allow(unsafe_code)]
pub(super) fn processes() -> Result<HashMap<u32, ProcessRow>, PlatformError> {
    // SAFETY: process-only snapshot, no caller buffers or remote process mutation.
    let handle = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(PlatformError::unavailable("snapshot process ancestry"));
    }
    let snapshot = Snapshot(handle);
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>())
            .map_err(|_| PlatformError::unavailable("process entry size"))?,
        ..PROCESSENTRY32W::default()
    };
    let mut result = HashMap::new();
    // SAFETY: entry has the required size, remains live and writable; snapshot remains owned.
    let mut available = unsafe { Process32FirstW(snapshot.0, &raw mut entry) };
    while available != 0 {
        if result.len() >= 65_536
            || result
                .insert(
                    entry.th32ProcessID,
                    ProcessRow {
                        parent: entry.th32ParentProcessID,
                        name: file_name(&entry.szExeFile),
                    },
                )
                .is_some()
        {
            return Err(PlatformError::unavailable(
                "process ancestry snapshot is ambiguous",
            ));
        }
        // SAFETY: same owned snapshot and correctly sized live output buffer as above.
        available = unsafe { Process32NextW(snapshot.0, &raw mut entry) };
    }
    // SAFETY: immediate thread-local error for the final failed enumeration call.
    if unsafe { GetLastError() } != ERROR_NO_MORE_FILES {
        return Err(PlatformError::unavailable("read process ancestry snapshot"));
    }
    Ok(result)
}

fn file_name(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end]).to_ascii_lowercase()
}

pub(super) fn is_descendant(
    child: ProcessIdentity,
    ancestor: ProcessIdentity,
) -> Result<bool, PlatformError> {
    if child == ancestor
        || query_process_identity(child.process_id)? != child
        || query_process_identity(ancestor.process_id)? != ancestor
    {
        return Ok(false);
    }
    let parents = parents()?;
    let mut current = child;
    let mut chain = vec![child];
    let mut visited = HashSet::new();
    for _ in 0..64 {
        if !visited.insert(current.process_id) {
            return Ok(false);
        }
        let Some(&parent_pid) = parents.get(&current.process_id) else {
            return Ok(false);
        };
        if parent_pid == 0 || parent_pid == current.process_id {
            return Ok(false);
        }
        let parent = query_process_identity(parent_pid)?;
        // A parent PID reused after this child started cannot establish ancestry.
        if parent.started_at > current.started_at {
            return Ok(false);
        }
        chain.push(parent);
        if parent.process_id == ancestor.process_id {
            if parent != ancestor {
                return Ok(false);
            }
            for expected in chain {
                if query_process_identity(expected.process_id)? != expected {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        current = parent;
    }
    Ok(false)
}

pub(super) fn terminal_foreground(
    shell: ProcessIdentity,
    tool: Option<ProcessIdentity>,
) -> Result<vibe_protocol::HostForeground, PlatformError> {
    use vibe_protocol::HostForeground;
    if query_process_identity(shell.process_id)? != shell {
        return Ok(HostForeground::Unknown);
    }
    if let Some(tool) = tool {
        return Ok(if is_descendant(tool, shell)? {
            HostForeground::Tool
        } else {
            HostForeground::Unknown
        });
    }
    let snapshot = parents()?;
    for (child, parent) in snapshot {
        if parent == shell.process_id {
            match query_process_identity(child) {
                Ok(identity) if identity.started_at >= shell.started_at => {
                    return Ok(HostForeground::Unknown);
                }
                Err(error) if error.code == crate::PlatformErrorCode::NotFound => {}
                Err(error) => return Err(error),
                _ => {}
            }
        }
    }
    Ok(if query_process_identity(shell.process_id)? == shell {
        HostForeground::Shell
    } else {
        HostForeground::Unknown
    })
}
