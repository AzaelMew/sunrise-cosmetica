# `cosmetica_image_work` — scratch crate for `cosmetica/src/image.rs`

Contract from `ARCHITECTURE.md`: bytes (PNG/WebP/GIF) -> RGBA frames stacked vertically.
Copy `src/image.rs` into `cosmetica/src/` (keep `pub mod image;` in `lib.rs`).

## API

```rust
pub struct Rgba { pub width: u32, pub height: u32, pub data: Vec<u8> } // RGBA8, top-down, non-premultiplied
pub struct Decoded { pub image: Rgba, pub frames: u32, pub delays_ms: Vec<u32> }
pub fn decode(bytes: &[u8]) -> Result<Decoded, String>;
pub fn frame_height(image_h: u32, frames: u32) -> u32;
pub fn effective_frames(api_frames: u32, decoded_frames: u32) -> u32;
pub fn frame_increment(api_frames: u32, decoded_frames: u32) -> u32;
pub fn normalize_cape(img: Rgba, frames: u32) -> (Rgba, u32);
```

## Rules implemented (Java citations are under `cosmetica-ref/cosmetica-core/.../core/`)

- **PNG is always one frame.** `readToPNG` returns PNG streams untouched with
  `frames = 1` (`api/texture/CosmeticaTexture.java:449-451`). The API's `frames`
  field is the tilesheet count: `effective_frames = api_frames * decoded_frames`
  and the animation step is `frame_increment` = 1 for a still file, `api_frames`
  for a truly animated one (`:159`, `:254-256`). So a 64x1024 "16 frames"
  accessory PNG decodes to one 64x1024 image and the caller slices it with
  `frame_height(1024, 16) == 64`.
- **WebP** canvas comes from `VP8X` (`util/VP8X.java:32-62`, `CosmeticaTexture.java:456-458`);
  each `ANMF` frame's rect, blend bit and dispose bit are composited onto one
  persistent canvas exactly like `:508-543` (blend off = clear the rect first;
  dispose = clear the rect after the frame is copied out). Animation frames are
  decoded individually by re-wrapping their own `ALPH`/`VP8 `/`VP8L` chunks in a
  minimal `VP8X` container, because `image-webp` only exposes its own composited
  canvas.
- **GIF** uses the logical screen as the canvas and the GIF dispose modes
  (keep / background / previous), which is what ImageIO's reader gives Java.
- Limits: `MAX_SIDE` 8192 px on either side of the stacked image, 64 MiB of RGBA,
  512 frames — all `Err`, never a panic.
- **Capes**: the Java core does no sizing (`impl/CapeTextureManager.java:66-75` only
  swaps the texture location; vanilla's `CapeLayer` draws whatever dimensions it
  gets). The rule that matters is the engine's `process_cape`
  (`sunrise-src/crates/sunrise-client-render/src/skins.rs:1032-1050`, tests at
  `:2267-2280`): 64x64 slot, a picture of at most 64x32 copied 1:1 into the
  top-left, anything bigger point-sampled down to 64x32. `normalize_cape` applies
  that per frame of a stacked tilesheet.

## testdata (read-only downloads, fetched 2026-12-01)

| file | source |
|---|---|
| `accessory_cross_16tiles.png` | `https://cdn.cosmetica.cc/assets/02e/02e3c5c5-b069-4d06-9690-485865e0aa43.png` ("flying cross", 16 frames, 64x1024) |
| `accessory_animated_thumb.webp` | `https://cdn.cosmetica.cc/assets/78a/78a84bb8-204c-445b-91f7-fcdfb3932a27.webp` (its thumbnail: animated WebP, 16 x 250 ms, 512x4096) |
| `accessory_still_thumb.webp` | `https://cdn.cosmetica.cc/assets/e90/e90852bf-43a8-41da-906e-67b72dae9127.webp` (static WebP 512x4096) |
| `icon_halo_170.png` | `https://cdn.cosmetica.cc/assets/ff5/ff505d53-04d6-4df3-b5fe-6d1d85bf4bb0.png` (Valoeghese's icon, 170x170) |
| `cape_external_notch_64x32.png` | `https://assets.namet.ag/e91/e91d0c9c-4ac4-435d-b35c-267db3784df6.png` (Notch's OptiFine cape, 64x32) |
| `cape_hd_128x64.png` | `https://cdn.cosmetica.cc/assets/5f9/5f9ae048-c2f3-4c58-9516-4a871a92d670.png` ("Top Hat Starter Cape", HD 128x64) |
| `cape_strip_6frames_128x384.png` | `https://cdn.cosmetica.cc/assets/387/387a08e2-af89-47da-abfe-3988ba1de9ac.png` ("Spring Droplets Starter Cape", 6 frames, 128x384) |
| `png_interlaced_rgba_8x8.png`, `png_interlaced_palette_8x8.png` | generated (ImageMagick `-interlace PNG`): Adam7 RGBA and 2-bit palette + tRNS |

URLs came from anonymous `GET https://api.cloaks.gg/players/valoeghese` and
`/players/Notch`, plus `POST https://api.cloaks.gg/search/cosmetics`.
Animated GIFs and the synthetic blend/dispose WebP are built in-test with the
`gif` and `image-webp` encoders.

## Verified

`CARGO_BUILD_JOBS=2 cargo test` — 18 tests pass; `cargo clippy --all-targets -- -D warnings` clean.
