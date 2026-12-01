# Cosmetica for Sunrise — open issues

Tracked here so they don't get lost between sessions. Each entry says what a user sees, why it
happens, where the code is, and what "fixed" means. Update the status line when one lands.

---

## 1. Cosmetics don't render on the player shown inside the menus  — OPEN

**Status:** fix in progress (`gui-preview` worktree / branch); the menus currently draw the plain
player, no accessories/cape/elytra.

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

## 2. Preview rotation: drag to turn the body, don't follow the mouse  — OPEN

**Status:** not started.

**What you see:** the menu preview always turns to follow the cursor and can only be seen from the
front, so you can't inspect the back of a cape, the tail, or the back of a hat.

**Java behaviour (reference):** `Cosmetica-2/.../gui/widget/RotatableGUIPlayer.java`
- `mouseClicked`: remember the press point and the current yaw, start dragging.
- `mouseMoved` while dragging: `yaw = yawStart - (x - xStart)` — 1° per GUI pixel, body **and**
  head turn together, full 360° in both directions.
- `mouseReleased` / `unmount`: stop dragging. The view then keeps the yaw you left it at; it does
  not snap back and does not follow the cursor when not dragging.

**Where to change:** the four previews pass `GuiEntityLook::At(cursor)` to
`DrawContext::entity` (`cosmetica/src/ui/home.rs`, `browse.rs`, `wardrobe.rs`, `style.rs`).
`GuiEntityLook::Turned { yaw, pitch }` already gives an arbitrary turn — feed it a dragged yaw
(and keep `At` only as a fallback when the preview is untouched, if that ever looks better).
Mouse press/release/drag callbacks reach views through the screen hooks (`screen_mouse_clicked_pre`
and friends in `cosmetica/src/ui/hooks.rs`); the drag itself needs a hook that fires on pointer
motion while a button is held (`screen_mouse_moved_pre` / `screen_mouse_dragged_pre` — check which
the engine dispatches for mod screens before wiring it).

**Fixed means:** press and drag inside a preview turns the player through all sides, releasing
leaves it there, and the cursor no longer turns it on its own in Home/Browse/Wardrobe/Style.
