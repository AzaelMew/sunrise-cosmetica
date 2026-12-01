//! Remote players' worn equipment, published by the game-crate mixin helpers.
//!
//! The public mod API reads equipment only for this window's own player
//! (`LivingRef::with_equipment`), so a helmet on anyone else was invisible to
//! the accessory hide flags. Three mixins fill this map instead:
//!
//! * `Game::apply_set_equipment_packet` (RETURN) publishes the eight slots of
//!   the entity the packet named, after the game applied it;
//! * `Game::apply_set_entity_data_entry` (HEAD) records the two shoulder
//!   (`Player.DATA_SHOULDER_LEFT`/`_RIGHT`) slots, which the client keeps only
//!   for its own player — a remote player's parrot is dropped otherwise;
//! * `Game::remove_entities` (HEAD) forgets every id the server removed.
//!
//! The map has its own small mutex, never the big store lock: the helpers run
//! inside packet handling, which must not wait on a draw that holds the store.
//! `Store::remote_equipment` is a per-tick snapshot of this map taken by
//! `read_entities`, the way `Store::entities` is.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Re-exported so the mixin helpers can build one without the private `store` module.
pub use crate::store::EntityEquipment;

/// The equipment of every entity a packet has told us about.
fn equipment() -> MutexGuard<'static, HashMap<u32, EntityEquipment>> {
    static MAP: OnceLock<Mutex<HashMap<u32, EntityEquipment>>> = OnceLock::new();
    let mutex = MAP.get_or_init(Default::default);
    match mutex.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Which slots four armour item ids fill (`HumanoidAccessoriesLayer.canRenderAccessory`:
/// `hasItemInSlot` per slot, elytra from the chest item's wings layer — approximated by
/// the `:elytra` item id, the only chest item in 26.3 with that layer).
pub fn slots(
    head: Option<&str>,
    chest: Option<&str>,
    legs: Option<&str>,
    feet: Option<&str>,
) -> EntityEquipment {
    EntityEquipment {
        head: head.is_some(),
        chest: chest.is_some(),
        elytra: chest.is_some_and(is_elytra),
        legs: legs.is_some(),
        feet: feet.is_some(),
        ..EntityEquipment::default()
    }
}

/// `minecraft:elytra` and any other namespace's elytra (`mod:elytra`); a plain
/// `ends_with("elytra")` would also take a hypothetical `minecraft:not_an_elytra`.
fn is_elytra(id: &str) -> bool {
    id.rsplit_once(':').is_some_and(|(_, path)| path == "elytra")
}

/// Replace everything known about `entity`: the packet handler reads the whole
/// eight-slot equipment, so a slot that went empty clears its flag here too.
pub fn publish(entity: u32, slots: EntityEquipment) {
    let mut map = equipment();
    let parrot = map.get(&entity).map(|e| (e.parrot_left, e.parrot_right));
    let mut entry = slots;
    if let Some((left, right)) = parrot {
        // Shoulder metadata is a different packet and arrives on its own.
        entry.parrot_left = left;
        entry.parrot_right = right;
    }
    map.insert(entity, entry);
}

/// A packet reported one slot (`ClientboundSetEquipmentPacket` sends only what changed):
/// `slot` is the `EquipmentSlot` ordinal, main hand (0) to saddle (7). Slots the mod does
/// not draw are ignored, and a `None` stack clears the slot's flag.
pub fn publish_slot(entity: u32, slot: u8, item: Option<&str>) {
    let mut map = equipment();
    let entry = map.entry(entity).or_default();
    match slot {
        2 => entry.feet = item.is_some(),
        3 => entry.legs = item.is_some(),
        4 => {
            entry.chest = item.is_some();
            entry.elytra = item.is_some_and(is_elytra);
        }
        5 => entry.head = item.is_some(),
        _ => {}
    }
}

/// A parrot landed on (`present`) or left one of `entity`'s shoulders
/// (`Player.DATA_SHOULDER_LEFT`/`_RIGHT`, variant id 0 = empty).
pub fn publish_shoulder(entity: u32, left: bool, present: bool) {
    let mut map = equipment();
    let entry = map.entry(entity).or_default();
    if left {
        entry.parrot_left = present;
    } else {
        entry.parrot_right = present;
    }
}

/// The entity left the level (server removal, or the whole level went away).
pub fn forget(entity: u32) {
    equipment().remove(&entity);
}

/// A new level: nothing in the old one is on screen any more.
pub fn clear() {
    equipment().clear();
}

/// The last equipment published for `entity`, if any packet has said.
pub fn get(entity: u32) -> Option<EntityEquipment> {
    equipment().get(&entity).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_reads_the_armour_ids() {
        let eq = slots(Some("minecraft:diamond_helmet"), None, None, Some("minecraft:boots"));
        assert!(eq.head && !eq.chest && !eq.elytra && !eq.legs && eq.feet);
        let eq = slots(None, Some("minecraft:netherite_chestplate"), None, None);
        assert!(eq.chest && !eq.elytra);
        let eq = slots(None, Some("minecraft:elytra"), None, None);
        assert!(eq.chest && eq.elytra);
        // Namespaced elytras from a mod, and near-misses that are not one.
        assert!(is_elytra("othermod:elytra"));
        assert!(!is_elytra("minecraft:not_an_elytra"));
        assert!(!is_elytra("minecraft:elytra_wing"));
    }

    #[test]
    fn publish_keeps_shoulders_that_came_from_metadata() {
        let id = 0xFFFF_0001;
        publish(id, slots(None, Some("minecraft:elytra"), None, None));
        publish_shoulder(id, true, true);
        let eq = get(id).expect("published");
        assert!(eq.chest && eq.elytra && eq.parrot_left && !eq.parrot_right);
        // A later equipment packet keeps the shoulder state.
        publish(id, slots(Some("minecraft:iron_helmet"), None, None, None));
        let eq = get(id).expect("published");
        assert!(eq.head && !eq.chest && !eq.elytra && eq.parrot_left);
        forget(id);
        assert!(get(id).is_none());
    }

    #[test]
    fn a_slot_packet_merges_and_clears_one_slot() {
        let id = 0xFFFF_0003;
        publish_slot(id, 5, Some("minecraft:diamond_helmet"));
        publish_slot(id, 4, Some("minecraft:elytra"));
        let eq = get(id).expect("published");
        assert!(eq.head && eq.chest && eq.elytra && !eq.legs);
        // A later packet that empties the helmet only clears the head.
        publish_slot(id, 5, None);
        let eq = get(id).expect("published");
        assert!(!eq.head && eq.chest && eq.elytra);
        // Hands, body and saddle are not read.
        publish_slot(id, 0, Some("minecraft:stick"));
        publish_slot(id, 6, Some("minecraft:wolf_armor"));
        assert_eq!(get(id), Some(EntityEquipment { chest: true, elytra: true, ..Default::default() }));
        forget(id);
    }

    #[test]
    fn shoulder_metadata_before_equipment_keeps_both() {
        let id = 0xFFFF_0002;
        publish_shoulder(id, false, true);
        assert_eq!(get(id), Some(EntityEquipment { parrot_right: true, ..Default::default() }));
        publish(id, slots(Some("minecraft:iron_helmet"), None, None, None));
        let eq = get(id).expect("published");
        assert!(eq.head && eq.parrot_right && !eq.parrot_left);
        publish_shoulder(id, false, false);
        assert!(!get(id).expect("published").parrot_right);
        forget(id);
    }
}
