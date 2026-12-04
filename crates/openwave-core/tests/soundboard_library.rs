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
fn sound_order_preserves_metadata_other_categories_and_rejects_stale_destinations() {
    let mut value = library();
    for (id, category) in [
        ("outside", None),
        ("second", Some("fun")),
        ("third", Some("fun")),
        ("outside-two", None),
    ] {
        let mut sound = value.sounds[0].clone();
        sound.id = id.into();
        sound.category = category.map(str::to_owned);
        sound.shortcut = None;
        value.sounds.push(sound);
    }
    let original = value.clone();
    value
        .place_sound("third", Some("fun"), Some("horn"))
        .unwrap();
    assert_eq!(
        value.category_members(Some("fun")),
        ["third", "horn", "second"]
    );
    value.place_sound("third", Some("fun"), None).unwrap();
    assert_eq!(
        value.category_members(Some("fun")),
        ["horn", "second", "third"]
    );
    assert_eq!(value.category_members(None), ["outside", "outside-two"]);
    for sound in &value.sounds {
        assert_eq!(
            Some(sound),
            original.sounds.iter().find(|old| old.id == sound.id)
        );
    }
    let saved = value.clone();
    for (sound, category, before) in [
        ("horn", None, None),
        ("horn", Some("fun"), Some("missing")),
        ("horn", Some("fun"), Some("outside")),
        ("missing", Some("fun"), None),
    ] {
        assert!(value.place_sound(sound, category, before).is_err());
        assert_eq!(value, saved);
    }
    value
        .place_sound("horn", Some("fun"), Some("horn"))
        .unwrap();
    assert_eq!(value, saved);
    assert_eq!(Library::decode(&value.encode().unwrap()).unwrap(), value);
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
