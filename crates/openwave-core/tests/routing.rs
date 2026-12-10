#[test]
fn binding_an_app_to_a_channel_moves_it_from_its_old_channel() {
    use openwave_core::model::{Source, SourceKind, Sources};
    let mut game = Source::new("Game".into(), SourceKind::App);
    game.match_app_names = vec!["Discord".into(), "steam".into()];
    let mut chat = Source::new("Chat".into(), SourceKind::App);
    chat.match_app_names = vec!["firefox".into()];
    let before: Sources = [
        (game.id.clone(), game.clone()),
        (chat.id.clone(), chat.clone()),
    ]
    .into_iter()
    .collect();
    let mut after = before.clone();
    after[&chat.id].match_app_names.push("discord".into());
    openwave_core::routing::move_new_app_bindings(&before, &mut after);
    assert_eq!(after[&game.id].match_app_names, ["steam"]);
    assert_eq!(after[&chat.id].match_app_names, ["firefox", "discord"]);
    // Unchanged duplicates from older configurations are left alone.
    let mut legacy = before.clone();
    legacy[&chat.id].match_app_names.push("steam".into());
    let mut same = legacy.clone();
    openwave_core::routing::move_new_app_bindings(&legacy, &mut same);
    assert_eq!(same, legacy);
}
