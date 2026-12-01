//! Image decoding for Cosmetica assets: PNG, WebP and GIF bytes -> RGBA8.
//!
//! Port of `cc.cosmetica.core.api.texture.CosmeticaTexture` (cosmetica-core 26.3),
//! `readToPNG` in particular: PNG is used as-is, every other format is flattened
//! to a vertical strip of `canvasWidth x (canvasHeight * frames)` with the
//! per-frame blend/dispose rules applied on a persistent canvas.
//!
//! Conventions (ARCHITECTURE.md, "Shared geometry conventions"):
//! - `Rgba` is RGBA8, rows top to bottom, **non-premultiplied**.
//! - frames of an animated image are stacked **top to bottom**, so a frame is
//!   `frame_height(image.height, frames)` rows tall and the renderer maps
//!   `v' = (frame + v) / frames`.
//!
//! Format rules, with citations into
//! `cosmetica-ref/cosmetica-core/common/src/main/java/cc/cosmetica/core/`:
//!
//! - Magic sniffing picks PNG (`89 50 4e 47 0d 0a 1a 0a`, `:436-443`), then
//!   WebP (`RIFF....WEBP`), then GIF (`GIF87a`/`GIF89a`). Anything else is an
//!   error (`readToPNG` throws `IllegalArgumentException("No reader for input")`
//!   when ImageIO finds no reader, `:469-471`).
//! - **PNG is never treated as animated**: `readToPNG` returns the stream
//!   untouched with `frames = 1` (`:449-451`). A PNG that is really a tilesheet
//!   (the API's `frames` field, e.g. a 64x1024 "16 frames" accessory strip) is
//!   sliced by the *caller* using the API's frame count, because the file itself
//!   carries no frame metadata. Hence [`decode`] reports `frames = 1` for every
//!   PNG and [`effective_frames`] / [`frame_increment`] combine the API count
//!   with the file's true animation count exactly as `CosmeticaTexture` does.
//! - **WebP**: the canvas size comes from the `VP8X` header
//!   (`util/VP8X.java:32-62`, used at `CosmeticaTexture.java:456-458`), i.e.
//!   the animated canvas, not the first frame's rectangle. Every `ANMF` frame
//!   has its own rectangle, blend flag and dispose flag, and is composited onto
//!   one persistent canvas by the loop at `:508-543`.
//! - **GIF**: the logical screen is the canvas (`:488-489` falls back to the
//!   first frame's size when the reader gives no canvas dimensions, which is
//!   what ImageIO's GIF reader reports as the logical screen) and frames are
//!   composited with the GIF dispose modes (keep/background/previous).
//!
//! Ported cape normalisation lives in [`normalize_cape`].

use std::io::Cursor;

/// Largest accepted side of a decoded image, in pixels.
pub const MAX_SIDE: u32 = 32768;
/// Largest accepted RGBA buffer, in bytes (one stacked image).
pub const MAX_RGBA_BYTES: usize = 256 * 1024 * 1024;
/// Largest accepted frame count.
pub const MAX_FRAMES: u32 = 512;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
const GIF87A: [u8; 6] = *b"GIF87a";
const GIF89A: [u8; 6] = *b"GIF89a";

/// One RGBA8 image, rows top to bottom, non-premultiplied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` bytes.
    pub data: Vec<u8>,
}

impl Rgba {
    /// Wrap raw RGBA8 bytes, checking that the length matches the dimensions.
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self, String> {
        let want = rgba_len(width, height)?;
        if data.len() != want {
            return Err(format!(
                "rgba buffer is {} bytes, expected {want} for {width}x{height}",
                data.len()
            ));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// A fully transparent image.
    pub fn blank(width: u32, height: u32) -> Result<Self, String> {
        Ok(Self {
            width,
            height,
            data: vec![0; rgba_len(width, height)?],
        })
    }

    /// The pixel at `(x, y)`, if it is inside the image.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let i = (y as usize * self.width as usize + x as usize) * 4;
        let p = self.data.get(i..i + 4)?;
        Some([p[0], p[1], p[2], p[3]])
    }
}

/// A decoded image plus its animation frame count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// All frames stacked top to bottom: height is `frame_height * frames`.
    pub image: Rgba,
    /// Frame count; 1 for a still PNG/WebP/GIF.
    pub frames: u32,
    /// Per-frame durations in milliseconds, one per frame (all 0 for a still).
    ///
    /// Informational: Java animates at the API's `ticksPerFrame`
    /// (`CosmeticaTexture.java:274-276`), not at the file's own frame delays.
    pub delays_ms: Vec<u32>,
}

/// Decode PNG, WebP or GIF bytes into stacked RGBA8 frames.
///
/// Returns `Err` for unknown formats, corrupt data and images over the limits
/// ([`MAX_SIDE`], [`MAX_RGBA_BYTES`], [`MAX_FRAMES`]); never panics.
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    if bytes.len() >= 8 && bytes[..8] == PNG_MAGIC {
        decode_png(bytes)
    } else if bytes.len() >= 6 && (bytes[..6] == GIF87A || bytes[..6] == GIF89A) {
        decode_gif(bytes)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        decode_webp(bytes)
    } else {
        Err("unrecognised image format (not PNG, WebP or GIF)".to_owned())
    }
}

/// Rows per animation frame of a stacked image.
///
/// `CosmeticaTexture.java:277`: `frameHeight = currentFrames == 0 ? image.getHeight()
/// : image.getHeight() / currentFrames`.
pub fn frame_height(image_h: u32, frames: u32) -> u32 {
    image_h / frames.max(1)
}

/// Effective frame count of a loaded texture.
///
/// `CosmeticaTexture.java:159` and `:254-256`: a true animation multiplies the
/// tile count, `tilesheetFrames * trueFrames`.
pub fn effective_frames(api_frames: u32, decoded_frames: u32) -> u32 {
    api_frames.max(1) * decoded_frames.max(1)
}

/// Frame advance per animation step, in tiles.
///
/// `CosmeticaTexture.java:159` / `:254-256`: `trueFrames == 1 ? tilesheetIncrement
/// : tilesheetFrames` — a still file slices into `api_frames` tiles that advance
/// by one, while a truly animated file advances a whole tile sheet per step.
pub fn frame_increment(api_frames: u32, decoded_frames: u32) -> u32 {
    let api = api_frames.max(1);
    if decoded_frames.max(1) == 1 { 1 } else { api }
}

/// Normalise a cape (or elytra) image into the 64x64 slot Sunrise samples.
///
/// The Java 26.3 core does no cape sizing at all: `impl/CapeTextureManager.java:66-75`
/// only swaps the texture *location* handed to vanilla's `CapeLayer`/`WingsLayer`,
/// so a cape reaches the renderer with whatever dimensions the CDN served.
/// The sizing therefore belongs to the engine, and this is a line-for-line port of
/// `sunrise-src/crates/sunrise-client-render/src/skins.rs:1032-1050` (`process_cape`):
///
/// - the output slot is always 64x64, transparent outside the cape picture;
/// - a picture of at most 64x32 (a 64x32 vanilla cape, the legacy 22x17 cape, a
///   10x16 one) is copied 1:1 into the top-left corner, keeping its own size;
/// - anything larger (HD capes: 128x64, 512x256, 2048x1024) is point-sampled
///   down to exactly 64x32 (`sx = x * w / 64`, `sy = y * h / 32`);
/// - all frames of a stacked cape tilesheet are normalised independently, so the
///   result stays a tilesheet of `frames` 64x64 tiles.
///
/// `frames` is the number of tiles in `img` (`img.height / frames` rows each);
/// 0 is treated as 1. A height that is not divisible by `frames` is treated as a
/// single tile.
pub fn normalize_cape(img: Rgba, frames: u32) -> (Rgba, u32) {
    let frames = frames.max(1);
    let tile_h = if img.height.is_multiple_of(frames) {
        img.height / frames
    } else {
        0
    };
    if tile_h == 0 {
        return (normalize_cape_tile(&img), 1);
    }
    let mut out = Rgba {
        width: 64,
        height: 64 * frames,
        data: vec![0; 64 * 64 * 4 * frames as usize],
    };
    let tile_len = tile_h as usize * img.width as usize * 4;
    for f in 0..frames as usize {
        let start = f * tile_len;
        let Some(tile) = img.data.get(start..start + tile_len) else {
            break;
        };
        let dst = &mut out.data[f * 64 * 64 * 4..(f + 1) * 64 * 64 * 4];
        write_cape_slot(img.width, tile_h, tile, dst);
    }
    (out, frames)
}

fn normalize_cape_tile(img: &Rgba) -> Rgba {
    let mut out = Rgba {
        width: 64,
        height: 64,
        data: vec![0; 64 * 64 * 4],
    };
    write_cape_slot(img.width, img.height, &img.data, &mut out.data);
    out
}

/// `process_cape` (Sunrise `skins.rs:1040-1048`): 64x64 slot, 64x32 fit box.
fn write_cape_slot(w: u32, h: u32, src: &[u8], dst: &mut [u8]) {
    let (w, h) = (w as usize, h as usize);
    if w == 0 || h == 0 {
        return;
    }
    let (fit_w, fit_h) = if w <= 64 && h <= 32 { (w, h) } else { (64, 32) };
    for y in 0..fit_h {
        for x in 0..fit_w {
            let (sx, sy) = (x * w / fit_w, y * h / fit_h);
            let (s, d) = ((sy * w + sx) * 4, (y * 64 + x) * 4);
            if let (Some(from), Some(to)) = (src.get(s..s + 4), dst.get_mut(d..d + 4)) {
                to.copy_from_slice(from);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// limits
// ---------------------------------------------------------------------------

fn rgba_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 {
        return Err(format!("image is empty ({width}x{height})"));
    }
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!("image side {width}x{height} exceeds {MAX_SIDE} px"));
    }
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| format!("image {width}x{height} is too large"))?;
    if len > MAX_RGBA_BYTES {
        return Err(format!(
            "image {width}x{height} needs {len} RGBA bytes, over the {MAX_RGBA_BYTES} byte limit"
        ));
    }
    Ok(len)
}

fn check_frames(frames: u32) -> Result<(), String> {
    if frames > MAX_FRAMES {
        return Err(format!(
            "image has {frames} frames, over the {MAX_FRAMES} frame limit"
        ));
    }
    Ok(())
}

/// Validate a `canvas x frames` stack before allocating it.
fn check_stack(width: u32, frame_h: u32, frames: u32) -> Result<(), String> {
    let height = frame_h
        .checked_mul(frames)
        .ok_or_else(|| format!("{frames} frames of {frame_h} rows is too tall"))?;
    rgba_len(width, height)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

fn decode_png(bytes: &[u8]) -> Result<Decoded, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    // Palette -> RGB(A), grey < 8 bit -> 8 bit, tRNS -> alpha, 16 bit -> 8 bit
    // (high byte, as libpng's strip_16 does). Adam7 interlacing is handled by
    // the crate's `next_frame`.
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("png header: {e}"))?;
    let (info_w, info_h) = {
        let info = reader.info();
        (info.width, info.height)
    };
    rgba_len(info_w, info_h)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| format!("png {info_w}x{info_h} is too large"))?;
    if size > MAX_RGBA_BYTES {
        return Err(format!("png output buffer of {size} bytes is too large"));
    }
    let mut buf = vec![0u8; size];
    let frame = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("png data: {e}"))?;
    let (w, h) = (frame.width, frame.height);
    let data = buf
        .get(..frame.buffer_size())
        .ok_or_else(|| "png: short frame buffer".to_owned())?;
    let image = Rgba::new(w, h, to_rgba8(w, h, frame.color_type, data)?)?;
    Ok(Decoded {
        image,
        frames: 1,
        delays_ms: vec![0],
    })
}

fn to_rgba8(w: u32, h: u32, color: png::ColorType, src: &[u8]) -> Result<Vec<u8>, String> {
    use png::ColorType as Ct;
    let pixels = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| "png: image too large".to_owned())?;
    let channels = match color {
        Ct::Grayscale => 1,
        Ct::GrayscaleAlpha => 2,
        Ct::Rgb => 3,
        Ct::Rgba => 4,
        Ct::Indexed => return Err("png: palette was not expanded".to_owned()),
    };
    if src.len() < pixels * channels {
        return Err("png: pixel buffer is short".to_owned());
    }
    if channels == 4 {
        return Ok(src[..pixels * 4].to_vec());
    }
    let mut out = vec![0u8; pixels * 4];
    for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let s = &src[i * channels..i * channels + channels];
        match channels {
            1 => {
                px[0] = s[0];
                px[1] = s[0];
                px[2] = s[0];
                px[3] = 255;
            }
            2 => {
                px[0] = s[0];
                px[1] = s[0];
                px[2] = s[0];
                px[3] = s[1];
            }
            _ => {
                px[0] = s[0];
                px[1] = s[1];
                px[2] = s[2];
                px[3] = 255;
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// GIF
// ---------------------------------------------------------------------------

fn decode_gif(bytes: &[u8]) -> Result<Decoded, String> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut decoder = options
        .read_info(Cursor::new(bytes))
        .map_err(|e| format!("gif header: {e}"))?;
    let width = u32::from(decoder.width());
    let height = u32::from(decoder.height());
    rgba_len(width, height)?;

    let mut canvas = Rgba::blank(width, height)?.data;
    let mut saved = canvas.clone();
    let mut out = Vec::new();
    let mut delays = Vec::new();
    let mut frames = 0u32;
    // Rect and dispose method of the frame currently on the canvas.
    let mut pending: Option<(u32, u32, u32, u32, gif::DisposalMethod)> = None;

    loop {
        // Dispose the previous frame before drawing the next one (GIF spec: the
        // disposal applies to the frame that was just displayed).
        if let Some((x, y, w, h, dispose)) = pending.take() {
            match dispose {
                gif::DisposalMethod::Background => {
                    fill_rect(&mut canvas, width, height, Rect { x, y, w, h })
                }
                gif::DisposalMethod::Previous => canvas.copy_from_slice(&saved),
                gif::DisposalMethod::Any | gif::DisposalMethod::Keep => {}
            }
        }

        let Some(frame) = decoder
            .read_next_frame()
            .map_err(|e| format!("gif frame: {e}"))?
        else {
            break;
        };
        if frames >= MAX_FRAMES {
            return Err(format!("gif has more than {MAX_FRAMES} frames"));
        }
        let (fx, fy) = (u32::from(frame.left), u32::from(frame.top));
        let (fw, fh) = (u32::from(frame.width), u32::from(frame.height));
        saved.copy_from_slice(&canvas);
        blit_src_over(
            &mut canvas,
            width,
            height,
            Rect {
                x: fx,
                y: fy,
                w: fw,
                h: fh,
            },
            &frame.buffer,
        );
        frames += 1;
        // Refuse as soon as the stack passes the limits, before growing further.
        check_stack(width, height, frames)?;
        out.extend_from_slice(&canvas);
        delays.push(u32::from(frame.delay) * 10);
        pending = Some((fx, fy, fw, fh, frame.dispose));
    }

    if frames == 0 {
        return Err("gif has no frames".to_owned());
    }
    Ok(Decoded {
        image: Rgba::new(width, height * frames, out)?,
        frames,
        delays_ms: delays,
    })
}

// ---------------------------------------------------------------------------
// WebP
// ---------------------------------------------------------------------------

struct WebpFrame<'a> {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    duration_ms: u32,
    blend: bool,
    dispose: bool,
    /// The frame's own `ALPH`/`VP8 `/`VP8L` chunks, header and padding included.
    payload: &'a [u8],
}

fn decode_webp(bytes: &[u8]) -> Result<Decoded, String> {
    let chunks = riff_chunks(bytes)?;
    let canvas = chunks
        .iter()
        .find(|(fourcc, _)| fourcc == b"VP8X")
        .map(|(_, data)| vp8x_canvas(data))
        .transpose()?;
    let anmf: Vec<&[u8]> = chunks
        .iter()
        .filter(|(fourcc, _)| fourcc == b"ANMF")
        .map(|(_, data)| *data)
        .collect();

    if anmf.is_empty() {
        // Still image (simple `VP8 `/`VP8L`, or `VP8X` without animation).
        let (image, delays) = decode_webp_still(bytes)?;
        return Ok(Decoded {
            image,
            frames: 1,
            delays_ms: delays,
        });
    }

    let (cw, ch) = canvas.ok_or_else(|| "webp: animated image without a VP8X header".to_owned())?;
    rgba_len(cw, ch)?;
    check_frames(anmf.len() as u32)?;
    check_stack(cw, ch, anmf.len() as u32)?;

    // Java composites onto one persistent canvas (CosmeticaTexture.java:508-543).
    let mut canvas = Rgba::blank(cw, ch)?.data;
    let mut out = Vec::new();
    let mut delays = Vec::with_capacity(anmf.len());

    for chunk in &anmf {
        let frame = anmf_frame(chunk)?;
        if frame.width == 0 || frame.height == 0 {
            return Err("webp: empty animation frame".to_owned());
        }
        if frame.x + frame.width > cw || frame.y + frame.height > ch {
            return Err(format!(
                "webp: frame {}x{}+{},{} outside the {cw}x{ch} canvas",
                frame.width, frame.height, frame.x, frame.y
            ));
        }
        let pixels = decode_webp_frame(frame.payload, frame.width, frame.height)?;
        let rect = Rect {
            x: frame.x,
            y: frame.y,
            w: frame.width,
            h: frame.height,
        };
        if !frame.blend {
            // `AlphaComposite.Clear` over the frame rectangle (`:518-519`).
            fill_rect(&mut canvas, cw, ch, rect);
        }
        blit_src_over(&mut canvas, cw, ch, rect, &pixels);
        out.extend_from_slice(&canvas);
        delays.push(frame.duration_ms);
        if frame.dispose {
            fill_rect(&mut canvas, cw, ch, rect);
        }
    }

    let frames = anmf.len() as u32;
    Ok(Decoded {
        image: Rgba::new(cw, ch * frames, out)?,
        frames,
        delays_ms: delays,
    })
}

fn decode_webp_still(bytes: &[u8]) -> Result<(Rgba, Vec<u32>), String> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|e| format!("webp header: {e}"))?;
    let (w, h) = decoder.dimensions();
    rgba_len(w, h)?;
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| format!("webp {w}x{h} is too large"))?;
    let mut buf = vec![0u8; size];
    decoder
        .read_image(&mut buf)
        .map_err(|e| format!("webp data: {e}"))?;
    let rgba = if decoder.has_alpha() {
        Rgba::new(w, h, buf)?
    } else {
        Rgba::new(w, h, expand_rgb(&buf, (w as usize) * (h as usize))?)?
    };
    Ok((rgba, vec![0]))
}

/// Decode one `ANMF` payload as a standalone still WebP.
///
/// `image-webp` decodes still images (and composites animations), but does not
/// hand out raw per-frame pixels, so the frame's own bitstream is wrapped in a
/// minimal `VP8X` container carrying the frame's rectangle size. That is exactly
/// the frame twelve-monkeys returns to Java and Java composites at
/// `CosmeticaTexture.java:510-542`.
fn decode_webp_frame(payload: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
    let subs = chunk_list(payload, 0)?;
    let alpha = subs
        .iter()
        .any(|(fourcc, data)| fourcc == b"ALPH" || (fourcc == b"VP8L" && vp8l_has_alpha(data)));
    let still = wrap_still(payload, w, h, alpha);
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(&still))
        .map_err(|e| format!("webp frame header: {e}"))?;
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| format!("webp frame {w}x{h} is too large"))?;
    let mut buf = vec![0u8; size];
    decoder
        .read_image(&mut buf)
        .map_err(|e| format!("webp frame data: {e}"))?;
    if decoder.has_alpha() {
        Ok(buf)
    } else {
        expand_rgb(&buf, (w as usize) * (h as usize))
    }
}

/// Build `RIFF....WEBPVP8X` + the frame's `ALPH`/`VP8 `/`VP8L` chunks.
fn wrap_still(payload: &[u8], w: u32, h: u32, alpha: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(30 + payload.len());
    out.extend_from_slice(b"RIFF");
    let riff_size = 4 + 8 + 10 + payload.len();
    out.extend_from_slice(&(riff_size as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8X");
    out.extend_from_slice(&10u32.to_le_bytes());
    out.push(if alpha { 0x10 } else { 0 });
    out.extend_from_slice(&[0u8; 3]);
    out.extend_from_slice(&w.saturating_sub(1).to_le_bytes()[..3]);
    out.extend_from_slice(&h.saturating_sub(1).to_le_bytes()[..3]);
    out.extend_from_slice(payload);
    out
}

fn vp8l_has_alpha(data: &[u8]) -> bool {
    // 0x2f signature, then a LE u32 whose bit 28 is the alpha hint.
    data.len() > 5 && data[0] == 0x2f && data[4] & 0x10 != 0
}

fn vp8x_canvas(data: &[u8]) -> Result<(u32, u32), String> {
    // `VP8X.java:24-31`: width-1 at byte 4, height-1 at byte 7 of the payload
    // (bytes 24 and 27 of the file), little endian, 1-based.
    if data.len() < 10 {
        return Err("webp: short VP8X header".to_owned());
    }
    Ok((read_u24(&data[4..7]) + 1, read_u24(&data[7..10]) + 1))
}

fn anmf_frame(chunk: &[u8]) -> Result<WebpFrame<'_>, String> {
    if chunk.len() < 16 {
        return Err("webp: short ANMF frame header".to_owned());
    }
    let x = read_u24(&chunk[0..3]) * 2;
    let y = read_u24(&chunk[3..6]) * 2;
    let width = read_u24(&chunk[6..9]) + 1;
    let height = read_u24(&chunk[9..12]) + 1;
    let duration_ms = read_u24(&chunk[12..15]);
    let flags = chunk[15];
    Ok(WebpFrame {
        x,
        y,
        width,
        height,
        duration_ms,
        // bit 1: blending method, 0 = alpha blend, 1 = do not blend.
        blend: flags & 0b10 == 0,
        // bit 0: disposal, 1 = dispose to background.
        dispose: flags & 1 != 0,
        payload: &chunk[16..],
    })
}

fn read_u24(bytes: &[u8]) -> u32 {
    (bytes[0] as u32) | ((bytes[1] as u32) << 8) | ((bytes[2] as u32) << 16)
}

/// A WebP chunk list: `(fourcc, payload)` pairs.
type Chunks<'a> = Vec<([u8; 4], &'a [u8])>;

/// Every RIFF chunk of a WebP file.
fn riff_chunks(bytes: &[u8]) -> Result<Chunks<'_>, String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err("webp: not a RIFF/WEBP container".to_owned());
    }
    chunk_list(bytes, 12)
}

/// Chunks of a bare chunk list (the sub-chunks of an `ANMF` frame have no
/// RIFF/WEBP preamble of their own).
fn chunk_list(bytes: &[u8], start: usize) -> Result<Chunks<'_>, String> {
    let mut chunks = Vec::new();
    let mut pos = start;
    while pos + 8 <= bytes.len() {
        let mut fourcc = [0u8; 4];
        fourcc.copy_from_slice(&bytes[pos..pos + 4]);
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let start = pos + 8;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "webp: truncated chunk".to_owned())?;
        chunks.push((fourcc, &bytes[start..end]));
        pos = end + (size & 1);
    }
    if chunks.is_empty() {
        return Err("webp: no chunks".to_owned());
    }
    Ok(chunks)
}

// ---------------------------------------------------------------------------
// pixel helpers
// ---------------------------------------------------------------------------

fn expand_rgb(rgb: &[u8], pixels: usize) -> Result<Vec<u8>, String> {
    if rgb.len() < pixels * 3 {
        return Err("webp: pixel buffer is short".to_owned());
    }
    let mut out = vec![0u8; pixels * 4];
    for (dst, src) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rgb.as_chunks::<3>().0)
    {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
        dst[3] = 255;
    }
    Ok(out)
}

/// A rectangle of the animation canvas, in pixels.
#[derive(Clone, Copy, Debug)]
struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

/// `AlphaComposite.Clear` over a rectangle (`CosmeticaTexture.java:518-519`): to
/// fully transparent, not to a background colour.
fn fill_rect(canvas: &mut [u8], cw: u32, ch: u32, rect: Rect) {
    let x0 = rect.x.min(cw);
    let y0 = rect.y.min(ch);
    let w = rect.w.min(cw - x0);
    let h = rect.h.min(ch - y0);
    for row in y0..y0 + h {
        let start = (row as usize * cw as usize + x0 as usize) * 4;
        let end = start + w as usize * 4;
        if let Some(slice) = canvas.get_mut(start..end) {
            slice.fill(0);
        }
    }
}

/// Draw `src` (RGBA, `rect.w x rect.h`) at `(rect.x, rect.y)` with source-over
/// blending (`Graphics.drawImage` under `AlphaComposite.SrcOver`, `:516-522`),
/// clipped to the canvas. Non-premultiplied samples in and out.
fn blit_src_over(dst: &mut [u8], dw: u32, dh: u32, rect: Rect, src: &[u8]) {
    let (fw, fh) = (rect.w, rect.h);
    let x0 = rect.x.min(dw);
    let y0 = rect.y.min(dh);
    let w = fw.min(dw - x0);
    let h = fh.min(dh - y0);
    for row in 0..h {
        for col in 0..w {
            let s = ((row as usize * fw as usize) + col as usize) * 4;
            let d = (((y0 + row) as usize * dw as usize) + (x0 + col) as usize) * 4;
            let (Some(sp), Some(dp)) = (src.get(s..s + 4), dst.get_mut(d..d + 4)) else {
                return;
            };
            let out = blend_px([sp[0], sp[1], sp[2], sp[3]], [dp[0], dp[1], dp[2], dp[3]]);
            dp.copy_from_slice(&out);
        }
    }
}

fn blend_px(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let da = u32::from(dst[3]);
    let out_a = sa + da * (255 - sa) / 255;
    if out_a == 0 {
        return [0, 0, 0, 0];
    }
    let mut out = [0u8; 4];
    for c in 0..3 {
        let num = u32::from(src[c]) * sa * 255 + u32::from(dst[c]) * da * (255 - sa);
        out[c] = (num / (out_a * 255)) as u8;
    }
    out[3] = out_a as u8;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn td(name: &str) -> &'static [u8] {
        match name {
            "cross" => include_bytes!("../../testdata/accessory_cross_16tiles.png"),
            "anim_thumb" => include_bytes!("../../testdata/accessory_animated_thumb.webp"),
            "still_thumb" => include_bytes!("../../testdata/accessory_still_thumb.webp"),
            "icon" => include_bytes!("../../testdata/icon_halo_170.png"),
            "notch_cape" => include_bytes!("../../testdata/cape_external_notch_64x32.png"),
            "hd_cape" => include_bytes!("../../testdata/cape_hd_128x64.png"),
            "cape_strip" => include_bytes!("../../testdata/cape_strip_6frames_128x384.png"),
            "interlaced_rgba" => include_bytes!("../../testdata/png_interlaced_rgba_8x8.png"),
            "interlaced_palette" => include_bytes!("../../testdata/png_interlaced_palette_8x8.png"),
            _ => panic!("unknown fixture {name}"),
        }
    }

    fn px(img: &Rgba, x: u32, y: u32) -> [u8; 4] {
        img.pixel(x, y).expect("pixel inside image")
    }

    #[test]
    fn png_accessory_strip_is_a_single_frame() {
        // 64x1024 PNG strip of the API's 16-frame "flying cross" accessory:
        // the file is a PNG, so `readToPNG` returns frames = 1 (:449-451) and the
        // API frame count does the slicing.
        let d = decode(td("cross")).expect("decode accessory strip");
        assert_eq!((d.image.width, d.image.height), (64, 1024));
        assert_eq!(d.frames, 1);
        assert_eq!(d.delays_ms, vec![0]);
        assert_eq!(frame_height(d.image.height, 16), 64);
        assert_eq!(px(&d.image, 48, 1), [255, 255, 255, 255]);
        assert_eq!(px(&d.image, 0, 0), [0, 0, 0, 0]);
        // tile 5 of the strip is still inside the image
        assert!(d.image.pixel(48, 1 + 5 * 64).is_some());
    }

    #[test]
    fn png_icon_is_rgba_at_native_size() {
        let d = decode(td("icon")).expect("decode icon");
        assert_eq!((d.image.width, d.image.height), (170, 170));
        assert_eq!(d.frames, 1);
        assert_eq!(px(&d.image, 64, 50), [238, 185, 26, 255]);
        assert_eq!(px(&d.image, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn png_grey_16_bit_and_grey_alpha_expand_to_rgba() {
        // 16-bit greyscale: 0xffff -> white, 0x0000 -> black, 0x8000 -> 0x80.
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 3, 1);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Sixteen);
            let mut w = enc.write_header().expect("png header");
            let mut raw = Vec::new();
            for v in [0xffffu16, 0x0000, 0x8000] {
                raw.extend_from_slice(&v.to_be_bytes());
            }
            w.write_image_data(&raw).expect("png data");
            w.finish().expect("png finish");
        }
        let d = decode(&out).expect("decode 16-bit grey");
        assert_eq!((d.image.width, d.image.height), (3, 1));
        assert_eq!(px(&d.image, 0, 0), [255, 255, 255, 255]);
        assert_eq!(px(&d.image, 1, 0), [0, 0, 0, 255]);
        assert_eq!(px(&d.image, 2, 0), [0x80, 0x80, 0x80, 255]);

        // 8-bit grey+alpha.
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 2, 1);
            enc.set_color(png::ColorType::GrayscaleAlpha);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[10, 128, 20, 0]).expect("png data");
            w.finish().expect("png finish");
        }
        let d = decode(&out).expect("decode grey alpha");
        assert_eq!(px(&d.image, 0, 0), [10, 10, 10, 128]);
        assert_eq!(px(&d.image, 1, 0), [20, 20, 20, 0]);
    }

    #[test]
    fn png_palette_and_trns_expand_to_rgba() {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 3, 1);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(vec![255, 0, 0, 0, 255, 0, 0, 0, 255]);
            enc.set_trns(vec![255u8, 128, 0]);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[0, 1, 2]).expect("png data");
            w.finish().expect("png finish");
        }
        let d = decode(&out).expect("decode palette png");
        assert_eq!(px(&d.image, 0, 0), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 1, 0), [0, 255, 0, 128]);
        assert_eq!(px(&d.image, 2, 0), [0, 0, 255, 0]);
    }

    #[test]
    fn png_interlaced_decodes_the_whole_image() {
        let d = decode(td("interlaced_rgba")).expect("decode interlaced rgba");
        assert_eq!((d.image.width, d.image.height), (8, 8));
        assert_eq!(px(&d.image, 0, 0), [0, 0, 0x40, 255]);
        assert_eq!(px(&d.image, 3, 5), [90, 150, 0x40, 191]);
        assert_eq!(px(&d.image, 7, 7), [210, 210, 0x40, 143]);

        // 2-bit palette + tRNS, Adam7: index (x+y)%4 -> red/green/blue/yellow,
        // with transparency 255/255/128/0.
        let d = decode(td("interlaced_palette")).expect("decode interlaced palette");
        assert_eq!(px(&d.image, 0, 0), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 1, 0), [0, 255, 0, 255]);
        assert_eq!(px(&d.image, 3, 5), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 7, 7), [0, 0, 255, 128]);
    }

    struct TestFrame {
        left: u16,
        top: u16,
        w: u16,
        h: u16,
        pixels: Vec<u8>,
        dispose: gif::DisposalMethod,
        transparent: Option<u8>,
    }

    // Palette: 0 red, 1 green, 2 blue, 3 white.
    const GIF_PALETTE: [u8; 12] = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];

    fn gif(frames: &[TestFrame], w: u16, h: u16) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = gif::Encoder::new(&mut out, w, h, &GIF_PALETTE).expect("gif encoder");
            for f in frames {
                let mut frame = gif::Frame::from_palette_pixels(
                    f.w,
                    f.h,
                    f.pixels.clone(),
                    GIF_PALETTE.to_vec(),
                    f.transparent,
                );
                frame.left = f.left;
                frame.top = f.top;
                frame.delay = 10; // 100 ms
                frame.dispose = f.dispose;
                enc.write_frame(&frame).expect("gif frame");
            }
        }
        out
    }

    #[test]
    fn gif_dispose_modes_composite_like_the_java_canvas() {
        // 4x4: red background; a green pixel (1,1) disposed to background; a blue
        // pixel (2,2) disposed to previous; a white pixel (0,0).
        let bytes = gif(
            &[
                TestFrame {
                    left: 0,
                    top: 0,
                    w: 4,
                    h: 4,
                    pixels: vec![0; 16],
                    dispose: gif::DisposalMethod::Keep,
                    transparent: None,
                },
                TestFrame {
                    left: 1,
                    top: 1,
                    w: 1,
                    h: 1,
                    pixels: vec![1],
                    dispose: gif::DisposalMethod::Background,
                    transparent: None,
                },
                TestFrame {
                    left: 2,
                    top: 2,
                    w: 1,
                    h: 1,
                    pixels: vec![2],
                    dispose: gif::DisposalMethod::Previous,
                    transparent: None,
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    w: 1,
                    h: 1,
                    pixels: vec![3],
                    dispose: gif::DisposalMethod::Any,
                    transparent: None,
                },
            ],
            4,
            4,
        );
        let d = decode(&bytes).expect("decode animated gif");
        assert_eq!((d.image.width, d.image.height), (4, 16));
        assert_eq!(d.frames, 4);
        assert_eq!(d.delays_ms, vec![100, 100, 100, 100]);
        assert_eq!(frame_height(d.image.height, d.frames), 4);

        let f = |n: u32| n * 4;
        // frame 0: all red
        assert_eq!(px(&d.image, 1, f(0) + 1), [255, 0, 0, 255]);
        // frame 1: green at (1,1)
        assert_eq!(px(&d.image, 1, f(1) + 1), [0, 255, 0, 255]);
        // frame 2: (1,1) disposed to background, blue at (2,2)
        assert_eq!(px(&d.image, 1, f(2) + 1), [0, 0, 0, 0]);
        assert_eq!(px(&d.image, 2, f(2) + 2), [0, 0, 255, 255]);
        // frame 3: the Previous disposal of frame 2 restored the canvas to its
        // state after frame 1's disposal (blue gone, (1,1) still clear), then the
        // white pixel is drawn at (0,0).
        assert_eq!(px(&d.image, 0, f(3)), [255, 255, 255, 255]);
        assert_eq!(px(&d.image, 1, f(3) + 1), [0, 0, 0, 0]);
        assert_eq!(px(&d.image, 2, f(3) + 2), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 3, f(3) + 3), [255, 0, 0, 255]);
    }

    #[test]
    fn gif_transparency_is_not_drawn() {
        let bytes = gif(
            &[
                TestFrame {
                    left: 0,
                    top: 0,
                    w: 2,
                    h: 1,
                    pixels: vec![0, 1],
                    dispose: gif::DisposalMethod::Keep,
                    transparent: None,
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    w: 1,
                    h: 1,
                    pixels: vec![1],
                    dispose: gif::DisposalMethod::Keep,
                    transparent: Some(1),
                },
            ],
            2,
            1,
        );
        let d = decode(&bytes).expect("decode gif");
        assert_eq!(d.frames, 2);
        // the transparent green pixel leaves the red one alone
        assert_eq!(px(&d.image, 0, 1), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 1, 1), [0, 255, 0, 255]);
    }

    #[test]
    fn gif_frame_limit_is_enforced() {
        let frames: Vec<TestFrame> = (0..MAX_FRAMES + 1)
            .map(|_| TestFrame {
                left: 0,
                top: 0,
                w: 1,
                h: 1,
                pixels: vec![0],
                dispose: gif::DisposalMethod::Keep,
                transparent: None,
            })
            .collect();
        let bytes = gif(&frames, 1, 1);
        let err = decode(&bytes).expect_err("513 frames must be refused");
        assert!(err.contains("frames"), "{err}");
    }

    #[test]
    fn webp_still_thumbnail_decodes_at_canvas_size() {
        let d = decode(td("still_thumb")).expect("decode still webp");
        assert_eq!((d.image.width, d.image.height), (512, 4096));
        assert_eq!(d.frames, 1);
        assert_eq!(d.delays_ms, vec![0]);
        assert_eq!(px(&d.image, 286, 160), [103, 89, 78, 255]);
        assert_eq!(px(&d.image, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn webp_animated_thumbnail_header_is_read() {
        // Real 16-frame animated thumbnail of the "flying cross" accessory.
        let chunks = riff_chunks(td("anim_thumb")).expect("riff chunks");
        let canvas = chunks
            .iter()
            .find(|(fourcc, _)| fourcc == b"VP8X")
            .map(|(_, data)| vp8x_canvas(data).expect("vp8x"))
            .expect("vp8x present");
        assert_eq!(canvas, (512, 4096));
        let frames: Vec<WebpFrame<'_>> = chunks
            .iter()
            .filter(|(fourcc, _)| fourcc == b"ANMF")
            .map(|(_, data)| anmf_frame(data).expect("anmf"))
            .collect();
        assert_eq!(frames.len(), 16);
        assert!(frames.iter().all(|f| f.duration_ms == 250));
        assert_eq!((frames[0].x, frames[0].y), (114, 182));

        // 16 frames of 4096 rows would stack to 65536 rows: over the side limit,
        // so `decode` refuses instead of allocating 128 MiB.
        let err = decode(td("anim_thumb")).expect_err("must be refused by the limits");
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn webp_animated_frames_composite_with_blend_and_dispose() {
        // Hand-built animated WebP: the per-frame flag bits and the canvas rules
        // of `CosmeticaTexture.java:508-543`.
        let mut f0 = vec![0u8; 4 * 4 * 4]; // red, opaque, full canvas
        for p in f0.as_chunks_mut::<4>().0.iter_mut() {
            p.copy_from_slice(&[255, 0, 0, 255]);
        }
        let mut f1 = vec![0u8; 2 * 2 * 4]; // green 2x2 at (2,2), dispose to background
        for p in f1.as_chunks_mut::<4>().0.iter_mut() {
            p.copy_from_slice(&[0, 255, 0, 255]);
        }
        let f2 = [0u8, 0, 255, 128]; // half-transparent blue 1x1 at (0,0), blended

        let bytes = animated_webp(
            4,
            4,
            &[
                AnimFrame {
                    x: 0,
                    y: 0,
                    w: 4,
                    h: 4,
                    duration_ms: 40,
                    flags: 0b10,
                    pixels: f0,
                },
                AnimFrame {
                    x: 2,
                    y: 2,
                    w: 2,
                    h: 2,
                    duration_ms: 80,
                    flags: 0b11,
                    pixels: f1,
                },
                AnimFrame {
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                    duration_ms: 120,
                    flags: 0b00,
                    pixels: f2.to_vec(),
                },
            ],
        );
        let d = decode(&bytes).expect("decode synthetic animated webp");
        assert_eq!((d.image.width, d.image.height), (4, 12));
        assert_eq!(d.frames, 3);
        assert_eq!(d.delays_ms, vec![40, 80, 120]);

        let f = |n: u32| n * 4;
        assert_eq!(px(&d.image, 0, f(0)), [255, 0, 0, 255]);
        assert_eq!(px(&d.image, 3, f(0) + 3), [255, 0, 0, 255]);
        // frame 1: green square drawn at its rectangle
        assert_eq!(px(&d.image, 2, f(1) + 2), [0, 255, 0, 255]);
        assert_eq!(px(&d.image, 1, f(1) + 1), [255, 0, 0, 255]);
        // frame 2: frame 1 disposed to background, then blue blended over red
        assert_eq!(px(&d.image, 2, f(2) + 2), [0, 0, 0, 0]);
        let blended = px(&d.image, 0, f(2));
        // half-transparent blue over opaque red: source-over keeps ~127 of the
        // red and adds ~128 of blue (Java's AlphaComposite.SrcOver).
        assert_eq!(blended[3], 255);
        assert!((blended[2] as i32 - 128).abs() <= 2, "{blended:?}");
        assert!((blended[0] as i32 - 127).abs() <= 2, "{blended:?}");
    }

    #[test]
    fn webp_lossy_alpha_frame_decodes_like_libwebp() {
        // The real animated thumbnail's frames are `ALPH` + lossy `VP8 ` sub-chunks;
        // decode frame 0 on its own, the way Java hands twelve-monkeys' frame image
        // to the compositor.
        let chunks = riff_chunks(td("anim_thumb")).expect("riff chunks");
        let frame = chunks
            .iter()
            .filter(|(fourcc, _)| fourcc == b"ANMF")
            .map(|(_, data)| anmf_frame(data).expect("anmf"))
            .next()
            .expect("a frame");
        assert_eq!((frame.width, frame.height), (281, 3761));
        let pixels = decode_webp_frame(frame.payload, frame.width, frame.height).expect("frame 0");
        assert_eq!(pixels.len(), 281 * 3761 * 4);
        let at = |x: usize, y: usize| {
            let i = (y * 281 + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        assert_eq!(at(0, 0)[3], 0);
        // (136,1) and (137,1) as libwebp/Pillow decode them.
        let a = at(136, 1);
        assert_eq!(a[3], 255);
        assert!((a[0] as i32 - 242).abs() <= 4, "{a:?}");
        assert_eq!(at(137, 1)[3], 64);
        // The frame is not blank.
        let opaque = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255)
            .count();
        assert!(opaque > 1000, "{opaque} opaque pixels");
    }

    /// One hand-built animation frame: rectangle, duration, flag byte, pixels.
    struct AnimFrame {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        duration_ms: u32,
        flags: u8,
        pixels: Vec<u8>,
    }

    /// Build an animated WebP out of lossless still frames.
    fn animated_webp(w: u32, h: u32, frames: &[AnimFrame]) -> Vec<u8> {
        let mut body = Vec::new();
        // VP8X: animation + alpha.
        let mut vp8x = vec![0x12, 0, 0, 0];
        vp8x.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        vp8x.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        push_chunk(&mut body, b"VP8X", &vp8x);
        // ANIM: transparent background, loop forever.
        push_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);
        for f in frames {
            let mut payload = Vec::new();
            payload.extend_from_slice(&(f.x / 2).to_le_bytes()[..3]);
            payload.extend_from_slice(&(f.y / 2).to_le_bytes()[..3]);
            payload.extend_from_slice(&(f.w - 1).to_le_bytes()[..3]);
            payload.extend_from_slice(&(f.h - 1).to_le_bytes()[..3]);
            payload.extend_from_slice(&f.duration_ms.to_le_bytes()[..3]);
            payload.push(f.flags);
            payload.extend_from_slice(&still_chunk(&f.pixels, f.w, f.h));
            push_chunk(&mut body, b"ANMF", &payload);
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    fn push_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }

    /// A frame's own `VP8L` chunk (header, payload and padding).
    fn still_chunk(pixels: &[u8], w: u32, h: u32) -> Vec<u8> {
        let mut still = Vec::new();
        image_webp::WebPEncoder::new(&mut still)
            .encode(pixels, w, h, image_webp::ColorType::Rgba8)
            .expect("webp encode");
        still[12..].to_vec()
    }

    #[test]
    fn bad_input_is_an_error_not_a_panic() {
        assert!(decode(b"").is_err());
        assert!(decode(b"not an image at all").is_err());
        assert!(decode(&PNG_MAGIC).is_err());
        // truncated PNG
        let png = td("cross");
        assert!(decode(&png[..png.len() / 3]).is_err());
        // truncated webp
        let webp = td("still_thumb");
        assert!(decode(&webp[..64]).is_err());
    }

    #[test]
    fn side_limit_is_enforced() {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, MAX_SIDE + 1, 1);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&vec![0u8; (MAX_SIDE + 1) as usize])
                .expect("png data");
            w.finish().expect("png finish");
        }
        let err = decode(&out).expect_err("8193 px must be refused");
        assert!(err.contains("exceeds"), "{err}");
        // The RGBA byte limit binds before the side limit on square images.
        assert!(rgba_len(MAX_SIDE, MAX_SIDE).is_err());
        assert!(rgba_len(4096, 4096).is_ok());
    }

    #[test]
    fn frame_counts_and_advance_match_the_java() {
        // `CosmeticaTexture.java:159`, `:254-256`.
        assert_eq!(effective_frames(16, 1), 16);
        assert_eq!(effective_frames(16, 3), 48);
        assert_eq!(effective_frames(1, 6), 6);
        assert_eq!(frame_increment(16, 1), 1);
        assert_eq!(frame_increment(16, 3), 16);
        assert_eq!(frame_increment(1, 6), 1);
        // frame height
        assert_eq!(frame_height(1024, 16), 64);
        assert_eq!(frame_height(100, 0), 100);
        assert_eq!(frame_height(10, 3), 3);
    }

    #[test]
    fn normalize_cape_matches_the_engine_slot_rules() {
        // Sunrise `skins.rs:2267-2280`.
        let legacy = Rgba::new(22, 17, vec![7; 22 * 17 * 4]).expect("legacy cape");
        let (out, frames) = normalize_cape(legacy, 1);
        assert_eq!(frames, 1);
        assert_eq!((out.width, out.height), (64, 64));
        assert_eq!(px(&out, 21, 16), [7, 7, 7, 7]);
        assert_eq!(px(&out, 22, 16), [0, 0, 0, 0]);

        let mut hd = vec![0u8; 128 * 64 * 4];
        hd[(62 * 128 + 126) * 4] = 9;
        let (out, _) = normalize_cape(Rgba::new(128, 64, hd).expect("hd cape"), 1);
        assert_eq!(px(&out, 63, 31), [9, 0, 0, 0]);
        assert_eq!(px(&out, 0, 32), [0, 0, 0, 0]);
    }

    #[test]
    fn normalize_cape_on_real_capes() {
        // 64x32 external cape (Notch, via api.cloaks.gg): copied into the top
        // half, bottom half transparent.
        let d = decode(td("notch_cape")).expect("decode notch cape");
        assert_eq!((d.image.width, d.image.height), (64, 32));
        let (out, frames) = normalize_cape(d.image, 1);
        assert_eq!(frames, 1);
        assert_eq!((out.width, out.height), (64, 64));
        assert_eq!(px(&out, 1, 1), [133, 44, 44, 255]);
        assert_eq!(px(&out, 0, 32), [0, 0, 0, 0]);
        assert_eq!(px(&out, 63, 63), [0, 0, 0, 0]);

        // HD 128x64 cape: point-sampled to 64x32 (sx = x*2, sy = y*2).
        let d = decode(td("hd_cape")).expect("decode hd cape");
        let (out, _) = normalize_cape(d.image.clone(), 1);
        assert_eq!((out.width, out.height), (64, 64));
        assert_eq!(px(&out, 1, 0), px(&d.image, 2, 0));
        assert_eq!(px(&out, 1, 0), [129, 151, 150, 255]);
        assert_eq!(px(&out, 0, 32), [0, 0, 0, 0]);

        // 6-frame animated cape strip: 6 independent 64x64 tiles.
        let d = decode(td("cape_strip")).expect("decode cape strip");
        assert_eq!((d.image.width, d.image.height), (128, 384));
        assert_eq!(frame_height(d.image.height, 6), 64);
        let (out, frames) = normalize_cape(d.image.clone(), 6);
        assert_eq!(frames, 6);
        assert_eq!((out.width, out.height), (64, 64 * 6));
        for tile in 0..6u32 {
            assert_eq!(px(&out, 5, tile * 64 + 5), px(&d.image, 10, tile * 64 + 10));
        }
        // a 128x64 cape frame is over the 64x32 box and gets sampled down
        assert_eq!(px(&out, 63, 31), px(&d.image, 126, 62));
    }

    #[test]
    fn normalize_cape_handles_odd_frame_counts() {
        // height not divisible by frames -> treat as one tile
        let img = Rgba::new(64, 32, vec![1; 64 * 32 * 4]).expect("cape");
        let (out, frames) = normalize_cape(img, 3);
        assert_eq!(frames, 1);
        assert_eq!((out.width, out.height), (64, 64));
        assert_eq!(px(&out, 0, 0), [1, 1, 1, 1]);
        // frames = 0 behaves like 1
        let img = Rgba::new(64, 32, vec![2; 64 * 32 * 4]).expect("cape");
        let (out, frames) = normalize_cape(img, 0);
        assert_eq!(frames, 1);
        assert_eq!(px(&out, 63, 31), [2, 2, 2, 2]);
    }
}

/// Lay out a cape tilesheet for drawing with 64x32-layout unit UVs, keeping HD pixels.
///
/// Cosmetica hands its cape texture to vanilla's `CapeLayer`, whose UVs are fractions of the
/// texture, so a 128x64 or 512x256 cape draws at full resolution. Here:
/// - a frame narrower than 64 px (the legacy 22x17 cape) is copied into a 64x32 frame, top-left;
/// - a square frame (a 64x64 skin-style slot) keeps its pixels and `v_scale` is 0.5, so only its
///   top half (the cape layout) is sampled;
/// - anything else (64x32, 128x64, ...) is used as it is.
///
/// Returns the image, its frame count and the factor to multiply 64x32-layout `v`s by.
pub fn cape_layout(img: Rgba, frames: u32) -> (Rgba, u32, f32) {
    let frames = frames.max(1);
    let frames = if img.height % frames == 0 { frames } else { 1 };
    let fh = img.height / frames;
    if img.width < 64 {
        let mut out = Rgba { width: 64, height: 32 * frames, data: vec![0; 64 * 32 * 4 * frames as usize] };
        for f in 0..frames {
            for y in 0..fh.min(32) {
                for x in 0..img.width {
                    let src = (((f * fh + y) * img.width + x) * 4) as usize;
                    let dst = (((f * 32 + y) * 64 + x) * 4) as usize;
                    out.data[dst..dst + 4].copy_from_slice(&img.data[src..src + 4]);
                }
            }
        }
        return (out, frames, 1.0);
    }
    let v_scale = if fh == img.width { 0.5 } else { 1.0 };
    (img, frames, v_scale)
}

#[cfg(test)]
mod cape_layout_tests {
    use super::*;

    #[test]
    fn legacy_cape_is_padded_and_hd_is_kept() {
        let small = Rgba { width: 22, height: 17, data: vec![255; 22 * 17 * 4] };
        let (out, frames, v) = cape_layout(small, 1);
        assert_eq!((out.width, out.height, frames, v), (64, 32, 1, 1.0));
        assert_eq!(out.data[(16 * 64 + 21) * 4], 255);
        assert_eq!(out.data[(16 * 64 + 22) * 4], 0);
        let hd = Rgba { width: 128, height: 64 * 3, data: vec![0; 128 * 192 * 4] };
        let (out, frames, v) = cape_layout(hd, 3);
        assert_eq!((out.width, out.height, frames, v), (128, 192, 3, 1.0));
        let slot = Rgba { width: 64, height: 64, data: vec![0; 64 * 64 * 4] };
        assert_eq!(cape_layout(slot, 1).2, 0.5);
    }
}

/// Shrink `img` by the smallest whole factor that brings its width to at most `max_width`,
/// averaging each `f x f` block (alpha-weighted, so transparent texels don't darken edges).
/// Heights stay divisible per frame because the factor divides both sides' tile grids when the
/// caller passes frame-aligned images (a factor that does not divide the height is lowered).
pub fn downscale_to_width(img: Rgba, max_width: u32, frames: u32) -> Rgba {
    if img.width <= max_width || max_width == 0 {
        return img;
    }
    let frames = frames.max(1);
    let frame_h = (img.height / frames).max(1);
    let mut f = img.width.div_ceil(max_width);
    while f > 1 && (img.width % f != 0 || frame_h % f != 0) {
        f -= 1;
    }
    if f <= 1 {
        return img;
    }
    let (w, h) = (img.width / f, img.height / f);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b, mut a) = (0u64, 0u64, 0u64, 0u64);
            for dy in 0..f {
                let row = ((y * f + dy) * img.width + x * f) as usize * 4;
                for dx in 0..f as usize {
                    let p = &img.data[row + dx * 4..row + dx * 4 + 4];
                    let pa = p[3] as u64;
                    r += p[0] as u64 * pa;
                    g += p[1] as u64 * pa;
                    b += p[2] as u64 * pa;
                    a += pa;
                }
            }
            let n = (f * f) as u64;
            let o = ((y * w + x) * 4) as usize;
            if a > 0 {
                out[o] = (r / a) as u8;
                out[o + 1] = (g / a) as u8;
                out[o + 2] = (b / a) as u8;
            }
            out[o + 3] = (a / n) as u8;
        }
    }
    Rgba { width: w, height: h, data: out }
}

#[cfg(test)]
mod downscale_tests {
    use super::*;

    #[test]
    fn huge_animated_cape_shrinks_by_a_whole_factor_per_frame() {
        // 10 square 2048 frames (a real Cosmetica cape is 2048x20480).
        let img = Rgba { width: 2048, height: 20480, data: vec![200; 2048 * 20480 * 4] };
        let out = downscale_to_width(img, 512, 10);
        assert_eq!((out.width, out.height), (512, 5120));
        assert_eq!(out.data[0..4], [200, 200, 200, 200]);
    }

    #[test]
    fn small_images_are_untouched_and_transparent_texels_do_not_darken() {
        let img = Rgba { width: 4, height: 2, data: vec![255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0, 0, 0] };
        let out = downscale_to_width(img.clone(), 4, 1);
        assert_eq!(out.width, 4);
        let out = downscale_to_width(img, 2, 1);
        assert_eq!((out.width, out.height), (2, 1));
        assert_eq!(&out.data[0..4], &[255, 0, 0, 127]);
    }
}


/// Java's UI thumbnails (`CosmeticEntry.getOrCreateThumb`, wardrobe/wheel outfit tiles) are built
/// with `.frames(8, …).ignoreTilesheet(true)`: every thumbnail frame is a strip of 8 turntable
/// views and only the first view is shown (`heightDivider` 8). Keep the top `1/divider` of each of
/// the `frames` stacked frames. A frame shorter than `divider` rows is kept whole.
pub fn crop_tile_strips(img: Rgba, frames: u32, divider: u32) -> Rgba {
    let frames = frames.max(1);
    let divider = divider.max(1);
    let frame_h = img.height / frames;
    let tile_h = frame_h / divider;
    if divider == 1 || tile_h == 0 || frame_h * frames != img.height {
        return img;
    }
    let row = img.width as usize * 4;
    let mut data = Vec::with_capacity(row * (tile_h * frames) as usize);
    for f in 0..frames {
        let start = (f * frame_h) as usize * row;
        data.extend_from_slice(&img.data[start..start + tile_h as usize * row]);
    }
    Rgba { width: img.width, height: tile_h * frames, data }
}

/// Is `url` one of the UI thumbnail URLs (Java asks the CDN for `?width=136` / `?width=276`)?
pub fn is_ui_thumbnail(url: &str) -> bool {
    url.contains("?width=")
}

#[cfg(test)]
mod tile_strip_tests {
    use super::*;

    fn strip(w: u32, h: u32) -> Rgba {
        let mut data = Vec::new();
        for y in 0..h {
            for _ in 0..w {
                data.extend_from_slice(&[y as u8, 0, 0, 255]);
            }
        }
        Rgba { width: w, height: h, data }
    }

    #[test]
    fn keeps_the_first_view_of_each_frame() {
        // 2 animation frames, each an 8-view strip of 2x2 tiles: 2x32 in all.
        let out = crop_tile_strips(strip(2, 32), 2, 8);
        assert_eq!((out.width, out.height), (2, 4));
        let rows: Vec<u8> = (0..4).map(|y| out.data[y * 8]).collect();
        assert_eq!(rows, vec![0, 1, 16, 17]);
    }

    #[test]
    fn leaves_odd_sizes_alone() {
        let out = crop_tile_strips(strip(4, 3), 1, 8);
        assert_eq!(out.height, 3);
    }
}
