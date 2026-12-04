use openwave_core::soundboard::{Playback, PlaybackMode, library::*};
fn library() -> Library {
    Library {
        categories: vec![Category {
            id: "fun".into(),
            name: "Fun".into(),
        }],
        sounds: vec![Sound {
            id: "horn".into(),
            name: "Air horn".into(),
            category: Some("fun".into()),
            asset: "a".repeat(64),
            image: None,
            frames: 48000,
            playback: Playback {
                mode: PlaybackMode::Overlap,
                start: 100,
                end: 47000,
                fade_in: 100,
                fade_out: 200,
                gain: 0.5,
            },
            shortcut: Some("<Control>h".into()),
        }],
        ..Library::default()
    }
}
#[test]
fn library_roundtrip_preserves_order_settings_and_managed_assets() {
    let original = library();
    assert_eq!(
        Library::decode(&original.encode().unwrap()).unwrap(),
        original
    );
    let mut renamed = original.clone();
    renamed.categories[0].name = "Renamed".into();
    assert_eq!(renamed.category_members(Some("fun")), ["horn"]);
    renamed.remove_category("fun");
    assert_eq!(renamed.category_members(None), ["horn"]);
    assert_eq!(renamed.sounds[0].asset, original.sounds[0].asset);
    assert!(renamed.encode().is_ok());
}
#[test]
fn unsafe_assets_dangling_categories_and_invalid_ranges_are_rejected() {
    let mut value = library();
    value.sounds[0].asset = "../outside.wav".into();
    assert!(value.encode().is_err());
    let mut value = library();
    value.sounds[0].category = Some("missing".into());
    assert!(value.encode().is_err());
    let mut value = library();
    value.sounds[0].playback.end = 48001;
    assert!(value.encode().is_err());
    let mut value = library();
    value.gain = f32::NAN;
    assert!(value.encode().is_err());
    let mut value = library();
    value.schema = 2;
    assert!(value.encode().is_err());
    let mut json = serde_json::to_value(library()).unwrap();
    json["unexpected"] = true.into();
    assert!(Library::decode(&serde_json::to_vec(&json).unwrap()).is_err());
}
#[test]
fn duplicate_identities_and_shortcuts_do_not_load() {
    let mut value = library();
    value.categories.push(value.categories[0].clone());
    assert!(value.encode().is_err());
    let mut value = library();
    value.sounds.push(value.sounds[0].clone());
    assert!(value.encode().is_err());
    value.sounds[1].id = "another".into();
    assert!(value.encode().is_err());
    value.sounds[1].shortcut = None;
    assert!(value.encode().is_ok());
}
