//! The wardrobe (Java `gui/WardrobeScreen.java`) with the outfit dialogs as sub-states of the same
//! view: `CreateOutfitScreen`, `RenameOutfitScreen` ("Outfit Settings"), `ConfirmRemoveOutfitScreen`
//! and `ReplaceOutfitSlotScreen` ("Choose an Outfit Slot").
//!
//! Java opens each of those as its own Kupe screen, but they are all small forms over the one outfit
//! list, so here they are [`Step`]s of this view: changing a step re-inits the mod screen so the
//! mounted widgets match ([`remount`]), which is what `Screens.setScreen` did through the Kupe
//! screen stack.
//!
//! Faithful parts and their Java originals:
//!
//! * the grid of outfit thumbnails, cropped the way `WardrobeScreen.SelectableOutfit` crops them
//!   (1/6 off each side), dimmed while `usable` is false, the equipped one marked, with a delete
//!   cross on hover that the equipped outfit does not get (`WardrobeScreen:209-285`);
//! * `label.cosmetica.outfitCount` above the grid (`widget/OutfitCount`), and New Outfit disabled at
//!   the plan's limit (`WardrobeScreen:145-153`, `PremiumApi::getRestrictions`);
//! * Rename Outfit / Unequip Outfit act on the equipped outfit, as `Cosmetica.SELECTED_OUTFIT_ID`
//!   does in Java (`WardrobeScreen:100-143`);
//! * the name form of `AbstractOutfitEditScreen`: `strip`ped name of at least three characters, a
//!   "Public: Yes/No" toggle, and a submit that is ignored while nothing changed
//!   (`RenameOutfitScreen:88-101`);
//! * the delete confirmation of `AbstractConfirmScreen` / `ConfirmRemoveOutfitScreen`;
//! * Choose an Outfit Slot: a leading "New Outfit" tile while below the limit, Confirm/Replace, the
//!   `CopyOutfitDto{equip:true}` copy and the delete-then-copy replacement
//!   (`ReplaceOutfitSlotScreen:96-187`).
//!
//! Hovering a thumbnail previews it on the local player (Java's `RotatableGUIPlayer` showed the
//! stolen outfit the same way): the preview is `store().set_preview`, cleared when the pointer leaves
//! the grid, when a dialog opens and when the view is left.
//!
//! Lock order: our state is never held while [`store`], [`ui`] or [`account`] is called, and draw
//! callbacks only ever `try_lock` it.

use super::tex::{self, Image};
use super::rotate::PreviewRotation;
use super::{Load, MOD_ID, Screen, account, describe_error, hooks, preview3d, run_job, try_ui, ui};
use crate::api::{CreateOutfitDto, Outfit};
use crate::cosmetics::from_outfit;
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets, TextField};
use mod_api::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Thumbnail width the API is asked for, as Java asks it (`outfit.getThumbnail() + "?width=276"`).
const THUMB_WIDTH: u32 = 276;
/// One grid cell; Java styles `SelectableOutfit` at `69 * 2/3` by `69` (`WardrobeScreen:167-169`).
const TILE_W: f32 = 46.0;
const TILE_H: f32 = 69.0;
/// `EntryList.Grid.COLUMN_GAP` / `ROW_GAP` (`WardrobeScreen:95-96`).
const GAP: f32 = 2.0;
/// Side margin of the grid.
const PAD: f32 = 8.0;
const BTN_W: f32 = 100.0;
const BTN_H: f32 = 20.0;
/// Width of a full-width button (Done, New Outfit).
const WIDE: f32 = 208.0;
/// The delete cross: Java's `deleteButtonSize`.
const CROSS: f32 = 15.0;
/// Java `AbstractOutfitEditScreen.checkNameRequirements`: `nameMinChars`.
const NAME_MIN: usize = 3;
/// Java `AbstractOutfitEditScreen`: `new TextBox(..., true, 100)`.
const NAME_MAX: usize = 100;

/// Which of the wardrobe's screens is up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    /// Java `WardrobeScreen`: the outfit grid.
    #[default]
    List,
    /// Java `CreateOutfitScreen`.
    Create,
    /// Java `RenameOutfitScreen` ("Outfit Settings"): rename and the public toggle.
    Settings,
    /// Java `ConfirmRemoveOutfitScreen`.
    ConfirmDelete,
    /// Java `ReplaceOutfitSlotScreen` ("Choose an Outfit Slot"), entered through [`open_replace`].
    #[allow(dead_code)]
    ReplaceSlot,
}

/// One outfit in a dialog: what Java passes around as `(id, name, publicOutfit)`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub public: bool,
}

/// One thumbnail cell, copied out of the UI's outfit list so no lock is held while drawing.
#[derive(Clone, Debug, Default)]
struct Tile {
    id: String,
    name: String,
    /// The API's thumbnail URL, before the width query.
    thumbnail: Option<String>,
    usable: bool,
    public: bool,
}

struct State {
    step: Step,
    /// Name field text (Java's `State<String> outfitName`).
    name: String,
    /// Public toggle (Java's `State<Boolean> outfitPublic`).
    public: bool,
    /// The outfit the Settings / ConfirmDelete dialog acts on.
    target: Option<Target>,
    /// Index of the outfit tile under the pointer, in the UI's outfit order.
    hover: Option<usize>,
    /// Grid scroll offset in pixels (Java's `EntryList.Grid` scrolls).
    scroll: f32,
    /// Choose an Outfit Slot: the chosen slot, `Some(None)` for the "New Outfit" tile.
    slot: Option<Option<usize>>,
    /// Choose an Outfit Slot: the outfit being copied in, once fetched.
    source: Option<Outfit>,
    /// `PlanRestrictions::getMaxOutfits`, until fetched (`WardrobeScreen.outfitLimit`).
    limit: Option<i32>,
    /// A request for this form is in flight; the form's controls ignore presses until it lands.
    busy: bool,
    /// The screen must be re-initialised before the next frame (widgets rebuilt for a new step).
    remount: bool,
    /// The next `on_open` continues the ReplaceSlot step instead of starting at the list.
    resume: bool,
    /// Equipped outfit id as the user last picked it, while the call is in flight (Java sets
    /// `Cosmetica.SELECTED_OUTFIT_ID` optimistically); `""` means "none".
    optimistic: Option<String>,
    /// Outfit id currently previewed on the local player.
    preview: Option<String>,
    /// What the list's widgets were built from, so they can be rebuilt when it changes
    /// (`outfits` arrives, the limit arrives, the equipped outfit changes).
    list_ready: bool,
    /// What the list's widgets were built from, so `tick` can rebuild them when it changes.
    mounted_ready: bool,
    mounted_limit: Option<i32>,
    mounted_equipped: Option<String>,
    /// `store().tick` before which a failed outfit fetch is not retried.
    retry_at: u64,
    /// What the last drawn frame saw: `init_widgets` runs with the UI lock held (`hooks.rs` matches
    /// on `ui().screen`), so it may only read this copy.
    count: usize,
    equipped: Option<Target>,
    /// Last failure of this view.
    error: Option<String>,
    /// The ReplaceSlot preview player's turn (Java's `RotatableGUIPlayer`): drag to see the back.
    rot: PreviewRotation,
}

impl Default for State {
    fn default() -> Self {
        Self {
            step: Step::List,
            name: String::new(),
            public: false,
            target: None,
            hover: None,
            scroll: 0.0,
            slot: None,
            source: None,
            limit: None,
            busy: false,
            remount: false,
            resume: false,
            optimistic: None,
            preview: None,
            list_ready: false,
            mounted_ready: false,
            mounted_limit: None,
            mounted_equipped: None,
            retry_at: 0,
            count: 0,
            equipped: None,
            error: None,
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
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

fn try_state() -> Option<MutexGuard<'static, State>> {
    match cell().try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

// ------------------------------------------------------------------ text

/// A Java `Text.translatable(key)`, with the English of `en_us.json` as the fallback while the mod
/// ships no language files.
fn tr(key: &str, english: &str) -> Text {
    Text::translate_with_fallback(key, english, Vec::new())
}

/// The same with `%s` arguments.
fn tr_args(key: &str, english: &str, args: Vec<Text>) -> Text {
    Text::translate_with_fallback(key, english, args)
}

fn yes_no(on: bool) -> Text {
    Text::translate(if on { "gui.yes" } else { "gui.no" }, Vec::new())
}

// ------------------------------------------------------------------ pure form rules

/// Java `AbstractOutfitEditScreen.strip`: all Unicode whitespace off both ends (`\p{Space}`).
fn strip_name(input: &str) -> String {
    input.trim_matches(char::is_whitespace).to_owned()
}

/// `checkNameRequirements`: a stripped name of at least [`NAME_MIN`] characters.
fn name_ok(name: &str) -> bool {
    name.chars().count() >= NAME_MIN
}

/// Whether New Outfit must be disabled: Java disables it once `count >= limit`, and leaves it
/// enabled while the limit is still -1 (loading).
fn at_limit(count: usize, limit: Option<i32>) -> bool {
    match limit {
        Some(limit) if limit >= 0 => count >= limit as usize,
        _ => false,
    }
}

/// The outfit counter: Java `OutfitCount` shows `label.cosmetica.outfitCount` once the limit is
/// known, and before that only the count (the limit arrives from `/premium/restrictions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CountLabel {
    Slots { used: usize, limit: i32 },
    Used(usize),
}

fn count_label(count: usize, limit: Option<i32>) -> CountLabel {
    match limit {
        Some(limit) if limit >= 0 => CountLabel::Slots { used: count, limit },
        _ => CountLabel::Used(count),
    }
}

fn count_text(count: usize, limit: Option<i32>) -> String {
    match count_label(count, limit) {
        CountLabel::Slots { used, limit } => format!("Used {used}/{limit} slots"),
        CountLabel::Used(used) => format!("Used {used} outfits"),
    }
}

// ------------------------------------------------------------------ grid geometry

fn columns(width: f32) -> usize {
    (((width.max(0.0) + GAP) / (TILE_W + GAP)).floor() as usize).max(1)
}

/// Where cell `index` sits inside `grid`, scrolled by `scroll`.
fn tile_rect(grid: [f32; 4], index: usize, scroll: f32) -> [f32; 4] {
    let columns = columns(grid[2]);
    let column = index % columns;
    let row = index / columns;
    [
        grid[0] + column as f32 * (TILE_W + GAP),
        grid[1] + row as f32 * (TILE_H + GAP) - scroll,
        TILE_W,
        TILE_H,
    ]
}

/// Total height the cells need.
fn content_height(grid: [f32; 4], count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    let rows = count.div_ceil(columns(grid[2]));
    rows as f32 * TILE_H + rows.saturating_sub(1) as f32 * GAP
}

/// How far the grid may scroll; zero when everything fits.
fn max_scroll(grid: [f32; 4], count: usize) -> f32 {
    (content_height(grid, count) - grid[3]).max(0.0)
}

fn clamp_scroll(grid: [f32; 4], count: usize, scroll: f32) -> f32 {
    scroll.clamp(0.0, max_scroll(grid, count))
}

/// The cell under `point`, or `None` outside the grid, in a gap, or past the last cell.
fn index_at(grid: [f32; 4], count: usize, scroll: f32, point: [f32; 2]) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if point[0] < grid[0] || point[0] >= grid[0] + grid[2] {
        return None;
    }
    if point[1] < grid[1] || point[1] >= grid[1] + grid[3] {
        return None;
    }
    let columns = columns(grid[2]);
    let local_x = point[0] - grid[0];
    let local_y = point[1] - grid[1] + scroll;
    let column = (local_x / (TILE_W + GAP)) as usize;
    let row = (local_y / (TILE_H + GAP)) as usize;
    if column >= columns {
        return None;
    }
    if local_x - column as f32 * (TILE_W + GAP) > TILE_W {
        return None;
    }
    if local_y - row as f32 * (TILE_H + GAP) > TILE_H {
        return None;
    }
    let index = row * columns + column;
    if index >= count {
        return None;
    }
    Some(index)
}

/// Java `Image.crop(0, 0.1667f, 0, 0.1667f)`: the middle four sixths horizontally, the full height.
fn center_region(size: [i32; 2], sheet: [i32; 2]) -> GuiBlitRegion {
    let w = size[0].max(1);
    let h = size[1].max(1);
    let side = (w as f32 / 6.0).round() as i32;
    GuiBlitRegion::new([side as f32, 0.0], [(w - 2 * side).max(1), h], sheet)
}

// ------------------------------------------------------------------ layout

struct ListLayout {
    title_y: f32,
    count_y: f32,
    grid: [f32; 4],
    rename: [f32; 4],
    unequip: [f32; 4],
    new: [f32; 4],
    done: [f32; 4],
}

fn list_layout(rect: [f32; 4]) -> ListLayout {
    let [x, y, w, h] = rect;
    let cx = x + w / 2.0;
    let bottom = y + h;
    // The bottom 14 pixels are the status line, so the buttons sit above it.
    let done = [cx - WIDE / 2.0, bottom - 46.0, WIDE, BTN_H];
    let new = [cx - WIDE / 2.0, bottom - 70.0, WIDE, BTN_H];
    let row_y = bottom - 94.0;
    // Java's button-wrapper row: Rename Outfit and Unequip Outfit, 100 px each (a tile's own
    // cross deletes it).
    let row_w = 2.0 * BTN_W + 4.0;
    let row_x = cx - row_w / 2.0;
    let rename = [row_x, row_y, BTN_W, BTN_H];
    let unequip = [row_x + BTN_W + 4.0, row_y, BTN_W, BTN_H];
    // `EntryList.Grid`: 75 % of the screen wide, centred, 60 % of it tall (at least 40 %), below
    // the title and count.
    let grid_top = y + 33.0;
    let grid_w = (w * 0.75).max(TILE_W);
    let grid = [
        cx - grid_w / 2.0,
        grid_top,
        grid_w,
        (h * 0.6).min(row_y - 4.0 - grid_top).max(0.0),
    ];
    ListLayout {
        title_y: y + 12.0,
        count_y: y + 26.0,
        grid,
        rename,
        unequip,
        new,
        done,
    }
}

struct ReplaceLayout {
    title_y: f32,
    count_y: f32,
    preview: [f32; 4],
    grid: [f32; 4],
    confirm: [f32; 4],
    cancel: [f32; 4],
}

fn replace_layout(rect: [f32; 4]) -> ReplaceLayout {
    let [x, y, w, h] = rect;
    let cx = x + w / 2.0;
    // Above the status line at the bottom of the screen.
    let bar_y = y + h - 42.0;
    let top = y + 40.0;
    let body_h = (bar_y - 8.0 - top).max(0.0);
    let preview_w = (w * 0.38).max(60.0);
    ReplaceLayout {
        title_y: y + 12.0,
        count_y: y + 26.0,
        preview: [x + PAD, top, preview_w, body_h],
        grid: [
            x + preview_w + 2.0 * PAD,
            top,
            (w - preview_w - 3.0 * PAD).max(TILE_W),
            body_h,
        ],
        confirm: [cx - 102.0, bar_y, 100.0, BTN_H],
        cancel: [cx + 2.0, bar_y, 100.0, BTN_H],
    }
}

/// The ReplaceSlot preview's box as `GuiEntityView` takes it (corners `x0, y0, x1, y1`); the
/// rotation's press test uses the same rectangle.
fn preview_rect(rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = replace_layout(rect).preview;
    [x, y, x + w, y + h]
}

/// The centred form controls of Create / Settings / ConfirmDelete.
struct FormLayout {
    title_y: f32,
    label_y: f32,
    field: [f32; 4],
    toggle: [f32; 4],
    submit: [f32; 4],
    cancel: [f32; 4],
}

fn form_layout(rect: [f32; 4], has_field: bool) -> FormLayout {
    let [x, y, w, _] = rect;
    let cx = x + w / 2.0;
    let submit_y = if has_field { y + 116.0 } else { y + 76.0 };
    FormLayout {
        title_y: y + 12.0,
        label_y: y + 46.0,
        field: [cx - 100.0, y + 60.0, 200.0, BTN_H],
        toggle: [cx - 100.0, y + 86.0, 200.0, BTN_H],
        submit: [cx - 102.0, submit_y, 100.0, BTN_H],
        cancel: [cx + 2.0, submit_y, 100.0, BTN_H],
    }
}

/// Whether the "New Outfit" tile leads the ReplaceSlot grid: Java adds it below the limit.
fn replace_has_new(count: usize, limit: Option<i32>) -> bool {
    !at_limit(count, limit)
}

/// What ReplaceSlot's cell `index` is: `Some(None)` for the "New Outfit" tile, `Some(Some(i))` for
/// the i-th owned outfit.
fn replace_slot_at(index: usize, new_first: bool) -> Option<Option<usize>> {
    if new_first {
        Some(index.checked_sub(1))
    } else {
        Some(Some(index))
    }
}

// ------------------------------------------------------------------ account reads

/// The equipped outfit id as the local player's cosmetics report it (`store().cosmetics`), else as
/// the account says. Never called while our state lock is held.
fn real_equipped_id() -> Option<String> {
    let from_store = {
        let st = store();
        st.local_uuid
            .and_then(|uuid| st.cosmetics(uuid))
            .and_then(|c| c.outfit_id.clone())
    };
    if from_store.is_some() {
        return from_store;
    }
    account::me()
        .and_then(|user| user.outfit)
        .and_then(|outfit| outfit.id)
}

/// [`real_equipped_id`] with the optimistic pick of an in-flight equip in front of it.
fn equipped_id() -> Option<String> {
    let optimistic = {
        let s = state();
        s.optimistic.clone()
    };
    match optimistic {
        Some(id) if id.is_empty() => None,
        Some(id) => Some(id),
        None => real_equipped_id(),
    }
}

fn target_of(outfit: &Outfit) -> Target {
    Target {
        id: outfit.id.clone().unwrap_or_default(),
        name: outfit.name.clone().unwrap_or_default(),
        public: outfit.public,
    }
}

/// The equipped outfit as a dialog target: from the fetched list, else from the account.
fn equipped_target() -> Option<Target> {
    let id = equipped_id()?;
    let found = {
        let u = try_ui()?;
        match &u.outfits {
            Load::Ready(list) => list
                .iter()
                .find(|o| o.id.as_deref() == Some(id.as_str()))
                .map(target_of),
            _ => None,
        }
    };
    if found.is_some() {
        return found;
    }
    let user = account::me()?;
    let outfit = user.outfit?;
    if outfit.id.as_deref() != Some(id.as_str()) {
        return None;
    }
    Some(target_of(&outfit))
}

/// The outfit at `index` in the UI's list, as a dialog target.
fn target_at(index: usize) -> Option<Target> {
    let u = try_ui()?;
    match &u.outfits {
        Load::Ready(list) => list.get(index).map(target_of),
        _ => None,
    }
}

// ------------------------------------------------------------------ jobs

fn fetch_limit() {
    let known = {
        let s = state();
        s.limit.is_some()
    };
    if known {
        return;
    }
    run_job(
        "outfit-limit",
        |api| api.premium_restrictions().map(|r| r.max_outfits).ok(),
        |_host: &mut dyn ClientHost, limit: Option<i32>| {
            if let Some(limit) = limit {
                let mut s = state();
                s.limit = Some(limit);
            }
        },
    );
}

/// Fetch the outfit a ReplaceSlot dialog copies in (it is only known by id when the sniper hands it
/// over), then preview it on the local player.
fn fetch_source() {
    let id = {
        let s = state();
        s.source.as_ref().and_then(|o| o.id.clone())
    };
    let Some(id) = id else { return };
    run_job(
        "outfit-source",
        move |api| api.outfit(&id).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result: Result<Option<Outfit>, String>| match result {
            Ok(Some(outfit)) => {
                let line = outfit
                    .name
                    .clone()
                    .unwrap_or_else(|| "(No name)".to_owned());
                let mut s = state();
                s.source = Some(outfit);
                drop(s);
                ui().note(format!("Choose a slot for {line}."));
                remount(host);
            }
            Ok(None) => {
                ui().say(host, "That outfit no longer exists.", true);
                back_to_list(host);
            }
            Err(e) => {
                let mut s = state();
                s.error = Some(format!("Could not read that outfit: {e}"));
                drop(s);
                remount(host);
            }
        },
    );
}

/// `OutfitsApi::equip(id)` (Java `SelectableOutfit.mouseClicked` → `OutfitOption.equipAsync`).
fn equip(id: String, name: String) {
    {
        let mut s = state();
        s.optimistic = Some(id.clone());
        s.error = None;
    }
    ui().note(format!("Equipping {name}..."));
    run_job(
        "outfit-equip",
        move |api| {
            api.equip_outfit(&id)
                .map(|_| ())
                .map_err(|e| describe_error(&e))
        },
        move |host: &mut dyn ClientHost, result: Result<(), String>| match result {
            Ok(()) => {
                account::changed();
                super::invalidate_self();
                super::request_outfits(true);
                ui().say(host, format!("Now wearing {name}."), false);
                // The Rename / Unequip buttons follow the equipped outfit, so rebuild them.
                remount(host);
            }
            Err(e) => {
                {
                    let mut s = state();
                    s.optimistic = None;
                }
                ui().say(host, format!("Could not equip the outfit: {e}"), true);
            }
        },
    );
}

/// `OutfitWheelScreen.clearOutfit` (`OutfitsApi::unequip`).
fn unequip() {
    {
        let mut s = state();
        s.optimistic = Some(String::new());
        s.error = None;
    }
    ui().note("Unequipping...");
    run_job(
        "outfit-unequip",
        |api| api.unequip().map(|_| ()).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result: Result<(), String>| match result {
            Ok(()) => {
                account::changed();
                super::invalidate_self();
                super::request_outfits(true);
                ui().say(host, "Unequipped your outfit.", false);
                remount(host);
            }
            Err(e) => {
                {
                    let mut s = state();
                    s.optimistic = None;
                }
                ui().say(host, format!("Could not unequip the outfit: {e}"), true);
            }
        },
    );
}

/// `OutfitsApi::create(CreateOutfitDto{name, public, accessories: []})`.
fn submit_create(host: &mut dyn ClientHost) {
    let _ = host;
    let (name, public, busy) = {
        let s = state();
        (strip_name(&s.name), s.public, s.busy)
    };
    if busy {
        return;
    }
    if !name_ok(&name) {
        let mut s = state();
        s.error = Some("Name must be at least 3 characters".to_owned());
        return;
    }
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    let dto = CreateOutfitDto {
        name: Some(name.clone()),
        public: Some(public),
        cloak: None,
        elytra: None,
        accessories: Some(Vec::new()),
    };
    run_job(
        "outfit-create",
        move |api| api.create_outfit(&dto).map_err(|e| describe_error(&e)),
        move |host: &mut dyn ClientHost, result: Result<Outfit, String>| {
            {
                let mut s = state();
                s.busy = false;
            }
            match result {
                Ok(outfit) => {
                    let created = outfit.name.clone().unwrap_or(name);
                    account::changed();
                    super::request_outfits(true);
                    ui().say(host, format!("Created {created}."), false);
                    back_to_list(host);
                }
                Err(e) => {
                    let mut s = state();
                    s.error = Some(format!("Could not create the outfit: {e}"));
                    drop(s);
                    remount(host);
                }
            }
        },
    );
}

/// `OutfitsApi::modify(id, CreateOutfitDto{name, public})`.
fn submit_rename(host: &mut dyn ClientHost) {
    let _ = host;
    let (target, name, public, busy) = {
        let s = state();
        (s.target.clone(), strip_name(&s.name), s.public, s.busy)
    };
    if busy {
        return;
    }
    let Some(target) = target else { return };
    if target.id.is_empty() {
        return;
    }
    if !name_ok(&name) {
        let mut s = state();
        s.error = Some("Name must be at least 3 characters".to_owned());
        return;
    }
    if name == target.name && public == target.public {
        // `RenameOutfitScreen.checkNameRequirements`: an unchanged form cannot be submitted.
        return;
    }
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    let id = target.id.clone();
    let dto = CreateOutfitDto {
        name: Some(name.clone()),
        public: Some(public),
        cloak: None,
        elytra: None,
        accessories: None,
    };
    run_job(
        "outfit-modify",
        move |api| api.modify_outfit(&id, &dto).map_err(|e| describe_error(&e)),
        move |host: &mut dyn ClientHost, result: Result<Outfit, String>| {
            {
                let mut s = state();
                s.busy = false;
            }
            match result {
                Ok(_) => {
                    account::changed();
                    super::request_outfits(true);
                    ui().say(host, format!("Saved {name}."), false);
                    back_to_list(host);
                }
                Err(e) => {
                    let mut s = state();
                    s.error = Some(format!("Could not save the outfit: {e}"));
                    drop(s);
                    remount(host);
                }
            }
        },
    );
}

/// `OutfitsApi::delete(id)` (`ConfirmRemoveOutfitScreen.onConfirm`).
fn confirm_delete(host: &mut dyn ClientHost) {
    let _ = host;
    let (target, busy) = {
        let s = state();
        (s.target.clone(), s.busy)
    };
    if busy {
        return;
    }
    let Some(target) = target else { return };
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    let id = target.id.clone();
    run_job(
        "outfit-delete",
        move |api| api.delete_outfit(&id).map_err(|e| describe_error(&e)),
        move |host: &mut dyn ClientHost, result: Result<(), String>| {
            {
                let mut s = state();
                s.busy = false;
            }
            match result {
                Ok(()) => {
                    account::changed();
                    super::request_outfits(true);
                    ui().say(host, format!("Deleted {}.", target.name), false);
                    back_to_list(host);
                }
                Err(e) => {
                    let mut s = state();
                    s.error = Some(format!("Could not delete the outfit: {e}"));
                    drop(s);
                    remount(host);
                }
            }
        },
    );
}

/// `ReplaceOutfitSlotScreen`'s Confirm / Replace: copy the source outfit into the chosen slot,
/// deleting that slot's outfit first when one was picked (`:157-185`).
fn confirm_replace(host: &mut dyn ClientHost) {
    let _ = host;
    let (source, replace, busy, slot) = {
        let s = state();
        (
            s.source.as_ref().and_then(|o| o.id.clone()),
            s.slot,
            s.busy,
            s.slot,
        )
    };
    if busy {
        return;
    }
    let Some(slot) = slot else {
        let mut s = state();
        s.error = Some("Choose an outfit slot first.".to_owned());
        return;
    };
    let Some(source) = source else {
        let mut s = state();
        s.error = Some("That outfit is still loading.".to_owned());
        return;
    };
    let replace = match (slot, replace) {
        (Some(index), _) => {
            let u = ui();
            match &u.outfits {
                Load::Ready(list) => list.get(index).and_then(|o| o.id.clone()),
                _ => None,
            }
        }
        _ => None,
    };
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    run_job(
        "outfit-steal",
        move |api| {
            if let Some(old) = &replace {
                api.delete_outfit(old).map_err(|e| describe_error(&e))?;
            }
            api.copy_outfit(&source, true)
                .map_err(|e| describe_error(&e))
        },
        move |host: &mut dyn ClientHost, result: Result<Outfit, String>| {
            {
                let mut s = state();
                s.busy = false;
            }
            match result {
                Ok(outfit) => {
                    let name = outfit
                        .name
                        .clone()
                        .unwrap_or_else(|| "the outfit".to_owned());
                    account::changed();
                    super::invalidate_self();
                    super::request_outfits(true);
                    ui().say(
                        host,
                        format!("Copied {name} into your outfits and equipped it."),
                        false,
                    );
                    back_to_list(host);
                }
                Err(e) => {
                    let mut s = state();
                    s.error = Some(format!("Could not copy the outfit: {e}"));
                    drop(s);
                    super::request_outfits(true);
                    remount(host);
                }
            }
        },
    );
}

// ------------------------------------------------------------------ screen plumbing

/// Re-initialise the mod screen so `init_widgets` mounts the widgets of the current step.
///
/// The view is set again *after* the close: closing a mod screen fires `screen_closing`, which
/// [`super::hooks::screen_closing`] uses to clear `Ui::screen`, and `screen_init_post` picks the view
/// from that value.
fn remount(host: &mut dyn ClientHost) {
    host.mod_screen_close(MOD_ID);
    {
        let mut u = ui();
        u.screen = Some(Screen::Wardrobe);
        u.status = None;
    }
    if !host.mod_screen_open(MOD_ID) {
        ui().screen = None;
    }
}

/// Back to the list step, clearing the preview and any dialog state.
fn back_to_list(host: &mut dyn ClientHost) {
    clear_preview();
    {
        let mut s = state();
        s.step = Step::List;
        s.target = None;
        s.slot = None;
        s.source = None;
        s.name.clear();
        s.busy = false;
        s.scroll = 0.0;
        s.rot.reset();
    }
    remount(host);
}

/// Drop the local player's previewed look.
fn clear_preview() {
    store().set_preview(None);
    if let Some(mut s) = try_state() {
        s.preview = None;
    }
}

fn begin_edit(host: &mut dyn ClientHost, step: Step, target: Target) {
    {
        let mut s = state();
        s.step = step;
        s.name = target.name.clone();
        s.public = target.public;
        s.target = Some(target);
        s.error = None;
        s.busy = false;
    }
    clear_preview();
    remount(host);
}

fn begin_create(host: &mut dyn ClientHost) {
    {
        let mut s = state();
        s.step = Step::Create;
        s.name.clear();
        s.public = false;
        s.target = None;
        s.error = None;
        s.busy = false;
    }
    clear_preview();
    remount(host);
}

fn begin_delete(host: &mut dyn ClientHost, target: Target) {
    {
        let mut s = state();
        s.step = Step::ConfirmDelete;
        s.target = Some(target);
        s.slot = None;
        s.error = None;
        s.busy = false;
    }
    clear_preview();
    remount(host);
}

/// Open "Choose an Outfit Slot" for another player's outfit `outfit_id`
/// (`ReplaceOutfitSlotScreen(Cosmetics initialCosmetics)`).
///
/// The sniper is the Java caller (`SnipeScreen`'s steal-their-look button); it reaches this dialog
/// with one call and the outfit itself is fetched here. Nothing in this branch calls it yet, which
/// is why it is allowed to look unused.
#[allow(dead_code)]
pub fn open_replace(host: &mut dyn ClientHost, outfit_id: &str) {
    let source = Outfit {
        id: Some(outfit_id.to_owned()),
        ..Default::default()
    };
    {
        let mut s = state();
        *s = State {
            step: Step::ReplaceSlot,
            source: Some(source),
            resume: true,
            ..State::default()
        };
    }
    super::open(host, Screen::Wardrobe);
}

/// The view opened (`ui/mod.rs` `open`).
pub fn on_open(host: &mut dyn ClientHost) {
    let resume = {
        let mut s = state();
        let resume = std::mem::take(&mut s.resume);
        if resume {
            s.error = None;
            s.busy = false;
            // A close in the middle of a drag must not leave the preview turning on a hover.
            s.rot.release();
        } else {
            *s = State::default();
        }
        resume
    };
    clear_preview();
    if account::signed_in() {
        super::request_outfits(false);
        fetch_limit();
    }
    if resume {
        fetch_source();
    }
    // `open` mounted the widgets before this call reset the state (and its close may have cleared
    // the view through `screen_closing`), so mount them again from what this call just set up.
    remount(host);
}

// ------------------------------------------------------------------ widgets

pub fn init_widgets(
    host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    let _ = host;
    let step = {
        let s = state();
        s.step
    };
    match step {
        Step::List => init_list(screen, widgets),
        Step::Create | Step::Settings => init_form(screen, widgets, step),
        Step::ConfirmDelete => init_confirm(screen, widgets),
        Step::ReplaceSlot => init_replace(screen, widgets),
    }
}

fn init_list(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let layout = list_layout(screen.rect);
    // `hooks::screen_init_post` holds the UI lock while it dispatches, so this reads only the copy
    // the last drawn frame left in our own state.
    let signed_in = account::signed_in();
    let (count, equipped, ready, limit) = {
        let s = state();
        (s.count, s.equipped.clone(), s.list_ready, s.limit)
    };
    {
        // Remember what these widgets describe: `tick` rebuilds them when it changes.
        let mut s = state();
        s.mounted_ready = ready;
        s.mounted_limit = limit;
        s.mounted_equipped = equipped.as_ref().map(|t| t.id.clone());
    }

    // Rename Outfit acts on the equipped outfit, as `SELECTED_OUTFIT_ID` does in Java.
    let rename = Button::new(
        layout.rename,
        tr("button.cosmetica.renameOutfit", "Rename Outfit"),
        |_button, host| {
            // The last frame's copy first: a press can arrive while the list is still loading.
            let cached = {
                let s = state();
                s.equipped.clone()
            };
            let Some(target) = cached.or_else(equipped_target) else {
                return;
            };
            begin_edit(host, Step::Settings, target);
        },
    );
    widgets.add_button(if equipped.is_some() {
        rename
    } else {
        rename.active(false)
    });

    // Unequip Outfit (`OutfitWheelScreen.clearOutfit`), disabled with nothing equipped.
    let has_outfit = equipped.is_some();
    let unequip_button = Button::new(
        layout.unequip,
        tr("button.cosmetica.clearOutfit", "Unequip Outfit"),
        |_button, _host| {
            if equipped_id().is_some() {
                unequip();
            }
        },
    );
    widgets.add_button(if has_outfit {
        unequip_button
    } else {
        unequip_button.active(false)
    });

    // New Outfit: `count >= limit` disables it.
    let new = Button::new(
        layout.new,
        tr("button.cosmetica.newOutfit", "New Outfit"),
        |_button, host| {
            begin_create(host);
        },
    );
    widgets.add_button(if signed_in && !at_limit(count, limit) {
        new
    } else {
        new.active(false)
    });

    widgets.add_button(Button::new(
        layout.done,
        Text::translate("gui.done", Vec::new()),
        |_button, host| {
            clear_preview();
            super::open(host, Screen::Home);
        },
    ));

    if !signed_in {
        widgets.add_button(Button::new(
            [layout.grid[0], layout.count_y + 10.0, 140.0, BTN_H],
            Text::literal("Sign in to Cosmetica"),
            |_button, host| {
                hooks::request_login(host);
            },
        ));
    }
}

fn init_form(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets, step: Step) {
    let layout = form_layout(screen.rect, true);
    let (value, public, busy) = {
        let s = state();
        (s.name.clone(), s.public, s.busy)
    };
    let field = TextField::new(layout.field, NAME_MAX)
        .value(value)
        .hint(tr("label.create_new_outfit.outfitName", "Outfit Name"))
        .editable(!busy)
        .active(!busy)
        .on_change(|text, _host| {
            let mut s = state();
            s.name = text.to_owned();
        });
    let id = widgets.add_text_field(field);
    widgets.set_initial_focus(id);

    // `button.createNewOutfit.searchable` ("Public: %s").
    let public_button = Button::new(
        layout.toggle,
        tr_args(
            "button.createNewOutfit.searchable",
            "Public: %s",
            vec![yes_no(public)],
        ),
        |button, _host| {
            let on = {
                let mut s = state();
                s.public = !s.public;
                s.public
            };
            button.message = tr_args(
                "button.createNewOutfit.searchable",
                "Public: %s",
                vec![yes_no(on)],
            );
        },
    );
    widgets.add_button(if busy {
        public_button.active(false)
    } else {
        public_button
    });

    let submit_label = match step {
        Step::Create => tr("label.cosmetica.create", "Create"),
        _ => tr("button.cosmetica.renameOutfit", "Rename"),
    };
    let submit = Button::new(
        layout.submit,
        submit_label,
        move |_button, host| match step {
            Step::Create => submit_create(host),
            _ => submit_rename(host),
        },
    );
    // The press itself re-checks the name and the unchanged rule, so a typed name needs no rebuild.
    widgets.add_button(if busy { submit.active(false) } else { submit });

    widgets.add_button(Button::new(
        layout.cancel,
        Text::translate("gui.cancel", Vec::new()),
        |_button, host| {
            back_to_list(host);
        },
    ));
}

fn init_confirm(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let layout = form_layout(screen.rect, false);
    let busy = {
        let s = state();
        s.busy
    };
    let proceed = Button::new(
        layout.submit,
        Text::translate("gui.proceed", Vec::new()),
        |_button, host| confirm_delete(host),
    );
    widgets.add_button(if busy { proceed.active(false) } else { proceed });
    widgets.add_button(Button::new(
        layout.cancel,
        Text::translate("gui.cancel", Vec::new()),
        |_button, host| {
            back_to_list(host);
        },
    ));
}

fn init_replace(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let layout = replace_layout(screen.rect);
    let (slot, busy) = {
        let s = state();
        (s.slot, s.busy)
    };
    let ready = slot.is_some();
    let label = if slot.is_some_and(|slot| slot.is_some()) {
        tr("button.cosmetica.replace", "Replace")
    } else {
        tr("button.cosmetica.confirm", "Confirm")
    };
    let confirm = Button::new(layout.confirm, label, |_button, host| confirm_replace(host));
    widgets.add_button(if !ready || busy {
        confirm.active(false)
    } else {
        confirm
    });
    widgets.add_button(Button::new(
        layout.cancel,
        Text::translate("gui.cancel", Vec::new()),
        |_button, host| {
            back_to_list(host);
        },
    ));
}

// ------------------------------------------------------------------ drawing

pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_10_10_10);
    let step = {
        let s = state();
        s.step
    };
    match step {
        Step::List => draw_list(draw, screen),
        Step::ReplaceSlot => draw_replace(host, draw, screen),
        Step::Create | Step::Settings => draw_form(draw, screen, step),
        Step::ConfirmDelete => draw_confirm(draw, screen),
    }
    draw_footer(draw, screen);
}

fn title(draw: &mut dyn DrawContext, screen: &ScreenView<'_>, y: f32, text: &str) {
    let [x, _, w, _] = screen.rect;
    draw.text(
        text,
        [x + w / 2.0 - draw.text_width(text) / 2.0, y],
        0xFF_FF_FF_FF,
        true,
    );
}

fn centered(draw: &mut dyn DrawContext, screen: &ScreenView<'_>, text: &str, y: f32, colour: u32) {
    let [x, _, w, _] = screen.rect;
    draw.text(
        text,
        [x + w / 2.0 - draw.text_width(text) / 2.0, y],
        colour,
        false,
    );
}

fn draw_list(draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let layout = list_layout(screen.rect);
    title(draw, screen, layout.title_y, "Wardrobe");
    let list = outfits();
    let count = list.as_ref().map(|list| list.len()).unwrap_or(0);
    let limit = {
        let s = state();
        s.limit
    };
    centered(
        draw,
        screen,
        &count_text(count, limit),
        layout.count_y,
        0xFF_C0_C0_C0,
    );

    let Some(list) = list else {
        if let Some(mut s) = try_state() {
            s.list_ready = false;
            s.count = 0;
            s.equipped = None;
        }
        let line = if account::signed_in() {
            "Loading outfits..."
        } else {
            "Sign in to Cosmetica to see your outfits."
        };
        centered(draw, screen, line, layout.grid[1] + 24.0, 0xFF_A0_A0_A0);
        return;
    };

    let scroll = {
        let s = state();
        clamp_scroll(layout.grid, list.len(), s.scroll)
    };
    let equipped = equipped_id();
    let hover = index_at(layout.grid, list.len(), scroll, screen.mouse);
    if let Some(mut s) = try_state() {
        s.hover = hover;
        s.scroll = scroll;
        // Cache what `init_widgets` builds the buttons from; it runs with the UI lock held.
        s.list_ready = true;
        s.count = list.len();
        s.equipped = list
            .iter()
            .find(|tile| Some(tile.id.as_str()) == equipped.as_deref())
            .map(|tile| Target {
                id: tile.id.clone(),
                name: tile.name.clone(),
                public: tile.public,
            });
    }

    let grid = layout.grid;
    let _ = draw.with_scissor(grid, &mut |clipped| {
        for (index, tile) in list.iter().enumerate() {
            let rect = tile_rect(grid, index, scroll);
            if rect[1] + rect[3] < grid[1] || rect[1] > grid[1] + grid[3] {
                continue;
            }
            let is_equipped = Some(tile.id.as_str()) == equipped.as_deref();
            let is_hovered = hover == Some(index);
            paint_bevel(clipped, rect, 0xFF_85_85_85, 0xFF_A1_A1_A1, 0xFF_59_59_59);
            let tint = if !tile.usable {
                0x80_FF_FF_FF
            } else if is_hovered && !is_equipped {
                0xFF_CC_CC_CC
            } else {
                0xFF_FF_FF_FF
            };
            let art = [rect[0] + 1.0, rect[1] + 1.0, rect[2] - 2.0, rect[2] - 2.0];
            blit_thumbnail(clipped, tile, art, tint);
            let name = fit(&tile.name, 6);
            let colour = if is_equipped {
                0xFF_7C_FF_7C
            } else {
                0xFF_E0_E0_E0
            };
            clipped.text(&name, [rect[0] + 2.0, rect[1] + rect[2]], colour, false);
            if is_equipped {
                outline(clipped, rect, 0xFF_7C_FF_7C);
            }
            if is_hovered && !is_equipped {
                // Java paints 0x77FFFFFF at half transparency over the hovered body.
                clipped.fill(rect, 0x40_FF_FF_FF);
                blit_gui(clipped, "wardrobe_remove", cross_rect(rect), 0xFF_FF_FF_FF);
            }
        }
    });

    // The grid's scrollbar, in the right margin, when there is more than fits.
    let total = max_scroll(grid, list.len());
    if total > 0.0 {
        let track = [grid[0] + grid[2] + 2.0, grid[1], 3.0, grid[3]];
        draw.fill(track, 0x40_FF_FF_FF);
        let handle_h = (grid[3] * (grid[3] / content_height(grid, list.len()))).max(12.0);
        let pos = (scroll / total).clamp(0.0, 1.0);
        draw.fill(
            [
                track[0],
                track[1] + (grid[3] - handle_h) * pos,
                3.0,
                handle_h,
            ],
            0xA0_FF_FF_FF,
        );
    }

    // The hovered outfit's name, as Java's tooltip.
    if let Some(index) = hover {
        if let Some(tile) = list.get(index) {
            let _ = draw.gui_tooltip(&[Text::literal(tile.name.clone())], screen.mouse);
        }
    }
}

/// The delete cross's box: the top right of a tile, [`CROSS`] square (Java's `delete-button`).
fn cross_rect(tile: [f32; 4]) -> [f32; 4] {
    [tile[0] + tile[2] - CROSS - 1.0, tile[1] + 1.0, CROSS, CROSS]
}

fn blit_thumbnail(draw: &mut dyn DrawContext, tile: &Tile, dst: [f32; 4], tint: u32) {
    let url = tile
        .thumbnail
        .as_ref()
        .map(|url| format!("{url}?width={THUMB_WIDTH}"));
    let image = url.as_deref().and_then(tex::image);
    match image {
        Some(image) => blit_region(
            draw,
            &image,
            center_region(image.size, image.sheet),
            dst,
            tint,
        ),
        None => blit_gui(draw, "wardrobe_default_outfit", dst, tint),
    }
}

fn draw_replace(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let layout = replace_layout(screen.rect);
    title(draw, screen, layout.title_y, "Choose an Outfit Slot");
    let list = outfits();
    let count = list.as_ref().map(|list| list.len()).unwrap_or(0);
    let limit = {
        let s = state();
        s.limit
    };
    centered(
        draw,
        screen,
        &count_text(count, limit),
        layout.count_y,
        0xFF_C0_C0_C0,
    );

    // The stolen outfit, worn by the local player (Java's RotatableGUIPlayer over `newOutfit`).
    let source_name = {
        let s = state();
        s.source
            .as_ref()
            .and_then(|o| o.name.clone())
            .unwrap_or_else(|| "(No name)".to_owned())
    };
    let preview = layout.preview;
    let rot = {
        // The drag reads the pointer through the move hook, so only the view's own state is needed.
        let s = state();
        s.rot
    };
    if let Some(player) = host.local_player() {
        // Java's `RotatableGUIPlayer`: the player turns only when dragged, 1° per GUI pixel.
        let view = GuiEntityView::new(preview_rect(screen.rect), 30.0, 0.0625, rot.look());
        if draw.entity(&GuiEntity::existing(player.entity()), view).is_ok() {
            let _ = preview3d::draw(host, draw, view);
        }
    }
    draw.text(
        &source_name,
        [
            preview[0] + preview[2] / 2.0 - draw.text_width(&source_name) / 2.0,
            preview[1] + preview[3] - 22.0,
        ],
        0xFF_FF_FF_FF,
        false,
    );

    let Some(list) = list else {
        draw.text(
            "Loading outfits...",
            [layout.grid[0], layout.grid[1]],
            0xFF_A0_A0_A0,
            false,
        );
        return;
    };
    let new_first = replace_has_new(list.len(), limit);
    let count = list.len() + usize::from(new_first);
    let (scroll, chosen) = {
        let s = state();
        (clamp_scroll(layout.grid, count, s.scroll), s.slot)
    };
    let hover = index_at(layout.grid, count, scroll, screen.mouse);
    if let Some(mut s) = try_state() {
        s.hover = hover;
        s.scroll = scroll;
    }
    let grid = layout.grid;
    let _ = draw.with_scissor(grid, &mut |clipped| {
        for index in 0..count {
            let rect = tile_rect(grid, index, scroll);
            if rect[1] + rect[3] < grid[1] || rect[1] > grid[1] + grid[3] {
                continue;
            }
            let slot = replace_slot_at(index, new_first);
            let is_chosen = slot.is_some() && slot == chosen;
            paint_bevel(clipped, rect, 0xFF_85_85_85, 0xFF_A1_A1_A1, 0xFF_59_59_59);
            match slot {
                Some(None) => {
                    let art = [
                        rect[0] + rect[2] / 2.0 - 16.0,
                        rect[1] + rect[3] / 2.0 - 20.0,
                        32.0,
                        32.0,
                    ];
                    blit_gui(clipped, "wardrobe_new_outfit", art, 0xFF_FF_FF_FF);
                    clipped.text(
                        "New",
                        [rect[0] + 2.0, rect[1] + rect[3] - 12.0],
                        0xFF_E0_E0_E0,
                        false,
                    );
                }
                Some(Some(index)) => {
                    if let Some(tile) = list.get(index) {
                        let tint = if tile.usable {
                            0xFF_FF_FF_FF
                        } else {
                            0x80_FF_FF_FF
                        };
                        let art = [rect[0] + 1.0, rect[1] + 1.0, rect[2] - 2.0, rect[2] - 2.0];
                        blit_thumbnail(clipped, tile, art, tint);
                        let name = fit(&tile.name, 6);
                        clipped.text(
                            &name,
                            [rect[0] + 2.0, rect[1] + rect[2]],
                            0xFF_E0_E0_E0,
                            false,
                        );
                    }
                }
                None => {}
            }
            if is_chosen {
                outline(clipped, rect, 0xFF_7C_FF_7C);
            } else if hover == Some(index) {
                clipped.fill(rect, 0x40_FF_FF_FF);
            }
        }
    });
}

fn draw_form(draw: &mut dyn DrawContext, screen: &ScreenView<'_>, step: Step) {
    let layout = form_layout(screen.rect, true);
    let heading = match step {
        Step::Create => "Create New Outfit",
        _ => "Outfit Settings",
    };
    title(draw, screen, layout.title_y, heading);
    centered(draw, screen, "Outfit Name", layout.label_y, 0xFF_C0_C0_C0);
}

fn draw_confirm(draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let layout = form_layout(screen.rect, false);
    title(draw, screen, layout.title_y, "Confirm Deletion");
    let name = {
        let s = state();
        s.target
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_default()
    };
    let line = format!("Are you sure you would like to delete '{name}'? This cannot be undone!");
    centered(draw, screen, &line, layout.label_y, 0xFF_FF_FF_FF);
}

fn draw_footer(draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    let error = {
        let s = state();
        s.error.clone()
    };
    let (line, colour) = match error {
        Some(e) => (e, 0xFF_FF_80_80),
        None => {
            let status = {
                let u = ui();
                u.status.clone()
            };
            match status {
                Some((line, _)) => (line, 0xFF_FF_FF_AA),
                None => (String::new(), 0),
            }
        }
    };
    if !line.is_empty() {
        draw.text(
            &line,
            [x + w / 2.0 - draw.text_width(&line) / 2.0, y + h - 14.0],
            colour,
            false,
        );
    }
}

// ------------------------------------------------------------------ paint helpers

/// A grey panel with Kupe's `Border.create(BorderConfig.split(1, highlight, shade))` edge.
fn paint_bevel(draw: &mut dyn DrawContext, rect: [f32; 4], fill: u32, highlight: u32, shade: u32) {
    draw.fill(rect, fill);
    let [x, y, w, h] = rect;
    draw.fill([x, y, w, 1.0], highlight);
    draw.fill([x, y, 1.0, h], highlight);
    draw.fill([x, y + h - 1.0, w, 1.0], shade);
    draw.fill([x + w - 1.0, y, 1.0, h], shade);
}

fn outline(draw: &mut dyn DrawContext, rect: [f32; 4], colour: u32) {
    let [x, y, w, h] = rect;
    draw.fill([x, y, w, 1.0], colour);
    draw.fill([x, y + h - 1.0, w, 1.0], colour);
    draw.fill([x, y, 1.0, h], colour);
    draw.fill([x + w - 1.0, y, 1.0, h], colour);
}

/// A mod GUI texture at `assets/cosmetica/textures/gui/<name>.png`, drawn whole and stretched.
fn blit_gui(draw: &mut dyn DrawContext, name: &str, dst: [f32; 4], tint: u32) {
    let Ok(id) = Identifier::from_parts("cosmetica", &format!("textures/gui/{name}.png")) else {
        return;
    };
    let region = GuiBlitRegion::new([0.0, 0.0], [16, 16], [16, 16]);
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

fn blit_region(
    draw: &mut dyn DrawContext,
    image: &Image,
    region: GuiBlitRegion,
    dst: [f32; 4],
    tint: u32,
) {
    let id = image.id.clone();
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

/// The outfit list as small copies, or `None` while it is not ready.
fn outfits() -> Option<Vec<Tile>> {
    let u = try_ui()?;
    let Load::Ready(list) = &u.outfits else {
        return None;
    };
    Some(
        list.iter()
            .map(|o| Tile {
                id: o.id.clone().unwrap_or_default(),
                name: o.name.clone().unwrap_or_else(|| "(No name)".to_owned()),
                thumbnail: o.thumbnail.clone(),
                usable: o.usable,
                public: o.public,
            })
            .collect(),
    )
}

/// Shorten `text` to at most `chars` characters, with a trailing ellipsis.
fn fit(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ------------------------------------------------------------------ input

pub fn click(_host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    let step = {
        let s = state();
        s.step
    };
    match step {
        Step::List => click_list(screen),
        Step::ReplaceSlot => click_replace(screen),
        _ => false,
    }
}

fn click_list(screen: &ScreenView<'_>) -> bool {
    let Some(list) = outfits() else { return false };
    let layout = list_layout(screen.rect);
    let scroll = {
        let s = state();
        clamp_scroll(layout.grid, list.len(), s.scroll)
    };
    let Some(index) = index_at(layout.grid, list.len(), scroll, screen.mouse) else {
        return false;
    };
    let Some(tile) = list.get(index).cloned() else {
        return false;
    };
    let equipped = equipped_id();
    let is_equipped = Some(tile.id.as_str()) == equipped.as_deref();
    let rect = tile_rect(layout.grid, index, scroll);
    // The cross: only on a hovered, non-equipped tile (Java hides it on the equipped outfit).
    if !is_equipped && inside(cross_rect(rect), screen.mouse) {
        {
            let mut s = state();
            s.remount = true;
            s.step = Step::ConfirmDelete;
            s.hover = None;
            s.target = Some(Target {
                id: tile.id.clone(),
                name: tile.name.clone(),
                public: false,
            });
        }
        clear_preview();
        return true;
    }
    if !tile.usable || is_equipped {
        // Java returns early for both: an unusable outfit cannot be worn, and the equipped one is
        // already on (`WardrobeScreen:239-243`).
        return true;
    }
    equip(tile.id, tile.name);
    true
}

fn click_replace(screen: &ScreenView<'_>) -> bool {
    // The preview turns when dragged (Java's `RotatableGUIPlayer`): take the press so the grid
    // under the preview never sees it; `screen_mouse_moved_pre` continues the turn.
    if state().rot.press(preview_rect(screen.rect), screen.mouse, 0) {
        return true;
    }
    let Some(list) = outfits() else { return false };
    let layout = replace_layout(screen.rect);
    let (limit, scroll) = {
        let s = state();
        (s.limit, s.scroll)
    };
    let new_first = replace_has_new(list.len(), limit);
    let count = list.len() + usize::from(new_first);
    let scroll = clamp_scroll(layout.grid, count, scroll);
    let Some(index) = index_at(layout.grid, count, scroll, screen.mouse) else {
        return false;
    };
    let Some(slot) = replace_slot_at(index, new_first) else {
        return false;
    };
    if let Some(outfit) = slot {
        if list.get(outfit).is_some_and(|tile| !tile.usable) {
            return true;
        }
    }
    {
        let mut s = state();
        s.slot = Some(slot);
        s.remount = true;
        s.error = None;
    }
    true
}

/// `screen_mouse_moved_pre`: continue the ReplaceSlot preview's drag (Java `RotatableGUIPlayer`),
/// 1° per GUI pixel; a bare hover does nothing.
pub fn rotate_moved(mouse: [f32; 2]) {
    if let Some(mut s) = try_state() {
        if s.step == Step::ReplaceSlot {
            s.rot.moved(mouse);
        }
    }
}

/// `screen_mouse_button_released_pre`: the drag ends and the preview keeps the yaw it was left at.
pub fn rotate_release() {
    if let Some(mut s) = try_state() {
        s.rot.release();
    }
}

fn inside(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] < rect[1] + rect[3]
}

pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    if delta == 0.0 {
        return false;
    }
    let step = {
        let s = state();
        s.step
    };
    let Some(list) = outfits() else { return false };
    let grid = match step {
        Step::List => list_layout(screen.rect).grid,
        Step::ReplaceSlot => replace_layout(screen.rect).grid,
        _ => return false,
    };
    let count = list.len();
    let max = max_scroll(grid, count);
    if max <= 0.0 {
        return false;
    }
    let mut s = state();
    // A wheel notch moves one row.
    let step_px = (TILE_H + GAP) * -delta.signum() as f32;
    s.scroll = (s.scroll + step_px).clamp(0.0, max);
    true
}

pub fn key(_host: &dyn ClientHost, key: &str) -> bool {
    if key != "key.keyboard.escape" {
        return false;
    }
    let step = {
        let s = state();
        s.step
    };
    if step != Step::List {
        // Java's dialogs are screens of their own, so Escape returns to the wardrobe.
        clear_preview();
        {
            let mut s = state();
            s.step = Step::List;
            s.target = None;
            s.slot = None;
            s.source = None;
            s.error = None;
            s.busy = false;
            s.remount = true;
        }
        return true;
    }
    // The wardrobe itself closes; its preview must not outlive it.
    clear_preview();
    false
}

pub fn tick(host: &mut dyn ClientHost) {
    let remount_now = {
        let mut s = state();
        std::mem::take(&mut s.remount)
    };
    if remount_now {
        remount(host);
    }

    // An optimistic equip stops being optimistic once the real look agrees.
    let optimistic = {
        let s = state();
        s.optimistic.clone()
    };
    if let Some(picked) = optimistic {
        let real = real_equipped_id();
        let agrees = if picked.is_empty() {
            real.is_none()
        } else {
            real.as_deref() == Some(picked.as_str())
        };
        if agrees {
            let mut s = state();
            s.optimistic = None;
        }
    }

    refresh_list_widgets(host);
    sync_preview();

    // A signed-in view whose fetch failed (a dropped connection, or a sign-in that landed while the
    // view was open) tries again, at most every five seconds so an outage is not hammered.
    let signed_in = account::signed_in();
    let failed = {
        let u = ui();
        matches!(u.outfits, Load::Failed(_))
    };
    if signed_in && failed {
        let now = {
            let st = store();
            st.tick
        };
        let due = {
            let s = state();
            now >= s.retry_at
        };
        if due {
            {
                let mut s = state();
                s.retry_at = now + 100;
            }
            // A sign-in also needs the limit, which is only asked for while signed in.
            fetch_limit();
            super::request_outfits(false);
        }
    }
}

/// Rebuild the list's buttons when what they describe changed: the outfit list arrived, the plan's
/// limit arrived, or the equipped outfit changed (Java rebuilt the screen on all three).
///
/// The current facts are the ones the last drawn frame cached ([`draw_list`]), so this needs no lock
/// the drawing frame did not already take.
fn refresh_list_widgets(host: &mut dyn ClientHost) {
    let stale = {
        let s = state();
        if s.step != Step::List {
            false
        } else {
            s.mounted_ready != s.list_ready
                || s.mounted_limit != s.limit
                || s.mounted_equipped != s.equipped.as_ref().map(|t| t.id.clone())
        }
    };
    if stale {
        remount(host);
    }
}

/// Keep the local player's previewed look equal to what the pointer is over.
fn sync_preview() {
    let (step, hover) = {
        let s = state();
        (s.step, s.hover)
    };
    // Compare ids first: only a change pays for cloning an outfit.
    let desired: Option<String> = match step {
        Step::List => hover.and_then(outfit_id_at),
        Step::ReplaceSlot => {
            let s = state();
            s.source.as_ref().and_then(|o| o.id.clone())
        }
        _ => None,
    };
    let current = {
        let s = state();
        s.preview.clone()
    };
    if desired == current {
        return;
    }
    let outfit = match step {
        Step::List => desired.as_deref().and_then(outfit_by_id),
        Step::ReplaceSlot => {
            let s = state();
            s.source.clone()
        }
        _ => None,
    };
    match outfit {
        Some(outfit) => {
            store().set_preview(Some(from_outfit(&outfit)));
            {
                let mut s = state();
                s.preview = desired;
            }
            watch_preview();
        }
        None => {
            store().set_preview(None);
            {
                let mut s = state();
                s.preview = None;
            }
        }
    }
}

/// The id of the outfit at `index` in the UI's list, without copying the outfit.
fn outfit_id_at(index: usize) -> Option<String> {
    let u = try_ui()?;
    match &u.outfits {
        Load::Ready(list) => list.get(index).and_then(|o| o.id.clone()),
        _ => None,
    }
}

/// One outfit of the UI's list, by id.
fn outfit_by_id(id: &str) -> Option<Outfit> {
    let u = try_ui()?;
    match &u.outfits {
        Load::Ready(list) => list.iter().find(|o| o.id.as_deref() == Some(id)).cloned(),
        _ => None,
    }
}

/// Keep an eye on a live preview: the mod screen can also be closed by the Customise key mapping,
/// which runs no callback of this view, and a preview that outlived the wardrobe would dress the
/// player in an outfit they never equipped. One sleeping worker per preview (200 ms, exits as soon
/// as the preview is gone) is the only hook this file has; `ui/hooks.rs::screen_closing` calling
/// [`clear_preview`] would make it unnecessary.
fn watch_preview() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("cosmetica-preview-guard".to_owned())
        .spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let open = {
                    let u = ui();
                    u.screen == Some(Screen::Wardrobe)
                };
                if open {
                    continue;
                }
                let previewed = {
                    let st = store();
                    st.preview.is_some()
                };
                if previewed {
                    store().set_preview(None);
                    if let Some(mut s) = try_state() {
                        s.preview = None;
                    }
                }
                break;
            }
            WATCHING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        WATCHING.store(false, Ordering::Release);
    }
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_and_minimum_length() {
        assert_eq!(strip_name("  my outfit \u{a0}"), "my outfit");
        assert_eq!(strip_name("\u{2003}abc\u{2003}"), "abc");
        // Java strips before measuring, so the padded name is only two characters.
        assert!(!name_ok(&strip_name("  ab  ")));
        assert!(name_ok(&strip_name("  abc  ")));
    }

    #[test]
    fn limit_rule_matches_java() {
        assert!(!at_limit(0, None));
        assert!(!at_limit(9, Some(-1)));
        assert!(!at_limit(2, Some(3)));
        assert!(at_limit(3, Some(3)));
        assert!(at_limit(4, Some(3)));
    }

    #[test]
    fn count_label_uses_the_outfit_count_string_once_the_limit_is_known() {
        assert_eq!(
            count_label(2, Some(8)),
            CountLabel::Slots { used: 2, limit: 8 }
        );
        assert_eq!(count_text(2, Some(8)), "Used 2/8 slots");
        assert_eq!(count_label(2, None), CountLabel::Used(2));
        assert_eq!(count_text(2, None), "Used 2 outfits");
    }

    #[test]
    fn thumbnail_crop_is_the_middle_four_sixths() {
        let region = center_region([276, 276], [276, 276]);
        assert_eq!(region.uv, [46.0, 0.0]);
        assert_eq!(region.src, [184, 276]);
        assert_eq!(region.tex, [276, 276]);
    }

    #[test]
    fn grid_columns_and_tiles_do_not_overlap() {
        let grid = [8.0, 40.0, 304.0, 120.0];
        assert_eq!(columns(304.0), 6);
        assert_eq!(columns(10.0), 1);
        let first = tile_rect(grid, 0, 0.0);
        let second = tile_rect(grid, 1, 0.0);
        let sixth = tile_rect(grid, 5, 0.0);
        let seventh = tile_rect(grid, 6, 0.0);
        assert_eq!(first, [8.0, 40.0, TILE_W, TILE_H]);
        assert_eq!(second[0], first[0] + TILE_W + GAP);
        assert_eq!(sixth[0], first[0] + 5.0 * (TILE_W + GAP));
        assert!(seventh[1] > first[1]);
        assert_eq!(seventh[0], first[0]);
    }

    #[test]
    fn grid_scrolls_only_when_it_overflows() {
        let grid = [8.0, 40.0, 304.0, 120.0];
        // Six columns, so two outfits need one row, which fits.
        assert_eq!(max_scroll(grid, 2), 0.0);
        // Four rows of outfits need 4 * 69 + 3 * 2 = 282 pixels, 162 more than the grid.
        assert_eq!(max_scroll(grid, 24), 162.0);
        assert_eq!(clamp_scroll(grid, 24, 500.0), 162.0);
        assert_eq!(clamp_scroll(grid, 24, -4.0), 0.0);
    }

    #[test]
    fn index_at_matches_the_tile_under_the_pointer() {
        let grid = [8.0, 40.0, 304.0, 120.0];
        assert_eq!(index_at(grid, 24, 0.0, [10.0, 42.0]), Some(0));
        assert_eq!(index_at(grid, 24, 0.0, [8.0 + 48.0, 42.0]), Some(1));
        assert_eq!(index_at(grid, 24, 0.0, [8.0 + 240.0, 42.0]), Some(5));
        // The sixth column is the last one: the grid is 304 wide, so 300 is past it.
        assert_eq!(index_at(grid, 24, 0.0, [8.0 + 300.0, 42.0]), None);
        // Outside the grid, in the gap between cells, or past the last outfit.
        assert_eq!(index_at(grid, 24, 0.0, [4.0, 42.0]), None);
        assert_eq!(index_at(grid, 24, 0.0, [8.0 + TILE_W + 1.0, 42.0]), None);
        assert_eq!(index_at(grid, 2, 0.0, [10.0, 40.0 + TILE_H + GAP]), None);
        // Scrolled by one row, the same point is the cell below.
        assert_eq!(index_at(grid, 24, 71.0, [10.0, 42.0]), Some(6));
    }

    #[test]
    fn list_buttons_sit_inside_the_screen_and_below_the_grid() {
        let rect = [0.0, 0.0, 320.0, 240.0];
        let layout = list_layout(rect);
        for button in [
            layout.rename,
            layout.unequip,
            layout.new,
            layout.done,
        ] {
            assert!(button[0] >= 0.0 && button[0] + button[2] <= 320.0);
            assert!(button[1] >= 0.0 && button[1] + button[3] <= 240.0);
            assert!(button[1] > layout.grid[1] + layout.grid[3]);
        }
        assert!(layout.grid[3] > 0.0);
        // The bottom 14 pixels stay free for the status line.
        assert!(layout.done[1] + layout.done[3] <= 240.0 - 14.0);
        // The three small buttons share a row without overlapping.
        assert!(layout.rename[0] + layout.rename[2] <= layout.unequip[0]);
    }

    #[test]
    fn replace_grid_leads_with_the_new_outfit_tile_below_the_limit() {
        assert!(replace_has_new(2, Some(8)));
        assert!(!replace_has_new(8, Some(8)));
        // Before the limit is known Java keeps the tile (limit -1).
        assert!(replace_has_new(8, None));
        assert_eq!(replace_slot_at(0, true), Some(None));
        assert_eq!(replace_slot_at(1, true), Some(Some(0)));
        assert_eq!(replace_slot_at(0, false), Some(Some(0)));
    }

    #[test]
    fn fitted_names_stay_short() {
        assert_eq!(fit("Hat", 6), "Hat");
        assert_eq!(fit("Kiekai Fenrir ears", 6), "Kieka…");
    }

    #[test]
    fn layout_holds_at_common_screen_sizes() {
        for [w, h] in [
            [320.0, 240.0],
            [427.0, 240.0],
            [640.0, 360.0],
            [960.0, 540.0],
        ] {
            let rect = [0.0, 0.0, w, h];
            let list = list_layout(rect);
            assert!(list.grid[2] >= TILE_W, "grid width at {w}x{h}");
            assert!(list.grid[3] > 0.0, "grid height at {w}x{h}");
            assert!(list.rename[1] >= list.grid[1] + list.grid[3]);
            assert!(list.new[1] + list.new[3] <= list.done[1]);
            assert!(list.done[1] + list.done[3] <= h - 14.0);
            assert!(list.rename[0] >= 0.0);
            assert!(list.unequip[0] + list.unequip[2] <= w);

            let replace = replace_layout(rect);
            assert!(replace.grid[2] >= TILE_W);
            assert!(replace.preview[2] > 0.0);
            assert!(replace.grid[1] + replace.grid[3] <= replace.confirm[1]);
            assert!(replace.confirm[1] + replace.confirm[3] <= h - 14.0);

            let form = form_layout(rect, true);
            assert!(form.field[0] >= 0.0 && form.field[0] + form.field[2] <= w);
            assert!(form.submit[1] > form.field[1]);
            assert!(form.submit[1] + form.submit[3] <= h);
        }
    }

    #[test]
    fn the_replace_preview_box_is_the_drag_surface() {
        for rect in [[0.0, 0.0, 480.0, 270.0], [0.0, 0.0, 1280.0, 720.0]] {
            let layout = replace_layout(rect);
            let corners = preview_rect(rect);
            assert!(corners[2] > corners[0] && corners[3] > corners[1], "non-empty at {rect:?}");
            // Inside the drawn preview column, clear of the outfit grid on its right.
            assert!(corners[0] >= layout.preview[0] && corners[1] >= layout.preview[1]);
            assert!(corners[2] <= layout.grid[0]);
            assert!(corners[3] <= layout.preview[1] + layout.preview[3]);
            // A press in its middle turns the player; one on the grid does not.
            let middle = [(corners[0] + corners[2]) / 2.0, (corners[1] + corners[3]) / 2.0];
            let mut rot = PreviewRotation::new(0.0);
            assert!(rot.press(corners, middle, 0));
            let mut off = PreviewRotation::new(0.0);
            assert!(!off.press(corners, [layout.grid[0] + 2.0, middle[1]], 0));
        }
    }

    #[test]
    fn cross_sits_in_the_tile_corner() {
        let tile = [10.0, 20.0, TILE_W, TILE_H];
        let cross = cross_rect(tile);
        assert!(inside(tile, [cross[0] + 1.0, cross[1] + 1.0]));
        assert!(cross[0] + cross[2] <= tile[0] + tile[2]);
        assert_eq!(cross[2], CROSS);
        // The cross covers much less than the tile, so the body stays clickable.
        assert!(cross[2] * cross[3] < TILE_W * TILE_H / 2.0);
    }
}
