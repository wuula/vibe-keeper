use std::fmt::Write as _;
use std::{
    collections::{HashMap, HashSet},
    fs::{self},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Mutex, OnceLock,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;
use vibe_platform::{command_output_with_timeout, configure_background_command};
use vibe_protocol::ToolSessionId;

use crate::{
    active_files::{ActiveFileCache, ActiveFileCacheError, FileLookup, directory_stamp},
    is_unsafe_link,
};

mod identity;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RPC_LINE: u64 = 16 * 1024 * 1024;
const MAX_SESSION_FILE: u64 = 16 * 1024 * 1024;
const MAX_SESSION_LINE: u64 = 16 * 1024 * 1024;
/// Floor for an older continuation window so its full identity header is still validated.
const MIN_SEGMENT_BUDGET: u64 = 64 * 1024;
const MAX_DISCOVERY_ENTRIES: usize = 10_000;
const MAX_DISCOVERY_DEPTH: usize = 8;
const MAX_MESSAGE_BYTES: usize = 8 * 1024;
const MAX_PREVIEW_CHARACTERS: usize = 80;

/// Per-file body budgets plus any identity-header failures collected before allocation.
type SegmentBudgetPlan = (HashMap<PathBuf, u64>, HashMap<PathBuf, CodexError>);

#[derive(Debug, Clone)]
pub struct CodexAdapter {
    executable: PathBuf,
    home: PathBuf,
    timeout: Duration,
}

#[derive(Default)]
pub struct CodexSessionDiscoveryCache {
    files: ActiveFileCache<CodexSessionSummary>,
    recorded_ids: HashSet<Uuid>,
    #[cfg(test)]
    index_rebuilds: usize,
    #[cfg(test)]
    file_parses: usize,
}

impl CodexSessionDiscoveryCache {
    /// Active IDs without any rollout, including malformed or internal-agent records.
    #[must_use]
    pub fn unrecorded_ids(&self, active: &HashSet<Uuid>) -> HashSet<Uuid> {
        active.difference(&self.recorded_ids).copied().collect()
    }
}

impl CodexAdapter {
    /// Creates an adapter scoped to one explicit `CODEX_HOME`.
    ///
    /// # Errors
    ///
    /// Returns an error if the executable or home cannot be resolved to real paths, or if the home
    /// is a symbolic link.
    pub fn new(executable: impl AsRef<Path>, home: impl AsRef<Path>) -> Result<Self, CodexError> {
        let executable = executable
            .as_ref()
            .canonicalize()
            .map_err(|_| CodexError::ExecutableUnavailable)?;
        if !executable.is_file() {
            return Err(CodexError::ExecutableUnavailable);
        }
        let home = home.as_ref();
        if !home.exists() {
            fs::create_dir_all(home).map_err(|_| CodexError::HomeUnavailable)?;
        }
        let metadata = fs::symlink_metadata(home).map_err(|_| CodexError::HomeUnavailable)?;
        if is_unsafe_link(&metadata) || !metadata.is_dir() {
            return Err(CodexError::UnsafePath);
        }
        let home = home
            .canonicalize()
            .map_err(|_| CodexError::HomeUnavailable)?;
        Ok(Self {
            executable,
            home,
            timeout: DEFAULT_TIMEOUT,
        })
    }

    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    /// Checks the immutable home namespace before routing a session operation.
    #[must_use]
    pub fn owns_session(&self, id: &ToolSessionId) -> bool {
        id.as_str()
            .starts_with(&format!("codex:{}:", home_digest(&self.home)))
    }

    /// Resolves the native UUID only when the public session identity belongs to this exact home.
    ///
    /// This is suitable for read-only native status queries that do not need to reopen the JSONL
    /// transcript. Mutations must still perform their operation-specific live identity checks.
    ///
    /// # Errors
    /// Rejects another home namespace or a malformed native UUID.
    pub fn native_session_id(&self, id: &ToolSessionId) -> Result<Uuid, CodexError> {
        let prefix = format!("codex:{}:", home_digest(&self.home));
        id.as_str()
            .strip_prefix(&prefix)
            .and_then(|native| Uuid::parse_str(native).ok())
            .ok_or(CodexError::InvalidSession)
    }

    /// Probes the installed Codex CLI version for diagnostics without changing global environment.
    ///
    /// # Errors
    ///
    /// Returns an error for an unavailable process, malformed output, or failure exit.
    /// The version label does not determine native API compatibility.
    pub fn version(&self) -> Result<String, CodexError> {
        let mut command = Command::new(&self.executable);
        command.arg("--version").env("CODEX_HOME", &self.home);
        configure_background_command(&mut command);
        let output = command_output_with_timeout(&mut command, TOOL_PROBE_TIMEOUT)
            .map_err(|_| CodexError::ExecutableUnavailable)?;
        if !output.status.success() {
            return Err(CodexError::CliFailed);
        }
        let stdout = std::str::from_utf8(&output.stdout).map_err(|_| CodexError::InvalidVersion)?;
        parse_version(stdout)
    }

    /// Returns whether this Codex CLI accepts `--no-daemon`.
    ///
    /// Embedded terminals must not attach to a shared app-server daemon: the daemon is created
    /// without the terminal's originator override, so the native session would be recorded as an
    /// ordinary `codex-tui` session. The result is cached per executable because `--help` output is
    /// independent of the home directory.
    #[must_use]
    pub fn supports_no_daemon(&self) -> bool {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(cached) = cache.lock()
            && let Some(supported) = cached.get(&self.executable)
        {
            return *supported;
        }
        let mut command = Command::new(&self.executable);
        command.arg("--help").env("CODEX_HOME", &self.home);
        configure_background_command(&mut command);
        let supported = command_output_with_timeout(&mut command, TOOL_PROBE_TIMEOUT)
            .ok()
            .filter(|output| output.status.success())
            .is_some_and(|output| {
                String::from_utf8_lossy(&output.stdout).contains("--no-daemon")
                    || String::from_utf8_lossy(&output.stderr).contains("--no-daemon")
            });
        if let Ok(mut cached) = cache.lock() {
            cached.insert(self.executable.clone(), supported);
        }
        supported
    }

    /// Starts a read/queue observer over Codex's native app-server protocol.
    ///
    /// # Errors
    ///
    /// Returns an error when process startup, initialization, or `CODEX_HOME` verification fails.
    pub fn connect(&self) -> Result<AppServer, CodexError> {
        AppServer::start(self)
    }

    /// Discovers bounded, regular JSONL sessions below this adapter's isolated home.
    ///
    /// # Errors
    ///
    /// Returns an error for unsafe paths, oversized/corrupt records, ambiguous identities, or an
    /// excessive directory tree.
    pub fn discover_sessions(&self) -> Result<Vec<CodexSessionSummary>, CodexError> {
        self.discover_matching(DiscoveryScope::All)
    }

    /// Discovers sessions with a live writer lock, excluding native internal subagents.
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
    ) -> Result<Vec<CodexSessionSummary>, CodexError> {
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
        cache: &mut CodexSessionDiscoveryCache,
    ) -> Result<Vec<CodexSessionSummary>, CodexError> {
        let files = self.active_session_files(active, cache)?;
        let home_digest = home_digest(&self.home);
        let mut rollouts = Vec::with_capacity(files.len());
        for file in files {
            let identity = rollout_file_identity(&file).ok_or(CodexError::InvalidSession)?;
            let session = match cache.files.lookup(&file).map_err(codex_cache_error)? {
                FileLookup::Hit(Some(session)) => session,
                FileLookup::Hit(None) => continue,
                FileLookup::Miss(stamp) => {
                    #[cfg(test)]
                    {
                        cache.file_parses += 1;
                    }
                    match parse_session_file(&file, &home_digest, None) {
                        Ok(session) => {
                            cache
                                .files
                                .store(file.clone(), stamp, Some(session.clone()));
                            session
                        }
                        Err(CodexError::InvalidSession | CodexError::SessionTooLarge) => {
                            cache.files.store(file, stamp, None);
                            continue;
                        }
                        Err(CodexError::ReadState) => continue,
                        Err(error) => return Err(error),
                    }
                }
            };
            rollouts.push((identity, session));
        }
        let mut sessions = merge_session_rollouts(rollouts)?;
        sessions.retain(|session| !session.is_subagent);
        sessions.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        Ok(sessions)
    }

    /// Finds active IDs with no rollout using the bounded file index, without reading bodies.
    /// Corrupt or internal-agent rollouts still count as recorded; absence alone grants no action.
    ///
    /// # Errors
    /// Returns an error for unsafe paths or an excessive directory tree.
    pub fn unrecorded_active_session_ids(
        &self,
        active: &HashSet<Uuid>,
    ) -> Result<HashSet<Uuid>, CodexError> {
        let mut cache = CodexSessionDiscoveryCache::default();
        self.active_session_files(active, &mut cache)?;
        Ok(cache.unrecorded_ids(active))
    }

    fn active_session_files(
        &self,
        active: &HashSet<Uuid>,
        cache: &mut CodexSessionDiscoveryCache,
    ) -> Result<Vec<PathBuf>, CodexError> {
        if active.is_empty() {
            cache.files.set_empty();
            cache.recorded_ids.clear();
            return Ok(Vec::new());
        }
        let files = if let Some(files) = cache
            .files
            .files_if_fresh(active)
            .map_err(codex_cache_error)?
        {
            files
        } else {
            let sessions_root = self.home.join("sessions");
            if !sessions_root.exists() {
                cache.files.set_empty();
                cache.recorded_ids.clear();
                return Ok(Vec::new());
            }
            let root_metadata =
                fs::symlink_metadata(&sessions_root).map_err(|_| CodexError::ReadState)?;
            if is_unsafe_link(&root_metadata) || !root_metadata.is_dir() {
                return Err(CodexError::UnsafePath);
            }
            let sessions_root = sessions_root
                .canonicalize()
                .map_err(|_| CodexError::ReadState)?;
            let mut all_files = Vec::new();
            let mut directories = Vec::new();
            let mut visited = 0;
            collect_jsonl_files(
                &sessions_root,
                0,
                &mut visited,
                &mut all_files,
                &mut directories,
            )?;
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
        Ok(files)
    }

    /// Returns native session IDs whose writer lock is currently held by Codex.
    ///
    /// # Errors
    ///
    /// Returns an error when the lock directory cannot be inspected.
    pub fn active_session_ids(&self) -> Result<HashSet<Uuid>, CodexError> {
        Self::active_session_ids_many(&[self])
            .pop()
            .unwrap_or(Err(CodexError::ReadState))
    }

    /// Returns live writer session IDs for several Homes with one platform lock scan, in order.
    ///
    /// Each Home succeeds or fails independently, exactly as [`Self::active_session_ids`] would.
    #[must_use]
    pub fn active_session_ids_many(adapters: &[&Self]) -> Vec<Result<HashSet<Uuid>, CodexError>> {
        let directories: Vec<PathBuf> = adapters
            .iter()
            .map(|adapter| adapter.home.join("thread-writer-locks"))
            .collect();
        let directories: Vec<&Path> = directories.iter().map(PathBuf::as_path).collect();
        vibe_platform::active_lock_names_many(&directories)
            .into_iter()
            .map(|names| {
                names
                    .map(|names| {
                        names
                            .into_iter()
                            .filter_map(|name| Uuid::parse_str(&name).ok())
                            .collect()
                    })
                    .map_err(|_| CodexError::ReadState)
            })
            .collect()
    }

    /// Returns the unique live writer process for a native session, if one can be proven.
    /// # Errors
    /// Returns an error when lock ownership cannot be inspected.
    pub fn session_process(
        &self,
        native_id: Uuid,
    ) -> Result<Option<vibe_platform::ProcessIdentity>, CodexError> {
        let owners = vibe_platform::lock_owners(&self.home.join("thread-writer-locks"))
            .map_err(|_| CodexError::ReadState)?;
        match owners.get(&native_id.to_string()).map(Vec::as_slice) {
            Some([owner])
                if owners
                    .values()
                    .filter(|group| group.contains(owner))
                    .count()
                    == 1 =>
            {
                Ok(Some(*owner))
            }
            Some(_) => Err(CodexError::AmbiguousSession),
            None => Ok(None),
        }
    }

    /// Returns the unique writer for one session, allowing a daemon to own other threads.
    /// This identity permits exact native turn operations, never termination of the writer.
    /// # Errors
    /// Rejects multiple owners or unavailable lock evidence.
    pub fn session_writer_process(
        &self,
        native_id: Uuid,
    ) -> Result<Option<vibe_platform::ProcessIdentity>, CodexError> {
        let owners = vibe_platform::lock_owners(&self.home.join("thread-writer-locks"))
            .map_err(|_| CodexError::ReadState)?;
        match owners.get(&native_id.to_string()).map(Vec::as_slice) {
            Some([owner]) => Ok(Some(*owner)),
            Some(_) => Err(CodexError::AmbiguousSession),
            None => Ok(None),
        }
    }

    /// Reads bounded visible text only for the requested verified session.
    ///
    /// # Errors
    /// Returns an error for unsafe paths, malformed records, or ambiguous identities.
    pub fn read_session(
        &self,
        id: &ToolSessionId,
    ) -> Result<Option<CodexSessionSummary>, CodexError> {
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
    ) -> Result<Option<CodexSessionSummary>, CodexError> {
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
        let prefix = format!("codex:{}:", crate::session_home_digest(&self.home));
        let native = id
            .as_str()
            .strip_prefix(&prefix)
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or(E::Unavailable)?;
        let root = self.home.join("sessions");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_jsonl_files(&root, 0, &mut visited, &mut paths, &mut directories)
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
        use crate::history_page::HistoryPageError as E;
        let session = self
            .read_session(id)
            .map_err(|_| E::Unavailable)?
            .ok_or(E::Unavailable)?;
        let root = self.home.join("sessions");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_jsonl_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        paths.retain(|p| native_id_from_file(p) == Some(session.native_id));
        if paths.len() != 1 {
            return Err(E::Unavailable);
        }
        let bytes = vibe_platform::read_continuation_record(&root, &paths[0])
            .map_err(|_| E::Unavailable)?;
        let header: serde_json::Value =
            serde_json::from_slice(bytes.split(|b| *b == b'\n').next().ok_or(E::Unavailable)?)
                .map_err(|_| E::Unavailable)?;
        let actual = header["payload"]["id"].as_str();
        if actual != Some(session.native_id.to_string().as_str()) {
            return Err(E::Unavailable);
        }
        Ok(bytes)
    }

    /// Resolves the newest segment and its immutable prefixes (earlier segments of the same
    /// session or a forked parent) for a one-time cross-tool context import.
    /// # Errors
    /// Rejects missing/cyclic ancestry, changed boundaries and resolved history beyond 64 MiB.
    pub fn continuation_import_record(
        &self,
        id: &ToolSessionId,
    ) -> Result<Vec<u8>, crate::HistoryPageError> {
        use crate::history_page::HistoryPageError as E;
        let native = self
            .read_session(id)
            .map_err(|_| E::Unavailable)?
            .ok_or(E::Unavailable)?
            .native_id;
        let root = self.home.join("sessions");
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_jsonl_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        let files: Vec<_> = paths
            .iter()
            .filter_map(|path| Some((rollout_file_identity(path)?, path.as_path())))
            .collect();
        // Segment IDs are time-ordered, so the newest one is what Codex resumes.
        let newest = files
            .iter()
            .map(|(identity, _)| identity)
            .filter(|identity| identity.native_id == native)
            .max_by_key(|identity| identity.segment_id)
            .ok_or(E::Unavailable)?;
        resolve_import_record(
            &root,
            &files,
            newest.segment_id.unwrap_or(native),
            None,
            &mut HashSet::new(),
        )
    }

    /// Reads an exclusive history page after validating all selected native rollout identities.
    /// # Errors
    /// Rejects unsafe/ambiguous records and cursors outside the bounded native window.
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
    /// Every validated segment of one conversation, oldest first.
    fn history_files(
        &self,
        id: &ToolSessionId,
    ) -> Result<(Uuid, Vec<crate::history_page::HistoryFile>), crate::HistoryPageError> {
        use crate::history_page::{HistoryFile, HistoryPageError as E};
        let session = self
            .read_session(id)
            .map_err(|_| E::Unavailable)?
            .ok_or(E::Unavailable)?;
        let root = self
            .home
            .join("sessions")
            .canonicalize()
            .map_err(|_| E::Unavailable)?;
        let (mut paths, mut directories, mut visited) = (Vec::new(), Vec::new(), 0);
        collect_jsonl_files(&root, 0, &mut visited, &mut paths, &mut directories)
            .map_err(|_| E::Unavailable)?;
        paths.retain(|p| native_id_from_file(p) == Some(session.native_id));
        let (budgets, errors) = Self::segment_budgets(&paths, Some(id), MAX_SESSION_FILE)
            .map_err(|_| E::Unavailable)?;
        if !errors.is_empty() {
            return Err(E::Unavailable);
        }
        let digest = home_digest(&self.home);
        let mut files = Vec::new();
        for path in paths {
            let identity = rollout_file_identity(&path).ok_or(E::Unavailable)?;
            let budget = *budgets.get(&path).ok_or(E::Unavailable)?;
            let record = parse_session_file_with_budget(&path, &digest, Some(id), Some(budget))
                .map_err(|_| E::Unavailable)?;
            let namespace = identity.segment_id.map_or_else(
                || id.to_string(),
                |segment| format!("{id}:segment:{segment}"),
            );
            files.push((
                record.created_at,
                identity.segment_id,
                HistoryFile {
                    path,
                    record_namespace: namespace,
                    budget,
                },
            ));
        }
        files.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.1.is_some().cmp(&b.1.is_some()))
                .then(a.1.cmp(&b.1))
        });
        Ok((
            session.native_id,
            files.into_iter().map(|(_, _, file)| file).collect(),
        ))
    }

    fn history_page_limit(
        &self,
        id: &ToolSessionId,
        before: Option<&str>,
        limit: usize,
    ) -> Result<vibe_protocol::ConversationHistoryPage, crate::HistoryPageError> {
        let (native, files) = self.history_files(id)?;
        crate::history_page::page_limit(
            files,
            vibe_protocol::ToolKind::Codex,
            native,
            before,
            limit,
        )
    }

    /// ADR0582: the finished native turn that contains the reply `message`.
    /// # Errors
    /// Rejects unknown replies, replies without a proven turn and unfinished turns.
    pub fn branch_point(
        &self,
        id: &ToolSessionId,
        message: &str,
    ) -> Result<crate::BranchPoint, crate::BranchError> {
        let (_, files) = self.history_files(id)?;
        crate::history_page::codex_turn(files, message)
    }

    fn discover_matching(
        &self,
        scope: DiscoveryScope<'_>,
    ) -> Result<Vec<CodexSessionSummary>, CodexError> {
        let history_id = match scope {
            DiscoveryScope::History(id) | DiscoveryScope::Recent(id) => Some(id),
            DiscoveryScope::All | DiscoveryScope::Active(_) => None,
        };
        let sessions_root = self.home.join("sessions");
        if !sessions_root.exists() {
            return Ok(Vec::new());
        }
        let root_metadata =
            fs::symlink_metadata(&sessions_root).map_err(|_| CodexError::ReadState)?;
        if is_unsafe_link(&root_metadata) || !root_metadata.is_dir() {
            return Err(CodexError::UnsafePath);
        }
        let sessions_root = sessions_root
            .canonicalize()
            .map_err(|_| CodexError::ReadState)?;
        let mut files = Vec::new();
        let mut directories = Vec::new();
        let mut visited = 0;
        collect_jsonl_files(
            &sessions_root,
            0,
            &mut visited,
            &mut files,
            &mut directories,
        )?;
        files.sort();
        let files = files
            .into_iter()
            .filter(|file| scope.selects(file))
            .collect::<Vec<_>>();
        let (budgets, mut header_errors) = Self::segment_budgets(
            &files,
            history_id,
            if matches!(scope, DiscoveryScope::Recent(_)) {
                crate::jsonl::RECENT_BUDGET
            } else {
                MAX_SESSION_FILE
            },
        )?;

        let home_digest = home_digest(&self.home);
        let mut rollouts = Vec::with_capacity(scope.capacity_hint(files.len()));
        let mut deferred_continuation_error = None;
        for file in files {
            let identity = rollout_file_identity(&file).ok_or(CodexError::InvalidSession)?;
            if let Some(error) = header_errors.remove(&file) {
                if history_id.is_some() && identity.segment_id.is_some() {
                    deferred_continuation_error.get_or_insert(error);
                    continue;
                }
                if history_id.is_none() {
                    continue;
                }
                return Err(error);
            }
            let session = match parse_session_file_with_budget(
                &file,
                &home_digest,
                history_id,
                budgets.get(&file).copied(),
            ) {
                Ok(session) => session,
                Err(
                    error @ (CodexError::InvalidSession
                    | CodexError::SessionTooLarge
                    | CodexError::ReadState),
                ) if history_id.is_some() && identity.segment_id.is_some() => {
                    deferred_continuation_error.get_or_insert(error);
                    continue;
                }
                Err(
                    CodexError::InvalidSession
                    | CodexError::SessionTooLarge
                    | CodexError::ReadState,
                ) if history_id.is_none() => continue,
                Err(error) => return Err(error),
            };
            rollouts.push((identity, session));
        }
        if rollouts.is_empty()
            && let Some(error) = deferred_continuation_error
        {
            return Err(error);
        }
        let mut sessions = merge_session_rollouts(rollouts)?;
        if matches!(scope, DiscoveryScope::Active(_)) {
            // Shared daemons also hold locks for internal agents. Check every selected identity
            // for ambiguity before excluding those records from the user-facing active list.
            sessions.retain(|session| !session.is_subagent);
        }
        sessions.sort_by(|left, right| {
            right
                .created_at
                .cmp(&left.created_at)
                .then_with(|| left.id.as_str().cmp(right.id.as_str()))
        });
        Ok(sessions)
    }

    /// Validates every candidate identity header first, then allocates the shared body budget
    /// newest-first so an older segment can never starve the newest reply.
    fn segment_budgets(
        files: &[PathBuf],
        history_id: Option<&ToolSessionId>,
        total: u64,
    ) -> Result<SegmentBudgetPlan, CodexError> {
        let mut budgets = HashMap::new();
        let mut header_errors = HashMap::new();
        if history_id.is_none() {
            return Ok((budgets, header_errors));
        }
        let mut candidates = Vec::with_capacity(files.len());
        for file in files {
            let identity = rollout_file_identity(file).ok_or(CodexError::InvalidSession)?;
            match validate_rollout_header(file) {
                Ok(()) => {
                    let size = fs::metadata(file).map_err(|_| CodexError::ReadState)?.len();
                    candidates.push((file.clone(), identity.segment_id, size));
                }
                Err(error) => {
                    header_errors.insert(file.clone(), error);
                }
            }
        }
        candidates.sort_by_key(|(_, segment, _)| (segment.is_some(), *segment));
        let sizes = candidates
            .iter()
            .map(|(_, _, size)| *size)
            .collect::<Vec<_>>();
        for ((file, _, _), budget) in candidates
            .into_iter()
            .zip(allocate_segment_budgets(&sizes, total))
        {
            budgets.insert(file, budget);
        }
        Ok((budgets, header_errors))
    }
}

pub struct AppServer {
    child: Child,
    input: Option<ChildStdin>,
    messages: Receiver<Result<Value, CodexError>>,
    sequence: u64,
    timeout: Duration,
}

impl AppServer {
    fn start(adapter: &CodexAdapter) -> Result<Self, CodexError> {
        Self::start_scoped(adapter, None)
    }

    pub(crate) fn start_import(adapter: &CodexAdapter, home: &Path) -> Result<Self, CodexError> {
        Self::start_scoped(adapter, Some(home))
    }

    fn start_scoped(
        adapter: &CodexAdapter,
        import_home: Option<&Path>,
    ) -> Result<Self, CodexError> {
        let mut command = Command::new(&adapter.executable);
        command
            .args(["app-server", "--stdio"])
            .env("CODEX_HOME", &adapter.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(home) = import_home {
            command
                .env("HOME", home)
                .env("USERPROFILE", home)
                .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .current_dir(home);
        }
        configure_background_command(&mut command);
        let mut child = command
            .spawn()
            .map_err(|_| CodexError::AppServerUnavailable)?;
        let input = child.stdin.take().ok_or(CodexError::AppServerUnavailable)?;
        let output = child
            .stdout
            .take()
            .ok_or(CodexError::AppServerUnavailable)?;
        let stderr = child
            .stderr
            .take()
            .ok_or(CodexError::AppServerUnavailable)?;
        let (sender, messages) = mpsc::channel();
        thread::Builder::new()
            .name("vibe-codex-app-server-output".to_owned())
            .spawn(move || read_messages(output, &sender))
            .map_err(|_| CodexError::AppServerUnavailable)?;
        thread::Builder::new()
            .name("vibe-codex-app-server-stderr".to_owned())
            .spawn(move || drain_stderr(stderr))
            .map_err(|_| CodexError::AppServerUnavailable)?;
        let mut server = Self {
            child,
            input: Some(input),
            messages,
            sequence: 0,
            timeout: adapter.timeout,
        };
        let initialized = server.call(
            "initialize",
            &json!({
                "clientInfo": {
                    "name": "vibe_keeper",
                    "title": "Vibe Keeper",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "capabilities": {"experimentalApi": true}
            }),
        )?;
        let object = initialized
            .as_object()
            .ok_or(CodexError::IncompatibleResponse)?;
        if !object.get("userAgent").is_some_and(Value::is_string) {
            return Err(CodexError::IncompatibleResponse);
        }
        if let Some(reported) = object.get("codexHome").and_then(Value::as_str) {
            let reported = Path::new(reported)
                .canonicalize()
                .map_err(|_| CodexError::HomeMismatch)?;
            if reported != adapter.home {
                return Err(CodexError::HomeMismatch);
            }
        }
        server.notify("initialized", &json!({}))?;
        Ok(server)
    }

    /// Performs one serial JSONL app-server call.
    ///
    /// # Errors
    ///
    /// Returns a safe error for transport, timeout, malformed protocol, or remote RPC failure.
    pub fn call(&mut self, method: &str, params: &Value) -> Result<Value, CodexError> {
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(CodexError::SequenceOverflow)?;
        let request_id = format!("vibe-keeper-{}", self.sequence);
        self.write_message(&json!({
            "id": request_id,
            "method": method,
            "params": params
        }))?;
        let deadline = Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CodexError::TransportTimeout);
            }
            let message = self
                .messages
                .recv_timeout(remaining)
                .map_err(|_| CodexError::TransportTimeout)??;
            let object = message.as_object().ok_or(CodexError::InvalidMessage)?;
            if object.get("method").is_some() && object.get("id").is_some() {
                // A side-client error can consume the native callback and dismiss the TUI prompt.
                // This observer never answers; the native interface retains the request.
                continue;
            }
            if object.get("id").and_then(Value::as_str) == Some(request_id.as_str()) {
                if object.get("error").is_some() {
                    return Err(CodexError::RpcRejected);
                }
                return object
                    .get("result")
                    .cloned()
                    .ok_or(CodexError::IncompatibleResponse);
            }
        }
    }

    /// Queues a bounded user message and requires a matching client identity in the response.
    ///
    /// # Errors
    ///
    /// Returns validation, transport, RPC, or response-confirmation errors.
    pub fn enqueue(
        &mut self,
        thread_id: Uuid,
        client_message_id: &str,
        text: &str,
    ) -> Result<String, CodexError> {
        validate_message(client_message_id, text)?;
        let result = self.call(
            "thread/queue/add",
            &json!({
                "threadId": thread_id,
                "clientUserMessageId": client_message_id,
                "input": [{"type": "text", "text": text, "text_elements": []}]
            }),
        )?;
        let queued = result
            .get("queuedSubmission")
            .and_then(Value::as_object)
            .ok_or(CodexError::OutcomeUnknown)?;
        if queued.get("clientUserMessageId").and_then(Value::as_str) != Some(client_message_id) {
            return Err(CodexError::OutcomeUnknown);
        }
        queued
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(CodexError::OutcomeUnknown)
    }

    /// Interrupts the exact active turn.
    ///
    /// # Errors
    ///
    /// Returns an error unless Codex confirms the native interrupt call.
    pub fn interrupt(&mut self, thread_id: Uuid, turn_id: &str) -> Result<(), CodexError> {
        if turn_id.is_empty() || turn_id.len() > 128 {
            return Err(CodexError::InvalidInput);
        }
        let result = self.call(
            "turn/interrupt",
            &json!({"threadId": thread_id, "turnId": turn_id}),
        )?;
        result
            .is_object()
            .then_some(())
            .ok_or(CodexError::IncompatibleResponse)
    }

    /// Forks before or after an explicit turn and confirms a different native session identity.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid boundaries or an unconfirmed/matching fork identity.
    pub fn fork(
        &mut self,
        thread_id: Uuid,
        turn_id: &str,
        before: bool,
    ) -> Result<Uuid, CodexError> {
        if turn_id.is_empty() || turn_id.len() > 128 {
            return Err(CodexError::InvalidInput);
        }
        let boundary = if before {
            json!({"beforeTurnId": turn_id})
        } else {
            json!({"lastTurnId": turn_id})
        };
        let mut params = serde_json::Map::new();
        params.insert("threadId".to_owned(), json!(thread_id));
        params.extend(boundary.as_object().cloned().unwrap_or_default());
        params.insert("excludeTurns".to_owned(), json!(true));
        params.insert("deferGoalContinuation".to_owned(), json!(true));
        let result = self.call("thread/fork", &Value::Object(params))?;
        let fork_id = result
            .get("thread")
            .and_then(|thread| thread.get("id"))
            .and_then(Value::as_str)
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or(CodexError::OutcomeUnknown)?;
        if fork_id == thread_id {
            return Err(CodexError::OutcomeUnknown);
        }
        Ok(fork_id)
    }

    /// Reads and validates the newest turn without resuming it.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed or unknown native status values.
    pub fn latest_turn(&mut self, thread_id: Uuid) -> Result<Option<CodexTurn>, CodexError> {
        let result = self.call(
            "thread/turns/list",
            &json!({
                "threadId": thread_id,
                "limit": 1,
                "sortDirection": "desc",
                "itemsView": "notLoaded"
            }),
        )?;
        let data = result
            .get("data")
            .and_then(Value::as_array)
            .ok_or(CodexError::IncompatibleResponse)?;
        let Some(turn) = data.first() else {
            return Ok(None);
        };
        let id = turn
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or(CodexError::IncompatibleResponse)?;
        let status = match turn.get("status").and_then(Value::as_str) {
            Some("completed") => CodexTurnStatus::Completed,
            Some("failed") => CodexTurnStatus::Failed,
            Some("inProgress") => CodexTurnStatus::InProgress,
            Some("interrupted") if turn.get("completedAt").is_some_and(Value::is_null) => {
                CodexTurnStatus::InProgress
            }
            Some("interrupted") if turn.get("completedAt").is_some() => {
                CodexTurnStatus::Interrupted
            }
            _ => return Err(CodexError::IncompatibleResponse),
        };
        Ok(Some(CodexTurn {
            id: id.to_owned(),
            status,
            error_detail: codex_turn_error_detail(turn),
        }))
    }

    fn notify(&mut self, method: &str, params: &Value) -> Result<(), CodexError> {
        self.write_message(&json!({"method": method, "params": params}))
    }

    fn write_message(&mut self, message: &Value) -> Result<(), CodexError> {
        let input = self.input.as_mut().ok_or(CodexError::TransportClosed)?;
        serde_json::to_writer(&mut *input, message).map_err(|_| CodexError::TransportClosed)?;
        input
            .write_all(b"\n")
            .and_then(|()| input.flush())
            .map_err(|_| CodexError::TransportClosed)
    }
}

impl Drop for AppServer {
    fn drop(&mut self) {
        drop(self.input.take());
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexSessionSummary {
    pub id: ToolSessionId,
    pub native_id: Uuid,
    pub working_directory: PathBuf,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub last_user_preview: String,
    pub latest_message_id: Option<String>,
    pub history: Option<vibe_protocol::ConversationHistory>,
    /// The native metadata explicitly identifies this as an internal Codex subagent.
    pub is_subagent: bool,
    /// Native `originator` recorded by Codex; Vibe Keeper tags its embedded launches.
    pub originator: Option<String>,
    /// One native record exceeded the hard per-record cap while reading the requested history.
    pub record_too_large: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexTurnStatus {
    InProgress,
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexTurn {
    pub id: String,
    pub status: CodexTurnStatus,
    pub error_detail: Option<String>,
}

pub(super) fn codex_turn_error_detail(turn: &Value) -> Option<String> {
    turn.get("error")
        .and_then(|value| value.get("message").or(Some(value)))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty() && text.len() <= 8192)
        .map(str::to_owned)
}

fn parse_version(stdout: &str) -> Result<String, CodexError> {
    stdout
        .split_whitespace()
        .find(|word| {
            let core = word.split(['-', '+']).next().unwrap_or_default();
            let parts: Vec<_> = core.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        })
        .map(str::to_owned)
        .ok_or(CodexError::InvalidVersion)
}

fn read_messages(output: impl Read, sender: &mpsc::Sender<Result<Value, CodexError>>) {
    let mut reader = BufReader::new(output);
    loop {
        let mut line = Vec::new();
        let result = reader
            .by_ref()
            .take(MAX_RPC_LINE + 1)
            .read_until(b'\n', &mut line);
        match result {
            Ok(0) | Err(_) => {
                let _ = sender.send(Err(CodexError::TransportClosed));
                return;
            }
            Ok(_) if line.len() as u64 > MAX_RPC_LINE || !line.ends_with(b"\n") => {
                let _ = sender.send(Err(CodexError::MessageTooLarge));
                return;
            }
            Ok(_) => {
                if let Ok(message) = serde_json::from_slice(&line) {
                    if sender.send(Ok(message)).is_err() {
                        return;
                    }
                } else {
                    let _ = sender.send(Err(CodexError::InvalidMessage));
                    return;
                }
            }
        }
    }
}

fn drain_stderr(stderr: impl Read) {
    let _ = std::io::copy(&mut BufReader::new(stderr), &mut std::io::sink());
}

fn collect_jsonl_files(
    directory: &Path,
    depth: usize,
    visited: &mut usize,
    files: &mut Vec<PathBuf>,
    directories: &mut Vec<(PathBuf, crate::active_files::FileStamp)>,
) -> Result<(), CodexError> {
    if depth > MAX_DISCOVERY_DEPTH {
        return Err(CodexError::DiscoveryLimit);
    }
    directories.push(directory_stamp(directory).map_err(codex_cache_error)?);
    for entry in fs::read_dir(directory).map_err(|_| CodexError::ReadState)? {
        *visited = visited.checked_add(1).ok_or(CodexError::DiscoveryLimit)?;
        if *visited > MAX_DISCOVERY_ENTRIES {
            return Err(CodexError::DiscoveryLimit);
        }
        let entry = entry.map_err(|_| CodexError::ReadState)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|_| CodexError::ReadState)?;
        if is_unsafe_link(&metadata) {
            return Err(CodexError::UnsafePath);
        }
        if metadata.is_dir() {
            collect_jsonl_files(&entry.path(), depth + 1, visited, files, directories)?;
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

fn codex_cache_error(error: ActiveFileCacheError) -> CodexError {
    match error {
        ActiveFileCacheError::Io => CodexError::ReadState,
        ActiveFileCacheError::Unsafe => CodexError::UnsafePath,
    }
}

/// Bounded selection of the session files one discovery pass may open.
#[derive(Clone, Copy)]
enum DiscoveryScope<'a> {
    /// Every regular JSONL file below the sessions root.
    All,
    /// Only the file that carries the requested history identity.
    History(&'a ToolSessionId),
    /// The same file, limited to its newest records.
    Recent(&'a ToolSessionId),
    /// Only files whose native ID a live tool identity already confirmed.
    Active(&'a HashSet<Uuid>),
}

impl DiscoveryScope<'_> {
    /// Returns whether a file name can hold a session inside this scope.
    fn selects(self, file: &Path) -> bool {
        match self {
            Self::All => true,
            Self::History(id) | Self::Recent(id) => {
                let native = id
                    .as_str()
                    .rsplit(':')
                    .next()
                    .and_then(|native| Uuid::parse_str(native).ok());
                native.is_some_and(|native| native_id_from_file(file) == Some(native))
            }
            Self::Active(active) => {
                native_id_from_file(file).is_some_and(|native| active.contains(&native))
            }
        }
    }

    /// Bounds the upfront summary allocation by the sessions this scope can return.
    fn capacity_hint(self, files: usize) -> usize {
        match self {
            Self::All | Self::History(_) | Self::Recent(_) => files,
            Self::Active(active) => files.min(active.len()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RolloutFileIdentity {
    native_id: Uuid,
    segment_id: Option<Uuid>,
}

/// Parses either a base rollout or Codex's verified continuation filename shape.
///
/// A continuation ends in `<native-session-uuid>_<segment-uuid>.jsonl`; the first UUID remains
/// the session identity and must also match `session_meta.payload.id` during parsing.
fn rollout_file_identity(path: &Path) -> Option<RolloutFileIdentity> {
    let stem = path.file_name()?.to_str()?.strip_suffix(".jsonl")?;
    let trailing_start = stem.len().checked_sub(36)?;
    let trailing = Uuid::parse_str(stem.get(trailing_start..)?).ok()?;
    if let Some(prefix) = stem.get(..trailing_start)?.strip_suffix('_')
        && let Some(original_start) = prefix.len().checked_sub(36)
        && let Ok(native_id) = Uuid::parse_str(prefix.get(original_start..)?)
    {
        return Some(RolloutFileIdentity {
            native_id,
            segment_id: Some(trailing),
        });
    }
    Some(RolloutFileIdentity {
        native_id: trailing,
        segment_id: None,
    })
}

/// Parses the native session ID from a base or continuation Codex rollout filename.
fn native_id_from_file(path: &Path) -> Option<Uuid> {
    rollout_file_identity(path).map(|identity| identity.native_id)
}

/// The conversation and, for a continuation record, segment IDs in a rollout file name.
pub(crate) fn rollout_ids(path: &Path) -> Option<(Uuid, Option<Uuid>)> {
    rollout_file_identity(path).map(|identity| (identity.native_id, identity.segment_id))
}

pub(super) fn empty_rollout_id(path: &Path) -> Option<Uuid> {
    rollout_file_identity(path)
        .filter(|identity| identity.segment_id.is_none())
        .map(|identity| identity.native_id)
}

/// One rollout file with its `history_base` prefix inlined. `history_base.thread_id` names either
/// a session's base file or one exact segment; `end` is the byte and ordinal boundary to keep.
fn resolve_import_record(
    root: &Path,
    files: &[(RolloutFileIdentity, &Path)],
    file_id: Uuid,
    end: Option<(usize, u64)>,
    seen: &mut HashSet<Uuid>,
) -> Result<Vec<u8>, crate::HistoryPageError> {
    use crate::history_page::HistoryPageError as E;
    const MAX_RESOLVED: usize = 64 * 1024 * 1024;
    if seen.len() >= 64 || !seen.insert(file_id) {
        return Err(E::Unavailable);
    }
    let mut matching = files
        .iter()
        .filter(|(identity, _)| identity.segment_id.unwrap_or(identity.native_id) == file_id);
    let (Some((identity, path)), None) = (matching.next(), matching.next()) else {
        return Err(E::Unavailable);
    };
    let mut raw =
        vibe_platform::read_continuation_source(root, path).map_err(|_| E::Unavailable)?;
    let first = raw.iter().position(|b| *b == b'\n').ok_or(E::Unavailable)?;
    let mut header: Value = serde_json::from_slice(&raw[..first]).map_err(|_| E::Unavailable)?;
    if header["payload"]["id"].as_str() != Some(identity.native_id.to_string().as_str()) {
        return Err(E::Unavailable);
    }
    if let Some((bytes, ordinal)) = end {
        if bytes > raw.len() || bytes == 0 || raw[bytes - 1] != b'\n' {
            return Err(E::Unavailable);
        }
        raw.truncate(bytes);
        let last: Value = serde_json::from_slice(
            raw.split(|b| *b == b'\n')
                .rfind(|l| !l.is_empty())
                .ok_or(E::Unavailable)?,
        )
        .map_err(|_| E::Unavailable)?;
        if last["ordinal"].as_u64().and_then(|o| o.checked_add(1)) != Some(ordinal) {
            return Err(E::Unavailable);
        }
    }
    let base = header["payload"]["history_base"].take();
    if base.is_null() {
        return Ok(raw);
    }
    let parent = base["thread_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|u| !u.is_nil())
        .ok_or(E::Unavailable)?;
    let bytes = base["end_byte_offset"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(E::Unavailable)?;
    let ordinal = base["end_ordinal_exclusive"]
        .as_u64()
        .ok_or(E::Unavailable)?;
    let inherited = resolve_import_record(root, files, parent, Some((bytes, ordinal)), seen)?;
    let parent_header = inherited
        .iter()
        .position(|b| *b == b'\n')
        .ok_or(E::Unavailable)?;
    let mut result = serde_json::to_vec(&header).map_err(|_| E::Unavailable)?;
    result.push(b'\n');
    result.extend_from_slice(&inherited[parent_header + 1..]);
    result.extend_from_slice(&raw[first + 1..]);
    if result.len() > MAX_RESOLVED {
        return Err(E::Unavailable);
    }
    Ok(result)
}

/// Allocates the shared body budget newest-first, so the segment holding the most recent reply
/// keeps its full tail before older segments receive anything. `sizes` is ordered oldest to
/// newest; every segment still receives enough bytes to validate its identity header.
fn allocate_segment_budgets(sizes: &[u64], total: u64) -> Vec<u64> {
    let mut budgets = vec![0_u64; sizes.len()];
    let mut remaining = total;
    for index in (0..sizes.len()).rev() {
        let budget = sizes[index].min(remaining).max(MIN_SEGMENT_BUDGET);
        budgets[index] = budget;
        remaining = remaining.saturating_sub(budget);
    }
    budgets
}

/// Reads the complete first line and confirms it is a parseable `session_meta` record before any
/// body budget is spent on this segment.
fn validate_rollout_header(path: &Path) -> Result<(), CodexError> {
    let header =
        crate::jsonl::identity_header(path, MAX_SESSION_LINE).map_err(|_| CodexError::ReadState)?;
    let record: Value = serde_json::from_slice(&header).map_err(|_| CodexError::InvalidSession)?;
    (record.get("type").and_then(Value::as_str) == Some("session_meta"))
        .then_some(())
        .ok_or(CodexError::InvalidSession)
}

#[allow(clippy::too_many_lines)]
fn parse_session_file(
    path: &Path,
    home_digest: &str,
    history_id: Option<&ToolSessionId>,
) -> Result<CodexSessionSummary, CodexError> {
    parse_session_file_with_budget(path, home_digest, history_id, None)
}

#[allow(clippy::too_many_lines)]
fn parse_session_file_with_budget(
    path: &Path,
    home_digest: &str,
    history_id: Option<&ToolSessionId>,
    history_budget: Option<u64>,
) -> Result<CodexSessionSummary, CodexError> {
    let rollout_identity = rollout_file_identity(path).ok_or(CodexError::InvalidSession)?;
    let native_id = rollout_identity.native_id;
    let window = crate::jsonl::window(
        path,
        if history_id.is_some() {
            history_budget.unwrap_or(MAX_SESSION_FILE)
        } else {
            256 * 1024
        },
    )
    .map_err(|_| CodexError::ReadState)?;
    let mut reader = BufReader::new(window.bytes.as_slice());
    let mut line = Vec::new();
    let mut metadata_id = None;
    let mut is_subagent = false;
    let mut originator = None;
    let mut working_directory = None;
    let mut created_at = None;
    let mut updated_at = None;
    let mut last_user_preview = String::new();
    let mut record_too_large = false;
    let expected_id = format!("codex:{home_digest}:{native_id}");
    let record_identity = rollout_identity.segment_id.map_or_else(
        || expected_id.clone(),
        |segment| format!("{expected_id}:segment:{segment}"),
    );
    let include_history = history_id.is_some_and(|id| id.as_str() == expected_id);
    let mut history = crate::history::HistoryCollector::default();
    if window.truncated {
        history.mark_truncated();
    }
    loop {
        let record_offset = window.bytes.len() as u64
            - reader.get_ref().len() as u64
            - reader.buffer().len() as u64;
        line.clear();
        let length = reader
            .by_ref()
            .take(MAX_SESSION_LINE + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| CodexError::ReadState)?;
        if length == 0 {
            break;
        }
        if line.len() as u64 > MAX_SESSION_LINE
            || (!line.ends_with(b"\n")
                && !reader
                    .fill_buf()
                    .map_err(|_| CodexError::ReadState)?
                    .is_empty())
        {
            if include_history && line.len() as u64 > MAX_SESSION_LINE {
                record_too_large = true;
            }
            if !line.ends_with(b"\n") {
                reader
                    .skip_until(b'\n')
                    .map_err(|_| CodexError::ReadState)?;
            }
            history.mark_truncated();
            continue;
        }
        let record: Value = match serde_json::from_slice(&line) {
            Ok(record) => record,
            Err(_) if !line.ends_with(b"\n") => break,
            Err(_) => {
                history.mark_truncated();
                continue;
            }
        };
        history.set_record_identity(
            &record_identity,
            window.original_offset(record_offset),
            &line,
        );
        history.codex(&record);
        if !include_history {
            history.retain_latest_identity();
        }
        if record.get("type").and_then(Value::as_str) == Some("session_meta") {
            let payload = record
                .get("payload")
                .and_then(Value::as_object)
                .ok_or(CodexError::InvalidSession)?;
            let record_id = payload
                .get("id")
                .and_then(Value::as_str)
                .and_then(|value| Uuid::parse_str(value).ok());
            // A fork copies its parent's metadata after its own header (ADR0586).
            if metadata_id.is_some() && record_id != metadata_id {
                continue;
            }
            metadata_id = record_id;
            is_subagent |= payload.get("source").is_some_and(|source| {
                source.as_str() == Some("subagent")
                    || source
                        .as_object()
                        .is_some_and(|source| source.contains_key("subagent"))
            });
            if originator.is_none() {
                originator = payload
                    .get("originator")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
            }
            working_directory = payload
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from);
            if created_at.is_none() {
                created_at = record
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            updated_at = record
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if let Some(message) = crate::history_text::codex_user_text(&record) {
            last_user_preview = preview(&message);
        }
        if let Some(timestamp) = record.get("timestamp").and_then(Value::as_str) {
            updated_at = Some(timestamp.to_owned());
        }
    }
    if metadata_id != Some(native_id) {
        return Err(CodexError::InvalidSession);
    }
    let working_directory = working_directory.ok_or(CodexError::InvalidSession)?;
    let id = ToolSessionId::parse(format!("codex:{home_digest}:{native_id}"))
        .map_err(|_| CodexError::InvalidSession)?;
    let history = Some(history.finish());
    let latest_message_id = history
        .as_ref()
        .and_then(|history| history.messages.last())
        .map(|message| message.id.clone());
    Ok(CodexSessionSummary {
        id,
        native_id,
        working_directory,
        created_at,
        updated_at,
        last_user_preview,
        latest_message_id,
        history: history.filter(|_| include_history),
        is_subagent,
        originator,
        record_too_large,
    })
}

fn merge_session_rollouts(
    rollouts: Vec<(RolloutFileIdentity, CodexSessionSummary)>,
) -> Result<Vec<CodexSessionSummary>, CodexError> {
    let mut grouped = HashMap::<Uuid, Vec<(RolloutFileIdentity, CodexSessionSummary)>>::new();
    for (identity, session) in rollouts {
        grouped
            .entry(identity.native_id)
            .or_default()
            .push((identity, session));
    }
    let mut sessions = Vec::with_capacity(grouped.len());
    for (_, mut group) in grouped {
        group.sort_by(|left, right| {
            left.1
                .created_at
                .cmp(&right.1.created_at)
                .then_with(|| {
                    left.0
                        .segment_id
                        .is_some()
                        .cmp(&right.0.segment_id.is_some())
                })
                .then_with(|| left.0.segment_id.cmp(&right.0.segment_id))
        });
        let mut primary_seen = false;
        let mut segments = HashSet::new();
        for (identity, _) in &group {
            match identity.segment_id {
                Some(segment) if segments.insert(segment) => {}
                None if !primary_seen => primary_seen = true,
                Some(_) | None => return Err(CodexError::AmbiguousSession),
            }
        }
        let mut iter = group.into_iter();
        let (_, mut merged) = iter.next().ok_or(CodexError::InvalidSession)?;
        for (_, mut continuation) in iter {
            if continuation.id != merged.id
                || continuation.native_id != merged.native_id
                || continuation.working_directory != merged.working_directory
                || continuation.is_subagent != merged.is_subagent
            {
                return Err(CodexError::AmbiguousSession);
            }
            if merged.created_at.is_none()
                || continuation.created_at.as_ref().is_some_and(|created| {
                    merged.created_at.as_ref().is_some_and(|old| created < old)
                })
            {
                merged.created_at.clone_from(&continuation.created_at);
            }
            if continuation.updated_at.is_some()
                && (merged.updated_at.is_none() || continuation.updated_at > merged.updated_at)
            {
                merged.updated_at.clone_from(&continuation.updated_at);
            }
            if !continuation.last_user_preview.is_empty() {
                merged
                    .last_user_preview
                    .clone_from(&continuation.last_user_preview);
            }
            if continuation.latest_message_id.is_some() {
                merged
                    .latest_message_id
                    .clone_from(&continuation.latest_message_id);
            }
            merged.record_too_large |= continuation.record_too_large;
            if merged.originator.is_none() {
                merged.originator.clone_from(&continuation.originator);
            }
            match (&mut merged.history, continuation.history.take()) {
                (Some(history), Some(next)) => crate::history::append_bounded(history, next),
                (None, None) => {}
                _ => return Err(CodexError::InvalidSession),
            }
        }
        if let Some(history) = &merged.history {
            merged.latest_message_id = history.messages.last().map(|message| message.id.clone());
        }
        sessions.push(merged);
    }
    Ok(sessions)
}

fn preview(message: &str) -> String {
    let cleaned: String = message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let normalized = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut characters = normalized.chars();
    let preview: String = characters.by_ref().take(MAX_PREVIEW_CHARACTERS).collect();
    if characters.next().is_some() {
        format!("{preview}…")
    } else {
        preview
    }
}

fn home_digest(home: &Path) -> String {
    let digest = Sha256::digest(home.as_os_str().as_encoded_bytes());
    digest[..6]
        .iter()
        .fold(String::with_capacity(12), |mut output, byte| {
            write!(output, "{byte:02x}").expect("writing to a string cannot fail");
            output
        })
}

pub(super) fn validate_message(client_message_id: &str, text: &str) -> Result<(), CodexError> {
    if client_message_id.is_empty()
        || client_message_id.len() > 128
        || text.trim().is_empty()
        || text.len() > MAX_MESSAGE_BYTES
        || text
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        return Err(CodexError::InvalidInput);
    }
    Ok(())
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CodexError {
    #[error("Codex executable is unavailable")]
    ExecutableUnavailable,
    #[error("Codex home is unavailable")]
    HomeUnavailable,
    #[error("path is unsafe")]
    UnsafePath,
    #[error("Codex CLI command failed")]
    CliFailed,
    #[error("Codex CLI version is invalid")]
    InvalidVersion,
    #[error("Codex app-server is unavailable")]
    AppServerUnavailable,
    #[error("Codex app-server reported another home")]
    HomeMismatch,
    #[error("Codex transport closed")]
    TransportClosed,
    #[error("Codex transport timed out")]
    TransportTimeout,
    #[error("Codex message is too large")]
    MessageTooLarge,
    #[error("Codex message is invalid")]
    InvalidMessage,
    #[error("Codex response is incompatible")]
    IncompatibleResponse,
    #[error("Codex rejected the RPC request")]
    RpcRejected,
    #[error("Codex mutation outcome is unknown")]
    OutcomeUnknown,
    #[error("Codex request sequence overflowed")]
    SequenceOverflow,
    #[error("Codex state could not be read")]
    ReadState,
    #[error("Codex session is invalid")]
    InvalidSession,
    #[error("Codex session is too large")]
    SessionTooLarge,
    #[error("Codex discovery limit exceeded")]
    DiscoveryLimit,
    #[error("Codex session identity is ambiguous")]
    AmbiguousSession,
    #[error("Codex input is invalid")]
    InvalidInput,
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    #[test]
    fn damaged_or_missing_task_boundaries_do_not_inherit_internal_turn_ids() {
        let directory = tempdir().expect("temporary directory");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("rollout-{native}.jsonl"));
        let id = ToolSessionId::parse(format!("codex:012345abcdef:{native}")).expect("id");
        let header = json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}});
        let context = |turn: &str| json!({"type":"turn_context","payload":{"turn_id":turn}});
        let reply = |turn: &str| json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}],"internal_chat_message_metadata_passthrough":{"turn_id":turn}}});
        fs::write(
            &path,
            format!(
                "{header}\n{}\nbroken-json\n{}\n{}\n{}\n",
                context("task-a"),
                reply("task-a"),
                context("task-b"),
                reply("request-b")
            ),
        )
        .expect("damaged fixture");
        let history = parse_session_file(&path, "012345abcdef", Some(&id))
            .expect("bounded history")
            .history
            .expect("history");
        assert!(history.truncated);
        assert_eq!(history.messages[0].native_turn_id, None);
        assert_eq!(
            history.messages[1].native_turn_id.as_deref(),
            Some("task-b")
        );

        fs::write(
            &path,
            format!(
                "{header}\n{}\n{}\n{}\n",
                context("task-a"),
                json!({"type":"padding","data":"x".repeat(2048)}),
                reply("task-a")
            ),
        )
        .expect("tail fixture");
        let tail = parse_session_file_with_budget(&path, "012345abcdef", Some(&id), Some(1024))
            .expect("tail read")
            .history
            .expect("history");
        assert!(tail.truncated);
        assert_eq!(tail.messages.len(), 1);
        assert_eq!(tail.messages[0].native_turn_id, None);
    }

    #[test]
    fn appended_visible_progress_is_read_before_the_final_answer() {
        let directory = tempdir().expect("temporary directory");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("rollout-{native}.jsonl"));
        let id = ToolSessionId::parse(format!("codex:012345abcdef:{native}")).expect("id");
        let mut data = format!(
            "{}\n{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-live"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"检查同步"}]}})
        );
        fs::write(&path, &data).expect("initial history");
        let initial = parse_session_file(&path, "012345abcdef", Some(&id))
            .expect("initial read")
            .history
            .expect("history");
        assert_eq!(initial.messages.len(), 1);
        let mut previous = initial.messages;
        for (phase, text) in [
            ("commentary", "正在检查原生记录"),
            ("commentary", "已找到同步原因"),
            ("final_answer", "修复完成"),
        ] {
            writeln!(data, "{}", json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":phase,"content":[{"type":"output_text","text":text}]}})).expect("append record");
            fs::write(&path, &data).expect("write appended history");
            let read = parse_session_file(&path, "012345abcdef", Some(&id)).expect("fresh read");
            let messages = read.history.expect("history").messages;
            assert_eq!(messages.len(), previous.len() + 1);
            assert_eq!(&messages[..previous.len()], previous.as_slice());
            let latest = messages.last().expect("progress or answer");
            assert_eq!(latest.text, text);
            assert_eq!(latest.native_turn_id.as_deref(), Some("turn-live"));
            let summary = parse_session_file(&path, "012345abcdef", None).expect("summary");
            assert_eq!(
                summary.latest_message_id.as_deref(),
                Some(latest.id.as_str())
            );
            previous = messages;
        }
    }

    #[test]
    fn history_retains_visible_messages_before_four_megabytes_of_internal_records() {
        let directory = tempdir().expect("temp");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("{native}.jsonl"));
        let id = ToolSessionId::parse(format!("codex:012345abcdef:{native}")).expect("id");
        let mut records =
            vec![json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}})];
        let visible = |text: &str| json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}});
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
        let read = parse_session_file(&path, "012345abcdef", Some(&id)).expect("read");
        let history = read.history.expect("history");
        assert!(!history.truncated);
        assert_eq!(history.messages.len(), 2);
        assert_eq!(history.messages[0].text, "较早的有效回答");
        assert_eq!(history.messages[1].text, "最新回答🙂");
    }

    #[test]
    fn native_turn_error_detail_is_bounded_and_only_uses_structured_error() {
        assert_eq!(
            super::codex_turn_error_detail(
                &serde_json::json!({"error": {"message": "network timeout"}})
            )
            .as_deref(),
            Some("network timeout")
        );
        assert_eq!(
            super::codex_turn_error_detail(&serde_json::json!({"output": "network timeout"})),
            None
        );
        assert_eq!(
            super::codex_turn_error_detail(
                &serde_json::json!({"error": {"message": "x".repeat(8193)}})
            ),
            None
        );
    }

    #[test]
    fn rollout_history_keeps_structured_errors_and_drops_current_agents_wrapper() {
        let directory = tempdir().expect("temporary directory");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("rollout-{native}.jsonl"));
        let records = [
            json!({"timestamp":"2026-10-14T13:47:22Z","type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
            json!({"timestamp":"2026-10-14T13:47:22Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-a"}}),
            json!({"timestamp":"2026-10-14T13:47:22Z","type":"response_item","payload":{"type":"message","role":"user","internal_chat_message_metadata_passthrough":{"turn_id":"turn-a"},"content":[
                {"type":"input_text","text":"# AGENTS.md instructions\n\n<INSTRUCTIONS>\nPRIVATE\n</INSTRUCTIONS>"},
                {"type":"input_text","text":"<environment_context>PRIVATE</environment_context>"}
            ]}}),
            json!({"timestamp":"2026-10-14T13:47:23Z","type":"response_item","payload":{"type":"message","role":"user","internal_chat_message_metadata_passthrough":{"turn_id":"turn-a"},"content":[{"type":"input_text","text":"hi"}]}}),
            json!({"timestamp":"2026-10-14T13:48:11Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-a","error":{"message":"temporary native error","codex_error_info":{"kind":"other"}}}}),
            json!({"timestamp":"2026-10-14T13:48:22Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-b"}}),
            json!({"timestamp":"2026-10-14T13:48:23Z","type":"response_item","payload":{"type":"message","role":"user","internal_chat_message_metadata_passthrough":{"turn_id":"turn-b"},"content":[{"type":"input_text","text":"继续"}]}}),
            json!({"timestamp":"2026-10-14T13:48:42Z","type":"event_msg","payload":{"type":"turn_aborted","turn_id":"turn-b","reason":"interrupted"}}),
        ];
        let source = records
            .into_iter()
            .map(|record| record.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&path, source).expect("rollout fixture");
        let id: ToolSessionId = format!("codex:012345abcdef:{native}")
            .parse()
            .expect("session id");
        let session = parse_session_file(&path, "012345abcdef", Some(&id)).expect("parse rollout");
        let history = session.history.expect("history");
        assert_eq!(
            history
                .messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            vec!["hi", "继续"]
        );
        assert_eq!(history.diagnostics.len(), 1);
        assert_eq!(history.diagnostics[0].text, "temporary native error");
        assert_eq!(
            history.diagnostics[0].native_turn_id.as_deref(),
            Some("turn-a")
        );
    }
    use std::{env, fs, path::Path};

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn discovers_bounded_sessions_and_namespaces_identity_by_home() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let native_id = Uuid::new_v4();
        let session_directory = home.join("sessions/2026/09/16");
        fs::create_dir_all(&session_directory).expect("session directory");
        let session = session_directory.join(format!("rollout-test-{native_id}.jsonl"));
        fs::write(
            &session,
            format!(
                "{}\n{}\n",
                json!({
                    "timestamp": "2026-09-16T10:00:00Z",
                    "type": "session_meta",
                    "payload": {"id": native_id, "cwd": directory.path()}
                }),
                json!({
                    "timestamp": "2026-09-16T10:00:01Z",
                    "type": "event_msg",
                    "payload": {"type": "user_message", "message": "  hello\nworld  "}
                })
            ),
        )
        .expect("session fixture");

        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let sessions = adapter.discover_sessions().expect("discover");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].native_id, native_id);
        assert_eq!(sessions[0].last_user_preview, "hello world");
        assert!(sessions[0].id.as_str().starts_with("codex:"));
    }

    #[test]
    fn native_history_page_is_bound_to_the_requested_rollout() {
        let root = tempdir().unwrap();
        let home = root.path().join("home");
        let folder = home.join("sessions");
        fs::create_dir_all(&folder).unwrap();
        let native = Uuid::new_v4();
        let path = folder.join(format!("rollout-2026-11-01-{native}.jsonl"));
        let mut data = String::new();
        writeln!(
            &mut data,
            "{}",
            json!({"type":"session_meta","payload":{"id":native,"cwd":root.path()}})
        )
        .unwrap();
        for i in 0..120 {
            let record = json!({"type":"event_msg","payload":{"type":"user_message","message":format!("message{i}")}});
            writeln!(&mut data, "{record}").unwrap();
        }
        fs::write(path, data).unwrap();
        let adapter = CodexAdapter::new(test_executable(root.path()), &home).unwrap();
        let id = ToolSessionId::parse(format!("codex:{}:{native}", home_digest(adapter.home())))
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
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/09/16");
        fs::create_dir_all(&sessions).expect("session directory");
        let active = Uuid::new_v4();
        let stale = Uuid::new_v4();
        let record = |id: Uuid| {
            format!(
                "{}\n{}\n",
                json!({
                    "timestamp": "2026-09-16T10:00:00Z",
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": directory.path()}
                }),
                json!({
                    "timestamp": "2026-09-16T10:00:01Z",
                    "type": "event_msg",
                    "payload": {"type": "user_message", "message": "hello"}
                })
            )
        };
        fs::write(
            sessions.join(format!("rollout-{active}.jsonl")),
            record(active),
        )
        .expect("active session");
        // Unrelated history a full scan would reject: one native identity spread over two
        // rollout files plus one unparsable record.
        fs::write(
            sessions.join(format!("rollout-2026-09-15-{stale}.jsonl")),
            record(stale),
        )
        .expect("stale session");
        fs::write(
            sessions.join(format!("rollout-2026-09-16-{stale}.jsonl")),
            record(stale),
        )
        .expect("duplicate stale session");
        fs::write(
            sessions.join(format!("rollout-{}.jsonl", Uuid::new_v4())),
            "corrupt\n",
        )
        .expect("corrupt neighbor");

        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let targeted = adapter
            .discover_active_sessions(&HashSet::from([active]))
            .expect("targeted discovery");
        assert_eq!(targeted.len(), 1);
        assert_eq!(targeted[0].native_id, active);
        assert_eq!(targeted[0].last_user_preview, "hello");
        assert!(
            adapter
                .discover_active_sessions(&HashSet::new())
                .expect("no active session reads no history")
                .is_empty()
        );
    }

    #[test]
    fn empty_identity_index_excludes_every_recorded_file_without_parsing_bodies() {
        let directory = tempdir().unwrap();
        let executable = test_executable(directory.path());
        let home = directory.path().join("home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        let recorded = Uuid::new_v4();
        let absent = Uuid::new_v4();
        let path = sessions.join(format!("rollout-{recorded}.jsonl"));
        // An invalid, large body still proves this is not an empty, unrecorded identity.
        fs::write(&path, vec![0xff; 300_000]).unwrap();
        let adapter = CodexAdapter::new(executable, &home).unwrap();
        let active = HashSet::from([recorded, absent]);
        let mut cache = CodexSessionDiscoveryCache::default();
        adapter.active_session_files(&active, &mut cache).unwrap();
        assert_eq!(cache.file_parses, 0);
        assert_eq!(
            adapter.unrecorded_active_session_ids(&active).unwrap(),
            HashSet::from([absent])
        );
        fs::remove_file(path).unwrap();
        assert_eq!(
            adapter.unrecorded_active_session_ids(&active).unwrap(),
            active
        );
        assert!(
            adapter
                .unrecorded_active_session_ids(&HashSet::new())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cached_active_discovery_reuses_index_and_only_reparses_changed_transcripts() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/10/13");
        fs::create_dir_all(&sessions).expect("session directory");
        let first_id = Uuid::new_v4();
        let first_path = sessions.join(format!("rollout-{first_id}.jsonl"));
        let metadata = json!({
            "timestamp": "2026-10-13T01:00:00Z",
            "type": "session_meta",
            "payload": {"id": first_id, "cwd": directory.path()}
        });
        fs::write(
            &first_path,
            format!(
                "{metadata}\n{}\n",
                json!({"type":"event_msg","payload":{"type":"user_message","message":"first"}})
            ),
        )
        .expect("first session");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let mut cache = CodexSessionDiscoveryCache::default();
        let active = HashSet::from([first_id]);

        let first = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("first discovery");
        assert_eq!(first[0].last_user_preview, "first");
        assert_eq!(
            adapter
                .native_session_id(&first[0].id)
                .expect("matching home identity"),
            first_id
        );
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 1));
        let unchanged = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("cached discovery");
        assert_eq!(unchanged, first);
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 1));

        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&first_path)
            .expect("append session");
        writeln!(
            file,
            "{}",
            json!({"type":"event_msg","payload":{"type":"user_message","message":"changed"}})
        )
        .expect("append record");
        let changed = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("changed discovery");
        assert_eq!(changed[0].last_user_preview, "changed");
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 2));

        // Directory timestamps are coarse on Windows.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let unrelated = Uuid::new_v4();
        fs::write(
            sessions.join(format!("rollout-{unrelated}.jsonl")),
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
            sessions.join(format!("rollout-{second_id}.jsonl")),
            format!(
                "{}\n{}\n",
                json!({
                    "timestamp": "2026-10-13T01:01:00Z",
                    "type": "session_meta",
                    "payload": {"id": second_id, "cwd": directory.path()}
                }),
                json!({"type":"event_msg","payload":{"type":"user_message","message":"second"}})
            ),
        )
        .expect("second active session");
        let expanded = adapter
            .discover_active_sessions_cached(&HashSet::from([first_id, second_id]), &mut cache)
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
    fn segmented_rollouts_merge_latest_history_and_invalidate_the_active_cache() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/10/13");
        fs::create_dir_all(&sessions).expect("session directory");
        let native = Uuid::new_v4();
        let segment = Uuid::new_v4();
        let base = sessions.join(format!("rollout-2026-10-13T11-28-35-{native}.jsonl"));
        let continuation = sessions.join(format!(
            "rollout-2026-10-13T21-50-21-{native}_{segment}.jsonl"
        ));
        fs::write(
            &base,
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({"timestamp":"2026-10-13T03:31:53Z","type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
                json!({"timestamp":"2026-10-13T03:32:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-old"}}),
                json!({"timestamp":"2026-10-13T03:32:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old question"}]}}),
                json!({"timestamp":"2026-10-13T03:32:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"old answer"}]}}),
            ),
        )
        .expect("base rollout");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let active = HashSet::from([native]);
        let mut cache = CodexSessionDiscoveryCache::default();
        let initial = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("base discovery");
        assert_eq!(initial.len(), 1);
        assert_eq!((cache.index_rebuilds, cache.file_parses), (1, 1));

        fs::write(
            &continuation,
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({"timestamp":"2026-10-13T13:50:21Z","type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
                json!({"timestamp":"2026-10-13T14:31:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-latest"}}),
                json!({"timestamp":"2026-10-13T14:31:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"latest question"}]}}),
                json!({"timestamp":"2026-10-13T14:31:02Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"latest answer"}]}}),
            ),
        )
        .expect("continuation rollout");
        let continued = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("continued discovery");
        assert_eq!(continued.len(), 1);
        assert_eq!(continued[0].last_user_preview, "latest question");
        assert_eq!((cache.index_rebuilds, cache.file_parses), (2, 2));
        let read = adapter
            .read_session(&continued[0].id)
            .expect("segmented history")
            .expect("session");
        let history = read.history.expect("history");
        assert_eq!(
            history
                .messages
                .iter()
                .map(|message| message.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "old question",
                "old answer",
                "latest question",
                "latest answer"
            ]
        );
        let latest = history.messages.last().expect("latest answer");
        assert_eq!(latest.native_turn_id.as_deref(), Some("turn-latest"));
        assert_eq!(
            continued[0].latest_message_id.as_deref(),
            Some(latest.id.as_str())
        );

        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&continuation)
            .expect("continuation append");
        writeln!(
            file,
            "{}",
            json!({"timestamp":"2026-10-13T14:31:03Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"newest answer"}]}})
        )
        .expect("newest answer");
        let updated = adapter
            .discover_active_sessions_cached(&active, &mut cache)
            .expect("updated continuation");
        assert_ne!(updated[0].latest_message_id, continued[0].latest_message_id);
        assert_eq!((cache.index_rebuilds, cache.file_parses), (2, 3));
    }

    #[test]
    fn segment_budget_allocation_favours_the_newest_segment() {
        assert_eq!(
            allocate_segment_budgets(&[], MAX_SESSION_FILE),
            Vec::<u64>::new()
        );
        // Oldest 20 MiB, newest 16 MiB: the newest keeps the whole shared budget; the older
        // segment still receives the identity-header floor.
        let budgets =
            allocate_segment_budgets(&[20 * 1024 * 1024, 16 * 1024 * 1024], MAX_SESSION_FILE);
        assert_eq!(budgets[1], MAX_SESSION_FILE);
        assert_eq!(budgets[0], MIN_SEGMENT_BUDGET);
        // Two small segments both fit under the shared budget and stay complete.
        let budgets = allocate_segment_budgets(&[1024 * 1024, 1024 * 1024], MAX_SESSION_FILE);
        assert_eq!(budgets, vec![1024 * 1024, 1024 * 1024]);
    }

    #[test]
    fn newest_rollout_segment_keeps_the_shared_body_budget() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/10/13");
        fs::create_dir_all(&sessions).expect("session directory");
        let native = Uuid::new_v4();
        let mut older = vec![sessions.join(format!("rollout-2026-10-13T01-00-00-{native}.jsonl"))];
        for hour in 2..=3 {
            older.push(sessions.join(format!(
                "rollout-2026-10-13T0{hour}-00-00-{native}_{}.jsonl",
                Uuid::new_v4()
            )));
        }
        for (index, file) in older.iter().enumerate() {
            let filler = "f".repeat(1024 * 1024);
            fs::write(
                file,
                format!(
                    "{}\n{}\n",
                    json!({"timestamp":format!("2026-10-13T0{}-00:00Z", index + 1),"type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
                    json!({"timestamp":format!("2026-10-13T0{}-00:01Z", index + 1),"type":"event_msg","payload":{"type":"agent_message","message":filler}}),
                ),
            )
            .expect("older segment");
        }
        // The newest segment holds one assistant record larger than an equal four-way split.
        let answer = "答".repeat(5 * 1024 * 1024 / 3);
        fs::write(
            sessions.join(format!(
                "rollout-2026-10-13T04-00-00-{native}_{}.jsonl",
                Uuid::new_v4()
            )),
            format!(
                "{}\n{}\n{}\n{}\n",
                json!({"timestamp":"2026-10-13T04-00:00Z","type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
                json!({"timestamp":"2026-10-13T04:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"turn-newest"}}),
                json!({"timestamp":"2026-10-13T04:00:02Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"latest question"}]}}),
                json!({"timestamp":"2026-10-13T04:00:03Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":answer}]}}),
            ),
        )
        .expect("newest segment");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let id = ToolSessionId::parse(format!("codex:{}:{native}", home_digest(adapter.home())))
            .expect("session ID");
        let read = adapter
            .read_session(&id)
            .expect("segmented history")
            .expect("session");
        let history = read.history.expect("history");
        let latest = history
            .messages
            .iter()
            .rev()
            .find(|message| {
                message.role == vibe_protocol::ConversationRole::Assistant
                    && message.native_turn_id.as_deref() == Some("turn-newest")
            })
            .expect("newest assistant");
        assert_eq!(latest.role, vibe_protocol::ConversationRole::Assistant);
        assert_eq!(latest.native_turn_id.as_deref(), Some("turn-newest"));
        assert!(latest.text.starts_with("[…较早内容已省略…]"));
        assert!(latest.text.ends_with('答'));
        assert!(latest.text.len() > 1024 * 1024 - 64);
    }

    #[test]
    fn corrupt_continuation_does_not_hide_a_known_good_base_rollout() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/10/13");
        fs::create_dir_all(&sessions).expect("session directory");
        let native = Uuid::new_v4();
        let segment = Uuid::new_v4();
        let mismatched_segment = Uuid::new_v4();
        fs::write(
            sessions.join(format!("rollout-base-{native}.jsonl")),
            format!(
                "{}\n{}\n",
                json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}}),
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"known good"}]}}),
            ),
        )
        .expect("base rollout");
        fs::write(
            sessions.join(format!("rollout-next-{native}_{segment}.jsonl")),
            b"{\"type\":\"session_meta\",\"payload\":",
        )
        .expect("partial continuation");
        fs::write(
            sessions.join(format!(
                "rollout-mismatched-{native}_{mismatched_segment}.jsonl"
            )),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":mismatched_segment,"cwd":directory.path()}})
            ),
        )
        .expect("mismatched continuation");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let listed = adapter
            .discover_active_sessions(&HashSet::from([native]))
            .expect("base remains discoverable");
        assert_eq!(listed.len(), 1);
        let read = adapter
            .read_session(&listed[0].id)
            .expect("base remains readable")
            .expect("session");
        assert_eq!(
            read.history.expect("history").messages[0].text,
            "known good"
        );
    }

    #[test]
    fn continuation_with_conflicting_verified_metadata_is_ambiguous() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/10/13");
        fs::create_dir_all(&sessions).expect("session directory");
        let native = Uuid::new_v4();
        let segment = Uuid::new_v4();
        fs::write(
            sessions.join(format!("rollout-base-{native}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path()}})
            ),
        )
        .expect("base rollout");
        fs::write(
            sessions.join(format!("rollout-next-{native}_{segment}.jsonl")),
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path().join("another-project")}})
            ),
        )
        .expect("conflicting continuation");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        assert!(matches!(
            adapter.discover_active_sessions(&HashSet::from([native])),
            Err(CodexError::AmbiguousSession)
        ));
        let id = ToolSessionId::parse(format!("codex:{}:{native}", home_digest(&home)))
            .expect("session ID");
        assert!(matches!(
            adapter.read_session(&id),
            Err(CodexError::AmbiguousSession)
        ));
    }

    #[test]
    fn cached_active_discovery_does_not_walk_history_for_an_empty_active_set() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        fs::create_dir_all(home.join("sessions")).expect("sessions");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let mut cache = CodexSessionDiscoveryCache::default();
        assert!(
            adapter
                .discover_active_sessions_cached(&HashSet::new(), &mut cache)
                .expect("empty discovery")
                .is_empty()
        );
        assert_eq!((cache.index_rebuilds, cache.file_parses), (0, 0));
    }

    #[test]
    fn active_discovery_excludes_native_subagents_but_preserves_main_sessions_and_history() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).expect("session directory");
        let sources = [
            (None, false),
            (Some(Value::Null), false),
            (Some(json!("cli")), false),
            (Some(json!("vscode")), false),
            (Some(json!("app-server")), false),
            (Some(json!("future_source")), false),
            (Some(json!({"future_source": {}})), false),
            (Some(json!("subagent")), true),
            (Some(json!({"subagent": "review"})), true),
            (Some(json!({"subagent": "compact"})), true),
            (
                Some(json!({"subagent": {"thread_spawn": {
                    "parent_thread_id": Uuid::new_v4(), "depth": 1,
                    "agent_path": "/root/review"
                }}})),
                true,
            ),
        ];
        let mut active = HashSet::new();
        let mut main = HashSet::new();
        for (source, is_subagent) in sources {
            let id = Uuid::new_v4();
            active.insert(id);
            if !is_subagent {
                main.insert(id);
            }
            // All records intentionally share one project. Text mentioning subagents is not
            // metadata, and neither a shared cwd nor a completed turn implies a child agent.
            let mut metadata = json!({"type": "session_meta", "payload": {
                "id": id, "cwd": directory.path()
            }});
            if let Some(source) = source {
                metadata["payload"]["source"] = source;
            }
            let message = json!({"type": "event_msg", "payload": {
                "type": "user_message", "message": "review subagent output"
            }});
            fs::write(
                sessions.join(format!("rollout-{id}.jsonl")),
                format!("{metadata}\n{message}\n"),
            )
            .expect("session");
        }
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let listed = adapter.discover_active_sessions(&active).expect("active");
        assert_eq!(
            listed
                .iter()
                .map(|session| session.native_id)
                .collect::<HashSet<_>>(),
            main
        );
        let all = adapter.discover_sessions().expect("raw discovery");
        assert_eq!(all.len(), active.len());
        for child in all.iter().filter(|session| session.is_subagent) {
            let read = adapter
                .read_session(&child.id)
                .expect("history")
                .expect("child");
            assert!(read.is_subagent);
            assert!(!read.history.expect("child history").messages.is_empty());
        }
    }

    #[test]
    fn forked_rollout_keeps_its_own_identity_beside_copied_parent_metadata() {
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).expect("session directory");
        let adapter = CodexAdapter::new(test_executable(directory.path()), &home).expect("adapter");
        let (fork, parent) = (Uuid::new_v4(), Uuid::new_v4());
        let meta = |id: Uuid, cwd: &Path, source: Value| json!({"type": "session_meta", "payload": {"id": id, "cwd": cwd, "source": source}});
        let own = meta(fork, directory.path(), json!("cli"));
        let copied = meta(parent, &home, json!({"subagent": "review"}));
        let path = sessions.join(format!("rollout-{fork}.jsonl"));
        let active = HashSet::from([fork]);
        fs::write(&path, format!("{own}\n{copied}\n")).expect("fork");
        let listed = adapter.discover_active_sessions(&active).expect("active");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].native_id, fork);
        assert_eq!(listed[0].working_directory, directory.path());
        assert!(!listed[0].is_subagent);
        // The header alone decides whose record this is.
        fs::write(&path, format!("{copied}\n{own}\n")).expect("foreign header");
        assert!(
            adapter
                .discover_active_sessions(&active)
                .expect("foreign header")
                .is_empty()
        );
    }

    #[test]
    fn subagent_filter_keeps_header_for_long_files_and_rejects_conflicting_active_identity() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).expect("session directory");
        let id = Uuid::new_v4();
        let metadata = json!({"type": "session_meta", "payload": {
            "id": id, "cwd": directory.path(), "source": {"subagent": "review"}
        }});
        let path = sessions.join(format!("rollout-{id}.jsonl"));
        fs::write(&path, format!("{metadata}\n{}", "{}\n".repeat(100_000)))
            .expect("long child record");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let active = HashSet::from([id]);
        assert!(
            adapter
                .discover_active_sessions(&active)
                .expect("active")
                .is_empty()
        );
        assert!(adapter.discover_sessions().expect("all")[0].is_subagent);
        let conflicting = json!({"type": "session_meta", "payload": {
            "id": id, "cwd": directory.path(), "source": "cli"
        }});
        fs::write(
            sessions.join(format!("duplicate-{id}.jsonl")),
            format!("{conflicting}\n"),
        )
        .expect("conflicting source");
        assert!(matches!(
            adapter.discover_active_sessions(&active),
            Err(CodexError::AmbiguousSession)
        ));
    }

    #[test]
    fn active_discovery_still_rejects_an_ambiguous_active_identity() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/09/16");
        fs::create_dir_all(&sessions).expect("session directory");
        let active = Uuid::new_v4();
        let record = format!(
            "{}\n{}\n",
            json!({
                "timestamp": "2026-09-16T10:00:00Z",
                "type": "session_meta",
                "payload": {"id": active, "cwd": directory.path()}
            }),
            json!({
                "timestamp": "2026-09-16T10:00:01Z",
                "type": "event_msg",
                "payload": {"type": "user_message", "message": "hello"}
            })
        );
        fs::write(
            sessions.join(format!("rollout-first-{active}.jsonl")),
            &record,
        )
        .expect("first active file");
        fs::write(
            sessions.join(format!("rollout-second-{active}.jsonl")),
            &record,
        )
        .expect("second active file");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        assert!(matches!(
            adapter.discover_active_sessions(&HashSet::from([active])),
            Err(CodexError::AmbiguousSession)
        ));
        assert!(matches!(
            adapter.discover_active_sessions_cached(
                &HashSet::from([active]),
                &mut CodexSessionDiscoveryCache::default()
            ),
            Err(CodexError::AmbiguousSession)
        ));
    }

    #[test]
    fn keeps_created_order_when_an_older_session_receives_new_messages() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let sessions = home.join("sessions/2026/09/16");
        fs::create_dir_all(&sessions).expect("sessions");
        let older = Uuid::new_v4();
        let newer = Uuid::new_v4();
        let write_session = |id: Uuid, created: &str, updated: &str| {
            fs::write(
                sessions.join(format!("rollout-{id}.jsonl")),
                format!(
                    "{}\n{}\n",
                    json!({"timestamp": created, "type": "session_meta", "payload": {"id": id, "cwd": directory.path()}}),
                    json!({"timestamp": updated, "type": "event_msg", "payload": {"type": "user_message", "message": "hello"}}),
                ),
            )
            .expect("session");
        };
        write_session(older, "2026-09-16T10:00:00Z", "2026-09-16T10:00:01Z");
        write_session(newer, "2026-09-16T11:00:00Z", "2026-09-16T11:00:01Z");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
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
            .open(sessions.join(format!("rollout-{older}.jsonl")))
            .expect("older session")
            .write_all(format!("{}\n", json!({"timestamp": "2026-09-16T12:00:00Z", "type": "event_msg", "payload": {"type": "user_message", "message": "new question"}})).as_bytes())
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

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn create_active_lock(path: &Path) -> fs::File {
        #[cfg(target_os = "macos")]
        {
            fs::File::create(path).expect("active lock")
        }
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;

            // Codex 0.158 keeps the writer lock open while allowing other shared opens. The
            // activity probe must therefore request an exclusive handle of its own instead of
            // relying on the writer denying all opens.
            const FILE_SHARE_READ: u32 = 0x0000_0001;
            const FILE_SHARE_WRITE: u32 = 0x0000_0002;
            const FILE_SHARE_DELETE: u32 = 0x0000_0004;
            fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .open(path)
                .expect("active lock")
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn active_session_ids_only_include_locks_currently_held_by_a_process() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let home = directory.path().join("codex-home");
        let lock_dir = home.join("thread-writer-locks");
        fs::create_dir_all(&lock_dir).expect("lock directory");
        let active = Uuid::new_v4();
        let stale = Uuid::new_v4();
        let active_lock = create_active_lock(&lock_dir.join(format!("{active}.lock")));
        fs::write(lock_dir.join(format!("{stale}.lock")), b"").expect("stale lock");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let ids = adapter.active_session_ids().expect("active IDs");
        assert!(ids.contains(&active));
        assert!(!ids.contains(&stale));
        assert_eq!(
            adapter
                .session_process(active)
                .expect("unique lock owner")
                .expect("owner")
                .process_id,
            std::process::id()
        );
        let second_active = Uuid::new_v4();
        let second_lock = create_active_lock(&lock_dir.join(format!("{second_active}.lock")));
        assert_eq!(
            adapter
                .session_writer_process(active)
                .unwrap()
                .unwrap()
                .process_id,
            std::process::id()
        );
        assert!(matches!(
            adapter.session_process(active),
            Err(CodexError::AmbiguousSession)
        ));
        drop(second_lock);
        drop(active_lock);
    }

    #[test]
    fn long_and_partially_written_sessions_remain_visible_without_hiding_neighbors() {
        let directory = tempdir().expect("temp");
        let executable = test_executable(directory.path());
        let home = directory.path().join("home");
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).expect("sessions");
        let native = Uuid::new_v4();
        let mut data = format!(
            "{}\n",
            json!({ "type": "session_meta", "payload": { "id": native, "cwd": directory.path() } })
        );
        data.push_str(
            &"x".repeat(usize::try_from(MAX_SESSION_LINE).expect("record cap fits in usize") + 1),
        );
        data.push('\n');
        writeln!(data, "{}", json!({ "type": "event_msg", "timestamp": "2026-09-20T01:00:00Z", "payload": { "type": "user_message", "message": "latest visible message" } })).expect("fixture record");
        data.push_str("{\"partial\":");
        fs::write(sessions.join(format!("rollout-{native}.jsonl")), data).expect("long fixture");
        fs::write(
            sessions.join(format!("rollout-{}.jsonl", Uuid::new_v4())),
            "corrupt\n",
        )
        .expect("bad neighbor");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        let listed = adapter
            .discover_sessions()
            .expect("list survives long and bad records");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].last_user_preview, "latest visible message");
        let read = adapter
            .read_session(&listed[0].id)
            .expect("target read")
            .expect("session");
        let history = read.history.expect("history");
        assert!(history.truncated);
        assert_eq!(history.messages[0].text, "latest visible message");
    }

    #[test]
    fn diagnostic_version_preserves_old_future_and_prerelease_labels() {
        for label in ["0.1.0", "9999.0.0", "0.154.0-alpha.1+custom"] {
            assert_eq!(
                parse_version(&format!("codex-cli {label}\n")).unwrap(),
                label
            );
        }
        assert_eq!(parse_version(""), Err(CodexError::InvalidVersion));
    }

    #[cfg(unix)]
    #[test]
    fn detects_no_daemon_support_from_help_output() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("home");
        fs::create_dir_all(&home).expect("home");
        let write_script = |name: &str, body: &str| {
            let path = directory.path().join(name);
            fs::write(&path, body).expect("script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("mode");
            path
        };
        let supported = write_script(
            "codex-no-daemon",
            "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then echo '  --no-daemon  Run without the shared background server'; exit 0; fi\nexit 1\n",
        );
        let unsupported = write_script(
            "codex-daemon-only",
            "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then echo 'Usage: codex'; exit 0; fi\nexit 1\n",
        );
        assert!(
            CodexAdapter::new(&supported, &home)
                .expect("adapter")
                .supports_no_daemon()
        );
        assert!(
            !CodexAdapter::new(&unsupported, &home)
                .expect("adapter")
                .supports_no_daemon()
        );
    }

    #[test]
    fn scripted_app_server_confirms_queue_stop_fork_and_turn_state() {
        let directory = tempdir().expect("temporary directory");
        let executable = scripted_codex(directory.path());
        let home = directory.path().join("codex-home");
        let adapter = CodexAdapter::new(executable, &home).expect("adapter");
        assert_eq!(adapter.version().expect("version"), "0.154.0");
        let mut server = adapter.connect().expect("connect");
        let thread_id = Uuid::new_v4();
        assert_eq!(
            server
                .enqueue(thread_id, "vibe-test-operation", "hello")
                .expect("enqueue"),
            "queued-1"
        );
        server.interrupt(thread_id, "turn-1").expect("interrupt");
        assert_ne!(
            server.fork(thread_id, "turn-1", true).expect("fork"),
            thread_id
        );
        assert_eq!(
            server
                .latest_turn(thread_id)
                .expect("turn")
                .expect("one turn")
                .status,
            CodexTurnStatus::InProgress
        );
    }

    #[test]
    fn installed_codex_initializes_with_a_temporary_home_when_available() {
        let Some(executable) = executable_on_path("codex") else {
            return;
        };
        let directory = tempdir().expect("temporary directory");
        let home = directory.path().join("isolated-codex-home");
        let adapter = CodexAdapter::new(executable, &home).expect("real adapter");
        let version = adapter.version().expect("real version");
        assert!(parse_version(&format!("codex-cli {version}")).is_ok());
        let _server = adapter.connect().expect("real isolated app-server");
        assert!(home.exists());
    }

    #[test]
    fn rejects_oversized_or_control_input() {
        assert!(validate_message("id", "hello").is_ok());
        assert_eq!(
            validate_message("id", "bad\u{7f}").expect_err("control"),
            CodexError::InvalidInput
        );
        assert_eq!(
            validate_message("id", &"x".repeat(MAX_MESSAGE_BYTES + 1)).expect_err("oversized"),
            CodexError::InvalidInput
        );
    }

    #[test]
    fn rejects_linked_codex_home() {
        let directory = tempdir().expect("temporary directory");
        let executable = test_executable(directory.path());
        let real_home = directory.path().join("real-home");
        let linked_home = directory.path().join("linked-home");
        fs::create_dir(&real_home).expect("real home");
        create_directory_link(&real_home, &linked_home);
        assert_eq!(
            CodexAdapter::new(executable, linked_home).expect_err("reject symlink"),
            CodexError::UnsafePath
        );
    }

    fn test_executable(directory: &Path) -> PathBuf {
        let path = directory.join("codex-placeholder");
        fs::write(&path, b"placeholder").expect("placeholder executable");
        path
    }

    #[cfg(unix)]
    fn scripted_codex(directory: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = directory.join("codex-test");
        fs::write(
            &path,
            r"#!/usr/bin/env python3
import json, os, sys, uuid
if '--version' in sys.argv:
    print('codex-cli 0.154.0')
    raise SystemExit(0)
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    method = request.get('method')
    if method == 'initialize':
        result = {'userAgent': 'codex-test', 'codexHome': os.environ['CODEX_HOME']}
    elif method == 'thread/queue/add':
        result = {'queuedSubmission': {'id': 'queued-1', 'clientUserMessageId': request['params']['clientUserMessageId']}}
    elif method == 'turn/interrupt':
        result = {}
    elif method == 'thread/fork':
        result = {'thread': {'id': str(uuid.uuid4())}}
    elif method == 'thread/turns/list':
        result = {'data': [{'id': 'turn-1', 'status': 'interrupted', 'completedAt': None}]}
    else:
        print(json.dumps({'id': request['id'], 'error': {'code': -32601}}), flush=True)
        continue
    print(json.dumps({'id': request['id'], 'result': result}), flush=True)
",
        )
        .expect("scripted codex");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).expect("script mode");
        path
    }

    #[cfg(target_os = "windows")]
    fn scripted_codex(directory: &Path) -> PathBuf {
        let script = directory.join("codex-test.js");
        fs::write(
            &script,
            r#"const readline = require("readline");
const { randomUUID } = require("crypto");
if (process.argv.includes("--version")) {
  console.log("codex-cli 0.154.0");
  process.exit(0);
}
const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
input.on("line", (line) => {
  const request = JSON.parse(line);
  if (request.id === undefined) return;
  let result;
  switch (request.method) {
    case "initialize": result = { userAgent: "codex-test", codexHome: process.env.CODEX_HOME }; break;
    case "thread/queue/add": result = { queuedSubmission: { id: "queued-1", clientUserMessageId: request.params.clientUserMessageId } }; break;
    case "turn/interrupt": result = {}; break;
    case "thread/fork": result = { thread: { id: randomUUID() } }; break;
    case "thread/turns/list": result = { data: [{ id: "turn-1", status: "interrupted", completedAt: null }] }; break;
    default:
      console.log(JSON.stringify({ id: request.id, error: { code: -32601 } }));
      return;
  }
  console.log(JSON.stringify({ id: request.id, result }));
});
"#,
        )
        .expect("scripted Codex JavaScript");
        let wrapper = directory.join("codex-test.cmd");
        fs::write(&wrapper, "@echo off\r\nnode \"%~dp0codex-test.js\" %*\r\n")
            .expect("scripted Codex wrapper");
        wrapper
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

    #[test]
    fn session_metadata_records_embedded_originator() {
        let directory = tempdir().expect("temporary directory");
        let native = Uuid::new_v4();
        let path = directory.path().join(format!("rollout-{native}.jsonl"));
        let originator = crate::embedded_terminal_originator("terminal-id", "generation-id");
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{
                    "id":native,
                    "cwd":directory.path(),
                    "originator":originator.clone()
                }})
            ),
        )
        .expect("fixture");
        let summary = parse_session_file(&path, "012345abcdef", None).expect("summary");
        assert_eq!(summary.originator.as_deref(), Some(originator.as_str()));
        assert!(crate::is_embedded_terminal_origin(
            summary.originator.as_deref()
        ));
    }

    #[test]
    fn ordinary_originators_are_not_embedded() {
        assert!(!crate::is_embedded_terminal_origin(Some("codex-tui")));
        assert!(!crate::is_embedded_terminal_origin(None));
    }
}
