//! Question Hooks must fail open: `{}` would deny the native question in agy.
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn run(input: &[u8], extra: &[&str]) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_vibe-keeper"))
        .args(["agy-hook", "event", "--question"])
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn pre_tool_use_never_denies_on_invalid_identity_malformed_input_or_global_shadowing() {
    for input in [
        b"not json".as_slice(),
        br#"{"hookEventName":"PreToolUse","toolCall":{"name":"ask_question"}}"#,
        br#"{"hookEventName":"PreToolUse","workspacePaths":["/private/vibe-keeper-agy-hooks"],"toolCall":{"name":"ask_question"}}"#,
    ] {
        let output = run(input, &["--role", "global"]);
        assert!(output.status.success());
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    }
}

#[test]
fn post_tool_use_still_returns_the_empty_acknowledgement_when_unavailable() {
    let output = run(
        br#"{"hookEventName":"PostToolUse","toolCall":{"name":"ask_question"}}"#,
        &[],
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{}\n");
    assert!(output.stderr.is_empty());
}
