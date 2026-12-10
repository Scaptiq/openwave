use openwave_core::{
    model::{MatrixState, MixId, NodeIdentity, OutputSnapshot},
    smart_switch::SmartSwitch,
};
use serde_json::json;
fn output(name: &str, serial: &str) -> OutputSnapshot {
    OutputSnapshot {
        identity: NodeIdentity {
            server_cookie: 1,
            object_serial: serial.into(),
        },
        node_id: 1,
        node_name: name.into(),
        name: name.into(),
        priority: 1,
        is_wave: false,
        volume: 1.0,
        muted: false,
        properties: Default::default(),
    }
}
#[test]
fn saved_priority_survives_unknown_graph_and_legacy_configs_default_to_disabled() {
    let mut matrix =
        MatrixState::from_value(json!({"output":"speakers","future":{"value":7}})).unwrap();
    assert!(!matrix.smart_switch().unwrap().enabled);
    let policy: SmartSwitch = serde_json::from_value(json!({
        "enabled":true,"listening_mix":"personal","priority":["headset","speakers"]
    }))
    .unwrap();
    matrix.set_smart_switch(&policy).unwrap();
    let before = matrix.clone();
    assert!(!policy.reconcile_observation(&mut matrix, None).unwrap());
    assert_eq!(matrix, before);
    let restored = MatrixState::from_value(matrix.to_value().unwrap()).unwrap();
    assert_eq!(restored, matrix);
    assert_eq!(restored.smart_switch().unwrap(), policy);
    assert!(
        policy
            .reconcile_observation(&mut matrix, Some(&[]))
            .unwrap()
    );
    // With no preferred device connected the mix falls back to automatic choice.
    assert_eq!(matrix.output(&policy.listening_mix), "auto");
    assert_eq!(matrix.smart_switch().unwrap(), policy);
    let before = matrix.clone();
    let mut invalid = policy.clone();
    invalid.priority.clear();
    assert!(matrix.set_smart_switch(&invalid).is_err());
    assert_eq!(matrix, before);
    assert!(MatrixState::from_value(json!({"smart_switch":{"enabled":true}})).is_err());
}
#[test]
fn persisted_manual_override_is_atomic_and_scoped_to_the_listening_mix() {
    let mut matrix = MatrixState::default();
    let personal = MixId::new("personal").unwrap();
    let policy = SmartSwitch {
        enabled: true,
        listening_mix: personal.clone(),
        priority: vec!["headset".into()],
    };
    matrix.set_smart_switch(&policy).unwrap();
    matrix
        .assign_manual_outputs(MixId::new("chat").unwrap(), "speakers".into())
        .unwrap();
    assert!(matrix.smart_switch().unwrap().enabled);
    let before = matrix.clone();
    assert!(
        matrix
            .assign_manual_outputs(personal.clone(), "openwave_personal_mix".into())
            .is_err()
    );
    assert_eq!(matrix, before);
    matrix
        .assign_manual_outputs(personal.clone(), "speakers".into())
        .unwrap();
    assert!(!matrix.smart_switch().unwrap().enabled);
    assert_eq!(matrix.smart_switch().unwrap().priority, policy.priority);
    assert_eq!(matrix.output(&personal), "speakers");
    assert_eq!(matrix.output(&MixId::new("chat").unwrap()), "none");
    assert!(
        !MatrixState::from_value(matrix.to_value().unwrap())
            .unwrap()
            .smart_switch()
            .unwrap()
            .enabled
    );
}

#[test]
fn priority_follows_hotplug_and_transfers_only_the_selected_device() {
    let mut policy = SmartSwitch::disabled(MixId::new("personal").unwrap());
    policy.priority = vec!["headset".into(), "speakers".into()];
    let mut matrix = MatrixState::from_value(
        json!({"outputs":{"personal":"manual","chat":["headset","other"],"record":"speakers"}}),
    )
    .unwrap();
    let before = matrix.clone();
    let speakers = output("speakers", "2");
    let headset = output("headset", "1");
    assert!(!policy.reconcile(&mut matrix, &[speakers.clone()]).unwrap());
    assert_eq!(matrix, before);
    policy.enabled = true;
    assert!(policy.reconcile(&mut matrix, &[speakers.clone()]).unwrap());
    assert_eq!(matrix.output(&policy.listening_mix), "speakers");
    assert_eq!(matrix.output(&MixId::new("chat").unwrap()), "headset");
    assert_eq!(matrix.output(&MixId::new("record").unwrap()), "none");
    assert!(
        policy
            .reconcile(&mut matrix, &[speakers.clone(), headset.clone()])
            .unwrap()
    );
    assert_eq!(matrix.output(&policy.listening_mix), "headset");
    assert_eq!(matrix.output(&MixId::new("chat").unwrap()), "other");
    assert!(
        !policy
            .reconcile(&mut matrix, &[headset.clone(), speakers.clone()])
            .unwrap()
    );
    policy.reconcile(&mut matrix, &[]).unwrap();
    assert_eq!(matrix.output(&policy.listening_mix), "auto");
    assert_eq!(policy.priority, ["headset", "speakers"]);
    policy.reconcile(&mut matrix, &[headset]).unwrap();
    assert_eq!(matrix.output(&policy.listening_mix), "headset");
    policy.select_manual(&mut matrix, "manual".into()).unwrap();
    assert!(!policy.enabled);
    assert!(!policy.reconcile(&mut matrix, &[speakers]).unwrap());
    assert_eq!(matrix.output(&policy.listening_mix), "manual");
}
#[test]
fn invalid_policy_and_manual_choices_cannot_partially_change_routing() {
    for priority in [
        json!([]),
        json!(["auto"]),
        json!(["none"]),
        json!(["headset", "headset"]),
        json!(["openwave_personal_mix"]),
        json!([""]),
    ] {
        assert!(
            serde_json::from_value::<SmartSwitch>(
                json!({"enabled":true,"listening_mix":"personal","priority":priority})
            )
            .is_err()
        );
    }
    let mut policy: SmartSwitch = serde_json::from_value(
        json!({"enabled":true,"listening_mix":"personal","priority":["headset","speakers"]}),
    )
    .unwrap();
    let saved = serde_json::to_value(&policy).unwrap();
    assert_eq!(
        serde_json::from_value::<SmartSwitch>(saved).unwrap(),
        policy
    );
    assert_eq!(
        policy
            .selected(&[
                output("headset", "1"),
                output("headset", "2"),
                output("speakers", "3")
            ])
            .unwrap(),
        Some("speakers")
    );
    let mut matrix = MatrixState::default();
    let before = matrix.clone();
    assert!(
        policy
            .select_manual(&mut matrix, "openwave_personal_mix".into())
            .is_err()
    );
    assert!(policy.enabled);
    assert_eq!(matrix, before);
    policy.priority.push("none".into());
    assert!(policy.reconcile(&mut matrix, &[]).is_err());
    assert_eq!(matrix, before);
}

#[test]
fn sequential_edits_keep_rapid_changes_and_reject_invalid_actions_atomically() {
    use openwave_core::smart_switch::SmartSwitchEdit as Edit;
    let personal = MixId::new("personal").unwrap();
    let mut policy = SmartSwitch::disabled(personal.clone());
    Edit::Add("headset".into()).apply(&mut policy).unwrap();
    Edit::Add("speakers".into()).apply(&mut policy).unwrap();
    Edit::SetEnabled {
        mix: personal.clone(),
        enabled: true,
    }
    .apply(&mut policy)
    .unwrap();
    Edit::Move {
        device: "speakers".into(),
        offset: -1,
    }
    .apply(&mut policy)
    .unwrap();
    assert_eq!(policy.priority, ["speakers", "headset"]);
    // A delayed toggle from another mix must not disable the current one.
    Edit::SetEnabled {
        mix: MixId::new("chat").unwrap(),
        enabled: false,
    }
    .apply(&mut policy)
    .unwrap();
    assert!(policy.enabled);
    let before = policy.clone();
    assert!(Edit::Add("auto".into()).apply(&mut policy).is_err());
    assert_eq!(policy, before);
    assert!(
        Edit::Move {
            device: "speakers".into(),
            offset: 2
        }
        .apply(&mut policy)
        .is_err()
    );
    assert_eq!(policy, before);
    Edit::Remove("headset".into()).apply(&mut policy).unwrap();
    Edit::Remove("speakers".into()).apply(&mut policy).unwrap();
    assert!(!policy.enabled);
    assert!(policy.priority.is_empty());
}

#[test]
fn drag_placement_uses_current_neighbors_and_never_resurrects_removed_devices() {
    use openwave_core::smart_switch::SmartSwitchEdit as Edit;
    let mut policy = SmartSwitch::disabled(MixId::new("personal").unwrap());
    policy.priority = vec!["a".into(), "b".into(), "c".into(), "d".into()];
    let place = |device: &str, target: &str, after| Edit::Place {
        device: device.into(),
        target: target.into(),
        after,
    };
    place("a", "c", true).apply(&mut policy).unwrap();
    assert_eq!(policy.priority, ["b", "c", "a", "d"]);
    place("d", "b", false).apply(&mut policy).unwrap();
    assert_eq!(policy.priority, ["d", "b", "c", "a"]);
    Edit::Remove("c".into()).apply(&mut policy).unwrap();
    let before = policy.clone();
    for edit in [
        place("c", "a", true),
        place("a", "c", false),
        place("a", "a", true),
    ] {
        edit.apply(&mut policy).unwrap();
        assert_eq!(policy, before);
    }
}

#[test]
fn smart_switch_swaps_only_the_main_device_and_keeps_extra_outputs() {
    let mut policy = SmartSwitch::disabled(MixId::new("personal").unwrap());
    policy.priority = vec!["headset".into(), "speakers".into()];
    policy.enabled = true;
    let mut matrix =
        MatrixState::from_value(json!({"outputs":{"personal":["speakers","stream_dac"]}})).unwrap();
    policy
        .reconcile(
            &mut matrix,
            &[output("speakers", "2"), output("headset", "1")],
        )
        .unwrap();
    assert_eq!(
        matrix.outputs[&policy.listening_mix].choices(),
        ["headset", "stream_dac"]
    );
    policy.reconcile(&mut matrix, &[]).unwrap();
    assert_eq!(
        matrix.outputs[&policy.listening_mix].choices(),
        ["stream_dac"]
    );
}

#[test]
fn manually_taking_the_main_device_moves_the_listening_mix() {
    let personal = MixId::new("personal").unwrap();
    let chat = MixId::new("chat").unwrap();
    let mut matrix = MatrixState::from_value(json!({"outputs":{"personal":"headset"}})).unwrap();
    matrix
        .set_smart_switch(&SmartSwitch {
            enabled: true,
            listening_mix: personal.clone(),
            priority: vec!["headset".into()],
        })
        .unwrap();
    matrix
        .assign_manual_outputs(chat.clone(), "headset".into())
        .unwrap();
    let policy = matrix.smart_switch().unwrap();
    assert!(policy.enabled);
    assert_eq!(policy.listening_mix, chat);
    assert_eq!(matrix.output(&personal), "none");
}
