//! The cosmetics browser (Java `gui/BrowseScreen.java` + `gui/widget/CosmeticsList.java` +
//! `gui/widget/CosmeticEntry.java`): search, sort, filter, a paged result list with thumbnails,
//! and the configure panel that previews a cosmetic on the player before equipping it.
//!
//! Layout, ported from `BrowseScreen.buildScreen` / `getStylesheet`:
//!
//! * the 3D player preview on the left (Java `createOutfitPlayer` → `OutfitPlayer`; here the local
//!   player drawn with [`DrawContext::entity`] and driven by `Store::set_preview`);
//! * the browse column on the right, 45 % of the width capped at 396 px (`browse-width`): a header
//!   row of search box + filter + sort (`BrowseScreen.java:230-243`), the results list, and the
//!   page turner (`<`, `n / pages`, `>`; `BrowseScreen.java:409-422`);
//! * the configure panel, which replaces the results while a cosmetic is selected
//!   (`BrowseScreen.java:447-734`): thumbnail, name, `by <creator>`, Mirrored (accessories) or
//!   Cloak/Elytra (capes) toggles, the X/Y/Z offset sliders clamped to the cosmetic's own ranges,
//!   the visibility-override toggles, and Equip + Cancel.
//!
//! Search is `POST /search/cosmetics` (public, so browsing works signed out). Typing is debounced
//! exactly as Java's `DebounceState`s are: 600 ms for the query, 400 ms for the page
//! (`BrowseScreen.java:79,82`); 1 tick = 50 ms, so 12 and 8 ticks.
//!
//! Selecting an entry previews it on the local player: the current account outfit plus the
//! browsed cosmetic, applied through `store().set_preview` and cleared when the view closes (the
//! mounted [`PreviewGuard`] drops with the screen's widgets, which is the only close path this
//! view cannot see).

use crate::api::{
    Accessory as ApiAccessory, AnimatedTextureCosmetic, CosmeticEnvelope, CreateOutfitAccessoryDto,
    CreateOutfitDto, Outfit, OutfitAccessory, SearchCosmeticsDto,
};
use crate::cosmetics::{AccessoryInstance, Attachment, ImageCosmetic, PlayerCosmetics};
use crate::store::store;
use crate::ui::account;
use crate::ui::hooks;
use crate::ui::preview3d;
use crate::ui::rotate::PreviewRotation;
use crate::ui::tex;
use crate::ui::{Load, Screen, describe_error, open, run_job, try_ui, ui};
use mod_api::client::widgets::{ScreenWidget, ScreenWidgets, TextField};
use mod_api::*;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

// --------------------------------------------------------------------------- Java constants

/// Java `DebounceState` for the query: 600 ms (`BrowseScreen.java:79`).
const QUERY_DEBOUNCE: u64 = 12;
/// Java `DebounceState` for the page: 400 ms (`BrowseScreen.java:82`).
const PAGE_DEBOUNCE: u64 = 8;
/// Java `dto.setPageSize(BigDecimal.valueOf(20L))` (`BrowseScreen.java:353`).
const PAGE_SIZE: i32 = 20;

/// The yaw a cape preview starts at, so its back shows (Java `BrowseScreen.java:173`
/// `outfitPlayer.setYaw(220.0f)` once the cape cosmetic loads).
const CAPE_PREVIEW_YAW: f32 = 220.0;

/// `GuiUtils.NORMAL_COLOUR`: a list row and the configure panel's background.
const NORMAL_COLOUR: u32 = 0xFF_85_85_85;
/// `GuiUtils.HIGHLIGHT_COLOUR`: the lit edge of a pop-out border.
const HIGHLIGHT_COLOUR: u32 = 0xFF_A1_A1_A1;
/// `GuiUtils.SHADE_COLOUR`: the dark edge of a pop-out border.
const SHADE_COLOUR: u32 = 0xFF_59_59_59;

/// Height of one `CosmeticEntry` (`CosmeticEntry.java:224`: `MAXIMUM_SIZE` height 40).
const ROW_H: f32 = 38.0;
/// Row pitch: the row plus the gap the entry list leaves between entries.
const ROW_PITCH: f32 = 40.0;
/// Thumbnail box inside a row (`centry_main_icon`: 38 px, 2 px padding).
const THUMB: f32 = 32.0;

/// The six search filters, in `AttachmentsEnum` order (`BrowseScreen.java:219`).
pub const FILTERS: [Filter; 6] = [
    Filter::Cloak,
    Filter::Elytra,
    Filter::Head,
    Filter::Body,
    Filter::Arm,
    Filter::Leg,
];

// --------------------------------------------------------------------------- small value types

/// `BrowseScreen.Sort` (`BrowseScreen.java:295-300`) with the API's `sortBy` values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Newest,
    Oldest,
    MostPopular,
    LeastPopular,
}

impl Sort {
    const ALL: [Sort; 4] = [Sort::Newest, Sort::Oldest, Sort::MostPopular, Sort::LeastPopular];

    /// `SearchCosmeticsDto.SortByEnum` on the wire (`BrowseScreen.java:296-299`).
    fn api(self) -> &'static str {
        match self {
            Sort::Newest => "newest",
            Sort::Oldest => "oldest",
            Sort::MostPopular => "most-popular",
            Sort::LeastPopular => "least-popular",
        }
    }

    /// English text of `label.cosmetica.sort.*` (`en_us.json`).
    fn label(self) -> &'static str {
        match self {
            Sort::Newest => "Newest",
            Sort::Oldest => "Oldest",
            Sort::MostPopular => "Most Popular",
            Sort::LeastPopular => "Least Popular",
        }
    }
}

/// One entry of the filter dropdown (`SearchCosmeticsDto.AttachmentsEnum`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Cloak,
    Elytra,
    Head,
    Body,
    Arm,
    Leg,
}

impl Filter {
    /// The `attachments` value on the wire (`SearchCosmeticsDto.AttachmentsEnum`).
    fn api(self) -> &'static str {
        match self {
            Filter::Cloak => "cloak",
            Filter::Elytra => "elytra",
            Filter::Head => "head",
            Filter::Body => "body",
            Filter::Arm => "arm",
            Filter::Leg => "leg",
        }
    }

    /// English text of `label.cosmetica.filter.*` (`en_us.json`).
    fn label(self) -> &'static str {
        match self {
            Filter::Cloak => "Cloaks",
            Filter::Elytra => "Elytras",
            Filter::Head => "Head Accessories",
            Filter::Body => "Body Accessories",
            Filter::Arm => "Arm Accessories",
            Filter::Leg => "Leg Accessories",
        }
    }
}

/// Which of the two dropdowns is open (`BrowseScreen.Menu`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Menu {
    #[default]
    None,
    Sort,
    Filter,
}

/// What kind of cosmetic one search result is, and everything the preview and the equip call need
/// from it. Built by [`Entry::from_envelope`], the port of
/// `CosmeticEntry.populateBrowseList` (`CosmeticEntry.java:400-482`).
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    /// `Type.EQUIPPABLE`: an accessory with a known attachment (`AccessoryOptions` ranges).
    Accessory {
        attachment: Attachment,
        /// `[x0, y0, z0, x1, y1, z1]` from the API `offset` field, split into per-axis ranges.
        ranges: [[f64; 2]; 3],
        /// The cosmetic's own hide-mask (`Accessory.flags`).
        flags: i32,
        model: String,
        texture: String,
        frames: u32,
        ticks: u32,
        uv: bool,
    },
    /// `Type.EQUIPPABLE`: a cape or elytra (`CapeOptions(flags)`; bit 0 cloak, bit 1 elytra).
    Cape {
        cloak: bool,
        elytra: bool,
        texture: String,
        frames: u32,
        ticks: u32,
    },
    /// `Type.EQUIPPABLE_UNSUPPORTED`: a cosmetic this mod cannot put on a player.
    Unsupported,
}

/// One row of the result list (`CosmeticEntry.CosmeticData` plus the widget's derived data).
#[derive(Clone, Debug)]
struct Entry {
    id: String,
    name: String,
    /// `Cosmetic.getCreator().getUsername()`, or Java's "Could not load creator" placeholder.
    creator: String,
    /// Thumbnail URL, extended with Java's `?width=136` when it is fetched.
    thumb: Option<String>,
    kind: Kind,
}

impl Entry {
    /// Java `CosmeticEntry.populateBrowseList`: one row per envelope, classified by type.
    fn from_envelope(envelope: &CosmeticEnvelope) -> Option<Entry> {
        let id = envelope.id()?.trim().to_owned();
        let name = envelope.name().unwrap_or("").trim().to_owned();
        if id.is_empty() {
            return None;
        }

        // `cosmetic.getCreator() == null ? "Could not load creator" : ...getUsername()`
        let creator = |user: &Option<Box<crate::api::CosmeticaUser>>| {
            user.as_ref()
                .and_then(|u| u.username.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "Could not load creator".to_owned())
        };

        if let Some(accessory) = &envelope.accessory {
            let kind = if accessory.kind.as_deref() == Some("accessory") {
                accessory_kind(accessory)
            } else {
                Kind::Unsupported
            };
            return Some(Entry {
                id,
                name,
                creator: creator(&accessory.creator),
                thumb: thumb_url(&accessory.thumbnail),
                kind,
            });
        }
        if let Some(cape) = &envelope.animated_texture_cosmetic {
            let kind = if cape.kind.as_deref() == Some("cape") {
                cape_kind(cape)
            } else {
                Kind::Unsupported
            };
            return Some(Entry {
                id,
                name,
                creator: creator(&cape.creator),
                thumb: thumb_url(&cape.thumbnail),
                kind,
            });
        }
        if let Some(texture) = &envelope.texture_cosmetic {
            return Some(Entry {
                id,
                name,
                creator: creator(&texture.base.creator),
                thumb: thumb_url(&texture.thumbnail),
                kind: Kind::Unsupported,
            });
        }
        envelope.cosmetic.as_ref().map(|cosmetic| Entry {
            id,
            name,
            creator: creator(&cosmetic.creator),
            thumb: None,
            kind: Kind::Unsupported,
        })
    }

    /// The info icon of `CosmeticEntry.Attachment` (`textures/icon/...`, 14 px in a row).
    fn icon(&self) -> &'static str {
        match &self.kind {
            Kind::Accessory { attachment, .. } => match attachment {
                Attachment::Head => "accessory_head",
                Attachment::Body => "accessory_body",
                Attachment::LeftArm => "accessory_left_arm",
                Attachment::RightArm => "accessory_right_arm",
                Attachment::LeftLeg => "accessory_left_leg",
                Attachment::RightLeg => "accessory_right_leg",
            },
            Kind::Cape { cloak: false, .. } => "cape_elytra",
            Kind::Cape { cloak: true, elytra: false, .. } => "cape_cloak",
            Kind::Cape { .. } => "cape_cape",
            Kind::Unsupported => "accessory_head",
        }
    }
}

/// Java `AccessoryOptions` ranges out of the API's six-number `offset` field
/// (`CosmeticEntry.java:146-158`: `{offset[0], offset[3]}`, `{offset[1], offset[4]}`,
/// `{offset[2], offset[5]}` — the API sends `[x0, y0, z0, x1, y1, z1]`).
fn accessory_kind(accessory: &ApiAccessory) -> Kind {
    let Some(attachment) = accessory.attachment.as_deref().and_then(Attachment::from_api) else {
        return Kind::Unsupported;
    };
    let bound = |index: usize| {
        accessory
            .offset
            .get(index)
            .copied()
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
    };
    Kind::Accessory {
        attachment,
        ranges: [[bound(0), bound(3)], [bound(1), bound(4)], [bound(2), bound(5)]],
        flags: accessory.flags,
        model: accessory.model.clone().unwrap_or_default(),
        texture: accessory.texture.clone().unwrap_or_default(),
        frames: frames_of(accessory.frames),
        ticks: frames_of(accessory.ticks_per_frame),
        uv: accessory.uses_uv_rotations,
    }
}

/// Java `new CapeOptions(cosmetic.getFlags().intValue())`: bit 0 cloak, bit 1 elytra.
fn cape_kind(cape: &AnimatedTextureCosmetic) -> Kind {
    Kind::Cape {
        cloak: cape.flags & 1 != 0,
        elytra: cape.flags & 2 != 0,
        texture: cape.texture.clone().unwrap_or_default(),
        frames: frames_of(cape.frames),
        ticks: frames_of(cape.ticks_per_frame),
    }
}

/// Java's texture pipeline clamps a frame count to at least one (spec §4.2).
fn frames_of(value: f64) -> u32 {
    if !value.is_finite() || value < 1.0 {
        return 1;
    }
    value.trunc().min(u32::MAX as f64) as u32
}

/// Java appends `?width=136` to a browse thumbnail (`CosmeticEntry.java:489`).
fn thumb_url(thumbnail: &Option<String>) -> Option<String> {
    thumbnail
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(|url| format!("{url}?width=136"))
}

/// `AccessoryOptions.Range.clampMap` (`AccessoryOptions.java:107-113`): a 0..1 slider position
/// mapped into the cosmetic's own range and clamped to it.
fn clamp_map(range: [f64; 2], slider: f32) -> f64 {
    let t = slider.clamp(0.0, 1.0) as f64;
    let value = range[0] + t * (range[1] - range[0]);
    value.clamp(range[0].min(range[1]), range[0].max(range[1]))
}

/// The offset the sliders describe, in the wire's 16ths of a block (the `OutfitAccessory.offset`
/// and `CreateOutfitAccessoryDto.offset` units, `BrowseScreen.java:610-614`).
fn offset_of(ranges: &[[f64; 2]; 3], sliders: &[f32; 3]) -> [f64; 3] {
    [
        clamp_map(ranges[0], sliders[0]),
        clamp_map(ranges[1], sliders[1]),
        clamp_map(ranges[2], sliders[2]),
    ]
}

/// `Accessory.Flag` masks in `forAllVisibilityOptions` order (`AccessoryOptions.java:43-75`).
const FLAG_MASKS: [i32; 7] = [0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40];
/// English text of `button.configureCosmetic.hide_with_*` (`en_us.json`), same order.
const FLAG_LABELS: [&str; 7] = [
    "Hide with Helmet",
    "Hide with Chestplate",
    "Hide with Leggings",
    "Hide with Boots",
    "Hide with Cloak",
    "Hide with Elytra",
    "Hide with Parrot",
];

/// The packed visibility mask of the custom overrides (`VisibilityOption.configureUserValue`).
fn vis_bits(config: &Config) -> i32 {
    let mut bits = 0;
    for (index, mask) in FLAG_MASKS.iter().enumerate() {
        if config.vis.get(index).copied().unwrap_or(false) {
            bits |= mask;
        }
    }
    bits
}

// --------------------------------------------------------------------------- state

/// The cosmetic being configured before it is equipped (`BrowseScreen.SelectedCosmeticTriple` plus
/// the option states above it, `BrowseScreen.java:89-91,455-464`).
#[derive(Clone, Debug)]
struct Config {
    id: String,
    name: String,
    /// `CosmeticData.getCreator()`, empty when the API sent none.
    creator: String,
    /// `CosmeticData.getThumbnail()`, the image the configure panel shows.
    thumb: Option<String>,
    kind: Kind,
    /// `mirroredOrCloak`: Mirrored for an accessory, "is a cloak" for a cape.
    mirror: bool,
    /// The cape's elytra toggle (defaults to true, `BrowseScreen.java:461`).
    elytra: bool,
    /// X/Y/Z slider positions in 0..1 (defaults to 0.5, `BrowseScreen.java:457-459`).
    sliders: [f32; 3],
    /// `customVisibilityOverrides`: false = the cosmetic's own mask (`BrowseScreen.java:464`).
    vis_custom: bool,
    /// Per-flag user values (`VisibilityOption.userValue`), seeded from the cosmetic's mask.
    vis: [bool; 7],
    /// `settingLock`: an equip request is in flight.
    setting: bool,
}

impl Config {
    fn new(entry: &Entry) -> Config {
        // Java starts every slider centred and both cape toggles on; the buttons only appear for
        // the kinds the cosmetic supports.
        let mut vis = [false; 7];
        if let Kind::Accessory { flags, .. } = &entry.kind {
            for (index, mask) in FLAG_MASKS.iter().enumerate() {
                vis[index] = flags & mask != 0;
            }
        }
        Config {
            id: entry.id.clone(),
            name: entry.name.clone(),
            creator: entry.creator.clone(),
            thumb: entry.thumb.clone(),
            kind: entry.kind.clone(),
            mirror: true,
            elytra: true,
            sliders: [0.5, 0.5, 0.5],
            vis_custom: false,
            vis,
            setting: false,
        }
    }

    fn is_accessory(&self) -> bool {
        matches!(self.kind, Kind::Accessory { .. })
    }
}

struct State {
    /// One flag per [`FILTERS`] entry.
    filters: [bool; 6],
    sort: Sort,
    /// The committed query, and the text typed into the search box.
    query: String,
    query_draft: String,
    query_due: Option<u64>,
    query_committed: u64,
    /// The committed page (1-based), its draft and the debounce.
    page: i32,
    page_draft: i32,
    page_due: Option<u64>,
    page_committed: u64,
    page_cap: i32,
    /// The newest search; results of older ones are dropped.
    search_id: u64,
    results: Load<Arc<Vec<Entry>>>,
    /// First visible row.
    scroll: usize,
    menu: Menu,
    selected: Option<usize>,
    config: Option<Config>,
    /// `PlanRestrictions.maxAccessories` (`BrowseScreen.java:71-77`); `None` until it arrives.
    accessory_limit: Option<i32>,
    /// Bumped when the view opens; a [`PreviewGuard`] of another session must not clear ours.
    session: u64,
    /// Whether `store().preview` currently holds this view's preview (so the view may clear it).
    preview_owned: bool,
    /// The preview player's turn (Java's `RotatableGUIPlayer`): drag to see the back.
    rot: PreviewRotation,
}

impl Default for State {
    fn default() -> Self {
        State {
            filters: [false; 6],
            sort: Sort::Newest,
            query: String::new(),
            query_draft: String::new(),
            query_due: None,
            query_committed: 0,
            page: 1,
            page_draft: 1,
            page_due: None,
            page_committed: 0,
            page_cap: 1,
            search_id: 0,
            results: Load::NotAsked,
            scroll: 0,
            menu: Menu::None,
            selected: None,
            config: None,
            accessory_limit: None,
            session: 0,
            preview_owned: false,
            rot: PreviewRotation::new(0.0),
        }
    }
}

fn cell() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(State::default()))
}

fn state() -> MutexGuard<'static, State> {
    match cell().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Non-blocking read for draw and widget callbacks: skip a frame rather than stall the renderer.
fn try_state() -> Option<MutexGuard<'static, State>> {
    match cell().try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// A selection change restarts the preview's turn: Java builds a fresh `RotatableGUIPlayer` per
/// cosmetic and only a cape starts turned away, so its back shows (`BrowseScreen.java:173`).
fn restart_rotation(s: &mut State) {
    let cape = s.config.as_ref().is_some_and(|c| matches!(c.kind, Kind::Cape { .. }));
    s.rot.restart_at(if cape { CAPE_PREVIEW_YAW } else { 0.0 });
}

// --------------------------------------------------------------------------- layout

/// Every rectangle the browse view draws or hit-tests, in GUI pixels.
#[derive(Clone, Copy, Debug)]
struct Layout {
    /// The box the 3D player is drawn in (the left half, above the bottom bar).
    preview: [f32; 4],
    /// The browse column (Java's 45 vw, max 396 px, on the right).
    column: [f32; 4],
    search: [f32; 4],
    filter: [f32; 4],
    sort: [f32; 4],
    /// Results list, and the same rectangle while the configure panel is open.
    area: [f32; 4],
    pager: [f32; 4],
    prev_page: [f32; 4],
    next_page: [f32; 4],
    back: [f32; 4],
    signin: [f32; 4],
}

/// The configure panel's boxes: the fixed superset of controls, gated by kind.
#[derive(Clone, Copy, Debug)]
struct ConfigLayout {
    panel: [f32; 4],
    thumb: [f32; 4],
    /// Row 0: Mirrored (accessory) or Cloak (cape).
    mirror: [f32; 4],
    /// Row 1: Elytra (cape).
    elytra: [f32; 4],
    /// Three sliders (accessory), below the first row.
    sliders: [[f32; 4]; 3],
    /// The "Visibility Options" label's position.
    vis_label: [f32; 2],
    vis_toggle: [f32; 4],
    /// The seven hide-with buttons, two per row.
    flags: [[f32; 4]; 7],
    equip: [f32; 4],
    cancel: [f32; 4],
}

fn layout(rect: [f32; 4]) -> Layout {
    let [x, y, w, h] = rect;
    // Java `browse-width`: `screen(45, 0)` capped at 396 px; keep the column usable.
    let column_w = (w * 0.45).min(396.0).max(220.0_f32.min(w - 20.0));
    let column_x = x + w - 12.0 - column_w;
    let column_y = y + 26.0;
    let bottom = y + h - 28.0;
    let column_h = (bottom - column_y - 4.0).max(60.0);
    let search_w = (column_w - 46.0).max(40.0);

    Layout {
        preview: [x + 12.0, column_y, (column_x - x - 24.0).max(80.0), column_h],
        column: [column_x, column_y, column_w, column_h],
        search: [column_x, column_y, search_w, 20.0],
        filter: [column_x + column_w - 42.0, column_y, 20.0, 20.0],
        sort: [column_x + column_w - 20.0, column_y, 20.0, 20.0],
        area: [column_x, column_y + 24.0, column_w, (column_h - 24.0 - 14.0).max(40.0)],
        pager: [column_x, column_y + column_h - 12.0, column_w, 12.0],
        prev_page: [column_x, column_y + column_h - 12.0, 30.0, 12.0],
        next_page: [column_x + column_w - 30.0, column_y + column_h - 12.0, 30.0, 12.0],
        back: [x + 12.0, y + h - 24.0, 100.0, 20.0],
        signin: [x + 116.0, y + h - 24.0, 180.0, 20.0],
    }
}

/// The player preview's box as `GuiEntityView` takes it (corners `x0, y0, x1, y1`): the drawn panel
/// inset from its padding and caption. The rotation's press test uses the same rectangle.
fn preview_frame(rect: [f32; 4]) -> [f32; 4] {
    let [px, py, pw, ph] = layout(rect).preview;
    [px + 8.0, py + 6.0, px + pw - 8.0, py + ph - 24.0]
}

/// The configure panel's rows (`BrowseScreen.ConfigureCosmetic`), laid out top-down inside the
/// results area with the Equip/Cancel row pinned to the bottom.
fn config_layout(panel: [f32; 4]) -> ConfigLayout {
    let [px, py, pw, ph] = panel;
    let x = px + 4.0;
    let w = (pw - 8.0).max(40.0);
    let y0 = py + 48.0;
    let row_w = w.min(150.0);
    let half = (w - 4.0) / 2.0;
    let bottom = py + ph - 22.0;

    let mut flags = [[0.0f32; 4]; 7];
    for (index, slot) in flags.iter_mut().enumerate() {
        let column = index % 2;
        let row = index / 2;
        *slot = [x + column as f32 * (half + 4.0), y0 + 112.0 + row as f32 * 20.0, half, 18.0];
    }

    ConfigLayout {
        panel,
        thumb: [x, py + 4.0, 40.0, 40.0],
        mirror: [x, y0, row_w, 18.0],
        elytra: [x, y0 + 20.0, row_w, 18.0],
        sliders: [[x, y0 + 20.0, w, 18.0], [x, y0 + 40.0, w, 18.0], [x, y0 + 60.0, w, 18.0]],
        vis_label: [x, y0 + 82.0],
        vis_toggle: [x, y0 + 92.0, row_w, 18.0],
        flags,
        equip: [x, bottom, half, 18.0],
        cancel: [x + half + 4.0, bottom, half, 18.0],
    }
}

/// How many whole rows fit in `area`.
fn visible_rows(area: [f32; 4]) -> usize {
    ((area[3] / ROW_PITCH).floor() as usize).max(1)
}

/// The rectangle of the row at `slot` (0-based, on screen).
fn row_rect(area: [f32; 4], slot: usize) -> [f32; 4] {
    [area[0], area[1] + slot as f32 * ROW_PITCH, area[2], ROW_H]
}

/// The "+" button of a row (`CosmeticEntry.button_add`, a 20x20 button at the row's end).
fn row_button(rect: [f32; 4]) -> [f32; 4] {
    [rect[0] + rect[2] - 24.0, rect[1] + (rect[3] - 20.0) / 2.0, 20.0, 20.0]
}

fn inside(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] < rect[1] + rect[3]
}

/// An open dropdown's row rectangles, hanging below its button and right-aligned with it
/// (`BrowseScreen.java:196-221`: the menu is a `Z_INDEX` overlay, wider than its 20 px button).
fn dropdown_rows(header: [f32; 4], count: usize) -> Vec<[f32; 4]> {
    let width = 150.0_f32.min(header[2] + 130.0);
    let x = header[0] + header[2] - width;
    (0..count)
        .map(|index| [x, header[1] + 22.0 + index as f32 * 18.0, width, 18.0])
        .collect()
}

/// `filters_for_kind`: the deep link other views use.
///
/// Java has no such entry point — `CosmeticsList`'s "+" opens the browser with whatever filters the
/// user last chose (`BrowseScreen.unmount` keeps query/sort/filter). The names accepted here are
/// the cosmetic kinds the API and the website use, plus the filter labels themselves; an unknown
/// or empty name leaves the filters alone.
#[allow(dead_code)]
fn filters_for_kind(kind: &str) -> [bool; 6] {
    let mut set = [false; 6];
    let normalized = kind.trim().to_ascii_lowercase().replace(['-', ' '], "_");
    let mut add = |filter: Filter| {
        if let Some(index) = FILTERS.iter().position(|known| *known == filter) {
            set[index] = true;
        }
    };
    match normalized.as_str() {
        "hat" | "hats" | "head" | "head_accessory" | "head_accessories" => add(Filter::Head),
        "shoulder_buddy" | "shoulder_buddies" | "body" | "body_accessory" | "torso" => add(Filter::Body),
        "back_bling" | "back" | "cape" | "capes" | "cloak" | "cloaks" => {
            add(Filter::Cloak);
            add(Filter::Elytra);
        }
        "elytra" | "elytras" | "wings" => add(Filter::Elytra),
        "arm" | "arms" | "arm_accessory" | "arm_accessories" => add(Filter::Arm),
        "leg" | "legs" | "leg_accessory" | "leg_accessories" => add(Filter::Leg),
        "accessory" | "accessories" => {
            add(Filter::Head);
            add(Filter::Body);
            add(Filter::Arm);
            add(Filter::Leg);
        }
        "all" | "" => {}
        other => {
            // Fall back to the API's own filter values (`cloak`, `elytra`, `head`, `body`, …).
            for filter in FILTERS {
                if filter.api() == other {
                    add(filter);
                }
            }
        }
    }
    set
}

// --------------------------------------------------------------------------- opening

/// Open the browser with `kind` preselected in the filter (see [`filters_for_kind`]).
///
/// This is the deep link the other views (Home's cosmetic slots, Wardrobe) call; nothing in this
/// file calls it, hence the `allow`.
#[allow(dead_code)]
pub fn open_for(host: &mut dyn ClientHost, kind: &str) {
    let filters = filters_for_kind(kind);
    if filters.iter().any(|set| *set) {
        let mut s = state();
        s.filters = filters;
        s.page = 1;
        s.page_draft = 1;
        s.query_due = None;
        s.page_due = None;
    }
    open(host, Screen::Browse);
}

/// This view opening: start a fresh search, keeping query/sort/filter (`BrowseScreen.unmount`
/// keeps them; `Results.build` resets the page to 1).
pub fn on_open(host: &mut dyn ClientHost) {
    let now = store().tick;
    {
        let mut s = state();
        s.session = s.session.wrapping_add(1);
        s.page = 1;
        s.page_draft = 1;
        s.page_due = None;
        s.query_due = None;
        s.query_committed = now;
        s.page_committed = now;
        s.scroll = 0;
        s.menu = Menu::None;
        s.selected = None;
        s.config = None;
        s.preview_owned = false;
        s.results = Load::Loading;
        restart_rotation(&mut s);
    }
    // Whatever was previewed before we opened is not ours to keep.
    store().set_preview(None);
    account::refresh(false);
    let _ = host;
    search_now();
    request_limit();
}

/// `GET /premium/restrictions` for `maxAccessories` (Java's constructor).
fn request_limit() {
    if !account::signed_in() {
        return;
    }
    run_job(
        "browse-limit",
        |api| api.premium_restrictions().map_err(|e| describe_error(&e)),
        |_host, result| {
            if let Ok(restrictions) = result {
                if let Some(mut s) = try_state() {
                    s.accessory_limit = Some(restrictions.max_accessories);
                }
            }
        },
    );
}

// --------------------------------------------------------------------------- searching

/// Java's `DebounceState`: commit at once when the last commit is older than `window`, else at
/// `now + window` (only the newest value is committed).
fn debounce(now: u64, last_commit: u64, window: u64) -> Option<u64> {
    (now.saturating_sub(last_commit) <= window).then_some(now + window)
}

/// The request body Java builds in `Results.build` (`BrowseScreen.java:348-354`).
fn search_dto(query: &str, sort: Sort, filters: &[bool; 6], page: i32) -> SearchCosmeticsDto {
    let attachments: Vec<String> = FILTERS
        .iter()
        .enumerate()
        .filter(|(index, _)| filters.get(*index).copied().unwrap_or(false))
        .map(|(_, filter)| filter.api().to_owned())
        .collect();
    SearchCosmeticsDto {
        query: Some(query.to_owned()),
        page_size: Some(PAGE_SIZE),
        page: Some(page.max(1)),
        attachments: (!attachments.is_empty()).then_some(attachments),
        sort_by: Some(sort.api().to_owned()),
        ..SearchCosmeticsDto::default()
    }
}

/// The search box changed (Java `query.set`, debounced 600 ms).
fn set_query(text: &str) {
    let now = store().tick;
    let commit = {
        let Some(mut s) = try_state() else { return };
        if s.query_draft == text {
            return;
        }
        s.query_draft = text.to_owned();
        s.page = 1;
        s.page_draft = 1;
        s.page_due = None;
        s.query_due = debounce(now, s.query_committed, QUERY_DEBOUNCE);
        s.query_due.is_none()
    };
    if commit {
        search_now();
    }
}

/// Run the search for the committed query/sort/filters/page, dropping older results.
fn search_now() {
    let now = store().tick;
    let (query, sort, filters, page, id) = {
        let mut s = state();
        s.query = s.query_draft.clone();
        s.page = s.page_draft.max(1);
        s.query_due = None;
        s.query_committed = now;
        s.search_id = s.search_id.wrapping_add(1);
        (s.query.clone(), s.sort, s.filters, s.page, s.search_id)
    };
    {
        let mut s = state();
        s.results = Load::Loading;
        s.selected = None;
        s.config = None;
        s.scroll = 0;
        restart_rotation(&mut s);
    }
    clear_preview();
    let dto = search_dto(&query, sort, &filters, page);
    run_job(
        "browse-search",
        move |api| api.search_cosmetics(&dto).map_err(|e| describe_error(&e)),
        move |host, result| {
            let mut s = state();
            if s.search_id != id {
                return;
            }
            match result {
                Ok(response) => {
                    let entries: Vec<Entry> =
                        response.results.iter().filter_map(Entry::from_envelope).collect();
                    s.page_cap = response.estimated_pages.max(1);
                    s.page = response.page.max(1);
                    s.results = Load::Ready(Arc::new(entries));
                    s.scroll = 0;
                }
                Err(error) => {
                    s.results = Load::Failed(error.clone());
                    drop(s);
                    ui().say(host, format!("Search failed: {error}"), false);
                }
            }
        },
    );
}

/// Change the sort (resets the page like Java's `Results.build`).
fn set_sort(sort: Sort) {
    {
        let mut s = state();
        s.sort = sort;
        s.menu = Menu::None;
        s.page = 1;
        s.page_draft = 1;
    }
    search_now();
}

/// Flip one filter (Java `DropdownToggles`).
fn toggle_filter(index: usize) {
    {
        let mut s = state();
        if let Some(slot) = s.filters.get_mut(index) {
            *slot = !*slot;
        }
        s.page = 1;
        s.page_draft = 1;
        s.menu = Menu::None;
    }
    search_now();
}

/// Turn the page (`BrowseScreen.java:415-419`; the debounce is Java's 400 ms page state). The
/// button works on the draft page (`page.peek()` in Java) so repeated presses advance.
fn turn_page(delta: i32) {
    let now = store().tick;
    let commit = {
        let Some(mut s) = try_state() else { return };
        let next = (s.page_draft + delta).clamp(1, s.page_cap.max(1));
        if next == s.page_draft {
            return;
        }
        s.page_draft = next;
        s.page_due = debounce(now, s.page_committed, PAGE_DEBOUNCE);
        s.page_due.is_none()
    };
    if commit {
        search_now();
    }
}

// --------------------------------------------------------------------------- preview

/// Apply (or clear) the preview of the selected cosmetic on the local player.
fn sync_preview() {
    let config = {
        let Some(s) = try_state() else { return };
        s.config.clone()
    };
    let Some(config) = config else {
        clear_preview();
        return;
    };
    if matches!(config.kind, Kind::Unsupported) {
        clear_preview();
        return;
    }
    // The account's current look is the base (Java `Cosmetica.OWN_COSMETICS`); signed out there
    // is nothing to put the cosmetic on, so the preview is the cosmetic alone.
    let base = {
        let st = store();
        match st.local_uuid.and_then(|uuid| st.cosmetics(uuid)) {
            Some(cosmetics) => (*cosmetics).clone(),
            None => PlayerCosmetics::default(),
        }
    };
    let desired = preview_of(&config, base);
    {
        // Comparing against the store keeps the preview in step with the account's cosmetics as
        // they arrive, without rebuilding (and re-queueing the assets) every tick.
        let st = store();
        if st.preview.as_deref() == Some(&desired) {
            drop(st);
            if let Some(mut s) = try_state() {
                s.preview_owned = true;
            }
            return;
        }
    }
    store().set_preview(Some(desired));
    if let Some(mut s) = try_state() {
        s.preview_owned = true;
    }
}

/// Java `BrowseScreen.createOutfitPlayer`'s overrides: accessories are appended to the outfit's own
/// list with the configured offset and mirroring; a cape replaces the cloak/elytra slot when its
/// toggle is on (Java's `configureOverride(CAPE/ELYTRA, null)` leaves the outfit's own cosmetic).
fn preview_of(config: &Config, mut base: PlayerCosmetics) -> PlayerCosmetics {
    match &config.kind {
        Kind::Accessory { attachment, ranges, flags, model, texture, frames, ticks, uv } => {
            if model.is_empty() || texture.is_empty() {
                return base;
            }
            let effective = if config.vis_custom { vis_bits(config) } else { *flags };
            base.accessories.push(AccessoryInstance {
                id: config.id.clone(),
                name: config.name.clone(),
                attachment: *attachment,
                model_url: model.clone(),
                texture_url: texture.clone(),
                frames: *frames,
                ticks_per_frame: *ticks,
                uses_uv_rotations: *uv,
                offset: offset_of(ranges, &config.sliders).map(|value| value as f32),
                mirrored: config.mirror,
                flags: effective.max(0) as u32,
            });
        }
        Kind::Cape { cloak, elytra, texture, frames, ticks } => {
            if texture.is_empty() {
                return base;
            }
            let image = ImageCosmetic {
                id: config.id.clone(),
                name: config.name.clone(),
                texture_url: texture.clone(),
                frames: *frames,
                ticks_per_frame: *ticks,
            };
            if *cloak && config.mirror {
                base.cloak = Some(image.clone());
            }
            if *elytra && config.elytra {
                base.elytra = Some(image);
            }
        }
        Kind::Unsupported => {}
    }
    base
}

fn clear_preview() {
    let owned = match try_state() {
        Some(mut s) => {
            let owned = s.preview_owned;
            s.preview_owned = false;
            owned
        }
        // The lock is busy: the store still needs clearing, and the next tick retries anyway.
        None => true,
    };
    if owned {
        store().set_preview(None);
    }
}

// --------------------------------------------------------------------------- equipping

/// Why the Equip button is disabled (`BrowseScreen.java:650-691` and its tooltips).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Block {
    None,
    SignedOut,
    InFlight,
    Unsupported,
    /// `outfit.getAccessories().size() >= accessoryLimit`.
    Limit(usize, i32),
    /// An accessory with the same id and mirroring is already on the outfit.
    Duplicate { mirrored: bool },
}

impl Block {
    /// The tooltip line, from `tooltip.cosmetica.*` (`en_us.json`).
    fn tooltip(self) -> Option<String> {
        match self {
            Block::None => None,
            Block::SignedOut => Some("Sign in to Cosmetica to equip cosmetics.".to_owned()),
            Block::InFlight => Some("Equipping...".to_owned()),
            Block::Unsupported => {
                Some("Unknown Cosmetic Type. Please update your Cosmetica version!".to_owned())
            }
            Block::Limit(have, limit) => Some(format!("Accessory limit reached: {have}/{limit}")),
            Block::Duplicate { mirrored: false } => {
                Some("You have already equipped this accessory unmirrored!".to_owned())
            }
            Block::Duplicate { mirrored: true } => {
                Some("You have already equipped this accessory mirrored!".to_owned())
            }
        }
    }
}

/// Compute why Equip is disabled right now. Reads this view's state first, then the account, never
/// both at once.
fn equip_block() -> Block {
    let (config, limit) = {
        let Some(s) = try_state() else { return Block::None };
        (s.config.clone(), s.accessory_limit)
    };
    let Some(config) = config else { return Block::None };
    if matches!(config.kind, Kind::Unsupported) {
        return Block::Unsupported;
    }
    if !account::signed_in() {
        return Block::SignedOut;
    }
    if config.setting {
        return Block::InFlight;
    }
    let outfit = account::me().and_then(|me| me.outfit).map(|boxed| *boxed);
    let Some(outfit) = outfit else { return Block::None };
    if config.is_accessory() {
        if let Some(limit) = limit {
            if outfit.accessories.len() >= limit.max(0) as usize {
                return Block::Limit(outfit.accessories.len(), limit);
            }
        }
        for slot in &outfit.accessories {
            let same = slot.accessory.as_ref().and_then(|a| a.id.as_deref()) == Some(config.id.as_str());
            if same && slot.mirrored == config.mirror {
                return Block::Duplicate { mirrored: config.mirror };
            }
        }
    }
    Block::None
}

/// One existing outfit slot as the API's body takes it (Java `EquipUtil.dtoFromAccessory`: the slot
/// offset in 16ths, its mirroring, and `-1` flags when the outfit left the cosmetic's own mask).
fn slot_dto(slot: &OutfitAccessory) -> CreateOutfitAccessoryDto {
    let component = |index: usize| {
        slot.offset
            .get(index)
            .copied()
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
    };
    CreateOutfitAccessoryDto {
        id: slot.accessory.as_ref().and_then(|a| a.id.clone()).unwrap_or_default(),
        offset: [component(0), component(1), component(2)],
        mirrored: slot.mirrored,
        flags: slot.flags,
    }
}

/// The body Java's submit button builds (`BrowseScreen.java:580-627`).
fn equip_dto(config: &Config, outfit: Option<&Outfit>) -> Option<CreateOutfitDto> {
    match &config.kind {
        Kind::Accessory { ranges, .. } => {
            let mut accessories: Vec<CreateOutfitAccessoryDto> = outfit
                .map(|o| o.accessories.iter().map(slot_dto).collect())
                .unwrap_or_default();
            accessories.push(CreateOutfitAccessoryDto {
                id: config.id.clone(),
                offset: offset_of(ranges, &config.sliders),
                mirrored: config.mirror,
                flags: if config.vis_custom { vis_bits(config) } else { -1 },
            });
            Some(CreateOutfitDto {
                accessories: Some(accessories),
                ..CreateOutfitDto::default()
            })
        }
        Kind::Cape { cloak, elytra, .. } => Some(CreateOutfitDto {
            cloak: (*cloak && config.mirror).then(|| Some(config.id.clone())),
            elytra: (*elytra && config.elytra).then(|| Some(config.id.clone())),
            ..CreateOutfitDto::default()
        }),
        Kind::Unsupported => None,
    }
}

/// Equip the configured cosmetic into the account's outfit (`PATCH /outfits/{id}`), or create an
/// outfit first when the account has none and then equip that (`PUT /outfits`, `POST /outfits/{id}`).
fn equip(host: &mut dyn ClientHost) {
    if !account::signed_in() {
        ui().say(host, "Sign in to Cosmetica to equip cosmetics.", false);
        return;
    }
    let block = equip_block();
    if block != Block::None {
        if let Some(line) = block.tooltip() {
            ui().say(host, line, false);
        }
        return;
    }
    let config = {
        let Some(s) = try_state() else { return };
        s.config.clone()
    };
    let Some(config) = config else { return };
    // Without the account there is no way to know the outfit's existing accessories: sending the
    // new one alone would drop them, so wait for the fetch instead.
    let Some(me) = account::me() else {
        account::refresh(false);
        ui().note("Loading your account...".to_owned());
        return;
    };
    let outfit = me.outfit.map(|boxed| *boxed);
    let Some(dto) = equip_dto(&config, outfit.as_ref()) else { return };
    let outfit_id = outfit.as_ref().and_then(|o| o.id.clone());

    if let Some(mut s) = try_state() {
        if let Some(current) = s.config.as_mut() {
            current.setting = true;
        }
    }
    let name = config.name.clone();
    ui().note(format!("Equipping {name}..."));
    run_job(
        "browse-equip",
        move |api| -> Result<(), String> {
            match outfit_id {
                Some(id) => api.modify_outfit(&id, &dto).map(|_| ()).map_err(|e| describe_error(&e)),
                None => {
                    // Java disables Equip with "No Outfit Equipped" here (`BrowseScreen.java:654`);
                    // this view creates an outfit first so the press still does what it says.
                    let mut create = dto.clone();
                    create.name = Some("My Outfit".to_owned());
                    create.public = Some(false);
                    let made = api.create_outfit(&create).map_err(|e| describe_error(&e))?;
                    match made.id {
                        Some(id) => api.equip_outfit(&id).map(|_| ()).map_err(|e| describe_error(&e)),
                        None => Ok(()),
                    }
                }
            }
        },
        move |host, result| {
            if let Some(mut s) = try_state() {
                if let Some(current) = s.config.as_mut() {
                    current.setting = false;
                }
            }
            match result {
                Ok(()) => {
                    if let Some(mut s) = try_state() {
                        s.config = None;
                        s.selected = None;
                        restart_rotation(&mut s);
                    }
                    clear_preview();
                    account::changed();
                    super::request_outfits(true);
                    ui().say(host, format!("Now wearing {name}."), false);
                }
                Err(error) => ui().say(host, format!("Could not equip {name}: {error}"), false),
            }
        },
    );
}

// --------------------------------------------------------------------------- widgets

/// A mounted button whose label, visibility and enabled state follow this view's state every frame
/// (Java re-builds its Kupe components instead; the engine polls a mounted widget each frame).
struct PanelButton {
    control: Control,
    rect: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    SignIn,
    Back,
    Equip,
    Cancel,
    Mirror,
    Cloak,
    Elytra,
    VisibilityToggle,
    Flag(usize),
}

impl PanelButton {
    fn new(control: Control, rect: [f32; 4]) -> Self {
        PanelButton { control, rect }
    }

    /// The panel state this button depends on, read once (a draw/click path: never hold another
    /// lock here).
    fn config(&self) -> Option<Config> {
        try_state().and_then(|s| s.config.clone())
    }

    fn label(&self, config: &Config) -> String {
        let yes_no = |value: bool| if value { "Yes" } else { "No" };
        match self.control {
            Control::Equip => "Equip".to_owned(),
            Control::Cancel => "Cancel".to_owned(),
            Control::Mirror => format!("Mirrored: {}", yes_no(config.mirror)),
            Control::Cloak => format!("Cloak: {}", yes_no(config.mirror)),
            Control::Elytra => format!("Elytra: {}", yes_no(config.elytra)),
            Control::VisibilityToggle => {
                if config.vis_custom {
                    "Custom".to_owned()
                } else {
                    "Default".to_owned()
                }
            }
            Control::Flag(index) => format!(
                "{}: {}",
                FLAG_LABELS.get(index).copied().unwrap_or("Visibility"),
                yes_no(config.vis.get(index).copied().unwrap_or(false))
            ),
            Control::SignIn | Control::Back => String::new(),
        }
    }

    /// Whether the control applies to the configured cosmetic's kind.
    fn applies(&self, config: Option<&Config>) -> bool {
        let Some(config) = config else { return false };
        match self.control {
            Control::Equip | Control::Cancel => true,
            Control::Mirror => config.is_accessory(),
            // `CapeOptions` draws a toggle only for the slots the cape supports (`flags` bit 0
            // cloak, bit 1 elytra).
            Control::Cloak => matches!(config.kind, Kind::Cape { cloak: true, .. }),
            Control::Elytra => matches!(config.kind, Kind::Cape { elytra: true, .. }),
            Control::VisibilityToggle | Control::Flag(_) => config.is_accessory(),
            Control::SignIn | Control::Back => true,
        }
    }
}

impl ScreenWidget for PanelButton {
    fn bounds(&self) -> [f32; 4] {
        self.rect
    }

    fn visible(&self) -> bool {
        match self.control {
            Control::SignIn => !account::signed_in(),
            Control::Back => true,
            _ => {
                let config = self.config();
                self.applies(config.as_ref())
            }
        }
    }

    fn active(&self) -> bool {
        if self.control == Control::Equip {
            return equip_block() == Block::None;
        }
        true
    }

    fn render(
        &mut self,
        _host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        _mouse: [f32; 2],
        hovered: bool,
        focused: bool,
        _partial_tick: f32,
    ) {
        let config = self.config();
        let label = match self.control {
            Control::SignIn => "Sign in to Cosmetica".to_owned(),
            Control::Back => "Back".to_owned(),
            _ => match config.as_ref() {
                Some(config) => self.label(config),
                None => return,
            },
        };
        let active = self.active();
        let lit = active && (hovered || focused);
        let sprite = if !active {
            "widget/button_disabled"
        } else if lit {
            "widget/button_highlighted"
        } else {
            "widget/button"
        };
        draw.gui_nine_slice(sprite, self.rect, 0xFFFF_FFFF);
        let colour = if active { 0xFFFF_FFFF } else { 0xFF_A0_A0_A0 };
        let width = draw.text_width(&label);
        draw.text(
            &label,
            [self.rect[0] + (self.rect[2] - width) / 2.0, self.rect[1] + 6.0],
            colour,
            true,
        );

        if hovered && !active && self.control == Control::Equip {
            if let Some(line) = equip_block().tooltip() {
                let at = [self.rect[0], self.rect[1] - 8.0];
                let _ = draw.gui_tooltip(&[Text::literal(line)], at);
            }
        }
    }

    fn mouse_clicked(
        &mut self,
        host: &mut dyn ClientHost,
        _mouse: [f32; 2],
        button: i32,
        _modifiers: u32,
        _double_click: bool,
    ) -> bool {
        if button != 0 {
            return false;
        }
        match self.control {
            Control::SignIn => {
                hooks::request_login(host);
            }
            Control::Back => {
                clear_preview();
                open(host, Screen::Home);
            }
            Control::Equip => equip(host),
            Control::Cancel => {
                if let Some(mut s) = try_state() {
                    s.config = None;
                    s.selected = None;
                    restart_rotation(&mut s);
                }
                clear_preview();
            }
            Control::Mirror | Control::Cloak => {
                flip(|config| config.mirror = !config.mirror);
            }
            Control::Elytra => {
                flip(|config| config.elytra = !config.elytra);
            }
            Control::VisibilityToggle => {
                flip(|config| config.vis_custom = !config.vis_custom);
            }
            Control::Flag(index) => {
                flip(|config| {
                    if let Some(slot) = config.vis.get_mut(index) {
                        *slot = !*slot;
                    }
                });
            }
        }
        true
    }
}

/// Change the configure state and re-preview it.
fn flip(change: impl FnOnce(&mut Config)) {
    if let Some(mut s) = try_state() {
        if let Some(config) = s.config.as_mut() {
            change(config);
        }
    }
    sync_preview();
}

/// An X/Y/Z offset slider (`BrowseScreen.SliderWidget` + `AccessoryOptions.Range`): drag along the
/// track, 0..1, mapped into the cosmetic's own range when drawn and equipped.
struct PanelSlider {
    axis: usize,
    rect: [f32; 4],
}

impl PanelSlider {
    fn new(axis: usize, rect: [f32; 4]) -> Self {
        PanelSlider { axis, rect }
    }

    fn config(&self) -> Option<Config> {
        try_state().and_then(|s| s.config.clone())
    }

    fn set_from(&self, mouse: [f32; 2]) {
        let t = ((mouse[0] - self.rect[0]) / self.rect[2].max(1.0)).clamp(0.0, 1.0);
        if let Some(mut s) = try_state() {
            if let Some(config) = s.config.as_mut() {
                if let Some(slot) = config.sliders.get_mut(self.axis) {
                    *slot = t;
                }
            }
        }
        sync_preview();
    }
}

impl ScreenWidget for PanelSlider {
    fn bounds(&self) -> [f32; 4] {
        self.rect
    }

    fn visible(&self) -> bool {
        self.config().is_some_and(|config| match &config.kind {
            // Java only shows a slider for an axis with a non-empty range (`BrowseScreen.java:512`).
            Kind::Accessory { ranges, .. } => (ranges[self.axis][1] - ranges[self.axis][0]).abs() > 0.0,
            _ => false,
        })
    }

    fn render(
        &mut self,
        _host: &dyn ClientHost,
        draw: &mut dyn DrawContext,
        _mouse: [f32; 2],
        hovered: bool,
        focused: bool,
        _partial_tick: f32,
    ) {
        let Some(config) = self.config() else { return };
        let (range, value) = match &config.kind {
            Kind::Accessory { ranges, .. } => (ranges[self.axis], config.sliders[self.axis]),
            _ => return,
        };
        let [x, y, w, h] = self.rect;
        let sprite = if hovered || focused {
            "widget/button_highlighted"
        } else {
            "widget/button"
        };
        draw.gui_nine_slice(sprite, self.rect, 0xFFFF_FFFF);
        draw.fill([x + 4.0, y + h / 2.0 - 2.0, w - 8.0, 4.0], 0xFF_20_20_20);
        let knob = x + 4.0 + (w - 12.0) * value.clamp(0.0, 1.0);
        draw.fill([knob, y + 2.0, 8.0, h - 4.0], 0xFF_C0_C0_C0);
        // `button.cosmetica.equip.{x,y,z}`: `X: %s` with `%.1f` of the clamped value.
        let axis = ["X", "Y", "Z"][self.axis.min(2)];
        let label = format!("{axis}: {:.1}", clamp_map(range, value));
        let width = draw.text_width(&label);
        draw.text(&label, [x + (w - width) / 2.0, y + 5.0], 0xFFFF_FFFF, true);
    }

    fn mouse_clicked(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        button: i32,
        _modifiers: u32,
        _double_click: bool,
    ) -> bool {
        if button != 0 {
            return false;
        }
        self.set_from(mouse);
        true
    }

    fn mouse_dragged(
        &mut self,
        _host: &mut dyn ClientHost,
        mouse: [f32; 2],
        button: i32,
        _delta: [f32; 2],
        _modifiers: u32,
    ) -> bool {
        if button != 0 {
            return false;
        }
        self.set_from(mouse);
        true
    }
}

/// Clears this view's preview when the screen's widgets are dropped: Escape, the key bindings and
/// a death all close the mod screen without calling back into this module.
struct PreviewGuard {
    session: u64,
}

impl ScreenWidget for PreviewGuard {
    fn bounds(&self) -> [f32; 4] {
        [0.0, 0.0, 1.0, 1.0]
    }

    fn visible(&self) -> bool {
        false
    }

    fn active(&self) -> bool {
        false
    }
}

impl Drop for PreviewGuard {
    fn drop(&mut self) {
        let ours = {
            let Some(mut s) = try_state() else { return };
            if s.session != self.session {
                return;
            }
            s.preview_owned = false;
            true
        };
        if ours {
            store().set_preview(None);
        }
    }
}

/// `screen_init_post`: the search box, the sort/filter buttons, Back, the sign-in prompt and every
/// control of the configure panel.
pub fn init_widgets(_host: &dyn ClientHost, screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let layout = layout(screen.rect);
    let panel = config_layout(layout.area);
    let (query, session) = {
        let s = state();
        (s.query_draft.clone(), s.session)
    };

    let field = TextField::new(layout.search, 32)
        .value(query)
        .hint(Text::literal("Search..."))
        .on_change(|text, _host| set_query(text))
        .on_submit(|text, _host| {
            set_query(text);
            search_now();
        });
    widgets.add_text_field(field);

    widgets.add_widget(Box::new(PanelButton::new(Control::SignIn, layout.signin)));
    widgets.add_widget(Box::new(PanelButton::new(Control::Back, layout.back)));

    widgets.add_widget(Box::new(PanelButton::new(Control::Equip, panel.equip)));
    widgets.add_widget(Box::new(PanelButton::new(Control::Cancel, panel.cancel)));
    widgets.add_widget(Box::new(PanelButton::new(Control::Mirror, panel.mirror)));
    widgets.add_widget(Box::new(PanelButton::new(Control::Cloak, panel.mirror)));
    widgets.add_widget(Box::new(PanelButton::new(Control::Elytra, panel.elytra)));
    widgets.add_widget(Box::new(PanelButton::new(Control::VisibilityToggle, panel.vis_toggle)));
    for (index, rect) in panel.flags.iter().enumerate() {
        widgets.add_widget(Box::new(PanelButton::new(Control::Flag(index), *rect)));
    }
    for (axis, rect) in panel.sliders.iter().enumerate() {
        widgets.add_widget(Box::new(PanelSlider::new(axis, *rect)));
    }
    widgets.add_widget(Box::new(PreviewGuard { session }));
}

// --------------------------------------------------------------------------- drawing

/// One row: the thumbnail, its name, the attachment icon and creator, and the "+" that opens the
/// configure panel (`CosmeticEntry.build`).
fn draw_row(draw: &mut dyn DrawContext, entry: &Entry, rect: [f32; 4], selected: bool) {
    // `centry_normal_colour`: NORMAL_COLOUR with GuiUtils.POPOUT_BORDER.
    draw.fill(rect, NORMAL_COLOUR);
    draw.fill([rect[0], rect[1], rect[2], 1.0], HIGHLIGHT_COLOUR);
    draw.fill([rect[0], rect[1], 1.0, rect[3]], HIGHLIGHT_COLOUR);
    draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], SHADE_COLOUR);
    draw.fill([rect[0] + rect[2] - 1.0, rect[1], 1.0, rect[3]], SHADE_COLOUR);
    if selected {
        // `entrylist-selected`: a white 1 px border (`EntryList.makeStylesheet`).
        let border = 0xFF_FF_FF_FF;
        draw.fill([rect[0], rect[1], rect[2], 1.0], border);
        draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], border);
        draw.fill([rect[0], rect[1], 1.0, rect[3]], border);
        draw.fill([rect[0] + rect[2] - 1.0, rect[1], 1.0, rect[3]], border);
    }

    let thumb = [rect[0] + 3.0, rect[1] + 3.0, THUMB, THUMB];
    match entry.thumb.as_deref() {
        Some(url) => {
            // Java's 8 turntable views (`CosmeticEntry.java:489-493`) are cut to the first one when
            // the thumbnail is decoded (`image::crop_tile_strips`).
            match tex::image(url) {
                Some(image) => {
                    let region = tex::region(&image);
                    let id = image.id.clone();
                    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, thumb, region, 0xFFFF_FFFF));
                }
                None => draw.fill(thumb, 0x40_00_00_00),
            }
        }
        None => draw.fill(thumb, 0x40_00_00_00),
    }

    let text_x = rect[0] + 3.0 + THUMB + 4.0;
    let max = (rect[2] - (text_x - rect[0]) - 26.0).max(20.0);
    draw.text(&truncate(draw, &entry.name, max), [text_x, rect[1] + 5.0], 0xFFFF_FFFF, true);
    let icon = [text_x, rect[1] + 19.0, 14.0, 14.0];
    blit_gui(draw, entry.icon(), icon, 0xFFFF_FFFF);
    let creator = format!("by {}", entry.creator);
    let colour = if matches!(entry.kind, Kind::Unsupported) { 0xFF_E0_C0_60 } else { 0xFF_B0_B0_B0 };
    draw.text(&truncate(draw, &creator, max - 18.0), [text_x + 18.0, rect[1] + 22.0], colour, false);
}

/// Truncate `text` with an ellipsis so it fits `width` GUI pixels.
fn truncate(draw: &dyn DrawContext, text: &str, width: f32) -> String {
    if draw.text_width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push('…');
        if draw.text_width(&probe) > width {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

/// Draw one of this mod's GUI PNGs (`assets/cosmetica/textures/gui/browse_*.png`) stretched into
/// `dst`. The whole image is sampled (`uv 0..1`), so no per-file size table is needed.
fn blit_gui(draw: &mut dyn DrawContext, name: &str, dst: [f32; 4], tint: u32) {
    let path = format!("cosmetica:textures/gui/browse_{name}.png");
    let Ok(id) = Identifier::parse(&path) else { return };
    let _ = draw.draw_gui(&mut |canvas| {
        canvas.texture(&id, dst, GuiBlitRegion::new([0.0, 0.0], [1, 1], [1, 1]), tint)
    });
}

/// The header dropdown (`BrowseScreen.java:196-221`).
fn draw_menu(
    draw: &mut dyn DrawContext,
    layout: &Layout,
    menu: Menu,
    filters: &[bool; 6],
    sort: Sort,
    mouse: [f32; 2],
) {
    let (header, labels): ([f32; 4], Vec<String>) = match menu {
        Menu::None => return,
        Menu::Sort => (
            layout.sort,
            Sort::ALL.iter().map(|value| value.label().to_owned()).collect(),
        ),
        Menu::Filter => (
            layout.filter,
            FILTERS
                .iter()
                .enumerate()
                .map(|(index, filter)| {
                    let mark = if filters.get(index).copied().unwrap_or(false) {
                        "[x] "
                    } else {
                        "[ ] "
                    };
                    format!("{mark}{}", filter.label())
                })
                .collect(),
        ),
    };
    let rows = dropdown_rows(header, labels.len());
    for (index, (rect, label)) in rows.iter().zip(labels.iter()).enumerate() {
        let hovered = inside(*rect, mouse);
        draw.fill(*rect, if hovered { 0xFF_70_70_70 } else { NORMAL_COLOUR });
        draw.fill([rect[0], rect[1], rect[2], 1.0], HIGHLIGHT_COLOUR);
        draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], SHADE_COLOUR);
        let checked = menu == Menu::Sort && Sort::ALL.get(index) == Some(&sort);
        let colour = if checked { 0xFF_FF_FF_60 } else { 0xFFFF_FFFF };
        draw.text(label, [rect[0] + 3.0, rect[1] + 5.0], colour, false);
    }
}

/// Draw the view under its mounted widgets: the preview, the browse column, the results and the
/// configure panel. Only `try_*` locks on this view's state here.
pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let layout = layout(screen.rect);
    // Snapshot this view's state, then release it before touching the store or the UI status.
    let (sort, filters, menu, results, scroll, selected, config, page, page_cap, rot) = {
        let Some(s) = try_state() else { return };
        (
            s.sort,
            s.filters,
            s.menu,
            s.results.clone(),
            s.scroll,
            s.selected,
            s.config.clone(),
            // Java's page turner reads `page.acquireInstant`, i.e. the draft page.
            s.page_draft,
            s.page_cap,
            s.rot,
        )
    };
    let signed_in = account::signed_in();

    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_10_10_10);
    let title = "Cosmetica";
    draw.text(title, [x + w / 2.0 - draw.text_width(title) / 2.0, y + 8.0], 0xFFFF_FFFF, true);

    // ---- the 3D player preview (Java `OutfitPlayer`)
    let [px, py, pw, ph] = layout.preview;
    draw.fill([px, py, pw, ph], 0x60_00_00_00);
    // Java's `RotatableGUIPlayer`: the player turns only when dragged, and stays where it was
    // left. A cape starts turned away so its back shows (`setYaw(220)`, see `restart_rotation`).
    let size = (pw.min(ph) * 0.42).max(24.0);
    let view = GuiEntityView::new(preview_frame(screen.rect), size, 0.0625, rot.look());
    let drawn = host
        .local_player()
        .map(|player| draw.entity(&GuiEntity::existing(player.entity()), view));
    if matches!(drawn, Some(Ok(()))) {
        // Our dynamic textures cannot be sampled by the engine's GUI path: the layer captured
        // this copy's cosmetics for the CPU overlay (`ui::preview3d`).
        let _ = preview3d::draw(host, draw, view);
    }
    if !matches!(drawn, Some(Ok(()))) {
        let note = "Join a world to preview cosmetics";
        draw.text(note, [px + 6.0, py + ph / 2.0 - 4.0], 0xFF_A0_A0_A0, false);
    }

    let caption = match &config {
        Some(config) => format!("Previewing: {}", config.name),
        None => "Select a cosmetic to preview it".to_owned(),
    };
    draw.text(&truncate(draw, &caption, pw - 8.0), [px + 4.0, py + ph - 26.0], 0xFF_D0_D0_D0, false);
    if !signed_in {
        let line = "Sign in to Cosmetica to wear your own outfits";
        let at = [px + 4.0, py + ph - 14.0];
        draw.text(&truncate(draw, line, pw - 8.0), at, 0xFF_C0_C0_80, false);
    }

    // ---- the browse column
    let [cx, cy, cw, ch] = layout.column;
    draw.fill([cx, cy - 2.0, cw, ch + 4.0], 0x80_00_00_00);
    draw.fill([cx, cy - 2.0, cw, 1.0], SHADE_COLOUR);
    draw.fill([cx, cy + ch + 1.0, cw, 1.0], HIGHLIGHT_COLOUR);

    // The two 20 px icon buttons of the header (`IconButton` with `textures/button/{filter,sort}.png`).
    for (icon, rect, open) in [
        ("filter", layout.filter, menu == Menu::Filter),
        ("sort", layout.sort, menu == Menu::Sort),
    ] {
        draw.fill(rect, if open || inside(rect, screen.mouse) { 0xFF_90_90_90 } else { 0xFF_50_50_50 });
        blit_gui(draw, icon, rect, 0xFFFF_FFFF);
    }

    match &config {
        Some(config) => draw_config(draw, &layout, config, signed_in),
        None => {
            draw_results(draw, &layout, &results, scroll, selected, screen.mouse);
            // Page turner: `<` / `n / pages` / `>` (`BrowseScreen.java:409-422`).
            let enabled_prev = page > 1;
            let enabled_next = page < page_cap.max(1);
            let left = if enabled_prev { "page-left" } else { "page-left-disabled" };
            let right = if enabled_next { "page-right" } else { "page-right-disabled" };
            blit_gui(draw, left, layout.prev_page, 0xFFFF_FFFF);
            blit_gui(draw, right, layout.next_page, 0xFFFF_FFFF);
            let label = format!("{page} / {}", page_cap.max(1));
            let at = [
                layout.pager[0] + (layout.pager[2] - draw.text_width(&label)) / 2.0,
                layout.pager[1] + 2.0,
            ];
            draw.text(&label, at, 0xFF_E0_E0_E0, false);
        }
    }

    draw_menu(draw, &layout, menu, &filters, sort, screen.mouse);

    // ---- the last status line from the UI (search failures, equip results)
    if let Some(status) = try_ui().and_then(|u| u.status.clone()) {
        let at = [x + 12.0, y + h - 40.0];
        draw.text(&truncate(draw, &status.0, w - 24.0), at, 0xFF_FF_FF_AA, false);
    }
}

/// The results list (`EntryList.DynamicDiv` of `CosmeticEntry`).
fn draw_results(
    draw: &mut dyn DrawContext,
    layout: &Layout,
    results: &Load<Arc<Vec<Entry>>>,
    scroll: usize,
    selected: Option<usize>,
    mouse: [f32; 2],
) {
    let area = layout.area;
    draw.fill(area, 0xFF_00_00_00);
    let mut body = |d: &mut dyn DrawContext| match results {
        Load::Ready(entries) if entries.is_empty() => {
            d.text("No cosmetics found", [area[0] + 4.0, area[1] + 4.0], 0xFF_A0_A0_A0, false);
        }
        Load::Ready(entries) => {
            for slot in 0..visible_rows(area) {
                let Some(index) = scroll.checked_add(slot) else { break };
                let Some(entry) = entries.get(index) else { break };
                let rect = row_rect(area, slot);
                draw_row(d, entry, rect, selected == Some(index));
                let plus = row_button(rect);
                let enabled = !matches!(entry.kind, Kind::Unsupported);
                let sprite = if !enabled {
                    "widget/button_disabled"
                } else if inside(plus, mouse) {
                    "widget/button_highlighted"
                } else {
                    "widget/button"
                };
                d.gui_nine_slice(sprite, plus, 0xFFFF_FFFF);
                let colour = if enabled { 0xFFFF_FFFF } else { 0xFF_A0_A0_A0 };
                d.text("+", [plus[0] + 7.0, plus[1] + 6.0], colour, true);
            }
            // The list scrolls when it holds more rows than fit: a thin bar on the right edge
            // (Java's `EntryList` draws a scrollbar outside the contents).
            let visible = visible_rows(area);
            if entries.len() > visible {
                let track = area[3];
                let thumb = (track * visible as f32 / entries.len() as f32).max(8.0);
                let steps = (entries.len() - visible) as f32;
                let t = if steps > 0.0 { scroll.min(steps as usize) as f32 / steps } else { 0.0 };
                let x = area[0] + area[2] - 3.0;
                d.fill([x, area[1], 3.0, track], 0x60_00_00_00);
                d.fill([x, area[1] + (track - thumb) * t, 3.0, thumb], 0xC0_C0_C0_C0);
            }
        }
        Load::Loading | Load::NotAsked => {
            d.text("Loading...", [area[0] + 4.0, area[1] + 4.0], 0xFF_A0_A0_A0, false);
        }
        Load::Failed(error) => {
            let line = format!("Search failed: {error}");
            d.text(&truncate(d, &line, area[2] - 8.0), [area[0] + 4.0, area[1] + 4.0], 0xFF_FF_8060, false);
        }
    };
    let _ = draw.with_scissor(area, &mut body);
}

/// The configure panel (`BrowseScreen.ConfigureCosmetic`). The controls themselves are mounted
/// widgets drawn after this; here: the panel frame, the thumbnail, the name and its creator line.
fn draw_config(draw: &mut dyn DrawContext, layout: &Layout, config: &Config, signed_in: bool) {
    let panel = config_layout(layout.area);
    let [px, py, pw, ph] = panel.panel;
    draw.fill([px, py, pw, ph], NORMAL_COLOUR);
    draw.fill([px, py, pw, 1.0], HIGHLIGHT_COLOUR);
    draw.fill([px, py, 1.0, ph], HIGHLIGHT_COLOUR);
    draw.fill([px, py + ph - 1.0, pw, 1.0], SHADE_COLOUR);
    draw.fill([px + pw - 1.0, py, 1.0, ph], SHADE_COLOUR);

    // `new Image(triple.getLeft().getThumbnail())` at 50x50 (`BrowseScreen.java:483-484,720-722`).
    let thumb = panel.thumb;
    draw.fill(thumb, 0xFF_50_50_50);
    if let Some(url) = config.thumb.as_deref() {
        match tex::image(url) {
            Some(image) => {
                let region = tex::region(&image);
                let id = image.id.clone();
                let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, thumb, region, 0xFFFF_FFFF));
            }
            None => store().want_texture(url, 8, false),
        }
    }

    let text_x = thumb[0] + thumb[2] + 4.0;
    let max = (pw - (text_x - px) - 6.0).max(20.0);
    draw.text(&truncate(draw, &config.name, max), [text_x, py + 8.0], 0xFFFF_FFFF, true);
    // `label.cosmetica.creator` is "by %s"; Java renders it italic grey.
    if !config.creator.is_empty() {
        let line = format!("by {}", config.creator);
        draw.text(&truncate(draw, &line, max), [text_x, py + 22.0], 0xFF_C8_C8_C8, false);
    }

    if config.is_accessory() {
        draw.text("Visibility Options", panel.vis_label, 0xFFFF_FFFF, false);
    }
    if config.setting {
        draw.text("Equipping...", [px + 4.0, py + ph - 40.0], 0xFF_30_30_30, false);
    } else if !signed_in {
        let line = "Sign in to Cosmetica to equip this cosmetic";
        draw.text(&truncate(draw, line, pw - 8.0), [px + 4.0, py + ph - 40.0], 0xFF_30_30_30, false);
    }
}

// --------------------------------------------------------------------------- input

/// `screen_mouse_button_pressed_pre`: rows, the page turner and the open dropdown. Mounted widgets
/// take the rest (the search field, Filter/Sort, and the panel's buttons and sliders).
pub fn click(_host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    let layout = layout(screen.rect);
    let mouse = screen.mouse;
    let (menu, config_open, results, scroll, page_cap, page) = {
        let s = state();
        (
            s.menu,
            s.config.is_some(),
            s.results.clone(),
            s.scroll,
            s.page_cap,
            s.page_draft,
        )
    };

    if menu != Menu::None {
        // The dropdown floats over everything: a click anywhere closes it, a click on a row chooses.
        let (header, count) = match menu {
            Menu::Sort => (layout.sort, Sort::ALL.len()),
            Menu::Filter => (layout.filter, FILTERS.len()),
            Menu::None => (layout.sort, 0),
        };
        let rows = dropdown_rows(header, count);
        match rows.iter().position(|rect| inside(*rect, mouse)) {
            Some(index) => match menu {
                Menu::Sort => set_sort(Sort::ALL[index]),
                Menu::Filter => toggle_filter(index),
                Menu::None => {}
            },
            None => state().menu = Menu::None,
        }
        return true;
    }

    // The preview turns when dragged (Java's `RotatableGUIPlayer`): take the press here so the
    // controls under the preview never see it; `screen_mouse_moved_pre` continues the turn. It
    // works with the configure panel open, as Java's player stays beside it.
    if state().rot.press(preview_frame(screen.rect), mouse, button) {
        return true;
    }

    // The header's two icon buttons (`IconButton` on `textures/button/{filter,sort}.png`): they work
    // in the configure panel too, as Java's z-indexed header stays on top.
    if inside(layout.filter, mouse) {
        let mut s = state();
        s.menu = if s.menu == Menu::Filter { Menu::None } else { Menu::Filter };
        return true;
    }
    if inside(layout.sort, mouse) {
        let mut s = state();
        s.menu = if s.menu == Menu::Sort { Menu::None } else { Menu::Sort };
        return true;
    }

    if config_open {
        // The panel's controls are mounted widgets; everything else there is not ours.
        return false;
    }
    // Page turner (Java `.setDisabled(page <= 1)` / `page >= pageCap`).
    if inside(layout.prev_page, mouse) {
        if page > 1 {
            turn_page(-1);
        }
        return true;
    }
    if inside(layout.next_page, mouse) {
        if page < page_cap.max(1) {
            turn_page(1);
        }
        return true;
    }

    if !inside(layout.area, mouse) {
        return false;
    }
    let slot = ((mouse[1] - layout.area[1]) / ROW_PITCH).floor();
    if slot < 0.0 {
        return true;
    }
    let Some(index) = scroll.checked_add(slot as usize) else { return true };
    let entry = match &results {
        Load::Ready(entries) => entries.get(index).cloned(),
        _ => None,
    };
    let Some(entry) = entry else { return true };

    if matches!(entry.kind, Kind::Unsupported) {
        ui().note("Unknown Cosmetic Type. Please update your Cosmetica version!".to_owned());
        return true;
    }
    select(index, &entry);
    true
}

/// `BrowseScreen.java:360-383`: selecting a result opens the configure panel and previews it.
fn select(index: usize, entry: &Entry) {
    {
        let mut s = state();
        s.selected = Some(index);
        s.config = Some(Config::new(entry));
        s.menu = Menu::None;
        restart_rotation(&mut s);
    }
    sync_preview();
}

/// `screen_mouse_moved_pre`: continue a preview drag (Java `RotatableGUIPlayer.mouseMoved`): while
/// the button is held the yaw follows the pointer's x, 1° per GUI pixel; a bare hover does nothing.
pub fn rotate_moved(mouse: [f32; 2]) {
    if let Some(mut s) = try_state() {
        s.rot.moved(mouse);
    }
}

/// `screen_mouse_button_released_pre`: the drag ends and the preview keeps the yaw it was left at
/// (Java `mouseReleased`): no snap-back, and later pointer motion no longer turns it.
pub fn rotate_release() {
    if let Some(mut s) = try_state() {
        s.rot.release();
    }
}

/// `screen_mouse_scrolled_pre`: scroll the result list.
pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    if delta == 0.0 {
        return false;
    }
    let layout = layout(screen.rect);
    if !inside(layout.area, screen.mouse) {
        return false;
    }
    let mut s = state();
    if s.config.is_some() {
        return true;
    }
    let len = match &s.results {
        Load::Ready(entries) => entries.len(),
        _ => 0,
    };
    let step = if delta > 0.0 { -1 } else { 1 };
    let max = len.saturating_sub(visible_rows(layout.area));
    s.scroll = (s.scroll as i32 + step).clamp(0, max as i32) as usize;
    true
}

/// Escape: Java closes the screen (a Kupe `Screen` closes on Escape); whatever we previewed must
/// not outlive it. An open dropdown is closed first, as an open menu is.
pub fn key(_host: &dyn ClientHost, key: &str) -> bool {
    if !(key.ends_with(".escape") || key == "escape") {
        return false;
    }
    let closed_menu = {
        let mut s = state();
        let open = s.menu != Menu::None;
        s.menu = Menu::None;
        open
    };
    clear_preview();
    closed_menu
}

/// `client_tick_post` while the view is up: debounced query/page commits and the preview.
pub fn tick(host: &mut dyn ClientHost) {
    if !(ui().screen == Some(Screen::Browse) && host.mod_screen() == Some(super::MOD_ID)) {
        clear_preview();
        return;
    }
    let now = store().tick;
    let (commit_query, commit_page) = {
        let Some(mut s) = try_state() else { return };
        let query = s.query_due.is_some_and(|due| now >= due);
        let page = s.page_due.is_some_and(|due| now >= due);
        if query {
            s.query_due = None;
        }
        if page {
            s.page_due = None;
            s.page_committed = now;
        }
        (query, page)
    };
    if commit_query || commit_page {
        search_now();
    }
    sync_preview();
}

// --------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn envelope(value: Value) -> CosmeticEnvelope {
        serde_json::from_value(value).expect("fixture parses")
    }

    /// A real search result shape (`POST /search/cosmetics`, live payload).
    fn accessory_json() -> Value {
        json!({
            "type": "accessory",
            "accessory": {
                "id": "hwE8K",
                "name": "glasses",
                "type": "accessory",
                "flags": 3,
                "frames": 1,
                "ticksPerFrame": 1,
                "usesUvRotations": false,
                "attachment": "head",
                "offset": [-6.0, 11.5, 0.0, 6.0, 13.5, 2.0],
                "creator": { "uuid": "90c55125", "username": "chlebek203", "type": "user" },
                "texture": "https://cdn.cosmetica.cc/assets/3a4/x.png",
                "thumbnail": "https://cdn.cosmetica.cc/assets/aae/y.webp",
                "model": "https://cdn.cosmetica.cc/assets/bd9/z.json"
            }
        })
    }

    fn cape_json() -> Value {
        json!({
            "type": "animated_texture_cosmetic",
            "animatedTextureCosmetic": {
                "id": "Wp61C",
                "name": "Cherry blossom",
                "type": "cape",
                "flags": 1,
                "frames": 4,
                "ticksPerFrame": 5,
                "creator": { "uuid": "d69820af", "username": "Hanazo_12", "type": "user" },
                "texture": "https://cdn.cosmetica.cc/assets/aaa/a.png",
                "thumbnail": "https://cdn.cosmetica.cc/assets/de1/b.webp"
            }
        })
    }

    #[test]
    fn an_accessory_row_carries_its_ranges_and_flags() {
        let entry = Entry::from_envelope(&envelope(accessory_json())).expect("row");
        assert_eq!(entry.id, "hwE8K");
        assert_eq!(entry.name, "glasses");
        assert_eq!(entry.creator, "chlebek203");
        assert_eq!(
            entry.thumb.as_deref(),
            Some("https://cdn.cosmetica.cc/assets/aae/y.webp?width=136")
        );
        match entry.kind {
            Kind::Accessory { attachment, ranges, flags, frames, ticks, uv, .. } => {
                assert_eq!(attachment, Attachment::Head);
                // `{offset[0], offset[3]}`, `{offset[1], offset[4]}`, `{offset[2], offset[5]}`.
                assert_eq!(ranges, [[-6.0, 6.0], [11.5, 13.5], [0.0, 2.0]]);
                assert_eq!(flags, 3);
                assert_eq!((frames, ticks, uv), (1, 1, false));
            }
            other => panic!("expected an accessory, got {other:?}"),
        }
        assert_eq!(entry.icon(), "accessory_head");
    }

    #[test]
    fn a_cape_row_reads_its_cloak_and_elytra_bits() {
        let entry = Entry::from_envelope(&envelope(cape_json())).expect("row");
        match entry.kind {
            Kind::Cape { cloak, elytra, frames, ticks, .. } => {
                assert!(cloak, "bit 0 is the cloak (CapeOptions(int))");
                assert!(!elytra, "bit 1 is the elytra");
                assert_eq!((frames, ticks), (4, 5));
            }
            other => panic!("expected a cape, got {other:?}"),
        }
        assert_eq!(entry.icon(), "cape_cloak");
    }

    #[test]
    fn unknown_cosmetic_types_are_listed_but_not_equippable() {
        let plain = envelope(json!({
            "type": "cosmetic",
            "cosmetic": { "id": "abc", "name": "Old thing", "creator": { "username": "someone" } }
        }));
        let entry = Entry::from_envelope(&plain).expect("row");
        assert_eq!(entry.kind, Kind::Unsupported);
        assert_eq!(entry.creator, "someone");

        // An accessory with an unknown attachment is `EQUIPPABLE_UNSUPPORTED` too.
        let mut broken = accessory_json();
        broken["accessory"]["attachment"] = json!("tail");
        let entry = Entry::from_envelope(&envelope(broken)).expect("row");
        assert_eq!(entry.kind, Kind::Unsupported);
    }

    #[test]
    fn a_missing_creator_gets_the_java_placeholder() {
        let mut value = accessory_json();
        value["accessory"].as_object_mut().unwrap().remove("creator");
        let entry = Entry::from_envelope(&envelope(value)).expect("row");
        assert_eq!(entry.creator, "Could not load creator");
    }

    #[test]
    fn clamps_map_slider_positions_into_the_java_ranges() {
        let range = [-6.0, 6.0];
        assert_eq!(clamp_map(range, 0.5), 0.0);
        assert_eq!(clamp_map(range, 0.0), -6.0);
        assert_eq!(clamp_map(range, 1.0), 6.0);
        // Out-of-range slider values clamp, as `Range.clamp` does.
        assert_eq!(clamp_map(range, 2.0), 6.0);
        assert_eq!(clamp_map([0.0, 0.0], 0.5), 0.0);
    }

    #[test]
    fn the_search_body_matches_the_java_dto() {
        let dto = search_dto("hat", Sort::MostPopular, &[true, false, true, false, false, false], 3);
        assert_eq!(dto.query.as_deref(), Some("hat"));
        assert_eq!(dto.page_size, Some(20));
        assert_eq!(dto.page, Some(3));
        assert_eq!(dto.sort_by.as_deref(), Some("most-popular"));
        // Java's `AttachmentsEnum` values, in the order the filter buttons list them.
        assert_eq!(dto.attachments, Some(vec!["cloak".to_owned(), "head".to_owned()]));

        let none = search_dto("", Sort::Newest, &[false; 6], 1);
        assert_eq!(none.attachments, None, "no filter leaves the field out");
        assert_eq!(none.sort_by.as_deref(), Some("newest"));
    }

    #[test]
    fn deep_links_map_cosmetic_kinds_onto_the_java_filters() {
        assert!(filters_for_kind("hat")[2]);
        assert!(filters_for_kind("shoulder buddy")[3]);
        let back_bling = filters_for_kind("back bling");
        assert!(back_bling[0] && back_bling[1], "back bling is a cloak or an elytra");
        assert!(filters_for_kind("elytra")[1] && !filters_for_kind("elytra")[0]);
        assert!(filters_for_kind("LEG")[5]);
        assert_eq!(filters_for_kind(""), [false; 6]);
        assert_eq!(filters_for_kind("nonsense"), [false; 6]);
        let accessories = filters_for_kind("accessory");
        assert!(accessories[2] && accessories[3] && accessories[4] && accessories[5]);
        assert!(!accessories[0] && !accessories[1]);
    }

    #[test]
    fn the_layout_keeps_the_browse_column_on_the_right_and_capped() {
        let layout = layout([0.0, 0.0, 1280.0, 720.0]);
        assert!(layout.column[2] <= 396.0, "Java caps `browse-width` at 396 px");
        assert!(layout.column[0] > layout.preview[0]);
        assert!(layout.column[0] + layout.column[2] <= 1280.0);
        assert!(layout.preview[2] > 0.0);
        // The page turner sits under the results.
        assert!(layout.pager[1] >= layout.area[1] + layout.area[3]);
        // The search box leaves room for the two 20 px icon buttons.
        assert!(layout.search[0] + layout.search[2] <= layout.filter[0]);
        assert!(layout.filter[0] + 20.0 <= layout.sort[0]);

        let small = super::layout([0.0, 0.0, 320.0, 240.0]);
        assert!(small.column[2] > 0.0 && small.area[3] > 0.0);
        assert!(small.preview[2] > 0.0);
    }

    #[test]
    fn the_preview_frame_is_the_drag_surface() {
        for rect in [[0.0, 0.0, 480.0, 270.0], [0.0, 0.0, 1280.0, 720.0]] {
            let panel = layout(rect).preview;
            let frame = preview_frame(rect);
            assert!(frame[2] > frame[0] && frame[3] > frame[1], "non-empty at {rect:?}");
            // Inside the drawn panel, clear of the browse column on its right.
            assert!(frame[0] >= panel[0] && frame[1] >= panel[1]);
            assert!(frame[2] <= panel[0] + panel[2] && frame[3] <= panel[1] + panel[3]);
            assert!(frame[2] <= layout(rect).column[0]);
            // A press in its middle takes the press; one on the results column does not.
            let middle = [(frame[0] + frame[2]) / 2.0, (frame[1] + frame[3]) / 2.0];
            let mut rot = PreviewRotation::new(CAPE_PREVIEW_YAW);
            assert!(rot.press(frame, middle, 0));
            let mut off = PreviewRotation::new(0.0);
            assert!(!off.press(frame, [layout(rect).column[0] + 2.0, middle[1]], 0));
        }
    }

    #[test]
    fn rows_pack_into_the_results_area() {
        let layout = layout([0.0, 0.0, 640.0, 360.0]);
        let rows = visible_rows(layout.area);
        assert!(rows >= 2);
        let first = row_rect(layout.area, 0);
        let second = row_rect(layout.area, 1);
        assert_eq!([first[0], first[1], first[2]], [layout.area[0], layout.area[1], layout.area[2]]);
        assert_eq!(first[3], ROW_H);
        assert!(second[1] > first[1] + ROW_H - 0.01);
        // The last whole row still fits.
        let last = row_rect(layout.area, rows - 1);
        assert!(last[1] + last[3] <= layout.area[1] + layout.area[3] + 0.01);
        // The "+" button is inside its row.
        let plus = row_button(first);
        assert!(plus[0] + plus[2] <= first[0] + first[2]);
        assert!(inside(first, [first[0] + 1.0, first[1] + 1.0]));
        assert!(!inside(first, [first[0] - 1.0, first[1]]));
    }

    #[test]
    fn the_configure_panel_stacks_its_rows_without_overlapping() {
        let layout = layout([0.0, 0.0, 1280.0, 720.0]);
        let panel = config_layout(layout.area);
        // The stacked rows, top to bottom: the toggle row, the sliders, the visibility section.
        let mut stacked = vec![
            panel.mirror,
            panel.sliders[0],
            panel.sliders[1],
            panel.sliders[2],
            [panel.vis_label[0], panel.vis_label[1], 0.0, 0.0],
            panel.vis_toggle,
            panel.flags[0],
            panel.flags[1],
            panel.flags[6],
        ];
        stacked.sort_by(|a, b| a[1].partial_cmp(&b[1]).unwrap_or(std::cmp::Ordering::Equal));
        // Two flag buttons share a row; compare only rows that start at different heights.
        for pair in stacked.windows(2) {
            let same_row = (pair[0][1] - pair[1][1]).abs() < 0.01;
            assert!(
                same_row || pair[0][1] + pair[0][3] <= pair[1][1] + 0.01,
                "rows overlap: {:?} then {:?}",
                pair[0],
                pair[1]
            );
        }
        // Equip and Cancel share the bottom row, below every other control.
        assert_eq!(panel.equip[1], panel.cancel[1]);
        assert!(panel.cancel[0] > panel.equip[0]);
        assert!(panel.equip[1] >= panel.flags[6][1] + panel.flags[6][3]);
        for rect in stacked.iter().chain([panel.equip, panel.cancel].iter()) {
            assert!(rect[0] >= layout.area[0]);
            assert!(rect[0] + rect[2] <= layout.area[0] + layout.area[2] + 0.01);
        }
    }

    #[test]
    fn a_config_seeds_its_toggles_from_the_cosmetic() {
        let entry = Entry::from_envelope(&envelope(accessory_json())).expect("row");
        let config = Config::new(&entry);
        assert_eq!(config.sliders, [0.5; 3], "Java starts every slider centred");
        assert!(config.mirror);
        // `flags: 3` = HIDE_WITH_HELMET | HIDE_WITH_CHESTPLATE.
        assert_eq!(config.vis, [true, true, false, false, false, false, false]);
        assert_eq!(vis_bits(&config), 3);
        assert!(!config.vis_custom, "Java defaults to the cosmetic's own mask");
    }

    #[test]
    fn equipping_appends_to_the_outfits_accessories_and_keeps_their_slots() {
        let entry = Entry::from_envelope(&envelope(accessory_json())).expect("row");
        let mut config = Config::new(&entry);
        config.mirror = true;
        let outfit: Outfit = serde_json::from_value(json!({
            "id": "o1",
            "accessories": [
                { "uuid": "u1", "offset": [1.0, 2.0, 3.0], "mirrored": false, "flags": -1,
                  "accessory": { "id": "old" } }
            ]
        }))
        .expect("outfit");
        let dto = equip_dto(&config, Some(&outfit)).expect("accessory dto");
        let accessories = dto.accessories.expect("accessories sent");
        assert_eq!(accessories.len(), 2);
        assert_eq!(accessories[0].id, "old");
        assert_eq!(accessories[0].offset, [1.0, 2.0, 3.0]);
        assert_eq!(accessories[0].flags, -1, "an untouched mask stays -1");
        assert_eq!(accessories[1].id, "hwE8K");
        assert_eq!(accessories[1].offset, [0.0, 12.5, 1.0], "0.5 maps to the range's middle");
        assert_eq!(accessories[1].flags, -1, "default visibility sends no override");
        assert_eq!(dto.cloak, None);
        assert_eq!(dto.elytra, None);

        config.vis_custom = true;
        let dto = equip_dto(&config, None).expect("accessory dto");
        let accessories = dto.accessories.expect("accessories sent");
        assert_eq!(accessories[0].flags, 3, "a custom mask is the packed bits");
    }

    #[test]
    fn equipping_a_cape_sets_only_the_slots_it_supports() {
        let entry = Entry::from_envelope(&envelope(cape_json())).expect("row");
        let config = Config::new(&entry);
        let dto = equip_dto(&config, None).expect("cape dto");
        assert_eq!(dto.cloak, Some(Some("Wp61C".to_owned())), "flags bit 0");
        assert_eq!(dto.elytra, None, "flags bit 1 is clear");

        let both = envelope(json!({
            "type": "animated_texture_cosmetic",
            "animatedTextureCosmetic": { "id": "C2", "name": "cape+elytra", "type": "cape", "flags": 3 }
        }));
        let entry = Entry::from_envelope(&both).expect("row");
        let dto = equip_dto(&Config::new(&entry), None).expect("cape dto");
        assert_eq!(dto.cloak, Some(Some("C2".to_owned())));
        assert_eq!(dto.elytra, Some(Some("C2".to_owned())));
    }

    #[test]
    fn the_preview_adds_exactly_one_accessory_at_the_slider_offset() {
        let entry = Entry::from_envelope(&envelope(accessory_json())).expect("row");
        let mut config = Config::new(&entry);
        config.sliders = [0.0, 1.0, 0.5];
        config.mirror = true;
        let preview = preview_of(&config, PlayerCosmetics::default());
        assert_eq!(preview.accessories.len(), 1);
        let accessory = &preview.accessories[0];
        assert_eq!(accessory.id, "hwE8K");
        assert_eq!(accessory.attachment, Attachment::Head);
        // 16ths of a block, the outfit wire's own units (`offset` field).
        assert_eq!(accessory.offset, [-6.0, 13.5, 1.0]);
        assert!(accessory.mirrored);
        assert_eq!(accessory.flags, 3);
    }

    #[test]
    fn the_cape_preview_replaces_the_slot_only_when_its_toggle_is_on() {
        let entry = Entry::from_envelope(&envelope(cape_json())).expect("row");
        let mut config = Config::new(&entry);
        let base = PlayerCosmetics {
            cloak: Some(ImageCosmetic {
                id: "own".into(),
                name: "own".into(),
                texture_url: "https://example/own.png".into(),
                frames: 1,
                ticks_per_frame: 1,
            }),
            ..PlayerCosmetics::default()
        };
        config.mirror = false;
        let preview = preview_of(&config, base.clone());
        assert_eq!(preview.cloak.map(|c| c.id), Some("own".to_owned()), "untouched");
        config.mirror = true;
        let preview = preview_of(&config, base);
        assert_eq!(preview.cloak.map(|c| c.id), Some("Wp61C".to_owned()));
    }

    #[test]
    fn the_debounce_matches_the_java_state() {
        // An idle field commits at once (Java commits when `now - time > debounce`).
        assert_eq!(debounce(100, 0, QUERY_DEBOUNCE), None);
        // A keystroke inside the window waits for it.
        assert_eq!(debounce(105, 100, QUERY_DEBOUNCE), Some(105 + QUERY_DEBOUNCE));
        assert_eq!(debounce(100, 100, PAGE_DEBOUNCE), Some(100 + PAGE_DEBOUNCE));
    }

    #[test]
    fn dropdowns_hang_below_their_button_and_do_not_overlap() {
        let layout = layout([0.0, 0.0, 640.0, 360.0]);
        let rows = dropdown_rows(layout.filter, 6);
        assert_eq!(rows.len(), 6);
        assert!(rows[0][1] >= layout.filter[1] + 20.0);
        for pair in rows.windows(2) {
            assert_eq!(pair[0][1] + pair[0][3], pair[1][1]);
        }
        // The menu is wider than its button but stays inside the browse column.
        assert!(rows.iter().all(|row| row[2] > layout.filter[2]));
        assert!(rows
            .iter()
            .all(|row| row[0] >= layout.column[0] && row[0] + row[2] <= layout.column[0] + layout.column[2]));
    }
}
