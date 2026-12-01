//! In-game Cosmetica UI, ported from the Java mod's `gui/` package onto Sunrise's screen hooks.
//!
//! One mod screen (`ClientHost::mod_screen_open("cosmetica")`) carries all three views; [`Ui::screen`]
//! says which one is up:
//!
//! * [`Screen::Settings`] — every toggle in [`crate::settings::FIELDS`], the sign-in status and the
//!   sign-in/out buttons (Java `CosmeticaSettingsScreen`).
//! * [`Screen::Wheel`] — the radial outfit wheel (Java `OutfitWheelScreen`).
//! * [`Screen::Sniper`] — the read-only view of the outfit of the player under the crosshair
//!   (Java `SnipeScreen`).
//!
//! Threading: every HTTP call runs on a short-lived worker thread and pushes its outcome into
//! [`Ui::results`]; `pump` applies those on the client thread from `client_tick_post`. No worker takes
//! the store lock while it is doing I/O, and the store is never locked while the UI lock is held.

pub mod account;
pub mod browse;
pub mod capes;
pub mod cloud_settings;
pub mod home;
pub mod hooks;
pub mod menu_end;
pub mod preview3d;
pub mod rotate;
pub mod settings_screen;
pub mod style;
pub mod wardrobe;
pub mod sniper;
pub mod tex;
pub mod wheel;

use crate::api::{self, Api, Outfit};
use crate::settings;
use crate::store::store;
use mod_api::ClientHost;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// The mod id whose screen all views are drawn on (`host.mod_screen_open(MOD_ID)`).
pub const MOD_ID: &str = "cosmetica";

/// Whether a view that draws the local player's 3D preview is open. The player layer captures the
/// copy's cosmetics only then (`crate::gui_capture`), so the vanilla inventory's player costs
/// nothing and keeps its stock layers.
static PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by `screen_render_pre` (and cleared each tick).
pub fn preview_wanted(open: bool) {
    PREVIEW.store(open, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the layer should capture a screen's copy of the player for `preview3d`.
pub fn preview_open() -> bool {
    PREVIEW.load(std::sync::atomic::Ordering::Relaxed)
}

/// Which view of the mod screen is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Settings,
    Wheel,
    Sniper,
    Home,
    Browse,
    Wardrobe,
    StyleNametag,
    ExternalCapes,
}

/// A value fetched from the API, as the UI sees it.
#[derive(Clone, Debug, Default)]
pub enum Load<T> {
    /// Nothing asked yet.
    #[default]
    NotAsked,
    /// A worker is fetching it.
    Loading,
    Ready(T),
    Failed(String),
}

impl<T> Load<T> {
    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Load::Loading)
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Load::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// What one worker sends back. Applied by [`pump`] on the client thread.
pub enum Outcome {
    /// `Api::own_outfits`.
    Outfits(Result<Vec<Outfit>, String>),
    /// `Api::equip_outfit` / `Api::unequip`.
    Equipped { what: String, result: Result<(), String> },
    /// `Api::copy_outfit`.
    Copied { what: String, result: Result<Outfit, String> },
    /// The public/usable flags of one outfit (`Api::outfit`), for the sniper's copy rule.
    OutfitMeta { id: String, result: Result<Option<Outfit>, String> },
    /// Anything else: a closure the client thread runs (see [`run_job`]).
    Apply(Box<dyn FnOnce(&mut dyn ClientHost) + Send>),
}

/// Run `work` on a worker thread with an [`Api`] (signed in when a JWT is present), then `done` with
/// its result on the client thread in the next tick. Never call this while holding a lock `done` takes.
pub fn run_job<T: Send + 'static>(
    name: &str,
    work: impl FnOnce(&Api) -> T + Send + 'static,
    done: impl FnOnce(&mut dyn ClientHost, T) + Send + 'static,
) {
    let jwt = jwt();
    spawn(name, move || {
        let value = work(&api(jwt));
        Outcome::Apply(Box::new(move |host| done(host, value)))
    });
}

/// One readable line for an API error (public for the views).
pub fn describe_error(e: &api::ApiError) -> String {
    describe(e)
}

/// The player the sniper is looking at.
#[derive(Clone, Debug)]
pub struct SnipeTarget {
    pub uuid: u128,
    pub name: String,
    /// The target's equipped outfit, as `Api::outfit` describes it (public flag, usable flag).
    pub meta: Load<Option<Outfit>>,
}

pub struct Ui {
    /// The view that is up, if the mod screen is open.
    pub screen: Option<Screen>,
    /// `store().tick` when the screen opened (hold detection for the wheel).
    pub opened_tick: u64,
    /// Worker results waiting for the client thread.
    pub results: Vec<Outcome>,
    /// Last line shown at the bottom of a screen, with the tick it was set.
    pub status: Option<(String, u64)>,
    /// The signed-in user's outfits (the wheel and the sniper's identity check use them).
    pub outfits: Load<Vec<Outfit>>,
    /// Wheel page (each page holds [`wheel::SECTORS`] outfits).
    pub wheel_page: i32,
    /// Ticks the outfit-wheel key has been up while the wheel is open (hold-to-show).
    pub wheel_hold: u8,
    pub snipe: Option<SnipeTarget>,
    /// Kupe's parent chain: the Cosmetica screens to return to (Done/Escape go back one, as
    /// `KupeScreen.onClose` sets the parent screen).
    pub parents: Vec<Screen>,
    /// Escape asked to go back; done on the next tick (the key hook can't open screens).
    pub pending_back: bool,
    /// Set while `open` swaps our screen for another, so `screen_closing` knows it isn't a close.
    pub switching: bool,
}

impl Ui {
    fn new() -> Self {
        Self {
            screen: None,
            opened_tick: 0,
            results: Vec::new(),
            status: None,
            outfits: Load::NotAsked,
            wheel_page: 0,
            wheel_hold: 0,
            snipe: None,
            parents: Vec::new(),
            pending_back: false,
            switching: false,
        }
    }

    /// Show `msg` at the bottom of the open screen only.
    pub fn note(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.status = Some((msg, store().tick));
    }

    /// Show `msg` at the bottom of the open screen (and in chat when it is a failure).
    pub fn say(&mut self, host: &mut dyn ClientHost, msg: impl Into<String>, chat: bool) {
        let msg = msg.into();
        if chat {
            let _ = host.chat_line(mod_api::Text::literal(format!("[Cosmetica] {msg}")));
        }
        self.status = Some((msg, store().tick));
    }
}

pub fn ui() -> MutexGuard<'static, Ui> {
    match ui_mutex().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Whether one of the UI views is up (its thumbnails and icons are in the texture store).
pub fn is_open() -> bool {
    ui().screen.is_some()
}

/// Non-blocking access for draw callbacks: skip a frame rather than stall the renderer.
pub fn try_ui() -> Option<MutexGuard<'static, Ui>> {
    match ui_mutex().try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

fn ui_mutex() -> &'static Mutex<Ui> {
    static UI: OnceLock<Mutex<Ui>> = OnceLock::new();
    UI.get_or_init(|| Mutex::new(Ui::new()))
}

/// Open view `kind` on the mod screen, replacing whatever is open.
pub fn open(host: &mut dyn ClientHost, kind: Screen) {
    let tick = store().tick;
    let ours = host.mod_screen() == Some(MOD_ID);
    {
        let mut u = ui();
        let prev = if ours { u.screen } else { None };
        match prev {
            None => u.parents.clear(),
            Some(prev) => {
                if let Some(at) = u.parents.iter().position(|s| *s == kind) {
                    // Going back to a screen already in the chain (Done, Back, Escape).
                    u.parents.truncate(at);
                } else if prev != kind && !matches!(prev, Screen::Wheel | Screen::Sniper) {
                    u.parents.push(prev);
                }
            }
        }
        u.switching = true;
    }
    // Replace any open screen (the mod screen included) so `screen_init_post` mounts this view's
    // widgets; the engine discards the previous screen's mounted widgets after the callback returns.
    // Closing runs `hooks::screen_closing` at once, which forgets the view: set it afterwards.
    host.mod_screen_close(MOD_ID);
    {
        let mut u = ui();
        u.switching = false;
        u.screen = Some(kind);
        u.opened_tick = tick;
        u.status = None;
        if kind == Screen::Wheel {
            u.wheel_page = 0;
        }
    }
    if !host.mod_screen_open(MOD_ID) {
        let mut u = ui();
        u.screen = None;
        u.parents.clear();
    }
    match kind {
        Screen::Wheel => request_outfits(false),
        Screen::Sniper => request_snipe_meta(),
        Screen::Settings => {
            // The Java settings screen re-reads the own user so `DISPLAY_SETTINGS` is complete.
            account::refresh(false);
        }
        Screen::Home => home::on_open(host),
        Screen::Browse => browse::on_open(host),
        Screen::Wardrobe => wardrobe::on_open(host),
        Screen::StyleNametag => style::on_open(host),
        Screen::ExternalCapes => capes::on_open(host),
    }
}

/// Java's `Screens.closeCurrentScreen` / Escape on a Kupe screen: return to the Cosmetica screen
/// this one was opened from, or close if there is none.
pub fn back(host: &mut dyn ClientHost) {
    let parent = {
        let mut u = ui();
        u.pending_back = false;
        u.parents.last().copied()
    };
    match parent {
        Some(parent) => open(host, parent),
        None => close(host),
    }
}

/// Close the mod screen, if it is ours.
pub fn close(host: &mut dyn ClientHost) {
    if host.mod_screen() == Some(MOD_ID) {
        host.mod_screen_close(MOD_ID);
        let mut u = ui();
        u.screen = None;
        u.snipe = None;
        u.parents.clear();
    }
}

// ---------------------------------------------------------------- worker jobs

fn api(jwt: Option<String>) -> Api {
    match jwt {
        Some(jwt) => Api::with_base_and_jwt(api::DEFAULT_BASE, jwt),
        None => Api::new(),
    }
}

fn spawn(name: &str, job: impl FnOnce() -> Outcome + Send + 'static) {
    let _ = std::thread::Builder::new().name(format!("cosmetica-ui-{name}")).spawn(move || {
        let outcome = job();
        ui().results.push(outcome);
    });
}

/// The JWT to authenticate a call with, read once on the game thread.
pub fn jwt() -> Option<String> {
    store().jwt.clone()
}

/// Fetch the account's outfits (`GET /outfits`). No-op while a fetch is in flight.
pub fn request_outfits(force: bool) {
    let Some(jwt) = jwt() else {
        let mut u = ui();
        u.outfits = Load::Failed("signed out".into());
        return;
    };
    {
        let mut u = ui();
        if u.outfits.is_loading() && !force {
            return;
        }
        u.outfits = Load::Loading;
    }
    spawn("outfits", move || {
        let r = api(Some(jwt)).own_outfits().map_err(|e| describe(&e));
        Outcome::Outfits(r)
    });
}

/// Equip one of the account's outfits (`POST /outfits/{id}`).
pub fn request_equip(id: String, name: String) {
    let Some(jwt) = jwt() else {
        ui().note("Sign in to equip outfits.");
        return;
    };
    ui().note(format!("Equipping {name}..."));
    spawn("equip", move || {
        let r = api(Some(jwt)).equip_outfit(&id).map(|_| ()).map_err(|e| describe(&e));
        Outcome::Equipped { what: name, result: r }
    });
}

/// Unequip the account's outfit (`DELETE /outfits`).
pub fn request_unequip() {
    let Some(jwt) = jwt() else {
        ui().note("Sign in to change outfits.");
        return;
    };
    ui().note("Unequipping...");
    spawn("unequip", move || {
        let r = api(Some(jwt)).unequip().map(|_| ()).map_err(|e| describe(&e));
        Outcome::Equipped { what: "no outfit".into(), result: r }
    });
}

/// Copy someone else's outfit into the account (`PUT /outfits/{id}`).
pub fn request_copy(id: String, name: String) {
    let Some(jwt) = jwt() else { return };
    spawn("copy", move || {
        let r = api(Some(jwt)).copy_outfit(&id, true).map_err(|e| describe(&e));
        Outcome::Copied { what: name, result: r }
    });
}

/// Ask the API whether the sniper's target outfit is public (`GET /outfits/{id}`, anonymous).
fn request_snipe_meta() {
    let id = {
        let u = ui();
        let Some(target) = &u.snipe else { return };
        if target.meta.is_loading() {
            return;
        }
        match store().cosmetics(target.uuid).and_then(|c| c.outfit_id.clone()) {
            Some(id) => id,
            None => return,
        }
    };
    if let Some(t) = ui().snipe.as_mut() {
        t.meta = Load::Loading;
    }
    spawn("outfit-meta", move || {
        let r = api(None).outfit(&id).map_err(|e| describe(&e));
        Outcome::OutfitMeta { id, result: r }
    });
}

/// `ApiError` → one readable line.
fn describe(e: &api::ApiError) -> String {
    if e.is_unauthorized() {
        "the session is not signed in any more".to_owned()
    } else if e.is_offline() {
        "the Cosmetica API is unreachable".to_owned()
    } else {
        format!("{e:?}")
    }
}

// ---------------------------------------------------------------- applying results

/// Apply worker results and finish a wheel/sniper that ran out of work. Client thread only.
pub fn pump(host: &mut dyn ClientHost) {
    let Some(mut guard) = try_ui() else { return };
    let outcomes = std::mem::take(&mut guard.results);
    drop(guard);
    if outcomes.is_empty() {
        return;
    }
    for outcome in outcomes {
        match outcome {
            Outcome::Outfits(Ok(list)) => {
                // Java `OutfitWheelScreen.tick`: start on the page of the equipped outfit.
                let selected = {
                    let st = store();
                    st.local_uuid.and_then(|uuid| st.cosmetics(uuid)).and_then(|c| c.outfit_id.clone())
                };
                let mut u = ui();
                if u.screen == Some(Screen::Wheel) {
                    if let Some(index) = selected.and_then(|id| list.iter().position(|o| o.id.as_deref() == Some(id.as_str()))) {
                        u.wheel_page = (index / wheel::SECTORS) as i32;
                    }
                }
                u.outfits = Load::Ready(list);
            }
            Outcome::Outfits(Err(e)) => ui().outfits = Load::Failed(e),
            Outcome::Equipped { what, result } => match result {
                Ok(()) => {
                    ui().say(host, format!("Now wearing {what}."), false);
                    invalidate_self();
                    request_outfits(true);
                }
                Err(e) => ui().say(host, format!("Could not change the outfit: {e}"), true),
            },
            Outcome::Copied { what, result } => match result {
                Ok(outfit) => {
                    let name = outfit.name.clone().unwrap_or(what);
                    ui().say(host, format!("Copied {name} into your outfits and equipped it."), false);
                    invalidate_self();
                    request_outfits(true);
                }
                Err(e) => ui().say(host, format!("Could not copy the outfit: {e}"), true),
            },
            Outcome::Apply(f) => f(host),
            Outcome::OutfitMeta { id, result } => {
                let mut u = ui();
                if let Some(target) = u.snipe.as_mut() {
                    match result {
                        Ok(outfit) => {
                            let matches = outfit.as_ref().and_then(|o| o.id.as_deref()) == Some(id.as_str());
                            target.meta = Load::Ready(if matches { outfit } else { None });
                        }
                        Err(e) => target.meta = Load::Failed(e),
                    }
                }
            }
        }
    }
}

/// Ask the store to look the local player's cosmetics up again after an outfit change.
pub fn invalidate_self() {
    // Read the uuid in its own statement: a guard taken in an `if let` scrutinee lives on into the
    // body, and `store()` is not reentrant.
    let local = store().local_uuid;
    if let Some(uuid) = local {
        store().invalidate_player(uuid);
    }
}

/// Write the current settings to `<config>/cosmetica/settings.json`.
pub fn save_settings() {
    let (dir, settings) = {
        let st = store();
        (
            st.cache_dir.as_ref().and_then(|c| c.parent().map(|p| p.to_path_buf())),
            st.settings.clone(),
        )
    };
    match dir {
        Some(dir) => {
            if let Err(e) = settings::save(&dir, &settings) {
                eprintln!("cosmetica: could not save settings: {e}");
                ui().status = Some((format!("Settings not saved: {e}"), store().tick));
            }
        }
        None => {
            eprintln!("cosmetica: no config folder yet, settings not saved");
        }
    }
}
