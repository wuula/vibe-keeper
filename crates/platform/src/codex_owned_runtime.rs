//! Exact self-owned engine boundary. User protocol frames never pass through this module.
#[cfg(target_os = "macos")]
use crate::{NativeProcessIdentity, owned_process_tree::OwnedProcessTree};
use crate::{PlatformError, TerminalTreeTermination};
use std::path::Path;
use vibe_protocol::{HostCodexRuntimeIdentity, HostCodexRuntimeLaunch};

pub const CODEX_ENGINE_EXEC_ARGUMENT: &str = "--codex-engine-exec";

/// Rechecks the attested engine generation and its private local socket namespace.
/// # Errors
/// Rejects changed engines, missing attestation, replaced aliases and unsafe targets.
pub fn validate_owned_codex_endpoint(
    runtime: &HostCodexRuntimeIdentity,
) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let expected = NativeProcessIdentity {
            process_id: runtime.process_id,
            started_at_us: runtime.started_at,
        };
        if crate::native_process_snapshot(runtime.process_id)?.identity != expected {
            return Err(PlatformError::unavailable("owned engine changed"));
        }
        if runtime.endpoint_identity.as_deref()
            != Some(endpoint_identity(&runtime.endpoint)?.as_str())
        {
            return Err(PlatformError::unavailable(
                "owned endpoint namespace changed",
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = runtime;
        Err(PlatformError::unavailable("owned endpoint unsupported"))
    }
}

#[must_use]
pub const fn owned_codex_runtime_supported() -> bool {
    cfg!(target_os = "macos")
}

#[cfg(target_os = "macos")]
fn endpoint_identity(endpoint: &str) -> Result<String, PlatformError> {
    use sha2::{Digest as _, Sha256};
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    let fail = || PlatformError::unavailable("owned endpoint namespace changed");
    let path = endpoint
        .strip_prefix("unix://")
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(fail)?;
    let parent = path.parent().ok_or_else(fail)?;
    let root = std::fs::symlink_metadata(parent).map_err(|_| fail())?;
    let alias = std::fs::symlink_metadata(path).map_err(|_| fail())?;
    let target = path.canonicalize().map_err(|_| fail())?;
    let target_parent = target.parent().ok_or_else(fail)?;
    let target_root = std::fs::symlink_metadata(target_parent).map_err(|_| fail())?;
    let socket = std::fs::symlink_metadata(&target).map_err(|_| fail())?;
    let private = |root: &std::fs::Metadata| {
        root.is_dir()
            && !root.file_type().is_symlink()
            && root.mode() & 0o777 == 0o700
            && root.uid() == nix::unistd::getuid().as_raw()
    };
    if !private(&root)
        || !private(&target_root)
        || parent.canonicalize().ok().as_deref() != Some(parent)
        || !socket.file_type().is_socket()
        || socket.uid() != root.uid()
        || alias.uid() != root.uid()
        || !(alias.file_type().is_symlink() || alias.file_type().is_socket())
    {
        return Err(fail());
    }
    let link = if alias.file_type().is_symlink() {
        Some(std::fs::read_link(path).map_err(|_| fail())?)
    } else {
        None
    };
    let mut hash = Sha256::new();
    // Length framing keeps every path and optional link string in a distinct tuple slot.
    for path in [Some(path), Some(target.as_path()), link.as_deref()] {
        let bytes = path.map_or(&[][..], |p| p.as_os_str().as_encoded_bytes());
        hash.update(bytes.len().to_le_bytes());
        hash.update(bytes);
    }
    for metadata in [&root, &alias, &target_root, &socket] {
        hash.update(metadata.dev().to_le_bytes());
        hash.update(metadata.ino().to_le_bytes());
        hash.update(metadata.uid().to_le_bytes());
        hash.update(metadata.mode().to_le_bytes());
    }
    Ok(format!("sha256:{:x}", hash.finalize()))
}

/// Resolves the selected native binary or the exact official npm package layout.
/// No package JavaScript or shell wrapper is executed during resolution.
#[must_use]
pub fn owned_codex_executable(path: &Path) -> Option<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use std::io::Read as _;
        fn native(path: &Path) -> bool {
            let mut magic = [0u8; 4];
            std::fs::File::open(path)
                .and_then(|mut f| f.read_exact(&mut magic))
                .is_ok()
                && matches!(
                    magic,
                    [0xcf, 0xfa, 0xed, 0xfe]
                        | [0xfe, 0xed, 0xfa, 0xcf]
                        | [0xca, 0xfe, 0xba, 0xbe]
                        | [0xbe, 0xba, 0xfe, 0xca]
                )
        }
        let path = path.canonicalize().ok()?;
        if native(&path) {
            return Some(path);
        }
        if path.file_name()?.to_str()? != "codex.js"
            || path.parent()?.file_name()?.to_str()? != "bin"
        {
            return None;
        }
        let base = path.parent()?.parent()?;
        if base.file_name()?.to_str()? != "codex"
            || base.parent()?.file_name()?.to_str()? != "@openai"
        {
            return None;
        }
        #[cfg(target_arch = "aarch64")]
        let (package, target) = ("codex-darwin-arm64", "aarch64-apple-darwin");
        #[cfg(target_arch = "x86_64")]
        let (package, target) = ("codex-darwin-x64", "x86_64-apple-darwin");
        let mut found = Vec::new();
        for root in [
            base.join("node_modules/@openai"),
            base.parent()?.to_path_buf(),
        ] {
            let candidate = root
                .join(package)
                .join("vendor")
                .join(target)
                .join("bin/codex");
            if native(&candidate)
                && let Ok(candidate) = candidate.canonicalize()
                && !found.contains(&candidate)
            {
                found.push(candidate);
            }
        }
        if let [path] = found.as_slice() {
            Some(path.clone())
        } else {
            None
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// Executes the stock engine in a separate native session without a shell or protocol relay.
/// # Errors
/// Returns unsupported on platforms without a verified boundary, or an exec/session error.
pub fn exec_owned_codex_engine(
    executable: &Path,
    arguments: &[String],
) -> Result<(), PlatformError> {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::process::CommandExt;
        nix::unistd::setsid()
            .map_err(|_| PlatformError::unavailable("create owned engine session"))?;
        let _error = std::process::Command::new(executable)
            .args(arguments)
            .exec();
        Err(PlatformError::unavailable("execute owned engine"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (executable, arguments);
        Err(PlatformError::unavailable(
            "owned Codex runtime unsupported",
        ))
    }
}

pub struct OwnedCodexEngine {
    identity: HostCodexRuntimeIdentity,
    #[cfg(target_os = "macos")]
    child: tokio::sync::Mutex<tokio::process::Child>,
    #[cfg(target_os = "macos")]
    boundary: OwnedProcessTree,
    #[cfg(target_os = "macos")]
    root: std::path::PathBuf,
    #[cfg(target_os = "macos")]
    cleanup_confirmed: std::sync::atomic::AtomicBool,
}

impl OwnedCodexEngine {
    /// Starts one engine after the composition's version/configuration admission.
    /// # Errors
    /// Returns unsupported, startup, boundary or identity errors; never retries another route.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_async))]
    pub async fn launch(
        helper: &Path,
        executable: &Path,
        cwd: &Path,
        plan: &HostCodexRuntimeLaunch,
        config_overrides: &[String],
    ) -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            Self::launch_native(helper, executable, cwd, plan, config_overrides).await
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (helper, executable, cwd, plan, config_overrides);
            Err(PlatformError::unavailable(
                "owned Codex runtime unsupported",
            ))
        }
    }

    #[must_use]
    pub const fn identity(&self) -> &HostCodexRuntimeIdentity {
        &self.identity
    }

    /// Rechecks the exact process instance; PID reuse cannot restore an old engine.
    /// # Errors
    /// Returns a native inspection error instead of treating unknown as dead/idle.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_async))]
    pub async fn is_alive(&self) -> Result<bool, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            if self
                .child
                .lock()
                .await
                .try_wait()
                .map_err(|_| PlatformError::unavailable("poll owned engine"))?
                .is_some()
            {
                return Ok(false);
            }
            match crate::native_process_snapshot(self.identity.process_id) {
                Ok(snapshot) => Ok(snapshot.identity == self.process()),
                Err(error) if error.code == crate::PlatformErrorCode::NotFound => Ok(false),
                Err(error) => Err(error),
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(PlatformError::unavailable(
                "owned Codex runtime unsupported",
            ))
        }
    }

    #[cfg(target_os = "macos")]
    fn process(&self) -> NativeProcessIdentity {
        NativeProcessIdentity {
            process_id: self.identity.process_id,
            started_at_us: self.identity.started_at,
        }
    }

    /// Terminates only the exact session boundary created by this launch, including children.
    /// # Errors
    /// Propagates native failure; unknown boundaries never count as successful cleanup.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_async))]
    pub async fn terminate(&self) -> Result<TerminalTreeTermination, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let reap = async {
                for _ in 0..300 {
                    if self
                        .child
                        .lock()
                        .await
                        .try_wait()
                        .map_err(|_| PlatformError::unavailable("reap owned engine"))?
                        .is_some()
                    {
                        return Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                Ok::<(), PlatformError>(())
            };
            let kill = async {
                tokio::time::timeout(std::time::Duration::from_secs(5), self.boundary.terminate())
                    .await
                    .unwrap_or(Ok(TerminalTreeTermination::OutcomeUnknown))
            };
            let (outcome, reaped) = tokio::join!(kill, reap);
            reaped?;
            if matches!(outcome, Ok(TerminalTreeTermination::Confirmed)) {
                self.cleanup_confirmed
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            outcome
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(PlatformError::unavailable(
                "owned Codex runtime unsupported",
            ))
        }
    }
}

#[cfg(target_os = "macos")]
impl OwnedCodexEngine {
    async fn launch_native(
        helper: &Path,
        executable: &Path,
        cwd: &Path,
        plan: &HostCodexRuntimeLaunch,
        config_overrides: &[String],
    ) -> Result<Self, PlatformError> {
        use std::{
            os::unix::fs::PermissionsExt as _,
            process::Stdio,
            time::{Duration, Instant},
        };
        if !plan.home.is_absolute()
            || !plan.home.is_dir()
            || plan.home.canonicalize().ok().as_deref() != Some(plan.home.as_path())
            || !executable.is_absolute()
            || executable.canonicalize().ok().as_deref() != Some(executable)
        {
            return Err(PlatformError::unavailable(
                "owned engine requires canonical paths",
            ));
        }
        let root = tempfile::Builder::new()
            .prefix("vk-engine-")
            .tempdir_in("/private/tmp")
            .map_err(|_| PlatformError::unavailable("create private engine directory"))?;
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))
            .map_err(|_| PlatformError::unavailable("protect private engine directory"))?;
        // A private directory and short canonical path protect the Unix socket namespace.
        let endpoint = format!("unix://{}", root.path().join("engine.sock").display());
        let mut child = tokio::process::Command::new(helper)
            .arg(CODEX_ENGINE_EXEC_ARGUMENT)
            .arg(executable)
            .args(config_overrides)
            .args(["app-server", "--listen", &endpoint])
            .env("CODEX_HOME", &plan.home)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(false)
            .spawn()
            .map_err(|_| PlatformError::unavailable("launch owned engine"))?;
        // From this point a child may exist. Keep its private root on every unconfirmed error,
        // including partial startup, so unwinding cannot unlink a surviving engine's endpoint.
        let root = root.keep();
        let pid = child
            .id()
            .ok_or_else(|| PlatformError::unavailable("owned engine identity missing"))?;
        let starting = serde_json::json!({
            "runtime_generation": plan.runtime_generation, "process_id": pid,
            "supervisor_process_id": std::process::id(),
            "supervisor_started_at_us": crate::native_process_snapshot(std::process::id())?.identity.started_at_us,
            "state": "starting_unconfirmed"
        });
        if write_private_json(&root.join("launch.json"), &starting).is_err() {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(PlatformError::unavailable(
                "record starting engine identity",
            ));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let (identity, boundary) = loop {
            if child
                .try_wait()
                .map_err(|_| PlatformError::unavailable("poll starting engine"))?
                .is_some()
            {
                return Err(PlatformError::unavailable("owned engine startup failed"));
            }
            if let Ok(snapshot) = crate::native_process_snapshot(pid)
                && let Ok(boundary) = OwnedProcessTree::attach(snapshot.identity)
            {
                let process = snapshot.identity;
                break (process, boundary);
            }
            if Instant::now() >= deadline {
                let _ = child.kill().await;
                let _ = child.wait().await;
                // Direct child handle is known, but an unverified tree may have survived.
                return Err(PlatformError::unavailable(
                    "owned engine boundary unavailable",
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let engine = Self {
            identity: HostCodexRuntimeIdentity {
                runtime_generation: plan.runtime_generation,
                process_id: pid,
                started_at: identity.started_at_us,
                endpoint,
                endpoint_identity: None,
            },
            child: tokio::sync::Mutex::new(child),
            boundary,
            root,
            cleanup_confirmed: std::sync::atomic::AtomicBool::new(false),
        };
        let engine = engine.wait_endpoint(deadline).await?;
        // Capture the stock alias only after exact-owned startup; this grants no action lease.
        if write_private_json(&engine.root.join("runtime.json"), engine.identity()).is_err() {
            let _ = engine.terminate().await;
            return Err(PlatformError::unavailable(
                "record private runtime identity",
            ));
        }
        Ok(engine)
    }

    async fn wait_endpoint(self, deadline: std::time::Instant) -> Result<Self, PlatformError> {
        use std::time::{Duration, Instant};
        let mut engine = self;
        loop {
            match engine.is_alive().await {
                Ok(true) => {}
                Ok(false) => {
                    let _ = engine.terminate().await;
                    return Err(PlatformError::unavailable(
                        "owned engine exited during startup",
                    ));
                }
                Err(error) => {
                    let _ = engine.terminate().await;
                    return Err(error);
                }
            }
            let socket = engine.root.join("engine.sock");
            if tokio::net::UnixStream::connect(socket).await.is_ok() {
                let identity = match endpoint_identity(&engine.identity.endpoint) {
                    Ok(identity) => identity,
                    Err(error) => {
                        let _ = engine.terminate().await;
                        return Err(error);
                    }
                };
                engine.identity.endpoint_identity = Some(identity);
                if let Err(error) = validate_owned_codex_endpoint(&engine.identity) {
                    let _ = engine.terminate().await;
                    return Err(error);
                }
                return Ok(engine);
            }
            if Instant::now() >= deadline {
                let _ = engine.terminate().await;
                return Err(PlatformError::unavailable(
                    "owned engine endpoint unavailable",
                ));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

#[cfg(target_os = "macos")]
fn write_private_json(path: &Path, value: &impl serde::Serialize) -> Result<(), PlatformError> {
    use std::{io::Write as _, os::unix::fs::OpenOptionsExt as _};
    let bytes = serde_json::to_vec(value)
        .map_err(|_| PlatformError::unavailable("encode private runtime metadata"))?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(&bytes))
        .map_err(|_| PlatformError::unavailable("record private runtime metadata"))
}

#[cfg(target_os = "macos")]
impl Drop for OwnedCodexEngine {
    fn drop(&mut self) {
        // A surviving/unknown engine keeps its endpoint and identity for orphan diagnosis.
        // Dropping a client or unwinding the Host must not unlink a live runtime's socket.
        if self
            .cleanup_confirmed
            .load(std::sync::atomic::Ordering::Acquire)
        {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod endpoint_tests {
    use super::*;
    use std::os::unix::{
        fs::{PermissionsExt as _, symlink},
        net::UnixListener,
    };

    #[test]
    fn attested_native_alias_rejects_retargeting_inode_replacement_and_missing_proof() {
        let root = tempfile::Builder::new()
            .prefix("vk-endpoint-")
            .tempdir_in("/private/tmp")
            .unwrap();
        let target = tempfile::Builder::new()
            .prefix("vk-socket-")
            .tempdir_in("/private/tmp")
            .unwrap();
        for dir in [root.path(), target.path()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let socket = target.path().join("native.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        let alias = root.path().join("engine.sock");
        symlink(&socket, &alias).unwrap();
        let endpoint = format!("unix://{}", alias.display());
        let process = crate::native_process_snapshot(std::process::id())
            .unwrap()
            .identity;
        let runtime = HostCodexRuntimeIdentity {
            runtime_generation: uuid::Uuid::new_v4(),
            process_id: process.process_id,
            started_at: process.started_at_us,
            endpoint: endpoint.clone(),
            endpoint_identity: Some(endpoint_identity(&endpoint).unwrap()),
        };
        validate_owned_codex_endpoint(&runtime).unwrap();
        let mut old = runtime.clone();
        old.endpoint_identity = None;
        assert!(validate_owned_codex_endpoint(&old).is_err());
        old = runtime.clone();
        old.started_at += 1;
        assert!(validate_owned_codex_endpoint(&old).is_err());
        std::fs::remove_file(&socket).unwrap();
        let _replacement = UnixListener::bind(&socket).unwrap();
        assert!(validate_owned_codex_endpoint(&runtime).is_err());
        let mut recaptured = runtime.clone();
        recaptured.endpoint_identity = Some(endpoint_identity(&endpoint).unwrap());
        validate_owned_codex_endpoint(&recaptured).unwrap();
        let other = target.path().join("other.sock");
        let _other = UnixListener::bind(&other).unwrap();
        std::fs::remove_file(&alias).unwrap();
        symlink(&other, &alias).unwrap();
        assert!(validate_owned_codex_endpoint(&recaptured).is_err());
        std::fs::set_permissions(target.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(endpoint_identity(&endpoint).is_err());
    }
}
