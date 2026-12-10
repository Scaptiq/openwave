use openwave_runtime::plugins::installed_vst3_bundles;

#[test]
fn installed_bundles_are_listed_without_entering_them() {
    let root = tempfile::tempdir().unwrap();
    let vendor = root.path().join("Vendor");
    std::fs::create_dir_all(vendor.join("Reverb.vst3/Contents/Nested.vst3")).unwrap();
    std::fs::create_dir_all(root.path().join("air.vst3")).unwrap();
    std::fs::write(root.path().join("notes.txt"), b"not a plugin").unwrap();
    let missing = root.path().join("missing");
    let found = installed_vst3_bundles(&[root.path().into(), missing, root.path().into()]);
    let names: Vec<_> = found
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["air.vst3", "Reverb.vst3"]);
}
