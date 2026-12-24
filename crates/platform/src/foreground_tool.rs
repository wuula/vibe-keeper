//! ADR0566: names the AI tool currently in a terminal's foreground, for display only.
//!
//! An AI tool may have no session yet (agy before its first message), so sessions cannot always
//! tell which tool a shell is running. The result never selects a session or authorizes input.
use crate::{PlatformError, ProcessIdentity};
use vibe_protocol::ToolKind;

/// The AI tool in the foreground of each terminal shell, in the order given.
///
/// `None` means the prompt, another program, or evidence that does not name exactly one tool.
///
/// # Errors
/// Returns an error when the process table cannot be read.
pub async fn foreground_tools(
    shells: Vec<ProcessIdentity>,
) -> Result<Vec<Option<ToolKind>>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let ids = shells.iter().map(|shell| shell.process_id).collect();
        let mut tools = tokio::task::spawn_blocking(move || macos::scan(ids))
            .await
            .map_err(|_| PlatformError::unavailable("inspect foreground tools"))??;
        for (shell, tool) in shells.iter().zip(&mut tools) {
            // Checked after the scan, so a reused shell PID never keeps a result.
            if tool.is_some()
                && crate::process_identity(shell.process_id).await.ok() != Some(*shell)
            {
                *tool = None;
            }
        }
        Ok(tools)
    }
    #[cfg(target_os = "windows")]
    {
        // Windows consoles expose no foreground process group. A tool running below an idle
        // prompt is rare, so the nearest tool under the shell is what the user sees (ADR0575).
        crate::windows::tools_below(shells).await
    }
}

#[cfg(any(target_os = "macos", test))]
mod table {
    use std::collections::HashMap;
    use vibe_protocol::ToolKind;

    const MAX_DEPTH: usize = 16;

    pub(super) struct Row<'a> {
        parent: u32,
        group: i64,
        foreground: i64,
        name: &'a str,
    }

    /// Rows of `ps -axo pid=,ppid=,pgid=,tpgid=,comm=`; `comm` may contain spaces.
    pub(super) fn parse(output: &str) -> HashMap<u32, Row<'_>> {
        output.lines().filter_map(parse_row).collect()
    }

    fn parse_row(line: &str) -> Option<(u32, Row<'_>)> {
        let mut rest = line.trim_start();
        let mut columns = [""; 4];
        for slot in &mut columns {
            let end = rest.find(char::is_whitespace)?;
            *slot = &rest[..end];
            rest = rest[end..].trim_start();
        }
        let [pid, parent, group, foreground] = columns;
        Some((
            pid.parse().ok()?,
            Row {
                parent: parent.parse().ok()?,
                group: group.parse().ok()?,
                foreground: foreground.parse().ok()?,
                name: rest.trim_end(),
            },
        ))
    }

    fn tool(name: &str) -> Option<ToolKind> {
        match name.rsplit('/').next()? {
            "codex" => Some(ToolKind::Codex),
            "claude" => Some(ToolKind::Claude),
            "agy" => Some(ToolKind::Antigravity),
            "pi" => Some(ToolKind::Pi),
            _ => None,
        }
    }

    /// The tool nearest to the shell wins, because a tool may run another one as its child.
    pub(super) fn foreground_tool(rows: &HashMap<u32, Row<'_>>, shell: u32) -> Option<ToolKind> {
        let root = rows.get(&shell)?;
        if root.foreground <= 0 || root.foreground == root.group {
            return None;
        }
        let mut nearest: Option<(usize, Option<ToolKind>)> = None;
        for (&pid, row) in rows {
            if row.group != root.foreground {
                continue;
            }
            let (Some(kind), Some(depth)) = (tool(row.name), depth(rows, pid, shell)) else {
                continue;
            };
            nearest = match nearest {
                Some((best, found)) if best < depth => Some((best, found)),
                Some((best, found)) if best == depth => {
                    Some((best, found.filter(|found| *found == kind)))
                }
                _ => Some((depth, Some(kind))),
            };
        }
        nearest.and_then(|(_, kind)| kind)
    }

    fn depth(rows: &HashMap<u32, Row<'_>>, pid: u32, shell: u32) -> Option<usize> {
        let mut current = pid;
        for depth in 0..MAX_DEPTH {
            if current == shell {
                return Some(depth);
            }
            current = rows.get(&current)?.parent;
        }
        None
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::{PlatformError, ToolKind, table};
    use std::{process::Command, time::Duration};

    pub(super) fn scan(shells: Vec<u32>) -> Result<Vec<Option<ToolKind>>, PlatformError> {
        let mut command = Command::new("/bin/ps");
        command.args(["-axo", "pid=,ppid=,pgid=,tpgid=,comm="]);
        let output = crate::command_output_with_timeout(&mut command, Duration::from_secs(2))
            .map_err(|_| PlatformError::unavailable("inspect foreground tools"))?;
        if !output.status.success() {
            return Err(PlatformError::unavailable("inspect foreground tools"));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let rows = table::parse(&text);
        Ok(shells
            .into_iter()
            .map(|shell| table::foreground_tool(&rows, shell))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(lines: &[&str]) -> Option<ToolKind> {
        table::foreground_tool(&table::parse(&lines.join("\n")), 100)
    }

    #[test]
    fn each_tool_typed_into_the_shell_is_named() {
        for (name, kind) in [
            ("/Users/my name/.local/bin/agy", ToolKind::Antigravity),
            ("/opt/codex/bin/codex", ToolKind::Codex),
            ("claude", ToolKind::Claude),
            ("pi", ToolKind::Pi),
        ] {
            let row = format!("  200   100   200   200 {name}");
            assert_eq!(tool(&["100 1 100 200 /bin/zsh", &row]), Some(kind));
        }
    }

    #[test]
    fn wrappers_are_followed_and_nested_tools_do_not_win() {
        let shell = "100 1 100 200 /bin/zsh";
        assert_eq!(
            tool(&[
                shell,
                "200 100 200 200 node",
                "201 200 200 200 /x/bin/codex"
            ]),
            Some(ToolKind::Codex)
        );
        assert_eq!(
            tool(&[shell, "200 100 200 200 claude", "201 200 200 200 codex"]),
            Some(ToolKind::Claude)
        );
        assert_eq!(
            tool(&[shell, "200 100 200 200 claude", "201 100 200 200 codex"]),
            None
        );
    }

    #[test]
    fn prompt_background_jobs_other_programs_and_other_terminals_are_not_tools() {
        assert_eq!(
            tool(&["100 1 100 100 /bin/zsh", "200 100 200 100 agy"]),
            None
        );
        assert_eq!(
            tool(&["100 1 100 200 /bin/zsh", "200 100 200 200 vim"]),
            None
        );
        assert_eq!(tool(&["100 1 100 200 /bin/zsh", "200 1 200 200 agy"]), None);
        assert_eq!(tool(&["100 1 100 0 /bin/zsh", "200 100 0 0 agy"]), None);
        assert_eq!(tool(&["garbage"]), None);
    }
}
