//! Software-rendered cosmetics over a screen's 3D player preview.
//!
//! The engine draws a screen's player through its GUI entity path, where every vertex samples the
//! GUI atlas (`sunrise-client/src/game/interface/gui_entity.rs`), so a mod's dynamic texture cannot
//! be used there. The player layer captures its cosmetics instead ([`crate::gui_capture`]); this
//! module projects the capture with the engine's GUI entity matrix and rasterises it on the CPU
//! into one RGBA buffer at the window's device-pixel density, uploads that to one dynamic texture
//! and blits it over the preview's rectangle.
//!
//! The upload cannot happen here: a draw callback gets `&dyn ClientHost` and creating or updating a
//! dynamic texture needs `&mut`. The next client tick uploads what the last draw rasterised
//! ([`pump`]), so the preview trails the cursor by at most one tick — the same path every other
//! image in this mod takes (`ui/tex.rs`).

use crate::gui_capture::{self, turn};
use crate::preview_raster::{self, Target, View};
use mod_api::{ClientHost, DrawContext, GuiBlitRegion, GuiEntityView};
use std::sync::{Mutex, MutexGuard, OnceLock};

/// The preview's dynamic texture: one per window, re-made when the box's pixel size changes.
fn texture_id() -> mod_api::Identifier {
    mod_api::Identifier::from_parts("cosmetica", "gui/preview").expect("valid identifier")
}

/// Largest side uploaded: a preview box is a few hundred pixels; anything past this is not ours.
const MAX_SIDE: f32 = 2048.0;

#[derive(Default)]
struct State {
    /// The size the GPU texture holds, and the hash of its pixels.
    uploaded: Option<(u32, u32)>,
    gpu_hash: u64,
    /// A rasterised image waiting for the client tick that may upload it.
    pending: Option<(u32, u32, u64)>,
    pixels: Vec<u8>,
    depth: Vec<f32>,
}

fn state() -> MutexGuard<'static, State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    match S.get_or_init(Default::default).lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// A cheap order-sensitive hash of a whole image: eight bytes a step, so a several-hundred-KB
/// buffer costs a fraction of a millisecond and an unchanged preview is not uploaded again.
fn hash_pixels(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let (words, rest) = bytes.as_chunks::<8>();
    for word in words {
        h = (h.rotate_left(7) ^ u64::from_le_bytes(*word)).wrapping_mul(0x100_0000_01b3);
    }
    for &b in rest {
        h = h.rotate_left(7) ^ u64::from(b);
    }
    h
}

/// Draw the cosmetics of the player `draw.entity(...)` just drew, over `view`'s rectangle.
///
/// Call it right after that `draw.entity` call with the same view: the capture it produced is the
/// one drawn here. Returns whether anything was drawn.
pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, view: GuiEntityView) -> bool {
    let Some(capture) = gui_capture::peek() else { return false };
    let scale = host.gui_scale().unwrap_or(1).max(1) as f32;
    let [x0, y0, x1, y1] = view.rect;
    if !(x1 > x0 && y1 > y0 && view.size > 0.0) {
        return false;
    }
    let w = ((x1 - x0) * scale).round().max(1.0);
    let h = ((y1 - y0) * scale).round().max(1.0);
    if w > MAX_SIDE || h > MAX_SIDE {
        return false;
    }
    let (w, h) = (w as u32, h as u32);

    let pv = View {
        rect: view.rect,
        size: view.size,
        offset_y: view.offset_y,
        look: view.look,
    };
    let turned = turn(view.look, pv.centre());
    // A capture left over from another preview does not line up with this one: draw nothing
    // rather than paint cosmetics over the wrong player.
    if (turned.body - capture.body_yaw).abs() > 0.01 {
        return false;
    }
    let m = preview_raster::matrix(&pv, capture.body_yaw, turned.tilt, capture.height);

    let (uploaded, written) = {
        let mut st = state();
        st.pixels.resize(w as usize * h as usize * 4, 0);
        st.depth.resize(w as usize * h as usize, 0.0);
        let written = {
            let State { pixels, depth, .. } = &mut *st;
            let mut target = Target {
                pixels,
                depth,
                width: w as usize,
                height: h as usize,
                origin: [x0, y0],
                scale,
            };
            preview_raster::render(&capture, &m, &mut target)
        };
        if written == 0 {
            // Nothing of this capture is in the box: keep the previous image off the screen.
            st.pending = None;
            gui_capture::mark_drawn(capture.seq);
            debug_line(&format!(
                "no fragments: quads={} occluders={} box={}x{} scale={scale} yaw={} tilt={} height={}",
                capture.quads.len(),
                capture.occluders.len(),
                w,
                h,
                capture.body_yaw,
                turned.tilt,
                capture.height
            ));
            return false;
        }
        let hash = hash_pixels(&st.pixels);
        st.pending = Some((w, h, hash));
        (st.uploaded, written)
    };
    gui_capture::mark_drawn(capture.seq);
    debug_line(&format!(
        "quads={} occluders={} written={written} box={w}x{h} scale={scale} yaw={} tilt={} height={} uploaded={:?}",
        capture.quads.len(),
        capture.occluders.len(),
        capture.body_yaw,
        turned.tilt,
        capture.height,
        uploaded
    ));
    // The texture is uploaded on the next client tick; until then the previous one is drawn.
    if uploaded != Some((w, h)) {
        return false;
    }
    draw.draw_gui(&mut |canvas| {
        canvas.texture(
            &texture_id(),
            [x0, y0, x1 - x0, y1 - y0],
            GuiBlitRegion::new(
                [0.0, 0.0],
                [w as i32, h as i32],
                [w as i32, h as i32],
            ),
            0xFFFF_FFFF,
        )
    })
    .is_ok()
}

/// `COSMETICA_DEBUG_PREVIEW=<file>`: append a line every twentieth preview (the launcher swallows
/// stderr). Inert unless set.
fn debug_line(line: &str) {
    use std::io::Write;
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(path) = std::env::var_os("COSMETICA_DEBUG_PREVIEW").filter(|v| !v.is_empty()) else {
        return;
    };
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n % 20 != 0 && !line.starts_with("no fragments") {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "cosmetica preview: {line}");
    }
}

/// Upload what the last preview draw rasterised, if anything: called from `client_tick_post`,
/// where the host is mutable.
pub fn pump(host: &mut dyn ClientHost) {
    let mut st = state();
    let Some((w, h, hash)) = st.pending.take() else { return };
    if st.pixels.len() < w as usize * h as usize * 4 {
        return;
    }
    let id = texture_id();
    let unchanged = st.uploaded == Some((w, h)) && st.gpu_hash == hash;
    if !unchanged {
        let result = match host.create_dynamic_texture(&id, w, h, &st.pixels) {
            Ok(()) => Ok(()),
            // The id is ours already: `update` re-makes it under the same id, at a new size too.
            Err(mod_api::DynamicTextureError::NameTaken) => {
                host.update_dynamic_texture(&id, w, h, &st.pixels)
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => {
                st.uploaded = Some((w, h));
                st.gpu_hash = hash;
            }
            Err(mod_api::DynamicTextureError::Unknown) => {
                // The device was lost: make it again on the next tick.
                st.uploaded = None;
                st.pending = Some((w, h, hash));
            }
            Err(_) => {
                st.pending = Some((w, h, hash));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_changes_with_the_pixels_and_their_order() {
        let a = hash_pixels(&[0, 0, 0, 255]);
        let b = hash_pixels(&[0, 0, 0, 254]);
        assert_ne!(a, b);
        assert_eq!(a, hash_pixels(&[0, 0, 0, 255]));
        // A word-sized buffer hashes through the word path, and a short one through the tail.
        assert_ne!(hash_pixels(&[1, 2, 3, 4, 5, 6, 7, 8]), hash_pixels(&[8, 7, 6, 5, 4, 3, 2, 1]));
        assert_ne!(hash_pixels(&[1, 2, 3]), hash_pixels(&[3, 2, 1]));
    }

    /// Skipping an unchanged upload must cost much less than the upload it saves.
    /// `cargo test --release -- preview3d::tests::the_hash_stays_cheap --ignored --nocapture`.
    #[test]
    #[ignore = "timing: run in release"]
    fn the_hash_stays_cheap() {
        let buffer = vec![0x5Au8; 512 * 512 * 4];
        let mut best = f64::MAX;
        for _ in 0..20 {
            let start = std::time::Instant::now();
            assert_ne!(hash_pixels(&buffer), 0);
            best = best.min(start.elapsed().as_secs_f64() * 1000.0);
        }
        println!("1 MiB hash: {best:.2} ms");
        assert!(best < 1.0);
    }
}
