use super::*;
use serde_json::json;
use std::fs::FileTimes;

const DAY: u64 = 24 * 60 * 60 * 1000;
const NOW: u64 = 1_800_000_000_000;
// A path without a drive is not absolute on Windows, and such records are never listed.
#[cfg(windows)]
const APP: &str = "C:/work/app";
#[cfg(not(windows))]
const APP: &str = "/work/app";
#[cfg(windows)]
const SITE: &str = "C:/work/site";
#[cfg(not(windows))]
const SITE: &str = "/work/site";

fn id(number: u128) -> Uuid {
    Uuid::from_u128(number)
}

fn write(path: &Path, records: &[Value], at_ms: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = records.iter().fold(String::new(), |text, record| {
        text + &record.to_string() + "\n"
    });
    fs::write(path, text).unwrap();
    touch(path, at_ms);
}

fn touch(path: &Path, at_ms: u64) {
    File::options()
        .append(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_millis(at_ms)))
        .unwrap();
}

fn claude(home: &Path, number: u128, records: &[Value], at_ms: u64) -> PathBuf {
    let path = home.join(format!("projects/-work/{}.jsonl", id(number)));
    write(&path, records, at_ms);
    path
}

fn question(text: &str) -> Value {
    json!({"type":"user","cwd":APP,"entrypoint":"cli","message":{"role":"user","content":text}})
}

fn codex(home: &Path, name: &str, number: u128, source: &Value, text: Option<&str>, at_ms: u64) {
    let mut records =
        vec![json!({"type":"session_meta","payload":{"id":id(number),"cwd":APP,"source":source}})];
    records.extend(
        text.map(
            |text| json!({"type":"event_msg","payload":{"type":"user_message","message":text}}),
        ),
    );
    write(
        &home.join(format!(
            "sessions/2026/12/24/rollout-2026-12-24T00-00-00-{name}.jsonl"
        )),
        &records,
        at_ms,
    );
}

fn list(index: &mut PastSessionIndex, tool: ToolKind, home: &Path) -> Vec<PastSession> {
    index
        .page(
            &[(tool, home.to_path_buf())],
            &PastSessionQuery::default(),
            &HashSet::new(),
            NOW,
        )
        .sessions
}

fn titles(sessions: &[PastSession]) -> Vec<&str> {
    sessions.iter().map(|row| row.title.as_str()).collect()
}

#[test]
fn claude_lists_conversations_with_their_title_and_first_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    claude(
        home,
        1,
        &[
            json!({"type":"mode"}),
            question("<command-name>/clear</command-name>"),
            question("first\nquestion"),
            json!({"type":"user","cwd":"/elsewhere","message":{"role":"user","content":"later"}}),
        ],
        NOW - 1,
    );
    claude(
        home,
        2,
        &[
            question("asked"),
            json!({"type":"custom-title","customTitle":"mine"}),
            json!({"type":"ai-title","aiTitle":"generated"}),
        ],
        NOW - 2,
    );
    // Scripts, side chains and command-only records are not conversations.
    let mut script = question("script");
    script["entrypoint"] = json!("sdk-cli");
    claude(home, 3, &[script], NOW);
    let mut side = question("side");
    side["isSidechain"] = json!(true);
    claude(home, 4, &[side], NOW);
    claude(
        home,
        5,
        &[question("<command-name>/exit</command-name>")],
        NOW,
    );
    write(
        &home.join(format!(
            "projects/-work/{}/subagents/{}.jsonl",
            id(1),
            id(6)
        )),
        &[question("agent")],
        NOW,
    );
    let sessions = list(&mut PastSessionIndex::default(), ToolKind::Claude, home);
    assert_eq!(titles(&sessions), ["first question", "mine"]);
    assert_eq!(sessions[0].working_directory, Path::new(APP));
    assert_eq!(sessions[0].updated_at_ms, NOW - 1);
}

#[test]
fn codex_merges_continuations_and_skips_scripts_and_agents() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let cli = json!("cli");
    codex(home, &id(1).to_string(), 1, &cli, Some("opening"), NOW - 9);
    codex(
        home,
        &format!("{}_{}", id(1), id(11)),
        1,
        &cli,
        Some("continued"),
        NOW - 1,
    );
    codex(
        home,
        &id(2).to_string(),
        2,
        &json!("vscode"),
        Some("asked"),
        NOW - 5,
    );
    codex(
        home,
        &id(3).to_string(),
        3,
        &json!("exec"),
        Some("script"),
        NOW,
    );
    codex(
        home,
        &id(4).to_string(),
        4,
        &json!({"subagent":"review"}),
        Some("agent"),
        NOW,
    );
    codex(home, &id(5).to_string(), 5, &cli, None, NOW);
    codex(
        home,
        &id(6).to_string(),
        7,
        &cli,
        Some("other identity"),
        NOW,
    );
    fs::write(
        home.join("session_index.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"id":id(2),"thread_name":"old"}),
            json!({"id":id(2),"thread_name":"named"})
        ),
    )
    .unwrap();
    let mut index = PastSessionIndex::default();
    let sessions = list(&mut index, ToolKind::Codex, home);
    assert_eq!(titles(&sessions), ["opening", "named"]);
    assert_eq!(sessions[0].updated_at_ms, NOW - 1);
    let found = index.find(ToolKind::Codex, home, id(1)).unwrap();
    assert_eq!(found, sessions[0]);
    assert!(index.find(ToolKind::Codex, home, id(3)).is_none());
}

#[test]
fn pi_uses_the_chosen_name_or_the_first_question() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let user = |text: &str| json!({"type":"message","message":{"role":"user","content":[{"type":"text","text":text}]}});
    for (number, tail) in [
        (1, vec![user("hello")]),
        (
            2,
            vec![user("hello"), json!({"type":"session_info","name":"named"})],
        ),
        (3, vec![]),
    ] {
        let mut records = vec![json!({"type":"session","id":id(number),"cwd":APP})];
        records.extend(tail);
        write(
            &home.join(format!(
                "sessions/--work--/2026-12-24T00-00-00-000Z_{}.jsonl",
                id(number)
            )),
            &records,
            NOW - u64::try_from(number).unwrap(),
        );
    }
    let sessions = list(&mut PastSessionIndex::default(), ToolKind::Pi, home);
    assert_eq!(titles(&sessions), ["hello", "named"]);
}

#[test]
fn agy_lists_readable_top_level_conversations() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let mut index = PastSessionIndex::default();
    assert!(list(&mut index, ToolKind::Antigravity, home).is_empty());
    let database = Connection::open(home.join("conversation_summaries.db")).unwrap();
    database
        .execute_batch(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT, \
             step_count INTEGER, last_modified_time TEXT, workspace_uris TEXT, \
             parent_conversation_id TEXT);",
        )
        .unwrap();
    let workspaces = json!([format!("file:///{}", APP.trim_start_matches('/'))]).to_string();
    for (number, title, parent, transcript) in [
        (1, "titled", "", true),
        (2, "", "", true),
        (3, "child", "parent", true),
        (4, "unreadable", "", false),
    ] {
        database
            .execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, 'preview', 3, \
                 '2026-12-24 00:00:00+00:00', ?4, ?3)",
                (id(number).to_string(), title, parent, &workspaces),
            )
            .unwrap();
        if transcript {
            write(
                &home.join(format!(
                    "brain/{}/.system_generated/logs/transcript_full.jsonl",
                    id(number)
                )),
                &[json!({})],
                NOW,
            );
        }
    }
    let sessions = list(&mut index, ToolKind::Antigravity, home);
    assert_eq!(titles(&sessions), ["preview", "titled"]);
    assert_eq!(sessions[0].working_directory, Path::new(APP));
    assert_eq!(sessions[0].updated_at_ms, 1_782_259_200_000 + 183 * DAY);
}

#[test]
fn the_first_page_is_recent_and_older_pages_continue_without_gaps() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    for number in 1..=100_u64 {
        // 30 recent rows, the rest a month old; pairs share one time.
        let age = if number <= 30 {
            number
        } else {
            30 * DAY + number / 2
        };
        claude(
            home,
            number.into(),
            &[question(&format!("q{number}"))],
            NOW - age,
        );
    }
    let homes = [(ToolKind::Claude, home.to_path_buf())];
    let mut index = PastSessionIndex::default();
    let mut query = PastSessionQuery::default();
    let mut seen = Vec::new();
    let mut sizes = Vec::new();
    loop {
        let page = index.page(&homes, &query, &HashSet::new(), NOW);
        sizes.push(page.sessions.len());
        seen.extend(page.sessions.into_iter().map(|row| row.native_id));
        let Some(next) = page.next else { break };
        assert_eq!(next.to_string().parse(), Ok(next));
        query.before = Some(next);
    }
    assert_eq!(sizes, [30, 50, 20]);
    assert_eq!(seen.iter().collect::<HashSet<_>>().len(), 100);
    assert!("12".parse::<PastSessionCursor>().is_err());
    assert!("x.y".parse::<PastSessionCursor>().is_err());
}

#[test]
fn search_covers_all_history_and_open_conversations_are_left_out() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    claude(home, 1, &[question("Fix the Login page")], NOW - 300 * DAY);
    claude(home, 2, &[question("other")], NOW);
    let mut elsewhere = question("login elsewhere");
    elsewhere["cwd"] = json!(SITE);
    claude(home, 3, &[elsewhere], NOW - 1);
    let homes = [(ToolKind::Claude, home.to_path_buf())];
    let mut index = PastSessionIndex::default();
    let mut run = |text: &str, directory: Option<&str>, excluded: &[u128]| {
        let query = PastSessionQuery {
            text: text.into(),
            directory: directory.map(PathBuf::from),
            names: HashMap::from([(id(2), "Renamed login".into())]),
            ..PastSessionQuery::default()
        };
        let excluded = excluded
            .iter()
            .map(|number| id(*number))
            .collect::<HashSet<_>>();
        index
            .page(&homes, &query, &excluded, NOW)
            .sessions
            .into_iter()
            .map(|row| row.native_id.as_u128())
            .collect::<Vec<_>>()
    };
    assert_eq!(run("login", None, &[]), [2, 3, 1]);
    assert_eq!(run("LOGIN fix app", None, &[]), [1]);
    assert_eq!(run("", Some(APP), &[]), [2, 1]);
    assert_eq!(run("", None, &[2]), [3, 1]);
}

#[test]
fn a_changed_record_is_read_again() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path();
    let path = claude(home, 1, &[json!({"type":"mode"})], NOW - 2);
    let mut index = PastSessionIndex::default();
    assert!(list(&mut index, ToolKind::Claude, home).is_empty());
    write(&path, &[question("now asked")], NOW - 1);
    assert_eq!(
        titles(&list(&mut index, ToolKind::Claude, home)),
        ["now asked"]
    );
}

#[cfg(unix)]
#[test]
fn linked_records_are_skipped() {
    let temporary = tempfile::tempdir().unwrap();
    let outside = temporary.path().join("outside.jsonl");
    write(&outside, &[question("outside")], NOW);
    let home = temporary.path().join("home");
    claude(&home, 1, &[question("inside")], NOW);
    std::os::unix::fs::symlink(
        &outside,
        home.join(format!("projects/-work/{}.jsonl", id(2))),
    )
    .unwrap();
    assert_eq!(
        titles(&list(
            &mut PastSessionIndex::default(),
            ToolKind::Claude,
            &home
        )),
        ["inside"]
    );
}

/// Counts only: `cargo test … -- --ignored --nocapture measure`.
#[test]
#[ignore = "reads the developer's own records"]
fn measure_local_history() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let now = u64::try_from(UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap();
    for (tool, directory) in [
        (ToolKind::Codex, ".codex"),
        (ToolKind::Claude, ".claude"),
        (ToolKind::Antigravity, ".gemini/antigravity-cli"),
        (ToolKind::Pi, ".pi/agent"),
    ] {
        let homes = [(tool, home.join(directory))];
        let mut index = PastSessionIndex::default();
        let started = std::time::Instant::now();
        let first = index.page(&homes, &PastSessionQuery::default(), &HashSet::new(), now);
        let first_time = started.elapsed();
        let mut query = PastSessionQuery {
            text: "\u{1}none".into(),
            ..PastSessionQuery::default()
        };
        let started = std::time::Instant::now();
        let _ = index.page(&homes, &query, &HashSet::new(), now);
        let search_time = started.elapsed();
        let started = std::time::Instant::now();
        let _ = index.page(&homes, &query, &HashSet::new(), now);
        let again = started.elapsed();
        query.text.clear();
        let total = candidates(tool, &homes[0].1).len();
        let listed = index
            .parsed
            .values()
            .filter(|(_, row)| row.is_some())
            .count();
        println!(
            "{tool:?} candidates={total} listed={listed} first={} in {first_time:?} \
             search={search_time:?} again={again:?}",
            first.sessions.len()
        );
    }
}
