//! External cape service toggles and the account (cloud) settings (Java `ExternalCapesScreen` plus
//! the cloud half of `CosmeticaSettingsScreen`), drawn on the mod screen.
//!
//! Java's external-cape rows are custom-painted list entries with a drag handle; here the order is
//! changed with the small Up / Down buttons on each row instead of a drag (the host API has no drag
//! reorderable list), which is the same reorder-and-save behaviour with less to get wrong.
//!
//! Saving follows `CosmeticaSettingsScreen.updateCloudSettings` / `ExternalCapesScreen.unmount`:
//! one `POST /settings/cloud` carrying only the fields the user changed, with the whole external-cape
//! list in service order whenever its order or an `enabled` flag changed (`UpdateCloudSettingsDto`
//! leaves absent fields untouched, so one call covers both halves). Java pushes on unmount; this
//! pushes on every change and once more for anything changed while a push was in flight, which gives
//! the same end state without needing a close callback.
//!
//! `set_local_settings` (Java `CosmeticaSettings.applyLocalSettings`) is the modpack path: it uploads
//! `config/cosmetica/pack_settings.json`, which this port does not read (there is no modpack settings
//! file handling in `crate::settings`), so there is nothing to push there. When the server reports
//! that the active settings are modpack-managed (`Settings.kind == "local"`) the rows are read-only,
//! as Java's `Setting.Management.MODPACK` made them.
//!
//! Lock order: our state is never held while `account`, `store` or `ui` is called; draw only
//! `try_lock`s it.

use super::{MOD_ID, Screen, account, describe_error, hooks, run_job, ui};
use crate::api::{
    CosmeticaUser, ExternalCapeSetting, Settings as AccountSettings, UpdateCloudSettingsDto,
    UpdateExternalCapeSettingDto,
};
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Section heading height.
const HEAD_H: f32 = 20.0;
/// One cape service row.
const CAPE_H: f32 = 24.0;
/// One cloud setting row: its name and the description of its current value.
const SET_H: f32 = 40.0;
/// The Enabled / Disabled button (`button.cosmetica.enabled` / `.disabled`).
const TOGGLE_W: f32 = 92.0;
/// The Up / Down reorder buttons.
const SMALL_W: f32 = 22.0;
const GAP_X: f32 = 4.0;
const PAD: f32 = 8.0;

// ------------------------------------------------------------------ the cloud settings

/// The eight account settings of Java's `CosmeticaSettings.API_SETTINGS`, as user values.
///
/// Java keeps a user value, a modpack value and a parent-managed value per setting and shows the most
/// specific one; this port keeps the user value (the modpack value would come from
/// `pack_settings.json`, which it does not read) plus the parent-managed overrides of
/// `BooleanSetting.forceWhenOff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CloudValues {
    show_accessories: bool,
    show_lore: bool,
    show_icons: bool,
    show_offline_icons: bool,
    show_special_icons: bool,
    use_modpack_icons: bool,
    show_online_activity: bool,
    visibility_overrides: bool,
}

impl Default for CloudValues {
    fn default() -> Self {
        // `CosmeticaSettings`' defaults: every toggle on.
        Self {
            show_accessories: true,
            show_lore: true,
            show_icons: true,
            show_offline_icons: true,
            show_special_icons: true,
            use_modpack_icons: true,
            show_online_activity: true,
            visibility_overrides: true,
        }
    }
}

impl CloudValues {
    fn from_settings(settings: &AccountSettings) -> Self {
        Self {
            show_accessories: settings.show_accessories,
            show_lore: settings.show_lore,
            show_icons: settings.show_icons,
            show_offline_icons: settings.show_offline_icons,
            show_special_icons: settings.show_special_icons,
            use_modpack_icons: settings.use_modpack_icons,
            show_online_activity: settings.show_online_activity,
            visibility_overrides: settings.allow_visibility_option_overrides,
        }
    }

    /// What the game actually uses, with Java's `forceWhenOff` dependencies applied:
    /// `SHOW_ICONS` off forces `SHOW_SPECIAL_ICONS` and `SHOW_OFFLINE_ICONS` off, and
    /// `SHOW_SPECIAL_ICONS` off forces `USE_MODPACK_ICONS` off
    /// (`settings/CosmeticaSettings.java:119-125`).
    fn effective(&self) -> Self {
        let mut out = *self;
        if !self.show_icons {
            out.show_special_icons = false;
            out.show_offline_icons = false;
        }
        if !out.show_special_icons {
            out.use_modpack_icons = false;
        }
        out
    }

    /// Whether `field` is currently decided by its parent setting, so its own toggle does nothing.
    fn locked(&self, field: Field) -> bool {
        let effective = self.effective();
        match field {
            Field::OfflineIcons | Field::SpecialIcons => !self.show_icons,
            Field::ModpackIcons => !effective.show_special_icons,
            _ => false,
        }
    }

    /// The value the game uses (`Setting.get`, i.e. after a parent setting's override).
    fn value(&self, field: Field) -> bool {
        let effective = self.effective();
        match field {
            Field::Accessories => effective.show_accessories,
            Field::Lore => effective.show_lore,
            Field::Icons => effective.show_icons,
            Field::OfflineIcons => effective.show_offline_icons,
            Field::SpecialIcons => effective.show_special_icons,
            Field::ModpackIcons => effective.use_modpack_icons,
            Field::OnlineActivity => effective.show_online_activity,
            Field::VisibilityOverrides => effective.visibility_overrides,
        }
    }

    /// The user's own value, ignoring a parent setting's override (`Setting.getUserValue`).
    fn user_value(&self, field: Field) -> bool {
        match field {
            Field::Accessories => self.show_accessories,
            Field::Lore => self.show_lore,
            Field::Icons => self.show_icons,
            Field::OfflineIcons => self.show_offline_icons,
            Field::SpecialIcons => self.show_special_icons,
            Field::ModpackIcons => self.use_modpack_icons,
            Field::OnlineActivity => self.show_online_activity,
            Field::VisibilityOverrides => self.visibility_overrides,
        }
    }

    fn set_user_value(&mut self, field: Field, on: bool) {
        match field {
            Field::Accessories => self.show_accessories = on,
            Field::Lore => self.show_lore = on,
            Field::Icons => self.show_icons = on,
            Field::OfflineIcons => self.show_offline_icons = on,
            Field::SpecialIcons => self.show_special_icons = on,
            Field::ModpackIcons => self.use_modpack_icons = on,
            Field::OnlineActivity => self.show_online_activity = on,
            Field::VisibilityOverrides => self.visibility_overrides = on,
        }
    }

    /// Flip one setting, unless a parent setting owns it (Java's buttons stayed pressable while the
    /// value could not take effect; refusing the press is the honest version).
    fn flip(&mut self, field: Field) {
        if self.locked(field) {
            return;
        }
        let on = !self.user_value(field);
        self.set_user_value(field, on);
    }

    /// The fields that differ from `base`, as `UpdateCloudSettingsDto` wants them: `None` means "do
    /// not touch" (`CosmeticaSettingsScreen.updateCloudSettings:118-158`).
    fn diff(&self, base: &CloudValues) -> UpdateCloudSettingsDto {
        let mut dto = UpdateCloudSettingsDto::default();
        if self.show_accessories != base.show_accessories {
            dto.show_accessories = Some(self.show_accessories);
        }
        if self.show_lore != base.show_lore {
            dto.show_lore = Some(self.show_lore);
        }
        if self.show_icons != base.show_icons {
            dto.show_icons = Some(self.show_icons);
        }
        if self.show_offline_icons != base.show_offline_icons {
            dto.show_offline_icons = Some(self.show_offline_icons);
        }
        if self.show_special_icons != base.show_special_icons {
            dto.show_special_icons = Some(self.show_special_icons);
        }
        if self.use_modpack_icons != base.use_modpack_icons {
            dto.use_modpack_icons = Some(self.use_modpack_icons);
        }
        if self.show_online_activity != base.show_online_activity {
            dto.show_online_activity = Some(self.show_online_activity);
        }
        if self.visibility_overrides != base.visibility_overrides {
            dto.allow_visibility_option_overrides = Some(self.visibility_overrides);
        }
        dto
    }
}

/// Whether a partial settings update carries nothing at all.
fn dto_empty(dto: &UpdateCloudSettingsDto) -> bool {
    dto.show_accessories.is_none()
        && dto.show_lore.is_none()
        && dto.show_icons.is_none()
        && dto.show_offline_icons.is_none()
        && dto.show_special_icons.is_none()
        && dto.use_modpack_icons.is_none()
        && dto.disable_regional_effects_prompt.is_none()
        && dto.show_online_activity.is_none()
        && dto.allow_visibility_option_overrides.is_none()
        && dto.external_capes.is_none()
}

/// One toggleable account setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Accessories,
    Lore,
    Icons,
    OfflineIcons,
    SpecialIcons,
    ModpackIcons,
    OnlineActivity,
    VisibilityOverrides,
}

/// A field's Java strings (`setting.cosmetica.*` and their `.<true|false>.description`).
struct FieldDef {
    field: Field,
    name: &'static str,
    on: &'static str,
    off: &'static str,
}

/// `CosmeticaSettings.API_SETTINGS` in the order `CosmeticaSettingsScreen` lists them.
const FIELDS: &[FieldDef] = &[
    FieldDef {
        field: Field::Accessories,
        name: "Show Accessories",
        on: "You'll see accessories in-game, and other players will see any accessories you have equipped.",
        off: "You won't see accessories in-game, and other players won't see any accessories you have equipped.",
    },
    FieldDef {
        field: Field::Lore,
        name: "Show Lore",
        on: "Your lore will be visible in-game, and you'll see other players' lore too.",
        off: "Your lore will be hidden in-game, and you won't see other players' lore either.",
    },
    FieldDef {
        field: Field::Icons,
        name: "Show Icons",
        on: "Your nametag icon will be visible in-game, and you'll see other players' icons too.",
        off: "You won't see nametag icons in-game, but other players will still see yours.",
    },
    FieldDef {
        field: Field::OfflineIcons,
        name: "Show Offline Icons",
        on: "The nametag icons of any offline players will be visible in-game, but slightly faded.",
        off: "You won't see any offline nametag icons in-game, but yours will still be visible for others.",
    },
    FieldDef {
        field: Field::SpecialIcons,
        name: "Show Special Icons",
        on: "All special icons will be visible in-game.",
        off: "All special nametag icons in-game will be replaced with the default one.",
    },
    FieldDef {
        field: Field::ModpackIcons,
        name: "Use Modpack Icons",
        on: "Icons set by modpacks will be used instead of regular icons when available.",
        off: "You'll always see regular icons instead of modpack icons in-game.",
    },
    FieldDef {
        field: Field::OnlineActivity,
        name: "Show Online Activity",
        on: "Your nametag icon will show whether you are online or offline.",
        off: "Your nametag icon will always show as online, regardless of your actual status.",
    },
    FieldDef {
        field: Field::VisibilityOverrides,
        name: "Cosmetic Visibility Overrides",
        on: "You can customize accessories' visibility options on individual outfits.",
        off: "You'll use the default (combat-safe) accessory visibility options on all outfits.",
    },
];

// ------------------------------------------------------------------ cape services

/// One row of `Settings.externalCapes`, as `ExternalCapesScreen.CapeSetting` holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CapeRow {
    service: String,
    name: String,
    enabled: bool,
    replace: bool,
}

impl CapeRow {
    fn from_setting(setting: &ExternalCapeSetting) -> Self {
        let service = setting.service.clone().unwrap_or_default();
        Self {
            name: setting
                .name
                .clone()
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| service_name(&service)),
            service,
            enabled: setting.enabled,
            replace: setting.replace,
        }
    }
}

/// A service id's display name for a payload without one (`"minecraft-capes"` → "Minecraft Capes").
fn service_name(service: &str) -> String {
    let special = match service {
        "optifine" => Some("OptiFine"),
        "labymod" => Some("LabyMod"),
        "skinmc" => Some("SkinMC"),
        "" => Some("Unknown service"),
        _ => None,
    };
    if let Some(name) = special {
        return name.to_owned();
    }
    service
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Move row `index` one place towards the top (Java's drag reorder).
fn move_up(rows: &mut [CapeRow], index: usize) -> bool {
    if index == 0 || index >= rows.len() {
        return false;
    }
    rows.swap(index - 1, index);
    true
}

fn move_down(rows: &mut [CapeRow], index: usize) -> bool {
    if index + 1 >= rows.len() {
        return false;
    }
    rows.swap(index, index + 1);
    true
}

// ------------------------------------------------------------------ state

struct State {
    values: CloudValues,
    baseline: CloudValues,
    capes: Vec<CapeRow>,
    capes_baseline: Vec<CapeRow>,
    /// Whether the server says the active settings are the modpack's (`Settings.kind == "local"`).
    managed: bool,
    /// `account()` generation the values were taken from.
    generation: Option<u64>,
    /// A push is in flight; its completion pushes anything changed meanwhile.
    busy: bool,
    scroll: f32,
    /// `store().tick` before which the settings are not asked for again.
    retry_at: u64,
    error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            values: CloudValues::default(),
            baseline: CloudValues::default(),
            capes: Vec::new(),
            capes_baseline: Vec::new(),
            managed: false,
            generation: None,
            busy: false,
            scroll: 0.0,
            retry_at: 0,
            error: None,
        }
    }
}

impl State {
    /// The body of the next `POST /settings/cloud`, or `None` when nothing changed.
    fn pending(&self) -> Option<UpdateCloudSettingsDto> {
        if self.managed {
            return None;
        }
        let mut dto = self.values.diff(&self.baseline);
        if self.capes != self.capes_baseline {
            dto.external_capes = Some(
                self.capes
                    .iter()
                    .map(|cape| UpdateExternalCapeSettingDto {
                        service: cape.service.clone(),
                        enabled: cape.enabled,
                        replace: cape.replace,
                    })
                    .collect(),
            );
        }
        (!dto_empty(&dto)).then_some(dto)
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

// ------------------------------------------------------------------ layout

/// One row of the list: its text, its controls' boxes, and what a press on it means.
#[derive(Clone, Debug)]
struct Row {
    label: String,
    detail: Option<String>,
    rect: [f32; 4],
    toggle: Option<[f32; 4]>,
    up: Option<[f32; 4]>,
    down: Option<[f32; 4]>,
    hit: Option<Hit>,
    /// The toggle shows Enabled.
    on: bool,
    /// The toggle is drawn but cannot be pressed (modpack-managed, or owned by a parent setting).
    locked: bool,
    heading: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    /// A cape row: its own toggle, and the Up / Down buttons beside it.
    Cape(usize),
    /// A cloud setting row.
    Setting(usize),
}

impl Row {
    fn heading(label: &str, rect: [f32; 4]) -> Self {
        Self {
            label: label.to_owned(),
            detail: None,
            rect,
            toggle: None,
            up: None,
            down: None,
            hit: None,
            on: false,
            locked: false,
            heading: true,
        }
    }
}

/// Height of the whole list for `capes` cape services.
fn content_height(capes: usize) -> f32 {
    HEAD_H + capes as f32 * CAPE_H + 6.0 + HEAD_H + FIELDS.len() as f32 * SET_H
}

fn max_scroll(area: [f32; 4], capes: usize) -> f32 {
    (content_height(capes) - area[3]).max(0.0)
}

/// The rows, positioned inside `area` and scrolled by `scroll`.
fn rows(
    area: [f32; 4],
    capes: &[CapeRow],
    values: &CloudValues,
    managed: bool,
    scroll: f32,
) -> Vec<Row> {
    let [ax, ay, aw, _] = area;
    let right = ax + aw;
    let mut y = ay - scroll;
    let mut out = Vec::with_capacity(capes.len() + FIELDS.len() + 2);

    out.push(Row::heading("Cape Services", [ax, y, aw, HEAD_H]));
    y += HEAD_H;

    for (index, cape) in capes.iter().enumerate() {
        let down = [right - SMALL_W, y + (CAPE_H - 20.0) / 2.0, SMALL_W, 20.0];
        let up = [down[0] - GAP_X - SMALL_W, down[1], SMALL_W, 20.0];
        let toggle = [up[0] - GAP_X - TOGGLE_W, down[1], TOGGLE_W, 20.0];
        out.push(Row {
            label: cape.name.clone(),
            detail: None,
            rect: [ax, y, aw, CAPE_H],
            toggle: Some(toggle),
            up: Some(up),
            down: Some(down),
            hit: Some(Hit::Cape(index)),
            on: cape.enabled,
            locked: managed,
            heading: false,
        });
        y += CAPE_H;
    }

    y += 6.0;
    out.push(Row::heading("Cloud Settings", [ax, y, aw, HEAD_H]));
    y += HEAD_H;

    for (index, def) in FIELDS.iter().enumerate() {
        let toggle = [right - TOGGLE_W, y + 3.0, TOGGLE_W, 20.0];
        let on = values.value(def.field);
        out.push(Row {
            label: def.name.to_owned(),
            detail: Some((if on { def.on } else { def.off }).to_owned()),
            rect: [ax, y, aw, SET_H],
            toggle: Some(toggle),
            up: None,
            down: None,
            hit: Some(Hit::Setting(index)),
            on,
            locked: managed || values.locked(def.field),
            heading: false,
        });
        y += SET_H;
    }

    out
}

/// The list's viewport: below the title, above the footer.
fn content_area(rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = rect;
    [
        x + PAD,
        y + 36.0,
        (w - 2.0 * PAD).max(80.0),
        // The bottom strip holds the hint / status line, then the Done button.
        (h - 36.0 - 48.0).max(40.0),
    ]
}

fn clamp_scroll(area: [f32; 4], capes: usize, scroll: f32) -> f32 {
    scroll.clamp(0.0, max_scroll(area, capes))
}

fn inside(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] < rect[1] + rect[3]
}

/// Shorten `text` to at most `chars` characters, with a trailing ellipsis.
fn fit(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    if chars == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(chars - 1).collect();
    out.push('…');
    out
}

// ------------------------------------------------------------------ account plumbing

/// Take the account's settings once per account generation, so a save's echo (or another view's
/// change) refreshes the toggles without clobbering a value the user just flipped.
fn sync_from_account() {
    let (generation, user) = {
        let Some(guard) = account::try_account() else {
            return;
        };
        (guard.generation, guard.me.ready().cloned())
    };
    let Some(user) = user else { return };
    let seen = {
        let s = state();
        s.generation
    };
    if seen == Some(generation) {
        return;
    }
    let settings = user.active_settings.clone().unwrap_or_default();
    let managed = settings.kind.as_deref() == Some("local");
    let values = CloudValues::from_settings(&settings);
    let capes: Vec<CapeRow> = settings
        .external_capes
        .iter()
        .map(CapeRow::from_setting)
        .collect();
    let mut s = state();
    if s.busy {
        // The in-flight push owns the local values; the next tick retries.
        return;
    }
    s.values = values;
    s.baseline = values;
    s.capes_baseline = capes.clone();
    s.capes = capes;
    s.managed = managed;
    s.generation = Some(generation);
    s.error = None;
}

/// Push the changed settings (`CosmeticaSettingsScreen.updateCloudSettings`).
fn save() {
    let busy = {
        let s = state();
        s.busy
    };
    if busy {
        return;
    }
    let pending = {
        let s = state();
        s.pending()
    };
    let Some(dto) = pending else { return };
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    run_job(
        "settings-cloud",
        move |api| api.set_cloud_settings(&dto).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result: Result<CosmeticaUser, String>| {
            {
                let mut s = state();
                s.busy = false;
            }
            match result {
                Ok(_) => {
                    {
                        let mut s = state();
                        s.baseline = s.values;
                        s.capes_baseline = s.capes.clone();
                    }
                    account::changed();
                    ui().say(host, "Settings saved.", false);
                    // Anything changed while the push was in flight goes now.
                    save();
                }
                Err(e) => {
                    {
                        let mut s = state();
                        s.error = Some(format!("Could not save the settings: {e}"));
                    }
                    ui().say(host, format!("Could not save the settings: {e}"), true);
                }
            }
        },
    );
}

/// Flip one cloud setting and push the change (Java's `CycleButton` on the setting).
fn flip(field: Field) {
    let changed = {
        let mut s = state();
        if s.managed || s.values.locked(field) {
            false
        } else {
            s.values.flip(field);
            s.values != s.baseline
        }
    };
    if changed {
        save();
    }
}

/// Flip one external cape service (Java `CapeSetting`'s Enabled / Disabled button).
fn toggle_cape(index: usize) {
    {
        let mut s = state();
        if s.managed {
            return;
        }
        let Some(cape) = s.capes.get_mut(index) else {
            return;
        };
        cape.enabled = !cape.enabled;
    }
    save();
}

fn reorder_cape(index: usize, up: bool) {
    let moved = {
        let mut s = state();
        if s.managed {
            return;
        }
        if up {
            move_up(&mut s.capes, index)
        } else {
            move_down(&mut s.capes, index)
        }
    };
    if moved {
        save();
    }
}

// ------------------------------------------------------------------ view contract

/// The view opened (`ui/mod.rs` `open`).
pub fn on_open(host: &mut dyn ClientHost) {
    account::refresh(false);
    if ui().screen != Some(Screen::ExternalCapes) {
        // `open` closes the previous mod screen before it opens this one, and that close fires
        // `screen_closing`, which clears `Ui::screen`; put this view back so it draws and mounts.
        remount(host);
    }
}

/// Re-initialise the mod screen with this view as the one that is up.
fn remount(host: &mut dyn ClientHost) {
    host.mod_screen_close(MOD_ID);
    {
        let mut u = ui();
        u.screen = Some(Screen::ExternalCapes);
    }
    if !host.mod_screen_open(MOD_ID) {
        ui().screen = None;
    }
}

pub fn init_widgets(
    host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    let _ = host;
    let [x, y, w, h] = screen.rect;
    let cx = x + w / 2.0;
    let signed_in = account::signed_in();
    let done = [cx - 104.0, y + h - 26.0, 100.0, 20.0];
    let sign_in = [cx + 4.0, y + h - 26.0, 100.0, 20.0];
    widgets.add_button(Button::new(
        done,
        Text::translate("gui.done", Vec::new()),
        |_button, host| {
            super::open(host, Screen::Settings);
        },
    ));
    if !signed_in {
        widgets.add_button(Button::new(
            sign_in,
            Text::literal("Sign in to Cosmetica"),
            |_button, host| {
                hooks::request_login(host);
            },
        ));
    }
}

pub fn draw(_host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_10_10_10);
    let heading = "External Cape Settings";
    draw.text(
        heading,
        [x + w / 2.0 - draw.text_width(heading) / 2.0, y + 12.0],
        0xFF_FF_FF_FF,
        true,
    );

    if !account::signed_in() {
        let line = "Sign in to Cosmetica to change cape services and cloud settings.";
        draw.text(
            line,
            [x + w / 2.0 - draw.text_width(line) / 2.0, y + 52.0],
            0xFF_A0_A0_A0,
            false,
        );
        return;
    }

    let (values, capes, managed, scroll, error, ready) = {
        let s = state();
        (
            s.values,
            s.capes.clone(),
            s.managed,
            s.scroll,
            s.error.clone(),
            s.generation.is_some(),
        )
    };
    if !ready {
        let line = "Loading your settings...";
        draw.text(
            line,
            [x + w / 2.0 - draw.text_width(line) / 2.0, y + 52.0],
            0xFF_A0_A0_A0,
            false,
        );
        return;
    }

    let area = content_area(screen.rect);
    let scroll = clamp_scroll(area, capes.len(), scroll);
    if let Some(mut s) = try_state() {
        s.scroll = scroll;
    }
    let rows = rows(area, &capes, &values, managed, scroll);
    let _ = draw.with_scissor(area, &mut |clipped| {
        for row in &rows {
            if row.rect[1] + row.rect[3] < area[1] || row.rect[1] > area[1] + area[3] {
                continue;
            }
            if row.heading {
                clipped.text(
                    &row.label,
                    [row.rect[0], row.rect[1] + 4.0],
                    0xFF_FF_FF_FF,
                    true,
                );
                continue;
            }
            let text_width = row
                .toggle
                .map(|toggle| toggle[0] - row.rect[0] - 6.0)
                .unwrap_or(row.rect[2] - 8.0);
            let label = fit(&row.label, (text_width / 5.5).max(4.0) as usize);
            clipped.text(
                &label,
                [row.rect[0], row.rect[1] + 4.0],
                0xFF_E8_E8_E8,
                false,
            );
            if let Some(detail) = &row.detail {
                let detail = fit(detail, (row.rect[2] / 5.5).max(8.0) as usize);
                clipped.text(
                    &detail,
                    [row.rect[0], row.rect[1] + 16.0],
                    0xFF_9A_9A_9A,
                    false,
                );
            }
            if let Some(toggle) = row.toggle {
                paint_button(
                    clipped,
                    toggle,
                    row.on,
                    row.locked,
                    inside(toggle, screen.mouse),
                );
                centered(
                    clipped,
                    toggle,
                    if row.on { "Enabled" } else { "Disabled" },
                    if row.on { 0xFF_7C_FF_7C } else { 0xFF_C8_C8_C8 },
                );
            }
            for (rect, glyph) in [(row.up, "^"), (row.down, "v")] {
                let Some(rect) = rect else { continue };
                paint_button(clipped, rect, true, row.locked, inside(rect, screen.mouse));
                centered(clipped, rect, glyph, 0xFF_E0_E0_E0);
            }
        }
    });

    // The list's scrollbar, when it scrolls.
    let total = max_scroll(area, capes.len());
    if total > 0.0 {
        // Just outside the rows, in the screen's padding.
        let track = [area[0] + area[2] + 2.0, area[1], 3.0, area[3]];
        draw.fill(track, 0x40_FF_FF_FF);
        let frac = area[3] / content_height(capes.len());
        let handle_h = (area[3] * frac).max(12.0);
        let pos = (scroll / total).clamp(0.0, 1.0);
        draw.fill(
            [
                track[0],
                track[1] + (area[3] - handle_h) * pos,
                3.0,
                handle_h,
            ],
            0xA0_FF_FF_FF,
        );
    }

    // Footer: what the rows mean, and the last result.
    let hint = if managed {
        Some("These settings are currently being managed by your modpack.")
    } else if capes.is_empty() {
        Some("No external cape services are enabled for your account.")
    } else {
        None
    };
    if let Some(hint) = hint {
        draw.text(
            hint,
            [x + w / 2.0 - draw.text_width(hint) / 2.0, y + h - 42.0],
            0xFF_A0_A0_A0,
            false,
        );
    }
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
            [x + w / 2.0 - draw.text_width(&line) / 2.0, y + h - 42.0],
            colour,
            false,
        );
    }
}

/// A vanilla-looking button, painted with `fill` so it never depends on an atlas sprite name.
fn paint_button(draw: &mut dyn DrawContext, rect: [f32; 4], on: bool, locked: bool, hovered: bool) {
    let (fill, highlight, shade) = if locked {
        (0xFF_45_45_45, 0xFF_55_55_55, 0xFF_2A_2A_2A)
    } else if hovered {
        (0xFF_8A_99_9E, 0xFF_C6_D2_D6, 0xFF_3A_3A_3A)
    } else if on {
        (0xFF_6A_6A_6A, 0xFF_A8_A8_A8, 0xFF_2E_2E_2E)
    } else {
        (0xFF_5C_5C_5C, 0xFF_90_90_90, 0xFF_2A_2A_2A)
    };
    let [x, y, w, h] = rect;
    draw.fill(rect, fill);
    draw.fill([x, y, w, 1.0], highlight);
    draw.fill([x, y, 1.0, h], highlight);
    draw.fill([x, y + h - 1.0, w, 1.0], shade);
    draw.fill([x + w - 1.0, y, 1.0, h], shade);
}

fn centered(draw: &mut dyn DrawContext, rect: [f32; 4], text: &str, colour: u32) {
    draw.text(
        text,
        [
            rect[0] + rect[2] / 2.0 - draw.text_width(text) / 2.0,
            rect[1] + rect[3] / 2.0 - 4.0,
        ],
        colour,
        false,
    );
}

pub fn click(_host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 || !account::signed_in() {
        return false;
    }
    let (values, capes, managed, scroll) = {
        let s = state();
        (s.values, s.capes.clone(), s.managed, s.scroll)
    };
    let area = content_area(screen.rect);
    let scroll = clamp_scroll(area, capes.len(), scroll);
    for row in rows(area, &capes, &values, managed, scroll) {
        if !inside(row.rect, screen.mouse) {
            continue;
        }
        let Some(hit) = row.hit else { continue };
        match hit {
            Hit::Cape(index) => {
                if row.toggle.is_some_and(|rect| inside(rect, screen.mouse)) {
                    toggle_cape(index);
                } else if row.up.is_some_and(|rect| inside(rect, screen.mouse)) {
                    reorder_cape(index, true);
                } else if row.down.is_some_and(|rect| inside(rect, screen.mouse)) {
                    reorder_cape(index, false);
                }
            }
            Hit::Setting(index) => {
                if row.toggle.is_some_and(|rect| inside(rect, screen.mouse)) {
                    if let Some(def) = FIELDS.get(index) {
                        flip(def.field);
                    }
                }
            }
        }
        // A press anywhere on a row is ours, so it never falls through to the screen behind.
        return true;
    }
    false
}

pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    if delta == 0.0 || !account::signed_in() {
        return false;
    }
    let capes = {
        let s = state();
        s.capes.len()
    };
    let area = content_area(screen.rect);
    let max = max_scroll(area, capes);
    if max <= 0.0 {
        return false;
    }
    let mut s = state();
    s.scroll = (s.scroll - delta.signum() as f32 * (CAPE_H + 2.0 * GAP_X)).clamp(0.0, max);
    true
}

/// Escape closes the view through the host; nothing here owns a preview or a dialog.
pub fn key(_host: &dyn ClientHost, key: &str) -> bool {
    let _ = key;
    false
}

pub fn tick(_host: &mut dyn ClientHost) {
    sync_from_account();
    // A sign-in (or a dropped connection) that left the settings unseen: ask again every five
    // seconds until they arrive.
    let unseen = {
        let s = state();
        s.generation.is_none()
    };
    if !unseen || !account::signed_in() {
        return;
    }
    let now = {
        let st = crate::store::store();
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
        account::refresh(false);
    }
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn cape(service: &str, enabled: bool) -> CapeRow {
        CapeRow {
            service: service.to_owned(),
            name: service_name(service),
            enabled,
            replace: false,
        }
    }

    #[test]
    fn service_names_read_like_the_java_labels() {
        assert_eq!(service_name("minecraft-capes"), "Minecraft Capes");
        assert_eq!(service_name("mantle"), "Mantle");
        assert_eq!(service_name("optifine"), "OptiFine");
        assert_eq!(service_name("labymod"), "LabyMod");
        assert_eq!(service_name("skinmc"), "SkinMC");
        assert_eq!(service_name("poly-plus"), "Poly Plus");
        assert_eq!(service_name("official"), "Official");
        assert_eq!(service_name(""), "Unknown service");
    }

    #[test]
    fn a_payload_name_wins_over_the_service_id() {
        let setting = ExternalCapeSetting {
            service: Some("mantle".to_owned()),
            name: Some("Mantle (custom)".to_owned()),
            enabled: true,
            replace: true,
        };
        let row = CapeRow::from_setting(&setting);
        assert_eq!(row.name, "Mantle (custom)");
        assert!(row.enabled);
        assert!(row.replace);
        // An empty name falls back to the id's display name.
        let setting = ExternalCapeSetting {
            service: Some("minecraft-capes".to_owned()),
            name: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(CapeRow::from_setting(&setting).name, "Minecraft Capes");
    }

    #[test]
    fn icons_off_forces_its_dependents_off() {
        let values = CloudValues {
            show_icons: false,
            ..CloudValues::default()
        };
        let effective = values.effective();
        assert!(!effective.show_special_icons);
        assert!(!effective.show_offline_icons);
        // Which in turn forces modpack icons off.
        assert!(!effective.use_modpack_icons);
        assert!(values.locked(Field::SpecialIcons));
        assert!(values.locked(Field::OfflineIcons));
        assert!(values.locked(Field::ModpackIcons));
        // The user's own values are kept for when icons come back.
        assert!(values.user_value(Field::SpecialIcons));
        let mut again = values;
        again.flip(Field::SpecialIcons);
        assert!(again.show_special_icons, "a locked toggle cannot change");
    }

    #[test]
    fn special_icons_off_forces_modpack_icons_off() {
        let values = CloudValues {
            show_special_icons: false,
            ..CloudValues::default()
        };
        let effective = values.effective();
        assert!(!effective.use_modpack_icons);
        assert!(values.locked(Field::ModpackIcons));
        assert!(!values.locked(Field::Icons));
        // Icons stay independent.
        assert!(effective.show_icons);
    }

    #[test]
    fn flipping_reports_the_effective_value() {
        let mut values = CloudValues::default();
        values.flip(Field::Lore);
        assert!(!values.show_lore);
        assert!(!values.value(Field::Lore));
        values.flip(Field::Lore);
        assert!(values.value(Field::Lore));
    }

    #[test]
    fn diff_carries_only_the_changed_fields() {
        let base = CloudValues::default();
        let changed = CloudValues {
            show_lore: false,
            visibility_overrides: false,
            ..base
        };
        let dto = changed.diff(&base);
        assert_eq!(dto.show_lore, Some(false));
        assert_eq!(dto.allow_visibility_option_overrides, Some(false));
        assert_eq!(dto.show_accessories, None);
        assert_eq!(dto.show_icons, None);
        assert_eq!(dto.external_capes, None);
        assert!(!dto_empty(&dto));
        assert!(dto_empty(&CloudValues::default().diff(&base)));
    }

    #[test]
    fn pending_includes_the_cape_list_only_when_it_changed() {
        let mut state = State::default();
        assert!(state.pending().is_none());
        state.capes = vec![cape("mantle", true), cape("optifine", false)];
        let dto = state.pending().expect("the new cape list is a change");
        let capes = dto.external_capes.expect("external capes");
        assert_eq!(capes.len(), 2);
        assert_eq!(capes[0].service, "mantle");
        assert!(capes[0].enabled);
        assert!(!capes[1].enabled);
        // Once the server has it, nothing is pending any more.
        state.capes_baseline = state.capes.clone();
        assert!(state.pending().is_none());
        // A modpack-managed account never pushes.
        state.managed = true;
        state.capes.push(cape("official", true));
        assert!(state.pending().is_none());
    }

    #[test]
    fn reordering_moves_one_row_and_stops_at_the_ends() {
        let mut rows = vec![cape("a", true), cape("b", true), cape("c", true)];
        assert!(!move_up(&mut rows, 0));
        assert!(move_up(&mut rows, 1));
        assert_eq!(
            rows.iter().map(|r| r.service.as_str()).collect::<Vec<_>>(),
            ["b", "a", "c"]
        );
        assert!(move_down(&mut rows, 0));
        assert_eq!(
            rows.iter().map(|r| r.service.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(!move_down(&mut rows, 2));
    }

    #[test]
    fn rows_are_ordered_and_their_controls_sit_inside_them() {
        let area = [8.0, 40.0, 304.0, 120.0];
        let capes = vec![cape("mantle", true), cape("optifine", false)];
        let values = CloudValues::default();
        let rows = rows(area, &capes, &values, false, 0.0);
        assert_eq!(rows.len(), capes.len() + FIELDS.len() + 2);
        assert_eq!(rows[0].label, "Cape Services");
        assert!(rows[0].heading);
        assert_eq!(rows[1].label, "Mantle");
        assert!(rows[1].on);
        assert_eq!(rows[2].label, "OptiFine");
        assert!(!rows[2].on);
        assert_eq!(rows[3].label, "Cloud Settings");
        assert_eq!(rows[4].label, "Show Accessories");

        for row in rows.iter().filter(|row| !row.heading) {
            for rect in [row.toggle, row.up, row.down].into_iter().flatten() {
                assert!(rect[0] >= row.rect[0], "control starts inside its row");
                assert!(rect[0] + rect[2] <= row.rect[0] + row.rect[2]);
                assert!(rect[1] >= row.rect[1]);
                assert!(rect[1] + rect[3] <= row.rect[1] + row.rect[3]);
            }
            // Controls are right aligned: the last one ends at the row's right edge.
            if let Some(down) = row.down {
                assert!((down[0] + down[2] - (row.rect[0] + row.rect[2])).abs() < 0.001);
            } else if let Some(toggle) = row.toggle {
                assert!((toggle[0] + toggle[2] - (row.rect[0] + row.rect[2])).abs() < 0.001);
            }
        }
    }

    #[test]
    fn cape_row_controls_are_separate_hit_boxes() {
        let area = [8.0, 40.0, 304.0, 120.0];
        let capes = vec![cape("mantle", true)];
        let rows = rows(area, &capes, &CloudValues::default(), false, 0.0);
        let row = &rows[1];
        let toggle = row.toggle.expect("cape toggle");
        let up = row.up.expect("up button");
        let down = row.down.expect("down button");
        assert!(!inside(toggle, [up[0] + 1.0, up[1] + 1.0]));
        assert!(!inside(up, [down[0] + 1.0, down[1] + 1.0]));
        assert!(!inside(toggle, [down[0] + 1.0, down[1] + 1.0]));
        assert_eq!(row.hit, Some(Hit::Cape(0)));
    }

    #[test]
    fn scrolled_rows_move_up_by_the_scroll_offset() {
        let area = [8.0, 40.0, 304.0, 120.0];
        let capes = vec![cape("mantle", true)];
        let values = CloudValues::default();
        let still = rows(area, &capes, &values, false, 0.0);
        let scrolled = rows(area, &capes, &values, false, 30.0);
        for (a, b) in still.iter().zip(scrolled.iter()) {
            assert_eq!(b.rect[1], a.rect[1] - 30.0);
        }
    }

    #[test]
    fn the_list_scrolls_only_when_it_overflows() {
        let area = [8.0, 40.0, 304.0, 120.0];
        let height = content_height(2);
        assert_eq!(height, HEAD_H + 2.0 * CAPE_H + 6.0 + HEAD_H + SET_H * 8.0);
        assert_eq!(max_scroll(area, 2), (height - 120.0).max(0.0));
        assert_eq!(clamp_scroll(area, 2, -10.0), 0.0);
        assert_eq!(clamp_scroll(area, 2, 10_000.0), (height - 120.0).max(0.0));
    }

    #[test]
    fn fitted_text_never_overflows() {
        assert_eq!(fit("Show Accessories", 40), "Show Accessories");
        assert_eq!(fit("Show Accessories", 5), "Show…");
        assert_eq!(fit("Anything", 0), "");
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
            let area = content_area(rect);
            assert!(area[2] >= 80.0 && area[3] >= 40.0);
            // The hint line and the Done button have the space below the list.
            assert!(area[1] + area[3] <= h - 48.0 + 0.001);
            let rows = rows(
                area,
                &[cape("mantle", true)],
                &CloudValues::default(),
                false,
                0.0,
            );
            let row = &rows[1];
            let toggle = row.toggle.expect("toggle");
            let up = row.up.expect("up");
            assert!(toggle[0] >= row.rect[0] && toggle[0] + TOGGLE_W <= row.rect[0] + row.rect[2]);
            assert!(up[0] + SMALL_W <= row.rect[0] + row.rect[2]);
            // The name has room beside the three controls.
            assert!(toggle[0] - row.rect[0] > 60.0);
        }
    }

    #[test]
    fn a_managed_account_locks_every_row() {
        let area = [8.0, 40.0, 304.0, 120.0];
        let capes = vec![cape("mantle", true)];
        let rows = rows(area, &capes, &CloudValues::default(), true, 0.0);
        assert!(rows.iter().filter(|row| !row.heading).all(|row| row.locked));
    }
}
