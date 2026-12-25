//! Bounded in-memory login shell environment snapshots for shell-first AI fast-start (ADR0416).
//!
//! All OS-specific shell invocation and rc-file stamp inspection stays inside `crates/platform`.
//! Captured values remain strictly in memory, are redacted in `Debug` output, and never enter
//! disk, `SQLite`, logs, or public DTOs.

// Only macOS captures a login shell; the parsers still compile and are tested everywhere.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::{
    ffi::OsStr,
    fmt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use std::process::{Command, Stdio};

use crate::{
    AGY_EXECUTABLE_ENV, AGY_LAUNCH_HOOKS_DIR_ENV, BOOTSTRAP_ENDPOINT_ENV, BOOTSTRAP_NONCE_ENV,
    CLAUDE_LAUNCH_SETTINGS_ENV, PI_EXECUTABLE_ENV, PI_LAUNCH_EXTENSION_ENV, ShellKind,
};

use crate::BootstrapNonce;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(8);
/// After this age, an unchanged-rc snapshot still hits immediately (stale-while-revalidate) and
/// asks the caller to refresh asynchronously in the background (ADR0417).
const REFRESH_AFTER: Duration = Duration::from_secs(10 * 60);
const MAX_ENTRIES: usize = 512;
const MAX_TOTAL_BYTES: usize = 256 * 1024;

/// Cache hit from [`ShellLoginEnvironmentCache::lookup_if_valid`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellLoginEnvironmentLookup {
    pub environment: ShellLoginEnvironment,
    /// True when the snapshot is still valid for the current rc stamps but old enough to refresh
    /// asynchronously in the background.
    pub needs_refresh: bool,
}

/// A redacted in-memory login shell environment snapshot.
#[derive(Clone, PartialEq, Eq)]
pub struct ShellLoginEnvironment {
    entries: Vec<(String, String)>,
    agy: Option<ShellAgy>,
}

/// What the user's interactive shell runs for `agy` (ADR0561).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellAgy {
    /// An alias or function. Holds the function's own text only when it runs the same without
    /// the rest of the profile (ADR0569); any other definition is not kept.
    Defined(Option<String>),
    /// The first `agy` on the shell's PATH, or none.
    Path(Option<PathBuf>),
}

impl ShellLoginEnvironment {
    #[must_use]
    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Whether typing `agy` in the user's shell runs something other than `executable`: an
    /// alias, a function or another file on PATH (ADR0561). An unknown answer counts as custom.
    #[must_use]
    pub fn agy_is_customized(&self, executable: &Path) -> bool {
        match &self.agy {
            Some(ShellAgy::Path(None)) => false,
            Some(ShellAgy::Path(Some(path))) => {
                path != executable
                    && match (path.canonicalize(), executable.canonicalize()) {
                        (Ok(left), Ok(right)) => left != right,
                        _ => true,
                    }
            }
            Some(ShellAgy::Defined(_)) | None => true,
        }
    }

    /// The user's `agy` function when it runs the same in a shell that has this environment but
    /// loaded no profile (ADR0569). `None` means the launcher has to load the profile.
    #[must_use]
    pub fn standalone_agy_function(&self) -> Option<&str> {
        match &self.agy {
            Some(ShellAgy::Defined(function)) => function.as_deref(),
            _ => None,
        }
    }
}

impl fmt::Debug for ShellLoginEnvironment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShellLoginEnvironment")
            .field("entry_count", &self.entries.len())
            .field("entries", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileFileStamp {
    path: PathBuf,
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: Option<u64>,
}

impl ProfileFileStamp {
    fn read(path: PathBuf) -> Self {
        match std::fs::metadata(&path) {
            Ok(meta) => {
                #[cfg(unix)]
                let inode = {
                    use std::os::unix::fs::MetadataExt;
                    Some(meta.ino())
                };
                Self {
                    path,
                    exists: true,
                    len: meta.len(),
                    modified: meta.modified().ok(),
                    #[cfg(unix)]
                    inode,
                }
            }
            Err(_) => Self {
                path,
                exists: false,
                len: 0,
                modified: None,
                #[cfg(unix)]
                inode: None,
            },
        }
    }
}

#[derive(Debug, Clone)]
struct CachedSnapshot {
    shell: PathBuf,
    home: Option<PathBuf>,
    zdotdir: Option<PathBuf>,
    stamps: Vec<ProfileFileStamp>,
    captured_at: Instant,
    environment: ShellLoginEnvironment,
}

/// Thread-safe in-memory cache of the user's login shell environment, invalidated by rc `FileStamp`.
#[derive(Default)]
pub struct ShellLoginEnvironmentCache {
    cached: Mutex<Option<CachedSnapshot>>,
}

impl fmt::Debug for ShellLoginEnvironmentCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShellLoginEnvironmentCache")
            .field("state", &"[REDACTED]")
            .finish()
    }
}

impl ShellLoginEnvironmentCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the cached login environment when the shell, home/zdotdir, and rc file stamps all
    /// still match. Never spawns a subprocess or blocks on I/O beyond `stat`.
    #[must_use]
    pub fn current_if_fresh(&self, shell: &Path) -> Option<ShellLoginEnvironment> {
        self.lookup_if_valid(shell).map(|hit| hit.environment)
    }

    /// Looks up a valid cached login environment and reports whether an asynchronous background
    /// refresh is due (stale-while-revalidate, ADR0417). Any rc `FileStamp` change returns `None`.
    #[must_use]
    pub fn lookup_if_valid(&self, shell: &Path) -> Option<ShellLoginEnvironmentLookup> {
        let home = current_home_dir();
        let zdotdir = current_zdotdir();
        self.lookup_if_valid_for(shell, home.as_deref(), zdotdir.as_deref(), Instant::now())
    }

    fn lookup_if_valid_for(
        &self,
        shell: &Path,
        home: Option<&Path>,
        zdotdir: Option<&Path>,
        now: Instant,
    ) -> Option<ShellLoginEnvironmentLookup> {
        let kind = ShellKind::from_executable(shell)?;
        let snapshot = {
            let guard = self.cached.lock().ok()?;
            guard.as_ref()?.clone()
        };
        if snapshot.shell != shell
            || snapshot.home.as_deref() != home
            || snapshot.zdotdir.as_deref() != zdotdir
        {
            return None;
        }
        let current_stamps = collect_profile_stamps(kind, home, zdotdir);
        if current_stamps != snapshot.stamps {
            return None;
        }
        Some(ShellLoginEnvironmentLookup {
            environment: snapshot.environment,
            needs_refresh: now.saturating_duration_since(snapshot.captured_at) >= REFRESH_AFTER,
        })
    }

    /// Captures a fresh login shell environment outside the cache lock and stores it when valid.
    ///
    /// Returns `true` when a valid snapshot was captured and cached.
    pub fn refresh_blocking(&self, shell: &Path) -> bool {
        let home = current_home_dir();
        let zdotdir = current_zdotdir();
        self.refresh_blocking_for(shell, home.as_deref(), zdotdir.as_deref())
    }

    /// Captures and caches a login shell environment using explicit `HOME` and `ZDOTDIR` roots.
    pub fn refresh_blocking_for(
        &self,
        shell: &Path,
        home: Option<&Path>,
        zdotdir: Option<&Path>,
    ) -> bool {
        let Some(kind) = ShellKind::from_executable(shell) else {
            return false;
        };
        let before = collect_profile_stamps(kind, home, zdotdir);
        let Some(environment) = capture_login_shell_environment_for(shell, home, zdotdir) else {
            return false;
        };
        let after = collect_profile_stamps(kind, home, zdotdir);
        if before != after {
            return false;
        }
        if let Ok(mut guard) = self.cached.lock() {
            *guard = Some(CachedSnapshot {
                shell: shell.to_path_buf(),
                home: home.map(Path::to_path_buf),
                zdotdir: zdotdir.map(Path::to_path_buf),
                stamps: after,
                captured_at: Instant::now(),
                environment,
            });
            true
        } else {
            false
        }
    }

    /// Clears any cached snapshot.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.cached.lock() {
            *guard = None;
        }
    }
}

/// Identifies npm script lifecycle variables inherited from development runners.
#[must_use]
pub fn is_npm_launch_environment(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    is_npm_launch_key(&name)
}

fn is_npm_launch_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("npm_config_")
        || lower.starts_with("npm_package_")
        || lower.starts_with("npm_lifecycle_")
        || matches!(
            lower.as_str(),
            "npm_command" | "npm_execpath" | "npm_node_execpath" | "init_cwd"
        )
}

/// Captures the user's login interactive shell environment once, bounded by timeout and size.
///
/// Returns `None` when the shell dialect or OS does not support fast-start snapshots or when
/// the probe exits non-zero / times out / exceeds safety bounds so callers safely degrade.
#[must_use]
pub fn capture_login_shell_environment(shell: &Path) -> Option<ShellLoginEnvironment> {
    let home = current_home_dir();
    let zdotdir = current_zdotdir();
    capture_login_shell_environment_for(shell, home.as_deref(), zdotdir.as_deref())
}

fn capture_login_shell_environment_for(
    shell: &Path,
    home: Option<&Path>,
    zdotdir: Option<&Path>,
) -> Option<ShellLoginEnvironment> {
    #[cfg(target_os = "macos")]
    {
        capture_macos_login_environment(shell, home, zdotdir)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (home, zdotdir);
        capture_windows_profile_environment(shell)
    }
}

/// Runs `PowerShell` once with the user's profiles and reads the environment they leave
/// (ADR0575). Bytes go to the raw output stream, so neither formatting nor the console code
/// page can change them.
#[cfg(target_os = "windows")]
fn capture_windows_profile_environment(shell: &Path) -> Option<ShellLoginEnvironment> {
    if ShellKind::from_executable(shell)? != ShellKind::PowerShell {
        return None;
    }
    let token = BootstrapNonce::generate().to_hex();
    let (start, end) = (
        format!("__VIBE_LOGIN_ENV_START_{token}__"),
        format!("__VIBE_LOGIN_ENV_END_{token}__"),
    );
    let script = format!(
        "$z=[string][char]0; $t=$z+'{start}'+$z; \
         foreach($e in [Environment]::GetEnvironmentVariables().GetEnumerator()){{ \
         $k=[string]$e.Key; if($k -ieq 'PATH'){{$k='PATH'}}; $t+=$k+'='+$e.Value+$z }}; \
         $t+=$z+'{end}'+$z; $c=Get-Command -Name agy -ErrorAction SilentlyContinue | Select-Object -First 1; \
         if($c -and $c.CommandType -eq 'Application'){{$t+='file'+$z+$c.Source+$z}}\
         elseif($c){{$t+='alias'+$z+$z}}else{{$t+='none'+$z+$z}}; $t+=$z+$z; \
         $b=[Text.Encoding]::UTF8.GetBytes($t); $o=[Console]::OpenStandardOutput(); \
         $o.Write($b,0,$b.Length); $o.Flush()"
    );
    let mut command = Command::new(shell);
    crate::configure_background_command(&mut command);
    command
        .args(["-NoLogo", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if is_npm_launch_environment(&name) || name.to_string_lossy().starts_with("VIBE_BOOTSTRAP_")
        {
            command.env_remove(name);
        }
    }
    let output = crate::command_output_with_timeout(&mut command, CAPTURE_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_marked_env_bytes(&output.stdout, &start, &end)
}

#[cfg(target_os = "macos")]
fn capture_macos_login_environment(
    shell: &Path,
    home: Option<&Path>,
    zdotdir: Option<&Path>,
) -> Option<ShellLoginEnvironment> {
    let kind = ShellKind::from_executable(shell)?;
    if !matches!(kind, ShellKind::Zsh | ShellKind::Bash) {
        return None;
    }
    let token = BootstrapNonce::generate().to_hex();
    let start_marker = format!("__VIBE_LOGIN_ENV_START_{token}__");
    let end_marker = format!("__VIBE_LOGIN_ENV_END_{token}__");
    // The last two list the function's text and every name only the loaded profile defines.
    let (agy_kind, agy_path, agy_text, names) = if kind == ShellKind::Zsh {
        (
            "whence -w agy",
            "whence -p agy",
            "functions agy",
            "print -rl -- ${(k)functions} ${(k)aliases} ${(k)galiases}",
        )
    } else {
        (
            "type -t agy",
            "type -P agy",
            "declare -f agy",
            "compgen -A function; compgen -a",
        )
    };
    let script = format!(
        "printf '\\0{start_marker}\\0' && /usr/bin/env -0 && printf '\\0{end_marker}\\0' && \
         printf '%s\\0%s\\0%s\\0%s\\0' \"$({agy_kind} 2>/dev/null)\" \"$({agy_path} 2>/dev/null)\" \
         \"$({agy_text} 2>/dev/null)\" \"$({names} 2>/dev/null)\""
    );
    let mut command = Command::new(shell);
    command
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if is_npm_launch_environment(&name) || name.to_string_lossy().starts_with("VIBE_BOOTSTRAP_")
        {
            command.env_remove(name);
        }
    }
    if let Some(home) = home {
        command.env("HOME", home);
    }
    match zdotdir {
        Some(dir) => {
            command.env("ZDOTDIR", dir);
        }
        None => {
            command.env_remove("ZDOTDIR");
        }
    }
    let output = crate::command_output_with_timeout(&mut command, CAPTURE_TIMEOUT).ok()?;
    if !output.status.success() {
        return None;
    }
    parse_marked_env_bytes(&output.stdout, &start_marker, &end_marker)
}

fn parse_marked_env_bytes(
    stdout: &[u8],
    start_marker: &str,
    end_marker: &str,
) -> Option<ShellLoginEnvironment> {
    let mut start = Vec::with_capacity(start_marker.len() + 2);
    start.push(0);
    start.extend_from_slice(start_marker.as_bytes());
    start.push(0);

    let mut end = Vec::with_capacity(end_marker.len() + 2);
    end.push(0);
    end.extend_from_slice(end_marker.as_bytes());
    end.push(0);

    let start_index = find_subsequence(stdout, &start)?;
    let payload_start = start_index + start.len();
    let end_rel = find_subsequence(&stdout[payload_start..], &end)?;
    let payload = &stdout[payload_start..payload_start + end_rel];
    let mut environment = parse_nul_env_payload(payload)?;
    environment.agy = parse_shell_agy(
        &stdout[payload_start + end_rel + end.len()..],
        &environment.entries,
    );
    Some(environment)
}

/// Parses `<kind>\0<path>\0<function text>\0<profile names>\0`, where kind is zsh's
/// `agy: function` or bash's `function`.
fn parse_shell_agy(trailer: &[u8], environment: &[(String, String)]) -> Option<ShellAgy> {
    let mut fields = trailer.split(|&byte| byte == 0);
    let kind = std::str::from_utf8(fields.next()?).ok()?;
    let path = std::str::from_utf8(fields.next()?).ok()?;
    let text = fields.next()?;
    let names = fields.next();
    match kind.strip_prefix("agy: ").unwrap_or(kind) {
        "alias" => Some(ShellAgy::Defined(None)),
        "function" => Some(ShellAgy::Defined(
            std::str::from_utf8(text)
                .ok()
                .zip(names.and_then(|names| std::str::from_utf8(names).ok()))
                .filter(|(text, names)| is_standalone_agy_function(text, names, environment))
                .map(|(text, _)| text.to_owned()),
        )),
        "command" | "hashed" | "file" | "none" | "" => Some(ShellAgy::Path(
            (!path.is_empty()).then(|| PathBuf::from(path)),
        )),
        _ => None,
    }
}

const MAX_AGY_FUNCTION_BYTES: usize = 8 * 1024;

/// Whether an `agy` function behaves the same without the profile that defined it: it names no
/// other function or alias, reads only its arguments and exported variables, and uses only
/// syntax that shell options cannot change. Anything else is refused, assignments included, so
/// a key set inside the function is never copied (ADR0569).
fn is_standalone_agy_function(
    text: &str,
    profile_names: &str,
    environment: &[(String, String)],
) -> bool {
    // zsh prints `agy () {`, bash `agy () ` and the brace on the next line.
    let Some(body) = text
        .strip_prefix("agy ()")
        .map(str::trim)
        .and_then(|body| body.strip_prefix('{'))
        .and_then(|body| body.strip_suffix('}'))
    else {
        return false;
    };
    if text.len() > MAX_AGY_FUNCTION_BYTES {
        return false;
    }
    // Quoted text stays part of its word, so `"name"` is still recognised as a command name.
    let mut words = vec![String::new()];
    let mut characters = body.chars().peekable();
    while let Some(character) = characters.next() {
        let word = words.last_mut().expect("one word");
        match character {
            '\'' => loop {
                match characters.next() {
                    Some('\'') => break,
                    Some(quoted) if !quoted.is_control() => word.push(quoted),
                    _ => return false,
                }
            },
            '"' => loop {
                match characters.next() {
                    Some('"') => break,
                    Some('$') => {
                        let braced = characters.next_if_eq(&'{').is_some();
                        let mut name = String::new();
                        if let Some(argument) =
                            characters.next_if(|c| *c == '@' || c.is_ascii_digit())
                        {
                            name.push(argument);
                        } else {
                            while let Some(part) =
                                characters.next_if(|c| *c == '_' || c.is_ascii_alphanumeric())
                            {
                                name.push(part);
                            }
                            if !environment.iter().any(|(key, _)| *key == name) {
                                return false;
                            }
                        }
                        // `$NAME[…]` and `$NAME:…` mean different things to zsh and bash.
                        if (braced && characters.next() != Some('}'))
                            || matches!(characters.peek(), Some('[' | ':'))
                        {
                            return false;
                        }
                        word.push('$');
                    }
                    Some('\\' | '`' | '!') | None => return false,
                    Some(quoted) if quoted.is_control() => return false,
                    Some(quoted) => word.push(quoted),
                }
            },
            ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')' | '<' | '>' => {
                words.push(String::new());
            }
            '[' | ']' | '{' | '}' | '!' | '-' | '_' | '.' | '/' | ':' | '+' | '@' | '%' => {
                word.push(character);
            }
            _ if character.is_ascii_alphanumeric() => word.push(character),
            _ => return false,
        }
    }
    let glob_or_brace = |word: &str| {
        word.contains(['[', ']', '{', '}', '!'])
            && !matches!(word, "[" | "]" | "[[" | "]]" | "{" | "}" | "!")
    };
    words.iter().filter(|word| !word.is_empty()).all(|word| {
        !glob_or_brace(word)
            && !matches!(word.as_str(), "eval" | "source" | "." | "autoload")
            && (word == "agy" || !profile_names.lines().any(|name| name == word))
    })
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_nul_env_payload(payload: &[u8]) -> Option<ShellLoginEnvironment> {
    let mut entries = Vec::new();
    let mut total_bytes = 0usize;
    for chunk in payload.split(|&byte| byte == 0) {
        if chunk.is_empty() {
            continue;
        }
        let Ok(entry) = std::str::from_utf8(chunk) else {
            continue;
        };
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        if !valid_env_key(key) || should_skip_captured_key(key) {
            continue;
        }
        total_bytes = total_bytes.saturating_add(key.len() + value.len());
        if entries.len() >= MAX_ENTRIES || total_bytes > MAX_TOTAL_BYTES {
            return None;
        }
        entries.push((key.to_owned(), value.to_owned()));
    }
    Some(ShellLoginEnvironment { entries, agy: None })
}

/// What the built-in terminal can display, for programs started in it (ADR0588).
///
/// An application opened from Finder or the Dock has no `TERM`. Line editors then assume the
/// cursor cannot move left, so Backspace prints spaces instead of erasing. The renderer is always
/// the same, so an inherited value describes some other terminal and is replaced.
#[cfg(not(target_os = "windows"))]
#[must_use]
pub const fn terminal_type_environment() -> &'static [(&'static str, &'static str)] {
    &[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")]
}

/// Windows consoles do not describe themselves through the environment.
#[cfg(target_os = "windows")]
#[must_use]
pub const fn terminal_type_environment() -> &'static [(&'static str, &'static str)] {
    &[]
}

/// The locale for a terminal program when `configured` finds none in its environment (ADR0589).
///
/// Without one, zsh treats Chinese input as single bytes and shows it as garbage. Only newer macOS
/// versions add a default in `/etc/zprofile`; this one exists on every version.
#[must_use]
pub fn missing_locale_environment(
    configured: impl Fn(&str) -> bool,
) -> Option<(&'static str, &'static str)> {
    (cfg!(target_os = "macos") && !["LC_ALL", "LC_CTYPE", "LANG"].into_iter().any(configured))
        .then_some(("LANG", "en_US.UTF-8"))
}

fn valid_env_key(key: &str) -> bool {
    !key.is_empty() && !key.contains('=') && !key.chars().any(char::is_control)
}

fn should_skip_captured_key(key: &str) -> bool {
    matches!(
        key,
        "PWD"
            | "OLDPWD"
            | "SHLVL"
            | "_"
            | "TERM"
            | "TERM_PROGRAM"
            | "TERM_PROGRAM_VERSION"
            | "TERM_SESSION_ID"
            | "LINES"
            | "COLUMNS"
            | "TTY"
            | "PPID"
            | "RANDOM"
            | "SECONDS"
            | "LINENO"
            | "EPOCHSECONDS"
            | "EPOCHREALTIME"
            | "HISTCMD"
            | "ZDOTDIR"
            | "PS1"
            | "PS2"
            | "RPS1"
            | "PROMPT"
            | "RPROMPT"
            | "CODEX_INTERNAL_ORIGINATOR_OVERRIDE"
            | BOOTSTRAP_NONCE_ENV
            | BOOTSTRAP_ENDPOINT_ENV
            | CLAUDE_LAUNCH_SETTINGS_ENV
            | PI_LAUNCH_EXTENSION_ENV
            | PI_EXECUTABLE_ENV
            | AGY_LAUNCH_HOOKS_DIR_ENV
            | AGY_EXECUTABLE_ENV
    ) || key.starts_with("VIBE_BOOTSTRAP_")
        || is_npm_launch_key(key)
}

fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn current_zdotdir() -> Option<PathBuf> {
    std::env::var_os("ZDOTDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn collect_profile_stamps(
    kind: ShellKind,
    home: Option<&Path>,
    zdotdir: Option<&Path>,
) -> Vec<ProfileFileStamp> {
    let mut paths = Vec::new();
    match kind {
        ShellKind::Zsh => {
            let zbase = zdotdir.or(home);
            if let Some(base) = zbase {
                for name in [".zshenv", ".zprofile", ".zshrc", ".zlogin"] {
                    paths.push(base.join(name));
                }
            }
            if let Some(home) = home {
                for name in [".bash_profile", ".profile"] {
                    paths.push(home.join(name));
                }
            }
            #[cfg(target_os = "macos")]
            for system in ["/etc/zshenv", "/etc/zprofile", "/etc/zshrc", "/etc/zlogin"] {
                paths.push(PathBuf::from(system));
            }
        }
        ShellKind::Bash => {
            if let Some(home) = home {
                for name in [".bash_profile", ".bash_login", ".profile", ".bashrc"] {
                    paths.push(home.join(name));
                }
            }
            #[cfg(target_os = "macos")]
            for system in ["/etc/profile", "/etc/bashrc"] {
                paths.push(PathBuf::from(system));
            }
        }
        ShellKind::PowerShell =>
        {
            #[cfg(target_os = "windows")]
            for root in ["USERPROFILE", "OneDrive"] {
                let Some(root) = std::env::var_os(root).filter(|root| !root.is_empty()) else {
                    continue;
                };
                for folder in ["WindowsPowerShell", "PowerShell"] {
                    for name in ["profile.ps1", "Microsoft.PowerShell_profile.ps1"] {
                        paths.push(Path::new(&root).join("Documents").join(folder).join(name));
                    }
                }
            }
        }
    }
    paths.into_iter().map(ProfileFileStamp::read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_extracts_marked_env_ignores_noise_and_filters_unsafe_keys() {
        let mut raw = Vec::new();
        raw.extend_from_slice(b"Welcome banner from zshrc\n\0START\0");
        raw.extend_from_slice(b"PATH=/custom/bin:/usr/bin\0");
        raw.extend_from_slice(b"HTTP_PROXY=http://127.0.0.1:7890\0");
        raw.extend_from_slice(b"MULTILINE=line1\nline2\0");
        raw.extend_from_slice(b"PWD=/tmp/wrong\0");
        raw.extend_from_slice(b"SHLVL=4\0");
        raw.extend_from_slice(b"TERM=dumb\0");
        raw.extend_from_slice(b"ZDOTDIR=/tmp/vibe-shell\0");
        raw.extend_from_slice(b"VIBE_BOOTSTRAP_NONCE=secret\0");
        raw.extend_from_slice(b"VIBE_CLAUDE_LAUNCH_SETTINGS=/tmp/settings.json\0");
        raw.extend_from_slice(b"npm_config_prefix=/tmp/npm\0");
        raw.extend_from_slice(b"\0END\0trailing noise\n");

        let parsed = parse_marked_env_bytes(&raw, "START", "END").expect("parsed env");
        assert_eq!(
            parsed.entries(),
            &[
                ("PATH".to_owned(), "/custom/bin:/usr/bin".to_owned()),
                ("HTTP_PROXY".to_owned(), "http://127.0.0.1:7890".to_owned()),
                ("MULTILINE".to_owned(), "line1\nline2".to_owned()),
            ]
        );
        let debug = format!("{parsed:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("7890"));
        assert!(!debug.contains("/custom/bin"));
    }

    #[test]
    fn parser_rejects_missing_end_marker_or_oversized_payload() {
        assert!(parse_marked_env_bytes(b"\0START\0A=1\0", "START", "END").is_none());
        let mut huge = Vec::new();
        huge.extend_from_slice(b"\0START\0");
        for i in 0..=MAX_ENTRIES {
            huge.extend_from_slice(format!("K{i}=V\0").as_bytes());
        }
        huge.extend_from_slice(b"\0END\0");
        assert!(parse_marked_env_bytes(&huge, "START", "END").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn capture_reports_how_the_shell_resolves_agy() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let agy = dir.path().join("agy");
        std::fs::write(&agy, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = format!("export PATH='{}':/usr/bin:/bin\n", dir.path().display());
        for (shell, rc) in [("/bin/zsh", ".zshrc"), ("/bin/bash", ".bash_profile")] {
            for (extra, custom, custom_elsewhere, standalone) in [
                ("", false, true, false),
                ("agy() { command agy \"$@\"; }\n", true, true, true),
                (
                    "helper() { :; }\nagy() { helper; command agy \"$@\"; }\n",
                    true,
                    true,
                    false,
                ),
                ("alias agy='agy --sandbox'\n", true, true, false),
                ("export PATH=/usr/bin:/bin\n", false, false, false),
            ] {
                std::fs::write(dir.path().join(rc), format!("{path}{extra}")).unwrap();
                let captured = capture_login_shell_environment_for(
                    Path::new(shell),
                    Some(dir.path()),
                    Some(dir.path()),
                )
                .expect("captured");
                assert_eq!(captured.agy_is_customized(&agy), custom, "{shell} {extra}");
                assert_eq!(
                    captured.standalone_agy_function().is_some(),
                    standalone,
                    "{shell} {extra} standalone"
                );
                assert_eq!(
                    captured.agy_is_customized(Path::new("/usr/bin/true")),
                    custom_elsewhere,
                    "{shell} {extra} elsewhere"
                );
            }
        }
    }

    #[test]
    fn only_self_contained_agy_functions_are_kept() {
        let environment = [("HOME".to_owned(), "/Users/me".to_owned())];
        let names = "agy\nnvm\nmy-helper\nll";
        let keeps = |body: &str| {
            is_standalone_agy_function(&format!("agy () {{\n{body}\n}}"), names, &environment)
        };
        for body in [
            "\tif [ -x '/Applications/my app/x' ]\n\tthen\n\t\t'/Applications/my app/x' agy run \"$@\"\n\telse\n\t\tcommand agy \"$@\"\n\tfi",
            "command agy --model fast \"$@\" 2> /dev/null",
            "\"$HOME/bin/wrap\" \"$1\" \"${HOME}/x\" \"$@\"",
        ] {
            assert!(keeps(body), "{body}");
        }
        for body in [
            "nvm use 20; command agy \"$@\"",
            "\"my-helper\" \"$@\"",
            "'ll' \"$@\"",
            "KEY=secret command agy \"$@\"",
            "command agy \"$UNEXPORTED\" \"$@\"",
            "command agy \"${HOME:-x}\"",
            "command agy \"$HOME[1]\"",
            "command agy $HOME",
            "command agy \"$(cat key)\"",
            "command agy `cat key`",
            "command agy *.md",
            "command agy [ab]c",
            "command agy ~/x",
            "eval 'nvm use'",
            "source ./x",
            ". ./x",
            "command agy \"unterminated",
        ] {
            assert!(!keeps(body), "{body}");
        }
        assert!(!is_standalone_agy_function("", names, &environment));
        let long = format!("command agy {}", "x".repeat(MAX_AGY_FUNCTION_BYTES));
        assert!(!keeps(&long));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cache_captures_isolated_zsh_and_bash_profiles_and_invalidates_on_edit() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join(".zshrc"),
            "printf 'noisy stdout banner\\n'\nexport VIBE_FAST_START_TEST_VAR=from_zshrc_v1\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".bash_profile"),
            "printf 'noisy bash banner\\n'\nexport VIBE_FAST_START_TEST_VAR=from_bash_v1\n",
        )
        .unwrap();

        let cache = ShellLoginEnvironmentCache::new();
        let zsh = Path::new("/bin/zsh");
        assert!(cache.refresh_blocking_for(zsh, Some(dir.path()), Some(dir.path())));
        let fresh = cache
            .lookup_if_valid_for(zsh, Some(dir.path()), Some(dir.path()), Instant::now())
            .expect("fresh zsh snapshot");
        assert!(!fresh.needs_refresh);
        assert!(
            fresh
                .environment
                .entries()
                .iter()
                .any(|(k, v)| k == "VIBE_FAST_START_TEST_VAR" && v == "from_zshrc_v1")
        );

        // Editing the rc file immediately hard-invalidates the cached snapshot.
        std::fs::write(
            dir.path().join(".zshrc"),
            "export VIBE_FAST_START_TEST_VAR=from_zshrc_v2_longer\n",
        )
        .unwrap();
        assert!(
            cache
                .lookup_if_valid_for(zsh, Some(dir.path()), Some(dir.path()), Instant::now())
                .is_none()
        );

        // Unchanged rc after REFRESH_AFTER still hits immediately (ADR0417) and flags background refresh.
        assert!(cache.refresh_blocking_for(zsh, Some(dir.path()), Some(dir.path())));
        let aged = cache
            .lookup_if_valid_for(
                zsh,
                Some(dir.path()),
                Some(dir.path()),
                Instant::now() + REFRESH_AFTER + Duration::from_secs(1),
            )
            .expect("unchanged rc stays valid past REFRESH_AFTER");
        assert!(aged.needs_refresh);
        assert!(
            aged.environment
                .entries()
                .iter()
                .any(|(k, v)| k == "VIBE_FAST_START_TEST_VAR" && v == "from_zshrc_v2_longer")
        );

        // Bash login capture also works with isolated HOME.
        let bash = Path::new("/bin/bash");
        assert!(cache.refresh_blocking_for(bash, Some(dir.path()), None));
        let bash_fresh = cache
            .lookup_if_valid_for(bash, Some(dir.path()), None, Instant::now())
            .expect("fresh bash snapshot");
        assert!(
            bash_fresh
                .environment
                .entries()
                .iter()
                .any(|(k, v)| k == "VIBE_FAST_START_TEST_VAR" && v == "from_bash_v1")
        );
    }
}
