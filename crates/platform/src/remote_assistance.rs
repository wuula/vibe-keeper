use std::{net::Ipv4Addr, path::PathBuf, time::Duration};

use serde::Serialize;
use tokio::process::Command;
use vibe_i18n::platform as text;
use vibe_protocol::Locale;

use crate::{PlatformError, configure_background_tokio_command};

#[derive(Debug, Clone, Serialize)]
pub struct TailscaleStatus {
    pub installed: bool,
    pub connected: bool,
    pub ipv4: Option<Ipv4Addr>,
    pub detail: &'static str,
}

fn valid_tailscale_ip(ip: Ipv4Addr) -> bool {
    let bytes = ip.octets();
    bytes[0] == 100 && (64..=127).contains(&bytes[1])
}

pub(super) fn tailscale_ipv4(value: &serde_json::Value) -> Option<Ipv4Addr> {
    (value["BackendState"] == "Running")
        .then(|| value["Self"]["TailscaleIPs"].as_array())
        .flatten()
        .and_then(|ips| {
            ips.iter()
                .filter_map(|ip| ip.as_str())
                .filter_map(|ip| ip.parse::<Ipv4Addr>().ok())
                .find(|ip| valid_tailscale_ip(*ip))
        })
}

fn tailscale_interface(name: &str) -> bool {
    #[cfg(target_os = "macos")]
    return name.starts_with("utun");
    #[cfg(target_os = "windows")]
    return name.to_ascii_lowercase().contains("tailscale");
}

fn select_local_tailscale_ipv4(
    interfaces: impl IntoIterator<Item = (String, std::net::IpAddr)>,
) -> Option<Ipv4Addr> {
    let mut candidates = interfaces
        .into_iter()
        .filter(|(name, _)| tailscale_interface(name))
        .filter_map(|(_, ip)| match ip {
            std::net::IpAddr::V4(ip) if valid_tailscale_ip(ip) => Some(ip),
            _ => None,
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.dedup();
    (candidates.len() == 1).then(|| candidates[0])
}

fn local_tailscale_ipv4() -> Option<Ipv4Addr> {
    select_local_tailscale_ipv4(if_addrs::get_if_addrs().ok()?.into_iter().map(|interface| {
        let ip = interface.ip();
        (interface.name, ip)
    }))
}

fn interface_fallback_status(locale: Locale) -> TailscaleStatus {
    let installed = installed_app().is_some();
    let ipv4 = installed.then(local_tailscale_ipv4).flatten();
    TailscaleStatus {
        installed,
        connected: ipv4.is_some(),
        ipv4,
        detail: if ipv4.is_some() {
            text::tailscale_connected(locale)
        } else if installed {
            text::tailscale_installed(locale)
        } else {
            text::tailscale_missing(locale)
        },
    }
}

#[cfg(target_os = "macos")]
fn installed_app() -> Option<PathBuf> {
    let app = PathBuf::from("/Applications/Tailscale.app");
    app.exists().then_some(app)
}

#[cfg(target_os = "windows")]
fn installed_app() -> Option<PathBuf> {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| {
            PathBuf::from(root)
                .join("Tailscale")
                .join("tailscale-ipn.exe")
        })
        .find(|path| path.is_file())
}

#[cfg(target_os = "macos")]
pub(super) fn cli_path() -> PathBuf {
    let bundled = PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
    if bundled.is_file() {
        bundled
    } else {
        PathBuf::from("tailscale")
    }
}

#[cfg(target_os = "windows")]
pub(super) fn cli_path() -> PathBuf {
    ["ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("Tailscale").join("tailscale.exe"))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("tailscale.exe"))
}

pub(super) fn configure_tailscale_cli_command(command: &mut Command) {
    configure_background_tokio_command(command);
    // The macOS app also hosts the CLI. Background/GUI parents must select CLI mode
    // explicitly; automatic detection can otherwise exit 0 with a GUI error on stdout.
    #[cfg(target_os = "macos")]
    command.env("TAILSCALE_BE_CLI", "true");
}

fn connected_status(value: &serde_json::Value, locale: Locale) -> TailscaleStatus {
    let ipv4 = tailscale_ipv4(value);
    TailscaleStatus {
        installed: true,
        connected: ipv4.is_some(),
        ipv4,
        detail: match value["BackendState"].as_str() {
            Some("Running") if ipv4.is_some() => text::tailscale_running(locale),
            Some("Running") => text::tailscale_running_without_ipv4(locale),
            Some("Stopped") => text::tailscale_stopped(locale),
            Some("NeedsLogin") => text::tailscale_needs_login(locale),
            Some("NeedsMachineAuth") => text::tailscale_needs_machine_auth(locale),
            Some("Starting" | "NoState") => text::tailscale_starting(locale),
            _ => text::tailscale_unknown(locale),
        },
    }
}

/// Reads local Tailscale state without changing its configuration.
pub async fn tailscale_status(locale: Locale) -> TailscaleStatus {
    let mut command = Command::new(cli_path());
    command.args(["status", "--json"]).kill_on_drop(true);
    configure_tailscale_cli_command(&mut command);
    let result = tokio::time::timeout(Duration::from_secs(4), command.output()).await;
    match result {
        Ok(Ok(output)) if output.status.success() => {
            if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                return connected_status(&value, locale);
            }
            let fallback = interface_fallback_status(locale);
            if fallback.connected {
                fallback
            } else {
                TailscaleStatus {
                    installed: true,
                    connected: false,
                    ipv4: None,
                    detail: text::tailscale_state_unreadable(locale),
                }
            }
        }
        _ => interface_fallback_status(locale),
    }
}

/// Opens the installed Tailscale application or its fixed download page.
/// # Errors
/// Returns an unavailable error if the system cannot open the target.
pub async fn open_tailscale() -> Result<(), PlatformError> {
    let target = installed_app().map_or_else(
        || "https://tailscale.com/download".to_owned(),
        |path| path.to_string_lossy().into_owned(),
    );
    open_browser_url(&target).await
}

/// Opens a caller-validated URL or installed application with the system handler.
///
/// Use `open_notification_settings` for the fixed notification settings destination.
/// # Errors
/// Returns an unavailable error if the system cannot open the target.
pub async fn open_browser_url(target: &str) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("/usr/bin/open");
        command.arg(target);
        command
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = Command::new("explorer.exe");
        command.arg(target);
        command
    };
    command
        .status()
        .await
        .map_err(|_| PlatformError::unavailable("cannot open browser or application"))
        .and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(PlatformError::unavailable(
                    "cannot open browser or application",
                ))
            }
        })
}

/// Opens notification settings for the current OS without changing permissions.
/// # Errors
/// Returns an error if the system handler cannot be opened within five seconds.
pub async fn open_notification_settings() -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    let target = "x-apple.systempreferences:com.apple.preference.notifications";
    #[cfg(target_os = "windows")]
    let target = "ms-settings:notifications";
    tokio::time::timeout(std::time::Duration::from_secs(5), open_browser_url(target))
        .await
        .map_err(|_| PlatformError::unavailable("notification settings did not open in time"))?
}

/// Opens macOS Accessibility settings without granting or changing permissions.
/// Call only after an explicit local user action.
/// # Errors
/// Returns an error on unsupported platforms or if opening takes over five seconds.
pub async fn open_accessibility_settings() -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            open_browser_url(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
            ),
        )
        .await
        .map_err(|_| PlatformError::unavailable("accessibility settings did not open in time"))?
    }
    #[cfg(target_os = "windows")]
    {
        Err(PlatformError::unavailable(
            "macOS Accessibility settings are not available on Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        connected_status, select_local_tailscale_ipv4, tailscale_ipv4, valid_tailscale_ip,
    };
    use std::net::Ipv4Addr;
    use vibe_protocol::Locale;

    #[test]
    fn only_tailscale_cgnat_ipv4_is_eligible() {
        assert!(valid_tailscale_ip("100.64.0.1".parse().unwrap()));
        assert!(valid_tailscale_ip("100.127.255.254".parse().unwrap()));
        assert!(!valid_tailscale_ip("100.128.0.1".parse().unwrap()));
        assert!(!valid_tailscale_ip("192.168.1.2".parse().unwrap()));
    }

    #[test]
    fn running_backend_reports_its_tailscale_ipv4_without_process_local_interface_filtering() {
        let status = serde_json::json!({
            "BackendState": "Running",
            "Self": { "TailscaleIPs": ["100.64.10.17", "fd7a:115c:a1e0::1"] }
        });
        assert_eq!(
            tailscale_ipv4(&status),
            Some("100.64.10.17".parse().unwrap())
        );
        assert_eq!(
            tailscale_ipv4(&serde_json::json!({
                "BackendState": "Stopped",
                "Self": { "TailscaleIPs": ["100.64.10.17"] }
            })),
            None
        );
    }

    #[test]
    fn tailscale_connection_hint_distinguishes_stopped_login_and_device_approval() {
        for (state, hint) in [
            ("Stopped", "已断开"),
            ("NeedsLogin", "尚未登录"),
            ("NeedsMachineAuth", "网络管理员批准"),
            ("Starting", "正在连接"),
        ] {
            let status = connected_status(
                &serde_json::json!({
                    "BackendState": state,
                    "Self": { "TailscaleIPs": ["100.64.10.17"] }
                }),
                Locale::ZhCn,
            );
            assert!(!status.connected && status.ipv4.is_none());
            assert!(status.detail.contains(hint));
        }
    }

    #[test]
    fn platform_interface_fallback_requires_one_tailscale_adapter_address() {
        let address: Ipv4Addr = "100.64.10.17".parse().unwrap();
        assert_eq!(
            select_local_tailscale_ipv4([
                ("en0".into(), "192.168.1.20".parse().unwrap()),
                (
                    if cfg!(target_os = "macos") {
                        "utun4".into()
                    } else {
                        "Tailscale".into()
                    },
                    address.into(),
                ),
            ]),
            Some(address)
        );
        assert_eq!(
            select_local_tailscale_ipv4([
                (
                    if cfg!(target_os = "macos") {
                        "utun4".into()
                    } else {
                        "Tailscale".into()
                    },
                    address.into(),
                ),
                (
                    if cfg!(target_os = "macos") {
                        "utun5".into()
                    } else {
                        "Tailscale Tunnel".into()
                    },
                    "100.64.10.18".parse().unwrap(),
                ),
            ]),
            None
        );
    }
}
