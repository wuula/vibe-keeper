//! ADR0518: keeps Vibe Keeper's private state directory from accumulating regenerable data.
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// A Codex config Home untouched this long drops its regenerable caches.
pub(super) const IDLE_HOME_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// A daemon release written this recently may still be installing; never remove it.
const FRESH_RELEASE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Delay after Service start, then interval, of the cache pass.
const CACHE_PASS_DELAY: Duration = Duration::from_secs(120);
const CACHE_PASS_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TRASH_PREFIX: &str = ".vk-trash-";
/// ADR0524: ended built-in terminals are kept this long, and at most this many.
const ENDED_TERMINAL_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_ENDED_TERMINALS: usize = 1000;

/// ADR0357 removed the Codex terminal integration and current-config switching; their private
/// files are never read again. Empty backup directories only are removed; anything unexpected
/// (links, non-empty backups, other names) stays untouched.
pub(super) fn remove_retired_codex_integration(state_root: &Path) {
    for name in ["codex-launch", "codex-fallback", "codex-views"] {
        let path = state_root.join(name);
        if real_directory(&path) {
            let _ = fs::remove_dir_all(&path);
        }
    }
    for name in ["codex-shell.json", "codex-shell.lock"] {
        let path = state_root.join(name);
        if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file()) {
            let _ = fs::remove_file(&path);
        }
    }
    let Ok(entries) = fs::read_dir(state_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(hash) = name
            .to_str()
            .and_then(|name| name.strip_prefix("codex-shell-backup-"))
        else {
            continue;
        };
        if hash.len() == 64
            && hash
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            && real_directory(&entry.path())
        {
            // `remove_dir` refuses non-empty directories, so a real backup is never lost.
            let _ = fs::remove_dir(entry.path());
        }
    }
}

/// What one cache pass removed, for logs and tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct CachePass {
    pub(super) old_releases: usize,
    pub(super) idle_caches: usize,
}

/// Removes regenerable Codex data from retained config Homes that no process holds open:
/// superseded app-server daemon releases always, and `.tmp`/`packages` of Homes idle for
/// [`IDLE_HOME_AGE`]. Sessions, logs, state databases and configuration are never touched.
/// Each target is renamed aside first, so a tool starting meanwhile sees it absent, not partial.
pub(super) fn prune_codex_home_caches(
    homes: &[PathBuf],
    in_use: &HashSet<PathBuf>,
    now: SystemTime,
) -> CachePass {
    let mut pass = CachePass::default();
    for home in homes {
        if in_use.contains(home) || !real_directory(home) {
            continue;
        }
        remove_leftover_trash(home);
        let idle = newest_activity(home)
            .and_then(|newest| now.duration_since(newest).ok())
            .is_some_and(|age| age >= IDLE_HOME_AGE);
        if idle {
            for name in [".tmp", "packages"] {
                if discard(home, &home.join(name)) {
                    pass.idle_caches += 1;
                }
            }
            continue;
        }
        pass.old_releases += prune_old_releases(home, now);
    }
    pass
}

fn prune_old_releases(home: &Path, now: SystemTime) -> usize {
    let daemon = home.join("packages").join("app-server-daemon");
    let releases = daemon.join("releases");
    if ![home.join("packages"), daemon.clone(), releases.clone()]
        .iter()
        .all(|path| real_directory(path))
    {
        return 0;
    }
    // Only the `current` link names the release in use; without it nothing is provably old.
    let Some(current) = fs::read_link(daemon.join("current"))
        .ok()
        .and_then(|target| target.file_name().map(ToOwned::to_owned))
    else {
        return 0;
    };
    let Ok(entries) = fs::read_dir(&releases) else {
        return 0;
    };
    let mut candidates: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_name() != current)
        .filter(|entry| real_directory(&entry.path()))
        .filter_map(|entry| Some((modified(&entry.path())?, entry.path())))
        .collect();
    let current_modified = modified(&releases.join(&current));
    // Never remove a release newer than the current one: it may be an update in progress.
    candidates.retain(|(at, _)| {
        current_modified.is_some_and(|current| *at < current)
            && now
                .duration_since(*at)
                .is_ok_and(|age| age >= FRESH_RELEASE_AGE)
    });
    candidates
        .into_iter()
        .filter(|(_, path)| discard(home, path))
        .count()
}

/// Newest modification time among a Home's own files, ignoring the regenerable caches.
fn newest_activity(home: &Path) -> Option<SystemTime> {
    fn walk(path: &Path, depth: usize, newest: &mut Option<SystemTime>, budget: &mut usize) {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let name = entry.file_name();
            if depth == 0 && (name == ".tmp" || name == "packages") {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if let Ok(at) = metadata.modified() {
                *newest = Some(newest.map_or(at, |current: SystemTime| current.max(at)));
            }
            if metadata.is_dir() && depth < 4 && !entry.file_type().is_ok_and(|t| t.is_symlink()) {
                walk(&entry.path(), depth + 1, newest, budget);
            }
        }
    }
    let mut newest = None;
    // Bounded: a pathological Home counts as active rather than costing an unbounded walk.
    let mut budget = 20_000;
    walk(home, 0, &mut newest, &mut budget);
    (budget > 0).then_some(newest).flatten()
}

/// Renames `target` (a real directory inside `home`) aside, then deletes it.
fn discard(home: &Path, target: &Path) -> bool {
    if !target.starts_with(home) || !real_directory(target) {
        return false;
    }
    let trash = home.join(format!("{TRASH_PREFIX}{}", uuid::Uuid::new_v4()));
    if fs::rename(target, &trash).is_err() {
        return false;
    }
    let _ = fs::remove_dir_all(&trash);
    true
}

/// A previous pass may have stopped between rename and delete.
fn remove_leftover_trash(home: &Path) {
    let Ok(entries) = fs::read_dir(home) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(TRASH_PREFIX))
            && real_directory(&entry.path())
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_dir())
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::symlink_metadata(path).ok()?.modified().ok()
}

/// Runs [`super::ServiceState::prune_config_home_caches`] shortly after start, then daily.
pub(super) fn spawn_worker(
    state: std::sync::Arc<super::ServiceState>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(CACHE_PASS_DELAY).await;
        let mut tick = tokio::time::interval(CACHE_PASS_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            state.prune_ended_terminals();
            state.prune_config_home_caches().await;
        }
    })
}

impl super::ServiceState {
    /// Removes ended terminals past retention (ADR0524); storage keeps every protected kind.
    pub(super) fn prune_ended_terminals(&self) {
        let Ok(now) = super::unix_time_millis() else {
            return;
        };
        let retention = u64::try_from(ENDED_TERMINAL_RETENTION.as_millis()).unwrap_or(u64::MAX);
        let Ok(cutoff) = i64::try_from(now.saturating_sub(retention)) else {
            return;
        };
        if let Ok(database) = self.database.lock() {
            let _ = vibe_storage::TerminalRepository::new(&database)
                .prune_ended(cutoff, MAX_ENDED_TERMINALS);
        }
    }

    /// One background pass over retained Codex config Homes (ADR0518). Skips everything when
    /// open files cannot be inspected, so a live tool's files are never removed.
    pub(super) async fn prune_config_home_caches(&self) {
        let Ok(homes) = self
            .model_config_files
            .homes(vibe_protocol::ToolKind::Codex)
        else {
            return;
        };
        let Some(root) = homes
            .first()
            .and_then(|home| home.parent())
            .map(Path::to_path_buf)
        else {
            return;
        };
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(in_use) = vibe_platform::open_paths_under(&root) {
                prune_codex_home_caches(&homes, &in_use, SystemTime::now());
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_age(path: &Path, age: Duration) {
        let at = SystemTime::now() - age;
        let file = fs::File::options()
            .read(true)
            .open(path)
            .expect("open for times");
        file.set_times(fs::FileTimes::new().set_modified(at))
            .expect("set modified");
    }

    fn release(home: &Path, version: &str, age: Duration) -> PathBuf {
        let path = home
            .join("packages/app-server-daemon/releases")
            .join(version);
        fs::create_dir_all(path.join("bin")).expect("release");
        fs::write(path.join("bin/codex"), b"binary").expect("binary");
        set_age(&path, age);
        path
    }

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    #[cfg(unix)]
    #[test]
    fn active_home_keeps_current_and_newer_releases_and_drops_only_old_ones() {
        let root = tempfile::tempdir().expect("root");
        let home = root.path().join("home");
        fs::create_dir_all(&home).expect("home");
        fs::write(home.join("logs_2.sqlite"), b"log").expect("recent activity");
        let old = release(&home, "0.171.0", 9 * DAY);
        let current = release(&home, "0.172.0", 5 * DAY);
        let updating = release(&home, "0.173.0", 2 * DAY);
        let older_but_fresh = release(&home, "0.170.0", Duration::from_secs(60));
        std::os::unix::fs::symlink(&current, home.join("packages/app-server-daemon/current"))
            .expect("current link");
        fs::create_dir_all(home.join(".tmp/plugins")).expect("plugin cache");

        let pass = prune_codex_home_caches(
            std::slice::from_ref(&home),
            &HashSet::new(),
            SystemTime::now(),
        );
        assert_eq!(
            pass,
            CachePass {
                old_releases: 1,
                idle_caches: 0
            }
        );
        assert!(!old.exists());
        assert!(current.exists() && updating.exists() && older_but_fresh.exists());
        // A recently used Home keeps its plugin cache.
        assert!(home.join(".tmp/plugins").exists());
    }

    #[cfg(unix)]
    #[test]
    fn idle_home_drops_caches_but_keeps_history_and_config() {
        let root = tempfile::tempdir().expect("root");
        let home = root.path().join("home");
        fs::create_dir_all(home.join("sessions/2026/11/01")).expect("sessions");
        let history = home.join("sessions/2026/11/01/rollout.jsonl");
        fs::write(&history, b"{}").expect("history");
        fs::write(home.join("config.toml"), b"model = 'x'").expect("config");
        fs::create_dir_all(home.join(".tmp/plugins")).expect("plugin cache");
        release(&home, "0.172.0", 20 * DAY);
        for path in [
            history.clone(),
            home.join("sessions/2026/11/01"),
            home.join("sessions/2026/11"),
            home.join("sessions/2026"),
            home.join("sessions"),
            home.join("config.toml"),
        ] {
            set_age(&path, 20 * DAY);
        }

        let pass = prune_codex_home_caches(
            std::slice::from_ref(&home),
            &HashSet::new(),
            SystemTime::now(),
        );
        assert_eq!(pass.idle_caches, 2);
        assert!(!home.join(".tmp").exists() && !home.join("packages").exists());
        assert!(history.exists() && home.join("config.toml").exists());
        let leftovers: Vec<_> = fs::read_dir(&home)
            .expect("home")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(TRASH_PREFIX)
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn homes_in_use_or_linked_are_never_touched() {
        let root = tempfile::tempdir().expect("root");
        let home = root.path().join("home");
        fs::create_dir_all(home.join(".tmp/plugins")).expect("plugin cache");
        release(&home, "0.172.0", 20 * DAY);
        set_age(&home, 20 * DAY);
        let in_use = HashSet::from([home.clone()]);
        let pass = prune_codex_home_caches(std::slice::from_ref(&home), &in_use, SystemTime::now());
        assert_eq!(pass, CachePass::default());
        assert!(home.join(".tmp/plugins").exists());

        // A linked cache directory is never followed or removed.
        let outside = root.path().join("outside");
        fs::create_dir_all(&outside).expect("outside");
        fs::write(outside.join("keep"), b"x").expect("outside file");
        let linked = root.path().join("linked");
        fs::create_dir_all(&linked).expect("linked home");
        fs::write(linked.join("config.toml"), b"x").expect("idle activity");
        std::os::unix::fs::symlink(&outside, linked.join(".tmp")).expect("linked cache");
        prune_codex_home_caches(
            std::slice::from_ref(&linked),
            &HashSet::new(),
            SystemTime::now() + IDLE_HOME_AGE * 2,
        );
        assert!(outside.join("keep").exists() && linked.join(".tmp").exists());
    }

    #[test]
    fn retired_codex_integration_files_are_removed_but_real_backups_stay() {
        let root = tempfile::tempdir().expect("root");
        let state = root.path();
        let hash = "a".repeat(64);
        fs::create_dir_all(state.join("codex-launch").join(&hash)).expect("launch");
        fs::write(
            state.join("codex-launch").join(&hash).join("vibe-keeper"),
            b"x",
        )
        .expect("helper");
        fs::create_dir_all(state.join("codex-fallback")).expect("fallback");
        fs::create_dir_all(state.join("codex-views")).expect("views");
        fs::write(state.join("codex-shell.json"), b"{}").expect("shell record");
        fs::write(state.join("codex-shell.lock"), b"").expect("shell lock");
        let empty = state.join(format!("codex-shell-backup-{hash}"));
        fs::create_dir_all(&empty).expect("empty backup");
        let kept = state.join(format!("codex-shell-backup-{}", "b".repeat(64)));
        fs::create_dir_all(&kept).expect("non-empty backup");
        fs::write(kept.join(".zshrc"), b"user content").expect("backup content");
        fs::create_dir_all(state.join("model-configs")).expect("current data");

        remove_retired_codex_integration(state);
        for gone in [
            "codex-launch",
            "codex-fallback",
            "codex-views",
            "codex-shell.json",
            "codex-shell.lock",
        ] {
            assert!(!state.join(gone).exists(), "{gone}");
        }
        assert!(!empty.exists());
        assert!(kept.join(".zshrc").exists());
        assert!(state.join("model-configs").exists());
    }

    #[tokio::test]
    async fn ended_terminals_past_retention_are_pruned_by_the_service_pass() {
        use vibe_storage::{NewTerminal, TerminalBackend, TerminalRepository, TerminalState};
        let temporary = tempfile::tempdir().unwrap();
        let config = super::super::ServiceConfig::isolated(
            temporary.path().join("state"),
            vibe_platform::LocalEndpoint::parse("storage-cleanup-terminals").unwrap(),
        );
        let server = super::super::ServiceServer::bind(
            std::sync::Arc::new(vibe_platform::testing::FakePlatform::new()),
            &config,
        )
        .await
        .unwrap();
        let ended = |database: &vibe_storage::Database| {
            let terminals = TerminalRepository::new(database);
            let id = vibe_protocol::TerminalId::new();
            let created = terminals
                .create_with_host(&NewTerminal {
                    terminal_id: id,
                    host_generation: vibe_protocol::HostGeneration::new(),
                    backend: TerminalBackend::ManagedHost,
                    endpoint: "test-host".into(),
                    process_id: Some(4_294_967_000),
                    process_started_at: Some(1),
                    display_name: "Shell".into(),
                    working_directory: "/".into(),
                    command: "sh".into(),
                })
                .unwrap();
            terminals
                .update_state(id, created.revision, TerminalState::Ended)
                .unwrap();
            id
        };
        let (old, fresh) = {
            let database = server.state.database.lock().unwrap();
            (ended(&database), ended(&database))
        };
        let inspection = rusqlite::Connection::open(config.database_path()).unwrap();
        let ended_days_ago = |days: i64| {
            let millis = i64::try_from(super::super::unix_time_millis().unwrap()).unwrap();
            millis - days * 86_400_000
        };
        inspection
            .execute(
                "UPDATE terminals SET updated_at_ms=?1 WHERE terminal_id=?2",
                rusqlite::params![ended_days_ago(31), old.to_string()],
            )
            .unwrap();
        inspection
            .execute(
                "UPDATE terminals SET updated_at_ms=?1 WHERE terminal_id=?2",
                rusqlite::params![ended_days_ago(29), fresh.to_string()],
            )
            .unwrap();

        server.state.prune_ended_terminals();
        let database = server.state.database.lock().unwrap();
        let terminals = TerminalRepository::new(&database);
        assert!(terminals.get(old).is_err());
        assert!(terminals.get(fresh).is_ok());
    }
}
