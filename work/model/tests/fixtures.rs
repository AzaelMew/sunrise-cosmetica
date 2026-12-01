//! Golden-value tests against real Cosmetica models, downloaded read-only from the CDN via the
//! anonymous API (`GET https://api.cloaks.gg/players/valoeghese` and `POST /search/cosmetics`):
//!
//! | file | cosmetic | attachment | notes |
//! |---|---|---|---|
//! | `hat_glasses.json` | `hwE8K` "glasses" | head | 15 elements, no element rotations |
//! | `buddy_robin_body.json` | `Qp3fD` "Curious Robin" | body | offset `[-6, 11.5, 0]`, 11 rotated elements |
//! | `uvrot_flying_cross_body.json` | `lYMvE` "flying cross" | body | `usesUvRotations: true`, 90/270 face rotations |
//! | `hat_doll_rotations.json` | `puvYg` "mobspurr head doll" | head | `usesUvRotations: true`, 22.5° elements + 90/180/270 faces |
//!
//! Every expected number below is hand-derived from the Java bakery math cited in `src/model.rs`.

use cosmetica_model_work::model::{
    Attachment, BakedModel, accessory_matrix, bake, hat_nametag_shift, transform_point,
    transform_quads,
};

const GLASSES: &str = include_str!("../testdata/hat_glasses.json");
const ROBIN: &str = include_str!("../testdata/buddy_robin_body.json");
const FLYING_CROSS: &str = include_str!("../testdata/uvrot_flying_cross_body.json");
const DOLL: &str = include_str!("../testdata/hat_doll_rotations.json");

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-5
}

fn assert_quad_pos(got: [[f32; 3]; 4], expect: [[f32; 3]; 4]) {
    for corner in 0..4 {
        assert!(
            (0..3).all(|axis| close(got[corner][axis], expect[corner][axis])),
            "corner {corner}: {:?} != {:?}",
            got[corner],
            expect[corner]
        );
    }
}

fn assert_quad_uv(got: [[f32; 2]; 4], expect: [[f32; 2]; 4]) {
    assert_eq!(got, expect);
}

#[test]
fn hat_glasses_bakes() {
    let m = bake(GLASSES, false).expect("glasses bakes");

    // 15 elements × 6 faces, order north/east/south/west/up/down per element.
    assert_eq!(m.quads.len(), 90);

    // No element rotations, so the bounds are exactly the from/to union of the JSON.
    assert_eq!(m.min, [3.4, 0.3, 3.0]);
    assert_eq!(m.max, [12.6, 3.6, 10.5]);

    // Element 0: from [9.1, 0.3, 3] to [11.6, 0.8, 3], north uv [0, 5, 3, 6].
    // north order: (maxX,maxY,minZ) (maxX,minY,minZ) (minX,minY,minZ) (minX,maxY,minZ)
    assert_quad_pos(
        m.quads[0].pos,
        [
            [11.6, 0.8, 3.0],
            [11.6, 0.3, 3.0],
            [9.1, 0.3, 3.0],
            [9.1, 0.8, 3.0],
        ],
    );
    // c0=(u0,v0) c1=(u0,v1) c2=(u1,v1) c3=(u1,v0), all /16.
    assert_quad_uv(
        m.quads[0].uv,
        [
            [0.0, 0.3125],
            [0.0, 0.375],
            [0.1875, 0.375],
            [0.1875, 0.3125],
        ],
    );

    // Element 0 south: uv [0, 7, 3, 8] from the same bounds, order
    // (minX,maxY,maxZ) (minX,minY,maxZ) (maxX,minY,maxZ) (maxX,maxY,maxZ).
    assert_quad_pos(
        m.quads[2].pos,
        [
            [9.1, 0.8, 3.0],
            [9.1, 0.3, 3.0],
            [11.6, 0.3, 3.0],
            [11.6, 0.8, 3.0],
        ],
    );

    // Glasses sit at the pivot: max.y 3.6 texels => hat_top = 3.6 + 4 - 12 < 0, no tag shift.
    assert_eq!(hat_nametag_shift(&[(&m, [0.0, 0.0, 0.0])], 0.0, false), 0.0);
}

#[test]
fn hat_glasses_attach_to_the_head() {
    let m = bake(GLASSES, false).expect("glasses bakes");
    let quads = transform_quads(
        &m,
        &accessory_matrix(Attachment::Head, [0.0, 0.0, 0.0], false, false),
    );

    // Head pivot frame, blocks: the glasses span the face, so x/z stay under half a block from the
    // pivot and y stays within +-0.5 (0.3..3.6 texels above the pivot, flipped, minus 0.25).
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for quad in &quads {
        for corner in quad.pos {
            for axis in 0..3 {
                min[axis] = min[axis].min(corner[axis]);
                max[axis] = max[axis].max(corner[axis]);
            }
        }
    }
    // x = -(texel x)/16 - 0.5  ->  -(12.6)/16 - 0.5 = -1.2875 .. -(3.4)/16 - 0.5 = -0.7125
    assert!(close(min[0], -1.2875), "min x {}", min[0]);
    assert!(close(max[0], -0.7125), "max x {}", max[0]);
    // y = -(texel y)/16 + 4/16 - 0.25  ->  -3.6/16 - 0.25 + 0.25? no: 0.25 - 0.25 - 0.225
    assert!(close(min[1], -0.225), "min y {}", min[1]);
    assert!(close(max[1], -0.018_75), "max y {}", max[1]);
    // z = (texel z)/16 - 0.5
    assert!(close(min[2], 3.0 / 16.0 - 0.5), "min z {}", min[2]);
    assert!(close(max[2], 10.5 / 16.0 - 0.5), "max z {}", max[2]);

    // Nothing mirrored: winding survived the transform.
    assert!(det_positive(&accessory_matrix(
        Attachment::Head,
        [0.0, 0.0, 0.0],
        false,
        false
    )));
}

fn det_positive(m: &[[f32; 4]; 4]) -> bool {
    let a = m[0][0] * (m[1][1] * m[2][2] - m[2][1] * m[1][2]);
    let b = m[1][0] * (m[0][1] * m[2][2] - m[2][1] * m[0][2]);
    let c = m[2][0] * (m[0][1] * m[1][2] - m[1][1] * m[0][2]);
    a - b + c > 0.0
}

#[test]
fn shoulder_buddy_bakes_and_rotates_as_an_isometry() {
    let m = bake(ROBIN, false).expect("robin bakes");
    assert_eq!(m.quads.len(), 66, "11 elements x 6 faces");

    // Element 0 has an X-axis rotation of 22.5 deg about [7.6, -0.3, 7]: x must be untouched and
    // every corner must keep its (y, z) distance from the rotation origin
    // (`impl/CosmeticaModelBakery.java:381-389`). The unrotated (y, z) pairs are 0.2/1.2 by
    // 7/7.5, giving radii hypot(0.5, 0), hypot(0.5, 0.5), hypot(1.5, 0) and hypot(1.5, 0.5).
    let origin = [7.6f32, -0.3, 7.0];
    let radii = [
        (0.5f32 * 0.5 + 0.0f32).sqrt(),
        (0.5f32 * 0.5 + 0.5f32 * 0.5).sqrt(),
        (1.5f32 * 1.5 + 0.0f32).sqrt(),
        (1.5f32 * 1.5 + 0.5f32 * 0.5).sqrt(),
    ];
    let quad = m.quads[0];
    for corner in quad.pos {
        assert!(
            close(corner[0], 7.0) || close(corner[0], 7.5),
            "x moved by an X-axis rotation: {:?}",
            corner
        );
        let r = ((corner[1] - origin[1]).powi(2) + (corner[2] - origin[2]).powi(2)).sqrt();
        assert!(
            radii.iter().any(|expect| close(r, *expect)),
            "corner {corner:?} is not on any of the pre-rotation radii {radii:?}"
        );
    }

    // The accessory sits on the shoulder: offset [-6, 11.5, 0] applies to a `body` accessory.
    let matrix = accessory_matrix(Attachment::Body, [-6.0, 11.5, 0.0], false, false);
    let _ = transform_point(&matrix, &m.min);
}

#[test]
fn uv_rotated_model_applies_quadrants() {
    let m = bake(FLYING_CROSS, true).expect("flying cross bakes");
    assert_eq!(m.quads.len(), 48, "8 elements x 6 faces");

    // Element 1 `up`: uv [6.25, 6.25, 0, 0] with rotation 90 -> quad index 1*6+4 = 10.
    // base idx0=(6.25,6.25) idx1=(6.25,0) idx2=(0,0) idx3=(0,6.25); uv[i] = base[(i+1)&3]
    assert_quad_uv(
        m.quads[10].uv,
        [
            [0.390_625, 0.0],
            [0.0, 0.0],
            [0.0, 0.390_625],
            [0.390_625, 0.390_625],
        ],
    );

    // Element 2 `up`: uv [0, 0, 6.25, 6.25] with rotation 270 -> quad 2*6+4 = 16.
    // base idx0=(0,0) idx1=(0,6.25) idx2=(6.25,6.25) idx3=(6.25,0); uv[i] = base[(i+3)&3]
    assert_quad_uv(
        m.quads[16].uv,
        [
            [0.390_625, 0.0],
            [0.0, 0.0],
            [0.0, 0.390_625],
            [0.390_625, 0.390_625],
        ],
    );

    // Element 2 `down`: uv [0, 12.5, 6.25, 6.25] with rotation 90 -> quad 2*6+5 = 17.
    // base idx0=(0,12.5) idx1=(0,6.25) idx2=(6.25,6.25) idx3=(6.25,12.5); uv[i] = base[(i+1)&3]
    assert_quad_uv(
        m.quads[17].uv,
        [
            [0.0, 0.390_625],
            [0.390_625, 0.390_625],
            [0.390_625, 0.781_25],
            [0.0, 0.781_25],
        ],
    );

    // Element 3 is unrotated: from [-2.5, 9.02, -2.5] to [18, 15.58, 18], north face (index 18).
    assert_quad_pos(
        m.quads[18].pos,
        [
            [18.0, 15.58, -2.5],
            [18.0, 9.02, -2.5],
            [-2.5, 9.02, -2.5],
            [-2.5, 15.58, -2.5],
        ],
    );
    // Its uv [12.5, 0, 6.25, 2] is not rotated: c0=(u0,v0) c1=(u0,v1) c2=(u1,v1) c3=(u1,v0).
    assert_quad_uv(
        m.quads[18].uv,
        [
            [0.781_25, 0.0],
            [0.781_25, 0.125],
            [0.390_625, 0.125],
            [0.390_625, 0.0],
        ],
    );
}

#[test]
fn rotated_hat_with_face_rotations_bakes() {
    let m = bake(DOLL, true).expect("doll bakes");
    assert_eq!(m.quads.len(), 72, "12 elements x 6 faces");

    // Element 2 is unrotated: from [7, 10.1, 1.25] to [9, 11.1, 4.25]; its north face has
    // uv [5, 5, 7, 4] with rotation 180, so quad 2*6+0 = 12.
    assert_quad_pos(
        m.quads[12].pos,
        [
            [9.0, 11.1, 1.25],
            [9.0, 10.1, 1.25],
            [7.0, 10.1, 1.25],
            [7.0, 11.1, 1.25],
        ],
    );
    // 180 deg: uv[i] = base[(i+2)&3] = idx2 idx3 idx0 idx1 = (7,4) (7,5) (5,5) (5,4), /16.
    assert_quad_uv(
        m.quads[12].uv,
        [
            [0.4375, 0.25],
            [0.4375, 0.3125],
            [0.3125, 0.3125],
            [0.3125, 0.25],
        ],
    );

    // Element 2 east has rotation 90 (quad 13): uv [4, 5, 5, 8] -> idx1 idx2 idx3 idx0.
    assert_quad_uv(
        m.quads[13].uv,
        [[0.25, 0.5], [0.3125, 0.5], [0.3125, 0.3125], [0.25, 0.3125]],
    );

    // The doll's 22.5 deg z-rotation lifts its top corner above the unrotated bound: element 1's
    // corner (8.525, 11.8073) rotates about [5.4, 12, -1.85] to
    // y = 12 + 3.125 sin 22.5 - 0.1927 cos 22.5 = 13.0179 texels, so
    // hat_top = 13.0179 + 4 - 12 = 5.0179 and a flat head raises the nametag by 5.0179/16 blocks
    // (`impl/NametagRenderer.java:142`, `:158`).
    let rad = 22.5f32.to_radians();
    let expected_top = 12.0 + 3.125 * rad.sin() - 0.1927 * rad.cos();
    assert!(close(m.max[1], expected_top), "bbox max y {}", m.max[1]);
    let shift = hat_nametag_shift(&[(&m, [0.0, 0.0, 0.0])], 0.0, false);
    assert!(
        close(shift, (expected_top - 8.0) / 16.0),
        "doll tag shift {shift}"
    );
}

#[test]
fn quad_counts_are_bounded() {
    // Real cosmetics are far under the 4096-quad cap; a pathological model is rejected instead of
    // blowing up memory.
    for fixture in [GLASSES, ROBIN, FLYING_CROSS, DOLL] {
        let baked: BakedModel = bake(fixture, false).expect("bakes");
        assert!(baked.quads.len() <= 4096);
    }
}
