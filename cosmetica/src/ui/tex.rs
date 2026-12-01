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
    })
}

/// The region that blits one frame of `image` into a whole destination.
pub fn region(image: &Image) -> mod_api::GuiBlitRegion {
    mod_api::GuiBlitRegion::new([0.0, 0.0], image.size, image.sheet)
}
