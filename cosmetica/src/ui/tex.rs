//! UI images (outfit thumbnails, nametag icons) through the mod's existing texture pipeline.
//!
//! The pipeline downloads and decodes on its workers and uploads on the client thread, so a draw
//! call only asks for the image (once) and gets `None` until it is uploaded. Textures are the same
//! dynamic textures the 3D layer draws, so a cape seen on a player also appears here for free.

use crate::store::{TexState, store};
use mod_api::Identifier;

/// One uploaded frame of `url`: its dynamic texture id and the frame's pixel size.
#[derive(Clone, Debug)]
pub struct Image {
    pub id: Identifier,
    /// One frame's size in pixels (an animated image stacks its frames vertically).
    pub size: [i32; 2],
    /// Whole image height in pixels, the blit's `tex` axis.
    pub sheet: [i32; 2],
    /// True animation frames stacked in `sheet`.
    pub frames: i32,
}

/// Ask for `url` (queued on the texture workers the first time) and return it once uploaded.
pub fn image(url: &str) -> Option<Image> {
    if url.is_empty() {
        return None;
    }
    let mut st = store();
    if !st.textures.contains_key(url) {
        st.want_texture(url, 1, false);
    }
    let entry = st.textures.get(url)?;
    let TexState::Ready(texture) = &entry.state else { return None };
    let frames = texture.frames.max(1);
    let height = (texture.height / frames).max(1);
    Some(Image {
        id: entry.id.clone(),
        size: [texture.width as i32, height as i32],
        sheet: [texture.width as i32, texture.height as i32],
        frames: frames as i32,
    })
}

/// [`image`] for an animated strip of `frames` vertical frames (icons: the API's `frames`). The
/// first request decides how the texture is split, so ask this way before anything else does.
pub fn image_frames(url: &str, frames: u32) -> Option<Image> {
    if !url.is_empty() {
        let mut st = store();
        if !st.textures.contains_key(url) {
            st.want_texture(url, frames.max(1), false);
        }
    }
    image(url)
}

/// The region that blits the current frame of `image` into a whole destination. Animated
/// thumbnails play at Cosmetica's default 5 ticks a frame (`CosmeticaTexture` animates true
/// animations in menus).
pub fn region(image: &Image) -> mod_api::GuiBlitRegion {
    let frame = if image.frames > 1 {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        ((ms / 250) % image.frames as u128) as i32
    } else {
        0
    };
    mod_api::GuiBlitRegion::new([0.0, (frame * image.size[1]) as f32], image.size, image.sheet)
}
