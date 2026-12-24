use super::*;
use crate::model_gateway::{CodexJournalError, CodexJournaledConnection};
use vibe_storage::{Database, RoutingRunOutcome, RoutingRunPhase, RoutingRunRepository};

pub(super) async fn journal(
    gateway: &RunningGateway,
    work: &std::path::Path,
) -> (CodexJournaledConnection, Peer, String, uuid::Uuid) {
    let (connection, peer, token) = setup(gateway, 4096).await;
    let db = Database::open(work.join("state.sqlite")).unwrap();
    let home = uuid::Uuid::new_v4();
    let repo = RoutingRunRepository::new(&db);
    let record = repo.activate(&repo.launch(home, None).unwrap()).unwrap();
    (
        CodexJournaledConnection::test_owned(connection, db, record),
        peer,
        token,
        home,
    )
}
fn saved(work: &std::path::Path, home: uuid::Uuid) -> vibe_storage::RoutingRun {
    RoutingRunRepository::new(&Database::open(work.join("state.sqlite")).unwrap())
        .get(home)
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn durable_turn_covers_native_identity_and_multiple_http_tool_continuations() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (mut native, mut peer, token, home) = journal(&gateway, root.path()).await;
    let id = identity();
    let request = native
        .start_turn(
            id.thread,
            json!({"threadId":id.thread,"input":[]}),
            &turn(WireApi::Responses),
        )
        .await
        .unwrap();
    let before = saved(root.path(), home);
    assert_eq!(before.phase, RoutingRunPhase::Unknown);
    assert!(before.turn.as_ref().unwrap().native_turn.is_none());
    assert_eq!(peer.next().await["id"], request);
    peer.send(returned(id, request)).await;
    native.next().await.unwrap();
    peer.send(started(id)).await;
    native.next().await.unwrap();
    for _ in 0..2 {
        drain(http(&gateway, &token, id).send().await.unwrap()).await;
    }
    assert_eq!(saved(root.path(), home).phase, RoutingRunPhase::Unknown);
    peer.send(completed(id, "completed")).await;
    let event = native.next().await.unwrap();
    assert!(matches!(
        event.progress,
        CodexNativeProgress::TurnFinished { .. }
    ));
    let after = saved(root.path(), home);
    assert_eq!(after.phase, RoutingRunPhase::Idle);
    let receipt = after.turn.unwrap();
    assert_eq!(receipt.intent, before.turn.unwrap().intent);
    assert_eq!(receipt.native_turn, Some(id.turn));
    assert_eq!(receipt.outcome, Some(RoutingRunOutcome::Completed));
    assert_eq!(receipt.completed_responses, 2);
    assert_eq!(receipt.writer.unwrap().route, uuid::Uuid::from_u128(1));
    native.shutdown().await.unwrap();
    assert_eq!(saved(root.path(), home).phase, RoutingRunPhase::Stopped);
    gateway.shutdown().await;
    upstream.close().await;
}

#[tokio::test]
async fn durable_start_rejection_and_native_failed_outcomes_are_distinct() {
    for rejected in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let root = tempfile::tempdir().unwrap();
        let (mut native, mut peer, _, home) = journal(&gateway, root.path()).await;
        let id = identity();
        let request = native
            .start_turn(
                id.thread,
                json!({"threadId":id.thread,"input":[]}),
                &turn(WireApi::Responses),
            )
            .await
            .unwrap();
        peer.next().await;
        if rejected {
            peer.send(json!({"id":request,"error":{"code":-1,"message":"synthetic"}}))
                .await;
        } else {
            peer.send(returned(id, request)).await;
            native.next().await.unwrap();
            peer.send(started(id)).await;
            native.next().await.unwrap();
            peer.send(completed(id, "failed")).await;
        }
        native.next().await.unwrap();
        assert_eq!(
            saved(root.path(), home).turn.unwrap().outcome,
            Some(if rejected {
                RoutingRunOutcome::Rejected
            } else {
                RoutingRunOutcome::Failed
            })
        );
        assert_eq!(upstream.count(), 0);
        native.shutdown().await.unwrap();
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn sql_failures_before_start_and_at_completion_close_owner_without_replay() {
    for on_finish in [false, true] {
        let upstream = Fake::new(Mode::Json).await;
        let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
        let root = tempfile::tempdir().unwrap();
        let (mut native, mut peer, token, home) = journal(&gateway, root.path()).await;
        let id = identity();
        if on_finish {
            let request = native
                .start_turn(
                    id.thread,
                    json!({"threadId":id.thread,"input":[]}),
                    &turn(WireApi::Responses),
                )
                .await
                .unwrap();
            peer.next().await;
            peer.send(returned(id, request)).await;
            native.next().await.unwrap();
            peer.send(started(id)).await;
            native.next().await.unwrap();
            drain(http(&gateway, &token, id).send().await.unwrap()).await;
        }
        rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap().execute_batch(
            "CREATE TRIGGER deny_run_write BEFORE UPDATE ON settings BEGIN SELECT RAISE(FAIL,'synthetic write failure'); END;"
        ).unwrap();
        let error = if on_finish {
            peer.send(completed(id, "completed")).await;
            native.next().await.unwrap_err()
        } else {
            native
                .start_turn(
                    id.thread,
                    json!({"threadId":id.thread,"input":[]}),
                    &turn(WireApi::Responses),
                )
                .await
                .unwrap_err()
        };
        assert_eq!(error, CodexJournalError::Storage);
        assert_eq!(
            saved(root.path(), home).phase,
            if on_finish {
                RoutingRunPhase::Unknown
            } else {
                RoutingRunPhase::Idle
            }
        );
        assert_eq!(
            native.request("thread/start", json!({})).await.unwrap_err(),
            CodexJournalError::Closed
        );
        assert_eq!(upstream.count(), usize::from(on_finish));
        assert_eq!(gateway.stats().grants, 0);
        assert!(native.shutdown_for_resume().await.is_err());
        gateway.shutdown().await;
        upstream.close().await;
    }
}

#[tokio::test]
async fn cancelled_native_read_destroys_owner_and_retains_unknown() {
    let upstream = Fake::new(Mode::Json).await;
    let gateway = gateway(&[&upstream], WireApi::Responses, Limits::default(), vec![]).await;
    let root = tempfile::tempdir().unwrap();
    let (mut native, mut peer, _, home) = journal(&gateway, root.path()).await;
    let id = identity();
    native
        .start_turn(
            id.thread,
            json!({"threadId":id.thread,"input":[]}),
            &turn(WireApi::Responses),
        )
        .await
        .unwrap();
    peer.next().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(5), native.next())
            .await
            .is_err()
    );
    assert_eq!(native.next().await.unwrap_err(), CodexJournalError::Closed);
    assert_eq!(saved(root.path(), home).phase, RoutingRunPhase::Unknown);
    assert_eq!(gateway.stats().grants, 0);
    assert_eq!(upstream.count(), 0);
    gateway.shutdown().await;
    upstream.close().await;
}
