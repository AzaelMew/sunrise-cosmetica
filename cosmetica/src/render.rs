//! The player layer: accessories (hats, shoulder buddies, back bling), capes and elytras.
//! Runs inside the engine's draw with no host: everything comes from the store.

use crate::cape::{self, CapeMotion};
use crate::cosmetics::{self, AccessoryInstance, Attachment, PlayerCosmetics};
use crate::model::{self, Mat4, Quad};
use crate::store::{self, EntityInfo, Texture};
use mod_api::*;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub struct CosmeticsLayer;

/// Per-entity cape chase state, owned by the draw (frames, not ticks).
fn motions() -> &'static Mutex<HashMap<u32, CapeMotion>> {
    static M: OnceLock<Mutex<HashMap<u32, CapeMotion>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

pub fn forget_motion(id: u32) {
    if let Ok(mut m) = motions().lock() {
        m.remove(&id);
    }
}

pub fn clear_motions() {
    if let Ok(mut m) = motions().lock() {
        m.clear();
    }
}

/// Everything one draw needs, copied out of the store so the lock is released before drawing.
struct Plan {
    info: EntityInfo,
    cosmetics: std::sync::Arc<PlayerCosmetics>,
    accessories: Vec<(AccessoryInstance, std::sync::Arc<model::BakedModel>, Texture)>,
    cloak: Option<Texture>,
    elytra_tex: Option<Texture>,
    cape_hidden_stock: bool,
    tick: u64,
}

fn plan(entity: &EntityRenderState) -> Option<Plan> {
    let st = store::try_store()?;
    let mut info = match st.entities.get(&entity.id) {
        Some(info) => info.clone(),
        // A screen's copy of this window's player (the Cosmetica menus' preview, the inventory)
        // has an id of its own but stands where the player does.
        None => {
            if let Some(path) = std::env::var_os("COSMETICA_DEBUG_POSE").filter(|v| !v.is_empty()) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "unknown entity {} at {:?}; local {:?} known {:?}", entity.id, entity.position, st.local_pos, st.entities.keys().collect::<Vec<_>>());
                }
            }
            let here = st.local_pos?;
            let d2: f64 = (0..3).map(|i| (entity.position[i] - here[i]).powi(2)).sum();
            if d2 > 4.0 {
                return None;
            }
            st.local_info.clone()?
        }
    };
    if info.local && !st.settings.show_own {
        return None;
    }
    if info.local && st.preview_show_elytra {
        info.elytra = true;
        info.chest = true;
    }
    let cosmetics = st.drawn_cosmetics(info.uuid)?;
    let s = &st.settings;
    let mut accessories = Vec::new();
    if s.show_accessories {
        for a in &cosmetics.accessories {
            if !accessory_kind_enabled(s, a) {
                continue;
            }
            if let (Some(m), Some(t)) = (st.model(&a.model_url, a.uses_uv_rotations), st.texture(&a.texture_url)) {
                accessories.push((a.clone(), m, t));
            }
        }
    }
    let cloak = if s.show_capes { cosmetics.cloak.as_ref().and_then(|c| st.texture(&c.texture_url)) } else { None };
    let elytra_tex = if s.show_capes {
        cosmetics.elytra.as_ref().and_then(|c| st.texture(&c.texture_url))
    } else {
        None
    };
    Some(Plan {
        info,
        cosmetics: cosmetics.clone(),
        accessories,
        cloak,
        elytra_tex,
        cape_hidden_stock: s.hide_vanilla_capes,
        tick: st.tick,
    })
}

fn accessory_kind_enabled(s: &store::Settings, a: &AccessoryInstance) -> bool {
    // Cosmetica's own split: hats on the head, back bling on the body with z >= 0 is not
    // distinguishable from the API, so use the attachment only (Java: Accessory type).
    match a.attachment {
        Attachment::Head => s.show_hats,
        _ => s.show_body_accessories,
    }
}

/// Model-root frame: vanilla model space (y down, texels/16 = blocks).
/// The player renderer scales the whole model by 0.9375 (`AvatarRenderer.scale`, Sunrise
/// `mobs/render.rs` `species_scale`) after the flip and before the -1.501 lift; the layer frame
/// starts before it, so capes, elytras and accessories must apply it themselves.
const AVATAR_SCALE: f32 = 0.9375;

/// The layer frame is the body's yaw only; vanilla `AvatarRenderer.setupRotations` also tilts the
/// whole body while gliding, swimming or riptide-spinning. Apply it, then the model-root flip.
fn enter_model_root(draw: &mut dyn BlockEntityDrawContext, entity: &EntityRenderState) {
    // This frame is vanilla's turned 180 degrees about Y (+z forward instead of -z), so vanilla's
    // X rotations change sign and its z translations flip (R_y(180) R_x(a) R_y(180) = R_x(-a)).
    if let Some(living) = &entity.living {
        let x_rot = entity.pitch;
        match living.pose {
            // `fallFlyingScale` reaches 1 after ~10 ticks of gliding; the frame doesn't carry it.
            Pose::FallFlying => draw.rotate_about([1.0, 0.0, 0.0], 90.0 + x_rot, [0.0; 3]),
            Pose::SpinAttack => {
                draw.rotate_about([1.0, 0.0, 0.0], 90.0 + x_rot, [0.0; 3]);
                draw.rotate_about([0.0, 1.0, 0.0], entity.age * -75.0, [0.0; 3]);
            }
            Pose::Swimming => {
                let target = if living.is_in_water { -90.0 - x_rot } else { -90.0 };
                draw.rotate_about([1.0, 0.0, 0.0], -target, [0.0; 3]);
                draw.translate([0.0, -1.0, -0.3]);
            }
            _ => {}
        }
    }
    draw.scale([AVATAR_SCALE, -AVATAR_SCALE, -AVATAR_SCALE]);
    draw.translate([0.0, -1.501, 0.0]);
}

/// Compose a part's chain from the root down into the draw stack.
fn enter_part(draw: &mut dyn BlockEntityDrawContext, body: &dyn FrameModel, name: &str) -> Option<bool> {
    let part = body.part(name)?;
    let mut chain = vec![part];
    let mut cur = part.parent;
    while let Some(i) = cur {
        let p = body.part_at(i)?;
        chain.push(p);
        cur = p.parent;
    }
    for p in chain.iter().rev() {
        let q = p.local_pose;
        draw.translate([q[0] / 16.0, q[1] / 16.0, q[2] / 16.0]);
        if q[5] != 0.0 {
            draw.rotate_about([0.0, 0.0, 1.0], q[5].to_degrees(), [0.0; 3]);
        }
        if q[4] != 0.0 {
            draw.rotate_about([0.0, 1.0, 0.0], q[4].to_degrees(), [0.0; 3]);
        }
        if q[3] != 0.0 {
            draw.rotate_about([1.0, 0.0, 0.0], q[3].to_degrees(), [0.0; 3]);
        }
        if q[6] != 1.0 || q[7] != 1.0 || q[8] != 1.0 {
            draw.scale([q[6], q[7], q[8]]);
        }
    }
    Some(part.visible)
}

/// Animation frame for a texture, Java CosmeticaTexture tick loop (counter per client tick).
fn frame_of(tex: &Texture, ticks_per_frame: u32, tick: u64) -> u32 {
    if tex.frames <= 1 {
        return 0;
    }
    ((tick / ticks_per_frame.max(1) as u64) % tex.frames as u64) as u32
}

fn draw_quads(
    draw: &mut dyn BlockEntityDrawContext,
    rt: RenderTypeRef,
    quads: &[Quad],
    scale: f32,
    frame: u32,
    frames: u32,
    v_scale: f32,
    tint: u32,
) {
    let frames = frames.max(1) as f32;
    let f = frame as f32;
    for q in quads {
        let corners = q.pos.map(|p| [p[0] * scale, p[1] * scale, p[2] * scale]);
        let uv = q.uv.map(|[u, v]| [u, (f + v * v_scale) / frames]);
        draw.textured_quad(rt, corners, uv, tint);
    }
}

fn hidden_by_equipment(
    a: &AccessoryInstance,
    baked: &model::BakedModel,
    info: &EntityInfo,
    cloak_drawn: bool,
) -> bool {
    let f = a.flags;
    (f & cosmetics::HIDE_WITH_HELMET != 0 && info.head)
        || (f & cosmetics::HIDE_WITH_ELYTRA != 0 && info.elytra)
        || (f & cosmetics::HIDE_WITH_CHESTPLATE != 0 && info.chest && !info.elytra)
        || (f & cosmetics::HIDE_WITH_CLOAK != 0 && cloak_drawn && !info.elytra)
        || (f & cosmetics::HIDE_WITH_LEGGINGS != 0 && info.legs)
        || (f & cosmetics::HIDE_WITH_BOOTS != 0 && info.feet)
        || (f & cosmetics::HIDE_WITH_PARROT != 0 && parrot_hides(a, baked, info))
}

/// The shoulder a `HIDE_WITH_PARROT` accessory belongs to
/// (`HumanoidAccessoriesLayer.java:210-250`). `Some(true)` is the player's left,
/// `Some(false)` the right, `None` when it is too centred to tell — then either
/// shoulder's parrot hides it.
fn parrot_side(a: &AccessoryInstance, baked: &model::BakedModel) -> Option<bool> {
    match a.attachment {
        Attachment::Head | Attachment::Body => {
            // `horizontalPosition = bboxCentre.x - 8 + offset.x * 16`; our texel-space
            // bounds and raw (16ths) offset are already in the Java expression's units,
            // and head/body accessories take no dx shift (`Accessory.java:226-254`).
            let centre = (baked.min[0] + baked.max[0]) / 2.0;
            let horizontal = centre - 8.0 + a.offset[0];
            (horizontal.abs() > 0.5).then(|| (horizontal < 8.0) != a.mirrored)
        }
        Attachment::LeftArm | Attachment::LeftLeg => Some(!a.mirrored),
        Attachment::RightArm | Attachment::RightLeg => Some(a.mirrored),
    }
}

fn parrot_hides(a: &AccessoryInstance, baked: &model::BakedModel, info: &EntityInfo) -> bool {
    match parrot_side(a, baked) {
        Some(true) => info.parrot_left,
        Some(false) => info.parrot_right,
        None => info.parrot_left || info.parrot_right,
    }
}

impl EntityRenderLayer for CosmeticsLayer {
    fn submit(
        &self,
        entity: &EntityRenderState,
        model: Option<&dyn FrameModel>,
        draw: &mut dyn BlockEntityDrawContext,
        stock: &mut dyn StockLayerDraw,
    ) -> Result<(), String> {
        // A screen's copy of a player (the menus' preview, the inventory): the engine's GUI path
        // samples only its GUI atlas, so our dynamic textures would come out as garbage there.
        // Draw the stock layers and leave the cosmetics out until the preview overlay draws them.
        if store::try_store().is_some_and(|st| !st.entities.contains_key(&entity.id)) {
            let _ = stock.draw_stock_layer(StockLayer::Cape);
            let _ = stock.draw_stock_layer(StockLayer::Wings);
            return Ok(());
        }
        let plan = plan(entity);
        let has_cloak = plan.as_ref().is_some_and(|p| p.cloak.is_some());
        let has_elytra_tex = plan.as_ref().is_some_and(|p| p.elytra_tex.is_some() || p.cloak.is_some());

        // We hid the stock cape/wings for every player: draw them back for the others.
        if !has_cloak && !plan.as_ref().is_some_and(|p| p.cape_hidden_stock) {
            let _ = stock.draw_stock_layer(StockLayer::Cape);
        }
        let elytra_worn = plan.as_ref().is_some_and(|p| p.info.elytra);
        if !(has_elytra_tex && elytra_worn) {
            let _ = stock.draw_stock_layer(StockLayer::Wings);
        }
        let Some(plan) = plan else { return Ok(()) };

        let living = entity.living.as_ref();
        let crouching = living.is_some_and(|l| l.pose == Pose::Crouching);
        let gliding = living.is_some_and(|l| l.pose == Pose::FallFlying);

        // Cape: hidden while gliding wings are worn, as vanilla's CapeLayer.
        let cloak_drawn = has_cloak && !plan.info.elytra;
        if cloak_drawn {
            if let (Some(tex), Some(living)) = (plan.cloak, living) {
                let pose = {
                    let mut m = motions().lock().map_err(|e| e.to_string())?;
                    let motion = m.entry(entity.id).or_default();
                    motion.update(entity.position, entity.age);
                    motion.pose_gliding(
                        living.body_rot,
                        living.walk_animation_pos,
                        living.walk_animation_speed,
                        if gliding { 1.0 } else { 0.0 },
                        entity.partial,
                    )
                };
                let quads = cape::cape_quads(&pose, crouching, plan.info.chest);
                let tpf = plan.cosmetics.cloak.as_ref().map_or(1, |c| c.ticks_per_frame);
                draw.push();
                enter_model_root(draw, entity);
                draw_quads(draw, tex.rt_translucent, &quads, 1.0 / 16.0, frame_of(&tex, tpf, plan.tick), tex.frames, tex.v_scale, 0xFFFFFF);
                draw.pop();
            }
        }

        if plan.info.elytra {
            let tex = plan.elytra_tex.or(plan.cloak);
            let tpf = plan
                .cosmetics
                .elytra
                .as_ref()
                .or(plan.cosmetics.cloak.as_ref())
                .map_or(1, |c| c.ticks_per_frame);
            if let (Some(tex), Some(_)) = (tex, living) {
                let quads = cape::elytra_quads(if gliding {
                    cape::ElytraState::gliding(1.0)
                } else if crouching {
                    cape::ElytraState::crouching()
                } else {
                    cape::ElytraState::standing()
                });
                draw.push();
                enter_model_root(draw, entity);
                draw_quads(draw, tex.rt_translucent, &quads, 1.0 / 16.0, frame_of(&tex, tpf, plan.tick), tex.frames, tex.v_scale, 0xFFFFFF);
                draw.pop();
            }
        }

        let Some(body) = model else { return Ok(()) };
        if std::env::var_os("COSMETICA_DEBUG_POSE").is_some_and(|v| !v.is_empty()) && plan.tick % 20 == 0 {
            let mut chain = Vec::new();
            let mut cur = body.part("head");
            while let Some(p) = cur {
                chain.push(format!("{}={:?}", p.name, p.local_pose));
                cur = p.parent.and_then(|i| body.part_at(i));
            }
            // COSMETICA_DEBUG_POSE=<file>: append the line there (the launcher swallows stderr).
            let line = format!("cosmetica pose {:?}: {} info={:?} cloak={} elytra_tex={} cloak_url={:?}", living.map(|l| l.pose), chain.join(" <- "), plan.info, plan.cloak.is_some(), plan.elytra_tex.is_some(), plan.cosmetics.cloak.as_ref().map(|c| c.texture_url.clone()));
            if let Some(path) = std::env::var_os("COSMETICA_DEBUG_POSE") {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
        for (a, baked, tex) in &plan.accessories {
            if hidden_by_equipment(a, baked, &plan.info, cloak_drawn) {
                continue;
            }
            // Mirrored accessories swap sides (HumanoidAccessoriesLayer.java:94-141).
            let att = if a.mirrored { mirror_side(a.attachment) } else { a.attachment };
            let part_name = model::part_name(to_model_attachment(att));
            draw.push();
            enter_model_root(draw, entity);
            let visible = enter_part(draw, body, part_name);
            if visible == Some(true) {
                let m: Mat4 = model::accessory_matrix(to_model_attachment(a.attachment), a.offset, a.mirrored, plan.info.slim);
                let quads = model::transform_quads(baked, &m);
                draw_quads(draw, tex.rt_cutout, &quads, 1.0, frame_of(tex, a.ticks_per_frame, plan.tick), tex.frames, tex.v_scale, 0xFFFFFF);
            }
            draw.pop();
        }
        Ok(())
    }
}

fn mirror_side(a: Attachment) -> Attachment {
    match a {
        Attachment::LeftArm => Attachment::RightArm,
        Attachment::RightArm => Attachment::LeftArm,
        Attachment::LeftLeg => Attachment::RightLeg,
        Attachment::RightLeg => Attachment::LeftLeg,
        other => other,
    }
}

pub fn to_model_attachment(a: Attachment) -> model::Attachment {
    match a {
        Attachment::Head => model::Attachment::Head,
        Attachment::Body => model::Attachment::Body,
        Attachment::LeftArm => model::Attachment::LeftArm,
        Attachment::RightArm => model::Attachment::RightArm,
        Attachment::LeftLeg => model::Attachment::LeftLeg,
        Attachment::RightLeg => model::Attachment::RightLeg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accessory(attachment: Attachment, offset: [f32; 3], mirrored: bool, flags: u32) -> AccessoryInstance {
        AccessoryInstance {
            id: "test".into(),
            name: "test".into(),
            attachment,
            model_url: String::new(),
            texture_url: String::new(),
            frames: 1,
            ticks_per_frame: 1,
            uses_uv_rotations: false,
            offset,
            mirrored,
            flags,
        }
    }

    /// A 16x16 cube: bbox centre x = 8, so the offset alone decides the side.
    fn centred_model() -> model::BakedModel {
        model::BakedModel { quads: Vec::new(), min: [0.0, 0.0, 0.0], max: [16.0, 16.0, 16.0] }
    }

    #[test]
    fn a_centred_head_accessory_hides_with_either_shoulder() {
        let a = accessory(Attachment::Head, [0.0, 4.0, 0.0], false, cosmetics::HIDE_WITH_PARROT);
        let m = centred_model();
        assert_eq!(parrot_side(&a, &m), None);
        let left = EntityInfo { parrot_left: true, ..Default::default() };
        let right = EntityInfo { parrot_right: true, ..Default::default() };
        assert!(hidden_by_equipment(&a, &m, &left, false));
        assert!(hidden_by_equipment(&a, &m, &right, false));
        assert!(!hidden_by_equipment(&a, &m, &EntityInfo::default(), false));
    }

    #[test]
    fn a_skewed_head_accessory_picks_its_shoulder() {
        let m = centred_model();
        // +x is the player's left in vanilla model space (`render.rs` frame note).
        let a = accessory(Attachment::Head, [2.0, 4.0, 0.0], false, cosmetics::HIDE_WITH_PARROT);
        assert_eq!(parrot_side(&a, &m), Some(true));
        // ... and mirroring swaps it, as `Accessory.isMirrored` does in Java.
        let mirrored = accessory(Attachment::Head, [2.0, 4.0, 0.0], true, cosmetics::HIDE_WITH_PARROT);
        assert_eq!(parrot_side(&mirrored, &m), Some(false));
        let left = EntityInfo { parrot_left: true, ..Default::default() };
        let right = EntityInfo { parrot_right: true, ..Default::default() };
        assert!(hidden_by_equipment(&a, &m, &left, false));
        assert!(!hidden_by_equipment(&a, &m, &right, false));
        assert!(hidden_by_equipment(&mirrored, &m, &right, false));
        assert!(!hidden_by_equipment(&mirrored, &m, &left, false));
    }

    #[test]
    fn arm_and_leg_accessories_use_the_attachment_side() {
        let m = centred_model();
        let left_arm = accessory(Attachment::LeftArm, [0.0, 0.0, 0.0], false, cosmetics::HIDE_WITH_PARROT);
        let right_leg = accessory(Attachment::RightLeg, [0.0, 0.0, 0.0], false, cosmetics::HIDE_WITH_PARROT);
        assert_eq!(parrot_side(&left_arm, &m), Some(true));
        assert_eq!(parrot_side(&right_leg, &m), Some(false));
        let mirrored_left = accessory(Attachment::LeftArm, [0.0, 0.0, 0.0], true, cosmetics::HIDE_WITH_PARROT);
        assert_eq!(parrot_side(&mirrored_left, &m), Some(false));
        let left = EntityInfo { parrot_left: true, ..Default::default() };
        assert!(hidden_by_equipment(&left_arm, &m, &left, false));
        assert!(!hidden_by_equipment(&right_leg, &m, &left, false));
    }

    #[test]
    fn an_accessory_without_the_flag_ignores_parrots() {
        let m = centred_model();
        let a = accessory(Attachment::Head, [2.0, 4.0, 0.0], false, cosmetics::HIDE_WITH_HELMET);
        let both = EntityInfo { parrot_left: true, parrot_right: true, ..Default::default() };
        assert!(!hidden_by_equipment(&a, &m, &both, false));
        // The helmet rule still applies on its own.
        let helmet = EntityInfo { head: true, ..Default::default() };
        assert!(hidden_by_equipment(&a, &m, &helmet, false));
    }
}
