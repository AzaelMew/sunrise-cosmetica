//! External cape services (Java `gui/ExternalCapesScreen.java`), drawn on the mod screen.
//!
//! Java's markup is a `CapeServerList` (`AbstractScrollContainer`, `screen(0, 72)` tall, top margin
//! 30, rows `screen(60, 0)` wide, centred by the screen body) above a `MenuEndSelection` footer.
//! Each row (`CapeSetting`, `ExternalCapesScreen.java:212-300`) is 40 high with 6 px of padding, the
//! service name on the left and, on the right, an Enabled/Disabled button (`100` wide) followed by
//! the drag handle (`textures/grabbable.png`). Editable rows use `GuiUtils.NORMAL_COLOUR` with a
//! `POPOUT_BORDER`; modpack-managed ones use `GuiUtils.SHADE_COLOUR` with `SHADE_POPOUT_BORDER` and
//! the `tooltip.cosmetica.modpack_managed` tooltip; both buttons are then disabled.
//!
//! The host API has no drag-reorderable list, so the order changes with two small Up/Down buttons
//! where Java draws the drag handle: the same reorder-and-save behaviour, without a drag gesture to
//! mis-handle. The cloud settings that Java's `CosmeticaSettingsScreen` shows are on the Settings
//! screen in this port; both screens save through [`super::cloud_settings`].
//!
//! Lock order: this file holds no state of its own; `cloud_settings` is never locked while `account`,
//! `store` or `ui` is.

use super::cloud_settings::{self, CapeRow};
use super::{account, menu_end, ui};
use mod_api::client::widgets::ScreenWidgets;
use mod_api::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

// `gui/GuiUtils.java:41-53`.
const NORMAL: u32 = 0xFF_85_85_85;
const SHADE: u32 = 0xFF_59_59_59;
const TEXT: u32 = 0xFF_FF_FF_FF;
const TEXT_DIM: u32 = 0xFF_A0_A0_A0;

/// `CapeSetting`'s row height (`HEIGHT fixedSize(40)`).
const ROW_H: f32 = 40.0;
/// The Enabled / Disabled button (`cape-server-button` width 100).
const TOGGLE_W: f32 = 100.0;
/// The Up / Down reorder buttons (this port's stand-in for the drag handle).
const SMALL: f32 = 20.0;
const GAP: f32 = 2.0;
/// The row's horizontal padding (`PADDING fixed(new Margins(0, 6))`).
const PAD: f32 = 6.0;
/// The list's top margin (`MARGINS fixed(new Margins(30, 0, 0, 0))`).
const LIST_TOP: f32 = 30.0;
/// The list's height (`HEIGHT screen(0, 72)`).
const LIST_H: f32 = 0.72;

// ------------------------------------------------------------------ layout

/// One cape service row: the row box and its three controls.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RowBox {
    rect: [f32; 4],
    toggle: [f32; 4],
    up: [f32; 4],
    down: [f32; 4],
}

/// The row width, Java's `WIDTH screen(60, 0)`, never wider than the screen allows.
fn row_width(screen_w: f32) -> f32 {
    (screen_w * 0.6).clamp(140.0, (screen_w - 16.0).max(140.0))
}

/// The scrolling list's viewport: `screen(60 %)` wide and centred, `72 %` tall, below a 30 px margin,
/// and always clear of the footer.
fn area(rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let (done, _) = menu_end::rects(rect);
    let top = y + LIST_TOP;
    let bottom = done[1] - 6.0;
    let width = row_width(w);
    [
        x + (w - width) / 2.0,
        top,
        width,
        (h * LIST_H).min((bottom - top).max(40.0)),
    ]
}

/// Every row's boxes, scrolled by `scroll`. Rows stack with no gap, as Java's list lays them out.
fn rows(area: [f32; 4], count: usize, scroll: f32) -> Vec<RowBox> {
    (0..count)
        .map(|index| {
            let y = area[1] + index as f32 * ROW_H - scroll;
            let rect = [area[0], y, area[2], ROW_H];
            let cy = y + (ROW_H - menu_end::BUTTON_H) / 2.0;
            let toggle = [
                area[0] + area[2] - PAD - TOGGLE_W,
                cy,
                TOGGLE_W,
                menu_end::BUTTON_H,
            ];
            let down = [toggle[0] - GAP - SMALL, cy, SMALL, menu_end::BUTTON_H];
            let up = [down[0] - GAP - SMALL, cy, SMALL, menu_end::BUTTON_H];
            RowBox { rect, toggle, up, down }
        })
        .collect()
}

fn content_height(count: usize) -> f32 {
    count as f32 * ROW_H
}

fn max_scroll(area: [f32; 4], count: usize) -> f32 {
    (content_height(count) - area[3]).max(0.0)
}

fn clamp_scroll(area: [f32; 4], count: usize, scroll: f32) -> f32 {
    scroll.clamp(0.0, max_scroll(area, count))
}

/// The rows a draw needs: layout plus the data.
#[derive(Clone, Debug)]
struct Row {
    boxes: RowBox,
    cape: CapeRow,
    index: usize,
}

fn model(area: [f32; 4], capes: &[CapeRow], scroll: f32) -> Vec<Row> {
    rows(area, capes.len(), scroll)
        .into_iter()
        .zip(capes.iter())
        .enumerate()
        .map(|(index, (boxes, cape))| Row {
            boxes,
            cape: cape.clone(),
            index,
        })
        .collect()
}

// ------------------------------------------------------------------ view state

struct View {
    scroll: f32,
}

fn cell() -> &'static Mutex<View> {
    static V: OnceLock<Mutex<View>> = OnceLock::new();
    V.get_or_init(|| Mutex::new(View { scroll: 0.0 }))
}

fn state() -> MutexGuard<'static, View> {
    match cell().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

// ------------------------------------------------------------------ view contract

/// The view opened (`ui/mod.rs` `open`): Java's `buildScreen` re-reads the own user.
pub fn on_open(_host: &mut dyn ClientHost) {
    if !account::signed_in() {
        ui().note("Sign in to Cosmetica to change cape services.");
        return;
    }
    account::refresh(false);
    state().scroll = 0.0;
}

pub fn init_widgets(
    _host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    menu_end::add_done(screen, widgets);
}

pub fn tick(_host: &mut dyn ClientHost) {
    menu_end::tick(_host);
    cloud_settings::tick();
}

pub fn draw(_host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    // The blurred, dimmed world behind is drawn for every Cosmetica menu by
    // `hooks::screen_render_pre`; only the title is ours (Java `Screen`'s title label, 15 px down).
    menu_end::centred(draw, "External Cape Settings", x + w / 2.0, y + 15.0, TEXT, true);

    let signed_in = account::signed_in();
    if !signed_in {
        menu_end::centred(
            draw,
            "Sign in to Cosmetica to change cape services.",
            x + w / 2.0,
            y + 52.0,
            TEXT_DIM,
            false,
        );
        menu_end::draw(draw, screen, signed_in);
        return;
    }

    let capes = cloud_settings::capes();
    let managed = cloud_settings::managed();
    let area = area(screen.rect);
    let scroll = clamp_scroll(area, capes.len(), state().scroll);

    if !cloud_settings::ready() {
        menu_end::centred(
            draw,
            "Loading your settings...",
            x + w / 2.0,
            y + 52.0,
            TEXT_DIM,
            false,
        );
        menu_end::draw(draw, screen, signed_in);
        return;
    }
    if capes.is_empty() {
        menu_end::centred(
            draw,
            "No external cape services are enabled for your account.",
            x + w / 2.0,
            y + 52.0,
            TEXT_DIM,
            false,
        );
    }

    let rows = model(area, &capes, scroll);
    // Java's managed rows carry a tooltip; it is drawn after the scissor so it is not cut off.
    let mut managed_hover = false;
    let _ = draw.with_scissor(area, &mut |clipped| {
        for row in &rows {
            let r = row.boxes;
            if r.rect[1] + r.rect[3] <= area[1] || r.rect[1] >= area[1] + area[3] {
                continue;
            }
            // `cape-server-editable` / `cape-server-disabled`: the row body with `GuiUtils`'
            // `POPOUT_BORDER` (highlight top/left, shade bottom/right) or `SHADE_POPOUT_BORDER`.
            let (fill, border) = if managed {
                (SHADE, (NORMAL, 0x34_34_34))
            } else {
                (NORMAL, (0xA1_A1_A1, SHADE))
            };
            clipped.fill(r.rect, fill);
            clipped.fill([r.rect[0], r.rect[1], r.rect[2], 1.0], border.0);
            clipped.fill([r.rect[0], r.rect[1], 1.0, r.rect[3]], border.0);
            clipped.fill(
                [r.rect[0], r.rect[1] + r.rect[3] - 1.0, r.rect[2], 1.0],
                border.1,
            );
            clipped.fill(
                [r.rect[0] + r.rect[2] - 1.0, r.rect[1], 1.0, r.rect[3]],
                border.1,
            );

            // The service name, on the left and vertically centred.
            let label = menu_end::elide(
                &*clipped,
                &row.cape.name,
                (r.up[0] - r.rect[0] - 2.0 * PAD).max(20.0),
            );
            clipped.text(
                &label,
                [r.rect[0] + PAD, r.rect[1] + (r.rect[3] - 8.0) / 2.0],
                if managed { TEXT_DIM } else { TEXT },
                true,
            );

            // `Button(settingEnabled ? enabled : disabled).setDisabled(!editable)`; the reorder
            // buttons are this port's replacement for Java's drag handle.
            let toggle_label = if row.cape.enabled { "Enabled" } else { "Disabled" };
            menu_end::draw_button(
                clipped,
                r.toggle,
                toggle_label,
                !managed,
                !managed && menu_end::contains(r.toggle, screen.mouse),
            );
            for (rect, glyph) in [(r.up, "^"), (r.down, "v")] {
                menu_end::draw_button(
                    clipped,
                    rect,
                    glyph,
                    !managed,
                    !managed && menu_end::contains(rect, screen.mouse),
                );
            }

            if managed && menu_end::contains(r.rect, screen.mouse) {
                managed_hover = true;
            }
        }
    });
    if managed_hover {
        let _ = draw.gui_tooltip(
            &[Text::literal("This setting is currently being managed by your modpack")],
            screen.mouse,
        );
    }

    // The list's scrollbar, outside the rows as Java's `ScrollbarPosition.OUTSIDE`.
    let total = max_scroll(area, capes.len());
    if total > 0.0 {
        let track = [area[0] + area[2] + 2.0, area[1], 3.0, area[3]];
        draw.fill(track, 0x40_FF_FF_FF);
        let frac = area[3] / content_height(capes.len()).max(1.0);
        let handle_h = (area[3] * frac).max(12.0);
        let pos = (scroll / total).clamp(0.0, 1.0);
        draw.fill(
            [track[0], track[1] + (area[3] - handle_h) * pos, 3.0, handle_h],
            0xA0_FF_FF_FF,
        );
    }

    // The last result line, above the footer.
    let status = super::try_ui().and_then(|u| u.status.as_ref().map(|(line, _)| line.clone()));
    let (line, colour) = match cloud_settings::error() {
        Some(e) => (e, 0xFF_FF_80_80),
        None => match status {
            Some(line) => (line, 0xFF_FF_FF_AA),
            None => (String::new(), 0),
        },
    };
    if !line.is_empty() {
        menu_end::centred(draw, &line, x + w / 2.0, y + h - 46.0, colour, false);
    }
    // The footer last, so its tooltip is not painted over.
    menu_end::draw(draw, screen, signed_in);
}

pub fn click(_host: &dyn ClientHost, screen: &ScreenView<'_>, button: i32) -> bool {
    if button != 0 {
        return false;
    }
    if menu_end::click(screen, button) {
        return true;
    }
    if !account::signed_in() {
        return false;
    }
    let capes = cloud_settings::capes();
    let area = area(screen.rect);
    let scroll = clamp_scroll(area, capes.len(), state().scroll);
    for row in model(area, &capes, scroll) {
        if !menu_end::contains(row.boxes.rect, screen.mouse) {
            continue;
        }
        if cloud_settings::managed() {
            // Java's managed rows were disabled rows; nothing to press.
            return true;
        }
        if menu_end::contains(row.boxes.toggle, screen.mouse) {
            cloud_settings::toggle_cape(row.index);
        } else if menu_end::contains(row.boxes.up, screen.mouse) {
            cloud_settings::reorder_cape(row.index, true);
        } else if menu_end::contains(row.boxes.down, screen.mouse) {
            cloud_settings::reorder_cape(row.index, false);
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
    let count = cloud_settings::capes().len();
    let area = area(screen.rect);
    let max = max_scroll(area, count);
    if max <= 0.0 {
        return false;
    }
    let mut s = state();
    s.scroll = (s.scroll - delta.signum() as f32 * ROW_H).clamp(0.0, max);
    true
}

/// Escape is the screen's own close (`Screen.keyPressed`: `Screens.closeCurrentScreen`), which
/// `ui/hooks.rs` routes through [`super::back`] when this screen has a parent.
pub fn key(_host: &dyn ClientHost, _key: &str) -> bool {
    false
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;

    fn cape(service: &str, enabled: bool) -> CapeRow {
        CapeRow {
            service: service.to_owned(),
            name: cloud_settings::service_name(service),
            enabled,
            replace: false,
        }
    }

    #[test]
    fn the_list_is_sixty_percent_wide_and_centred() {
        for [w, h] in [[320.0, 240.0], [480.0, 270.0], [960.0, 540.0]] {
            let rect = [0.0, 0.0, w, h];
            let area = area(rect);
            assert!((area[2] - w * 0.6).abs() < 0.001);
            // Centred horizontally.
            assert!(((area[0] + area[2] / 2.0) - w / 2.0).abs() < 0.001);
            // 30 px below the top, and clear of the footer.
            assert_eq!(area[1], 30.0);
            let (done, _) = menu_end::rects(rect);
            assert!(area[1] + area[3] <= done[1]);
            // Rows use the same width.
            let rows = rows(area, 3, 0.0);
            assert_eq!(rows[0].rect[2], area[2]);
            assert_eq!(rows[0].rect[1], area[1]);
            assert_eq!(rows[1].rect[1], area[1] + ROW_H);
        }
    }

    #[test]
    fn the_controls_sit_inside_each_row_and_stay_right_aligned() {
        let area = area([0.0, 0.0, 480.0, 270.0]);
        let rows = rows(area, 1, 0.0);
        let r = rows[0];
        assert_eq!(r.rect[3], 40.0);
        for control in [r.up, r.down, r.toggle] {
            assert!(control[0] >= r.rect[0] + PAD);
            assert!(control[0] + control[2] <= r.rect[0] + r.rect[2]);
            assert!(control[1] >= r.rect[1]);
            assert!(control[1] + control[3] <= r.rect[1] + r.rect[3]);
        }
        // Enabled/Disabled is the rightmost control, as Java's button is.
        assert!((r.toggle[0] + r.toggle[2] - (r.rect[0] + r.rect[2] - PAD)).abs() < 0.001);
        // The two reorder buttons sit left of it without overlapping.
        assert!(r.down[0] + r.down[2] <= r.toggle[0]);
        assert!(r.up[0] + r.up[2] <= r.down[0]);
    }

    #[test]
    fn the_list_scrolls_only_when_it_overflows() {
        let area = area([0.0, 0.0, 480.0, 270.0]);
        assert_eq!(max_scroll(area, 1), 0.0);
        assert_eq!(clamp_scroll(area, 1, -20.0), 0.0);
        let many = 20;
        assert!(max_scroll(area, many) > 0.0);
        assert_eq!(
            clamp_scroll(area, many, 10_000.0),
            content_height(many) - area[3]
        );
        // A scrolled row moves up by exactly the scroll offset.
        let still = rows(area, 3, 0.0);
        let scrolled = rows(area, 3, 25.0);
        assert_eq!(scrolled[2].rect[1], still[2].rect[1] - 25.0);
    }

    #[test]
    fn each_row_keeps_its_service_and_enabled_state() {
        let capes = vec![cape("mantle", true), cape("optifine", false)];
        let area = area([0.0, 0.0, 480.0, 270.0]);
        let model = model(area, &capes, 0.0);
        assert_eq!(model.len(), 2);
        assert_eq!(model[0].cape.name, "Mantle");
        assert!(model[0].cape.enabled);
        assert_eq!(model[1].cape.name, "OptiFine");
        assert!(!model[1].cape.enabled);
        assert_eq!(model[1].index, 1);
    }
}
