//! The Serve worker must never leave its CLI holding the HTTPS port after it is told to stop.
#![cfg(unix)]

use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

fn wait_until(mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

fn signal(signal: &str, pid: &str) -> bool {
    Command::new("/bin/kill")
        .args([signal, pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Starts the real worker with a stand-in CLI and returns it with the CLI's process ID.
fn start(directory: &Path) -> (Child, String) {
    let cli = directory.join("tailscale");
    let pid_file = directory.join("pid");
    std::fs::write(
        &cli,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep 60\n",
            pid_file.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    let worker = Command::new(env!("CARGO_BIN_EXE_vibe-service"))
        .arg("--tailscale-serve-worker")
        .arg(&cli)
        .arg("61999")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut pid = String::new();
    assert!(wait_until(|| {
        pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
        pid.ends_with('\n')
    }));
    (worker, pid.trim().to_owned())
}

fn assert_cli_stopped(mut worker: Child, cli: &str) {
    let exited = wait_until(|| worker.try_wait().unwrap().is_some());
    let stopped = wait_until(|| !signal("-0", cli));
    if !exited {
        let _ = worker.kill();
        let _ = worker.wait();
    }
    if !stopped {
        signal("-KILL", cli);
    }
    assert!(exited, "worker did not exit");
    assert!(stopped, "worker left its CLI running");
}

#[test]
fn termination_signals_stop_the_owned_cli() {
    for name in ["-TERM", "-INT", "-HUP"] {
        let directory = tempfile::tempdir().unwrap();
        let (worker, cli) = start(directory.path());
        assert!(signal(name, &worker.id().to_string()));
        assert_cli_stopped(worker, &cli);
    }
}

#[test]
fn closed_parent_pipe_stops_the_owned_cli() {
    let directory = tempfile::tempdir().unwrap();
    let (mut worker, cli) = start(directory.path());
    drop(worker.stdin.take());
    assert_cli_stopped(worker, &cli);
}
