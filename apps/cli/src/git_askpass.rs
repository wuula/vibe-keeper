//! ADR0457 §1: `GIT_ASKPASS`/`SSH_ASKPASS` mode for network operations the Service started.
//! Git or ssh passes the question as the only argument; the user's answer is printed for them.
//! Cancellation, timeout or any failure exits 1 so Git stops instead of guessing.
use std::io::Write as _;

/// Askpass mode is selected by the Service's per-operation environment, not by arguments.
pub(super) fn requested() -> bool {
    std::env::var_os("VIBE_GIT_ASKPASS").is_some_and(|value| value == "1")
        && std::env::var_os("VIBE_GIT_HELPER_TOKEN").is_some()
        && std::env::args_os().len() == 2
}

pub(super) async fn run() -> std::process::ExitCode {
    let failure = std::process::ExitCode::from(1);
    let (Ok(token), Ok(hex)) = (
        std::env::var("VIBE_GIT_HELPER_TOKEN"),
        std::env::var("VIBE_GIT_HELPER_ENDPOINT_HEX"),
    ) else {
        return failure;
    };
    let Some(prompt) = std::env::args().nth(1) else {
        return failure;
    };
    let arguments = ["--service-endpoint-hex".to_owned(), hex];
    let Ok(client) = super::claude_interactions::connect(&arguments).await else {
        eprintln!("vibe-keeper: Vibe Keeper is not reachable to answer Git");
        return failure;
    };
    let answer = client
        .call::<_, vibe_protocol::GitHelperAnswer>(
            "git.helper.askpass",
            vibe_protocol::GitHelperAskpassRequest { token, prompt },
        )
        .await;
    match answer {
        Ok(vibe_protocol::GitHelperAnswer {
            answer: Some(answer),
        }) => {
            let mut stdout = std::io::stdout().lock();
            if writeln!(stdout, "{answer}")
                .and_then(|()| stdout.flush())
                .is_ok()
            {
                std::process::ExitCode::SUCCESS
            } else {
                failure
            }
        }
        _ => failure,
    }
}
