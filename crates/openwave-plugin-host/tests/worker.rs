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

#[test]
#[ignore = "requires OPENWAVE_TEST_VST3 pointing to the vst3 0.3.0 gain example"]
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
            .any(|class| class.class_id == "6E33225254224A00AA69301AF318797D")
    );
    assert_eq!(inspected.details.buses.audio_inputs[0].channel_count, 2);
    assert_eq!(inspected.details.buses.audio_outputs[0].channel_count, 2);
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
        "class_id": "6E33225254224A00AA69301AF318797D",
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
    // The upstream gain example has no persistent parameter bytes. Restore the
    // explicit parameter override too; this is not proof of opaque DSP recall.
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
    request["state"]["uid"] = json!("00000000000000000000000000000000");
    let rejected = worker(root.path(), &request, "wrong-class");
    assert!(!rejected.status.success());
    assert!(!root.path().join("output-wrong-class.f32").exists());
    assert!(!root.path().join("report-wrong-class.json").exists());
    // A repeat may not overwrite either completed output.
    request["state"] = report["state"].clone();
    assert!(!worker(root.path(), &request, "gain").status.success());
    assert_eq!(fs::read(root.path().join("output-gain.f32")).unwrap(), pcm);
}
