use openwave_core::{model::normalize_sources, scenes::SourcePatch};
use serde_json::json;

#[test]
fn parameter_reports_reject_foreign_classes_duplicate_ids_and_invalid_ranges() {
    use openwave_core::plugins::{ParameterReport, PluginEntry};
    let module = std::env::current_dir().unwrap().join("fixture.vst3");
    let entry: PluginEntry = serde_json::from_value(json!({"id":"gain", "module":module,
        "class_id":"4F50454E574156454741494E00000001"}))
    .unwrap();
    let value = json!({"schema":1,"module":module,"class_id":entry.class_id,"parameters":[{
        "id":7,"name":"Mode","value":0.5,"default":0.0,"unit":"","step_count":2,
        "read_only":false,"display":"Speech","choices":["Music","Speech","Off"]
    }]});
    let mut report: ParameterReport = serde_json::from_value(value.clone()).unwrap();
    ParameterReport::decode(&serde_json::to_vec(&value).unwrap(), &entry).unwrap();
    report.parameters.push(report.parameters[0].clone());
    assert!(report.validate(&entry).is_err());
    report.parameters.pop();
    report.parameters[0].value = f64::NAN;
    assert!(report.validate(&entry).is_err());
    report.parameters[0].value = 0.5;
    report.parameters[0].choices.pop();
    assert!(report.validate(&entry).is_err());
    report.parameters[0].choices.clear();
    report.class_id = "00000000000000000000000000000000".into();
    assert!(report.validate(&entry).is_err());
}

#[test]
fn inspection_accepts_only_unique_audio_classes_for_the_requested_module() {
    use openwave_core::plugins::decode_inspection;
    let module = std::env::current_dir().unwrap().join("fixture.vst3");
    let mut report = json!({"schema":1,"module":module,"details":{"classes":[
        {"name":"Gain", "category":"Audio Module Class", "class_id":"4f50454e574156454741494e00000001"},
        {"name":"Controller", "category":"Component Controller Class", "class_id":"ignored"}
    ]}});
    let parse =
        |value: &serde_json::Value| decode_inspection(&serde_json::to_vec(value).unwrap(), &module);
    let classes = parse(&report).unwrap();
    assert_eq!(classes.len(), 1);
    assert_eq!(classes[0].name, "Gain");
    assert_eq!(classes[0].class_id, "4F50454E574156454741494E00000001");
    report["schema"] = json!(2);
    assert!(parse(&report).is_err());
    report["schema"] = json!(1);
    report["module"] = json!(module.with_file_name("another.vst3"));
    assert!(parse(&report).is_err());
    report["module"] = json!(module);
    report["details"]["classes"][1] = report["details"]["classes"][0].clone();
    assert!(parse(&report).is_err());
    report["details"]["classes"] = json!([]);
    assert!(parse(&report).is_err());
}

#[test]
fn input_and_scene_roundtrip_keep_instance_order_state_and_explicit_bypass() {
    let module = std::env::current_dir().unwrap().join("fixture.vst3");
    let entry = json!({"id":"first", "module":module,
        "class_id":"4F50454E574156454741494E00000001", "bypassed":true,
        "state":{"uid":"4F50454E574156454741494E00000001", "plugin_name":"Gain", "state":[0,1,255]}});
    let mut second = entry.clone();
    second["id"] = json!("second");
    second["bypassed"] = json!(false);
    let chain = json!([entry, second]);
    let sources = normalize_sources(json!({"music":{"plugins":chain}})).unwrap();
    assert_eq!(
        normalize_sources(serde_json::to_value(&sources).unwrap()).unwrap(),
        sources
    );
    let patch = SourcePatch::from_value(json!({"plugins":chain})).unwrap();
    assert_eq!(patch.plugins.as_ref().unwrap(), &sources["music"].plugins);
    assert_eq!(
        serde_json::from_value::<SourcePatch>(serde_json::to_value(&patch).unwrap()).unwrap(),
        patch
    );
    assert!(
        SourcePatch::from_value(json!({}))
            .unwrap()
            .plugins
            .is_none()
    );
    assert!(
        SourcePatch::from_value(json!({"plugins":[]}))
            .unwrap()
            .plugins
            .unwrap()
            .is_empty()
    );
    assert!(SourcePatch::from_value(json!({"plugins":null})).is_err());
    let mut duplicate = chain.clone();
    duplicate[1]["id"] = json!("first");
    assert!(normalize_sources(json!({"music":{"plugins":duplicate}})).is_err());
    assert!(SourcePatch::from_value(json!({"plugins":duplicate})).is_err());
    let mut foreign = chain;
    foreign[0]["state"]["uid"] = json!("00000000000000000000000000000000");
    assert!(normalize_sources(json!({"music":{"plugins":foreign}})).is_err());
}
