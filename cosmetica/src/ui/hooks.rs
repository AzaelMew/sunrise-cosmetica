//! Hooks glue: registration (key mappings, config screen), the "Cosmetica..." entry points on the
//! pause and Options screens, key polling, and dispatch of the three views to their modules.
//!
//! Java counterparts: `Keybinds.java` (the three mappings and their polling), `mixin/button/
//! OptionsScreenMixin.java` (the button that opens the menu) and `ModMenuCompat.java` (the Mods
//! screen entry, here `Registrar::register_config_screen`).

use super::{Load, MOD_ID, Screen, SnipeTarget, close, open, preview_wanted, pump, settings_screen, sniper, try_ui, ui, wheel};
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;
use std::sync::Arc;

/// Controls ids; the mapping labels are the Java lang strings' English text.
pub const CUSTOMISE: &str = "customise";
pub const SELECT_OUTFIT: &str = "select_outfit";
pub const SNIPE: &str = "snipe";

/// Declare the three Controls bindings. Java: `Keybinds.java:29-56` (Right Shift, grave, middle mouse).
pub fn register_keys(r: &mut dyn Registrar) {
    r.register_key_mapping(
        KeyRegistration::new(CUSTOMISE, "key.keyboard.right.shift")
            .label("Customize Outfit")
            .context(KeyConflictContext::Universal),
    );
    r.register_key_mapping(
        KeyRegistration::new(SELECT_OUTFIT, "key.keyboard.grave.accent")
            .label("Outfit Wheel")
            .context(KeyConflictContext::Universal),
    );
    r.register_key_mapping(
        KeyRegistration::new(SNIPE, "key.mouse.middle")
            .label("Outfit Sniper")
            .context(KeyConflictContext::Universal),
    );
}

/// Options > Mods > Cosmetica > Config opens the settings view (Java `ModMenuCompat`).
pub fn register_config_screen(r: &mut dyn Registrar) {
    let factory: Arc<dyn ConfigScreenFactory> = Arc::new(|_host: &dyn ClientHost| {
        let tick = store().tick;
        let mut u = ui();
        u.screen = Some(Screen::Settings);
        u.opened_tick = tick;
        u.status = None;
        true
    });
    if let Err(e) = r.register_config_screen(factory) {
        eprintln!("cosmetica: could not register the config screen: {e}");
    }
}

// ------------------------------------------------------------------ sign in / out
//
// The authentication session is a separate task: it is the only code that may fill `Store::jwt`.
// Until it lands these two entry points are the single place the UI asks for it, and they only
// report. Replace their bodies with the real sign-in/sign-out calls (the same ones a
// `/cosmetica login` / `/cosmetica logout` command would run); nothing else in the UI needs to know.

/// Placeholder for "sign in": the auth task owns the browser flow and writes `Store::jwt`.
///
/// TODO(integrator): call the real sign-in here (fill `store().jwt` when it succeeds).
pub fn request_login(host: &mut dyn ClientHost) -> String {
    crate::session::login(host);
    "signing in".to_owned()
}

/// Placeholder for "sign out": the auth task owns clearing the session.
///
/// TODO(integrator): call the real sign-out here (clear `store().jwt` and the cached session).
pub fn request_logout(host: &mut dyn ClientHost) -> String {
    crate::session::logout(host);
    "signed out".to_owned()
}

// ------------------------------------------------------------------ screen_init_post

/// `ScreenEvent.Init.Post`: mount this view's buttons, plus the "Cosmetica..." entry points.
pub fn screen_init_post(host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
    if event.screen.mod_screen == Some(MOD_ID) {
        match ui().screen {
            Some(Screen::Settings) => settings_screen::init_widgets(host, event.screen, event.widgets),
            Some(Screen::Sniper) => sniper::init_widgets(host, event.screen, event.widgets),
            Some(Screen::Home) => super::home::init_widgets(host, event.screen, event.widgets),
            Some(Screen::Browse) => super::browse::init_widgets(host, event.screen, event.widgets),
            Some(Screen::Wardrobe) => super::wardrobe::init_widgets(host, event.screen, event.widgets),
            Some(Screen::StyleNametag) => super::style::init_widgets(host, event.screen, event.widgets),
            Some(Screen::ExternalCapes) => super::capes::init_widgets(host, event.screen, event.widgets),
            // The wheel is drawn and hit-tested as a wheel (Java draws it with a canvas too).
            Some(Screen::Wheel) | None => {}
        }
        return;
    }
    if matches!(event.screen.id, "paused" | "options") {
        add_menu_button(event.screen, event.widgets);
    }
}

/// The "Cosmetica..." button, bottom right of the pause and Options screens so it keeps clear of
/// vanilla's own column of buttons.
fn add_menu_button(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let [x, y, w, h] = screen.rect;
    let rect = [x + w - 112.0, y + h - 26.0, 104.0, 20.0];
    widgets.add_button(Button::new(rect, Text::literal("Cosmetica..."), |_state, host| {
        open(host, Screen::Home);
    }));
}

// ------------------------------------------------------------------ drawing

/// `screen_render_pre`: draw the open view under its mounted widgets.
pub fn screen_render_pre(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) -> Flow {
    if screen.mod_screen != Some(MOD_ID) {
        preview_wanted(false);
        return Flow::Continue;
    }
    let Some(u) = try_ui() else { return Flow::Continue };
    // These views draw the local player; the layer captures its cosmetics for the CPU overlay.
    preview_wanted(matches!(
        u.screen,
        Some(Screen::Home | Screen::Browse | Screen::Wardrobe | Screen::StyleNametag)
    ));
    if !matches!(u.screen, Some(Screen::Wheel) | Some(Screen::Sniper) | None) {
        // Vanilla's `Screen.renderBackground` for the Java menus: blur, then the dark in-world
        // menu background (or the opaque one with no world).
        let in_world = host.local_player().is_some();
        if in_world && host.menu_blur_radius() > 0.0 {
            host.apply_screen_blur();
        }
        draw.draw_menu_background(screen.rect, in_world);
    }
    match u.screen {
        Some(Screen::Settings) => {
            // The screen reads its own state: release the UI lock before drawing (and so the
            // status line can be read with `try_ui`).
            drop(u);
            settings_screen::draw(host, draw, screen);
        }
        Some(Screen::Wheel) => wheel::draw(draw, screen, &u),
        Some(Screen::Sniper) => sniper::draw(host, draw, screen, &u),
        Some(other) => {
            // The new views keep their own state: release the UI lock before drawing.
            drop(u);
            match other {
                Screen::Home => super::home::draw(host, draw, screen),
                Screen::Browse => super::browse::draw(host, draw, screen),
                Screen::Wardrobe => super::wardrobe::draw(host, draw, screen),
                Screen::StyleNametag => super::style::draw(host, draw, screen),
                Screen::ExternalCapes => super::capes::draw(host, draw, screen),
                _ => {}
            }
        }
        None => {}
    }
    Flow::Continue
}

// ------------------------------------------------------------------ input

/// `screen_mouse_button_pressed_pre`: the wheel's hit test. Mounted widgets handle the rest.
pub fn screen_mouse_button_pressed_pre(
    _host: &mut dyn ClientHost,
    event: &mut ScreenMouseButtonPressedPreEvent<'_>,
) -> Flow {
    if event.screen.mod_screen != Some(MOD_ID) {
        return Flow::Continue;
    }
    let view = ui().screen;
    let consumed = match view {
        Some(Screen::Wheel) => wheel::click(event.screen, event.button),
        Some(Screen::Settings) => settings_screen::click(_host, event.screen, event.button),
        Some(Screen::Home) => super::home::click(_host, event.screen, event.button),
        Some(Screen::Browse) => super::browse::click(_host, event.screen, event.button),
        Some(Screen::Wardrobe) => super::wardrobe::click(_host, event.screen, event.button),
        Some(Screen::StyleNametag) => super::style::click(_host, event.screen, event.button),
        Some(Screen::ExternalCapes) => super::capes::click(_host, event.screen, event.button),
        _ => false,
    };
    if consumed {
        event.cancelled = true;
    }
    Flow::Continue
}

/// `screen_mouse_moved_pre`: pointer motion over our screen, which continues a preview drag
/// (Java `RotatableGUIPlayer.mouseMoved`). It fires for every move, button or not, so a view's own
/// rotation decides whether anything happens. Never cancelled: the screen's hover and drag
/// handling still has to run.
pub fn screen_mouse_moved_pre(_host: &mut dyn ClientHost, event: &mut ScreenMouseMovedPreEvent<'_>) -> Flow {
    if event.screen.mod_screen != Some(MOD_ID) {
        return Flow::Continue;
    }
    let view = ui().screen;
    let mouse = event.screen.mouse;
    match view {
        Some(Screen::Home) => super::home::rotate_moved(mouse),
        Some(Screen::Browse) => super::browse::rotate_moved(mouse),
        Some(Screen::Wardrobe) => super::wardrobe::rotate_moved(mouse),
        Some(Screen::StyleNametag) => super::style::rotate_moved(mouse),
        _ => {}
    }
    Flow::Continue
}

/// `screen_mouse_button_released_pre`: the release ends a preview drag (Java `mouseReleased`); the
/// preview keeps the yaw it was left at. Never cancelled: a release the screen took ends the drag
/// or scroll it began.
pub fn screen_mouse_button_released_pre(
    _host: &mut dyn ClientHost,
    event: &mut ScreenMouseButtonReleasedPreEvent<'_>,
) -> Flow {
    if event.screen.mod_screen != Some(MOD_ID) {
        return Flow::Continue;
    }
    let view = ui().screen;
    match view {
        Some(Screen::Home) => super::home::rotate_release(),
        Some(Screen::Browse) => super::browse::rotate_release(),
        Some(Screen::Wardrobe) => super::wardrobe::rotate_release(),
        Some(Screen::StyleNametag) => super::style::rotate_release(),
        _ => {}
    }
    Flow::Continue
}

/// `screen_key_pressed_pre`: keys for the views that take them (search fields, Escape-back).
pub fn screen_key_pressed_pre(host: &mut dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
    if event.screen.mod_screen != Some(MOD_ID) {
        return Flow::Continue;
    }
    let view = ui().screen;
    let consumed = match view {
        Some(Screen::Wheel) => wheel::key(host, event.key),
        Some(Screen::Settings) => settings_screen::key(host, event.key),
        Some(Screen::Home) => super::home::key(host, event.key),
        Some(Screen::Browse) => super::browse::key(host, event.key),
        Some(Screen::Wardrobe) => super::wardrobe::key(host, event.key),
        Some(Screen::StyleNametag) => super::style::key(host, event.key),
        Some(Screen::ExternalCapes) => super::capes::key(host, event.key),
        _ => false,
    };
    let consumed = consumed || {
        // Escape on a screen opened from another Cosmetica screen returns to it (Kupe's parent).
        let mut u = ui();
        let back = event.key == "key.keyboard.escape" && !u.parents.is_empty();
        if back {
            u.pending_back = true;
        }
        back
    };
    if consumed {
        event.cancelled = true;
    }
    Flow::Continue
}

/// `screen_mouse_scrolled_pre`: page the wheel with the mouse wheel (Java: three ways to page).
pub fn screen_mouse_scrolled_pre(
    _host: &mut dyn ClientHost,
    event: &mut ScreenMouseScrolledPreEvent<'_>,
) -> Flow {
    if event.screen.mod_screen != Some(MOD_ID) {
        return Flow::Continue;
    }
    let view = ui().screen;
    let delta = event.scroll[1];
    let other = match view {
        Some(Screen::Wheel) => None,
        Some(Screen::Settings) => Some(settings_screen::scroll(event.screen, delta)),
        Some(Screen::Home) => Some(super::home::scroll(event.screen, delta)),
        Some(Screen::Browse) => Some(super::browse::scroll(event.screen, delta)),
        Some(Screen::Wardrobe) => Some(super::wardrobe::scroll(event.screen, delta)),
        Some(Screen::StyleNametag) => Some(super::style::scroll(event.screen, delta)),
        Some(Screen::ExternalCapes) => Some(super::capes::scroll(event.screen, delta)),
        _ => return Flow::Continue,
    };
    if let Some(consumed) = other {
        if consumed {
            event.cancelled = true;
        }
        return Flow::Continue;
    }
    if delta != 0.0 {
        wheel::page_by(if delta > 0.0 { -1 } else { 1 });
        event.cancelled = true;
    }
    Flow::Continue
}

/// `screen_closing`: forget the view when our mod screen goes away (Escape, a death, a resize that
/// replaces it) so the next open starts clean.
pub fn screen_closing(event: &mut ScreenClosingEvent<'_>) {
    if event.screen.mod_screen != Some(MOD_ID) {
        return;
    }
    {
        // Previews belong to the menus: the in-world look returns when the screen goes away.
        let mut st = crate::store::store();
        st.set_preview(None);
        st.preview_show_elytra = false;
    }
    // A drag does not outlive its screen: Java's `RotatableGUIPlayer.unmount` ends it (the yaw
    // itself comes back to the initial one when the view opens again).
    let view = ui().screen;
    match view {
        Some(Screen::Home) => super::home::rotate_release(),
        Some(Screen::Browse) => super::browse::rotate_release(),
        Some(Screen::Wardrobe) => super::wardrobe::rotate_release(),
        Some(Screen::StyleNametag) => super::style::rotate_release(),
        _ => {}
    }
    let mut u = ui();
    if u.switching {
        // `ui::open` is replacing our screen with another of ours.
        return;
    }
    u.screen = None;
    u.snipe = None;
    u.status = None;
    u.wheel_hold = 0;
    u.parents.clear();
    u.pending_back = false;
}

// ------------------------------------------------------------------ client tick

/// Poll the three Controls mappings (`Keybinds.processKeybinds`) and apply worker results.
pub fn tick(host: &mut dyn ClientHost) {
    pump(host);
    if ui().pending_back {
        super::back(host);
    }
    poll_keys(host);
    wheel::tick(host);
    sniper::tick();
    let view = ui().screen;
    match view {
        Some(Screen::Settings) => settings_screen::tick(host),
        Some(Screen::Home) => super::home::tick(host),
        Some(Screen::Browse) => super::browse::tick(host),
        Some(Screen::Wardrobe) => super::wardrobe::tick(host),
        Some(Screen::StyleNametag) => super::style::tick(host),
        Some(Screen::ExternalCapes) => super::capes::tick(host),
        _ => {}
    }
}

fn poll_keys(host: &mut dyn ClientHost) {
    let customise = host.mod_key_mapping(MOD_ID, CUSTOMISE).ok();
    let select = host.mod_key_mapping(MOD_ID, SELECT_OUTFIT).ok();
    let snipe_key = host.mod_key_mapping(MOD_ID, SNIPE).ok();

    // Customise (Right Shift): open the menu, or close it when it is the menu on screen.
    if let Some(m) = customise {
        if m.consume_click(host).unwrap_or(false) {
            let open_menu = ui().screen.is_some() && host.mod_screen() == Some(MOD_ID);
            if open_menu {
                close(host);
            } else if host.mod_screen().is_none() {
                open(host, Screen::Home);
            }
        }
    }

    // Outfit wheel (grave). Java only opens it with no screen up; a second press closes it.
    if let Some(m) = select {
        if m.consume_click(host).unwrap_or(false) {
            let wheel_open = ui().screen == Some(Screen::Wheel) && host.mod_screen() == Some(MOD_ID);
            if wheel_open {
                close(host);
            } else if host.mod_screen().is_none() {
                open(host, Screen::Wheel);
            }
        }
    }

    // Snipe (middle mouse): the player under the crosshair, when no screen is up.
    if let Some(m) = snipe_key {
        if m.consume_click(host).unwrap_or(false) && host.mod_screen().is_none() {
            begin_snipe(host);
        }
    }
}

/// Resolve the target into a player we know, then open the sniper on them.
///
/// Java (`util/Sniper.java`) casts a 64-block ray from the player's eyes with a 1.0-block inflation
/// and takes the first living entity; [`ClientHost::crosshair_target`] is the same vanilla pick but
/// only within the interaction range, so the long ray is tried first and the pick kept as a fallback
/// for a host that cannot read the level.
fn begin_snipe(host: &mut dyn ClientHost) {
    let target = raycast_player(host).or_else(|| picked_player(host));
    let Some(id) = target else {
        ui().say(host, "No player under the crosshair.", true);
        return;
    };
    let info = store().entities.get(&id).cloned();
    let Some(info) = info else {
        ui().say(host, "No player under the crosshair.", true);
        return;
    };
    {
        let mut u = ui();
        u.snipe = Some(SnipeTarget { uuid: info.uuid, name: info.name.clone(), meta: Load::NotAsked });
    }
    open(host, Screen::Sniper);
    // Keep the player's entry alive while the screen is up so a fresh lookup is not dropped.
    let mut st = store();
    if let Some(entry) = st.players.get_mut(&info.uuid) {
        entry.last_drawn = std::time::Instant::now();
    }
}

/// Java `Sniper.updateTargetPlayer`: a 64-block entity ray from the local player's eyes.
fn raycast_player(host: &dyn ClientHost) -> Option<u32> {
    const RANGE: f64 = 64.0;
    /// `ProjectileUtil.getEntityHitResult`'s box inflation in `Sniper.java`.
    const MARGIN: f64 = 1.0;

    let camera = host.camera()?;
    let player = host.local_player()?;
    let eyes = player.entity().eye_position(host)?;
    let (yaw, pitch) = (camera.yaw.to_radians() as f64, camera.pitch.to_radians() as f64);
    let dir = [-yaw.sin() * pitch.cos(), -pitch.sin(), yaw.cos() * pitch.cos()];
    let to = [eyes[0] + dir[0] * RANGE, eyes[1] + dir[1] * RANGE, eyes[2] + dir[2] * RANGE];

    let level = host.level(&camera.dimension)?;
    let hit = level
        // The API exposes no entity-type name for a client handle, so the nearest hit is taken as
        // Java's `Sniper` takes the first living one; the caller then requires it to be a player the
        // store knows (Java also inspects armour stands, which this mod cannot see cosmetics for).
        .ray_trace_nearest_entity(host, eyes, to, MARGIN, Some(player.entity()), &mut |_| true)
        .ok()??;
    Some(hit.entity.id())
}

/// The committed vanilla pick: the entity under the crosshair within reach.
fn picked_player(host: &dyn ClientHost) -> Option<u32> {
    match host.crosshair_target()? {
        CrosshairTarget::Entity { entity, .. } => Some(entity.id()),
        _ => None,
    }
}
