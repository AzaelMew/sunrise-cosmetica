//! Java `gui/widget/MenuEndSelection.java`: the Done button and the round web-panel icon, shared by
//! every Java menu (Home, Settings, External capes).
//!
//! Java's markup is a full-width row (`WIDTH percent(100, 0)`) with `JUSTIFY_CONTENT CENTRE`, a
//! bottom margin of 12 (`new Margins(0, 0, 12, 0)`), one `Button(Text.GUI_DONE)` of the vanilla
//! button's default `200x20` (`Kupe Button.DEFAULT_DIMENSIONS`) and one `IconButton` of `20x20`
//! (`IconButton.DEFAULT_DIMENSIONS`) directly after it. The pair is centred as a block, so Done
//! spans `centre - 110 .. centre + 90` and the icon `centre + 90 .. centre + 110`.
//!
//! The icon is an `ExternalURLButton` for `/home`: `Cosmetica.openWebPanel("home")` (a 2-minute
//! single-use token, then `https://cosmetica.cc/login?token=…&state=home`). The host has no
//! "open URL", so the link is copied to the clipboard and posted in chat instead; its tooltip is
//! `tooltip.cosmetica.openWebPanel`, or the signed-out `tooltip.cosmetica.offline`, and it is
//! disabled while signed out (`Cosmetica.authTooltip(isLoggedIn)`).
//!
//! This module also holds the small set of vanilla-widget painters the menus share, so a drawn
//! button looks the same on every screen.

use super::{describe_error, run_job, ui};
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;
use std::sync::atomic::{AtomicBool, Ordering};

/// A vanilla button's default width (`Kupe Button.DEFAULT_DIMENSIONS`).
pub const DONE_W: f32 = 200.0;
/// An icon button (`IconButton.DEFAULT_DIMENSIONS`).
pub const ICON: f32 = 20.0;
/// Vanilla's control height.
pub const BUTTON_H: f32 = 20.0;
/// `MenuEndSelection`'s bottom margin (`new Margins(0, 0, 12, 0)`).
pub const BOTTOM_MARGIN: f32 = 12.0;
/// `tooltip.cosmetica.openWebPanel`.
pub const OPEN_WEB_PANEL: &str = "Open Web Panel";
/// `tooltip.cosmetica.offline`, Java's `Cosmetica.authTooltip(false)`.
pub const OFFLINE: &str = "This feature is unavailable because you are offline";

/// The Done button and the web-panel icon, in GUI pixels.
pub fn rects(rect: [f32; 4]) -> ([f32; 4], [f32; 4]) {
    let cx = rect[0] + rect[2] / 2.0;
    let y = rect[1] + rect[3] - BOTTOM_MARGIN - BUTTON_H;
    let done = [cx - (DONE_W + ICON) / 2.0, y, DONE_W, BUTTON_H];
    let internet = [done[0] + DONE_W, y, ICON, ICON];
    (done, internet)
}

/// Mount Java's Done (`Screens::closeCurrentScreen`, this port's [`super::back`]).
pub fn add_done(screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let (done, _) = rects(screen.rect);
    widgets.add_button(Button::new(
        done,
        Text::translate("gui.done", vec![]),
        |_state, host| {
            super::back(host);
        },
    ));
}

/// Paint the web-panel icon (the Done button paints itself as a mounted widget).
pub fn draw(draw: &mut dyn DrawContext, screen: &ScreenView<'_>, signed_in: bool) {
    let (_, internet) = rects(screen.rect);
    // `IconButton.paint`: a vanilla button, then the texture at 0.8 alpha while disabled.
    draw.gui_nine_slice(
        if signed_in {
            "widget/button"
        } else {
            "widget/button_disabled"
        },
        internet,
        0xFF_FF_FF_FF,
    );
    let tint = if signed_in { 0xFF_FF_FF_FF } else { 0xCC_FF_FF_FF };
    blit_icon(draw, "cosmetica:textures/gui/home_internet.png", internet, tint);
    if contains(internet, screen.mouse) {
        let line = if signed_in { OPEN_WEB_PANEL } else { OFFLINE };
        let _ = draw.gui_tooltip(&[Text::literal(line)], screen.mouse);
    }
}

/// A press on the web-panel icon: Java's `ExternalURLButton` for `/home`. The press only queues the
/// job — a mouse hook gets an immutable host — and [`tick`] runs it.
pub fn click(screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    let (_, internet) = rects(screen.rect);
    if !contains(internet, screen.mouse) {
        return false;
    }
    if signed_in() {
        PENDING.store(true, Ordering::Relaxed);
    }
    true
}

/// Run a queued web-panel press. Called from every view's `tick`.
pub fn tick(_host: &mut dyn ClientHost) {
    if PENDING.swap(false, Ordering::Relaxed) {
        request_web_panel();
    }
}

/// A queued press, taken on the next `tick` (the mouse hook has no mutable host).
static PENDING: AtomicBool = AtomicBool::new(false);

fn signed_in() -> bool {
    super::jwt().is_some()
}

/// `Cosmetica.openWebPanel("home")` in `Cosmetica.java:296-305`: exchange a token, then the
/// signed-in web panel URL. Copied to the clipboard and posted in chat, as there is no open-URL API.
fn request_web_panel() {
    run_job(
        "web-panel",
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

/// Copy `url` and post it in chat (the stand-in for `Cosmetica.copyAndOpenURL`).
pub fn copy_and_say(host: &mut dyn ClientHost, url: &str, what: &str) {
    let copied = host.set_clipboard_text(url);
    let line = if copied {
        format!("{what} {url} (copied to the clipboard)")
    } else {
        format!("{what} {url}")
    };
    let _ = host.chat_line(Text::literal(line.clone()));
    ui().say(host, line, false);
}

/// A blitted PNG at its native pixel size (`IconButton` draws the whole 20x20 texture).
pub fn blit_icon(draw: &mut dyn DrawContext, path: &str, dst: [f32; 4], tint: u32) {
    let Ok(id) = Identifier::parse(path) else {
        return;
    };
    let region = GuiBlitRegion::new([0.0, 0.0], [20, 20], [20, 20]);
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

/// A vanilla button as the game paints `widget/button`: nine-slice sprite, centred label.
pub fn draw_button(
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
    let colour = if enabled { 0xFF_FF_FF_FF } else { 0xFF_A0_A0_A0 };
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

/// `text` centred on `cx`.
pub fn centred(draw: &mut dyn DrawContext, text: &str, cx: f32, y: f32, colour: u32, shadow: bool) {
    let width = draw.text_width(text);
    draw.text(text, [cx - width / 2.0, y], colour, shadow);
}

/// Whether `point` is inside `rect` (corners: `[x0, y0, x1, y1]` in the mod screen's entity rects,
/// but GUI rects here are `[x, y, w, h]` as the draw API takes them).
pub fn contains(rect: [f32; 4], point: [f32; 2]) -> bool {
    point[0] >= rect[0]
        && point[0] < rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] < rect[1] + rect[3]
}

/// `text`, cut to `max` pixels with an ellipsis.
pub fn elide(draw: &dyn DrawContext, text: &str, max: f32) -> String {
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

/// `text` wrapped to `max` pixels per line, at most `max_lines` lines (Kupe's `Label` wraps at its
/// region width: `TEXT_WRAP` defaults to `percent(100, 0)`), with an ellipsis when it does not fit.
pub fn wrap(draw: &dyn DrawContext, text: &str, max: f32, max_lines: usize) -> Vec<String> {
    if draw.text_width(text) <= max || max_lines == 0 {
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
            if lines.len() == max_lines {
                if let Some(line) = lines.last_mut() {
                    line.push('…');
                }
                return lines;
            }
            lines.push(word.to_owned());
        } else if let Some(line) = lines.last_mut() {
            *line = candidate;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_and_the_icon_are_the_java_sizes_centred_above_the_bottom_margin() {
        for rect in [
            [0.0, 0.0, 320.0, 240.0],
            [0.0, 0.0, 960.0, 540.0],
        ] {
            let (done, internet) = rects(rect);
            assert_eq!(done[2], 200.0);
            assert_eq!(done[3], 20.0);
            assert_eq!(internet[2], 20.0);
            assert_eq!(internet[3], 20.0);
            // Adjacent, not overlapping: Java's row has no gap between the two children.
            assert_eq!(done[0] + done[2], internet[0]);
            assert_eq!(done[1], internet[1]);
            // The pair is centred on the screen.
            let pair = done[0] + (DONE_W + ICON) / 2.0;
            assert!((pair - (rect[0] + rect[2] / 2.0)).abs() < 0.001);
            // 12 px above the bottom edge, Java's MenuEndSelection margin.
            assert_eq!(done[1] + done[3], rect[1] + rect[3] - 12.0);
        }
    }

    #[test]
    fn the_icon_hit_box_is_the_icon_only() {
        let (done, internet) = rects([0.0, 0.0, 480.0, 270.0]);
        assert!(contains(internet, [internet[0] + 1.0, internet[1] + 1.0]));
        assert!(!contains(internet, [done[0] + 10.0, done[1] + 10.0]));
    }
}
