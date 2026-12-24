//! ADR0457 §1: the askpass helper never prints an answer it did not receive from Vibe Keeper.
use std::process::Command;

fn hex(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

#[test]
fn askpass_without_a_reachable_service_fails_without_answering() {
    let directory = tempfile::tempdir().unwrap();
    let endpoint = directory.path().join("missing.sock");
    let output = Command::new(env!("CARGO_BIN_EXE_vibe-keeper"))
        .arg("Password for 'https://u@example.com': ")
        .env("VIBE_GIT_ASKPASS", "1")
        .env("VIBE_GIT_HELPER_TOKEN", "token")
        .env(
            "VIBE_GIT_HELPER_ENDPOINT_HEX",
            hex(&endpoint.to_string_lossy()),
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}

#[test]
fn askpass_mode_needs_the_operation_token() {
    let output = Command::new(env!("CARGO_BIN_EXE_vibe-keeper"))
        .arg("--release-metadata")
        .env("VIBE_GIT_ASKPASS", "1")
        .env_remove("VIBE_GIT_HELPER_TOKEN")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("\"component\""));
}
