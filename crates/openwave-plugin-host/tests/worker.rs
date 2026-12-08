use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn worker(root: &Path, request: &Value, suffix: &str) -> Output {
    let request_path = root.join(format!("request-{suffix}.json"));
    fs::write(&request_path, serde_json::to_vec(request).unwrap()).unwrap();
    Command::new(env!("CARGO_BIN_EXE_openwave-plugin-host"))
        .arg("--request")
        .arg(request_path)
        .arg("--input")
        .arg(root.join("input.f32"))
        .arg("--output")
        .arg(root.join(format!("output-{suffix}.f32")))
        .arg("--report")
        .arg(root.join(format!("report-{suffix}.json")))
        .output()
        .unwrap()
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires OPENWAVE_TEST_VST3 pointing to openwave-plugin-fixture"]
fn capture_flushes_parameters_before_the_first_audio_block() {
    use openwave_plugin_host::chain::ChainRequest;
    use vst3_host::AudioBuffers;

    let module = fs::canonicalize(std::env::var_os("OPENWAVE_TEST_VST3").unwrap()).unwrap();
    let mut request: ChainRequest = serde_json::from_value(json!({
        "sample_rate":48000,"channels":2,"block_size":256,
        "effects":[{
            "id":"gain","module":module,"class_id":"4F50454E574156454741494E00000001",
            "parameters":{"0":0.25}
        }]
    }))
    .unwrap();
    let mut chain = request.load().unwrap();
    chain.start().unwrap();
    let state = chain.capture_state("gain").unwrap().unwrap();
    chain.stop().unwrap();

    request.effects[0].parameters.clear();
    request.effects[0].state = Some(state);
    let mut recalled = request.load().unwrap();
    recalled.start().unwrap();
    let mut buffers = AudioBuffers::new(2, 2, 256, 48000.);
    buffers
        .inputs
        .iter_mut()
        .for_each(|channel| channel.fill(0.25));
    recalled.process(&mut buffers).unwrap();
    assert!(
        buffers
            .outputs
            .iter()
            .flatten()
            .all(|sample| *sample == 0.0625)
    );
    recalled.stop().unwrap();
}

#[test]
#[ignore = "requires OPENWAVE_TEST_VST3 pointing to openwave-plugin-fixture"]
fn live_sized_chain_blocks_resume_after_silence_without_stale_output() {
    use openwave_plugin_host::chain::ChainRequest;
    use vst3_host::AudioBuffers;

    let module =
        fs::canonicalize(std::env::var_os("OPENWAVE_TEST_VST3").expect("gain fixture path"))
            .unwrap();
    let request: ChainRequest = serde_json::from_value(json!({
        "sample_rate":48000,"channels":2,"block_size":4096,
        "effects":[
            {"id":"first","module":module,"class_id":"4F50454E574156454741494E00000001","parameters":{"0":0.5}},
            {"id":"second","module":module,"class_id":"4F50454E574156454741494E00000001","parameters":{"0":0.5}}
        ]
    })).unwrap();
    let mut chain = request.load().unwrap();
    let mut buffers = AudioBuffers::new(2, 2, 4096, 48000.0);
    chain.start().unwrap();
    // Exercise repeated short live blocks rather than only full offline blocks
    // and one final tail. Silence flags must not latch across either transition.
    for cycle in 0..800 {
        let frames = [256, 128, 512, 17][cycle % 4];
        let audible = (400..600).contains(&cycle) || cycle >= 700;
        buffers.block_size = frames;
        for channel in 0..2 {
            let input = if audible {
                if channel == 0 { 0.25 } else { -0.125 }
            } else {
                0.0
            };
            buffers.inputs[channel][..frames].fill(input);
            buffers.outputs[channel][..frames].fill(f32::NAN);
        }
        chain.process(&mut buffers).unwrap();
        for channel in 0..2 {
            let expected = if audible {
                if channel == 0 { 0.0625 } else { -0.03125 }
            } else {
                0.0
            };
            assert!(
                buffers.outputs[channel][..frames]
                    .iter()
                    .all(|sample| *sample == expected),
                "cycle {cycle}, channel {channel}, frames {frames}"
            );
        }
    }
    chain.stop().unwrap();
}

#[test]
#[ignore = "requires OPENWAVE_TEST_VST3 pointing to openwave-plugin-fixture"]
fn real_vst3_gain_processes_stereo_and_rejects_mismatched_state() {
    let module =
        fs::canonicalize(std::env::var_os("OPENWAVE_TEST_VST3").expect("gain fixture path"))
            .unwrap();
    let root = tempfile::tempdir().unwrap();
    let inspected = openwave_plugin_host::inspect(
        &module,
        Path::new(env!("CARGO_BIN_EXE_openwave-plugin-probe")),
        std::time::Duration::from_secs(10),
    )
    .unwrap();
    assert!(
        inspected
            .details
            .classes
            .iter()
            .any(|class| class.class_id == "4F50454E574156454741494E00000001")
    );
    assert_eq!(inspected.details.buses.audio_inputs[0].channel_count, 2);
    assert_eq!(inspected.details.buses.audio_outputs[0].channel_count, 2);
    let choices = openwave_core::plugins::decode_inspection(
        &serde_json::to_vec(&inspected).unwrap(),
        &module.canonicalize().unwrap(),
    )
    .unwrap();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].class_id, "4F50454E574156454741494E00000001");
    // One broken module must not suppress a later valid plugin in a scan.
    let scan_root = root.path().join("plugins");
    fs::create_dir(&scan_root).unwrap();
    fs::write(scan_root.join("A-broken.vst3"), b"not a native module").unwrap();
    fs::copy(&module, scan_root.join("Z-gain.vst3")).unwrap();
    let catalog_path = root.path().join("catalog.json");
    let scan = Command::new(env!("CARGO_BIN_EXE_openwave-plugin-scan"))
        .arg("--root")
        .arg(&scan_root)
        .arg("--report")
        .arg(&catalog_path)
        .output()
        .unwrap();
    assert!(
        scan.status.success(),
        "{}",
        String::from_utf8_lossy(&scan.stderr)
    );
    let catalog: Value = serde_json::from_slice(&fs::read(catalog_path).unwrap()).unwrap();
    assert_eq!(catalog["plugins"].as_array().unwrap().len(), 1, "{catalog}");
    assert_eq!(
        catalog["failures"].as_array().unwrap().len(),
        1,
        "{catalog}"
    );
    let samples: Vec<f32> = (0..4099)
        .flat_map(|i| {
            let value = (i as f32 * 0.1).sin() * 0.2;
            [value, -value * 0.5]
        })
        .collect();
    fs::write(
        root.path().join("input.f32"),
        samples
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    let mut request = json!({
        "module": module,
        "class_id": "4F50454E574156454741494E00000001",
        "sample_rate": 48000, "channels": 2, "block_size": 256,
        "parameters": {"0": 0.25}
    });
    let result = worker(root.path(), &request, "gain");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let pcm = fs::read(root.path().join("output-gain.f32")).unwrap();
    assert_eq!(pcm.len(), samples.len() * 4);
    for (actual, input) in pcm.as_chunks::<4>().0.iter().zip(&samples) {
        let actual = f32::from_le_bytes(*actual);
        assert!(
            (actual - input * 0.25).abs() < 1e-6,
            "{actual} != {}",
            input * 0.25
        );
    }
    let report: Value =
        serde_json::from_slice(&fs::read(root.path().join("report-gain.json")).unwrap()).unwrap();
    assert_eq!(report["frames"], 4099);
    assert_eq!(report["state"]["uid"], request["class_id"]);
    request["state"] = report["state"].clone();
    // No parameter override: only opaque processor/controller state can restore
    // the quarter gain in a new worker/plugin instance.
    request["parameters"] = json!({});
    let parameter_request = root.path().join("parameter-request.json");
    fs::write(&parameter_request, serde_json::to_vec(&request).unwrap()).unwrap();
    let parameter_report = root.path().join("parameter-report.json");
    let probe = Command::new(env!("CARGO_BIN_EXE_openwave-plugin-probe"))
        .arg("--request")
        .arg(&parameter_request)
        .arg("--report")
        .arg(&parameter_report)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "{}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let entry = serde_json::from_value(json!({"id":"gain", "module":module,
        "class_id":request["class_id"], "state":request["state"]}))
    .unwrap();
    let parameters = openwave_core::plugins::ParameterReport::decode(
        &fs::read(parameter_report).unwrap(),
        &entry,
    )
    .unwrap();
    let gain = parameters
        .parameters
        .iter()
        .find(|parameter| parameter.id == 0)
        .unwrap();
    assert_eq!(
        gain.value, 0.25,
        "inspection must restore the opaque state before reading values"
    );
    assert_eq!(gain.display.as_deref(), Some("0.25"));
    assert!(!gain.read_only);
    let bias = parameters
        .parameters
        .iter()
        .find(|parameter| parameter.id == 1)
        .unwrap();
    assert_eq!(bias.value, 0.5);
    assert_eq!(
        bias.display.as_deref(),
        Some("0"),
        "native formatting differs from the normalized value"
    );
    assert!(
        parameters
            .parameters
            .iter()
            .find(|parameter| parameter.id == 2)
            .unwrap()
            .read_only
    );
    let mut read_only = request.clone();
    read_only["parameters"] = json!({"2": 0.75});
    let rejected = worker(root.path(), &read_only, "read-only");
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("read-only"));
    assert!(!root.path().join("output-read-only.f32").exists());
    let restored = worker(root.path(), &request, "restored");
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    assert_eq!(
        fs::read(root.path().join("output-restored.f32")).unwrap(),
        pcm
    );
    request["state"]["state"] = json!([1, 2, 3]);
    assert!(
        !worker(root.path(), &request, "corrupt-state")
            .status
            .success()
    );
    assert!(!root.path().join("output-corrupt-state.f32").exists());
    request["state"] = report["state"].clone();
    request["state"]["uid"] = json!("00000000000000000000000000000000");
    let rejected = worker(root.path(), &request, "wrong-class");
    assert!(!rejected.status.success());
    assert!(!root.path().join("output-wrong-class.f32").exists());
    assert!(!root.path().join("report-wrong-class.json").exists());
    // A repeat may not overwrite either completed output.
    request["state"] = report["state"].clone();
    assert!(!worker(root.path(), &request, "gain").status.success());
    assert_eq!(fs::read(root.path().join("output-gain.f32")).unwrap(), pcm);

    let entry = |id: &str, parameters: Value| {
        json!({
            "id": id, "module": module, "class_id": "4F50454E574156454741494E00000001",
            "parameters": parameters
        })
    };
    let chain = json!({"sample_rate":48000,"channels":2,"block_size":256,
        "effects":[entry("attenuate", json!({"0":0.5})), entry("offset", json!({"1":0.6}))]});
    let assert_audio = |suffix: &str, gain: f32, bias: f32| {
        let bytes = fs::read(root.path().join(format!("output-{suffix}.f32"))).unwrap();
        assert_eq!(bytes.len(), samples.len() * 4);
        for (frame, input) in bytes.as_chunks::<4>().0.iter().zip(&samples) {
            let actual = f32::from_le_bytes(*frame);
            assert!(
                (actual - (input * gain + bias)).abs() < 1e-6,
                "{suffix}: {actual}"
            );
        }
    };
    let outcome = worker(root.path(), &chain, "chain");
    assert!(
        outcome.status.success(),
        "{}",
        String::from_utf8_lossy(&outcome.stderr)
    );
    assert_audio("chain", 0.5, 0.1);
    let report: Value =
        serde_json::from_slice(&fs::read(root.path().join("report-chain.json")).unwrap()).unwrap();
    let mut recalled = report["request"].clone();
    assert_eq!(recalled["effects"][0]["id"], "attenuate");
    assert_eq!(recalled["effects"][1]["id"], "offset");
    assert_eq!(recalled["effects"][0]["parameters"], json!({}));
    assert!(
        worker(root.path(), &recalled, "chain-recall")
            .status
            .success()
    );
    assert_audio("chain-recall", 0.5, 0.1);
    recalled["effects"].as_array_mut().unwrap().reverse();
    assert!(
        worker(root.path(), &recalled, "chain-reverse")
            .status
            .success()
    );
    assert_audio("chain-reverse", 0.5, 0.05);
    recalled["effects"][0]["bypassed"] = json!(true);
    recalled["effects"][0]["module"] = json!(root.path().join("missing.vst3"));
    assert!(
        worker(root.path(), &recalled, "chain-bypass")
            .status
            .success()
    );
    assert_audio("chain-bypass", 0.5, 0.0);
    recalled["effects"][0]["bypassed"] = json!(false);
    assert!(
        !worker(root.path(), &recalled, "chain-failed")
            .status
            .success()
    );
    assert!(!root.path().join("output-chain-failed.f32").exists());
    recalled["effects"][0]["bypassed"] = json!(true);
    recalled["effects"][1]["bypassed"] = json!(true);
    assert!(worker(root.path(), &recalled, "chain-dry").status.success());
    assert_audio("chain-dry", 1.0, 0.0);
    recalled["effects"][1]["id"] = recalled["effects"][0]["id"].clone();
    assert!(
        !worker(root.path(), &recalled, "chain-duplicate")
            .status
            .success()
    );
}
