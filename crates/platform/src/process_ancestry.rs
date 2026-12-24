//! Live process ancestry belongs to the platform boundary.
use crate::{PlatformError, ProcessIdentity};

/// Verifies a bounded live parent chain without accepting PID-only identity.
/// # Errors
/// Returns unavailable when the chain or a live process identity cannot be inspected.
pub async fn process_is_descendant(
    child: ProcessIdentity,
    ancestor: ProcessIdentity,
) -> Result<bool, PlatformError> {
    if child == ancestor {
        return Ok(false);
    }
    #[cfg(target_os = "windows")]
    {
        crate::windows::process_is_descendant(child, ancestor).await
    }
    #[cfg(target_os = "macos")]
    {
        if crate::process_identity(child.process_id).await? != child
            || crate::process_identity(ancestor.process_id).await? != ancestor
        {
            return Ok(false);
        }
        let mut current = child.process_id;
        for _ in 0..64 {
            let output = tokio::process::Command::new("/bin/ps")
                .args(["-p", &current.to_string(), "-o", "ppid="])
                .output()
                .await
                .map_err(|_| PlatformError::unavailable("inspect process ancestry"))?;
            if !output.status.success() {
                return Ok(false);
            }
            let parent = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u32>()
                .map_err(|_| PlatformError::unavailable("read process ancestry"))?;
            if parent == ancestor.process_id {
                return Ok(crate::process_identity(parent).await? == ancestor
                    && crate::process_identity(child.process_id).await? == child);
            }
            if parent == 0 || parent == current {
                return Ok(false);
            }
            current = parent;
        }
        Ok(false)
    }
}

/// Returns the first of `ancestors` whose live generation is a parent-chain ancestor of `child`.
///
/// One process snapshot serves every candidate, so classifying a process against many terminal
/// hosts costs a single inspection. This is display classification only, never authority.
/// # Errors
/// Returns unavailable when the process table or an identity cannot be inspected.
pub async fn process_descends_from_any(
    child: ProcessIdentity,
    ancestors: &[ProcessIdentity],
) -> Result<Option<ProcessIdentity>, PlatformError> {
    if ancestors.is_empty() || crate::process_identity(child.process_id).await? != child {
        return Ok(None);
    }
    let parents = parent_map().await?;
    let mut current = child.process_id;
    for _ in 0..64 {
        let Some(&parent) = parents.get(&current) else {
            return Ok(None);
        };
        if parent == 0 || parent == current {
            return Ok(None);
        }
        if let Some(ancestor) = ancestors.iter().find(|a| a.process_id == parent) {
            return Ok((crate::process_identity(parent).await? == *ancestor).then_some(*ancestor));
        }
        current = parent;
    }
    Ok(None)
}

async fn parent_map() -> Result<std::collections::HashMap<u32, u32>, PlatformError> {
    #[cfg(target_os = "windows")]
    {
        crate::windows::process_parents().await
    }
    #[cfg(target_os = "macos")]
    {
        let output = tokio::process::Command::new("/bin/ps")
            .args(["-axo", "pid=,ppid="])
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|_| PlatformError::unavailable("inspect process table"))?;
        if !output.status.success() {
            return Err(PlatformError::unavailable("inspect process table"));
        }
        Ok(parse_parent_map(&String::from_utf8_lossy(&output.stdout)))
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_parent_map(text: &str) -> std::collections::HashMap<u32, u32> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_map_ignores_malformed_rows() {
        let map = parse_parent_map("  1   0\n 42 1\nbad row\n77\n 99  42 extra\n");
        assert_eq!(map.get(&42), Some(&1));
        assert_eq!(map.get(&99), Some(&42));
        assert_eq!(map.len(), 3);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn current_process_descends_from_its_parent_generation_only() {
        let me = crate::process_identity(std::process::id()).await.unwrap();
        let parent_pid = nix::unistd::getppid().as_raw().unsigned_abs();
        let parent = crate::process_identity(parent_pid).await.unwrap();
        let stale = ProcessIdentity {
            started_at: parent.started_at.wrapping_add(1),
            ..parent
        };
        assert_eq!(
            process_descends_from_any(me, &[parent]).await.unwrap(),
            Some(parent)
        );
        assert_eq!(process_descends_from_any(me, &[stale]).await.unwrap(), None);
        assert_eq!(process_descends_from_any(me, &[]).await.unwrap(), None);
    }
}
