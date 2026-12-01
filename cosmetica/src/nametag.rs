//! Name tag extras: the lore line above the name and the icon left of it
//! (cosmetica-core impl/NametagRenderer.java, mixin/nametags/EntityRendererMixin.java).
//! Prefix/suffix are applied by the name-text hook in lib.rs.

use crate::store::{self, Texture};
use mod_api::*;

/// Vanilla font scale: one font pixel is 0.025 blocks.
const FONT: f32 = 0.025;
/// Lore is drawn at 75 % (NametagRenderer.java:168-201).
const LORE_SCALE: f32 = 0.75;
/// Java pushes the name 0.15 blocks down under the lore; we keep the name and lift the lore.
const LORE_LIFT: f32 = 0.15 + 9.0 * FONT * 0.25;

struct TagPlan {
    lore: Option<String>,
    lore_icon: Option<Texture>,
    icon: Option<(Texture, u32)>,
    icon_transparent: bool,
    tick: u64,
    bg: Option<RenderTypeRef>,
}

fn plan(entity_id: u32) -> Option<TagPlan> {
    let st = store::try_store()?;
    let info = st.entities.get(&entity_id)?.clone();
    if info.local && !st.settings.show_own {
        return None;
    }
    let c = st.drawn_cosmetics(info.uuid)?;
    let s = &st.settings;
    let lore = c.lore.as_ref().filter(|_| s.show_lore).map(|l| l.text.clone()).filter(|t| !t.is_empty());
    let lore_icon = c
        .lore
        .as_ref()
        .filter(|_| s.show_lore)
        .and_then(|l| l.icon_url.as_deref())
        .and_then(|u| st.texture(u));
    let icon = c
        .icon
        .as_ref()
        .filter(|_| s.show_icons)
        .and_then(|i| st.texture(&i.texture_url).map(|t| (t, i.ticks_per_frame)));
    if lore.is_none() && icon.is_none() {
        return None;
    }
    Some(TagPlan { lore, lore_icon, icon, icon_transparent: c.icon_transparent, tick: st.tick, bg: st.bg_rt })
}

/// Turn the pose to face the camera and scale to font pixels (vanilla submitNameTag).
fn billboard(draw: &mut dyn BlockEntityDrawContext) {
    let [yaw, pitch, roll] = draw.view().camera_rotation();
    draw.rotate_about([0.0, 1.0, 0.0], 180.0 - yaw, [0.0; 3]);
    draw.rotate_about([1.0, 0.0, 0.0], -pitch, [0.0; 3]);
    if roll != 0.0 {
        draw.rotate_about([0.0, 0.0, 1.0], -roll, [0.0; 3]);
    }
    draw.scale([FONT, -FONT, FONT]);
}

/// An icon `h` font pixels tall with its left edge at `x`, top at `y`; returns its advance.
fn icon(draw: &mut dyn BlockEntityDrawContext, tex: &Texture, tpf: u32, tick: u64, x: f32, y: f32, alpha_tint: bool) -> f32 {
    let frame_h = tex.height as f32 / tex.frames.max(1) as f32;
    let scale = 8.0 / frame_h.max(1.0);
    let w = tex.width as f32 * scale;
    let h = 8.0;
    let frame = if tex.frames > 1 { ((tick / tpf.max(1) as u64) % tex.frames as u64) as f32 } else { 0.0 };
    let frames = tex.frames.max(1) as f32;
    let v0 = frame / frames;
    let v1 = (frame + 1.0) / frames;
    // Slightly in front of the text plane so it is not z-fighting the background.
    let z = -0.01;
    let corners = [[x, y, z], [x, y + h, z], [x + w, y + h, z], [x + w, y, z]];
    let uv = [[0.0, v0], [0.0, v1], [1.0, v1], [1.0, v0]];
    // Java tints a transparent icon 0x48FFFFFF; textured_quad has RGB tint only, so the
    // translucent render type dims it instead.
    let _ = alpha_tint;
    draw.textured_quad(tex.rt_translucent, corners, uv, 0xFFFFFF);
    w + 2.0
}

pub fn on_name_line(entity_id: u32, kind: &str, line: NameTagLine, content: &str, attachment: [f64; 3], draw: &mut dyn BlockEntityDrawContext) {
    if kind != "minecraft:player" || line != NameTagLine::Name {
        return;
    }
    let Some(p) = plan(entity_id) else { return };
    let name_w = draw.text_width(&Text::literal(content));
    draw.push();
    draw.translate([attachment[0] as f32, attachment[1] as f32 + 0.5, attachment[2] as f32]);
    billboard(draw);
    if let Some((tex, tpf)) = &p.icon {
        // Left of the name and its background (Java puts it at the start of the string).
        let fh = tex.height as f32 / tex.frames.max(1) as f32;
        let w = tex.width as f32 * 8.0 / fh.max(1.0);
        icon(draw, tex, *tpf, p.tick, -name_w / 2.0 - 2.0 - w, 0.0, p.icon_transparent);
    }
    if let Some(lore) = &p.lore {
        draw.push();
        draw.translate([0.0, -LORE_LIFT / FONT, 0.0]);
        draw.scale([LORE_SCALE, LORE_SCALE, LORE_SCALE]);
        let text = Text::literal(lore.clone());
        let w = draw.text_width(&text);
        let icon_adv = p.lore_icon.as_ref().map_or(0.0, |t| {
            let fh = t.height as f32 / t.frames.max(1) as f32;
            t.width as f32 * 8.0 / fh.max(1.0) + 2.0
        });
        let total = w + icon_adv;
        let mut x = -total / 2.0;
        if let Some(bg) = p.bg {
            // Vanilla Font background: one pixel around the text, behind it.
            let (x0, x1, y0, y1, z) = (x - 1.0, x + total, -1.0, 8.0, 0.01);
            draw.textured_quad(bg, [[x0, y0, z], [x0, y1, z], [x1, y1, z], [x1, y0, z]], [[0.0, 0.0]; 4], 0xFFFFFF);
        }
        if let Some(tex) = &p.lore_icon {
            x += icon(draw, tex, 1, p.tick, x, 0.0, false);
        }
        let _ = draw.text(&text, [x, 0.0], 0xFFFF_FFFF, false, None);
        draw.pop();
    }
    draw.pop();
}
