//! Cosmetica's main screen (Java `HomeScreen`): player preview, current outfit, equipped accessories
//! with remove buttons, cloak/elytra slots, Change Outfit, Appearance (browse), top icon bar.
//!
//! View contract (called from `ui/hooks.rs`; keep these signatures):
//! - `on_open(host)` once when the view opens (start fetches here, never block);
//! - `init_widgets(host, screen, widgets)` mounts vanilla widgets (runs on every (re)init);
//! - `draw(host, draw, screen)` paints under the widgets each frame (use `try_*` locks only);
//! - `click(host, screen, button) -> bool` / `scroll(screen, delta) -> bool` / `key(host, key) -> bool`
//!   return true when consumed; `tick(host)` runs every client tick while the view is up.
//! State lives in this file's own statics; network work goes through `super::run_job`.
//!
//! Java sources: `gui/AbstractHomeScreen.java:70-231` (two 50 % halves, top icon bar, MenuEndSelection
//! footer), `gui/HomeScreen.java:80-130` (right menu: the account's cosmetics, or the offline block),
//! `gui/widget/OutfitPlayer.java:78-137` (3D self, outfit name, Change Outfit, second button),
//! `gui/widget/CosmeticsList.java:49-79` and `gui/widget/CosmeticEntry.java:96-226` (list rows and the
//! "+" button), `gui/ConfirmRemoveCosmeticScreen.java:71-129` (the removal PATCH body).
//!
//! Deliberate differences, all caused by the host API:
//! * The preview turns to follow the cursor (`GuiEntityLook::At`), the wheel's own fallback: the mod
//!   screen's dispatch (`ui/hooks.rs`) delivers no mouse-drag callback, so the Java drag-to-rotate
//!   (`RotatableGUIPlayer`) has no entry point here.
//! * Java puts the web panel button next to Done; the task puts it in the top-right bar, and the host
//!   exposes no "open URL", so it copies the signed-in URL to the clipboard and posts it in chat.
//! * Only accessories get rows: clearing a cloak or elytra needs `"cloak": null` in the PATCH body,
//!   which `api::CreateOutfitDto` cannot express (its `None` is skipped, not serialised as null),
//!   so the cloak/elytra live in their own slot boxes instead of removable list rows.
//! * Java's per-accessory options editor (offset, mirrored, hide flags) is not ported yet; a row's
//!   body press does nothing.

use super::{Screen, account, describe_error, open, run_job, tex, ui};
use crate::api::{
    CosmeticaUser, CreateOutfitAccessoryDto, CreateOutfitDto, Outfit, OutfitAccessory,
};
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;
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

    /// The copied Java icon (14x14 in a row, `CosmeticEntry.java:216-218`) and its pixel size.
    fn icon(self) -> Option<(&'static str, [i32; 2])> {
        Some(match self {
            Attach::Head => ("cosmetica:textures/gui/home_attach_head.png", [72, 72]),
            Attach::Body => ("cosmetica:textures/gui/home_attach_body.png", [72, 72]),
            Attach::LeftArm => ("cosmetica:textures/gui/home_attach_left_arm.png", [72, 72]),
            Attach::RightArm => ("cosmetica:textures/gui/home_attach_right_arm.png", [72, 72]),
            Attach::LeftLeg => ("cosmetica:textures/gui/home_attach_left_leg.png", [72, 72]),
            Attach::RightLeg => ("cosmetica:textures/gui/home_attach_right_leg.png", [72, 72]),
            Attach::Unknown => return None,
        })
    }
}

/// One removable accessory row.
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

/// The cape or elytra worn in an outfit.
#[derive(Clone, Debug, Default, PartialEq)]
struct Slot {
    name: String,
    thumb: String,
}

/// Everything the view paints, rebuilt when the account changes.
#[derive(Clone, Debug, Default, PartialEq)]
struct Snapshot {
    /// The account name, or the local player's name while signed out.
    name: String,
    /// Nametag icon thumbnail URL.
    icon: String,
    outfit_id: Option<String>,
    outfit_name: Option<String>,
    cloak: Option<Slot>,
    elytra: Option<Slot>,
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
    Wardrobe,
    StyleNametag,
    BrowseCloak,
    BrowseElytra,
    BrowseAdd,
    Discord,
    WebPanel,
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
        }
    }
}

fn cell() -> &'static Mutex<Home> {
    static H: OnceLock<Mutex<Home>> = OnceLock::new();
    H.get_or_init(|| Mutex::new(Home::default()))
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

fn slot_of(cosmetic: Option<&crate::api::AnimatedTextureCosmetic>) -> Option<Slot> {
    let cosmetic = cosmetic?;
    Some(Slot {
        name: cosmetic
            .name
            .clone()
            .unwrap_or_else(|| "Cosmetic".to_owned()),
        thumb: cosmetic.thumbnail.clone().unwrap_or_default(),
    })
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
    Snapshot {
        name: user
            .username
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| local_name.to_owned()),
        icon: user
            .icon
            .as_ref()
            .and_then(|i| i.thumbnail.clone())
            .unwrap_or_default(),
        outfit_id: outfit.and_then(|o| o.id.clone()),
        outfit_name: outfit.and_then(|o| o.name.clone()),
        cloak: slot_of(outfit.and_then(|o| o.cloak.as_ref())),
        elytra: slot_of(outfit.and_then(|o| o.elytra.as_ref())),
        rows: outfit
            .map(|o| accessory_rows(&o.accessories))
            .unwrap_or_default(),
    }
}

/// The PATCH body that removes `target` from the outfit: every other accessory, unchanged
/// (`ConfirmRemoveCosmeticScreen.onConfirm`, `ConfirmRemoveCosmeticScreen.java:71-101`).
fn dto_without(rows: &[Row], target: usize) -> CreateOutfitDto {
    let accessories = rows
        .iter()
        .enumerate()
        .filter(|(index, row)| *index != target && !row.id.is_empty())
        .map(|(_, row)| CreateOutfitAccessoryDto {
            id: row.id.clone(),
            offset: row.offset,
            mirrored: row.mirrored,
            flags: row.flags,
        })
        .collect();
    CreateOutfitDto {
        accessories: Some(accessories),
        ..CreateOutfitDto::default()
    }
}

// --------------------------------------------------------------------------- layout

/// Where every control sits, in GUI pixels. Pure so it can be unit tested.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    title: [f32; 2],
    gear: [f32; 4],
    wardrobe: [f32; 4],
    lore: [f32; 4],
    discord: [f32; 4],
    internet: [f32; 4],
    name_y: f32,
    preview: [f32; 4],
    outfit_y: f32,
    cloak: [f32; 4],
    elytra: [f32; 4],
    slot_label_y: f32,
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
    let content_top = y + 30.0;
    let done = [cx - 75.0, y + h - 26.0, 150.0, 20.0];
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
    let slots_y = outfit_y + 14.0;
    let slot_label_y = slots_y + 34.0;
    let change = [left_cx - 75.0, slot_label_y + 12.0, 150.0, 20.0];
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
        title: [cx, y + 8.0],
        gear: [x + 6.0, y + 6.0, ICON, ICON],
        wardrobe: [x + 28.0, y + 6.0, ICON, ICON],
        lore: [x + 50.0, y + 6.0, ICON, ICON],
        discord: [x + w - 46.0, y + 6.0, ICON, ICON],
        internet: [x + w - 24.0, y + 6.0, ICON, ICON],
        name_y,
        preview,
        outfit_y,
        cloak: [left_cx - 38.0, slots_y, 32.0, 32.0],
        elytra: [left_cx + 6.0, slots_y, 32.0, 32.0],
        slot_label_y,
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
        // Rebuild the snapshot on the next tick, even if the account has not changed.
        st.generation = u64::MAX;
    }
    // Java refreshes the own user when a home-like screen opens (`AbstractHomeScreen.buildScreen`).
    account::refresh(false);
}

/// `screen_init_post`: mount Done. Every other control is painted and hit-tested by this view, so its
/// enabled state can follow the account the moment it loads (a mounted button's state is fixed).
pub fn init_widgets(
    _host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    let done = layout(screen.rect).done;
    widgets.add_button(Button::new(
        done,
        Text::translate("gui.done", vec![]),
        |_state, host| {
            super::close(host);
        },
    ));
}

pub fn tick(host: &mut dyn ClientHost) {
    refresh();
    let actions = {
        let mut st = state();
        st.pending.drain(..).collect::<Vec<_>>()
    };
    for action in actions {
        match action {
            Action::Settings => open(host, Screen::Settings),
            Action::Wardrobe => open(host, Screen::Wardrobe),
            Action::StyleNametag => open(host, Screen::StyleNametag),
            // INTEGRATE: browse::open_for(host, "cloak") / "elytra" / "" (the integrator adds it).
            Action::BrowseCloak | Action::BrowseElytra | Action::BrowseAdd => {
                open(host, Screen::Browse)
            }
            Action::Discord => copy_and_say(host, DISCORD, "Join our Discord!"),
            Action::WebPanel => request_web_panel(),
            Action::SignIn => {
                let line = super::hooks::request_login(host);
                ui().note(line);
            }
            Action::Remove(index) => request_remove(index),
        }
    }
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

/// Copy `url` and post it in chat: the host has no "open URL", so this is the web-panel stand-in.
fn copy_and_say(host: &mut dyn ClientHost, url: &str, what: &str) {
    let copied = host.set_clipboard_text(url);
    let line = if copied {
        format!("{what} {url} (copied to the clipboard)")
    } else {
        format!("{what} {url}")
    };
    let _ = host.chat_line(Text::literal(line.clone()));
    ui().say(host, line, false);
}

/// `Cosmetica.openWebPanel("home")`: a 2-minute single-use token, then the signed-in URL.
fn request_web_panel() {
    run_job(
        "home-web",
        |api| api.exchange_token().map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result| match result {
            Ok(token) => {
                let url = format!("https://cosmetica.cc/login?token={token}&state=home");
                copy_and_say(host, &url, "Cosmetica web panel:");
            }
            Err(e) => ui().say(host, format!("Could not open the web panel: {e}"), true),
        },
    );
}

/// One `PATCH /outfits/{id}` with the accessory removed (`ConfirmRemoveCosmeticScreen.onConfirm`).
fn request_remove(index: usize) {
    let (outfit_id, dto, name) = {
        let st = state();
        (
            st.snapshot.outfit_id.clone(),
            dto_without(&st.snapshot.rows, index),
            st.snapshot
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

    if contains(l.gear, m) {
        state().pending.push(Action::Settings);
        return true;
    }
    if contains(l.wardrobe, m) {
        state().pending.push(Action::Wardrobe);
        return true;
    }
    if contains(l.lore, m) && signed_in {
        state().pending.push(Action::StyleNametag);
        return true;
    }
    if contains(l.discord, m) {
        state().pending.push(Action::Discord);
        return true;
    }
    if contains(l.internet, m) && signed_in {
        state().pending.push(Action::WebPanel);
        return true;
    }
    if signed_in && has_outfit {
        if contains(l.cloak, m) {
            state().pending.push(Action::BrowseCloak);
            return true;
        }
        if contains(l.elytra, m) {
            state().pending.push(Action::BrowseElytra);
            return true;
        }
        if contains(l.plus, m) {
            state().pending.push(Action::BrowseAdd);
            return true;
        }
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
    let (snapshot, scroll, confirm, signed_in, error) = {
        let Some(st) = try_state() else { return };
        (
            st.snapshot.clone(),
            st.scroll,
            st.confirm,
            st.signed_in,
            st.account_error.clone(),
        )
    };
    let status = crate::ui::try_ui().and_then(|u| u.status.as_ref().map(|(line, _)| line.clone()));
    let l = layout(screen.rect);
    let [sx, sy, sw, sh] = screen.rect;
    let m = screen.mouse;
    let scroll = clamp_scroll(scroll, l.list, snapshot.rows.len());

    // The blurred world behind Java's Kupe screen: a light dim.
    draw.fill(screen.rect, 0x60_00_00_00);

    // Title and icon bar.
    centre_text(draw, "Cosmetica", l.title[0], l.title[1], TEXT, true);
    blit_png(
        draw,
        "cosmetica:textures/gui/home_gear.png",
        l.gear,
        [20, 20],
        TEXT,
    );
    blit_png(
        draw,
        "cosmetica:textures/gui/home_wardrobe.png",
        l.wardrobe,
        [20, 20],
        TEXT,
    );
    let lore_tint = if signed_in { TEXT } else { 0x80_FF_FF_FF };
    blit_png(
        draw,
        "cosmetica:textures/gui/home_lore.png",
        l.lore,
        [20, 20],
        lore_tint,
    );
    blit_png(
        draw,
        "cosmetica:textures/gui/home_discord.png",
        l.discord,
        [20, 20],
        TEXT,
    );
    let web_tint = if signed_in { TEXT } else { 0x80_FF_FF_FF };
    blit_png(
        draw,
        "cosmetica:textures/gui/home_internet.png",
        l.internet,
        [20, 20],
        web_tint,
    );

    // Nametag line: the account's icon and name above the model (`OutfitPlayer.build`).
    let name_width = draw.text_width(&snapshot.name);
    let icon_w = if snapshot.icon.is_empty() { 0.0 } else { 12.0 };
    let text_x = l.preview[0] + (l.preview[2] - name_width - icon_w) / 2.0 + icon_w;
    if !snapshot.icon.is_empty() {
        let url = format!("{}?width=136", snapshot.icon);
        blit_thumb(draw, &url, [text_x - icon_w, l.name_y, 10.0, 10.0], TEXT);
    }
    draw.text(&snapshot.name, [text_x, l.name_y], TEXT, true);

    // The player, turned toward the cursor as `InventoryScreen` draws one.
    let box_ = l.preview;
    draw.fill([box_[0], box_[1], box_[2], box_[3]], 0x30_00_00_00);
    let drawn = host
        .local_player()
        .map(|player| {
            let size = (box_[3] / 2.2).max(10.0);
            let view = GuiEntityView::new(box_, size, 0.0625, GuiEntityLook::At(m));
            draw.entity(&GuiEntity::existing(player.entity()), view)
                .is_ok()
        })
        .unwrap_or(false);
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

    // Cloak and elytra slots, each opening the browse screen for its type.
    let cloak_tint = if signed_in { TEXT } else { 0x80_FF_FF_FF };
    for (rect, slot, icon, icon_size, label) in [
        (
            l.cloak,
            &snapshot.cloak,
            "cosmetica:textures/gui/home_slot_cloak.png",
            [42, 42],
            "Cloak",
        ),
        (
            l.elytra,
            &snapshot.elytra,
            "cosmetica:textures/gui/home_slot_elytra.png",
            [42, 42],
            "Elytra",
        ),
    ] {
        bevel(draw, rect, 0x80_30_30_30);
        match slot {
            Some(slot) if !slot.thumb.is_empty() => {
                let url = format!("{}?width=136", slot.thumb);
                blit_thumb(
                    draw,
                    &url,
                    [rect[0] + 2.0, rect[1] + 2.0, rect[2] - 4.0, rect[3] - 4.0],
                    cloak_tint,
                );
            }
            _ => blit_png(
                draw,
                icon,
                [rect[0] + 6.0, rect[1] + 6.0, rect[2] - 12.0, rect[3] - 12.0],
                icon_size,
                0x60_FF_FF_FF,
            ),
        }
        // The type label, replaced by the cosmetic's name on hover.
        let caption = match slot {
            Some(slot) if contains(rect, m) => elide(&*draw, &slot.name, l.panel[2] - 24.0),
            _ => label.to_owned(),
        };
        centre_text(
            draw,
            &caption,
            rect[0] + rect[2] / 2.0,
            l.slot_label_y,
            TEXT_DIM,
            false,
        );
    }

    // Change Outfit and Appearance (`OutfitPlayer.build`'s two buttons).
    draw_button(
        draw,
        l.change,
        "Change Outfit",
        signed_in,
        signed_in && contains(l.change, m),
    );
    draw_button(
        draw,
        l.appearance,
        "Appearance",
        signed_in,
        signed_in && contains(l.appearance, m),
    );

    // The right menu: the current outfit's accessories, or why they are missing.
    bevel(draw, l.panel, NORMAL);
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
            "No accessories in this outfit.",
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
                l.wardrobe,
                l.lore,
                l.discord,
                l.internet,
                l.preview,
                l.cloak,
                l.elytra,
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
            // The two left-column buttons do not overlap.
            assert!(l.change[1] + l.change[3] <= l.appearance[1]);
            assert!(l.appearance[1] + l.appearance[3] <= l.done[1]);
            // The + stays above the panel's bottom edge.
            assert!(l.plus[1] + l.plus[3] <= l.panel[1] + l.panel[3]);
        }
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
        let dto = dto_without(&rows, 1);
        let accessories = dto.accessories.expect("accessories are sent");
        assert_eq!(accessories.len(), 2);
        assert_eq!(accessories[0].id, "a");
        assert_eq!(accessories[1].id, "c");
        assert_eq!(accessories[0].offset, [1.0, 2.0, 3.0]);
        assert_eq!(accessories[0].flags, -1);
        // The last accessory's removal still sends an explicit empty list.
        let dto = dto_without(&rows[..1], 0);
        assert_eq!(dto.accessories.expect("accessories are sent").len(), 0);
        assert!(dto.cloak.is_none() && dto.elytra.is_none() && dto.name.is_none());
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
        assert!(snapshot.elytra.is_none());
        assert_eq!(snapshot.rows.len(), 1);
        assert_eq!(snapshot.rows[0].name, "Gray Cat Tail");
        assert_eq!(snapshot.rows[0].attach, Attach::Body);
        assert_eq!(snapshot.rows[0].offset, [1.0, 2.0, 3.0]);
        assert_eq!(snapshot.cloak.as_ref().expect("cloak").name, "Shoji");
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
