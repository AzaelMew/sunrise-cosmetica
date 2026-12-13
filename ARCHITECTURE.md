# Cosmetica for Sunrise — architecture and module contracts

Target: Sunrise Dev `814d486a73389a36d02a4e5b1e04e43edd13a439` (dev-2026-12-02-814d486), Minecraft 26.3.
Mod project: `cosmetica/` (native `.smod`, crate `mod-cosmetica`, lib name `mod_cosmetica`).
Specs: `../cosmetica-ref/SPEC-protocol.md` (API, auth, data, textures, model, render math, nametags),
`../cosmetica-ref/SPEC-features.md` (screens/settings), `../cosmetica-ref/SPEC-sunrise.md` (engine API map).
Java originals (read-only): `../cosmetica-ref/cosmetica-core`, `../Cosmetica-2`, `../cosmetica-ref/Kupe`.

## Verified engine facts (probe build, in game)

- A player `EntityRenderLayer` can draw `BlockEntityDrawContext::textured_quad(rt, corners, uv, tint)` with a
  dynamic texture (`create_dynamic_texture` in `client_tick_post`, `render_assets().entity_cutout(id)`).
- HTTPS with `ureq 2` (`tls`) works from a worker thread inside the game.
- Layer frame -> vanilla model space: `draw.scale([0.9375,-0.9375,-0.9375]); draw.translate([0,-1.501,0]);` then for each part
  from the root down: `translate(pose.xyz/16)`, `rotate z`, `rotate y`, `rotate x` (radians->degrees,
  `rotate_about(axis, deg, [0;3])`), `scale(pose.scale)`. After that the draw space is the part's local frame,
  in BLOCKS, vanilla orientation (y down, face of the head at -z, +x = the player's left).

## Module layout (src/)

Pure modules (no `mod_api` import; unit-tested with plain `cargo test`):

| file | owner | contract |
|---|---|---|
| `api.rs` | worker A | DTOs + blocking HTTP calls (ureq), anonymous reads + typed authed calls |
| `cosmetics.rs` | worker A | `PlayerResponse` -> `PlayerCosmetics` (spec §3.6) |
| `image.rs` | worker B | bytes (PNG/WebP/GIF) -> RGBA frames stacked vertically |
| `model.rs` | worker C | block-model JSON -> baked quads; accessory transform matrices (spec §5, §6.1-6.3) |
| `cape.rs` | worker D | cape + elytra geometry and cape physics (vanilla 26.3 math) |

Engine-facing modules (integrator): `lib.rs` (Hooks), `store.rs` (per-player state, worker pool, uploads,
disk cache), `render.rs` (layer), `nametag.rs`, `ui/*`, `auth.rs` (the login handshake), `live.rs` (the
Africa websocket), `session.rs` (the opt-in sign-in state machine, JWT persistence, live event pump),
`equipment.rs` (worn armour read from the frame's render state, plus the shoulder parrots two mixins
publish) and `mixins/` (one HEAD on `remote_mob_data::apply` for other players' shoulder metadata, and
`session_offer.rs` + `own_shoulders.rs` + `skin_page.rs` on `finish_render_frame`).

## Shared geometry conventions (all pure modules)

```rust
/// One quad: 4 corners in TEXELS (1/16 block) in the frame stated by the producing function,
/// and per-corner UVs in UNIT coordinates of ONE animation frame (0..1 across the frame's width,
/// 0..1 down the frame's height). The renderer maps v to the frame: v' = (frame + v) / frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad { pub pos: [[f32; 3]; 4], pub uv: [[f32; 2]; 4] }

/// Column-major 4x4 affine matrix (m[col][row]) as in glam/JOML.
pub type Mat4 = [[f32; 4]; 4];
```

`Quad` and `Mat4` live in `model.rs`; other modules `use crate::model::{Quad, Mat4}`. Corner winding:
counter-clockwise seen from outside (front face), matching vanilla `ModelPart.Cube` polygon order.

## Worker rules

- Work in your own scratch crate `work/<area>/` (cargo lib, edition 2024, same deps as `cosmetica/Cargo.toml`
  needed by you), then the integrator copies the file into `cosmetica/src/`. Do NOT edit `cosmetica/`.
- Port behaviour from the Java source exactly; cite `path:line` of the Java in doc comments for every constant.
- Unit tests: golden values derived by hand from the Java math; include at least one real asset fixture
  (download read-only from `cdn.cosmetica.cc` URLs found via anonymous `GET https://api.cloaks.gg/players/<name>`)
  stored under `work/<area>/testdata/`.
- `CARGO_BUILD_JOBS=2`. No `unsafe`, no `unwrap()` on external data, no panics on bad input.
- Delete nothing with rm; use `gio trash`.
