use std::{fmt, path::PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use vibe_protocol::{
    Capability, CapabilityId, CapabilityReason, CapabilitySet, CapabilitySetError, HostGeneration,
    TerminalId, WindowId,
};
use zeroize::Zeroize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    Macos,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformErrorCode {
    Unavailable,
    PermissionDenied,
    NotFound,
    IdentityMismatch,
    Conflict,
    InvalidInput,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{code:?}: {message}")]
pub struct PlatformError {
    pub code: PlatformErrorCode,
    pub message: String,
    pub retryable: bool,
}

impl PlatformError {
    #[must_use]
    pub fn new(code: PlatformErrorCode, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code,
            message: message.into(),
            retryable,
        }
    }

    #[must_use]
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(PlatformErrorCode::Unavailable, message, true)
    }
}

#[derive(PartialEq, Eq)]
pub struct SecretBytes(Vec<u8>);

impl SecretBytes {
    /// Creates an in-memory secret which is zeroized when dropped.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformErrorCode::InvalidInput`] for an empty secret.
    pub fn new(value: impl Into<Vec<u8>>) -> Result<Self, PlatformError> {
        let value = value.into();
        if value.is_empty() {
            return Err(PlatformError::new(
                PlatformErrorCode::InvalidInput,
                "secret must not be empty",
                false,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn expose_secret(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretBytes {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretBytes([REDACTED])")
    }
}

impl Drop for SecretBytes {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CredentialKey(String);

impl CredentialKey {
    /// Creates a namespaced credential key.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformErrorCode::InvalidInput`] unless the key contains 1-128 lowercase ASCII
    /// letters, digits, dots, underscores, or hyphens.
    pub fn parse(value: impl Into<String>) -> Result<Self, PlatformError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            });
        valid.then_some(Self(value)).ok_or_else(|| {
            PlatformError::new(
                PlatformErrorCode::InvalidInput,
                "invalid credential key",
                false,
            )
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub process_id: u32,
    pub started_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalLaunchRequest {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalHostIdentity {
    pub terminal_id: TerminalId,
    pub host_generation: HostGeneration,
    pub process: ProcessIdentity,
    pub endpoint: LocalEndpoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowApplicationKind {
    Terminal,
    Ide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowControlLevel {
    ObserveOnly,
    FocusOnly,
    TextAndKeys,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowDescriptor {
    pub window_id: WindowId,
    pub owner: ProcessIdentity,
    pub native_window_id: u64,
    pub application_id: String,
    pub application_kind: WindowApplicationKind,
    pub control_level: WindowControlLevel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowCapabilities {
    pub discovery: Capability,
    pub focus: Capability,
    pub text_input: Capability,
    pub key_input: Capability,
}

impl WindowCapabilities {
    #[must_use]
    pub fn all_available() -> Self {
        Self {
            discovery: Capability::available(CapabilityId::WindowDiscovery),
            focus: Capability::available(CapabilityId::WindowFocus),
            text_input: Capability::available(CapabilityId::WindowTextInput),
            key_input: Capability::available(CapabilityId::WindowKeyInput),
        }
    }

    #[must_use]
    pub fn all_unavailable(reason: CapabilityReason, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self {
            discovery: Capability::unavailable(
                CapabilityId::WindowDiscovery,
                reason,
                detail.clone(),
            ),
            focus: Capability::unavailable(CapabilityId::WindowFocus, reason, detail.clone()),
            text_input: Capability::unavailable(
                CapabilityId::WindowTextInput,
                reason,
                detail.clone(),
            ),
            key_input: Capability::unavailable(CapabilityId::WindowKeyInput, reason, detail),
        }
    }

    /// Converts the four window capability entries into the protocol's deterministic set.
    ///
    /// # Errors
    ///
    /// Returns an error only if a caller manually constructed duplicate capability identifiers.
    pub fn into_set(self) -> Result<CapabilitySet, CapabilitySetError> {
        CapabilitySet::new(vec![
            self.discovery,
            self.focus,
            self.text_input,
            self.key_input,
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    Enter,
    Escape,
    Control(char),
    Named(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceDefinition {
    pub name: String,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStatus {
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalEndpoint(String);

impl LocalEndpoint {
    /// Creates an opaque platform-local endpoint name.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformErrorCode::InvalidInput`] for an empty or excessively long value.
    pub fn parse(value: impl Into<String>) -> Result<Self, PlatformError> {
        let value = value.into();
        if value.is_empty() || value.len() > 512 {
            return Err(PlatformError::new(
                PlatformErrorCode::InvalidInput,
                "invalid local endpoint",
                false,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[async_trait]
pub trait TerminalPlatform: Send + Sync {
    async fn launch(
        &self,
        request: &TerminalLaunchRequest,
    ) -> Result<TerminalHostIdentity, PlatformError>;

    async fn validate(&self, identity: &TerminalHostIdentity) -> Result<(), PlatformError>;

    async fn terminate(&self, identity: &TerminalHostIdentity) -> Result<(), PlatformError>;
}

#[async_trait]
pub trait ProcessPlatform: Send + Sync {
    async fn identity(&self, process_id: u32) -> Result<ProcessIdentity, PlatformError>;

    async fn terminate_process(&self, identity: ProcessIdentity) -> Result<(), PlatformError>;

    async fn is_descendant(
        &self,
        child: ProcessIdentity,
        ancestor: ProcessIdentity,
    ) -> Result<bool, PlatformError>;
}

#[async_trait]
pub trait WindowPlatform: Send + Sync {
    /// Identifies an isolated input buffer without desktop window control.
    /// A platform must reject shared/ambiguous consumers and bind the live process generation.
    async fn terminal_interrupt_target(
        &self,
        _process: ProcessIdentity,
    ) -> Result<Option<String>, PlatformError> {
        Ok(None)
    }

    /// Sends one Escape only after revalidating the complete opaque binding.
    async fn send_terminal_interrupt(
        &self,
        _process: ProcessIdentity,
        _binding: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "direct terminal interrupt is unavailable",
        ))
    }

    /// Identifies the selected terminal pane containing the exact live tool process.
    /// Unsupported platforms must fail closed instead of returning a top-level window ID.
    async fn terminal_pane(
        &self,
        _window: &WindowDescriptor,
        _process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal pane identity is unavailable",
        ))
    }

    async fn send_terminal_text(
        &self,
        _window: &WindowDescriptor,
        _process: ProcessIdentity,
        _pane: &str,
        _text: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal input is unavailable",
        ))
    }

    async fn send_terminal_escape(
        &self,
        _window: &WindowDescriptor,
        _process: ProcessIdentity,
        _pane: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal interrupt is unavailable",
        ))
    }

    async fn send_terminal_enter(
        &self,
        _window: &WindowDescriptor,
        _process: ProcessIdentity,
        _pane: &str,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::unavailable(
            "exact terminal input is unavailable",
        ))
    }

    async fn capabilities(&self) -> WindowCapabilities;

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError>;

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError>;

    async fn send_text(&self, window: &WindowDescriptor, text: &str) -> Result<(), PlatformError>;

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &KeyInput,
    ) -> Result<(), PlatformError>;
}

#[async_trait]
impl<T> WindowPlatform for std::sync::Arc<T>
where
    T: WindowPlatform + ?Sized,
{
    async fn terminal_interrupt_target(
        &self,
        process: ProcessIdentity,
    ) -> Result<Option<String>, PlatformError> {
        (**self).terminal_interrupt_target(process).await
    }
    async fn send_terminal_interrupt(
        &self,
        process: ProcessIdentity,
        binding: &str,
    ) -> Result<(), PlatformError> {
        (**self).send_terminal_interrupt(process, binding).await
    }
    async fn terminal_pane(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        (**self).terminal_pane(window, process).await
    }
    async fn send_terminal_text(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
        text: &str,
    ) -> Result<(), PlatformError> {
        (**self)
            .send_terminal_text(window, process, pane, text)
            .await
    }
    async fn send_terminal_escape(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        (**self).send_terminal_escape(window, process, pane).await
    }

    async fn send_terminal_enter(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        (**self).send_terminal_enter(window, process, pane).await
    }
    async fn capabilities(&self) -> WindowCapabilities {
        (**self).capabilities().await
    }

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        (**self).windows().await
    }

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError> {
        (**self).focus(window).await
    }

    async fn send_text(&self, window: &WindowDescriptor, text: &str) -> Result<(), PlatformError> {
        (**self).send_text(window, text).await
    }

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        key: &KeyInput,
    ) -> Result<(), PlatformError> {
        (**self).send_key(window, key).await
    }
}

#[async_trait]
pub trait CredentialStore: Send + Sync {
    async fn store(&self, key: &CredentialKey, secret: &SecretBytes) -> Result<(), PlatformError>;

    async fn load(&self, key: &CredentialKey) -> Result<SecretBytes, PlatformError>;

    async fn delete(&self, key: &CredentialKey) -> Result<(), PlatformError>;
}

#[async_trait]
pub trait ServiceManager: Send + Sync {
    async fn install(&self, definition: &ServiceDefinition) -> Result<(), PlatformError>;

    async fn uninstall(&self, name: &str) -> Result<(), PlatformError>;

    async fn start(&self, name: &str) -> Result<(), PlatformError>;

    async fn stop(&self, name: &str) -> Result<(), PlatformError>;

    async fn status(&self, name: &str) -> Result<ServiceStatus, PlatformError>;
}

#[async_trait]
pub trait LocalConnection: Send + Sync {
    async fn send(&self, message: &[u8]) -> Result<(), PlatformError>;

    async fn receive(&self) -> Result<Vec<u8>, PlatformError>;
}

#[async_trait]
pub trait LocalListener: Send + Sync {
    fn endpoint(&self) -> &LocalEndpoint;

    async fn accept(&self) -> Result<Box<dyn LocalConnection>, PlatformError>;
}

#[async_trait]
pub trait LocalTransport: Send + Sync {
    async fn bind(&self, endpoint: &LocalEndpoint)
    -> Result<Box<dyn LocalListener>, PlatformError>;

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalConnection>, PlatformError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted_and_inputs_are_validated() {
        let secret = SecretBytes::new(b"sensitive".to_vec()).expect("secret");
        assert_eq!(format!("{secret:?}"), "SecretBytes([REDACTED])");
        assert_eq!(secret.expose_secret(), b"sensitive");
        assert!(SecretBytes::new(Vec::new()).is_err());
        assert!(CredentialKey::parse("vibe.remote-token_1").is_ok());
        assert!(CredentialKey::parse("Vibe secret").is_err());
        assert!(LocalEndpoint::parse("").is_err());
    }

    #[test]
    fn observe_only_windows_remain_serializable_list_entries() {
        let window = WindowDescriptor {
            window_id: WindowId::new(),
            owner: ProcessIdentity {
                process_id: 42,
                started_at: 7,
            },
            native_window_id: 9,
            application_id: "org.wezfurlong.wezterm".to_owned(),
            application_kind: WindowApplicationKind::Terminal,
            control_level: WindowControlLevel::ObserveOnly,
        };
        let encoded = serde_json::to_string(&window).expect("serialize observe-only window");
        assert!(encoded.contains("\"control_level\":\"observe_only\""));
        assert_eq!(
            serde_json::from_str::<WindowDescriptor>(&encoded).expect("deserialize window"),
            window
        );
    }
}
