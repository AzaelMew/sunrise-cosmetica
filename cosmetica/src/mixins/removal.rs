// HEAD of `Game::remove_entities`: `ClientboundRemoveEntitiesPacket` carries
// one id or many, and every removal path goes through it (despawn, chunk
// unload, dimension change). Forgetting is an O(1) hash remove per id.
fn forget_removed(ids: &[i32]) -> () {
    for &id in ids {
        if let Ok(id) = u32::try_from(id) {
            mod_cosmetica::equipment::forget(id);
        }
    }
}
