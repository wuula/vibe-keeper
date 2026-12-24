//! Narrow, audited Win32 FFI boundary for read-only top-level window discovery.

use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};

use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, HWND, LPARAM, STILL_ACTIVE},
    Storage::Packaging::Appx::{GetPackageFamilyName, PACKAGE_FAMILY_NAME_MAX_LENGTH},
    System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetClassNameW, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
    },
};

use crate::{PlatformError, PlatformErrorCode, ProcessIdentity};

const MAX_CLASS_NAME_UNITS: usize = 256;
const MAX_IMAGE_PATH_UNITS: usize = 32_768;

#[derive(Debug)]
pub(super) struct NativeWindowRecord {
    pub(super) owner: ProcessIdentity,
    pub(super) native_window_id: u64,
    pub(super) image_path: PathBuf,
    pub(super) package_family: Option<String>,
    pub(super) window_class: String,
}

#[derive(Debug)]
struct OwnedProcessHandle(isize);

impl OwnedProcessHandle {
    fn raw(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

impl Drop for OwnedProcessHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this value uniquely owns a successful `OpenProcess` result and closes it once.
        let _ = unsafe { CloseHandle(self.raw()) };
    }
}

pub(super) fn discover_top_level_windows() -> Result<Vec<NativeWindowRecord>, PlatformError> {
    let handles = top_level_windows()?;
    let mut records = Vec::new();
    for window in handles {
        if let Some(record) = inspect_top_level_window(window) {
            records.push(record);
        }
    }
    Ok(records)
}

#[allow(unsafe_code)]
pub(super) fn query_process_identity(process_id: u32) -> Result<ProcessIdentity, PlatformError> {
    if process_id == 0 {
        return Err(PlatformError::new(
            PlatformErrorCode::InvalidInput,
            "process identity is invalid",
            false,
        ));
    }
    // SAFETY: the access mask is read-only, inheritance is disabled, and a successful raw handle
    // is transferred immediately to the unique RAII wrapper below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "process was not found",
            true,
        ));
    }
    let process = OwnedProcessHandle(process as isize);
    if !process_is_active(&process)? {
        return Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "process was not found",
            true,
        ));
    }
    let started_at =
        process_start_token(&process).ok_or_else(|| native_error("read process start identity"))?;
    Ok(ProcessIdentity {
        process_id,
        started_at,
    })
}

#[allow(unsafe_code)]
pub(super) fn terminate_verified_process(identity: ProcessIdentity) -> Result<(), PlatformError> {
    // SAFETY: one owned handle is used for both creation-time verification and termination;
    // PID reuse cannot redirect TerminateProcess to a different process after verification.
    let process = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
            0,
            identity.process_id,
        )
    };
    if process.is_null() {
        return Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "process termination was rejected",
            false,
        ));
    }
    let process = OwnedProcessHandle(process as isize);
    if !process_is_active(&process)? {
        return Err(PlatformError::new(
            PlatformErrorCode::NotFound,
            "process was not found",
            true,
        ));
    }
    if process_start_token(&process) != Some(identity.started_at) {
        return Err(PlatformError::new(
            PlatformErrorCode::IdentityMismatch,
            "process identity changed",
            false,
        ));
    }
    // SAFETY: the handle was opened with PROCESS_TERMINATE and retains the verified process object.
    if unsafe { TerminateProcess(process.raw(), 1) } == 0 {
        Err(PlatformError::new(
            PlatformErrorCode::PermissionDenied,
            "process termination was rejected",
            false,
        ))
    } else {
        Ok(())
    }
}

#[allow(unsafe_code)]
fn process_is_active(process: &OwnedProcessHandle) -> Result<bool, PlatformError> {
    let mut exit_code = 0_u32;
    // SAFETY: the output pointer is valid and the owned process handle remains live for the call.
    if unsafe { GetExitCodeProcess(process.raw(), &raw mut exit_code) } == 0 {
        Err(native_error("read process state"))
    } else {
        Ok(exit_code == STILL_ACTIVE as u32)
    }
}

#[allow(unsafe_code)]
fn top_level_windows() -> Result<Vec<HWND>, PlatformError> {
    let mut windows = Vec::<HWND>::new();
    // SAFETY: the callback receives a valid exclusive pointer to `windows` only for the duration of
    // this synchronous call. It always continues enumeration and does not retain either argument.
    let succeeded = unsafe {
        EnumWindows(
            Some(collect_window),
            (&raw mut windows).cast::<()>() as LPARAM,
        )
    };
    if succeeded == 0 {
        Err(native_error("enumerate Windows windows"))
    } else {
        Ok(windows)
    }
}

#[allow(unsafe_code)]
unsafe extern "system" fn collect_window(window: HWND, context: LPARAM) -> i32 {
    // SAFETY: `top_level_windows` passes a live, uniquely borrowed `Vec<HWND>` as `context`, and
    // `EnumWindows` invokes callbacks synchronously before that vector can move or be dropped.
    unsafe { &mut *(context as *mut Vec<HWND>) }.push(window);
    1
}

#[allow(unsafe_code)]
fn inspect_top_level_window(window: HWND) -> Option<NativeWindowRecord> {
    // SAFETY: `window` came from `EnumWindows`; these calls only query that opaque handle. A window
    // disappearing concurrently makes a query fail and the candidate is safely omitted.
    if unsafe { IsWindowVisible(window) } == 0 || !unsafe { GetWindow(window, GW_OWNER) }.is_null()
    {
        return None;
    }

    let mut class_name = [0_u16; MAX_CLASS_NAME_UNITS];
    // SAFETY: the writable buffer has the advertised length and remains live for the call.
    let class_length = unsafe {
        GetClassNameW(
            window,
            class_name.as_mut_ptr(),
            i32::try_from(class_name.len()).ok()?,
        )
    };
    let class_length = usize::try_from(class_length).ok()?;
    if class_length == 0 || class_length == class_name.len() - 1 {
        return None;
    }
    let window_class = String::from_utf16(&class_name[..class_length]).ok()?;

    let mut process_id = 0_u32;
    // SAFETY: the PID pointer is valid for one `u32`; the call only reads the window handle.
    if unsafe { GetWindowThreadProcessId(window, &raw mut process_id) } == 0 || process_id == 0 {
        return None;
    }

    // SAFETY: the access mask is read-only, handle inheritance is disabled, and the returned handle
    // is immediately placed under unique RAII ownership when non-null.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return None;
    }
    let process = OwnedProcessHandle(process as isize);
    let image_path = process_image_path(&process)?;
    let package_family = process_package_family(&process);
    let started_at = process_start_token(&process)?;

    let mut confirmed_process_id = 0_u32;
    // SAFETY: same query contract as above. Rechecking after process inspection closes the common
    // destroy/reuse race; a changed or missing owner causes the candidate to be omitted.
    if unsafe { GetWindowThreadProcessId(window, &raw mut confirmed_process_id) } == 0
        || confirmed_process_id != process_id
    {
        return None;
    }

    Some(NativeWindowRecord {
        owner: ProcessIdentity {
            process_id,
            started_at,
        },
        native_window_id: window as usize as u64,
        image_path,
        package_family,
        window_class,
    })
}

#[allow(unsafe_code)]
fn process_package_family(process: &OwnedProcessHandle) -> Option<String> {
    let capacity = usize::try_from(PACKAGE_FAMILY_NAME_MAX_LENGTH).ok()?;
    let mut family = vec![0_u16; capacity];
    let mut length = u32::try_from(family.len()).ok()?;
    // SAFETY: `process` is a live query handle and the UTF-16 output buffer contains `length`
    // writable units. The returned count is checked before conversion and includes a trailing NUL.
    if unsafe { GetPackageFamilyName(process.raw(), &raw mut length, family.as_mut_ptr()) }
        != ERROR_SUCCESS
    {
        return None;
    }
    let length = usize::try_from(length).ok()?;
    if length < 2 || length > family.len() || family[length - 1] != 0 {
        return None;
    }
    String::from_utf16(&family[..length - 1]).ok()
}

#[allow(unsafe_code)]
fn process_image_path(process: &OwnedProcessHandle) -> Option<PathBuf> {
    let mut path = vec![0_u16; MAX_IMAGE_PATH_UNITS];
    let mut length = u32::try_from(path.len()).ok()?;
    // SAFETY: `process` is a live query handle; `path` and `length` are valid writable buffers for
    // the duration of the call. The returned character count is bounds-checked below.
    if unsafe { QueryFullProcessImageNameW(process.raw(), 0, path.as_mut_ptr(), &raw mut length) }
        == 0
    {
        return None;
    }
    let length = usize::try_from(length).ok()?;
    if length == 0 || length > path.len() {
        return None;
    }
    Some(PathBuf::from(OsString::from_wide(&path[..length])))
}

#[allow(unsafe_code)]
fn process_start_token(process: &OwnedProcessHandle) -> Option<u64> {
    let mut creation = zero_file_time();
    let mut exit = zero_file_time();
    let mut kernel = zero_file_time();
    let mut user = zero_file_time();
    // SAFETY: `process` is a live query handle and all four output pointers refer to initialized,
    // exclusively borrowed `FILETIME` values for the duration of the call.
    if unsafe {
        GetProcessTimes(
            process.raw(),
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    } == 0
    {
        return None;
    }
    let token = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    (token != 0).then_some(token)
}

const fn zero_file_time() -> FILETIME {
    FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }
}

fn native_error(operation: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::Io, format!("{operation} failed"), true)
}
