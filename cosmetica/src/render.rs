//! The player layer: accessories (hats, shoulder buddies, back bling), capes and elytras.
//! Runs inside the engine's draw with no host: everything comes from the store.

use crate::cape::{self, CapeMotion};
use crate::cosmetics::{self, AccessoryInstance, Attachment, PlayerCosmetics};
use crate::gui_capture::{self, CapturedQuad, RootTilt, Xform};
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

/// Drop the chase state of entities that have not been drawn for the last [`MOTION_STALE_TICKS`].
///
/// A client is told about entity removals only as an untargeted list, and no hook carries it, so
/// the draw is the only evidence an entity still exists. A re-used network id cannot inherit a
/// stale trail anyway (its `age` restarts, which re-primes), but a long session should not keep a
/// state per entity it ever drew.
pub fn prune_motions(now: u64) {
    if let Ok(mut m) = motions().lock() {
        m.retain(|_, motion| !motion.is_stale(now.saturating_sub(MOTION_STALE_TICKS)));
    }
}

/// How long a chase state survives without being drawn: 60 s.
const MOTION_STALE_TICKS: u64 = 1200;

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
    // Worn armour rides on the frame's own render state, so the hide-with-armour flags are read
    // here (a helmet another player wears must hide the hat in this frame).
    let worn = crate::equipment::worn(entity);
    info.head = worn.head;
    info.chest = worn.chest;
    info.elytra = worn.elytra;
    info.legs = worn.legs;
    info.feet = worn.feet;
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

/// `COSMETICA_DEBUG_CAPE=<path>` (test-only): append one line per drawn cloak — the entity id,
/// the render state's age, the position and the pose the body turn produced. The chase is driven
/// by `age`, so this is what shows an age restart (a re-added entity) and the lean that follows
/// it. Inert unless set.
fn debug_cape(entity: &EntityRenderState, pose: &cape::CapePose, body_rot: f32) {
    let Some(path) = std::env::var_os("COSMETICA_DEBUG_CAPE").filter(|v| !v.is_empty()) else {
        return;
    };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            f,
            "id {} age {:.3} pos {:.3?} body {:.1} lean {:.2} lean2 {:.2} flap {:.2}",
            entity.id, entity.age, entity.position, body_rot, pose.lean, pose.lean2, pose.flap
        );
    }
}

/// `COSMETICA_DEBUG_TILT=<file>`: one line per drawn frame with a whole-body tilt (inert unset).
fn debug_tilt(entity: &EntityRenderState, info: &EntityInfo, tilt: RootTilt) {
    if tilt == RootTilt::None {
        return;
    }
    let Some(path) = std::env::var_os("COSMETICA_DEBUG_TILT").filter(|v| !v.is_empty()) else {
        return;
    };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let l = entity.living.as_ref();
        let _ = writeln!(
            f,
            "id {} age {:.3} partial {:.3} pose {:?} pitch {:.1} body {:.1} head {:.1} pos {:.3?} anim {:?} tilt {:?}",
            entity.id, entity.age, entity.partial, l.map(|l| l.pose), entity.pitch,
            l.map_or(0.0, |l| l.body_rot), l.map_or(0.0, |l| l.y_rot), entity.position, info.anim, tilt
        );
    }
}

fn accessory_kind_enabled(s: &store::Settings, a: &AccessoryInstance) -> bool {
    // Cosmetica's own split: hats on the head, back bling on the body with z >= 0 is not
    // distinguishable from the API, so use the attachment only (Java: Accessory type).
    match a.attachment {
        Attachment::Head => s.show_hats,
        _ => s.show_body_accessories,
    }
}

/// The whole-body tilt this layer frame takes, as vanilla `AvatarRenderer.setupRotations` turns
/// the body (`crates/sunrise-client/src/mobs/render.rs:1206-1253`): a riptide spin; the glide,
/// eased in by `fallFlyingScale` and banked by the velocity against the look; or the swim/crawl
/// lie-down weighted by `swimAmount`, which eases out after the pose ends as well as in. All of
/// it comes from the entity's mirrored tick state ([`cape::AvatarAnim`]) and the frame's partial
/// tick, so the cosmetics turn with the body's own ease rather than with the pose flag.
fn root_tilt(entity: &EntityRenderState, info: &EntityInfo) -> RootTilt {
    let Some(living) = entity.living.as_ref() else {
        return RootTilt::None;
    };
    tilt_of(living.pose, entity.pitch, entity.age, living.body_rot + living.y_rot, entity.partial, &info.anim)
}

/// [`root_tilt`]'s rule on plain values (`head_yaw` = body + relative head yaw, in degrees).
fn tilt_of(pose: Pose, x_rot: f32, age: f32, head_yaw: f32, partial: f32, anim: &cape::AvatarAnim) -> RootTilt {
    if pose == Pose::SpinAttack {
        return RootTilt::SpinAttack { x_rot, age };
    }
    if anim.fall_flying {
        let bank = cape::glide_bank_deg(head_yaw, x_rot, anim.previous_velocity, anim.velocity, partial);
        return RootTilt::FallFlying { x_rot, scale: anim.glide_scale(partial), bank };
    }
    let amount = anim.swim_amount(partial);
    if amount > 0.0 {
        return RootTilt::Swimming { x_rot, in_water: anim.in_water, amount, visually: anim.visually_swimming };
    }
    RootTilt::None
}

/// The wings' angles this frame: the engine's eased `elytraAnimationState`, mirrored per tick
/// ([`cape::AvatarAnim`]), so they open and fold with the body's own wings; the fixed poses only
/// for an entity the tick hook has not read yet.
fn wing_state(anim: &cape::AvatarAnim, gliding: bool, crouching: bool, partial: f32) -> cape::ElytraState {
    if anim.is_live() {
        anim.elytra.state(crouching, partial)
    } else if gliding {
        cape::ElytraState::gliding(1.0)
    } else if crouching {
        cape::ElytraState::crouching()
    } else {
        cape::ElytraState::standing()
    }
}

/// The layer frame is the body's yaw only; vanilla `AvatarRenderer.setupRotations` also tilts the
/// whole body while gliding, swimming or riptide-spinning. Apply it, then the model-root flip.
/// (The pose sequence is shared with `gui_capture`, so a screen's copy is framed identically.)
fn enter_model_root(draw: &mut dyn BlockEntityDrawContext, tilt: RootTilt) {
    gui_capture::enter_model_root(draw, tilt);
}

/// Compose a part's chain from the root down into the draw stack (shared with `gui_capture`).
fn enter_part(draw: &mut dyn BlockEntityDrawContext, body: &dyn FrameModel, name: &str) -> Option<bool> {
    gui_capture::enter_part(draw, body, name)
}

/// Append `quads` transformed by `m` (already the whole layer-frame chain, including the
/// model-root flip) to a capture, with the UVs mapped into their animation frame exactly as
/// [`draw_quads`] maps them and the texels the CPU sampler reads.
#[allow(clippy::too_many_arguments)]
fn capture_quads(
    into: &mut Vec<CapturedQuad>,
    m: &Mat4,
    quads: &[Quad],
    scale: f32,
    frame: u32,
    frames: u32,
    v_scale: f32,
    tex: std::sync::Arc<crate::image::Decoded>,
    translucent: bool,
) {
    let frames = frames.max(1) as f32;
    let f = frame as f32;
    for q in quads {
        let mut captured = CapturedQuad {
            pos: [[0.0; 3]; 4],
            uv: q.uv.map(|[u, v]| [u, (f + v * v_scale) / frames]),
            tex: tex.clone(),
            translucent,
        };
        for (i, p) in q.pos.iter().enumerate() {
            captured.pos[i] = model::transform_point(m, &[p[0] * scale, p[1] * scale, p[2] * scale]);
        }
        into.push(captured);
    }
}

/// What a menu's preview overlay should draw for `entity`, a screen's copy of the player: the
/// quads this layer would submit, in its own frame ([`gui_capture`]), with the texels of every
/// texture and depth-only boxes of the player's body. None when there is nothing to draw (or the
/// body's model is missing, in which case nothing can be occluded safely).
fn capture_gui_copy(
    entity: &EntityRenderState,
    model: Option<&dyn FrameModel>,
) -> Option<gui_capture::Capture> {
    let plan = plan(entity)?;
    // Whole images for the CPU sampler: the overlay samples the same pixels the GPU had uploaded.
    let pixels = |url: &str| -> Option<std::sync::Arc<crate::image::Decoded>> {
        store::try_store()?
            .textures
            .get(url)
            .and_then(|e| e.pixels.clone())
    };
    let body = model?;

    let tilt = root_tilt(entity, &plan.info);
    // The cape's lean is unpinned by vanilla's `fallFlyingScale`, the same weight the tilt uses.
    // `fallFlyingScale` as the engine's cape takes it: `clamp((fallFlyTicks + partial)² / 100)`.
    let gliding_scale = cape::glide_scale(plan.info.anim.fall_fly_ticks as f32 + entity.partial);
    let mut root_form = Xform::new();
    gui_capture::enter_model_root(&mut root_form, tilt);
    let root = root_form.m;
    let mut capture = gui_capture::Capture {
        // `Mob::height()`: what the engine's GUI matrix lifts the model by.
        height: entity.size[1],
        // The engine poses the copy with this body yaw (`EntityRenderState`'s `body_rot`).
        body_yaw: entity.living.as_ref().map_or(0.0, |l| l.body_rot),
        ..Default::default()
    };

    let living = entity.living.as_ref();
    let crouching = living.is_some_and(|l| l.pose == Pose::Crouching);
    let gliding = living.is_some_and(|l| l.pose == Pose::FallFlying);
    let cloak_drawn = plan.cloak.is_some() && !plan.info.elytra;
    capture.has_cloak = plan.cloak.is_some();

    // Cape: hidden while gliding wings are worn, as vanilla's CapeLayer.
    if cloak_drawn {
        let url = plan
            .cosmetics
            .cloak
            .as_ref()
            .map(|c| c.texture_url.clone())
            .unwrap_or_default();
        if let (Some(tex), Some(living), Some(px)) = (plan.cloak, living, pixels(&url)) {
            let pose = {
                let mut m = motions().lock().ok()?;
                let motion = m.entry(entity.id).or_default();
                motion.update(entity.position, entity.age);
                motion.mark_seen(plan.tick);
                motion.pose_gliding(
                    living.body_rot,
                    living.walk_animation_pos,
                    living.walk_animation_speed,
                    gliding_scale,
                    entity.partial,
                )
            };
            let quads = cape::cape_quads(&pose, crouching, plan.info.chest);
            let tpf = plan.cosmetics.cloak.as_ref().map_or(1, |c| c.ticks_per_frame);
            capture_quads(
                &mut capture.quads,
                &root,
                &quads,
                1.0 / 16.0,
                frame_of(&tex, tpf, plan.tick),
                tex.frames,
                tex.v_scale,
                px,
                true,
            );
        }
    }

    // Elytra wings (their own texture, or the cloak's with vanilla's wing layout).
    capture.has_elytra = plan.info.elytra && (plan.elytra_tex.is_some() || plan.cloak.is_some());
    if plan.info.elytra {
        let tex = plan.elytra_tex.or(plan.cloak);
        let url = if plan.elytra_tex.is_some() {
            plan.cosmetics.elytra.as_ref().map(|c| c.texture_url.clone())
        } else {
            plan.cosmetics.cloak.as_ref().map(|c| c.texture_url.clone())
        }
        .unwrap_or_default();
        let tpf = plan
            .cosmetics
            .elytra
            .as_ref()
            .or(plan.cosmetics.cloak.as_ref())
            .map_or(1, |c| c.ticks_per_frame);
        if let (Some(tex), Some(px)) = (tex, pixels(&url)) {
            let quads = cape::elytra_quads(wing_state(&plan.info.anim, gliding, crouching, entity.partial));
            let frame = frame_of(&tex, tpf, plan.tick);
            capture_quads(&mut capture.quads, &root, &quads, 1.0 / 16.0, frame, tex.frames, tex.v_scale, px, true);
        }
    }

    // Depth-only body boxes, so a cosmetic behind the player is not painted over it.
    capture.occluders = gui_capture::occluders(body, plan.info.slim, &root);

    for (a, baked, tex) in &plan.accessories {
        if hidden_by_equipment(a, baked, &plan.info, cloak_drawn) {
            continue;
        }
        // Mirrored accessories swap sides (HumanoidAccessoriesLayer.java:94-141).
        let att = if a.mirrored { mirror_side(a.attachment) } else { a.attachment };
        let part_name = model::part_name(to_model_attachment(att));
        let Some(px) = pixels(&a.texture_url) else { continue };
        let mut part_form = Xform::new();
        if gui_capture::enter_part(&mut part_form, body, part_name) != Some(true) {
            continue;
        }
        let m = model::accessory_matrix(to_model_attachment(a.attachment), a.offset, a.mirrored, plan.info.slim);
        let chain = model::mat_mul(&root, &part_form.m);
        let quads = model::transform_quads(baked, &m);
        capture_quads(
            &mut capture.quads,
            &chain,
            &quads,
            1.0,
            frame_of(tex, a.ticks_per_frame, plan.tick),
            tex.frames,
            tex.v_scale,
            px,
            false,
        );
    }
    Some(capture)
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
        // A screen's copy of a player (the menus' preview, the inventory) stands where the player
        // does and has an id of its own. The engine's GUI path samples only its GUI atlas, so our
        // dynamic textures would come out as garbage there: draw the stock layers, and hand the
        // cosmetics to the menu's own CPU overlay (`ui::preview3d`) instead of submitting quads.
        if store::try_store().is_some_and(|st| !st.entities.contains_key(&entity.id)) {
            // `CosmeticaSettings.HIDE_VANILLA_CAPES` hides the stock cape here as it does in the
            // world (the world path reads `plan.cape_hidden_stock`).
            let hide_stock = store::try_store().is_some_and(|st| st.settings.hide_vanilla_capes);
            if crate::ui::preview_open() {
                if let Some(capture) = capture_gui_copy(entity, model) {
                    let stock_cape = !capture.has_cloak && !hide_stock;
                    let stock_wings = !capture.has_elytra;
                    if stock_cape {
                        let _ = stock.draw_stock_layer(StockLayer::Cape);
                    }
                    if stock_wings {
                        let _ = stock.draw_stock_layer(StockLayer::Wings);
                    }
                    gui_capture::publish(capture);
                    return Ok(());
                }
            }
            if !hide_stock {
                let _ = stock.draw_stock_layer(StockLayer::Cape);
            }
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
        // The body's own ease into the glide/swim, which every cosmetic in this frame follows.
        let tilt = root_tilt(entity, &plan.info);
        debug_tilt(entity, &plan.info, tilt);
        // `fallFlyingScale` as the engine's cape takes it: `clamp((fallFlyTicks + partial)² / 100)`.
        let gliding_scale = cape::glide_scale(plan.info.anim.fall_fly_ticks as f32 + entity.partial);

        // Cape: hidden while gliding wings are worn, as vanilla's CapeLayer.
        let cloak_drawn = has_cloak && !plan.info.elytra;
        if cloak_drawn {
            if let (Some(tex), Some(living)) = (plan.cloak, living) {
                let pose = {
                    let mut m = motions().lock().map_err(|e| e.to_string())?;
                    let motion = m.entry(entity.id).or_default();
                    motion.update(entity.position, entity.age);
                    motion.mark_seen(plan.tick);
                    motion.pose_gliding(
                        living.body_rot,
                        living.walk_animation_pos,
                        living.walk_animation_speed,
                        gliding_scale,
                        entity.partial,
                    )
                };
                debug_cape(entity, &pose, living.body_rot);
                let quads = cape::cape_quads(&pose, crouching, plan.info.chest);
                let tpf = plan.cosmetics.cloak.as_ref().map_or(1, |c| c.ticks_per_frame);
                draw.push();
                enter_model_root(draw, tilt);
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
                let quads = cape::elytra_quads(wing_state(&plan.info.anim, gliding, crouching, entity.partial));
                draw.push();
                enter_model_root(draw, tilt);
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
            enter_model_root(draw, tilt);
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

    fn anim_after(inputs: &[cape::AnimInput]) -> cape::AvatarAnim {
        let mut a = cape::AvatarAnim::default();
        for i in inputs {
            a.advance(*i);
        }
        a
    }

    #[test]
    fn the_glide_tilt_follows_the_games_glide_ticks() {
        // `scale = min((fallFlyTicks + partial)^2 / 100, 1)` from the game's own count.
        let input = |t: i32, ticks: i32| cape::AnimInput {
            tick_count: Some(t),
            fall_flying: ticks > 0,
            fall_fly_ticks: Some(ticks),
            pose_fall_flying: ticks > 0,
            velocity: [0.0, 0.0, 0.5],
            ..Default::default()
        };
        let anim = anim_after(&[input(10, 0), input(11, 4)]);
        let t = tilt_of(Pose::FallFlying, -10.0, 11.5, 0.0, 0.5, &anim);
        assert!(matches!(t, RootTilt::FallFlying { scale, bank, .. } if (scale - 0.2025).abs() < 1e-6 && bank.abs() < 1e-4), "{t:?}");
        // The glide flag, not the pose: a pose still FallFlying after the glide ended eases the
        // swim amount up instead (`isVisuallySwimming`).
        let ended = anim_after(&[input(10, 0), input(11, 4), cape::AnimInput { pose_fall_flying: true, ..input(12, 0) }]);
        assert!(matches!(tilt_of(Pose::FallFlying, 0.0, 12.0, 0.0, 1.0, &ended), RootTilt::Swimming { visually: true, .. }));
    }

    #[test]
    fn the_swim_and_crawl_tilt_eases_out_after_the_pose_ends() {
        let swim = |t: i32| cape::AnimInput { tick_count: Some(t), pose_swimming: true, ..Default::default() };
        let stand = |t: i32| cape::AnimInput { tick_count: Some(t), ..Default::default() };
        let mut inputs = vec![stand(0)];
        inputs.extend((1..=20).map(swim));
        let lying = anim_after(&inputs);
        assert_eq!(tilt_of(Pose::Swimming, 0.0, 20.0, 0.0, 1.0, &lying), RootTilt::Swimming { x_rot: 0.0, in_water: false, amount: 1.0, visually: true });
        // Standing up (crawl ends): the render pose is Standing at once, but the body eases up.
        inputs.push(stand(21));
        let rising = anim_after(&inputs);
        let t = tilt_of(Pose::Standing, 0.0, 21.0, 0.0, 1.0, &rising);
        assert!(matches!(t, RootTilt::Swimming { amount, visually: false, .. } if (amount - 0.91).abs() < 1e-5), "{t:?}");
        inputs.extend((22..=40).map(stand));
        assert_eq!(tilt_of(Pose::Standing, 0.0, 40.0, 0.0, 1.0, &anim_after(&inputs)), RootTilt::None);
    }

    #[test]
    fn the_riptide_spin_has_no_ramp() {
        // `AvatarRenderer.setupRotations` spins a riptiding body at once, and the glide ramp does
        // not apply; the spin's own tilt is the full `-90 - pitch` from the first frame.
        let t = tilt_of(Pose::SpinAttack, 4.0, 10.0, 0.0, 0.0, &cape::AvatarAnim::default());
        assert_eq!(t, RootTilt::SpinAttack { x_rot: 4.0, age: 10.0 });
    }
}
