//! Shell-first bootstrap planning for embedded terminals.
//!
//! The platform layer only builds the shell argv and environment that make the
//! user's shell run a bootstrap helper in the foreground and then return to an
//! interactive prompt. It never injects commands into a PTY, never parses a
//! prompt, and never decides OS behaviour outside this module.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use uuid::Uuid;
use zeroize::Zeroize;

use crate::{PlatformError, PlatformErrorCode, ProcessIdentity};

/// Environment variable that carries the single-use bootstrap nonce to the helper.
pub const BOOTSTRAP_NONCE_ENV: &str = "VIBE_BOOTSTRAP_NONCE";
/// Environment variable that carries the private bootstrap control endpoint to the helper.
pub const BOOTSTRAP_ENDPOINT_ENV: &str = "VIBE_BOOTSTRAP_ENDPOINT";

pub struct BootstrapInterruptGuard {
    #[cfg(target_os = "macos")]
    _interrupt: tokio::signal::unix::Signal,
    #[cfg(target_os = "windows")]
    _interrupt: tokio::signal::windows::CtrlC,
}

/// Keeps the helper alive to report a foreground tool's interrupt-driven exit.
///
/// # Errors
/// Returns an error when the native interrupt handler cannot be registered.
pub fn bootstrap_interrupt_guard() -> Result<BootstrapInterruptGuard, PlatformError> {
    #[cfg(target_os = "macos")]
    let interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt());
    #[cfg(target_os = "windows")]
    let interrupt = tokio::signal::windows::ctrl_c();
    Ok(BootstrapInterruptGuard {
        _interrupt: interrupt
            .map_err(|_| PlatformError::unavailable("register bootstrap interrupt handler"))?,
    })
}

const NONCE_BYTES: usize = 32;
const NONCE_HEX_LENGTH: usize = NONCE_BYTES * 2;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Supported interactive shell dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Zsh,
    Bash,
    PowerShell,
}

impl ShellKind {
    /// Detects a supported shell dialect from an executable name.
    ///
    /// Unknown shells return `None`; callers must degrade safely instead of guessing.
    #[must_use]
    pub fn from_executable(path: &Path) -> Option<Self> {
        // Accept both separators so detection is stable when a plan is inspected
        // on a host whose native path grammar differs from the target shell.
        let text = path.to_str()?;
        let name = text.rsplit(['/', '\\']).next()?.to_ascii_lowercase();
        let stem = name.strip_suffix(".exe").unwrap_or(name.as_str());
        match stem {
            "zsh" => Some(Self::Zsh),
            "bash" => Some(Self::Bash),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            _ => None,
        }
    }
}

/// A single-use, high-entropy correlation token for one bootstrap launch.
#[derive(Clone, PartialEq, Eq)]
pub struct BootstrapNonce([u8; NONCE_BYTES]);

impl BootstrapNonce {
    /// Generates a fresh 256-bit nonce.
    #[must_use]
    pub fn generate() -> Self {
        let mut bytes = [0_u8; NONCE_BYTES];
        bytes[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        bytes[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self(bytes)
    }

    /// Parses a nonce from its 64-character hexadecimal form.
    ///
    /// # Errors
    ///
    /// Returns [`PlatformErrorCode::InvalidInput`] for a wrong length or non-hex input.
    pub fn from_hex(text: &str) -> Result<Self, PlatformError> {
        let bytes = text.as_bytes();
        if bytes.len() != NONCE_HEX_LENGTH {
            return Err(invalid_input(
                "bootstrap nonce must be 64 hexadecimal characters",
            ));
        }
        let mut nonce = [0_u8; NONCE_BYTES];
        for (target, pair) in nonce.iter_mut().zip(bytes.chunks_exact(2)) {
            let high = hex_digit(pair[0])
                .ok_or_else(|| invalid_input("bootstrap nonce contains a non-hex character"))?;
            let low = hex_digit(pair[1])
                .ok_or_else(|| invalid_input("bootstrap nonce contains a non-hex character"))?;
            *target = (high << 4) | low;
        }
        Ok(Self(nonce))
    }

    /// Renders the nonce as 64 lowercase hexadecimal characters.
    #[must_use]
    pub fn to_hex(&self) -> String {
        let mut text = String::with_capacity(NONCE_HEX_LENGTH);
        for byte in self.0 {
            text.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            text.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        text
    }

    /// Compares two nonces without early exit.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let mut difference = 0_u8;
        for (left, right) in self.0.iter().zip(other.0.iter()) {
            difference |= *left ^ *right;
        }
        difference == 0
    }
}

impl fmt::Debug for BootstrapNonce {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BootstrapNonce([REDACTED])")
    }
}

impl Drop for BootstrapNonce {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Everything the platform layer needs to plan a shell-first terminal launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapLaunchSpec {
    /// Absolute path to the user's shell executable.
    pub shell: PathBuf,
    /// Working directory inherited by the shell and its foreground helper.
    pub working_directory: PathBuf,
    /// Absolute path to the bundled bootstrap helper executable.
    pub helper_executable: PathBuf,
    /// Arguments passed to the helper, including the AI tool command and its arguments.
    pub helper_arguments: Vec<String>,
    /// Nonce this launch expects the helper to report exactly once.
    pub nonce: BootstrapNonce,
    /// Extra environment variables inherited by the shell and helper.
    pub environment: Vec<(String, String)>,
    /// When true, run the foreground helper before loading user interactive shell profiles so
    /// AI startup does not wait on `.zprofile`/`.zshrc`/`.bash_profile`/`$PROFILE` (ADR0416).
    pub defer_profile: bool,
}

/// A platform-built shell invocation that starts the helper and then keeps the shell alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapLaunchPlan {
    /// Shell executable to spawn as the PTY root process.
    pub shell_executable: PathBuf,
    /// Shell arguments that run the helper in the foreground and then enter an interactive shell.
    pub shell_arguments: Vec<String>,
    /// Working directory for the PTY root process.
    pub working_directory: PathBuf,
    /// Environment for the PTY root process, including the bootstrap nonce.
    pub environment: Vec<(String, String)>,
    /// Detected shell dialect used to build the arguments.
    pub kind: ShellKind,
    pub startup_script: Option<String>,
    /// When true, `startup_script` runs before user profiles and `post_rc_script` defines Vibe's
    /// interactive shell wrapper functions after user profiles finish loading.
    pub defer_profile: bool,
    pub post_rc_script: Option<String>,
}

pub struct BootstrapStartupFiles {
    #[cfg(target_os = "macos")]
    _directory: tempfile::TempDir,
}

/// Stages private startup hooks, retained by the caller for the shell lifetime.
///
/// # Errors
/// Returns an error when a private startup directory or file cannot be created.
pub fn prepare_bootstrap_startup(
    plan: &mut BootstrapLaunchPlan,
) -> Result<Option<BootstrapStartupFiles>, PlatformError> {
    #[cfg(target_os = "macos")]
    {
        let Some(script) = plan.startup_script.clone() else {
            return Ok(None);
        };
        let directory = tempfile::Builder::new()
            .prefix("vibe-shell-")
            .tempdir()
            .map_err(|_| PlatformError::unavailable("create private shell startup directory"))?;
        match plan.kind {
            ShellKind::Zsh => {
                prepare_zsh_startup(directory.path(), plan, &script)?;
            }
            ShellKind::Bash => {
                let path = directory.path().join("bashrc");
                let profile_block = "if [ -r /etc/profile ]; then . /etc/profile; fi\nfor __vibe_profile in \"$HOME/.bash_profile\" \"$HOME/.bash_login\" \"$HOME/.profile\"; do\nif [ -r \"$__vibe_profile\" ]; then . \"$__vibe_profile\"; break; fi\ndone\nunset __vibe_profile\n";
                let mut content = String::new();
                if plan.defer_profile {
                    content.push_str(&script);
                    // ADR0421: keep stray Ctrl+C after AI exit from aborting deferred profile load,
                    // then restore SIGINT unless user rc files installed their own INT trap.
                    content.push_str("trap '' INT\n");
                    content.push_str(profile_block);
                    content.push_str(
                        "if [ \"$(trap -p INT)\" = \"trap -- '' SIGINT\" ]; then trap - INT; fi\n",
                    );
                    if let Some(post_rc) = &plan.post_rc_script {
                        content.push_str(post_rc);
                    }
                } else {
                    content.push_str(profile_block);
                    content.push_str(&script);
                }
                write_startup(&path, &content)?;
                plan.shell_arguments = vec![
                    "--rcfile".to_owned(),
                    path.to_string_lossy().into_owned(),
                    "-i".to_owned(),
                ];
            }
            ShellKind::PowerShell => return Ok(None),
        }
        Ok(Some(BootstrapStartupFiles {
            _directory: directory,
        }))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = plan;
        Ok(None)
    }
}

#[cfg(target_os = "macos")]
fn prepare_zsh_startup(
    directory: &Path,
    plan: &mut BootstrapLaunchPlan,
    script: &str,
) -> Result<(), PlatformError> {
    let mut environment = "typeset -g __vibe_bootstrap_root=$ZDOTDIR\n\
        typeset -g __vibe_user_zdotdir_set=${VIBE_BOOTSTRAP_ZDOTDIR_SET:-0}\n\
        typeset -g __vibe_user_zdotdir=${VIBE_BOOTSTRAP_ZDOTDIR-}\n\
        unset VIBE_BOOTSTRAP_ZDOTDIR VIBE_BOOTSTRAP_ZDOTDIR_SET\n\
        if [[ $__vibe_user_zdotdir_set == 1 ]]; then ZDOTDIR=$__vibe_user_zdotdir; else unset ZDOTDIR; fi\n"
        .to_owned();
    if plan.defer_profile {
        // ADR0416: run the AI tool before sourcing user profiles, with user's ZDOTDIR already
        // restored so any subshell spawned by the tool never re-enters Vibe's startup directory.
        environment.push_str(script);
        // ADR0421: keep stray Ctrl+C after AI exit from aborting deferred .zprofile/.zshrc/.zlogin;
        // restored in .zlogin unless user rc installs its own TRAPINT or INT trap.
        environment.push_str("TRAPINT() { : __vibe_defer_int; return 0; }\n");
    }
    environment.push_str(
        "if [[ -r ${ZDOTDIR-$HOME}/.zshenv ]]; then source \"${ZDOTDIR-$HOME}/.zshenv\"; fi\n\
         __vibe_user_zdotdir=${ZDOTDIR-$HOME}\n\
         __vibe_user_zdotdir_set=${+ZDOTDIR}\n\
         ZDOTDIR=$__vibe_bootstrap_root\n",
    );
    write_startup(&directory.join(".zshenv"), &environment)?;
    for file in [".zprofile", ".zshrc", ".zlogin"] {
        let mut content = format!(
            "if [[ $__vibe_user_zdotdir_set == 1 ]]; then ZDOTDIR=$__vibe_user_zdotdir; else unset ZDOTDIR; fi\n\
             if [[ -r ${{ZDOTDIR-$HOME}}/{file} ]]; then source \"${{ZDOTDIR-$HOME}}/{file}\"; fi\n\
             __vibe_user_zdotdir=${{ZDOTDIR-$HOME}}\n\
             __vibe_user_zdotdir_set=${{+ZDOTDIR}}\n"
        );
        if file == ".zlogin" {
            content.push_str(
                "if [[ $__vibe_user_zdotdir_set == 0 ]]; then unset ZDOTDIR; fi\n\
                 unset __vibe_bootstrap_root __vibe_user_zdotdir __vibe_user_zdotdir_set \
                 VIBE_BOOTSTRAP_ZDOTDIR VIBE_BOOTSTRAP_ZDOTDIR_SET\n",
            );
            if plan.defer_profile {
                content.push_str(
                    "if [[ ${functions[TRAPINT]-} == *__vibe_defer_int* ]]; then unfunction TRAPINT; fi\n",
                );
                content.push_str("unset ");
                content.push_str(BOOTSTRAP_NONCE_ENV);
                content.push(' ');
                content.push_str(BOOTSTRAP_ENDPOINT_ENV);
                content.push('\n');
                if let Some(post_rc) = &plan.post_rc_script {
                    content.push_str(post_rc);
                }
            } else {
                content.push_str(script);
            }
        } else {
            content.push_str("ZDOTDIR=$__vibe_bootstrap_root\n");
        }
        write_startup(&directory.join(file), &content)?;
    }
    let original = plan
        .environment
        .iter()
        .find(|(name, _)| name == "ZDOTDIR")
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var("ZDOTDIR").ok());
    plan.environment.retain(|(name, _)| name != "ZDOTDIR");
    plan.environment.push((
        "VIBE_BOOTSTRAP_ZDOTDIR_SET".to_owned(),
        if original.is_some() { "1" } else { "0" }.to_owned(),
    ));
    plan.environment.push((
        "VIBE_BOOTSTRAP_ZDOTDIR".to_owned(),
        original.unwrap_or_default(),
    ));
    plan.environment.push((
        "ZDOTDIR".to_owned(),
        directory.to_string_lossy().into_owned(),
    ));
    Ok(())
}

#[cfg(target_os = "macos")]
fn write_startup(path: &Path, content: &str) -> Result<(), PlatformError> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(|_| PlatformError::unavailable("create private shell startup file"))?;
    file.write_all(content.as_bytes())
        .map_err(|_| PlatformError::unavailable("write private shell startup file"))
}

/// Builds the platform-specific shell invocation for a shell-first terminal.
///
/// The returned plan makes the shell a stable PTY root, runs the helper as its
/// foreground child, and returns the user to an interactive prompt when the
/// helper exits. Arguments are quoted for the detected dialect, so helper and
/// tool arguments cannot inject additional shell commands.
///
/// # Errors
///
/// Returns [`PlatformErrorCode::InvalidInput`] for unsupported shells, empty or
/// control-character-bearing paths and arguments, or invalid UTF-8 paths.
pub fn build_bootstrap_launch_plan(
    spec: &BootstrapLaunchSpec,
) -> Result<BootstrapLaunchPlan, PlatformError> {
    path_text(&spec.shell, "shell executable")?;
    let helper = path_text(&spec.helper_executable, "bootstrap helper")?;
    let directory = child_directory(&spec.working_directory);
    let working_directory = path_text(&directory, "working directory")?;
    for argument in &spec.helper_arguments {
        validate_text(argument, "bootstrap helper argument")?;
    }
    let kind = ShellKind::from_executable(&spec.shell)
        .ok_or_else(|| invalid_input("shell-first requires zsh, bash or PowerShell"))?;
    let mut environment: Vec<(String, String)> = spec
        .environment
        .iter()
        .filter(|(key, _)| key.as_str() != BOOTSTRAP_NONCE_ENV)
        .cloned()
        .collect();
    environment.push((BOOTSTRAP_NONCE_ENV.to_owned(), spec.nonce.to_hex()));
    let shell_arguments = match kind {
        ShellKind::Zsh | ShellKind::Bash => {
            vec!["-l".to_owned(), "-i".to_owned()]
        }
        ShellKind::PowerShell => {
            let script = if spec.defer_profile {
                powershell_deferred_script(working_directory, helper, &spec.helper_arguments)
            } else {
                powershell_script(working_directory, helper, &spec.helper_arguments)
            };
            let mut arguments = vec!["-NoLogo".to_owned()];
            if spec.defer_profile {
                arguments.push("-NoProfile".to_owned());
            }
            arguments.extend([
                "-NoExit".to_owned(),
                "-EncodedCommand".to_owned(),
                encode_powershell(&script),
            ]);
            arguments
        }
    };
    let (startup_script, post_rc_script) = if matches!(kind, ShellKind::Zsh | ShellKind::Bash) {
        if spec.defer_profile {
            (
                Some(posix_helper_script(helper, &spec.helper_arguments)),
                Some(posix_wrapper_functions()),
            )
        } else {
            (Some(posix_script(helper, &spec.helper_arguments)), None)
        }
    } else {
        (None, None)
    };
    Ok(BootstrapLaunchPlan {
        shell_executable: spec.shell.clone(),
        shell_arguments,
        working_directory: directory,
        environment,
        kind,
        startup_script,
        defer_profile: spec.defer_profile,
        post_rc_script,
    })
}

/// Environment variable naming the private per-launch Claude settings file (ADR0381).
///
/// The built-in shell's `claude` function injects it only for interactive sessions; it never
/// modifies user rc files, PATH or Claude configuration.
pub const CLAUDE_LAUNCH_SETTINGS_ENV: &str = "VIBE_CLAUDE_LAUNCH_SETTINGS";

/// Claude subcommands that manage the tool rather than start an interactive session.
const CLAUDE_MANAGEMENT_COMMANDS: &str = "mcp|config|update|upgrade|doctor|install|plugin|plugins|setup-token|migrate-installer|agents|auth|login|logout|api-key";

/// Defined after the user's rc files so PATH reordering cannot bypass it. `function name` keeps
/// zsh/bash from alias-expanding the name; a user alias still expands to this function.
fn posix_claude_function() -> String {
    format!(
        "function claude {{\n\
         local __vibe_settings=\"${{{CLAUDE_LAUNCH_SETTINGS_ENV}-}}\" __vibe_arg\n\
         if [ -z \"$__vibe_settings\" ] || [ ! -r \"$__vibe_settings\" ] || [ ! -t 0 ] || [ ! -t 1 ]; then command claude \"$@\"; return; fi\n\
         case \"${{1-}}\" in {CLAUDE_MANAGEMENT_COMMANDS}) command claude \"$@\"; return;; esac\n\
         for __vibe_arg in \"$@\"; do case \"$__vibe_arg\" in -p|--print|--settings|--settings=*) command claude \"$@\"; return;; esac; done\n\
         command claude --settings \"$__vibe_settings\" \"$@\"\n\
         }}\n"
    )
}

fn powershell_claude_function() -> String {
    let management = CLAUDE_MANAGEMENT_COMMANDS
        .split('|')
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "function global:claude {{\n\
         $vibeApp = Get-Command -Name claude -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1\n\
         if (-not $vibeApp) {{ Write-Error 'claude: command not found'; return }}\n\
         $vibeSettings = $env:{CLAUDE_LAUNCH_SETTINGS_ENV}\n\
         $vibeInject = $vibeSettings -and (Test-Path -LiteralPath $vibeSettings) -and -not [Console]::IsInputRedirected -and -not [Console]::IsOutputRedirected\n\
         if ($vibeInject -and $args.Count -gt 0 -and @({management}) -contains [string]$args[0]) {{ $vibeInject = $false }}\n\
         foreach ($vibeArg in $args) {{ $vibeText = [string]$vibeArg; if (@('-p','--print','--settings') -contains $vibeText -or $vibeText.StartsWith('--settings=')) {{ $vibeInject = $false }} }}\n\
         if ($vibeInject) {{ & $vibeApp.Source --settings $vibeSettings @args }} else {{ & $vibeApp.Source @args }}\n\
         }}\n"
    )
}

/// Environment variables naming Vibe's per-launch pi extension and the pi executable the
/// Service uses (ADR0392). The built-in shell's `pi` function injects the extension only for
/// that exact executable in interactive sessions; it never modifies rc files, PATH or pi config.
pub const PI_LAUNCH_EXTENSION_ENV: &str = "VIBE_PI_LAUNCH_EXTENSION";
pub const PI_EXECUTABLE_ENV: &str = "VIBE_PI_EXECUTABLE";

/// pi subcommands that manage packages rather than start an interactive session.
const PI_MANAGEMENT_COMMANDS: &str = "install|remove|uninstall|update|list|config";
/// Arguments that make pi non-interactive or print-and-exit.
const PI_PASSTHROUGH_ARGUMENTS: &str =
    "-p|--print|--mode|--mode=*|--export|--export=*|--list-models|-h|--help|-v|--version";

/// `[ a -ef b ]` compares the files symlinks resolve to, in both zsh and bash.
fn posix_pi_function() -> String {
    format!(
        "function pi {{\n\
         local __vibe_extension=\"${{{PI_LAUNCH_EXTENSION_ENV}-}}\" __vibe_pi=\"${{{PI_EXECUTABLE_ENV}-}}\" __vibe_bin __vibe_arg\n\
         __vibe_bin=$( (builtin whence -p pi) 2>/dev/null || type -P pi 2>/dev/null )\n\
         if [ -z \"$__vibe_extension\" ] || [ ! -r \"$__vibe_extension\" ] || [ -z \"$__vibe_bin\" ] || [ -z \"$__vibe_pi\" ] || ! [ \"$__vibe_bin\" -ef \"$__vibe_pi\" ] || [ ! -t 0 ] || [ ! -t 1 ]; then command pi \"$@\"; return; fi\n\
         case \"${{1-}}\" in {PI_MANAGEMENT_COMMANDS}) command pi \"$@\"; return;; esac\n\
         for __vibe_arg in \"$@\"; do case \"$__vibe_arg\" in {PI_PASSTHROUGH_ARGUMENTS}) command pi \"$@\"; return;; esac; done\n\
         command pi -e \"$__vibe_extension\" \"$@\"\n\
         }}\n"
    )
}

fn powershell_pi_function() -> String {
    let quoted = |list: &str| {
        list.split('|')
            .filter(|name| !name.ends_with('*'))
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let (management, passthrough) = (
        quoted(PI_MANAGEMENT_COMMANDS),
        quoted(PI_PASSTHROUGH_ARGUMENTS),
    );
    format!(
        "function global:pi {{\n\
         $vibeApp = Get-Command -Name pi -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1\n\
         if (-not $vibeApp) {{ Write-Error 'pi: command not found'; return }}\n\
         $vibeExtension = $env:{PI_LAUNCH_EXTENSION_ENV}\n\
         $vibePi = $env:{PI_EXECUTABLE_ENV}\n\
         $vibeInject = $vibeExtension -and $vibePi -and (Test-Path -LiteralPath $vibeExtension) -and ([IO.Path]::GetFullPath($vibeApp.Source) -ieq [IO.Path]::GetFullPath($vibePi)) -and -not [Console]::IsInputRedirected -and -not [Console]::IsOutputRedirected\n\
         if ($vibeInject -and $args.Count -gt 0 -and @({management}) -contains [string]$args[0]) {{ $vibeInject = $false }}\n\
         foreach ($vibeArg in $args) {{ $vibeText = [string]$vibeArg; if (@({passthrough}) -contains $vibeText -or $vibeText.StartsWith('--mode=') -or $vibeText.StartsWith('--export=')) {{ $vibeInject = $false }} }}\n\
         if ($vibeInject) {{ & $vibeApp.Source -e $vibeExtension @args }} else {{ & $vibeApp.Source @args }}\n\
         }}\n"
    )
}

/// Environment variables naming Vibe's per-launch agy Hook directory and the agy executable the
/// Service uses (ADR0414). The built-in shell's `agy` function injects `--add-dir` only in
/// interactive sessions when the Hook directory sorts byte-wise after the working directory and
/// is not inside it, then runs whatever `agy` the user's own shell defines: an alias, a function
/// or the first one on PATH (ADR0561). It never modifies rc files, PATH or agy config.
pub const AGY_LAUNCH_HOOKS_DIR_ENV: &str = "VIBE_AGY_LAUNCH_HOOKS_DIR";
pub const AGY_EXECUTABLE_ENV: &str = "VIBE_AGY_EXECUTABLE";

/// agy subcommands that manage plugins/MCP/config or run non-interactive servers.
const AGY_MANAGEMENT_COMMANDS: &str = "acp|agent|agents|changelog|help|install|mcp|mic-serve|models|plugin|plugins|remote-control|update";
/// Arguments that make agy non-interactive, print-and-exit, or run an initial prompt before trust.
const AGY_PASSTHROUGH_ARGUMENTS: &str = "-p|--print|--prompt|--prompt=*|-i|--prompt-interactive|--prompt-interactive=*|--output-format|--output-format=*|--input-format|--input-format=*|--remote-agent|-h|--help|-v|--version";

/// Keeps the user's own `agy` alias and function before Vibe defines its wrapper (ADR0561).
/// The alias must be gone before the wrapper is parsed, so this is a separate shell command.
const POSIX_KEEP_USER_AGY: &str = r#"__vibe_user_agy_alias=
if [ -n "${ZSH_VERSION-}" ]; then
case "${functions[agy]-}" in *"builtin autoload"*) autoload +X agy 2>/dev/null;; esac
__vibe_user_agy_alias="${aliases[agy]-}"
if [ -n "${functions[agy]-}" ]; then functions[__vibe_user_agy]="${functions[agy]}"; fi
else
__vibe_user_agy_alias=$(alias agy 2>/dev/null)
if [ -n "$__vibe_user_agy_alias" ]; then eval "__vibe_user_agy_alias=${__vibe_user_agy_alias#alias agy=}"; fi
if declare -F agy >/dev/null; then __vibe_definition=$(declare -f agy); eval "__vibe_user_agy${__vibe_definition#agy}"; unset __vibe_definition; fi
fi
unalias agy 2>/dev/null || true
function __vibe_run_agy {
if [ -n "${__vibe_user_agy_alias-}" ] && [ -z "${__vibe_agy_nested-}" ]; then
local __vibe_agy_nested=1
eval "$__vibe_user_agy_alias \"\$@\""
elif typeset -f __vibe_user_agy >/dev/null 2>&1; then __vibe_user_agy "$@"
else command agy "$@"; fi
}
"#;

/// Injects `--add-dir` only when both logical and physical spellings of the Hook directory sort
/// strictly after both spellings of the working directory (ADR0401 rule 2, ADR0414).
fn posix_agy_function() -> String {
    format!(
        "{POSIX_KEEP_USER_AGY}function agy {{\n\
         local __vibe_hooks=\"${{{AGY_LAUNCH_HOOKS_DIR_ENV}-}}\" __vibe_arg __vibe_pwd __vibe_real __vibe_hooks_real\n\
         if [ -n \"${{__vibe_agy_nested-}}\" ] || [ -z \"$__vibe_hooks\" ] || [ ! -r \"$__vibe_hooks/.agents/hooks.json\" ] || [ ! -t 0 ] || [ ! -t 1 ]; then __vibe_run_agy \"$@\"; return; fi\n\
         case \"${{1-}}\" in {AGY_MANAGEMENT_COMMANDS}) __vibe_run_agy \"$@\"; return;; esac\n\
         for __vibe_arg in \"$@\"; do case \"$__vibe_arg\" in {AGY_PASSTHROUGH_ARGUMENTS}) __vibe_run_agy \"$@\"; return;; esac; done\n\
         __vibe_pwd=\"$PWD\"\n\
         __vibe_real=$(pwd -P 2>/dev/null || printf '%s' \"$PWD\")\n\
         __vibe_hooks_real=$(cd -P \"$__vibe_hooks\" 2>/dev/null && pwd -P)\n\
         if [ -z \"$__vibe_hooks_real\" ]; then __vibe_run_agy \"$@\"; return; fi\n\
         case \"$__vibe_hooks\" in \"$__vibe_pwd\"|\"$__vibe_pwd\"/*|\"$__vibe_real\"|\"$__vibe_real\"/*) __vibe_run_agy \"$@\"; return;; esac\n\
         case \"$__vibe_hooks_real\" in \"$__vibe_pwd\"|\"$__vibe_pwd\"/*|\"$__vibe_real\"|\"$__vibe_real\"/*) __vibe_run_agy \"$@\"; return;; esac\n\
         if ! (LC_ALL=C; [[ \"$__vibe_hooks\" > \"$__vibe_pwd\" ]] && [[ \"$__vibe_hooks\" > \"$__vibe_real\" ]] && [[ \"$__vibe_hooks_real\" > \"$__vibe_pwd\" ]] && [[ \"$__vibe_hooks_real\" > \"$__vibe_real\" ]]); then __vibe_run_agy \"$@\"; return; fi\n\
         __vibe_run_agy --add-dir \"$__vibe_hooks\" \"$@\"\n\
         }}\n"
    )
}

/// `PowerShell` counterpart of [`posix_agy_function`] (ADR0575). The user's own `agy` alias or
/// function is kept and still runs; one that calls `agy` itself reaches the executable.
fn powershell_agy_function() -> String {
    let quoted = |list: &str| {
        list.split('|')
            .filter(|name| !name.ends_with('*'))
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let (management, passthrough) = (
        quoted(AGY_MANAGEMENT_COMMANDS),
        quoted(AGY_PASSTHROUGH_ARGUMENTS),
    );
    format!(
        "$vibeOwn = Get-Command -Name agy -CommandType Alias,Function -ErrorAction SilentlyContinue | Select-Object -First 1\n\
         $global:__vibeUserAgy = if (-not $vibeOwn) {{ $null }} elseif ($vibeOwn.CommandType -eq 'Alias') {{ $vibeOwn.Definition }} else {{ $vibeOwn.ScriptBlock }}\n\
         Remove-Item -LiteralPath Alias:agy -Force -ErrorAction SilentlyContinue\n\
         function global:agy {{\n\
         $vibeTarget = $global:__vibeUserAgy\n\
         if (-not $vibeTarget -or $global:__vibeAgyNested) {{ $vibeTarget = Get-Command -Name agy -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1 }}\n\
         if (-not $vibeTarget -and $env:{AGY_EXECUTABLE_ENV} -and (Test-Path -LiteralPath $env:{AGY_EXECUTABLE_ENV} -PathType Leaf)) {{ $vibeTarget = $env:{AGY_EXECUTABLE_ENV} }}\n\
         if (-not $vibeTarget) {{ Write-Error 'agy: command not found'; return }}\n\
         $vibeHooks = $env:{AGY_LAUNCH_HOOKS_DIR_ENV}\n\
         $vibeInject = $vibeHooks -and -not $global:__vibeAgyNested -and (Test-Path -LiteralPath (Join-Path $vibeHooks '.agents\\hooks.json')) -and -not [Console]::IsInputRedirected -and -not [Console]::IsOutputRedirected -and ([string]::CompareOrdinal($vibeHooks, (Get-Location -PSProvider FileSystem).ProviderPath) -gt 0)\n\
         if ($vibeInject -and $args.Count -gt 0 -and @({management}) -contains [string]$args[0]) {{ $vibeInject = $false }}\n\
         foreach ($vibeArg in $args) {{ if (@({passthrough}) -contains ([string]$vibeArg).Split('=')[0]) {{ $vibeInject = $false }} }}\n\
         $vibeOuter = $global:__vibeAgyNested; $global:__vibeAgyNested = $true\n\
         try {{ if ($vibeInject) {{ & $vibeTarget --add-dir $vibeHooks @args }} else {{ & $vibeTarget @args }} }} finally {{ $global:__vibeAgyNested = $vibeOuter }}\n\
         }}\n"
    )
}

/// The spelling of a working directory handed to a child process (ADR0575). Windows canonical
/// paths start with `\\?\`, which `cmd.exe`, `PowerShell` prompts and tool Hooks cannot use.
#[must_use]
pub fn child_directory(path: &Path) -> PathBuf {
    #[cfg(target_os = "windows")]
    return crate::windows::plain_path(path);
    #[cfg(not(target_os = "windows"))]
    path.to_path_buf()
}

/// Environment a terminal starting without the user's profile must set explicitly (ADR0575).
/// On Windows the PTY library replaces inherited variables with their registry values, which
/// would drop what the profile set; this process already carries the profile's result. `path`
/// is the registry's `PATH`: its new directories stay available after the inherited ones.
#[must_use]
pub fn deferred_profile_environment(
    path: Option<&std::ffi::OsStr>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    #[cfg(target_os = "windows")]
    return std::env::vars_os()
        .map(|(name, value)| {
            if name.eq_ignore_ascii_case("PATH") {
                let merged = merged_path(&value, path.unwrap_or_default());
                (name, merged.unwrap_or(value))
            } else {
                (name, value)
            }
        })
        .collect();
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        Vec::new()
    }
}

#[cfg(target_os = "windows")]
fn merged_path(first: &std::ffi::OsStr, second: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    let mut directories: Vec<PathBuf> = Vec::new();
    for directory in std::env::split_paths(first).chain(std::env::split_paths(second)) {
        let known = |other: &PathBuf| {
            other
                .as_os_str()
                .eq_ignore_ascii_case(directory.as_os_str())
        };
        if !directory.as_os_str().is_empty() && !directories.iter().any(known) {
            directories.push(directory);
        }
    }
    std::env::join_paths(directories).ok()
}

fn posix_wrapper_functions() -> String {
    let mut script = posix_claude_function();
    script.push_str(&posix_pi_function());
    script.push_str(&posix_agy_function());
    script
}

fn posix_helper_script(helper: &str, arguments: &[String]) -> String {
    let mut script = posix_quote(helper);
    for argument in arguments {
        script.push(' ');
        script.push_str(&posix_quote(argument));
    }
    // The helper needs the bootstrap secrets, but the interactive shell must not inherit them.
    script.push_str("; unset ");
    script.push_str(BOOTSTRAP_NONCE_ENV);
    script.push(' ');
    script.push_str(BOOTSTRAP_ENDPOINT_ENV);
    script.push('\n');
    script
}

fn posix_script(helper: &str, arguments: &[String]) -> String {
    let mut script = posix_wrapper_functions();
    script.push_str(&posix_helper_script(helper, arguments));
    script
}

fn powershell_script(working_directory: &str, helper: &str, arguments: &[String]) -> String {
    let mut script = format!(
        "{}{}{}Set-Location -LiteralPath {}; & {}",
        powershell_claude_function(),
        powershell_pi_function(),
        powershell_agy_function(),
        powershell_quote(working_directory),
        powershell_quote(helper)
    );
    for argument in arguments {
        script.push(' ');
        script.push_str(&powershell_quote(argument));
    }
    // The helper needs the bootstrap secrets, but the interactive shell must not inherit them.
    script.push_str("; Remove-Item Env:");
    script.push_str(BOOTSTRAP_NONCE_ENV);
    script.push_str(", Env:");
    script.push_str(BOOTSTRAP_ENDPOINT_ENV);
    script.push_str(" -ErrorAction SilentlyContinue");
    script
}

fn powershell_deferred_script(
    working_directory: &str,
    helper: &str,
    arguments: &[String],
) -> String {
    let mut script = format!(
        "Set-Location -LiteralPath {}; & {}",
        powershell_quote(working_directory),
        powershell_quote(helper)
    );
    for argument in arguments {
        script.push(' ');
        script.push_str(&powershell_quote(argument));
    }
    script.push_str("; Remove-Item Env:");
    script.push_str(BOOTSTRAP_NONCE_ENV);
    script.push_str(", Env:");
    script.push_str(BOOTSTRAP_ENDPOINT_ENV);
    script.push_str(
        " -ErrorAction SilentlyContinue; \
         foreach ($vibeProfile in @($PROFILE.AllUsersAllHosts, $PROFILE.AllUsersCurrentHost, \
         $PROFILE.CurrentUserAllHosts, $PROFILE.CurrentUserCurrentHost) | \
         Where-Object { $_ } | Select-Object -Unique) { \
         if (Test-Path -LiteralPath $vibeProfile) { . $vibeProfile } }; ",
    );
    script.push_str(&powershell_claude_function());
    script.push_str(&powershell_pi_function());
    script.push_str(&powershell_agy_function());
    script
}

fn posix_quote(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\"'\"'");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn encode_powershell(script: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    )
}

/// What a bootstrap helper reports over the private control channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapReport {
    /// The nonce this helper received for its launch.
    pub nonce: BootstrapNonce,
    /// PID of the helper process itself.
    pub helper_process_id: u32,
    /// PID of the AI tool process the helper started in the foreground.
    pub tool_process_id: u32,
}

/// A bootstrap report whose live identities and ancestry have been verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedBootstrap {
    pub shell: ProcessIdentity,
    pub helper: ProcessIdentity,
    pub tool: ProcessIdentity,
}

/// Reasons a bootstrap report fails structural validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BootstrapEvidenceError {
    #[error("bootstrap nonce does not match this launch")]
    NonceMismatch,
    #[error("bootstrap process identity is missing")]
    InvalidProcessIdentity,
    #[error("bootstrap process identities are not distinct")]
    ProcessIdentityCollision,
}

/// Validates nonce and PID structure before any live process query.
///
/// # Errors
///
/// Returns [`BootstrapEvidenceError`] when the nonce differs, a PID is missing,
/// or the helper, tool and shell PIDs are not distinct.
pub fn validate_bootstrap_report(
    expected_nonce: &BootstrapNonce,
    expected_shell: ProcessIdentity,
    report: &BootstrapReport,
) -> Result<(), BootstrapEvidenceError> {
    if !expected_nonce.matches(&report.nonce) {
        return Err(BootstrapEvidenceError::NonceMismatch);
    }
    if expected_shell.process_id == 0
        || expected_shell.started_at == 0
        || report.helper_process_id == 0
        || report.tool_process_id == 0
    {
        return Err(BootstrapEvidenceError::InvalidProcessIdentity);
    }
    if report.helper_process_id == expected_shell.process_id
        || report.tool_process_id == expected_shell.process_id
        || report.helper_process_id == report.tool_process_id
    {
        return Err(BootstrapEvidenceError::ProcessIdentityCollision);
    }
    Ok(())
}

/// Verifies a helper report against live process identities and ancestry.
///
/// This is the only place a bootstrap report becomes trusted association
/// evidence. It requires the shell identity to still match, the helper to be a
/// live shell descendant, and the AI tool to be a live descendant of the helper
/// or shell.
///
/// # Errors
///
/// Returns [`PlatformErrorCode::IdentityMismatch`] for structural or live
/// identity/ancestry mismatches, and propagates safe process-query failures.
pub async fn verify_bootstrap_report(
    expected_nonce: &BootstrapNonce,
    expected_shell: ProcessIdentity,
    report: &BootstrapReport,
) -> Result<VerifiedBootstrap, PlatformError> {
    validate_bootstrap_report(expected_nonce, expected_shell, report)
        .map_err(|error| identity_mismatch(error.to_string()))?;
    if crate::process_identity(expected_shell.process_id).await? != expected_shell {
        return Err(identity_mismatch("terminal shell identity changed"));
    }
    let helper = crate::process_identity(report.helper_process_id).await?;
    let tool = crate::process_identity(report.tool_process_id).await?;
    if helper == expected_shell || tool == expected_shell || tool == helper {
        return Err(identity_mismatch(
            "bootstrap process identities are not distinct",
        ));
    }
    if !crate::process_is_descendant(helper, expected_shell).await? {
        return Err(identity_mismatch(
            "bootstrap helper is not a shell descendant",
        ));
    }
    if !crate::process_is_descendant(tool, helper).await?
        && !crate::process_is_descendant(tool, expected_shell).await?
    {
        return Err(identity_mismatch("AI tool is not a bootstrap descendant"));
    }
    Ok(VerifiedBootstrap {
        shell: expected_shell,
        helper,
        tool,
    })
}

fn path_text<'a>(path: &'a Path, what: &str) -> Result<&'a str, PlatformError> {
    let text = path.to_str().ok_or_else(|| {
        PlatformError::new(
            PlatformErrorCode::InvalidInput,
            format!("shell-first {what} is not valid UTF-8"),
            false,
        )
    })?;
    validate_text(text, what)?;
    Ok(text)
}

fn validate_text(value: &str, what: &str) -> Result<(), PlatformError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(PlatformError::new(
            PlatformErrorCode::InvalidInput,
            format!("shell-first {what} is empty or contains control characters"),
            false,
        ));
    }
    Ok(())
}

fn invalid_input(message: &'static str) -> PlatformError {
    PlatformError::new(PlatformErrorCode::InvalidInput, message, false)
}

fn identity_mismatch(message: impl Into<String>) -> PlatformError {
    PlatformError::new(PlatformErrorCode::IdentityMismatch, message, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed_nonce() -> BootstrapNonce {
        BootstrapNonce::from_hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
            .expect("fixed nonce")
    }

    fn spec(shell: &str) -> BootstrapLaunchSpec {
        BootstrapLaunchSpec {
            shell: PathBuf::from(shell),
            working_directory: PathBuf::from("/tmp/vibe work"),
            helper_executable: PathBuf::from("/opt/vibe/vibe-bootstrap-helper"),
            helper_arguments: vec![
                "--tool".to_owned(),
                "/usr/local/bin/codex".to_owned(),
                "--".to_owned(),
                "hello world".to_owned(),
                "it's".to_owned(),
            ],
            nonce: fixed_nonce(),
            environment: vec![("CODEX_HOME".to_owned(), "/tmp/vibe home".to_owned())],
            defer_profile: false,
        }
    }

    #[test]
    fn zsh_plan_enters_interactive_shell_with_a_startup_hook() {
        let plan = build_bootstrap_launch_plan(&spec("/bin/zsh")).expect("zsh plan");
        assert_eq!(plan.kind, ShellKind::Zsh);
        assert_eq!(plan.shell_arguments.len(), 2);
        assert_eq!(plan.shell_arguments, ["-l", "-i"]);
        let script = plan.startup_script.as_ref().unwrap();
        assert_eq!(
            script
                .strip_prefix(
                    &(posix_claude_function() + &posix_pi_function() + &posix_agy_function())
                )
                .unwrap(),
            "'/opt/vibe/vibe-bootstrap-helper' '--tool' '/usr/local/bin/codex' '--' \
             'hello world' 'it'\"'\"'s'; unset VIBE_BOOTSTRAP_NONCE \
             VIBE_BOOTSTRAP_ENDPOINT\n"
        );
        assert_eq!(
            plan.environment,
            vec![
                ("CODEX_HOME".to_owned(), "/tmp/vibe home".to_owned()),
                (BOOTSTRAP_NONCE_ENV.to_owned(), fixed_nonce().to_hex()),
            ]
        );
    }

    #[test]
    fn bash_plan_uses_the_bash_dialect() {
        let plan = build_bootstrap_launch_plan(&spec("/bin/bash")).expect("bash plan");
        assert_eq!(plan.kind, ShellKind::Bash);
        assert!(
            plan.startup_script
                .as_ref()
                .unwrap()
                .ends_with("VIBE_BOOTSTRAP_ENDPOINT\n")
        );
    }

    #[test]
    fn powershell_plan_uses_noexit_encoded_command() {
        let mut powershell = spec(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        powershell.working_directory = PathBuf::from(r"C:\Users\me\project");
        powershell.helper_executable = PathBuf::from(r"C:\Program Files\Vibe\helper.exe");
        powershell.helper_arguments = vec!["it's".to_owned(), "$(Remove-Item C:\\)".to_owned()];
        let plan = build_bootstrap_launch_plan(&powershell).expect("powershell plan");
        assert_eq!(plan.kind, ShellKind::PowerShell);
        assert_eq!(plan.shell_arguments.len(), 4);
        assert_eq!(plan.shell_arguments[0], "-NoLogo");
        assert_eq!(plan.shell_arguments[1], "-NoExit");
        assert_eq!(plan.shell_arguments[2], "-EncodedCommand");
        let script = decode_powershell(&plan.shell_arguments[3]);
        assert!(script.starts_with(&powershell_claude_function()));
        assert!(script.contains("-CommandType Application"));
        assert!(script.contains(
            r"Set-Location -LiteralPath 'C:\Users\me\project'; & 'C:\Program Files\Vibe\helper.exe' 'it''s' '$(Remove-Item C:\)'"
        ));
        assert!(script.ends_with(
            "; Remove-Item Env:VIBE_BOOTSTRAP_NONCE, Env:VIBE_BOOTSTRAP_ENDPOINT -ErrorAction SilentlyContinue"
        ));
    }

    #[test]
    fn deferred_plans_run_helper_before_profiles_and_define_wrappers_after() {
        let mut zsh = spec("/bin/zsh");
        zsh.defer_profile = true;
        let zsh_plan = build_bootstrap_launch_plan(&zsh).expect("deferred zsh");
        assert!(zsh_plan.defer_profile);
        let startup = zsh_plan.startup_script.as_ref().unwrap();
        let post_rc = zsh_plan.post_rc_script.as_ref().unwrap();
        assert!(startup.starts_with("'/opt/vibe/vibe-bootstrap-helper' "));
        assert!(!startup.contains("function claude"));
        assert!(post_rc.contains("function claude"));
        assert!(post_rc.contains("function pi"));
        assert!(post_rc.contains("function agy"));

        let mut bash = spec("/bin/bash");
        bash.defer_profile = true;
        let bash_plan = build_bootstrap_launch_plan(&bash).expect("deferred bash");
        assert!(bash_plan.defer_profile);
        assert!(bash_plan.post_rc_script.is_some());

        let mut pwsh = spec(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        pwsh.working_directory = PathBuf::from(r"C:\Users\me\project");
        pwsh.helper_executable = PathBuf::from(r"C:\Program Files\Vibe\helper.exe");
        pwsh.helper_arguments = vec!["--tool".to_owned(), "claude".to_owned()];
        pwsh.defer_profile = true;
        let pwsh_plan = build_bootstrap_launch_plan(&pwsh).expect("deferred powershell");
        assert_eq!(
            &pwsh_plan.shell_arguments[..4],
            ["-NoLogo", "-NoProfile", "-NoExit", "-EncodedCommand"]
        );
        let decoded = decode_powershell(&pwsh_plan.shell_arguments[4]);
        let helper_pos = decoded
            .find("& 'C:\\Program Files\\Vibe\\helper.exe'")
            .expect("helper call");
        let profile_pos = decoded
            .find("$PROFILE.CurrentUserCurrentHost")
            .expect("profile");
        let claude_pos = decoded.find("function global:claude").expect("claude fn");
        assert!(helper_pos < profile_pos && profile_pos < claude_pos);
        assert!(decoded.contains("function global:agy"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn child_processes_get_plain_directories_and_the_profile_path() {
        assert_eq!(
            child_directory(Path::new(r"\\?\C:\a b\c")),
            Path::new(r"C:\a b\c")
        );
        assert_eq!(
            child_directory(Path::new(r"\\?\UNC\host\share")),
            Path::new(r"\\host\share")
        );
        let merged = merged_path(
            std::ffi::OsStr::new(r"C:\profile;C:\Windows"),
            std::ffi::OsStr::new(r"c:\windows;C:\new"),
        );
        assert_eq!(merged.unwrap(), r"C:\profile;C:\Windows;C:\new");
        let environment = deferred_profile_environment(Some(std::ffi::OsStr::new(r"C:\only-new")));
        let path = environment
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("PATH"))
            .unwrap();
        assert!(path.1.to_string_lossy().ends_with(r";C:\only-new"));
    }

    /// Runs the real wrapper with only its console checks forced on, since tests have no console.
    #[cfg(target_os = "windows")]
    #[test]
    fn powershell_agy_keeps_the_users_own_command_and_injects_hooks_once() {
        let root = tempfile::tempdir().unwrap();
        let (bin, work) = (root.path().join("bin"), root.path().join("work"));
        let hooks = crate::agy_hooks_launch_path(&root.path().join("vibe-keeper-agy-hooks"));
        for directory in [&bin, &work, &hooks.join(".agents")] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(hooks.join(".agents/hooks.json"), "{}").unwrap();
        std::fs::write(bin.join("agy.cmd"), "@echo real %*\r\n").unwrap();
        let wrapper = powershell_agy_function()
            .replace("[Console]::IsInputRedirected", "$false")
            .replace("[Console]::IsOutputRedirected", "$false");
        let run = |profile: &str, typed: &str| {
            let script = format!("{profile}\n{wrapper}\n{typed}");
            let output = std::process::Command::new("powershell")
                .args(["-NoProfile", "-EncodedCommand", &encode_powershell(&script)])
                .current_dir(&work)
                .env(
                    "PATH",
                    format!("{};{}", bin.display(), std::env::var("PATH").unwrap()),
                )
                .env(AGY_LAUNCH_HOOKS_DIR_ENV, &hooks)
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        let injected = format!("--add-dir {}", hooks.display());
        assert_eq!(
            run("", "agy --mode plan"),
            format!("real {injected} --mode plan")
        );
        assert_eq!(run("", "agy plugin list"), "real plugin list");
        assert_eq!(run("", "agy --prompt=hi"), "real --prompt=hi");
        assert_eq!(
            run("function agy { 'mine'; agy.cmd @args }", "agy"),
            format!("mine\r\nreal {injected}")
        );
        assert_eq!(
            run("function agy { agy @args }", "agy"),
            format!("real {injected}"),
            "a function calling its own name must not loop"
        );
        assert_eq!(
            run(
                "function other { \"other $args\" }; Set-Alias agy other",
                "agy"
            ),
            format!("other {injected}")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn deferred_startup_guards_sigint_and_preserves_custom_user_traps() {
        // Verify generated startup files install and conditionally restore INT protection.
        let mut zsh = spec("/bin/zsh");
        zsh.defer_profile = true;
        let mut zsh_plan = build_bootstrap_launch_plan(&zsh).expect("deferred zsh");
        let _zsh_files = prepare_bootstrap_startup(&mut zsh_plan)
            .expect("prepare zsh")
            .expect("zsh startup files");
        let zdot = zsh_plan
            .environment
            .iter()
            .find(|(k, _)| k == "ZDOTDIR")
            .map(|(_, v)| PathBuf::from(v))
            .expect("temp ZDOTDIR");
        let zshenv = std::fs::read_to_string(zdot.join(".zshenv")).unwrap();
        let zlogin = std::fs::read_to_string(zdot.join(".zlogin")).unwrap();
        assert!(zshenv.contains("TRAPINT() { : __vibe_defer_int; return 0; }"));
        assert!(zlogin.contains(
            "if [[ ${functions[TRAPINT]-} == *__vibe_defer_int* ]]; then unfunction TRAPINT; fi"
        ));

        let mut bash = spec("/bin/bash");
        bash.defer_profile = true;
        let mut bash_plan = build_bootstrap_launch_plan(&bash).expect("deferred bash");
        let _bash_files = prepare_bootstrap_startup(&mut bash_plan)
            .expect("prepare bash")
            .expect("bash startup files");
        let bashrc = std::fs::read_to_string(&bash_plan.shell_arguments[1]).unwrap();
        assert!(bashrc.contains("trap '' INT\n"));
        assert!(
            bashrc.contains(
                "if [ \"$(trap -p INT)\" = \"trap -- '' SIGINT\" ]; then trap - INT; fi\n"
            )
        );

        // Verify custom user traps in .zshrc / .bash_profile are never clobbered by restoration.
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join(".zshrc"),
            "TRAPINT() { : user_custom_zsh_int; return 130; }\n",
        )
        .unwrap();
        std::fs::write(
            home.path().join(".bash_profile"),
            "trap 'echo user_custom_bash_int' INT\n",
        )
        .unwrap();

        let mut zsh_run = spec("/bin/zsh");
        zsh_run.helper_executable = PathBuf::from("/usr/bin/true");
        zsh_run.helper_arguments.clear();
        zsh_run.environment = vec![(
            "ZDOTDIR".to_owned(),
            home.path().to_string_lossy().into_owned(),
        )];
        zsh_run.defer_profile = true;
        let mut zsh_run_plan = build_bootstrap_launch_plan(&zsh_run).unwrap();
        let _zsh_run_files = prepare_bootstrap_startup(&mut zsh_run_plan)
            .unwrap()
            .unwrap();
        let zsh_out = std::process::Command::new("/bin/zsh")
            .args(["-l", "-i", "-c", "printf '%s' \"${functions[TRAPINT]-}\""])
            .env("HOME", home.path())
            .envs(zsh_run_plan.environment.iter().cloned())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(zsh_out.status.success());
        assert!(
            String::from_utf8_lossy(&zsh_out.stdout).contains("user_custom_zsh_int"),
            "custom zsh TRAPINT must be preserved: {:?}",
            String::from_utf8_lossy(&zsh_out.stdout)
        );

        let mut bash_run = spec("/bin/bash");
        bash_run.helper_executable = PathBuf::from("/usr/bin/true");
        bash_run.helper_arguments.clear();
        bash_run.defer_profile = true;
        let mut bash_run_plan = build_bootstrap_launch_plan(&bash_run).unwrap();
        let _bash_run_files = prepare_bootstrap_startup(&mut bash_run_plan)
            .unwrap()
            .unwrap();
        let bash_out = std::process::Command::new("/bin/bash")
            .args([
                "-c",
                &format!(
                    "source {}; trap -p INT",
                    posix_quote(&bash_run_plan.shell_arguments[1])
                ),
            ])
            .env("HOME", home.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(bash_out.status.success());
        assert!(
            String::from_utf8_lossy(&bash_out.stdout).contains("user_custom_bash_int"),
            "custom bash INT trap must be preserved: {:?}",
            String::from_utf8_lossy(&bash_out.stdout)
        );
    }

    /// Runs the real shell function with a fake `claude`, optionally under a pseudo-terminal.
    #[cfg(target_os = "macos")]
    fn run_claude_function(shell: &str, tty: bool, settings: Option<&str>, call: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let log = root.path().join("log");
        let fake = bin.join("claude");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\nprintf '%s|' \"$@\" > '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let settings_file = root.path().join("launch settings.json");
        std::fs::write(&settings_file, "{}").unwrap();
        // An alias defined by user rc before the function must still reach the function.
        let (alias, call) = call.strip_prefix("alias:").map_or(("", call), |call| {
            ("alias claude='claude --from-alias'\n", call)
        });
        // Scripts read from a file do not expand aliases in bash unless asked to, unlike a prompt.
        let expand = if shell == "bash" {
            "shopt -s expand_aliases\n"
        } else {
            ""
        };
        let body = format!("{expand}{alias}{}{call}\n", posix_claude_function());
        let script_file = root.path().join("script");
        std::fs::write(&script_file, body).unwrap();
        let shell_command = match shell {
            "zsh" => format!("/bin/zsh -f -i '{}'", script_file.display()),
            _ => format!("/bin/bash --norc -i '{}'", script_file.display()),
        };
        let mut command = if tty {
            let mut command = std::process::Command::new("/usr/bin/script");
            command.args(["-q", "/dev/null", "/bin/sh", "-c", &shell_command]);
            command
        } else {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", &format!("{shell_command} < /dev/null | cat")]);
            command
        };
        command
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env_remove(CLAUDE_LAUNCH_SETTINGS_ENV)
            .stdin(std::process::Stdio::null());
        if let Some(value) = settings {
            let value = if value == "file" {
                settings_file.to_string_lossy().into_owned()
            } else {
                value.to_owned()
            };
            command.env(CLAUDE_LAUNCH_SETTINGS_ENV, value);
        }
        assert!(command.output().unwrap().status.success());
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .replace(&settings_file.to_string_lossy().into_owned(), "<settings>")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn claude_function_injects_only_interactive_sessions() {
        for shell in ["zsh", "bash"] {
            assert_eq!(
                run_claude_function(shell, true, Some("file"), "claude --resume 'a b'"),
                "--settings|<settings>|--resume|a b|",
                "{shell} interactive"
            );
            assert_eq!(
                run_claude_function(shell, true, Some("file"), "claude"),
                "--settings|<settings>|",
                "{shell} bare"
            );
            for call in [
                "claude -p hi",
                "claude --settings mine.json",
                "claude --settings=mine.json",
                "claude mcp list",
                "claude update",
            ] {
                let expected = call.trim_start_matches("claude").trim().replace(' ', "|") + "|";
                assert_eq!(
                    run_claude_function(shell, true, Some("file"), call),
                    expected,
                    "{shell} {call}"
                );
            }
            assert_eq!(
                run_claude_function(shell, false, Some("file"), "claude hi"),
                "hi|",
                "{shell} without terminal"
            );
            assert_eq!(
                run_claude_function(shell, true, None, "claude hi"),
                "hi|",
                "{shell} without settings"
            );
            assert_eq!(
                run_claude_function(shell, true, Some("/nonexistent/settings.json"), "claude hi"),
                "hi|",
                "{shell} unreadable settings"
            );
            assert_eq!(
                run_claude_function(shell, true, Some("file"), "alias:claude hi"),
                "--settings|<settings>|--from-alias|hi|",
                "{shell} alias defined before function"
            );
        }
    }

    /// Runs the real `pi` function with a fake `pi` under a pseudo-terminal (ADR0392).
    #[cfg(target_os = "macos")]
    fn run_pi_function(shell: &str, tty: bool, executable: &str, call: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let log = root.path().join("log");
        let fake = bin.join("pi");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\nprintf '%s|' \"$@\" > '{}'\n", log.display()),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The Service may know pi through a symlink; `-ef` compares the resolved file.
        let link = root.path().join("linked-pi");
        std::os::unix::fs::symlink(&fake, &link).unwrap();
        let extension = root.path().join("vibe keeper.ts");
        std::fs::write(&extension, "// ext").unwrap();
        let body = format!("{}{call}\n", posix_pi_function());
        let script_file = root.path().join("script");
        std::fs::write(&script_file, body).unwrap();
        let shell_command = match shell {
            "zsh" => format!("/bin/zsh -f -i '{}'", script_file.display()),
            _ => format!("/bin/bash --norc -i '{}'", script_file.display()),
        };
        let mut command = if tty {
            let mut command = std::process::Command::new("/usr/bin/script");
            command.args(["-q", "/dev/null", "/bin/sh", "-c", &shell_command]);
            command
        } else {
            let mut command = std::process::Command::new("/bin/sh");
            command.args(["-c", &format!("{shell_command} < /dev/null | cat")]);
            command
        };
        let executable = match executable {
            "fake" => fake.to_string_lossy().into_owned(),
            "link" => link.to_string_lossy().into_owned(),
            other => other.to_owned(),
        };
        command
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env(PI_LAUNCH_EXTENSION_ENV, &extension)
            .env(PI_EXECUTABLE_ENV, executable)
            .stdin(std::process::Stdio::null());
        assert!(command.output().unwrap().status.success());
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .replace(&extension.to_string_lossy().into_owned(), "<extension>")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn pi_function_injects_the_extension_only_for_the_known_interactive_pi() {
        for shell in ["zsh", "bash"] {
            for executable in ["fake", "link"] {
                assert_eq!(
                    run_pi_function(shell, true, executable, "pi --model 'a b'"),
                    "-e|<extension>|--model|a b|",
                    "{shell} {executable}"
                );
            }
            assert_eq!(
                run_pi_function(shell, true, "fake", "pi"),
                "-e|<extension>|",
                "{shell} bare"
            );
            for call in [
                "pi -p hi",
                "pi --mode json",
                "pi --version",
                "pi install x",
                "pi list",
            ] {
                let expected = call.trim_start_matches("pi").trim().replace(' ', "|") + "|";
                assert_eq!(
                    run_pi_function(shell, true, "fake", call),
                    expected,
                    "{shell} {call}"
                );
            }
            assert_eq!(
                run_pi_function(shell, false, "fake", "pi hi"),
                "hi|",
                "{shell} without terminal"
            );
            // Another program on PATH named `pi` never receives Vibe's arguments.
            assert_eq!(
                run_pi_function(shell, true, "/usr/bin/true", "pi hi"),
                "hi|",
                "{shell} other pi"
            );
        }
    }

    /// Runs the real `agy` function with a fake `agy` under a pseudo-terminal (ADR0414).
    #[cfg(target_os = "macos")]
    fn run_agy_function(
        shell: &str,
        tty: bool,
        executable: &str,
        cwd_name: &str,
        hooks_name: &str,
        call: &str,
    ) -> String {
        run_agy_function_after(shell, tty, executable, cwd_name, hooks_name, "", call)
    }

    /// Like [`run_agy_function`], with `rc` standing in for the user's profile.
    #[cfg(target_os = "macos")]
    fn run_agy_function_after(
        shell: &str,
        tty: bool,
        executable: &str,
        cwd_name: &str,
        hooks_name: &str,
        rc: &str,
        call: &str,
    ) -> String {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let bin = base.join("bin");
        let work = base.join(cwd_name);
        let hooks = base.join(hooks_name);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(hooks.join(".agents")).unwrap();
        std::fs::write(hooks.join(".agents/hooks.json"), "{}").unwrap();
        let log = base.join("args.log");
        let fake = bin.join("agy");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do printf '%s|' \"$a\" >> {}; done\n",
                posix_quote(&log.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let link = base.join("linked-agy");
        std::os::unix::fs::symlink(&fake, &link).unwrap();
        let script = base.join("run.sh");
        std::fs::write(&script, format!("{rc}\n{}{call}\n", posix_agy_function())).unwrap();
        let shell_bin = format!("/bin/{shell}");
        let mut command = if tty {
            let mut c = std::process::Command::new("/usr/bin/script");
            c.args(["-q", "/dev/null", &shell_bin]);
            c
        } else {
            std::process::Command::new(&shell_bin)
        };
        if shell == "zsh" {
            command.arg("-f");
        } else {
            command.args(["--noprofile", "--norc"]);
        }
        let executable = match executable {
            "fake" => fake.to_string_lossy().into_owned(),
            "link" => link.to_string_lossy().into_owned(),
            other => other.to_owned(),
        };
        command
            .arg(&script)
            .current_dir(&work)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            .env(AGY_LAUNCH_HOOKS_DIR_ENV, &hooks)
            .env(AGY_EXECUTABLE_ENV, executable)
            .stdin(std::process::Stdio::null());
        assert!(command.output().unwrap().status.success());
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .replace(&hooks.to_string_lossy().into_owned(), "<hooks>")
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn agy_function_injects_only_for_safe_interactive_agy() {
        for shell in ["zsh", "bash"] {
            for executable in ["fake", "link"] {
                assert_eq!(
                    run_agy_function(
                        shell,
                        true,
                        executable,
                        "aa-work",
                        "zz-hooks",
                        "agy --model 'a b'"
                    ),
                    "--add-dir|<hooks>|--model|a b|",
                    "{shell} {executable}"
                );
            }
            assert_eq!(
                run_agy_function(shell, true, "fake", "aa-work", "zz-hooks", "agy"),
                "--add-dir|<hooks>|",
                "{shell} bare"
            );
            for call in [
                "agy -p hi",
                "agy -i hi",
                "agy --version",
                "agy plugin list",
                "agy mcp list",
                "agy acp",
            ] {
                let expected = call.trim_start_matches("agy").trim().replace(' ', "|") + "|";
                assert_eq!(
                    run_agy_function(shell, true, "fake", "aa-work", "zz-hooks", call),
                    expected,
                    "{shell} {call}"
                );
            }
            assert_eq!(
                run_agy_function(shell, false, "fake", "aa-work", "zz-hooks", "agy --sandbox"),
                "--sandbox|",
                "{shell} without terminal"
            );
            // ADR0561: the user's own `agy` on PATH may be a wrapper the Service did not resolve.
            assert_eq!(
                run_agy_function(
                    shell,
                    true,
                    "/usr/bin/true",
                    "aa-work",
                    "zz-hooks",
                    "agy --sandbox"
                ),
                "--add-dir|<hooks>|--sandbox|",
                "{shell} other agy"
            );
            // ADR0401 byte-order rule: hooks sorting before cwd must never be injected.
            assert_eq!(
                run_agy_function(shell, true, "fake", "zz-work", "aa-hooks", "agy --sandbox"),
                "--sandbox|",
                "{shell} byte order"
            );
            // Hooks directory inside cwd must never be injected.
            assert_eq!(
                run_agy_function(
                    shell,
                    true,
                    "fake",
                    "aa-work",
                    "aa-work/zz-hooks",
                    "agy --sandbox"
                ),
                "--sandbox|",
                "{shell} hooks inside cwd"
            );
        }
    }

    /// ADR0561: the user's own function or alias still starts agy, with Vibe's Hook directory.
    #[cfg(target_os = "macos")]
    #[test]
    fn agy_function_runs_the_users_own_function_and_alias() {
        let function = "agy() { command agy --from-user \"$@\"; }";
        let alias = "alias agy='agy --alias \"a b\"'";
        let both = format!("{function}\n{alias}");
        for shell in ["zsh", "bash"] {
            for (rc, call, expected) in [
                (
                    function,
                    "agy --model 'c d'",
                    "--from-user|--add-dir|<hooks>|--model|c d|",
                ),
                (function, "agy plugin list", "--from-user|plugin|list|"),
                (
                    alias,
                    "agy --sandbox",
                    "--alias|a b|--add-dir|<hooks>|--sandbox|",
                ),
                (
                    both.as_str(),
                    "agy",
                    "--from-user|--alias|a b|--add-dir|<hooks>|",
                ),
            ] {
                assert_eq!(
                    run_agy_function_after(shell, true, "fake", "aa-work", "zz-hooks", rc, call),
                    expected,
                    "{shell} {rc} {call}"
                );
            }
        }
    }

    #[test]
    fn unknown_shell_is_rejected_without_guessing() {
        let error = build_bootstrap_launch_plan(&spec("/opt/homebrew/bin/fish")).expect_err("fish");
        assert_eq!(error.code, PlatformErrorCode::InvalidInput);
    }

    #[test]
    fn control_characters_in_arguments_are_rejected() {
        let mut invalid = spec("/bin/zsh");
        invalid.helper_arguments = vec!["line\nbreak".to_owned()];
        let error = build_bootstrap_launch_plan(&invalid).expect_err("newline");
        assert_eq!(error.code, PlatformErrorCode::InvalidInput);
    }

    #[test]
    fn helper_arguments_cannot_break_out_of_quoting() {
        let mut injected = spec("/bin/zsh");
        injected.helper_arguments = vec![
            "$(rm -rf /)".to_owned(),
            "; rm -rf /".to_owned(),
            "`id`".to_owned(),
        ];
        let plan = build_bootstrap_launch_plan(&injected).expect("quoted plan");
        let script = plan.startup_script.as_ref().unwrap();
        assert!(script.contains("'$(rm -rf /)' '; rm -rf /' '`id`'"));
        assert!(!script.contains("; rm -rf /;"));
    }

    #[test]
    fn caller_supplied_nonce_environment_is_replaced() {
        let mut spoofed = spec("/bin/zsh");
        spoofed.environment = vec![(BOOTSTRAP_NONCE_ENV.to_owned(), "spoofed".to_owned())];
        let plan = build_bootstrap_launch_plan(&spoofed).expect("plan");
        let nonce_entries = plan
            .environment
            .iter()
            .filter(|(key, _)| key == BOOTSTRAP_NONCE_ENV)
            .collect::<Vec<_>>();
        assert_eq!(nonce_entries.len(), 1);
        assert_eq!(nonce_entries[0].1, fixed_nonce().to_hex());
    }

    #[test]
    fn nonce_round_trips_and_debug_redacts_it() {
        let nonce = BootstrapNonce::generate();
        let hex = nonce.to_hex();
        assert_eq!(hex.len(), 64);
        let parsed = BootstrapNonce::from_hex(&hex).expect("parse");
        assert!(nonce.matches(&parsed));
        assert!(!nonce.matches(&fixed_nonce()));
        let debug = format!("{nonce:?}");
        assert_eq!(debug, "BootstrapNonce([REDACTED])");
        assert!(!debug.contains(&hex));
    }

    #[test]
    fn nonce_parser_rejects_wrong_length_and_non_hex() {
        assert!(BootstrapNonce::from_hex("00").is_err());
        assert!(
            BootstrapNonce::from_hex(
                "zz0102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
            )
            .is_err()
        );
    }

    #[test]
    fn report_structure_requires_nonce_identity_and_distinct_pids() {
        let nonce = fixed_nonce();
        let shell = ProcessIdentity {
            process_id: 10,
            started_at: 1_000,
        };
        let report = BootstrapReport {
            nonce: nonce.clone(),
            helper_process_id: 11,
            tool_process_id: 12,
        };
        assert_eq!(validate_bootstrap_report(&nonce, shell, &report), Ok(()));

        let wrong_nonce = BootstrapReport {
            nonce: BootstrapNonce::generate(),
            ..report.clone()
        };
        assert_eq!(
            validate_bootstrap_report(&nonce, shell, &wrong_nonce),
            Err(BootstrapEvidenceError::NonceMismatch)
        );

        let zero_pid = BootstrapReport {
            nonce: nonce.clone(),
            helper_process_id: 0,
            tool_process_id: 12,
        };
        assert_eq!(
            validate_bootstrap_report(&nonce, shell, &zero_pid),
            Err(BootstrapEvidenceError::InvalidProcessIdentity)
        );

        let collision = BootstrapReport {
            nonce: nonce.clone(),
            helper_process_id: 12,
            tool_process_id: 12,
        };
        assert_eq!(
            validate_bootstrap_report(&nonce, shell, &collision),
            Err(BootstrapEvidenceError::ProcessIdentityCollision)
        );
    }

    #[tokio::test]
    async fn live_verification_rejects_wrong_nonce_before_process_queries() {
        let nonce = fixed_nonce();
        let shell = ProcessIdentity {
            process_id: 1,
            started_at: 1,
        };
        let report = BootstrapReport {
            nonce: BootstrapNonce::generate(),
            helper_process_id: 2,
            tool_process_id: 3,
        };
        let error = verify_bootstrap_report(&nonce, shell, &report)
            .await
            .expect_err("nonce mismatch");
        assert_eq!(error.code, PlatformErrorCode::IdentityMismatch);
    }

    fn decode_powershell(encoded: &str) -> String {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        let units = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        String::from_utf16(&units).expect("utf16")
    }
}
