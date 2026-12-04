use openwave_core::{
    model::{MatrixState, MixId},
    outputs::OutputSelection,
    scenes::Scene,
};
use serde_json::json;

#[test]
fn explicit_assignment_transfers_only_the_claimed_output_atomically() {
    let mut state = MatrixState::from_value(
        json!({"outputs":{"personal":["headphones","speakers"],"record":"other"}}),
    )
    .unwrap();
    let chat = MixId::new("chat").unwrap();
    state
        .assign_outputs(chat.clone(), "headphones".into())
        .unwrap();
    assert_eq!(
        state.to_value().unwrap()["outputs"],
        json!({"personal":"speakers","chat":"headphones","record":"other"})
    );
    let before = state.clone();
    assert!(
        state
            .assign_outputs(
                chat,
                OutputSelection::Multiple(vec!["speakers".into(), "openwave_chat_mix".into()])
            )
            .is_err()
    );
    assert_eq!(state, before);
}

#[test]
fn explicit_output_wins_over_auto_and_legacy_duplicates_are_not_summed() {
    use openwave_core::{
        model::{NodeIdentity, OutputSnapshot, default_mixes},
        routing::resolve_mix_outputs,
    };
    let output = OutputSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: "output".into(),
        },
        node_id: 1,
        node_name: "headphones".into(),
        name: "Headphones".into(),
        priority: 1,
        is_wave: false,
        properties: Default::default(),
    };
    let outputs = vec![output];
    let matrix =
        MatrixState::from_value(json!({"outputs":{"chat":"headphones","record":"headphones"}}))
            .unwrap();
    let result = resolve_mix_outputs(
        &default_mixes(),
        &matrix,
        &outputs,
        Some("headphones"),
        None,
    )
    .unwrap();
    assert_eq!(result.len(), 1);
    assert!(result.contains_key(&(MixId::new("chat").unwrap(), 0)));
}

#[test]
fn legacy_single_outputs_and_fanout_round_trip_without_schema_loss() {
    let value = json!({"outputs":{"personal":["headphones","speakers"],"chat":"none"},"custom":42});
    let state = MatrixState::from_value(value.clone()).unwrap();
    assert_eq!(state.output(&MixId::new("personal").unwrap()), "headphones");
    assert_eq!(
        state.outputs[&MixId::new("personal").unwrap()].choices(),
        &["headphones", "speakers"]
    );
    assert_eq!(state.to_value().unwrap()["outputs"], value["outputs"]);
    assert_eq!(state.to_value().unwrap()["custom"], 42);
    let legacy = MatrixState::from_value(json!({"output":"headphones"})).unwrap();
    assert_eq!(
        legacy.to_value().unwrap()["outputs"]["personal"],
        "headphones"
    );
    let scene: Scene = serde_json::from_value(
        json!({"name":"Fanout","outputs":{"personal":["headphones","speakers"],"chat":null}}),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(scene).unwrap()["outputs"]["personal"],
        json!(["headphones", "speakers"])
    );
}

#[test]
fn invalid_or_ambiguous_fanout_is_rejected_before_persistence() {
    for selection in [
        json!([]),
        json!(["headphones", "headphones"]),
        json!(["auto", "headphones"]),
        json!(["none", "speakers"]),
        json!(["headphones", ""]),
        json!(["headphones", 2]),
        json!("bad\u{0}node"),
    ] {
        assert!(serde_json::from_value::<OutputSelection>(selection.clone()).is_err());
        assert!(MatrixState::from_value(json!({"outputs":{"personal":selection}})).is_err());
    }
    let mut state = MatrixState::default();
    state.outputs.insert(
        MixId::new("personal").unwrap(),
        OutputSelection::Multiple(vec![]),
    );
    assert!(state.to_value().is_err());
}
