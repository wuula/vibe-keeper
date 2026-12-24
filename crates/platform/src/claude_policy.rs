//! Conservative policy checks made inside the original native Hook environment.
use std::path::Path;

/// Whether rule suggestions can be offered without an unobservable managed policy source.
/// Direct Anthropic sessions can receive live server policy, which Hooks cannot inspect.
#[must_use]
pub fn claude_rule_policy_clear(home: &Path) -> bool {
    let base = std::env::var("ANTHROPIC_BASE_URL").unwrap_or_default();
    custom_endpoint(&base)
        && std::env::var_os("CLAUDE_CODE_MANAGED_SETTINGS_PATH").is_none()
        && std::env::var_os("CLAUDE_CODE_REMOTE_SESSION_ID").is_none()
        && absent(&home.join("remote-settings.json"))
        && absent(&home.join("managed-settings.json"))
        && endpoint_policy_absent()
}

fn custom_endpoint(base: &str) -> bool {
    let lower = base.to_ascii_lowercase();
    let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains(['@', '?', '#'])
        && authority.split(':').next() != Some("api.anthropic.com")
}

fn absent(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(target_os = "macos")]
fn endpoint_policy_absent() -> bool {
    let directory = Path::new("/Library/Application Support/ClaudeCode");
    absent(&directory.join("managed-settings.json"))
        && absent(&directory.join("managed-settings.d"))
        && macos_preferences_absent()
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_preferences_absent() -> bool {
    use core_foundation::{
        base::{CFRelease, CFTypeRef, TCFType},
        string::{CFString, CFStringRef},
    };
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFPreferencesCopyAppValue(key: CFStringRef, application: CFStringRef) -> CFTypeRef;
    }
    let application = CFString::new("com.anthropic.claudecode");
    for key in ["allowManagedPermissionRulesOnly", "policyHelper"] {
        let key = CFString::new(key);
        // SAFETY: both owned strings outlive the call; the Copy result is released once.
        let value = unsafe {
            CFPreferencesCopyAppValue(key.as_concrete_TypeRef(), application.as_concrete_TypeRef())
        };
        if !value.is_null() {
            unsafe {
                CFRelease(value);
            }
            return false;
        }
    }
    true
}

#[cfg(target_os = "windows")]
fn endpoint_policy_absent() -> bool {
    use winreg::{
        RegKey,
        enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    };
    let directory = Path::new(r"C:\Program Files\ClaudeCode");
    if !absent(&directory.join("managed-settings.json"))
        || !absent(&directory.join("managed-settings.d"))
    {
        return false;
    }
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER].iter().all(|root| {
        matches!(RegKey::predef(*root).open_subkey_with_flags(r"SOFTWARE\Policies\ClaudeCode", KEY_READ | KEY_WOW64_64KEY),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_policy_requires_known_provider_and_absent_sources() {
        for base in [
            "",
            "https://api.anthropic.com",
            "https://API.ANTHROPIC.COM:443/",
            "https://u@api.anthropic.com",
            "file:///tmp",
        ] {
            assert!(!custom_endpoint(base));
        }
        assert!(custom_endpoint("http://127.0.0.1:12345"));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("managed-settings.json");
        assert!(absent(&path));
        std::fs::write(&path, "{}").unwrap();
        assert!(!absent(&path));
        assert!(!absent(directory.path()));
    }
}
