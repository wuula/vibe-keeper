//! Narrow, audited Windows input-desktop inspection boundary.

use std::{ffi::c_void, mem::size_of};

use windows::Win32::{
    Foundation::{E_ACCESSDENIED, HANDLE},
    System::StationsAndDesktops::{
        CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetUserObjectInformationW, HDESK,
        OpenInputDesktop, UOI_NAME,
    },
};

use crate::{PlatformError, PlatformErrorCode};

const INTERACTIVE_DESKTOP_NAME: &str = "Default";

pub(super) fn interactive_desktop_available() -> Result<bool, PlatformError> {
    let Some(desktop) = OwnedDesktop::open_input()? else {
        // Windows denies opening Winlogon and other secure input desktops from the ordinary user
        // desktop. This is the expected locked/UAC state, not a reason to try window input.
        return Ok(false);
    };
    desktop
        .name()
        .map(|name| name.eq_ignore_ascii_case(INTERACTIVE_DESKTOP_NAME))
}

pub(super) fn require_interactive_desktop() -> Result<(), PlatformError> {
    if interactive_desktop_available()? {
        Ok(())
    } else {
        Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "Windows interactive desktop is unavailable",
            false,
        ))
    }
}

struct OwnedDesktop(HDESK);

impl OwnedDesktop {
    #[allow(unsafe_code)]
    fn open_input() -> Result<Option<Self>, PlatformError> {
        // SAFETY: the call has no caller-owned pointers, requests read-only object access, and the
        // returned desktop handle is owned by this RAII wrapper and closed exactly once.
        match unsafe {
            OpenInputDesktop(DESKTOP_CONTROL_FLAGS::default(), false, DESKTOP_READOBJECTS)
        } {
            Ok(desktop) => Ok(Some(Self(desktop))),
            Err(error) if error.code() == E_ACCESSDENIED => Ok(None),
            Err(_) => Err(session_error()),
        }
    }

    #[allow(unsafe_code)]
    fn name(&self) -> Result<String, PlatformError> {
        let handle = HANDLE(self.0.0);
        let mut required_bytes = 0_u32;
        // SAFETY: the first call intentionally supplies no output buffer and only asks Windows for
        // the required byte count. `required_bytes` is a valid writable `u32`.
        let _ = unsafe {
            GetUserObjectInformationW(handle, UOI_NAME, None, 0, Some(&raw mut required_bytes))
        };
        let unit_size = u32::try_from(size_of::<u16>()).map_err(|_| session_error())?;
        let units = required_bytes
            .checked_add(unit_size - 1)
            .and_then(|bytes| bytes.checked_div(unit_size))
            .and_then(|units| usize::try_from(units).ok())
            .filter(|units| (1..=256).contains(units))
            .ok_or_else(session_error)?;
        let mut buffer = vec![0_u16; units];
        let buffer_bytes = u32::try_from(buffer.len().saturating_mul(size_of::<u16>()))
            .map_err(|_| session_error())?;
        // SAFETY: `buffer` is live and writable for `buffer_bytes`; Windows writes a NUL-terminated
        // UTF-16 desktop name and does not retain the pointer. The handle remains owned and live.
        unsafe {
            GetUserObjectInformationW(
                handle,
                UOI_NAME,
                Some(buffer.as_mut_ptr().cast::<c_void>()),
                buffer_bytes,
                Some(&raw mut required_bytes),
            )
        }
        .map_err(|_| session_error())?;
        let length = buffer
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(buffer.len());
        String::from_utf16(&buffer[..length]).map_err(|_| session_error())
    }
}

impl Drop for OwnedDesktop {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the handle returned by `OpenInputDesktop` and closes it once.
        let _ = unsafe { CloseDesktop(self.0) };
    }
}

fn session_error() -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::Unavailable,
        "inspect Windows interactive desktop failed",
        true,
    )
}
