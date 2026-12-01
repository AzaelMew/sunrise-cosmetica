//! Copy of the shared geometry types (`ARCHITECTURE.md`, "Shared geometry conventions").
//!
//! The integrator repoints `crate::model_types` at `crate::model`; nothing here may depend on
//! this file's path.

/// One quad: 4 corners in TEXELS (1/16 block) in the frame stated by the producing function,
/// and per-corner UVs in UNIT coordinates of ONE animation frame (0..1 across the frame's width,
/// 0..1 down the frame's height).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    pub pos: [[f32; 3]; 4],
    pub uv: [[f32; 2]; 4],
}

/// Column-major 4x4 affine matrix (`m[col][row]`) as in glam/JOML.
pub type Mat4 = [[f32; 4]; 4];
