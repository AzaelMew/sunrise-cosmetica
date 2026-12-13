// Publishes this window's own player's shoulder parrots, once per rendered frame (HEAD of
// `finish_render_frame`, like `session_offer.rs`). The client keeps the own player's
// `Player.DATA_SHOULDER_LEFT`/`_RIGHT` in `Remote::own_shoulders` (variant, `None` = no parrot):
// that player is not in the mob index, so `shoulder_parrot.rs`'s HEAD on `remote_mob_data::apply`
// never sees it. Keyed by `Remote::entity_id`, the network id the rest of the mod uses.
fn cosmetica_own_shoulders(game: &crate::game::ClientGame<'_>) -> () {
    let Some(r) = game.client.remote.as_ref() else {
        return;
    };
    let Ok(id) = u32::try_from(r.entity_id) else {
        return;
    };
    let [left, right] = r.own_shoulders;
    mod_cosmetica::equipment::publish_shoulders(id, left.is_some(), right.is_some());
}
