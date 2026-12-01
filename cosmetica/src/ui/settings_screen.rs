//! The settings view (Java `gui/CosmeticaSettingsScreen.java`), drawn on the mod screen.
//!
//! Every toggle in [`crate::settings::FIELDS`] is a vanilla-style button that flips the live
//! `Store::settings` value and writes `<config>/cosmetica/settings.json` through
//! [`crate::settings::save`] (Java saves `cosmetica.properties` when the screen closes; saving on
//! every press is the same guarantee with less to get wrong).
//!
//! The sign-in row reads `store().jwt` and reports it; the buttons go through the UI's sign-in
//! entry points ([`super::hooks::request_login`] / [`super::hooks::request_logout`]) because the
//! account session belongs to the auth task.

use super::hooks;
use super::{Ui, close, save_settings};
use crate::settings::FIELDS;
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;

const BUTTON_W: f32 = 172.0;
const BUTTON_H: f32 = 20.0;
const ROW_H: f32 = 24.0;
/// Rows per column; the ten settings fit two columns of five.
const ROWS: usize = 5;

fn label(index: usize, on: bool) -> Text {
    let (_, desc, _) = FIELDS[index];
    let mut desc = desc.to_owned();
    if let Some(first) = desc.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    Text::literal(format!("{desc}: {}", if on { "On" } else { "Off" }))
}

fn is_on(index: usize) -> bool {
    let mut st = store();
    let (_, _, get) = FIELDS[index];
    *get(&mut st.settings)
}

/// Flip setting `index`, persist it, and relabel its button.
fn flip(index: usize, state: &mut mod_api::client::widgets::ButtonState) {
    let on = {
        let mut st = store();
        let (_, _, get) = FIELDS[index];
        let value = get(&mut st.settings);
        *value = !*value;
        *value
    };
    save_settings();
    state.label = label(index, on);
}

/// The two setting columns' left edges.
fn columns(screen: &ScreenView<'_>) -> [f32; 2] {
    let [x, _, w, _] = screen.rect;
    let cx = x + w / 2.0;
    [cx - BUTTON_W - 4.0, cx + 4.0]
}

/// `screen_init_post`: mount one button per setting, the sign-in button and Done.
pub fn init_widgets(host: &dyn ClientHost, screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let _ = host;
    let [left, right] = columns(screen);
    let h = BUTTON_H;
    let top = screen.rect[1] + 46.0;
    for index in 0..FIELDS.len() {
        let column = index / ROWS;
        let row = index % ROWS;
        let x = if column == 0 { left } else { right };
        let rect = [x, top + row as f32 * ROW_H, BUTTON_W, h];
        let on = is_on(index);
        widgets.add_button(Button::new(rect, label(index, on), move |state, _host| {
            flip(index, state);
        }));
    }

    let signed_in = store().jwt.is_some();
    let bottom = screen.rect[1] + screen.rect[3] - 26.0;
    let cx = screen.rect[0] + screen.rect[2] / 2.0;
    let account_label = if signed_in { "Sign out" } else { "Sign in" };
    widgets.add_button(Button::new(
        [cx - BUTTON_W - 4.0, bottom, BUTTON_W, h],
        Text::literal(account_label),
        |_state, host| {
            if store().jwt.is_some() {
                hooks::request_logout(host);
            } else {
                hooks::request_login(host);
            }
        },
    ));
    widgets.add_button(Button::new([cx + 4.0, bottom, BUTTON_W, h], Text::translate("gui.done", vec![]), |_state, host| {
        close(host);
    }));
}

/// Draw the title, the sign-in line and the footer (the buttons draw themselves over this).
pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>, ui: &Ui) {
    let [x, y, w, h] = screen.rect;
    let cx = x + w / 2.0;
    draw.fill([x, y, w, h], 0xC0_10_10_10);

    draw.text("Cosmetica Settings", [cx - draw.text_width("Cosmetica Settings") / 2.0, y + 12.0], 0xFF_FF_FF_FF, true);

    let signed_in = store().jwt.is_some();
    let status = if signed_in { "Signed in" } else { "Signed out" };
    let colour = if signed_in { 0xFF_55_FF_55 } else { 0xFF_FF_AA_55 };
    let line = format!("Account: {status}");
    draw.text(&line, [cx - draw.text_width(&line) / 2.0, y + 28.0], colour, false);

    let hint = if signed_in {
        "Outfits are shared with cosmetica.cc."
    } else {
        "Sign in to wear your outfits; everyone's cosmetics still render."
    };
    draw.text(hint, [cx - draw.text_width(hint) / 2.0, y + h - 44.0], 0xFF_A0_A0_A0, false);

    if let Some((msg, _)) = &ui.status {
        draw.text(msg, [cx - draw.text_width(msg) / 2.0, y + h - 58.0], 0xFF_FF_FF_AA, false);
    }

    let _ = host;
}
