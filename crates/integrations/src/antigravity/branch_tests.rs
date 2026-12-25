use super::*;
use std::fs;

struct Home {
    directory: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir_all(directory.path().join("conversations")).unwrap();
        Self { directory }
    }

    fn path(&self) -> &Path {
        self.directory.path()
    }

    fn transcript(&self, id: Uuid, steps: &[(u64, &str, &str, &str)]) {
        let path = expected_transcript(self.path(), id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let lines: Vec<String> = steps
            .iter()
            .map(|(index, kind, at, text)| {
                json!({"step_index":index,"type":kind,"source":"USER_EXPLICIT","created_at":at,"content":text})
                    .to_string()
            })
            .collect();
        fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    /// The database of a conversation with `(source, last step)` references, oldest first.
    fn database(&self, id: Uuid, references: &[(Uuid, u8)]) {
        let path = self.path().join(format!("conversations/{id}.db"));
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode=wal; CREATE TABLE parent_references (idx integer, data blob, PRIMARY KEY (idx))",
            )
            .unwrap();
        for (index, (source, last)) in references.iter().enumerate() {
            let mut data = vec![0x0a, 36];
            data.extend(Uuid::new_v4().to_string().bytes());
            data.extend([0x10, *last, 0x18, 4, 0x32, 36]);
            data.extend(source.to_string().bytes());
            connection
                .execute(
                    "INSERT INTO parent_references VALUES (?1, ?2)",
                    rusqlite::params![i64::try_from(index).unwrap(), data],
                )
                .unwrap();
        }
    }

    fn texts(&self, id: Uuid) -> Vec<String> {
        let file = find_agy_history_file(self.path(), id).unwrap();
        super::super::read_agy_transcript(&file)
            .unwrap()
            .history
            .messages
            .into_iter()
            .map(|message| message.text)
            .collect()
    }
}

const SOURCE: [(u64, &str, &str, &str); 8] = [
    (0, "USER_INPUT", "2026-12-24T01:00:00Z", "one"),
    (1, "PLANNER_RESPONSE", "2026-12-24T01:00:01Z", "checking"),
    (2, "GENERIC", "2026-12-24T01:00:02Z", "tool"),
    (3, "PLANNER_RESPONSE", "2026-12-24T01:00:03Z", "answer one"),
    (4, "USER_INPUT", "2026-12-24T01:01:00Z", "rewound"),
    (
        5,
        "PLANNER_RESPONSE",
        "2026-12-24T01:01:01Z",
        "rewound answer",
    ),
    (4, "USER_INPUT", "2026-12-24T01:02:00Z", "two"),
    (5, "PLANNER_RESPONSE", "2026-12-24T01:02:01Z", "answer two"),
];

#[test]
fn a_reply_maps_to_the_last_step_of_its_turn_and_rewound_steps_are_gone() {
    let home = Home::new();
    let id = Uuid::new_v4();
    home.transcript(id, &SOURCE);
    assert_eq!(
        home.texts(id),
        ["one", "checking", "answer one", "two", "answer two"]
    );
    let file = find_agy_history_file(home.path(), id).unwrap();
    let point = |id: &str, latest_turn| BranchPoint {
        id: id.into(),
        latest_turn,
    };
    assert_eq!(
        agy_branch_point(&file, "agy-1").unwrap(),
        point("step-3", false)
    );
    assert_eq!(
        agy_branch_point(&file, "agy-5").unwrap(),
        point("step-5", true)
    );
    for missing in ["agy-4", "agy-9", "5"] {
        assert_eq!(
            agy_branch_point(&file, missing).unwrap_err(),
            BranchError::ReplyMissing
        );
    }
}

#[test]
fn a_branch_shows_the_steps_of_its_source_before_and_after_its_first_message() {
    let home = Home::new();
    let [source, branch, nested] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    home.transcript(source, &SOURCE);
    assert!(find_agy_history_file(home.path(), branch).is_none());
    home.database(branch, &[(source, 3)]);
    assert_eq!(home.texts(branch), ["one", "checking", "answer one"]);
    assert!(
        !home
            .path()
            .join(format!("conversations/{branch}.db-wal"))
            .exists()
    );
    home.transcript(
        branch,
        &[
            (4, "USER_INPUT", "2026-12-24T01:03:00Z", "other"),
            (
                5,
                "PLANNER_RESPONSE",
                "2026-12-24T01:03:01Z",
                "other answer",
            ),
        ],
    );
    let expected = ["one", "checking", "answer one", "other", "other answer"];
    assert_eq!(home.texts(branch), expected);
    // A branch of the branch lists its whole lineage and may rewind itself.
    home.database(nested, &[(source, 3), (branch, 5), (nested, 3)]);
    assert_eq!(home.texts(nested), expected);
    // The source is rewritten afterwards; the branch keeps what it took.
    let mut rewritten = SOURCE.to_vec();
    rewritten.push((2, "USER_INPUT", "2026-12-24T02:00:00Z", "later"));
    home.transcript(source, &rewritten);
    assert_eq!(home.texts(branch), expected);
    // Moving the conversation to another tool also carries the inherited part.
    let path = expected_transcript(home.path(), branch).unwrap();
    let record = super::super::agy_continuation_record(&path).unwrap();
    assert_eq!(super::super::parse_steps(&record).len(), 6);
}

#[cfg(unix)]
#[test]
fn the_brancher_checks_the_capability_and_confirms_the_new_conversation() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let source = Uuid::new_v4();
    let point = BranchPoint {
        id: "step-3".into(),
        latest_turn: false,
    };
    let run = |capabilities: &str, answer: &str| {
        let executable = directory.path().join("agy");
        fs::write(
            &executable,
            format!(
                "#!/bin/sh\nread -r line\necho '{{\"id\":1,\"result\":{{\"agentCapabilities\":{{\"sessionCapabilities\":{capabilities}}}}}}}'\nread -r line\nprintf '%s' \"$line\" > request\necho '{{\"method\":\"session/update\"}}'\necho '{answer}'\nread -r line\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        AgyBrancher::connect(&executable, directory.path(), directory.path())
            .and_then(|mut agy| agy.branch(source, directory.path(), &point))
    };
    let created = Uuid::new_v4();
    let answer = |id: Uuid| format!(r#"{{"id":2,"result":{{"sessionId":"{id}"}}}}"#);
    assert_eq!(run(r#"{"fork":{}}"#, &answer(created)).unwrap(), created);
    let request: Value =
        serde_json::from_str(&fs::read_to_string(directory.path().join("request")).unwrap())
            .unwrap();
    assert_eq!(request["method"], "session/fork");
    assert_eq!(request["params"]["sessionId"], source.to_string());
    assert_eq!(
        request["params"]["_meta"]["jetbrains"]["air"]["fork"]["messageId"],
        "step-3"
    );
    assert_eq!(
        run("{}", &answer(created)).unwrap_err(),
        BranchError::Unavailable
    );
    assert_eq!(
        run(r#"{"fork":{}}"#, r#"{"id":2,"error":{"code":-32602}}"#).unwrap_err(),
        BranchError::Unavailable
    );
    // An answer that names the source proves nothing about a new conversation.
    assert_eq!(
        run(r#"{"fork":{}}"#, &answer(source)).unwrap_err(),
        BranchError::OutcomeUnknown
    );
}

/// `VK_AGY` executable, `VK_AGY_HOME` a prepared throwaway home, `VK_AGY_SOURCE` one conversation.
#[test]
#[ignore = "needs a real agy and a throwaway home"]
fn probe_real_branch() {
    let variable = |name: &str| std::env::var(name).unwrap();
    let home = PathBuf::from(variable("VK_AGY_HOME"));
    let source = variable("VK_AGY_SOURCE").parse().unwrap();
    let file = find_agy_history_file(&home, source).unwrap();
    let first = |id: Uuid| {
        let file = find_agy_history_file(&home, id).unwrap();
        let history = super::super::read_agy_transcript(&file).unwrap().history;
        history
            .messages
            .into_iter()
            .map(|message| (message.role, message.id, message.text))
            .collect::<Vec<_>>()
    };
    let all = first(source);
    let reply = all
        .iter()
        .find(|(role, ..)| *role == vibe_protocol::ConversationRole::Assistant)
        .unwrap();
    let point = agy_branch_point(&file, &reply.1).unwrap();
    let mut agy =
        AgyBrancher::connect(Path::new(&variable("VK_AGY")), &home, Path::new("/tmp")).unwrap();
    agy.call("authenticate", &json!({"methodId": "gemini-api-key"}))
        .unwrap();
    let new = agy.branch(source, Path::new("/tmp"), &point).unwrap();
    let kept = first(new);
    assert_eq!(kept[..], all[..kept.len()]);
    println!(
        "{point:?}: kept {} of {} messages, own transcript exists: {}",
        kept.len(),
        all.len(),
        super::super::find_agy_transcript_file(&home, new).is_some()
    );
}
