use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

mod turn_end;
pub use turn_end::{ClaudeTurnEnd, ClaudeTurnEndKind};
use vibe_platform::{
    ProcessIdentity, ProcessPlatform, command_output_with_timeout, configure_background_command,
};
use vibe_protocol::ToolSessionId;

use crate::{
    active_files::{ActiveFileCache, ActiveFileCacheError, FileLookup, FileStamp, directory_stamp},
    is_unsafe_link,
};

const MAX_STATE_FILE: u64 = 4 * 1024 * 1024;
const MAX_STATE_LINE: u64 = 16 * 1024 * 1024;
const MAX_SETTINGS_FILE: u64 = 1024 * 1024;
const HISTORY_BUDGET: u64 = 16 * 1024 * 1024;
/// Newest bytes tried in turn for a list summary.
const SUMMARY_BUDGETS: [u64; 3] = [256 * 1024, crate::jsonl::RECENT_BUDGET, HISTORY_BUDGET];
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 8;
const MAX_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_PREVIEW_CHARACTERS: usize = 80;
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const EMPTY_AGENTS_REPROBE_BASE: Duration = Duration::from_secs(60);
/// ADR0515: shorter than the 2s list observation, so each pass probes a live Home at most once.
pub const RECENT_AGENTS_TTL: Duration = Duration::from_millis(1_500);
const EMPTY_AGENTS_REPROBE_JITTER_SECS: u64 = 30;
const MAX_SESSION_DIR_ENTRIES: usize = 4_096;
const HEX: &[u8; 16] = b"0123456789abcdef";
pub(crate) const HOOK_MARKER: &str = "--integration-id vibe-keeper";
const HOOK_EVENTS: [ClaudeHookEventName; 10] = [
    ClaudeHookEventName::SessionStart,
    ClaudeHookEventName::SessionEnd,
    ClaudeHookEventName::UserPromptSubmit,
    ClaudeHookEventName::StopFailure,
    ClaudeHookEventName::Stop,
    ClaudeHookEventName::PermissionRequest,
    ClaudeHookEventName::Notification,
    ClaudeHookEventName::PreToolUse,
    ClaudeHookEventName::PostToolUse,
    ClaudeHookEventName::PostToolUseFailure,
];

#[derive(Debug, Clone)]
pub struct ClaudeAdapter {
    executable: PathBuf,
    home: PathBuf,
}

#[derive(Debug, Clone)]
struct EmptyAgentsSnapshot {
    executable: ExecutableStamp,
    home: FileStamp,
    sessions: Option<FileStamp>,
    probed_at: Instant,
    epoch: u64,
}

/// The last successful agent list of one executable and Home (ADR0515).
#[derive(Default)]
struct RecentAgents {
    /// Held by the one display caller that probes, so concurrent readers share its result.
    probe: Mutex<()>,
    /// Timestamped at probe start, so the age never understates how old the list is.
    list: Mutex<Option<(Instant, Vec<ClaudeAgent>)>>,
}

impl RecentAgents {
    fn fresh(&self) -> Option<Vec<ClaudeAgent>> {
        let list = self.list.lock().ok()?;
        let (at, agents) = list.as_ref()?;
        (at.elapsed() < RECENT_AGENTS_TTL).then(|| agents.clone())
    }

    fn remember(&self, started: Instant, agents: &[ClaudeAgent]) {
        if let Ok(mut list) = self.list.lock()
            && list.as_ref().is_none_or(|(at, _)| *at <= started)
        {
            *list = Some((started, agents.to_vec()));
        }
    }
}

#[derive(Default)]
pub struct ClaudeSessionDiscoveryCache {
    files: ActiveFileCache<ClaudeSessionSummary>,
    recorded_ids: HashSet<Uuid>,
    empty_agents: Option<EmptyAgentsSnapshot>,
    #[cfg(test)]
    index_rebuilds: usize,
    #[cfg(test)]
    file_parses: usize,
}

impl ClaudeSessionDiscoveryCache {
    /// Returns IDs with no transcript file at all; malformed files still count as recorded.
    #[must_use]
    pub fn unrecorded_ids(&self, active: &HashSet<Uuid>) -> HashSet<Uuid> {
        active.difference(&self.recorded_ids).copied().collect()
    }

    /// Clears any cached empty-agents snapshot so the next discovery probes Claude immediately.
    pub fn clear_empty_agents(&mut self) {
        self.empty_agents = None;
    }
}

impl ClaudeAdapter {
    /// Creates an adapter bound to an explicit `CLAUDE_CONFIG_DIR`.
    ///
    /// # Errors
    ///
    /// Returns an error if the executable or home is unavailable, not a real path, or unsafe.
    pub fn new(executable: impl AsRef<Path>, home: impl AsRef<Path>) -> Result<Self, ClaudeError> {
        let executable = executable
            .as_ref()
            .canonicalize()
            .map_err(|_| ClaudeError::ExecutableUnavailable)?;
        if !executable.is_file() {
            return Err(ClaudeError::ExecutableUnavailable);
        }
        let home = home.as_ref();
        if !home.exists() {
            fs::create_dir_all(home).map_err(|_| ClaudeError::HomeUnavailable)?;
        }
        let metadata = fs::symlink_metadata(home).map_err(|_| ClaudeError::HomeUnavailable)?;
        if is_unsafe_link(&metadata) || !metadata.is_dir() {
            return Err(ClaudeError::UnsafePath);
        }
        Ok(Self {
            executable,
            home: home
                .canonicalize()
                .map_err(|_| ClaudeError::HomeUnavailable)?,
        })
    }

    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Checks the immutable home namespace before routing a session operation.
    #[must_use]
    pub fn owns_session(&self, id: &ToolSessionId) -> bool {
        id.as_str()
            .starts_with(&format!("claude:{}:", home_digest(&self.home)))
    }

    /// Probes Claude Code with only the child process configuration directory changed.
    ///
    /// # Errors
    ///
    /// Returns an error for process failure or an unrecognized semantic version.
    pub fn version(&self) -> Result<String, ClaudeError> {
        let mut command = Command::new(&self.executable);
        command
            .arg("--version")
            .env("CLAUDE_CONFIG_DIR", &self.home);
        configure_background_command(&mut command);
        let output = command_output_with_timeout(&mut command, TOOL_PROBE_TIMEOUT)
            .map_err(|_| ClaudeError::ExecutableUnavailable)?;
        if !output.status.success() {
            return Err(ClaudeError::CliFailed);
        }
        let text = std::str::from_utf8(&output.stdout).map_err(|_| ClaudeError::InvalidVersion)?;
        parse_version(text)
    }

    /// Returns the CLI version, probing only once per unchanged executable file.
    ///
    /// The version is executable metadata, independent of `CLAUDE_CONFIG_DIR`, so a discovery pass
    /// over many Homes does not launch the CLI once per Home. Replacing or updating the executable
    /// changes its size or modification time and forces a new probe; failures are never cached.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::version`] when a probe is needed.
    pub fn verified_version(&self) -> Result<String, ClaudeError> {
        type Cache = Mutex<HashMap<PathBuf, (ExecutableStamp, String)>>;
        static VERIFIED: OnceLock<Cache> = OnceLock::new();
        let stamp = executable_stamp(&self.executable);
        let cache = VERIFIED.get_or_init(Mutex::default);
        if let Some(stamp) = stamp
            && let Ok(cache) = cache.lock()
            && let Some((cached, version)) = cache.get(&self.executable)
            && *cached == stamp
        {
            return Ok(version.clone());
        }
        let version = self.version()?;
        // Record only if the file did not change while it was being probed.
        if let Some(stamp) = stamp
            && executable_stamp(&self.executable) == Some(stamp)
            && let Ok(mut cache) = cache.lock()
        {
            if cache.len() >= 32 && !cache.contains_key(&self.executable) {
                cache.clear();
            }
            cache.insert(self.executable.clone(), (stamp, version.clone()));
        }
        Ok(version)
    }

    /// Lists active native agents without starting or resuming a conversation.
    ///
    /// # Errors
    ///
    /// Returns an error for CLI failure or malformed, duplicate agent identities.
    pub fn agents(&self) -> Result<Vec<ClaudeAgent>, ClaudeError> {
        let started = Instant::now();
        let agents = self.probe_agents()?;
        self.recent_agents_slot().remember(started, &agents);
        Ok(agents)
    }

    /// Lists active native agents for read-only display, reusing a successful list of this exact
    /// executable and Home that is younger than [`RECENT_AGENTS_TTL`] (ADR0515).
    ///
    /// Concurrent callers for one Home wait for a single probe instead of each launching the CLI.
    /// Errors are never cached. Mutation paths keep [`Self::agents`]; every caller still verifies
    /// the registry, process start and native peer before trusting a listed process.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::agents`] when a probe is needed.
    pub fn agents_recent(&self) -> Result<Vec<ClaudeAgent>, ClaudeError> {
        let slot = self.recent_agents_slot();
        let _probing = slot
            .probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(agents) = slot.fresh() {
            return Ok(agents);
        }
        self.agents()
    }

    fn recent_agents_slot(&self) -> std::sync::Arc<RecentAgents> {
        type Slots = Mutex<HashMap<(PathBuf, PathBuf), std::sync::Arc<RecentAgents>>>;
        static SLOTS: OnceLock<Slots> = OnceLock::new();
        let key = (self.executable.clone(), self.home.clone());
        let Ok(mut slots) = SLOTS.get_or_init(Mutex::default).lock() else {
            return std::sync::Arc::default();
        };
        if slots.len() >= 64 && !slots.contains_key(&key) {
            // Drop only idle, expired Homes; a slot in use or still fresh keeps coalescing.
            slots
                .retain(|_, slot| std::sync::Arc::strong_count(slot) > 1 || slot.fresh().is_some());
        }
        std::sync::Arc::clone(slots.entry(key).or_default())
    }

    fn probe_agents(&self) -> Result<Vec<ClaudeAgent>, ClaudeError> {
        let mut command = Command::new(&self.executable);
        command
            .args(["agents", "--json"])
            .env("CLAUDE_CONFIG_DIR", &self.home);
        configure_background_command(&mut command);
        let output = command_output_with_timeout(&mut command, TOOL_PROBE_TIMEOUT)
            .map_err(|_| ClaudeError::ExecutableUnavailable)?;
        if !output.status.success() || output.stdout.len() as u64 > MAX_STATE_FILE {
            return Err(ClaudeError::CliFailed);
        }
        let rows: Vec<RawAgent> =
            serde_json::from_slice(&output.stdout).map_err(|_| ClaudeError::InvalidAgentList)?;
        let mut ids = HashSet::new();
        rows.into_iter()
            .map(|row| {
                let session_id =
                    Uuid::parse_str(&row.session_id).map_err(|_| ClaudeError::InvalidAgentList)?;
                if !ids.insert(session_id) || row.pid == 0 || row.cwd.is_empty() {
                    return Err(ClaudeError::InvalidAgentList);
                }
                let kind = match row.kind.as_str() {
                    "interactive" => ClaudeAgentKind::Interactive,
                    "background" => ClaudeAgentKind::Background,
                    _ => return Err(ClaudeError::InvalidAgentList),
                };
                Ok(ClaudeAgent {
                    session_id,
                    process_id: row.pid,
                    working_directory: PathBuf::from(row.cwd),
                    kind,
                })
            })
            .collect()
    }

    /// Lists active native agents for read-only discovery, skipping `claude agents --json` when
    /// this Home was already confirmed empty and its executable, epoch, Home directory, and
    /// `sessions/` directory remain unchanged and free of `*.json` or subdirectory entries within
    /// the staggered reprobe window (ADR0415).
    ///
    /// All filesystem checks and subprocess probes run outside `cache`'s mutex. Errors and
    /// non-empty agent lists are never cached.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::agents`] when a real probe is required.
    pub fn probe_agents_cached(
        &self,
        cache: &Mutex<ClaudeSessionDiscoveryCache>,
        epoch: u64,
    ) -> Result<Vec<ClaudeAgent>, ClaudeError> {
        let ttl = empty_agents_reprobe_ttl(&self.home);
        self.probe_agents_cached_with_ttl(cache, epoch, ttl)
    }

    fn probe_agents_cached_with_ttl(
        &self,
        cache: &Mutex<ClaudeSessionDiscoveryCache>,
        epoch: u64,
        ttl: Duration,
    ) -> Result<Vec<ClaudeAgent>, ClaudeError> {
        let cached = cache
            .lock()
            .ok()
            .and_then(|guard| guard.empty_agents.clone());
        if let Some(snapshot) = cached
            && snapshot.epoch == epoch
            && snapshot.probed_at.elapsed() < ttl
            && executable_stamp(&self.executable) == Some(snapshot.executable)
            && empty_sessions_stamp_matches(&self.home, &snapshot.home, snapshot.sessions.as_ref())
        {
            return Ok(Vec::new());
        }
        if let Ok(mut guard) = cache.lock() {
            guard.empty_agents = None;
        }
        let before_executable = executable_stamp(&self.executable);
        let before_home = capture_empty_sessions_stamp(&self.home);
        let agents = self.agents()?;
        if agents.is_empty()
            && let (Some(executable), Some((home, sessions))) = (before_executable, before_home)
            && executable_stamp(&self.executable) == Some(executable)
            && empty_sessions_stamp_matches(&self.home, &home, sessions.as_ref())
            && let Ok(mut guard) = cache.lock()
        {
            guard.empty_agents = Some(EmptyAgentsSnapshot {
                executable,
                home,
                sessions,
                probed_at: Instant::now(),
                epoch,
            });
        }
        Ok(agents)
    }

    /// Returns native session IDs reported by currently running Claude agents.
    ///
    /// # Errors
    ///
    /// Returns an error when Claude cannot provide a valid agent list.
    pub fn active_session_ids(&self) -> Result<HashSet<Uuid>, ClaudeError> {
        Ok(self
            .agents()?
            .into_iter()
            .map(|agent| agent.session_id)
            .collect())
    }

    /// Returns the unique live agent process for a native session, if reported by Claude.
    ///
    /// # Errors
    /// Returns an error when Claude reports an invalid or ambiguous agent list.
    pub fn session_process_id(&self, native_id: Uuid) -> Result<Option<u32>, ClaudeError> {
        unique_agent_process(&self.agents()?, native_id)
    }

    /// Same as [`Self::session_process_id`] from a shared recent list; display paths only.
    ///
    /// # Errors
    ///
    /// Returns an error when Claude cannot provide a valid agent list.
    pub fn session_process_id_recent(&self, native_id: Uuid) -> Result<Option<u32>, ClaudeError> {
        unique_agent_process(&self.agents_recent()?, native_id)
    }

    /// Discovers bounded Claude JSONL sessions below `projects`.
    ///
    /// # Errors
    ///
    /// Returns an error for unsafe paths, oversized or malformed records, or duplicate identities.
    pub fn discover_sessions(&self) -> Result<Vec<ClaudeSessionSummary>, ClaudeError> {
        self.discover_matching(DiscoveryScope::All)
    }

    /// Discovers only the sessions a live Claude agent already confirmed as open.
    ///
    /// The activity probe runs before this call, so unrelated history is never opened for the
    /// bounded summary list. Files, records, and duplicate identities outside the requested set
    /// cannot make an open session unreadable.
    ///
    /// # Errors
    ///
    /// Returns an error for unsafe paths, ambiguous identities among the requested sessions, or an
    /// excessive directory tree.
    pub fn discover_active_sessions(
        &self,
        active: &HashSet<Uuid>,
    ) -> Result<Vec<ClaudeSessionSummary>, ClaudeError> {
        if active.is_empty() {
            return Ok(Vec::new());
        }
        self.discover_matching(DiscoveryScope::Active(active))
    }

    /// Discovers active sessions while reusing an instance-owned path index and unchanged parsed
    /// summaries. Directory entry changes rebuild the bounded index; transcript metadata changes
    /// reparse only the affected active file.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::discover_active_sessions`].
    pub fn discover_active_sessions_cached(
        &self,
        active: &HashSet<Uuid>,
        cache: &mut ClaudeSessionDiscoveryCache,
    ) -> Result<Vec<ClaudeSessionSummary>, ClaudeError> {
        if active.is_empty() {
            cache.files.set_empty();
            cache.recorded_ids.clear();
            return Ok(Vec::new());
        }
        let files = if let Some(files) = cache
            .files
            .files_if_fresh(active)
            .map_err(claude_cache_error)?
        {
            files
        } else {
            let root = self.home.join("projects");
            if !root.exists() {
                if fs::symlink_metadata(&root).is_ok_and(|metadata| is_unsafe_link(&metadata)) {
                    return Err(ClaudeError::UnsafePath);
                }
                cache.files.set_empty();
                cache.recorded_ids.clear();
                return Ok(Vec::new());
            }
            let metadata = fs::symlink_metadata(&root).map_err(|_| ClaudeError::ReadState)?;
            if is_unsafe_link(&metadata) || !metadata.is_dir() {
                return Err(ClaudeError::UnsafePath);
            }
            let mut all_files = Vec::new();
            let mut directories = Vec::new();
            let mut visited = 0;
            collect_files(&root, 0, &mut visited, &mut all_files, &mut directories)?;
            all_files.sort();
            let files = all_files
                .into_iter()
                .filter(|file| {
                    native_id_from_file(file).is_some_and(|native| active.contains(&native))
                })
                .collect::<Vec<_>>();
            cache
                .files
                .replace_index(active, directories, files.clone());
            #[cfg(test)]
            {
                cache.index_rebuilds += 1;
            }
            files
        };

        cache.recorded_ids = files
            .iter()
            .filter_map(|file| native_id_from_file(file))
            .collect();
        let digest = home_digest(&self.home);
        let mut identities = HashSet::new();
        let mut sessions = Vec::with_capacity(files.len().min(active.len()));
        for file in files {
            let session = match cache.files.lookup(&file).map_err(claude_cache_error)? {
                FileLookup::Hit(Some(session)) => session,
                FileLookup::Hit(None) => continue,
                FileLookup::Miss(stamp) => {
                    #[cfg(test)]
                    {
                        cache.file_parses += 1;
                    }
                    match parse_summary(&file, &digest) {
                        Ok(session) => {
                            cache
                                .files
                                .store(file.clone(), stamp, Some(session.clone()));
                            session
                        }
                        Err(ClaudeError::InvalidSession | ClaudeError::SessionTooLarge) => {
                            cache.files.store(file, stamp, None);
                            continue;
                        }
                        Err(ClaudeError::ReadState) => continue,
                        Err(error) => return Err(error),
                    }
                }
            };
            if !identities.insert(session.native_id) {
                return Err(ClaudeError::AmbiguousSession);
            }
            sessions.push(session);
        }
        sessions.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        Ok(sessions)
    }

    /// Reads bounded visible text only for the requested verified session.
    ///
    /// # Errors
    /// Returns an error for unsafe paths, malformed records, or ambiguous identities.
    pub fn read_session(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<ClaudeSessionSummary>, ClaudeError> {
        Ok(self
            .discover_matching(DiscoveryScope::History(id))?
            .into_iter()
            .find(|session| &session.id == id))
    }

    /// Like [`Self::read_session`], but only scans the newest records (ADR0574). Message identities
    /// equal those of the full read; a caller that needs older records must fall back to it.
    ///
    /// # Errors
    /// Same as [`Self::read_session`].
    pub fn read_recent_session(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<ClaudeSessionSummary>, ClaudeError> {
        Ok(self
            .discover_matching(DiscoveryScope::Recent(id))?
            .into_iter()
            .find(|session| &session.id == id))
    }

    /// Pins all exact session segments, including bytes outside the visible history window.
    /// # Errors
    /// Rejects a foreign Home, missing records and unsafe or unstable metadata.
    pub fn continuation_fingerprint(
        &self,
        id: &ToolSessionId,
    ) -> Result<String, crate::HistoryPageError> {
        use crate::history_page::HistoryPageError as E;
        let prefix = format!("claude:{}:", crate::session_home_digest(&self.home));
        let native = id
            .as_str()
            .strip_prefix(&prefix)
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or(E::Unavailable)?;
        let root = self.home.join("projects");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        paths.retain(|p| native_id_from_file(p) == Some(native));
        vibe_platform::continuation_record_fingerprint(&root, &paths).map_err(|_| E::Unavailable)
    }

    /// Reads one exact, bounded original record for native continuation; never repairs indexes.
    /// # Errors
    /// Rejects ambiguous, segmented, unsafe or incomplete records.
    pub fn continuation_record(
        &self,
        id: &ToolSessionId,
    ) -> Result<Vec<u8>, crate::HistoryPageError> {
        self.exact_record(id, vibe_platform::read_continuation_record)
    }

    /// The same exact record as the source of a cross-tool import, which may be larger (ADR0563).
    /// # Errors
    /// Every rejection of `continuation_record`, with a 64 MiB bound.
    pub fn continuation_import_record(
        &self,
        id: &ToolSessionId,
    ) -> Result<Vec<u8>, crate::HistoryPageError> {
        self.exact_record(id, vibe_platform::read_continuation_source)
    }

    fn exact_record(
        &self,
        id: &ToolSessionId,
        read: fn(&Path, &Path) -> Result<Vec<u8>, vibe_platform::PlatformError>,
    ) -> Result<Vec<u8>, crate::HistoryPageError> {
        use crate::history_page::HistoryPageError as E;
        let session = self
            .read_session(id)
            .map_err(|_| E::Unavailable)?
            .ok_or(E::Unavailable)?;
        let root = self.home.join("projects");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        paths.retain(|p| native_id_from_file(p) == Some(session.native_id));
        if paths.len() != 1 {
            return Err(E::Unavailable);
        }
        let bytes = read(&root, &paths[0]).map_err(|_| E::Unavailable)?;
        let header: serde_json::Value =
            serde_json::from_slice(bytes.split(|b| *b == b'\n').next().ok_or(E::Unavailable)?)
                .map_err(|_| E::Unavailable)?;
        let actual = header["sessionId"].as_str();
        if actual != Some(session.native_id.to_string().as_str()) {
            return Err(E::Unavailable);
        }
        Ok(bytes)
    }

    /// ADR0582: a private copy that ends with the turn of the reply `message`.
    /// # Errors
    /// Rejects the same records as a cross-tool import, unknown replies and unfinished turns.
    pub fn branch_record(
        &self,
        id: &ToolSessionId,
        message: &str,
        snapshot: Uuid,
    ) -> Result<crate::BranchRecord, crate::BranchError> {
        let bytes = self.continuation_import_record(id)?;
        crate::branch::claude_branch(&bytes, id.as_str(), message, snapshot)
    }

    /// Reads an exclusive native history page without opening another session.
    /// # Errors
    /// Rejects unsafe/ambiguous records and stale cursors.
    pub fn read_history_page(
        &self,
        id: &ToolSessionId,
        before: Option<&str>,
    ) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
        self.history_page_limit(id, before, crate::history_page::PAGE_SIZE)
    }
    /// Reads the recent visible continuation selection within the native history scan budget.
    /// # Errors
    /// Rejects the same unsafe or ambiguous sources as normal history pagination.
    pub fn read_continuation_page(
        &self,
        id: &ToolSessionId,
    ) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
        self.history_page_limit(id, None, crate::continuation::HANDOFF_MAX_MESSAGES)
    }
    fn history_page_limit(
        &self,
        id: &ToolSessionId,
        before: Option<&str>,
        limit: usize,
    ) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
        use crate::history_page::{HistoryFile, HistoryPageError as E};
        let session = self
            .read_session(id)
            .map_err(|_| E::Unavailable)?
            .ok_or(E::Unavailable)?;
        let root = self.home.join("projects");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        paths.retain(|p| native_id_from_file(p) == Some(session.native_id));
        if paths.len() != 1 {
            return Err(E::Unavailable);
        }
        crate::history_page::page_limit(
            paths
                .into_iter()
                .map(|path| HistoryFile {
                    path,
                    record_namespace: id.to_string(),
                    budget: 16 * 1024 * 1024,
                })
                .collect(),
            vibe_protocol::ToolKind::Claude,
            session.native_id,
            before,
            limit,
        )
    }

    fn discover_matching(
        &self,
        scope: DiscoveryScope<'_>,
    ) -> Result<Vec<ClaudeSessionSummary>, ClaudeError> {
        let history_id = match scope {
            DiscoveryScope::History(id) | DiscoveryScope::Recent(id) => Some(id),
            DiscoveryScope::All | DiscoveryScope::Active(_) => None,
        };
        let root = self.home.join("projects");
        if !root.exists() {
            return Ok(Vec::new());
        }
        let metadata = fs::symlink_metadata(&root).map_err(|_| ClaudeError::ReadState)?;
        if is_unsafe_link(&metadata) || !metadata.is_dir() {
            return Err(ClaudeError::UnsafePath);
        }
        let mut files = Vec::new();
        let mut directories = Vec::new();
        let mut visited = 0;
        collect_files(&root, 0, &mut visited, &mut files, &mut directories)?;
        files.sort();
        let digest = home_digest(&self.home);
        let mut identities = HashSet::new();
        let mut sessions = Vec::new();
        for file in files {
            if !scope.selects(&file) {
                continue;
            }
            let parsed = match scope.budget() {
                Some(budget) => parse_session(&file, &digest, history_id, budget),
                None => parse_summary(&file, &digest),
            };
            let session = match parsed {
                Ok(session) => session,
                Err(
                    ClaudeError::InvalidSession
                    | ClaudeError::SessionTooLarge
                    | ClaudeError::ReadState,
                ) if history_id.is_none() => continue,
                Err(error) => return Err(error),
            };
            if !identities.insert(session.native_id) {
                return Err(ClaudeError::AmbiguousSession);
            }
            sessions.push(session);
        }
        sessions.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        Ok(sessions)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAgent {
    session_id: String,
    pid: u32,
    cwd: String,
    kind: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeAgentKind {
    Interactive,
    Background,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeAgent {
    pub session_id: Uuid,
    pub process_id: u32,
    pub working_directory: PathBuf,
    pub kind: ClaudeAgentKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionSummary {
    pub error_detail: Option<String>,
    pub id: ToolSessionId,
    pub native_id: Uuid,
    pub working_directory: PathBuf,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub last_user_preview: String,
    pub latest_message_id: Option<String>,
    pub history: Option<vibe_protocol::ConversationHistory>,
    /// Bounded native input UUID/body digests, populated only for detail reads.
    pub received_inputs: HashMap<Uuid, String>,
    /// One native record exceeded the hard per-record cap while reading the requested history.
    pub record_too_large: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeHookConfiguration {
    Missing,
    Outdated,
    Disabled,
    Configured,
}

#[derive(Debug, Clone)]
pub struct ClaudeHookInstaller {
    settings_path: PathBuf,
}

fn hook_timeout(event: ClaudeHookEventName) -> u64 {
    match event {
        ClaudeHookEventName::SessionStart => 20,
        ClaudeHookEventName::UserPromptSubmit => 30,
        ClaudeHookEventName::StopFailure => 40,
        ClaudeHookEventName::Stop => 172_810,
        ClaudeHookEventName::PermissionRequest => 600,
        _ => 10,
    }
}

impl ClaudeHookInstaller {
    /// Builds one literal executable argument for the native command-hook shell.
    /// # Errors
    /// Rejects non-UTF8 paths and control characters.
    pub fn command(executable: &Path) -> Result<String, ClaudeError> {
        let path = executable
            .to_str()
            .filter(|p| !p.chars().any(char::is_control))
            .ok_or(ClaudeError::InvalidHook)?;
        let quoted = path.replace('\'', "'\\''");
        Ok(format!(
            "'{quoted}' claude-hook event --integration-id vibe-keeper"
        ))
    }

    /// Adds the Service-owned endpoint as a literal shell argument.
    /// # Errors
    /// Rejects invalid executable or endpoint text.
    pub fn command_with_endpoint(executable: &Path, endpoint: &str) -> Result<String, ClaudeError> {
        if endpoint.is_empty() || endpoint.chars().any(char::is_control) {
            return Err(ClaudeError::InvalidHook);
        }
        // Native Windows Hook shells can rewrite backslashes even in quoted arguments.
        let encoded = endpoint
            .bytes()
            .flat_map(|byte| {
                [
                    char::from(HEX[usize::from(byte >> 4)]),
                    char::from(HEX[usize::from(byte & 15)]),
                ]
            })
            .collect::<String>();
        Ok(format!(
            "{} --service-endpoint-hex {encoded}",
            Self::command(executable)?
        ))
    }

    #[must_use]
    pub fn new(home: &Path) -> Self {
        Self {
            settings_path: home.join("settings.json"),
        }
    }

    /// Checks only our installation, without exposing or modifying settings.
    /// # Errors
    /// Rejects unreadable, malformed and unsafe settings.
    pub fn configuration(&self) -> Result<ClaudeHookConfiguration, ClaudeError> {
        let document = read_settings(&self.settings_path)?;
        if document.get("disableAllHooks").and_then(Value::as_bool) == Some(true) {
            return Ok(ClaudeHookConfiguration::Disabled);
        }
        let Some(hooks) = document.get("hooks") else {
            return Ok(ClaudeHookConfiguration::Missing);
        };
        let hooks = hooks.as_object().ok_or(ClaudeError::InvalidSettings)?;
        let mut found = false;
        let mut complete = true;
        for event in HOOK_EVENTS {
            let mut current = false;
            let mut managed_count = 0;
            if let Some(groups) = hooks.get(event.as_str()) {
                for group in groups.as_array().ok_or(ClaudeError::InvalidSettings)? {
                    let entries = group["hooks"]
                        .as_array()
                        .ok_or(ClaudeError::InvalidSettings)?;
                    for entry in entries {
                        let command = entry["command"].as_str().unwrap_or_default();
                        if command.contains(HOOK_MARKER) {
                            found = true;
                            managed_count += 1;
                            let matcher = group.get("matcher").and_then(Value::as_str);
                            current |= entry["type"] == "command"
                                && !command
                                    .split_whitespace()
                                    .any(|part| part == "--service-endpoint")
                                && command
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .windows(2)
                                    .any(|pair| pair == ["--interaction-version", "2"])
                                && matches!(matcher, None | Some("*"))
                                && if event == ClaudeHookEventName::PermissionRequest {
                                    entry["timeout"].as_u64().is_some_and(|s| s >= 600)
                                } else {
                                    entry["timeout"] == hook_timeout(event)
                                }
                                && (event != ClaudeHookEventName::Stop
                                    || entry["asyncRewake"] == true
                                        && entry.get("rewakeMessage").is_none()
                                        && entry.get("rewakeSummary").is_none())
                                && (event != ClaudeHookEventName::StopFailure
                                    || entry["asyncRewake"] == true
                                        && entry.get("rewakeMessage").is_none()
                                        && entry.get("rewakeSummary").is_none());
                        }
                    }
                }
            }
            complete &= current && managed_count == 1;
        }
        Ok(if complete {
            ClaudeHookConfiguration::Configured
        } else if found {
            ClaudeHookConfiguration::Outdated
        } else {
            ClaudeHookConfiguration::Missing
        })
    }

    /// Reports whether any Vibe-managed hook command names this exact executable.
    ///
    /// The settings body is not returned. A command only matches the exact generated executable
    /// prefix followed by an argument boundary, so similar path prefixes cannot protect a stale
    /// staged helper.
    ///
    /// # Errors
    /// Rejects an invalid executable path or unreadable, malformed, or unsafe settings.
    pub fn references_executable(&self, executable: &Path) -> Result<bool, ClaudeError> {
        let prefix = Self::command(executable)?;
        let document = read_settings(&self.settings_path)?;
        let Some(hooks) = document.get("hooks") else {
            return Ok(false);
        };
        for groups in hooks
            .as_object()
            .ok_or(ClaudeError::InvalidSettings)?
            .values()
        {
            for group in groups.as_array().ok_or(ClaudeError::InvalidSettings)? {
                for entry in group
                    .get("hooks")
                    .and_then(Value::as_array)
                    .ok_or(ClaudeError::InvalidSettings)?
                {
                    let Some(command) = entry.get("command").and_then(Value::as_str) else {
                        continue;
                    };
                    if command.contains(HOOK_MARKER)
                        && (command == prefix
                            || command
                                .strip_prefix(&prefix)
                                .is_some_and(|suffix| suffix.starts_with(' ')))
                    {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Adds or removes only hook commands marked as the Vibe integration.
    ///
    /// # Errors
    ///
    /// Returns an error without modifying the file when the existing document is unsafe,
    /// oversized, malformed, or has an incompatible hooks shape.
    pub fn configure(&self, enabled: bool, command: &str) -> Result<(), ClaudeError> {
        if enabled && (!command.contains(HOOK_MARKER) || command.len() > 4096) {
            return Err(ClaudeError::InvalidHook);
        }
        let mut document = read_settings(&self.settings_path)?;
        let original = document.clone();
        let root = document
            .as_object_mut()
            .ok_or(ClaudeError::InvalidSettings)?;
        let hooks = root
            .entry("hooks")
            .or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
            .ok_or(ClaudeError::InvalidSettings)?;
        remove_vibe_hooks(hooks)?;
        if enabled {
            for event in HOOK_EVENTS {
                hooks
                    .entry(event.as_str())
                    .or_insert_with(|| Value::Array(Vec::new()))
                    .as_array_mut()
                    .ok_or(ClaudeError::InvalidSettings)?
                    .push(hook_group(
                        event,
                        &format!("{command} --interaction-version 2"),
                    ));
            }
        }
        hooks.retain(|_, groups| groups.as_array().is_some_and(|groups| !groups.is_empty()));
        if hooks.is_empty() {
            root.remove("hooks");
        }
        if document == original {
            return Ok(());
        }
        if read_settings(&self.settings_path)? != original {
            return Err(ClaudeError::WriteState);
        }
        write_json_atomically(&self.settings_path, &document)
    }
}

fn read_settings(path: &Path) -> Result<Value, ClaudeError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if is_unsafe_link(&metadata)
                || !metadata.is_file()
                || metadata.len() > MAX_SETTINGS_FILE
            {
                return Err(ClaudeError::UnsafePath);
            }
            let bytes = fs::read(path).map_err(|_| ClaudeError::ReadState)?;
            serde_json::from_slice(&bytes).map_err(|_| ClaudeError::InvalidSettings)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(_) => Err(ClaudeError::ReadState),
    }
}

fn hook_group(event: ClaudeHookEventName, command: &str) -> Value {
    let mut hook = json!({
        "type": "command",
        "command": command,
        "timeout": hook_timeout(event)
    });
    if matches!(
        event,
        ClaudeHookEventName::StopFailure | ClaudeHookEventName::Stop
    ) {
        hook["asyncRewake"] = json!(true);
    }
    json!({"hooks": [hook]})
}

/// Environment marker that the per-launch settings file applies to every Hook process (ADR0381).
pub const CLAUDE_LAUNCH_HOOK_SCOPE_ENV: &str = "VIBE_CLAUDE_HOOK_SCOPE";
/// Value of [`CLAUDE_LAUNCH_HOOK_SCOPE_ENV`] for a Claude started with injected Vibe Hooks.
pub const CLAUDE_LAUNCH_HOOK_SCOPE: &str = "launch";
/// Hook argument pair that marks the injected (not `settings.json`) copy of a Vibe Hook.
pub const CLAUDE_LAUNCH_HOOK_SOURCE: [&str; 2] = ["--hook-source", "launch"];

/// Builds the private `--settings` document for one Vibe-started Claude (ADR0381).
///
/// It contains only the scope marker and the same Hook set as the global installation, each
/// tagged with [`CLAUDE_LAUNCH_HOOK_SOURCE`], so settings-file copies can step aside.
/// # Errors
/// Rejects a command that is not a Vibe Hook command.
pub fn claude_launch_settings(command: &str) -> Result<Value, ClaudeError> {
    if !command.contains(HOOK_MARKER) || command.len() > 4096 {
        return Err(ClaudeError::InvalidHook);
    }
    let command = format!(
        "{command} --interaction-version 2 {} {}",
        CLAUDE_LAUNCH_HOOK_SOURCE[0], CLAUDE_LAUNCH_HOOK_SOURCE[1]
    );
    let mut hooks = Map::new();
    for event in HOOK_EVENTS {
        hooks.insert(
            event.as_str().to_owned(),
            Value::Array(vec![hook_group(event, &command)]),
        );
    }
    Ok(json!({
        "env": { CLAUDE_LAUNCH_HOOK_SCOPE_ENV: CLAUDE_LAUNCH_HOOK_SCOPE },
        "hooks": hooks,
    }))
}

/// Atomically writes the private per-launch settings file when its content changed.
/// # Errors
/// Rejects unsafe paths and write failures; the caller then launches without injection.
pub fn write_claude_launch_settings(path: &Path, command: &str) -> Result<(), ClaudeError> {
    let document = claude_launch_settings(command)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_unsafe_link(&metadata) || !metadata.is_file() => {
            return Err(ClaudeError::UnsafePath);
        }
        Ok(_) => {
            if read_settings(path).is_ok_and(|current| current == document) {
                return Ok(());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ClaudeError::ReadState),
    }
    write_json_atomically(path, &document)
}

/// Whether a Hook invocation is the `settings.json` copy inside a Claude that already received
/// injected launch Hooks, and must therefore exit without any effect (ADR0381).
#[must_use]
pub fn claude_settings_hook_is_shadowed(arguments: &[String], scope: Option<&str>) -> bool {
    scope == Some(CLAUDE_LAUNCH_HOOK_SCOPE)
        && !arguments.windows(2).any(|pair| {
            pair[0] == CLAUDE_LAUNCH_HOOK_SOURCE[0] && pair[1] == CLAUDE_LAUNCH_HOOK_SOURCE[1]
        })
}

fn remove_vibe_hooks(hooks: &mut Map<String, Value>) -> Result<(), ClaudeError> {
    for groups in hooks.values_mut() {
        let groups = groups.as_array_mut().ok_or(ClaudeError::InvalidSettings)?;
        for group in groups.iter_mut() {
            let object = group.as_object_mut().ok_or(ClaudeError::InvalidSettings)?;
            let entries = object
                .get_mut("hooks")
                .and_then(Value::as_array_mut)
                .ok_or(ClaudeError::InvalidSettings)?;
            entries.retain(|entry| {
                !entry
                    .get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|command| command.contains(HOOK_MARKER))
            });
        }
        groups.retain(|group| {
            group
                .get("hooks")
                .and_then(Value::as_array)
                .is_some_and(|entries| !entries.is_empty())
        });
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeHookEventName {
    SessionStart,
    SessionEnd,
    UserPromptSubmit,
    StopFailure,
    Stop,
    PermissionRequest,
    Notification,
    PreToolUse,
    PostToolUse,
    PostToolUseFailure,
}

impl ClaudeHookEventName {
    const fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::UserPromptSubmit => "UserPromptSubmit",
            Self::StopFailure => "StopFailure",
            Self::Stop => "Stop",
            Self::PermissionRequest => "PermissionRequest",
            Self::Notification => "Notification",
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::PostToolUseFailure => "PostToolUseFailure",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeHookEvent {
    pub event: ClaudeHookEventName,
    pub event_id: Uuid,
    pub session_id: Uuid,
    pub claude_process: ProcessIdentity,
    pub hook_process: ProcessIdentity,
    pub home: PathBuf,
    pub working_directory: PathBuf,
    pub automatic_message_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeSessionStatus {
    Idle,
    Interrupted,
    InProgress,
    Failed,
    Completed,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum ClaudeHookResult {
    Accepted,
    Blocked,
}

#[derive(Debug)]
pub struct ClaudeHookRegistry {
    home: PathBuf,
    sessions: HashMap<Uuid, HookSession>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeHookObservation {
    pub observed_at_ms: u64,
    pub process: ProcessIdentity,
    pub status: ClaudeSessionStatus,
    pub event_id: Option<Uuid>,
}

#[derive(Debug)]
struct HookSession {
    observed_at_ms: u64,
    process: ProcessIdentity,
    status: ClaudeSessionStatus,
    turn_id: Option<Uuid>,
    events: Vec<Uuid>,
    mailbox: Vec<MailboxItem>,
    waiter: Option<HookWaiter>,
}

#[derive(Debug, Clone)]
struct HookWaiter {
    event_id: Uuid,
    hook: ProcessIdentity,
}

#[derive(Debug, Clone)]
struct MailboxItem {
    client_id: String,
    text: String,
    failure_id: Uuid,
    phase: MailboxPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailboxPhase {
    Queued,
    Claimed,
    Consumed,
    Cancelled,
}

impl ClaudeHookRegistry {
    /// Reads authenticated lifecycle state only while the original Claude process is alive.
    /// # Errors
    /// Returns missing state or a changed process identity.
    pub async fn observation<P: ProcessPlatform>(
        &self,
        session_id: Uuid,
        processes: &P,
    ) -> Result<ClaudeHookObservation, ClaudeError> {
        let session = self
            .sessions
            .get(&session_id)
            .ok_or(ClaudeError::SessionNotReady)?;
        if processes
            .identity(session.process.process_id)
            .await
            .map_err(|_| ClaudeError::IdentityMismatch)?
            != session.process
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        Ok(ClaudeHookObservation {
            observed_at_ms: session.observed_at_ms,
            process: session.process,
            status: session.status,
            // Rejected automatic prompts are remembered for replay protection, but do not
            // establish a new completion/failure (or restart an automation idle period).
            event_id: match session.status {
                ClaudeSessionStatus::InProgress
                | ClaudeSessionStatus::Completed
                | ClaudeSessionStatus::Failed => session.turn_id,
                _ => session.events.last().copied(),
            },
        })
    }

    /// Creates an in-memory hook state machine for one canonical Claude home.
    ///
    /// # Errors
    ///
    /// Returns an error if the configured home cannot be resolved.
    pub fn new(home: &Path) -> Result<Self, ClaudeError> {
        Ok(Self {
            home: home
                .canonicalize()
                .map_err(|_| ClaudeError::HomeUnavailable)?,
            sessions: HashMap::new(),
        })
    }

    /// Authenticates and applies one native hook event idempotently.
    ///
    /// # Errors
    ///
    /// Returns an error if the home, process generation, ancestry, or automatic message identity
    /// cannot be verified.
    pub async fn event<P: ProcessPlatform>(
        &mut self,
        event: &ClaudeHookEvent,
        processes: &P,
    ) -> Result<ClaudeHookResult, ClaudeError> {
        self.authenticate(event, processes).await?;
        let session = self
            .sessions
            .entry(event.session_id)
            .or_insert_with(|| HookSession {
                observed_at_ms: 0,
                process: event.claude_process,
                status: ClaudeSessionStatus::Idle,
                turn_id: None,
                events: Vec::new(),
                mailbox: Vec::new(),
                waiter: None,
            });
        if session.process != event.claude_process {
            *session = HookSession {
                observed_at_ms: 0,
                process: event.claude_process,
                status: ClaudeSessionStatus::Idle,
                turn_id: None,
                events: Vec::new(),
                mailbox: Vec::new(),
                waiter: None,
            };
        }
        if session.events.contains(&event.event_id) {
            return Ok(
                if event.automatic_message_id.is_some() && session.turn_id != Some(event.event_id) {
                    ClaudeHookResult::Blocked
                } else {
                    ClaudeHookResult::Accepted
                },
            );
        }
        session.events.push(event.event_id);
        if session.events.len() > 256 {
            session.events.remove(0);
        }
        let result = apply_event(session, event);
        if result == ClaudeHookResult::Accepted {
            session.observed_at_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .and_then(|value| u64::try_from(value.as_millis()).ok())
                .unwrap_or(u64::MAX);
        }
        session
            .mailbox
            .retain(|item| item.phase != MailboxPhase::Cancelled);
        Ok(result)
    }

    /// Checks the exact live failure waiter without enqueuing input.
    /// # Errors
    /// Returns not-ready or identity mismatch; no PID-only capability is granted.
    pub async fn send_readiness<P: ProcessPlatform>(
        &self,
        session_id: Uuid,
        processes: &P,
    ) -> Result<(), ClaudeError> {
        let session = self
            .sessions
            .get(&session_id)
            .ok_or(ClaudeError::SessionNotReady)?;
        let waiter = session
            .waiter
            .as_ref()
            .ok_or(ClaudeError::SessionNotReady)?;
        if session.status != ClaudeSessionStatus::Failed {
            return Err(ClaudeError::SessionNotReady);
        }
        if processes
            .identity(session.process.process_id)
            .await
            .map_err(|_| ClaudeError::IdentityMismatch)?
            != session.process
            || processes
                .identity(waiter.hook.process_id)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
                != waiter.hook
            || !processes
                .is_descendant(waiter.hook, session.process)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        Ok(())
    }

    /// Queues one continuation only while the exact failure hook is still waiting.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid text, missing session, stale hook, or reused client identity.
    pub fn enqueue(
        &mut self,
        session_id: Uuid,
        client_id: &str,
        text: &str,
    ) -> Result<(), ClaudeError> {
        validate_message(client_id, text)?;
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(ClaudeError::SessionNotReady)?;
        let waiter = session
            .waiter
            .as_ref()
            .ok_or(ClaudeError::SessionNotReady)?;
        if session.status != ClaudeSessionStatus::Failed {
            return Err(ClaudeError::SessionNotReady);
        }
        if let Some(existing) = session
            .mailbox
            .iter()
            .find(|item| item.client_id == client_id)
        {
            return if existing.text == text {
                Ok(())
            } else {
                Err(ClaudeError::OperationConflict)
            };
        }
        session.mailbox.push(MailboxItem {
            client_id: client_id.to_owned(),
            text: text.to_owned(),
            failure_id: waiter.event_id,
            phase: MailboxPhase::Queued,
        });
        Ok(())
    }

    /// Queues a continuation only for the exact still-live failure Hook event.
    ///
    /// # Errors
    ///
    /// Returns an error when the event changed, the Hook/Claude process generation is stale, the
    /// text is invalid, or the client identity conflicts with an existing mailbox item.
    pub async fn enqueue_failure<P: ProcessPlatform>(
        &mut self,
        session_id: Uuid,
        failure_event_id: Uuid,
        client_id: &str,
        text: &str,
        processes: &P,
    ) -> Result<(), ClaudeError> {
        self.send_readiness(session_id, processes).await?;
        let waiter = self
            .sessions
            .get(&session_id)
            .and_then(|session| session.waiter.as_ref())
            .ok_or(ClaudeError::SessionNotReady)?;
        if waiter.event_id != failure_event_id {
            return Err(ClaudeError::IdentityMismatch);
        }
        self.enqueue(session_id, client_id, text)
    }

    /// Claims a continuation for the same still-live failure hook.
    ///
    /// # Errors
    ///
    /// Returns an error when the hook identity is stale or no continuation is ready.
    pub async fn poll<P: ProcessPlatform>(
        &mut self,
        session_id: Uuid,
        event_id: Uuid,
        hook: ProcessIdentity,
        processes: &P,
    ) -> Result<(String, String), ClaudeError> {
        let parent = self
            .sessions
            .get(&session_id)
            .map(|session| session.process)
            .ok_or(ClaudeError::SessionNotReady)?;
        if processes
            .identity(hook.process_id)
            .await
            .map_err(|_| ClaudeError::IdentityMismatch)?
            != hook
            || !processes
                .is_descendant(hook, parent)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        let session = self
            .sessions
            .get_mut(&session_id)
            .ok_or(ClaudeError::SessionNotReady)?;
        let waiter = session
            .waiter
            .as_ref()
            .ok_or(ClaudeError::SessionNotReady)?;
        if waiter.event_id != event_id || waiter.hook != hook {
            return Err(ClaudeError::IdentityMismatch);
        }
        let item = session
            .mailbox
            .iter_mut()
            .find(|item| {
                item.failure_id == event_id
                    && matches!(item.phase, MailboxPhase::Queued | MailboxPhase::Claimed)
            })
            .ok_or(ClaudeError::SessionNotReady)?;
        item.phase = MailboxPhase::Claimed;
        Ok((item.client_id.clone(), item.text.clone()))
    }

    async fn authenticate<P: ProcessPlatform>(
        &self,
        event: &ClaudeHookEvent,
        processes: &P,
    ) -> Result<(), ClaudeError> {
        let home = event
            .home
            .canonicalize()
            .map_err(|_| ClaudeError::HomeUnavailable)?;
        if home != self.home
            || processes
                .identity(event.claude_process.process_id)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
                != event.claude_process
            || processes
                .identity(event.hook_process.process_id)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
                != event.hook_process
            || !processes
                .is_descendant(event.hook_process, event.claude_process)
                .await
                .map_err(|_| ClaudeError::IdentityMismatch)?
        {
            return Err(ClaudeError::IdentityMismatch);
        }
        Ok(())
    }
}

fn apply_event(session: &mut HookSession, event: &ClaudeHookEvent) -> ClaudeHookResult {
    match event.event {
        ClaudeHookEventName::SessionStart => {
            cancel_mailbox(session);
            session.status = ClaudeSessionStatus::Idle;
            session.turn_id = None;
            session.waiter = None;
        }
        ClaudeHookEventName::SessionEnd => {
            cancel_mailbox(session);
            session.status = ClaudeSessionStatus::Closed;
            session.waiter = None;
        }
        ClaudeHookEventName::UserPromptSubmit => {
            if automatic_is_blocked(session, event) {
                return ClaudeHookResult::Blocked;
            }
            if let Some(client_id) = &event.automatic_message_id
                && let Some(item) = session
                    .mailbox
                    .iter_mut()
                    .find(|item| item.client_id == *client_id)
            {
                item.phase = MailboxPhase::Consumed;
            }
            cancel_mailbox(session);
            session.status = ClaudeSessionStatus::InProgress;
            session.turn_id = Some(event.event_id);
            session.waiter = None;
        }
        ClaudeHookEventName::StopFailure => {
            cancel_mailbox(session);
            session.status = ClaudeSessionStatus::Failed;
            session.turn_id = Some(event.event_id);
            session.waiter = Some(HookWaiter {
                event_id: event.event_id,
                hook: event.hook_process,
            });
        }
        ClaudeHookEventName::Stop => {
            cancel_mailbox(session);
            session.status = ClaudeSessionStatus::Completed;
            session.turn_id = Some(event.event_id);
            session.waiter = None;
        }
        ClaudeHookEventName::Notification => {}
        ClaudeHookEventName::PermissionRequest
        | ClaudeHookEventName::PostToolUse
        | ClaudeHookEventName::PostToolUseFailure
        | ClaudeHookEventName::PreToolUse => {
            session.status = ClaudeSessionStatus::InProgress;
        }
    }
    ClaudeHookResult::Accepted
}

fn automatic_is_blocked(session: &HookSession, event: &ClaudeHookEvent) -> bool {
    event
        .automatic_message_id
        .as_ref()
        .is_some_and(|client_id| {
            !session
                .mailbox
                .iter()
                .any(|item| item.client_id == *client_id && item.phase == MailboxPhase::Claimed)
        })
}

fn cancel_mailbox(session: &mut HookSession) {
    for item in &mut session.mailbox {
        if item.phase != MailboxPhase::Consumed {
            item.phase = MailboxPhase::Cancelled;
        }
    }
}

fn collect_files(
    directory: &Path,
    depth: usize,
    visited: &mut usize,
    files: &mut Vec<PathBuf>,
    directories: &mut Vec<(PathBuf, crate::active_files::FileStamp)>,
) -> Result<(), ClaudeError> {
    if depth > MAX_DEPTH {
        return Err(ClaudeError::DiscoveryLimit);
    }
    directories.push(directory_stamp(directory).map_err(claude_cache_error)?);
    for entry in fs::read_dir(directory).map_err(|_| ClaudeError::ReadState)? {
        *visited = visited.checked_add(1).ok_or(ClaudeError::DiscoveryLimit)?;
        if *visited > MAX_ENTRIES {
            return Err(ClaudeError::DiscoveryLimit);
        }
        let entry = entry.map_err(|_| ClaudeError::ReadState)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| ClaudeError::ReadState)?;
        if is_unsafe_link(&metadata) {
            return Err(ClaudeError::UnsafePath);
        }
        if metadata.is_dir() {
            collect_files(&entry.path(), depth + 1, visited, files, directories)?;
        } else if metadata.is_file()
            && entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "jsonl")
        {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn claude_cache_error(error: ActiveFileCacheError) -> ClaudeError {
    match error {
        ActiveFileCacheError::Io => ClaudeError::ReadState,
        ActiveFileCacheError::Unsafe => ClaudeError::UnsafePath,
    }
}

/// Bounded selection of the session files one discovery pass may open.
#[derive(Clone, Copy)]
enum DiscoveryScope<'a> {
    /// Every regular JSONL file below the projects root.
    All,
    /// Only the file that carries the requested history identity.
    History(&'a ToolSessionId),
    /// The same file, limited to its newest records.
    Recent(&'a ToolSessionId),
    /// Only files whose native ID a live tool identity already confirmed.
    Active(&'a HashSet<Uuid>),
}

impl DiscoveryScope<'_> {
    /// Bytes read from each selected record file; `None` for a summary, see [`SUMMARY_BUDGETS`].
    const fn budget(self) -> Option<u64> {
        match self {
            Self::History(_) => Some(HISTORY_BUDGET),
            Self::Recent(_) => Some(crate::jsonl::RECENT_BUDGET),
            Self::All | Self::Active(_) => None,
        }
    }

    /// Returns whether a file name can hold a session inside this scope.
    fn selects(self, file: &Path) -> bool {
        match self {
            Self::All => true,
            Self::History(id) | Self::Recent(id) => {
                let native = id.as_str().rsplit(':').next().unwrap_or_default();
                file.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(&format!("{native}.jsonl")))
            }
            Self::Active(active) => {
                native_id_from_file(file).is_some_and(|native| active.contains(&native))
            }
        }
    }
}

/// Parses the native session ID from a Claude project record file name.
fn native_id_from_file(path: &Path) -> Option<Uuid> {
    Uuid::parse_str(path.file_stem()?.to_str()?).ok()
}

/// Reads a list summary, widening the window only while it holds no usable record (ADR0586).
///
/// The first line of a Claude file names no directory, so a tail filled by one large record, such
/// as a screenshot result, would otherwise drop a running session from the list.
fn parse_summary(path: &Path, digest: &str) -> Result<ClaudeSessionSummary, ClaudeError> {
    let length = fs::metadata(path)
        .map_err(|_| ClaudeError::ReadState)?
        .len();
    let mut result = Err(ClaudeError::InvalidSession);
    for budget in SUMMARY_BUDGETS {
        result = parse_session(path, digest, None, budget);
        if length <= budget || !matches!(result, Err(ClaudeError::InvalidSession)) {
            break;
        }
    }
    result
}

#[allow(clippy::too_many_lines)]
fn parse_session(
    path: &Path,
    digest: &str,
    history_id: Option<&ToolSessionId>,
    budget: u64,
) -> Result<ClaudeSessionSummary, ClaudeError> {
    let native_id = native_id_from_file(path).ok_or(ClaudeError::InvalidSession)?;
    let window = crate::jsonl::window(path, budget).map_err(|_| ClaudeError::ReadState)?;
    let mut reader = BufReader::new(window.bytes.as_slice());
    let mut line = Vec::new();
    let mut working_directory = None;
    let mut created_at = None;
    let mut updated_at = None;
    let mut last_user_preview = String::new();
    let expected_id = format!("claude:{digest}:{native_id}");
    let include_history = history_id.is_some_and(|id| id.as_str() == expected_id);
    let mut history = crate::history::HistoryCollector::default();
    let mut received_inputs = HashMap::new();
    let mut error_detail = None;
    let mut record_too_large = false;
    if window.truncated {
        history.mark_truncated();
    }
    let mut first_record = true;
    loop {
        let record_offset = window.bytes.len() as u64
            - reader.get_ref().len() as u64
            - reader.buffer().len() as u64;
        line.clear();
        let length = reader
            .by_ref()
            .take(MAX_STATE_LINE + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| ClaudeError::ReadState)?;
        if length == 0 {
            break;
        }
        if line.len() as u64 > MAX_STATE_LINE {
            if include_history {
                record_too_large = true;
            }
            if !line.ends_with(b"\n") {
                reader
                    .skip_until(b'\n')
                    .map_err(|_| ClaudeError::ReadState)?;
            }
            history.mark_truncated();
            continue;
        }
        let record: Value = match serde_json::from_slice(&line) {
            Ok(record) => record,
            Err(_) if !line.ends_with(b"\n") => break,
            Err(_) => continue,
        };
        if first_record {
            created_at = record
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
            first_record = false;
        }
        history.set_record_identity(&expected_id, window.original_offset(record_offset), &line);
        history.claude(&record);
        if include_history && matches!(record["type"].as_str(), Some("user" | "assistant")) {
            error_detail = crate::claude_native::native_error_detail(&record);
        }
        if include_history && let Some((id, text)) = crate::claude_native::received_input(&record) {
            if received_inputs.len() >= 128 {
                received_inputs.clear();
            }
            received_inputs.insert(id, crate::claude_native::input_digest(text));
        }
        if !include_history {
            history.retain_latest_identity();
        }
        validate_record_session(&record, native_id)?;
        if let Some(cwd) = record.get("cwd").and_then(Value::as_str) {
            working_directory = Some(PathBuf::from(cwd));
        }
        if let Some(timestamp) = record.get("timestamp").and_then(Value::as_str) {
            updated_at = Some(timestamp.to_owned());
        }
        if let Some(value) = user_record_preview(&record) {
            last_user_preview = value;
        }
    }
    let id = ToolSessionId::parse(format!("claude:{digest}:{native_id}"))
        .map_err(|_| ClaudeError::InvalidSession)?;
    let history = Some(history.finish());
    let latest_message_id = history
        .as_ref()
        .and_then(|history| history.messages.last())
        .map(|message| message.id.clone());
    Ok(ClaudeSessionSummary {
        error_detail,
        id,
        native_id,
        working_directory: working_directory.ok_or(ClaudeError::InvalidSession)?,
        created_at,
        updated_at,
        last_user_preview,
        latest_message_id,
        history: history.filter(|_| include_history),
        received_inputs,
        record_too_large,
    })
}

fn validate_record_session(record: &Value, native_id: Uuid) -> Result<(), ClaudeError> {
    if let Some(record_id) = record.get("sessionId").and_then(Value::as_str)
        && Uuid::parse_str(record_id).map_err(|_| ClaudeError::InvalidSession)? != native_id
    {
        return Err(ClaudeError::InvalidSession);
    }
    Ok(())
}

fn user_record_preview(record: &Value) -> Option<String> {
    if record["type"] != "user" {
        return None;
    }
    crate::history_text::claude_text(record).map(|text| preview(&text))
}

type ExecutableStamp = (u64, SystemTime);

fn executable_stamp(path: &Path) -> Option<ExecutableStamp> {
    let metadata = fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()?))
}

fn empty_agents_reprobe_ttl(home: &Path) -> Duration {
    let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
    let jitter = u64::from(digest[0]) % EMPTY_AGENTS_REPROBE_JITTER_SECS;
    EMPTY_AGENTS_REPROBE_BASE + Duration::from_secs(jitter)
}

fn capture_empty_sessions_stamp(home: &Path) -> Option<(FileStamp, Option<FileStamp>)> {
    let (_, home_stamp) = directory_stamp(home).ok()?;
    let sessions = home.join("sessions");
    match fs::symlink_metadata(&sessions) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some((home_stamp, None));
        }
        Err(_) => return None,
        Ok(metadata) => {
            if is_unsafe_link(&metadata) || !metadata.is_dir() {
                return None;
            }
        }
    }
    let (_, sessions_stamp) = directory_stamp(&sessions).ok()?;
    let mut visited = 0usize;
    for entry in fs::read_dir(&sessions).ok()? {
        visited += 1;
        if visited > MAX_SESSION_DIR_ENTRIES {
            return None;
        }
        let entry = entry.ok()?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).ok()?;
        if is_unsafe_link(&metadata) || metadata.is_dir() {
            return None;
        }
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return None;
        }
    }
    if directory_stamp(&sessions).ok().map(|(_, stamp)| stamp) != Some(sessions_stamp.clone()) {
        return None;
    }
    Some((home_stamp, Some(sessions_stamp)))
}

fn empty_sessions_stamp_matches(
    home: &Path,
    expected_home: &FileStamp,
    expected_sessions: Option<&FileStamp>,
) -> bool {
    let Ok((_, current_home)) = directory_stamp(home) else {
        return false;
    };
    if &current_home != expected_home {
        return false;
    }
    let sessions = home.join("sessions");
    match expected_sessions {
        None => matches!(
            fs::symlink_metadata(&sessions),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ),
        Some(expected) => directory_stamp(&sessions).is_ok_and(|(_, current)| &current == expected),
    }
}

fn parse_version(value: &str) -> Result<String, ClaudeError> {
    let word = value
        .split_whitespace()
        .next()
        .ok_or(ClaudeError::InvalidVersion)?;
    let parts: Vec<_> = word.split('.').collect();
    if parts.len() != 3 || parts.iter().any(|part| part.parse::<u32>().is_err()) {
        return Err(ClaudeError::InvalidVersion);
    }
    Ok(word.to_owned())
}

fn home_digest(home: &Path) -> String {
    let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
    let mut value = String::with_capacity(12);
    for byte in &digest[..6] {
        value.push(char::from(HEX[usize::from(byte >> 4)]));
        value.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    value
}

fn preview(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_PREVIEW_CHARACTERS)
        .collect()
}

fn validate_message(client_id: &str, text: &str) -> Result<(), ClaudeError> {
    if client_id.is_empty()
        || client_id.len() > 128
        || text.trim().is_empty()
        || text.len() > MAX_MESSAGE_BYTES
        || text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err(ClaudeError::InvalidInput);
    }
    Ok(())
}

fn write_json_atomically(path: &Path, value: &Value) -> Result<(), ClaudeError> {
    let parent = path.parent().ok_or(ClaudeError::UnsafePath)?;
    fs::create_dir_all(parent).map_err(|_| ClaudeError::WriteState)?;
    let metadata = fs::symlink_metadata(parent).map_err(|_| ClaudeError::WriteState)?;
    if is_unsafe_link(&metadata) || !metadata.is_dir() {
        return Err(ClaudeError::UnsafePath);
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| ClaudeError::InvalidSettings)?;
    let temporary = parent.join(format!(
        ".settings.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|_| ClaudeError::WriteState)?;
    let result = (|| {
        file.write_all(&bytes)
            .map_err(|_| ClaudeError::WriteState)?;
        file.write_all(b"\n").map_err(|_| ClaudeError::WriteState)?;
        file.sync_all().map_err(|_| ClaudeError::WriteState)?;
        fs::rename(&temporary, path).map_err(|_| ClaudeError::WriteState)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ClaudeError {
    #[error("Claude executable is unavailable")]
    ExecutableUnavailable,
    #[error("Claude home is unavailable")]
    HomeUnavailable,
    #[error("path is unsafe")]
    UnsafePath,
    #[error("Claude CLI failed")]
    CliFailed,
    #[error("Claude CLI version is invalid")]
    InvalidVersion,
    #[error("Claude agent list is invalid")]
    InvalidAgentList,
    #[error("Claude state cannot be read")]
    ReadState,
    #[error("Claude state cannot be written")]
    WriteState,
    #[error("Claude session is invalid")]
    InvalidSession,
    #[error("Claude session is too large")]
    SessionTooLarge,
    #[error("Claude discovery limit exceeded")]
    DiscoveryLimit,
    #[error("Claude session identity is ambiguous")]
    AmbiguousSession,
    #[error("Claude settings are invalid")]
    InvalidSettings,
    #[error("Claude hook command is invalid")]
    InvalidHook,
    #[error("Claude hook identity does not match")]
    IdentityMismatch,
    #[error("Claude session is not ready")]
    SessionNotReady,
    #[error("operation id is already bound to different input")]
    OperationConflict,
    #[error("Claude input is invalid")]
    InvalidInput,
    #[error("Claude native message input is unavailable")]
    NativeInputUnavailable,
    #[error("Claude is busy or waiting for an interaction")]
    SessionBusy,
    #[error("Claude native message delivery is unknown")]
    OutcomeUnknown,
    #[error("Claude message authorization was revoked")]
    Unauthorized,
}

fn unique_agent_process(
    agents: &[ClaudeAgent],
    native_id: Uuid,
) -> Result<Option<u32>, ClaudeError> {
    let Some(agent) = agents.iter().find(|agent| agent.session_id == native_id) else {
        return Ok(None);
    };
    if agents
        .iter()
        .filter(|candidate| candidate.process_id == agent.process_id)
        .count()
        != 1
    {
        return Err(ClaudeError::InvalidAgentList);
    }
    Ok(Some(agent.process_id))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::{env, fs, path::Path};

    use tempfile::tempdir;
    use vibe_platform::testing::FakePlatform;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn verified_version_probes_once_per_unchanged_executable() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().expect("temporary directory");
        let executable = root.path().join("claude");
        let launches = root.path().join("launches");
        let write = |version: &str| {
            fs::write(
                &executable,
                format!(
                    "#!/bin/sh\necho x >> '{}'\necho '{version} (Claude Code)'\n",
                    launches.display()
                ),
            )
            .expect("fake claude");
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755))
                .expect("executable");
        };
        let count = || {
            fs::read_to_string(&launches)
                .unwrap_or_default()
                .lines()
                .count()
        };
        write("2.1.0");
        let first = ClaudeAdapter::new(&executable, root.path().join("home-a")).expect("adapter");
        let second = ClaudeAdapter::new(&executable, root.path().join("home-b")).expect("adapter");

        assert_eq!(first.verified_version().expect("version"), "2.1.0");
        assert_eq!(second.verified_version().expect("cached"), "2.1.0");
        assert_eq!(count(), 1, "one probe for all Homes of one executable");

        // An update changes the file size, so the next read probes the new CLI.
        write("2.10.0");
        assert_eq!(second.verified_version().expect("updated"), "2.10.0");
        assert_eq!(count(), 2);

        fs::write(&executable, "#!/bin/sh\nexit 1\n").expect("broken claude");
        assert_eq!(first.verified_version(), Err(ClaudeError::CliFailed));
        assert_eq!(first.verified_version(), Err(ClaudeError::CliFailed));
    }

    #[cfg(unix)]
    fn counting_claude_fixture(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let executable = root.join("claude");
        let launches = root.join("launches");
        let output = root.join("agents.json");
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\necho x >> '{}'\ncat '{}'\n",
                launches.display(),
                output.display()
            ),
        )
        .expect("fake claude");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("executable");
        fs::write(&output, "[]").expect("empty agents");
        (executable, launches, output)
    }

    #[cfg(unix)]
    #[test]
    fn recent_agents_share_one_probe_per_home_and_never_cache_errors() {
        let root = tempdir().expect("temporary directory");
        let (executable, launches, output) = counting_claude_fixture(root.path());
        let live = Uuid::new_v4();
        fs::write(
            &output,
            json!([{"sessionId": live, "pid": 42, "cwd": root.path(), "kind": "interactive"}])
                .to_string(),
        )
        .expect("live agents");
        let adapter = ClaudeAdapter::new(&executable, root.path().join("home")).expect("adapter");

        // Concurrent display readers of one Home wait for a single CLI launch.
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert_eq!(
                        adapter.session_process_id_recent(live).expect("recent"),
                        Some(42)
                    );
                });
            }
        });
        assert_eq!(launch_count(&launches), 1);
        assert_eq!(
            adapter
                .session_process_id_recent(Uuid::new_v4())
                .expect("unknown session"),
            None
        );
        assert_eq!(launch_count(&launches), 1);

        // Mutation paths always probe, and their result feeds later display reads.
        assert_eq!(adapter.session_process_id(live).expect("fresh"), Some(42));
        assert_eq!(launch_count(&launches), 2);
        adapter.agents_recent().expect("recent after fresh");
        assert_eq!(launch_count(&launches), 2);

        // Another Home never shares the list.
        let other = ClaudeAdapter::new(&executable, root.path().join("other")).expect("adapter");
        other.agents_recent().expect("other home");
        assert_eq!(launch_count(&launches), 3);

        // Failures are not remembered: each display read retries.
        let broken_home = root.path().join("broken");
        let broken = ClaudeAdapter::new(&executable, &broken_home).expect("adapter");
        fs::write(&output, "not json").expect("malformed agents");
        assert!(broken.agents_recent().is_err());
        assert!(broken.agents_recent().is_err());
        assert_eq!(launch_count(&launches), 5);
    }

    #[test]
    fn recent_agents_expire_and_keep_the_newest_list() {
        let slot = RecentAgents::default();
        let agent = |pid| ClaudeAgent {
            session_id: Uuid::new_v4(),
            process_id: pid,
            working_directory: PathBuf::from("/"),
            kind: ClaudeAgentKind::Interactive,
        };
        let now = Instant::now();
        let expired = now
            .checked_sub(RECENT_AGENTS_TTL + Duration::from_millis(1))
            .expect("monotonic clock past the TTL");
        slot.remember(expired, &[agent(1)]);
        assert!(slot.fresh().is_none());
        slot.remember(now, &[agent(2)]);
        assert_eq!(slot.fresh().expect("fresh")[0].process_id, 2);
        // A slower probe that started earlier never replaces a newer list.
        slot.remember(expired, &[agent(3)]);
        assert_eq!(slot.fresh().expect("fresh")[0].process_id, 2);
    }

    #[cfg(unix)]
    fn launch_count(launches: &Path) -> usize {
        fs::read_to_string(launches)
            .unwrap_or_default()
            .lines()
            .count()
    }

    #[cfg(unix)]
    #[test]
    fn probe_agents_cached_tracks_sessions_directory_entries_and_links() {
        use std::os::unix::fs::symlink;

        let root = tempdir().expect("temporary directory");
        let (executable, launches, _) = counting_claude_fixture(root.path());
        let home = root.path().join("home");
        let adapter = ClaudeAdapter::new(&executable, &home).expect("adapter");
        let cache = Mutex::new(ClaudeSessionDiscoveryCache::default());
        let ttl = Duration::from_secs(60);

        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("first")
                .is_empty()
        );
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("cached")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 1);

        // Creating sessions/ with only a non-json key file triggers one reprobe, then caches again.
        let sessions = home.join("sessions");
        fs::create_dir(&sessions).expect("sessions dir");
        fs::write(sessions.join("123.key"), "{}").expect("key file");
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("reprobe")
                .is_empty()
        );
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("cached key only")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 2);

        // Any *.json entry, subdirectory, or symlink in sessions/ disables caching conservatively.
        let session_json = sessions.join("123.json");
        fs::write(&session_json, "{}").expect("session json");
        for _ in 0..2 {
            assert!(
                adapter
                    .probe_agents_cached_with_ttl(&cache, 1, ttl)
                    .expect("json reprobes")
                    .is_empty()
            );
        }
        assert_eq!(launch_count(&launches), 4);
        fs::remove_file(&session_json).expect("remove json");

        let subdir = sessions.join("nested");
        fs::create_dir(&subdir).expect("nested dir");
        for _ in 0..2 {
            assert!(
                adapter
                    .probe_agents_cached_with_ttl(&cache, 1, ttl)
                    .expect("subdir reprobes")
                    .is_empty()
            );
        }
        assert_eq!(launch_count(&launches), 6);
        fs::remove_dir(&subdir).expect("remove nested");

        let outside = root.path().join("outside");
        fs::write(&outside, "x").expect("outside");
        let link = sessions.join("link");
        symlink(&outside, &link).expect("symlink");
        for _ in 0..2 {
            assert!(
                adapter
                    .probe_agents_cached_with_ttl(&cache, 1, ttl)
                    .expect("link reprobes")
                    .is_empty()
            );
        }
        assert_eq!(launch_count(&launches), 8);
        fs::remove_file(&link).expect("remove link");

        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("restored empty")
                .is_empty()
        );
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("cached again")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 9);
    }

    #[cfg(unix)]
    #[test]
    fn probe_agents_cached_reprobes_on_epoch_executable_ttl_error_and_active() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempdir().expect("temporary directory");
        let (executable, launches, output) = counting_claude_fixture(root.path());
        let adapter = ClaudeAdapter::new(&executable, root.path().join("home")).expect("adapter");
        let cache = Mutex::new(ClaudeSessionDiscoveryCache::default());
        let ttl = Duration::from_secs(60);

        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 1, ttl)
                .expect("warm")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 1);
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 2, ttl)
                .expect("epoch change")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 2);
        cache.lock().expect("cache").clear_empty_agents();
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 2, ttl)
                .expect("explicit clear")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 3);

        // Replacing the CLI executable invalidates the empty snapshot.
        let mut updated = fs::read_to_string(&executable).expect("script");
        updated.push_str("# updated\n");
        fs::write(&executable, updated).expect("updated script");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).expect("executable");
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 2, ttl)
                .expect("executable change")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 4);

        // Fallback TTL expiration forces a reprobe even when unchanged.
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 2, Duration::ZERO)
                .expect("ttl expired")
                .is_empty()
        );
        assert_eq!(launch_count(&launches), 5);

        // Errors and non-empty responses are never cached.
        fs::write(&output, "{").expect("malformed json");
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 3, ttl)
                .is_err()
        );
        assert!(
            adapter
                .probe_agents_cached_with_ttl(&cache, 3, ttl)
                .is_err()
        );
        assert_eq!(launch_count(&launches), 7);

        fs::write(
            &output,
            json!([{"sessionId": Uuid::new_v4(), "pid": 42, "cwd": root.path(), "kind": "interactive"}])
                .to_string(),
        )
        .expect("active json");
        for _ in 0..2 {
            assert_eq!(
                adapter
                    .probe_agents_cached_with_ttl(&cache, 3, ttl)
                    .expect("active")
                    .len(),
                1
            );
        }
        assert_eq!(launch_count(&launches), 9);
    }

    async fn accepted_failure_hook(
        home: &Path,
        working_directory: &Path,
        processes: &FakePlatform,
    ) -> (
        ClaudeHookRegistry,
        ClaudeHookEvent,
        ProcessIdentity,
        Uuid,
        Uuid,
    ) {
        let parent = ProcessIdentity {
            process_id: 100,
            started_at: 10,
        };
        let hook = ProcessIdentity {
            process_id: 101,
            started_at: 11,
        };
        processes.add_process(parent);
        processes.add_process(hook);
        processes.set_parent(hook, parent);
        let session_id = Uuid::new_v4();
        let failure_id = Uuid::new_v4();
        let failure = ClaudeHookEvent {
            event: ClaudeHookEventName::StopFailure,
            event_id: failure_id,
            session_id,
            claude_process: parent,
            hook_process: hook,
            home: home.to_path_buf(),
            working_directory: working_directory.to_path_buf(),
            automatic_message_id: None,
        };
        let mut registry = ClaudeHookRegistry::new(home).expect("registry");
        assert_eq!(
            registry
                .event(&failure, processes)
                .await
                .expect("failure event"),
            ClaudeHookResult::Accepted
        );
        (registry, failure, hook, session_id, failure_id)
    }

    #[tokio::test]
    async fn automation_observation_requires_authenticated_lifecycle_and_original_process() {
        let directory = tempdir().unwrap();
        let parent = ProcessIdentity {
            process_id: 100,
            started_at: 10,
        };
        let hook = ProcessIdentity {
            process_id: 101,
            started_at: 11,
        };
        let processes = FakePlatform::new();
        processes.add_process(parent);
        processes.add_process(hook);
        processes.set_parent(hook, parent);
        let mut registry = ClaudeHookRegistry::new(directory.path()).unwrap();
        let mut event = ClaudeHookEvent {
            event: ClaudeHookEventName::Stop,
            event_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            claude_process: parent,
            hook_process: hook,
            home: directory.path().into(),
            working_directory: directory.path().into(),
            automatic_message_id: None,
        };
        assert!(
            registry
                .observation(event.session_id, &processes)
                .await
                .is_err()
        );
        registry.event(&event, &processes).await.unwrap();
        assert_eq!(
            registry
                .observation(event.session_id, &processes)
                .await
                .unwrap()
                .status,
            ClaudeSessionStatus::Completed
        );
        event.event = ClaudeHookEventName::UserPromptSubmit;
        event.event_id = Uuid::new_v4();
        registry.event(&event, &processes).await.unwrap();
        assert_ne!(
            registry
                .observation(event.session_id, &processes)
                .await
                .unwrap()
                .status,
            ClaudeSessionStatus::Completed
        );
        processes.add_process(ProcessIdentity {
            started_at: 12,
            ..parent
        });
        assert!(
            registry
                .observation(event.session_id, &processes)
                .await
                .is_err()
        );
    }

    #[test]
    fn history_retains_visible_messages_before_four_megabytes_of_internal_records() {
        let directory = tempdir().expect("temp");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("{native}.jsonl"));
        let id = ToolSessionId::parse(format!("claude:012345abcdef:{native}")).expect("id");
        let mut records = vec![json!({"type":"system","sessionId":native,"cwd":directory.path()})];
        let visible = |text: &str| json!({"type":"assistant","sessionId":native,"message":{"content":[{"type":"text","text":text}]}});
        records.push(visible("较早的有效回答"));
        for _ in 0..10 {
            records.push(json!({"type":"internal_padding","data":"x".repeat(512 * 1024)}));
        }
        records.push(visible("最新回答🙂"));
        let mut source = String::new();
        for record in records {
            source.push_str(&record.to_string());
            source.push('\n');
        }
        fs::write(&path, source).expect("fixture");
        let read = parse_session(&path, "012345abcdef", Some(&id), 16 * 1024 * 1024).expect("read");
        let history = read.history.expect("history");
        assert!(!history.truncated);
        assert_eq!(history.messages.len(), 2);
        assert_eq!(history.messages[0].text, "较早的有效回答");
        assert_eq!(history.messages[1].text, "最新回答🙂");
    }

    #[test]
    fn discovers_claude_jsonl_with_namespaced_identity() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        let project = home.join("projects/test-project");
        fs::create_dir_all(&project).expect("project");
        let id = Uuid::new_v4();
        fs::write(
            project.join(format!("{id}.jsonl")),
            format!(
                "{}\n",
                json!({"sessionId": id, "cwd": directory.path(), "timestamp": "2026-09-16T00:00:00Z", "type": "user", "message": {"content": "hello\nClaude"}})
            ),
        )
        .expect("fixture");
        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");
        let sessions = adapter.discover_sessions().expect("sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].native_id, id);
        assert_eq!(sessions[0].last_user_preview, "hello Claude");
        assert!(sessions[0].id.as_str().starts_with("claude:"));
    }

    #[test]
    fn native_history_page_is_bound_to_the_requested_rollout() {
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        let folder = home.join("projects/test");
        fs::create_dir_all(&folder).unwrap();
        let native = Uuid::new_v4();
        let path = folder.join(format!("{native}.jsonl"));
        let mut data = String::new();

        for i in 0..120 {
            let record = json!({"type":"user","sessionId":native,"cwd":root.path(),"message":{"content":format!("message{i}")}});
            writeln!(&mut data, "{record}").unwrap();
        }
        fs::write(path, data).unwrap();
        let adapter = ClaudeAdapter::new(placeholder(root.path()), &home).unwrap();
        let id = ToolSessionId::parse(format!("claude:{}:{native}", home_digest(adapter.home())))
            .unwrap();
        let first = adapter.read_history_page(&id, None).unwrap();
        assert_eq!(first.history.messages.len(), 50);
        let older = adapter
            .read_history_page(&id, first.next_cursor.as_deref())
            .unwrap();
        assert_eq!(older.history.messages.len(), 50);
        assert!(
            older.history.messages.iter().all(|m| !first
                .history
                .messages
                .iter()
                .any(|n| n.id == m.id))
        );
        assert!(matches!(
            adapter.read_history_page(&id, Some("message-other")),
            Err(crate::HistoryPageError::StaleCursor)
        ));
    }

    #[test]
    fn active_discovery_never_opens_unrelated_history() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        let project = home.join("projects/test-project");
        fs::create_dir_all(&project).expect("project");
        let active = Uuid::new_v4();
        let stale = Uuid::new_v4();
        let record = |id: Uuid| {
            format!(
                "{}\n",
                json!({"sessionId": id, "cwd": directory.path(), "timestamp": "2026-09-16T00:00:00Z", "type": "user", "message": {"content": "hello Claude"}})
            )
        };
        fs::write(project.join(format!("{active}.jsonl")), record(active)).expect("active session");
        // Unrelated history a full scan would reject: one native identity in two files.
        fs::write(project.join(format!("{stale}.jsonl")), record(stale)).expect("stale session");
        fs::write(
            project.join(format!("{}.jsonl", Uuid::new_v4())),
            "corrupt\n",
        )
        .expect("corrupt neighbor");

        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");
        let targeted = adapter
            .discover_active_sessions(&HashSet::from([active]))
            .expect("targeted discovery");
        assert_eq!(targeted.len(), 1);
        assert_eq!(targeted[0].native_id, active);
        assert_eq!(targeted[0].last_user_preview, "hello Claude");
        assert!(
            adapter
                .discover_active_sessions(&HashSet::new())
                .expect("no active agent reads no history")
                .is_empty()
        );
    }

    #[test]
    fn empty_candidates_never_include_malformed_conflicting_or_existing_transcripts() {
        let directory = tempdir().unwrap();
        let adapter =
            ClaudeAdapter::new(placeholder(directory.path()), directory.path().join("home"))
                .unwrap();
        let missing = Uuid::new_v4();
        let broken = Uuid::new_v4();
        let conflict = Uuid::new_v4();
        let active = HashSet::from([missing, broken, conflict]);
        let project = adapter.home().join("projects/work");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join(format!("{broken}.jsonl")), "broken\n").unwrap();
        fs::write(
            project.join(format!("{conflict}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"user","sessionId":Uuid::new_v4(),"cwd":project})
            ),
        )
        .unwrap();
        let mut cache = ClaudeSessionDiscoveryCache::default();
        assert!(
            adapter
                .discover_active_sessions_cached(&active, &mut cache)
                .unwrap()
                .is_empty()
        );
        assert_eq!(cache.unrecorded_ids(&active), HashSet::from([missing]));
        fs::write(project.join(format!("{missing}.jsonl")), "").unwrap();
        assert!(
            adapter
                .discover_active_sessions_cached(&active, &mut cache)
                .unwrap()
                .is_empty()
        );
        assert!(cache.unrecorded_ids(&active).is_empty());
    }

    #[test]
    fn cached_active_discovery_rejects_duplicate_active_identity() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        let active = Uuid::new_v4();
        let record = format!(
            "{}\n",
            json!({"sessionId": active, "cwd": directory.path(), "timestamp": "2026-10-13T00:00:00Z", "type": "user", "message": {"content": "hello"}})
        );
        for project in ["first", "second"] {
            let project = home.join("projects").join(project);
            fs::create_dir_all(&project).expect("project");
            fs::write(project.join(format!("{active}.jsonl")), &record).expect("session");
        }
        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");

        assert!(matches!(
            adapter.discover_active_sessions_cached(
                &HashSet::from([active]),
                &mut ClaudeSessionDiscoveryCache::default()
            ),
            Err(ClaudeError::AmbiguousSession)
        ));
    }

    #[test]
    fn cached_active_discovery_reuses_index_and_only_reparses_changed_transcripts() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        let project = home.join("projects/test-project");
        fs::create_dir_all(&project).expect("project");
        let active_id = Uuid::new_v4();
        let active_path = project.join(format!("{active_id}.jsonl"));
        fs::write(
            &active_path,
            format!(
                "{}\n",
                json!({"sessionId":active_id,"cwd":directory.path(),"timestamp":"2026-10-13T01:00:00Z","type":"user","message":{"content":"first"}})
            ),
        )
        .expect("active session");
        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");
        let mut cache = ClaudeSessionDiscoveryCache::default();
        let active = HashSet::from([active_id]);

        let first = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("first discovery");
        assert_eq!(first[0].last_user_preview, "first");
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 1));
        let unchanged = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("cached discovery");
        assert_eq!(unchanged, first);
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 1));

        let mut file = OpenOptions::new()
            .append(true)
            .open(&active_path)
            .expect("append session");
        writeln!(
            file,
            "{}",
            json!({"sessionId":active_id,"cwd":directory.path(),"timestamp":"2026-10-13T01:00:01Z","type":"user","message":{"content":"changed"}})
        )
        .expect("append record");
        let changed = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("changed discovery");
        assert_eq!(changed[0].last_user_preview, "changed");
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 2));

        fs::write(
            project.join(format!("{}.jsonl", Uuid::new_v4())),
            "corrupt\n",
        )
        .expect("unrelated history");
        let rebuilt = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("directory change rebuilds index");
        assert_eq!(rebuilt, changed);
        assert_eq!((cache.index_rebuilds, cache.file_parses), (2, 2));

        let second_id = Uuid::new_v4();
        fs::write(
            project.join(format!("{second_id}.jsonl")),
            format!(
                "{}\n",
                json!({"sessionId":second_id,"cwd":directory.path(),"timestamp":"2026-10-13T01:01:00Z","type":"user","message":{"content":"second"}})
            ),
        )
        .expect("second active session");
        let expanded = adapter
            .discover_active_sessions_cached(&HashSet::from([active_id, second_id]), &mut cache)
            .expect("new active identity rebuilds the index");
        assert_eq!(expanded.len(), 2);
        assert!(
            expanded
                .iter()
                .any(|session| session.native_id == second_id)
        );
        assert_eq!((cache.index_rebuilds, cache.file_parses), (3, 3));
    }

    #[test]
    fn active_discovery_lists_a_session_whose_tail_is_one_oversized_record() {
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("claude-home");
        let project = home.join("projects/test-project");
        fs::create_dir_all(&project).expect("project");
        let adapter = ClaudeAdapter::new(placeholder(directory.path()), &home).expect("adapter");
        // Claude starts a file with records that carry no directory; a screenshot result is one
        // large line followed by small bookkeeping records.
        for size in [300 * 1024, 3 * 1024 * 1024] {
            let id = Uuid::new_v4();
            let path = project.join(format!("{id}.jsonl"));
            let user = json!({"sessionId": id, "cwd": directory.path(), "timestamp": "2026-12-25T00:00:00Z", "type": "user", "message": {"content": "x".repeat(size)}});
            let write = |session: Uuid| {
                fs::write(
                    &path,
                    format!(
                        "{}\n{user}\n{}\n",
                        json!({"type": "mode", "sessionId": id}),
                        json!({"type": "last-prompt", "sessionId": session}),
                    ),
                )
                .expect("session");
            };
            let active = HashSet::from([id]);
            write(id);
            let cached = adapter
                .discover_active_sessions_cached(
                    &active,
                    &mut ClaudeSessionDiscoveryCache::default(),
                )
                .expect("cached discovery");
            assert_eq!(cached.len(), 1, "{size}");
            assert_eq!(cached[0].working_directory, directory.path());
            assert_eq!(
                adapter
                    .discover_active_sessions(&active)
                    .expect("discovery"),
                cached
            );
            // A wider read never makes a foreign record acceptable.
            write(Uuid::new_v4());
            assert!(
                adapter
                    .discover_active_sessions(&active)
                    .expect("foreign record")
                    .is_empty()
            );
        }
    }

    #[test]
    fn cached_active_discovery_does_not_walk_history_for_an_empty_active_set() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        fs::create_dir_all(home.join("projects")).expect("projects");
        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");
        let mut cache = ClaudeSessionDiscoveryCache::default();
        assert!(
            adapter
                .discover_active_sessions_cached(&HashSet::new(), &mut cache)
                .expect("empty discovery")
                .is_empty()
        );
        assert_eq!((cache.index_rebuilds, cache.file_parses), (0, 0));
    }

    #[test]
    fn keeps_created_order_when_an_older_session_receives_new_messages() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let home = directory.path().join("claude-home");
        let project = home.join("projects/test-project");
        fs::create_dir_all(&project).expect("project");
        let older = Uuid::new_v4();
        let newer = Uuid::new_v4();
        let write_session = |id: Uuid, created: &str, updated: &str| {
            fs::write(
                project.join(format!("{id}.jsonl")),
                format!(
                    "{}\n{}\n",
                    json!({"sessionId": id, "cwd": directory.path(), "timestamp": created, "type": "user", "message": {"content": "hello"}}),
                    json!({"sessionId": id, "cwd": directory.path(), "timestamp": updated, "type": "user", "message": {"content": "follow-up"}}),
                ),
            )
            .expect("session");
        };
        write_session(older, "2026-09-16T10:00:00Z", "2026-09-16T10:00:01Z");
        write_session(newer, "2026-09-16T11:00:00Z", "2026-09-16T11:00:01Z");
        let adapter = ClaudeAdapter::new(executable, &home).expect("adapter");
        let first = adapter.discover_sessions().expect("initial discovery");
        assert_eq!(
            first
                .iter()
                .map(|session| session.native_id)
                .collect::<Vec<_>>(),
            vec![newer, older]
        );
        fs::OpenOptions::new()
            .append(true)
            .open(project.join(format!("{older}.jsonl")))
            .expect("older session")
            .write_all(format!("{}\n", json!({"sessionId": older, "cwd": directory.path(), "timestamp": "2026-09-16T12:00:00Z", "type": "user", "message": {"content": "new question"}})).as_bytes())
            .expect("append message");
        let second = adapter.discover_sessions().expect("updated discovery");
        assert_eq!(
            second
                .iter()
                .map(|session| session.native_id)
                .collect::<Vec<_>>(),
            vec![newer, older]
        );
        assert_eq!(
            second[1].updated_at.as_deref(),
            Some("2026-09-16T12:00:00Z")
        );
    }

    #[test]
    fn launch_settings_mirror_global_hooks_with_scope_marker() {
        let root = tempfile::tempdir().unwrap();
        let command = ClaudeHookInstaller::command(Path::new("/opt/vibe keeper")).unwrap();
        let global = root.path().join("home");
        ClaudeHookInstaller::new(&global)
            .configure(true, &command)
            .unwrap();
        let global: Value =
            serde_json::from_slice(&fs::read(global.join("settings.json")).unwrap()).unwrap();
        let launch = claude_launch_settings(&command).unwrap();
        assert_eq!(
            launch["env"][CLAUDE_LAUNCH_HOOK_SCOPE_ENV],
            CLAUDE_LAUNCH_HOOK_SCOPE
        );
        assert_eq!(launch.as_object().unwrap().len(), 2, "only env and hooks");
        for event in HOOK_EVENTS {
            let mut expected = global["hooks"][event.as_str()][0].clone();
            let command = expected["hooks"][0]["command"].as_str().unwrap().to_owned();
            expected["hooks"][0]["command"] = json!(format!("{command} --hook-source launch"));
            assert_eq!(launch["hooks"][event.as_str()][0], expected, "{event:?}");
        }
        assert!(claude_launch_settings("echo unrelated").is_err());

        let path = root.path().join("launch").join("settings.json");
        write_claude_launch_settings(&path, &command).unwrap();
        let first = fs::metadata(&path).unwrap().modified().unwrap();
        write_claude_launch_settings(&path, &command).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            first,
            "unchanged"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored, launch);
    }

    #[test]
    fn settings_hook_steps_aside_only_inside_injected_claude() {
        let settings = [
            "event".to_owned(),
            "--integration-id".to_owned(),
            "vibe-keeper".to_owned(),
        ];
        let mut launch = settings.to_vec();
        launch.extend(["--hook-source".to_owned(), "launch".to_owned()]);
        assert!(claude_settings_hook_is_shadowed(&settings, Some("launch")));
        assert!(!claude_settings_hook_is_shadowed(&settings, None));
        assert!(!claude_settings_hook_is_shadowed(&settings, Some("other")));
        assert!(!claude_settings_hook_is_shadowed(&launch, Some("launch")));
        assert!(!claude_settings_hook_is_shadowed(&launch, None));
    }

    #[test]
    fn hook_endpoint_is_encoded_before_shell_transport() {
        let endpoint = r"\\.\pipe\vibe-keeper-service-v1";
        let command =
            ClaudeHookInstaller::command_with_endpoint(Path::new("vibe-keeper"), endpoint).unwrap();
        let (_, encoded) = command
            .split_once(" --service-endpoint-hex ")
            .expect("shell-safe endpoint flag");
        assert!(encoded.bytes().all(|byte| byte.is_ascii_hexdigit()));
        let decoded = (0..encoded.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&encoded[index..index + 2], 16).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(decoded, endpoint.as_bytes());
    }

    /// ADR0506: the idle heartbeat is gone and the CLI no longer waits at Stop, but the installed
    /// Stop entry keeps its async contract so existing `settings.json` files are not rewritten.
    #[test]
    fn installer_requires_bounded_async_stop_without_legacy_rewake_fields() {
        let root = tempfile::tempdir().unwrap();
        let installer = ClaudeHookInstaller::new(root.path());
        let command = "vibe-keeper claude-hook event --integration-id vibe-keeper";
        installer.configure(true, command).unwrap();
        let path = root.path().join("settings.json");
        let configured: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            configured["hooks"]["Stop"][0]["hooks"][0]["timeout"],
            172_810
        );
        assert_eq!(
            configured["hooks"]["Stop"][0]["hooks"][0]["asyncRewake"],
            true
        );
        for (field, value) in [
            ("timeout", json!(3)),
            ("asyncRewake", json!(false)),
            ("rewakeMessage", json!("")),
        ] {
            let mut invalid = configured.clone();
            invalid["hooks"]["Stop"][0]["hooks"][0][field] = value;
            std::fs::write(&path, invalid.to_string()).unwrap();
            assert_eq!(
                installer.configuration().unwrap(),
                ClaudeHookConfiguration::Outdated
            );
            installer.configure(true, command).unwrap();
            assert_eq!(
                installer.configuration().unwrap(),
                ClaudeHookConfiguration::Configured
            );
        }
    }

    #[test]
    fn slow_hook_identity_budgets_upgrade_existing_managed_hooks() {
        let root = tempfile::tempdir().unwrap();
        let installer = ClaudeHookInstaller::new(root.path());
        installer
            .configure(
                true,
                "vibe-keeper claude-hook event --integration-id vibe-keeper",
            )
            .unwrap();
        let path = root.path().join("settings.json");
        let configured: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        for (event, current, previous) in [
            ("PostToolUse", 10, 3),
            ("StopFailure", 40, 35),
            ("Stop", 172_810, 172_805),
        ] {
            assert_eq!(
                configured["hooks"][event][0]["hooks"][0]["timeout"],
                current
            );
            let mut old = configured.clone();
            old["hooks"][event][0]["hooks"][0]["timeout"] = json!(previous);
            fs::write(&path, old.to_string()).unwrap();
            assert_eq!(
                installer.configuration().unwrap(),
                ClaudeHookConfiguration::Outdated
            );
        }
    }

    #[test]
    fn session_start_budget_is_upgraded_before_starting_a_bridge() {
        let root = tempfile::tempdir().unwrap();
        let installer = ClaudeHookInstaller::new(root.path());
        installer
            .configure(
                true,
                "vibe-keeper claude-hook event --integration-id vibe-keeper",
            )
            .unwrap();
        let path = root.path().join("settings.json");
        let configured: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            configured["hooks"]["SessionStart"][0]["hooks"][0]["timeout"],
            20
        );
        for old_timeout in [3, 8] {
            let mut old_start = configured.clone();
            old_start["hooks"]["SessionStart"][0]["hooks"][0]["timeout"] = json!(old_timeout);
            fs::write(&path, old_start.to_string()).unwrap();
            assert_eq!(
                installer.configuration().unwrap(),
                ClaudeHookConfiguration::Outdated
            );
        }
    }

    #[test]
    fn hook_configuration_distinguishes_missing_old_disabled_and_configured_without_writes() {
        let root = tempfile::tempdir().unwrap();
        let installer = ClaudeHookInstaller::new(root.path());
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Missing
        );
        installer
            .configure(
                true,
                "vibe-keeper claude-hook event --integration-id vibe-keeper",
            )
            .unwrap();
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Configured
        );
        let path = root.path().join("settings.json");
        let configured_json = fs::read_to_string(&path).unwrap();
        let configured: Value = serde_json::from_str(&configured_json).unwrap();
        let failure_hook = &configured["hooks"]["StopFailure"][0]["hooks"][0];
        assert_eq!(failure_hook["asyncRewake"], true);
        assert_eq!(failure_hook["timeout"], 40);
        assert!(failure_hook.get("rewakeMessage").is_none());
        let mut duplicate = configured.clone();
        duplicate["hooks"]["StopFailure"][0]["hooks"]
            .as_array_mut()
            .unwrap()
            .push(failure_hook.clone());
        fs::write(&path, duplicate.to_string()).unwrap();
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Outdated
        );
        for (field, value) in [
            ("asyncRewake", json!(false)),
            ("timeout", json!(3)),
            ("rewakeMessage", json!("")),
            ("rewakeSummary", json!("old")),
        ] {
            let mut old = configured.clone();
            old["hooks"]["StopFailure"][0]["hooks"][0][field] = value;
            fs::write(&path, old.to_string()).unwrap();
            assert_eq!(
                installer.configuration().unwrap(),
                ClaudeHookConfiguration::Outdated
            );
        }
        let mut invalid_rewake_contract = configured.clone();
        invalid_rewake_contract["hooks"]["StopFailure"][0]["hooks"][0]["asyncRewake"] = json!(true);
        invalid_rewake_contract["hooks"]["StopFailure"][0]["hooks"][0]["rewakeMessage"] = json!("");
        fs::write(
            &path,
            serde_json::to_vec_pretty(&invalid_rewake_contract).unwrap(),
        )
        .unwrap();
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Outdated
        );
        installer
            .configure(
                true,
                "vibe-keeper claude-hook event --integration-id vibe-keeper",
            )
            .unwrap();
        let configured_json = fs::read_to_string(&path).unwrap();
        let repaired: Value = serde_json::from_str(&configured_json).unwrap();
        assert_eq!(
            repaired["hooks"]["StopFailure"][0]["hooks"][0]["asyncRewake"],
            true
        );
        assert!(
            repaired["hooks"]["StopFailure"][0]["hooks"][0]
                .get("rewakeMessage")
                .is_none()
        );
        fs::write(
            &path,
            configured_json.replace(" --interaction-version 2", ""),
        )
        .unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Outdated
        );
        assert_eq!(before, fs::read(&path).unwrap());
        fs::write(&path, r#"{"disableAllHooks":true}"#).unwrap();
        assert_eq!(
            installer.configuration().unwrap(),
            ClaudeHookConfiguration::Disabled
        );
        fs::write(&path, "invalid").unwrap();
        assert!(installer.configuration().is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "invalid");
    }

    #[test]
    fn hook_reference_check_matches_only_the_exact_managed_executable() {
        let root = tempfile::tempdir().unwrap();
        let installer = ClaudeHookInstaller::new(root.path());
        let executable = root.path().join("staged helper");
        let other = root.path().join("staged helper-old");
        let command = ClaudeHookInstaller::command_with_endpoint(&executable, "endpoint").unwrap();
        installer.configure(true, &command).unwrap();

        assert!(installer.references_executable(&executable).unwrap());
        assert!(!installer.references_executable(&other).unwrap());

        fs::write(root.path().join("settings.json"), "invalid").unwrap();
        assert!(installer.references_executable(&executable).is_err());
    }

    #[test]
    fn hook_install_preserves_unrelated_entries_and_removes_only_vibe() {
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("claude-home");
        fs::create_dir_all(&home).expect("home");
        fs::write(
            home.join("settings.json"),
            serde_json::to_vec_pretty(&json!({
                "theme": "dark",
                "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "custom-hook"}]}]}
            }))
            .expect("json"),
        )
        .expect("settings");
        let installer = ClaudeHookInstaller::new(&home);
        let command = "/opt/vibe/claude-hook --integration-id vibe-keeper";
        installer.configure(true, command).expect("enable");
        let enabled: Value =
            serde_json::from_slice(&fs::read(home.join("settings.json")).expect("read"))
                .expect("parse");
        assert_eq!(enabled["theme"], "dark");
        assert!(enabled.to_string().contains("custom-hook"));
        assert!(enabled.to_string().contains(HOOK_MARKER));
        installer.configure(false, command).expect("disable");
        let disabled = fs::read_to_string(home.join("settings.json")).expect("read disabled");
        assert!(disabled.contains("custom-hook"));
        assert!(!disabled.contains(HOOK_MARKER));
    }

    #[tokio::test]
    async fn hook_identity_replay_and_mailbox_are_safe() {
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("claude-home");
        fs::create_dir(&home).expect("home");
        let processes = FakePlatform::new();
        let (mut registry, failure, hook, session_id, failure_id) =
            accepted_failure_hook(&home, directory.path(), &processes).await;
        registry
            .send_readiness(session_id, &processes)
            .await
            .expect("ready for exact session");
        assert!(
            registry
                .send_readiness(Uuid::new_v4(), &processes)
                .await
                .is_err()
        );
        let other = ClaudeHookRegistry::new(&home).expect("other registry");
        assert!(other.send_readiness(session_id, &processes).await.is_err());
        processes.add_process(ProcessIdentity {
            started_at: hook.started_at + 1,
            ..hook
        });
        assert_eq!(
            registry.send_readiness(session_id, &processes).await,
            Err(ClaudeError::IdentityMismatch)
        );
        processes.add_process(hook);
        assert_eq!(
            registry
                .enqueue_failure(
                    session_id,
                    Uuid::new_v4(),
                    "stale-guard",
                    "must not send",
                    &processes,
                )
                .await,
            Err(ClaudeError::IdentityMismatch)
        );
        registry
            .enqueue_failure(
                session_id,
                failure_id,
                "mobile-1",
                "continue safely",
                &processes,
            )
            .await
            .expect("enqueue exact failure");
        assert_eq!(
            registry
                .poll(session_id, failure_id, hook, &processes)
                .await
                .expect("claim"),
            ("mobile-1".to_owned(), "continue safely".to_owned())
        );
        assert_eq!(
            registry
                .poll(session_id, failure_id, hook, &processes)
                .await
                .expect("same hook replay"),
            ("mobile-1".to_owned(), "continue safely".to_owned())
        );
        let prompt = ClaudeHookEvent {
            event: ClaudeHookEventName::UserPromptSubmit,
            event_id: Uuid::new_v4(),
            automatic_message_id: Some("mobile-1".to_owned()),
            ..failure
        };
        assert_eq!(
            registry.event(&prompt, &processes).await.expect("prompt"),
            ClaudeHookResult::Accepted
        );
        assert_eq!(
            registry
                .event(&prompt, &processes)
                .await
                .expect("event replay"),
            ClaudeHookResult::Accepted
        );
        assert!(
            registry
                .send_readiness(session_id, &processes)
                .await
                .is_err()
        );
    }

    #[test]
    fn installed_claude_uses_temporary_config_for_read_only_probes_when_available() {
        let Some(executable) = executable_on_path("claude") else {
            return;
        };
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("isolated-claude-home");
        let adapter = ClaudeAdapter::new(executable, &home).expect("real adapter");
        assert!(!adapter.version().expect("version").is_empty());
        let _agents = adapter.agents().expect("read-only agents");
    }

    #[test]
    fn rejects_linked_claude_home() {
        let directory = tempdir().expect("temporary directory");
        let executable = placeholder(directory.path());
        let real_home = directory.path().join("real-home");
        let linked_home = directory.path().join("linked-home");
        fs::create_dir(&real_home).expect("real home");
        create_directory_link(&real_home, &linked_home);
        assert_eq!(
            ClaudeAdapter::new(executable, linked_home).expect_err("reject linked home"),
            ClaudeError::UnsafePath
        );
    }

    fn placeholder(directory: &Path) -> PathBuf {
        let executable = directory.join("claude-placeholder");
        fs::write(&executable, b"placeholder").expect("placeholder");
        executable
    }

    fn executable_on_path(name: &str) -> Option<PathBuf> {
        env::var_os("PATH").and_then(|path| {
            env::split_paths(&path).find_map(|directory| executable_in_directory(&directory, name))
        })
    }

    #[cfg(unix)]
    fn executable_in_directory(directory: &Path, name: &str) -> Option<PathBuf> {
        directory.join(name).is_file().then(|| directory.join(name))
    }

    #[cfg(target_os = "windows")]
    fn executable_in_directory(directory: &Path, name: &str) -> Option<PathBuf> {
        [".exe", ".cmd", ".bat", ".com"]
            .into_iter()
            .map(|extension| directory.join(format!("{name}{extension}")))
            .find(|candidate| candidate.is_file())
    }

    #[cfg(unix)]
    fn create_directory_link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).expect("home symlink");
    }

    #[cfg(target_os = "windows")]
    fn create_directory_link(target: &Path, link: &Path) {
        let status = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .expect("create home junction");
        assert!(status.success(), "create home junction");
    }
}
