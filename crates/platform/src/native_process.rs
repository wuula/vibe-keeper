//! Native process generations for the owned runtime. Legacy persisted identities stay unchanged.
use crate::PlatformError;
#[cfg(target_os = "macos")]
use crate::PlatformErrorCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeProcessIdentity {
    pub process_id: u32,
    /// Microseconds since the Unix epoch, read from the kernel (never a `ps` timestamp hash).
    pub started_at_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeProcessSnapshot {
    pub identity: NativeProcessIdentity,
    pub parent_process_id: u32,
    pub process_group_id: u32,
}

/// Reads a live, same-UID process from the kernel. Zombies count as gone.
/// # Errors
/// Returns not-found, unverifiable identity, or unsupported; never substitutes legacy identity.
pub fn native_process_snapshot(process_id: u32) -> Result<NativeProcessSnapshot, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        macos_snapshot(process_id)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = process_id;
        Err(PlatformError::unavailable(
            "native process generation unsupported",
        ))
    }
}

/// Verifies each link and rechecks the complete chain before accepting ancestry.
/// # Errors
/// Returns inspection errors; changed/missing generations never establish ancestry.
pub fn native_process_is_descendant(
    child: NativeProcessIdentity,
    ancestor: NativeProcessIdentity,
) -> Result<bool, PlatformError> {
    let mut chain = Vec::new();
    let mut current = native_process_snapshot(child.process_id)?;
    if current.identity != child {
        return Ok(false);
    }
    for _ in 0..64 {
        chain.push(current);
        if current.identity == ancestor {
            return chain.into_iter().try_fold(true, |valid, previous| {
                Ok(valid && native_process_snapshot(previous.identity.process_id)? == previous)
            });
        }
        if current.parent_process_id <= 1
            || current.parent_process_id == current.identity.process_id
        {
            return Ok(false);
        }
        current = native_process_snapshot(current.parent_process_id)?;
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_snapshot(process_id: u32) -> Result<NativeProcessSnapshot, PlatformError> {
    let pid = i32::try_from(process_id)
        .ok()
        .filter(|pid| *pid > 1)
        .ok_or_else(|| {
            PlatformError::new(
                PlatformErrorCode::InvalidInput,
                "invalid native process",
                false,
            )
        })?;
    let mut info = std::mem::MaybeUninit::<nix::libc::proc_bsdinfo>::uninit();
    let size = i32::try_from(std::mem::size_of::<nix::libc::proc_bsdinfo>())
        .map_err(|_| PlatformError::unavailable("native process structure size"))?;
    // SAFETY: proc_pidinfo receives a correctly sized writable buffer; read only on full copy.
    let copied = unsafe {
        nix::libc::proc_pidinfo(
            pid,
            nix::libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if copied != size {
        let code = if std::io::Error::last_os_error().raw_os_error() == Some(nix::libc::ESRCH) {
            PlatformErrorCode::NotFound
        } else {
            PlatformErrorCode::Unavailable
        };
        return Err(PlatformError::new(
            code,
            "read native process identity",
            false,
        ));
    }
    // SAFETY: the kernel initialized the complete structure, as checked above.
    let info = unsafe { info.assume_init() };
    if info.pbi_status == nix::libc::SZOMB {
        return Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "native process exited",
            false,
        ));
    }
    if info.pbi_pid != process_id
        || info.pbi_uid != nix::unistd::getuid().as_raw()
        || info.pbi_start_tvsec == 0
        || info.pbi_start_tvusec >= 1_000_000
    {
        return Err(PlatformError::unavailable(
            "native process identity unverifiable",
        ));
    }
    let started_at_us = info
        .pbi_start_tvsec
        .checked_mul(1_000_000)
        .and_then(|seconds| seconds.checked_add(info.pbi_start_tvusec))
        .ok_or_else(|| PlatformError::unavailable("native process generation overflow"))?;
    Ok(NativeProcessSnapshot {
        identity: NativeProcessIdentity {
            process_id,
            started_at_us,
        },
        parent_process_id: info.pbi_ppid,
        process_group_id: info.pbi_pgid,
    })
}

#[cfg(target_os = "macos")]
const PROC_FLAG_INEXIT: u32 = 4;

/// Returns `true` only when the kernel confirms this same-UID process is already irreversibly
/// exiting (`SZOMB` or `PROC_FLAG_INEXIT` / `P_WEXIT`). Never guesses on error (ADR0421).
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn macos_process_in_exit(process_id: u32) -> bool {
    let Ok(pid) = i32::try_from(process_id) else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    let mut info = std::mem::MaybeUninit::<nix::libc::proc_bsdinfo>::uninit();
    let Ok(size) = i32::try_from(std::mem::size_of::<nix::libc::proc_bsdinfo>()) else {
        return false;
    };
    // SAFETY: proc_pidinfo receives a correctly sized writable buffer; read only on full copy.
    let copied = unsafe {
        nix::libc::proc_pidinfo(
            pid,
            nix::libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if copied != size {
        return false;
    }
    // SAFETY: the kernel initialized the complete structure, as checked above.
    let info = unsafe { info.assume_init() };
    info.pbi_pid == process_id
        && info.pbi_uid == nix::unistd::getuid().as_raw()
        && (info.pbi_status == nix::libc::SZOMB || (info.pbi_flags & PROC_FLAG_INEXIT) != 0)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn native_generation_rejects_a_changed_microsecond_without_signalling() {
        let current = native_process_snapshot(std::process::id()).unwrap();
        let changed = NativeProcessIdentity {
            started_at_us: current.identity.started_at_us + 1,
            ..current.identity
        };
        assert!(native_process_is_descendant(current.identity, current.identity).unwrap());
        assert!(!native_process_is_descendant(changed, current.identity).unwrap());
        assert!(!native_process_is_descendant(current.identity, changed).unwrap());
        assert!(current.identity.started_at_us > 1_000_000_000_000_000);
        assert!(native_process_snapshot(0).is_err());
        assert!(!macos_process_in_exit(std::process::id()));
        assert!(!macos_process_in_exit(0));
        assert!(!macos_process_in_exit(1));
    }
}
