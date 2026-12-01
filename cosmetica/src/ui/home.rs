//! Cosmetica's main screen (Java `HomeScreen`): player preview, current outfit, equipped accessories with remove buttons, cloak/elytra slots, Change Outfit, Appearance (browse), top icon bar.
//!
//! View contract (called from `ui/hooks.rs`; keep these signatures):
//! - `on_open(host)` once when the view opens (start fetches here, never block);
//! - `init_widgets(host, screen, widgets)` mounts vanilla widgets (runs on every (re)init);
//! - `draw(host, draw, screen)` paints under the widgets each frame (use `try_*` locks only);
//! - `click(host, screen, button) -> bool` / `scroll(screen, delta) -> bool` / `key(host, key) -> bool`
//!   return true when consumed; `tick(host)` runs every client tick while the view is up.
//! State lives in this file's own statics; network work goes through `super::run_job`.

use mod_api::*;

pub fn on_open(_host: &mut dyn ClientHost) {}

pub fn init_widgets(_host: &dyn ClientHost, _screen: &ScreenView<'_>, _widgets: &mut dyn ScreenWidgets) {}

pub fn draw(_host: &dyn ClientHost, _draw: &mut dyn DrawContext, _screen: &ScreenView<'_>) {}

pub fn click(_host: &dyn ClientHost, _screen: &ScreenView<'_>, _button: i32) -> bool {
    false
}

pub fn scroll(_screen: &ScreenView<'_>, _delta: f64) -> bool {
    false
}

pub fn key(_host: &dyn ClientHost, _key: &str) -> bool {
    false
}

pub fn tick(_host: &mut dyn ClientHost) {}
