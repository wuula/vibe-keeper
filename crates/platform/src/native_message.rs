//! Verified local byte streams for a native tool's authenticated message protocol.
use crate::{PlatformError, PlatformErrorCode, ProcessIdentity, process_identity};
use std::{fs, io::Read, path::Path, time::Duration};
use tokio::io::{AsyncWrite, AsyncWriteExt};

const IO_TIMEOUT: Duration = Duration::from_secs(2);

fn refused() -> PlatformError {
    PlatformError::new(
        PlatformErrorCode::IdentityMismatch,
        "native message identity is unavailable",
        false,
    )
}

/// Reads a bounded regular native file without following links or reparse points.
/// # Errors
/// Rejects unsafe paths, oversized files and, on macOS, foreign/writable/private-file permissions.
pub fn read_native_message_file(
    path: &Path,
    limit: u64,
    private: bool,
) -> Result<Vec<u8>, PlatformError> {
    for component in path.ancestors() {
        let metadata = fs::symlink_metadata(component).map_err(|_| refused())?;
        if metadata.file_type().is_symlink() {
            return Err(refused());
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return Err(refused());
            }
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| refused())?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(refused());
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != nix::unistd::Uid::current().as_raw()
            || metadata.mode() & if private { 0o077 } else { 0o022 } != 0
        {
            return Err(refused());
        }
    }
    #[cfg(target_os = "windows")]
    let _ = private;
    let file = fs::File::open(path).map_err(|_| refused())?;
    let opened = file.metadata().map_err(|_| refused())?;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.dev() != metadata.dev() || opened.ino() != metadata.ino() {
            return Err(refused());
        }
    }
    if !opened.is_file() || opened.len() > limit {
        return Err(refused());
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| refused())?;
    if bytes.len() as u64 > limit {
        return Err(refused());
    }
    Ok(bytes)
}

/// Compares native registry start tokens with the platform's live process identity.
#[must_use]
pub async fn native_message_start_matches(
    process: ProcessIdentity,
    start: Option<&str>,
    filetime: Option<&str>,
) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = filetime;
        let Some(start) = start.filter(|s| !s.is_empty() && s.len() <= 128) else {
            return false;
        };
        // Claude publishes `ps lstart` in UTC, independently of the Service's timezone.
        // Keep our existing persisted process identity format unchanged.
        let output = tokio::process::Command::new("/bin/ps")
            .args(["-p", &process.process_id.to_string(), "-o", "lstart="])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .await;
        let Ok(output) = output else {
            return false;
        };
        output.status.success()
            && String::from_utf8_lossy(&output.stdout).trim() == start
            && process_identity(process.process_id)
                .await
                .is_ok_and(|current| current == process)
    }
    #[cfg(target_os = "windows")]
    {
        // Windows registries publish FILETIME in procStart; private keys use procStartFt.
        // Require every supplied token to agree, including when both spellings are present.
        start.or(filetime).is_some()
            && start
                .into_iter()
                .chain(filetime)
                .all(|value| value.parse::<u64>().ok() == Some(process.started_at))
    }
}

/// Canonical spelling used by the native tool to derive the key-file digest.
/// # Errors
/// Rejects non-local endpoints and ambiguous spellings before any connection.
pub fn native_message_endpoint(endpoint: &str) -> Result<String, PlatformError> {
    if endpoint.is_empty() || endpoint.len() > 512 || endpoint.chars().any(char::is_control) {
        return Err(refused());
    }
    #[cfg(target_os = "macos")]
    {
        use std::path::Component;
        let path = Path::new(endpoint);
        if !path.is_absolute()
            || endpoint.len() > 103
            || path
                .components()
                .collect::<std::path::PathBuf>()
                .as_os_str()
                != endpoint
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(refused());
        }
        Ok(endpoint.to_owned())
    }
    #[cfg(target_os = "windows")]
    {
        let name = endpoint.strip_prefix(r"\\.\pipe\").ok_or_else(refused)?;
        let canonical_name = name.to_ascii_lowercase();
        let leaf = canonical_name
            .strip_prefix("local\\")
            .unwrap_or(&canonical_name);
        if leaf.is_empty() || leaf.contains(['/', '\\']) || leaf.ends_with(['.', ' ']) {
            return Err(refused());
        }
        Ok(endpoint.to_lowercase())
    }
}

pub struct NativeMessageConnection {
    stream: Box<dyn AsyncWrite + Send + Sync + Unpin>,
}

impl NativeMessageConnection {
    /// Connects without transmitting bytes, verifying the actual peer PID and live start identity.
    /// # Errors
    /// Rejects stale/foreign endpoints, changed process identities or a connection timeout.
    pub async fn connect(endpoint: &str, expected: ProcessIdentity) -> Result<Self, PlatformError> {
        let endpoint = native_message_endpoint(endpoint)?;
        if process_identity(expected.process_id).await? != expected {
            return Err(refused());
        }
        let stream = tokio::time::timeout(IO_TIMEOUT, connect_peer(&endpoint, expected))
            .await
            .map_err(|_| refused())??;
        if process_identity(expected.process_id).await? != expected {
            return Err(refused());
        }
        Ok(Self { stream })
    }

    /// Writes a single bounded frame sequence. Success means bytes written, not native acceptance.
    /// # Errors
    /// Every write failure/timeout has an unknown delivery outcome and must never be replayed.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<(), PlatformError> {
        if bytes.is_empty() || bytes.len() > 128 * 1024 {
            return Err(refused());
        }
        tokio::time::timeout(IO_TIMEOUT, self.stream.write_all(bytes))
            .await
            .map_err(|_| refused())?
            .map_err(|_| refused())
    }
}

#[cfg(target_os = "macos")]
async fn connect_peer(
    endpoint: &str,
    expected: ProcessIdentity,
) -> Result<Box<dyn AsyncWrite + Send + Sync + Unpin>, PlatformError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = fs::symlink_metadata(endpoint).map_err(|_| refused())?;
    let uid = nix::unistd::Uid::current().as_raw();
    if !metadata.file_type().is_socket() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(refused());
    }
    let stream = tokio::net::UnixStream::connect(endpoint)
        .await
        .map_err(|_| refused())?;
    let peer = stream.peer_cred().map_err(|_| refused())?;
    if peer.uid() != uid
        || peer.pid().and_then(|pid| u32::try_from(pid).ok()) != Some(expected.process_id)
    {
        return Err(refused());
    }
    Ok(Box::new(stream))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use tokio::io::AsyncReadExt;

    #[test]
    fn native_files_reject_public_keys_links_and_oversize() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("key");
        fs::write(&path, b"private-key-fixture").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_native_message_file(&path, 128, true).is_ok());
        assert!(read_native_message_file(&path, 2, true).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_native_message_file(&path, 128, true).is_err());
        let linked = root.join("link");
        symlink(&path, &linked).unwrap();
        assert!(read_native_message_file(&linked, 128, false).is_err());
        for endpoint in [
            "relative.sock",
            "http://localhost/x",
            "/tmp/../x",
            "/tmp/./x",
            "/tmp//x",
            "/tmp/x\n",
        ] {
            assert!(native_message_endpoint(endpoint).is_err());
        }
    }

    #[tokio::test]
    async fn native_stream_checks_kernel_peer_pid_and_start_before_sending() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("s");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let own = process_identity(std::process::id()).await.unwrap();
        let mut other = tokio::process::Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let foreign = process_identity(other.id().unwrap()).await.unwrap();
        assert!(
            NativeMessageConnection::connect(path.to_str().unwrap(), foreign)
                .await
                .is_err()
        );
        // A rejected connection transmits no credential or message bytes.
        let (mut rejected, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        rejected.read_to_end(&mut bytes).await.unwrap();
        assert!(bytes.is_empty());
        assert!(
            NativeMessageConnection::connect(
                path.to_str().unwrap(),
                ProcessIdentity {
                    started_at: own.started_at.wrapping_add(1),
                    ..own
                }
            )
            .await
            .is_err()
        );
        let mut connection = NativeMessageConnection::connect(path.to_str().unwrap(), own)
            .await
            .unwrap();
        connection.write(b"bounded-message\n").await.unwrap();
        drop(connection);
        let (mut accepted, _) = listener.accept().await.unwrap();
        accepted.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"bounded-message\n");
        other.kill().await.unwrap();
        other.wait().await.unwrap();
    }

    #[tokio::test]
    async fn native_start_uses_utc_without_changing_persisted_identity() {
        let process = process_identity(std::process::id()).await.unwrap();
        let output = tokio::process::Command::new("/bin/ps")
            .args(["-p", &process.process_id.to_string(), "-o", "lstart="])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .await
            .unwrap();
        let native = String::from_utf8(output.stdout).unwrap();
        assert!(native_message_start_matches(process, Some(native.trim()), None).await);
        assert!(!native_message_start_matches(process, Some("a stale start token"), None).await);
        assert!(
            !native_message_start_matches(
                ProcessIdentity {
                    started_at: process.started_at.wrapping_add(1),
                    ..process
                },
                Some(native.trim()),
                None
            )
            .await
        );
    }
}

#[cfg(target_os = "windows")]
async fn connect_peer(
    endpoint: &str,
    expected: ProcessIdentity,
) -> Result<Box<dyn AsyncWrite + Send + Sync + Unpin>, PlatformError> {
    use interprocess::{
        ConnectWaitMode,
        os::windows::named_pipe::{pipe_mode, tokio::DuplexPipeStream},
    };
    let stream = DuplexPipeStream::<pipe_mode::Bytes>::connect_by_path_with_wait_mode(
        endpoint,
        ConnectWaitMode::Timeout(IO_TIMEOUT),
    )
    .await
    .map_err(|_| refused())?;
    if stream.server_process_id().map_err(|_| refused())? != expected.process_id {
        return Err(refused());
    }
    Ok(Box::new(stream))
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    use super::*;

    #[test]
    fn native_pipe_accepts_local_namespace_and_rejects_foreign_or_nested_names() {
        for (endpoint, canonical) in [
            (r"\\.\pipe\cc-msg-test", r"\\.\pipe\cc-msg-test"),
            (r"\\.\pipe\LOCAL\cc-msg-AbC", r"\\.\pipe\local\cc-msg-abc"),
            (r"\\.\pipe\local\cc-msg-test", r"\\.\pipe\local\cc-msg-test"),
        ] {
            assert_eq!(native_message_endpoint(endpoint).unwrap(), canonical);
        }
        for endpoint in [
            r"\\server\pipe\cc-msg-test",
            r"\\.\pipe\",
            r"\\.\pipe\LOCAL\",
            r"\\.\pipe\other\cc-msg-test",
            r"\\.\pipe\LOCAL\..\test",
            r"\\.\pipe\LOCAL\nested\test",
            r"\\.\pipe\LOCAL\test/child",
            r"\\.\pipe\LOCAL\test.",
            r"\\.\pipe\LOCAL\test ",
        ] {
            assert!(native_message_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[tokio::test]
    async fn native_local_pipe_checks_kernel_peer_and_transmits_nothing_on_rejection() {
        use tokio::{io::AsyncReadExt, net::windows::named_pipe::ServerOptions};
        let endpoint = format!(r"\\.\pipe\LOCAL\vibe-native-test-{}", uuid::Uuid::new_v4());
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .unwrap();
        let own = process_identity(std::process::id()).await.unwrap();
        let mut child = tokio::process::Command::new("powershell.exe");
        child.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 30",
        ]);
        crate::configure_background_tokio_command(&mut child);
        let mut child = child.kill_on_drop(true).spawn().unwrap();
        let foreign = process_identity(child.id().unwrap()).await.unwrap();
        assert!(
            NativeMessageConnection::connect(&endpoint, foreign)
                .await
                .is_err()
        );
        server.connect().await.unwrap();
        let mut server = server;
        let mut bytes = Vec::new();
        tokio::time::timeout(IO_TIMEOUT, server.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        assert!(
            NativeMessageConnection::connect(
                &endpoint,
                ProcessIdentity {
                    started_at: own.started_at.wrapping_add(1),
                    ..own
                }
            )
            .await
            .is_err()
        );
        // Use a fresh server: Tokio retains EOF state after a disconnected pipe is reused.
        drop(server);
        let endpoint = format!("{endpoint}-accepted");
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .unwrap();
        let (accepted, connection) = tokio::join!(
            server.connect(),
            NativeMessageConnection::connect(&endpoint, own)
        );
        accepted.unwrap();
        let mut connection = connection.unwrap();
        connection.write(b"bounded-fixture").await.unwrap();
        let mut received = [0; 15];
        tokio::time::timeout(IO_TIMEOUT, server.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&received, b"bounded-fixture");
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn native_start_accepts_registry_and_key_filetime_and_rejects_conflicts() {
        let process = process_identity(std::process::id()).await.unwrap();
        let valid = process.started_at.to_string();
        let stale = process.started_at.wrapping_add(1).to_string();
        assert!(native_message_start_matches(process, Some(&valid), None).await);
        assert!(native_message_start_matches(process, None, Some(&valid)).await);
        assert!(native_message_start_matches(process, Some(&valid), Some(&valid)).await);
        for (start, filetime) in [
            (None, None),
            (Some(""), None),
            (Some("invalid"), None),
            (Some(&stale[..]), None),
            (None, Some(&stale[..])),
            (Some(&stale[..]), Some(&valid[..])),
            (Some(&valid[..]), Some(&stale[..])),
        ] {
            assert!(!native_message_start_matches(process, start, filetime).await);
        }
    }
}
