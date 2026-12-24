use super::*;

#[test]
fn http_mode_port_and_identity_persist_without_https_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let database = Database::open(&path).unwrap();
    let repository = RemoteAccessRepository::new(&database);
    assert_eq!(
        repository.tailscale_mode().unwrap(),
        AccessTailscaleMode::Https
    );
    let saved = repository
        .update_tailscale(Revision::INITIAL, true, AccessTailscaleMode::Http)
        .unwrap();
    assert!(!repository.tailscale_https_confirmed().unwrap());
    repository.save_tailscale_http_port(42836).unwrap();
    repository.save_tailscale_upstream_port(42837).unwrap();
    assert!(repository.save_tailscale_http_port(0).is_err());
    assert!(repository.save_tailscale_http_port(42838).is_err());
    assert_eq!(repository.get().unwrap().revision, saved.revision);
    let ip = "100.64.1.2".parse().unwrap();
    assert!(
        repository
            .confirm_tailscale_http_identity("first", ip)
            .unwrap()
    );
    assert!(
        !repository
            .confirm_tailscale_http_identity("other", ip)
            .unwrap()
    );
    assert!(
        !repository
            .confirm_tailscale_http_identity("first", "100.64.1.3".parse().unwrap())
            .unwrap()
    );
    repository
        .update_external_origin(saved.revision, Some("http://example.test"), false)
        .unwrap();
    assert_eq!(repository.tailscale_revision().unwrap(), saved.revision);
    drop(database);
    let database = Database::open(&path).unwrap();
    let repository = RemoteAccessRepository::new(&database);
    assert_eq!(
        repository.tailscale_mode().unwrap(),
        AccessTailscaleMode::Http
    );
    assert_eq!(repository.tailscale_http_port().unwrap(), Some(42836));
    assert_eq!(repository.tailscale_upstream_port().unwrap(), Some(42837));
    assert!(
        !repository
            .confirm_tailscale_http_identity("other", ip)
            .unwrap()
    );
    repository
        .update_tailscale(
            repository.get().unwrap().revision,
            false,
            AccessTailscaleMode::Http,
        )
        .unwrap();
    assert!(!repository.tailscale_enabled().unwrap());
    assert_eq!(
        repository.tailscale_mode().unwrap(),
        AccessTailscaleMode::Http
    );
    assert!(
        repository
            .confirm_tailscale_http_identity("other", ip)
            .unwrap()
    );
    repository
        .update_tailscale(
            repository.get().unwrap().revision,
            true,
            AccessTailscaleMode::Https,
        )
        .unwrap();
    assert!(repository.tailscale_https_confirmed().unwrap());
}

#[test]
fn mode_and_revision_changes_are_atomic_on_stale_or_failed_writes() {
    let database = Database::open_in_memory().unwrap();
    let repository = RemoteAccessRepository::new(&database);
    let saved = repository
        .update_tailscale(Revision::INITIAL, true, AccessTailscaleMode::Http)
        .unwrap();
    assert!(
        repository
            .update_tailscale(Revision::INITIAL, false, AccessTailscaleMode::Https)
            .is_err()
    );
    database.connection().execute_batch("CREATE TRIGGER reject_mode BEFORE UPDATE OF value_json ON settings WHEN NEW.key = 'remote.tailscale.mode' BEGIN SELECT RAISE(ABORT, 'mode write rejected'); END;").unwrap();
    assert!(
        repository
            .update_tailscale(saved.revision, false, AccessTailscaleMode::Https)
            .is_err()
    );
    assert_eq!(repository.get().unwrap(), saved);
    assert!(repository.tailscale_enabled().unwrap());
    assert_eq!(repository.tailscale_revision().unwrap(), saved.revision);
    assert_eq!(
        repository.tailscale_mode().unwrap(),
        AccessTailscaleMode::Http
    );
    assert!(!repository.tailscale_https_confirmed().unwrap());
}

#[test]
fn corrupt_mode_and_port_do_not_silently_fall_back() {
    let database = Database::open_in_memory().unwrap();
    let repository = RemoteAccessRepository::new(&database);
    for (key, value) in [
        ("remote.tailscale.mode", "\"auto\""),
        ("remote.tailscale.http_port", "0"),
    ] {
        database
            .connection()
            .execute(
                "INSERT INTO settings (key,value_json,revision,updated_at_ms) VALUES (?1,?2,0,0)",
                params![key, value],
            )
            .unwrap();
    }
    assert!(repository.tailscale_mode().is_err());
    assert!(repository.tailscale_http_port().is_err());
}
