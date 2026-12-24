use super::*;

const ID: &str = "a0000002-0002-4000-8000-000000000002";

fn home() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap().join("antigravity-cli");
    fs::create_dir_all(&home).unwrap();
    (root, home)
}

fn transcript_path(home: &Path) -> PathBuf {
    home.join("brain")
        .join(ID)
        .join(".system_generated")
        .join("logs")
        .join("transcript_full.jsonl")
}

fn write(path: &Path, lines: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = lines
        .iter()
        .map(|line| serde_json::to_string(line).unwrap() + "\n")
        .collect::<String>();
    fs::write(path, text).unwrap();
}

fn id() -> Uuid {
    Uuid::parse_str(ID).unwrap()
}

#[test]
fn transcript_must_be_the_exact_brain_path_of_its_conversation() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    // Not written yet: agy creates it with the first step.
    assert_eq!(
        agy_transcript_file(&home, id(), &path),
        Some(AgyTranscriptFile {
            conversation_id: id(),
            path: path.clone()
        })
    );
    let other = Uuid::new_v4();
    assert_eq!(agy_transcript_file(&home, other, &path), None);
    assert_eq!(
        agy_transcript_file(&home, id(), &path.with_file_name("transcript.jsonl")),
        None
    );
    // Joining onto a canonical Windows path already resolves `..`.
    #[cfg(unix)]
    {
        let climbing = home
            .join("brain")
            .join(ID)
            .join("..")
            .join(ID)
            .join(".system_generated/logs/transcript_full.jsonl");
        assert_eq!(agy_transcript_file(&home, id(), &climbing), None);
    }
    assert_eq!(
        agy_transcript_file(&home, id(), Path::new("relative.jsonl")),
        None
    );
    // A directory in place of the file is never a transcript.
    fs::create_dir_all(&path).unwrap();
    assert_eq!(agy_transcript_file(&home, id(), &path), None);
    assert_eq!(find_agy_transcript_file(&home, id()), None);
}

#[cfg(unix)]
#[test]
fn a_linked_brain_directory_is_rejected() {
    let (root, home) = home();
    let elsewhere = root.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join(".system_generated/logs")).unwrap();
    fs::write(
        elsewhere.join(".system_generated/logs/transcript_full.jsonl"),
        "",
    )
    .unwrap();
    fs::create_dir_all(home.join("brain")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, home.join("brain").join(ID)).unwrap();
    assert_eq!(
        agy_transcript_file(&home, id(), &transcript_path(&home)),
        None
    );
    assert_eq!(find_agy_transcript_file(&home, id()), None);
}

#[test]
fn transcript_shows_user_requests_and_replies_with_turn_errors() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    write(
        &path,
        &[
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T01:56:36Z","content":"<USER_REQUEST>\nFix the test\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: x.\n</ADDITIONAL_METADATA>"}),
            json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T01:56:37Z","thinking":"secret plan","tool_calls":[{"name":"run_command","args":{}}]}),
            json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-23T01:56:38Z","content":"tool output"}),
            json!({"step_index":3,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-11-23T01:56:38Z","content":"The following is a <SYSTEM_MESSAGE>"}),
            json!({"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-23T01:56:39Z","content":"Done.","thinking":"t"}),
            json!({"step_index":5,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-23T01:57:00Z","content":"<USER_SETTINGS_CHANGE>model</USER_SETTINGS_CHANGE>\nAgain"}),
            json!({"step_index":6,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-11-23T01:57:01Z","error":"API error (attempt 1): request failed"}),
        ],
    );
    let mut text = fs::read_to_string(&path).unwrap();
    // A partially written last line is skipped.
    text.push_str("{\"step_index\":7,");
    fs::write(&path, text).unwrap();
    let file = find_agy_transcript_file(&home, id()).unwrap();
    let transcript = read_agy_transcript(&file).unwrap();
    let messages = &transcript.history.messages;
    assert_eq!(
        messages
            .iter()
            .map(|m| (m.id.as_str(), m.role, m.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("agy-0", ConversationRole::User, "Fix the test"),
            ("agy-4", ConversationRole::Assistant, "Done."),
            ("agy-5", ConversationRole::User, "Again"),
        ]
    );
    assert_eq!(transcript.preview, "Again");
    assert_eq!(transcript.latest_message_id.as_deref(), Some("agy-5"));
    assert_eq!(
        transcript.created_at.as_deref(),
        Some("2026-11-23T01:56:36Z")
    );
    assert_eq!(
        transcript.updated_at.as_deref(),
        Some("2026-11-23T01:57:01Z")
    );
    assert_eq!(
        transcript.error_detail.as_deref(),
        Some("API error (attempt 1): request failed")
    );
    let diagnostic = &transcript.history.diagnostics[0];
    assert_eq!(diagnostic.after_message_id.as_deref(), Some("agy-5"));
    assert!(!format!("{transcript:?}").contains("secret plan"));
    assert!(!format!("{transcript:?}").contains("tool output"));
}

#[test]
fn a_new_user_input_clears_the_previous_turn_error() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    write(
        &path,
        &[
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"one"}),
            json!({"step_index":1,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","error":"boom"}),
            json!({"step_index":2,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"two"}),
            json!({"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"ok"}),
        ],
    );
    let transcript = read_agy_transcript(&find_agy_transcript_file(&home, id()).unwrap()).unwrap();
    assert_eq!(transcript.error_detail, None);
    assert_eq!(transcript.history.diagnostics.len(), 1);
}

#[test]
fn unreadable_or_oversize_transcripts_fail_closed() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    write(&path, &[]);
    fs::write(&path, "not json\nalso not json\n").unwrap();
    let file = find_agy_transcript_file(&home, id()).unwrap();
    assert_eq!(read_agy_transcript(&file), Err(AgyError::Unreadable));
    fs::write(&path, "").unwrap();
    assert!(
        read_agy_transcript(&file)
            .unwrap()
            .history
            .messages
            .is_empty()
    );
    let handle = fs::OpenOptions::new().write(true).open(&path).unwrap();
    handle.set_len(MAX_TRANSCRIPT_BYTES + 1).unwrap();
    assert_eq!(read_agy_transcript(&file), Err(AgyError::TooLarge));
}

#[test]
fn history_pages_walk_back_by_message_id() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    let steps = (0..5)
        .map(|index| {
            if index % 2 == 0 {
                json!({"step_index":index,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":format!("q{index}")})
            } else {
                json!({"step_index":index,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":format!("a{index}")})
            }
        })
        .collect::<Vec<_>>();
    write(&path, &steps);
    let file = find_agy_transcript_file(&home, id()).unwrap();
    let first = read_agy_history_page(&file, None, 2).unwrap();
    assert_eq!(first.history.messages.len(), 2);
    assert_eq!(first.next_cursor.as_deref(), Some("agy-3"));
    let second = read_agy_history_page(&file, Some("agy-3"), 2).unwrap();
    assert_eq!(
        second
            .history
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        vec!["agy-1", "agy-2"]
    );
    assert!(matches!(
        read_agy_history_page(&file, Some("agy-9"), 2),
        Err(crate::HistoryPageError::StaleCursor)
    ));
}

#[test]
fn hooks_directory_must_sort_after_the_launch_directory() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let work = base.join("work");
    fs::create_dir_all(&work).unwrap();
    assert!(agy_hooks_directory_sorts_after(
        &base.join("zzhooks"),
        &work
    ));
    assert!(!agy_hooks_directory_sorts_after(&base.join("hooks"), &work));
    // Byte order: upper case sorts before lower case.
    assert!(!agy_hooks_directory_sorts_after(
        &base.join("Zhooks"),
        &work
    ));
    // Inside the launch directory it would sort later but join the project itself (ADR0575:
    // allowed on Windows, where real agy keeps the launch directory).
    assert_eq!(
        agy_hooks_directory_sorts_after(&work.join("x"), &work),
        vibe_platform::agy_hooks_may_nest()
    );
    assert!(!agy_hooks_directory_sorts_after(Path::new("zz"), &work));
}

#[cfg(unix)]
#[test]
fn every_spelling_of_the_launch_directory_is_compared() {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    let real = base.join("a-real");
    fs::create_dir_all(&real).unwrap();
    let link = base.join("z-link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // Sorts after the canonical path but not after the spelling agy may use.
    assert!(!agy_hooks_directory_sorts_after(
        &base.join("m-hooks"),
        &link
    ));
    assert!(agy_hooks_directory_sorts_after(
        &base.join("zz-hooks"),
        &link
    ));
}

#[test]
fn launch_hooks_register_one_named_hook_for_three_events_and_write_privately() {
    let document = agy_launch_hooks("exec '/h' agy-hook event").unwrap();
    let hook = &document[AGY_HOOK_NAME];
    for event in AGY_HOOK_EVENTS {
        assert_eq!(hook[event][0]["command"], "exec '/h' agy-hook event");
        assert_eq!(
            hook[event][0]["timeout"],
            if event == "Stop" { 45 } else { 5 }
        );
    }
    // ADR0410: `ask_question` only, with the question flag, so other tools are untouched.
    for event in AGY_QUESTION_EVENTS {
        assert_eq!(hook[event][0]["matcher"], "^ask_question$");
        assert_eq!(
            hook[event][0]["hooks"][0]["command"],
            "exec '/h' agy-hook event --question"
        );
    }
    assert_eq!(hook.as_object().unwrap().len(), 5);
    assert!(agy_launch_hooks("bad\ncommand").is_err());
    assert!(agy_launch_hooks(" ").is_err());

    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join(AGY_HOOKS_DIRECTORY);
    write_agy_launch_hooks(&directory, &document).unwrap();
    let path = directory.join(".agents").join("hooks.json");
    let written: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(written, document);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    // Unchanged content is not rewritten.
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    write_agy_launch_hooks(&directory, &document).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    assert_eq!(fs::read_dir(directory.join(".agents")).unwrap().count(), 1);
    assert_eq!(agy_endpoint_hex("ab/"), "61622f");
}

#[test]
fn each_service_instance_gets_its_own_private_hook_directory() {
    // ADR0425: the last component stays the shared name the CLI and Service recognise.
    let root = tempfile::tempdir().unwrap();
    let first = agy_instance_hooks_directory(root.path(), Path::new("/state/one"));
    let second = agy_instance_hooks_directory(root.path(), Path::new("/state/two"));
    assert_ne!(first, second);
    for directory in [&first, &second] {
        assert_eq!(directory.file_name().unwrap(), AGY_HOOKS_DIRECTORY);
        let parent = directory.parent().unwrap();
        assert_eq!(parent.parent().unwrap(), root.path());
        assert!(
            parent
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("vibe-keeper-")
        );
    }
    let document = agy_launch_hooks("exec '/h'").unwrap();
    write_agy_launch_hooks(&first, &document).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(first.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    assert!(!second.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_hooks_directory_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("target");
    fs::create_dir_all(&target).unwrap();
    let directory = root.path().join(AGY_HOOKS_DIRECTORY);
    std::os::unix::fs::symlink(&target, &directory).unwrap();
    let document = agy_launch_hooks("exec '/h'").unwrap();
    assert_eq!(
        write_agy_launch_hooks(&directory, &document),
        Err(AgyError::WriteHooks)
    );
}

#[test]
fn plugin_source_is_classified_by_marker_and_current_hooks() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join(".gemini").join("antigravity-cli");
    fs::create_dir_all(&home).unwrap();
    let installed = agy_installed_plugin_path(&home).unwrap();
    assert_eq!(
        installed,
        root.path().join(".gemini/config/plugins/vibe-keeper")
    );
    let command = "exec '/h' 'agy-hook' 'event' '--role' 'global'";
    assert_eq!(
        agy_plugin_state(&installed, command),
        Ok(AgyPluginState::Missing)
    );
    // What `agy plugin install` leaves behind is a copy of the source directory.
    write_agy_plugin_source(&installed, command).unwrap();
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(installed.join("plugin.json")).unwrap()).unwrap();
    assert_eq!(manifest["name"], AGY_PLUGIN_NAME);
    assert_eq!(
        agy_plugin_state(&installed, command),
        Ok(AgyPluginState::Current)
    );
    assert_eq!(
        agy_plugin_state(
            &installed,
            "exec '/other' 'agy-hook' 'event' '--role' 'global'"
        ),
        Ok(AgyPluginState::Outdated)
    );
    fs::write(
        installed.join("plugin.json"),
        r#"{"name":"vibe-keeper","description":"someone else's"}"#,
    )
    .unwrap();
    assert_eq!(
        agy_plugin_state(&installed, command),
        Ok(AgyPluginState::Foreign)
    );
    fs::remove_file(installed.join("plugin.json")).unwrap();
    assert_eq!(
        agy_plugin_state(&installed, command),
        Ok(AgyPluginState::Foreign)
    );
}

#[test]
fn continuation_record_needs_a_complete_transcript_and_fingerprints_its_bytes() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    write(
        &path,
        &[
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","content":"a"}),
        ],
    );
    let first = agy_continuation_fingerprint(&home, id()).unwrap();
    assert_eq!(
        agy_continuation_fingerprint(&home, id()),
        Some(first.clone())
    );
    let mut text = fs::read_to_string(&path).unwrap();
    text.push_str("{\"step_index\":1");
    fs::write(&path, &text).unwrap();
    // A partially written step is never a stable boundary.
    assert_eq!(agy_continuation_record(&path), Err(AgyError::Unreadable));
    assert_eq!(agy_continuation_fingerprint(&home, id()), None);
    text.push_str("}\n");
    fs::write(&path, &text).unwrap();
    assert_ne!(agy_continuation_fingerprint(&home, id()).unwrap(), first);
    assert_eq!(agy_continuation_fingerprint(&home, Uuid::new_v4()), None);
}

#[cfg(unix)]
#[test]
fn version_is_the_first_dotted_line_of_the_cli() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let agy = root.path().join("agy");
    fs::write(&agy, "#!/bin/sh\n[ \"$1\" = --version ] && echo 1.5.14\n").unwrap();
    fs::set_permissions(&agy, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(agy_version(&agy).as_deref(), Ok("1.5.14"));
    fs::write(&agy, "#!/bin/sh\necho nope\n").unwrap();
    assert_eq!(agy_version(&agy), Err(AgyError::Unreadable));
}

fn preview(
    config: &str,
    simple: Option<vibe_protocol::SimpleModelConfig>,
) -> Result<vibe_protocol::ModelConfigContent, crate::ModelConfigError> {
    crate::preview_model_config(&vibe_protocol::ModelConfigPreviewRequest {
        tool: vibe_protocol::ToolKind::Antigravity,
        config: config.to_owned(),
        simple,
    })
}

#[test]
fn saved_configs_carry_gemini_settings_and_only_two_environment_variables() {
    let form = vibe_protocol::SimpleModelConfig {
        url: "https://gateway.example/v1".into(),
        api_key: "secret-key".into(),
        model: "gemini-4-carbon-high".into(),
    };
    let saved = preview("", Some(form.clone())).unwrap();
    let doc: Value = serde_json::from_str(&saved.config).unwrap();
    assert_eq!(
        doc["settings"],
        json!({"modelProvider": "gemini", "model": "gemini-4-carbon-high"})
    );
    assert_eq!(doc["env"]["GEMINI_API_KEY"], "secret-key");
    assert_eq!(
        doc["env"]["GOOGLE_GEMINI_BASE_URL"],
        "https://gateway.example/v1"
    );
    assert_eq!(saved.simple.as_ref().unwrap().model, form.model);
    assert_eq!(
        crate::model_config_model(vibe_protocol::ToolKind::Antigravity, &saved.config).as_deref(),
        Some("gemini-4-carbon-high")
    );
    assert_eq!(
        crate::model_config_endpoint(vibe_protocol::ToolKind::Antigravity, &saved.config)
            .as_deref(),
        Some("https://gateway.example/v1")
    );
    let (settings, env) = agy_model_config_launch(&saved.config).unwrap();
    assert_eq!(settings["modelProvider"], "gemini");
    assert!(env.contains(&("GEMINI_API_KEY".to_owned(), "secret-key".to_owned())));
    // A blank model uses agy's default model.
    let blank = preview(
        &saved.config,
        Some(vibe_protocol::SimpleModelConfig {
            model: String::new(),
            ..form.clone()
        }),
    )
    .unwrap();
    assert!(!blank.config.contains("\"model\""));
    // Advanced settings keys stay but leave the simple form.
    let advanced = r#"{"settings":{"modelProvider":"gemini","toolPermission":"ask"},"env":{"GEMINI_API_KEY":"k"}}"#;
    assert!(preview(advanced, None).unwrap().simple.is_none());
    assert_eq!(
        preview(advanced, Some(form.clone())).unwrap_err(),
        crate::ModelConfigError::AdvancedRequired
    );
    for bad in [
        r#"{"env":{"HOME":"/x"}}"#,
        r#"{"env":{"GEMINI_API_KEY":"k"}}"#,
        r#"{"settings":{"hooks":{}}}"#,
        r#"{"settings":{"modelProvider":"gemini"},"env":{"GOOGLE_GEMINI_BASE_URL":"ftp://x"}}"#,
        r#"{"other":1}"#,
        "[]",
    ] {
        assert!(preview(bad, None).is_err(), "{bad}");
    }
    // A launch needs a key.
    assert!(agy_model_config_launch(r#"{"settings":{"modelProvider":"gemini"}}"#).is_err());
    assert!(
        preview(
            "",
            Some(vibe_protocol::SimpleModelConfig {
                api_key: String::new(),
                ..form
            })
        )
        .is_err()
    );
}

#[test]
fn titles_come_read_only_from_the_summary_database_and_missing_means_none() {
    let (_root, home) = home();
    assert_eq!(agy_conversation_title(&home, id()), None);
    let path = home.join("conversation_summaries.db");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id text, title text NOT NULL DEFAULT '');",
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversation_summaries VALUES (?1, ?2)",
            [ID, "  Fix the parser\u{7}  "],
        )
        .unwrap();
        db.execute(
            "INSERT INTO conversation_summaries VALUES (?1, '')",
            ["00000000-0000-4000-8000-000000000001"],
        )
        .unwrap();
    }
    let before = fs::read(&path).unwrap();
    assert_eq!(
        agy_conversation_title(&home, id()).as_deref(),
        Some("Fix the parser")
    );
    // An empty title or an unknown conversation is no title.
    assert_eq!(
        agy_conversation_title(
            &home,
            Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap()
        ),
        None
    );
    assert_eq!(agy_conversation_title(&home, Uuid::new_v4()), None);
    assert_eq!(fs::read(&path).unwrap(), before, "read-only");
    // A different schema degrades to no title.
    fs::remove_file(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE other (x);")
        .unwrap();
    assert_eq!(agy_conversation_title(&home, id()), None);
}

#[cfg(unix)]
#[test]
fn a_linked_summary_database_is_not_read() {
    let (root, home) = home();
    let elsewhere = root.path().join("other.db");
    rusqlite::Connection::open(&elsewhere)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE conversation_summaries (conversation_id text, title text); INSERT INTO conversation_summaries VALUES ('{ID}', 'x');"
        ))
        .unwrap();
    std::os::unix::fs::symlink(&elsewhere, home.join("conversation_summaries.db")).unwrap();
    assert_eq!(agy_conversation_title(&home, id()), None);
}

mod questions {
    use super::*;
    use crate::{AgyChoice, NativeInteraction};
    use vibe_protocol::{HostToolInput as I, HostToolKey as K, InteractionAnswer, Locale};

    fn native(args: &Value) -> NativeInteraction {
        NativeInteraction::agy(Uuid::new_v4(), args, Locale::EnUs).unwrap()
    }

    fn respond(
        native: &NativeInteraction,
        answers: &[(&str, &[&str], Option<&str>)],
    ) -> vibe_protocol::InteractionRespondRequest {
        vibe_protocol::InteractionRespondRequest {
            operation_id: vibe_protocol::OperationId::new(),
            request_id: native.request.id,
            expected_revision: native.request.revision,
            decision_id: None,
            answers: answers
                .iter()
                .map(|(question, options, text)| InteractionAnswer {
                    question_id: (*question).into(),
                    option_ids: options.iter().map(|o| (*o).into()).collect(),
                    text: text.map(Into::into),
                })
                .collect(),
        }
    }

    fn plan(args: &Value, answers: &[(&str, &[&str], Option<&str>)]) -> AgyAnswerPlan {
        let native = native(args);
        let choices = native.agy_choices(&respond(&native, answers)).unwrap();
        agy_answer_plan(&native.request.questions, &choices).unwrap()
    }

    fn two() -> Value {
        json!({"questions": [
            {"question": "Colors?", "options": ["Red", "Green", "Blue"], "is_multi_select": true},
            {"question": "Size?", "options": ["Small", "Large"], "is_multi_select": false},
        ]})
    }

    #[test]
    fn only_the_verified_ask_question_shape_is_projected() {
        let projected = native(&two());
        let questions = &projected.request.questions;
        assert_eq!(questions.len(), 2);
        assert!(questions[0].multiple && !questions[1].multiple);
        assert!(questions.iter().all(|q| q.allow_text && !q.secret));
        assert_eq!(questions[1].options[1].label, "Large");
        for args in [
            json!({"questions": []}),
            // Native agy rejects fewer than two options before opening a dialog.
            json!({"questions": [{"question": "Q"}]}),
            json!({"questions": [{"question": "Q", "options": []}]}),
            json!({"questions": [{"question": "Q", "options": ["Only"]}]}),
            json!({"questions": [{"question": " "}]}),
            json!({"questions": [{"question": "Q", "options": ["two\nlines"]}]}),
            json!({"questions": [{"question": "Q", "options": [{"label": "x"}]}]}),
            json!({"questions": [{"question": "Q", "is_multi_select": "yes"}]}),
            // An unknown field could change the dialog layout the keys rely on.
            json!({"questions": [{"question": "Q", "allow_write_in": false}]}),
            json!({"questions": [{"question": "Q"}], "header": "x"}),
        ] {
            assert!(
                NativeInteraction::agy(Uuid::new_v4(), &args, Locale::EnUs).is_err(),
                "{args}"
            );
        }
    }

    #[test]
    fn answers_become_keys_for_an_untouched_dialog() {
        let keys = plan(&two(), &[("0", &["2", "0"], None), ("1", &["1"], None)]);
        assert_eq!(
            keys.inputs,
            [
                I::Key { key: K::Space },
                I::Key { key: K::Down },
                I::Key { key: K::Down },
                I::Key { key: K::Space },
                I::Key { key: K::Right },
                I::Key { key: K::Down },
                I::Enter,
            ]
        );
        assert_eq!(keys.expected, ["Red, Blue", "Large"]);
        let written = plan(
            &two(),
            &[("0", &["1"], None), ("1", &[], Some("  Medium, please "))],
        );
        assert_eq!(
            written.inputs[3..],
            [
                I::Key { key: K::Down },
                I::Key { key: K::Down },
                I::Enter,
                I::Paste {
                    text: "Medium, please".into()
                },
                I::Enter,
            ]
        );
        assert_eq!(written.expected, ["Green", "Medium, please"]);
    }

    #[test]
    fn answers_the_dialog_cannot_take_are_rejected() {
        let projected = native(&two());
        for answers in [
            vec![("0", &["0"][..], None)],
            vec![("0", &[][..], None), ("1", &["0"][..], None)],
            vec![("0", &["0"][..], None), ("1", &["0", "1"][..], None)],
            vec![("0", &["0"][..], Some("x")), ("1", &["0"][..], None)],
            vec![
                ("0", &["0"][..], Some("two\nlines")),
                ("1", &["0"][..], None),
            ],
            vec![("0", &["0", "0"][..], None), ("1", &["0"][..], None)],
            vec![("0", &["9"][..], None), ("1", &["0"][..], None)],
        ] {
            assert!(
                projected
                    .agy_choices(&respond(&projected, &answers))
                    .is_err()
            );
        }
        assert!(
            projected
                .answer(&respond(
                    &projected,
                    &[("0", &["0"], None), ("1", &["0"], None)]
                ))
                .is_err()
        );
        assert!(matches!(
            projected
                .agy_choices(&respond(
                    &projected,
                    &[("0", &[], Some("x")), ("1", &["0"], None)]
                ))
                .unwrap()[0],
            AgyChoice::Text(_)
        ));
    }

    #[test]
    fn write_in_limits_count_utf8_and_reject_controls_without_an_option() {
        let projected = native(&two());
        for text in ["two\nlines", "tab\there", "escape\u{1b}", " "] {
            assert!(
                projected
                    .agy_choices(&respond(
                        &projected,
                        &[("0", &[], Some(text)), ("1", &["0"], None)]
                    ))
                    .is_err()
            );
        }
        let exact = format!("{}a", "中".repeat(1365));
        assert!(
            projected
                .agy_choices(&respond(
                    &projected,
                    &[("0", &[], Some(&exact)), ("1", &["0"], None)]
                ))
                .is_ok()
        );
        let over = format!("{exact}b");
        assert!(
            projected
                .agy_choices(&respond(
                    &projected,
                    &[("0", &[], Some(&over)), ("1", &["0"], None)]
                ))
                .is_err()
        );
    }

    #[test]
    fn recorded_answers_are_read_from_the_step_of_the_question() {
        let (_root, home) = home();
        let path = transcript_path(&home);
        let file = agy_transcript_file(&home, id(), &path).unwrap();
        assert_eq!(read_agy_question_answers(&file, 2).unwrap(), None);
        let header =
            "Created At: 2026-11-23T03:00:52-08:00\nCompleted At: 2026-11-23T03:01:25-08:00\n";
        write(
            &path,
            &[
                json!({"step_index": 1, "type": "PLANNER_RESPONSE", "content": ""}),
                json!({"step_index": 2, "type": "GENERIC", "content": format!("{header}A1: Plan B: ship first\nA2: Red, Blue")}),
                json!({"step_index": 3, "type": "GENERIC", "content": format!("{header}A2: skipped one")}),
                json!({"step_index": 4, "type": "ERROR_MESSAGE", "content": "x"}),
                json!({"step_index": 6, "type": "GENERIC", "content": "A1: User Skipped"}),
            ],
        );
        assert_eq!(
            read_agy_question_answers(&file, 2).unwrap().unwrap(),
            ["Plan B: ship first", "Red, Blue"]
        );
        assert_eq!(
            read_agy_question_answers(&file, 3).unwrap().unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            read_agy_question_answers(&file, 4).unwrap().unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(read_agy_question_answers(&file, 5).unwrap(), None);
        assert_eq!(
            read_agy_question_answers(&file, 6).unwrap(),
            Some(Vec::new())
        );
    }

    #[test]
    fn agy_exports_visible_text_and_reference_tools_into_claude_codex_and_pi_snapshots() {
        use vibe_protocol::{ContinuationFailure as F, ToolKind as T};
        let raw = [
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"<USER_REQUEST>fix parser</USER_REQUEST>\n<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>"}),
            json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-24T01:00:01Z","thinking":"private chain","tool_calls":[{"name":"read_file","args":{"path":"a.rs"}}]}),
            json!({"step_index":2,"source":"MODEL","type":"GENERIC","status":"DONE","created_at":"2026-11-24T01:00:02Z","content":"fn main() {}"}),
            json!({"step_index":3,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-11-24T01:00:03Z","error":"transient"}),
            json!({"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-11-24T01:00:04Z","content":"Fixed it.","thinking":"hidden"}),
        ]
        .iter()
        .map(|row| row.to_string() + "\n")
        .collect::<String>();
        let source = id();
        let target = Uuid::new_v4();
        let dir = Path::new("/work/project");

        // Claude snapshot + evidence
        let claude = agy_claude_snapshot(raw.as_bytes(), source, dir, "2.1.0").unwrap();
        let claude_text = String::from_utf8(claude.clone()).unwrap();
        assert!(claude_text.contains("fix parser"));
        assert!(claude_text.contains("Historical agy tool call (reference only): read_file"));
        assert!(claude_text.contains("Historical agy tool result (reference only):"));
        assert!(claude_text.contains("Fixed it."));
        assert!(claude_text.contains("\"sourceTool\":\"antigravity\""));
        assert!(!claude_text.contains("private chain"));
        assert!(!claude_text.contains("transient"));
        let fork = claude_text.replace(&source.to_string(), &target.to_string());
        assert!(agy_claude_import_evidence(
            source,
            target,
            &claude,
            fork.as_bytes()
        ));
        assert!(!agy_claude_import_evidence(
            source, source, &claude, &claude
        ));

        // Codex snapshot
        let codex = agy_codex_snapshot(raw.as_bytes(), source, dir).unwrap();
        let codex_text = String::from_utf8(codex).unwrap();
        assert!(codex_text.contains("\"sourceTool\":\"antigravity\""));
        assert!(codex_text.contains("fix parser"));
        assert!(codex_text.contains("Fixed it."));

        // pi snapshot
        let plan = Uuid::new_v4();
        let pi = agy_pi_snapshot(raw.as_bytes(), source, dir, plan).unwrap();
        let pi_text = String::from_utf8(pi).unwrap();
        assert!(pi_text.contains(&plan.to_string()));
        assert!(pi_text.contains("imported-antigravity-context"));
        assert!(pi_text.contains("fix parser"));
        assert!(pi_text.contains("Fixed it."));
        assert!(!pi_text.contains("private chain"));

        // agy -> agy native fork remains unavailable even with a complete record.
        assert_eq!(
            crate::native_continuation_capability(
                T::Antigravity,
                T::Antigravity,
                Some("1.5.15"),
                true,
                true
            ),
            Some(F::NativeContinuationUnavailable)
        );
    }

    #[test]
    fn agy_import_keeps_settled_tools_and_media_references_and_drops_rewound_steps() {
        use vibe_protocol::ContinuationFailure as F;
        let step = |index: u64, kind: &str, status: &str, content: &str| {
            let source = if kind == "USER_INPUT" {
                "USER_EXPLICIT"
            } else {
                "MODEL"
            };
            json!({"step_index":index,"source":source,"type":kind,"status":status,"created_at":"2026-11-24T01:00:00Z","content":content})
        };
        let media = |mut row: Value, uri: &str| {
            row["media"] = json!([{"mime_type":"image/jpeg","uri":uri}]);
            row
        };
        let convert = |rows: &[Value]| {
            let raw: String = rows.iter().map(|row| row.to_string() + "\n").collect();
            agy_codex_snapshot(raw.as_bytes(), id(), Path::new("/work"))
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        let local_image = format!("{}/tmp/in.jpg", if cfg!(windows) { "C:" } else { "" });
        let reference = format!("(reference only, not imported): image/jpeg {local_image}");
        let text = convert(&[
            media(step(0, "USER_INPUT", "DONE", "look"), &local_image),
            step(1, "GENERIC", "RUNNING", "background task"),
            step(2, "GENERIC", "ERROR", "tool failed"),
            step(3, "GENERIC", "CANCELED", "tool stopped"),
            step(4, "GENERIC", "INVALID", "bad call"),
            media(step(5, "GENERIC", "DONE", ""), "file:///tmp/out.jpg"),
            step(6, "PLANNER_RESPONSE", "ERROR", "partial reply"),
            step(7, "USER_INPUT", "DONE", "abandoned question"),
            step(8, "PLANNER_RESPONSE", "DONE", "abandoned answer"),
            step(7, "USER_INPUT", "DONE", "first resend"),
            step(7, "USER_INPUT", "DONE", "final question"),
            step(8, "PLANNER_RESPONSE", "DONE", "final answer"),
        ])
        .unwrap();
        let mut at = 0;
        for expected in [
            "look",
            reference.as_str(),
            "(reference only, RUNNING):",
            "background task",
            "(reference only, ERROR):",
            "(reference only, CANCELED):",
            "(reference only, INVALID):",
            "image/jpeg file:///tmp/out.jpg",
            "partial reply",
            "final question",
            "final answer",
        ] {
            at += text[at..]
                .find(expected)
                .unwrap_or_else(|| panic!("{expected}"));
        }
        assert!(!text.contains("abandoned") && !text.contains("first resend"));

        for uri in [
            "https://example.com/a.jpg",
            "data:image/jpeg;base64,AA",
            "a.jpg",
            "",
        ] {
            assert_eq!(
                convert(&[media(step(0, "USER_INPUT", "DONE", "look"), uri)]),
                Err(F::HistoryAttachmentsUnsupported)
            );
        }
        // A reply still being written, or an unknown status, is not a stable history.
        for (kind, status) in [("PLANNER_RESPONSE", "RUNNING"), ("GENERIC", "PENDING")] {
            assert_eq!(
                convert(&[
                    step(0, "USER_INPUT", "DONE", "hi"),
                    step(1, kind, status, "x")
                ]),
                Err(F::HistoryIncomplete)
            );
        }
    }

    #[test]
    fn agy_import_rejects_incomplete_attachments_compacted_and_unknown_steps() {
        use vibe_protocol::ContinuationFailure as F;
        let dir = Path::new("/work");
        let check = |rows: &[Value]| {
            agy_claude_snapshot(
                rows.iter()
                    .map(|r| r.to_string() + "\n")
                    .collect::<String>()
                    .as_bytes(),
                id(),
                dir,
                "2.1.0",
            )
        };
        // Non-DONE status -> HistoryIncomplete
        assert_eq!(
            check(&[
                json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"RUNNING","created_at":"2026-11-24T01:00:00Z","content":"hi"})
            ]),
            Err(F::HistoryIncomplete)
        );
        // Attachment / image -> HistoryAttachmentsUnsupported
        assert_eq!(
            check(&[
                json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"hi","images":[{"mime":"image/png"}]})
            ]),
            Err(F::HistoryAttachmentsUnsupported)
        );
        // Compaction step -> HistoryCompacted
        assert_eq!(
            check(&[
                json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"hi"}),
                json!({"step_index":1,"source":"SYSTEM","type":"CONTEXT_COMPACTION","status":"DONE","created_at":"2026-11-24T01:00:01Z","content":"summary"}),
            ]),
            Err(F::HistoryCompacted)
        );
        // Unknown step type -> HistoryIncomplete
        assert_eq!(
            check(&[
                json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-11-24T01:00:00Z","content":"hi"}),
                json!({"step_index":1,"source":"MODEL","type":"MYSTERY_FUTURE_STEP","status":"DONE","created_at":"2026-11-24T01:00:01Z","content":"x"}),
            ]),
            Err(F::HistoryIncomplete)
        );
    }
}

#[test]
fn agy_conversation_metadata_reads_the_last_modification_as_unix_milliseconds() {
    let (_root, home) = home();
    let conn = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id text PRIMARY KEY,
            title text NOT NULL DEFAULT '',
            last_modified_time datetime NOT NULL,
            workspace_uris text NOT NULL DEFAULT '[]',
            status text NOT NULL DEFAULT '',
            not_fully_idle numeric NOT NULL DEFAULT false,
            killed numeric NOT NULL DEFAULT false,
            parent_conversation_id text NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    let (stamped, broken) = (id(), Uuid::new_v4());
    for (row, modified) in [
        (stamped, "2026-11-26 13:46:01.299214+00:00"),
        (broken, "not a time"),
    ] {
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, last_modified_time, status) \
             VALUES (?1, ?2, 'CASCADE_RUN_STATUS_IDLE')",
            rusqlite::params![row.hyphenated().to_string(), modified],
        )
        .unwrap();
    }
    drop(conn);
    let meta = agy_conversation_metadata(&home, stamped).unwrap();
    assert_eq!(meta.status.as_deref(), Some("CASCADE_RUN_STATUS_IDLE"));
    // 2026-11-26T13:46:01.299Z
    assert_eq!(meta.last_modified_ms, Some(1_795_700_761_299));
    assert_eq!(
        agy_conversation_metadata(&home, broken)
            .unwrap()
            .last_modified_ms,
        None
    );
}

#[test]
fn agy_conversation_metadata_reads_workspace_status_and_filters_hook_dir() {
    let (_root, home) = home();
    let drive = if cfg!(windows) { "C:" } else { "" };
    let slash = if cfg!(windows) { "/" } else { "" };
    let db_path = home.join("conversation_summaries.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id text PRIMARY KEY,
            title text NOT NULL DEFAULT '',
            workspace_uris text NOT NULL DEFAULT '[]',
            status text NOT NULL DEFAULT '',
            not_fully_idle integer NOT NULL DEFAULT 0,
            killed integer NOT NULL DEFAULT 0,
            parent_conversation_id text NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
    let main_id = id();
    let sub_id = Uuid::new_v4();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            main_id.hyphenated().to_string(),
            "Fix Session Loading",
            format!(
                r#"["file://{slash}{drive}/tmp/vibe-keeper-agy-hooks","file://{slash}{drive}/Users/test/my%20app"]"#
            ),
            "CASCADE_RUN_STATUS_RUNNING",
            1,
            0,
            ""
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            sub_id.hyphenated().to_string(),
            "Subagent",
            format!(r#"["file://{slash}{drive}/Users/test/my%20app"]"#),
            "CASCADE_RUN_STATUS_IDLE",
            0,
            0,
            main_id.hyphenated().to_string()
        ],
    )
    .unwrap();
    drop(conn);

    let meta = agy_conversation_metadata(&home, main_id).unwrap();
    assert_eq!(meta.title.as_deref(), Some("Fix Session Loading"));
    assert_eq!(
        meta.working_directory,
        Some(PathBuf::from(format!("{drive}/Users/test/my app")))
    );
    assert_eq!(meta.status.as_deref(), Some("CASCADE_RUN_STATUS_RUNNING"));
    assert!(meta.not_fully_idle);
    assert!(meta.parent_conversation_id.is_none());
    // ADR0422: a table without `last_modified_time` still reads, with no modification time.
    assert_eq!(meta.last_modified_ms, None);

    let sub = agy_conversation_metadata(&home, sub_id).unwrap();
    assert_eq!(
        sub.parent_conversation_id.as_deref(),
        Some(main_id.hyphenated().to_string().as_str())
    );
}

#[test]
fn agy_conversation_metadata_falls_back_to_raw_summary_status_when_text_status_is_empty() {
    struct Case(&'static str, Option<Vec<u8>>, Option<&'static str>);
    let (_root, home) = home();
    let conn = rusqlite::Connection::open(home.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id text PRIMARY KEY, title text NOT NULL DEFAULT '',
            workspace_uris text NOT NULL DEFAULT '[]', status text NOT NULL DEFAULT '',
            not_fully_idle integer NOT NULL DEFAULT 0, killed integer NOT NULL DEFAULT 0,
            parent_conversation_id text NOT NULL DEFAULT '', raw_summary blob);",
    )
    .unwrap();
    let blob = |status_bytes: &[u8]| {
        [
            &[0x0a, 5][..],
            b"Title",
            &[0x10, 0xbe, 0x05],
            status_bytes,
            &[0xb0, 0x01, 0x04],
        ]
        .concat()
    };
    let cases = [
        Case(
            "",
            Some(blob(&[0x28, 0x01])),
            Some("CASCADE_RUN_STATUS_IDLE"),
        ),
        Case(
            "",
            Some(blob(&[0x28, 0x02])),
            Some("CASCADE_RUN_STATUS_RUNNING"),
        ),
        Case(
            "CASCADE_RUN_STATUS_RUNNING",
            Some(blob(&[0x28, 0x01])),
            Some("CASCADE_RUN_STATUS_RUNNING"),
        ),
        Case(
            "",
            Some(blob(&[0x28, 0x02, 0x28, 0x01])),
            Some("CASCADE_RUN_STATUS_IDLE"),
        ),
        Case("", Some(blob(&[0x28, 0x00])), None),
        Case("", Some(blob(&[0x28, 0x03])), None),
        Case("", None, None),
        Case("", Some(vec![0x0a, 0x20, b'a', b'b']), None),
        Case("", Some(blob(&[0x2a, 0x01, 0x01])), None),
    ];
    let mut expected = Vec::new();
    for Case(text_status, raw, want) in cases {
        let row_id = Uuid::new_v4();
        conn.execute(
            "INSERT INTO conversation_summaries \
             (conversation_id, title, workspace_uris, status, raw_summary) \
             VALUES (?1, 'Demo app', '[\"file:///Users/test/demo-app\"]', ?2, ?3)",
            rusqlite::params![row_id.hyphenated().to_string(), text_status, raw.as_deref()],
        )
        .unwrap();
        expected.push((row_id, want));
    }
    drop(conn);
    for (row_id, want) in expected {
        assert_eq!(
            agy_conversation_metadata(&home, row_id)
                .unwrap()
                .status
                .as_deref(),
            want
        );
    }
}

#[test]
fn agy_transcript_cache_reuses_unchanged_file_and_invalidates_on_change() {
    let (_root, home) = home();
    let path = transcript_path(&home);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        format!(
            "{}\n",
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-11-25T01:00:00Z","content":"<USER_REQUEST>first</USER_REQUEST>"})
        ),
    )
    .unwrap();
    let file = find_agy_transcript_file(&home, id()).unwrap();
    let mut cache = AgyTranscriptCache::default();
    let first = read_agy_transcript_cached(&file, &mut cache).unwrap();
    assert_eq!(first.preview, "first");
    let second = read_agy_transcript_cached(&file, &mut cache).unwrap();
    assert_eq!(second, first);

    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-11-25T01:00:00Z","content":"<USER_REQUEST>first</USER_REQUEST>"}),
            json!({"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-11-25T01:01:00Z","content":"<USER_REQUEST>second updated</USER_REQUEST>"})
        ),
    )
    .unwrap();
    let updated = read_agy_transcript_cached(&file, &mut cache).unwrap();
    assert_eq!(updated.preview, "second updated");
}

/// ADR0488: only an exact (canonical) entry of `trustedWorkspaces` counts as trusted.
#[test]
fn workspace_trust_requires_an_exact_trusted_entry() {
    let (_root, home) = home();
    let work = home.parent().unwrap().join("work");
    let nested = work.join("nested");
    fs::create_dir_all(&nested).unwrap();
    assert!(!agy_workspace_trusted(&home, &work));
    fs::write(home.join("settings.json"), "not json").unwrap();
    assert!(!agy_workspace_trusted(&home, &work));
    fs::write(
        home.join("settings.json"),
        json!({"trustedWorkspaces": [work.to_string_lossy()]}).to_string(),
    )
    .unwrap();
    assert!(agy_workspace_trusted(&home, &work));
    // A trusted parent does not prove a child directory skips the trust prompt.
    assert!(!agy_workspace_trusted(&home, &nested));
    assert!(!agy_workspace_trusted(&home, &home.join("missing")));
    // A non-canonical spelling of the same directory still matches.
    fs::write(
        home.join("settings.json"),
        json!({"trustedWorkspaces": [nested.join("..").to_string_lossy()]}).to_string(),
    )
    .unwrap();
    assert!(agy_workspace_trusted(&home, &work));
}
