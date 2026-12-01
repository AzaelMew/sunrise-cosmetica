//! The outfit wheel (Java `gui/OutfitWheelScreen.java`): a radial list of the account's outfits.
//!
//! Geometry follows the Java screen: radius `height / 3`, an inner "no outfit" button of `0.2 * R`,
//! a ring from `0.25 * R` to `R` split into [`SECTORS`] sectors per page, and one page per
//! [`SECTORS`] outfits with `<` / `>` / mouse-wheel paging that wraps. Java picks `height / 2.5` when
//! the GUI scale is 4; the host API has no GUI-scale read, so this always uses `height / 3`.
//!
//! Clicking a sector equips that outfit (`POST /outfits/{id}`), the centre unequips
//! (`DELETE /outfits`); both run on a worker thread and the local player's cosmetics are re-fetched
//! when the call comes back ([`super::pump`]). Signed out, the wheel says so instead.

use super::tex::{self, Image};
use super::{Load, Screen, Ui, close, request_equip, request_unequip, ui};
use crate::api::Outfit;
use crate::store::store;
use mod_api::*;

/// Outfits per ring (Java `SECTORS`, six sections of 60°).
pub const SECTORS: usize = 6;
/// Radius of the inner "no outfit" button, as a fraction of `R`.
const INNER_BUTTON: f32 = 0.2;
/// Inner edge of the outfit ring, as a fraction of `R`.
const INNER_EDGE: f32 = 0.25;
/// Ring pieces per full circle (Java `nRenderSectors`).
const RENDER_SECTORS: f32 = 64.0;

struct Geometry {
    cx: f32,
    cy: f32,
    outer: f32,
    inner_button: f32,
    inner_edge: f32,
    title_y: f32,
}

fn geometry(screen: &ScreenView<'_>) -> Geometry {
    let [x, y, w, h] = screen.rect;
    let outer = h / 3.0;
    Geometry {
        cx: x + w / 2.0,
        cy: y + h / 2.0,
        outer,
        inner_button: outer * INNER_BUTTON,
        inner_edge: outer * INNER_EDGE,
        title_y: y + h / 2.0 - outer - 12.0,
    }
}

/// Grey `shade` at half alpha, as the Java ring paints (`colour(shade, shade, shade, 0.5)`).
fn shade(value: f32) -> u32 {
    let v = (value.clamp(0.0, 1.0) * 255.0) as u32;
    0x80_00_00_00 | (v << 16) | (v << 8) | v
}

fn last_page(len: usize) -> i32 {
    if len == 0 { 0 } else { ((len - 1) / SECTORS) as i32 }
}

fn page_label(page: i32, len: usize) -> String {
    format!("Page {}/{}", page + 1, last_page(len) + 1)
}

/// The sector under the pointer in `0..SECTORS`, `SECTORS` for the centre button, or `None`.
///
/// Java `getSelectedButton`: `[r, theta]` from the ring centre, theta clockwise from +x.
fn sector_at(geometry: &Geometry, mouse: [f32; 2]) -> Option<usize> {
    let dx = mouse[0] - geometry.cx;
    let dy = mouse[1] - geometry.cy;
    let r = (dx * dx + dy * dy).sqrt();
    if r < geometry.inner_button {
        return Some(SECTORS);
    }
    if r < geometry.inner_edge || r >= geometry.outer {
        return None;
    }
    let mut theta = dy.atan2(dx);
    if theta < 0.0 {
        theta += std::f32::consts::TAU;
    }
    // Sector 0 starts at 240° (Java `Division` sections start at 2π·4/6), each 60° wide.
    let step = std::f32::consts::TAU / SECTORS as f32;
    let shifted = (theta + step * 2.0) % std::f32::consts::TAU;
    Some((shifted / step) as usize % SECTORS)
}

fn current_outfit_id() -> Option<String> {
    let st = store();
    let uuid = st.local_uuid?;
    st.cosmetics(uuid).and_then(|c| c.outfit_id.clone())
}

fn outfit_at(page: i32, index: usize, outfits: &[Outfit]) -> Option<&Outfit> {
    if index >= SECTORS {
        return None;
    }
    outfits.get(page as usize * SECTORS + index)
}

/// Draw the wheel: rings, thumbnails, names and the page label.
pub fn draw(draw: &mut dyn DrawContext, screen: &ScreenView<'_>, ui: &Ui) {
    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_08_08_08);
    let g = geometry(screen);

    let outfits: &[Outfit] = match &ui.outfits {
        Load::Ready(list) => list,
        _ => &[],
    };
    let page = ui.wheel_page.clamp(0, last_page(outfits.len()));
    let hovered = sector_at(&g, screen.mouse);
    let selected = current_outfit_id();

    // Inner "no outfit" button, as a fan of 32 quads.
    let inner_shade = if hovered == Some(SECTORS) { 1.0 } else { 0.4 };
    let steps = 32;
    for i in 0..steps {
        let a0 = std::f32::consts::TAU * i as f32 / steps as f32;
        let a1 = std::f32::consts::TAU * (i + 1) as f32 / steps as f32;
        let p0 = [g.cx, g.cy];
        let p1 = [g.cx + g.inner_button * a0.cos(), g.cy + g.inner_button * a0.sin()];
        let p2 = [g.cx + g.inner_button * a1.cos(), g.cy + g.inner_button * a1.sin()];
        draw.quad([p0, p1, p2, p2], shade(inner_shade));
    }

    // The outfit ring: each sector's arc as a strip of quads.
    let per_sector = (RENDER_SECTORS / SECTORS as f32) as usize;
    for s in 0..SECTORS {
        let is_current = outfit_at(page, s, outfits)
            .and_then(|o| o.id.as_deref())
            .is_some_and(|id| Some(id) == selected.as_deref());
        let value = if is_current {
            0.0
        } else if hovered == Some(s) {
            1.0
        } else if s % 2 == 0 {
            0.3
        } else {
            0.4
        };
        for i in 0..per_sector {
            let a0 = std::f32::consts::TAU * (s * per_sector + i) as f32 / RENDER_SECTORS;
            let a1 = std::f32::consts::TAU * (s * per_sector + i + 1) as f32 / RENDER_SECTORS;
            let quad = [
                [g.cx + g.inner_edge * a0.cos(), g.cy + g.inner_edge * a0.sin()],
                [g.cx + g.inner_edge * a1.cos(), g.cy + g.inner_edge * a1.sin()],
                [g.cx + g.outer * a1.cos(), g.cy + g.outer * a1.sin()],
                [g.cx + g.outer * a0.cos(), g.cy + g.outer * a0.sin()],
            ];
            draw.quad(quad, shade(value));
        }
    }

    // Thumbnails, one per sector, at Java's angle theta * (i - 1.5) and 0.5 * (R - innerEdge) wide.
    let distance = 0.5 * (g.outer + g.inner_edge);
    let size = 0.5 * (g.outer - g.inner_edge);
    let step = std::f32::consts::TAU / SECTORS as f32;
    for i in 0..SECTORS {
        let Some(outfit) = outfit_at(page, i, outfits) else { break };
        let angle = step * (i as f32 - 1.5);
        let cx = g.cx + distance * angle.cos();
        let cy = g.cy + distance * angle.sin();
        let dst = [cx - size / 2.0, cy - size / 2.0, size, size];
        let url = outfit
            .thumbnail
            .as_deref()
            .map(|u| format!("{u}?width=276"))
            .unwrap_or_default();
        // Java `drawThumbs`: 50 % for the equipped outfit or an unusable one, 80 % otherwise.
        let chosen = outfit.id.as_deref().is_some_and(|id| Some(id) == selected.as_deref());
        let tint = if chosen || !outfit.usable { 0x80_FF_FF_FF } else { 0xCC_FF_FF_FF };
        match tex::image(&url) {
            Some(image) => draw_thumbnail(draw, &image, dst, tint),
            None => draw.fill(dst, 0x60_40_40_60),
        }
        let name = outfit.name.clone().unwrap_or_else(|| "Outfit".to_owned());
        let at = [cx - draw.text_width(&name) / 2.0, cy + size / 2.0 + 2.0];
        let colour = if outfit.usable { 0xFF_FF_FF_FF } else { 0xFF_A0_A0_A0 };
        draw.text(&name, at, colour, true);
    }

    // Title, page arrows and the centre label.
    let label = page_label(page, outfits.len());
    draw.text(&label, [g.cx - draw.text_width(&label) / 2.0, g.title_y], 0xFF_FF_FF_FF, true);
    let arrow_l = g.cx - draw.text_width(&label) / 2.0 - 12.0;
    let arrow_r = g.cx + draw.text_width(&label) / 2.0 + 12.0;
    draw.text("<", [arrow_l, g.title_y], 0xFF_FF_FF_FF, true);
    draw.text(">", [arrow_r, g.title_y], 0xFF_FF_FF_FF, true);

    // The centre is the barrier picture at 80 % alpha (`OutfitWheelScreen.drawThumbs`'s centre
    // quad, `NO_OUTFIT_LOCATION` = `minecraft:textures/item/barrier.png`), a third of the
    // thumbnail box each way from the middle.
    if !outfits.is_empty() {
        let side = size / 3.0 * 2.0;
        let dst = [g.cx - side / 2.0, g.cy - side / 2.0, side, side];
        let region = GuiBlitRegion::new([0.0, 0.0], [16, 16], [16, 16]);
        if let Ok(id) = Identifier::parse("minecraft:textures/item/barrier.png") {
            let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, 0xCC_FF_FF_FF));
        }
    }

    // Status: loading, failure, signed out, or the last result.
    let line = match &ui.outfits {
        Load::Loading => Some(("Loading outfits...".to_owned(), 0xFF_A0_A0_A0)),
        Load::Failed(_) if store().jwt.is_none() => {
            Some(("Signed out — sign in from the Cosmetica settings screen.".to_owned(), 0xFF_FF_AA_55))
        }
        Load::Failed(e) => Some((format!("Could not load outfits: {e}"), 0xFF_FF_80_80)),
        Load::Ready(list) if list.is_empty() => {
            Some(("No outfits yet — create one on cosmetica.cc.".to_owned(), 0xFF_A0_A0_A0))
        }
        _ => None,
    };
    let line = line.or_else(|| ui.status.as_ref().map(|(m, _)| (m.clone(), 0xFF_FF_FF_AA)));
    if let Some((text, colour)) = line {
        draw.text(&text, [g.cx - draw.text_width(&text) / 2.0, g.cy + g.outer + 14.0], colour, true);
    }
}

/// Blit one frame of an uploaded image into `dst`.
fn draw_thumbnail(draw: &mut dyn DrawContext, image: &Image, dst: [f32; 4], tint: u32) {
    let region = tex::region(image);
    let id = image.id.clone();
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}

/// `screen_mouse_button_pressed_pre`: left click picks a sector or the centre, right pages forward.
pub fn click(screen: &ScreenView<'_>, button: i32) -> bool {
    if button == 1 {
        page_by(1);
        return true;
    }
    if button != 0 {
        return false;
    }
    let g = geometry(screen);

    // The `<` and `>` arrows either side of the page label (Java `getPageButtonDimensions`).
    if screen.mouse[1] >= g.title_y - 2.0 && screen.mouse[1] <= g.title_y + 12.0 {
        let dx = screen.mouse[0] - g.cx;
        if (-90.0..-30.0).contains(&dx) {
            page_by(-1);
            return true;
        }
        if (30.0..90.0).contains(&dx) {
            page_by(1);
            return true;
        }
    }

    let Some(sector) = sector_at(&g, screen.mouse) else { return false };
    if sector == SECTORS {
        // Java `clearOutfit` only asks the API when something is equipped.
        if current_outfit_id().is_some() {
            request_unequip();
        }
        return true;
    }
    let outfit = {
        let u = ui();
        match &u.outfits {
            Load::Ready(list) => outfit_at(u.wheel_page, sector, list).cloned(),
            _ => None,
        }
    };
    if let Some(outfit) = outfit {
        if let Some(id) = outfit.id.clone() {
            if Some(&id) != current_outfit_id().as_ref() {
                let name = outfit.name.clone().unwrap_or_else(|| "outfit".to_owned());
                request_equip(id, name);
            }
        }
    }
    true
}

/// Change page by `delta`, wrapping (Java `mouseScrolled` and the `<` / `>` arrows).
pub fn page_by(delta: i32) {
    let len = match &ui().outfits {
        Load::Ready(l) => l.len(),
        _ => 0,
    };
    let last = last_page(len);
    let mut u = ui();
    let mut page = u.wheel_page + delta;
    if page > last {
        page = 0;
    }
    if page < 0 {
        page = last;
    }
    u.wheel_page = page;
}

/// Hold-to-show: close the wheel once its key has been up for two ticks (`OutfitWheelScreen.tick`,
/// hold mode). With `CosmeticaSettings.TOGGLE_OUTFIT_WHEEL` on the wheel stays until Escape or a
/// chosen outfit's screen closes, as Java's toggle mode.
///
/// The mapping's logical state is cleared when a screen opens (`KeyMapping.releaseAll`), so the
/// physical state of the current binding is read instead, as Java's `OutfitWheelScreen.isDown` does.
pub fn tick(host: &mut dyn ClientHost) {
    if ui().screen != Some(Screen::Wheel) || host.mod_screen() != Some(super::MOD_ID) {
        return;
    }
    if crate::store::store().settings.toggle_outfit_wheel {
        // Toggle mode: the key press opened it, nothing closes it but Escape or a pick.
        return;
    }
    // Read each lock in its own statement: `store()` and `ui()` are different mutexes and the draw
    // path takes the UI lock first, so never hold one while taking the other in this order.
    let tick = store().tick;
    let opened = ui().opened_tick;
    if tick <= opened + 1 {
        // The press that opened the wheel is still the same press.
        return;
    }
    let binding = host
        .mod_key_mapping(super::MOD_ID, super::hooks::SELECT_OUTFIT)
        .ok()
        .and_then(|m| m.binding(host).ok().map(|(key, _)| key.to_owned()));
    let down = match binding.as_deref() {
        Some(key) if key != "key.keyboard.unknown" => host.is_key_down(key),
        // Unbound or a stale handle: keep the wheel open; Escape and right click still close it.
        _ => true,
    };
    let held = {
        let mut u = ui();
        if down {
            u.wheel_hold = 0;
        } else {
            u.wheel_hold = u.wheel_hold.saturating_add(1);
        }
        u.wheel_hold
    };
    if held > 1 {
        close(host);
    }
}

/// Key handling for the wheel (Java `OutfitWheelScreen.keyPressed` / `shouldCloseOnEsc`).
///
/// Escape closes the wheel only in toggle mode; in hold mode the key release is what closes it, and
/// Java's `shouldCloseOnEsc` returns false there, so Escape does nothing. Returning `true` consumes
/// the key before the screen's own Escape-to-close behaviour.
pub fn key(_host: &dyn ClientHost, key: &str) -> bool {
    if key != "key.keyboard.escape" {
        return false;
    }
    escape_is_swallowed(crate::store::store().settings.toggle_outfit_wheel)
}

/// Whether Escape does nothing: hold mode (`shouldCloseOnEsc` false), i.e. the wheel closes when the
/// key is released, not on Escape.
fn escape_is_swallowed(toggle_outfit_wheel: bool) -> bool {
    !toggle_outfit_wheel
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geometry() -> Geometry {
        Geometry { cx: 100.0, cy: 100.0, outer: 90.0, inner_button: 18.0, inner_edge: 22.5, title_y: 0.0 }
    }

    /// `OutfitWheelScreen.getSelectedButton`: 0..6 are the ring's sectors, 6 is the centre button.
    #[test]
    fn sectors_follow_the_java_division() {
        let g = geometry();
        // Sector 0 spans 240°..300° (Java `Division` sections start at 2π·4/6), measured clockwise
        // from +x with y growing down, so 270° is straight up on screen.
        assert_eq!(sector_at(&g, [100.0, 40.0]), Some(0));
        // 330°: up and to the right.
        let (c, s): (f32, f32) = (330f32.to_radians().cos(), 330f32.to_radians().sin());
        assert_eq!(sector_at(&g, [100.0 + 60.0 * c, 100.0 + 60.0 * s]), Some(1));
        // 30°: down and to the right, in sector 2 (0°..60°).
        let (c, s): (f32, f32) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
        assert_eq!(sector_at(&g, [100.0 + 60.0 * c, 100.0 + 60.0 * s]), Some(2));
        // Straight down is 90°, in sector 3 (60°..120°); straight left is 180°, sector 5.
        assert_eq!(sector_at(&g, [100.0, 160.0]), Some(3));
        assert_eq!(sector_at(&g, [40.0, 100.0]), Some(5));
    }

    #[test]
    fn the_centre_and_the_gaps_are_not_outfits() {
        let g = geometry();
        assert_eq!(sector_at(&g, [100.0, 100.0]), Some(SECTORS));
        assert_eq!(sector_at(&g, [100.0, 100.0 + 20.0]), None);
        assert_eq!(sector_at(&g, [100.0, 100.0 + 200.0]), None);
    }

    #[test]
    fn paging_wraps_like_the_java_screen() {
        assert_eq!(last_page(0), 0);
        assert_eq!(last_page(1), 0);
        assert_eq!(last_page(SECTORS), 0);
        assert_eq!(last_page(SECTORS + 1), 1);
        assert_eq!(page_label(0, 7), "Page 1/2");
        assert_eq!(page_label(1, 12), "Page 2/2");
    }

    #[test]
    fn escape_follows_the_java_toggle_setting() {
        // `shouldCloseOnEsc` returns `TOGGLE_OUTFIT_WHEEL`: toggle mode lets Escape close, hold mode
        // swallows it because the key release is what closes the wheel.
        assert!(!escape_is_swallowed(true));
        assert!(escape_is_swallowed(false));
    }
}
