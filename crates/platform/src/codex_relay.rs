//! Private per-launch transport; Windows uses authenticated loopback only.
use crate::PlatformError;
fn refused() -> PlatformError {
    PlatformError::unavailable("private Codex relay is unavailable")
}
pub struct CodexRelayListener {
    #[cfg(target_os = "macos")]
    listener: tokio::net::UnixListener,
    #[cfg(target_os = "macos")]
    directory: tempfile::TempDir,
    #[cfg(windows)]
    listener: tokio::net::TcpListener,
    #[cfg(windows)]
    bearer: zeroize::Zeroizing<String>,
}
impl CodexRelayListener {
    /// # Errors
    /// Refuses unsupported platforms or unavailable private transports.
    pub fn bind() -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            let directory = tempfile::Builder::new()
                .prefix("vk-codex-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")
                .map_err(|_| refused())?;
            let listener = tokio::net::UnixListener::bind(directory.path().join("relay.sock"))
                .map_err(|_| refused())?;
            Ok(Self {
                listener,
                directory,
            })
        }
        #[cfg(windows)]
        {
            let socket = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .map_err(|_| refused())?;
            socket.set_nonblocking(true).map_err(|_| refused())?;
            let listener = tokio::net::TcpListener::from_std(socket).map_err(|_| refused())?;
            Ok(Self {
                listener,
                bearer: zeroize::Zeroizing::new(format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                )),
            })
        }
    }
    #[must_use]
    pub fn accepts_native_help(help: &str) -> bool {
        help.contains("--remote") && (!cfg!(windows) || help.contains("--remote-auth-token-env"))
    }
    /// # Panics
    /// Panics on Windows if the bound loopback listener has no local address.
    #[must_use]
    pub fn url(&self) -> String {
        #[cfg(target_os = "macos")]
        {
            format!(
                "unix://{}",
                self.directory.path().join("relay.sock").display()
            )
        }
        #[cfg(windows)]
        {
            format!(
                "ws://{}",
                self.listener.local_addr().expect("bound loopback relay")
            )
        }
    }
    /// Adds only the native transport's required authentication to this one child.
    pub fn configure_command(&self, command: &mut tokio::process::Command) {
        #[cfg(windows)]
        {
            command
                .args(["--remote-auth-token-env", "VIBE_CODEX_RELAY_TOKEN"])
                .env("VIBE_CODEX_RELAY_TOKEN", self.bearer.as_str());
        }
        #[cfg(not(windows))]
        let _ = command;
    }
    #[must_use]
    pub fn authorizes(&self, authorization: Option<&str>) -> bool {
        #[cfg(target_os = "macos")]
        {
            let _ = authorization;
            true
        }
        #[cfg(windows)]
        {
            let Some(value) = authorization.and_then(|s| s.strip_prefix("Bearer ")) else {
                return false;
            };
            let token = self.bearer.as_bytes();
            let bytes = value.as_bytes();
            bytes.len() == token.len()
                && bytes
                    .iter()
                    .zip(token)
                    .fold(0u8, |diff, (a, b)| diff | (a ^ b))
                    == 0
        }
    }
    /// # Errors
    /// Returns unavailable when the local connection fails.
    pub async fn accept(
        &self,
    ) -> Result<
        impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + use<>,
        PlatformError,
    > {
        let (stream, address) = self.listener.accept().await.map_err(|_| refused())?;
        #[cfg(windows)]
        if !address.ip().is_loopback() {
            return Err(refused());
        }
        #[cfg(not(windows))]
        let _ = address;
        Ok(stream)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod unix_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn relay_directory_is_owner_only_and_removed_after_launch() {
        let listener = CodexRelayListener::bind().unwrap();
        let directory = listener.directory.path().to_owned();
        assert_eq!(
            std::fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(directory.join("relay.sock").exists());
        drop(listener);
        assert!(!directory.exists());
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn relay_only_binds_loopback_and_requires_the_per_launch_secret() {
        let first = CodexRelayListener::bind().unwrap();
        let second = CodexRelayListener::bind().unwrap();
        assert!(first.url().starts_with("ws://127.0.0.1:"));
        assert!(!first.authorizes(None));
        assert!(!first.authorizes(Some("Bearer wrong")));
        assert!(!first.authorizes(Some(&format!("Bearer {}", second.bearer.as_str()))));
        assert!(first.authorizes(Some(&format!("Bearer {}", first.bearer.as_str()))));
    }
}
