use std::{
    fs::{self, OpenOptions},
    io::Write,
    panic::PanicHookInfo,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

/// Bounded per-user crash record written only when a process actually panics (ADR0558).
pub const CRASH_LOG_FILENAME: &str = "last-crash.log";
/// Hard upper bound for `last-crash.log`; exceeding it truncates before appending.
pub const CRASH_LOG_MAX_BYTES: u64 = 64 * 1024;
const MAX_STATIC_PAYLOAD_BYTES: usize = 240;

static CRASH_LOG_ROOT: OnceLock<PathBuf> = OnceLock::new();
static STDERR_LOGGING: OnceLock<bool> = OnceLock::new();

/// Binds the private state directory used to persist panic records (first non-empty value wins).
pub fn set_crash_log_root(state_root: PathBuf) {
    if !state_root.as_os_str().is_empty() {
        let _ = CRASH_LOG_ROOT.set(state_root);
    }
}

/// Returns whether explicit stderr diagnostics were requested via `VIBE_LOG` (read once).
#[must_use]
pub fn stderr_logging_enabled() -> bool {
    *STDERR_LOGGING.get_or_init(|| {
        std::env::var_os("VIBE_LOG").is_some_and(|value| !value.is_empty() && value != "0")
    })
}

/// Prints one sanitized diagnostic line to `stderr` only when `VIBE_LOG` is explicitly enabled.
pub fn log_stderr_event(component: &'static str, event: &'static str, detail: &str) {
    if stderr_logging_enabled() {
        let clean: String = detail
            .chars()
            .filter(|ch| !ch.is_control())
            .take(200)
            .collect();
        eprintln!("[{component}] {event} {clean}");
    }
}

/// Installs a zero-overhead panic hook that prints and persists only sanitized crash metadata.
///
/// Only compile-time `&'static str` panic payloads are recorded; dynamic `String` payloads are
/// redacted so runtime file paths, tokens, or conversation text can never reach disk.
pub fn install_panic_hook(
    component: &'static str,
    version: &'static str,
    state_root: Option<PathBuf>,
) {
    if let Some(root) = state_root {
        set_crash_log_root(root);
    }
    std::panic::set_hook(Box::new(move |info| {
        let line = format_panic_record(component, version, info);
        let _ = writeln!(std::io::stderr(), "{line}");
        if let Some(root) = CRASH_LOG_ROOT.get() {
            let _ = append_bounded_crash_log(root, &line);
        }
    }));
}

fn format_panic_record(
    component: &'static str,
    version: &'static str,
    info: &PanicHookInfo<'_>,
) -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let location = info.location().map_or_else(
        || "unknown".to_owned(),
        |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()),
    );
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(64)
        .collect::<String>();
    let payload = sanitize_panic_payload(info.payload().downcast_ref::<&'static str>().copied());
    format!(
        "ts={timestamp} component={component} version={version} target={}-{} thread={thread} loc={location} msg={payload}",
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

fn sanitize_panic_payload(static_message: Option<&'static str>) -> String {
    let Some(message) = static_message else {
        return "<redacted dynamic panic payload>".to_owned();
    };
    let mut out = String::new();
    for ch in message.chars() {
        let normalized = if ch.is_control() { ' ' } else { ch };
        if out.len() + normalized.len_utf8() > MAX_STATIC_PAYLOAD_BYTES {
            out.push_str("...");
            break;
        }
        out.push(normalized);
    }
    if out.trim().is_empty() {
        "<empty panic payload>".to_owned()
    } else {
        out
    }
}

fn append_bounded_crash_log(state_root: &Path, line: &str) -> std::io::Result<()> {
    if state_root.as_os_str().is_empty() {
        return Ok(());
    }
    match fs::symlink_metadata(state_root) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => return Ok(()),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(state_root)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(state_root, fs::Permissions::from_mode(0o700));
            }
        }
        Err(error) => return Err(error),
    }
    let path = state_root.join(CRASH_LOG_FILENAME);
    let truncate = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => return Ok(()),
        Ok(meta) => meta.len().saturating_add(line.len() as u64 + 1) > CRASH_LOG_MAX_BYTES,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };

    let mut options = OpenOptions::new();
    options.create(true).write(true);
    if truncate {
        options.truncate(true);
    } else {
        options.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    writeln!(file, "{line}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sanitizes_static_and_redacts_dynamic_panic_payloads() {
        assert_eq!(
            sanitize_panic_payload(None),
            "<redacted dynamic panic payload>"
        );
        assert_eq!(
            sanitize_panic_payload(Some("index out of bounds\nnext")),
            "index out of bounds next"
        );
        let long = "a".repeat(300);
        let leaked: &'static str = Box::leak(long.into_boxed_str());
        let formatted = sanitize_panic_payload(Some(leaked));
        assert!(formatted.ends_with("..."));
        assert!(formatted.len() <= MAX_STATIC_PAYLOAD_BYTES + 3);
    }

    #[test]
    fn crash_log_is_bounded_and_refuses_symlinks() {
        let dir = tempdir().expect("tempdir");
        append_bounded_crash_log(dir.path(), "first crash line").expect("first write");
        let path = dir.path().join(CRASH_LOG_FILENAME);
        let content = fs::read_to_string(&path).expect("read");
        assert_eq!(content, "first crash line\n");

        // Exceeding the 64 KiB cap truncates rather than growing unboundedly.
        let filler = "x".repeat(usize::try_from(CRASH_LOG_MAX_BYTES).expect("fits"));
        fs::write(&path, filler).expect("seed large file");
        append_bounded_crash_log(dir.path(), "fresh crash line").expect("bounded write");
        let after = fs::read_to_string(&path).expect("read after truncate");
        assert_eq!(after, "fresh crash line\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let decoy = dir.path().join("decoy.txt");
            fs::write(&decoy, "untouched").expect("decoy");
            fs::remove_file(&path).expect("remove log");
            symlink(&decoy, &path).expect("symlink");
            append_bounded_crash_log(dir.path(), "should skip").expect("skip symlink");
            assert_eq!(fs::read_to_string(&decoy).expect("read decoy"), "untouched");
        }
    }
}
