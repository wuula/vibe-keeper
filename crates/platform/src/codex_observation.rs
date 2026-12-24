//! One-shot bounded observation. No user protocol, acknowledgement, retry or durable queue.
use std::path::Path;

pub const CODEX_OBSERVE_ARGUMENT: &str = "--codex-observe";

/// Same-machine capture watermark; older queued events cannot restore a restarted observer.
/// # Errors
/// Returns unsupported when the platform has no verified observation implementation.
pub fn owned_codex_observation_sequence() -> Result<u64, crate::PlatformError> {
    #[cfg(target_os = "macos")]
    {
        macos::monotonic_ns()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(crate::PlatformError::unavailable(
            "owned observation unsupported",
        ))
    }
}

/// Best-effort hidden CLI entry. Every failure is a silent dropped observation.
pub fn run_owned_codex_observer(context: &Path, event: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = macos::send(context, event);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (context, event);
    }
}

#[cfg(target_os = "macos")]
pub use macos::OwnedCodexObserver;

#[cfg(target_os = "macos")]
mod macos {
    use super::Path;
    use crate::{
        NativeProcessIdentity, PlatformError, native_process_is_descendant, native_process_snapshot,
    };
    use hmac::{Hmac, Mac};
    use serde::{Deserialize, Serialize};
    use sha2::Sha256;
    use std::{
        collections::VecDeque,
        fs::OpenOptions,
        io::{Read, Write},
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        path::PathBuf,
        sync::{Mutex, OnceLock},
        time::{Duration, Instant},
    };
    use uuid::Uuid;
    use vibe_protocol::{CodexHookEvent, HostCodexObservation, HostCodexRuntimeIdentity};
    use zeroize::Zeroizing;

    const MAX_INPUT: usize = 64 * 1024;
    const MAX_CONTEXT: u64 = 4096;
    const MAX_PACKET: usize = 4096;
    const QUEUE_CAPACITY: usize = 64;
    const SEEN_CAPACITY: usize = 256;
    const READ_BUDGET: Duration = Duration::from_millis(20);
    const MAX_AGE_NS: u64 = 30_000_000_000;

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HookContext {
        runtime_generation: Uuid,
        engine_process_id: u32,
        engine_started_at_us: u64,
        endpoint: PathBuf,
        key: [u8; 32],
    }

    impl Drop for HookContext {
        fn drop(&mut self) {
            zeroize::Zeroize::zeroize(&mut self.key);
        }
    }

    impl HookContext {
        fn engine(&self) -> NativeProcessIdentity {
            NativeProcessIdentity {
                process_id: self.engine_process_id,
                started_at_us: self.engine_started_at_us,
            }
        }
    }

    #[derive(Deserialize)]
    struct HookPayload {
        session_id: Uuid,
        hook_event_name: CodexHookEvent,
        #[serde(default)]
        turn_id: Option<String>,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct UnsignedObservation {
        observation: HostCodexObservation,
        event_id: Uuid,
        engine_process_id: u32,
        engine_started_at_us: u64,
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SignedObservation {
        event: UnsignedObservation,
        mac: Vec<u8>,
    }

    #[derive(Default)]
    struct Inbox {
        queue: VecDeque<HostCodexObservation>,
        seen: VecDeque<Uuid>,
        last_prompt: u64,
    }

    /// Host-owned bounded ingress, independent of Service and its metadata/guard work.
    pub struct OwnedCodexObserver {
        runtime_generation: Uuid,
        root: PathBuf,
        socket: tokio::net::UnixDatagram,
        key: Zeroizing<[u8; 32]>,
        engine: OnceLock<NativeProcessIdentity>,
        inbox: Mutex<Inbox>,
    }

    impl OwnedCodexObserver {
        /// # Errors
        /// Returns a private-directory/socket error before an engine is started.
        pub fn stage(runtime_generation: Uuid) -> Result<Self, PlatformError> {
            let root = tempfile::Builder::new()
                .prefix("vk-observe-")
                .tempdir_in("/private/tmp")
                .map_err(|_| unavailable())?;
            std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700))
                .map_err(|_| unavailable())?;
            let socket = tokio::net::UnixDatagram::bind(root.path().join("events.sock"))
                .map_err(|_| unavailable())?;
            std::fs::set_permissions(
                root.path().join("events.sock"),
                std::fs::Permissions::from_mode(0o600),
            )
            .map_err(|_| unavailable())?;
            let mut key = Zeroizing::new([0u8; 32]);
            key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
            key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
            Ok(Self {
                runtime_generation,
                root: root.keep(),
                socket,
                key,
                engine: OnceLock::new(),
                inbox: Mutex::new(Inbox::default()),
            })
        }

        #[must_use]
        pub fn context_path(&self) -> PathBuf {
            self.root.join("context.json")
        }

        /// Registers once, after the Host has established the exact engine boundary.
        /// # Errors
        /// Rejects changed generations, duplicate registration, unsafe files or native identity.
        pub fn register(&self, runtime: &HostCodexRuntimeIdentity) -> Result<(), PlatformError> {
            let identity = NativeProcessIdentity {
                process_id: runtime.process_id,
                started_at_us: runtime.started_at,
            };
            if runtime.runtime_generation != self.runtime_generation
                || native_process_snapshot(identity.process_id)?.identity != identity
            {
                return Err(unavailable());
            }
            self.engine.set(identity).map_err(|_| unavailable())?;
            let context = HookContext {
                runtime_generation: self.runtime_generation,
                engine_process_id: identity.process_id,
                engine_started_at_us: identity.started_at_us,
                endpoint: self.root.join("events.sock"),
                key: *self.key,
            };
            let bytes = Zeroizing::new(serde_json::to_vec(&context).map_err(|_| unavailable())?);
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(self.context_path())
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|_| unavailable())
        }

        /// Receives at most one datagram. A slow consumer never applies backpressure to Hook.
        pub async fn receive_one(&self) {
            let mut packet = [0u8; MAX_PACKET + 1];
            if let Ok(length) = self.socket.recv(&mut packet).await
                && length <= MAX_PACKET
            {
                let _ = self.accept(&packet[..length]);
            }
        }

        fn accept(&self, packet: &[u8]) -> Result<(), PlatformError> {
            if packet.len() > MAX_PACKET {
                return Err(unavailable());
            }
            let signed: SignedObservation =
                serde_json::from_slice(packet).map_err(|_| unavailable())?;
            let bytes = serde_json::to_vec(&signed.event).map_err(|_| unavailable())?;
            let mut mac =
                Hmac::<Sha256>::new_from_slice(self.key.as_ref()).map_err(|_| unavailable())?;
            mac.update(&bytes);
            mac.verify_slice(&signed.mac).map_err(|_| unavailable())?;
            let event = signed.event;
            let identity = self.engine.get().ok_or_else(unavailable)?;
            let observation = &event.observation;
            let now = monotonic_ns()?;
            if observation.runtime_generation != self.runtime_generation
                || observation.native_session_id.is_nil()
                || event.engine_process_id != identity.process_id
                || event.engine_started_at_us != identity.started_at_us
                || native_process_snapshot(identity.process_id)?.identity != *identity
                || observation.sequence > now
                || now - observation.sequence > MAX_AGE_NS
                || !valid_turn(observation.event, observation.native_turn_id.as_deref())
            {
                return Err(unavailable());
            }
            let mut inbox = self.inbox.lock().map_err(|_| unavailable())?;
            if inbox.seen.contains(&event.event_id) {
                return Err(unavailable());
            }
            if observation.event == CodexHookEvent::UserPromptSubmit {
                if observation.sequence <= inbox.last_prompt {
                    return Err(unavailable());
                }
                inbox.last_prompt = observation.sequence;
            }
            if inbox.seen.len() == SEEN_CAPACITY {
                inbox.seen.pop_front();
            }
            inbox.seen.push_back(event.event_id);
            if inbox.queue.len() < QUEUE_CAPACITY {
                inbox.queue.push_back(event.observation);
            }
            Ok(())
        }

        /// Drains a bounded metadata batch. Transport failure can lose an observation by design.
        #[must_use]
        pub fn drain(&self) -> Vec<HostCodexObservation> {
            let Ok(now) = monotonic_ns() else {
                return vec![];
            };
            let Ok(mut inbox) = self.inbox.lock() else {
                return vec![];
            };
            inbox
                .queue
                .drain(..)
                .filter(|event| now.saturating_sub(event.sequence) <= MAX_AGE_NS)
                .collect()
        }

        /// Removes only this observer's artifacts after confirmed engine/tree cleanup.
        /// # Errors
        /// Returns a cleanup error; unknown engines must keep their private context.
        pub fn cleanup_confirmed(&self) -> Result<(), PlatformError> {
            std::fs::remove_dir_all(&self.root).map_err(|_| unavailable())
        }
    }

    fn valid_turn(event: CodexHookEvent, turn: Option<&str>) -> bool {
        match turn {
            Some(value) => {
                !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
            }
            None => event == CodexHookEvent::SessionStart,
        }
    }

    fn read_context(path: &Path) -> Result<HookContext, PlatformError> {
        let parent = path.parent().ok_or_else(unavailable)?;
        let directory = std::fs::symlink_metadata(parent).map_err(|_| unavailable())?;
        if !directory.is_dir()
            || directory.file_type().is_symlink()
            || directory.uid() != nix::unistd::getuid().as_raw()
            || directory.mode() & 0o777 != 0o700
            || parent.canonicalize().ok().as_deref() != Some(parent)
        {
            return Err(unavailable());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| unavailable())?;
        let metadata = file.metadata().map_err(|_| unavailable())?;
        if !metadata.is_file()
            || metadata.uid() != nix::unistd::getuid().as_raw()
            || metadata.mode() & 0o077 != 0
            || metadata.len() > MAX_CONTEXT
        {
            return Err(unavailable());
        }
        let mut raw = Zeroizing::new(Vec::new());
        file.take(MAX_CONTEXT + 1)
            .read_to_end(&mut raw)
            .map_err(|_| unavailable())?;
        if raw.len() as u64 > MAX_CONTEXT {
            return Err(unavailable());
        }
        serde_json::from_slice(&raw).map_err(|_| unavailable())
    }

    pub(super) fn send(context_path: &Path, event_name: &str) -> Result<(), PlatformError> {
        let deadline = Instant::now() + READ_BUDGET;
        let raw = read_stdin(deadline)?;
        let payload: HookPayload = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
        let captured_ns = monotonic_ns()?;
        let event: CodexHookEvent =
            serde_json::from_value(serde_json::Value::String(event_name.to_owned()))
                .map_err(|_| unavailable())?;
        if payload.session_id.is_nil()
            || payload.hook_event_name != event
            || !valid_turn(event, payload.turn_id.as_deref())
        {
            return Err(unavailable());
        }
        let context = read_context(context_path)?;
        let source = native_process_snapshot(std::process::id())?.identity;
        if !native_process_is_descendant(source, context.engine())? || Instant::now() >= deadline {
            return Err(unavailable());
        }
        let event = UnsignedObservation {
            observation: HostCodexObservation {
                runtime_generation: context.runtime_generation,
                native_session_id: payload.session_id,
                native_turn_id: payload.turn_id,
                event,
                sequence: captured_ns,
            },
            event_id: Uuid::new_v4(),
            engine_process_id: context.engine_process_id,
            engine_started_at_us: context.engine_started_at_us,
        };
        let bytes = serde_json::to_vec(&event).map_err(|_| unavailable())?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&context.key).map_err(|_| unavailable())?;
        mac.update(&bytes);
        let packet = serde_json::to_vec(&SignedObservation {
            event,
            mac: mac.finalize().into_bytes().to_vec(),
        })
        .map_err(|_| unavailable())?;
        if Instant::now() >= deadline || packet.len() > MAX_PACKET {
            return Err(unavailable());
        }
        let socket = std::os::unix::net::UnixDatagram::unbound().map_err(|_| unavailable())?;
        socket.set_nonblocking(true).map_err(|_| unavailable())?;
        // Exactly one send, no connect, ACK, retry, file queue, business query or subprocess.
        let _ = socket.send_to(&packet, &context.endpoint);
        Ok(())
    }

    #[allow(unsafe_code)]
    pub(super) fn monotonic_ns() -> Result<u64, PlatformError> {
        let mut time = nix::libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid writable timespec and a supported monotonic clock; check result first.
        if unsafe { nix::libc::clock_gettime(nix::libc::CLOCK_MONOTONIC, &raw mut time) } != 0 {
            return Err(unavailable());
        }
        u64::try_from(time.tv_sec)
            .ok()
            .and_then(|seconds| seconds.checked_mul(1_000_000_000))
            .and_then(|seconds| {
                u64::try_from(time.tv_nsec)
                    .ok()
                    .and_then(|ns| seconds.checked_add(ns))
            })
            .ok_or_else(unavailable)
    }

    #[allow(unsafe_code)]
    fn read_stdin(deadline: Instant) -> Result<Zeroizing<Vec<u8>>, PlatformError> {
        // SAFETY: fcntl operates only on this short-lived CLI process's stdin descriptor.
        let flags = unsafe { nix::libc::fcntl(0, nix::libc::F_GETFL) };
        if flags < 0
            || unsafe { nix::libc::fcntl(0, nix::libc::F_SETFL, flags | nix::libc::O_NONBLOCK) } < 0
        {
            return Err(unavailable());
        }
        let mut raw = Zeroizing::new(Vec::with_capacity(4096));
        let mut input = std::io::stdin().lock();
        loop {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(unavailable)?;
            let mut descriptor = nix::libc::pollfd {
                fd: 0,
                events: nix::libc::POLLIN,
                revents: 0,
            };
            let timeout = i32::try_from(remaining.as_millis().max(1)).map_err(|_| unavailable())?;
            // SAFETY: one fully initialized pollfd, finite timeout; no borrowed buffers survive.
            let ready = unsafe { nix::libc::poll(&raw mut descriptor, 1, timeout) };
            if ready <= 0 {
                return Err(unavailable());
            }
            let mut chunk = [0u8; 4096];
            match input.read(&mut chunk) {
                Ok(0) => return Ok(raw),
                Ok(length) => {
                    if raw.len() + length > MAX_INPUT {
                        return Err(unavailable());
                    }
                    raw.extend_from_slice(&chunk[..length]);
                    zeroize::Zeroize::zeroize(&mut chunk);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return Err(unavailable()),
            }
        }
    }

    fn unavailable() -> PlatformError {
        PlatformError::unavailable("owned observation unavailable")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn fixture() -> OwnedCodexObserver {
            let receiver = OwnedCodexObserver::stage(Uuid::new_v4()).unwrap();
            let identity = native_process_snapshot(std::process::id())
                .unwrap()
                .identity;
            receiver
                .register(&HostCodexRuntimeIdentity {
                    runtime_generation: receiver.runtime_generation,
                    process_id: identity.process_id,
                    started_at: identity.started_at_us,
                    endpoint: "private-test-only".into(),
                    endpoint_identity: None,
                })
                .unwrap();
            receiver
        }

        fn event(
            receiver: &OwnedCodexObserver,
            kind: CodexHookEvent,
            sequence: u64,
        ) -> UnsignedObservation {
            let engine = receiver.engine.get().unwrap();
            UnsignedObservation {
                event_id: Uuid::new_v4(),
                engine_process_id: engine.process_id,
                engine_started_at_us: engine.started_at_us,
                observation: HostCodexObservation {
                    runtime_generation: receiver.runtime_generation,
                    native_session_id: Uuid::new_v4(),
                    native_turn_id: Some("native-turn".into()),
                    event: kind,
                    sequence,
                },
            }
        }

        fn sign(receiver: &OwnedCodexObserver, event: UnsignedObservation) -> Vec<u8> {
            let mut mac = Hmac::<Sha256>::new_from_slice(receiver.key.as_ref()).unwrap();
            mac.update(&serde_json::to_vec(&event).unwrap());
            serde_json::to_vec(&SignedObservation {
                event,
                mac: mac.finalize().into_bytes().to_vec(),
            })
            .unwrap()
        }

        #[tokio::test]
        async fn authenticated_capture_order_rejects_replay_old_generation_and_forgery() {
            let receiver = fixture();
            let now = monotonic_ns().unwrap();
            let packet = sign(
                &receiver,
                event(&receiver, CodexHookEvent::UserPromptSubmit, now),
            );
            receiver.accept(&packet).unwrap();
            assert!(receiver.accept(&packet).is_err());
            assert!(
                receiver
                    .accept(&sign(
                        &receiver,
                        event(&receiver, CodexHookEvent::UserPromptSubmit, now - 1)
                    ))
                    .is_err()
            );
            // A delayed Stop is allowed as turn metadata and cannot advance the prompt high-water.
            receiver
                .accept(&sign(
                    &receiver,
                    event(&receiver, CodexHookEvent::Stop, now - 2),
                ))
                .unwrap();
            assert_eq!(receiver.inbox.lock().unwrap().last_prompt, now);
            let mut old = event(&receiver, CodexHookEvent::UserPromptSubmit, now + 1);
            old.observation.runtime_generation = Uuid::new_v4();
            assert!(receiver.accept(&sign(&receiver, old)).is_err());
            let mut forged: SignedObservation = serde_json::from_slice(&packet).unwrap();
            forged.event.observation.native_session_id = Uuid::new_v4();
            assert!(
                receiver
                    .accept(&serde_json::to_vec(&forged).unwrap())
                    .is_err()
            );
            let mut changed = event(&receiver, CodexHookEvent::Stop, now);
            changed.engine_started_at_us += 1;
            assert!(receiver.accept(&sign(&receiver, changed)).is_err());
            assert_eq!(receiver.drain().len(), 2);
            receiver.cleanup_confirmed().unwrap();
        }

        #[tokio::test]
        async fn full_ingress_drops_metadata_and_remains_usable_after_drain() {
            let receiver = fixture();
            for _ in 0..512 {
                receiver
                    .accept(&sign(
                        &receiver,
                        event(&receiver, CodexHookEvent::Stop, monotonic_ns().unwrap()),
                    ))
                    .unwrap();
            }
            assert_eq!(receiver.inbox.lock().unwrap().queue.len(), QUEUE_CAPACITY);
            assert_eq!(receiver.inbox.lock().unwrap().seen.len(), SEEN_CAPACITY);
            assert_eq!(receiver.drain().len(), QUEUE_CAPACITY);
            receiver
                .accept(&sign(
                    &receiver,
                    event(
                        &receiver,
                        CodexHookEvent::UserPromptSubmit,
                        monotonic_ns().unwrap(),
                    ),
                ))
                .unwrap();
            assert_eq!(receiver.drain().len(), 1);
            receiver.cleanup_confirmed().unwrap();
        }

        #[tokio::test]
        async fn stale_invalid_and_public_or_linked_capabilities_never_authorize_events() {
            let receiver = fixture();
            let mut invalid = event(&receiver, CodexHookEvent::Stop, monotonic_ns().unwrap());
            invalid.observation.native_turn_id = None;
            assert!(receiver.accept(&sign(&receiver, invalid)).is_err());
            let old = monotonic_ns().unwrap().saturating_sub(MAX_AGE_NS + 1);
            assert!(
                receiver
                    .accept(&sign(
                        &receiver,
                        event(&receiver, CodexHookEvent::SessionStart, old)
                    ))
                    .is_err()
            );
            let path = receiver.context_path();
            assert!(read_context(&path).is_ok());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read_context(&path).is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            let link = receiver.root.join("linked.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(read_context(&link).is_err());
            receiver.cleanup_confirmed().unwrap();
        }
    }
}
