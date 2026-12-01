//! Cosmetica HTTP API: wire DTOs plus blocking calls.
#![allow(dead_code)] // The authenticated API surface is used by the wardrobe UI (later milestone).
//!
//! Ported from `cosmetica-core` (`api/`, `impl/CosmeticaSession.java`,
//! `builtin/manager/ApiCosmeticManager.java`) and the generated OpenAPI client
//! (`gg.cloaks:javaclient:0.46.2-0.0.1`, cross-checked against the live
//! `GET https://api.cloaks.gg/docs-json` on 2026-12-01).
//!
//! Every DTO is tolerant by design, because live payloads routinely omit keys and
//! send `null` where the OpenAPI document says `required`:
//! * `#[serde(default)]` on the struct, so missing keys fall back to the Java default;
//! * `Option<T>` for anything nullable;
//! * unknown fields are ignored (serde's default);
//! * every field is `camelCase` on the wire.
//!
//! Calls are blocking and meant to run on worker threads (Java: 4 HTTP threads,
//! 30 lookup threads — `impl/MasterCosmeticManager.java:49-54`,
//! `builtin/manager/ApiCosmeticManager.java:70-75`). There are **no retries**, matching
//! upstream (`util/Response.java`, `javaclient:ApiClient.java` contain none).
//!
//! | method | HTTP | path | auth |
//! |---|---|---|---|
//! | `player` | GET | `/players/{id}` | no |
//! | `submit_texture_packet` | PUT | `/players` | no |
//! | `user` | GET | `/users/{id}` | no |
//! | `self_user` / `settings` | GET | `/users` | yes |
//! | `outfit` | GET | `/outfits/{id}` | no |
//! | `own_outfits` | GET | `/outfits` | yes |
//! | `create_outfit` | PUT | `/outfits` | yes |
//! | `equip_outfit` | POST | `/outfits/{id}` | yes |
//! | `modify_outfit` | PATCH | `/outfits/{id}` | yes |
//! | `delete_outfit` | DELETE | `/outfits/{id}` | yes |
//! | `copy_outfit` | PUT | `/outfits/{id}` | yes |
//! | `unequip` | DELETE | `/outfits` | yes |
//! | `icons` | GET | `/icons` | yes |
//! | `equip_icon` | PUT | `/icons/{id}` | yes |
//! | `lore_options` | GET | `/lore` | yes |
//! | `set_lore` | PUT | `/lore` | yes |
//! | `delete_lore` | DELETE | `/lore` | yes |
//! | `search_cosmetics` | POST | `/search/cosmetics` | no |
//! | `set_cloud_settings` | POST | `/settings/cloud` | yes |
//! | `set_local_settings` | POST | `/settings/local` | yes |
//! | `exchange_token` | PUT | `/auth/exchange` | yes |
//! | `premium_restrictions` | GET | `/premium/restrictions` | yes |
//! | `auth_server` | GET | `/auth` | no |
//! | `session_options` | POST | `/auth/session` | yes |
//! | `download` | GET | any `https://` asset URL | no |

use std::fmt;
use std::io::Read;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Default API base. `impl/CosmeticaSession.java:310` (overridable there with the
/// system property `cosmetica.api`; here via [`Api::with_base`]).
pub const DEFAULT_BASE: &str = "https://api.cloaks.gg";

/// Connect timeout, `impl/CosmeticaSession.java:325` (20 000 ms).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Read timeout; the Java client uses the same 20 s connect timeout and Apache
/// HttpClient's 20 s default for raw downloads (`util/Response.java:117,123,156`).
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Hard cap for [`Api::download`] (16 MiB). Largest live cosmetic asset observed is
/// well under 1 MiB; a cap protects the worker pool from unbounded bodies.
const MAX_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;
/// How much of an error body is kept in [`ApiError::Status`].
const MAX_ERROR_BODY: usize = 512;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Everything that can go wrong in one call. Mirrors the error classes the Java
/// session distinguishes (`api/AsyncApi.java:52-76`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Non-2xx response: status code plus (truncated) body.
    Status(u16, String),
    /// DNS/TCP/TLS/IO failure. Java surfaces these as a plain exception.
    Transport(String),
    /// The body was not the JSON shape we expected.
    Decode(String),
    /// [`Api::download`] exceeded the 16 MiB cap.
    TooLarge,
}

impl ApiError {
    /// `401` — the JWT is bad and the session must deauthenticate
    /// (`api/AsyncApi.java:60-66`, reason `ERROR_401`).
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, ApiError::Status(401, _))
    }

    /// `502/503/504` or a transport failure — the API is down; Java deauthenticates
    /// with reason `OFFLINE` (`api/AsyncApi.java:67-72`).
    pub fn is_offline(&self) -> bool {
        matches!(
            self,
            ApiError::Status(502..=504, _) | ApiError::Transport(_)
        )
    }

    /// Status code, if the failure was an HTTP status.
    pub fn status(&self) -> Option<u16> {
        match self {
            ApiError::Status(code, _) => Some(*code),
            _ => None,
        }
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApiError::Status(code, body) => write!(f, "http {code}: {body}"),
            ApiError::Transport(msg) => write!(f, "transport: {msg}"),
            ApiError::Decode(msg) => write!(f, "decode: {msg}"),
            ApiError::TooLarge => f.write_str("response exceeded the 16 MiB cap"),
        }
    }
}

impl std::error::Error for ApiError {}

// ---------------------------------------------------------------------------
// DTOs — players and users
// ---------------------------------------------------------------------------

/// `GET /players/{id}` / `PUT /players` response (spec §1.3, §3.1).
///
/// `player` is present iff `!isUser`, `user` iff `isUser`
/// (`api/PlayerCosmetics.java:170-185`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlayerResponse {
    pub is_user: bool,
    pub player: Option<CosmeticaPlayer>,
    pub user: Option<CosmeticaUser>,
}

/// Non-user player record (spec §3.1). Timestamps are epoch milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CosmeticaPlayer {
    /// `"player"` or `"user"`; kept as a string because the API adds variants.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub uuid: Option<String>,
    pub username: Option<String>,
    /// Skin texture URL (`https://textures.minecraft.net/texture/...`).
    pub skin: Option<String>,
    pub slim: bool,
    pub date_recorded: Option<f64>,
    pub date_capes_checked: Option<f64>,
    pub external_cape: Option<ExternalCape>,
}

/// Cosmetica user record: a [`CosmeticaPlayer`] plus account fields (spec §3.1).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CosmeticaUser {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub uuid: Option<String>,
    pub username: Option<String>,
    pub skin: Option<String>,
    pub slim: bool,
    pub date_recorded: Option<f64>,
    pub date_capes_checked: Option<f64>,
    pub external_cape: Option<ExternalCape>,
    /// Currently equipped outfit. Boxed because `Outfit` embeds its creator.
    pub outfit: Option<Box<Outfit>>,
    pub roles: Vec<String>,
    pub lore: Option<Lore>,
    pub connections: Vec<UserConnection>,
    pub show_ads: Option<bool>,
    pub premium_credits: Option<f64>,
    /// `"none" | "plusplus" | "promax"`.
    /// The API sends a plan name or a number (`0` on live accounts): kept untyped.
    pub premium_renew_plan: Option<serde_json::Value>,
    pub popularity: Option<f64>,
    pub icon: Option<Icon>,
    pub active_settings: Option<Settings>,
    pub setting_profiles: Option<SettingsProfiles>,
    pub date_capes_requested: Option<f64>,
    /// `false` when the key is missing; drives the 28 %-alpha nametag icon
    /// (`api/PlayerCosmetics.java:43`).
    pub online: bool,
    pub modpack_id: Option<String>,
    /// Text before the username in nametags; the API includes the trailing space
    /// where it makes sense (OpenAPI field description).
    pub prefix: Option<String>,
    /// Text after the username; includes a leading space where it makes sense.
    pub suffix: Option<String>,
    pub upside_down: bool,
}

/// One linked account (`connections`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserConnection {
    pub service_id: Option<String>,
    pub service_name: Option<String>,
    pub username: Option<String>,
    pub url: Option<String>,
    pub icon_url: Option<String>,
}

/// Own settings, cloud + modpack profiles (`settingProfiles`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsProfiles {
    pub cloud: Option<Settings>,
    pub local: Option<Settings>,
}

/// Account settings (spec `SPEC-features.md` §2.3). Defaults are the mod's
/// defaults (`M/settings/CosmeticaSettings.java`, summarised in §2.3), so a server
/// payload that omits a key keeps behaviour rather than silently disabling it.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// `"cloud"` or `"local"`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub client_name: Option<String>,
    pub show_accessories: bool,
    pub show_lore: bool,
    pub show_icons: bool,
    pub show_offline_icons: bool,
    pub show_special_icons: bool,
    pub use_modpack_icons: bool,
    pub disable_regional_effects_prompt: bool,
    pub show_online_activity: bool,
    pub allow_visibility_option_overrides: bool,
    pub external_capes: Vec<ExternalCapeSetting>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kind: None,
            client_name: None,
            show_accessories: true,
            show_lore: true,
            show_icons: true,
            show_offline_icons: true,
            show_special_icons: true,
            use_modpack_icons: true,
            disable_regional_effects_prompt: false,
            show_online_activity: true,
            allow_visibility_option_overrides: true,
            external_capes: Vec::new(),
        }
    }
}

/// One row of the external-cape list in [`Settings`].
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalCapeSetting {
    /// `mantle | skinmc | minecraft-capes | poly-plus | cloaks-plus | labymod | optifine | official`.
    pub service: Option<String>,
    pub name: Option<String>,
    pub enabled: bool,
    pub replace: bool,
}

// ---------------------------------------------------------------------------
// DTOs — outfits and cosmetics
// ---------------------------------------------------------------------------

/// `GET /outfits/{id}`, `PUT /outfits`, `PATCH /outfits/{id}` (spec §3.2).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Outfit {
    pub id: Option<String>,
    pub name: Option<String>,
    #[serde(rename = "public")]
    pub public: bool,
    /// Boxed to keep the user <-> cosmetic type graph finite.
    pub creator: Option<Box<CosmeticaUser>>,
    pub date_created: Option<f64>,
    pub original_creator: Option<Box<CosmeticaUser>>,
    /// Live field not in the OpenAPI document.
    pub creator_uuid: Option<String>,
    /// Formerly-usable flag; `false` means the outfit references a deleted cosmetic.
    pub usable: bool,
    pub thumbnail: Option<String>,
    /// The OpenAPI document types this `object`; live payloads send a URL string.
    pub skin_url: Option<String>,
    pub skin_slim: bool,
    pub cloak: Option<AnimatedTextureCosmetic>,
    pub elytra: Option<AnimatedTextureCosmetic>,
    pub accessories: Vec<OutfitAccessory>,
}

/// One equipped accessory slot inside an [`Outfit`] (spec §3.3).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutfitAccessory {
    /// Slot uuid (not the cosmetic id).
    pub uuid: Option<String>,
    pub accessory: Option<Accessory>,
    /// Wire offset in 16ths of a block, relative to the attachment origin (spec §6.2).
    pub offset: Vec<f64>,
    /// Live duplicate of `offset`; core ignores it (spec §3.3).
    pub raw_offset: Vec<f64>,
    pub mirrored: bool,
    /// Per-outfit hide-mask override. **`-1` means "no override"** — treat the slot
    /// as inheriting [`Accessory::flags`] (`api/Accessory.java:187`). A missing key is
    /// read as `-1` (same meaning: the outfit did not configure a mask).
    #[serde(default = "minus_one")]
    pub flags: i32,
}

fn minus_one() -> i32 {
    -1
}

impl OutfitAccessory {
    /// Effective hide-mask: the per-outfit flags unless they are `-1`, in which case the
    /// accessory's own flags apply (`api/Accessory.java:41-57,187`).
    ///
    /// Returns `None` when the slot has no accessory object at all.
    pub fn effective_flags(&self) -> Option<i32> {
        let accessory = self.accessory.as_ref()?;
        Some(if self.flags == -1 {
            accessory.flags
        } else {
            self.flags
        })
    }
}

/// Cosmetic definition of an accessory (spec §3.3).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Accessory {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub date_uploaded: Option<f64>,
    /// `0..=4` moderation state.
    pub state: Option<i32>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Boxed to keep the user <-> cosmetic type graph finite.
    pub creator: Option<Box<CosmeticaUser>>,
    pub moderator_notes: Option<String>,
    pub popularity: Option<i32>,
    /// Texture URL (PNG/WebP/GIF on `cdn.cosmetica.cc`).
    pub texture: Option<String>,
    /// Hide-mask, see `crate::cosmetics::HIDE_WITH_HELMET` … `HIDE_WITH_PARROT`.
    pub flags: i32,
    pub thumbnail: Option<String>,
    /// Vertical frame count; `>= 1` after clamping (spec §4.2).
    pub frames: f64,
    /// Ticks per frame (1 tick = 50 ms).
    pub ticks_per_frame: f64,
    /// Block-model JSON URL.
    pub model: Option<String>,
    pub uses_uv_rotations: bool,
    /// `head | body | left_arm | right_arm | left_leg | right_leg`.
    pub attachment: Option<String>,
    /// Allowed offset bounds `[x0,x1,y0,y1,z0,z1]`, editor only.
    pub offset: Vec<f64>,
    pub optifine_model: Option<String>,
    pub optifine_texture: Option<String>,
}

/// Cosmetic without model/attachment fields: cloaks, elytras, icons (spec §3.5).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AnimatedTextureCosmetic {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub date_uploaded: Option<f64>,
    pub state: Option<i32>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Boxed to keep the user <-> cosmetic type graph finite.
    pub creator: Option<Box<CosmeticaUser>>,
    pub moderator_notes: Option<String>,
    pub popularity: Option<i32>,
    pub texture: Option<String>,
    /// Stored but never interpreted for image cosmetics (spec §3.4).
    pub flags: i32,
    pub thumbnail: Option<String>,
    pub frames: f64,
    pub ticks_per_frame: f64,
}

/// Nametag icon (spec §3.5).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Icon {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub date_uploaded: Option<f64>,
    pub state: Option<i32>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Boxed to keep the user <-> cosmetic type graph finite.
    pub creator: Option<Box<CosmeticaUser>>,
    pub popularity: Option<i32>,
    /// `null` for icons that were never rendered; core throws in that case
    /// (`api/ImageCosmetic.java:154-157`), we skip the icon instead.
    pub texture: Option<String>,
    pub flags: i32,
    pub thumbnail: Option<String>,
    pub frames: f64,
    pub ticks_per_frame: f64,
    /// `none | plusplus | promax`.
    pub tier: Option<String>,
    pub modpack_id: Option<String>,
    #[serde(rename = "public")]
    pub public: bool,
    pub unlocked: bool,
    pub users: Vec<CosmeticaUser>,
}

/// Lore line (spec §3.5, §3.6).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Lore {
    /// `pronouns | title | connection`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub service: Option<String>,
    /// One of the 16 Minecraft colour ids.
    pub color: Option<String>,
    pub content: Option<String>,
    /// The rendered text using `&`-codes; core replaces `&` with `§`
    /// (`api/NametagConfig.java:82-95`).
    pub formatted: Option<String>,
    pub icon_url: Option<String>,
}

/// Cape detected on an external cape service (spec §3.5).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExternalCape {
    pub id: Option<String>,
    /// `mantle | skinmc | minecraft-capes | poly-plus | cloaks-plus | labymod | optifine | official`.
    pub service: Option<String>,
    pub service_name: Option<String>,
    /// Epoch ms in live payloads, but the OpenAPI document declares a string, so keep
    /// it untyped rather than failing the whole parse on an unexpected representation.
    pub date_loaded: Option<serde_json::Value>,
    pub texture: Option<String>,
    /// Whether this cape can also be worn as an elytra (spec §3.6).
    pub has_elytra: bool,
    pub frames: f64,
    pub ticks_per_frame: f64,
    pub name: Option<String>,
    pub active: bool,
    pub url: Option<String>,
}

// Note: `frames` is the number of vertical tiles; frames are stacked top-to-bottom
// (spec §4.2). The wire structs above carry the raw `f64`s; `cosmetics.rs` clamps them.

// ---------------------------------------------------------------------------
// DTOs — search
// ---------------------------------------------------------------------------

/// `POST /search/cosmetics` request (BrowseScreen, `SPEC-features.md` §1.2).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SearchCosmeticsDto {
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_size: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<i32>,
    /// Filters: `cape | cloak | elytra | head | body | arm | leg`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_unrendered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    /// `newest | oldest | most-popular | least-popular`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_by: Option<String>,
}

/// `POST /search/cosmetics` response.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CosmeticsSearchResponse {
    pub results: Vec<CosmeticEnvelope>,
    pub page_size: i32,
    pub page: i32,
    pub count: i32,
    pub estimated_pages: i32,
}

/// Search result wrapper: exactly one of the four payload fields is set, selected by
/// `type` (`cosmetic | texture_cosmetic | animated_texture_cosmetic | accessory`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CosmeticEnvelope {
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub cosmetic: Option<Cosmetic>,
    pub texture_cosmetic: Option<TextureCosmetic>,
    pub animated_texture_cosmetic: Option<AnimatedTextureCosmetic>,
    pub accessory: Option<Accessory>,
}

impl CosmeticEnvelope {
    /// Display name, whichever variant is populated.
    pub fn name(&self) -> Option<&str> {
        if let Some(a) = &self.accessory {
            return a.name.as_deref();
        }
        if let Some(c) = &self.animated_texture_cosmetic {
            return c.name.as_deref();
        }
        if let Some(c) = &self.texture_cosmetic {
            return c.base.name.as_deref();
        }
        self.cosmetic.as_ref().and_then(|c| c.name.as_deref())
    }

    /// Cosmetic id, whichever variant is populated.
    pub fn id(&self) -> Option<&str> {
        if let Some(a) = &self.accessory {
            return a.id.as_deref();
        }
        if let Some(c) = &self.animated_texture_cosmetic {
            return c.id.as_deref();
        }
        if let Some(c) = &self.texture_cosmetic {
            return c.base.id.as_deref();
        }
        self.cosmetic.as_ref().and_then(|c| c.id.as_deref())
    }
}

/// Base cosmetic metadata shared by every searchable cosmetic.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Cosmetic {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub date_uploaded: Option<f64>,
    pub state: Option<i32>,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Boxed to keep the user <-> cosmetic type graph finite.
    pub creator: Option<Box<CosmeticaUser>>,
    pub moderator_notes: Option<String>,
    pub popularity: Option<i32>,
}

/// [`Cosmetic`] plus a static texture.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TextureCosmetic {
    #[serde(flatten)]
    pub base: Cosmetic,
    pub texture: Option<String>,
    pub flags: i32,
    pub thumbnail: Option<String>,
}

// ---------------------------------------------------------------------------
// DTOs — requests
// ---------------------------------------------------------------------------

/// `PUT /players` body: a signed Mojang `textures` property (spec §1.3).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TexturePacketDto {
    pub value: String,
    pub signature: String,
}

/// `GET /auth` response: where the Mojang join handshake lives (spec §1.3).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthServerResponse {
    pub url: String,
}

/// `PUT|PATCH /outfits[/{id}]` body. `PATCH` is a patch: absent fields are left
/// untouched (the server rebuilds cloak/elytra/accessories from what is sent, which is
/// how `ConfirmRemoveCosmeticScreen` removes a cosmetic — `SPEC-features.md` §1.13).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateOutfitDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "public", skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    /// `None` = leave unchanged; `Some(None)` = send `null` (remove it, as
    /// `ConfirmRemoveCosmeticScreen.onConfirm`'s `setCloak(null)`); `Some(Some(id))` = set it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloak: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elytra: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessories: Option<Vec<CreateOutfitAccessoryDto>>,
}

/// Accessory slot in [`CreateOutfitDto`] (`flags` is the UI's visibility override,
/// `-1` for "use the accessory's own flags").
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateOutfitAccessoryDto {
    pub id: String,
    pub offset: [f64; 3],
    pub mirrored: bool,
    pub flags: i32,
}

/// `PUT /outfits/{id}` body (steal-their-look copy; `SPEC-features.md` §1.6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CopyOutfitDto {
    pub equip: bool,
}

/// `PUT /lore` body (StyleNametagScreen; `SPEC-features.md` §1.7).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateLoreDto {
    /// `pronouns | title | connection`.
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// `GET /lore` response.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoreOptions {
    pub colors: Vec<String>,
    pub titles: Vec<String>,
    pub pronouns: Vec<String>,
}

/// `POST /settings/cloud` body; absent fields are left untouched.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateCloudSettingsDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_accessories: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_lore: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_icons: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_offline_icons: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_special_icons: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub use_modpack_icons: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_regional_effects_prompt: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_online_activity: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_visibility_option_overrides: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_capes: Option<Vec<UpdateExternalCapeSettingDto>>,
}

/// `POST /settings/local` body (modpack settings; `SPEC-features.md` §2.2). Every field
/// except `clientName` is required by the API, hence non-optional with mod defaults.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateLocalSettingsDto {
    pub client_name: String,
    pub show_accessories: bool,
    pub show_lore: bool,
    pub show_icons: bool,
    pub show_offline_icons: bool,
    pub show_special_icons: bool,
    pub use_modpack_icons: bool,
    pub disable_regional_effects_prompt: bool,
    pub show_online_activity: bool,
    pub allow_visibility_option_overrides: bool,
    pub external_capes: Vec<UpdateExternalCapeSettingDto>,
}

impl Default for UpdateLocalSettingsDto {
    fn default() -> Self {
        Self {
            client_name: String::new(),
            show_accessories: true,
            show_lore: true,
            show_icons: true,
            show_offline_icons: true,
            show_special_icons: true,
            use_modpack_icons: true,
            disable_regional_effects_prompt: false,
            show_online_activity: true,
            allow_visibility_option_overrides: true,
            external_capes: Vec::new(),
        }
    }
}

/// One external-cape row in [`UpdateCloudSettingsDto`] / [`UpdateLocalSettingsDto`].
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateExternalCapeSettingDto {
    pub service: String,
    pub enabled: bool,
    pub replace: bool,
}

/// `GET /premium/restrictions` response (outfit/accessory limits).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlanRestrictions {
    pub max_outfits: i32,
    pub max_accessories: i32,
}

/// `POST /auth/session` body (`impl/CosmeticaSession.java:489-498`).
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateSessionDto {
    pub use_cloud_settings: bool,
    pub modpack_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Api
// ---------------------------------------------------------------------------

/// Blocking API client. Cheap to clone per worker thread (`ureq::Agent` is `Arc`ed).
#[derive(Debug, Clone)]
pub struct Api {
    agent: ureq::Agent,
    base: String,
    jwt: Option<String>,
}

impl Default for Api {
    fn default() -> Self {
        Self::new()
    }
}

impl Api {
    /// Anonymous client against [`DEFAULT_BASE`].
    pub fn new() -> Self {
        Self::with_base(DEFAULT_BASE)
    }

    /// Anonymous client against a custom base (Java: `-Dcosmetica.api`).
    pub fn with_base(base: impl Into<String>) -> Self {
        let mut base = base.into();
        while base.ends_with('/') {
            base.pop();
        }
        if base.is_empty() {
            base = DEFAULT_BASE.to_owned();
        }
        Self {
            agent: agent(),
            base,
            jwt: None,
        }
    }

    /// Authenticated client: the JWT is sent as the `Authorization` header, scheme
    /// `Bearer`, a space, then the token
    /// (`impl/CosmeticaSession.java:429-431`).
    pub fn with_base_and_jwt(base: impl Into<String>, jwt: impl Into<String>) -> Self {
        let mut api = Self::with_base(base);
        api.jwt = Some(jwt.into());
        api
    }

    /// Install or clear the JWT (`None` = anonymous).
    pub fn set_jwt(&mut self, jwt: Option<String>) {
        self.jwt = jwt;
    }

    /// Current JWT, if any.
    pub fn jwt(&self) -> Option<&str> {
        self.jwt.as_deref()
    }

    /// Base URL without a trailing slash.
    pub fn base(&self) -> &str {
        &self.base
    }

    // -- players ------------------------------------------------------------

    /// `GET /players/{id}`; `id` is a dashed uuid, or a username for offline-mode
    /// (v3 uuid) players. `404` → `Ok(None)` (`ApiCosmeticManager.java:123-128`).
    pub fn player(&self, id: &str) -> Result<Option<PlayerResponse>, ApiError> {
        self.get_opt(&format!("/players/{}", encode_component(id)))
    }

    /// `PUT /players` — submit the game's signed `textures` property. Used both to
    /// publish your own skin and as the normal lookup path for other online-mode
    /// players, to keep load off the API (`ApiCosmeticManager.java:138-162`).
    pub fn submit_texture_packet(
        &self,
        value: &str,
        signature: &str,
    ) -> Result<PlayerResponse, ApiError> {
        let body = TexturePacketDto {
            value: value.to_owned(),
            signature: signature.to_owned(),
        };
        self.put_json("/players", &body)
    }

    // -- users --------------------------------------------------------------

    /// `GET /users/{id}`; `404` → `Ok(None)`. Public.
    pub fn user(&self, id: &str) -> Result<Option<CosmeticaUser>, ApiError> {
        self.get_opt(&format!("/users/{}", encode_component(id)))
    }

    /// `GET /users` — own account, auth required (401 when the JWT is invalid).
    pub fn self_user(&self) -> Result<CosmeticaUser, ApiError> {
        self.get_json("/users")
    }

    /// Own settings. There is **no** `GET /settings` endpoint: the UI reads them from
    /// `GET /users` → `activeSettings` (`UsersApi::getSelf`, `SPEC-features.md` §2.3).
    pub fn settings(&self) -> Result<Option<Settings>, ApiError> {
        Ok(self.self_user()?.active_settings)
    }

    // -- outfits ------------------------------------------------------------

    /// `GET /outfits/{id}`; `404` → `Ok(None)`. Public
    /// (`OutfitCosmetics.java:138-152`).
    pub fn outfit(&self, id: &str) -> Result<Option<Outfit>, ApiError> {
        self.get_opt(&format!("/outfits/{}", encode_component(id)))
    }

    /// `GET /outfits` — the user's own outfits (`OutfitsApi::getOwn`).
    pub fn own_outfits(&self) -> Result<Vec<Outfit>, ApiError> {
        self.get_json("/outfits")
    }

    /// `PUT /outfits` (201) — create (CreateOutfitScreen, `SPEC-features.md` §1.10).
    pub fn create_outfit(&self, outfit: &CreateOutfitDto) -> Result<Outfit, ApiError> {
        self.send_json("PUT", "/outfits", Some(outfit))
    }

    /// `PATCH /outfits/{id}` — rename / equip cosmetic / remove cosmetic
    /// (`OutfitsApi::modify`).
    pub fn modify_outfit(&self, id: &str, outfit: &CreateOutfitDto) -> Result<Outfit, ApiError> {
        self.send_json(
            "PATCH",
            &format!("/outfits/{}", encode_component(id)),
            Some(outfit),
        )
    }

    /// `DELETE /outfits/{id}` (204) — delete (`OutfitsApi::delete`).
    pub fn delete_outfit(&self, id: &str) -> Result<(), ApiError> {
        let _ = self.execute("DELETE", &format!("/outfits/{}", encode_component(id)))?;
        Ok(())
    }

    /// `POST /outfits/{id}` — equip (`OutfitsApi::equip`); returns the updated user.
    pub fn equip_outfit(&self, id: &str) -> Result<CosmeticaUser, ApiError> {
        self.send_json(
            "POST",
            &format!("/outfits/{}", encode_component(id)),
            None::<&()>,
        )
    }

    /// `DELETE /outfits` — unequip (`OutfitsApi::unequip`); returns the updated user.
    pub fn unequip(&self) -> Result<CosmeticaUser, ApiError> {
        self.send_json("DELETE", "/outfits", None::<&()>)
    }

    /// `PUT /outfits/{id}` (201) — copy someone else's outfit into an owned slot
    /// (`OutfitsApi::copy`, steal-their-look).
    pub fn copy_outfit(&self, id: &str, equip: bool) -> Result<Outfit, ApiError> {
        let body = CopyOutfitDto { equip };
        self.send_json(
            "PUT",
            &format!("/outfits/{}", encode_component(id)),
            Some(&body),
        )
    }

    // -- icons --------------------------------------------------------------

    /// `GET /icons` — icons available to this account (public or unlocked).
    pub fn icons(&self) -> Result<Vec<Icon>, ApiError> {
        self.get_json("/icons")
    }

    /// `PUT /icons/{id}` — equip an icon (`IconsApi::equip`); returns the updated user.
    pub fn equip_icon(&self, id: &str) -> Result<CosmeticaUser, ApiError> {
        self.send_json(
            "PUT",
            &format!("/icons/{}", encode_component(id)),
            None::<&()>,
        )
    }

    // -- lore ---------------------------------------------------------------

    /// `GET /lore` — available titles/pronouns/colours (`LoreApi::getLoreOptions`).
    pub fn lore_options(&self) -> Result<LoreOptions, ApiError> {
        self.get_json("/lore")
    }

    /// `PUT /lore` — set the lore line (`LoreApi::updateLore`); returns the updated user.
    pub fn set_lore(&self, lore: &UpdateLoreDto) -> Result<CosmeticaUser, ApiError> {
        self.send_json("PUT", "/lore", Some(lore))
    }

    /// `DELETE /lore` — remove the lore line (`LoreApi::removeLore`).
    pub fn delete_lore(&self) -> Result<CosmeticaUser, ApiError> {
        self.send_json("DELETE", "/lore", None::<&()>)
    }

    // -- search -------------------------------------------------------------

    /// `POST /search/cosmetics` — anonymous (BrowseScreen, `SPEC-features.md` §1.2).
    pub fn search_cosmetics(
        &self,
        dto: &SearchCosmeticsDto,
    ) -> Result<CosmeticsSearchResponse, ApiError> {
        self.send_json("POST", "/search/cosmetics", Some(dto))
    }

    // -- settings -----------------------------------------------------------

    /// `POST /settings/cloud` — push account settings; returns the updated user.
    pub fn set_cloud_settings(
        &self,
        dto: &UpdateCloudSettingsDto,
    ) -> Result<CosmeticaUser, ApiError> {
        self.send_json("POST", "/settings/cloud", Some(dto))
    }

    /// `POST /settings/local` — push modpack settings; returns the updated user.
    pub fn set_local_settings(
        &self,
        dto: &UpdateLocalSettingsDto,
    ) -> Result<CosmeticaUser, ApiError> {
        self.send_json("POST", "/settings/local", Some(dto))
    }

    // -- auth / premium -----------------------------------------------------

    /// `GET /auth` — the auth-server base URL used by the Mojang join handshake
    /// (`impl/CosmeticaSession.java:550`).
    pub fn auth_server(&self) -> Result<String, ApiError> {
        let resp: AuthServerResponse = self.get_json("/auth")?;
        Ok(resp.url)
    }

    /// `PUT /auth/exchange` — a 2-minute single-use token for the web panel
    /// (`AuthApi::generateExchangeToken`). The response body is a bare JSON string.
    pub fn exchange_token(&self) -> Result<String, ApiError> {
        let resp = self.execute("PUT", "/auth/exchange")?;
        decode(resp)
    }

    /// `POST /auth/session` — push `useCloudSettings` + `modpackId`; the response body
    /// is unused (`impl/CosmeticaSession.java:489-498`).
    pub fn session_options(
        &self,
        use_cloud_settings: bool,
        modpack_id: Option<&str>,
    ) -> Result<(), ApiError> {
        let body = UpdateSessionDto {
            use_cloud_settings,
            modpack_id: modpack_id.map(str::to_owned),
        };
        let _ = self.send_json_any("POST", "/auth/session", Some(&body))?;
        Ok(())
    }

    /// `GET /premium/restrictions` — outfit/accessory limits (`PremiumApi::getRestrictions`).
    pub fn premium_restrictions(&self) -> Result<PlanRestrictions, ApiError> {
        self.get_json("/premium/restrictions")
    }

    // -- assets -------------------------------------------------------------

    /// Download a cosmetic asset (PNG/WebP/GIF/model JSON) unauthenticated from
    /// `cdn.cosmetica.cc` / `assets.namet.ag` (spec §5). HTTPS only, 16 MiB cap.
    pub fn download(&self, url: &str) -> Result<Vec<u8>, ApiError> {
        if !url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        {
            return Err(ApiError::Transport(format!(
                "refusing to download non-https url: {url}"
            )));
        }

        let resp = self
            .agent
            .get(url)
            .set("Accept", "*/*")
            .call()
            .map_err(map_ureq)?;

        let mut buf = Vec::new();
        let mut reader = resp.into_reader().take(MAX_DOWNLOAD_BYTES + 1);
        reader
            .read_to_end(&mut buf)
            .map_err(|e| ApiError::Transport(e.to_string()))?;

        if buf.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(ApiError::TooLarge);
        }
        Ok(buf)
    }

    // -- plumbing -----------------------------------------------------------

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        decode(self.execute("GET", path)?)
    }

    /// GET where `404` means "absent" rather than an error.
    fn get_opt<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>, ApiError> {
        match self.execute("GET", path) {
            Ok(resp) => decode(resp).map(Some),
            Err(ApiError::Status(404, _)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn put_json<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ApiError> {
        decode(self.send_json_any("PUT", path, Some(body))?)
    }

    fn send_json<B: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&B>,
    ) -> Result<T, ApiError> {
        decode(self.send_json_any(method, path, body)?)
    }

    /// Send an optional JSON body and return the raw response.
    fn send_json_any<B: Serialize>(
        &self,
        method: &str,
        path: &str,
        body: Option<&B>,
    ) -> Result<ureq::Response, ApiError> {
        let encoded = match body {
            Some(b) => Some(
                serde_json::to_string(b)
                    .map_err(|e| ApiError::Decode(format!("request body: {e}")))?,
            ),
            None => None,
        };
        self.send(method, path, encoded)
    }

    fn execute(&self, method: &str, path: &str) -> Result<ureq::Response, ApiError> {
        self.send(method, path, None)
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        json_body: Option<String>,
    ) -> Result<ureq::Response, ApiError> {
        let url = format!("{}{}", self.base, path);
        let mut req = self.agent.request(method, &url);
        req = req.set("Accept", "application/json");
        if let Some(jwt) = &self.jwt {
            req = req.set("Authorization", &format!("Bearer {jwt}"));
        }

        let result = match json_body {
            Some(body) => req
                .set("Content-Type", "application/json")
                .send_string(&body),
            None => req.call(),
        };

        result.map_err(map_ureq)
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(READ_TIMEOUT)
        .user_agent(concat!("Cosmetica-Sunrise/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn map_ureq(err: ureq::Error) -> ApiError {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            ApiError::Status(code, head(&body, MAX_ERROR_BODY))
        }
        ureq::Error::Transport(t) => ApiError::Transport(t.to_string()),
    }
}

fn decode<T: DeserializeOwned>(resp: ureq::Response) -> Result<T, ApiError> {
    let text = resp
        .into_string()
        .map_err(|e| ApiError::Transport(e.to_string()))?;
    serde_json::from_str(&text).map_err(|e| ApiError::Decode(e.to_string()))
}

/// `chars`-safe truncation for error bodies.
fn head(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// Percent-encode a path component (uuid / username). Usernames are `[0-9A-Za-z_]`,
/// but ids also arrive from armour-stand custom names, so never trust them raw.
fn encode_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const VALOEGHESE: &str = include_str!("../../testdata/valoeghese.json");
    const NOTCH: &str = include_str!("../../testdata/notch.json");
    const OFFICIAL_CAPE: &str = include_str!("../../testdata/official_cape_player.json");
    const MISSING: &str = include_str!("../../testdata/missing_player_404.json");
    const OUTFIT: &str = include_str!("../../testdata/outfit_f0319b44.json");
    const OUTFIT_WITH_CAPE: &str = include_str!("../../testdata/outfit_with_cape.json");

    #[test]
    fn parses_user_with_outfit() {
        let resp: PlayerResponse = serde_json::from_str(VALOEGHESE).expect("valoeghese parses");
        assert!(resp.is_user);
        assert!(resp.player.is_none());

        let user = resp.user.expect("user present");
        assert_eq!(
            user.uuid.as_deref(),
            Some("8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5")
        );
        assert_eq!(user.username.as_deref(), Some("Valoeghese"));
        assert!(user.online);
        assert!(!user.upside_down);
        assert_eq!(user.prefix, None);
        assert_eq!(user.suffix, None);

        // nulls must not break parsing
        assert_eq!(user.show_ads, None);
        assert_eq!(user.premium_credits, None);
        assert_eq!(user.modpack_id, None);

        let icon = user.icon.expect("icon present");
        assert_eq!(icon.id.as_deref(), Some("Fm6z7"));
        assert_eq!(icon.tier.as_deref(), Some("none"));
        assert!(icon.unlocked);
        assert!(icon.texture.is_some());
        assert_eq!(icon.thumbnail, None);

        let outfit = user.outfit.expect("outfit present");
        assert_eq!(
            outfit.id.as_deref(),
            Some("f0319b44-c62a-486b-baa4-f01ef3bcc12a")
        );
        assert_eq!(outfit.name.as_deref(), Some("Valoeghese"));
        assert!(!outfit.public);
        assert!(outfit.usable);
        assert!(outfit.skin_slim);
        assert!(outfit.skin_url.is_some());
        assert_eq!(outfit.accessories.len(), 4);

        let first = &outfit.accessories[0];
        assert_eq!(first.flags, 8);
        assert_eq!(first.effective_flags(), Some(8));
        assert!(!first.mirrored);
        let a = first.accessory.as_ref().expect("accessory");
        assert_eq!(a.id.as_deref(), Some("lYMvE"));
        assert_eq!(a.attachment.as_deref(), Some("body"));
        assert!(a.uses_uv_rotations);
        assert_eq!(a.frames, 16.0);
        assert_eq!(a.ticks_per_frame, 5.0);

        // -1 = "no per-outfit override" -> the accessory's own flags win
        let second = &outfit.accessories[1];
        assert_eq!(second.flags, -1);
        assert_eq!(second.accessory.as_ref().unwrap().flags, 64);
        assert_eq!(
            second.effective_flags(),
            Some(crate::cosmetics::HIDE_WITH_PARROT as i32)
        );
        assert_eq!(second.offset, vec![-6.0, 11.5, 0.0]);
        assert_eq!(second.raw_offset, vec![-6.0, 11.5, 0.0]);

        // mirrored copy of the same accessory on the other shoulder
        let third = &outfit.accessories[2];
        assert!(third.mirrored);
        assert_eq!(third.flags, -1);
        assert_eq!(
            third.accessory.as_ref().unwrap().id.as_deref(),
            Some("Qp3fD")
        );

        // head accessory: hide-with-helmet (0x01) from its own flags
        let fourth = &outfit.accessories[3];
        assert_eq!(
            fourth.effective_flags(),
            Some(crate::cosmetics::HIDE_WITH_HELMET as i32)
        );
        assert_eq!(
            fourth.accessory.as_ref().unwrap().attachment.as_deref(),
            Some("head")
        );
        assert_eq!(fourth.offset, vec![0.0, 8.0, 0.0]);
    }

    #[test]
    fn user_defaults_are_safe() {
        // A non-user response carries no "user" key at all, and a bare object must still
        // parse without panicking or inventing data.
        let resp: PlayerResponse = serde_json::from_str(NOTCH).expect("notch parses");
        assert!(!resp.is_user);
        assert!(resp.user.is_none());

        let user: CosmeticaUser = serde_json::from_str("{}").expect("empty object parses");
        assert!(!user.online);
        assert_eq!(user.prefix, None);
        assert_eq!(user.username, None);
        assert!(user.outfit.is_none());
        assert!(user.icon.is_none());
        assert!(user.roles.is_empty());
        assert!(!user.upside_down);
    }

    #[test]
    fn parses_non_user_with_external_cape() {
        let resp: PlayerResponse = serde_json::from_str(NOTCH).expect("notch parses");
        let player = resp.player.expect("player present");
        assert_eq!(
            player.uuid.as_deref(),
            Some("069a79f4-44e9-4726-a5be-fca90e38aaf5")
        );
        assert_eq!(player.username.as_deref(), Some("Notch"));
        assert_eq!(player.kind.as_deref(), Some("player"));
        assert!(!player.slim);
        assert!(player.skin.is_some());

        let cape = player.external_cape.expect("external cape");
        assert_eq!(cape.service.as_deref(), Some("optifine"));
        assert_eq!(cape.service_name.as_deref(), Some("OptiFine"));
        assert!(cape.has_elytra);
        assert!(cape.active);
        assert_eq!(cape.frames, 1.0);
        assert_eq!(cape.name, None); // null on the wire
        assert!(cape.texture.as_deref().unwrap().starts_with("https://"));
        // dateLoaded is a JSON number even though the OpenAPI document says string
        assert!(cape.date_loaded.as_ref().is_some_and(|v| v.is_number()));
    }

    #[test]
    fn parses_named_official_cape() {
        let resp: PlayerResponse = serde_json::from_str(OFFICIAL_CAPE).expect("parses");
        let player = resp.player.expect("player present");
        let cape = player.external_cape.expect("cape");
        assert_eq!(cape.service.as_deref(), Some("official"));
        assert_eq!(cape.name.as_deref(), Some("Yearn Cape"));
        assert!(cape.has_elytra);
    }

    #[test]
    fn error_body_does_not_break_dto_defaults() {
        // A 404/400 body is not a PlayerResponse; callers treat 404 as "no cosmetics",
        // and any residual parse must not panic.
        let resp: PlayerResponse = serde_json::from_str(MISSING).expect("tolerant");
        assert!(!resp.is_user);
        assert!(resp.player.is_none());
        assert!(resp.user.is_none());
    }

    #[test]
    fn parses_outfit_without_cloak_or_elytra() {
        let outfit: Outfit = serde_json::from_str(OUTFIT).expect("outfit parses");
        assert_eq!(
            outfit.id.as_deref(),
            Some("f0319b44-c62a-486b-baa4-f01ef3bcc12a")
        );
        assert!(outfit.cloak.is_none());
        assert!(outfit.elytra.is_none());
        assert_eq!(outfit.accessories.len(), 4);
        assert_eq!(
            outfit.creator_uuid.as_deref(),
            Some("8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5")
        );
        assert!(outfit.creator.is_some());
        assert_eq!(
            outfit.accessories[0]
                .accessory
                .as_ref()
                .unwrap()
                .model
                .as_deref(),
            Some("https://cdn.cosmetica.cc/assets/6f9/6f987fee-ba59-4928-bfa0-f35e5aef4874.json")
        );
        // unknown extra keys on the slot ("rawOffset") are ignored, tolerated
        assert_eq!(outfit.accessories[1].flags, -1);
    }

    #[test]
    fn parses_outfit_with_animated_cloak_and_elytra() {
        let outfit: Outfit = serde_json::from_str(OUTFIT_WITH_CAPE).expect("outfit parses");
        assert_eq!(outfit.name.as_deref(), Some("Megumin Costume"));
        assert_eq!(outfit.accessories.len(), 3);

        let cloak = outfit.cloak.as_ref().expect("cloak present");
        assert_eq!(cloak.id.as_deref(), Some("sU6VF"));
        assert_eq!(cloak.frames, 1.0);
        assert_eq!(cloak.ticks_per_frame, 1.0);
        assert_eq!(cloak.flags, 3); // stored, never interpreted (spec §3.4)
        assert!(cloak.texture.as_deref().unwrap().ends_with(".png"));

        let elytra = outfit.elytra.as_ref().expect("elytra present");
        assert_eq!(elytra.id.as_deref(), Some("sU6VF"));

        // every slot inherits (-1) from its accessory here
        assert!(outfit.accessories.iter().all(|slot| slot.flags == -1));
        assert_eq!(
            outfit.accessories[2]
                .accessory
                .as_ref()
                .unwrap()
                .attachment
                .as_deref(),
            Some("head")
        );
    }

    #[test]
    fn missing_flags_default_to_inherit() {
        let slot: OutfitAccessory = serde_json::from_str(
            r#"{"uuid":"x","accessory":{"id":"abc","flags":64},"offset":[0,0,0],"mirrored":false}"#,
        )
        .expect("parses");
        assert_eq!(slot.flags, -1);
        assert_eq!(slot.effective_flags(), Some(64));
    }

    #[test]
    fn settings_defaults_are_permissive() {
        let settings: Settings = serde_json::from_str("{}").expect("parses");
        assert!(settings.show_accessories);
        assert!(settings.show_lore);
        assert!(settings.show_icons);
        assert!(settings.show_offline_icons);
        assert!(settings.show_special_icons);
        assert!(settings.use_modpack_icons);
        assert!(settings.show_online_activity);
        assert!(!settings.disable_regional_effects_prompt);

        let parsed: Settings = serde_json::from_str(
            r#"{"type":"cloud","showIcons":false,"externalCapes":[{"service":"mantle","name":"Mantle","enabled":true,"replace":false}]}"#,
        )
        .expect("parses");
        assert_eq!(parsed.kind.as_deref(), Some("cloud"));
        assert!(!parsed.show_icons);
        assert!(parsed.show_lore); // untouched default
        assert_eq!(parsed.external_capes.len(), 1);
        assert_eq!(parsed.external_capes[0].service.as_deref(), Some("mantle"));
    }

    #[test]
    fn search_response_envelopes_parse() {
        let json = r#"{
            "results": [
                {"type":"accessory","accessory":{"id":"lYMvE","name":"flying cross","attachment":"body",
                 "frames":16,"ticksPerFrame":5,"model":"https://cdn/x.json","texture":"https://cdn/x.png",
                 "flags":0,"usesUvRotations":true}},
                {"type":"animated_texture_cosmetic","animatedTextureCosmetic":{"id":"abcde","name":"Cape",
                 "texture":"https://cdn/y.png","frames":8,"ticksPerFrame":1,"flags":0}},
                {"type":"texture_cosmetic","textureCosmetic":{"id":"zzz","name":"Static","texture":"https://cdn/z.png"}},
                {"type":"cosmetic","cosmetic":{"id":"base","name":"Plain"}}
            ],
            "pageSize":20,"page":1,"count":4,"estimatedPages":1
        }"#;
        let resp: CosmeticsSearchResponse = serde_json::from_str(json).expect("parses");
        assert_eq!(resp.results.len(), 4);
        assert_eq!(resp.page_size, 20);
        assert_eq!(resp.estimated_pages, 1);
        assert_eq!(resp.results[0].name(), Some("flying cross"));
        assert_eq!(resp.results[0].accessory.as_ref().unwrap().frames, 16.0);
        assert_eq!(resp.results[1].id(), Some("abcde"));
        assert_eq!(
            resp.results[2]
                .texture_cosmetic
                .as_ref()
                .unwrap()
                .texture
                .as_deref(),
            Some("https://cdn/z.png")
        );
        assert_eq!(resp.results[3].name(), Some("Plain"));
        assert!(resp.results[0].cosmetic.is_none());
    }

    #[test]
    fn request_bodies_omit_absent_fields() {
        let dto = CreateOutfitDto {
            name: Some("fit".into()),
            public: Some(false),
            ..Default::default()
        };
        let json = serde_json::to_string(&dto).expect("serialises");
        assert_eq!(json, r#"{"name":"fit","public":false}"#);

        let full = CreateOutfitDto {
            name: Some("fit".into()),
            public: Some(true),
            cloak: Some(Some("abc".into())),
            elytra: Some(None),
            accessories: Some(vec![CreateOutfitAccessoryDto {
                id: "lYMvE".into(),
                offset: [0.0, 11.5, 0.0],
                mirrored: true,
                flags: -1,
            }]),
        };
        let json = serde_json::to_string(&full).expect("serialises");
        assert_eq!(
            json,
            r#"{"name":"fit","public":true,"cloak":"abc","elytra":null,"accessories":[{"id":"lYMvE","offset":[0.0,11.5,0.0],"mirrored":true,"flags":-1}]}"#
        );

        let search = SearchCosmeticsDto {
            query: Some("halo".into()),
            page_size: Some(20),
            page: Some(1),
            attachments: Some(vec!["cloak".into(), "head".into()]),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&search).unwrap(),
            r#"{"query":"halo","pageSize":20,"page":1,"attachments":["cloak","head"]}"#
        );

        let lore = UpdateLoreDto {
            kind: "title".into(),
            content: "the cool".into(),
            color: None,
        };
        assert_eq!(
            serde_json::to_string(&lore).unwrap(),
            r#"{"type":"title","content":"the cool"}"#
        );
    }

    #[test]
    fn client_configuration() {
        let api = Api::new();
        assert_eq!(api.base(), DEFAULT_BASE);
        assert_eq!(api.jwt(), None);

        let api = Api::with_base("http://localhost:1234/");
        assert_eq!(api.base(), "http://localhost:1234");

        let api = Api::with_base_and_jwt(DEFAULT_BASE, "a.b.c");
        assert_eq!(api.jwt(), Some("a.b.c"));

        assert!(
            concat!("Cosmetica-Sunrise/", env!("CARGO_PKG_VERSION"))
                .starts_with("Cosmetica-Sunrise/0.")
        );
    }

    #[test]
    fn error_classification() {
        assert!(ApiError::Status(401, "no".into()).is_unauthorized());
        assert!(!ApiError::Status(403, String::new()).is_unauthorized());
        assert!(ApiError::Status(502, String::new()).is_offline());
        assert!(ApiError::Status(503, String::new()).is_offline());
        assert!(ApiError::Status(504, String::new()).is_offline());
        assert!(!ApiError::Status(400, String::new()).is_offline());
        assert!(ApiError::Transport("dns".into()).is_offline());
        assert!(!ApiError::Decode("bad".into()).is_offline());
        assert_eq!(ApiError::Status(404, String::new()).status(), Some(404));
        assert_eq!(ApiError::TooLarge.status(), None);
    }

    #[test]
    fn download_rejects_non_https() {
        let api = Api::new();
        for url in [
            "http://cdn.cosmetica.cc/a.png",
            "ftp://cdn.cosmetica.cc/a.png",
            "cdn.cosmetica.cc/a.png",
            "",
        ] {
            match api.download(url) {
                Err(ApiError::Transport(msg)) => assert!(msg.contains("non-https"), "{msg}"),
                other => panic!("expected transport error for {url}, got {other:?}"),
            }
        }
    }

    #[test]
    fn encodes_path_components() {
        assert_eq!(encode_component("8ea1da2f-0efa-4044"), "8ea1da2f-0efa-4044");
        assert_eq!(encode_component("a b/c?d"), "a%20b%2Fc%3Fd");
        assert_eq!(encode_component("dé"), "d%C3%A9");
        assert_eq!(head("abcdef", 3), "abc…");
        assert_eq!(head("ab", 3), "ab");
    }

    /// Live smoke test: `cargo test -- --ignored`. Anonymous GET, read-only.
    #[test]
    #[ignore = "hits the live Cosmetica API"]
    fn live_player_lookup() {
        let api = Api::new();
        let resp = api
            .player("valoeghese")
            .expect("request succeeds")
            .expect("player exists");
        assert!(resp.is_user);
        assert!(resp.user.is_some());

        assert!(
            api.player("HermesCosTest").expect("request").is_none(),
            "404 -> None"
        );
    }
}

#[cfg(test)]
mod self_user_fixture {
    #[test]
    fn a_live_self_user_decodes() {
        let u: super::CosmeticaUser = serde_json::from_str(include_str!("../../testdata/self_user.json")).expect("decodes");
        let outfit = u.outfit.expect("outfit");
        assert_eq!(outfit.accessories.len(), 2);
    }
}
