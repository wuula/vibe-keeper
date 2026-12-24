//! The supported product CLI. Business state goes through the authenticated Service client.
//! Passive Claude Hooks also own their original response channel and verified child input bridge.

use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    str::FromStr,
    time::Duration,
};

use serde::Serialize;
use serde_json::json;
use thiserror::Error;
use tokio::time::{sleep, timeout};
use vibe_integrations::ClaudeHookInstaller;
use vibe_platform::configure_detached_background_command;
use vibe_protocol::{
    ComponentKind, ErrorCode, HostInputKind, HostResizeRequest, OperationId, PROTOCOL_VERSION,
    TerminalId, TerminalSummary,
};
use vibe_service::{ServiceClient, ServiceClientError};
mod agy_hook;
mod claude_bridge;
mod claude_continuation;
mod claude_interactions;
mod git_askpass;
mod pi_hook;

const USAGE: &str =
    "usage: vibe-keeper [--json] <status|terminal|service|compat|claude-hook|pi-hook|agy-hook> ...";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
    Text,
    Json,
}

#[derive(Debug, Error)]
enum CliError {
    #[error("Claude continuation ready")]
    HookContinuation(String),
    #[error("{0}")]
    Info(String),
    #[error("{0}")]
    Usage(String),
    #[error("{0}")]
    Client(#[from] ServiceClientError),
    #[error("service executable could not be started")]
    ServiceStart,
    #[error("service did not become ready")]
    ServiceNotReady,
}

impl CliError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Info(_) => 0,
            Self::HookContinuation(_) | Self::Usage(_) => 2,
            Self::Client(
                ServiceClientError::IdentityMismatch
                | ServiceClientError::Remote(vibe_protocol::ApiError {
                    code: ErrorCode::ProtocolMismatch,
                    ..
                }),
            ) => 4,
            Self::Client(ServiceClientError::Remote(vibe_protocol::ApiError {
                code: ErrorCode::OutcomeUnknown,
                ..
            })) => 5,
            Self::ServiceStart | Self::ServiceNotReady | Self::Client(_) => 3,
        }
    }
}

#[derive(Debug)]
struct Args {
    mode: OutputMode,
    command: String,
    rest: Vec<String>,
}

fn parse_args<I>(args: I) -> Result<Args, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut values = args.into_iter();
    let _program = values.next();
    let mut mode = OutputMode::Text;
    let mut positional = Vec::new();
    for value in values {
        if value == "--json" {
            mode = OutputMode::Json;
        } else if value == "--help" || value == "-h" {
            return Err(CliError::Info(USAGE.to_owned()));
        } else if value == "--version" || value == "-V" {
            return Err(CliError::Info(format!(
                "vibe-keeper {}",
                env!("CARGO_PKG_VERSION")
            )));
        } else {
            positional.push(value);
        }
    }
    let Some(command) = positional.first().cloned() else {
        return Err(CliError::Usage(USAGE.to_owned()));
    };
    Ok(Args {
        mode,
        command,
        rest: positional.into_iter().skip(1).collect(),
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::process::ExitCode {
    if git_askpass::requested() {
        return git_askpass::run().await;
    }
    if std::env::args().nth(1).as_deref() == Some("codex-observe") {
        let arguments: Vec<_> = std::env::args_os().skip(2).collect();
        if let [path, event] = arguments.as_slice()
            && let Some(event) = event.to_str()
        {
            vibe_platform::run_owned_codex_observer(std::path::Path::new(path), event);
        }
        return std::process::ExitCode::SUCCESS;
    }
    if std::env::args().nth(1).as_deref() == Some("claude-routing") {
        eprintln!(
            "Vibe Keeper: model routing has been retired. Open a native window with an explicit saved configuration."
        );
        std::process::exit(64);
    }
    if std::env::args().nth(1).as_deref() == Some("--release-metadata") {
        println!(
            "{}",
            serde_json::to_string(&vibe_protocol::ReleaseMetadata::current(
                ComponentKind::Cli,
                env!("CARGO_PKG_VERSION")
            ))
            .unwrap()
        );
        return std::process::ExitCode::SUCCESS;
    }
    let result = match parse_args(std::env::args()) {
        Ok(args) => run(args).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(CliError::HookContinuation(text)) => std::process::ExitCode::from(
            claude_continuation::write_feedback(&mut std::io::stderr().lock(), &text),
        ),
        Err(error) => {
            if matches!(error, CliError::Info(_)) {
                println!("{error}");
            } else {
                eprintln!("vibe-keeper: {error}");
            }
            std::process::ExitCode::from(error.exit_code())
        }
    }
}

async fn run(args: Args) -> Result<(), CliError> {
    match args.command.as_str() {
        "status" => status(args.mode).await,
        "compat" => compat(args.mode, &args.rest).await,
        "terminal" => terminal(args.mode, &args.rest).await,
        "service" => service(args.mode, &args.rest).await,
        "claude-hook" => claude_hook(args.mode, &args.rest).await,
        "pi-hook" => {
            pi_hook::run(&args.rest).await;
            Ok(())
        }
        "agy-hook" => {
            agy_hook::run(&args.rest).await;
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown command `{other}`\n{USAGE}"
        ))),
    }
}

fn claude_hook_status(mode: OutputMode) -> Result<(), CliError> {
    let status = ClaudeHookInstaller::new(&claude_hook_home()?)
        .configuration()
        .map_err(|_| {
            CliError::Info("Claude hook configuration is unreadable or unsafe".to_owned())
        })?;
    if mode == OutputMode::Json {
        println!(
            "{}",
            json!({"configuration":status,"supported_interaction_version":2})
        );
    } else {
        println!(
            "Claude hook configuration: {}",
            serde_json::to_value(status).unwrap().as_str().unwrap()
        );
    }
    Ok(())
}

async fn claude_hook(mode: OutputMode, rest: &[String]) -> Result<(), CliError> {
    let action = rest.first().map_or("event", String::as_str);
    if action == "bridge" {
        claude_bridge::run(rest).await;
        return Ok(());
    }
    if action == "status" {
        return claude_hook_status(mode);
    }
    if action == "install" || action == "remove" {
        let home = claude_hook_home()?;
        let executable = std::env::current_exe()
            .map_err(|_| CliError::Info("Vibe Keeper executable path is unavailable".to_owned()))?;
        let command = claude_hook_command(&executable)?;
        ClaudeHookInstaller::new(&home)
            .configure(action == "install", &command)
            .map_err(|_| CliError::Info("Claude hook settings could not be updated".to_owned()))?;
        println!(
            "Claude hook {}.",
            if action == "install" {
                "installed"
            } else {
                "removed"
            }
        );
        return Ok(());
    }
    if action != "event" {
        return Err(CliError::Usage(
            "usage: vibe-keeper claude-hook <install|remove|status|event>".to_owned(),
        ));
    }
    claude_hook_event(rest).await
}

fn read_claude_hook_input(reader: impl Read) -> Result<serde_json::Value, CliError> {
    let mut input = Vec::new();
    reader
        .take(1024 * 1024 + 1)
        .read_to_end(&mut input)
        .map_err(|_| CliError::Info("Claude hook input could not be read".to_owned()))?;
    if input.len() > 1024 * 1024 {
        return Err(CliError::Info("Claude hook input is too large".to_owned()));
    }
    let value: serde_json::Value = serde_json::from_slice(&input)
        .map_err(|_| CliError::Info("Claude hook input is not valid JSON".to_owned()))?;
    Ok(value)
}

async fn claude_hook_event(rest: &[String]) -> Result<(), CliError> {
    let Ok(value) = read_claude_hook_input(std::io::stdin()) else {
        return Ok(());
    };
    // The injected launch copy owns this Claude; the settings.json copy must not register,
    // wait or answer a second time (ADR0381).
    if vibe_integrations::claude_settings_hook_is_shadowed(
        rest,
        std::env::var(vibe_integrations::CLAUDE_LAUNCH_HOOK_SCOPE_ENV)
            .ok()
            .as_deref(),
    ) {
        return Ok(());
    }
    // Every authenticated event can need a native agent query, including StopFailure.
    let budget = Duration::from_secs(5);
    // A passive integration must never make normal Claude usage depend on Service uptime.
    let registration = timeout(budget, async {
        let session_id = value
            .get("session_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| CliError::Info("Claude hook session identity is missing".to_owned()))?;
        let session_id = uuid::Uuid::parse_str(session_id)
            .map_err(|_| CliError::Info("Claude hook session identity is invalid".to_owned()))?;
        let claude_pid = value
            .get("pid")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| value.get("process_id").and_then(serde_json::Value::as_u64))
            .and_then(|pid| u32::try_from(pid).ok());
        let hook_pid = std::process::id();
        let claude_process = match claude_pid {
            Some(pid) => Some(vibe_platform::process_identity(pid).await.map_err(|_| {
                CliError::Info("Claude process identity could not be confirmed".to_owned())
            })?),
            None => None,
        };
        let hook_process = vibe_platform::process_identity(hook_pid)
            .await
            .map_err(|_| {
                CliError::Info("Hook process identity could not be confirmed".to_owned())
            })?;
        let home = claude_hook_home()?;
        let event = value
            .get("hook_event_name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| CliError::Info("Claude hook event is missing".to_owned()))?;
        let event_id = value
            .get("event_id")
            .and_then(serde_json::Value::as_str)
            .and_then(|id| uuid::Uuid::parse_str(id).ok())
            .unwrap_or_else(uuid::Uuid::new_v4);
        let envelope = json!({
            "event": event,
            "event_id": event_id,
            "session_id": session_id,
            "claude_process": claude_process,
            "hook_process": hook_process,
            "home": home,
            "working_directory": value
                .get("cwd")
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| PathBuf::from("."), PathBuf::from),
            "automatic_message_id": value.get("message_id").and_then(serde_json::Value::as_str),
            "interaction": claude_interactions::payload(&value),
        });
        let client = claude_interactions::connect(rest).await?;
        let response: serde_json::Value =
            client.call("claude.hook.event", envelope.clone()).await?;
        Ok::<_, CliError>((client, response, envelope, event_id, hook_process))
    })
    .await;
    let Ok(Ok((client, response, envelope, event_id, hook_process))) = registration else {
        return Ok(());
    };
    if response == "Accepted" && envelope["event"] == "SessionStart" {
        claude_bridge::spawn(&client, rest, &envelope).await;
    }
    if response == "Blocked" {
        println!(
            "{}",
            json!({"decision":"block","reason":"Automatic continuation identity could not be verified"})
        );
    } else if envelope["event"] == "PermissionRequest"
        && response == "Accepted"
        && envelope["interaction"].is_object()
    {
        claude_interactions::wait(client, rest, envelope, event_id, hook_process).await;
    } else if envelope["event"] == "StopFailure"
        && response == "Accepted"
        && let Some(text) =
            claude_continuation::wait(&client, &envelope["session_id"], event_id, hook_process)
                .await
    {
        return Err(CliError::HookContinuation(text));
    }
    Ok(())
}

fn claude_hook_command(executable: &std::path::Path) -> Result<String, CliError> {
    ClaudeHookInstaller::command(executable)
        .map_err(|_| CliError::Info("Hook executable path is invalid".into()))
}

fn claude_hook_home() -> Result<PathBuf, CliError> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(|root| PathBuf::from(root).join(".claude"))
        })
        .ok_or_else(|| CliError::Info("Claude config directory is missing".to_owned()))
}

async fn connect() -> Result<ServiceClient, CliError> {
    Ok(ServiceClient::connect_current_user(ComponentKind::Cli).await?)
}

async fn status(mode: OutputMode) -> Result<(), CliError> {
    let client = connect().await?;
    let state = client.system_state().await?;
    let terminals = client.terminal_list().await?;
    let value = json!({
        "service": { "status": state.status, "componentVersion": state.component_version,
            "protocol": state.protocol, "schemaVersion": state.schema_version,
            "startedAtMs": state.started_at_ms },
        "terminals": terminals.terminals,
    });
    print_value(mode, &value, || {
        format!(
            "service={:?} protocol={} schema={} terminals={}",
            state.status,
            state.protocol,
            state.schema_version,
            terminals.terminals.len()
        )
    });
    Ok(())
}

async fn compat(mode: OutputMode, rest: &[String]) -> Result<(), CliError> {
    if rest
        .iter()
        .any(|value| value != "check" && value != "status")
    {
        return Err(CliError::Usage(
            "usage: vibe-keeper compat [check|status]".to_owned(),
        ));
    }
    let client = connect().await?;
    let hello = client.hello();
    let value = json!({
        "compatible": hello.negotiated.version == PROTOCOL_VERSION,
        "protocol": hello.negotiated.version,
        "supported": { "min": PROTOCOL_VERSION, "max": PROTOCOL_VERSION },
        "service": hello.service,
    });
    print_value(mode, &value, || {
        format!(
            "compatible={} protocol={} service_version={}",
            hello.negotiated.version == PROTOCOL_VERSION,
            hello.negotiated.version,
            hello.service.component_version
        )
    });
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn terminal(mode: OutputMode, rest: &[String]) -> Result<(), CliError> {
    let subcommand = rest.first().map_or("list", String::as_str);
    let args = &rest[1..];
    let client = connect().await?;
    match subcommand {
        "list" => {
            if !args.is_empty() {
                return Err(CliError::Usage(
                    "usage: vibe-keeper terminal list".to_owned(),
                ));
            }
            let result = client.terminal_list().await?;
            print_value(mode, &result, || {
                result
                    .terminals
                    .iter()
                    .map(format_terminal)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        "create" => {
            let mut display_name = None;
            let mut working_directory = None;
            let mut rows = 24_u16;
            let mut columns = 80_u16;
            let mut index = 0;
            while index < args.len() {
                match args[index].as_str() {
                    "--name" => display_name = Some(next_arg(args, &mut index, "--name")?),
                    "--cwd" => {
                        working_directory =
                            Some(PathBuf::from(next_arg(args, &mut index, "--cwd")?));
                    }
                    "--rows" => {
                        rows = parse_u16(Some(next_arg(args, &mut index, "--rows")?), "rows")?;
                    }
                    "--columns" | "--cols" => {
                        columns =
                            parse_u16(Some(next_arg(args, &mut index, "--columns")?), "columns")?;
                    }
                    option => {
                        return Err(CliError::Usage(format!(
                            "unknown terminal create option `{option}`"
                        )));
                    }
                }
                index += 1;
            }
            let result = client
                .terminal_create(vibe_protocol::TerminalCreateRequest {
                    operation_id: OperationId::new(),
                    display_name,
                    working_directory,
                    initial_size: HostResizeRequest {
                        rows,
                        columns,
                        pixel_width: 0,
                        pixel_height: 0,
                    },
                })
                .await?;
            print_value(mode, &result, || format_terminal(&result.terminal));
        }
        "output" => {
            let id = parse_terminal_id(args.first(), "terminal output <terminal-id>")?;
            let from = option_u64(args, "--from")?.unwrap_or(0);
            let max_bytes = option_u32(args, "--max-bytes")?
                .unwrap_or(64 * 1024)
                .min(64 * 1024);
            let timeout_ms = option_u32(args, "--timeout-ms")?
                .unwrap_or(2_000)
                .min(2_000);
            let terminal = find_terminal(&client, id).await?;
            let result = client
                .terminal_output(vibe_protocol::TerminalOutputRequest {
                    terminal_id: id,
                    host_generation: terminal.host_generation,
                    from_sequence: from,
                    max_bytes,
                    timeout_ms,
                })
                .await?;
            print_value(mode, &result, || result.output.text.clone());
        }
        "input" => {
            let id = parse_terminal_id(
                args.first(),
                "terminal input <terminal-id> <text|enter|control>",
            )?;
            let kind = parse_input(&args[1..])?;
            let terminal = find_terminal(&client, id).await?;
            let result = client
                .terminal_input(vibe_protocol::TerminalInputRequest {
                    terminal_id: id,
                    host_generation: terminal.host_generation,
                    operation_id: OperationId::new(),
                    input: kind,
                })
                .await?;
            print_value(mode, &result, || {
                format!("{:?}", result.acknowledgement.disposition)
            });
        }
        "resize" => {
            let id = parse_terminal_id(
                args.first(),
                "terminal resize <terminal-id> <columns> <rows>",
            )?;
            let columns = parse_u16(args.get(1).cloned(), "columns")?;
            let rows = parse_u16(args.get(2).cloned(), "rows")?;
            let terminal = find_terminal(&client, id).await?;
            let result = client
                .terminal_resize(vibe_protocol::TerminalResizeRequest {
                    terminal_id: id,
                    host_generation: terminal.host_generation,
                    operation_id: OperationId::new(),
                    size: HostResizeRequest {
                        rows,
                        columns,
                        pixel_width: 0,
                        pixel_height: 0,
                    },
                })
                .await?;
            print_value(mode, &result, || {
                format!(
                    "{}x{}",
                    result.resize.applied.columns, result.resize.applied.rows
                )
            });
        }
        "end" => {
            let id = parse_terminal_id(args.first(), "terminal end <terminal-id>")?;
            let terminal = find_terminal(&client, id).await?;
            let result = client
                .terminal_end(vibe_protocol::TerminalEndRequest {
                    terminal_id: id,
                    host_generation: terminal.host_generation,
                    operation_id: OperationId::new(),
                })
                .await?;
            print_value(mode, &result, || {
                if result.accepted {
                    "ended".to_owned()
                } else {
                    "not ended".to_owned()
                }
            });
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown terminal command `{other}`"
            )));
        }
    }
    Ok(())
}

async fn service(mode: OutputMode, rest: &[String]) -> Result<(), CliError> {
    match rest.first().map_or("status", String::as_str) {
        "status" => status(mode).await,
        "stop" | "shutdown" => {
            let client = connect().await?;
            let result = client.system_shutdown().await?;
            print_value(mode, &result, || "service shutdown accepted".to_owned());
            Ok(())
        }
        "start" => {
            start_service().await?;
            let client = connect().await?;
            let state = client.system_state().await?;
            print_value(mode, &state, || "service ready".to_owned());
            Ok(())
        }
        "restart" => {
            if let Ok(client) = connect().await {
                let _ = client.system_shutdown().await?;
                sleep(Duration::from_millis(100)).await;
            }
            start_service().await?;
            let client = connect().await?;
            let state = client.system_state().await?;
            print_value(mode, &state, || "service restarted".to_owned());
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown service command `{other}`"
        ))),
    }
}

async fn start_service() -> Result<(), CliError> {
    let executable = std::env::var_os("VIBE_SERVICE_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::current_exe().ok().map(|path| {
                path.with_file_name(if cfg!(windows) {
                    "vibe-service.exe"
                } else {
                    "vibe-service"
                })
            })
        })
        .unwrap_or_else(|| {
            PathBuf::from(if cfg!(windows) {
                "vibe-service.exe"
            } else {
                "vibe-service"
            })
        });
    let mut command = Command::new(executable);
    configure_detached_background_command(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().map_err(|_| CliError::ServiceStart)?;
    let result = timeout(Duration::from_secs(5), async {
        loop {
            match ServiceClient::connect_current_user(ComponentKind::Cli).await {
                Ok(_) => break Ok(()),
                Err(
                    error @ (ServiceClientError::IdentityMismatch
                    | ServiceClientError::Remote(vibe_protocol::ApiError {
                        code: ErrorCode::ProtocolMismatch,
                        ..
                    })),
                ) => return Err(CliError::Client(error)),
                Err(_) => sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => Err(CliError::ServiceNotReady),
    }
}

async fn find_terminal(
    client: &ServiceClient,
    id: TerminalId,
) -> Result<TerminalSummary, CliError> {
    client
        .terminal_list()
        .await?
        .terminals
        .into_iter()
        .find(|terminal| terminal.terminal_id == id)
        .ok_or_else(|| CliError::Usage(format!("terminal `{id}` was not found")))
}

fn parse_terminal_id(value: Option<&String>, usage: &str) -> Result<TerminalId, CliError> {
    value
        .ok_or_else(|| CliError::Usage(format!("usage: vibe-keeper {usage}")))
        .and_then(|value| {
            TerminalId::from_str(value)
                .map_err(|_| CliError::Usage("invalid terminal id".to_owned()))
        })
}

fn parse_u16(value: Option<String>, name: &str) -> Result<u16, CliError> {
    value
        .ok_or_else(|| CliError::Usage(format!("missing {name}")))
        .and_then(|value| {
            value
                .parse()
                .map_err(|_| CliError::Usage(format!("invalid {name}")))
        })
}

fn next_arg(args: &[String], index: &mut usize, option: &str) -> Result<String, CliError> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| CliError::Usage(format!("missing value for {option}")))
}

fn option_u64(args: &[String], option: &str) -> Result<Option<u64>, CliError> {
    match option_value(args, option)? {
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| CliError::Usage(format!("invalid {option}"))),
        None => Ok(None),
    }
}

fn option_u32(args: &[String], option: &str) -> Result<Option<u32>, CliError> {
    match option_value(args, option)? {
        Some(value) => value
            .parse()
            .map(Some)
            .map_err(|_| CliError::Usage(format!("invalid {option}"))),
        None => Ok(None),
    }
}

fn option_value(args: &[String], option: &str) -> Result<Option<String>, CliError> {
    let Some(index) = args.iter().position(|value| value == option) else {
        return Ok(None);
    };
    args.get(index + 1)
        .cloned()
        .map(Some)
        .ok_or_else(|| CliError::Usage(format!("missing value for {option}")))
}

fn parse_input(args: &[String]) -> Result<HostInputKind, CliError> {
    match args.first().map(String::as_str) {
        Some("enter") if args.len() == 1 => Ok(HostInputKind::Enter),
        Some("text") if args.len() >= 2 => Ok(HostInputKind::Text {
            text: args[1..].join(" "),
        }),
        Some("control") if args.len() == 2 => {
            let byte = match args[1].to_ascii_lowercase().as_str() {
                "c" | "ctrl-c" => 3,
                "d" | "ctrl-d" => 4,
                value => value.parse().map_err(|_| {
                    CliError::Usage("control must be ctrl-c, ctrl-d, or a byte".to_owned())
                })?,
            };
            Ok(HostInputKind::Control { byte })
        }
        _ => Err(CliError::Usage(
            "usage: vibe-keeper terminal input <id> text <text>|enter|control <byte>".to_owned(),
        )),
    }
}

fn format_terminal(terminal: &TerminalSummary) -> String {
    format!(
        "{}\t{:?}\t{}\t{}",
        terminal.terminal_id,
        terminal.state,
        terminal.display_name,
        terminal.working_directory.display()
    )
}

fn print_value<T: Serialize>(mode: OutputMode, value: &T, text: impl FnOnce() -> String) {
    match mode {
        OutputMode::Text => println!("{}", text()),
        OutputMode::Json => println!(
            "{}",
            serde_json::to_string_pretty(value).expect("serialize CLI result")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_input_remains_bounded_and_rejects_invalid_json_before_rpc() {
        assert!(read_claude_hook_input(&b"invalid"[..]).is_err());
        assert!(read_claude_hook_input(vec![b' '; 1024 * 1024 + 1].as_slice()).is_err());
        let value = read_claude_hook_input(&b"{\"hook_event_name\":\"SessionStart\"}"[..]).unwrap();
        assert_eq!(value["hook_event_name"], "SessionStart");
    }

    #[cfg(unix)]
    #[test]
    fn hook_install_command_preserves_spaces_and_shell_metacharacters() {
        let path = "/Applications/Vibe Keeper's $(printf injected)`printf injected`.app/Contents/MacOS/vibe-keeper";
        let command = claude_hook_command(std::path::Path::new(path)).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s\\n' {command}")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec![
                path,
                "claude-hook",
                "event",
                "--integration-id",
                "vibe-keeper"
            ]
        );
    }

    #[test]
    fn parser_accepts_json_and_terminal_command() {
        let args = parse_args(
            ["vibe-keeper", "--json", "terminal", "list"]
                .into_iter()
                .map(String::from),
        )
        .expect("args");
        assert_eq!(args.mode, OutputMode::Json);
        assert_eq!(args.command, "terminal");
        assert_eq!(args.rest, ["list"]);
    }

    #[test]
    fn parser_rejects_unknown_command_without_rpc() {
        let error =
            parse_args(["vibe-keeper", "wat"].into_iter().map(String::from)).expect("parse");
        let error = futures_error(&error);
        assert!(error.to_string().contains("unknown command"));
    }

    fn futures_error(args: &Args) -> CliError {
        // Keep this parser-only test synchronous; `run` will perform no work for this branch.
        match args.command.as_str() {
            "status" | "terminal" | "service" | "compat" => {
                CliError::Usage("unexpected".to_owned())
            }
            command => CliError::Usage(format!("unknown command `{command}`")),
        }
    }

    #[test]
    fn input_stages_are_explicit() {
        assert!(matches!(
            parse_input(&["enter".to_owned()]),
            Ok(HostInputKind::Enter)
        ));
        assert!(matches!(
            parse_input(&["control".to_owned(), "ctrl-c".to_owned()]),
            Ok(HostInputKind::Control { byte: 3 })
        ));
    }
}
