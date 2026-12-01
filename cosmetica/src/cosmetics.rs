//! `PlayerResponse`/`Outfit` → [`PlayerCosmetics`], following spec §3.6 exactly.
//!
//! Every rule here is a line-for-line port of `cosmetica-core`:
//! * [`from_response`] — `api/PlayerCosmetics.java:170-185`;
//! * [`from_user`] — `api/PlayerCosmetics.java:39-84` (constructor) + `:192-194`;
//! * [`from_outfit`] — `api/OutfitCosmetics.java:37-71,108-120`;
//! * lore text formatting — `api/NametagConfig.java:82-95`;
//! * hide-mask flags — `api/Accessory.java:120-139,187`;
//! * frame/tick clamping — `api/texture/CosmeticaTexture.java:684-692`, spec §4.2.
//!
//! The Java code `assert`s (and therefore NPEs on bad input) where the response
//! contradicts `isUser`; this port never panics — it degrades to an empty cosmetics
//! set instead, matching the "no panics on bad input" rule in `ARCHITECTURE.md`.
//!
//! Note: [`AccessoryInstance::offset`] is the **raw wire offset** (16ths of a block).
//! The attachment-relative shift of spec §6.2 (`Accessory.attachmentTransform`) is
//! applied by `model.rs`, which owns all accessory transform maths.

use crate::api::{
    Accessory, AnimatedTextureCosmetic, CosmeticaPlayer, CosmeticaUser, ExternalCape, Icon, Lore,
    Outfit, OutfitAccessory, PlayerResponse,
};

/// Hide the accessory when a head item is equipped (`api/Accessory.java:122`).
pub const HIDE_WITH_HELMET: u32 = 0x01;
/// Hide when chest equipment (non-elytra) is equipped (`api/Accessory.java:123`).
pub const HIDE_WITH_CHESTPLATE: u32 = 0x02;
/// Hide when leggings are equipped (`api/Accessory.java:124`).
pub const HIDE_WITH_LEGGINGS: u32 = 0x04;
/// Hide when boots are equipped (`api/Accessory.java:125`).
pub const HIDE_WITH_BOOTS: u32 = 0x08;
/// Hide when a cape renders and there is no elytra (`api/Accessory.java:126`).
pub const HIDE_WITH_CLOAK: u32 = 0x10;
/// Hide when the elytra/wings layer is present (`api/Accessory.java:127`).
pub const HIDE_WITH_ELYTRA: u32 = 0x20;
/// Hide when a parrot occupies the relevant shoulder (`api/Accessory.java:128`).
pub const HIDE_WITH_PARROT: u32 = 0x40;

/// Vanilla `ModelPart` an accessory hangs off (spec §6.1,
/// `render/HumanoidAccessoriesLayer.java:94-141`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Attachment {
    Head,
    Body,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

impl Attachment {
    /// Parse the wire string. `None` for unknown values — the accessory is skipped,
    /// exactly like Java's `UNKNOWN_DEFAULT_OPEN_API` handling
    /// (`render/HumanoidAccessoriesLayer.java:135-140`).
    pub fn from_api(value: &str) -> Option<Attachment> {
        match value {
            "head" => Some(Attachment::Head),
            "body" => Some(Attachment::Body),
            "left_arm" => Some(Attachment::LeftArm),
            "right_arm" => Some(Attachment::RightArm),
            "left_leg" => Some(Attachment::LeftLeg),
            "right_leg" => Some(Attachment::RightLeg),
            _ => None,
        }
    }

    /// The wire string (`Accessory.AttachmentEnum` lowercase form).
    pub fn as_api_str(self) -> &'static str {
        match self {
            Attachment::Head => "head",
            Attachment::Body => "body",
            Attachment::LeftArm => "left_arm",
            Attachment::RightArm => "right_arm",
            Attachment::LeftLeg => "left_leg",
            Attachment::RightLeg => "right_leg",
        }
    }

    /// Whether this attachment is one of the arms (slim-arm shift, §6.1).
    pub fn is_arm(self) -> bool {
        matches!(self, Attachment::LeftArm | Attachment::RightArm)
    }

    /// Whether this attachment is one of the legs.
    pub fn is_leg(self) -> bool {
        matches!(self, Attachment::LeftLeg | Attachment::RightLeg)
    }
}

/// A static-or-animated image cosmetic: cloak, elytra or nametag icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCosmetic {
    /// Cosmetic id (`AnimatedTextureCosmetic.id`, or the external cape's id).
    pub id: String,
    /// Display name (`name` on the wire; an external cape's service name when it has none).
    pub name: String,
    /// Absolute `https://` texture URL (PNG/WebP/GIF).
    pub texture_url: String,
    /// Vertical tile count, always `>= 1` (spec §4.2).
    pub frames: u32,
    /// Ticks per frame, always `>= 1` (1 tick = 50 ms).
    pub ticks_per_frame: u32,
}

impl ImageCosmetic {
    /// Cloak/elytra from an outfit or user (`api/ImageCosmetic.java:117-125`).
    /// Skipped when the texture URL is missing — Java would NPE on it.
    pub fn from_animated(cosmetic: &AnimatedTextureCosmetic) -> Option<Self> {
        let texture_url = non_empty(&cosmetic.texture)?;
        Some(Self {
            id: cosmetic.id.clone().unwrap_or_default(),
            name: cosmetic.name.clone().unwrap_or_default(),
            texture_url,
            frames: frame_count(cosmetic.frames),
            ticks_per_frame: frame_count(cosmetic.ticks_per_frame),
        })
    }

    /// Cape from an external cape service (`api/ImageCosmetic.java:132-147`).
    /// `frames`/`ticksPerFrame` come straight from the service record.
    pub fn from_external_cape(cape: &ExternalCape) -> Option<Self> {
        let texture_url = non_empty(&cape.texture)?;
        Some(Self {
            id: cape.id.clone().unwrap_or_default(),
            name: cape.name.clone().or_else(|| cape.service_name.clone()).unwrap_or_default(),
            texture_url,
            frames: frame_count(cape.frames),
            ticks_per_frame: frame_count(cape.ticks_per_frame),
        })
    }

    /// Nametag icon (`api/ImageCosmetic.java:154-172`). Icons without a texture are
    /// skipped (Java throws `IllegalArgumentException` there).
    pub fn from_icon(icon: &Icon) -> Option<Self> {
        let texture_url = non_empty(&icon.texture)?;
        Some(Self {
            id: icon.id.clone().unwrap_or_default(),
            name: icon.name.clone().unwrap_or_default(),
            texture_url,
            frames: frame_count(icon.frames),
            ticks_per_frame: frame_count(icon.ticks_per_frame),
        })
    }
}

/// One accessory equipped on a player (spec §3.3 + §6).
#[derive(Debug, Clone, PartialEq)]
pub struct AccessoryInstance {
    /// Cosmetic id — the `accessory.id`, **not** the outfit slot uuid
    /// (`api/Accessory.java:82-85`).
    pub id: String,
    pub name: String,
    pub attachment: Attachment,
    /// Block-model JSON URL (`https://cdn.cosmetica.cc/...json`).
    pub model_url: String,
    /// Texture URL for the model.
    pub texture_url: String,
    /// Vertical frame count, `>= 1`.
    pub frames: u32,
    /// Ticks per frame, `>= 1`.
    pub ticks_per_frame: u32,
    /// Whether the model's element rotations are authoritative (passed through to
    /// `model.rs`; core itself only reads it via `Accessory`).
    pub uses_uv_rotations: bool,
    /// **Raw wire offset** in 16ths of a block, relative to the attachment origin.
    /// Spec §6.2's `dy/dx` shift is applied by `model.rs`.
    pub offset: [f32; 3],
    pub mirrored: bool,
    /// Effective hide-mask (`HIDE_WITH_*` bits): the per-outfit flags, unless those are
    /// `-1`, in which case the accessory's own flags apply (`api/Accessory.java:187`).
    pub flags: u32,
}

impl AccessoryInstance {
    /// Build from one outfit slot. Returns `None` (skip, no panic) when the slot is
    /// unusable: no accessory object, an unknown `attachment`, or no model/texture URL.
    pub fn from_outfit_accessory(slot: &OutfitAccessory) -> Option<Self> {
        let accessory: &Accessory = slot.accessory.as_ref()?;

        let attachment = accessory
            .attachment
            .as_deref()
            .and_then(Attachment::from_api)?;

        let model_url = non_empty(&accessory.model)?;
        let texture_url = non_empty(&accessory.texture)?;

        // `flags == -1` on the slot means "no per-outfit override": fall back to the
        // cosmetic's own hide-mask. Never treat -1 as all-bits-set (spec §9 item 4).
        let effective_flags = slot.effective_flags().unwrap_or(0);

        Some(Self {
            id: accessory.id.clone().unwrap_or_default(),
            name: accessory.name.clone().unwrap_or_default(),
            attachment,
            model_url,
            texture_url,
            frames: frame_count(accessory.frames),
            ticks_per_frame: frame_count(accessory.ticks_per_frame),
            uses_uv_rotations: accessory.uses_uv_rotations,
            offset: offset3(&slot.offset),
            mirrored: slot.mirrored,
            flags: effective_flags.max(0) as u32,
        })
    }

    /// Whether `HIDE_WITH_HELMET` (or any given bit) is set.
    pub fn hides_with(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }
}

/// A single lore line rendered above the nametag (spec §3.6, §7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoreLine {
    /// `lore.formatted` with every `&` replaced by `§` (U+00A7)
    /// (`api/NametagConfig.java:82-95`).
    pub text: String,
    /// Service icon shown before the text, if any.
    pub icon_url: Option<String>,
}

impl LoreLine {
    /// From the API `Lore` object.
    pub fn from_lore(lore: &Lore) -> Self {
        let text = lore
            .formatted
            .as_deref()
            .unwrap_or_default()
            .replace('&', "\u{a7}");
        Self {
            text,
            icon_url: non_empty(&lore.icon_url),
        }
    }
}

/// Everything the renderer/nametag layer needs for one player (spec §3.6).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerCosmetics {
    /// Equipped outfit, when the player has one.
    pub outfit_id: Option<String>,
    pub outfit_name: Option<String>,
    /// Cape slots. `Some` means "render a cape/elytra".
    pub cloak: Option<ImageCosmetic>,
    pub elytra: Option<ImageCosmetic>,
    pub accessories: Vec<AccessoryInstance>,
    /// Nametag icon.
    pub icon: Option<ImageCosmetic>,
    /// Render the icon at 28 % alpha (offline users get this,
    /// `api/PlayerCosmetics.java:43`, `builtin/manager/SelfCosmeticManager.java:80`).
    pub icon_transparent: bool,
    /// Prefix before the username; the API already includes a trailing space when
    /// needed (`api/PlayerCosmetics.java:192-194`). Core never inserts these itself
    /// (spec §7.1) — the consuming mod does.
    pub prefix: String,
    /// Suffix after the username; already has a leading space when needed.
    pub suffix: String,
    /// Lore line shown above the nametag.
    pub lore: Option<LoreLine>,
    /// "Australian" mode: flips the whole entity (`mixin/cosmetics/LivingEntityRendererMixin.java:59-67`).
    pub upside_down: bool,
    /// `true` when this came from a `CosmeticaUser` (i.e. an actual account).
    pub is_user: bool,
}

impl PlayerCosmetics {
    /// Nothing to render and no nametag decoration.
    pub fn is_empty(&self) -> bool {
        self.outfit_id.is_none()
            && self.cloak.is_none()
            && self.elytra.is_none()
            && self.accessories.is_empty()
            && self.icon.is_none()
            && self.prefix.is_empty()
            && self.suffix.is_empty()
            && self.lore.is_none()
    }
}

/// `PlayerResponse` → [`PlayerCosmetics`] (`api/PlayerCosmetics.java:170-185`).
///
/// * `isUser` → [`from_user`] on the `user` object;
/// * otherwise → the non-user rules with the player's external cape only:
///   `new PlayerCosmetics(null, null, null, externalCape, "", "", false, false)`
///   (`:183`). `online = false` is why non-users get `icon_transparent = true` (they
///   have no icon, so it only matters if a mod supplies one).
///
/// A response whose payload contradicts `isUser` degrades instead of panicking.
pub fn from_response(response: &PlayerResponse) -> PlayerCosmetics {
    if response.is_user {
        match response.user.as_ref() {
            Some(user) => from_user(user),
            None => match response.player.as_ref() {
                Some(player) => from_player(player),
                None => PlayerCosmetics::default(),
            },
        }
    } else {
        match response.player.as_ref() {
            Some(player) => from_player(player),
            None => PlayerCosmetics::default(),
        }
    }
}

/// User record → [`PlayerCosmetics`] (`api/PlayerCosmetics.java:39-84,192-194`).
///
/// Cape rules:
/// * with outfit — cloak = outfit cloak, else the external cape; elytra = outfit
///   elytra, else the external cape iff it `hasElytra` (`:61-69`);
/// * without outfit — cloak/elytra purely from the external cape, elytra iff
///   `hasElytra` (`:79-80`).
///
/// Icon transparency is `!user.online` (`:43`); `prefix`/`suffix` default to `""`
/// when the API sends `null` (`:193`).
pub fn from_user(user: &CosmeticaUser) -> PlayerCosmetics {
    let cape = user
        .external_cape
        .as_ref()
        .and_then(ImageCosmetic::from_external_cape);
    let cape_has_elytra = user.external_cape.as_ref().is_some_and(|c| c.has_elytra);

    let (outfit_id, outfit_name, cloak, elytra, accessories) = match user.outfit.as_deref() {
        Some(outfit) => {
            let cloak = outfit
                .cloak
                .as_ref()
                .and_then(ImageCosmetic::from_animated)
                .or_else(|| cape.clone());
            let elytra = outfit
                .elytra
                .as_ref()
                .and_then(ImageCosmetic::from_animated)
                .or_else(|| cape.clone().filter(|_| cape_has_elytra));
            let accessories = outfit
                .accessories
                .iter()
                .filter_map(AccessoryInstance::from_outfit_accessory)
                .collect();
            (
                outfit.id.clone(),
                outfit.name.clone(),
                cloak,
                elytra,
                accessories,
            )
        }
        None => (
            None,
            None,
            cape.clone(),
            cape.filter(|_| cape_has_elytra),
            Vec::new(),
        ),
    };

    PlayerCosmetics {
        outfit_id,
        outfit_name,
        cloak,
        elytra,
        accessories,
        icon: user.icon.as_ref().and_then(ImageCosmetic::from_icon),
        icon_transparent: !user.online,
        prefix: user.prefix.clone().unwrap_or_default(),
        suffix: user.suffix.clone().unwrap_or_default(),
        lore: user.lore.as_ref().map(LoreLine::from_lore),
        upside_down: user.upside_down,
        is_user: true,
    }
}

/// Outfit → [`PlayerCosmetics`] for armour-stand outfits (`GET /outfits/{id}`,
/// `api/OutfitCosmetics.java:37-71`).
///
/// No external-cape fallback, no icon, no lore, empty nametag, never upside-down
/// (`:108-120`).
pub fn from_outfit(outfit: &Outfit) -> PlayerCosmetics {
    PlayerCosmetics {
        outfit_id: outfit.id.clone(),
        outfit_name: outfit.name.clone(),
        cloak: outfit.cloak.as_ref().and_then(ImageCosmetic::from_animated),
        elytra: outfit
            .elytra
            .as_ref()
            .and_then(ImageCosmetic::from_animated),
        accessories: outfit
            .accessories
            .iter()
            .filter_map(AccessoryInstance::from_outfit_accessory)
            .collect(),
        icon: None,
        icon_transparent: false,
        prefix: String::new(),
        suffix: String::new(),
        lore: None,
        upside_down: false,
        is_user: false,
    }
}

/// Non-user player record: external cape only, empty nametag
/// (`api/PlayerCosmetics.java:183`).
fn from_player(player: &CosmeticaPlayer) -> PlayerCosmetics {
    let cape = player
        .external_cape
        .as_ref()
        .and_then(ImageCosmetic::from_external_cape);
    let cape_has_elytra = player.external_cape.as_ref().is_some_and(|c| c.has_elytra);
    PlayerCosmetics {
        // Non-users get the cape whether or not it can double as an elytra (§3.6);
        // elytra still requires `hasElytra`.
        elytra: cape.clone().filter(|_| cape_has_elytra),
        cloak: cape,
        // Java passes `online = false`, so the (absent) icon would be transparent.
        icon_transparent: true,
        ..PlayerCosmetics::default()
    }
}

/// Java `BigDecimal.intValue()` truncates toward zero; clamp to `>= 1` afterwards
/// (spec §4.2: frame counts are always at least one).
fn frame_count(value: f64) -> u32 {
    if !value.is_finite() || value < 1.0 {
        return 1;
    }
    let truncated = value.trunc();
    if truncated >= u32::MAX as f64 {
        u32::MAX
    } else {
        truncated as u32
    }
}

/// First three wire offset components, missing/NaN components as `0.0`.
fn offset3(values: &[f64]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for (index, slot) in out.iter_mut().enumerate() {
        match values.get(index) {
            Some(raw) if raw.is_finite() => *slot = *raw as f32,
            _ => *slot = 0.0,
        }
    }
    out
}

/// `Some(trimmed)` only for non-empty URLs.
fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn response(value: Value) -> PlayerResponse {
        serde_json::from_value(value).expect("test JSON parses as PlayerResponse")
    }

    fn outfit(value: Value) -> Outfit {
        serde_json::from_value(value).expect("test JSON parses as Outfit")
    }

    fn cape(with_elytra: bool) -> Value {
        json!({
            "id": "cape-1",
            "service": "optifine",
            "serviceName": "OptiFine",
            "dateLoaded": 1789906086560u64,
            "texture": "https://assets.namet.ag/e91/cape.png",
            "hasElytra": with_elytra,
            "frames": 1,
            "ticksPerFrame": 1,
            "name": "Cool Cape",
            "active": true,
            "url": null
        })
    }

    fn accessory_slot(id: &str, attachment: &str, flags: i32, slot_flags: i32) -> Value {
        json!({
            "uuid": format!("slot-{id}"),
            "offset": [1.0, 2.0, 3.0],
            "rawOffset": [1.0, 2.0, 3.0],
            "mirrored": true,
            "flags": slot_flags,
            "accessory": {
                "id": id,
                "name": format!("name-{id}"),
                "flags": flags,
                "frames": 2,
                "ticksPerFrame": 3,
                "usesUvRotations": true,
                "attachment": attachment,
                "texture": format!("https://cdn.cosmetica.cc/{id}.png"),
                "thumbnail": null,
                "model": format!("https://cdn.cosmetica.cc/{id}.json")
            }
        })
    }

    fn user_with(outfit: Option<Value>, cape: Option<Value>, extra: Value) -> PlayerResponse {
        let mut user = json!({
            "type": "user",
            "uuid": "u-1",
            "username": "Tester",
            "slim": false,
            "roles": [],
            "connections": [],
            "online": true,
            "upsideDown": false,
            "prefix": null,
            "suffix": null
        });
        let object = user.as_object_mut().expect("object");
        if let Some(outfit) = outfit {
            object.insert("outfit".into(), outfit);
        }
        if let Some(cape) = cape {
            object.insert("externalCape".into(), cape);
        }
        if let Some(extra) = extra.as_object() {
            for (k, v) in extra {
                object.insert(k.clone(), v.clone());
            }
        }
        response(json!({ "isUser": true, "user": user }))
    }

    fn simple_outfit(
        cloak: Option<Value>,
        elytra: Option<Value>,
        accessories: Vec<Value>,
    ) -> Value {
        json!({
            "id": "outfit-1",
            "name": "My Outfit",
            "public": true,
            "usable": true,
            "skinSlim": false,
            "accessories": accessories,
            "cloak": cloak,
            "elytra": elytra
        })
    }

    fn texture(id: &str, frames: f64, ticks: f64) -> Value {
        json!({
            "id": id,
            "name": id,
            "texture": format!("https://cdn.cosmetica.cc/{id}.png"),
            "flags": 0,
            "frames": frames,
            "ticksPerFrame": ticks,
            "thumbnail": null
        })
    }

    // -- §3.6 branch: user + outfit -----------------------------------------

    #[test]
    fn user_with_outfit_uses_outfit_cape_and_elytra() {
        let resp = user_with(
            Some(simple_outfit(
                Some(texture("cloak-a", 4.0, 2.0)),
                Some(texture("elytra-b", 1.0, 1.0)),
                vec![accessory_slot("acc-1", "body", 8, 8)],
            )),
            Some(cape(true)),
            json!({}),
        );

        let cosmetics = from_response(&resp);
        assert!(cosmetics.is_user);
        assert_eq!(cosmetics.outfit_id.as_deref(), Some("outfit-1"));
        assert_eq!(cosmetics.outfit_name.as_deref(), Some("My Outfit"));

        let cloak = cosmetics
            .cloak
            .as_ref()
            .expect("outfit cloak wins over the external cape");
        assert_eq!(cloak.id, "cloak-a");
        assert_eq!(cloak.frames, 4);
        assert_eq!(cloak.ticks_per_frame, 2);

        let elytra = cosmetics.elytra.as_ref().expect("outfit elytra");
        assert_eq!(elytra.id, "elytra-b");

        assert_eq!(cosmetics.accessories.len(), 1);
        let accessory = &cosmetics.accessories[0];
        assert_eq!(accessory.id, "acc-1");
        assert_eq!(accessory.attachment, Attachment::Body);
        assert_eq!(accessory.offset, [1.0, 2.0, 3.0]);
        assert!(accessory.mirrored);
        assert_eq!(accessory.flags, 8);
        assert!(accessory.hides_with(HIDE_WITH_BOOTS));
        assert_eq!(accessory.frames, 2);
        assert_eq!(accessory.ticks_per_frame, 3);
        assert!(accessory.uses_uv_rotations);

        // online user -> opaque icon, and no icon key at all -> None
        assert!(cosmetics.icon.is_none());
        assert!(!cosmetics.icon_transparent);
        assert_eq!(cosmetics.prefix, "");
        assert_eq!(cosmetics.suffix, "");
        assert!(cosmetics.lore.is_none());
        assert!(!cosmetics.upside_down);
        assert!(!cosmetics.is_empty());
    }

    #[test]
    fn outfit_cape_slot_falls_back_to_external_cape_independently() {
        // Outfit has a cloak but no elytra; the external cape hasElytra -> elytra comes
        // from the cape while the cloak stays the outfit's (Java :61-69).
        let resp = user_with(
            Some(simple_outfit(
                Some(texture("cloak-a", 1.0, 1.0)),
                None,
                vec![],
            )),
            Some(cape(true)),
            json!({}),
        );
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.cloak.as_ref().unwrap().id, "cloak-a");
        assert_eq!(cosmetics.elytra.as_ref().unwrap().id, "cape-1");
    }

    #[test]
    fn outfit_without_elytra_and_cape_without_elytra_has_no_elytra() {
        let resp = user_with(
            Some(simple_outfit(
                Some(texture("cloak-a", 1.0, 1.0)),
                None,
                vec![],
            )),
            Some(cape(false)),
            json!({}),
        );
        let cosmetics = from_response(&resp);
        assert!(cosmetics.cloak.is_some());
        assert!(cosmetics.elytra.is_none());
    }

    // -- §3.6 branch: user without outfit ------------------------------------

    #[test]
    fn user_without_outfit_uses_external_cape_with_elytra() {
        let resp = user_with(None, Some(cape(true)), json!({}));
        let cosmetics = from_response(&resp);
        assert!(cosmetics.is_user);
        assert!(cosmetics.outfit_id.is_none());
        assert!(cosmetics.outfit_name.is_none());
        assert!(cosmetics.accessories.is_empty());
        assert_eq!(cosmetics.cloak.as_ref().unwrap().id, "cape-1");
        assert_eq!(cosmetics.elytra.as_ref().unwrap().id, "cape-1");
    }

    #[test]
    fn user_without_outfit_cape_without_elytra_keeps_cloak_only() {
        let resp = user_with(None, Some(cape(false)), json!({}));
        let cosmetics = from_response(&resp);
        assert!(cosmetics.cloak.is_some());
        assert!(cosmetics.elytra.is_none());
    }

    #[test]
    fn user_without_outfit_or_cape_has_nothing() {
        let resp = user_with(None, None, json!({}));
        let cosmetics = from_response(&resp);
        assert!(cosmetics.is_empty());
        assert!(cosmetics.is_user);
    }

    // -- §3.6 branch: non-user ----------------------------------------------

    #[test]
    fn non_user_gets_cape_regardless_of_has_elytra() {
        let resp = response(json!({
            "isUser": false,
            "player": {
                "type": "player",
                "uuid": "p-1",
                "username": "Notch",
                "skin": "https://textures.minecraft.net/texture/x",
                "slim": false,
                "externalCape": cape(false)
            }
        }));
        let cosmetics = from_response(&resp);
        assert!(!cosmetics.is_user);
        assert!(cosmetics.outfit_id.is_none());
        assert_eq!(cosmetics.cloak.as_ref().unwrap().id, "cape-1");
        // no hasElytra -> no elytra even though the cape exists
        assert!(cosmetics.elytra.is_none());
        // Java's 8-arg constructor passes online = false (PlayerCosmetics.java:183)
        assert!(cosmetics.icon_transparent);
        assert!(cosmetics.icon.is_none());
        assert_eq!(cosmetics.prefix, "");
        assert_eq!(cosmetics.suffix, "");
        assert!(cosmetics.lore.is_none());
        assert!(!cosmetics.upside_down);
        assert!(cosmetics.accessories.is_empty());
    }

    #[test]
    fn non_user_with_elytra_cape_gets_both() {
        let resp = response(json!({
            "isUser": false,
            "player": { "uuid": "p-1", "username": "Notch", "externalCape": cape(true) }
        }));
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.cloak.as_ref().unwrap().id, "cape-1");
        assert_eq!(cosmetics.elytra.as_ref().unwrap().id, "cape-1");
    }

    #[test]
    fn non_user_without_cape_is_empty() {
        let resp = response(json!({
            "isUser": false,
            "player": { "uuid": "p-1", "username": "Notch", "slim": true }
        }));
        let cosmetics = from_response(&resp);
        assert!(cosmetics.is_empty());
        assert!(cosmetics.cloak.is_none());
        assert!(cosmetics.elytra.is_none());
    }

    #[test]
    fn contradictory_payload_does_not_panic() {
        // isUser true but no user object; and a wholly empty body.
        let resp = response(json!({ "isUser": true }));
        assert!(from_response(&resp).is_empty());

        let resp = response(json!({}));
        assert!(from_response(&resp).is_empty());
    }

    // -- flags --------------------------------------------------------------

    #[test]
    fn negative_one_flags_inherit_the_accessory_mask() {
        let resp = user_with(
            Some(simple_outfit(
                None,
                None,
                vec![accessory_slot(
                    "inherit",
                    "head",
                    HIDE_WITH_PARROT as i32,
                    -1,
                )],
            )),
            None,
            json!({}),
        );
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.accessories[0].flags, HIDE_WITH_PARROT);
    }

    #[test]
    fn per_outfit_flags_override_the_accessory_mask() {
        // Slot flags 0 = "no hides at all", even though the accessory says helmet+cloak.
        let accessory_flags = (HIDE_WITH_HELMET | HIDE_WITH_CLOAK) as i32;
        let resp = user_with(
            Some(simple_outfit(
                None,
                None,
                vec![accessory_slot("override", "body", accessory_flags, 0)],
            )),
            None,
            json!({}),
        );
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.accessories[0].flags, 0);
        assert!(!cosmetics.accessories[0].hides_with(HIDE_WITH_HELMET));
    }

    #[test]
    fn flag_bit_values_match_java() {
        assert_eq!(HIDE_WITH_HELMET, 0x01);
        assert_eq!(HIDE_WITH_CHESTPLATE, 0x02);
        assert_eq!(HIDE_WITH_LEGGINGS, 0x04);
        assert_eq!(HIDE_WITH_BOOTS, 0x08);
        assert_eq!(HIDE_WITH_CLOAK, 0x10);
        assert_eq!(HIDE_WITH_ELYTRA, 0x20);
        assert_eq!(HIDE_WITH_PARROT, 0x40);
    }

    // -- skip rules ---------------------------------------------------------

    #[test]
    fn unknown_attachment_is_skipped() {
        let resp = user_with(
            Some(simple_outfit(
                None,
                None,
                vec![
                    accessory_slot("good", "body", 0, 0),
                    accessory_slot("tail", "tail", 0, 0),
                    accessory_slot("caps", "HEAD", 0, 0),
                ],
            )),
            None,
            json!({}),
        );
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.accessories.len(), 1);
        assert_eq!(cosmetics.accessories[0].id, "good");
        assert!(Attachment::from_api("tail").is_none());
        assert_eq!(Attachment::from_api("left_arm"), Some(Attachment::LeftArm));
        assert_eq!(Attachment::LeftLeg.as_api_str(), "left_leg");
    }

    #[test]
    fn accessory_without_model_or_texture_is_skipped() {
        let mut slot = accessory_slot("broken", "body", 0, 0);
        slot["accessory"]["texture"] = Value::Null;
        let mut no_model = accessory_slot("no-model", "body", 0, 0);
        no_model["accessory"]["model"] = json!("");

        let resp = user_with(
            Some(simple_outfit(None, None, vec![slot, no_model])),
            None,
            json!({}),
        );
        assert!(from_response(&resp).accessories.is_empty());
    }

    #[test]
    fn slot_without_accessory_object_is_skipped() {
        let resp = user_with(
            Some(simple_outfit(
                None,
                None,
                vec![json!({"uuid": "x", "flags": 0})],
            )),
            None,
            json!({}),
        );
        assert!(from_response(&resp).accessories.is_empty());
    }

    // -- nametag ------------------------------------------------------------

    #[test]
    fn offline_user_gets_transparent_icon() {
        let resp = user_with(
            None,
            None,
            json!({
                "online": false,
                "icon": texture("icon-1", 1.0, 5.0)
            }),
        );
        let cosmetics = from_response(&resp);
        let icon = cosmetics.icon.expect("icon parsed");
        assert_eq!(icon.id, "icon-1");
        assert_eq!(icon.frames, 1);
        assert_eq!(icon.ticks_per_frame, 5);
        assert!(cosmetics.icon_transparent, "!online -> 28% alpha icon");
    }

    #[test]
    fn prefix_suffix_and_upside_down_come_from_the_user() {
        let resp = user_with(
            None,
            None,
            json!({ "prefix": "[VIP] ", "suffix": " the Great", "upsideDown": true }),
        );
        let cosmetics = from_response(&resp);
        assert_eq!(cosmetics.prefix, "[VIP] ");
        assert_eq!(cosmetics.suffix, " the Great");
        assert!(cosmetics.upside_down);
    }

    #[test]
    fn lore_ampersands_become_section_signs() {
        let resp = user_with(
            None,
            None,
            json!({
                "lore": {
                    "type": "connection",
                    "service": "github",
                    "content": "valoeghese",
                    "color": "white",
                    "formatted": "&fvaloeghese &7| &bdev",
                    "iconUrl": "https://cdn.cosmetica.cc/static/connection/github.png"
                }
            }),
        );
        let cosmetics = from_response(&resp);
        let lore = cosmetics.lore.expect("lore");
        assert_eq!(lore.text, "\u{a7}fvaloeghese \u{a7}7| \u{a7}bdev");
        assert_eq!(
            lore.icon_url.as_deref(),
            Some("https://cdn.cosmetica.cc/static/connection/github.png")
        );
    }

    #[test]
    fn lore_without_icon_or_with_empty_icon() {
        let resp = user_with(
            None,
            None,
            json!({ "lore": { "formatted": "plain", "iconUrl": "" } }),
        );
        let lore = from_response(&resp).lore.expect("lore");
        assert_eq!(lore.text, "plain");
        assert_eq!(lore.icon_url, None);
    }

    // -- from_outfit --------------------------------------------------------

    #[test]
    fn from_outfit_has_no_icon_lore_or_external_fallback() {
        let outfit = outfit(json!({
            "id": "outfit-9",
            "name": "Stand Outfit",
            "public": false,
            "usable": true,
            "skinSlim": true,
            "accessories": [accessory_slot("acc", "left_leg", 4, -1)],
            "cloak": texture("cloak-x", 8.0, 1.0)
        }));

        let cosmetics = from_outfit(&outfit);
        assert!(!cosmetics.is_user);
        assert_eq!(cosmetics.outfit_id.as_deref(), Some("outfit-9"));
        assert_eq!(cosmetics.outfit_name.as_deref(), Some("Stand Outfit"));
        assert_eq!(cosmetics.cloak.as_ref().unwrap().id, "cloak-x");
        assert_eq!(cosmetics.cloak.as_ref().unwrap().frames, 8);
        assert!(cosmetics.elytra.is_none(), "no external cape for outfits");
        assert_eq!(cosmetics.accessories.len(), 1);
        assert_eq!(cosmetics.accessories[0].attachment, Attachment::LeftLeg);
        assert_eq!(cosmetics.accessories[0].flags, 4);
        assert!(cosmetics.icon.is_none());
        assert!(!cosmetics.icon_transparent);
        assert!(cosmetics.lore.is_none());
        assert_eq!(cosmetics.prefix, "");
        assert!(!cosmetics.upside_down);
    }

    #[test]
    fn from_outfit_reads_a_real_outfit_fixture() {
        // Live `GET /outfits/70e17329-43aa-4f22-b01c-a9f954fed055` (anonymous, saved).
        let outfit: Outfit =
            serde_json::from_str(include_str!("../../testdata/outfit_with_cape.json"))
                .expect("fixture parses");
        let cosmetics = from_outfit(&outfit);
        assert_eq!(cosmetics.outfit_name.as_deref(), Some("Megumin Costume"));
        let cloak = cosmetics.cloak.expect("cloak");
        assert_eq!(cloak.id, "sU6VF");
        assert!(cloak.texture_url.starts_with("https://cdn.cosmetica.cc/"));
        let elytra = cosmetics.elytra.expect("elytra");
        assert_eq!(elytra.id, cloak.id);
        assert_eq!(cosmetics.accessories.len(), 3);
        // flags -1 on every slot -> the accessories' own masks: 0, parrot, 0
        assert_eq!(cosmetics.accessories[0].flags, 0);
        assert_eq!(cosmetics.accessories[1].flags, HIDE_WITH_PARROT);
        assert_eq!(cosmetics.accessories[2].attachment, Attachment::Head);
        assert!(cosmetics.lore.is_none());
        assert!(cosmetics.icon.is_none());
        assert!(!cosmetics.is_user);
    }

    // -- clamping / numeric tolerance ---------------------------------------

    #[test]
    fn frames_and_ticks_clamp_to_at_least_one_and_truncate_like_java() {
        assert_eq!(frame_count(0.0), 1);
        assert_eq!(frame_count(-8.0), 1);
        assert_eq!(frame_count(f64::NAN), 1);
        assert_eq!(frame_count(1.0), 1);
        assert_eq!(frame_count(3.7), 3); // BigDecimal.intValue() truncates
        assert_eq!(frame_count(1.0e12), u32::MAX);

        let cape_json = json!({
            "id": "c", "texture": "https://x/y.png",
            "hasElytra": false, "frames": 0, "ticksPerFrame": 0
        });
        let cape: ExternalCape = serde_json::from_value(cape_json).unwrap();
        let image = ImageCosmetic::from_external_cape(&cape).expect("image");
        assert_eq!(image.frames, 1);
        assert_eq!(image.ticks_per_frame, 1);
    }

    #[test]
    fn offset_components_are_tolerated() {
        assert_eq!(offset3(&[1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]);
        assert_eq!(offset3(&[1.0]), [1.0, 0.0, 0.0]);
        assert_eq!(offset3(&[]), [0.0, 0.0, 0.0]);
        assert_eq!(offset3(&[f64::NAN, 1.0, 2.0]), [0.0, 1.0, 2.0]);
    }
}
