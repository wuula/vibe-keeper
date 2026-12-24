//! Explicit opt-in tests of installed native executables against owned loopback fake models.
use super::*;
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{io::AsyncWriteExt, process::Command};

pub(in crate::model_gateway::tests) fn fake_native_response(
    model: &Value,
    messages: bool,
    tool: bool,
    count: usize,
) -> Response {
    let id = format!("synthetic-{}-{count}", model.as_str().unwrap());
    let text = format!("native-reply-{}", model.as_str().unwrap());
    let events = if messages && tool {
        vec![
            json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":id,"name":"Glob","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"pattern\":\"*.synthetic-loopback-only\"}"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]
    } else if messages {
        vec![
            json!({"type":"message_start","message":{"id":id,"type":"message","role":"assistant","model":model,"content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":1,"output_tokens":0}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":1}}),
            json!({"type":"message_stop"}),
        ]
    } else {
        let item = if tool {
            json!({"type":"function_call","id":id,"call_id":id,"name":"read_probe","arguments":"{}"})
        } else {
            json!({"type":"message","id":id,"role":"assistant","status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]})
        };
        vec![
            json!({"type":"response.created","response":{"id":id,"status":"in_progress","output":[]}}),
            json!({"type":"response.output_item.added","output_index":0,"item":item}),
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.completed","response":{"id":id,"status":"completed","output":[item],"usage":{"input_tokens":1,"output_tokens":1,"total_tokens":2}}}),
        ]
    };
    let mut body = String::new();
    for event in events {
        write!(
            body,
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
        .unwrap();
    }
    ([("content-type", "text/event-stream")], body).into_response()
}

fn executable(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).expect("set explicit native executable path"));
    assert!(path.is_absolute() && path.is_file());
    path
}

fn command(executable: &Path, home: &Path, work: &Path, tool: ToolKind) -> Command {
    let mut command = Command::new(executable);
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("HOME", work)
        .env("USERPROFILE", work)
        .env("TERM", "xterm-256color")
        .env(
            if tool == ToolKind::Codex {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            },
            home,
        )
        .current_dir(work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    vibe_platform::configure_background_tokio_command(&mut command);
    command
}

struct Rpc {
    connection: CodexStdioConnection,
}
impl Rpc {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.connection.request(method, params).await.unwrap();
        loop {
            let event = self.connection.next().await.unwrap();
            let value = event.message;
            if value.get("id") == Some(&json!(id)) && value.get("method").is_none() {
                assert!(
                    value.get("error").is_none(),
                    "synthetic fixture RPC {method} rejected: {}",
                    value["error"]
                );
                return value["result"].clone();
            }
        }
    }
    async fn turn(
        &mut self,
        thread: uuid::Uuid,
        gateway: &RunningGateway,
        request: &TurnRequest,
        marker: &str,
    ) -> (TurnReceipt, usize) {
        let request_id = self.connection.start_turn(thread,
            json!({"threadId":thread,"input":[{"type":"text","text":marker,"text_elements":[]}]}),request).await.unwrap();
        // Deliberately allow HTTP to reach the gateway before reading either confirmation.
        eventually(|| gateway.stats().requests == 1).await;
        let mut active = false;
        let mut tool_calls = 0;
        loop {
            let event = self.connection.next().await.unwrap();
            let value = event.message;
            match event.progress {
                CodexNativeProgress::TurnStarted(id) => {
                    assert_eq!(id.thread, thread);
                    assert!(!active);
                    active = true;
                }
                CodexNativeProgress::TurnFinished { identity, receipt } => {
                    assert_eq!(identity.thread, thread);
                    assert!(active);
                    assert_eq!(
                        receipt.phase,
                        TransportPhase::Finished(TurnOutcome::Completed)
                    );
                    return (receipt, tool_calls);
                }
                CodexNativeProgress::StartRejected => panic!("native start rejected"),
                CodexNativeProgress::Callback(callback) => {
                    assert_eq!(value["method"], "item/tool/call");
                    assert_eq!(value["params"]["tool"], "read_probe");
                    assert!(active);
                    tool_calls += 1;
                    self.connection.reply(callback, json!({"success":true,"contentItems":[{"type":"inputText","text":"native-tool-marker"}]})).await.unwrap();
                    continue;
                }
                CodexNativeProgress::Unchanged => {}
            }
            if value.get("id") == Some(&json!(request_id)) {
                assert!(value.get("error").is_none(), "native start rejected");
            } else {
                assert!(value.get("id").is_none(), "unexpected native callback");
            }
        }
    }
    async fn close(self) {
        self.connection.shutdown().await.unwrap();
    }
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CODEX; installed native CLI, fake loopback models only"]
async fn installed_codex_same_process_thread_preserves_tool_history_and_records_fallback() {
    let primary = Fake::new(Mode::Native { tool_once: true }).await;
    let backup = Fake::new(Mode::Native { tool_once: true }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Responses,
        Limits::default(),
        vec![FunctionBinding {
            function: Function::Review,
            target: Target::Route(RouteId(2)),
        }],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let executable = executable("VK_ROUTING_CODEX");
    let prepared = gateway
        .prepare_codex_launch(
            vibe_platform::ModelConfigFiles::new(work.join("configs")),
            CodexLaunchSpec {
                executable,
                working_directory: work.clone(),
                user_home: work.clone(),
                model: SYNTHETIC_NATIVE_MODEL.to_owned(),
                catalog: synthetic_catalog(&gateway),
                operation: vibe_protocol::OperationId::new(),
            },
        )
        .await
        .unwrap();
    assert!(!format!("{prepared:?}").contains(work.to_str().unwrap()));
    let mut native = Rpc {
        connection: prepared.spawn().await.unwrap(),
    };
    let result=native.call("thread/start",json!({"model":SYNTHETIC_NATIVE_MODEL,"cwd":work,"approvalPolicy":"never","sandbox":"read-only","persistExtendedHistory":true,"dynamicTools":[{"name":"read_probe","description":"Read a synthetic marker","inputSchema":{"type":"object","properties":{},"additionalProperties":false}}]})).await;
    let thread = result["thread"]["id"].as_str().unwrap().parse().unwrap();
    let (first, calls) = native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-native-first",
        )
        .await;
    assert_eq!(calls, 1);
    assert_eq!(first.writer.unwrap().route, RouteId(1));
    assert_eq!(first.completed_responses, 2);
    primary.mode(Mode::Error(429, "insufficient_quota"));
    let (second, calls) = native
        .turn(
            thread,
            &gateway,
            &turn(WireApi::Responses),
            "synthetic-native-second",
        )
        .await;
    assert_eq!(calls, 1);
    assert_eq!(second.attempts.len(), 2);
    assert_eq!(second.writer.unwrap().route, RouteId(2));
    assert_eq!(second.completed_responses, 2);
    let mut review = turn(WireApi::Responses);
    review.function = Some(Function::Review);
    let (third, calls) = native
        .turn(thread, &gateway, &review, "synthetic-native-review")
        .await;
    assert_eq!(calls, 0);
    assert_eq!(third.attempts.len(), 1);
    assert_eq!(third.writer.unwrap().route, RouteId(2));
    assert_eq!(primary.count(), 3);
    assert_eq!(backup.count(), 3);
    {
        let seen = backup.state.seen.lock().unwrap();
        let history = seen[0].body["input"].to_string();
        assert!(
            history.contains("synthetic-native-first")
                && history.contains("native-tool-marker")
                && history.contains("native-reply-model-1")
        );
        assert!(
            seen.iter()
                .all(|request| request.headers["authorization"] == "Bearer fake-upstream-key-2")
        );
    }
    assert_common_wire_contract(&[&primary, &backup]);
    native.close().await;
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

fn assert_common_wire_contract(upstreams: &[&Fake]) {
    for upstream in upstreams {
        for request in upstream.state.seen.lock().unwrap().iter() {
            assert!(
                request
                    .body
                    .get("reasoning")
                    .is_none_or(serde_json::Value::is_null)
            );
            assert!(
                request
                    .body
                    .get("service_tier")
                    .is_none_or(serde_json::Value::is_null)
            );
            assert_eq!(request.body["parallel_tool_calls"], false);
            assert!(
                request.body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|tool| tool["type"] == "function")
            );

            assert!(
                request.body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| {
                        (item["role"] == "developer" || item["role"] == "system")
                            && item["content"]
                                .to_string()
                                .contains("Synthetic shared agent contract")
                    })
            );
        }
    }
}

mod capabilities;
mod launch;

fn claude_command(
    executable: &Path,
    home: &Path,
    work: &Path,
    gateway: &RunningGateway,
    lease: &TurnLease,
    session: uuid::Uuid,
    resume: bool,
) -> Command {
    let mut invocation = command(executable, home, work, ToolKind::Claude);
    invocation.stderr(Stdio::piped());
    invocation
        .env(
            "ANTHROPIC_BASE_URL",
            format!("http://{}", gateway.address()),
        )
        .env("ANTHROPIC_AUTH_TOKEN", lease.token())
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("ANTHROPIC_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", "128")
        .args([
            "-p",
            "--output-format",
            "json",
            "--model",
            "claude-sonnet-4-6",
            "--tools",
            "",
            "--strict-mcp-config",
            "--mcp-config",
            "{\"mcpServers\":{}}",
            "--setting-sources",
            "",
            "--settings",
            "{\"disableAllHooks\":true}",
            "--system-prompt",
            "Synthetic loopback compatibility test.",
            if resume { "--resume" } else { "--session-id" },
        ])
        .arg(session.to_string());
    invocation
}

#[tokio::test]
#[ignore = "requires explicit VK_ROUTING_CLAUDE; per-process resume, fake loopback models only"]
async fn installed_claude_per_process_resume_preserves_history_with_separate_turn_credentials() {
    let primary = Fake::new(Mode::Native { tool_once: false }).await;
    let backup = Fake::new(Mode::Native { tool_once: false }).await;
    let gateway = gateway(
        &[&primary, &backup],
        WireApi::Messages,
        Limits::default(),
        vec![],
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let work = root.path().canonicalize().unwrap();
    let home = work.join("claude");
    std::fs::create_dir(&home).unwrap();
    let executable = executable("VK_ROUTING_CLAUDE");
    let version = command(&executable, &home, &work, ToolKind::Claude)
        .arg("--version")
        .output()
        .await
        .unwrap();
    assert!(version.status.success());
    assert!(
        String::from_utf8(version.stdout)
            .unwrap()
            .starts_with("2.1.302 ")
    );
    let session = uuid::Uuid::new_v4();
    let mut previous_token = String::new();
    for index in 0..2 {
        if index == 1 {
            primary.mode(Mode::Error(429, "insufficient_quota"));
        }
        let lease = gateway.grant_turn(&turn(WireApi::Messages)).unwrap();
        assert_ne!(lease.token(), previous_token);
        previous_token = lease.token().to_owned();
        let mut invocation = claude_command(
            &executable,
            &home,
            &work,
            &gateway,
            &lease,
            session,
            index != 0,
        );
        let mut child = invocation.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        input
            .write_all(format!("synthetic-claude-{index}").as_bytes())
            .await
            .unwrap();
        input.shutdown().await.unwrap();
        drop(input);
        let output = tokio::time::timeout(Duration::from_secs(35), child.wait_with_output())
            .await
            .expect("owned Claude timeout")
            .unwrap();
        if !output.status.success() {
            let detail = format!(
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .replace(lease.token(), "[REDACTED]");
            let tail = detail
                .chars()
                .rev()
                .take(1400)
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>();
            panic!(
                "owned Claude exited unsuccessfully; upstream calls {}; phase {:?}; {}",
                primary.count() + backup.count(),
                lease.receipt().unwrap().phase,
                tail
            );
        }
        let result: Value = serde_json::from_slice(&output.stdout).expect("native JSON result");
        assert_eq!(result["is_error"], false, "native Claude result failed");
        assert_eq!(result["session_id"], session.to_string());
        let receipt = lease.finish(TurnOutcome::Completed).unwrap();
        assert_eq!(receipt.writer.unwrap().route, RouteId(index + 1));
        assert_eq!(receipt.completed_responses, 1);
    }
    assert_eq!(primary.count(), 2);
    assert_eq!(backup.count(), 1);
    let history = backup.state.seen.lock().unwrap()[0].body["messages"].to_string();
    assert!(history.contains("synthetic-claude-0") && history.contains("native-reply-model-1"));
    gateway.shutdown().await;
    primary.close().await;
    backup.close().await;
}

mod resume;

mod managed;

mod claude;

mod console;
