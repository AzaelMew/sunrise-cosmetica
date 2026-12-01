//! The account's cloud settings, as Java's `CosmeticaSettingsScreen` (the eight `API_SETTINGS`) and
//! `ExternalCapesScreen` (the external-cape list) share them.
//!
//! Java keeps one `Setting` object per row exposed through `CosmeticaSettings.DISPLAY_SETTINGS`
//! (`CLIENT_SETTINGS` plus, once signed in, `API_SETTINGS`) and one
//! `CosmeticaSettings.externalCapeSettings`; both screens render the same objects and both push
//! changes with `POST /settings/cloud`. This module is that shared state: the settings screen draws
//! the `API_SETTINGS` rows and the capes screen the cape rows, and either screen's change is queued
//! here and saved once.
//!
//! Saving follows `CosmeticaSettingsScreen.updateCloudSettings` / `ExternalCapesScreen.unmount`: one
//! `POST /settings/cloud` carrying only the fields the user changed, with the whole external-cape
//! list in service order whenever its order or an `enabled` flag changed (`UpdateCloudSettingsDto`
//! leaves absent fields untouched, so one call covers both halves). Java pushes on unmount; this
//! pushes on every change and once more for anything changed while a push was in flight, which gives
//! the same end state without needing a close callback.
//!
//! Modpack management: the server says the active settings are a modpack profile
//! (`Settings.kind == "local"`), which is Java's `Setting.Management.MODPACK`. Rows are read-only
//! then, as Java's `CycleButton` was. `set_local_settings` would re-apply `pack_settings.json`,
//! which this port does not read (there is no modpack settings file handling in `crate::settings`),
//! so a managed account can switch to cloud settings but not back.
//!
//! Lock order: this state is never held while `account`, `store` or `ui` is called.

use super::{account, describe_error, run_job, ui};
use crate::api::{
    CosmeticaUser, ExternalCapeSetting, Settings as AccountSettings, UpdateCloudSettingsDto,
    UpdateExternalCapeSettingDto,
};
use mod_api::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

// ------------------------------------------------------------------ the cloud settings

/// The eight account settings of Java's `CosmeticaSettings.API_SETTINGS`, as user values.
///
/// Java keeps a user value, a modpack value and a parent-managed value per setting and shows the most
/// specific one; this port keeps the user value (the modpack value would come from
/// `pack_settings.json`, which it does not read) plus the parent-managed overrides of
/// `BooleanSetting.forceWhenOff`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloudValues {
    pub show_accessories: bool,
    pub show_lore: bool,
    pub show_icons: bool,
    pub show_offline_icons: bool,
    pub show_special_icons: bool,
    pub use_modpack_icons: bool,
    pub show_online_activity: bool,
    pub visibility_overrides: bool,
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
    /// (`settings/CosmeticaSettings.java:115-126`: `SHOW_SPECIAL_ICONS.forceWhenOff(USE_MODPACK_ICONS,
    /// false)`, `SHOW_ICONS.forceWhenOff(SHOW_SPECIAL_ICONS, false).forceWhenOff(SHOW_OFFLINE_ICONS,
    /// false)`).
    pub fn effective(&self) -> Self {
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

    /// Whether `field` is currently decided by its parent setting, so its own toggle does nothing
    /// (Java's `Setting.Management.PARENT_SETTING`, which disabled the `CycleButton`).
    pub fn locked(&self, field: Field) -> bool {
        let effective = self.effective();
        match field {
            Field::OfflineIcons | Field::SpecialIcons => !self.show_icons,
            Field::ModpackIcons => !effective.show_special_icons,
            _ => false,
        }
    }

    /// The value the game uses (`Setting.get`, i.e. after a parent setting's override).
    pub fn value(&self, field: Field) -> bool {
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
    pub fn user_value(&self, field: Field) -> bool {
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

    /// Flip one setting, unless a parent setting owns it (Java's button was disabled then).
    pub fn flip(&mut self, field: Field) {
        if self.locked(field) {
            return;
        }
        let on = !self.user_value(field);
        self.set_user_value(field, on);
    }

    /// The fields that differ from `base`, as `UpdateCloudSettingsDto` wants them: `None` means
    /// "do not touch" (`CosmeticaSettingsScreen.updateCloudSettings:118-158`).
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
pub fn dto_empty(dto: &UpdateCloudSettingsDto) -> bool {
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

/// One toggleable account setting (`CosmeticaSettings.API_SETTINGS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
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
pub struct FieldDef {
    pub field: Field,
    pub name: &'static str,
    pub on: &'static str,
    pub off: &'static str,
}

/// `CosmeticaSettings.API_SETTINGS` in the order `CosmeticaSettingsScreen` lists them.
pub const FIELDS: &[FieldDef] = &[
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
pub struct CapeRow {
    pub service: String,
    pub name: String,
    pub enabled: bool,
    pub replace: bool,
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
pub fn service_name(service: &str) -> String {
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
pub fn move_up(rows: &mut [CapeRow], index: usize) -> bool {
    if index == 0 || index >= rows.len() {
        return false;
    }
    rows.swap(index - 1, index);
    true
}

pub fn move_down(rows: &mut [CapeRow], index: usize) -> bool {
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

// ------------------------------------------------------------------ reads for the two screens

/// The user's values as the rows show them (after the `forceWhenOff` overrides).
pub fn values() -> CloudValues {
    state().values
}

pub fn managed() -> bool {
    state().managed
}

pub fn error() -> Option<String> {
    state().error.clone()
}

/// Whether the account's settings have arrived at least once.
pub fn ready() -> bool {
    state().generation.is_some()
}

/// Whether a save is in flight (the `Use Cloud Settings` button shows `Updating Settings...`).
pub fn busy() -> bool {
    state().busy
}

/// The external-cape services in their saved order.
pub fn capes() -> Vec<CapeRow> {
    state().capes.clone()
}

/// Whether the active settings are a modpack profile, so `Use Cloud Settings` is visible
/// (`CosmeticaSettings.USE_CLOUD_SETTINGS.isVisible` after `readModpackSettings`).
pub fn modpack_managed() -> bool {
    state().managed
}

// ------------------------------------------------------------------ account plumbing

/// Take the account's settings once per account generation, so a save's echo (or another view's
/// change) refreshes the toggles without clobbering a value the user just flipped.
pub fn sync_from_account() {
    let (generation, user) = {
        let Some(guard) = account::try_account() else {
            return;
        };
        (guard.generation, guard.me.ready().cloned())
    };
    let Some(user) = user else { return };
    let seen = state().generation;
    if seen == Some(generation) {
        return;
    }
    let settings = user.active_settings.clone().unwrap_or_default();
    let managed = is_managed(&settings);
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

/// Java's `Setting.Management.MODPACK`: the server's active settings are a modpack profile.
fn is_managed(settings: &AccountSettings) -> bool {
    settings.kind.as_deref() == Some("local")
}

/// Ask the account for its settings again while they have never arrived (a sign-in or a dropped
/// connection). Called from both screens' ticks; cheap when the account is already loaded.
pub fn tick() {
    sync_from_account();
    let unseen = state().generation.is_none();
    if !unseen || !account::signed_in() {
        return;
    }
    let now = crate::store::store().tick;
    let due = now >= state().retry_at;
    if due {
        state().retry_at = now + 100;
        account::refresh(false);
    }
}

/// Push the changed settings (`CosmeticaSettingsScreen.updateCloudSettings`).
pub fn save() {
    if state().busy {
        return;
    }
    let Some(dto) = state().pending() else { return };
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    run_job(
        "settings-cloud",
        move |api| api.set_cloud_settings(&dto).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result: Result<CosmeticaUser, String>| {
            state().busy = false;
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
                    state().error = Some(format!("Could not save the settings: {e}"));
                    ui().say(host, format!("Could not save the settings: {e}"), true);
                }
            }
        },
    );
}

/// Flip one cloud setting and push the change (Java's `CycleButton` on the setting).
pub fn flip(field: Field) {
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
pub fn toggle_cape(index: usize) {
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

pub fn reorder_cape(index: usize, up: bool) {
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

/// `USE_CLOUD_SETTINGS` pressed: Java sends an empty `UpdateCloudSettingsDto` to drop the modpack
/// profile when switching to cloud settings (`CosmeticaSettings.java:96-101`). Switching back needs
/// `pack_settings.json`, which this port does not read, so that direction only reports.
pub fn use_cloud_settings() {
    if !state().managed {
        ui().note("The modpack's settings file is not read by this port, so it cannot be re-applied.");
        return;
    }
    let dto = UpdateCloudSettingsDto::default();
    {
        let mut s = state();
        s.busy = true;
        s.error = None;
    }
    run_job(
        "settings-cloud",
        move |api| api.set_cloud_settings(&dto).map_err(|e| describe_error(&e)),
        |host: &mut dyn ClientHost, result: Result<CosmeticaUser, String>| {
            state().busy = false;
            match result {
                Ok(_) => {
                    state().managed = false;
                    account::changed();
                    ui().say(host, "Now using your cloud settings.", false);
                    sync_from_account();
                }
                Err(e) => {
                    state().error = Some(format!("Could not update the settings: {e}"));
                    ui().say(host, format!("Could not update the settings: {e}"), true);
                }
            }
        },
    );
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
    fn a_local_profile_is_the_managed_one() {
        let mut settings = AccountSettings::default();
        assert!(!is_managed(&settings));
        settings.kind = Some("cloud".to_owned());
        assert!(!is_managed(&settings));
        settings.kind = Some("local".to_owned());
        assert!(is_managed(&settings));
    }
}
