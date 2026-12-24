//! Child processes have independent environments, including the Hook's custom timezone.
use crate::{
    ProcessIdentity, native_message_start_matches, process_identity, process_is_descendant,
};
use sha2::{Digest, Sha256};

const TARGET: &str = "VIBE_IDENTITY_TEST_TARGET_PID";
const EXPECTED: &str = "VIBE_IDENTITY_TEST_EXPECTED_START";

#[tokio::test]
async fn process_identity_ignores_caller_timezone_and_preserves_existing_identity() {
    let pid = std::process::id();
    // Reproduce the pre-fix persisted identity in its default system timezone.
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .env_remove("TZ")
        .output()
        .unwrap();
    assert!(output.status.success());
    let digest = Sha256::digest(String::from_utf8_lossy(&output.stdout).trim().as_bytes());
    let expected = u64::from_be_bytes(digest[..8].try_into().unwrap());
    for timezone in [
        None,
        Some("UTC"),
        Some("Asia/Shanghai"),
        Some("America/Los_Angeles"),
    ] {
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "process_identity_tests::timezone_probe_child",
                "--nocapture",
            ])
            .env(TARGET, pid.to_string())
            .env(EXPECTED, expected.to_string())
            .env_remove("TZ")
            .kill_on_drop(true);
        if let Some(timezone) = timezone {
            command.env("TZ", timezone);
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(15), command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            result.status.success(),
            "timezone {timezone:?}: {}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[tokio::test]
async fn timezone_probe_child() {
    let Ok(pid) = std::env::var(TARGET) else {
        return;
    };
    let parent = ProcessIdentity {
        process_id: pid.parse().unwrap(),
        started_at: std::env::var(EXPECTED).unwrap().parse().unwrap(),
    };
    assert_eq!(process_identity(parent.process_id).await.unwrap(), parent);
    assert_eq!(
        crate::verify_process_identity(parent.process_id)
            .await
            .unwrap(),
        parent
    );
    assert_eq!(
        crate::macos_process_identity::process_identity_sync(parent.process_id).unwrap(),
        parent
    );
    let child = process_identity(std::process::id()).await.unwrap();
    assert!(process_is_descendant(child, parent).await.unwrap());
    let forged = ProcessIdentity {
        started_at: child.started_at.wrapping_add(1),
        ..child
    };
    assert!(!process_is_descendant(forged, parent).await.unwrap());
    assert!(!process_is_descendant(parent, child).await.unwrap());
    let native = tokio::process::Command::new("/bin/ps")
        .args(["-p", &parent.process_id.to_string(), "-o", "lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .await
        .unwrap();
    assert!(native.status.success());
    let native = String::from_utf8(native.stdout).unwrap();
    assert!(native_message_start_matches(parent, Some(native.trim()), None).await);
}
