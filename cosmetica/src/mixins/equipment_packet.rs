// HEAD of `Game::apply_set_equipment_packet`: one call per
// `ClientboundSetEquipmentPacket`, the only path a remote player's or mob's
// worn stack arrives by. The packet carries just the slots that changed, so
// each is merged into the published entry; the body then applies it as usual.
// (The body uses `matches!`, which the build refuses for body hooks.)
fn publish_equipment(game: &Game<'_>, p: &play::SetEquipment) -> () {
    let Ok(id) = u32::try_from(p.id) else {
        return;
    };
    // The handler itself drops the packet for an entity it does not know.
    if game.remote.is_none() || game.mob_index.get_ref(&game.mobs, id).is_none() {
        return;
    }
    for (slot, stack) in &p.slots {
        let name = stack.as_ref().map(|s| game.item_name(s.item));
        mod_cosmetica::equipment::publish_slot(id, *slot, name.as_deref());
    }
}
