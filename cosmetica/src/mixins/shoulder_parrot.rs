// HEAD of `Game::apply_set_entity_data_entry`, before the entry is applied.
// The client keeps `Player.DATA_SHOULDER_LEFT`/`_RIGHT` (19 and 20) only for
// its own player, so a remote player's parrot would be dropped; record it here
// instead. One entry per call, and the value is a variant id (0 = no parrot).
fn shoulder_metadata(id: i32, entry: &(u8, i32, Value)) -> () {
    let (index, _, value) = entry;
    if *index != 19 && *index != 20 {
        return;
    }
    let Value::Id(variant) = value else {
        return;
    };
    let Ok(entity) = u32::try_from(id) else {
        return;
    };
    mod_cosmetica::equipment::publish_shoulder(entity, *index == 19, *variant > 0);
}
