use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
};

use async_trait::async_trait;
use vibe_protocol::{TerminalId, WindowId};

use crate::{
    CredentialKey, CredentialStore, KeyInput, LocalConnection, LocalEndpoint, LocalListener,
    LocalTransport, PlatformError, PlatformErrorCode, ProcessIdentity, ProcessPlatform,
    SecretBytes, ServiceDefinition, ServiceManager, ServiceStatus, TerminalHostIdentity,
    TerminalLaunchRequest, TerminalPlatform, WindowCapabilities, WindowDescriptor, WindowPlatform,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlatformOperation {
    LaunchTerminal,
    ValidateTerminal,
    TerminateTerminal,
    ProcessIdentity,
    ProcessTerminate,
    ProcessAncestry,
    ListWindows,
    FocusWindow,
    SendText,
    SendKey,
    StoreCredential,
    LoadCredential,
    DeleteCredential,
    InstallService,
    UninstallService,
    StartService,
    StopService,
    ServiceStatus,
    BindTransport,
    ConnectTransport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlatformCall {
    Operation(PlatformOperation),
    Terminal(PlatformOperation, TerminalId),
    Window(PlatformOperation, WindowId),
    Named(PlatformOperation, String),
}

#[derive(Debug, Clone)]
pub struct FakePlatform {
    state: Arc<Mutex<FakeState>>,
}

#[derive(Debug)]
struct FakeState {
    next_process_id: u32,
    calls: Vec<PlatformCall>,
    failures: VecDeque<(PlatformOperation, PlatformError)>,
    terminals: HashMap<TerminalId, TerminalHostIdentity>,
    processes: HashMap<u32, ProcessIdentity>,
    ancestors: HashMap<ProcessIdentity, ProcessIdentity>,
    windows: Vec<WindowDescriptor>,
    terminal_panes: HashMap<(WindowId, ProcessIdentity), String>,
    window_capabilities: WindowCapabilities,
    credentials: HashMap<String, Vec<u8>>,
    services: HashMap<String, ServiceStatus>,
    listeners: HashMap<String, Arc<Mutex<VecDeque<FakeConnection>>>>,
}

impl Default for FakePlatform {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeState {
                next_process_id: 10_000,
                calls: Vec::new(),
                failures: VecDeque::new(),
                terminals: HashMap::new(),
                processes: HashMap::new(),
                ancestors: HashMap::new(),
                windows: Vec::new(),
                terminal_panes: HashMap::new(),
                window_capabilities: WindowCapabilities::all_available(),
                credentials: HashMap::new(),
                services: HashMap::new(),
                listeners: HashMap::new(),
            })),
        }
    }
}

impl FakePlatform {
    /// Sets the selected pane for an exact process; changing it simulates tab switches.
    pub fn set_terminal_pane(&self, window: WindowId, process: ProcessIdentity, pane: &str) {
        self.lock()
            .terminal_panes
            .insert((window, process), pane.to_owned());
    }
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues a one-shot failure for the next matching operation.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn fail_next(&self, operation: PlatformOperation, error: PlatformError) {
        self.lock().failures.push_back((operation, error));
    }

    /// Adds a known process identity for deterministic inspection.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn add_process(&self, identity: ProcessIdentity) {
        self.lock().processes.insert(identity.process_id, identity);
    }

    /// Records a direct parent relation used by ancestry queries.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn set_parent(&self, child: ProcessIdentity, parent: ProcessIdentity) {
        self.lock().ancestors.insert(child, parent);
    }

    /// Adds a discoverable window.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn add_window(&self, window: WindowDescriptor) {
        self.lock().windows.push(window);
    }

    /// Replaces all discoverable windows, allowing tests to model handle and PID reuse.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn set_windows(&self, windows: Vec<WindowDescriptor>) {
        self.lock().windows = windows;
    }

    /// Changes the capability snapshot returned by the fake platform.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    pub fn set_window_capabilities(&self, capabilities: WindowCapabilities) {
        self.lock().window_capabilities = capabilities;
    }

    /// Returns the ordered call log.
    ///
    /// # Panics
    ///
    /// Panics only if another thread poisoned the test double's mutex.
    #[must_use]
    pub fn calls(&self) -> Vec<PlatformCall> {
        self.lock().calls.clone()
    }

    fn lock(&self) -> MutexGuard<'_, FakeState> {
        self.state.lock().expect("fake platform mutex poisoned")
    }
}

fn take_failure(state: &mut FakeState, operation: PlatformOperation) -> Result<(), PlatformError> {
    if let Some(index) = state
        .failures
        .iter()
        .position(|(candidate, _)| *candidate == operation)
    {
        let (_, error) = state.failures.remove(index).expect("matching entry exists");
        return Err(error);
    }
    Ok(())
}

#[async_trait]
impl TerminalPlatform for FakePlatform {
    async fn launch(
        &self,
        request: &TerminalLaunchRequest,
    ) -> Result<TerminalHostIdentity, PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Terminal(
            PlatformOperation::LaunchTerminal,
            request.terminal_id,
        ));
        take_failure(&mut state, PlatformOperation::LaunchTerminal)?;
        if state.terminals.contains_key(&request.terminal_id) {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "terminal already launched",
                false,
            ));
        }
        let process_id = state.next_process_id;
        state.next_process_id = state
            .next_process_id
            .checked_add(1)
            .ok_or_else(|| PlatformError::unavailable("fake process id exhausted"))?;
        let process = ProcessIdentity {
            process_id,
            started_at: u64::from(process_id),
        };
        let identity = TerminalHostIdentity {
            terminal_id: request.terminal_id,
            host_generation: request.host_generation,
            process,
            endpoint: LocalEndpoint::parse(format!("fake-terminal-{process_id}"))?,
        };
        state.processes.insert(process_id, process);
        state
            .terminals
            .insert(request.terminal_id, identity.clone());
        Ok(identity)
    }

    async fn validate(&self, identity: &TerminalHostIdentity) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Terminal(
            PlatformOperation::ValidateTerminal,
            identity.terminal_id,
        ));
        take_failure(&mut state, PlatformOperation::ValidateTerminal)?;
        if state.terminals.get(&identity.terminal_id) == Some(identity) {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "terminal host identity mismatch",
                false,
            ))
        }
    }

    async fn terminate(&self, identity: &TerminalHostIdentity) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Terminal(
            PlatformOperation::TerminateTerminal,
            identity.terminal_id,
        ));
        take_failure(&mut state, PlatformOperation::TerminateTerminal)?;
        if state.terminals.get(&identity.terminal_id) != Some(identity) {
            return Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "terminal host identity mismatch",
                false,
            ));
        }
        state.terminals.remove(&identity.terminal_id);
        Ok(())
    }
}

#[async_trait]
impl ProcessPlatform for FakePlatform {
    async fn identity(&self, process_id: u32) -> Result<ProcessIdentity, PlatformError> {
        let mut state = self.lock();
        state
            .calls
            .push(PlatformCall::Operation(PlatformOperation::ProcessIdentity));
        take_failure(&mut state, PlatformOperation::ProcessIdentity)?;
        state.processes.get(&process_id).copied().ok_or_else(|| {
            PlatformError::new(PlatformErrorCode::NotFound, "process not found", false)
        })
    }

    async fn terminate_process(&self, identity: ProcessIdentity) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state
            .calls
            .push(PlatformCall::Operation(PlatformOperation::ProcessTerminate));
        take_failure(&mut state, PlatformOperation::ProcessTerminate)?;
        if state.processes.get(&identity.process_id).copied() == Some(identity) {
            state.processes.remove(&identity.process_id);
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "process identity changed",
                false,
            ))
        }
    }

    async fn is_descendant(
        &self,
        child: ProcessIdentity,
        ancestor: ProcessIdentity,
    ) -> Result<bool, PlatformError> {
        let mut state = self.lock();
        state
            .calls
            .push(PlatformCall::Operation(PlatformOperation::ProcessAncestry));
        take_failure(&mut state, PlatformOperation::ProcessAncestry)?;
        let mut current = child;
        while let Some(parent) = state.ancestors.get(&current).copied() {
            if parent == ancestor {
                return Ok(true);
            }
            current = parent;
        }
        Ok(false)
    }
}

#[async_trait]
impl WindowPlatform for FakePlatform {
    async fn terminal_pane(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
    ) -> Result<String, PlatformError> {
        let state = self.lock();
        if !state.windows.contains(window)
            || state.processes.get(&process.process_id) != Some(&process)
            || !state.window_capabilities.text_input.available
            || !state.window_capabilities.key_input.available
        {
            return Err(PlatformError::unavailable(
                "exact terminal input is unavailable",
            ));
        }
        state
            .terminal_panes
            .get(&(window.window_id, process))
            .cloned()
            .ok_or_else(|| PlatformError::unavailable("pane is unavailable"))
    }
    async fn send_terminal_text(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
        text: &str,
    ) -> Result<(), PlatformError> {
        if self.terminal_pane(window, process).await? != pane {
            return Err(PlatformError::unavailable("pane changed"));
        }
        self.send_text(window, text).await
    }
    async fn send_terminal_escape(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        if self.terminal_pane(window, process).await? != pane {
            return Err(PlatformError::unavailable("pane changed"));
        }
        self.send_key(window, &KeyInput::Escape).await
    }
    async fn send_terminal_enter(
        &self,
        window: &WindowDescriptor,
        process: ProcessIdentity,
        pane: &str,
    ) -> Result<(), PlatformError> {
        if self.terminal_pane(window, process).await? != pane {
            return Err(PlatformError::unavailable("pane changed"));
        }
        self.send_key(window, &KeyInput::Enter).await
    }
    async fn capabilities(&self) -> WindowCapabilities {
        self.lock().window_capabilities.clone()
    }

    async fn windows(&self) -> Result<Vec<WindowDescriptor>, PlatformError> {
        let mut state = self.lock();
        state
            .calls
            .push(PlatformCall::Operation(PlatformOperation::ListWindows));
        take_failure(&mut state, PlatformOperation::ListWindows)?;
        Ok(state.windows.clone())
    }

    async fn focus(&self, window: &WindowDescriptor) -> Result<(), PlatformError> {
        self.window_operation(PlatformOperation::FocusWindow, window)
    }

    async fn send_text(&self, window: &WindowDescriptor, _text: &str) -> Result<(), PlatformError> {
        self.window_operation(PlatformOperation::SendText, window)
    }

    async fn send_key(
        &self,
        window: &WindowDescriptor,
        _key: &KeyInput,
    ) -> Result<(), PlatformError> {
        self.window_operation(PlatformOperation::SendKey, window)
    }
}

impl FakePlatform {
    fn window_operation(
        &self,
        operation: PlatformOperation,
        window: &WindowDescriptor,
    ) -> Result<(), PlatformError> {
        let mut state = self.lock();
        let unsupported = match operation {
            PlatformOperation::FocusWindow => {
                window.control_level == crate::WindowControlLevel::ObserveOnly
            }
            PlatformOperation::SendText | PlatformOperation::SendKey => {
                window.control_level != crate::WindowControlLevel::TextAndKeys
            }
            _ => false,
        };
        if unsupported {
            return Err(PlatformError::new(
                PlatformErrorCode::Unavailable,
                "window control level does not allow this operation",
                false,
            ));
        }
        state
            .calls
            .push(PlatformCall::Window(operation, window.window_id));
        take_failure(&mut state, operation)?;
        if state.windows.contains(window) {
            Ok(())
        } else {
            Err(PlatformError::new(
                PlatformErrorCode::IdentityMismatch,
                "window identity mismatch",
                false,
            ))
        }
    }
}

#[async_trait]
impl CredentialStore for FakePlatform {
    async fn store(&self, key: &CredentialKey, secret: &SecretBytes) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::StoreCredential,
            key.as_str().to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::StoreCredential)?;
        state
            .credentials
            .insert(key.as_str().to_owned(), secret.expose_secret().to_vec());
        Ok(())
    }

    async fn load(&self, key: &CredentialKey) -> Result<SecretBytes, PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::LoadCredential,
            key.as_str().to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::LoadCredential)?;
        let value = state
            .credentials
            .get(key.as_str())
            .cloned()
            .ok_or_else(|| {
                PlatformError::new(PlatformErrorCode::NotFound, "credential not found", false)
            })?;
        SecretBytes::new(value)
    }

    async fn delete(&self, key: &CredentialKey) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::DeleteCredential,
            key.as_str().to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::DeleteCredential)?;
        state.credentials.remove(key.as_str()).ok_or_else(|| {
            PlatformError::new(PlatformErrorCode::NotFound, "credential not found", false)
        })?;
        Ok(())
    }
}

#[async_trait]
impl ServiceManager for FakePlatform {
    async fn install(&self, definition: &ServiceDefinition) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::InstallService,
            definition.name.clone(),
        ));
        take_failure(&mut state, PlatformOperation::InstallService)?;
        state
            .services
            .insert(definition.name.clone(), ServiceStatus::Stopped);
        Ok(())
    }

    async fn uninstall(&self, name: &str) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::UninstallService,
            name.to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::UninstallService)?;
        state.services.remove(name);
        Ok(())
    }

    async fn start(&self, name: &str) -> Result<(), PlatformError> {
        self.set_service_status(
            name,
            PlatformOperation::StartService,
            ServiceStatus::Running,
        )
    }

    async fn stop(&self, name: &str) -> Result<(), PlatformError> {
        self.set_service_status(name, PlatformOperation::StopService, ServiceStatus::Stopped)
    }

    async fn status(&self, name: &str) -> Result<ServiceStatus, PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::ServiceStatus,
            name.to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::ServiceStatus)?;
        Ok(state
            .services
            .get(name)
            .copied()
            .unwrap_or(ServiceStatus::NotInstalled))
    }
}

impl FakePlatform {
    fn set_service_status(
        &self,
        name: &str,
        operation: PlatformOperation,
        status: ServiceStatus,
    ) -> Result<(), PlatformError> {
        let mut state = self.lock();
        state
            .calls
            .push(PlatformCall::Named(operation, name.to_owned()));
        take_failure(&mut state, operation)?;
        let current = state.services.get_mut(name).ok_or_else(|| {
            PlatformError::new(PlatformErrorCode::NotFound, "service not installed", false)
        })?;
        *current = status;
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct FakeConnection {
    inbox: Arc<Mutex<VecDeque<Vec<u8>>>>,
    peer_inbox: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

#[async_trait]
impl LocalConnection for FakeConnection {
    async fn send(&self, message: &[u8]) -> Result<(), PlatformError> {
        self.peer_inbox
            .lock()
            .map_err(|_| PlatformError::unavailable("fake connection mutex poisoned"))?
            .push_back(message.to_vec());
        Ok(())
    }

    async fn receive(&self) -> Result<Vec<u8>, PlatformError> {
        self.inbox
            .lock()
            .map_err(|_| PlatformError::unavailable("fake connection mutex poisoned"))?
            .pop_front()
            .ok_or_else(|| PlatformError::unavailable("no fake message is ready"))
    }
}

#[derive(Debug)]
struct FakeListener {
    endpoint: LocalEndpoint,
    incoming: Arc<Mutex<VecDeque<FakeConnection>>>,
}

#[async_trait]
impl LocalListener for FakeListener {
    fn endpoint(&self) -> &LocalEndpoint {
        &self.endpoint
    }

    async fn accept(&self) -> Result<Box<dyn LocalConnection>, PlatformError> {
        self.incoming
            .lock()
            .map_err(|_| PlatformError::unavailable("fake listener mutex poisoned"))?
            .pop_front()
            .map(|connection| Box::new(connection) as Box<dyn LocalConnection>)
            .ok_or_else(|| PlatformError::unavailable("no fake connection is ready"))
    }
}

#[async_trait]
impl LocalTransport for FakePlatform {
    async fn bind(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalListener>, PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::BindTransport,
            endpoint.as_str().to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::BindTransport)?;
        if state.listeners.contains_key(endpoint.as_str()) {
            return Err(PlatformError::new(
                PlatformErrorCode::Conflict,
                "endpoint already bound",
                false,
            ));
        }
        let incoming = Arc::new(Mutex::new(VecDeque::new()));
        state
            .listeners
            .insert(endpoint.as_str().to_owned(), Arc::clone(&incoming));
        Ok(Box::new(FakeListener {
            endpoint: endpoint.clone(),
            incoming,
        }))
    }

    async fn connect(
        &self,
        endpoint: &LocalEndpoint,
    ) -> Result<Box<dyn LocalConnection>, PlatformError> {
        let mut state = self.lock();
        state.calls.push(PlatformCall::Named(
            PlatformOperation::ConnectTransport,
            endpoint.as_str().to_owned(),
        ));
        take_failure(&mut state, PlatformOperation::ConnectTransport)?;
        let incoming = state.listeners.get(endpoint.as_str()).ok_or_else(|| {
            PlatformError::new(PlatformErrorCode::NotFound, "endpoint not bound", false)
        })?;
        let client_inbox = Arc::new(Mutex::new(VecDeque::new()));
        let server_inbox = Arc::new(Mutex::new(VecDeque::new()));
        let client = FakeConnection {
            inbox: Arc::clone(&client_inbox),
            peer_inbox: Arc::clone(&server_inbox),
        };
        let server = FakeConnection {
            inbox: server_inbox,
            peer_inbox: client_inbox,
        };
        incoming
            .lock()
            .map_err(|_| PlatformError::unavailable("fake listener mutex poisoned"))?
            .push_back(server);
        Ok(Box::new(client))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use vibe_protocol::HostGeneration;

    use super::*;

    #[tokio::test]
    async fn exact_pane_rejects_switch_reused_process_and_revoked_permission() {
        let platform = FakePlatform::new();
        let process = ProcessIdentity {
            process_id: 42,
            started_at: 9,
        };
        let window = WindowDescriptor {
            window_id: WindowId::new(),
            owner: process,
            native_window_id: 7,
            application_id: "test.terminal".into(),
            application_kind: crate::WindowApplicationKind::Terminal,
            control_level: crate::WindowControlLevel::TextAndKeys,
        };
        platform.add_process(process);
        platform.add_window(window.clone());
        platform.set_terminal_pane(window.window_id, process, "pane-1");
        platform
            .send_terminal_text(&window, process, "pane-1", "private")
            .await
            .unwrap();
        platform.set_terminal_pane(window.window_id, process, "pane-2");
        assert!(
            platform
                .send_terminal_enter(&window, process, "pane-1")
                .await
                .is_err()
        );
        assert!(
            platform
                .send_terminal_escape(&window, process, "pane-1")
                .await
                .is_err()
        );
        assert!(!platform.calls().contains(&PlatformCall::Window(
            PlatformOperation::SendKey,
            window.window_id
        )));
        platform.set_terminal_pane(window.window_id, process, "pane-1");
        platform.add_process(ProcessIdentity {
            started_at: 10,
            ..process
        });
        assert!(platform.terminal_pane(&window, process).await.is_err());
        platform.add_process(process);
        platform.set_window_capabilities(WindowCapabilities::all_unavailable(
            vibe_protocol::CapabilityReason::MissingPermission,
            "revoked",
        ));
        assert!(
            platform
                .send_terminal_enter(&window, process, "pane-1")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn terminal_identity_and_failures_are_deterministic() {
        let platform = FakePlatform::new();
        let request = TerminalLaunchRequest {
            terminal_id: TerminalId::new(),
            host_generation: HostGeneration::new(),
            executable: PathBuf::from("test-shell"),
            arguments: Vec::new(),
            working_directory: PathBuf::from("test-workspace"),
        };
        let identity = platform.launch(&request).await.expect("launch");
        platform.validate(&identity).await.expect("validate");
        platform.fail_next(
            PlatformOperation::TerminateTerminal,
            PlatformError::unavailable("injected"),
        );
        assert_eq!(
            TerminalPlatform::terminate(&platform, &identity)
                .await
                .expect_err("injected failure")
                .message,
            "injected"
        );
        TerminalPlatform::terminate(&platform, &identity)
            .await
            .expect("terminate");
        assert_eq!(platform.calls().len(), 4);
    }

    #[tokio::test]
    async fn local_transport_exchanges_messages_without_the_os() {
        let platform = FakePlatform::new();
        let endpoint = LocalEndpoint::parse("test-endpoint").expect("endpoint");
        let listener = platform.bind(&endpoint).await.expect("bind");
        let client = platform.connect(&endpoint).await.expect("connect");
        let server = listener.accept().await.expect("accept");

        client.send(b"request").await.expect("client send");
        assert_eq!(server.receive().await.expect("server receive"), b"request");
        server.send(b"response").await.expect("server send");
        assert_eq!(client.receive().await.expect("client receive"), b"response");
    }

    #[tokio::test]
    async fn credentials_and_services_follow_realistic_lifecycle_rules() {
        let platform = FakePlatform::new();
        let key = CredentialKey::parse("vibe.test-token").expect("key");
        let secret = SecretBytes::new(b"token".to_vec()).expect("secret");
        platform.store(&key, &secret).await.expect("store");
        assert_eq!(
            platform.load(&key).await.expect("load").expose_secret(),
            b"token"
        );

        let service = ServiceDefinition {
            name: "vibe-test".to_owned(),
            executable: PathBuf::from("service"),
            arguments: Vec::new(),
        };
        platform.install(&service).await.expect("install");
        platform.start(&service.name).await.expect("start");
        assert_eq!(
            platform.status(&service.name).await.expect("status"),
            ServiceStatus::Running
        );
    }
}
