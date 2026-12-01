//! Cosmetica's main screen (Java `HomeScreen`): player preview, current outfit, the Cloak/Elytra
//! switch, the outfit's cape/accessory rows with remove buttons, Change Outfit, Skin Customization,
//! the browse ("+") button, Java's top icon bar and its Done / web-panel footer.
//!
//! View contract (called from `ui/hooks.rs`; keep these signatures):
//! - `on_open(host)` once when the view opens (start fetches here, never block);
//! - `init_widgets(host, screen, widgets)` mounts vanilla widgets (runs on every (re)init);
//! - `draw(host, draw, screen)` paints under the widgets each frame (use `try_*` locks only);
//! - `click(host, screen, button) -> bool` / `scroll(screen, delta) -> bool` / `key(host, key) -> bool`
//!   return true when consumed; `tick(host)` runs every client tick while the view is up.
//! State lives in this file's own statics; network work goes through `super::run_job`.
//!
//! Java sources: `gui/AbstractHomeScreen.java:70-231` (two 50 % halves, `createTopButtons`, the
//! `MenuEndSelection` footer), `gui/HomeScreen.java:80-130` (right menu: the account's cosmetics, or
//! the offline block), `gui/widget/OutfitPlayer.java:78-137` (3D self, outfit name, Cloak/Elytra
//! SlideToggle, Change Outfit, Skin Customization), `gui/widget/CosmeticsList.java:49-79` and
//! `gui/widget/CosmeticEntry.java:96-226` (list rows and the "+" button),
//! `gui/ConfirmRemoveCosmeticScreen.java:71-129` (the removal PATCH body).
//!
//! The top bar is `createTopButtons` exactly: gear → Settings, `external_capes.png` → External
//! capes, `lore.png` → Style nametag (the last two disabled with `tooltip.cosmetica.offline` while
//! signed out), then a flex spacer, the Discord invite (`ExternalURLButton`, signed in only) and
//! the reload button (own user + every player's cosmetics, disabled for 15 s, tooltip
//! `tooltip.cosmetica.reloadCosmetics`). `IconButton`s are 20x20 with no gaps, flush to the screen
//! edges. The footer is `MenuEndSelection` ([`super::menu_end`]): Done plus the round web-panel
//! icon; the web panel used to live in the top bar, Java always had it here.
//!
//! Deliberate differences, all caused by the host API:
//! * The preview turns only when dragged (`ui::rotate`, Java's `RotatableGUIPlayer`): a left press
//!   inside it starts the turn, 1° per GUI pixel, and the yaw stays where it was released. A bare
//!   hover does not turn the player.
//! * No "open URL", so the Discord invite and the web panel copy their link to the clipboard and
//!   post it in chat (Java opens a browser).
//! * Java's per-accessory options editor (offset, mirrored, hide flags) is not ported yet; a row's
//!   body press does nothing.

use super::menu_end;
use super::rotate::PreviewRotation;
use super::{Screen, account, describe_error, open, preview3d, run_job, tex, ui};
use crate::api::{
    AnimatedTextureCosmetic, CosmeticaUser, CreateOutfitAccessoryDto, CreateOutfitDto, Outfit,
    OutfitAccessory,
};
use crate::store::store;
use mod_api::client::widgets::ScreenWidgets;
use mod_api::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

// Colours from `gui/GuiUtils.java:41-53`.
const NORMAL: u32 = 0xFF_85_85_85;
const HIGHLIGHT: u32 = 0xFF_A1_A1_A1;
const SHADE: u32 = 0xFF_59_59_59;
const TEXT: u32 = 0xFF_FF_FF_FF;
const TEXT_DIM: u32 = 0xFF_A0_A0_A0;
const TEXT_ERROR: u32 = 0xFF_FF_80_80;

/// A 20x20 icon button (`gui/widget/IconButton.java:70-71`).
const ICON: f32 = 20.0;
/// One cosmetics-list row (`CosmeticEntry` max height 40, `CosmeticEntry.java:224-226`).
const ROW_H: f32 = 40.0;
const ROW_GAP: f32 = 2.0;
/// The Discord invite (`AbstractHomeScreen.java:125`).
const DISCORD: &str = "https://discord.com/invite/cosmetica-942587512008888420";

// --------------------------------------------------------------------------- data

/// An accessory's attachment point, which picks the small icon in a list row
/// (`CosmeticEntry.Attachment`, `CosmeticEntry.java:246-256`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attach {
    Head,
    Body,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
    /// A cape/elytra row (`Attachment.CLOAK`, `ELYTRA`, `CLOAK_ELYTRA`).
    Cloak,
    Elytra,
    /// One row for a cosmetic that is the outfit's cloak and its elytra (`Attachment.CLOAK_ELYTRA`).
    CloakElytra,
    Unknown,
}

impl Attach {
    /// Java picks the icon through `Attachment.accessory`, which swaps arms and legs for a mirrored
    /// accessory (`CosmeticEntry.java:274-292`).
    fn from_accessory(kind: Option<&str>, mirrored: bool) -> Self {
        match kind.unwrap_or("") {
            "head" => Attach::Head,
            "body" => Attach::Body,
            "left_arm" if mirrored => Attach::RightArm,
            "left_arm" => Attach::LeftArm,
            "right_arm" if mirrored => Attach::LeftArm,
            "right_arm" => Attach::RightArm,
            "left_leg" if mirrored => Attach::RightLeg,
            "left_leg" => Attach::LeftLeg,
            "right_leg" if mirrored => Attach::LeftLeg,
            "right_leg" => Attach::RightLeg,
            _ => Attach::Unknown,
        }
    }

    /// Whether this row is a cape/elytra, not an accessory (`Attachment.Category.CAPE`).
    fn is_cape(self) -> bool {
        matches!(self, Attach::Cloak | Attach::Elytra | Attach::CloakElytra)
    }

    /// The copied Java icon (14x14 in a row, `CosmeticEntry.java:216-218`) and its pixel size.
    fn icon(self) -> Option<(&'static str, [i32; 2])> {
        Some(match self {
            Attach::Head => ("cosmetica:textures/gui/home_attach_head.png", [72, 72]),
            Attach::Body => ("cosmetica:textures/gui/home_attach_body.png", [72, 72]),
            Attach::LeftArm => ("cosmetica:textures/gui/home_attach_left_arm.png", [72, 72]),
            Attach::RightArm => ("cosmetica:textures/gui/home_attach_right_arm.png", [72, 72]),
            Attach::LeftLeg => ("cosmetica:textures/gui/home_attach_left_leg.png", [72, 72]),
            Attach::RightLeg => ("cosmetica:textures/gui/home_attach_right_leg.png", [72, 72]),
            Attach::Cloak => ("cosmetica:textures/gui/home_cape_cloak.png", [42, 42]),
            Attach::Elytra => ("cosmetica:textures/gui/home_cape_elytra.png", [42, 42]),
            Attach::CloakElytra => ("cosmetica:textures/gui/home_cape_cape.png", [42, 42]),
            Attach::Unknown => return None,
        })
    }
}

/// One removable cape or accessory row (`CosmeticEntry`).
#[derive(Clone, Debug, Default, PartialEq)]
struct Row {
    name: String,
    /// Thumbnail URL, empty when the cosmetic has none.
    thumb: String,
    attach: Attach,
    mirrored: bool,
    /// Cosmetic id (not the slot uuid), the id a removal matches.
    id: String,
    /// Wire offset in 16ths of a block, kept for the PATCH body.
    offset: [f64; 3],
    /// `-1` means "the accessory's own mask" (`api/OutfitAccessory.flags`).
    flags: i32,
}

impl Default for Attach {
    fn default() -> Self {
        Attach::Unknown
    }
}

/// Everything the view paints, rebuilt when the account changes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    /// The account name, or the local player's name while signed out.
    name: String,
    /// Nametag icon thumbnail URL.
    icon: String,
    /// Frames stacked in the icon's texture (animated icons).
    icon_frames: u32,
    outfit_id: Option<String>,
    outfit_name: Option<String>,
    /// The outfit's cloak/elytra ids, which a row removal matches.
    cloak_id: Option<String>,
    elytra_id: Option<String>,
    rows: Vec<Row>,
}

impl Snapshot {
    fn has_outfit(&self) -> bool {
        self.outfit_id.is_some()
    }
}

/// A click held until the next `tick`, because `click` only borrows the host.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    Settings,
    ExternalCapes,
    StyleNametag,
    /// Change Outfit / Equip Outfit (`OutfitPlayer.build`).
    Wardrobe,
    /// The Cloak/Elytra SlideToggle.
    ToggleElytra,
    /// Close this screen, then open vanilla's Skin Customization page (`OutfitPlayer.build`).
    SkinCustomization,
    Browse,
    Discord,
    /// Reload the own user and every player's cosmetics (`createTopButtons`' reload button).
    Reload,
    SignIn,
    /// Remove row `n`.
    Remove(usize),
}

struct Home {
    /// `account::Account::generation` the snapshot was built for.
    generation: u64,
    signed_in: bool,
    /// Why the account failed to load (signed in only).
    account_error: Option<String>,
    snapshot: Arc<Snapshot>,
    /// Pixels the list is scrolled down.
    scroll: f32,
    /// Row index the removal dialog asks about.
    confirm: Option<usize>,
    pending: Vec<Action>,
    /// The player preview's turn (Java's `RotatableGUIPlayer`): drag to see the back.
    rot: PreviewRotation,
}

impl Default for Home {
    fn default() -> Self {
        Self {
            // Forces the first tick to build the snapshot.
            generation: u64::MAX,
            signed_in: false,
            account_error: None,
            snapshot: Arc::new(Snapshot::default()),
            scroll: 0.0,
            confirm: None,
            pending: Vec::new(),
            rot: PreviewRotation::new(0.0),
        }
    }
}

fn cell() -> &'static Mutex<Home> {
    static H: OnceLock<Mutex<Home>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(Home::default()))
}

/// `OutfitPlayer.showingElytra`: the Cloak/Elytra switch survives screen closes, and `on_open`
/// applies it to `store().preview_show_elytra` again (the hooks clear the store on close).
static SHOWING_ELYTRA: AtomicBool = AtomicBool::new(false);

/// `AbstractHomeScreen.reloadDisabled`: epoch milliseconds before which the reload button does
/// nothing again (0 while it is enabled). Java schedules the re-enable 15 s after the press.
static RELOAD_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
const RELOAD_COOLDOWN_MS: u64 = 15_000;

/// `ExternalURLButton.clicked`: the "Copied URL!" tooltip stays until the pointer leaves the button.
static DISCORD_COPIED: AtomicBool = AtomicBool::new(false);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether the 15 s reload cooldown is still running.
fn reload_disabled() -> bool {
    now_ms() < RELOAD_UNTIL_MS.load(Ordering::Relaxed)
}

fn state() -> MutexGuard<'static, Home> {
    match cell().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Non-blocking read for draw callbacks.
fn try_state() -> Option<MutexGuard<'static, Home>> {
    match cell().try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

// --------------------------------------------------------------------------- snapshot

/// The snapshot's rows for `outfit.accessories`, in the Java list's order.
fn accessory_rows(accessories: &[OutfitAccessory]) -> Vec<Row> {
    accessories
        .iter()
        .filter_map(|slot| {
            let accessory = slot.accessory.as_ref()?;
            let id = accessory.id.clone().unwrap_or_default();
            if id.is_empty() {
                return None;
            }
            Some(Row {
                name: accessory
                    .name
                    .clone()
                    .unwrap_or_else(|| "Accessory".to_owned()),
                thumb: accessory.thumbnail.clone().unwrap_or_default(),
                attach: Attach::from_accessory(accessory.attachment.as_deref(), slot.mirrored),
                mirrored: slot.mirrored,
                id,
                offset: wire_offset(&slot.offset),
                flags: slot.flags,
            })
        })
        .collect()
}

fn wire_offset(offset: &[f64]) -> [f64; 3] {
    [
        offset.first().copied().unwrap_or(0.0),
        offset.get(1).copied().unwrap_or(0.0),
        offset.get(2).copied().unwrap_or(0.0),
    ]
}

fn cape_row(cosmetic: &AnimatedTextureCosmetic, attach: Attach) -> Option<Row> {
    let id = cosmetic.id.clone().unwrap_or_default();
    if id.is_empty() {
        return None;
    }
    Some(Row {
        name: cosmetic
            .name
            .clone()
            .unwrap_or_else(|| "Cosmetic".to_owned()),
        thumb: cosmetic.thumbnail.clone().unwrap_or_default(),
        attach,
        mirrored: false,
        id,
        offset: [0.0; 3],
        flags: -1,
    })
}

/// The cape/elytra rows Java builds first (`CosmeticEntry.populateEntryList`,
/// `CosmeticEntry.java:320-358`): one `CLOAK_ELYTRA` row when the same cosmetic fills both slots,
/// otherwise a cloak row and an elytra row.
fn cape_rows(
    cloak: Option<&AnimatedTextureCosmetic>,
    elytra: Option<&AnimatedTextureCosmetic>,
) -> Vec<Row> {
    let shared = matches!(
        (cloak.and_then(|c| c.id.as_ref()), elytra.and_then(|e| e.id.as_ref())),
        (Some(a), Some(b)) if a == b
    );
    let mut rows = Vec::new();
    if let Some(cloak) = cloak {
        let attach = if shared {
            Attach::CloakElytra
        } else {
            Attach::Cloak
        };
        rows.extend(cape_row(cloak, attach));
    }
    if !shared {
        rows.extend(elytra.and_then(|elytra| cape_row(elytra, Attach::Elytra)));
    }
    rows
}

/// Build the view's data from the signed-in user (or the local player while signed out).
fn snapshot_of(user: Option<&CosmeticaUser>, local_name: &str) -> Snapshot {
    let Some(user) = user else {
        return Snapshot {
            name: local_name.to_owned(),
            ..Snapshot::default()
        };
    };
    let outfit: Option<&Outfit> = user.outfit.as_deref();
    let cloak = outfit.and_then(|o| o.cloak.as_ref());
    let elytra = outfit.and_then(|o| o.elytra.as_ref());
    let mut rows = cape_rows(cloak, elytra);
    if let Some(outfit) = outfit {
        rows.extend(accessory_rows(&outfit.accessories));
    }
    Snapshot {
        name: user
            .username
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| local_name.to_owned()),
        icon: user
            .icon
            .as_ref()
            // The icon's own texture, as `OutfitPlayer` draws it (icons have no thumbnail).
            .and_then(|i| i.texture.clone())
            .unwrap_or_default(),
        icon_frames: user.icon.as_ref().map(|i| i.frames.max(1.0) as u32).unwrap_or(1),
        outfit_id: outfit.and_then(|o| o.id.clone()),
        outfit_name: outfit.and_then(|o| o.name.clone()),
        cloak_id: cloak.and_then(|c| c.id.clone()),
        elytra_id: elytra.and_then(|e| e.id.clone()),
        rows,
    }
}

/// The PATCH body that removes `target` from the outfit (`ConfirmRemoveCosmeticScreen.onConfirm`,
/// `ConfirmRemoveCosmeticScreen.java:71-101`): the cloak/elytra slots holding that id are nulled and
/// no accessories are sent, otherwise every accessory but the target (id and mirror both) is sent.
fn dto_without(
    rows: &[Row],
    cloak: Option<&str>,
    elytra: Option<&str>,
    target: usize,
) -> CreateOutfitDto {
    let Some(target) = rows.get(target) else {
        return CreateOutfitDto::default();
    };
    let mut dto = CreateOutfitDto::default();
    if cloak == Some(target.id.as_str()) {
        dto.cloak = Some(None);
    }
    if elytra == Some(target.id.as_str()) {
        dto.elytra = Some(None);
    }
    if dto.cloak.is_none() && dto.elytra.is_none() {
        let accessories = rows
            .iter()
            .filter(|row| !row.attach.is_cape() && !row.id.is_empty())
            .filter(|row| !(row.id == target.id && row.mirrored == target.mirrored))
            .map(|row| CreateOutfitAccessoryDto {
                id: row.id.clone(),
                offset: row.offset,
                mirrored: row.mirrored,
                flags: row.flags,
            })
            .collect();
        dto.accessories = Some(accessories);
    }
    dto
}

// --------------------------------------------------------------------------- layout

/// Where every control sits, in GUI pixels. Pure so it can be unit tested.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    title: [f32; 2],
    gear: [f32; 4],
    external_capes: [f32; 4],
    lore: [f32; 4],
    discord: [f32; 4],
    reload: [f32; 4],
    name_y: f32,
    preview: [f32; 4],
    outfit_y: f32,
    /// The Cloak/Elytra SlideToggle, labels included (`SlideToggle.BUTTON_WIDTH` plus labels).
    toggle: [f32; 4],
    change: [f32; 4],
    appearance: [f32; 4],
    panel: [f32; 4],
    list: [f32; 4],
    plus: [f32; 4],
    done: [f32; 4],
    sign_in: [f32; 4],
    confirm: [f32; 4],
    confirm_yes: [f32; 4],
    confirm_no: [f32; 4],
}

fn layout(rect: [f32; 4]) -> Layout {
    let [x, y, w, h] = rect;
    let cx = x + w / 2.0;
    let left_cx = x + w * 0.25;
    let content_top = y + 34.0;
    // `MenuEndSelection`: Done plus the round web-panel icon, 12 px above the bottom edge.
    let (done, _) = menu_end::rects(rect);
    let footer = done[1];

    // The left column is one vertical stack (name, model, outfit name, slots, buttons), centred in
    // the space above the footer as Java's Div centres it, and shrunk when the window is short.
    const REST: f32 = 128.0;
    let available = (footer - 8.0 - content_top).max(REST + 24.0);
    let preview_h = (available - REST).clamp(24.0, 240.0);
    let group = REST + preview_h;
    let top = content_top + ((available - group) / 2.0).max(0.0);

    let name_y = top;
    let preview_top = name_y + 14.0;
    let preview_bottom = preview_top + preview_h;
    let preview_w = (preview_h * 0.55).min(w * 0.32).max(40.0);
    let preview = [left_cx - preview_w / 2.0, preview_top, preview_w, preview_h];
    let outfit_y = preview_bottom + 4.0;
    let toggle = [left_cx - 75.0, outfit_y + 14.0, 150.0, 20.0];
    let change = [left_cx - 75.0, toggle[1] + 24.0, 150.0, 20.0];
    let appearance = [left_cx - 75.0, change[1] + 24.0, 150.0, 20.0];

    let panel = [
        x + w / 2.0 + 4.0,
        content_top,
        w / 2.0 - 10.0,
        footer - 8.0 - content_top,
    ];
    let list = [
        panel[0] + 6.0,
        panel[1] + 8.0,
        panel[2] - 12.0,
        panel[3] - 46.0,
    ];
    let plus = [
        panel[0] + panel[2] / 2.0 - 60.0,
        panel[1] + panel[3] - 28.0,
        120.0,
        20.0,
    ];
    let sign_in = [
        panel[0] + panel[2] / 2.0 - 75.0,
        panel[1] + 72.0,
        150.0,
        20.0,
    ];

    let cw = (w * 0.42).clamp(200.0, 280.0);
    let ch = 96.0;
    let confirm = [cx - cw / 2.0, y + h / 2.0 - ch / 2.0, cw, ch];
    let bw = (cw - 24.0) / 2.0;
    let by = confirm[1] + ch - 26.0;
    let confirm_yes = [confirm[0] + 8.0, by, bw, 20.0];
    let confirm_no = [confirm[0] + 16.0 + bw, by, bw, 20.0];

    Layout {
        // Kupe's `Screen` title: centred, 15 px down (`TITLE_DEFAULT_STYLE`'s top margin).
        title: [cx, y + 15.0],
        // `createTopButtons`: a row of 20x20 `IconButton`s with no gaps, flush to the edge.
        gear: [x, y, ICON, ICON],
        external_capes: [x + ICON, y, ICON, ICON],
        lore: [x + 2.0 * ICON, y, ICON, ICON],
        // The flex spacer, then Discord and reload flush to the right edge.
        discord: [x + w - 2.0 * ICON, y, ICON, ICON],
        reload: [x + w - ICON, y, ICON, ICON],
        name_y,
        preview,
        outfit_y,
        toggle,
        change,
        appearance,
        panel,
        list,
        plus,
        done,
        sign_in,
        confirm,
        confirm_yes,
        confirm_no,
    }
}

/// The player preview's box as `GuiEntityView` takes it: corners `x0, y0, x1, y1`, not
/// x/y/width/height. The rotation's press test uses the same rectangle.
fn preview_rect(rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = layout(rect).preview;
    [x, y, x + w, y + h]
}

/// The preview entity view for `look`, sized to the box (Java's `OutfitPlayer` scale).
fn preview_view(rect: [f32; 4], look: GuiEntityLook) -> GuiEntityView {
    let size = (layout(rect).preview[3] / 2.2).max(10.0);
    GuiEntityView::new(preview_rect(rect), size, 0.0625, look)
}

fn contains(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] < rect[1] + rect[3]
}

/// One row's rectangle, scrolled up by `scroll`.
fn row_rect(list: [f32; 4], index: usize, scroll: f32) -> [f32; 4] {
    [
        list[0],
        list[1] + index as f32 * (ROW_H + ROW_GAP) - scroll,
        list[2],
        ROW_H,
    ]
}

/// The × button at the right end of a row (`CosmeticEntry.java:199-201`, a 20x20 image).
fn remove_rect(row: [f32; 4]) -> [f32; 4] {
    [row[0] + row[2] - 22.0, row[1] + 10.0, 20.0, 20.0]
}

/// The row under `point`, if any.
fn row_at(list: [f32; 4], scroll: f32, count: usize, point: [f32; 2]) -> Option<usize> {
    if !contains(list, point) {
        return None;
    }
    (0..count).find(|index| contains(row_rect(list, *index, scroll), point))
}

/// How far the list can scroll before the last row's bottom edge.
fn max_scroll(list: [f32; 4], count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let total = count as f32 * (ROW_H + ROW_GAP) - ROW_GAP;
    (total - list[3]).max(0.0)
}

fn clamp_scroll(scroll: f32, list: [f32; 4], count: usize) -> f32 {
    scroll.clamp(0.0, max_scroll(list, count))
}

// --------------------------------------------------------------------------- lifecycle

pub fn on_open(_host: &mut dyn ClientHost) {
    {
        let mut st = state();
        st.confirm = None;
        st.scroll = 0.0;
        st.pending.clear();
        // Java builds a fresh `RotatableGUIPlayer` per screen, facing the viewer.
        st.rot.reset();
        // Rebuild the snapshot on the next tick, even if the account has not changed.
        st.generation = u64::MAX;
    }
    // `OutfitPlayer.showingElytra` is static: put the remembered Cloak/Elytra side back on the
    // preview (`hooks::screen_closing` clears the store when the screen goes away).
    store().preview_show_elytra = SHOWING_ELYTRA.load(Ordering::Relaxed);
    // Java refreshes the own user when a home-like screen opens (`AbstractHomeScreen.buildScreen`).
    account::refresh(false);
}

/// `screen_init_post`: mount Done. Every other control is painted and hit-tested by this view, so
/// its enabled state can follow the account the moment it loads (a mounted button's state is fixed).
pub fn init_widgets(
    _host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    // Java's `MenuEndSelection`: Done plus the web-panel icon (`super::menu_end`).
    menu_end::add_done(screen, widgets);
}

pub fn tick(host: &mut dyn ClientHost) {
    menu_end::tick(host);
    refresh();
    let actions = {
        let mut st = state();
        st.pending.drain(..).collect::<Vec<_>>()
    };
    for action in actions {
        match action {
            Action::Settings => open(host, Screen::Settings),
            Action::ExternalCapes => open(host, Screen::ExternalCapes),
            Action::StyleNametag => open(host, Screen::StyleNametag),
            Action::Wardrobe => open(host, Screen::Wardrobe),
            Action::ToggleElytra => toggle_elytra(),
            Action::SkinCustomization => {
                // Java swaps the screen for vanilla's page (`OutfitPlayer.build`); the one-shot
                // request is applied on the next frame, after this screen is gone.
                super::close(host);
                crate::requests::open_skin_customization();
            }
            Action::Browse => super::browse::open_for(host, ""),
            Action::Discord => {
                DISCORD_COPIED.store(true, Ordering::Relaxed);
                menu_end::copy_and_say(host, DISCORD, "Join our Discord!");
            }
            Action::Reload => reload_cosmetics(host),
            Action::SignIn => {
                let line = super::hooks::request_login(host);
                ui().note(line);
            }
            Action::Remove(index) => request_remove(index),
        }
    }
}

/// Flip the static switch and show the outfit's elytra instead of its cloak in the preview.
fn toggle_elytra() {
    let show = !SHOWING_ELYTRA.load(Ordering::Relaxed);
    SHOWING_ELYTRA.store(show, Ordering::Relaxed);
    store().preview_show_elytra = show;
}

/// Rebuild the snapshot when the account changed, without holding our lock across other locks.
fn refresh() {
    let signed_in = super::jwt().is_some();
    let (generation, user, error) = {
        let a = account::account();
        (
            a.generation,
            a.me.ready().cloned(),
            a.me.error().map(str::to_owned),
        )
    };
    {
        let st = state();
        if generation == st.generation && signed_in == st.signed_in {
            return;
        }
    }
    // The store is a different lock: read the local player's name before taking our own.
    let local_name = {
        let st = store();
        st.local_uuid
            .and_then(|uuid| st.players.get(&uuid).map(|p| p.name.clone()))
            .unwrap_or_default()
    };
    let snapshot = snapshot_of(user.as_ref(), &local_name);
    let mut st = state();
    st.generation = generation;
    st.signed_in = signed_in;
    st.account_error = if signed_in { error } else { None };
    st.snapshot = Arc::new(snapshot);
    let count = st.snapshot.rows.len();
    st.scroll = st.scroll.max(0.0);
    if st.confirm.is_some_and(|index| index >= count) {
        st.confirm = None;
    }
}

// --------------------------------------------------------------------------- actions

/// `createTopButtons`' reload button: reload the own cosmetics (`UsersApi.getSelf` →
/// `SelfCosmeticManager.update`, here [`account::refresh`] and a self invalidation) and every
/// player's (`ApiCosmeticManager.lookUpGameProfile` for each player whose cosmetics were loaded,
/// here [`crate::store::Store::reload_all`]). Disabled for 15 s afterwards; Java's scheduler used
/// the same delay so a player cannot hammer the API.
fn reload_cosmetics(host: &mut dyn ClientHost) {
    if reload_disabled() {
        return;
    }
    RELOAD_UNTIL_MS.store(now_ms().saturating_add(RELOAD_COOLDOWN_MS), Ordering::Relaxed);
    // Own cosmetics: Java only asks while authenticated, and clears the cache otherwise.
    if super::jwt().is_some() {
        account::refresh(true);
        super::invalidate_self();
    }
    store().reload_all();
    ui().say(host, "Reloaded all cosmetics.", false);
}

/// One `PATCH /outfits/{id}` with the row's cosmetic removed (`ConfirmRemoveCosmeticScreen.onConfirm`).
fn request_remove(index: usize) {
    let (outfit_id, dto, name) = {
        let st = state();
        let snapshot = &st.snapshot;
        (
            snapshot.outfit_id.clone(),
            dto_without(
                &snapshot.rows,
                snapshot.cloak_id.as_deref(),
                snapshot.elytra_id.as_deref(),
                index,
            ),
            snapshot
                .rows
                .get(index)
                .map(|r| r.name.clone())
                .unwrap_or_default(),
        )
    };
    let Some(outfit_id) = outfit_id else {
        ui().note("No outfit equipped.");
        return;
    };
    ui().note(format!("Removing {name}..."));
    run_job(
        "home-remove",
        move |api| {
            api.modify_outfit(&outfit_id, &dto)
                .map(|_| ())
                .map_err(|e| describe_error(&e))
        },
        move |host: &mut dyn ClientHost, result| match result {
            Ok(()) => {
                account::changed();
                ui().say(host, format!("Removed {name} from the outfit."), false);
            }
            Err(e) => ui().say(host, format!("Could not remove {name}: {e}"), true),
        },
    );
}

// --------------------------------------------------------------------------- input

pub fn click(_host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    let (signed_in, has_outfit, confirm, rows) = {
        let st = state();
        (
            st.signed_in,
            st.snapshot.has_outfit(),
            st.confirm,
            st.snapshot.rows.len(),
        )
    };
    let l = layout(screen.rect);
    let m = screen.mouse;

    // The removal dialog takes every press while it is up, so the controls under it stay inert.
    if let Some(index) = confirm {
        if contains(l.confirm_yes, m) {
            state().pending.push(Action::Remove(index));
            state().confirm = None;
        } else if contains(l.confirm_no, m) || !contains(l.confirm, m) {
            state().confirm = None;
        }
        return true;
    }

    // The Done footer's web-panel icon (`MenuEndSelection`).
    if menu_end::click(screen, button) {
        return true;
    }

    // The preview turns when dragged (Java's `RotatableGUIPlayer`): take the press here so the
    // controls under the preview never see it; `screen_mouse_moved_pre` continues the turn.
    if state().rot.press(preview_rect(screen.rect), m, button) {
        return true;
    }

    if contains(l.gear, m) {
        state().pending.push(Action::Settings);
        return true;
    }
    // `createTopButtons`: external capes and the nametag style are disabled while signed out.
    if contains(l.external_capes, m) && signed_in {
        state().pending.push(Action::ExternalCapes);
        return true;
    }
    if contains(l.lore, m) && signed_in {
        state().pending.push(Action::StyleNametag);
        return true;
    }
    // Change Outfit / Equip Outfit (`OutfitPlayer.build`: `Screens.setScreen(WardrobeScreen.ID)`).
    if contains(l.change, m) && signed_in {
        state().pending.push(Action::Wardrobe);
        return true;
    }
    // `OutfitPlayer.build`'s second button: vanilla's Skin Customization page (never disabled).
    if contains(l.appearance, m) {
        state().pending.push(Action::SkinCustomization);
        return true;
    }
    // Java adds the Discord button only while authenticated (or with a Mojang session).
    if contains(l.discord, m) && signed_in {
        state().pending.push(Action::Discord);
        return true;
    }
    if contains(l.reload, m) && !reload_disabled() {
        state().pending.push(Action::Reload);
        return true;
    }
    // Java's SlideToggle is never disabled, outfit or not (`OutfitPlayer.build`).
    if contains(l.toggle, m) {
        state().pending.push(Action::ToggleElytra);
        return true;
    }
    if signed_in && has_outfit && contains(l.plus, m) {
        state().pending.push(Action::Browse);
        return true;
    }
    if !signed_in && contains(l.sign_in, m) {
        state().pending.push(Action::SignIn);
        return true;
    }
    if signed_in {
        let scroll = state().scroll;
        if let Some(index) = row_at(l.list, scroll, rows, m) {
            if contains(remove_rect(row_rect(l.list, index, scroll)), m) {
                state().confirm = Some(index);
                return true;
            }
            // The row body opens the accessory's options editor in Java; not ported yet.
        }
    }
    false
}

/// `screen_mouse_moved_pre`: continue a preview drag (Java `RotatableGUIPlayer.mouseMoved`): while
/// the button is held the yaw follows the pointer's x, 1° per GUI pixel; a bare hover does nothing.
pub fn rotate_moved(mouse: [f32; 2]) {
    if let Some(mut st) = try_state() {
        st.rot.moved(mouse);
    }
}

/// `screen_mouse_button_released_pre`: the drag ends and the preview keeps the yaw it was left at
/// (Java `mouseReleased`): no snap-back, and later pointer motion no longer turns it.
pub fn rotate_release() {
    if let Some(mut st) = try_state() {
        st.rot.release();
    }
}

pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    let rows = state().snapshot.rows.len();
    let l = layout(screen.rect);
    if !contains(l.list, screen.mouse) || rows == 0 {
        return false;
    }
    let mut st = state();
    st.scroll = clamp_scroll(st.scroll - delta as f32 * 20.0, l.list, rows);
    true
}

pub fn key(_host: &dyn ClientHost, key: &str) -> bool {
    if key == "key.keyboard.escape" && state().confirm.take().is_some() {
        // Escape dismisses the dialog first; the next Escape is the screen's own close.
        return true;
    }
    false
}

// --------------------------------------------------------------------------- drawing

fn blit_png(draw: &mut dyn DrawContext, path: &str, dst: [f32; 4], tex_size: [i32; 2], tint: u32) {
    let Ok(id) = Identifier::parse(path) else {
        return;
    };
    let region = GuiBlitRegion::new([0.0, 0.0], tex_size, tex_size);
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

/// One `IconButton` (`gui/widget/IconButton.java:70-100`): a vanilla 20x20 button with the icon
/// over it, at 0.8 alpha and the disabled sprite while it cannot be pressed.
fn icon_button(
    draw: &mut dyn DrawContext,
    rect: [f32; 4],
    texture: &str,
    enabled: bool,
    hovered: bool,
) {
    let sprite = if !enabled {
        "widget/button_disabled"
    } else if hovered {
        "widget/button_highlighted"
    } else {
        "widget/button"
    };
    draw.gui_nine_slice(sprite, rect, 0xFF_FF_FF_FF);
    let tint = if enabled { TEXT } else { 0xCC_FF_FF_FF };
    blit_png(draw, texture, rect, [20, 20], tint);
}

fn tooltip(draw: &mut dyn DrawContext, line: &str, at: [f32; 2]) {
    let _ = draw.gui_tooltip(&[Text::literal(line)], at);
}

fn blit_thumb(draw: &mut dyn DrawContext, url: &str, dst: [f32; 4], tint: u32) {
    match tex::image(url) {
        Some(image) => {
            let region = tex::region(&image);
            let id = image.id;
            let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
        }
        None => draw.fill(dst, 0x40_20_20_20),
    }
}

/// A vanilla button (`widget/button`'s sprites, as vanilla draws one).
fn draw_button(
    draw: &mut dyn DrawContext,
    rect: [f32; 4],
    label: &str,
    enabled: bool,
    hovered: bool,
) {
    let sprite = if !enabled {
        "widget/button_disabled"
    } else if hovered {
        "widget/button_highlighted"
    } else {
        "widget/button"
    };
    draw.gui_nine_slice(sprite, rect, 0xFF_FF_FF_FF);
    let colour = if enabled { TEXT } else { TEXT_DIM };
    let width = draw.text_width(label);
    draw.text(
        label,
        [
            rect[0] + (rect[2] - width) / 2.0,
            rect[1] + (rect[3] - 8.0) / 2.0,
        ],
        colour,
        true,
    );
}

/// The Kupe pop-out border: light on the top and left, dark on the bottom and right
/// (`GuiUtils.POPOUT_BORDER`).
fn bevel(draw: &mut dyn DrawContext, rect: [f32; 4], background: u32) {
    draw.fill(rect, background);
    draw.fill([rect[0], rect[1], rect[2], 1.0], HIGHLIGHT);
    draw.fill([rect[0], rect[1], 1.0, rect[3]], HIGHLIGHT);
    draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], SHADE);
    draw.fill([rect[0] + rect[2] - 1.0, rect[1], 1.0, rect[3]], SHADE);
}

/// `SlideToggle.paint` (`widget/SlideToggle.java:75-115`): "Cloak" on the left, "Elytra" on the
/// right, and a dark 38x20 track whose 18-px knob sits left for the cloak, right for the elytra.
fn draw_toggle(draw: &mut dyn DrawContext, rect: [f32; 4], on: bool) {
    const TRACK_W: f32 = 38.0;
    const KNOB_W: f32 = 18.0;
    const KNOB: u32 = 0xFF_70_70_70;
    const EDGE_LIGHT: u32 = 0xFF_A6_A6_A6;
    const EDGE_DARK: u32 = 0xFF_57_57_57;

    let x0 = rect[0] + rect[2] / 2.0 - TRACK_W / 2.0;
    let y = rect[1];
    let h = rect[3];
    let text_y = y + (h - 8.0) / 2.0;
    let left_w = draw.text_width("Cloak");
    draw.text("Cloak", [x0 - left_w - 1.0, text_y], TEXT, false);
    draw.text("Elytra", [x0 + TRACK_W + 2.0, text_y], TEXT, false);

    draw.fill([x0, y, TRACK_W, h], 0xFF_00_00_00);
    let knob_x = if on { x0 + 1.0 + KNOB_W } else { x0 + 1.0 };
    draw.fill([knob_x, y + 1.0, KNOB_W, h - 2.0], KNOB);
    draw.fill([knob_x, y + 1.0, KNOB_W - 1.0, 1.0], EDGE_LIGHT);
    draw.fill([knob_x, y + 1.0, 1.0, h - 3.0], EDGE_LIGHT);
    draw.fill([knob_x + 1.0, y + h - 1.0, KNOB_W - 1.0, 1.0], EDGE_DARK);
    draw.fill([knob_x + KNOB_W - 1.0, y + 2.0, 1.0, h - 3.0], EDGE_DARK);
}

/// The selected language's text for `key`, with Java's trailing "..." stripped
/// (`OutfitPlayer.build` does the same for `options.skinCustomisation`). The fallback keeps the
/// Java `en_us.json` wording while this mod ships no language files.
fn translated(host: &dyn ClientHost, key: &str, fallback: &str) -> String {
    let text = host.translate(key).unwrap_or_else(|| fallback.to_owned());
    match text.strip_suffix("...") {
        Some(stripped) => stripped.to_owned(),
        None => text,
    }
}

fn centre_text(draw: &mut dyn DrawContext, text: &str, cx: f32, y: f32, colour: u32, shadow: bool) {
    let width = draw.text_width(text);
    draw.text(text, [cx - width / 2.0, y], colour, shadow);
}

/// `text`, cut to `max` pixels with an ellipsis.
fn elide(draw: &dyn DrawContext, text: &str, max: f32) -> String {
    if draw.text_width(text) <= max {
        return text.to_owned();
    }
    let mut out = text.to_owned();
    while !out.is_empty() {
        out.pop();
        let candidate = format!("{out}…");
        if draw.text_width(&candidate) <= max {
            return candidate;
        }
    }
    "…".to_owned()
}

pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let (snapshot, scroll, confirm, signed_in, error, rot) = {
        let Some(st) = try_state() else { return };
        (
            st.snapshot.clone(),
            st.scroll,
            st.confirm,
            st.signed_in,
            st.account_error.clone(),
            st.rot,
        )
    };
    let status = crate::ui::try_ui().and_then(|u| u.status.as_ref().map(|(line, _)| line.clone()));
    let l = layout(screen.rect);
    let [sx, sy, sw, sh] = screen.rect;
    let m = screen.mouse;
    let scroll = clamp_scroll(scroll, l.list, snapshot.rows.len());

    // The blurred, dimmed world behind is drawn for every Cosmetica menu by `hooks::screen_render_pre`.

    // `createTopButtons`: 20x20 icon buttons flush to the edges (Kupe's root lays the row out with
    // no margins), gear / external capes / lore on the left, Discord and reload on the right.
    centre_text(draw, "Cosmetica", l.title[0], l.title[1], TEXT, true);
    icon_button(draw, l.gear, "cosmetica:textures/gui/home_gear.png", true, contains(l.gear, m));
    icon_button(
        draw,
        l.external_capes,
        "cosmetica:textures/gui/home_external_capes.png",
        signed_in,
        contains(l.external_capes, m),
    );
    icon_button(
        draw,
        l.lore,
        "cosmetica:textures/gui/home_lore.png",
        signed_in,
        contains(l.lore, m),
    );
    if signed_in {
        // Java adds the Discord button only when authenticated (`createTopButtons`).
        icon_button(
            draw,
            l.discord,
            "cosmetica:textures/gui/home_discord.png",
            true,
            contains(l.discord, m),
        );
    } else {
        DISCORD_COPIED.store(false, Ordering::Relaxed);
    }
    let reload_on = !reload_disabled();
    icon_button(
        draw,
        l.reload,
        "cosmetica:textures/gui/home_reload.png",
        reload_on,
        contains(l.reload, m),
    );

    // Java's `Style` `TOOLTIP`s: the two auth-gated buttons explain why they are dead, the
    // external-URL buttons say what they do (`tooltip.cosmetica.copiedURL` once pressed). The line
    // is drawn at the end of the frame so nothing paints over it.
    if !contains(l.discord, m) {
        // `ExternalURLButton.mouseMoved`: leaving the button clears the "Copied URL!" state.
        DISCORD_COPIED.store(false, Ordering::Relaxed);
    }
    let top_tooltip: Option<&'static str> = if contains(l.external_capes, m) && !signed_in {
        Some(menu_end::OFFLINE)
    } else if contains(l.lore, m) && !signed_in {
        Some(menu_end::OFFLINE)
    } else if signed_in && contains(l.discord, m) {
        Some(if DISCORD_COPIED.load(Ordering::Relaxed) {
            "Copied URL!"
        } else {
            "Join our Discord!"
        })
    } else if contains(l.reload, m) {
        Some("Reload All Cosmetics")
    } else {
        None
    };

    // Nametag line: the account's icon and name above the model (`OutfitPlayer.build`).
    let name_width = draw.text_width(&snapshot.name);
    let icon_w = if snapshot.icon.is_empty() { 0.0 } else { 12.0 };
    let text_x = l.preview[0] + (l.preview[2] - name_width - icon_w) / 2.0 + icon_w;
    if !snapshot.icon.is_empty() {
        // The icon texture itself, as the nametag draws it.
        if let Some(image) = tex::image_frames(&snapshot.icon, snapshot.icon_frames) {
            let region = tex::region(&image);
            let id = image.id;
            let dst = [text_x - icon_w, l.name_y, 10.0, 10.0];
            let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, TEXT));
        }
    }
    draw.text(&snapshot.name, [text_x, l.name_y], TEXT, true);

    // The player, turned as Java's `RotatableGUIPlayer` turns it: a drag inside the preview.
    let box_ = l.preview;
    let mut view = None;
    let drawn = if let Some(player) = host.local_player() {
        let v = preview_view(screen.rect, rot.look());
        let ok = draw.entity(&GuiEntity::existing(player.entity()), v).is_ok();
        view = Some(v);
        ok
    } else {
        false
    };
    // The engine's GUI path cannot sample our dynamic textures: they are rasterised over the
    // player instead (`ui::preview3d`).
    if let (true, Some(v)) = (drawn, view) {
        let _ = preview3d::draw(host, draw, v);
    }
    if !drawn {
        centre_text(
            draw,
            "No preview here",
            box_[0] + box_[2] / 2.0,
            box_[1] + box_[3] / 2.0 - 4.0,
            TEXT_DIM,
            false,
        );
    }

    // Outfit name under the model.
    let (outfit, outfit_colour) = match &snapshot.outfit_name {
        Some(name) => (name.clone(), TEXT),
        None => ("No Outfit".to_owned(), TEXT_DIM),
    };
    centre_text(
        draw,
        &outfit,
        l.preview[0] + l.preview[2] / 2.0,
        l.outfit_y,
        outfit_colour,
        true,
    );

    // The Cloak/Elytra switch (`OutfitPlayer.build`'s SlideToggle): the static side survives closes,
    // and the preview shows the outfit's elytra instead of its cloak while it is on.
    draw_toggle(draw, l.toggle, SHOWING_ELYTRA.load(Ordering::Relaxed));

    // Change Outfit / Equip Outfit (Java: `Screens.setScreen(WardrobeScreen.ID)`) and vanilla's
    // Skin Customization button.
    let change_label = if snapshot.has_outfit() {
        translated(host, "button.cosmetica.changeOutfit", "Change Outfit")
    } else {
        translated(host, "button.cosmetica.equipOutfit", "Equip Outfit")
    };
    draw_button(
        draw,
        l.change,
        &change_label,
        signed_in,
        signed_in && contains(l.change, m),
    );
    let skin_label = translated(host, "options.skinCustomization", "Skin Customization");
    draw_button(
        draw,
        l.appearance,
        &skin_label,
        true,
        contains(l.appearance, m),
    );

    // The right menu: the current outfit's cape/accessory rows, or why they are missing.
    bevel(draw, l.panel, NORMAL);
    if signed_in {
        // `EntryList`: a black list body inside a 1 px padding.
        draw.fill([l.list[0] - 1.0, l.list[1] - 1.0, l.list[2] + 2.0, l.list[3] + 2.0], 0xFF_00_00_00);
    }
    if !signed_in {
        centre_text(
            draw,
            "You're currently offline!",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 18.0,
            TEXT,
            true,
        );
        centre_text(
            draw,
            "Sign in to Cosmetica to see and change your outfit.",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 36.0,
            TEXT_DIM,
            false,
        );
        draw_button(
            draw,
            l.sign_in,
            "Sign in to Cosmetica",
            true,
            contains(l.sign_in, m),
        );
    } else if let Some(err) = &error {
        centre_text(
            draw,
            "Could not load your account",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 18.0,
            TEXT,
            true,
        );
        let line = elide(&*draw, err, l.panel[2] - 20.0);
        centre_text(
            draw,
            &line,
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 36.0,
            TEXT_ERROR,
            false,
        );
    } else if snapshot.outfit_id.is_none() {
        centre_text(
            draw,
            "No outfit equipped.",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 18.0,
            TEXT,
            true,
        );
        centre_text(
            draw,
            "Equip an outfit to add accessories.",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 36.0,
            TEXT_DIM,
            false,
        );
    } else if snapshot.rows.is_empty() {
        centre_text(
            draw,
            "No cosmetics in this outfit.",
            l.panel[0] + l.panel[2] / 2.0,
            l.panel[1] + 18.0,
            TEXT_DIM,
            false,
        );
    }

    // The list, clipped to its box the way Java's EntryList scrolls.
    let list = l.list;
    let _ = draw.with_scissor(list, &mut |draw| {
        for (index, row) in snapshot.rows.iter().enumerate() {
            let rect = row_rect(list, index, scroll);
            if rect[1] + rect[3] < list[1] || rect[1] > list[1] + list[3] {
                continue;
            }
            bevel(draw, rect, NORMAL);
            if !row.thumb.is_empty() {
                let url = format!("{}?width=136", row.thumb);
                blit_thumb(draw, &url, [rect[0] + 1.0, rect[1] + 1.0, 38.0, 38.0], TEXT);
            } else {
                draw.fill([rect[0] + 1.0, rect[1] + 1.0, 38.0, 38.0], 0x40_20_20_20);
            }
            let name = elide(&*draw, &row.name, rect[2] - 92.0);
            draw.text(&name, [rect[0] + 44.0, rect[1] + 7.0], TEXT, true);
            if let Some((icon, size)) = row.attach.icon() {
                blit_png(
                    draw,
                    icon,
                    [rect[0] + 44.0, rect[1] + 22.0, 14.0, 14.0],
                    size,
                    0xB0_FF_FF_FF,
                );
            }
            if row.mirrored {
                blit_png(
                    draw,
                    "cosmetica:textures/gui/home_mirrored.png",
                    [rect[0] + 60.0, rect[1] + 22.0, 14.0, 14.0],
                    [16, 16],
                    0xB0_FF_FF_FF,
                );
            }
            let remove = remove_rect(rect);
            let tint = if signed_in { TEXT } else { 0x80_FF_FF_FF };
            blit_png(
                draw,
                "cosmetica:textures/gui/home_remove.png",
                remove,
                [20, 20],
                tint,
            );
        }
    });

    // The "+" button under the list (`CosmeticsList.build`).
    let plus_enabled = signed_in && snapshot.has_outfit();
    draw_button(
        draw,
        l.plus,
        "+",
        plus_enabled,
        plus_enabled && contains(l.plus, m),
    );

    // The last result line (`Ui::note`/`say`).
    if let Some(line) = status {
        centre_text(
            draw,
            &line,
            sx + sw / 2.0,
            l.done[1] - 12.0,
            0xFF_FF_FF_AA,
            false,
        );
    }

    // `MenuEndSelection` last, so its tooltip is not painted over (Done is a mounted widget and
    // paints itself). The top bar's tooltip follows it for the same reason.
    menu_end::draw(draw, screen, signed_in);
    if let Some(line) = top_tooltip {
        tooltip(draw, line, m);
    }

    // The removal dialog (`ConfirmRemoveCosmeticScreen`), over everything.
    if let Some(index) = confirm {
        if let Some(row) = snapshot.rows.get(index) {
            draw.fill([sx, sy, sw, sh], 0x80_00_00_00);
            bevel(draw, l.confirm, NORMAL);
            centre_text(
                draw,
                "Confirm Deletion",
                l.confirm[0] + l.confirm[2] / 2.0,
                l.confirm[1] + 8.0,
                TEXT,
                true,
            );
            let outfit = snapshot
                .outfit_name
                .clone()
                .unwrap_or_else(|| "this outfit".to_owned());
            let question = format!(
                "Are you sure you would like to remove {} from {}?",
                row.name, outfit
            );
            for (line_index, line) in wrap_lines(&*draw, &question, l.confirm[2] - 20.0)
                .iter()
                .enumerate()
            {
                centre_text(
                    draw,
                    line,
                    l.confirm[0] + l.confirm[2] / 2.0,
                    l.confirm[1] + 26.0 + line_index as f32 * 10.0,
                    TEXT_DIM,
                    false,
                );
            }
            draw_button(
                draw,
                l.confirm_yes,
                "Confirm",
                true,
                contains(l.confirm_yes, m),
            );
            draw_button(
                draw,
                l.confirm_no,
                "Cancel",
                true,
                contains(l.confirm_no, m),
            );
        }
    }
}

/// Split `text` into at most two lines of `max` pixels (the dialog's message line).
fn wrap_lines(draw: &dyn DrawContext, text: &str, max: f32) -> Vec<String> {
    if draw.text_width(text) <= max {
        return vec![text.to_owned()];
    }
    let mut lines: Vec<String> = vec![String::new()];
    for word in text.split(' ') {
        let current = lines.last().map(String::as_str).unwrap_or_default();
        let candidate = if current.is_empty() {
            word.to_owned()
        } else {
            format!("{current} {word}")
        };
        if !current.is_empty() && draw.text_width(&candidate) > max {
            if lines.len() == 2 {
                if let Some(line) = lines.last_mut() {
                    line.push('…');
                }
                break;
            }
            lines.push(word.to_owned());
        } else if let Some(line) = lines.last_mut() {
            *line = candidate;
        }
    }
    lines
}

// --------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, mirrored: bool) -> Row {
        Row {
            name: id.to_owned(),
            id: id.to_owned(),
            mirrored,
            offset: [1.0, 2.0, 3.0],
            flags: -1,
            ..Row::default()
        }
    }

    fn cape(id: &str) -> AnimatedTextureCosmetic {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","name":"{id}","thumbnail":"https://cdn.example/{id}.png"}}"#
        ))
        .expect("cape payload")
    }

    #[test]
    fn the_two_halves_do_not_overlap_and_fit_the_screen() {
        for rect in [
            [0.0, 0.0, 320.0, 240.0],
            [0.0, 0.0, 480.0, 270.0],
            [0.0, 0.0, 960.0, 540.0],
        ] {
            let l = layout(rect);
            let [x, y, w, h] = rect;
            let inside = |r: [f32; 4]| {
                r[0] >= x && r[1] >= y && r[0] + r[2] <= x + w + 0.01 && r[1] + r[3] <= y + h + 0.01
            };
            for r in [
                l.gear,
                l.external_capes,
                l.lore,
                l.discord,
                l.reload,
                l.preview,
                l.toggle,
                l.change,
                l.appearance,
                l.panel,
                l.list,
                l.plus,
                l.done,
            ] {
                assert!(inside(r), "{r:?} escapes {rect:?}");
            }
            // The left column ends before the right panel starts.
            assert!(l.change[0] + l.change[2] <= l.panel[0]);
            assert!(l.preview[0] + l.preview[2] <= l.panel[0]);
            // The toggle sits between the outfit name and Change Outfit, and the two left-column
            // buttons do not overlap.
            assert!(l.outfit_y + 12.0 <= l.toggle[1]);
            assert!(l.toggle[1] + l.toggle[3] <= l.change[1]);
            assert!(l.change[1] + l.change[3] <= l.appearance[1]);
            assert!(l.appearance[1] + l.appearance[3] <= l.done[1]);
            // The + stays above the panel's bottom edge.
            assert!(l.plus[1] + l.plus[3] <= l.panel[1] + l.panel[3]);
        }
    }

    #[test]
    fn the_preview_box_is_the_drag_surface_the_entity_is_drawn_in() {
        for rect in [[0.0, 0.0, 320.0, 240.0], [0.0, 0.0, 960.0, 540.0]] {
            let box_ = layout(rect).preview;
            let corners = preview_rect(rect);
            assert_eq!(corners, [box_[0], box_[1], box_[0] + box_[2], box_[1] + box_[3]]);
            assert!(corners[2] > corners[0] && corners[3] > corners[1], "non-empty");
            // Inside the screen, and clear of the right panel's controls.
            assert!(corners[0] >= rect[0] && corners[3] <= rect[1] + rect[3]);
            assert!(corners[2] <= layout(rect).panel[0]);
            // A press in the middle of it starts the turn; a point on the top bar does not.
            let middle = [(corners[0] + corners[2]) / 2.0, (corners[1] + corners[3]) / 2.0];
            let mut rot = PreviewRotation::new(0.0);
            assert!(rot.press(corners, middle, 0));
            let mut off = PreviewRotation::new(0.0);
            assert!(!off.press(corners, [rect[0] + 2.0, rect[1] + 2.0], 0));
        }
    }

    #[test]
    fn the_top_bar_is_java_create_top_buttons() {
        for rect in [[0.0, 0.0, 320.0, 240.0], [0.0, 0.0, 960.0, 540.0]] {
            let l = layout(rect);
            let [x, y, w, h] = rect;
            // Flush to the top corners, 20x20 each, no gaps, in call order.
            assert_eq!(l.gear, [x, y, ICON, ICON]);
            assert_eq!(l.external_capes[0], x + ICON);
            assert_eq!(l.lore[0], x + 2.0 * ICON);
            assert_eq!(l.lore[1], y);
            assert_eq!(l.reload[0] + l.reload[2], x + w);
            assert_eq!(l.discord[0] + l.discord[2], l.reload[0]);
            // The two groups never meet, even on the narrowest screen.
            assert!(l.lore[0] + l.lore[2] < l.discord[0]);
            // Done is Java's 200 px button, the web-panel icon its 20 px neighbour.
            assert_eq!(l.done[2], 200.0);
            assert_eq!(l.done[1] + l.done[3], y + h - 12.0);
        }
    }

    #[test]
    fn the_reload_button_is_disabled_for_fifteen_seconds() {
        // The cooldown is an epoch-milliseconds deadline: disabled strictly before it.
        RELOAD_UNTIL_MS.store(0, Ordering::Relaxed);
        assert!(!reload_disabled());
        assert_eq!(RELOAD_COOLDOWN_MS, 15_000);
        RELOAD_UNTIL_MS.store(
            now_ms().saturating_add(RELOAD_COOLDOWN_MS),
            Ordering::Relaxed,
        );
        assert!(reload_disabled());
        RELOAD_UNTIL_MS.store(now_ms().saturating_sub(1), Ordering::Relaxed);
        assert!(!reload_disabled());
        RELOAD_UNTIL_MS.store(0, Ordering::Relaxed);
    }

    #[test]
    fn rows_are_hit_tested_through_the_scroll_offset() {
        let list = [0.0, 100.0, 200.0, 86.0];
        assert_eq!(row_at(list, 0.0, 3, [10.0, 105.0]), Some(0));
        assert_eq!(row_at(list, 0.0, 3, [10.0, 145.0]), Some(1));
        // Two rows fit the 86 px box; the third is outside it.
        assert_eq!(row_at(list, 0.0, 3, [10.0, 190.0]), None);
        assert_eq!(row_at(list, 42.0, 3, [10.0, 105.0]), Some(1));
        assert_eq!(row_at(list, 0.0, 3, [199.0, 105.0]), Some(0));
        assert_eq!(row_at(list, 0.0, 3, [200.0, 105.0]), None);
    }

    #[test]
    fn the_scroll_stops_at_the_last_row() {
        let list = [0.0, 0.0, 200.0, 86.0];
        assert_eq!(max_scroll(list, 0), 0.0);
        assert_eq!(max_scroll(list, 2), 0.0);
        assert_eq!(max_scroll(list, 3), 124.0 - 86.0);
        assert_eq!(clamp_scroll(-10.0, list, 3), 0.0);
        assert_eq!(clamp_scroll(999.0, list, 3), 38.0);
    }

    #[test]
    fn a_removal_keeps_every_other_slot_in_order() {
        let rows = [row("a", false), row("b", true), row("c", false)];
        let dto = dto_without(&rows, None, None, 1);
        let accessories = dto.accessories.expect("accessories are sent");
        assert_eq!(accessories.len(), 2);
        assert_eq!(accessories[0].id, "a");
        assert_eq!(accessories[1].id, "c");
        assert_eq!(accessories[0].offset, [1.0, 2.0, 3.0]);
        assert_eq!(accessories[0].flags, -1);
        assert!(dto.cloak.is_none() && dto.elytra.is_none() && dto.name.is_none());
        // The last accessory's removal still sends an explicit empty list.
        let dto = dto_without(&rows[..1], None, None, 0);
        assert_eq!(dto.accessories.expect("accessories are sent").len(), 0);
        assert!(dto.cloak.is_none() && dto.elytra.is_none() && dto.name.is_none());
    }

    #[test]
    fn a_shared_cloak_and_elytra_make_one_cape_row() {
        // Java `populateEntryList`: `showSeparateElytra = false` when both ids match.
        let rows = cape_rows(Some(&cape("shoji")), Some(&cape("shoji")));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "shoji");
        assert_eq!(rows[0].attach, Attach::CloakElytra);
        assert!(rows[0].attach.is_cape());
    }

    #[test]
    fn different_cloak_and_elytra_make_two_cape_rows() {
        let rows = cape_rows(Some(&cape("cloak-1")), Some(&cape("elytra-1")));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "cloak-1");
        assert_eq!(rows[0].attach, Attach::Cloak);
        assert_eq!(rows[1].id, "elytra-1");
        assert_eq!(rows[1].attach, Attach::Elytra);
        // Only an elytra is still its own row.
        let rows = cape_rows(None, Some(&cape("elytra-1")));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].attach, Attach::Elytra);
    }

    #[test]
    fn removing_a_shared_cape_row_nulls_both_slots() {
        // `ConfirmRemoveCosmeticScreen.onConfirm`: cloak and elytra are checked independently, and
        // when either matches no accessories are sent.
        let rows = cape_rows(Some(&cape("shoji")), Some(&cape("shoji")));
        let dto = dto_without(&rows, Some("shoji"), Some("shoji"), 0);
        assert_eq!(dto.cloak, Some(None));
        assert_eq!(dto.elytra, Some(None));
        assert!(dto.accessories.is_none());

        // A cloak-only row nulls just the cloak.
        let rows = cape_rows(Some(&cape("cloak-1")), None);
        let dto = dto_without(&rows, Some("cloak-1"), None, 0);
        assert_eq!(dto.cloak, Some(None));
        assert!(dto.elytra.is_none());
        assert!(dto.accessories.is_none());
    }

    #[test]
    fn removing_one_mirror_keeps_the_other_limb() {
        // Java skips only the accessory whose id **and** mirror match the removed row.
        let rows = [row("tail", false), row("tail", true), row("ears", false)];
        let dto = dto_without(&rows, None, None, 1);
        assert!(dto.cloak.is_none() && dto.elytra.is_none());
        let accessories = dto.accessories.expect("accessories are sent");
        assert_eq!(accessories.len(), 2);
        assert_eq!(accessories[0].id, "tail");
        assert!(!accessories[0].mirrored);
        assert_eq!(accessories[1].id, "ears");
    }

    #[test]
    fn a_mirrored_accessory_shows_the_other_limb() {
        // `CosmeticEntry.Attachment.accessory` swaps left/right for a mirrored accessory.
        assert_eq!(
            Attach::from_accessory(Some("left_arm"), true),
            Attach::RightArm
        );
        assert_eq!(
            Attach::from_accessory(Some("right_arm"), true),
            Attach::LeftArm
        );
        assert_eq!(
            Attach::from_accessory(Some("left_leg"), true),
            Attach::RightLeg
        );
        assert_eq!(
            Attach::from_accessory(Some("right_leg"), true),
            Attach::LeftLeg
        );
        assert_eq!(Attach::from_accessory(Some("head"), true), Attach::Head);
        assert_eq!(Attach::from_accessory(None, false), Attach::Unknown);
    }

    #[test]
    fn a_snapshot_reads_the_active_outfit() {
        let user: CosmeticaUser = serde_json::from_str(
            r#"{
                "uuid": "0f0f0f0f-0000-0000-0000-000000000000",
                "username": "Azael",
                "outfit": {
                    "id": "outfit-1",
                    "name": "My first outfit",
                    "usable": true,
                    "cloak": { "id": "cloak-1", "name": "Shoji", "thumbnail": "https://cdn.example/c.png" },
                    "elytra": null,
                    "accessories": [
                        { "uuid": "slot-1", "offset": [1, 2, 3], "mirrored": false, "flags": -1,
                          "accessory": { "id": "acc-1", "name": "Gray Cat Tail", "attachment": "body",
                                         "thumbnail": "https://cdn.example/a.png", "flags": 1 } }
                    ]
                }
            }"#,
        )
        .expect("user payload");
        let snapshot = snapshot_of(Some(&user), "fallback");
        assert_eq!(snapshot.name, "Azael");
        assert_eq!(snapshot.outfit_id.as_deref(), Some("outfit-1"));
        assert_eq!(snapshot.outfit_name.as_deref(), Some("My first outfit"));
        assert_eq!(snapshot.cloak_id.as_deref(), Some("cloak-1"));
        assert!(snapshot.elytra_id.is_none());
        // Cape rows come first, then the accessories in outfit order.
        assert_eq!(snapshot.rows.len(), 2);
        assert_eq!(snapshot.rows[0].name, "Shoji");
        assert_eq!(snapshot.rows[0].attach, Attach::Cloak);
        assert_eq!(snapshot.rows[1].name, "Gray Cat Tail");
        assert_eq!(snapshot.rows[1].attach, Attach::Body);
        assert_eq!(snapshot.rows[1].offset, [1.0, 2.0, 3.0]);
        assert!(snapshot.has_outfit());
    }

    #[test]
    fn a_missing_account_falls_back_to_the_local_name() {
        let snapshot = snapshot_of(None, "Steve");
        assert_eq!(snapshot.name, "Steve");
        assert!(snapshot.rows.is_empty());
        assert!(!snapshot.has_outfit());
    }
}
