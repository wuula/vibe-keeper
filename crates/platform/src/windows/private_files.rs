//! Audited current-user file ACL and write-through publication boundary.
use crate::PlatformError;
use std::{fs, path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{ERROR_SUCCESS, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            ConvertStringSidToSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
        },
        DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    },
};
fn refused() -> PlatformError {
    PlatformError::unavailable("private Windows file identity is unavailable")
}
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(Some(0)).collect()
}
struct Allocation(*mut std::ffi::c_void);
impl Drop for Allocation {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: owns the LocalAlloc buffer returned by the corresponding Win32 API.
        unsafe {
            LocalFree(self.0);
        }
    }
}
#[allow(unsafe_code)]
pub(super) fn sid_text(sid: PSID) -> Result<String, PlatformError> {
    let mut text = ptr::null_mut();
    // SAFETY: SID belongs to a live descriptor; output is owned and released below.
    if unsafe { ConvertSidToStringSidW(sid, &raw mut text) } == 0 {
        return Err(refused());
    }
    let _owned = Allocation(text.cast());
    let mut len = 0;
    // SAFETY: conversion returns a NUL terminated UTF16 string.
    unsafe {
        while *text.add(len) != 0 {
            len += 1;
        }
    }
    String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) }).map_err(|_| refused())
}
pub(crate) fn no_reparse(path: &Path) -> Result<(), PlatformError> {
    use std::os::windows::fs::MetadataExt;
    for parent in path.ancestors() {
        if fs::symlink_metadata(parent)
            .map_err(|_| refused())?
            .file_attributes()
            & 0x400
            != 0
        {
            return Err(refused());
        }
    }
    Ok(())
}
/// The local Administrators group, the default owner of everything an elevated process creates.
const ADMINISTRATORS: &str = "S-1-5-32-544";

/// Makes the current user the owner of an entry that belongs to the Administrators group.
///
/// Entries with any other owner are left alone, so [`check`] still refuses them.
#[allow(unsafe_code)]
pub(crate) fn claim_from_administrators(path: &Path) -> Result<(), PlatformError> {
    no_reparse(path)?;
    let name = wide(path.as_os_str());
    let mut owner = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: path is NUL terminated; owner stays valid until the descriptor is freed below.
    if unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut descriptor,
        )
    } != ERROR_SUCCESS
    {
        return Err(refused());
    }
    let _owned = Allocation(descriptor);
    if owner.is_null() || sid_text(owner)? != ADMINISTRATORS {
        return Ok(());
    }
    let user = wide(std::ffi::OsStr::new(&super::current_user_sid_cached()?));
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: the SID text is NUL terminated; the converted SID is owned and released below.
    if unsafe { ConvertStringSidToSidW(user.as_ptr(), &raw mut sid) } == 0 {
        return Err(refused());
    }
    let _sid = Allocation(sid);
    // SAFETY: path and SID are valid for the call; only the owner is changed.
    if unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            sid,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
        )
    } != ERROR_SUCCESS
    {
        return Err(refused());
    }
    Ok(())
}
#[allow(unsafe_code)]
pub(crate) fn check(path: &Path) -> Result<(), PlatformError> {
    no_reparse(path)?;
    let user = super::current_user_sid_cached()?;
    let mut owner = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: path is NUL terminated; outputs remain valid until descriptor is freed below.
    let result = unsafe {
        GetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            ptr::null_mut(),
            &raw mut dacl,
            ptr::null_mut(),
            &raw mut descriptor,
        )
    };
    if result != ERROR_SUCCESS {
        return Err(refused());
    }
    let _owned = Allocation(descriptor);
    if fs::metadata(path).map_err(|_| refused())?.is_dir() {
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: GetNamedSecurityInfo returned a live descriptor; directories must protect inheritance.
        if unsafe {
            windows_sys::Win32::Security::GetSecurityDescriptorControl(
                descriptor,
                &raw mut control,
                &raw mut revision,
            )
        } == 0
            || control & 0x1000 == 0
        {
            return Err(refused());
        }
    }
    if owner.is_null() || dacl.is_null() || sid_text(owner)? != user {
        return Err(refused());
    }
    let mut user_access = false;
    // SAFETY: dacl is a valid ACL returned by GetNamedSecurityInfo; GetAce bounds checks each index.
    for index in 0..unsafe { (*dacl).AceCount } {
        let mut ace = ptr::null_mut();
        if unsafe { GetAce(dacl, u32::from(index), &raw mut ace) } == 0 {
            return Err(refused());
        }
        let allowed = ace.cast::<ACCESS_ALLOWED_ACE>();
        if unsafe { (*allowed).Header.AceType } != 0 {
            return Err(refused());
        }
        let sid = sid_text(unsafe { (&raw mut (*allowed).SidStart).cast() })?;
        if sid != user && sid != "S-1-5-18" {
            return Err(refused());
        }
        if sid == user && unsafe { (*allowed).Mask } & 0x001f_01ff == 0x001f_01ff {
            user_access = true;
        }
    }
    user_access.then_some(()).ok_or_else(refused)
}
#[allow(unsafe_code)]
pub(crate) fn secure_directory(path: &Path) -> Result<(), PlatformError> {
    claim_from_administrators(path)?;
    let user = super::current_user_sid_cached()?;
    let sddl = wide(std::ffi::OsStr::new(&format!(
        "D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)"
    )));
    let mut descriptor = ptr::null_mut();
    // SAFETY: valid NUL terminated SDDL, fresh output pointer; descriptor lives through SetNamedSecurityInfo.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            1,
            &raw mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(refused());
    }
    let _owned = Allocation(descriptor);
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = ptr::null_mut();
    if unsafe {
        GetSecurityDescriptorDacl(
            descriptor,
            &raw mut present,
            &raw mut dacl,
            &raw mut defaulted,
        )
    } == 0
        || present == 0
    {
        return Err(refused());
    }
    if unsafe {
        SetNamedSecurityInfoW(
            wide(path.as_os_str()).as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null(),
        )
    } != ERROR_SUCCESS
    {
        return Err(refused());
    }
    check(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    // CI runs elevated, where new entries belong to Administrators; a normal desktop does not.
    #[test]
    fn new_directories_and_files_end_up_owned_by_the_current_user() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().canonicalize().unwrap().join("state");
        fs::create_dir(&directory).unwrap();
        assert!(
            check(&directory).is_err(),
            "inherited access is not private"
        );
        secure_directory(&directory).unwrap();
        let file = directory.join("file");
        fs::write(&file, "private").unwrap();
        claim_from_administrators(&file).unwrap();
        check(&file).unwrap();
        secure_directory(&directory).unwrap();
    }
}
