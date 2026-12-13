// HEAD of `remote_mob_data::apply`: the client's one per-entity metadata path, before the
// values are applied. The client keeps `Player.DATA_SHOULDER_LEFT`/`_RIGHT` (19 and 20) only
// for its own player, so a remote player's parrot would be dropped; record it here instead.
// `m.core.id` is the network id every other part of the mod keys on (the mob index is keyed by
// it). One call per SetEntityData batch, and the value is a variant id (0 = no parrot).
fn shoulder_metadata(m: &mut Mob, values: &[(u8, i32, Value)]) -> () {
    for (index, _, value) in values {
        if *index != 19 && *index != 20 {
            continue;
        }
        let Value::Id(variant) = value else {
            continue;
        };
        mod_cosmetica::equipment::publish_shoulder(m.core.id, *index == 19, *variant > 0);
    }
}
