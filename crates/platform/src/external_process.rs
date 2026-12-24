use crate::{PlatformError, ProcessIdentity};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct InteractiveCodexProcess {
    pub identity: ProcessIdentity,
    pub instance_id: String,
    pub working_directory: Option<PathBuf>,
}

/// # Errors
/// Returns an error when native process identities cannot be read safely.
pub async fn interactive_codex_processes(
    excluded: &[ProcessIdentity],
) -> Result<Vec<InteractiveCodexProcess>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let excluded = excluded.to_vec();
        tokio::task::spawn_blocking(move || macos::inspect(&excluded))
            .await
            .map_err(|_| PlatformError::unavailable("inspect interactive Codex processes"))?
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = excluded;
        Err(PlatformError::unavailable(
            "interactive Codex process evidence unavailable",
        ))
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    #[tokio::test]
    async fn unsupported_probe_is_unavailable_not_verified_empty() {
        assert!(super::interactive_codex_processes(&[]).await.is_err());
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{InteractiveCodexProcess, PathBuf, PlatformError, ProcessIdentity};
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        path::Path,
        process::Command,
        time::{Duration, Instant},
    };
    use zeroize::Zeroizing;

    #[derive(Debug)]
    struct Process {
        uid: u32,
        pid: u32,
        parent: u32,
        group: u32,
        foreground: u32,
        tty: String,
        state: String,
        executable: String,
    }

    fn output(command: &mut Command) -> Result<Vec<u8>, PlatformError> {
        let result = crate::command_output_with_timeout(command, Duration::from_secs(2))
            .map_err(|_| PlatformError::unavailable("inspect interactive process"))?;
        if !result.status.success() {
            return Err(PlatformError::unavailable("inspect interactive process"));
        }
        Ok(result.stdout)
    }

    fn identity(pid: u32) -> Result<ProcessIdentity, PlatformError> {
        crate::macos_process_identity::process_identity_sync(pid)
    }

    #[allow(unsafe_code)]
    fn generation(process: &Process) -> Result<(u64, u64), PlatformError> {
        let mut info = std::mem::MaybeUninit::<nix::libc::proc_bsdinfo>::uninit();
        let size = i32::try_from(std::mem::size_of::<nix::libc::proc_bsdinfo>()).unwrap();
        let pid = i32::try_from(process.pid)
            .map_err(|_| PlatformError::unavailable("read process generation"))?;
        let copied = unsafe {
            nix::libc::proc_pidinfo(
                pid,
                nix::libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if copied != size {
            return Err(PlatformError::unavailable("read process generation"));
        }
        let info = unsafe { info.assume_init() };
        if info.pbi_pid != process.pid
            || info.pbi_uid != process.uid
            || info.pbi_ppid != process.parent
            || info.pbi_pgid != process.group
            || info.e_tpgid != process.foreground
            || info.pbi_status == nix::libc::SZOMB
            || info.pbi_start_tvsec == 0
        {
            return Err(PlatformError::unavailable("process evidence changed"));
        }
        Ok((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }

    fn instance_id(pid: u32, generation: (u64, u64)) -> String {
        format!(
            "codex-process:{:x}",
            Sha256::digest(format!("{pid}:{}:{}", generation.0, generation.1).as_bytes())
        )
    }

    fn parse_process(line: &str) -> Option<Process> {
        let mut fields = line.split_whitespace();
        Some(Process {
            uid: fields.next()?.parse().ok()?,
            pid: fields.next()?.parse().ok()?,
            parent: fields.next()?.parse().ok()?,
            group: fields.next()?.parse().ok()?,
            foreground: fields.next()?.parse().ok()?,
            tty: fields.next()?.to_owned(),
            state: fields.next()?.to_owned(),
            executable: fields.collect::<Vec<_>>().join(" "),
        })
    }

    fn candidate(process: &Process, uid: u32, processes: &HashMap<u32, Process>) -> bool {
        if process.uid != uid
            || process.tty == "??"
            || process.tty == "-"
            || process.state.contains('Z')
            || process.group == 0
            || process.group != process.foreground
            || Path::new(&process.executable)
                .file_name()
                .and_then(|name| name.to_str())
                != Some("codex")
        {
            return false;
        }
        let mut parent_id = process.parent;
        for _ in 0..64 {
            let Some(parent) = processes.get(&parent_id) else {
                return false;
            };
            if parent.uid != uid || parent.tty != process.tty || parent.state.contains('Z') {
                return false;
            }
            let name = Path::new(&parent.executable)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .trim_start_matches('-');
            if matches!(name, "zsh" | "bash" | "sh" | "fish" | "nu" | "tcsh" | "csh") {
                return true;
            }
            if parent.parent == parent_id {
                return false;
            }
            parent_id = parent.parent;
        }
        false
    }

    fn interactive(arguments: &[&[u8]]) -> bool {
        let mut index = 1;
        while let Some(argument) = arguments.get(index) {
            let Ok(argument) = std::str::from_utf8(argument) else {
                return false;
            };
            if argument == "--" {
                return true;
            }
            if !argument.starts_with('-') {
                return matches!(argument, "resume" | "fork" | "agents")
                    || !matches!(
                        argument,
                        "exec"
                            | "e"
                            | "review"
                            | "login"
                            | "logout"
                            | "mcp"
                            | "plugin"
                            | "app-server"
                            | "remote-control"
                            | "app"
                            | "completion"
                            | "update"
                            | "doctor"
                            | "sandbox"
                            | "debug"
                            | "apply"
                            | "a"
                            | "queue"
                            | "archive"
                            | "delete"
                            | "migrate-rollouts"
                            | "migrate-nfs-db"
                            | "unarchive"
                            | "cloud"
                            | "exec-server"
                            | "features"
                            | "help"
                    );
            }
            let (option, inline) = argument
                .split_once('=')
                .map_or((argument, false), |(option, _)| (option, true));
            if matches!(
                option,
                "-c" | "--config"
                    | "--enable"
                    | "--disable"
                    | "--remote"
                    | "--remote-auth-token-env"
                    | "-i"
                    | "--image"
                    | "-m"
                    | "--model"
                    | "--local-provider"
                    | "-p"
                    | "--profile"
                    | "-s"
                    | "--sandbox"
                    | "-a"
                    | "--ask-for-approval"
                    | "-C"
                    | "--cd"
                    | "--add-dir"
            ) {
                if !inline {
                    index += 1;
                    if index >= arguments.len() {
                        return false;
                    }
                }
            } else if !matches!(
                option,
                "--oss"
                    | "--strict-config"
                    | "--approve-for-me"
                    | "--dangerously-bypass-approvals-and-sandbox"
                    | "--dangerously-bypass-hook-trust"
                    | "--full-auto"
                    | "--no-alt-screen"
                    | "--no-daemon"
                    | "--worktree"
                    | "--search"
            ) {
                return false;
            }
            index += 1;
        }
        true
    }

    fn argv(bytes: &[u8]) -> Option<Vec<&[u8]>> {
        let count = i32::from_ne_bytes(bytes.get(..4)?.try_into().ok()?);
        if !(1..=4096).contains(&count) {
            return None;
        }
        let mut offset = 4 + bytes.get(4..)?.iter().position(|byte| *byte == 0)?;
        while bytes.get(offset) == Some(&0) {
            offset += 1;
        }
        let mut arguments = Vec::new();
        for _ in 0..count {
            let end = offset + bytes.get(offset..)?.iter().position(|byte| *byte == 0)?;
            arguments.push(&bytes[offset..end]);
            offset = end + 1;
        }
        Some(arguments)
    }

    #[allow(unsafe_code)]
    fn interactive_pid(pid: u32) -> Result<bool, PlatformError> {
        let pid = i32::try_from(pid)
            .map_err(|_| PlatformError::unavailable("inspect process arguments"))?;
        let mut mib = [nix::libc::CTL_KERN, nix::libc::KERN_PROCARGS2, pid];
        let mut bytes = Zeroizing::new(vec![0_u8; 1024 * 1024]);
        let mut length = bytes.len();
        let result = unsafe {
            nix::libc::sysctl(
                mib.as_mut_ptr(),
                3,
                bytes.as_mut_ptr().cast(),
                &raw mut length,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 || length > bytes.len() {
            return Err(PlatformError::unavailable("inspect process arguments"));
        }
        let arguments = argv(&bytes[..length])
            .ok_or_else(|| PlatformError::unavailable("read process argument boundaries"))?;
        Ok(interactive(&arguments))
    }

    fn embedded_ancestor(
        process: &Process,
        hosts: &[ProcessIdentity],
        processes: &HashMap<u32, Process>,
    ) -> Option<bool> {
        if hosts.is_empty() {
            return Some(false);
        }
        let mut current = process.pid;
        for _ in 0..64 {
            if hosts.iter().any(|host| host.process_id == current) {
                return Some(true);
            }
            if current <= 1 {
                return Some(false);
            }
            let parent = processes.get(&current)?.parent;
            if current == parent {
                return None;
            }
            current = parent;
        }
        None
    }

    pub(super) fn inspect(
        excluded: &[ProcessIdentity],
    ) -> Result<Vec<InteractiveCodexProcess>, PlatformError> {
        let deadline = Instant::now() + Duration::from_secs(10);
        for host in excluded {
            if identity(host.process_id)? != *host {
                return Err(PlatformError::unavailable("embedded Host identity changed"));
            }
        }
        let bytes = output(
            Command::new("/bin/ps")
                .args(["-axo", "uid=,pid=,ppid=,pgid=,tpgid=,tty=,stat=,comm="])
                .env("LC_ALL", "C"),
        )?;
        let processes: HashMap<_, _> = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(parse_process)
            .map(|process| (process.pid, process))
            .collect();
        let uid = nix::unistd::Uid::current().as_raw();
        let mut result = Vec::new();
        for process in processes
            .values()
            .filter(|process| candidate(process, uid, &processes))
        {
            if Instant::now() >= deadline {
                return Err(PlatformError::unavailable(
                    "interactive process inspection budget exceeded",
                ));
            }
            if embedded_ancestor(process, excluded, &processes)
                .ok_or_else(|| PlatformError::unavailable("embedded ancestry unavailable"))?
            {
                continue;
            }
            let before = identity(process.pid)?;
            let started = generation(process)?;
            if !interactive_pid(process.pid)? {
                continue;
            }
            let working_directory = output(Command::new("/usr/sbin/lsof").args([
                "-a",
                "-p",
                &process.pid.to_string(),
                "-d",
                "cwd",
                "-Fn",
            ]))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix('n').map(PathBuf::from))
            });
            if identity(process.pid)? == before && generation(process)? == started {
                result.push(InteractiveCodexProcess {
                    identity: before,
                    instance_id: instance_id(process.pid, started),
                    working_directory,
                });
            } else {
                return Err(PlatformError::unavailable(
                    "interactive process identity changed",
                ));
            }
        }
        for host in excluded {
            if identity(host.process_id)? != *host {
                return Err(PlatformError::unavailable("embedded Host identity changed"));
            }
        }
        result.sort_by_key(|process| (process.identity.process_id, process.identity.started_at));
        Ok(result)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        #[ignore = "read-only live process inspection; run explicitly"]
        async fn live_interactive_codex_probe() {
            let processes = crate::interactive_codex_processes(&[]).await.unwrap();
            for process in processes {
                assert_eq!(
                    crate::process_identity(process.identity.process_id)
                        .await
                        .unwrap(),
                    process.identity
                );
                println!("verified Codex PID {}", process.identity.process_id);
            }
        }

        #[test]
        fn modes_use_argument_boundaries_not_prompt_substrings() {
            for arguments in [
                vec!["codex"],
                vec!["codex", "-c", "x=app-server", "resume", "--last"],
                vec!["codex", "explain app-server"],
                vec!["codex", "--", "exec"],
            ] {
                assert!(interactive(
                    &arguments
                        .iter()
                        .map(|value| value.as_bytes())
                        .collect::<Vec<_>>()
                ));
            }
            for arguments in [
                vec!["codex", "app-server"],
                vec!["codex", "-C", "/project", "exec"],
                vec!["codex", "--model=x", "review"],
                vec!["codex", "--unknown"],
                vec!["codex", "--help"],
            ] {
                assert!(!interactive(
                    &arguments
                        .iter()
                        .map(|value| value.as_bytes())
                        .collect::<Vec<_>>()
                ));
            }
        }

        #[test]
        fn kernel_arguments_ignore_environment_and_reject_truncation() {
            let mut bytes = 2_i32.to_ne_bytes().to_vec();
            bytes.extend_from_slice(b"/bin/codex\0\0codex\0resume\0SECRET=hidden\0");
            assert_eq!(
                argv(&bytes).unwrap(),
                vec![b"codex".as_slice(), b"resume".as_slice()]
            );
            assert!(argv(&bytes[..19]).is_none());
        }

        #[test]
        fn pid_reuse_within_the_same_second_changes_instance_id() {
            assert_ne!(instance_id(42, (100, 1)), instance_id(42, (100, 2)));
            assert_ne!(instance_id(42, (100, 1)), instance_id(43, (100, 1)));
            assert_eq!(instance_id(42, (100, 1)), instance_id(42, (100, 1)));
        }

        #[test]
        fn verified_embedded_ancestry_is_excluded_without_directory_guessing() {
            let host = ProcessIdentity {
                process_id: 8,
                started_at: 99,
            };
            let processes: HashMap<_, _> = [
                "501 10 8 10 20 ttys001 S /bin/zsh",
                "501 20 10 20 20 ttys001 S /path/codex",
                "501 30 1 30 30 ttys002 S /bin/zsh",
                "501 40 30 40 40 ttys002 S /path/codex",
            ]
            .into_iter()
            .map(|line| {
                let process = parse_process(line).unwrap();
                (process.pid, process)
            })
            .collect();
            assert_eq!(
                embedded_ancestor(&processes[&20], &[host], &processes),
                Some(true)
            );
            assert_eq!(
                embedded_ancestor(&processes[&40], &[host], &processes),
                Some(false)
            );
            assert_eq!(
                embedded_ancestor(&processes[&20], &[], &processes),
                Some(false)
            );
            let unknown = parse_process("501 50 999 50 50 ttys002 S /path/codex").unwrap();
            assert_eq!(embedded_ancestor(&unknown, &[host], &processes), None);
        }

        #[test]
        fn only_same_user_foreground_native_tuis_with_shell_ancestry_qualify() {
            let shell = parse_process("501 10 1 10 20 ttys001 S /bin/zsh").unwrap();
            let processes = HashMap::from([(10, shell)]);
            assert!(candidate(
                &parse_process("501 20 10 20 20 ttys001 S+ /path/codex").unwrap(),
                501,
                &processes
            ));
            for line in [
                "501 20 10 20 21 ttys001 S /path/codex",
                "501 20 10 20 20 ?? S /path/codex",
                "502 20 10 20 20 ttys001 S /path/codex",
                "501 20 10 20 20 ttys001 Z /path/codex",
                "501 20 10 20 20 ttys001 S /path/node",
                "501 20 99 20 20 ttys001 S /path/codex",
            ] {
                assert!(!candidate(&parse_process(line).unwrap(), 501, &processes));
            }
        }
    }
}
