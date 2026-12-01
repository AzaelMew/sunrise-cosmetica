//! Cosmetica block-model baking and the accessory transform stack.
//!
//! Ported from the Java core (all paths relative to
//! `cosmetica-ref/cosmetica-core/common/src/main/java/cc/cosmetica/core/`):
//!
//! * `render/model/BlockModel.java` — JSON grammar (`:172-330`), per-face raw uv accessors
//!   (`:154-161`).
//! * `render/model/FaceInfo.java` — per-direction corner order (`:24-60`).
//! * `impl/CosmeticaModelBakery.java` — quad baking (`:63-168`), element rotation
//!   (`:365-418`), bounding box (`:272-363`).
//! * `render/HumanoidAccessoriesLayer.java` — attachment → model part and slim-arm shift
//!   (`:94-141`).
//! * `api/Accessory.java` — offset conversion (`:226-254`).
//! * `api/CosmeticaModel.java` — transform stack (`:188-218`).
//! * `impl/NametagRenderer.java` — hat nametag shift (`:127-163`).
//!
//! Conventions (see `sunrise-cosmetica/ARCHITECTURE.md`):
//!
//! * [`Quad::pos`] is in block-model **texels** (0..16 space, exactly as the JSON), the frame
//!   `bake` outputs. [`accessory_matrix`] takes those texels and maps them into the attached
//!   body part's local frame in **blocks**.
//! * [`Quad::uv`] is in **unit** coordinates of one animation frame: the model uv space divided
//!   by 16 (never by `texture_size` — the Java bakery forwards the raw numbers,
//!   `impl/CosmeticaModelBakery.java:125-151`), with the face rotation applied per corner.
//! * Corners wind counter-clockwise seen from outside (vanilla `ModelPart.Cube` order), in the
//!   same right-handed y-up space the JSON is authored in.

use std::collections::HashMap;

use serde::Deserialize;

/// One quad: 4 corners in TEXELS in the frame stated by the producing function, and per-corner
/// UVs in unit coordinates of ONE animation frame (0..1 across the frame's width, 0..1 down the
/// frame's height). The renderer maps v to the frame: `v' = (frame + v) / frames`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    pub pos: [[f32; 3]; 4],
    pub uv: [[f32; 2]; 4],
}

/// Column-major 4x4 affine matrix (`m[col][row]`) as in glam/JOML.
pub type Mat4 = [[f32; 4]; 4];

/// The identity matrix.
pub const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// `a * b` for column-major matrices: the result applies `b` first, then `a`.
pub fn mat_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for (col, out_col) in out.iter_mut().enumerate() {
        for (row, cell) in out_col.iter_mut().enumerate() {
            let mut sum = 0.0f32;
            for k in 0..4 {
                sum += a[k][row] * b[col][k];
            }
            *cell = sum;
        }
    }
    out
}

/// Transform a point by an affine 4x4 matrix (w is assumed to be 1).
pub fn transform_point(m: &Mat4, p: &[f32; 3]) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for (row, out_axis) in out.iter_mut().enumerate() {
        *out_axis = m[0][row] * p[0] + m[1][row] * p[1] + m[2][row] * p[2] + m[3][row];
    }
    out
}

/// Determinant of the linear (upper-left 3x3) part; negative means the transform mirrors.
fn det3(m: &Mat4) -> f32 {
    let a = m[0][0];
    let b = m[1][0];
    let c = m[2][0];
    let d = m[0][1];
    let e = m[1][1];
    let f = m[2][1];
    let g = m[0][2];
    let h = m[1][2];
    let i = m[2][2];
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

/// Apply `m` to every corner of `model`, keeping uv attached to its corner.
///
/// When the matrix has a negative determinant (mirroring) the corner order is reversed, so the
/// result still winds counter-clockwise seen from outside — a mirror flips the handedness of the
/// baked winding (`api/CosmeticaModel.java:196` mirrors via `scale(-1, 1, 1)`).
pub fn transform_quads(model: &BakedModel, m: &Mat4) -> Vec<Quad> {
    let mirrored = det3(m) < 0.0;
    model
        .quads
        .iter()
        .map(|q| {
            let mut out = Quad {
                pos: [[0.0; 3]; 4],
                uv: q.uv,
            };
            for i in 0..4 {
                let src = if mirrored { 3 - i } else { i };
                out.pos[i] = transform_point(m, &q.pos[src]);
                out.uv[i] = q.uv[src];
            }
            out
        })
        .collect()
}

// =========================== //
//   Baked model & baking      //
// =========================== //

/// A baked model: quads in texels plus the texel-space bounds from the Java bakery
/// (`impl/CosmeticaModelBakery.java:272-345`, used by the hat nametag shift, §7.4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BakedModel {
    pub quads: Vec<Quad>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// Upper bound on emitted quads. The Java bakery preallocates `elements * 6` and never rejects
/// (`impl/CosmeticaModelBakery.java:74`); 4096 quads (682 elements) is far above any real cosmetic
/// — the largest fixture here is 90 — and keeps a hostile model from eating memory.
pub const MAX_QUADS: usize = 4096;

/// Element `from` (0) or `to` (1) selector per axis, in the order the corner lists are written in
/// `render/model/FaceInfo.java:24-60`.
type CornerSel = [u8; 3];

const MIN: u8 = 0;
const MAX: u8 = 1;

/// Corner order per direction, straight from `render/model/FaceInfo.java:24-60`
/// (`MIN`/`MAX` select `from`/`to` on x, y, z). Each quad winds counter-clockwise from outside.
const NORTH: [CornerSel; 4] = [
    [MAX, MAX, MIN],
    [MAX, MIN, MIN],
    [MIN, MIN, MIN],
    [MIN, MAX, MIN],
];
const EAST: [CornerSel; 4] = [
    [MAX, MAX, MAX],
    [MAX, MIN, MAX],
    [MAX, MIN, MIN],
    [MAX, MAX, MIN],
];
const SOUTH: [CornerSel; 4] = [
    [MIN, MAX, MAX],
    [MIN, MIN, MAX],
    [MAX, MIN, MAX],
    [MAX, MAX, MAX],
];
const WEST: [CornerSel; 4] = [
    [MIN, MAX, MIN],
    [MIN, MIN, MIN],
    [MIN, MIN, MAX],
    [MIN, MAX, MAX],
];
const UP: [CornerSel; 4] = [
    [MIN, MAX, MIN],
    [MIN, MAX, MAX],
    [MAX, MAX, MAX],
    [MAX, MAX, MIN],
];
const DOWN: [CornerSel; 4] = [
    [MIN, MIN, MAX],
    [MIN, MIN, MIN],
    [MAX, MIN, MIN],
    [MAX, MIN, MAX],
];

/// Emit order of `impl/CosmeticaModelBakery.java:96-101`: north, east, south, west, up, down.
const FACE_ORDER: [(&str, [CornerSel; 4]); 6] = [
    ("north", NORTH),
    ("east", EAST),
    ("south", SOUTH),
    ("west", WEST),
    ("up", UP),
    ("down", DOWN),
];

#[derive(Deserialize)]
struct RawModel {
    #[serde(default)]
    elements: Vec<RawElement>,
    // Every other top-level key (`credit`, `texture_size`, `textures`, `groups`, `display` and the
    // `usesUVRotations` flag) is unused by the bakery: `render/model/BlockModel.java:172-214` only
    // stores texture_size and resolves per-face texture ids, and
    // `impl/CosmeticaModelBakery.java:63-168` bakes every quad against the one model sprite. The Java
    // parser requires `texture_size` (`:179-185`) but it never reaches the maths, so a missing one is
    // tolerated here rather than failing the whole cosmetic.
}

#[derive(Deserialize)]
struct RawElement {
    from: [f32; 3],
    to: [f32; 3],
    #[serde(default)]
    rotation: Option<RawRotation>,
    faces: HashMap<String, RawFace>,
}

#[derive(Deserialize)]
struct RawRotation {
    origin: [f32; 3],
    #[serde(default)]
    axis: Option<String>,
    #[serde(default)]
    angle: Option<f32>,
    #[serde(default)]
    x: Option<f32>,
    #[serde(default)]
    y: Option<f32>,
    #[serde(default)]
    z: Option<f32>,
    // `rescale` is part of vanilla's rotation object but `render/model/BlockModel.java:256-297`
    // never reads it: the Cosmetica bakery rotates corners without rescaling the element. Accepted
    // and ignored.
}

#[derive(Deserialize)]
struct RawFace {
    #[serde(default)]
    uv: Option<[f32; 4]>,
    #[serde(default)]
    rotation: Option<i32>,
    // `texture` and `cullface`: the Java bakery keeps culling off for every face
    // (`impl/CosmeticaModelBakery.java:360` notes all faces are emitted), so `cullface` has no
    // effect; the texture is a model-level single sprite, so per-face ids are unused.
}

/// Element rotation resolved to the Java form: degrees per axis (Y already negated) and the origin.
type ElementRotation = ([f32; 3], [f32; 3]);

impl RawElement {
    /// The 8 element corners in texels (`impl/CosmeticaModelBakery.java:347-363`).
    fn corners8(&self) -> [[f32; 3]; 8] {
        let [x0, y0, z0] = self.from;
        let [x1, y1, z1] = self.to;
        [
            [x0, y0, z0],
            [x1, y0, z0],
            [x0, y1, z0],
            [x0, y0, z1],
            [x0, y1, z1],
            [x1, y0, z1],
            [x1, y1, z0],
            [x1, y1, z1],
        ]
    }

    /// Degrees per axis with the Java's Y sign flip applied (`impl/CosmeticaModelBakery.java:365-376`:
    /// X by `+x`, Y by `-y`, Z by `+z`), plus the origin.
    ///
    /// `render/model/BlockModel.java:256-297`: an `angle`+`axis` object sets one axis (and requires
    /// `axis`), otherwise `x`/`y`/`z` are read directly. No rotation object → the Java's
    /// `NO_ROTATION` constant, i.e. all-zero angles.
    fn angles(&self) -> Result<Option<ElementRotation>, String> {
        let Some(r) = self.rotation.as_ref() else {
            return Ok(None);
        };

        let [x, y, z] = if let Some(angle) = r.angle {
            let axis = r
                .axis
                .as_deref()
                .ok_or("must specify axis in axis-angle-origin rotation format")?;
            match axis {
                "x" | "X" => [angle, 0.0, 0.0],
                "y" | "Y" => [0.0, angle, 0.0],
                "z" | "Z" => [0.0, 0.0, angle],
                other => return Err(format!("unknown rotation axis '{other}'")),
            }
        } else {
            [r.x.unwrap_or(0.0), r.y.unwrap_or(0.0), r.z.unwrap_or(0.0)]
        };

        Ok(Some(([x, -y, z], r.origin)))
    }
}

fn select(sel: u8, from: f32, to: f32) -> f32 {
    if sel == MIN { from } else { to }
}

/// `impl/CosmeticaModelBakery.java:410-418` — 2-D rotation of `(pt0, pt1)` about `(o0, o1)`.
fn rotate_point(pt0: f32, pt1: f32, o0: f32, o1: f32, deg: f32) -> [f32; 2] {
    let angle = f64::from(deg).to_radians() as f32; // Java: (float) Math.toRadians(angle)
    let sin = f64::from(angle).sin() as f32;
    let cos = f64::from(angle).cos() as f32;
    let (d0, d1) = (pt0 - o0, pt1 - o1);
    [d0 * cos - d1 * sin + o0, d0 * sin + d1 * cos + o1]
}

/// `impl/CosmeticaModelBakery.java:365-408` — rotate a texel position by the element rotation.
fn rotate_corner(corner: [f32; 3], angles: [f32; 3], origin: [f32; 3]) -> [f32; 3] {
    let mut c = corner;
    if angles[0] != 0.0 {
        let o = rotate_point(c[1], c[2], origin[1], origin[2], angles[0]);
        c = [c[0], o[0], o[1]];
    }
    if angles[1] != 0.0 {
        let o = rotate_point(c[0], c[2], origin[0], origin[2], angles[1]);
        c = [o[0], c[1], o[1]];
    }
    if angles[2] != 0.0 {
        let o = rotate_point(c[0], c[1], origin[0], origin[1], angles[2]);
        c = [o[0], o[1], c[2]];
    }
    c
}

/// Unrotated corner uv index → uv, exactly `render/model/BlockModel.java:154-161`:
/// `getU` is `u0` for corners 0/1 and `u1` for 2/3, `getV` is `v1` for corners 1/2 and `v0` for 0/3.
fn base_uv(uv: [f32; 4], index: usize) -> [f32; 2] {
    match index % 4 {
        0 => [uv[0], uv[1]],
        1 => [uv[0], uv[3]],
        2 => [uv[2], uv[3]],
        _ => [uv[2], uv[1]],
    }
}

/// Vanilla 26.3 default face uv (used when a face omits `uv`), in the model's 0..16 uv space.
/// Derived so that the texture reads upright from outside on each face with the corner order of
/// [`FACE_ORDER`]; this is the classic `BlockElement` default uv table, unchanged for years.
fn default_uv(face: &str, from: [f32; 3], to: [f32; 3]) -> [f32; 4] {
    let (x0, y0, z0) = (from[0], from[1], from[2]);
    let (x1, y1, z1) = (to[0], to[1], to[2]);
    match face {
        "north" => [16.0 - x1, 16.0 - y1, 16.0 - x0, 16.0 - y0],
        "south" => [x0, 16.0 - y1, x1, 16.0 - y0],
        "west" => [z0, 16.0 - y1, z1, 16.0 - y0],
        "east" => [16.0 - z1, 16.0 - y1, 16.0 - z0, 16.0 - y0],
        "up" => [x0, z0, x1, z1],
        "down" => [x0, 16.0 - z1, x1, 16.0 - z0],
        // Unreachable: FACE_ORDER only contains the six names above.
        _ => [0.0, 0.0, 16.0, 16.0],
    }
}

/// Bake a Cosmetica block-model JSON into quads and texel bounds.
///
/// Faithful to `impl/CosmeticaModelBakery.java`:
/// * each element emits six quads in [`FACE_ORDER`] order, culling ignored;
/// * corners are rotated by the element rotation in texel space, then divided by 16 — this port
///   keeps texels, so the division is the caller's ([`accessory_matrix`] applies `1/16`);
/// * uv is kept in the raw 0..16 space and only divided by 16 here, and the face `rotation`
///   index-rotates the corner uvs.
///
/// `uses_uv_rotations` is accepted for signature parity with the API model flag, but it changes
/// nothing: `render/model/BlockModel.java:172-214` never reads the JSON
/// `usesUVRotations` field, `impl/CosmeticaModelBakery.java:126-151` applies the face rotation
/// unconditionally, and `cosmetica-core` only ever stores the flag on `ModelImpl`
/// (`CosmeticaDotJava/.../ModelImpl.java:109`).
///
/// # Errors
/// Malformed JSON/geometry, a missing face, an axis-angle rotation without `axis`, or a model that
/// would emit more than [`MAX_QUADS`] quads. Never panics.
pub fn bake(json: &str, uses_uv_rotations: bool) -> Result<BakedModel, String> {
    let _ = uses_uv_rotations;
    let raw: RawModel =
        serde_json::from_str(json).map_err(|e| format!("invalid model json: {e}"))?;

    let mut quads: Vec<Quad> = Vec::with_capacity(raw.elements.len().saturating_mul(6));
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut any_corner = false;

    for (element_index, element) in raw.elements.iter().enumerate() {
        let (angles, origin) = element.angles()?.unwrap_or(([0.0; 3], [0.0; 3]));
        let rot = |c: [f32; 3]| {
            if angles == [0.0; 3] {
                c
            } else {
                rotate_corner(c, angles, origin)
            }
        };

        // Bounds: union of the element's 8 rotated corners (`:272-345`). The Java skips rotation
        // entirely when x/y/z are all zero, which `rot` reproduces exactly (cos 0 = 1, sin 0 = 0).
        for corner in element.corners8() {
            let c = rot(corner);
            for axis in 0..3 {
                min[axis] = min[axis].min(c[axis]);
                max[axis] = max[axis].max(c[axis]);
            }
            any_corner = true;
        }

        for (face_name, vertex_order) in FACE_ORDER {
            let face = element.faces.get(face_name).ok_or_else(|| {
                // The Java NPEs on a missing face (`BlockModel.java:240-249`).
                format!("element {element_index}: missing face '{face_name}'")
            })?;

            let uv = face
                .uv
                .unwrap_or_else(|| default_uv(face_name, element.from, element.to));
            // `impl/CosmeticaModelBakery.java:132`: quadrants[face.rotation/90 & 3], where the
            // array is [R0, R90, R180, R270]. Integer division truncates toward zero and the mask
            // wraps negatives in two's complement, exactly as in Java.
            let quadrant = ((face.rotation.unwrap_or(0) / 90) & 3) as usize;

            if quads.len() >= MAX_QUADS {
                return Err(format!(
                    "model has more than {MAX_QUADS} quads (rejected at element {element_index})"
                ));
            }

            let mut quad = Quad {
                pos: [[0.0; 3]; 4],
                uv: [[0.0; 2]; 4],
            };
            for (corner, sel) in vertex_order.iter().enumerate() {
                let base = [
                    select(sel[0], element.from[0], element.to[0]),
                    select(sel[1], element.from[1], element.to[1]),
                    select(sel[2], element.from[2], element.to[2]),
                ];
                quad.pos[corner] = rot(base);
                // Corner → uv pairing is the same index for both (`:134-151`), rotated by the
                // face quadrant: uv[i] = base_uv[(i + rotation/90) & 3].
                let corner_uv = base_uv(uv, (corner + quadrant) & 3);
                quad.uv[corner] = [corner_uv[0] / 16.0, corner_uv[1] / 16.0];
            }
            quads.push(quad);
        }
    }

    if !any_corner {
        // `impl/CosmeticaModelBakery.java:302-305`: zero-size bounds at the origin.
        min = [0.0; 3];
        max = [0.0; 3];
    }

    Ok(BakedModel { quads, min, max })
}

// ================================ //
//   Attachment → part / transform  //
// ================================ //

/// The API `attachment` values (`api/Accessory.java`, spec §6.1). The api worker defines an
/// identical enum; the integrator unifies them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attachment {
    Head,
    Body,
    LeftArm,
    RightArm,
    LeftLeg,
    RightLeg,
}

/// The vanilla 26.3 `HumanoidModel` part a cosmetic attaches to, as
/// `render/HumanoidAccessoriesLayer.java:94-141` selects it. Mirroring swaps arm and leg sides.
pub fn part_name(att: Attachment) -> &'static str {
    match att {
        Attachment::Head => "head",
        Attachment::Body => "body",
        Attachment::LeftArm => "left_arm",
        Attachment::RightArm => "right_arm",
        Attachment::LeftLeg => "left_leg",
        Attachment::RightLeg => "right_leg",
    }
}

/// `api/Accessory.java:226-254`: server offset (texels) → render offset in blocks. `dx`/`dy`
/// shift the accessory onto the right part of the body, `z` is never shifted.
fn attachment_transform(att: Attachment, x: f32, y: f32, z: f32) -> [f32; 3] {
    let (dx, dy) = match att {
        Attachment::Head => (0.0, 4.0),
        Attachment::RightArm => (1.0, -6.0),
        Attachment::LeftArm => (-1.0, -6.0),
        // `default:` branch: body and both legs.
        Attachment::Body | Attachment::LeftLeg | Attachment::RightLeg => (0.0, -8.0),
    };
    [(x + dx) / 16.0, (y + dy) / 16.0, z / 16.0]
}

fn translation(x: f32, y: f32, z: f32) -> Mat4 {
    let mut m = IDENTITY;
    m[3] = [x, y, z, 1.0];
    m
}

/// Matrix mapping [`BakedModel`] texel positions into the attached part's local frame in BLOCKS,
/// i.e. everything the Java applies to the `PoseStack` *after* `modelPart.translateAndRotate`
/// (`api/CosmeticaModel.java:188-218`), with the bakery's `div(16)`
/// (`impl/CosmeticaModelBakery.java:116-123`) folded in:
///
/// ```text
/// scale(1/16)                  bakery: corner.div(16)
/// scale(1, -1, -1)             :195
/// if mirrored scale(-1, 1, 1)  :196
/// rotate(pi, +Y)               :198-201
/// translate(offset + slim)     :202 (+ HumanoidAccessoriesLayer.java:143-149)
/// translate(-0.5, -0.25, -0.5) :203
/// ```
///
/// `offset` is the raw server offset in texels (`OutfitAccessory.offset`, 0 when absent),
/// converted by [`attachment_transform`]. `slim_arms` mirrors the `PlayerModel.isSlim()` branch
/// (`HumanoidAccessoriesLayer.java:106-124`): left arm `+0.5/16`, right arm `-0.5/16`, applied
/// regardless of mirroring.
pub fn accessory_matrix(
    att: Attachment,
    offset: [f32; 3],
    mirrored: bool,
    slim_arms: bool,
) -> Mat4 {
    let [ox, oy, oz] = attachment_transform(att, offset[0], offset[1], offset[2]);
    let slim = if slim_arms {
        match att {
            Attachment::LeftArm => 0.5 / 16.0,
            Attachment::RightArm => -0.5 / 16.0,
            _ => 0.0,
        }
    } else {
        0.0
    };

    // scale(1/16) — the bakery's div(16), so the input frame is texels.
    let s = 1.0 / 16.0;
    let mut baker_to_blocks = IDENTITY;
    baker_to_blocks[0][0] = s;
    baker_to_blocks[1][1] = s;
    baker_to_blocks[2][2] = s;

    // scale(1, -1, -1) then, if mirrored, scale(-1, 1, 1). (`:195-196`)
    let mut flip = IDENTITY;
    flip[1][1] = -1.0;
    flip[2][2] = -1.0;
    if mirrored {
        flip[0][0] = -1.0;
    }

    // rotate(pi about +Y): x -> -x, z -> -z (`:198-201`).
    let mut rot_y_pi = IDENTITY;
    rot_y_pi[0][0] = -1.0;
    rot_y_pi[2][2] = -1.0;

    mat_mul(
        &translation(-0.5, -0.25, -0.5),
        &mat_mul(
            &translation(ox + slim, oy, oz),
            &mat_mul(&rot_y_pi, &mat_mul(&flip, &baker_to_blocks)),
        ),
    )
}

// ==================== //
//   Hat nametag shift  //
// ==================== //

/// `impl/NametagRenderer.java:51`: the `-(|head.xRot| / 1.57 - 1)` value produced while gliding,
/// swimming or crouching, which is special-cased to a zero shift (`:152-156`).
const GLIDING_SWIMMING_CROUCHING: f32 = 0.49974638;

/// The hat's top in texels relative to the head pivot, for one head accessory:
/// `bbox.max.y + offset.y * 16 - 12` where `offset` is the *converted* offset
/// (`impl/NametagRenderer.java:142`). [`attachment_transform`] for `Head` adds `+4` to y before
/// dividing by 16, so in raw texels this is `bbox.max.y + offset.y + 4 - 12`.
pub fn hat_top_y(model: &BakedModel, offset: [f32; 3]) -> f32 {
    model.max[1] + offset[1] + 4.0 - 12.0
}

/// Nametag vertical shift (in blocks) contributed by worn hats, spec §7.4 /
/// `impl/NametagRenderer.java:127-163`.
///
/// `hats` is `(model, raw offset in texels)` for every `HEAD` accessory that survives the
/// visibility rules — the caller applies those (`impl/NametagRenderer.java:138-146` re-runs
/// `HumanoidAccessoriesLayer.canRenderAccessory` at `:161-253` plus the `HIDE_WITH_HELMET`/helmet
/// check at `:141`). `head_x_rot` is `model.head.xRot` in radians. Returns 0 for upside-down
/// avatars (`:134`) and when no hat reaches above the pivot.
pub fn hat_nametag_shift(
    hats: &[(&BakedModel, [f32; 3])],
    head_x_rot: f32,
    upside_down: bool,
) -> f32 {
    if upside_down {
        return 0.0;
    }

    let mut hat_top = 0.0f32;
    for (model, offset) in hats {
        hat_top = hat_top.max(hat_top_y(model, *offset));
    }

    // `torsoFixedHatTopY` is a dead 0 in the Java (`:136`, `:148`), so the max reduces to hat_top.
    if hat_top <= 0.0 {
        return 0.0;
    }

    let normalized = -(head_x_rot.abs() / 1.57 - 1.0);
    let multiplier = if normalized == GLIDING_SWIMMING_CROUCHING {
        0.0
    } else {
        normalized
    };

    (hat_top * multiplier).max(0.0) / 16.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn faces_all(uv: [f32; 4], rotation: Option<i32>) -> String {
        let rot = rotation
            .map(|r| format!(",\"rotation\":{r}"))
            .unwrap_or_default();
        ["north", "east", "south", "west", "up", "down"]
            .iter()
            .map(|f| {
                format!(
                    "\"{f}\":{{\"uv\":[{},{},{},{}]{} }}",
                    uv[0], uv[1], uv[2], uv[3], rot
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn explicit_uvs(model: &BakedModel) -> Vec<[[f32; 2]; 4]> {
        model.quads.iter().map(|q| q.uv).collect()
    }

    // Hand-derived from `render/model/FaceInfo.java:24-60` + `impl/CosmeticaModelBakery.java:116-151`.
    const UNIT_UVS: [[f32; 2]; 4] = [
        [0.0625, 0.125],
        [0.0625, 0.4375],
        [0.3125, 0.4375],
        [0.3125, 0.125],
    ];

    #[test]
    fn unit_cube_corners_and_uvs() {
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[2,3,4],"faces":{{{}}}}}]}}"#,
            faces_all([1.0, 2.0, 5.0, 7.0], None)
        );
        let m = bake(&json, false).expect("bakes");

        assert_eq!(m.quads.len(), 6, "six faces per element");
        assert_eq!(m.min, [0.0, 0.0, 0.0]);
        assert_eq!(m.max, [2.0, 3.0, 4.0]);

        // Order is north, east, south, west, up, down (:96-101).
        assert_eq!(
            m.quads[0].pos,
            [
                [2.0, 3.0, 0.0],
                [2.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 3.0, 0.0]
            ]
        );
        assert_eq!(
            m.quads[1].pos,
            [
                [2.0, 3.0, 4.0],
                [2.0, 0.0, 4.0],
                [2.0, 0.0, 0.0],
                [2.0, 3.0, 0.0]
            ]
        );
        assert_eq!(
            m.quads[2].pos,
            [
                [0.0, 3.0, 4.0],
                [0.0, 0.0, 4.0],
                [2.0, 0.0, 4.0],
                [2.0, 3.0, 4.0]
            ]
        );
        assert_eq!(
            m.quads[3].pos,
            [
                [0.0, 3.0, 0.0],
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 4.0],
                [0.0, 3.0, 4.0]
            ]
        );
        assert_eq!(
            m.quads[4].pos,
            [
                [0.0, 3.0, 0.0],
                [0.0, 3.0, 4.0],
                [2.0, 3.0, 4.0],
                [2.0, 3.0, 0.0]
            ]
        );
        assert_eq!(
            m.quads[5].pos,
            [
                [0.0, 0.0, 4.0],
                [0.0, 0.0, 0.0],
                [2.0, 0.0, 0.0],
                [2.0, 0.0, 4.0]
            ]
        );

        // uv [1,2,5,7] / 16 with the vanilla corner pairing
        // c0=(u0,v0) c1=(u0,v1) c2=(u1,v1) c3=(u1,v0) (`BlockModel.java:154-161`).
        for uvs in explicit_uvs(&m) {
            assert_eq!(uvs, UNIT_UVS);
        }

        // Winding: (c1-c0) x (c2-c0) points out of the box on every face.
        for (quad, outward) in m.quads.iter().zip([
            [0.0, 0.0, -1.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
        ]) {
            let a = sub(quad.pos[1], quad.pos[0]);
            let b = sub(quad.pos[2], quad.pos[0]);
            let n = cross(a, b);
            let dot = n[0] * outward[0] + n[1] * outward[1] + n[2] * outward[2];
            assert!(dot > 0.0, "quad does not face {outward:?}: normal {n:?}");
        }
    }

    // Vanilla default uv from element bounds, `[1,2,3]..[5,7,11]`.
    #[test]
    fn default_uv_from_bounds() {
        let json = r#"{"texture_size":[16,16],"elements":[{"from":[1,2,3],"to":[5,7,11],
            "faces":{"north":{},"east":{},"south":{},"west":{},"up":{},"down":{}}}]}"#;
        let m = bake(json, false).expect("bakes");
        assert_eq!(m.quads.len(), 6);

        // north [16-5, 16-7, 16-1, 16-2] = [11,9,15,14]
        assert_eq!(
            m.quads[0].uv,
            [
                [0.6875, 0.5625],
                [0.6875, 0.875],
                [0.9375, 0.875],
                [0.9375, 0.5625]
            ]
        );
        // east [16-11, 16-7, 16-3, 16-2] = [5,9,13,14]
        assert_eq!(
            m.quads[1].uv,
            [
                [0.3125, 0.5625],
                [0.3125, 0.875],
                [0.8125, 0.875],
                [0.8125, 0.5625]
            ]
        );
        // south [1, 9, 5, 14]
        assert_eq!(
            m.quads[2].uv,
            [
                [0.0625, 0.5625],
                [0.0625, 0.875],
                [0.3125, 0.875],
                [0.3125, 0.5625]
            ]
        );
        // west [3, 9, 11, 14]
        assert_eq!(
            m.quads[3].uv,
            [
                [0.1875, 0.5625],
                [0.1875, 0.875],
                [0.6875, 0.875],
                [0.6875, 0.5625]
            ]
        );
        // up [1, 3, 5, 11]
        assert_eq!(
            m.quads[4].uv,
            [
                [0.0625, 0.1875],
                [0.0625, 0.6875],
                [0.3125, 0.6875],
                [0.3125, 0.1875]
            ]
        );
        // down [1, 16-11, 5, 16-3] = [1,5,5,13]
        assert_eq!(
            m.quads[5].uv,
            [
                [0.0625, 0.3125],
                [0.0625, 0.8125],
                [0.3125, 0.8125],
                [0.3125, 0.3125]
            ]
        );
    }

    // Face rotation rotates the uv indices: uv[i] = base[(i + r/90) & 3]
    // (`impl/CosmeticaModelBakery.java:126-151`).
    #[test]
    fn face_rotation_permutes_uvs() {
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[16,16,16],"faces":{{{}}}}}]}}"#,
            faces_all([4.0, 0.0, 8.0, 4.0], Some(90))
        );
        let m = bake(&json, false).expect("bakes");
        // base: idx0=(4,0) idx1=(4,4) idx2=(8,4) idx3=(8,0) → /16
        assert_eq!(
            m.quads[0].uv,
            [[0.25, 0.25], [0.5, 0.25], [0.5, 0.0], [0.25, 0.0]],
            "90° shifts every corner one index along"
        );

        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[16,16,16],"faces":{{{}}}}}]}}"#,
            faces_all([4.0, 0.0, 8.0, 4.0], Some(180))
        );
        let m = bake(&json, false).expect("bakes");
        assert_eq!(
            m.quads[0].uv,
            [[0.5, 0.25], [0.5, 0.0], [0.25, 0.0], [0.25, 0.25]]
        );

        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[16,16,16],"faces":{{{}}}}}]}}"#,
            faces_all([4.0, 0.0, 8.0, 4.0], Some(-90))
        );
        let m = bake(&json, false).expect("bakes");
        assert_eq!(
            m.quads[0].uv,
            [[0.5, 0.0], [0.25, 0.0], [0.25, 0.25], [0.5, 0.25]],
            "-90 wraps to quadrant 3 through the &3 mask (:132)"
        );
    }

    // Element rotation: Y is negated (`impl/CosmeticaModelBakery.java:369-371`), so +90 about Y is
    // a -90 rotation in the xz plane: (x,z) -> (z, 12-x) about the origin (6,6).
    #[test]
    fn element_rotation_y_negated() {
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[4,4,4],"to":[8,8,8],
                "rotation":{{"origin":[6,6,6],"axis":"y","angle":90}},
                "faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 4.0, 4.0], None)
        );
        let m = bake(&json, false).expect("bakes");
        // north corners (8,8,4) (8,4,4) (4,4,4) (4,8,4) -> (4,8,4) (4,4,4) (4,4,8) (4,8,8)
        for (got, expect) in m.quads[0].pos.iter().zip([
            [4.0, 8.0, 4.0],
            [4.0, 4.0, 4.0],
            [4.0, 4.0, 8.0],
            [4.0, 8.0, 8.0],
        ]) {
            assert_pos(*got, expect);
        }
        // The rotated cube still fills the same box.
        assert_pos(m.min, [4.0, 4.0, 4.0]);
        assert_pos(m.max, [8.0, 8.0, 8.0]);
    }

    #[test]
    fn element_rotation_x_and_z() {
        // +90 about X: (y,z) -> (-z, y), so north c0 (1,1,0) -> (1,0,1).
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[1,1,1],
                "rotation":{{"origin":[0,0,0],"axis":"x","angle":90}},
                "faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        let m = bake(&json, false).expect("bakes");
        assert_pos(m.quads[0].pos[0], [1.0, 0.0, 1.0]);
        assert_pos(m.quads[0].pos[1], [1.0, 0.0, 0.0]);

        // +90 about Z: (x,y) -> (-y, x), so north c0 (1,1,0) -> (-1,1,0).
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[1,1,1],
                "rotation":{{"origin":[0,0,0],"axis":"z","angle":90}},
                "faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        let m = bake(&json, false).expect("bakes");
        assert_pos(m.quads[0].pos[0], [-1.0, 1.0, 0.0]);
    }

    #[test]
    fn rotation_object_without_angles_is_identity() {
        let json = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[1,1,1],
                "rotation":{{"origin":[0,0,0]}},"faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        let m = bake(&json, false).expect("bakes");
        assert_eq!(m.quads[0].pos[0], [1.0, 1.0, 0.0]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(bake("not json", false).is_err());
        // A face is required for every direction (`BlockModel.java:240-249`).
        let missing_face = r#"{"texture_size":[16,16],"elements":[{"from":[0,0,0],"to":[1,1,1],"faces":{"north":{}}}]}"#;
        assert!(bake(missing_face, false).is_err());
        // angle without axis
        let no_axis = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0,0],"to":[1,1,1],
                "rotation":{{"origin":[0,0,0],"angle":90}},"faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        assert!(bake(&no_axis, false).is_err());
        // wrong vertex arity (`BlockModel.java:305-311`)
        let bad_vertex = format!(
            r#"{{"texture_size":[16,16],"elements":[{{"from":[0,0],"to":[1,1,1],"faces":{{{}}}}}]}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        assert!(bake(&bad_vertex, false).is_err());
    }

    #[test]
    fn rejects_more_than_max_quads() {
        let element = format!(
            r#"{{"from":[0,0,0],"to":[1,1,1],"faces":{{{}}}}}"#,
            faces_all([0.0, 0.0, 16.0, 16.0], None)
        );
        let ok = format!(
            r#"{{"texture_size":[16,16],"elements":[{}]}}"#,
            vec![element.clone(); MAX_QUADS / 6].join(",")
        );
        let baked = bake(&ok, false).expect("682 elements = 4092 quads is fine");
        assert_eq!(baked.quads.len(), 4092);

        let too_many = format!(
            r#"{{"texture_size":[16,16],"elements":[{}]}}"#,
            vec![element; MAX_QUADS / 6 + 1].join(",")
        );
        assert!(bake(&too_many, false).is_err());
    }

    #[test]
    fn empty_model_has_zero_bounds() {
        let m = bake(r#"{"texture_size":[16,16],"elements":[]}"#, false).expect("bakes");
        assert!(m.quads.is_empty());
        assert_eq!(m.min, [0.0, 0.0, 0.0]);
        assert_eq!(m.max, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn uses_uv_rotations_flag_is_inert() {
        // The Java applies face rotation regardless of the model flag; the flag is never read.
        let json = format!(
            r#"{{"texture_size":[16,16],"usesUVRotations":false,"elements":[{{"from":[0,0,0],"to":[16,16,16],"faces":{{{}}}}}]}}"#,
            faces_all([4.0, 0.0, 8.0, 4.0], Some(90))
        );
        assert_eq!(
            bake(&json, false).unwrap(),
            bake(&json, true).unwrap(),
            "flag must not change the baked model"
        );
    }

    // ------------------------------------------------ //
    //   Accessory matrix goldens (`api/CosmeticaModel.java:188-218`) //
    // ------------------------------------------------ //

    const EPS: f32 = 1e-6;

    fn assert_point(m: &Mat4, p: [f32; 3], expect: [f32; 3]) {
        let got = transform_point(m, &p);
        for i in 0..3 {
            assert!(
                (got[i] - expect[i]).abs() < EPS,
                "transform {p:?} -> {got:?}, expected {expect:?}"
            );
        }
    }

    #[test]
    fn accessory_matrix_goldens() {
        // Head, no offset: attachment transform gives (0, 4/16=0.25, 0); the texel origin lands at
        // (-0.5, 0, -0.5) because translate(-0.5,-0.25,-0.5) follows translate(0,0.25,0).
        let head = accessory_matrix(Attachment::Head, [0.0, 0.0, 0.0], false, false);
        assert_point(&head, [0.0, 0.0, 0.0], [-0.5, 0.0, -0.5]);
        // Texel y is flipped: +4 texels = -0.25 blocks.
        assert_point(&head, [0.0, 4.0, 0.0], [-0.5, -0.25, -0.5]);
        // Texel x enters negated (scale(1,-1,-1) keeps x, then rotate(pi, +Y) negates it), while
        // texel z is negated twice and so keeps its sign; 1 texel = 1/16 block both ways.
        assert_point(&head, [16.0, 0.0, 8.0], [-1.5, 0.0, 0.0]);

        // Body: dy = -8 -> oy = -0.5, origin lands at y = -0.75.
        let body = accessory_matrix(Attachment::Body, [0.0, 0.0, 0.0], false, false);
        assert_point(&body, [0.0, 0.0, 0.0], [-0.5, -0.75, -0.5]);
        // Server offsets are in texels and add straight on.
        let body_off = accessory_matrix(Attachment::Body, [-6.0, 11.5, 2.0], false, false);
        assert_point(
            &body_off,
            [0.0, 0.0, 0.0],
            [-0.5 - 6.0 / 16.0, 3.5 / 16.0 - 0.25, -0.5 + 0.125],
        );

        // Arms: dy = -6, dx = +-1 (`api/Accessory.java:235-242`). The slim shift is applied the
        // other way round from the dx (`HumanoidAccessoriesLayer.java:106-124`: LEFT_ARM +0.5/16,
        // RIGHT_ARM -0.5/16), so both slim arms end up one texel closer together.
        let ra = accessory_matrix(Attachment::RightArm, [0.0, 0.0, 0.0], false, false);
        assert_point(&ra, [0.0, 0.0, 0.0], [-0.5 + 1.0 / 16.0, -0.625, -0.5]);
        let ra_slim = accessory_matrix(Attachment::RightArm, [0.0, 0.0, 0.0], false, true);
        assert_point(&ra_slim, [0.0, 0.0, 0.0], [-0.5 + 0.5 / 16.0, -0.625, -0.5]);
        let la = accessory_matrix(Attachment::LeftArm, [0.0, 0.0, 0.0], false, false);
        assert_point(&la, [0.0, 0.0, 0.0], [-0.5 - 1.0 / 16.0, -0.625, -0.5]);
        let la_slim = accessory_matrix(Attachment::LeftArm, [0.0, 0.0, 0.0], false, true);
        assert_point(&la_slim, [0.0, 0.0, 0.0], [-0.5 - 0.5 / 16.0, -0.625, -0.5]);

        // Legs use the default dy = -8 branch.
        for leg in [Attachment::LeftLeg, Attachment::RightLeg] {
            let m = accessory_matrix(leg, [0.0, 0.0, 0.0], false, false);
            assert_point(&m, [0.0, 0.0, 0.0], [-0.5, -0.75, -0.5]);
            // slim_arms never touches legs.
            let slim = accessory_matrix(leg, [0.0, 0.0, 0.0], false, true);
            assert_eq!(m, slim);
        }

        // Mirroring flips the texel x back to positive (`:196` reverses the Ry flip): the same
        // texel +16 that lands 1.5 blocks left of centre lands 0.5 right of it.
        let head_mirror = accessory_matrix(Attachment::Head, [0.0, 0.0, 0.0], true, false);
        assert_point(&head_mirror, [16.0, 0.0, 0.0], [0.5, 0.0, -0.5]);
        // The server offset itself is not mirrored (the mirror scale is applied before the
        // translate, `:196` then `:202`).
        let off_mirror = accessory_matrix(Attachment::Body, [4.0, 0.0, 0.0], true, false);
        assert_point(&off_mirror, [16.0, 0.0, 0.0], [0.75, -0.75, -0.5]);
        assert_point(&off_mirror, [0.0, 0.0, 0.0], [-0.25, -0.75, -0.5]);

        // Determinant sign: mirrored matrices are left-handed and need a winding fix.
        assert!(det3(&head) > 0.0);
        assert!(det3(&head_mirror) < 0.0);
    }

    #[test]
    fn transform_quads_rewinds_on_mirror() {
        let quad = Quad {
            pos: [
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        };
        let model = BakedModel {
            quads: vec![quad],
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 0.0],
        };

        // Positive determinant: order and uv stay put, only positions move.
        let mut t = IDENTITY;
        t[3] = [1.0, 2.0, 3.0, 1.0];
        let moved = transform_quads(&model, &t);
        assert_eq!(moved[0].uv, quad.uv);
        assert_eq!(moved[0].pos[0], [1.0, 2.0, 3.0]);
        assert_eq!(moved[0].pos[2], [2.0, 3.0, 3.0]);

        // Negative determinant: corners (and their uvs) come out reversed, which keeps the quad
        // front-facing from the same viewpoint — a reflection flips screen-space handedness, so the
        // raw order would be seen as back-facing (and culled) even though nothing moved.
        let mut mirror = IDENTITY;
        mirror[0][0] = -1.0;
        let flipped = transform_quads(&model, &mirror);
        assert_eq!(flipped[0].pos[0], [0.0, 1.0, 0.0]);
        assert_eq!(flipped[0].uv[0], [0.0, 1.0]);
        assert_eq!(flipped[0].uv[3], [0.0, 0.0]);
        let a = sub(flipped[0].pos[1], flipped[0].pos[0]);
        let b = sub(flipped[0].pos[2], flipped[0].pos[0]);
        assert!(
            cross(a, b)[2] > 0.0,
            "reversed quad still winds counter-clockwise about +Z"
        );
        // Keeping the raw order would have flipped it, i.e. hidden the mirrored face.
        let mut unreversed = model.clone();
        for i in 0..4 {
            unreversed.quads[0].pos[i] = transform_point(&mirror, &model.quads[0].pos[i]);
        }
        let a = sub(unreversed.quads[0].pos[1], unreversed.quads[0].pos[0]);
        let b = sub(unreversed.quads[0].pos[2], unreversed.quads[0].pos[0]);
        assert!(cross(a, b)[2] < 0.0);
    }

    #[test]
    fn part_names_match_vanilla_263() {
        assert_eq!(part_name(Attachment::Head), "head");
        assert_eq!(part_name(Attachment::Body), "body");
        assert_eq!(part_name(Attachment::LeftArm), "left_arm");
        assert_eq!(part_name(Attachment::RightArm), "right_arm");
        assert_eq!(part_name(Attachment::LeftLeg), "left_leg");
        assert_eq!(part_name(Attachment::RightLeg), "right_leg");
    }

    #[test]
    fn mat_mul_identity_and_order() {
        let t = translation(1.0, 2.0, 3.0);
        let m = mat_mul(&t, &IDENTITY);
        assert_eq!(m, t);
        assert_eq!(transform_point(&m, &[0.0, 0.0, 0.0]), [1.0, 2.0, 3.0]);
        // mat_mul(a, b) applies b first.
        let mut s = IDENTITY;
        s[0][0] = 2.0;
        let ts = mat_mul(&t, &s);
        assert_eq!(transform_point(&ts, &[1.0, 0.0, 0.0]), [3.0, 2.0, 3.0]);
    }

    #[test]
    fn hat_nametag_shift_goldens() {
        // bbox.max.y = 24 texels (a hat 8 texels above the pivot): 24 + 0 + 4 - 12 = 16.
        let hat = BakedModel {
            quads: vec![],
            min: [-8.0, 12.0, -8.0],
            max: [8.0, 24.0, 8.0],
        };
        assert_eq!(hat_top_y(&hat, [0.0, 0.0, 0.0]), 16.0);

        // Flat head (xRot = 0): multiplier -(0/1.57 - 1) = 1 -> 16/16 = 1 block.
        let flat = hat_nametag_shift(&[(&hat, [0.0, 0.0, 0.0])], 0.0, false);
        assert!((flat - 1.0).abs() < EPS, "flat head shift {flat}");

        // Looking straight up (|xRot| = pi/2): multiplier 1 - 1.5708/1.57 = -0.0005 -> clamped 0.
        assert_eq!(
            hat_nametag_shift(
                &[(&hat, [0.0, 0.0, 0.0])],
                -std::f32::consts::FRAC_PI_2,
                false
            ),
            0.0
        );

        // Half tilt: multiplier -(|0.785|/1.57 - 1) = 0.5 -> 16*0.5/16 = 0.5 blocks.
        let half = hat_nametag_shift(&[(&hat, [0.0, 0.0, 0.0])], 0.785, false);
        assert!((half - 0.5).abs() < 1e-3, "half tilt shift {half}");

        // The gliding/swimming/crouch angle is forced to zero (:152-156). |xRot| = pi/4 gives a
        // normalized multiplier of exactly GLIDING_SWIMMING_CROUCHING in f32.
        let x_rot = std::f32::consts::FRAC_PI_4;
        assert_eq!(
            -(x_rot.abs() / 1.57 - 1.0),
            GLIDING_SWIMMING_CROUCHING,
            "test input must hit the constant exactly"
        );
        assert_eq!(
            hat_nametag_shift(&[(&hat, [0.0, 0.0, 0.0])], x_rot, false),
            0.0
        );

        // Upside-down avatars get no shift at all (:134).
        assert_eq!(
            hat_nametag_shift(&[(&hat, [0.0, 0.0, 0.0])], 0.0, true),
            0.0
        );

        // A hat below the pivot never shifts the tag.
        let low = BakedModel {
            quads: vec![],
            min: [-8.0, -8.0, -8.0],
            max: [8.0, 4.0, 8.0],
        };
        assert_eq!(
            hat_nametag_shift(&[(&low, [0.0, 0.0, 0.0])], 0.0, false),
            0.0
        );

        // Server offset y adds in texels: +8 -> 24 texels of hat.
        let offset = BakedModel {
            quads: vec![],
            min: [0.0, 0.0, 0.0],
            max: [0.0, 12.0, 0.0],
        };
        assert_eq!(hat_top_y(&offset, [0.0, 8.0, 0.0]), 12.0);
    }

    fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
    }

    /// Rotated corners carry f32 trig residue (`cos(pi/2)` is not exactly 0), so rotated goldens
    /// compare with a tolerance while the unrotated ones stay exact.
    fn assert_pos(got: [f32; 3], expect: [f32; 3]) {
        for axis in 0..3 {
            assert!(
                (got[axis] - expect[axis]).abs() < 1e-5,
                "pos {got:?} != {expect:?}"
            );
        }
    }

    fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    }
}
