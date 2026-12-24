use super::{CodexAdapter, Path, Uuid, Value, identity, json};
use crate::codex::AppServer;
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum ClaudeCodexImportError {
    #[error("native context import unavailable")]
    Unavailable,
    #[error("native context import outcome unknown")]
    OutcomeUnknown,
}
fn provider(plan: Uuid) -> String {
    format!("vibe_keeper_continuation:{plan}")
}

fn history_matches(history: &Value, plan: Uuid, source: Uuid, target: Uuid) -> bool {
    let successes = history["successes"].as_array();
    history["providerId"] == provider(plan)
        && history["failures"].as_array().is_some_and(Vec::is_empty)
        && successes.is_some_and(|s| {
            s.len() == 1
                && s[0]["itemType"] == "SESSIONS"
                && s[0]["target"] == target.to_string()
                && s[0]["source"].as_str().is_some_and(|p| {
                    Path::new(p).file_name().and_then(|s| s.to_str())
                        == Some(format!("{source}.jsonl").as_str())
                })
        })
}

impl CodexAdapter {
    /// Imports only one private selected snapshot using the stock migration RPC, without inference.
    /// # Errors
    /// After the import request may have been accepted, unconfirmed results are always unknown.
    pub fn import_claude_context(
        &self,
        staged: &vibe_platform::ClaudeImportSource,
        plan: Uuid,
        source: Uuid,
    ) -> Result<Uuid, ClaudeCodexImportError> {
        use ClaudeCodexImportError::{OutcomeUnknown, Unavailable};
        if plan.is_nil() || source.is_nil() {
            return Err(Unavailable);
        }
        let mut server = AppServer::start_import(self, staged.home()).map_err(|_| Unavailable)?;
        let detection = server
            .call(
                "externalAgentConfig/detect",
                &json!({"includeHome":true,"cwds":[],"maxSessions":2,"maxSessionAgeDays":36500}),
            )
            .map_err(|_| Unavailable)?;
        let items = detection["items"].as_array().ok_or(Unavailable)?;
        if items.len() != 1 || items[0]["itemType"] != "SESSIONS" {
            return Err(Unavailable);
        }
        let sessions = items[0]["details"]["sessions"]
            .as_array()
            .ok_or(Unavailable)?;
        if sessions.len() != 1 || sessions[0]["path"].as_str() != staged.record().to_str() {
            return Err(Unavailable);
        }
        let result = server.call("externalAgentConfig/import", &json!({"providerId":provider(plan),
            "migrationItems":[{"itemType":"SESSIONS","description":"Selected conversation",
            "details":{"sessions":[{"path":staged.record(),"cwd":sessions[0]["cwd"],"title":null}]}}]})).map_err(|_| OutcomeUnknown)?;
        let import = identity(&result["importId"]).map_err(|_| OutcomeUnknown)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let result = server
                .call("externalAgentConfig/import/readHistories", &json!({}))
                .map_err(|_| OutcomeUnknown)?;
            let histories = result["data"].as_array().ok_or(OutcomeUnknown)?;
            let matching: Vec<_> = histories
                .iter()
                .filter(|h| h["importId"] == import.to_string())
                .collect();
            if matching.len() > 1 {
                return Err(OutcomeUnknown);
            }
            if let Some(history) = matching.first() {
                if history["providerId"] != provider(plan) {
                    return Err(OutcomeUnknown);
                }
                if history["successes"].as_array().is_some_and(Vec::is_empty)
                    && history["failures"]
                        .as_array()
                        .is_some_and(|f| !f.is_empty())
                {
                    return Err(Unavailable);
                }
                let target =
                    identity(&history["successes"][0]["target"]).map_err(|_| OutcomeUnknown)?;
                if !history_matches(history, plan, source, target)
                    || history["successes"][0]["source"].as_str() != staged.record().to_str()
                    || history["successes"][0]["cwd"] != sessions[0]["cwd"]
                    || source == target
                {
                    return Err(OutcomeUnknown);
                }
                return Ok(target);
            }
            if Instant::now() >= deadline {
                return Err(OutcomeUnknown);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Checks the stock migration history's plan/source/new-ID relation, including after restart.
    /// # Errors
    /// Rejects transport errors and malformed or ambiguous native evidence.
    pub fn claude_import_recorded(
        &self,
        plan: Uuid,
        source: Uuid,
        target: Uuid,
    ) -> Result<bool, crate::CodexError> {
        let histories = self
            .connect()?
            .call("externalAgentConfig/import/readHistories", &json!({}))?;
        let Some(histories) = histories["data"].as_array() else {
            return Ok(false);
        };
        let matching: Vec<_> = histories
            .iter()
            .filter(|h| h["providerId"] == provider(plan))
            .collect();
        Ok(matching.len() == 1 && history_matches(matching[0], plan, source, target))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_history_requires_one_exact_plan_source_and_new_identity() {
        let (plan, source, target) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let history = json!({"providerId":provider(plan),"successes":[{"itemType":"SESSIONS","target":target,"source":format!("/private/{source}.jsonl")}],"failures":[]});
        assert!(history_matches(&history, plan, source, target));
        for (p, s, t) in [
            (Uuid::new_v4(), source, target),
            (plan, Uuid::new_v4(), target),
            (plan, source, Uuid::new_v4()),
        ] {
            assert!(!history_matches(&history, p, s, t));
        }
        let mut duplicate = history.clone();
        duplicate["successes"]
            .as_array_mut()
            .unwrap()
            .push(history["successes"][0].clone());
        assert!(!history_matches(&duplicate, plan, source, target));
        let mut partial = history;
        partial["failures"] = json!([{"itemType":"SESSIONS"}]);
        assert!(!history_matches(&partial, plan, source, target));
    }

    #[cfg(unix)]
    #[test]
    fn migration_rpc_selects_one_session_and_never_retries_an_uncertain_commit() {
        use std::{fs, os::unix::fs::PermissionsExt};
        for scenario in [
            "success",
            "extra",
            "unsupported",
            "rejected",
            "lost",
            "malformed",
        ] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().join("target");
            fs::create_dir(&home).unwrap();
            fs::write(home.join("scenario"), scenario).unwrap();
            let script = temp.path().join("codex");
            fs::write(&script, r"#!/usr/bin/env python3
import json, os, pathlib, sys, uuid
if '--version' in sys.argv:
    sys.exit(42)  # Version probing must not gate an otherwise supported migration.
home = pathlib.Path(os.environ['CODEX_HOME'])
scenario = (home/'scenario').read_text()
source = next((pathlib.Path(os.environ['HOME'])/'.claude/projects').rglob('*.jsonl'))
assert pathlib.Path(os.environ['CLAUDE_CONFIG_DIR']) == pathlib.Path(os.environ['HOME'])/'.claude'
assert len(list((pathlib.Path(os.environ['HOME'])/'.claude').rglob('*.jsonl'))) == 1
history = None
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    method = req['method']
    with (home/'calls').open('a') as f: f.write(method+'\n')
    if method == 'initialize': result = {'userAgent':'fixture','codexHome':str(home)}
    elif method == 'externalAgentConfig/detect':
        if scenario == 'unsupported':
            print(json.dumps({'id':req['id'],'error':{'code':-32601,'message':'method not found'}}),flush=True)
            continue
        sessions = [{'path':str(source),'cwd':str(home),'title':None}]
        if scenario == 'extra': sessions.append({'path':'other.jsonl','cwd':str(home)})
        result = {'items':[{'itemType':'SESSIONS','details':{'sessions':sessions}}]}
    elif method == 'externalAgentConfig/import':
        params = req['params']; items = params['migrationItems']
        assert len(items) == 1 and items[0]['itemType'] == 'SESSIONS'
        assert items[0]['details']['sessions'] == [{'path':str(source),'cwd':str(home),'title':None}]
        if scenario == 'lost': sys.exit(0)
        target = str(uuid.uuid4()); import_id = str(uuid.uuid4())
        history = {'importId':import_id,'providerId':params['providerId'],
            'successes':[{'itemType':'SESSIONS','source':str(source),'cwd':str(home),'target':target}], 'failures':[]}
        if scenario == 'rejected': history.update(successes=[],failures=[{'itemType':'SESSIONS'}])
        result = {} if scenario == 'malformed' else {'importId':import_id}
    elif method == 'externalAgentConfig/import/readHistories': result = {'data':[history]}
    else: raise AssertionError('unexpected model or configuration RPC '+method)
    print(json.dumps({'id':req['id'],'result':result}),flush=True)
").unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
            let source = Uuid::new_v4();
            let staged = vibe_platform::stage_claude_import_source(
                &temp.path().canonicalize().unwrap().join("staging"),
                source,
                b"{}\n",
            )
            .unwrap();
            let result = CodexAdapter::new(script, &home)
                .unwrap()
                .import_claude_context(&staged, Uuid::new_v4(), source);
            match scenario {
                "success" => assert!(result.is_ok()),
                "extra" | "unsupported" | "rejected" => {
                    assert!(matches!(result, Err(ClaudeCodexImportError::Unavailable)));
                }
                _ => assert!(matches!(
                    result,
                    Err(ClaudeCodexImportError::OutcomeUnknown)
                )),
            }
            let calls = fs::read_to_string(home.join("calls")).unwrap();
            assert_eq!(
                calls
                    .lines()
                    .filter(|m| *m == "externalAgentConfig/import")
                    .count(),
                usize::from(!matches!(scenario, "extra" | "unsupported"))
            );
            assert!(!calls.contains("turn/") && !calls.contains("thread/"));
        }
    }
}
