use super::*;

const ID: &str = "01a1f6fa-496c-76d9-8478-576bcf870fc7";

fn home() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap().join("agent");
    fs::create_dir_all(home.join("sessions").join("--p--")).unwrap();
    (root, home)
}

fn session_path(home: &Path) -> PathBuf {
    home.join("sessions")
        .join("--p--")
        .join(format!("2026-11-20T03-22-40-364Z_{ID}.jsonl"))
}

fn write(path: &Path, lines: &[Value]) {
    let text = lines
        .iter()
        .map(|line| serde_json::to_string(line).unwrap() + "\n")
        .collect::<String>();
    fs::write(path, text).unwrap();
}

#[allow(clippy::needless_pass_by_value)] // Fixtures read better with inline `json!` values.
fn message(id: &str, parent: Option<&str>, message: Value) -> Value {
    serde_json::json!({"type":"message","id":id,"parentId":parent,"timestamp":format!("2026-11-20T00:00:0{}.000Z", id.len() % 10),"message":message})
}

/// An absolute path on the current platform.
fn abs(path: &str) -> String {
    format!("{}{path}", if cfg!(windows) { "C:" } else { "" })
}

#[test]
fn session_file_must_sit_two_levels_under_home_sessions_with_a_uuid_name() {
    let (_root, home) = home();
    let path = session_path(&home);
    // Not written yet: pi creates the file only after the first message.
    assert_eq!(
        pi_session_file(&home, &path),
        Some(PiSessionFile {
            session_id: Uuid::parse_str(ID).unwrap(),
            path: path.clone()
        })
    );
    for bad in [
        home.join("sessions").join(format!("x_{ID}.jsonl")),
        home.join("sessions/--p--/nested")
            .join(format!("x_{ID}.jsonl")),
        home.join("sessions/--p--/x_not-a-uuid.jsonl"),
        home.join(format!("sessions/--p--/x_{ID}.json")),
        // Joining onto a canonical Windows path already resolves `..`.
        #[cfg(unix)]
        home.join(format!("sessions/--p--/../--q--/x_{ID}.jsonl")),
        PathBuf::from(format!("sessions/--p--/x_{ID}.jsonl")),
    ] {
        assert_eq!(pi_session_file(&home, &bad), None, "{}", bad.display());
    }
    #[cfg(unix)]
    {
        // A link that resolves outside the home is judged by its real location.
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), home.join("sessions/--link--")).unwrap();
        let linked = home.join(format!("sessions/--link--/x_{ID}.jsonl"));
        assert_eq!(pi_session_file(&home, &linked), None);
    }
}

#[test]
fn transcript_follows_the_current_branch_and_reports_errors_and_names() {
    let (_root, home) = home();
    let path = session_path(&home);
    write(
        &path,
        &[
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-20T00:00:00.000Z","cwd":"/work"}),
            message(
                "a1",
                None,
                serde_json::json!({"role":"user","content":"first question\nmore"}),
            ),
            message(
                "b2",
                Some("a1"),
                serde_json::json!({"role":"assistant","content":[{"type":"thinking","thinking":"hidden"},{"type":"text","text":"old answer"}],"stopReason":"stop"}),
            ),
            // Abandoned branch from a1.
            message(
                "c3",
                Some("a1"),
                serde_json::json!({"role":"assistant","content":[{"type":"text","text":"branch answer"}],"stopReason":"stop"}),
            ),
            message(
                "d4",
                Some("c3"),
                serde_json::json!({"role":"toolResult","toolCallId":"t","toolName":"bash","content":[{"type":"text","text":"tool output"}],"isError":false}),
            ),
            message(
                "e5",
                Some("d4"),
                serde_json::json!({"role":"user","content":[{"type":"text","text":"second"},{"type":"image","data":"AA","mimeType":"image/png"}]}),
            ),
            serde_json::json!({"type":"session_info","id":"f6","parentId":"e5","timestamp":"2026-11-20T00:00:09.000Z","name":"Refactor"}),
            message(
                "g7",
                Some("f6"),
                serde_json::json!({"role":"assistant","content":[],"stopReason":"error","errorMessage":"rate limited"}),
            ),
        ],
    );
    // A partial line being written right now is ignored.
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b"{\"type\":\"message\",\"id\":\"h8\"")
        .unwrap();
    let file = pi_session_file(&home, &path).unwrap();
    let transcript = read_pi_session(&file).unwrap();
    let texts = transcript
        .history
        .messages
        .iter()
        .map(|m| (m.role, m.text.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        texts,
        vec![
            (ConversationRole::User, "first question\nmore"),
            (ConversationRole::Assistant, "branch answer"),
            (ConversationRole::User, "second"),
        ]
    );
    assert_eq!(transcript.preview, "second");
    assert_eq!(transcript.name.as_deref(), Some("Refactor"));
    assert_eq!(transcript.working_directory, Some(PathBuf::from("/work")));
    assert_eq!(transcript.latest_message_id.as_deref(), Some("pi-e5"));
    assert_eq!(transcript.error_detail.as_deref(), Some("rate limited"));
    assert_eq!(transcript.history.diagnostics.len(), 1);
    assert_eq!(
        transcript.history.diagnostics[0]
            .after_message_id
            .as_deref(),
        Some("pi-e5")
    );
    assert_eq!(
        transcript.updated_at.as_deref(),
        Some("2026-11-20T00:00:02.000Z")
    );
}

#[test]
fn mismatched_headers_links_and_missing_files_fail_closed() {
    let (_root, home) = home();
    let path = session_path(&home);
    let file = pi_session_file(&home, &path).unwrap();
    assert_eq!(read_pi_session(&file), Err(PiError::Unreadable));
    write(
        &path,
        &[serde_json::json!({"type":"session","id":Uuid::new_v4().to_string(),"cwd":"/w"})],
    );
    assert_eq!(read_pi_session(&file), Err(PiError::InvalidHeader));
    write(
        &path,
        &[message(
            "a1",
            None,
            serde_json::json!({"role":"user","content":"x"}),
        )],
    );
    assert_eq!(read_pi_session(&file), Err(PiError::InvalidHeader));
    write(
        &path,
        &[serde_json::json!({"type":"session","id":ID,"cwd":"/w"})],
    );
    let empty = read_pi_session(&file).unwrap();
    assert!(empty.history.messages.is_empty() && empty.latest_message_id.is_none());
    assert_eq!(
        find_pi_session_file(&home, Uuid::parse_str(ID).unwrap()),
        Some(file)
    );
    assert_eq!(find_pi_session_file(&home, Uuid::new_v4()), None);
}

#[test]
fn extension_embeds_only_the_helper_and_endpoint_and_never_reads_text() {
    let source = pi_launch_extension(
        Path::new(&abs("/Applications/Vibe Keeper/vibe-keeper")),
        "/tmp/ipc/sock",
    )
    .unwrap();
    assert!(source.contains(&format!(
        r#"const HELPER: string = "{}";"#,
        abs("/Applications/Vibe Keeper/vibe-keeper")
    )));
    assert!(
        source.contains(
            r#"["pi-hook","event","--service-endpoint-hex","2f746d702f6970632f736f636b"]"#
        )
    );
    // ADR0390: the control helper uses the same verified helper and endpoint.
    assert!(source.contains(
        r#"["pi-hook","control","--service-endpoint-hex","2f746d702f6970632f736f636b"]"#
    ));
    for event in PI_HOOK_EVENTS {
        assert!(source.contains(&format!("pi.on(\"{event}\"")));
    }
    // Commands run only for the still-current session: abort while busy, a message while idle.
    assert!(source.contains("if (sessionFile(ctx) !== file) return \"refused\";"));
    assert!(source.contains(r#"command.kind === "abort" && !ctx.isIdle()"#));
    assert!(source.contains("ctx.isIdle() && !ctx.hasPendingMessages()"));
    // ADR0398: only the 32-hex name of a private model-config extension is reported.
    assert!(source.contains(r"/[\\/]pi-model-configs[\\/]([0-9a-f]{32})\.ts$/"));
    assert!(source.contains("model_config: MODEL_CONFIG"));
    assert!(!source.contains("__"));
    // A path that looks like a placeholder is embedded verbatim, never expanded.
    let odd = pi_launch_extension(Path::new(&abs("/x/__EVENT_ARGS__")), "e").unwrap();
    assert!(odd.contains(&format!(
        r#"const HELPER: string = "{}";"#,
        abs("/x/__EVENT_ARGS__")
    )));
    // Only the stop reason of the final assistant message leaves pi.
    assert!(!source.contains(".content"));
    assert!(!source.contains("prompt"));
    assert_eq!(
        pi_launch_extension(Path::new("relative"), "e"),
        Err(PiError::InvalidPath)
    );
    assert_eq!(
        pi_launch_extension(Path::new(&abs("/x")), ""),
        Err(PiError::InvalidPath)
    );
    assert_eq!(
        pi_launch_extension(Path::new(&abs("/x\n")), "e"),
        Err(PiError::InvalidPath)
    );
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("pi").join("vibe-keeper.ts");
    write_pi_launch_extension(&target, &source).unwrap();
    write_pi_launch_extension(&target, &source).unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), source);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

const FORK: &str = "01a1f7c5-8a2a-7cc5-9d90-72c468ca45ab";

fn line(value: &Value) -> String {
    format!("{value}\n")
}

/// The shape pi 0.74.2 writes for `pi --fork <source>` (observed in an isolated agent dir).
fn fork_pair(home: &Path) -> (PathBuf, String, String) {
    let source = session_path(home);
    let entries = [
        serde_json::json!({"type":"message","id":"a1","parentId":null,"message":{"role":"user","content":"hello"}}),
        serde_json::json!({"type":"message","id":"a2","parentId":"a1","message":{"role":"assistant","content":[{"type":"text","text":"hi"}]}}),
    ];
    let original = line(&serde_json::json!({"type":"session","version":3,"id":ID,"cwd":"/p"}))
        + &line(&entries[0])
        + &line(&entries[1]);
    fs::write(&source, &original).unwrap();
    let fork = line(
        &serde_json::json!({"type":"session","version":3,"id":FORK,"cwd":"/p","parentSession":source}),
    ) + &line(&entries[0])
        + &line(&entries[1])
        + &line(
            &serde_json::json!({"type":"message","id":"b1","parentId":"a2","message":{"role":"user","content":"next"}}),
        );
    (source, original, fork)
}

#[test]
fn fork_evidence_needs_the_exact_parent_header_and_a_copied_prefix() {
    let (_root, home) = home();
    let (source, original, fork) = fork_pair(&home);
    let (source_id, fork_id) = (Uuid::parse_str(ID).unwrap(), Uuid::parse_str(FORK).unwrap());
    assert!(pi_fork_evidence(
        &source,
        source_id,
        fork_id,
        original.as_bytes(),
        fork.as_bytes()
    ));
    // The source may keep growing after the fork; the copied prefix still matches.
    let grown = original.clone()
        + &line(
            &serde_json::json!({"type":"message","id":"a3","parentId":"a2","message":{"role":"user","content":"later"}}),
        );
    assert!(pi_fork_evidence(
        &source,
        source_id,
        fork_id,
        grown.as_bytes(),
        fork.as_bytes()
    ));
    // Same session, wrong new id, other parent, no copied entry, reused id, partial line.
    assert!(!pi_fork_evidence(
        &source,
        source_id,
        source_id,
        original.as_bytes(),
        fork.as_bytes()
    ));
    assert!(!pi_fork_evidence(
        &source,
        source_id,
        Uuid::new_v4(),
        original.as_bytes(),
        fork.as_bytes()
    ));
    let other = home.join("sessions/--p--/x_other.jsonl");
    fs::write(&other, &original).unwrap();
    assert!(!pi_fork_evidence(
        &other,
        source_id,
        fork_id,
        original.as_bytes(),
        fork.as_bytes()
    ));
    let unrelated = fork.replacen("\"id\":\"a1\"", "\"id\":\"z1\"", 1);
    assert!(!pi_fork_evidence(
        &source,
        source_id,
        fork_id,
        original.as_bytes(),
        unrelated.as_bytes()
    ));
    let reused = fork.clone()
        + &line(
            &serde_json::json!({"type":"message","id":"a3","parentId":"b1","message":{"role":"user","content":"x"}}),
        );
    assert!(!pi_fork_evidence(
        &source,
        source_id,
        fork_id,
        grown.as_bytes(),
        reused.as_bytes()
    ));
    assert!(!pi_fork_evidence(
        &source,
        source_id,
        fork_id,
        original.as_bytes(),
        fork.trim_end().as_bytes()
    ));
}

#[test]
fn continuation_records_are_complete_files_and_fingerprints_follow_their_bytes() {
    let (_root, home) = home();
    let (source, original, _) = fork_pair(&home);
    let id = Uuid::parse_str(ID).unwrap();
    assert_eq!(
        pi_continuation_record(&source).unwrap(),
        original.as_bytes()
    );
    let before = pi_continuation_fingerprint(&home, id).unwrap();
    assert_eq!(pi_continuation_fingerprint(&home, id), Some(before.clone()));
    fs::write(&source, original.clone() + "{\"type\":\"message\"").unwrap();
    // A record being appended is not a stable boundary.
    assert_eq!(pi_continuation_record(&source), Err(PiError::Unreadable));
    assert_eq!(pi_continuation_fingerprint(&home, id), None);
    fs::write(
        &source,
        original.clone() + &line(&serde_json::json!({"type":"message","id":"a3"})),
    )
    .unwrap();
    assert_ne!(pi_continuation_fingerprint(&home, id), Some(before));
    #[cfg(unix)]
    {
        let link = home.join("sessions/--p--/link.jsonl");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        assert_eq!(pi_continuation_record(&link), Err(PiError::Unreadable));
    }
}

#[cfg(unix)]
#[test]
fn version_is_read_from_stderr_with_the_agent_directory() {
    use std::os::unix::fs::PermissionsExt;
    let (root, home) = home();
    let program = root.path().join("pi");
    fs::write(
        &program,
        "#!/bin/sh\n[ -d \"$PI_CODING_AGENT_DIR/sessions\" ] || exit 3\necho '[ext] warning' >&2\necho 0.74.2 >&2\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(pi_version(&program, &home).unwrap(), "0.74.2");
    assert_eq!(
        pi_version(&program, &root.path().join("other")),
        Err(PiError::Unreadable)
    );
    assert_eq!(
        pi_version(&root.path().join("missing"), &home),
        Err(PiError::Unreadable)
    );
}

#[test]
fn global_copy_steps_aside_for_the_launch_copy_and_only_interactive_sessions_report() {
    let launch = abs("/state/pi-launch-extension/vibe-keeper.ts");
    let launch = Path::new(&launch);
    let global = pi_global_extension(Path::new(&abs("/x/vibe-keeper")), "/tmp/s", launch).unwrap();
    let local = pi_launch_extension(Path::new(&abs("/x/vibe-keeper")), "/tmp/s").unwrap();
    assert!(global.contains(r#"const ROLE: string = "global";"#));
    assert!(global.contains(&format!(
        r#"const LAUNCH_EXTENSION: string = "{}";"#,
        launch.display()
    )));
    assert!(global.contains("process.argv.includes(LAUNCH_EXTENSION)) return;"));
    assert!(local.contains(r#"const ROLE: string = "launch";"#));
    assert!(local.contains(r#"const LAUNCH_EXTENSION: string = "";"#));
    for source in [&global, &local] {
        assert!(source.starts_with("// Generated by Vibe Keeper"));
        assert!(source.contains("interactive = ctx?.hasUI !== false;"));
        assert!(source.contains("if (!interactive) return;"));
    }
    assert_eq!(
        pi_global_extension(
            Path::new(&abs("/x/vibe-keeper")),
            "/tmp/s",
            Path::new("relative.ts")
        ),
        Err(PiError::InvalidPath)
    );
}

#[test]
fn global_extension_installs_refreshes_and_removes_only_its_own_file() {
    let (_root, home) = home();
    let source = pi_global_extension(
        Path::new(&abs("/x/vibe-keeper")),
        "/tmp/s",
        Path::new(&abs("/state/vibe-keeper.ts")),
    )
    .unwrap();
    let path = pi_global_extension_path(&home);
    assert_eq!(
        pi_global_extension_state(&home, &source),
        Ok(PiGlobalExtensionState::Missing)
    );
    // The extensions directory is created on first install.
    install_pi_global_extension(&home, &source).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(
        pi_global_extension_state(&home, &source),
        Ok(PiGlobalExtensionState::Current)
    );
    // A new helper path makes the Vibe file outdated; installing refreshes it in place.
    let newer = pi_global_extension(
        Path::new(&abs("/y/vibe-keeper")),
        "/tmp/s",
        Path::new(&abs("/state/vibe-keeper.ts")),
    )
    .unwrap();
    assert_eq!(
        pi_global_extension_state(&home, &newer),
        Ok(PiGlobalExtensionState::Outdated)
    );
    install_pi_global_extension(&home, &newer).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), newer);
    assert!(fs::read_dir(home.join("extensions")).unwrap().count() == 1);
    remove_pi_global_extension(&home).unwrap();
    assert!(!path.exists());
    remove_pi_global_extension(&home).unwrap();
    // A file the user wrote is never replaced or removed.
    fs::write(&path, "export default function mine() {}\n").unwrap();
    assert_eq!(
        pi_global_extension_state(&home, &source),
        Ok(PiGlobalExtensionState::Foreign)
    );
    assert_eq!(
        install_pi_global_extension(&home, &source),
        Err(PiGlobalError::ForeignFile)
    );
    assert_eq!(
        remove_pi_global_extension(&home),
        Err(PiGlobalError::ForeignFile)
    );
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "export default function mine() {}\n"
    );
    #[cfg(unix)]
    {
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(home.join("elsewhere.ts"), &path).unwrap();
        assert_eq!(
            install_pi_global_extension(&home, &source),
            Err(PiGlobalError::ForeignFile)
        );
    }
    // Something that is not a directory where the extensions directory should be.
    let (_other_root, other) = self::home();
    fs::write(other.join("extensions"), "x").unwrap();
    assert_eq!(
        install_pi_global_extension(&other, &source),
        Err(PiGlobalError::DirectoryUnavailable)
    );
}

#[test]
fn history_pages_walk_back_through_the_current_branch_with_stable_cursors() {
    let (_root, home) = home();
    let path = session_path(&home);
    let mut text = line(&serde_json::json!({"type":"session","version":3,"id":ID,"cwd":"/p"}));
    let mut parent = Value::Null;
    for index in 0..7 {
        let id = format!("m{index}");
        let role = if index % 2 == 0 { "user" } else { "assistant" };
        text += &line(
            &serde_json::json!({"type":"message","id":id,"parentId":parent,"message":{"role":role,"content":format!("text {index}")}}),
        );
        parent = Value::String(id);
    }
    fs::write(&path, &text).unwrap();
    let file = pi_session_file(&home, &path).unwrap();
    let ids = |page: &vibe_protocol::ConversationHistoryPage| {
        page.history
            .messages
            .iter()
            .map(|m| m.id.clone())
            .collect::<Vec<_>>()
    };
    let recent = read_pi_history_page(&file, None, 3).unwrap();
    assert_eq!(ids(&recent), ["pi-m4", "pi-m5", "pi-m6"]);
    assert_eq!(recent.next_cursor.as_deref(), Some("pi-m4"));
    let older = read_pi_history_page(&file, Some("pi-m4"), 3).unwrap();
    assert_eq!(ids(&older), ["pi-m1", "pi-m2", "pi-m3"]);
    let oldest = read_pi_history_page(&file, older.next_cursor.as_deref(), 3).unwrap();
    assert_eq!(ids(&oldest), ["pi-m0"]);
    assert_eq!(oldest.next_cursor, None);
    assert!(matches!(
        read_pi_history_page(&file, Some("pi-gone"), 3),
        Err(crate::HistoryPageError::StaleCursor)
    ));
}

#[test]
fn a_session_file_names_its_own_agent_directory() {
    let (_root, home) = home();
    let path = session_path(&home);
    let (found, file) = pi_session_home(&path).unwrap();
    assert_eq!(found, home);
    assert_eq!(file.session_id, Uuid::parse_str(ID).unwrap());
    // Not under `<home>/sessions/<dir>/`, or no sessions directory at all.
    assert!(pi_session_home(&home.join(format!("x_{ID}.jsonl"))).is_none());
    assert!(
        pi_session_home(Path::new(
            "/nonexistent/sessions/d/x_01a1f6fa-496c-76d9-8478-576bcf870fc7.jsonl"
        ))
        .is_none()
    );
    assert!(pi_session_home(&home.join("sessions/--p--/../../escape.jsonl")).is_none());
}

#[test]
fn pi_extension_with_presence_embeds_dir_and_control_metadata() {
    let source = pi_launch_extension_with_presence(
        Path::new(&abs("/Applications/Vibe Keeper/vibe-keeper")),
        "/tmp/ipc/sock",
        Path::new(&abs("/tmp/state/pi-presence")),
    )
    .unwrap();
    assert!(source.contains("--presence-dir-hex"));
    assert!(source.contains("2f746d702f73746174652f70692d70726573656e6365"));
    assert!(source.contains("model_config: MODEL_CONFIG"));
    assert!(source.contains(r#"cwd: typeof ctx?.cwd === "string" ? ctx.cwd : process.cwd()"#));
    assert_eq!(
        pi_launch_extension_with_presence(
            Path::new(&abs("/x/vibe-keeper")),
            "/tmp/s",
            Path::new("relative"),
        ),
        Err(PiError::InvalidPath)
    );
    let global = pi_global_extension_with_presence(
        Path::new(&abs("/x/vibe-keeper")),
        "/tmp/s",
        Path::new(&abs("/tmp/state/pi-launch-extension/vibe-keeper.ts")),
        Path::new(&abs("/tmp/state/pi-presence")),
    )
    .unwrap();
    assert!(global.contains("--presence-dir-hex"));
}

#[test]
fn pi_presence_record_session_cwd_and_cache_work_safely() {
    let (_root, home) = home();
    let path = session_path(&home);
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-25T00:00:00Z","cwd":abs("/Users/test/project")}),
            serde_json::json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-25T00:00:01Z","message":{"role":"user","content":"hello"}}),
        ),
    )
    .unwrap();
    let file = pi_session_file(&home, &path).unwrap();
    assert_eq!(
        read_pi_session_cwd(&file),
        Some(PathBuf::from(abs("/Users/test/project")))
    );

    let mut cache = PiSessionCache::default();
    let first = read_pi_session_cached(&file, &mut cache).unwrap();
    assert_eq!(first.preview, "hello");
    assert_eq!(read_pi_session_cached(&file, &mut cache).unwrap(), first);
    fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n",
            serde_json::json!({"type":"session","version":3,"id":ID,"timestamp":"2026-11-25T00:00:00Z","cwd":abs("/Users/test/project")}),
            serde_json::json!({"type":"message","id":"m1","parentId":null,"timestamp":"2026-11-25T00:00:01Z","message":{"role":"user","content":"hello"}}),
            serde_json::json!({"type":"message","id":"m2","parentId":"m1","timestamp":"2026-11-25T00:00:02Z","message":{"role":"user","content":"second prompt"}}),
        ),
    )
    .unwrap();
    let updated = read_pi_session_cached(&file, &mut cache).unwrap();
    assert_eq!(updated.preview, "second prompt");

    let lock_path = home.join("presence.lock");
    let record = PiPresenceRecord {
        session_file: path,
        working_directory: PathBuf::from(abs("/Users/test/project")),
        pi_process: vibe_platform::ProcessIdentity {
            process_id: 10,
            started_at: 20,
        },
        hook_process: vibe_platform::ProcessIdentity {
            process_id: 11,
            started_at: 21,
        },
        model_config: None,
    };
    fs::write(&lock_path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert_eq!(read_pi_presence_record(&lock_path), Some(record));
}

#[test]
fn recent_records_name_the_same_final_reply_as_the_full_branch() {
    let directory = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let file = PiSessionFile {
        session_id: id,
        path: directory.path().join(format!("t_{id}.jsonl")),
    };
    let entry = |id: &str, parent: Option<&str>, role: &str, text: &str| {
        serde_json::json!({"type":"message","id":id,"parentId":parent,
            "message":{"role":role,"content":[{"type":"text","text":text}]}})
        .to_string()
    };
    let padding = "x".repeat(1024 * 1024);
    let mut lines = vec![
        serde_json::json!({"type":"session","id":id,"cwd":"/work"}).to_string(),
        entry("q1", None, "user", "first question"),
        entry("r1", Some("q1"), "assistant", "first answer"),
    ];
    let mut parent = "r1".to_owned();
    for index in 0..4 {
        let next = format!("t{index}");
        lines.push(entry(&next, Some(&parent), "toolResult", &padding));
        parent = next;
    }
    lines.push(entry("q2", Some(&parent), "user", "second question"));
    // An abandoned branch right before the reply must stay hidden in both reads.
    lines.push(entry("old", Some("q2"), "assistant", "abandoned answer"));
    lines.push(entry("r2", Some("q2"), "assistant", "final answer"));
    fs::write(&file.path, lines.join("\n") + "\n").unwrap();

    let full = read_pi_session(&file).unwrap().history;
    let recent = read_recent_pi_session(&file).unwrap().history;
    assert!(!full.truncated);
    assert_eq!(full.messages.len(), 4);
    assert!(recent.truncated);
    assert_eq!(recent.messages, full.messages[2..]);
    assert_eq!(recent.messages[1].text, "final answer");

    let foreign = PiSessionFile {
        session_id: Uuid::new_v4(),
        ..file
    };
    assert_eq!(
        read_recent_pi_session(&foreign),
        Err(PiError::InvalidHeader)
    );
}
