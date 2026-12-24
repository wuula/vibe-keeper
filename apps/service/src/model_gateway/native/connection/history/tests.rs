use super::*;
use crate::model_gateway::TransportPhase;
use vibe_model_router::{Capabilities, ConfigRef, RouteId, Target, WireApi};
fn writer(revision: u64) -> Affinity {
    Affinity {
        route: RouteId(1),
        config: ConfigRef { id: 2, revision },
        model: "synthetic".into(),
        api: WireApi::Responses,
    }
}
fn request() -> TurnRequest {
    TurnRequest {
        target: Target::Route(RouteId(1)),
        function: None,
        api: WireApi::Responses,
        required: Capabilities::default(),
        history: History::Portable,
    }
}
fn receipt() -> TurnReceipt {
    TurnReceipt {
        writer: Some(writer(1)),
        phase: TransportPhase::Finished(TurnOutcome::Completed),
        completed_responses: 1,
        ..TurnReceipt::default()
    }
}
#[test]
fn stopped_histories_force_exact_writer_and_require_explicit_resume() {
    let mut history = ThreadHistory::default();
    let id = uuid::Uuid::new_v4();
    assert!(history.routing(id, &request()).is_err());
    history.opened(id, false).unwrap();
    history.finished(id, &receipt(), None).unwrap();
    history.freeze().unwrap();
    assert!(history.routing(id, &request()).is_err());
    assert!(history.can_open(Some(uuid::Uuid::new_v4())).is_err());
    history.opened(id, true).unwrap();
    assert_eq!(
        history.routing(id, &request()).unwrap().history,
        History::Pinned(writer(1))
    );
    assert!(history.can_open(Some(id)).is_err());
    let mut changed = request();
    changed.history = History::Pinned(writer(2));
    assert!(history.routing(id, &changed).is_err());
    changed.history = History::Unknown;
    assert!(history.routing(id, &changed).is_err());
}
#[test]
fn missing_failed_cancelled_and_rejected_writers_never_gain_resume_capability() {
    for outcome in [
        None,
        Some(TurnOutcome::Failed),
        Some(TurnOutcome::Cancelled),
    ] {
        let mut history = ThreadHistory::default();
        let id = uuid::Uuid::new_v4();
        history.opened(id, false).unwrap();
        if let Some(outcome) = outcome {
            let mut result = receipt();
            result.phase = TransportPhase::Finished(outcome);
            history.finished(id, &result, None).unwrap();
        }
        assert!(history.freeze().is_err());
    }
    let mut history = ThreadHistory::default();
    let id = uuid::Uuid::new_v4();
    history.opened(id, false).unwrap();
    history.finished(id, &receipt(), None).unwrap();
    history.rejected(id);
    assert!(history.freeze().is_err());
    assert!(history.routing(id, &request()).is_err());
}
#[test]
fn bounded_threads_and_duplicate_native_ids_are_rejected() {
    let mut history = ThreadHistory::default();
    let id = uuid::Uuid::new_v4();
    history.opened(id, false).unwrap();
    assert!(history.opened(id, false).is_err());
    assert!(history.opened(uuid::Uuid::nil(), false).is_err());
    for _ in 1..THREAD_LIMIT {
        history.opened(uuid::Uuid::new_v4(), false).unwrap();
    }
    assert_eq!(history.can_open(None), Err(NativeConnectionError::Busy));
}

#[test]
fn completed_source_without_replay_evidence_cannot_enable_cross_source_resume() {
    let mut history = ThreadHistory::default();
    let id = uuid::Uuid::new_v4();
    history.opened(id, false).unwrap();
    history.finished(id, &receipt(), None).unwrap();
    history.freeze().unwrap();
    assert_eq!(
        history.enable_replay(),
        Err(NativeConnectionError::Authorization)
    );
    history.opened(id, true).unwrap();
    assert_eq!(
        history.routing(id, &request()).unwrap().history,
        History::Pinned(writer(1))
    );
}

#[test]
fn replay_requires_every_thread_and_loses_eligibility_after_unprovable_output() {
    use crate::model_gateway::replay;
    use serde_json::{json, value::to_raw_value};
    let proof = replay::input(
        &to_raw_value(&json!([{"role":"user","content":"synthetic"}])).unwrap(),
        &to_raw_value(&json!([])).unwrap(),
        None,
    )
    .unwrap();
    let mut history = ThreadHistory::default();
    let first = uuid::Uuid::new_v4();
    let second = uuid::Uuid::new_v4();
    history.opened(first, false).unwrap();
    history.opened(second, false).unwrap();
    history.finished(first, &receipt(), Some(proof)).unwrap();
    history.finished(second, &receipt(), None).unwrap();
    history.freeze().unwrap();
    assert_eq!(
        history.enable_replay(),
        Err(NativeConnectionError::Authorization)
    );
    assert!(history.expected(first).is_none());
    history.finished(second, &receipt(), Some(proof)).unwrap();
    history.enable_replay().unwrap();
    history.opened(first, true).unwrap();
    assert_eq!(history.expected(first), Some(proof));
    assert_eq!(
        history.routing(first, &request()).unwrap().history,
        History::Portable
    );
    let mut invalid = request();
    invalid.history = History::Pinned(writer(2));
    assert!(history.routing(first, &invalid).is_err());
    invalid.history = History::Unknown;
    assert!(history.routing(first, &invalid).is_err());
    history.finished(first, &receipt(), None).unwrap();
    assert!(history.routing(first, &request()).is_err());
    history.freeze().unwrap();
    assert!(history.enable_replay().is_err());
    history.opened(first, true).unwrap();
    assert_eq!(
        history.routing(first, &request()).unwrap().history,
        History::Pinned(writer(1))
    );
}
