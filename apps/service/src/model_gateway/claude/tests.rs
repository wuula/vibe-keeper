use super::*;
fn child(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "model_gateway::claude::tests::owned_output_fixture",
            "--nocapture",
        ])
        .env("VK_CLAUDE_OUTPUT_FIXTURE", mode);
    command
}
#[test]
fn owned_output_fixture() {
    match std::env::var("VK_CLAUDE_OUTPUT_FIXTURE").as_deref() {
        Ok("large") => println!("{}", "x".repeat(4096)),
        Ok("failed") => std::process::exit(2),
        Ok("wait") => std::thread::sleep(Duration::from_secs(30)),
        _ => {}
    }
}
#[tokio::test]
async fn output_budget_timeout_and_failed_exit_never_report_success() {
    for (mode, budget, limit) in [
        ("large", Duration::from_secs(5), 1024),
        ("failed", Duration::from_secs(5), 1024),
        ("wait", Duration::from_millis(30), 1024),
    ] {
        assert_eq!(
            bounded_output(child(mode), None, budget, limit, [None, None])
                .await
                .unwrap_err(),
            ClaudeRoutingError::Native
        );
    }
    let (stop, receiver) = tokio::sync::watch::channel(true);
    assert_eq!(
        bounded_output(
            child("wait"),
            None,
            Duration::from_secs(5),
            1024,
            [Some(receiver), None]
        )
        .await
        .unwrap_err(),
        ClaudeRoutingError::Native
    );
    drop(stop);
}
