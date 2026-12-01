//! The menu preview's projection and CPU rasteriser: the engine's GUI entity matrix applied to a
//! [`Capture`], drawn into an RGBA buffer at the window's device-pixel density.
//!
//! Nothing here touches the host or the store, so it is unit-tested directly. The engine side it
//! mirrors:
//!
//! ```text
//! gui = T(centre) * S(size, size, -size) * T(0, height/2 + offset_y, 0)
//!       * Rz(pi) * Rx(tilt)                       gui_entity.rs:137-145
//! layer frame = T(at) * Ry(-body_yaw)              native_mob_draw.rs:159, at = 0 for a GUI copy
//! ```
//!
//! The projection is orthographic (the GUI matrix is affine), so `x`, `y`, `z` and the UVs are
//! affine in screen space and interpolate exactly as the GPU interpolates them in the engine's
//! HUD batch. Depth is `+z` towards the viewer (`HudBatch::depth_since`), larger is nearer.

use crate::gui_capture::{mat, rotation, scaling, translation, Capture, CapturedQuad};
use crate::image::Rgba;
use crate::model::Mat4;

/// `Lighting.Entry.ENTITY_IN_UI` (`perspective.rs:1622-1627`): the two inventory lights with a
/// 0.6 light power and 0.4 ambient, `normal` outward in screen space (x right, y down, z towards
/// the viewer).
pub fn entity_in_ui_shade(normal: [f32; 3]) -> f32 {
    const LIGHT_0: [f32; 3] = [0.2, -1.0, 1.0];
    const LIGHT_1: [f32; 3] = [-0.2, -1.0, 0.0];
    fn unit(v: [f32; 3]) -> [f32; 3] {
        let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        if len > 0.0 { [v[0] / len, v[1] / len, v[2] / len] } else { [0.0; 3] }
    }
    fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
        a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
    }
    let light = dot(unit(LIGHT_0), normal).max(0.0) + dot(unit(LIGHT_1), normal).max(0.0);
    (light * 0.6 + 0.4).min(1.0)
}

/// Where the preview is drawn and how it is turned, in GUI pixels (the values a screen passes to
/// `DrawContext::entity`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub rect: [f32; 4],
    pub size: f32,
    pub offset_y: f32,
    pub look: mod_api::GuiEntityLook,
}

impl View {
    /// The box's centre, as the engine computes it.
    pub fn centre(&self) -> [f32; 2] {
        [(self.rect[0] + self.rect[2]) / 2.0, (self.rect[1] + self.rect[3]) / 2.0]
    }
}

/// The full point transform: the engine's GUI matrix on top of the layer frame's `Ry(-body_yaw)`.
pub fn matrix(view: &View, body_yaw: f32, tilt: f32, height: f32) -> Mat4 {
    let centre = view.centre();
    let gui = mat(&[
        &translation(centre[0], centre[1], 0.0),
        &scaling(view.size, view.size, -view.size),
        &translation(0.0, height / 2.0 + view.offset_y, 0.0),
        &rotation([0.0, 0.0, 1.0], std::f32::consts::PI),
        &rotation([1.0, 0.0, 0.0], tilt.to_radians()),
    ]);
    mat(&[&gui, &rotation([0.0, 1.0, 0.0], -body_yaw.to_radians())])
}

/// A target buffer: a rectangle of the screen in GUI pixels, rasterised at `scale` device pixels
/// per GUI pixel, into `pixels` (RGBA8, top-left origin) and `depth` (nearer = larger).
pub struct Target<'a> {
    pub pixels: &'a mut [u8],
    pub depth: &'a mut [f32],
    pub width: usize,
    pub height: usize,
    /// The box's top-left in GUI pixels (the buffer's origin).
    pub origin: [f32; 2],
    /// Device pixels per GUI pixel.
    pub scale: f32,
}

#[derive(Clone, Copy)]
struct Vert {
    x: f32,
    y: f32,
    z: f32,
    u: f32,
    v: f32,
}

/// A texture as the sampler reads it: four-byte texels, row by row.
struct Tex<'a> {
    texels: &'a [[u8; 4]],
    w: i32,
    h: i32,
}

impl<'a> Tex<'a> {
    fn new(img: &'a Rgba) -> Option<Self> {
        let (w, h) = (img.width as i32, img.height as i32);
        if w <= 0 || h <= 0 || img.data.len() < (w as usize) * (h as usize) * 4 {
            return None;
        }
        Some(Self { texels: img.data.as_chunks::<4>().0, w, h })
    }

    /// Nearest texel, wrapping UVs outside the image the way the sampler's repeat does. The cast
    /// saturates (and maps NaN to 0), so a broken UV samples texel 0 rather than panicking.
    #[inline(always)]
    fn at(&self, u: f32, v: f32) -> [u8; 4] {
        #[inline(always)]
        fn texel(t: f32, n: i32) -> i32 {
            let x = (t * n as f32) as i32;
            if x >= n {
                // `u == 1.0` samples the first texel again, as the repeat sampler does at the seam.
                0
            } else if x < 0 {
                (x + n).max(0)
            } else {
                x
            }
        }
        let x = texel(u, self.w);
        let y = texel(v, self.h);
        self.texels[(y * self.w + x) as usize]
    }
}

/// The buffer a capture is drawn into, in four-byte texels.
struct Buf<'a> {
    px: &'a mut [[u8; 4]],
    depth: &'a mut [f32],
    width: usize,
    height: usize,
}

/// Rasterise `capture` through `m` into `target`. Returns the number of fragments written.
pub fn render(capture: &Capture, m: &Mat4, target: &mut Target<'_>) -> usize {
    let (w, h) = (target.width, target.height);
    let n = w * h;
    if w == 0 || h == 0 || target.pixels.len() < n * 4 || target.depth.len() < n {
        return 0;
    }
    let (px, _) = target.pixels.as_chunks_mut::<4>();
    let px = &mut px[..n];
    let depth = &mut target.depth[..n];
    for d in depth.iter_mut() {
        *d = f32::NEG_INFINITY;
    }
    for p in px.iter_mut() {
        *p = [0; 4];
    }
    let mut buf = Buf { px, depth, width: w, height: h };

    let project = |p: [f32; 3]| crate::model::transform_point(m, &p);
    let (origin, scale) = (target.origin, target.scale);
    let to_buf = |p: [f32; 3]| Vert {
        x: (p[0] - origin[0]) * scale,
        y: (p[1] - origin[1]) * scale,
        z: p[2],
        u: 0.0,
        v: 0.0,
    };

    // The body first, depth only: the player is opaque and drawn before its layers in the world.
    // Occluder fragments are not counted: what `render` reports is what it painted, and the
    // overlay uses a zero count to mean "nothing of this capture is in the box".
    let mut written = 0;
    if !capture.quads.is_empty() {
        for face in &capture.occluders {
            let c = face.map(project);
            raster_quad(&[to_buf(c[0]), to_buf(c[1]), to_buf(c[2]), to_buf(c[3])], None, &mut buf);
        }
    }

    // Far to near, as the engine sorts translucent faces (`gui_entity.rs` `seen_quads`).
    let mut order: Vec<(f32, usize)> = capture
        .quads
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let depth = q.pos.iter().map(|p| project(*p)[2]).sum::<f32>() / 4.0;
            (depth, i)
        })
        .collect();
    order.sort_by(|a, b| a.0.total_cmp(&b.0));
    for (_, i) in order {
        let q: &CapturedQuad = &capture.quads[i];
        let Some(tex) = Tex::new(&q.tex.image) else { continue };
        let p = q.pos.map(project);
        let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        // The winding gives inward normals (`seen_quads`): the outward normal is the other way.
        let shade = entity_in_ui_shade(unit(neg(n)));
        let mut corners = [to_buf(p[0]), to_buf(p[1]), to_buf(p[2]), to_buf(p[3])];
        for (corner, uv) in corners.iter_mut().zip(q.uv) {
            corner.u = uv[0];
            corner.v = uv[1];
        }
        written += raster_quad(&corners, Some((&tex, shade, q.translucent)), &mut buf);
    }
    written
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn neg(a: [f32; 3]) -> [f32; 3] {
    [-a[0], -a[1], -a[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn unit(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 0.0 && len.is_finite() { [v[0] / len, v[1] / len, v[2] / len] } else { [0.0; 3] }
}

/// One projected quad, `c[0] .. c[3]` round it.
///
/// Every quad this mod draws is a rectangle in its model's space and every transform here is a
/// rigid motion (the layer's `Ry(-body_yaw)` and the GUI matrix), so the projection is a
/// parallelogram, which a single pass over `p = c0 + s*(c1 - c0) + t*(c3 - c0)` covers exactly —
/// with no seam along a shared diagonal and attributes affine in `s` and `t`.
fn raster_quad(c: &[Vert; 4], tex: Option<(&Tex<'_>, f32, bool)>, buf: &mut Buf<'_>) -> usize {
    let e1 = [c[1].x - c[0].x, c[1].y - c[0].y];
    let e3 = [c[3].x - c[0].x, c[3].y - c[0].y];
    let det = e1[0] * e3[1] - e1[1] * e3[0];
    if !det.is_finite() || det.abs() < 1e-7 {
        return 0;
    }
    let inv = 1.0 / det;
    // Gradients of `s` and `t` over the buffer (`s` grows along `e1`, `t` along `e3`).
    let dsx = e3[1] * inv;
    let dtx = -e1[1] * inv;

    let min_x = c.iter().map(|v| v.x).fold(f32::INFINITY, f32::min);
    let min_y = c.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);
    let max_x = c.iter().map(|v| v.x).fold(f32::NEG_INFINITY, f32::max);
    let max_y = c.iter().map(|v| v.y).fold(f32::NEG_INFINITY, f32::max);
    if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
        return 0;
    }
    let x0 = (min_x.floor() as i64).max(0);
    let y0 = (min_y.floor() as i64).max(0);
    let x1 = ((max_x.ceil() as i64).saturating_add(1)).min(buf.width as i64);
    let y1 = ((max_y.ceil() as i64).saturating_add(1)).min(buf.height as i64);
    if x1 <= x0 || y1 <= y0 {
        return 0;
    }

    // The quad's own attributes, hoisted out of the pixel loop.
    let base = c[0];
    let (dz1, dz3) = (c[1].z - base.z, c[3].z - base.z);
    let (du1, du3) = (c[1].u - base.u, c[3].u - base.u);
    let (dv1, dv3) = (c[1].v - base.v, c[3].v - base.v);
    let mut written = 0;
    for py in y0..y1 {
        let fx = x0 as f32 + 0.5;
        let fy = py as f32 + 0.5;
        let mut s = ((fx - base.x) * e3[1] - (fy - base.y) * e3[0]) * inv;
        let mut t = (e1[0] * (fy - base.y) - e1[1] * (fx - base.x)) * inv;
        let row = (py as usize) * buf.width;
        for px in x0..x1 {
            if s >= 0.0 && t >= 0.0 && s <= 1.0 && t <= 1.0 {
                let z = base.z + s * dz1 + t * dz3;
                let i = row + px as usize;
                if z >= buf.depth[i] {
                    match tex {
                        // Depth only: the body occludes whatever is behind it.
                        None => buf.depth[i] = z,
                        Some((tex, shade, blend)) => {
                            let u = base.u + s * du1 + t * du3;
                            let v = base.v + s * dv1 + t * dv3;
                            let texel = tex.at(u, v);
                            let alpha = texel[3];
                            // A cutout quad discards texels below the 0.1 alpha test, as the entity
                            // cutout render type does. A translucent quad (cape, elytra) blends:
                            // only a fully clear texel is skipped, so partial alpha still shows.
                            if (!blend && alpha >= 26) || (blend && alpha > 0) {
                                let src = [
                                    (f32::from(texel[0]) * shade) as u8,
                                    (f32::from(texel[1]) * shade) as u8,
                                    (f32::from(texel[2]) * shade) as u8,
                                    alpha,
                                ];
                                let dst = &mut buf.px[i];
                                if !blend || alpha == 255 || dst[3] == 0 {
                                    *dst = src;
                                } else {
                                    let a = f32::from(alpha) / 255.0;
                                    for k in 0..3 {
                                        dst[k] = (f32::from(src[k]) * a + f32::from(dst[k]) * (1.0 - a)) as u8;
                                    }
                                    dst[3] = (f32::from(alpha) + f32::from(dst[3]) * (1.0 - a)) as u8;
                                }
                                buf.depth[i] = z;
                                written += 1;
                            }
                        }
                    }
                }
            }
            s += dsx;
            t += dtx;
        }
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_capture::CapturedQuad;
    use std::sync::Arc;

    fn view() -> View {
        View {
            rect: [20.0, 10.0, 120.0, 210.0],
            size: 30.0,
            offset_y: 0.0625,
            look: mod_api::GuiEntityLook::Turned { yaw: 0.0, pitch: 0.0 },
        }
    }

    #[test]
    fn the_gui_matrix_places_the_feet_and_the_head_as_the_engine_does() {
        // centre (70, 110), size 30, offset 0.0625, height 1.8: the feet land 0.9625 blocks below
        // the centre (Rz(pi) first, then the lift), 28.875 px down; the head top 1.8 blocks up.
        let m = matrix(&view(), 180.0, 0.0, 1.8);
        let feet = crate::model::transform_point(&m, &[0.0, 0.0, 0.0]);
        assert!((feet[0] - 70.0).abs() < 1e-4, "{feet:?}");
        assert!((feet[1] - 138.875).abs() < 1e-4, "{feet:?}");
        let head = crate::model::transform_point(&m, &[0.0, 1.8, 0.0]);
        assert!((head[1] - 84.875).abs() < 1e-4, "{head:?}");
        // Turning the copy about Y at yaw 180 stands it facing the viewer: a point to its left
        // (the layer frame's +x) is drawn to the screen's -x, and one in front of it (+z) nearer.
        let left = crate::model::transform_point(&m, &[1.0, 0.0, 0.0]);
        assert!((left[0] - 100.0).abs() < 1e-4, "{left:?}");
        let front = crate::model::transform_point(&m, &[0.0, 0.0, 1.0]);
        assert!(front[2] > feet[2], "{front:?} vs {feet:?}");
    }

    #[test]
    fn a_whole_body_tilt_tilts_the_copy() {
        let flat = matrix(&view(), 180.0, 0.0, 1.8);
        let tilted = matrix(&view(), 180.0, 30.0, 1.8);
        let a = crate::model::transform_point(&flat, &[0.0, 1.8, 0.0]);
        let b = crate::model::transform_point(&tilted, &[0.0, 1.8, 0.0]);
        // Rx(tilt) after Rz(pi), before the lift: the head swings towards +y (down) for a
        // positive tilt, as vanilla's `cameraOrientation` tips the inventory's player.
        assert!((b[1] - a[1]).abs() > 1.0, "{a:?} {b:?}");
    }

    fn solid(r: u8, g: u8, b: u8, a: u8) -> Arc<crate::image::Decoded> {
        Arc::new(crate::image::Decoded {
            image: Rgba::new(1, 1, vec![r, g, b, a]).expect("1x1"),
            frames: 1,
            delays_ms: vec![0],
        })
    }

    fn quad_at(z: f32, tex: Arc<crate::image::Decoded>) -> CapturedQuad {
        // A screen-space square facing the viewer: 40x40 px of the preview box.
        CapturedQuad {
            pos: [
                [0.0, 0.0, z],
                [0.0, 40.0, z],
                [40.0, 40.0, z],
                [40.0, 0.0, z],
            ],
            uv: [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
            tex,
            translucent: false,
        }
    }

    fn render_quads(quads: Vec<CapturedQuad>, occluders: Vec<[[f32; 3]; 4]>) -> (Vec<u8>, Vec<f32>, usize) {
        let (w, h) = (64usize, 64usize);
        let mut pixels = vec![0u8; w * h * 4];
        let mut depth = vec![0.0f32; w * h];
        let capture = Capture { quads, occluders, height: 1.8, body_yaw: 180.0, ..Default::default() };
        // The identity: capture positions are already buffer pixels here, depth is z.
        let mut target = Target { pixels: &mut pixels, depth: &mut depth, width: w, height: h, origin: [0.0, 0.0], scale: 1.0 };
        let n = render(&capture, &crate::model::IDENTITY, &mut target);
        (pixels, depth, n)
    }

    #[test]
    fn a_nearer_quad_wins_the_depth_test() {
        let (px, _, n) = render_quads(
            vec![quad_at(0.0, solid(0, 255, 0, 255)), quad_at(5.0, solid(255, 0, 0, 255))],
            vec![],
        );
        assert!(n > 0);
        // The nearer quad (z 5) covers the further one, wherever the box's pixels are.
        let i = (20 * 64 + 20) * 4;
        assert!(px[i] > 150, "nearer red quad lost: {:?}", &px[i..i + 4]);
        assert_eq!(px[i + 1], 0);
        assert_eq!(px[i + 3], 255);
    }

    #[test]
    fn an_occluder_hides_only_what_is_behind_it() {
        let tex = solid(255, 0, 0, 255);
        // A depth-only box over the left half of the quad, nearer than it.
        let occluder = [[
            [0.0, 0.0, 9.0],
            [0.0, 64.0, 9.0],
            [20.0, 64.0, 9.0],
            [20.0, 0.0, 9.0],
        ]];
        let (px, _, _) = render_quads(vec![quad_at(0.0, tex)], occluder.to_vec());
        // Left of x = 20 the occluder won; right of it the quad drew.
        let hidden = (20 * 64 + 5) * 4;
        let shown = (20 * 64 + 30) * 4;
        assert_eq!(px[hidden + 3], 0, "occluded pixel was painted");
        assert_eq!(px[shown + 3], 255, "visible pixel was not painted");
    }

    #[test]
    fn occluders_alone_paint_nothing() {
        // Depth-only faces must not count as painted fragments: the overlay treats a zero count
        // as "nothing of this capture is in the box" and keeps the previous image off screen.
        // The quad here is fully cut out, so the occluder is the only thing that writes.
        let occluder = [[
            [0.0, 0.0, 9.0],
            [0.0, 64.0, 9.0],
            [20.0, 64.0, 9.0],
            [20.0, 0.0, 9.0],
        ]];
        let (px, depth, n) = render_quads(vec![quad_at(0.0, solid(255, 0, 0, 25))], occluder.to_vec());
        assert_eq!(n, 0);
        assert!(px.iter().all(|&b| b == 0));
        // The occluder still wrote depth where it covers.
        assert!(depth[20 * 64 + 5] > 0.0);
    }

    #[test]
    fn alpha_below_the_cutoff_is_discarded() {
        let (px, _, n) = render_quads(vec![quad_at(0.0, solid(255, 0, 0, 25))], vec![]);
        assert_eq!(n, 0);
        assert!(px.iter().all(|&b| b == 0));
    }

    /// The overlay's budget: a realistic preview (a few dozen cosmetic faces) must stay well
    /// inside a frame, and a 2k-quad stress case is measured for the record.
    /// `cargo test --release -- preview_raster::tests::the_overlay_stays_inside_its_frame_budget
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release"]
    fn the_overlay_stays_inside_its_frame_budget() {
        // A 64x64 texture with a chequer of holes, as a cosmetic sheet has.
        let mut data = vec![0u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 0..64 {
                let i = (y * 64 + x) * 4;
                let on = (x / 4 + y / 4) % 2 == 0;
                data[i..i + 4].copy_from_slice(&[200, 120, 90, if on { 255 } else { 30 }]);
            }
        }
        let tex = Arc::new(crate::image::Decoded {
            image: Rgba::new(64, 64, data).expect("64x64"),
            frames: 1,
            delays_ms: vec![0],
        });
        let (w, h) = (300usize, 500usize);
        let occluders = vec![[[180.0, 180.0, 4.0], [180.0, 320.0, 4.0], [260.0, 320.0, 4.0], [260.0, 180.0, 4.0]]];
        let mut pixels = vec![0u8; w * h * 4];
        let mut depth = vec![0f32; w * h];
        let mut time = |count: usize| {
            let mut quads = Vec::with_capacity(count);
            // Quads of 16x16 px spread over the box, each at a depth of its own.
            for n in 0..count {
                let x = ((n * 37) % 284) as f32;
                let y = ((n * 53) % 484) as f32;
                let z = ((n % 7) as f32) * 0.5;
                quads.push(CapturedQuad {
                    pos: [[x, y, z], [x, y + 16.0, z], [x + 16.0, y + 16.0, z], [x + 16.0, y, z]],
                    uv: [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]],
                    tex: tex.clone(),
                    translucent: n % 5 == 0,
                });
            }
            let capture = Capture { quads, occluders: occluders.clone(), height: 1.8, body_yaw: 180.0, ..Default::default() };
            let mut best = f64::MAX;
            for _ in 0..20 {
                let start = std::time::Instant::now();
                let mut target = Target {
                    pixels: &mut pixels,
                    depth: &mut depth,
                    width: w,
                    height: h,
                    origin: [0.0, 0.0],
                    scale: 1.0,
                };
                let written = render(&capture, &crate::model::IDENTITY, &mut target);
                assert!(written > 0);
                best = best.min(start.elapsed().as_secs_f64() * 1000.0);
            }
            println!("{count} quads over {w}x{h}: {best:.2} ms best of 20");
            best
        };
        // A player's whole cosmetic set is a few dozen faces.
        let real = time(32);
        assert!(real < 2.0, "a realistic preview took {real} ms");
        // The stress bound of the design note: fill-rate bound at about 7 ns a fragment.
        let _ = time(2000);
    }

    #[test]
    fn translucent_texels_blend_over_what_is_behind() {
        let back = solid(0, 0, 0, 255);
        let front = solid(255, 255, 255, 128);
        let mut q = quad_at(1.0, front);
        q.translucent = true;
        let (px, _, _) = render_quads(vec![quad_at(0.0, back), q], vec![]);
        let i = (20 * 64 + 20) * 4;
        // Half white over black, shaded by the quad's own light (a front face is full bright).
        assert!(px[i] > 40 && px[i] < 255, "blend gave {}", px[i]);
        assert!(px[i + 3] > 128);
    }
}
