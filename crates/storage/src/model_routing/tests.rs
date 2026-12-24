use super::*;
use vibe_protocol::{
    ModelConfigSelection, RoutingBinding, RoutingFallback, RoutingFunction, RoutingGroup,
    RoutingRoute, RoutingSourceContract, RoutingTarget, ToolKind,
};

fn catalog() -> RoutingCatalog {
    RoutingCatalog {
        codex_instructions: "Synthetic shared contract".into(),
        routes: vec![RoutingRoute {
            id: uuid::Uuid::from_u128(1),
            name: "First".into(),
            tool: ToolKind::Codex,
            config: ModelConfigSelection {
                config_id: uuid::Uuid::from_u128(2),
                revision: Revision::INITIAL,
            },
            model: "synthetic".into(),
            contract: RoutingSourceContract {
                user_declared: true,
                function_tools: true,
                context_window: 64000,
                output_truncation_bytes: 10000,
            },
        }],
        ..RoutingCatalog::default()
    }
}
#[test]
fn reopen_preserves_exact_zero_revision_source_and_compare_and_swap_rejects_stale_edits() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("routing.sqlite");
    let saved = {
        let db = Database::open(&path).unwrap();
        let repo = RoutingCatalogRepository::new(&db);
        assert_eq!(repo.get().unwrap(), RoutingCatalog::default());
        let saved = repo.save(Revision::INITIAL, catalog()).unwrap();
        assert_eq!(saved.revision.get(), 1);
        assert!(matches!(
            repo.save(Revision::INITIAL, catalog()),
            Err(StorageError::StaleRevision)
        ));
        saved
    };
    let db = Database::open(path).unwrap();
    assert_eq!(RoutingCatalogRepository::new(&db).get().unwrap(), saved);
    assert_eq!(saved.routes[0].config.revision.get(), 0);
}
#[test]
fn mixed_tools_duplicate_targets_missing_declarations_and_strict_binding_errors_are_rejected() {
    let mut c = catalog();
    c.groups.push(RoutingGroup {
        id: uuid::Uuid::from_u128(3),
        name: "Fallback".into(),
        tool: ToolKind::Claude,
        members: vec![c.routes[0].id],
        fallback: RoutingFallback::default(),
    });
    assert!(!c.is_valid());
    c.groups[0].tool = ToolKind::Codex;
    assert!(c.is_valid());
    c.groups[0].members.push(c.routes[0].id);
    assert!(!c.is_valid());
    c.groups[0].members.pop();
    c.bindings.push(RoutingBinding {
        tool: ToolKind::Codex,
        function: RoutingFunction::Coding,
        target: RoutingTarget::Route { id: c.routes[0].id },
    });
    assert!(c.is_valid());
    c.bindings.push(c.bindings[0].clone());
    assert!(!c.is_valid());
    c.bindings.pop();
    c.routes[0].contract.user_declared = false;
    assert!(!c.is_valid());
    c.routes[0].contract.user_declared = true;
    c.codex_instructions.clear();
    assert!(!c.is_valid());
}
#[test]
fn future_or_corrupt_metadata_cannot_be_reset_by_a_save() {
    let db = Database::open_in_memory().unwrap();
    let repo = RoutingCatalogRepository::new(&db);
    for json in ["{", "{\"schema_version\":2}"] {
        db.connection().execute("INSERT OR REPLACE INTO settings(key,value_json,revision,updated_at_ms) VALUES('model_routing.catalog.v1',?1,0,0)", [json]).unwrap();
        assert!(repo.get().is_err());
        assert!(repo.save(Revision::INITIAL, catalog()).is_err());
        let unchanged: String = db
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE key='model_routing.catalog.v1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(unchanged, json);
    }
}
#[test]
fn failed_sql_write_preserves_the_previous_catalog() {
    let db = Database::open_in_memory().unwrap();
    let repo = RoutingCatalogRepository::new(&db);
    let saved = repo.save(Revision::INITIAL, catalog()).unwrap();
    db.connection().execute_batch("CREATE TRIGGER routing_fail BEFORE UPDATE ON settings BEGIN SELECT RAISE(FAIL,'synthetic failure'); END;").unwrap();
    let mut next = saved.clone();
    next.routes[0].name = "Changed".into();
    assert!(repo.save(saved.revision, next).is_err());
    assert_eq!(repo.get().unwrap(), saved);
}
#[test]
fn unknown_fields_and_unbounded_contracts_never_become_policy() {
    let c = catalog();
    let mut json = serde_json::to_value(&c).unwrap();
    json["executable"] = "synthetic".into();
    assert!(serde_json::from_value::<RoutingCatalog>(json).is_err());
    let mut c = c;
    c.codex_instructions = "x".repeat(32769);
    assert!(!c.is_valid());
    c.codex_instructions = "x".into();
    c.routes = vec![c.routes[0].clone(); 129];
    assert!(!c.is_valid());
}

#[test]
fn concurrent_catalog_writers_cannot_overwrite_each_other() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("routing.sqlite");
    let db = Database::open(&path).unwrap();
    let saved = RoutingCatalogRepository::new(&db)
        .save(Revision::INITIAL, catalog())
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers: Vec<_> = (0..2)
        .map(|index| {
            let path = path.clone();
            let barrier = barrier.clone();
            let mut next = saved.clone();
            std::thread::spawn(move || {
                let db = Database::open(&path).unwrap();
                next.routes[0].name = format!("Writer {index}");
                barrier.wait();
                RoutingCatalogRepository::new(&db).save(next.revision, next)
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| matches!(r, Err(StorageError::StaleRevision)))
            .count(),
        1
    );
    assert_eq!(
        RoutingCatalogRepository::new(&db)
            .get()
            .unwrap()
            .revision
            .get(),
        2
    );
}
