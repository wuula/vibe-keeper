use super::super::conversations::{
    codex_adapter, discover_codex_conversations, mark_embedded_links, read_codex_conversation,
};
use super::*;

#[test]
fn codex_version_metadata_never_gates_discovery_read_or_native_operations() {
    for (label, exit) in [
        ("codex-cli 0.1.0", 0),
        ("codex-cli 9999.0.0", 0),
        ("codex-cli 0.154.0-alpha.1+custom", 0),
        ("private-build", 0),
        ("", 0),
        ("version probe unavailable", 1),
    ] {
        let directory = tempdir().unwrap();
        let home = directory.path().join("home");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
        let native = Uuid::new_v4();
        let lock_path = home
            .join("thread-writer-locks")
            .join(format!("{native}.lock"));
        // A real owned lock handle exercises the platform's existing active-session identity.
        #[cfg(unix)]
        let _lock = std::fs::File::create(&lock_path).unwrap();
        #[cfg(target_os = "windows")]
        let _lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .share_mode(7)
                .open(&lock_path)
                .unwrap()
        };
        std::fs::write(home.join("sessions").join(format!("rollout-{native}.jsonl")), format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path(),"source":"cli"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"owned fixture"}]}})
        )).unwrap();
        std::fs::write(
            home.join("test-cli-metadata.json"),
            json!({"output":label,"exit":exit}).to_string(),
        )
        .unwrap();
        let runtime = ToolRuntimeConfig {
            executable: scripted_codex(directory.path()),
            home: home.clone(),
        };
        let listed = discover_codex_conversations(&runtime, &NativeDiscoveryCaches::default())
            .unwrap_or_else(|error| panic!("{label:?}: {error:?}"));
        assert_eq!(listed.len(), 1, "{label:?}");
        let read = read_codex_conversation(&runtime, &listed[0].session_id).unwrap();
        assert_eq!(read.history.unwrap().messages[0].text, "owned fixture");
        let adapter = codex_adapter(&runtime).unwrap();
        let mut server = adapter.connect().unwrap();
        assert_eq!(
            server.enqueue(native, "owned-operation", "hello").unwrap(),
            "queued-service-1"
        );
        assert!(
            !home.join("test-version-probed").exists(),
            "business path probed --version for {label:?}"
        );
        drop(server);
        // The same unrestricted version metadata must not admit invalid native interfaces.
        let other_home = directory.path().join("other-home");
        std::fs::create_dir(&other_home).unwrap();
        for (initialized, expected) in [
            (
                json!({}),
                vibe_integrations::CodexError::IncompatibleResponse,
            ),
            (
                json!({"userAgent":"test", "codexHome":other_home}),
                vibe_integrations::CodexError::HomeMismatch,
            ),
        ] {
            std::fs::write(
                home.join("test-cli-metadata.json"),
                json!({"output":label,"exit":exit,"initialize":initialized}).to_string(),
            )
            .unwrap();
            assert!(matches!(adapter.connect(), Err(error) if error == expected));
        }
    }
}

#[test]
fn embedded_originator_marks_session_without_removing_it_from_discovery() {
    let directory = tempdir().unwrap();
    let home = directory.path().join("home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let embedded = Uuid::new_v4();
    let ordinary = Uuid::new_v4();
    let originator =
        vibe_integrations::embedded_terminal_originator("terminal-id", "generation-id");
    let mut locks = Vec::new();
    for (id, tagged) in [(embedded, Some(originator)), (ordinary, None)] {
        let lock_path = home.join("thread-writer-locks").join(format!("{id}.lock"));
        #[cfg(unix)]
        let lock = std::fs::File::create(&lock_path).unwrap();
        #[cfg(target_os = "windows")]
        let lock = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .share_mode(7)
                .open(&lock_path)
                .unwrap()
        };
        locks.push(lock);
        let mut payload = json!({"id":id,"cwd":directory.path(),"source":"cli"});
        if let Some(tagged) = tagged {
            payload["originator"] = json!(tagged);
        }
        std::fs::write(
            home.join("sessions").join(format!("rollout-{id}.jsonl")),
            format!("{}\n", json!({"type":"session_meta","payload":payload})),
        )
        .unwrap();
    }
    let runtime = ToolRuntimeConfig {
        executable: scripted_codex(directory.path()),
        home: home.clone(),
    };
    let listed = discover_codex_conversations(&runtime, &NativeDiscoveryCaches::default()).unwrap();
    // The tagged session stays in discovery so guard association can still find its process.
    assert_eq!(listed.len(), 2);
    let tagged = listed
        .iter()
        .find(|session| session.session_id.as_str().ends_with(&embedded.to_string()))
        .expect("tagged session is discovered");
    assert!(tagged.embedded_terminal);
    let plain = listed
        .iter()
        .find(|session| session.session_id.as_str().ends_with(&ordinary.to_string()))
        .expect("ordinary session is discovered");
    assert!(!plain.embedded_terminal);
    drop(locks);
}

#[test]
fn persisted_embedded_link_marks_plain_session() {
    let directory = tempdir().unwrap();
    let home = directory.path().join("home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    std::fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let native = Uuid::new_v4();
    let lock_path = home
        .join("thread-writer-locks")
        .join(format!("{native}.lock"));
    #[cfg(unix)]
    let _lock = std::fs::File::create(&lock_path).unwrap();
    #[cfg(target_os = "windows")]
    let _lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .share_mode(7)
            .open(&lock_path)
            .unwrap()
    };
    std::fs::write(
        home.join("sessions").join(format!("rollout-{native}.jsonl")),
        format!(
            "{}\n",
            json!({"type":"session_meta","payload":{"id":native,"cwd":directory.path(),"source":"cli"}})
        ),
    )
    .unwrap();
    let runtime = ToolRuntimeConfig {
        executable: scripted_codex(directory.path()),
        home: home.clone(),
    };
    let mut listed =
        discover_codex_conversations(&runtime, &NativeDiscoveryCaches::default()).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].embedded_terminal);
    let linked =
        std::iter::once(listed[0].session_id.clone()).collect::<std::collections::HashSet<_>>();
    mark_embedded_links(&mut listed, &linked);
    assert!(listed[0].embedded_terminal);
}
