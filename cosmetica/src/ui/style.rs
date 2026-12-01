//! Name tag styling — Java `gui/StyleNametagScreen.java` with its `gui/widget/LoreSelector.java`
//! and `gui/widget/IconSelector.java` — drawn on the mod screen.
//!
//! Layout follows `StyleNametagScreen.buildScreen` and its stylesheets: the lore picker on the left
//! (`flex-1`, margins 10), the live tag preview in the middle (Java's `preview-player` column, 50
//! wide, `z-index: -10`), the icon grid on the right (`flex-1`), and Java's `MenuEndSelection` row
//! along the bottom (Done and the web-panel shortcut, plus the lore/icon actions here).
//!
//! Behaviour ported from the Java sources:
//!
//! * a lore line is a title, a pronoun list or a connection, told apart by its service exactly as
//!   `util/Lore.java:84-87` does, and shown with the same `§` colour code (`Lore.formatted`);
//! * pronouns are appended to the current list with `+`, up to four slash-separated entries
//!   (`LoreSelector.SelectablePronoun`);
//! * the colour picker is Java's `IconButton` + `DropdownMenu` over the colours `GET /lore`
//!   unlocked, offered only when there is a choice;
//! * the preview is the wearer's own tag as the in-world renderer draws it (`src/nametag.rs`): the
//!   lore at 75 % above the name, the icon left of the name, both on vanilla's dark backdrop;
//! * a locked icon is dimmed, refuses the press and explains itself in a tooltip, as
//!   `IconSelector.SelectableIcon` does, and a "No Icon" cell stands for Java's
//!   `label.icons.noIcon` header state.
//!
//! Java applies its dirty flags when the screen is left (`StyleNametagScreen.unmount`): Done applies
//! the same pending lore and icon, then goes back to [`Screen::Home`]. Save Lore / Remove Lore /
//! Equip Icon apply one half at once, and a failure keeps the pending state so nothing is lost
//! (Java restores `SELECTED_LORE.old` on failure).
//!
//! Signed out, the lore and icon endpoints need the account: the view then shows the tag the store
//! cached for the local player and a Sign in button, and every picker says so instead of acting.

use super::account;
use super::hooks;
use super::preview3d;
use super::rotate::PreviewRotation;
use super::tex::{self, Image};
use super::{Load, Outcome, Screen, describe_error, run_job, ui};
use crate::api::{CosmeticaUser, Icon, Lore, LoreOptions, UpdateLoreDto};
use crate::cosmetics::{ImageCosmetic, LoreLine, PlayerCosmetics};
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// `screens.cosmetica.name_tag`.
const TITLE: &str = "Stylize Name Tag";
/// The lore's service id for pronouns (`util/Lore.PRONOUN_SERVICE`).
const PRONOUN_SERVICE: &str = "pronoun";
/// Lore is drawn at 75 % of the name's size (`NametagRenderer.java:168-201`, `nametag.rs`).
const LORE_SCALE: f32 = 0.75;
/// Java disables `+` once the pronoun list holds four entries (three slashes).
const MAX_PRONOUN_SLASHES: usize = 3;
/// A lore row, an icon cell and the gap between cells (`SelectableIcon` is 30x30, gap 2).
const ROW: f32 = 13.0;
const CELL: f32 = 30.0;
const GAP: f32 = 2.0;
const HEADER: f32 = 16.0;
const PAGE_BTN: f32 = 16.0;
const SWATCH_H: f32 = 13.0;
const COLOUR_BTN_W: f32 = 54.0;
/// The mounted button row's height (vanilla's 20).
const BUTTON_H: f32 = 20.0;
/// Column padding (`Margins(30, 10, 12, 10)` in both selectors).
const PAD: f32 = 12.0;
/// Java's `openWebPanel("discord-connect")` address (`LoreSelector.openConnectDiscord`).
const CONNECT_URL: &str = "https://cosmetica.cc/discord-connect";

// ------------------------------------------------------------------ small layout types

/// A draggable grid of icons: columns and rows from its area, cells `CELL` square.
#[derive(Clone, Copy, Debug)]
struct Grid {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    cols: usize,
    rows: usize,
}

impl Grid {
    fn new(area: [f32; 4]) -> Grid {
        let cols = (((area[2] + GAP) / (CELL + GAP)).floor() as usize).max(1);
        let rows = (((area[3] + GAP) / (CELL + GAP)).floor() as usize).max(1);
        Grid { x: area[0], y: area[1], w: area[2], h: area[3], cols, rows }
    }

    /// Cells that fit at once.
    fn capacity(&self) -> usize {
        self.cols * self.rows
    }

    /// The last row index the grid may be scrolled to for `total` cells.
    fn max_scroll(&self, total: usize) -> usize {
        total.div_ceil(self.cols).saturating_sub(self.rows)
    }

    /// The rectangle of the `visible`th cell of the scrolled grid.
    fn rect_of(&self, visible: usize) -> [f32; 4] {
        let row = visible / self.cols;
        let col = visible % self.cols;
        [
            self.x + col as f32 * (CELL + GAP),
            self.y + row as f32 * (CELL + GAP),
            CELL,
            CELL,
        ]
    }

    /// The absolute cell index under `point`, counted from the first cell of the list.
    fn slot_at(&self, point: [f32; 2], scroll: usize) -> Option<usize> {
        if point[0] < self.x || point[1] < self.y || point[0] >= self.x + self.w || point[1] >= self.y + self.h {
            return None;
        }
        let col = ((point[0] - self.x) / (CELL + GAP)).floor() as usize;
        let row = ((point[1] - self.y) / (CELL + GAP)).floor() as usize;
        if col >= self.cols || row >= self.rows {
            return None;
        }
        // The gap between cells belongs to neither of them.
        if point[0] - (self.x + col as f32 * (CELL + GAP)) > CELL
            || point[1] - (self.y + row as f32 * (CELL + GAP)) > CELL
        {
            return None;
        }
        Some((scroll + row) * self.cols + col)
    }
}

/// Which of the three lore lists is up (Java's `lorePage` state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LorePage {
    Titles,
    Pronouns,
    Connections,
}

impl LorePage {
    fn index(self) -> usize {
        match self {
            Self::Titles => 0,
            Self::Pronouns => 1,
            Self::Connections => 2,
        }
    }

    fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Pronouns,
            2 => Self::Connections,
            _ => Self::Titles,
        }
    }

    /// `button.lore.titles` / `button.lore.pronouns` / `button.lore.connections`.
    fn label(self) -> &'static str {
        match self {
            Self::Titles => "Titles",
            Self::Pronouns => "Pronouns",
            Self::Connections => "Connections",
        }
    }
}

/// One lore line as the view edits it (Java `util/Lore.java`): the value the API stores, the text
/// the tag shows, its colour, and the service that decides the kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Selection {
    /// `Lore.value` — sent as `content`; empty means "no lore".
    content: String,
    /// `Lore.displayText` — the tag's text.
    display: String,
    /// `Lore.service` — empty for a title, `pronoun` for pronouns, else the connection's service id.
    service: String,
    /// `Lore.colour` — one of the colours `GET /lore` unlocked.
    colour: String,
}

impl Selection {
    /// A "no lore" line (Java `Lore.none`, which always uses white).
    fn none() -> Self {
        Self {
            content: String::new(),
            display: String::new(),
            service: String::new(),
            colour: "white".to_owned(),
        }
    }

    /// The API's lore kind (Java `Lore.getType`): the service decides it.
    fn api_type(&self) -> &'static str {
        if self.service.is_empty() {
            "title"
        } else if self.service == PRONOUN_SERVICE {
            "pronouns"
        } else {
            "connection"
        }
    }

    /// The tag's text with its `§` colour code (Java `Lore.formatted`).
    fn formatted(&self) -> String {
        if self.content.is_empty() {
            return String::new();
        }
        format!("\u{a7}{}{}", colour_code(&self.colour), self.display)
    }

    /// From the API's lore object (`GET /users` → `lore`).
    fn from_lore(lore: &Lore) -> Self {
        let formatted = lore.formatted.as_deref().unwrap_or_default().replace('&', "\u{a7}");
        let display = strip_codes(&formatted);
        let content = lore.content.clone().unwrap_or_default();
        Self {
            display: if display.is_empty() { content.clone() } else { display },
            content,
            service: lore.service.clone().unwrap_or_default(),
            colour: lore.color.clone().unwrap_or_else(|| "white".to_owned()),
        }
    }
}

/// The account's lore as the view sees it (`None` while signed out or still loading).
fn selection_from_user(user: Option<&CosmeticaUser>) -> Option<Selection> {
    let user = user?;
    Some(match &user.lore {
        Some(lore) => Selection::from_lore(lore),
        None => Selection::none(),
    })
}

/// A colour id case- and separator-insensitively (`DARK_BLUE`, `dark-blue`, `darkBlue`).
fn normalise(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// The `§` code of one of the 16 Minecraft colours (Java `Lore.formatted`).
fn colour_code(name: &str) -> char {
    match normalise(name).as_str() {
        "black" => '0',
        "darkblue" => '1',
        "darkgreen" => '2',
        "darkaqua" => '3',
        "darkred" => '4',
        "darkpurple" => '5',
        "gold" => '6',
        "gray" | "grey" => '7',
        "darkgray" | "darkgrey" => '8',
        "blue" => '9',
        "green" => 'a',
        "aqua" => 'b',
        "red" => 'c',
        "lightpurple" => 'd',
        "yellow" => 'e',
        _ => 'f',
    }
}

/// The vanilla chat colour of the same id, opaque.
fn colour_argb(name: &str) -> u32 {
    0xFF_00_00_00
        | match colour_code(name) {
            '0' => 0x00_00_00,
            '1' => 0x00_00_AA,
            '2' => 0x00_AA_00,
            '3' => 0x00_AA_AA,
            '4' => 0xAA_00_00,
            '5' => 0xAA_00_AA,
            '6' => 0xFF_AA_00,
            '7' => 0xAA_AA_AA,
            '8' => 0x55_55_55,
            '9' => 0x55_55_FF,
            'a' => 0x55_FF_55,
            'b' => 0x55_FF_FF,
            'c' => 0xFF_55_55,
            'd' => 0xFF_55_FF,
            'e' => 0xFF_FF_55,
            _ => 0xFF_FF_FF,
        }
}

/// Drop `§`-formatting pairs, as Java reads `Lore.displayText` back out of a formatted line.
fn strip_codes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{a7}' {
            let _ = chars.next();
        } else {
            out.push(c);
        }
    }
    out
}

/// The colour of a `§`-coded lore line, if it starts with one.
fn lore_colour(text: &str) -> Option<u32> {
    let mut chars = text.chars();
    if chars.next()? != '\u{a7}' {
        return None;
    }
    let name = match chars.next()? {
        '0' => "black",
        '1' => "dark_blue",
        '2' => "dark_green",
        '3' => "dark_aqua",
        '4' => "dark_red",
        '5' => "dark_purple",
        '6' => "gold",
        '7' => "gray",
        '8' => "dark_gray",
        '9' => "blue",
        'a' => "green",
        'b' => "aqua",
        'c' => "red",
        'd' => "light_purple",
        'e' => "yellow",
        _ => "white",
    };
    Some(colour_argb(name))
}

/// Slash-separated pronouns already in `value`.
fn pronoun_slashes(value: &str) -> usize {
    value.chars().filter(|c| *c == '/').count()
}

/// Java `SelectablePronoun.createLore`: append `add` to the pronoun list, cutting any tail beyond
/// the fourth entry (three slashes).
fn join_pronouns(current: &str, is_pronouns: bool, add: &str) -> String {
    if !is_pronouns {
        return add.to_owned();
    }
    let mut kept = String::new();
    let mut slashes = 0;
    for c in current.chars() {
        if c == '/' {
            slashes += 1;
            if slashes > MAX_PRONOUN_SLASHES {
                break;
            }
        }
        kept.push(c);
    }
    if kept.is_empty() {
        add.to_owned()
    } else {
        format!("{kept}/{add}")
    }
}

// ------------------------------------------------------------------ screen geometry

/// One column of the screen.
#[derive(Clone, Copy, Debug)]
struct Layout {
    /// The lore picker (`flex-1`).
    lore: [f32; 4],
    /// The preview player (Java's 50-wide `preview-player`).
    preview: [f32; 4],
    /// The icon grid column (`flex-1`).
    icon: [f32; 4],
}

fn layout(rect: [f32; 4]) -> Layout {
    let [x, y, w, h] = rect;
    let top = y + 24.0;
    // Leave the mounted button row (`MenuEndSelection`) its space at the bottom.
    let content = (h - 24.0 - 34.0).max(80.0);
    let side = ((w - 2.0 * PAD) * 0.33).max(120.0);
    let centre = (w - 2.0 * PAD - 2.0 * side - 16.0).max(60.0);
    Layout {
        lore: [x + PAD, top, side, content],
        preview: [x + PAD + side + 8.0, top, centre, content],
        icon: [x + w - PAD - side, top, side, content],
    }
}

fn contains(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0] && point[1] >= rect[1] && point[0] < rect[0] + rect[2] && point[1] < rect[1] + rect[3]
}

/// The preview player's box as `GuiEntityView` takes it (corners `x0, y0, x1, y1`): Java's
/// `preview-player` column, inset for the tag above and the caption below. The rotation's press
/// test uses the same rectangle.
fn preview_rect(rect: [f32; 4]) -> [f32; 4] {
    let column = layout(rect).preview;
    let width = column[2].min(120.0);
    let x = column[0] + (column[2] - width) / 2.0;
    let y = column[1] + 44.0;
    let h = (column[3] - 58.0).max(40.0);
    [x, y, x + width, y + h]
}

/// The lore column's header row: the current line, the colour button and the remove button.
fn lore_header(col: [f32; 4]) -> [f32; 4] {
    [col[0] + 2.0, col[1] + 2.0, col[2] - 4.0, HEADER]
}

fn remove_button(col: [f32; 4]) -> [f32; 4] {
    [col[0] + col[2] - 18.0, col[1] + 2.0, 16.0, HEADER - 2.0]
}

fn colour_button(col: [f32; 4]) -> [f32; 4] {
    [col[0] + col[2] - 18.0 - COLOUR_BTN_W - 2.0, col[1] + 2.0, COLOUR_BTN_W, HEADER - 2.0]
}

/// The swatches of Java's colour `DropdownMenu`: two rows of eight under the header.
fn swatch_rects(col: [f32; 4], count: usize) -> Vec<[f32; 4]> {
    let per_row = 8usize;
    let width = ((col[2] - 4.0 - (per_row as f32 - 1.0) * 2.0) / per_row as f32).max(6.0);
    (0..count)
        .map(|index| {
            let row = index / per_row;
            let column = index % per_row;
            [
                col[0] + 2.0 + column as f32 * (width + 2.0),
                col[1] + 2.0 + HEADER + row as f32 * (SWATCH_H + 1.0),
                width,
                SWATCH_H,
            ]
        })
        .collect()
}

fn lore_list(col: [f32; 4], palette_open: bool) -> [f32; 4] {
    let top = col[1] + 2.0 + HEADER + if palette_open { 2.0 * (SWATCH_H + 1.0) + 2.0 } else { 2.0 };
    let bottom = col[1] + col[3] - PAGE_BTN - 4.0;
    [col[0] + 2.0, top, col[2] - 4.0, (bottom - top).max(0.0)]
}

fn list_rows(area: [f32; 4]) -> usize {
    ((area[3] / ROW).floor() as usize).max(1)
}

fn page_buttons(col: [f32; 4]) -> [[f32; 4]; 3] {
    let y = col[1] + col[3] - PAGE_BTN;
    let w = (col[2] - 4.0) / 3.0;
    [0, 1, 2].map(|i| [col[0] + 2.0 + i as f32 * w, y, w - 2.0, PAGE_BTN])
}

/// The `+` of a pronoun row (`SelectablePronoun` puts it right of the label).
fn plus_button(row: [f32; 4]) -> [f32; 4] {
    [row[0] + row[2] - 18.0, row[1], 16.0, ROW - 2.0]
}

/// Java's "Connect Discord" button under the empty Connections list
/// (`LoreSelector`'s `button.lore.connectDiscord`).
fn connect_button(area: [f32; 4]) -> [f32; 4] {
    let width = (area[2] - 4.0).min(120.0);
    [area[0] + 2.0, area[1] + ROW + 4.0, width, BUTTON_H]
}

fn icon_header(col: [f32; 4]) -> [f32; 4] {
    [col[0] + 2.0, col[1] + 2.0, col[2] - 4.0, HEADER]
}

/// The grid's area under the icon header.
fn icon_grid(col: [f32; 4]) -> [f32; 4] {
    let top = col[1] + 2.0 + HEADER + 2.0;
    [col[0] + 2.0, top, col[2] - 4.0, (col[1] + col[3] - top).max(0.0)]
}

/// Step a scroll offset by `step`, kept within `0..=max`.
fn advance(current: usize, step: i32, max: usize) -> usize {
    (current as i32 + step).clamp(0, max as i32) as usize
}

// ------------------------------------------------------------------ view state

/// One connection of the account (`GET /users` → `connections`), as `SelectableConnection` shows it.
#[derive(Clone, Debug)]
struct ConnectionRow {
    /// The service id — the lore value Java stores (`SelectableConnection` uses it as the value).
    service: String,
    username: String,
    icon: Option<String>,
}

/// One visible icon cell: the "No Icon" cell first, then the list's icons in order.
#[derive(Clone, Debug)]
struct IconCell {
    url: Option<String>,
    /// The icon's animation frames, stacked vertically in its texture.
    frames: u32,
    unlocked: bool,
    selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeedState {
    NotAsked,
    Loading,
    Ready,
    Failed,
}

fn feed_state<T>(load: &Load<T>) -> FeedState {
    match load {
        Load::NotAsked => FeedState::NotAsked,
        Load::Loading => FeedState::Loading,
        Load::Ready(_) => FeedState::Ready,
        Load::Failed(_) => FeedState::Failed,
    }
}

/// Everything one frame draws, copied out of the view's state so no lock is held while drawing.
struct Frame {
    page: LorePage,
    selection: Option<Selection>,
    dirty: bool,
    palette_open: bool,
    colours: Vec<String>,
    titles: Vec<String>,
    pronouns: Vec<String>,
    connections: Vec<ConnectionRow>,
    list_scroll: usize,
    grid_scroll: usize,
    cells: Vec<IconCell>,
    equipped_icon: Option<Icon>,
    pending_icon: Option<Icon>,
    options_state: FeedState,
    icons_state: FeedState,
    option_error: Option<String>,
}

/// The icon URL the grid and the preview blit (`ImageCosmetic.fromIcon` reads the same field).
fn icon_url(icon: &Icon) -> Option<String> {
    icon.texture.clone().or_else(|| icon.thumbnail.clone())
}

/// The view's own state; the statics live here, as the module contract asks.
struct State {
    options: Load<LoreOptions>,
    icons: Load<Vec<Icon>>,
    page: LorePage,
    /// Unsaved lore change (Java's `SELECTED_LORE` against the account's own line).
    pending: Option<Selection>,
    /// The account's line as last read, to tell a pending change from the saved one.
    saved: Option<Selection>,
    /// Unsaved icon choice (Java's `SELECTED_ICON`).
    pending_icon: Option<Icon>,
    /// The account's icon id as last read.
    saved_icon: Option<String>,
    /// Java `colourSelectorOpen`.
    palette_open: bool,
    list_scroll: usize,
    grid_scroll: usize,
    /// The preview player's turn (Java's `RotatableGUIPlayer`): drag to see the back.
    rot: PreviewRotation,
}

impl State {
    fn new() -> Self {
        Self {
            options: Load::NotAsked,
            icons: Load::NotAsked,
            page: LorePage::Titles,
            pending: None,
            saved: None,
            pending_icon: None,
            saved_icon: None,
            palette_open: false,
            list_scroll: 0,
            grid_scroll: 0,
            rot: PreviewRotation::new(0.0),
        }
    }

    /// The line the tag shows: the pending edit, else the account's own.
    fn selection(&self) -> Option<Selection> {
        self.pending.clone().or_else(|| self.saved.clone())
    }

    /// A pending edit the account does not have.
    fn dirty(&self) -> bool {
        match (&self.pending, &self.saved) {
            (Some(pending), Some(saved)) => pending != saved,
            (Some(_), None) => true,
            _ => false,
        }
    }

    /// A pending icon the account does not wear.
    fn icon_dirty(&self) -> bool {
        match &self.pending_icon {
            Some(icon) => icon.id != self.saved_icon,
            None => false,
        }
    }
}

fn state_cell() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::new()))
}

fn state() -> MutexGuard<'static, State> {
    match state_cell().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Non-blocking access for draw callbacks: skip a frame rather than stall the renderer.
fn try_state() -> Option<MutexGuard<'static, State>> {
    match state_cell().try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The connections the Connections page lists (`Cosmetica.OWN_CONNECTIONS`).
fn connections(user: Option<&CosmeticaUser>) -> Vec<ConnectionRow> {
    let Some(user) = user else { return Vec::new() };
    user.connections
        .iter()
        .filter_map(|connection| {
            let service = connection.service_id.clone()?;
            Some(ConnectionRow {
                username: connection.username.clone().unwrap_or_else(|| service.clone()),
                icon: connection.icon_url.clone(),
                service,
            })
        })
        .collect()
}

/// Copy what this frame draws out of the state (the lock is released before anything is drawn).
fn frame(rect: [f32; 4], user: Option<&CosmeticaUser>) -> Option<Frame> {
    let layout = layout(rect);
    let state = try_state()?;
    let (titles, pronouns, colours, options_state, option_error) = match &state.options {
        Load::Ready(options) => (
            options.titles.clone(),
            options.pronouns.clone(),
            options.colors.clone(),
            FeedState::Ready,
            None,
        ),
        other => (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            feed_state(other),
            other.error().map(str::to_owned),
        ),
    };
    let equipped_icon = user.and_then(|u| u.icon.clone());
    let selected_id = state
        .pending_icon
        .as_ref()
        .and_then(|icon| icon.id.clone())
        .or_else(|| equipped_icon.as_ref().and_then(|icon| icon.id.clone()));
    let grid = Grid::new(icon_grid(layout.icon));
    let icon_total = match &state.icons {
        Load::Ready(icons) => icons.len() + 1,
        _ => 1,
    };
    let grid_scroll = state.grid_scroll.min(grid.max_scroll(icon_total));
    let (cells, icons_state) = match &state.icons {
        Load::Ready(icons) => {
            let first = grid_scroll * grid.cols;
            let mut cells = Vec::with_capacity(grid.capacity());
            for slot in first..(first + grid.capacity()).min(icons.len() + 1) {
                if slot == 0 {
                    cells.push(IconCell { url: None, frames: 1, unlocked: true, selected: selected_id.is_none() });
                } else if let Some(icon) = icons.get(slot - 1) {
                    cells.push(IconCell {
                        url: icon_url(icon),
                        frames: (icon.frames.max(1.0)) as u32,
                        unlocked: icon.unlocked,
                        selected: icon.id.is_some() && icon.id == selected_id,
                    });
                }
            }
            (cells, FeedState::Ready)
        }
        other => (
            vec![IconCell { url: None, frames: 1, unlocked: true, selected: selected_id.is_none() }],
            feed_state(other),
        ),
    };
    Some(Frame {
        page: state.page,
        selection: state.selection(),
        dirty: state.dirty(),
        palette_open: state.palette_open,
        colours,
        titles,
        pronouns,
        connections: connections(user),
        list_scroll: state.list_scroll,
        grid_scroll,
        cells,
        equipped_icon,
        pending_icon: state.pending_icon.clone(),
        options_state,
        icons_state,
        option_error,
    })
}

fn item_count(frame: &Frame) -> usize {
    match frame.page {
        LorePage::Titles => frame.titles.len(),
        LorePage::Pronouns => frame.pronouns.len(),
        LorePage::Connections => frame.connections.len(),
    }
}

// ------------------------------------------------------------------ preview ownership

/// The store preview this view installed, if any (its `Arc` address, see [`install_preview`]).
static PREVIEW_PTR: AtomicUsize = AtomicUsize::new(0);
/// Whether the watchdog that clears the preview once the view closes is up.
static WATCHDOG: AtomicBool = AtomicBool::new(false);
/// Bumped whenever the view opens, so a watchdog left over from an earlier visit does not clear
/// the preview a later one installed.
static VIEW_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Mirror the pending icon and lore onto the local player's in-world look.
///
/// Java's preview player renders the selected `SELECTED_LORE` / `SELECTED_ICON` through the real
/// name tag renderer; the store's preview plays that role here. It is only installed while there
/// is an unsaved change, so an untouched view never touches the store.
fn sync_preview() {
    let (dirty, selection, pending) = {
        let state = state();
        (
            state.dirty() || state.icon_dirty(),
            state.selection(),
            state.pending_icon.clone(),
        )
    };
    if !dirty {
        // Nothing pending: let the local player draw their own look again.
        clear_preview();
        return;
    }
    let base = {
        let store = store();
        match store.local_uuid.and_then(|uuid| store.cosmetics(uuid)) {
            Some(cosmetics) => cosmetics,
            None => return,
        }
    };
    let mut cosmetics = (*base).clone();
    if let Some(selection) = &selection {
        cosmetics.lore = if selection.content.is_empty() {
            None
        } else {
            Some(LoreLine { text: selection.formatted(), icon_url: None })
        };
    }
    if let Some(icon) = pending.as_ref().and_then(ImageCosmetic::from_icon) {
        cosmetics.icon = Some(icon);
    }
    let differs = { let store = store(); store.preview.as_deref() != Some(&cosmetics) };
    if differs {
        install_preview(cosmetics);
    }
}

/// Install `cosmetics` as the local player's preview and remember the `Arc` so only this view's
/// own preview is ever cleared.
fn install_preview(cosmetics: PlayerCosmetics) {
    store().set_preview(Some(cosmetics));
    let pointer = {
        let store = store();
        store.preview.as_ref().map_or(0, |preview| std::sync::Arc::as_ptr(preview) as usize)
    };
    PREVIEW_PTR.store(pointer, Ordering::SeqCst);
}

/// Clear the preview when it is still the one this view installed (another view may have replaced
/// it, and must keep its own).
fn clear_preview() {
    let ours = PREVIEW_PTR.swap(0, Ordering::SeqCst);
    if ours == 0 {
        return;
    }
    let current = {
        let store = store();
        store.preview.as_ref().map_or(0, |preview| std::sync::Arc::as_ptr(preview) as usize)
    };
    if current == ours {
        store().set_preview(None);
    }
}

/// This view has no "closed" hook of its own (Escape goes straight to
/// `ui::hooks::screen_closing`), so one small worker watches whether the view is still up. When it
/// is not, the worker asks the client thread to apply the pending changes (Java's
/// `StyleNametagScreen.unmount` does the same however the screen is left) and to drop this view's
/// preview, through [`Outcome::Apply`].
fn ensure_watchdog() {
    if WATCHDOG.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("cosmetica-style-preview".to_owned())
        .spawn(|| {
            while ui().screen == Some(Screen::StyleNametag) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // The visit that just ended: a newer one bumps `VIEW_EPOCH`, and keeps its own
            // pending changes and preview.
            let epoch = VIEW_EPOCH.load(Ordering::SeqCst);
            ui().results.push(Outcome::Apply(Box::new(move |_host| {
                if VIEW_EPOCH.load(Ordering::SeqCst) == epoch {
                    apply_pending();
                    clear_preview();
                }
                WATCHDOG.store(false, Ordering::SeqCst);
            })));
        });
    if spawned.is_err() {
        WATCHDOG.store(false, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------ view contract

/// `on_open`: start over from the account's own line and refresh Java's two picker lists.
pub fn on_open(_host: &mut dyn ClientHost) {
    // A new visit: the previous one's watchdog must not clear what this one previews.
    VIEW_EPOCH.fetch_add(1, Ordering::SeqCst);
    clear_preview();
    let user = account::me();
    {
        let mut state = state();
        state.page = LorePage::Titles;
        state.palette_open = false;
        state.list_scroll = 0;
        state.grid_scroll = 0;
        // Java builds a fresh `RotatableGUIPlayer` per screen, facing the viewer.
        state.rot.reset();
        state.pending = None;
        state.pending_icon = None;
        state.saved = selection_from_user(user.as_ref());
        state.saved_icon = user.as_ref().and_then(|u| u.icon.as_ref()).and_then(|icon| icon.id.clone());
        state.options = Load::NotAsked;
        state.icons = Load::NotAsked;
    }
    account::refresh(false);
    if account::signed_in() {
        // Java refreshes both lists in the constructor (`StyleNametagScreen.java:65-77`).
        request_options();
        request_icons();
    }
    // Apply-on-leave and the preview outlive this callback: watch for the view closing.
    ensure_watchdog();
}

/// `screen_init_post`: Done, the website shortcut and the lore/icon actions.
pub fn init_widgets(_host: &dyn ClientHost, screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let [x, y, w, h] = screen.rect;
    let layout = layout(screen.rect);
    let bottom = y + h - 26.0;

    widgets.add_button(Button::new(
        [x + w / 2.0 - 60.0, bottom, 120.0, BUTTON_H],
        Text::translate("gui.done", vec![]),
        |_state, host| {
            // Java `StyleNametagScreen.unmount`: apply what is pending, then leave.
            apply_pending();
            clear_preview();
            super::open(host, Screen::Home);
        },
    ));
    // Java's `MenuEndSelection` web-panel button. The host cannot open a browser, so the address
    // goes to the clipboard instead.
    widgets.add_button(Button::new(
        [x + w / 2.0 + 64.0, bottom, 108.0, BUTTON_H],
        Text::literal("cosmetica.cc"),
        |_state, host| {
            let copied = host.set_clipboard_text("https://cosmetica.cc/home");
            ui().note(if copied {
                "Copied cosmetica.cc/home — open it in your browser."
            } else {
                "Could not use the clipboard; the site is cosmetica.cc."
            });
        },
    ));

    if account::signed_in() {
        widgets.add_button(Button::new(
            [layout.lore[0], bottom, 96.0, BUTTON_H],
            Text::literal("Save Lore"),
            |_state, _host| save_pending_lore(),
        ));
        widgets.add_button(Button::new(
            [layout.lore[0] + 100.0, bottom, 96.0, BUTTON_H],
            Text::literal("Remove Lore"),
            |_state, _host| remove_lore(),
        ));
        widgets.add_button(Button::new(
            [layout.icon[0] + layout.icon[2] - 96.0, bottom, 96.0, BUTTON_H],
            Text::literal("Equip Icon"),
            |_state, _host| equip_pending_icon(),
        ));
    } else {
        widgets.add_button(Button::new(
            [x + w / 2.0 - 90.0, bottom - 26.0, 180.0, BUTTON_H],
            Text::literal("Sign in to Cosmetica"),
            |_state, host| {
                let line = hooks::request_login(host);
                ui().note(line);
            },
        ));
    }
}

/// `screen_render_pre`: the three columns and the live tag.
pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_10_10_10);
    draw.text(TITLE, [x + w / 2.0 - draw.text_width(TITLE) / 2.0, y + 8.0], 0xFF_FF_FF_FF, true);

    let layout = layout(screen.rect);
    let signed_in = account::signed_in();
    let user = account::me();
    // Store reads happen before the view's own lock: no lock is held while another is taken.
    let (player_name, cached) = {
        let store = store();
        let local = store.local_uuid;
        (
            local.and_then(|uuid| store.players.get(&uuid).map(|player| player.name.clone())),
            local.and_then(|uuid| store.cosmetics(uuid)),
        )
    };

    let frame = frame(screen.rect, user.as_ref());
    match &frame {
        Some(frame) if signed_in => {
            draw_lore_panel(draw, &layout, frame, screen);
            draw_icon_panel(draw, &layout, frame, screen);
        }
        _ if !signed_in => draw_signed_out(draw, &layout),
        // The state lock was busy this frame: keep the panels' frames, skip their contents.
        _ => {
            panel(draw, layout.lore);
            panel(draw, layout.icon);
        }
    }
    let tag = tag_data(frame.as_ref(), cached.as_deref(), user.as_ref(), player_name.as_deref());
    draw_preview(host, draw, &tag, screen);

    if !signed_in {
        let hint = "Sign in to Cosmetica to change your name tag.";
        draw.text(
            hint,
            [x + w / 2.0 - draw.text_width(hint) / 2.0, y + h - 46.0],
            0xFF_FF_AA_55,
            false,
        );
    }
    if let Some((message, _)) = &ui().status {
        draw.text(
            message,
            [x + w / 2.0 - draw.text_width(message) / 2.0, y + h - 60.0],
            0xFF_FF_FF_AA,
            false,
        );
    }
}

/// `screen_mouse_button_pressed_pre`: every control that is not a mounted button is hit-tested
/// here, as Java's `EntryList` and `SelectableIcon` do.
pub fn click(host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    let layout = layout(screen.rect);
    let mouse = screen.mouse;
    // The preview turns when dragged (Java's `RotatableGUIPlayer`), signed in or not: take the
    // press so the columns under it never see it; `screen_mouse_moved_pre` continues the turn.
    if state().rot.press(preview_rect(screen.rect), mouse, button) {
        return true;
    }
    if !account::signed_in() {
        if contains(layout.lore, mouse) || contains(layout.icon, mouse) {
            ui().note("Sign in to Cosmetica to change your name tag.");
            return true;
        }
        return false;
    }
    if contains(layout.lore, mouse) {
        return click_lore(host, &layout, mouse);
    }
    if contains(layout.icon, mouse) {
        return click_icons(&layout, mouse);
    }
    false
}

/// `screen_mouse_moved_pre`: continue the preview's drag (Java `RotatableGUIPlayer.mouseMoved`):
/// while the button is held the yaw follows the pointer's x, 1° per GUI pixel; a hover does nothing.
pub fn rotate_moved(mouse: [f32; 2]) {
    if let Some(mut state) = try_state() {
        state.rot.moved(mouse);
    }
}

/// `screen_mouse_button_released_pre`: the drag ends and the preview keeps the yaw it was left at.
pub fn rotate_release() {
    if let Some(mut state) = try_state() {
        state.rot.release();
    }
}

/// `screen_mouse_scrolled_pre`: the mouse wheel scrolls whichever list it is over.
pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    if delta == 0.0 {
        return false;
    }
    let layout = layout(screen.rect);
    let mouse = screen.mouse;
    let step = if delta > 0.0 { -1 } else { 1 };
    if contains(layout.lore, mouse) {
        let connections = connections(account::me().as_ref()).len();
        let (page, palette_open) = {
            let state = state();
            (state.page, state.palette_open)
        };
        let total = {
            let state = state();
            match (page, &state.options) {
                (LorePage::Titles, Load::Ready(options)) => options.titles.len(),
                (LorePage::Pronouns, Load::Ready(options)) => options.pronouns.len(),
                (LorePage::Connections, _) => connections,
                _ => 0,
            }
        };
        let max = total.saturating_sub(list_rows(lore_list(layout.lore, palette_open)));
        let mut state = state();
        state.list_scroll = advance(state.list_scroll, step, max);
        return true;
    }
    if contains(layout.icon, mouse) {
        let grid = Grid::new(icon_grid(layout.icon));
        let total = {
            let state = state();
            match &state.icons {
                Load::Ready(icons) => icons.len() + 1,
                _ => 1,
            }
        };
        let max = grid.max_scroll(total);
        let mut state = state();
        state.grid_scroll = advance(state.grid_scroll, step, max);
        return true;
    }
    false
}

/// Escape is the engine's; the view takes no keys of its own.
pub fn key(_host: &dyn ClientHost, _key: &str) -> bool {
    false
}

/// Keep the pending state in step with the account, refetch anything missing and refresh the
/// local player's preview.
pub fn tick(_host: &mut dyn ClientHost) {
    if !account::signed_in() {
        return;
    }
    let user = account::me();
    let saved = selection_from_user(user.as_ref());
    let saved_icon = user.as_ref().and_then(|u| u.icon.as_ref()).and_then(|icon| icon.id.clone());
    {
        let mut state = state();
        if state.saved != saved {
            state.saved = saved;
            state.pending = None;
        }
        if state.saved_icon != saved_icon {
            state.saved_icon = saved_icon;
            state.pending_icon = None;
        }
    }
    let (need_options, need_icons) = {
        let state = state();
        (
            matches!(state.options, Load::NotAsked),
            matches!(state.icons, Load::NotAsked),
        )
    };
    if need_options {
        request_options();
    }
    if need_icons {
        request_icons();
    }
    sync_preview();
    // The watchdog exits with each visit (see [`ensure_watchdog`]); restart it for this one.
    ensure_watchdog();
}

// ------------------------------------------------------------------ actions

/// `GET /lore` — Java `LoreApi::getLoreOptions`.
fn request_options() {
    if !account::signed_in() {
        state().options = Load::Failed("signed out".to_owned());
        return;
    }
    state().options = Load::Loading;
    run_job(
        "lore-options",
        |api| api.lore_options().map_err(|e| describe_error(&e)),
        |_host: &mut dyn ClientHost, result| {
            state().options = match result {
                Ok(options) => Load::Ready(options),
                Err(error) => Load::Failed(error),
            };
        },
    );
}

/// `GET /icons` — Java `IconsApi::get`.
fn request_icons() {
    if !account::signed_in() {
        state().icons = Load::Failed("signed out".to_owned());
        return;
    }
    state().icons = Load::Loading;
    run_job(
        "icons",
        |api| api.icons().map_err(|e| describe_error(&e)),
        |_host: &mut dyn ClientHost, result| {
            state().icons = match result {
                Ok(icons) => Load::Ready(icons),
                Err(error) => Load::Failed(error),
            };
        },
    );
}

/// Apply both pending halves when the screen is left, as Java's `unmount` does. The flags are
/// cleared before the calls go out (Java `compareAndSet(true, false)`), so a second leave of the
/// same visit — Done has already applied and opened the next view — cannot send them twice.
fn apply_pending() {
    let (selection, icon) = {
        let mut state = state();
        let selection = if state.dirty() { state.pending.take() } else { None };
        let icon = state.pending_icon.take();
        (selection, icon)
    };
    if let Some(selection) = selection {
        save_lore(&selection);
    }
    if let Some(icon) = icon {
        equip_icon(&icon);
    }
}

/// `Save Lore`: send the pending line (`PUT /lore`), or remove it when it is empty.
fn save_pending_lore() {
    if !account::signed_in() {
        ui().note("Sign in to Cosmetica to change your lore.");
        return;
    }
    let (selection, dirty) = {
        let state = state();
        (state.selection(), state.dirty())
    };
    let Some(selection) = selection else { return };
    if selection.content.is_empty() {
        remove_lore();
        return;
    }
    if !dirty {
        ui().note("No lore change to save.");
        return;
    }
    save_lore(&selection);
}

fn save_lore(selection: &Selection) {
    if !account::signed_in() {
        ui().note("Sign in to Cosmetica to change your lore.");
        return;
    }
    ui().note("Saving the lore...");
    let dto = UpdateLoreDto {
        kind: selection.api_type().to_owned(),
        content: selection.content.clone(),
        color: Some(selection.colour.clone()),
    };
    run_job(
        "lore-set",
        move |api| api.set_lore(&dto).map(|_| ()).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result| {
            match result {
                Ok(()) => {
                    state().pending = None;
                    ui().say(host, "Lore saved.", false);
                    account::changed();
                }
                Err(error) => ui().say(host, format!("Could not update the lore: {error}"), true),
            }
        },
    );
}

/// `Remove Lore` — Java `LoreApi::removeLore` (the `no_lore_red` header button).
fn remove_lore() {
    if !account::signed_in() {
        ui().note("Sign in to Cosmetica to change your lore.");
        return;
    }
    ui().note("Removing the lore...");
    run_job(
        "lore-remove",
        |api| api.delete_lore().map(|_| ()).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result| {
            match result {
                Ok(()) => {
                    state().pending = None;
                    ui().say(host, "Lore removed.", false);
                    account::changed();
                }
                Err(error) => ui().say(host, format!("Could not remove the lore: {error}"), true),
            }
        },
    );
}

/// `Equip Icon`: apply the pending icon (`PUT /icons/{id}`).
fn equip_pending_icon() {
    let icon = { let state = state(); state.pending_icon.clone() };
    let Some(icon) = icon else {
        ui().note("Pick an icon in the grid first.");
        return;
    };
    equip_icon(&icon);
}

fn equip_icon(icon: &Icon) {
    if !account::signed_in() {
        ui().note("Sign in to Cosmetica to change your icon.");
        return;
    }
    let Some(id) = icon.id.clone() else { return };
    let name = icon.name.clone().unwrap_or_else(|| "the icon".to_owned());
    ui().note(format!("Equipping {name}..."));
    run_job(
        "icon-equip",
        move |api| api.equip_icon(&id).map(|_| ()).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result| {
            match result {
                Ok(()) => {
                    state().pending_icon = None;
                    ui().say(host, "Icon equipped.", false);
                    account::changed();
                }
                Err(error) => ui().say(host, format!("Could not equip the icon: {error}"), true),
            }
        },
    );
}

/// Pick a lore line (Java `SelectableLore.mouseClicked`): a title replaces the line, keeping its
/// colour.
fn select_title(value: &str) {
    let colour = {
        let state = state();
        state.selection().map_or_else(|| "white".to_owned(), |selection| selection.colour)
    };
    state().pending = Some(Selection {
        content: value.to_owned(),
        display: value.to_owned(),
        service: String::new(),
        colour,
    });
}

/// Java `SelectablePronoun`: add `pronoun` to the list, up to four entries.
fn add_pronoun(pronoun: &str) {
    let Some(current) = ({ let state = state(); state.selection() }) else { return };
    let is_pronouns = current.service == PRONOUN_SERVICE;
    if is_pronouns && pronoun_slashes(&current.content) >= MAX_PRONOUN_SLASHES {
        ui().note("You can pick up to four pronouns.");
        return;
    }
    let content = join_pronouns(&current.content, is_pronouns, pronoun);
    state().pending = Some(Selection {
        content: content.clone(),
        display: content,
        service: PRONOUN_SERVICE.to_owned(),
        colour: current.colour,
    });
}

/// Java `SelectableConnection`: the service id is the value, the username is shown.
fn select_connection(service: String, username: String) {
    let colour = {
        let state = state();
        state.selection().map_or_else(|| "white".to_owned(), |selection| selection.colour)
    };
    state().pending = Some(Selection {
        content: service.clone(),
        display: username,
        service,
        colour,
    });
}

/// Java `LoreHeader.clearLore`: a "no lore" line (always white).
fn clear_lore() {
    state().pending = Some(Selection::none());
}

fn set_colour(colour: &str) {
    let Some(mut selection) = ({ let state = state(); state.selection() }) else { return };
    if selection.colour == colour {
        return;
    }
    selection.colour = colour.to_owned();
    state().pending = Some(selection);
}

// ------------------------------------------------------------------ hit tests

fn click_lore(host: &dyn ClientHost, layout: &Layout, mouse: [f32; 2]) -> bool {
    let column = layout.lore;
    for (index, rect) in page_buttons(column).iter().enumerate() {
        if contains(*rect, mouse) {
            let mut state = state();
            if state.page.index() != index {
                state.page = LorePage::from_index(index);
                state.list_scroll = 0;
            }
            return true;
        }
    }
    if contains(remove_button(column), mouse) {
        clear_lore();
        return true;
    }
    let (palette_open, colours) = {
        let state = state();
        let colours = match &state.options {
            Load::Ready(options) => options.colors.clone(),
            _ => Vec::new(),
        };
        (state.palette_open, colours)
    };
    // Java only shows the colour button when more than one colour is unlocked.
    if colours.len() > 1 && contains(colour_button(column), mouse) {
        state().palette_open = !palette_open;
        return true;
    }
    if palette_open {
        for (index, rect) in swatch_rects(column, colours.len()).iter().enumerate() {
            if contains(*rect, mouse) {
                if let Some(colour) = colours.get(index) {
                    set_colour(colour);
                }
                return true;
            }
        }
    }

    let area = lore_list(column, palette_open);
    if !contains(area, mouse) {
        return true;
    }
    let (page, scroll) = {
        let state = state();
        (state.page, state.list_scroll)
    };
    // Java's "Connect Discord" button on the empty Connections page opens the web panel
    // (`LoreSelector.openConnectDiscord`); the host cannot open a browser, so the address is
    // copied instead.
    if page == LorePage::Connections && connections(account::me().as_ref()).is_empty() {
        let button = connect_button(area);
        if contains(button, mouse) {
            let copied = host.set_clipboard_text(CONNECT_URL);
            ui().note(if copied {
                "Copied the Discord connect link — open it in your browser."
            } else {
                "Could not use the clipboard; the page is cosmetica.cc/discord-connect."
            });
            return true;
        }
    }
    let visible = ((mouse[1] - area[1]) / ROW).floor() as usize;
    let row = [area[0], area[1] + visible as f32 * ROW, area[2], ROW - 1.0];
    let index = scroll + visible;
    match page {
        LorePage::Titles => {
            let title = {
                let state = state();
                match &state.options {
                    Load::Ready(options) => options.titles.get(index).cloned(),
                    _ => None,
                }
            };
            if let Some(title) = title {
                select_title(&title);
            }
        }
        LorePage::Pronouns => {
            // Java only reacts to the `+` button, not to the row itself.
            if contains(plus_button(row), mouse) {
                let pronoun = {
                    let state = state();
                    match &state.options {
                        Load::Ready(options) => options.pronouns.get(index).cloned(),
                        _ => None,
                    }
                };
                if let Some(pronoun) = pronoun {
                    add_pronoun(&pronoun);
                }
            }
        }
        LorePage::Connections => {
            let connection = connections(account::me().as_ref()).into_iter().nth(index);
            if let Some(connection) = connection {
                select_connection(connection.service, connection.username);
            }
        }
    }
    true
}

fn click_icons(layout: &Layout, mouse: [f32; 2]) -> bool {
    let grid = Grid::new(icon_grid(layout.icon));
    let (scroll, icons) = {
        let state = state();
        let icons = match &state.icons {
            Load::Ready(icons) => icons.clone(),
            _ => Vec::new(),
        };
        (state.grid_scroll, icons)
    };
    let Some(slot) = grid.slot_at(mouse, scroll.min(grid.max_scroll(icons.len() + 1))) else { return true };
    if slot == 0 {
        // Java's `No Icon` is a header state, not a pick: no endpoint removes an icon.
        ui().note("The Cosmetica API has no endpoint to remove an icon; pick another one.");
        return true;
    }
    let Some(icon) = icons.get(slot - 1) else { return true };
    if !icon.unlocked {
        ui().note("You haven't unlocked this icon.");
        return true;
    }
    state().pending_icon = Some(icon.clone());
    true
}

// ------------------------------------------------------------------ drawing

fn panel(draw: &mut dyn DrawContext, rect: [f32; 4]) {
    let [x, y, w, h] = rect;
    draw.fill(rect, 0xC0_18_18_18);
    draw.fill([x, y, w, 1.0], 0xFF_55_55_55);
    draw.fill([x, y + h - 1.0, w, 1.0], 0xFF_55_55_55);
    draw.fill([x, y, 1.0, h], 0xFF_55_55_55);
    draw.fill([x + w - 1.0, y, 1.0, h], 0xFF_55_55_55);
}

/// A small drawn button (the page buttons, `+`, colour and remove), as Kupe's `Button` draws one.
fn mini_button(draw: &mut dyn DrawContext, rect: [f32; 4], label: &str, active: bool, hovered: bool) {
    let background = if !active {
        0xFF_26_26_26
    } else if hovered {
        0xFF_74_74_74
    } else {
        0xFF_45_45_45
    };
    draw.fill(rect, background);
    draw.fill([rect[0], rect[1], rect[2], 1.0], 0xFF_8C_8C_8C);
    draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], 0xFF_20_20_20);
    let colour = if active { 0xFF_FF_FF_FF } else { 0xFF_8A_8A_8A };
    let at = [
        rect[0] + (rect[2] - draw.text_width(label)) / 2.0,
        rect[1] + (rect[3] - 8.0) / 2.0,
    ];
    draw.text(label, at, colour, false);
}

/// Trim `text` to `width` GUI pixels, as Java's labels clip.
fn fit(draw: &dyn DrawContext, text: &str, width: f32) -> String {
    if width <= 0.0 {
        return String::new();
    }
    if draw.text_width(text) <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    for c in text.chars() {
        let mut probe = out.clone();
        probe.push(c);
        probe.push_str("..");
        if draw.text_width(&probe) > width {
            break;
        }
        out.push(c);
    }
    out.push_str("..");
    out
}

/// A 1 px outline round `rect`, as the selected Kupe entry's border.
fn outline(draw: &mut dyn DrawContext, rect: [f32; 4], colour: u32) {
    draw.fill([rect[0], rect[1], rect[2], 1.0], colour);
    draw.fill([rect[0], rect[1] + rect[3] - 1.0, rect[2], 1.0], colour);
    draw.fill([rect[0], rect[1], 1.0, rect[3]], colour);
    draw.fill([rect[0] + rect[2] - 1.0, rect[1], 1.0, rect[3]], colour);
}

fn draw_lore_panel(draw: &mut dyn DrawContext, layout: &Layout, frame: &Frame, screen: &ScreenView<'_>) {
    let column = layout.lore;
    panel(draw, column);
    let header = lore_header(column);

    // `label.lore.lore` / `label.lore.noLore`.
    let prefix = "Lore: ";
    let (value, colour) = match &frame.selection {
        Some(selection) if !selection.content.is_empty() => {
            (selection.display.clone(), colour_argb(&selection.colour))
        }
        _ => ("No Lore".to_owned(), 0xFF_A0_A0_A0),
    };
    let prefix_w = draw.text_width(prefix);
    draw.text(prefix, [header[0], header[1] + 4.0], 0xFF_FF_FF_FF, false);
    let buttons = if frame.colours.len() > 1 { COLOUR_BTN_W + 20.0 } else { 20.0 };
    draw.text(
        &fit(draw, &value, header[2] - prefix_w - buttons),
        [header[0] + prefix_w, header[1] + 4.0],
        colour,
        false,
    );
    if frame.dirty {
        // Java's optimistic preview: the line above is not saved yet.
        draw.text("*", [header[0] + header[2] - buttons - 5.0, header[1] + 4.0], 0xFF_FF_D0_60, false);
    }

    if frame.colours.len() > 1 {
        let rect = colour_button(column);
        let hovered = contains(rect, screen.mouse);
        draw.fill(rect, if frame.palette_open { 0xFF_74_74_74 } else { 0xFF_45_45_45 });
        let swatch = [rect[0] + 3.0, rect[1] + 3.0, 8.0, rect[3] - 6.0];
        let current = frame.selection.as_ref().map_or("white", |selection| selection.colour.as_str());
        draw.fill(swatch, colour_argb(current));
        draw.fill([swatch[0] - 1.0, swatch[1] - 1.0, swatch[2] + 2.0, 1.0], 0xFF_20_20_20);
        let label = "Colour";
        let label_colour = if hovered { 0xFF_FF_FF_FF } else { 0xFF_D0_D0_D0 };
        draw.text(label, [swatch[0] + swatch[2] + 3.0, rect[1] + 4.0], label_colour, false);
    }

    // Java's `no_lore.png` / `no_lore_red.png` header button.
    let remove = remove_button(column);
    let hovered = contains(remove, screen.mouse);
    draw.fill(remove, if hovered { 0xFF_74_74_74 } else { 0xFF_45_45_45 });
    let cross = if frame.selection.as_ref().is_some_and(|selection| selection.content.is_empty()) {
        0xFF_90_90_90
    } else {
        0xFF_FF_66_66
    };
    draw.text("x", [remove[0] + (remove[2] - 4.0) / 2.0, remove[1] + 3.0], cross, false);
    if hovered {
        // `tooltip.cosmetica.remove_lore`.
        let _ = draw.gui_tooltip(&[Text::literal("Remove Lore")], screen.mouse);
    }

    if frame.palette_open {
        // Java's `DropdownMenu` of the unlocked colours.
        for (index, rect) in swatch_rects(column, frame.colours.len()).iter().enumerate() {
            let Some(colour) = frame.colours.get(index) else { break };
            let selected = frame.selection.as_ref().is_some_and(|line| &line.colour == colour);
            draw.fill(*rect, colour_argb(colour));
            if selected || contains(*rect, screen.mouse) {
                outline(draw, *rect, 0xFF_FF_FF_FF);
            }
        }
    }

    let area = lore_list(column, frame.palette_open);
    let rows = list_rows(area);
    let total = item_count(frame);
    let scroll = frame.list_scroll.min(total.saturating_sub(rows));
    let _ = draw.with_scissor(area, &mut |inner: &mut dyn DrawContext| match frame.options_state {
        FeedState::Ready => {
            if total == 0 {
                // Java's `label.lore.noConnections` (and the empty case for the other pages).
                let line = match frame.page {
                    LorePage::Connections => "You don't have any connections yet!",
                    _ => "Nothing to pick here yet.",
                };
                inner.text(line, [area[0] + 2.0, area[1] + 2.0], 0xFF_C0_C0_C0, false);
                if frame.page == LorePage::Connections {
                    let button = connect_button(area);
                    mini_button(inner, button, "Connect Discord", true, contains(button, screen.mouse));
                }
            }
            for visible in 0..rows {
                let index = scroll + visible;
                if index >= total {
                    break;
                }
                let row = [area[0], area[1] + visible as f32 * ROW, area[2], ROW - 1.0];
                draw_lore_row(inner, frame, index, row, screen.mouse);
            }
        }
        FeedState::Failed => {
            let line = frame.option_error.clone().unwrap_or_else(|| "unavailable".to_owned());
            inner.text(&fit(inner, &line, area[2]), [area[0] + 2.0, area[1] + 2.0], 0xFF_FF_80_80, false);
        }
        FeedState::Loading | FeedState::NotAsked => {
            inner.text("Loading lore options...", [area[0] + 2.0, area[1] + 2.0], 0xFF_A0_A0_A0, false);
        }
    });

    for (index, rect) in page_buttons(column).iter().enumerate() {
        let page = LorePage::from_index(index);
        let active = frame.page != page;
        mini_button(draw, *rect, page.label(), active, active && contains(*rect, screen.mouse));
    }
}

fn draw_lore_row(draw: &mut dyn DrawContext, frame: &Frame, index: usize, row: [f32; 4], mouse: [f32; 2]) {
    let hovered = contains(row, mouse);
    match frame.page {
        LorePage::Titles => {
            let Some(title) = frame.titles.get(index) else { return };
            let selected = frame.selection.as_ref().is_some_and(|line| &line.content == title);
            if selected {
                draw.fill(row, 0xFF_FF_FF_FF);
            } else if hovered {
                // Java `SelectableLore.render` paints grey under the pointer.
                draw.fill(row, 0x70_70_70_70);
            }
            let colour = if selected { 0xFF_33_33_33 } else { 0xFF_FF_FF_FF };
            draw.text(&fit(draw, title, row[2] - 6.0), [row[0] + 3.0, row[1] + 2.0], colour, false);
        }
        LorePage::Pronouns => {
            let Some(pronoun) = frame.pronouns.get(index) else { return };
            if hovered {
                draw.fill(row, 0x30_70_70_70);
            }
            let used = frame.selection.as_ref().is_some_and(|line| {
                line.service == PRONOUN_SERVICE && line.content.split('/').any(|part| part == pronoun)
            });
            draw.text(pronoun, [row[0] + 3.0, row[1] + 2.0], 0xFF_FF_FF_FF, false);
            if used {
                draw.text(
                    "*",
                    [row[0] + 5.0 + draw.text_width(pronoun), row[1] + 2.0],
                    0xFF_55_FF_55,
                    false,
                );
            }
            let plus = plus_button(row);
            let room = frame.selection.as_ref().is_none_or(|line| pronoun_slashes(&line.content) < MAX_PRONOUN_SLASHES);
            mini_button(draw, plus, "+", room, contains(plus, mouse));
        }
        LorePage::Connections => {
            let Some(connection) = frame.connections.get(index) else { return };
            let selected = frame.selection.as_ref().is_some_and(|line| line.service == connection.service);
            if selected {
                draw.fill(row, 0xFF_FF_FF_FF);
            } else if hovered {
                draw.fill(row, 0x70_70_70_70);
            }
            let mut left = row[0] + 3.0;
            if let Some(url) = &connection.icon {
                if let Some(image) = tex::image(url) {
                    // Java `SelectableConnection` draws the service avatar before the name.
                    blit(draw, &image, [left, row[1] + 0.5, 12.0, 12.0], 0xFF_FF_FF_FF);
                    left += 14.0;
                }
            }
            let colour = if selected { 0xFF_33_33_33 } else { 0xFF_FF_FF_FF };
            let room = row[2] - (left - row[0]) - 4.0;
            draw.text(&fit(draw, &connection.username, room), [left, row[1] + 2.0], colour, false);
        }
    }
}

fn draw_icon_panel(draw: &mut dyn DrawContext, layout: &Layout, frame: &Frame, screen: &ScreenView<'_>) {
    let column = layout.icon;
    panel(draw, column);
    let header = icon_header(column);

    let prefix = "Icon: ";
    let prefix_w = draw.text_width(prefix);
    draw.text(prefix, [header[0], header[1] + 4.0], 0xFF_FF_FF_FF, false);
    let (name, colour) = match frame.equipped_icon.as_ref().and_then(|icon| icon.name.clone()) {
        Some(name) => (name, 0xFF_FF_FF_FF),
        None => ("No Icon".to_owned(), 0xFF_A0_A0_A0),
    };
    draw.text(
        &fit(draw, &name, header[2] - prefix_w - 24.0),
        [header[0] + prefix_w, header[1] + 4.0],
        colour,
        false,
    );
    if let Some(icon) = &frame.equipped_icon {
        if let Some(url) = icon_url(icon) {
            if let Some(image) = tex::image(&url) {
                blit(draw, &image, [header[0] + header[2] - 20.0, header[1], 20.0, 20.0], 0xFF_FF_FF_FF);
            }
        }
    }

    let area = icon_grid(column);
    let grid = Grid::new(area);
    match frame.icons_state {
        FeedState::Failed => {
            draw.text("Could not load the icons.", [area[0] + 2.0, area[1] + 2.0], 0xFF_FF_80_80, false);
            return;
        }
        FeedState::Loading | FeedState::NotAsked => {
            draw.text("Loading icons...", [area[0] + 2.0, area[1] + 2.0], 0xFF_A0_A0_A0, false);
        }
        FeedState::Ready => {}
    }
    let _ = draw.with_scissor(area, &mut |inner: &mut dyn DrawContext| {
        for (visible, cell) in frame.cells.iter().enumerate() {
            let rect = grid.rect_of(visible);
            let hovered = contains(rect, screen.mouse);
            inner.fill(rect, if hovered { 0x50_70_70_70 } else { 0x40_00_00_00 });
            if cell.selected {
                outline(inner, rect, 0xFF_FF_FF_FF);
            }
            match &cell.url {
                Some(url) => {
                    // `SelectableIcon`: a 20x20 image inside the cell, dimmed when locked.
                    let inner_rect = [rect[0] + 5.0, rect[1] + 5.0, 20.0, 20.0];
                    let tint = if cell.unlocked { 0xFF_FF_FF_FF } else { 0x99_FF_FF_FF };
                    match tex::image_frames(url, cell.frames) {
                        Some(image) => blit(inner, &image, inner_rect, tint),
                        None => inner.fill(inner_rect, 0x40_60_60_80),
                    }
                }
                None => {
                    // Java's `label.icons.noIcon`: the crossed-out cell.
                    inner.text_scaled("None", [rect[0] + 5.0, rect[1] + 12.0], 0.6, 0xFF_C0_C0_C0, false);
                }
            }
        }
    });

    // Java's tooltips on a cell that cannot be picked.
    if let Some(slot) = grid.slot_at(screen.mouse, frame.grid_scroll) {
        if slot > 0 {
            if let Some(cell) = frame.cells.get(slot - frame.grid_scroll * grid.cols) {
                if !cell.unlocked {
                    let _ = draw.gui_tooltip(&[Text::literal("You haven't unlocked this icon")], screen.mouse);
                }
            }
        }
    }
}

fn draw_signed_out(draw: &mut dyn DrawContext, layout: &Layout) {
    for column in [layout.lore, layout.icon] {
        panel(draw, column);
        let line = "Sign in to change this";
        draw.text(
            line,
            [column[0] + (column[2] - draw.text_width(line)) / 2.0, column[1] + column[3] / 2.0],
            0xFF_A0_A0_A0,
            false,
        );
    }
    let line = "Your name tag, as other players see it.";
    let at = [
        layout.preview[0] + (layout.preview[2] - draw.text_width(line)) / 2.0,
        layout.preview[1] + layout.preview[3] - 10.0,
    ];
    draw.text(line, at, 0xFF_A0_A0_A0, false);
}

/// The tag the preview draws: the pending edits while signed in, else the store's cached look.
struct TagData {
    name: String,
    /// `(texture url, tint)` of the nametag icon.
    icon: Option<(String, u32)>,
    /// `(icon url, text, colour)` of the lore line.
    lore: Option<(Option<String>, String, u32)>,
}

fn tag_data(frame: Option<&Frame>, cached: Option<&PlayerCosmetics>, user: Option<&CosmeticaUser>, name: Option<&str>) -> TagData {
    let name = user
        .and_then(|user| user.username.clone())
        .or_else(|| name.map(str::to_owned))
        .unwrap_or_else(|| "You".to_owned());

    // The account's icon as the store last fetched it (its alpha follows `online`).
    let cached_icon = cached.and_then(|cosmetics| cosmetics.icon.as_ref()).map(|icon| {
        let tint = if cached.is_some_and(|c| c.icon_transparent) { 0x70_FF_FF_FF } else { 0xFF_FF_FF_FF };
        (icon.texture_url.clone(), tint)
    });
    let cached_lore = cached.and_then(|cosmetics| cosmetics.lore.as_ref()).map(|lore| {
        let colour = lore_colour(&lore.text).unwrap_or(0xFF_FF_FF_FF);
        (lore.icon_url.clone(), strip_codes(&lore.text), colour)
    });

    let Some(frame) = frame else {
        return TagData { name, icon: cached_icon, lore: cached_lore };
    };
    // A pending icon is previewed from its own texture, as `SELECTED_ICON` is.
    let icon = frame
        .pending_icon
        .as_ref()
        .and_then(ImageCosmetic::from_icon)
        .map(|icon| (icon.texture_url, 0xFF_FF_FF_FF))
        .or(cached_icon);
    let lore = frame.selection.as_ref().and_then(|selection| {
        if selection.content.is_empty() {
            None
        } else {
            Some((None, selection.display.clone(), colour_argb(&selection.colour)))
        }
    });
    TagData { name, icon, lore: lore.or(cached_lore) }
}

/// The preview player and the tag above it, as Java's `RotatableGUIPlayer.showNametag(true)`.
fn draw_preview(host: &dyn ClientHost, draw: &mut dyn DrawContext, tag: &TagData, screen: &ScreenView<'_>) {
    // The turn lives with the view's other state; a busy lock skips one frame of the preview
    // rather than drawing it at the wrong angle.
    let Some(rot) = try_state().map(|s| s.rot) else { return };
    let corners = preview_rect(screen.rect);
    let area = [corners[0], corners[1], corners[2] - corners[0], corners[3] - corners[1]];
    if let Some(player) = host.local_player() {
        let size = (area[3] / 2.4).min(area[2] / 1.1).max(12.0);
        // Java's `RotatableGUIPlayer`: the player turns only when dragged, 1° per GUI pixel.
        let view = GuiEntityView::new(corners, size, 0.0625, rot.look());
        if draw.entity(&GuiEntity::existing(player.entity()), view).is_ok() {
            let _ = preview3d::draw(host, draw, view);
        }
    } else {
        let line = "No player yet";
        draw.text(
            line,
            [area[0] + (area[2] - draw.text_width(line)) / 2.0, area[1] + area[3] / 2.0],
            0xFF_90_90_90,
            false,
        );
    }
    draw_tag(draw, area, tag);
}

fn draw_tag(draw: &mut dyn DrawContext, box_rect: [f32; 4], tag: &TagData) {
    let centre = box_rect[0] + box_rect[2] / 2.0;
    let name_y = box_rect[1] - 12.0;

    // Name line: icon then name, on vanilla's dark nametag backdrop (`nametag.rs` draws the same).
    let icon = tag.icon.as_ref().and_then(|(url, tint)| tex::image(url).map(|image| (image, *tint)));
    let icon_w = icon
        .as_ref()
        .map_or(0.0, |(image, _)| 9.0 * image.size[0] as f32 / image.size[1].max(1) as f32);
    let icon_adv = if icon_w > 0.0 { icon_w + 2.0 } else { 0.0 };
    let name_w = draw.text_width(&tag.name);
    let left = centre - (icon_adv + name_w) / 2.0;
    draw.fill([left - 3.0, name_y - 2.0, icon_adv + name_w + 6.0, 13.0], 0x60_00_00_00);
    if let Some((image, tint)) = &icon {
        blit(draw, image, [left, name_y - 0.5, icon_w, 9.0], *tint);
    }
    draw.text(&tag.name, [left + icon_adv, name_y], 0xFF_FF_FF_FF, false);

    // Lore line above it, at 75 % (`nametag.rs` LORE_SCALE).
    if let Some((lore_icon, text, colour)) = &tag.lore {
        let lore_y = name_y - 12.0;
        let icon = lore_icon.as_ref().and_then(|url| tex::image(url));
        let icon_w = icon
            .as_ref()
            .map_or(0.0, |image| 7.0 * image.size[0] as f32 / image.size[1].max(1) as f32);
        let icon_adv = if icon_w > 0.0 { icon_w + 2.0 } else { 0.0 };
        let text_w = draw.text_width(text) * LORE_SCALE;
        let left = centre - (icon_adv + text_w) / 2.0;
        draw.fill([left - 2.0, lore_y - 1.0, icon_adv + text_w + 4.0, 10.0], 0x60_00_00_00);
        if let Some(image) = &icon {
            blit(draw, image, [left, lore_y, icon_w, 7.0], 0xFF_FF_FF_FF);
        }
        draw.text_scaled(text, [left + icon_adv, lore_y + 1.0], LORE_SCALE, *colour, false);
    }
}

/// Blit one frame of an uploaded image into `dst` (the same path `wheel.rs` uses).
fn blit(draw: &mut dyn DrawContext, image: &Image, dst: [f32; 4], tint: u32) {
    let region = tex::region(image);
    let id = image.id.clone();
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_follow_the_java_enum() {
        // `M/util/Lore.java:59-81`.
        assert_eq!(colour_code("BLACK"), '0');
        assert_eq!(colour_code("dark_blue"), '1');
        assert_eq!(colour_code("DarkGreen"), '2');
        assert_eq!(colour_code("dark-aqua"), '3');
        assert_eq!(colour_code("dark_red"), '4');
        assert_eq!(colour_code("dark_purple"), '5');
        assert_eq!(colour_code("gold"), '6');
        assert_eq!(colour_code("gray"), '7');
        assert_eq!(colour_code("grey"), '7');
        assert_eq!(colour_code("dark_gray"), '8');
        assert_eq!(colour_code("blue"), '9');
        assert_eq!(colour_code("green"), 'a');
        assert_eq!(colour_code("aqua"), 'b');
        assert_eq!(colour_code("red"), 'c');
        assert_eq!(colour_code("light_purple"), 'd');
        assert_eq!(colour_code("yellow"), 'e');
        assert_eq!(colour_code("white"), 'f');
        // Anything unknown is white, as the enum's default arm is.
        assert_eq!(colour_code("chartreuse"), 'f');
        assert_eq!(colour_argb("red"), 0xFF_FF_55_55);
        assert_eq!(colour_argb("black"), 0xFF_00_00_00);
        assert_eq!(colour_argb("aqua"), 0xFF_55_FF_FF);
    }

    #[test]
    fn formatted_lines_carry_their_colour() {
        let selection = Selection {
            content: "he/him".to_owned(),
            display: "he/him".to_owned(),
            service: PRONOUN_SERVICE.to_owned(),
            colour: "aqua".to_owned(),
        };
        assert_eq!(selection.formatted(), "\u{a7}bhe/him");
        assert_eq!(selection.api_type(), "pronouns");
        assert_eq!(strip_codes(&selection.formatted()), "he/him");
        let empty = Selection::none();
        assert_eq!(empty.formatted(), "");
        assert_eq!(empty.api_type(), "title");
        assert_eq!(strip_codes("\u{a7}cHello \u{a7}lthere"), "Hello there");
        // An ampersand that is not a code stays as it is.
        assert_eq!(strip_codes("R&D"), "R&D");
    }

    #[test]
    fn lore_kinds_come_from_the_service() {
        // Java `Lore.getType`: empty service is a title, `pronoun` is pronouns, else a connection.
        let mut selection = Selection::none();
        assert_eq!(selection.api_type(), "title");
        selection.service = PRONOUN_SERVICE.to_owned();
        assert_eq!(selection.api_type(), "pronouns");
        selection.service = "discord".to_owned();
        assert_eq!(selection.api_type(), "connection");
    }

    #[test]
    fn pronouns_append_up_to_four() {
        assert_eq!(join_pronouns("", false, "he/him"), "he/him");
        assert_eq!(join_pronouns("he/him", true, "they/them"), "he/him/they/them");
        // A fourth entry is appended, and the list is cut at the fourth slash.
        assert_eq!(join_pronouns("a/b/c/d", true, "x/y"), "a/b/c/d/x/y");
        assert_eq!(join_pronouns("a/b/c/d/e", true, "x"), "a/b/c/d/x");
        assert_eq!(pronoun_slashes("he/him"), 1);
        assert_eq!(pronoun_slashes(""), 0);
        assert_eq!(pronoun_slashes("a/b/c"), 2);
    }

    #[test]
    fn grid_slots_ignore_the_gaps() {
        let grid = Grid::new([0.0, 0.0, 4.0 * CELL + 3.0 * GAP, 3.0 * CELL + 2.0 * GAP]);
        assert_eq!((grid.cols, grid.rows), (4, 3));
        assert_eq!(grid.capacity(), 12);
        assert_eq!(grid.rect_of(0), [0.0, 0.0, CELL, CELL]);
        assert_eq!(grid.rect_of(1), [CELL + GAP, 0.0, CELL, CELL]);
        assert_eq!(grid.rect_of(4), [0.0, CELL + GAP, CELL, CELL]);
        assert_eq!(grid.slot_at([5.0, 5.0], 0), Some(0));
        let third = grid.rect_of(6);
        assert_eq!(grid.slot_at([third[0] + 2.0, third[1] + 2.0], 0), Some(6));
        // Scrolled by two rows: the same point names a later cell.
        assert_eq!(grid.slot_at([5.0, 5.0], 2), Some(8));
        // A gap between two cells belongs to neither.
        assert_eq!(grid.slot_at([CELL + 1.0, 5.0], 0), None);
        // Outside the grid.
        assert_eq!(grid.slot_at([-1.0, 5.0], 0), None);
        assert_eq!(grid.slot_at([5.0, 200.0], 0), None);
    }

    #[test]
    fn scrolling_stops_at_the_last_page() {
        let grid = Grid::new([0.0, 0.0, 2.0 * CELL + GAP, 2.0 * CELL + GAP]);
        assert_eq!(grid.max_scroll(3), 0);
        assert_eq!(grid.max_scroll(5), 1);
        assert_eq!(grid.max_scroll(9), 3);
        assert_eq!(advance(0, -1, 2), 0);
        assert_eq!(advance(0, 1, 2), 1);
        assert_eq!(advance(2, 1, 2), 2);
    }

    #[test]
    fn the_lore_column_stacks_header_list_and_pages() {
        let column = [10.0, 40.0, 200.0, 300.0];
        let closed = lore_list(column, false);
        let open = lore_list(column, true);
        assert!(open[1] > closed[1], "the palette pushes the list down");
        assert!(closed[1] >= column[1] + HEADER);
        let pages = page_buttons(column);
        assert_eq!(pages.len(), 3);
        assert!(pages[0][1] + pages[0][3] <= column[1] + column[3] + 0.01);
        assert!(pages[2][0] + pages[2][2] <= column[0] + column[2] + 0.01);
        assert_eq!(list_rows([0.0, 0.0, 100.0, 10.0 * ROW]), 10);
        assert_eq!(list_rows([0.0, 0.0, 100.0, 0.0]), 1);
        // The list ends above the page buttons.
        assert!(closed[1] + closed[3] <= pages[0][1] + 0.01);
    }

    #[test]
    fn the_columns_fill_the_width_without_overlapping() {
        let wide = layout([0.0, 0.0, 640.0, 480.0]);
        assert!(wide.lore[0] < wide.preview[0]);
        assert!(wide.preview[0] + wide.preview[2] <= wide.icon[0]);
        assert!(wide.icon[0] + wide.icon[2] <= 640.0);
        // The bottom row of mounted buttons keeps its 26 px.
        assert!(wide.lore[1] + wide.lore[3] <= 480.0 - 26.0);
        // A small window still fits three columns.
        let narrow = layout([0.0, 0.0, 320.0, 200.0]);
        assert!(narrow.lore[2] >= 120.0);
        assert!(narrow.preview[2] >= 60.0);
    }

    #[test]
    fn a_page_button_cycle_matches_the_java_order() {
        for index in 0..3 {
            assert_eq!(LorePage::from_index(index).index(), index);
        }
        assert_eq!(LorePage::from_index(9), LorePage::Titles);
        assert_eq!(LorePage::Titles.label(), "Titles");
        assert_eq!(LorePage::Pronouns.label(), "Pronouns");
        assert_eq!(LorePage::Connections.label(), "Connections");
    }

    #[test]
    fn the_preview_box_is_the_drag_surface() {
        for rect in [[0.0, 0.0, 480.0, 270.0], [0.0, 0.0, 1280.0, 720.0]] {
            let column = layout(rect).preview;
            let corners = preview_rect(rect);
            assert!(corners[2] > corners[0] && corners[3] > corners[1], "non-empty at {rect:?}");
            // Centred in Java's `preview-player` column, clear of the two side columns.
            assert!(corners[0] >= column[0] && corners[2] <= column[0] + column[2]);
            assert!(corners[3] <= column[1] + column[3]);
            let l = layout(rect);
            assert!(corners[0] >= l.lore[0] + l.lore[2]);
            assert!(corners[2] <= l.icon[0]);
            // A press in its middle turns the player; one in the lore column does not.
            let middle = [(corners[0] + corners[2]) / 2.0, (corners[1] + corners[3]) / 2.0];
            let mut rot = PreviewRotation::new(0.0);
            assert!(rot.press(corners, middle, 0));
            let mut off = PreviewRotation::new(0.0);
            assert!(!off.press(corners, [l.lore[0] + 2.0, middle[1]], 0));
        }
    }

    #[test]
    fn the_colour_swatches_line_up_with_the_header() {
        let column = [0.0, 0.0, 240.0, 200.0];
        let header = lore_header(column);
        let swatches = swatch_rects(column, 16);
        assert_eq!(swatches.len(), 16);
        assert!(swatches[0][1] >= header[1] + header[3]);
        assert!(swatches[8][1] > swatches[0][1]);
        assert!(swatches[15][0] + swatches[15][2] <= column[2] + 0.01);
        // The remove and colour buttons sit inside the header.
        let remove = remove_button(column);
        assert!(remove[0] + remove[2] <= column[2]);
        assert!(colour_button(column)[0] < remove[0]);
    }

    #[test]
    fn the_pending_line_is_dirty_only_when_the_account_differs() {
        let saved = Selection {
            content: "Cool".to_owned(),
            display: "Cool".to_owned(),
            service: String::new(),
            colour: "white".to_owned(),
        };
        let mut state = State::new();
        state.saved = Some(saved.clone());
        assert!(!state.dirty());
        assert_eq!(state.selection(), Some(saved.clone()));

        // The same line picked again is not a change.
        state.pending = Some(saved.clone());
        assert!(!state.dirty());

        // Another title is.
        state.pending = Some(Selection { content: "Chill".to_owned(), display: "Chill".to_owned(), ..saved });
        assert!(state.dirty());
        assert_eq!(state.selection().map(|line| line.display), Some("Chill".to_owned()));

        // So is a colour-only edit, which Java's dropdown leaves unsaved (this view saves it).
        state.pending = Some(Selection {
            content: "Cool".to_owned(),
            display: "Cool".to_owned(),
            service: String::new(),
            colour: "gold".to_owned(),
        });
        assert!(state.dirty());
    }

    #[test]
    fn a_pending_icon_is_dirty_only_against_the_worn_one() {
        let mut state = State::new();
        assert!(!state.icon_dirty());
        state.saved_icon = Some("abc".to_owned());
        state.pending_icon = Some(Icon { id: Some("abc".to_owned()), ..Icon::default() });
        assert!(!state.icon_dirty());
        state.pending_icon = Some(Icon { id: Some("xyz".to_owned()), ..Icon::default() });
        assert!(state.icon_dirty());
        // An icon the account has no id for is always a change.
        state.saved_icon = None;
        state.pending_icon = Some(Icon { id: Some("xyz".to_owned()), ..Icon::default() });
        assert!(state.icon_dirty());
    }

    #[test]
    fn the_connect_button_sits_under_the_empty_list_message() {
        let area = [10.0, 40.0, 180.0, 200.0];
        let button = connect_button(area);
        assert!(button[1] > area[1] + ROW);
        assert!(button[0] + button[2] <= area[0] + area[2] + 0.01);
        assert_eq!(button[3], BUTTON_H);
        // A narrow column still gets a usable button.
        let narrow = connect_button([0.0, 0.0, 40.0, 100.0]);
        assert!(narrow[2] > 0.0);
        assert!(narrow[0] + narrow[2] <= 40.0 + 0.01);
    }

    #[test]
    fn a_connection_is_shown_by_its_username() {
        let connection = Selection {
            content: "discord".to_owned(),
            display: "Azael".to_owned(),
            service: "discord".to_owned(),
            colour: "gold".to_owned(),
        };
        assert_eq!(connection.api_type(), "connection");
        assert_eq!(connection.formatted(), "\u{a7}6Azael");
        assert_eq!(lore_colour("\u{a7}6Azael"), Some(0xFF_FF_AA_00));
        assert_eq!(lore_colour("plain"), None);
        assert_eq!(strip_codes("\u{a7}6Azael"), "Azael");
        // A line the account has but the view has not touched is not dirty.
        let state = State::new();
        assert!(!state.dirty());
        assert_eq!(state.selection(), None);
    }
}
