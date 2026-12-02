//! What a screen's copy of a player would wear, captured for the CPU preview overlay.
//!
//! The engine's GUI entity path (`DrawContext::entity`) draws every vertex of the entity with
//! GUI-atlas UVs into the HUD batch (`sunrise-client/src/game/interface/gui_entity.rs`, `seen_quads`
//! → `HudBatch::quad_3d`), so a mod's dynamic texture cannot be sampled there: our
//! `textured_quad`s came out as whatever the atlas held. The layer is still drawn for that copy —
//! with the mob's own id, which is not in `store.entities` — so instead of submitting quads it
//! captures them in its own frame here: positions, per-corner UVs and the decoded texels of each
//! texture, plus depth-only boxes of the player's body parts. `ui::preview3d` then projects the
//! capture with the engine's GUI matrix and rasterises it over the preview rectangle.
//!
//! The pose stack calls are shared with the in-world path ([`Posed`], [`enter_model_root`],
//! [`enter_part`]), so the captured frame is the very frame the draw stack would produce.
//!
//! Layer frame: at the entity's feet, `+y` up, `+z` the way it faces, in blocks — the engine's
//! `mob_pose(at, body_yaw)` = `T(at) * R_y(-body_yaw)`; for a GUI copy `at` is 0 (the copy is the
//! camera of its own draw, `gui_entity_geometry`), so the frame is the yaw alone.

use crate::image::Decoded;
use crate::model::{mat_mul, transform_point, IDENTITY, Mat4};
use mod_api::{FrameModel, Pose};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

// ---------------------------------------------------------------------------------------------
// Pose stack
// ---------------------------------------------------------------------------------------------

/// The three pose-stack calls `enter_model_root`/`enter_part` make, so the same sequence drives
/// the engine's draw stack and the matrix a capture is built with. `rotate_about` takes no pivot:
/// every call in the player's chain pivots at the pose's origin.
pub trait Posed {
    fn translate(&mut self, by: [f32; 3]);
    /// Counterclockwise seen from the axis' positive end, in degrees (the API's `rotate_about`
    /// with a zero pivot).
    fn rotate_about(&mut self, axis: [f32; 3], degrees: f32);
    fn scale(&mut self, by: [f32; 3]);
}

impl Posed for dyn mod_api::BlockEntityDrawContext + '_ {
    fn translate(&mut self, by: [f32; 3]) {
        mod_api::BlockEntityDrawContext::translate(self, by);
    }
    fn rotate_about(&mut self, axis: [f32; 3], degrees: f32) {
        mod_api::BlockEntityDrawContext::rotate_about(self, axis, degrees, [0.0; 3]);
    }
    fn scale(&mut self, by: [f32; 3]) {
        mod_api::BlockEntityDrawContext::scale(self, by);
    }
}

impl<T: Posed + ?Sized> Posed for &mut T {
    fn translate(&mut self, by: [f32; 3]) {
        (**self).translate(by);
    }
    fn rotate_about(&mut self, axis: [f32; 3], degrees: f32) {
        (**self).rotate_about(axis, degrees);
    }
    fn scale(&mut self, by: [f32; 3]) {
        (**self).scale(by);
    }
}

/// `a * b` for column-major matrices: the result applies `b` first, then `a`.
pub fn mat(parts: &[&Mat4]) -> Mat4 {
    let mut m = IDENTITY;
    for part in parts {
        m = mat_mul(&m, part);
    }
    m
}

/// A pose built as the draw stack builds it: column-major, each call post-multiplying
/// (`pose *= m`, `native_block_entity_draw.rs` `apply`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xform {
    pub m: Mat4,
}

impl Default for Xform {
    fn default() -> Self {
        Self { m: IDENTITY }
    }
}

pub fn translation(x: f32, y: f32, z: f32) -> Mat4 {
    let mut m = IDENTITY;
    m[3] = [x, y, z, 1.0];
    m
}

pub fn scaling(x: f32, y: f32, z: f32) -> Mat4 {
    let mut m = IDENTITY;
    m[0][0] = x;
    m[1][1] = y;
    m[2][2] = z;
    m
}

/// Rotation of `radians` about `axis`, column-major, as `glam::Mat4::from_quat(
/// Quat::from_axis_angle(normalize_or(Y), angle))` builds it (`native_block_entity_draw.rs:911-915`).
pub fn rotation(axis: [f32; 3], radians: f32) -> Mat4 {
    let len2 = axis[0] * axis[0] + axis[1] * axis[1] + axis[2] * axis[2];
    let (x, y, z) = if len2 > 0.0 && len2.is_finite() {
        let inv = 1.0 / len2.sqrt();
        (axis[0] * inv, axis[1] * inv, axis[2] * inv)
    } else {
        // `normalize_or(Vec3::Y)`: a zero axis turns about +Y.
        (0.0, 1.0, 0.0)
    };
    let (s, c) = radians.sin_cos();
    let t = 1.0 - c;
    [
        [x * x * t + c, x * y * t + z * s, x * z * t - y * s, 0.0],
        [x * y * t - z * s, y * y * t + c, y * z * t + x * s, 0.0],
        [x * z * t + y * s, y * z * t - x * s, z * z * t + c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

impl Xform {
    pub fn new() -> Self {
        Self::default()
    }
    /// The matrix so far, applied to a point.
    pub fn point(&self, p: [f32; 3]) -> [f32; 3] {
        transform_point(&self.m, &p)
    }
}

impl Posed for Xform {
    fn translate(&mut self, by: [f32; 3]) {
        self.m = mat_mul(&self.m, &translation(by[0], by[1], by[2]));
    }
    fn rotate_about(&mut self, axis: [f32; 3], degrees: f32) {
        self.m = mat_mul(&self.m, &rotation(axis, degrees.to_radians()));
    }
    fn scale(&mut self, by: [f32; 3]) {
        self.m = mat_mul(&self.m, &scaling(by[0], by[1], by[2]));
    }
}

/// The whole-body tilt vanilla's `AvatarRenderer.setupRotations` applies while gliding, swimming
/// or spinning, in this layer frame (vanilla's turned 180° about Y: its X rotations change sign
/// and its z translations flip), then the model-root flip and the avatar scale.
///
/// The engine ramps the gliding and swimming tilts in (`fallFlyingScale`, `swimAmount`); the
/// weights are carried here so a layer shown the pose from its first frame follows the body's own
/// ease instead of jumping to the full lie-down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RootTilt {
    None,
    FallFlying { x_rot: f32, scale: f32, bank: f32 },
    SpinAttack { x_rot: f32, age: f32 },
    Swimming { x_rot: f32, in_water: bool, amount: f32, visually: bool },
}

impl RootTilt {
    /// From a render state's living pose (`render.rs` `tilt`), with the engine's eased weight:
    /// `scale` is vanilla's `fallFlyingScale`, `bank` the gliding roll
    /// ([`crate::cape::glide_bank_deg`]) and `amount` the swim weight ([`crate::cape::swim_amount`]).
    /// A pose with no ramp (a screen's static copy, a crash-report re-render) passes 1.
    pub fn weighted(
        pose: Pose,
        x_rot: f32,
        age: f32,
        in_water: bool,
        scale: f32,
        bank: f32,
        amount: f32,
    ) -> Self {
        match pose {
            Pose::FallFlying => Self::FallFlying { x_rot, scale, bank },
            Pose::SpinAttack => Self::SpinAttack { x_rot, age },
            Pose::Swimming => Self::Swimming { x_rot, in_water, amount, visually: true },
            _ => Self::None,
        }
    }
}

/// `AvatarRenderer.scale`: the player renderer scales its whole model by 0.9375 after the flip
/// and before the -1.501 lift. The layer frame starts before it, so the mod applies it itself.
pub const AVATAR_SCALE: f32 = 0.9375;

/// Enter the model-root frame (the world path's `render.rs` `enter_model_root`).
pub fn enter_model_root<T: Posed + ?Sized>(p: &mut T, tilt: RootTilt) {
    match tilt {
        RootTilt::None => {}
        RootTilt::FallFlying { x_rot, scale, bank } => {
            // `scale * (-90 - pitch)` in vanilla, whose sign flips in this frame.
            let degrees = scale.clamp(0.0, 1.0) * (90.0 + x_rot);
            if degrees != 0.0 {
                p.rotate_about([1.0, 0.0, 0.0], degrees);
            }
            // Vanilla's `base *= R_y(bank)` comes after the glide tilt: the body rolls about its
            // own flight axis (`mobs/render.rs:1218-1227`). A turn about Y is its own inverse
            // under the frame's 180° turn, so the engine's angle is used as it stands.
            if bank != 0.0 {
                p.rotate_about([0.0, 1.0, 0.0], bank);
            }
        }
        RootTilt::SpinAttack { x_rot, age } => {
            p.rotate_about([1.0, 0.0, 0.0], 90.0 + x_rot);
            p.rotate_about([0.0, 1.0, 0.0], age * -75.0);
        }
        RootTilt::Swimming { x_rot, in_water, amount, visually } => {
            let target = if in_water { -90.0 - x_rot } else { -90.0 };
            let degrees = -amount.clamp(0.0, 1.0) * target;
            if degrees != 0.0 {
                p.rotate_about([1.0, 0.0, 0.0], degrees);
            }
            // The forward drop is `isVisuallySwimming`'s, not the amount's: it goes the moment the
            // pose does (`mobs/render.rs:1264-1266`).
            if visually {
                p.translate([0.0, -1.0, -0.3]);
            }
        }
    }
    p.scale([AVATAR_SCALE, -AVATAR_SCALE, -AVATAR_SCALE]);
    p.translate([0.0, -1.501, 0.0]);
}

/// Compose a part's chain from the root down into the pose. Returns the part's own `visible`
/// (false when it or an ancestor is hidden), as the world path's `enter_part`.
pub fn enter_part<T: Posed + ?Sized>(
    p: &mut T,
    body: &dyn FrameModel,
    name: &str,
) -> Option<bool> {
    let part = body.part(name)?;
    let mut chain = vec![part];
    let mut cur = part.parent;
    while let Some(i) = cur {
        let parent = body.part_at(i)?;
        chain.push(parent);
        cur = parent.parent;
    }
    for part in chain.iter().rev() {
        let q = part.local_pose;
        p.translate([q[0] / 16.0, q[1] / 16.0, q[2] / 16.0]);
        if q[5] != 0.0 {
            p.rotate_about([0.0, 0.0, 1.0], q[5].to_degrees());
        }
        if q[4] != 0.0 {
            p.rotate_about([0.0, 1.0, 0.0], q[4].to_degrees());
        }
        if q[3] != 0.0 {
            p.rotate_about([1.0, 0.0, 0.0], q[3].to_degrees());
        }
        if q[6] != 1.0 || q[7] != 1.0 || q[8] != 1.0 {
            p.scale([q[6], q[7], q[8]]);
        }
    }
    Some(part.visible)
}

/// The whole-body turn the engine gives a screen's entity (`gui_entity.rs:59-71`): body yaw, head
/// yaw, head pitch (degrees, as the mob keeps them), and the pitch the whole entity tilts by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub body: f32,
    pub head: f32,
    pub head_pitch: f32,
    /// `cameraOrientation`: the whole entity's tilt about X, degrees.
    pub tilt: f32,
}

/// [`Turn`] for `look` around the picture-in-picture box's `centre` (GUI pixels).
pub fn turn(look: mod_api::GuiEntityLook, centre: [f32; 2]) -> Turn {
    match look {
        mod_api::GuiEntityLook::At([x, y]) => {
            let x_angle = ((centre[0] - x) / 40.0).atan();
            let y_angle = ((centre[1] - y) / 40.0).atan();
            let body = 180.0 + x_angle * 20.0;
            Turn {
                body,
                head: body + x_angle * 20.0,
                head_pitch: -y_angle * 20.0,
                tilt: y_angle * 20.0,
            }
        }
        mod_api::GuiEntityLook::Turned { yaw, pitch } => Turn {
            body: 180.0 + yaw,
            head: 180.0 + yaw,
            head_pitch: pitch,
            tilt: 0.0,
        },
        // A look a later API adds is drawn facing the viewer until the game knows it.
        _ => Turn { body: 180.0, head: 180.0, head_pitch: 0.0, tilt: 0.0 },
    }
}

// ---------------------------------------------------------------------------------------------
// The capture
// ---------------------------------------------------------------------------------------------

/// One cosmetic face in the layer frame, with the texels of the whole uploaded image.
#[derive(Clone)]
pub struct CapturedQuad {
    pub pos: [[f32; 3]; 4],
    /// Per-corner UVs of the whole image: `v` already mapped into its animation frame
    /// (`(frame + v * v_scale) / frames`, as `render.rs` `draw_quads` maps it).
    pub uv: [[f32; 2]; 4],
    /// The decoded, uploaded image (frames stacked top to bottom).
    pub tex: Arc<Decoded>,
    /// Drawn with blending rather than an alpha test (capes, elytras).
    pub translucent: bool,
}

/// One screen redraw of a player's cosmetics, as the menus' overlay draws it.
#[derive(Clone, Default)]
pub struct Capture {
    pub seq: u64,
    /// `Mob::height()` (blocks): what the engine's GUI matrix lifts the model by.
    pub height: f32,
    /// The layer frame's body yaw, degrees (the engine's `body_rot` for this copy).
    pub body_yaw: f32,
    pub quads: Vec<CapturedQuad>,
    /// Depth-only faces of the vanilla player's body parts, layer frame.
    pub occluders: Vec<[[f32; 3]; 4]>,
    /// A cosmetic cloak replaces the stock cape.
    pub has_cloak: bool,
    /// Cosmetic elytra wings are worn (they replace the stock wings).
    pub has_elytra: bool,
}

static PENDING: OnceLock<Mutex<Option<Arc<Capture>>>> = OnceLock::new();
static SEQ: AtomicU64 = AtomicU64::new(0);
static DRAWN: AtomicU64 = AtomicU64::new(0);

fn pending() -> &'static Mutex<Option<Arc<Capture>>> {
    PENDING.get_or_init(Default::default)
}

/// Hand this frame's capture to the overlay, replacing the previous one.
pub fn publish(capture: Capture) {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let mut capture = capture;
    capture.seq = seq;
    if let Ok(mut slot) = pending().lock() {
        *slot = Some(Arc::new(capture));
    }
}

/// The capture published since the overlay last drew one.
pub fn peek() -> Option<Arc<Capture>> {
    let slot = pending().lock().ok()?;
    let capture = slot.as_ref()?;
    (capture.seq > DRAWN.load(Ordering::Relaxed)).then(|| capture.clone())
}

/// Mark `seq` as drawn, so the same capture is not drawn twice.
pub fn mark_drawn(seq: u64) {
    DRAWN.fetch_max(seq, Ordering::Relaxed);
}

// ---------------------------------------------------------------------------------------------
// Body occluders
// ---------------------------------------------------------------------------------------------

/// Vanilla `HumanoidModel.createMesh` cuboids (texels, part-local) for the parts a cosmetic can
/// hide behind: head, body, both arms (the 3-wide cubes of a slim model) and both legs.
/// `PlayerModel.createMesh` keeps every other humanoid cube as it is.
fn part_boxes(slim: bool) -> [(&'static str, [f32; 3], [f32; 3]); 6] {
    [
        ("head", [-4.0, -8.0, -4.0], [4.0, 0.0, 4.0]),
        ("body", [-4.0, 0.0, -2.0], [4.0, 12.0, 2.0]),
        (
            "right_arm",
            if slim { [-2.0, -2.0, -2.0] } else { [-3.0, -2.0, -2.0] },
            [1.0, 10.0, 2.0],
        ),
        (
            "left_arm",
            [-1.0, -2.0, -2.0],
            [if slim { 2.0 } else { 3.0 }, 10.0, 2.0],
        ),
        ("right_leg", [-2.0, 0.0, -2.0], [2.0, 12.0, 2.0]),
        ("left_leg", [-2.0, 0.0, -2.0], [2.0, 12.0, 2.0]),
    ]
}

/// The six faces of the box `min..max`, corners counterclockwise seen from outside, split into
/// quads (vanilla `ModelPart.Cube` polygon order).
pub fn box_faces(min: [f32; 3], max: [f32; 3]) -> [[[f32; 3]; 4]; 6] {
    let (x0, y0, z0) = (min[0], min[1], min[2]);
    let (x1, y1, z1) = (max[0], max[1], max[2]);
    [
        // -z
        [[x0, y0, z0], [x0, y1, z0], [x1, y1, z0], [x1, y0, z0]],
        // +z
        [[x1, y0, z1], [x1, y1, z1], [x0, y1, z1], [x0, y0, z1]],
        // -y
        [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
        // +y
        [[x0, y1, z0], [x0, y1, z1], [x1, y1, z1], [x1, y1, z0]],
        // -x
        [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
        // +x
        [[x1, y0, z0], [x1, y1, z0], [x1, y1, z1], [x1, y0, z1]],
    ]
}

/// Depth-only faces of the player's body, in the layer frame, posed by `body`'s part chain under
/// `root` (the model-root matrix). Nothing when the chain is missing (a mod's renderer replaced
/// the model).
///
/// [`part_boxes`] are vanilla `createMesh` texels and the part chain is in blocks, so each corner
/// is divided by 16 before the pose (vanilla's cube vertices are `/16` too). Without that the
/// occluders come out sixteen times too large and, being nearer, hide every cosmetic fragment.
pub fn occluders(body: &dyn FrameModel, slim: bool, root: &Mat4) -> Vec<[[f32; 3]; 4]> {
    let mut out = Vec::with_capacity(36);
    for (name, min, max) in part_boxes(slim) {
        let mut x = Xform::new();
        if enter_part(&mut x, body, name) != Some(true) {
            continue;
        }
        let m = mat_mul(root, &x.m);
        for face in box_faces(min, max) {
            out.push(face.map(|p| transform_point(&m, &[p[0] / 16.0, p[1] / 16.0, p[2] / 16.0])));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::PI;

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-5)
    }

    #[test]
    fn a_quarter_turn_about_z_sends_x_to_y() {
        let mut x = Xform::new();
        x.rotate_about([0.0, 0.0, 1.0], 90.0);
        assert!(close(x.point([1.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
        // Counterclockwise seen from +Z, as `Axis.rotationDegrees`: y turns to -x.
        assert!(close(x.point([0.0, 1.0, 0.0]), [-1.0, 0.0, 0.0]));
    }

    #[test]
    fn calls_post_multiply_as_the_draw_stack_does() {
        // translate then scale is `T * S`: the translation is not scaled.
        let mut x = Xform::new();
        x.translate([0.0, 1.0, 0.0]);
        x.scale([2.0, 2.0, 2.0]);
        assert!(close(x.point([0.0, 0.0, 0.0]), [0.0, 1.0, 0.0]));
        assert!(close(x.point([1.0, 0.0, 0.0]), [2.0, 1.0, 0.0]));
        // scale then translate moves the scaled point.
        let mut y = Xform::new();
        y.scale([2.0, 2.0, 2.0]);
        y.translate([0.0, 1.0, 0.0]);
        assert!(close(y.point([0.0, 0.0, 0.0]), [0.0, 2.0, 0.0]));
    }

    #[test]
    fn the_three_axis_conventions_match_vanillas_rotation_degrees() {
        // Right-handed turns about the positive axis, as `Axis.rotationDegrees` gives them:
        // about +X, y turns to +z; about +Y, z turns to +x; about +Z, x turns to +y.
        let mut x = Xform::new();
        x.rotate_about([1.0, 0.0, 0.0], 90.0);
        assert!(close(x.point([0.0, 1.0, 0.0]), [0.0, 0.0, 1.0]));
        assert!(close(x.point([0.0, 0.0, 1.0]), [0.0, -1.0, 0.0]));
        let mut y = Xform::new();
        y.rotate_about([0.0, 1.0, 0.0], 90.0);
        assert!(close(y.point([0.0, 0.0, 1.0]), [1.0, 0.0, 0.0]));
        assert!(close(y.point([1.0, 0.0, 0.0]), [0.0, 0.0, -1.0]));
        // A zero axis turns about +Y, as `normalize_or(Vec3::Y)` does.
        let mut zero = Xform::new();
        zero.rotate_about([0.0, 0.0, 0.0], 90.0);
        assert!(close(zero.point([0.0, 0.0, 1.0]), [1.0, 0.0, 0.0]));
        // A small angle is a small turn, not a scale.
        let mut small = Xform::new();
        small.rotate_about([0.0, 1.0, 0.0], 30.0);
        assert!(close(small.point([0.0, 0.0, 1.0]), [0.5, 0.0, 3.0f32.sqrt() / 2.0]));
    }

    /// The draw stack the engine lends a layer, recorded as a matrix: the same calls through it
    /// and through [`Xform`] must compose to the same frame.
    struct Recording {
        m: Mat4,
        stack: Vec<Mat4>,
    }

    impl mod_api::BlockEntityDrawContext for Recording {
        fn push(&mut self) {
            self.stack.push(self.m);
        }
        fn pop(&mut self) {
            self.m = self.stack.pop().unwrap_or(IDENTITY);
        }
        fn translate(&mut self, by: [f32; 3]) {
            self.m = mat_mul(&self.m, &translation(by[0], by[1], by[2]));
        }
        fn rotate_about(&mut self, axis: [f32; 3], degrees: f32, pivot: [f32; 3]) {
            assert_eq!(pivot, [0.0; 3]);
            self.m = mat_mul(&self.m, &rotation(axis, degrees.to_radians()));
        }
        fn scale(&mut self, by: [f32; 3]) {
            self.m = mat_mul(&self.m, &scaling(by[0], by[1], by[2]));
        }
    }

    #[test]
    fn the_capture_frame_is_the_draw_stacks_frame() {
        use mod_api::BlockEntityDrawContext as Draw;
        for tilt in [
            RootTilt::None,
            RootTilt::FallFlying { x_rot: 12.5, scale: 0.4, bank: 37.0 },
            RootTilt::SpinAttack { x_rot: -3.0, age: 7.5 },
            RootTilt::Swimming { x_rot: 4.0, in_water: true, amount: 0.6, visually: true },
        ] {
            let mut stack = Recording { m: IDENTITY, stack: Vec::new() };
            {
                // Through the trait object the engine lends a layer, before any push: the frame
                // a capture is built in.
                let draw: &mut dyn Draw = &mut stack;
                enter_model_root(draw, tilt);
                Draw::translate(draw, [0.0, 1.5, -0.25]);
                Draw::rotate_about(draw, [0.0, 0.0, 1.0], 17.0, [0.0; 3]);
                Draw::scale(draw, [1.0, 1.0, 1.0]);
            }
            let frame = stack.m;

            let mut x = Xform::new();
            enter_model_root(&mut x, tilt);
            x.translate([0.0, 1.5, -0.25]);
            x.rotate_about([0.0, 0.0, 1.0], 17.0);
            x.scale([1.0, 1.0, 1.0]);
            // Compared where it matters: on the points a model occupies.
            for p in [[0.0, 0.0, 0.0], [1.0, -2.0, 0.5], [-0.75, 1.5, -1.0]] {
                assert!(close(transform_point(&frame, &p), x.point(p)), "{tilt:?} at {p:?}");
            }
        }
    }

    #[test]
    fn model_root_flips_and_lifts_the_layer_frame() {
        // The calls post-multiply: `scale` then `translate` is `S * T`, so the lift runs first
        // and the flip's scale then multiplies it (`native_block_entity_draw.rs` `apply`).
        let mut x = Xform::new();
        enter_model_root(&mut x, RootTilt::None);
        // The feet of the vanilla model (y = 24 texels = 1.5 blocks in, y down) land on the
        // frame's origin.
        let feet = x.point([0.0, 1.5, 0.0]);
        assert!(close(feet, [0.0, 0.000_937_5, 0.0]), "{feet:?}");
        // The flip mirrors y and z, and does not mirror x.
        assert!(close(x.point([1.0, 0.0, 1.0]), [0.9375, 1.407_187_5, -0.9375]));
    }

    #[test]
    fn swimming_tilt_flips_the_vanilla_sign() {
        let mut x = Xform::new();
        enter_model_root(&mut x, RootTilt::Swimming { x_rot: 0.0, in_water: false, amount: 1.0, visually: true });
        // vanilla `rotate_x(-90°)` in this frame is a +90° turn about X, then the forward drop.
        // The lift is applied before the flip's scale, so the feet land above and in front.
        let p = x.point([0.0, 0.0, 0.0]);
        assert!(close(p, [0.0, 0.3, 0.407_187_5]), "{p:?}");
    }

    #[test]
    fn a_swim_tilt_eases_in_with_the_amount_and_drops_only_while_visually_swimming() {
        // The engine applies `Rx(amount * target)` and the `(0, -1, 0.3)` drop only while
        // `isVisuallySwimming`; a layer that used the full lie-down at the first frame (or kept
        // the drop after leaving the pose) detaches the cosmetics from the body.
        let probe = [1.0, 2.0, 0.0];
        let point = |amount: f32, visually: bool| {
            let mut x = Xform::new();
            enter_model_root(&mut x, RootTilt::Swimming { x_rot: 0.0, in_water: false, amount, visually });
            x.point(probe)
        };
        let mut none = Xform::new();
        enter_model_root(&mut none, RootTilt::None);
        let upright = none.point(probe);
        // amount 0 is the upright frame.
        assert!(close(point(0.0, false), upright), "{:?} vs {upright:?}", point(0.0, false));
        // Half way in the body is half tipped: neither frame.
        let half = point(0.5, true);
        let full = point(1.0, true);
        assert!(!close(half, upright) && !close(half, full), "{half:?} {upright:?} {full:?}");
        // The drop is `isVisuallySwimming`'s: the same tilt without it is a different frame.
        let tilt_only = point(1.0, false);
        assert!(!close(tilt_only, full), "{tilt_only:?} vs {full:?}");
    }

    #[test]
    fn a_glide_tilt_scales_with_the_ramp_and_banks_after_it() {
        // `scale` is vanilla's `fallFlyingScale`: at 0 the body is still upright (the frame of
        // `RootTilt::None`), at 1 it is the full lie-down. The bank then rolls that frame about
        // the model's own vertical axis, as the engine's `Ry` after `Rx`.
        let point = |scale: f32, bank: f32| {
            let mut x = Xform::new();
            enter_model_root(&mut x, RootTilt::FallFlying { x_rot: 10.0, scale, bank });
            x.point([2.0, 3.0, -1.0])
        };
        let mut none = Xform::new();
        enter_model_root(&mut none, RootTilt::None);
        let upright = none.point([2.0, 3.0, -1.0]);
        assert!(close(point(0.0, 0.0), upright), "{:?}", point(0.0, 0.0));
        let full = point(1.0, 0.0);
        assert!(!close(full, upright));
        // Half the ramp is between the two.
        let half = point(0.5, 0.0);
        assert!((half[2] - (upright[2] + full[2]) / 2.0).abs() < 0.2, "{half:?} {upright:?} {full:?}");
        // A 37 degree bank moves the frame, and a full turn comes back.
        let banked = point(1.0, 37.0);
        assert!((0..3).any(|i| (banked[i] - full[i]).abs() > 1e-3), "{banked:?} vs {full:?}");
        let full_turn = point(1.0, 360.0);
        assert!((0..3).all(|i| (full_turn[i] - full[i]).abs() < 1e-3), "{full_turn:?} vs {full:?}");
    }

    #[test]
    fn occluders_are_in_blocks_not_texels() {
        /// A body with only a head, at the origin: enough to check the depth boxes' scale.
        struct HeadOnly {
            pose: [f32; 9],
        }
        impl FrameModel for HeadOnly {
            fn root(&self) -> mod_api::FrameModelPart<'_> {
                self.part_at(0).expect("head")
            }
            fn part(&self, name: &str) -> Option<mod_api::FrameModelPart<'_>> {
                (name == "head").then(|| self.part_at(0).expect("head"))
            }
            fn part_at(&self, index: usize) -> Option<mod_api::FrameModelPart<'_>> {
                (index == 0).then(|| {
                    mod_api::__private::frame_model_part(0, "head", None, None, None, &self.pose, true)
                })
            }
        }
        let body = HeadOnly { pose: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0] };
        let faces = occluders(&body, false, &IDENTITY);
        // Vanilla's head cube is 8x8x8 texels: half a block each way, not eight blocks.
        assert_eq!(faces.len(), 6);
        for face in &faces {
            for p in face {
                for c in p {
                    assert!(c.abs() <= 0.5 + 1e-4, "corner {p:?} outside the half-block head");
                }
            }
        }
        let ys: Vec<f32> = faces.iter().flatten().map(|p| p[1]).collect();
        let lo = ys.iter().copied().fold(f32::INFINITY, f32::min);
        let hi = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!((hi - lo - 0.5).abs() < 1e-4, "head height {lo}..{hi}");
    }

    #[test]
    fn a_box_has_six_outward_faces() {
        let faces = box_faces([-1.0, -1.0, -1.0], [1.0, 1.0, 1.0]);
        assert_eq!(faces.len(), 6);
        for f in faces {
            // Outward: the normal of the quad points away from the centre.
            let n = [
                (f[1][1] - f[0][1]) * (f[2][2] - f[0][2]) - (f[1][2] - f[0][2]) * (f[2][1] - f[0][1]),
                (f[1][2] - f[0][2]) * (f[2][0] - f[0][0]) - (f[1][0] - f[0][0]) * (f[2][2] - f[0][2]),
                (f[1][0] - f[0][0]) * (f[2][1] - f[0][1]) - (f[1][1] - f[0][1]) * (f[2][0] - f[0][0]),
            ];
            let centre = [
                f.iter().map(|p| p[0]).sum::<f32>() / 4.0,
                f.iter().map(|p| p[1]).sum::<f32>() / 4.0,
                f.iter().map(|p| p[2]).sum::<f32>() / 4.0,
            ];
            let dot = n[0] * centre[0] + n[1] * centre[1] + n[2] * centre[2];
            assert!(dot > 0.0, "face {f:?} points inward");
        }
    }

    #[test]
    fn a_turn_is_vanillas_atan_of_the_centre_offset() {
        // The engine's `turn` (`gui_entity.rs:59-71`): (centre - cursor) / 40, atan, 20° a radian.
        let centre = [100.0, 100.0];
        let t = turn(mod_api::GuiEntityLook::At([140.0, 100.0]), centre);
        let x_angle = (-40.0f32 / 40.0).atan();
        assert!((t.body - (180.0 + x_angle * 20.0)).abs() < 1e-4);
        assert!((t.head - (t.body + x_angle * 20.0)).abs() < 1e-4);
        assert!(t.head_pitch.abs() < 1e-6 && t.tilt.abs() < 1e-6);
        // Below the centre: the body tilts the copy back, and the head pitches up to follow.
        let t = turn(mod_api::GuiEntityLook::At([100.0, 140.0]), centre);
        assert!(t.tilt < 0.0 && t.head_pitch > 0.0);
        assert!((t.tilt + t.head_pitch).abs() < 1e-6);
        // A turned look: the body yaw from facing the viewer, no tilt.
        let t = turn(mod_api::GuiEntityLook::Turned { yaw: 220.0, pitch: 10.0 }, centre);
        assert!((t.body - 400.0).abs() < 1e-6 && t.tilt.abs() < 1e-6);
        assert!((t.head_pitch - 10.0).abs() < 1e-6);
        assert!(((PI).sin()).abs() < 1e-6);
    }
}
