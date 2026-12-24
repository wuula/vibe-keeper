use super::*;
use vibe_protocol::{
    ModelConfigSelection, Revision, RoutingBinding, RoutingRoute, RoutingSourceContract,
};
fn policy() -> RoutingCatalog {
    RoutingCatalog {
        codex_instructions: "Synthetic common contract".into(),
        routes: [1_u128, 2]
            .into_iter()
            .map(|id| RoutingRoute {
                id: uuid::Uuid::from_u128(id),
                name: format!("Synthetic {id}"),
                tool: ToolKind::Codex,
                config: ModelConfigSelection {
                    config_id: uuid::Uuid::from_u128(id + 10),
                    revision: Revision::INITIAL,
                },
                model: format!("synthetic-{id}"),
                contract: RoutingSourceContract {
                    user_declared: true,
                    function_tools: true,
                    context_window: 64000,
                    output_truncation_bytes: 10000,
                },
            })
            .collect(),
        ..RoutingCatalog::default()
    }
}
#[test]
fn function_selection_uses_only_explicit_same_tool_binding_and_keeps_strict_route() {
    let mut c = policy();
    let target = RoutingTarget::Route { id: c.routes[0].id };
    let choice = RoutingChoice {
        target,
        function: Some(RoutingFunction::Review),
    };
    assert_eq!(
        selection(&c, ToolKind::Codex, &choice).unwrap().target,
        Target::Route(RouteId(1))
    );
    c.bindings.push(RoutingBinding {
        tool: ToolKind::Codex,
        function: RoutingFunction::Review,
        target: RoutingTarget::Route { id: c.routes[1].id },
    });
    let turn = selection(&c, ToolKind::Codex, &choice).unwrap();
    assert_eq!(turn.target, Target::Route(RouteId(2)));
    assert_eq!(turn.function, Some(Function::Review));
    assert!(selection(&c, ToolKind::Claude, &choice).is_err());
    let json = serde_json::to_value(&choice).unwrap();
    assert!(json.get("history").is_none());
    let mut unsafe_choice = json;
    unsafe_choice["history"] = "portable".into();
    assert!(serde_json::from_value::<RoutingChoice>(unsafe_choice).is_err());
}
#[test]
fn public_projection_never_turns_an_unknown_target_into_permission() {
    let c = policy();
    assert!(
        selection(
            &c,
            ToolKind::Codex,
            &RoutingChoice {
                target: RoutingTarget::Group {
                    id: uuid::Uuid::new_v4()
                },
                function: None
            }
        )
        .is_err()
    );
    let choice = RoutingChoice {
        target: RoutingTarget::Route { id: c.routes[0].id },
        function: None,
    };
    assert_eq!(
        public_choice(&selection(&c, ToolKind::Codex, &choice).unwrap()),
        choice
    );
}
