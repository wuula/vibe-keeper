//! Immutable per-native-session configuration generations, independent of runtime authority.
use super::{ServiceState, internal_error};
use std::{path::Path, time::Duration};
use vibe_protocol::{
    ApiError, ConversationSessionConfig, ConversationSummary, ErrorCode, ToolKind,
};
use vibe_storage::{
    ConfigBaselineRepository, ConfigBindingSource, ConfigFileFingerprint, ConfigHomeGeneration,
    ConfigSessionBinding, ModelConfigRepository, StoredConfigBinding,
};

#[derive(Clone)]
pub(super) struct ConfigFileObservation {
    home_digest: String,
    pub fingerprint: ConfigFileFingerprint,
}

fn unavailable() -> ApiError {
    ApiError::new(
        ErrorCode::CapabilityUnavailable,
        "configuration file cannot be checked",
        true,
    )
}

fn session_config(binding: &ConfigSessionBinding) -> ConversationSessionConfig {
    match binding.source {
        ConfigBindingSource::Launch => ConversationSessionConfig::Launch,
        ConfigBindingSource::External => ConversationSessionConfig::External {
            switched_after_creation: binding.switched_after_creation,
        },
    }
}

fn created_order(left: &ConversationSummary, right: &ConversationSummary) -> std::cmp::Ordering {
    left.created_at
        .cmp(&right.created_at)
        .then_with(|| left.session_id.as_str().cmp(right.session_id.as_str()))
}

fn mark_unavailable(conversations: &mut [ConversationSummary], indices: &[usize]) {
    for index in indices {
        conversations[*index].session_config = Some(ConversationSessionConfig::Unavailable);
    }
}

impl ServiceState {
    pub(super) async fn observe_config_file(
        &self,
        tool: ToolKind,
        home: &Path,
    ) -> Result<ConfigFileObservation, ApiError> {
        // Keep non-UTF-8 paths distinct; this instance-local key is never logged or persisted.
        let key = format!("{tool:?}:{:?}", home.as_os_str().as_encoded_bytes());
        let home = home.to_path_buf();
        // A timeout releases this caller, while the read pool retains bounded worker ownership.
        tokio::time::timeout(
            Duration::from_secs(2),
            self.config_file_reads.read(key, move || {
                let home = home.canonicalize().map_err(|_| unavailable())?;
                let digest = vibe_platform::native_config_fingerprint(&home, tool)
                    .map_err(|_| unavailable())?;
                Ok(ConfigFileObservation {
                    home_digest: vibe_integrations::session_home_digest(&home),
                    fingerprint: digest.map_or(ConfigFileFingerprint::Missing, |sha256| {
                        ConfigFileFingerprint::Present { sha256 }
                    }),
                })
            }),
        )
        .await
        .map_err(|_| unavailable())?
    }

    pub(super) async fn refresh_config_file_states(
        &self,
        tool: ToolKind,
        home: &Path,
        conversations: &mut [ConversationSummary],
    ) {
        if conversations.is_empty() {
            return;
        }
        for conversation in conversations.iter_mut() {
            // ADR-0123 supersedes the old current-file-difference projection.
            conversation.config_file_state = None;
            conversation.session_config = None;
        }

        let Ok(home) = home.canonicalize() else {
            for conversation in conversations {
                conversation.session_config = Some(ConversationSessionConfig::Unavailable);
            }
            return;
        };
        let home_digest = vibe_integrations::session_home_digest(&home);
        let name = tool.as_str();
        let prefix = format!("{name}:{home_digest}:");
        let mut indices = conversations
            .iter()
            .enumerate()
            .filter_map(|(index, conversation)| {
                (conversation.tool == tool && conversation.session_id.as_str().starts_with(&prefix))
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        indices.sort_by(|left, right| created_order(&conversations[*left], &conversations[*right]));
        if indices.is_empty() {
            return;
        }

        let Ok((unbound, generation)) =
            self.restore_config_bindings(tool, &home_digest, &indices, conversations)
        else {
            for index in indices {
                if conversations[index].session_config.is_none() {
                    conversations[index].session_config =
                        Some(ConversationSessionConfig::Unavailable);
                }
            }
            return;
        };
        if unbound.is_empty() {
            return;
        }

        let observation = match self.observe_config_file(tool, &home).await {
            Ok(observation) if observation.home_digest == home_digest => observation,
            _ => {
                for index in unbound {
                    conversations[index].session_config =
                        Some(ConversationSessionConfig::Unavailable);
                }
                return;
            }
        };

        if self
            .bind_observed_config_sessions(
                tool,
                &home_digest,
                &unbound,
                conversations,
                &observation,
                generation,
            )
            .is_err()
        {
            mark_unavailable(conversations, &unbound);
        }
    }

    /// Restores immutable bindings without reading the current native configuration file.
    fn restore_config_bindings(
        &self,
        tool: ToolKind,
        home_digest: &str,
        indices: &[usize],
        conversations: &mut [ConversationSummary],
    ) -> Result<(Vec<usize>, Option<ConfigHomeGeneration>), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ConfigBaselineRepository::new(&database);
        let mut generation = repository
            .get_generation(tool, home_digest)
            .map_err(|_| unavailable())?;
        let catalog = ModelConfigRepository::new(&database)
            .get()
            .map_err(|_| unavailable())?;
        let launch_fingerprint = catalog
            .launches
            .iter()
            .find(|launch| launch.summary.tool == tool && launch.home_digest == home_digest)
            .and_then(|launch| launch.config_fingerprint.clone());
        let reconstruct = generation.is_none();
        if reconstruct {
            generation = launch_fingerprint
                .clone()
                .map(|fingerprint| ConfigHomeGeneration {
                    fingerprint,
                    source: ConfigBindingSource::Launch,
                });
        }

        let mut unbound = Vec::new();
        for index in indices {
            let conversation = &mut conversations[*index];
            match repository
                .get_binding(&conversation.session_id)
                .map_err(|_| unavailable())?
            {
                Some(StoredConfigBinding::Bound(binding)) => {
                    conversation.session_config = Some(session_config(&binding));
                    if reconstruct {
                        generation = Some(ConfigHomeGeneration {
                            fingerprint: binding.fingerprint,
                            source: binding.source,
                        });
                    }
                }
                Some(StoredConfigBinding::Legacy(fingerprint)) => {
                    let (source, switched_after_creation) = if reconstruct {
                        match generation.as_ref() {
                            None => (ConfigBindingSource::Launch, false),
                            Some(previous) if previous.fingerprint == fingerprint => {
                                (previous.source, false)
                            }
                            Some(_) => (ConfigBindingSource::External, true),
                        }
                    } else if launch_fingerprint.as_ref() == Some(&fingerprint) {
                        (ConfigBindingSource::Launch, false)
                    } else {
                        // Old storage had no provenance; preserve identity without claiming a switch.
                        (ConfigBindingSource::External, false)
                    };
                    let pending = ConfigSessionBinding {
                        home_digest: home_digest.to_owned(),
                        fingerprint: fingerprint.clone(),
                        source,
                        switched_after_creation,
                    };
                    let binding = if reconstruct {
                        repository.bind_and_save_generation(
                            &conversation.session_id,
                            &pending,
                            tool,
                        )
                    } else {
                        repository.bind(&conversation.session_id, &pending)
                    }
                    .map_err(|_| unavailable())?;
                    conversation.session_config = Some(session_config(&binding));
                    if reconstruct {
                        generation = Some(ConfigHomeGeneration {
                            fingerprint,
                            source,
                        });
                    }
                }
                None => unbound.push(*index),
            }
        }
        if reconstruct && let Some(current) = generation.as_ref() {
            repository
                .save_generation(tool, home_digest, current)
                .map_err(|_| unavailable())?;
        }
        Ok((unbound, generation))
    }

    /// Binds only newly discovered native session identities to the observed generation.
    fn bind_observed_config_sessions(
        &self,
        tool: ToolKind,
        home_digest: &str,
        unbound: &[usize],
        conversations: &mut [ConversationSummary],
        observation: &ConfigFileObservation,
        mut generation: Option<ConfigHomeGeneration>,
    ) -> Result<(), ApiError> {
        let database = self.database.lock().map_err(|_| internal_error())?;
        let repository = ConfigBaselineRepository::new(&database);
        // Another list/detail request may have completed the binding while the file was read.
        generation = repository
            .get_generation(tool, home_digest)
            .ok()
            .flatten()
            .or(generation);
        for index in unbound {
            let conversation = &mut conversations[*index];
            if let Ok(Some(StoredConfigBinding::Bound(binding))) =
                repository.get_binding(&conversation.session_id)
            {
                conversation.session_config = Some(session_config(&binding));
                continue;
            }
            let (source, switched_after_creation) = match generation.as_ref() {
                None => (ConfigBindingSource::Launch, false),
                Some(previous) if previous.fingerprint == observation.fingerprint => {
                    (previous.source, false)
                }
                Some(_) => (ConfigBindingSource::External, true),
            };
            let binding = ConfigSessionBinding {
                home_digest: home_digest.to_owned(),
                fingerprint: observation.fingerprint.clone(),
                source,
                switched_after_creation,
            };
            match repository.bind_and_save_generation(&conversation.session_id, &binding, tool) {
                Ok(binding) => {
                    conversation.session_config = Some(session_config(&binding));
                    let current = ConfigHomeGeneration {
                        fingerprint: binding.fingerprint,
                        source: binding.source,
                    };
                    generation = Some(current);
                }
                Err(_) => {
                    conversation.session_config = Some(ConversationSessionConfig::Unavailable);
                }
            }
        }
        Ok(())
    }
}
