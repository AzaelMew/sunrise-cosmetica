# Cosmetica for Sunrise — open issues

Tracked here so they don't get lost between sessions. Each entry says what a user sees, why it
happens, where the code is, and what "fixed" means. Update the status line when one lands.

---

## 1. Cosmetics don't render on the player shown inside the menus  — FIXED (verified in game)

**Status:** fixed on branch `issues` (the commit that follows `89c3b28`): the software overlay draws
the captured cosmetics over Home, Browse, Wardrobe's "Choose an Outfit Slot" and Style Nametag.
Verified on Xvnc :23 signed in as Azael_Nya: cape, tail and cat ears on the correct parts in Home
(front/back/side), a selected cape previewed in Browse, ears in Style, a clean vanilla inventory
doll, and the overlay survives a window resize.
The capture chain was fine; the depth-only occluders were posed from vanilla texel boxes without
the `/16` cube scale, so they were 16x too big, sat "nearer" than every cosmetic face and the
rasteriser wrote 0 fragments.

**What you see:** open Cosmetica with Right Shift (or browse in Browse, or pick an outfit in
Wardrobe). The 3D preview shows your skin but not your Cosmetica items, and selecting a cape in
Browse doesn't show it on the preview. The same player looks right in the world.

**Why:** the engine's GUI entity path draws every vertex with GUI-atlas UVs
(`sunrise-src/crates/sunrise-client/src/game/interface/gui_entity.rs`, `HudBatch::quad_3d` in
`sunrise-client-render/src/hud/batch.rs`), so a mod's dynamic textures come out sampling the
wrong image (menu pixels on a cape, brown ears). In-world rendering uses the entity pipeline and
is unaffected.

**Current behaviour:** `cosmetica/src/render.rs` `CosmeticsLayer::submit` returns early for a
screen's copy of a player (its render id isn't in `store().entities`) and draws the stock
cape/wings only, so nothing garbled shows.

**Fix:** software-render the cosmetics over the preview — capture the layer's quads, project them
with the engine's GUI matrix, rasterise on the CPU (z-buffer, the player's body parts as
depth-only occluders), upload one dynamic texture and blit it over the preview rect. Applies to
Home, Browse, Wardrobe's "Choose an Outfit Slot" and Style Nametag.

**Fixed means:** all four previews show accessories, cape and elytra on the correct parts, moving
with the body, matching the in-world look; the vanilla inventory's player shows no garbage either.

---

## 2. Preview rotation: drag to turn the body, don't follow the mouse  — IMPLEMENTED

**Status:** implemented on branch `issues` (`cosmetica/src/ui/rotate.rs`, wired through all four
previews and the `screen_mouse_moved_pre` / `screen_mouse_button_released_pre` hooks); unit tested,
`tools/smod.sh check` clean. Not yet checked in game — see the verification steps in
`~/.local/state/cosmetica-issues/issue2-research.md` §5.5.

**What you see:** the menu preview always turns to follow the cursor and can only be seen from the
front, so you can't inspect the back of a cape, the tail, or the back of a hat.

**Java behaviour (reference):** `Cosmetica-2/.../gui/widget/RotatableGUIPlayer.java`
- `mouseClicked`: remember the press point and the current yaw, start dragging.
- `mouseMoved` while dragging: `yaw = yawStart - (x - xStart)` — 1° per GUI pixel, body **and**
  head turn together, full 360° in both directions.
- `mouseReleased` / `unmount`: stop dragging. The view then keeps the yaw you left it at; it does
  not snap back and does not follow the cursor when not dragging.

**Where to change (done):** the four previews passed `GuiEntityLook::At(cursor)` to
`DrawContext::entity` (`cosmetica/src/ui/home.rs`, `browse.rs`, `wardrobe.rs`, `style.rs`); they now
pass `GuiEntityLook::Turned { yaw, pitch: 0.0 }` from a per-view `ui::rotate::PreviewRotation`
(no `At` fallback: leaving the pointer alone must not turn the player). The press is taken by each
view's `click` (inside the same rect the entity is drawn in, so the widgets under it stay inert);
`screen_mouse_moved_pre` carries the drag (it fires for every pointer move, button or not — the drag
hook only adds a second event for the same move) and `screen_mouse_button_released_pre` ends it.
Neither is ever cancelled; only the press is.

**Fixed means:** press and drag inside a preview turns the player through all sides, releasing
leaves it there, and the cursor no longer turns it on its own in Home/Browse/Wardrobe/Style.
