//! Separate precise boundary for new owned engines; legacy terminal identity is not migrated.
use crate::{
    NativeProcessIdentity, NativeProcessSnapshot, PlatformError, PlatformErrorCode,
    TerminalTreeTermination, native_process_snapshot,
};
use nix::unistd::{Pid, getpgid, getsid};
use std::collections::{HashMap, HashSet};

pub(crate) struct OwnedProcessTree {
    root: NativeProcessIdentity,
    hangup_root: bool,
}

impl OwnedProcessTree {
    pub(crate) fn attach(root: NativeProcessIdentity) -> Result<Self, PlatformError> {
        let pid = Pid::from_raw(
            i32::try_from(root.process_id)
                .map_err(|_| PlatformError::unavailable("invalid owned process"))?,
        );
        if native_process_snapshot(root.process_id)?.identity != root
            || getsid(Some(pid)) != Ok(pid)
            || getpgid(Some(pid)) != Ok(pid)
            || native_process_snapshot(root.process_id)?.identity != root
        {
            return Err(PlatformError::unavailable("owned engine boundary changed"));
        }
        Ok(Self {
            root,
            hangup_root: false,
        })
    }

    pub(crate) fn attach_shell(root: NativeProcessIdentity) -> Result<Self, PlatformError> {
        let mut tree = Self::attach(root)?;
        tree.hangup_root = true;
        Ok(tree)
    }

    fn root_unchanged(&self) -> Result<bool, PlatformError> {
        match native_process_snapshot(self.root.process_id) {
            Ok(snapshot) => Ok(snapshot.identity == self.root),
            Err(error) if error.code == PlatformErrorCode::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn terminate(&self) -> Result<TerminalTreeTermination, PlatformError> {
        use nix::sys::signal::{Signal, kill};
        let mut tracked = HashMap::from([(self.root.process_id, self.root)]);
        let mut signalled = HashMap::new();
        let started = tokio::time::Instant::now();
        loop {
            if !self.root_unchanged()? {
                return Ok(TerminalTreeTermination::OutcomeUnknown);
            }
            let elapsed = started.elapsed();
            let force = elapsed >= std::time::Duration::from_secs(2);
            let allow_stuck_exiting = elapsed >= std::time::Duration::from_millis(2500);
            let members = self
                .members(&tracked, &signalled, allow_stuck_exiting)
                .await?;
            if !self.root_unchanged()? {
                return Ok(TerminalTreeTermination::OutcomeUnknown);
            }
            let Some(members) = members else {
                return Ok(TerminalTreeTermination::OutcomeUnknown);
            };
            if members.is_empty() {
                return Ok(TerminalTreeTermination::Confirmed);
            }
            for member in members {
                let identity = member.identity;
                tracked.insert(identity.process_id, identity);
                if signalled.get(&identity.process_id) == Some(&force) {
                    continue;
                }
                if !self.root_unchanged()? {
                    return Ok(TerminalTreeTermination::OutcomeUnknown);
                }
                // Last operation before kill rechecks the *microsecond* identity of every target.
                match native_process_snapshot(identity.process_id) {
                    Ok(snapshot) if snapshot.identity == identity => {}
                    Err(error) if error.code == PlatformErrorCode::NotFound => continue,
                    _ => return Ok(TerminalTreeTermination::OutcomeUnknown),
                }
                let raw = i32::try_from(identity.process_id)
                    .map_err(|_| PlatformError::unavailable("invalid owned member"))?;
                match kill(
                    Pid::from_raw(raw),
                    if force {
                        Signal::SIGKILL
                    } else if self.hangup_root && identity == self.root {
                        Signal::SIGHUP
                    } else {
                        Signal::SIGTERM
                    },
                ) {
                    Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
                    Err(_) => return Ok(TerminalTreeTermination::OutcomeUnknown),
                }
                signalled.insert(identity.process_id, force);
            }
            if started.elapsed() >= std::time::Duration::from_secs(5) {
                return Ok(TerminalTreeTermination::OutcomeUnknown);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn members(
        &self,
        tracked: &HashMap<u32, NativeProcessIdentity>,
        signalled: &HashMap<u32, bool>,
        allow_stuck_exiting: bool,
    ) -> Result<Option<Vec<NativeProcessSnapshot>>, PlatformError> {
        // ps supplies candidate PIDs and state hints only. Kernel generations, UID, parentage,
        // session and PROC_FLAG_INEXIT establish membership and exit confirmation.
        let output = tokio::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,uid=,stat="])
            .output()
            .await
            .map_err(|_| PlatformError::unavailable("list owned process candidates"))?;
        if !output.status.success() {
            return Err(PlatformError::unavailable("list owned process candidates"));
        }
        let mut snapshots = HashMap::new();
        let mut uninterruptible_exiting = HashSet::new();
        let mut included = HashSet::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            let pid = fields.next().and_then(|s| s.parse::<u32>().ok());
            // Darwin ps prints special UIDs such as nobody as -2.
            let uid = fields.next().and_then(|s| s.parse::<i64>().ok());
            let state = fields.next();
            let (Some(pid), Some(uid), Some(state)) = (pid, uid, state) else {
                return Ok(None);
            };
            if uid != i64::from(nix::unistd::getuid().as_raw()) {
                continue;
            }
            let snapshot = match native_process_snapshot(pid) {
                Ok(snapshot) => snapshot,
                Err(error) if error.code == PlatformErrorCode::NotFound => continue,
                Err(error) => return Err(error),
            };
            if let Some(previous) = tracked.get(&pid) {
                if *previous != snapshot.identity {
                    return Ok(None);
                }
                included.insert(pid);
            }
            if getsid(Some(Pid::from_raw(i32::try_from(pid).map_err(|_| {
                PlatformError::unavailable("invalid candidate PID")
            })?)))
            .is_ok_and(|session| u32::try_from(session.as_raw()).ok() == Some(self.root.process_id))
            {
                included.insert(pid);
            }
            if crate::terminal_tree::is_macos_uninterruptible_exiting(state) {
                uninterruptible_exiting.insert(pid);
            }
            snapshots.insert(pid, snapshot);
        }
        loop {
            let before = included.len();
            for (&pid, snapshot) in &snapshots {
                if included.contains(&snapshot.parent_process_id)
                    && let Some(parent) = snapshots.get(&snapshot.parent_process_id)
                    && native_process_snapshot(parent.identity.process_id)
                        .is_ok_and(|current| current.identity == parent.identity)
                {
                    included.insert(pid);
                }
            }
            if before == included.len() {
                break;
            }
        }
        let mut members: Vec<_> = snapshots
            .into_values()
            .filter(|snapshot| {
                let pid = snapshot.identity.process_id;
                if !included.contains(&pid) {
                    return false;
                }
                // ADR0421: after SIGKILL + grace, skip processes confirmed by both ps UE and kernel
                // PROC_FLAG_INEXIT as irreversibly stuck in kernel exit.
                if allow_stuck_exiting
                    && uninterruptible_exiting.contains(&pid)
                    && signalled.get(&pid) == Some(&true)
                    && crate::native_process::macos_process_in_exit(pid)
                {
                    return false;
                }
                true
            })
            .collect();
        members.sort_by_key(|snapshot| snapshot.identity == self.root);
        Ok(Some(members))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn changed_microsecond_never_signals_the_live_process() {
        let mut child = tokio::process::Command::new("/bin/sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let identity = native_process_snapshot(child.id().unwrap())
            .unwrap()
            .identity;
        let invalid = NativeProcessIdentity {
            started_at_us: identity.started_at_us + 1,
            ..identity
        };
        let boundary = OwnedProcessTree {
            root: invalid,
            hangup_root: false,
        };
        assert_eq!(
            boundary.terminate().await.unwrap(),
            TerminalTreeTermination::OutcomeUnknown
        );
        assert!(child.try_wait().unwrap().is_none());
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[tokio::test]
    async fn native_owned_boundary_terminates_its_live_children() {
        let mut child = tokio::process::Command::new("/usr/bin/python3")
            .args(["-c", "import os,time; os.setsid(); time.sleep(30)"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let boundary = loop {
            let identity = native_process_snapshot(child.id().unwrap())
                .unwrap()
                .identity;
            if let Ok(boundary) = OwnedProcessTree::attach(identity) {
                break boundary;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        let result = boundary.terminate().await;
        let _ = child.kill().await;
        child.wait().await.unwrap();
        assert_eq!(result.unwrap(), TerminalTreeTermination::Confirmed);
    }

    #[tokio::test]
    async fn simultaneous_owned_boundaries_survive_unrelated_process_churn() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let stopping = Arc::new(AtomicBool::new(false));
        let mut unrelated = tokio::process::Command::new("/bin/sleep")
            .arg("300")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let signal = Arc::clone(&stopping);
        let churn = tokio::spawn(async move {
            while !signal.load(Ordering::Relaxed) {
                let _ = tokio::process::Command::new("/usr/bin/true").status().await;
            }
        });
        let mut failures = Vec::new();
        for round in 0..20 {
            let mut children = Vec::new();
            let mut boundaries = Vec::new();
            for _ in 0..2 {
                let child = tokio::process::Command::new("/usr/bin/python3")
                    .args(["-c", "import os,subprocess,time; os.setsid(); subprocess.Popen(['/bin/sleep','30']); time.sleep(30)"])
                    .kill_on_drop(true).spawn().unwrap();
                let boundary = loop {
                    let identity = native_process_snapshot(child.id().unwrap())
                        .unwrap()
                        .identity;
                    if let Ok(boundary) = OwnedProcessTree::attach(identity) {
                        break boundary;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                };
                children.push(child);
                boundaries.push(boundary);
            }
            let (left, right) = tokio::join!(boundaries[0].terminate(), boundaries[1].terminate());
            for (index, result) in [left, right].into_iter().enumerate() {
                if !matches!(result, Ok(TerminalTreeTermination::Confirmed)) {
                    failures.push(format!("round {round} boundary {index}: {result:?}"));
                    // Inspect the same exactly held boundary again solely for fixture cleanup.
                    let cleanup = boundaries[index].terminate().await;
                    assert!(
                        matches!(cleanup, Ok(TerminalTreeTermination::Confirmed)),
                        "{cleanup:?}"
                    );
                }
            }
            for child in &mut children {
                child.wait().await.unwrap();
            }
            assert!(
                unrelated.try_wait().unwrap().is_none(),
                "unrelated process was signalled"
            );
        }
        stopping.store(true, Ordering::Relaxed);
        churn.await.unwrap();
        unrelated.kill().await.unwrap();
        unrelated.wait().await.unwrap();
        // Unknown is a valid conservative first outcome. Keep it visible for admission diagnosis.
        eprintln!(
            "first boundary outcomes not confirmed: {}\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
