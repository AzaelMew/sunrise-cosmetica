//! Remote players' worn equipment, for the accessories' hide flags, and their shoulder slots.
//!
//! Worn armour now comes with the frame's render state (`HumanoidRenderState`'s
//! `headEquipment`, `chestEquipment`, `legsEquipment` and `feetEquipment`), so [`worn`] reads it
//! while drawing: no packet hook is needed, it is always the frame's own truth, and it covers a
//! menu's copy of a player too.
//!
//! A parrot on a player's shoulder is packet state with no public read (the client keeps the two
//! `Player.DATA_SHOULDER_*` slots), so two mixin helpers publish them here: another player's from
//! a HEAD on `remote_mob_data::apply` (`src/mixins/shoulder_parrot.rs`, which only sees entities in
//! the mob index), and this window's own player's from the client's `own_shoulders`, read once per
//! frame (`src/mixins/own_shoulders.rs`). The client also fires `entity_leave_level` for every
//! entity it drops, which is where [`forget`] is called from.
//!
//! The map has its own small mutex, never the big store lock: the helper runs inside packet
//! handling, which must not wait on a draw that holds the store. `Store::remote_equipment` is a
//! per-tick snapshot of this map taken by `read_entities`, the way `Store::entities` is.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock};

use mod_api::{ClientHost, EntityRenderState, ItemKey};

/// Re-exported so the mixin helper can build one without the private `store` module.
pub use crate::store::EntityEquipment;

/// What packets have told us about every entity's shoulders.
fn equipment() -> MutexGuard<'static, HashMap<u32, EntityEquipment>> {
    static MAP: OnceLock<Mutex<HashMap<u32, EntityEquipment>>> = OnceLock::new();
    lock(MAP.get_or_init(Default::default))
}

/// Every elytra's key in this load's item table (`minecraft:elytra` and a mod's `othermod:elytra`).
/// A draw callback has no host to resolve them with, so they are resolved once from
/// `client_tick_post` and dropped on a resource reload.
fn elytra_keys() -> MutexGuard<'static, Vec<ItemKey>> {
    static KEYS: Mutex<Vec<ItemKey>> = Mutex::new(Vec::new());
    lock(&KEYS)
}

fn lock<T>(mutex: &'static Mutex<T>) -> MutexGuard<'static, T> {
    match mutex.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Resolve the elytra keys from the item table; a no-op once they are known. The table is empty
/// until it completes, and vanilla's elytra is always in it, so an empty list means "not yet".
pub fn resolve_elytra(host: &dyn ClientHost) {
    let mut keys = elytra_keys();
    if !keys.is_empty() {
        return;
    }
    *keys = host.item_keys().into_iter().filter(|k| k.id(host).is_some_and(is_elytra)).collect();
}

/// `minecraft:elytra` and any other namespace's elytra (`mod:elytra`); a plain
/// `ends_with("elytra")` would also take a hypothetical `minecraft:not_an_elytra`.
fn is_elytra(id: &str) -> bool {
    id.rsplit_once(':').is_some_and(|(_, path)| path == "elytra")
}

/// Drop the resolved elytra keys; the next `client_tick_post` resolves them again.
pub fn clear_keys() {
    elytra_keys().clear();
}

/// Which armour slots this frame's `state` carries (`HumanoidAccessoriesLayer.canRenderAccessory`:
/// `hasItemInSlot` per slot; an elytra is a chest item whose id path is `elytra`, as the only
/// chest item in 26.3 that draws wings is `minecraft:elytra`).
pub fn worn(state: &EntityRenderState) -> EntityEquipment {
    let chest = state.chest_equipment();
    EntityEquipment {
        head: state.head_equipment().is_some(),
        chest: chest.is_some(),
        elytra: chest.is_some_and(|s| elytra_keys().contains(&s.item())),
        legs: state.legs_equipment().is_some(),
        feet: state.feet_equipment().is_some(),
        ..EntityEquipment::default()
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

/// Both of this window's own player's shoulders at once, as the client keeps them
/// (`own_shoulders`): its metadata never reaches `remote_mob_data::apply`, which runs only for
/// entities in the mob index, so the per-frame helper publishes it from there instead.
pub fn publish_shoulders(entity: u32, left: bool, right: bool) {
    let mut map = equipment();
    let entry = map.entry(entity).or_default();
    entry.parrot_left = left;
    entry.parrot_right = right;
}

/// The entity left the level (server removal, or the whole level went away).
pub fn forget(entity: u32) {
    equipment().remove(&entity);
}

/// A new level: nothing in the old one is on screen any more.
pub fn clear() {
    equipment().clear();
}

/// What packets have said about `entity`'s shoulders, if anything.
pub fn get(entity: u32) -> Option<EntityEquipment> {
    equipment().get(&entity).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shoulder_metadata_survives_other_updates_and_clears() {
        let id = 0xFFFF_0001;
        publish_shoulder(id, true, true);
        assert_eq!(get(id), Some(EntityEquipment { parrot_left: true, ..Default::default() }));
        // A second packet for the other shoulder keeps the first.
        publish_shoulder(id, false, true);
        let eq = get(id).expect("published");
        assert!(eq.parrot_left && eq.parrot_right);
        // A parrot that left clears just its own side.
        publish_shoulder(id, true, false);
        assert!(!get(id).expect("published").parrot_left);
        assert!(get(id).expect("published").parrot_right);
        forget(id);
        assert!(get(id).is_none());
    }

    // Each test uses its own id and never calls `clear()`: the tests share the one global map and
    // run in parallel, so wiping it would race with the others.

    #[test]
    fn own_shoulders_are_set_together() {
        let id = 0xFFFF_0002;
        publish_shoulders(id, false, true);
        assert_eq!(get(id), Some(EntityEquipment { parrot_right: true, ..Default::default() }));
        publish_shoulders(id, true, false);
        assert_eq!(get(id), Some(EntityEquipment { parrot_left: true, ..Default::default() }));
        forget(id);
        assert!(get(id).is_none());
    }

    #[test]
    fn elytra_ids_in_any_namespace() {
        assert!(is_elytra("minecraft:elytra"));
        assert!(is_elytra("othermod:elytra"));
        assert!(!is_elytra("minecraft:not_an_elytra"));
        assert!(!is_elytra("minecraft:elytra_wing"));
        assert!(!is_elytra("elytra"));
    }
}
