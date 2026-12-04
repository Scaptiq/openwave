use openwave_core::{
    model::{MatrixState, MixId},
    outputs::OutputSelection,
    scenes::Scene,
};
use serde_json::json;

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
