//! Resolves the operating system's preferred UI language for the `auto` locale preference.
//!
//! The platform layer owns this probe so no business crate reads environment variables or the
//! registry directly. Returning `None` means "unknown", which callers resolve to Simplified
//! Chinese.

/// The user's preferred UI language tag, such as `zh-Hans-CN` or `en-US`.
#[cfg(target_os = "macos")]
#[must_use]
pub fn system_locale() -> Option<String> {
    use objc2_foundation::NSLocale;
    NSLocale::preferredLanguages()
        .firstObject()
        .map(|value| value.to_string())
}

/// The user's preferred UI language tag, such as `zh-CN` or `en-US`.
#[cfg(target_os = "windows")]
#[must_use]
#[allow(unsafe_code)] // One audited call into the documented Win32 locale API.
pub fn system_locale() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH, per the Win32 documentation.
    let mut buffer = [0_u16; 85];
    let capacity = i32::try_from(buffer.len()).ok()?;
    // SAFETY: the buffer is valid for `capacity` UTF-16 units and the call never retains it.
    let written = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), capacity) };
    let length = usize::try_from(written).ok()?.checked_sub(1)?;
    if length == 0 || length > buffer.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer[..length]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locale_tag_is_never_empty_when_reported() {
        if let Some(locale) = system_locale() {
            assert!(!locale.trim().is_empty());
        }
    }
}
