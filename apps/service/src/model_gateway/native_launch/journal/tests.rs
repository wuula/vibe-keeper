use super::*;

#[tokio::test]
async fn cancelled_blocking_commit_never_returns_database_ownership() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("state.sqlite");
    let mut slot = Some(Database::open(&path).unwrap());
    let home = uuid::Uuid::new_v4();
    let (started, observed) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (committed, confirmed) = tokio::sync::oneshot::channel();
    let mut operation = Box::pin(transact(&mut slot, move |db| {
        let _ = started.send(());
        wait.recv().unwrap();
        let result = RoutingRunRepository::new(db).launch(home, None);
        let _ = committed.send(());
        result
    }));
    tokio::select! {
        _ = &mut operation => panic!("blocked commit completed"),
        _ = observed => {}
    }
    drop(operation);
    assert!(slot.is_none());
    release.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), confirmed)
        .await
        .unwrap()
        .unwrap();
    let db = Database::open(&path).unwrap();
    assert!(RoutingRunRepository::new(&db).get(home).unwrap().is_some());
}
