//! Read-only recognition of AI tool processes for display (ADR0575). Nothing here selects a
//! session or authorizes an operation; command lines are inspected in memory and never kept.
use super::{
    native_process::{ProcessRow, processes},
    native_window::query_process_identity,
    private_files::sid_text,
};
use crate::{InteractiveCodexProcess, PlatformError, ProcessIdentity};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use vibe_protocol::ToolKind;
use windows_sys::{
    Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation},
    Win32::{
        Foundation::{CloseHandle, HANDLE, LocalFree, UNICODE_STRING},
        Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
        System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION},
        UI::Shell::CommandLineToArgvW,
    },
};

const MAX_DEPTH: usize = 16;
/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;
const SHELLS: [&str; 9] = [
    "powershell.exe",
    "pwsh.exe",
    "cmd.exe",
    "bash.exe",
    "zsh.exe",
    "sh.exe",
    "fish.exe",
    "nu.exe",
    "elvish.exe",
];

struct Handle(HANDLE);
impl Drop for Handle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns one successfully opened handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[allow(unsafe_code)]
fn open(process_id: u32) -> Option<Handle> {
    // SAFETY: read-only access mask, no inheritance; the handle is owned immediately.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    (!handle.is_null()).then_some(Handle(handle))
}

#[allow(unsafe_code)]
fn owned_by_current_user(process: &Handle) -> bool {
    let mut token = std::ptr::null_mut();
    // SAFETY: live process handle and a valid output pointer; the token is owned below.
    if unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &raw mut token) } == 0 {
        return false;
    }
    let token = Handle(token);
    // u64 storage keeps TOKEN_USER aligned; a user SID needs far less than this.
    let mut buffer = [0_u64; 32];
    let mut length = 0;
    // SAFETY: the writable buffer has the advertised size and outlives the use of its SID.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            u32::try_from(std::mem::size_of_val(&buffer)).unwrap_or(0),
            &raw mut length,
        ) != 0
            && sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid).ok()
                == super::current_user_sid_cached().ok()
    }
}

#[allow(unsafe_code)]
fn arguments(process: &Handle) -> Option<Vec<String>> {
    // UNICODE_STRING plus at most 32767 UTF-16 units; u64 storage keeps it aligned.
    let mut buffer = vec![0_u64; 8_200];
    let size = u32::try_from(buffer.len() * 8).ok()?;
    let mut needed = 0;
    // SAFETY: live handle and a writable buffer of the advertised size.
    let status = unsafe {
        NtQueryInformationProcess(
            process.0,
            ProcessCommandLineInformation,
            buffer.as_mut_ptr().cast(),
            size,
            &raw mut needed,
        )
    };
    if status < 0 {
        return None;
    }
    // SAFETY: success wrote a UNICODE_STRING whose text lies inside the same live buffer.
    let mut line = unsafe {
        let text = &*buffer.as_ptr().cast::<UNICODE_STRING>();
        if text.Buffer.is_null() || text.Length == 0 {
            return None;
        }
        std::slice::from_raw_parts(text.Buffer, usize::from(text.Length / 2)).to_vec()
    };
    line.push(0);
    let mut count = 0;
    // SAFETY: NUL-terminated input; the returned block is read within `count` and freed once.
    unsafe {
        let vector = CommandLineToArgvW(line.as_ptr(), &raw mut count);
        if vector.is_null() {
            return None;
        }
        let result = (0..usize::try_from(count).unwrap_or(0))
            .map(|index| {
                let text = *vector.add(index);
                let length = (0..line.len())
                    .take_while(|unit| *text.add(*unit) != 0)
                    .count();
                String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
            })
            .collect();
        LocalFree(vector.cast());
        Some(result)
    }
}

/// The tool an executable name alone proves; `node.exe` and `bun.exe` need their script.
fn named_tool(name: &str) -> Option<ToolKind> {
    match name {
        "codex.exe" => Some(ToolKind::Codex),
        "claude.exe" => Some(ToolKind::Claude),
        "agy.exe" => Some(ToolKind::Antigravity),
        "pi.exe" => Some(ToolKind::Pi),
        _ => None,
    }
}

/// The tool whose npm package holds the script a JavaScript runtime was started with, and the
/// index of that script in `arguments`.
fn script_tool(arguments: &[String]) -> Option<(ToolKind, usize)> {
    let index = 1 + arguments.iter().skip(1).position(|a| !a.starts_with('-'))?;
    let script = arguments[index].replace('\\', "/").to_ascii_lowercase();
    [
        ("/@openai/codex/", ToolKind::Codex),
        ("/@anthropic-ai/claude-code/", ToolKind::Claude),
        ("/pi-coding-agent/", ToolKind::Pi),
    ]
    .into_iter()
    .find(|(package, _)| script.contains(package))
    .map(|(_, tool)| (tool, index))
}

fn tool_of(process_id: u32, row: &ProcessRow) -> Option<ToolKind> {
    named_tool(&row.name).or_else(|| {
        matches!(row.name.as_str(), "node.exe" | "bun.exe")
            .then(|| open(process_id).and_then(|process| arguments(&process)))
            .flatten()
            .and_then(|arguments| script_tool(&arguments))
            .map(|(tool, _)| tool)
    })
}

/// Ancestors of `process_id`, nearest first.
fn ancestors(rows: &HashMap<u32, ProcessRow>, process_id: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut current = process_id;
    while let Some(row) = rows.get(&current) {
        if row.parent == 0 || row.parent == current || chain.contains(&row.parent) {
            break;
        }
        chain.push(row.parent);
        current = row.parent;
    }
    chain
}

/// Whether `ancestor` is really older than `child`, so a reused parent PID is not trusted.
fn precedes(ancestor: u32, child: ProcessIdentity) -> bool {
    query_process_identity(ancestor).is_ok_and(|found| found.started_at <= child.started_at)
}

/// The tool nearest to `shell`; two different ones at the same depth name none.
fn nearest_tool(
    children: &HashMap<u32, Vec<u32>>,
    shell: u32,
    tool: impl Fn(u32) -> Option<ToolKind>,
) -> Option<ToolKind> {
    let mut level = vec![shell];
    for _ in 0..MAX_DEPTH {
        level = level
            .iter()
            .filter_map(|process_id| children.get(process_id))
            .flatten()
            .copied()
            .collect();
        let found: Vec<_> = level.iter().filter_map(|id| tool(*id)).collect();
        if let Some(first) = found.first() {
            return found.iter().all(|kind| kind == first).then_some(*first);
        }
    }
    None
}

pub(crate) async fn tools_below(
    shells: Vec<ProcessIdentity>,
) -> Result<Vec<Option<ToolKind>>, PlatformError> {
    blocking(move || {
        let rows = processes()?;
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (process_id, row) in &rows {
            if row.parent != 0 && row.parent != *process_id {
                children.entry(row.parent).or_default().push(*process_id);
            }
        }
        Ok(shells
            .into_iter()
            .map(|shell| {
                nearest_tool(&children, shell.process_id, |process_id| {
                    tool_of(process_id, rows.get(&process_id)?).filter(|_| {
                        query_process_identity(process_id)
                            .is_ok_and(|found| found.started_at >= shell.started_at)
                    })
                })
                // Checked after the scan, so a reused shell PID never keeps a result.
                .filter(|_| query_process_identity(shell.process_id).ok() == Some(shell))
            })
            .collect())
    })
    .await
}

/// A tool process of this user started from a shell, with its arguments after the program or
/// script name. The outermost process of one tool wins, so a launcher and its child count once.
fn from_a_shell(
    rows: &HashMap<u32, ProcessRow>,
    process_id: u32,
    kind: ToolKind,
) -> Option<(ProcessIdentity, Vec<String>)> {
    let row = rows.get(&process_id)?;
    let runtime = matches!(row.name.as_str(), "node.exe" | "bun.exe");
    if named_tool(&row.name) != Some(kind) && !runtime {
        return None;
    }
    let process = open(process_id)?;
    let mut arguments = arguments(&process)?;
    if runtime {
        let (_, script) = script_tool(&arguments).filter(|(tool, _)| *tool == kind)?;
        arguments.drain(..script);
    }
    let identity = query_process_identity(process_id).ok()?;
    let mut shell = false;
    for ancestor in ancestors(rows, process_id) {
        let row = rows.get(&ancestor)?;
        if !precedes(ancestor, identity) {
            break;
        }
        if tool_of(ancestor, row) == Some(kind) {
            return None;
        }
        shell |= SHELLS.contains(&row.name.as_str());
    }
    (shell && owned_by_current_user(&process)).then_some((identity, arguments))
}

pub(crate) async fn interactive_codex(
    excluded: Vec<ProcessIdentity>,
) -> Result<Vec<InteractiveCodexProcess>, PlatformError> {
    blocking(move || {
        let hosts_alive = || {
            excluded
                .iter()
                .all(|host| query_process_identity(host.process_id).ok() == Some(*host))
        };
        let changed = || PlatformError::unavailable("embedded Host identity changed");
        if !hosts_alive() {
            return Err(changed());
        }
        let rows = processes()?;
        let mut result: Vec<_> = rows
            .keys()
            .filter(|process_id| {
                !ancestors(&rows, **process_id)
                    .iter()
                    .any(|parent| excluded.iter().any(|host| host.process_id == *parent))
            })
            .filter_map(|process_id| from_a_shell(&rows, *process_id, ToolKind::Codex))
            .filter(|(_, arguments)| {
                let arguments: Vec<_> = arguments.iter().map(String::as_bytes).collect();
                crate::external_process::interactive(&arguments)
            })
            .map(|(identity, _)| InteractiveCodexProcess {
                identity,
                instance_id: format!(
                    "codex-process:{:x}",
                    Sha256::digest(format!("{}:{}", identity.process_id, identity.started_at))
                ),
                // Another process's directory is only in its private memory, which is not read.
                working_directory: None,
            })
            .collect();
        if !hosts_alive() {
            return Err(changed());
        }
        result.sort_by_key(|process| (process.identity.process_id, process.identity.started_at));
        Ok(result)
    })
    .await
}

/// Arguments that make agy or pi print and exit, or manage something instead of chatting.
fn starts_a_conversation(kind: ToolKind, arguments: &[String]) -> bool {
    let first = arguments.get(1).map(String::as_str).unwrap_or_default();
    let management: &[&str] = match kind {
        ToolKind::Antigravity => &[
            "acp",
            "agent",
            "agents",
            "changelog",
            "conversations",
            "help",
            "install",
            "login",
            "logout",
            "mcp",
            "mic-serve",
            "models",
            "plugin",
            "plugins",
            "remote-control",
            "server",
            "update",
            "usage",
        ],
        _ => &["install", "remove", "uninstall", "update", "list", "config"],
    };
    !management.contains(&first)
        && !arguments.iter().skip(1).any(|argument| {
            let name = argument.split('=').next().unwrap_or_default();
            matches!(
                name,
                "-p" | "--print" | "--prompt" | "--mode" | "--export" | "--hub"
            ) && (kind == ToolKind::Pi || name != "--mode")
        })
}

pub(crate) async fn interactive_tool(
    kind: ToolKind,
    min_age: Duration,
) -> Result<Vec<ProcessIdentity>, PlatformError> {
    blocking(move || {
        let rows = processes()?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| PlatformError::unavailable("read the current time"))?;
        Ok(rows
            .keys()
            .filter_map(|process_id| from_a_shell(&rows, *process_id, kind))
            .filter(|(_, arguments)| starts_a_conversation(kind, arguments))
            .map(|(identity, _)| identity)
            .filter(|identity| {
                let started = identity.started_at.saturating_sub(UNIX_EPOCH_FILETIME);
                now.saturating_sub(Duration::from_nanos(started.saturating_mul(100))) >= min_age
            })
            .collect())
    })
    .await
}

async fn blocking<T: Send + 'static>(
    inspect: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, PlatformError> {
    tokio::task::spawn_blocking(inspect)
        .await
        .map_err(|_| PlatformError::unavailable("inspect tool processes"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn npm_launchers_are_named_by_their_package() {
        let codex = r"C:\npm\node_modules\@openai\codex\bin\codex.js";
        assert_eq!(
            script_tool(&strings(&["node", "--no-warnings", codex, "exec"])),
            Some((ToolKind::Codex, 2))
        );
        assert_eq!(script_tool(&strings(&["node", r"C:\work\codex.js"])), None);
        assert_eq!(script_tool(&strings(&["node"])), None);
    }

    #[test]
    fn the_nearest_tool_wins_and_a_tie_names_none() {
        let children = HashMap::from([(1, vec![2]), (2, vec![3, 4]), (3, vec![5])]);
        let tools = HashMap::from([(3, ToolKind::Claude), (5, ToolKind::Codex)]);
        let find = |tools: &HashMap<u32, ToolKind>| {
            nearest_tool(&children, 1, |id| tools.get(&id).copied())
        };
        assert_eq!(find(&tools), Some(ToolKind::Claude));
        let tie = HashMap::from([(3, ToolKind::Claude), (4, ToolKind::Codex)]);
        assert_eq!(find(&tie), None);
    }

    #[test]
    fn printing_and_management_runs_are_not_conversations() {
        let agy =
            |arguments: &[&str]| starts_a_conversation(ToolKind::Antigravity, &strings(arguments));
        assert!(agy(&["agy"]) && agy(&["agy", "--mode", "plan"]));
        assert!(!agy(&["agy", "-p", "hi"]) && !agy(&["agy", "plugin", "list"]));
        assert!(!starts_a_conversation(
            ToolKind::Pi,
            &strings(&["cli.js", "--mode=json"])
        ));
    }

    #[test]
    fn a_live_child_reports_its_owner_and_exact_arguments() {
        let mut child = std::process::Command::new("cmd")
            .args(["/d", "/k", "rem", "two words"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let process = open(child.id()).unwrap();
        let found = arguments(&process).unwrap();
        let owned = owned_by_current_user(&process);
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(found[1..], strings(&["/d", "/k", "rem", "two words"]));
        assert!(owned);
    }

    #[tokio::test]
    async fn live_scans_answer_without_naming_this_test() {
        let me = query_process_identity(std::process::id()).unwrap();
        assert_eq!(tools_below(vec![me]).await.unwrap(), [None]);
        assert!(interactive_codex(vec![me]).await.is_ok());
        let agy = interactive_tool(ToolKind::Antigravity, Duration::ZERO).await;
        assert!(!agy.unwrap().contains(&me));
    }
}
