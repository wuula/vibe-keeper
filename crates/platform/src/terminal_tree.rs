//! Platform-owned boundary for terminating a whole embedded-terminal process tree.
//!
//! The Host may only end a terminal through this module. It must never guess a tree from
//! process names, working directories, timestamps or output text. When the boundary cannot be
//! established the operation degrades to [`TerminalTreeTermination::OutcomeUnknown`] instead of
//! claiming success.

use crate::{PlatformError, ProcessIdentity};

/// Result of a requested whole-tree termination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalTreeTermination {
    /// The complete terminal tree is confirmed gone.
    Confirmed,
    /// The exact tree boundary or its final state could not be confirmed.
    OutcomeUnknown,
}

/// A platform-owned guard attached to a freshly spawned shell-first PTY root.
///
/// The guard retains the verified root identity and native session or Job Object boundary.
pub struct TerminalTreeGuard {
    shell: ProcessIdentity,
    #[cfg(target_os = "macos")]
    precise: Option<crate::owned_process_tree::OwnedProcessTree>,
    #[cfg(target_os = "windows")]
    job: Option<JobHandle>,
}

impl TerminalTreeGuard {
    /// Attaches a termination boundary to a freshly spawned shell process.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error when the process id is invalid or, on Windows, when the
    /// Job Object cannot be created or assigned. Callers must treat an error as "tree boundary
    /// unavailable" and never fall back to name-based termination.
    pub async fn attach(shell: ProcessIdentity) -> Result<Self, PlatformError> {
        if shell.process_id == 0 || shell.started_at == 0 {
            return Err(invalid_input("terminal shell process id is invalid"));
        }
        if crate::process_identity(shell.process_id).await? != shell {
            return Err(PlatformError::unavailable(
                "terminal shell identity changed",
            ));
        }
        #[cfg(target_os = "windows")]
        {
            Ok(Self {
                shell,
                job: Some(JobHandle::create_and_assign(shell.process_id)?),
            })
        }
        #[cfg(target_os = "macos")]
        {
            use nix::unistd::{Pid, getpgid, getsid};
            let raw = i32::try_from(shell.process_id)
                .map_err(|_| invalid_input("invalid terminal shell process"))?;
            let pid = Pid::from_raw(raw);
            if getpgid(Some(pid)) != Ok(pid) || getsid(Some(pid)) != Ok(pid) {
                return Err(PlatformError::unavailable(
                    "terminal shell is not a session leader",
                ));
            }
            Ok(Self {
                shell,
                precise: None,
            })
        }
    }

    /// Attaches a microsecond boundary for new-route shells without changing legacy tokens.
    /// # Errors
    /// Returns unsupported or unverifiable process/session errors, never a legacy fallback.
    #[cfg_attr(not(target_os = "macos"), allow(clippy::unused_async))]
    pub async fn attach_precise(shell: ProcessIdentity) -> Result<Self, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let native = crate::native_process_snapshot(shell.process_id)?.identity;
            let mut guard = Self::attach(shell).await?;
            let precise = crate::owned_process_tree::OwnedProcessTree::attach_shell(native)?;
            if crate::native_process_snapshot(shell.process_id)?.identity != native {
                return Err(PlatformError::unavailable("precise shell identity changed"));
            }
            guard.precise = Some(precise);
            Ok(guard)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = shell;
            Err(PlatformError::unavailable(
                "precise terminal boundary unsupported",
            ))
        }
    }

    /// Terminates the whole tree rooted at the exact verified shell identity.
    ///
    /// # Errors
    ///
    /// Returns a safe platform error when identity verification or a native operation fails in a
    /// way that cannot be mapped to a confirmed or unknown outcome.
    pub async fn terminate(
        &self,
        shell: ProcessIdentity,
    ) -> Result<TerminalTreeTermination, PlatformError> {
        if shell != self.shell {
            return Ok(TerminalTreeTermination::OutcomeUnknown);
        }
        #[cfg(target_os = "macos")]
        {
            if let Some(precise) = &self.precise {
                return precise.terminate().await;
            }
            terminate_macos(shell).await
        }
        #[cfg(target_os = "windows")]
        {
            terminate_windows(shell, self.job.as_ref()).await
        }
    }
}

#[cfg(target_os = "macos")]
const STUCK_EXITING_GRACE: std::time::Duration = std::time::Duration::from_millis(2500);

/// Matches macOS `ps` states that are simultaneously uninterruptible (`U`) and irreversibly
/// trying to exit (`E`, i.e. kernel `P_WEXIT`). A live uninterruptible process (`U` without `E`)
/// is never matched (ADR0421).
#[cfg(target_os = "macos")]
pub(crate) fn is_macos_uninterruptible_exiting(state: &str) -> bool {
    state.contains('U') && state.contains('E')
}

#[cfg(target_os = "macos")]
async fn terminate_macos(shell: ProcessIdentity) -> Result<TerminalTreeTermination, PlatformError> {
    use nix::{
        sys::signal::{Signal, kill},
        unistd::Pid,
    };

    match crate::process_identity(shell.process_id).await {
        Ok(current) if current == shell => {}
        Ok(_) => return Ok(TerminalTreeTermination::OutcomeUnknown),
        Err(error) if error.code == crate::PlatformErrorCode::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut tracked = std::collections::HashMap::from([(shell.process_id, shell)]);
    let started = tokio::time::Instant::now();
    let mut signalled = std::collections::HashMap::new();
    loop {
        match crate::process_identity(shell.process_id).await {
            Ok(current) if current == shell => {}
            Ok(_) => return Ok(TerminalTreeTermination::OutcomeUnknown),
            Err(error) if error.code == crate::PlatformErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
        let elapsed = started.elapsed();
        let force = elapsed >= std::time::Duration::from_secs(2);
        let allow_stuck_exiting = elapsed >= STUCK_EXITING_GRACE;
        let members =
            macos_members(shell.process_id, &tracked, &signalled, allow_stuck_exiting).await?;
        if members.is_empty() {
            return Ok(TerminalTreeTermination::Confirmed);
        }
        for member in members {
            if tracked
                .get(&member.process_id)
                .is_some_and(|previous| *previous != member)
            {
                return Ok(TerminalTreeTermination::OutcomeUnknown);
            }
            tracked.insert(member.process_id, member);
            if signalled.get(&member.process_id) == Some(&force) {
                continue;
            }
            match crate::process_identity(member.process_id).await {
                Ok(current) if current == member => {}
                Err(error) if error.code == crate::PlatformErrorCode::NotFound => continue,
                _ => return Ok(TerminalTreeTermination::OutcomeUnknown),
            }
            let raw = i32::try_from(member.process_id)
                .map_err(|_| invalid_input("invalid terminal member"))?;
            let signal = if force {
                Signal::SIGKILL
            } else if member == shell {
                // Interactive shells may ignore TERM. An explicit terminal close is a hangup.
                Signal::SIGHUP
            } else {
                Signal::SIGTERM
            };
            match kill(Pid::from_raw(raw), signal) {
                Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
                Err(_) => return Ok(TerminalTreeTermination::OutcomeUnknown),
            }
            signalled.insert(member.process_id, force);
        }
        if started.elapsed() >= std::time::Duration::from_secs(5) {
            return Ok(TerminalTreeTermination::OutcomeUnknown);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[cfg(target_os = "macos")]
async fn macos_members(
    session: u32,
    tracked: &std::collections::HashMap<u32, ProcessIdentity>,
    signalled: &std::collections::HashMap<u32, bool>,
    allow_stuck_exiting: bool,
) -> Result<Vec<ProcessIdentity>, PlatformError> {
    use nix::unistd::{Pid, getsid};
    let output = tokio::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,stat="])
        .output()
        .await
        .map_err(|_| PlatformError::unavailable("snapshot terminal processes"))?;
    if !output.status.success() {
        return Err(PlatformError::unavailable("snapshot terminal processes"));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut rows = Vec::new();
    let mut included: std::collections::HashSet<u32> = tracked.keys().copied().collect();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let process_id = fields.next().and_then(|value| value.parse::<u32>().ok());
        let parent = fields.next().and_then(|value| value.parse::<u32>().ok());
        let state = fields.next();
        let (Some(process_id), Some(parent), Some(state)) = (process_id, parent, state) else {
            return Err(PlatformError::unavailable("read terminal process snapshot"));
        };
        if let Ok(raw) = i32::try_from(process_id)
            && getsid(Some(Pid::from_raw(raw)))
                .is_ok_and(|identity| u32::try_from(identity.as_raw()).ok() == Some(session))
        {
            included.insert(process_id);
        }
        rows.push((
            process_id,
            parent,
            state.contains('Z'),
            is_macos_uninterruptible_exiting(state),
        ));
    }
    loop {
        let before = included.len();
        for (process_id, parent, _, _) in &rows {
            if included.contains(parent) {
                included.insert(*process_id);
            }
        }
        if included.len() == before {
            break;
        }
    }
    let mut members = Vec::new();
    for (process_id, _, zombie, uninterruptible_exiting) in rows {
        if !included.contains(&process_id) || zombie {
            continue;
        }
        // ADR0421: a process already sent SIGKILL that remains in kernel UE + PROC_FLAG_INEXIT
        // after the post-kill grace window cannot resume user code or respond to signals.
        if allow_stuck_exiting
            && uninterruptible_exiting
            && signalled.get(&process_id) == Some(&true)
            && crate::native_process::macos_process_in_exit(process_id)
        {
            continue;
        }
        match crate::process_identity(process_id).await {
            Ok(identity) => members.push(identity),
            Err(error) if error.code == crate::PlatformErrorCode::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    members.sort_by_key(|member| member.process_id == session);
    Ok(members)
}

#[cfg(target_os = "windows")]
async fn terminate_windows(
    shell: ProcessIdentity,
    job: Option<&JobHandle>,
) -> Result<TerminalTreeTermination, PlatformError> {
    let Some(job) = job else {
        return Ok(TerminalTreeTermination::OutcomeUnknown);
    };
    match crate::process_identity(shell.process_id).await {
        Ok(current) if current == shell => {}
        Ok(_) => return Ok(TerminalTreeTermination::OutcomeUnknown),
        Err(error) if error.code == crate::PlatformErrorCode::NotFound => {}
        Err(error) => return Err(error),
    }
    job.terminate()?;
    for _ in 0..40 {
        if job.active_processes()? == 0 {
            return Ok(TerminalTreeTermination::Confirmed);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Ok(TerminalTreeTermination::OutcomeUnknown)
}

#[cfg(target_os = "windows")]
struct JobHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl JobHandle {
    #[allow(unsafe_code)]
    fn create_and_assign(process_id: u32) -> Result<Self, PlatformError> {
        use std::mem::size_of;
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            System::JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            System::Threading::{
                OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
                PROCESS_TERMINATE,
            },
        };

        // SAFETY: null attributes and name request an unnamed job owned by this process.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(PlatformError::unavailable(
                "create terminal job object failed",
            ));
        }
        let guard = Self(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job handle is live and the correctly sized limit struct is fully initialized.
        let configured = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                    .map_err(|_| PlatformError::unavailable("job limit size"))?,
            )
        };
        if configured == 0 {
            return Err(PlatformError::unavailable(
                "configure terminal job object failed",
            ));
        }
        // SAFETY: opening the exact just-spawned process for job assignment only.
        let process = unsafe {
            OpenProcess(
                PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                process_id,
            )
        };
        if process.is_null() {
            return Err(PlatformError::unavailable(
                "open terminal shell process failed",
            ));
        }
        // SAFETY: both handles are live; the process handle is closed exactly once below.
        let assigned = unsafe { AssignProcessToJobObject(job, process) };
        // SAFETY: this function owns the process handle and closes it once.
        unsafe { CloseHandle(process) };
        if assigned == 0 {
            return Err(PlatformError::unavailable(
                "assign terminal shell to job object failed",
            ));
        }
        Ok(guard)
    }

    #[allow(unsafe_code)]
    fn terminate(&self) -> Result<(), PlatformError> {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: the guard uniquely owns a live job handle and termination takes no buffers.
        let terminated = unsafe { TerminateJobObject(self.0, 1) };
        if terminated == 0 {
            return Err(PlatformError::unavailable(
                "terminate terminal job object failed",
            ));
        }
        Ok(())
    }

    #[allow(unsafe_code)]
    fn active_processes(&self) -> Result<u32, PlatformError> {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
            QueryInformationJobObject,
        };
        let mut information = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let queried = unsafe {
            QueryInformationJobObject(
                self.0,
                JobObjectBasicAccountingInformation,
                (&raw mut information).cast(),
                u32::try_from(std::mem::size_of_val(&information))
                    .map_err(|_| invalid_input("job accounting size"))?,
                std::ptr::null_mut(),
            )
        };
        if queried == 0 {
            return Err(PlatformError::unavailable("query terminal job processes"));
        }
        Ok(information.ActiveProcesses)
    }
}

#[cfg(target_os = "windows")]
impl Drop for JobHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        // SAFETY: this wrapper uniquely owns the job handle and closes it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(crate::PlatformErrorCode::InvalidInput, message, false)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn zero_identity_is_never_treated_as_a_tree() {
        for process_id in [0, 1] {
            assert!(
                TerminalTreeGuard::attach(ProcessIdentity {
                    process_id,
                    started_at: 0
                })
                .await
                .is_err()
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_uninterruptible_exiting_requires_both_u_and_e() {
        for state in ["UE", "UE+", "UEs", "UEN"] {
            assert!(is_macos_uninterruptible_exiting(state), "{state}");
        }
        for state in ["", "U", "U+", "Z", "Z+", "S", "SE", "R", "RE", "I", "T"] {
            assert!(!is_macos_uninterruptible_exiting(state), "{state}");
        }
    }
}
