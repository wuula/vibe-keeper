mod completion;
pub use completion::CompletionRepository;
mod post_prompt;
mod workspace;
pub use post_prompt::PostPromptProjectionStore;
pub use workspace::{WorkspaceRepository, WorkspaceTerminalRecord};
mod workspace_roots;
pub use workspace_roots::{StoredWorkspaceRoot, StoredWorkspaceRoots, WorkspaceRootRepository};
mod config_baseline;
mod model_config;
mod routing_checkpoint;
mod routing_run;
pub use config_baseline::{
    ConfigBaselineRepository, ConfigBindingSource, ConfigFileFingerprint, ConfigHomeGeneration,
    ConfigSessionBinding, MAX_CONFIG_BASELINES, MAX_CONFIG_GENERATIONS, StoredConfigBinding,
};
pub use model_config::{
    ModelConfigCatalog, ModelConfigRepository, SavedModelConfig, SavedModelConfigLaunch,
};
pub use routing_checkpoint::{
    RoutingCheckpoint, RoutingCheckpointPhase, RoutingCheckpointRepository, RoutingCheckpointThread,
};
pub use routing_run::{
    RoutingRun, RoutingRunOutcome, RoutingRunPhase, RoutingRunRepository, RoutingRunTurn,
    RoutingRunWriter,
};
mod project;
pub use project::ProjectRepository;
mod claude_integration;
pub use claude_integration::{ClaudeIntegrationPreferences, ClaudeIntegrationRepository};
mod hook_recovery;
pub use hook_recovery::{HookRecoveryRecord, HookRecoveryRepository};
mod automation;
mod database;
pub use automation::{AutomationRecord, AutomationRepository};
mod device;
mod guard;
mod migration;
mod preferences;
mod profile;
pub use preferences::WorkspacePreferencesRepository;
mod receipt;
mod settings;
mod terminal;

pub use database::{
    APPLICATION_ID, CURRENT_SCHEMA_VERSION, Database, INITIAL_SCHEMA_VERSION, StorageError,
};
pub use device::{
    CredentialDigest, DeviceRepository, DeviceState, NewPairedDevice, PairedDeviceRecord,
};
pub use guard::{ConversationGuardRecord, ConversationGuardRepository, GuardSource};
pub use migration::{LegacyImporter, MigrationPreview, MigrationSummary};
pub use profile::{NewProfile, ProfileRecord, ProfileRepository};
pub use receipt::{
    BeginOperation, BeginResult, OperationReceipt, ReceiptRepository, ReceiptResolution,
    ReceiptState, RequestDigest,
};
pub use settings::{
    PushSubscriptionRecord, RelaySettings, RemoteAccessRepository, RemoteAccessSettings,
    RemoteBindScope,
};
pub use terminal::{
    NewTerminal, TerminalBackend, TerminalRecord, TerminalRepository, TerminalState,
};

mod claude_bridge;
pub use claude_bridge::{ClaudeBridgeRecord, ClaudeBridgeRepository};
mod model_routing;
pub use model_routing::RoutingCatalogRepository;
