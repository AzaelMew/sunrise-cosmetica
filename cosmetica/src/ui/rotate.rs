//! Drag-to-turn state for the menu player preview (Java `gui/widget/RotatableGUIPlayer.java`).
//!
//! Java's widget remembers the press point and the yaw it had, and while the button is held turns
//! **body and head together** by `yawStart - (x - xStart)`: 1° per GUI pixel, unbounded (a full 360°
//! each way accumulates). Release ends the drag and the yaw stays where it was left; the player
//! never turns on its own when the button is up — that is the difference from the engine's
//! `GuiEntityLook::At(cursor)` follow-the-pointer look the previews used to pass.
//!
//! `yaw = 0` is Java's untouched state, facing the viewer (the engine adds the 180° the model's
//! flip needs in `gui_entity.rs`); Browse's cape preview starts at 220° so the cape's back shows
//! (`BrowseScreen.java:173` `setYaw(220.0f)`).
//!
//! The state lives on each view so `draw` and `click` share it under the view's own lock; the only
//! thing this module needs from the game is the mouse position and the button.

use mod_api::GuiEntityLook;

/// Left button (GLFW's `MOUSE_BUTTON_LEFT`).
const LEFT: i32 = 0;
/// Java turns 1° per GUI pixel of horizontal drag.
const DEGREES_PER_PIXEL: f32 = 1.0;

/// The press a drag started with: where the pointer was and the yaw it had.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drag {
    x_start: f32,
    yaw_start: f32,
}

/// One preview's rotation, in degrees from facing the viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewRotation {
    /// The yaw a fresh look starts at (`reset`), e.g. 220 for Browse's cape preview.
    initial: f32,
    yaw: f32,
    drag: Option<Drag>,
}

impl Default for PreviewRotation {
    fn default() -> Self {
        Self::new(0.0)
    }
}

impl PreviewRotation {
    /// A preview facing the viewer, or turned to `initial_yaw` (Java `GUIPlayer`'s pose is yaw 0;
    /// `setYaw` moves it before the first frame).
    pub fn new(initial_yaw: f32) -> Self {
        Self { initial: initial_yaw, yaw: initial_yaw, drag: None }
    }

    /// Whether a press is still turning the preview (the views only need `moved`/`release`, so this
    /// is for the tests and a future debug read).
    #[cfg(test)]
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// A press inside `rect` (corners `x0, y0, x1, y1`, the rectangle given to `GuiEntityView`)
    /// with the left button starts a drag; returns whether it did, so the view can take the press
    /// and leave the widgets under the preview alone. `false` for another button or outside.
    pub fn press(&mut self, rect: [f32; 4], mouse: [f32; 2], button: i32) -> bool {
        if button != LEFT || !inside_corners(rect, mouse) {
            return false;
        }
        self.drag = Some(Drag { x_start: mouse[0], yaw_start: self.yaw });
        true
    }

    /// The pointer moved: while dragging, `yaw = yaw_start - (x - x_start)`. A move with no press
    /// does nothing — hovering the preview must not turn it.
    pub fn moved(&mut self, mouse: [f32; 2]) {
        let Some(drag) = self.drag else { return };
        self.yaw = drag.yaw_start - (mouse[0] - drag.x_start) * DEGREES_PER_PIXEL;
    }

    /// The button came up (or the screen is closing): the drag ends, the yaw stays. Java ignores
    /// which button it was.
    pub fn release(&mut self) {
        self.drag = None;
    }

    /// Start over at `initial_yaw` with no drag: unmount, or a selection that replaces the preview.
    pub fn reset(&mut self) {
        self.restart_at(self.initial);
    }

    /// Start over at `yaw` and remember it as the yaw a later `reset` returns to.
    pub fn restart_at(&mut self, yaw: f32) {
        self.initial = yaw;
        self.yaw = yaw;
        self.drag = None;
    }

    /// What to pass to `DrawContext::entity` / `preview3d::draw`: the yaw above, no pitch (Java's
    /// drag never touches `pose.xRot`, and the residual cursor follow of `followsMouse` is not
    /// wanted).
    pub fn look(&self) -> GuiEntityLook {
        GuiEntityLook::Turned { yaw: self.yaw, pitch: 0.0 }
    }
}

/// Whether `point` is inside a corner rectangle (`x0, y0, x1, y1`), half-open like the views'
/// `contains`.
fn inside_corners(rect: [f32; 4], point: [f32; 2]) -> bool {
    let (x0, x1) = (rect[0].min(rect[2]), rect[0].max(rect[2]));
    let (y0, y1) = (rect[1].min(rect[3]), rect[1].max(rect[3]));
    point[0] >= x0 && point[0] < x1 && point[1] >= y0 && point[1] < y1
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: [f32; 4] = [100.0, 50.0, 300.0, 250.0];

    fn yaw_of(rot: &PreviewRotation) -> f32 {
        match rot.look() {
            GuiEntityLook::Turned { yaw, .. } => yaw,
            other => panic!("a preview rotation is always `Turned`, got {other:?}"),
        }
    }

    #[test]
    fn a_press_outside_the_preview_is_ignored() {
        let mut rot = PreviewRotation::new(0.0);
        assert!(!rot.press(RECT, [99.0, 150.0], LEFT), "left of the rect");
        assert!(!rot.press(RECT, [250.0, 49.0], LEFT), "above the rect");
        assert!(!rot.press(RECT, [250.0, 250.0], LEFT), "the far edge is outside");
        assert!(!rot.is_dragging());
        rot.moved([500.0, 150.0]);
        assert_eq!(yaw_of(&rot), 0.0, "an ignored press does not turn the player");
    }

    #[test]
    fn a_left_press_inside_the_preview_starts_a_drag() {
        let mut rot = PreviewRotation::new(0.0);
        assert!(rot.press(RECT, [150.0, 100.0], LEFT));
        assert!(rot.is_dragging());
        // The other buttons do not start one (Java's widget has no button check, but the rest of
        // these screens only acts on the left button, so a right-drag must stay inert).
        let mut other = PreviewRotation::new(0.0);
        assert!(!other.press(RECT, [150.0, 100.0], 1));
        assert!(!other.is_dragging());
    }

    #[test]
    fn the_drag_turns_one_degree_per_pixel_of_x() {
        let mut rot = PreviewRotation::new(0.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.moved([240.0, 180.0]);
        assert_eq!(yaw_of(&rot), -40.0, "right is negative, y is ignored");
        rot.moved([200.0, 10.0]);
        assert_eq!(yaw_of(&rot), 0.0, "back at the press point the yaw is back at its start");
        rot.moved([160.0, 100.0]);
        assert_eq!(yaw_of(&rot), 40.0, "left is positive");
        assert!(matches!(rot.look(), GuiEntityLook::Turned { pitch: 0.0, .. }));
    }

    #[test]
    fn a_move_with_no_press_changes_nothing() {
        // The bug this fixes: hovering used to turn the player (`GuiEntityLook::At(cursor)`).
        let mut rot = PreviewRotation::new(0.0);
        rot.moved([400.0, 20.0]);
        assert_eq!(yaw_of(&rot), 0.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.release();
        rot.moved([400.0, 20.0]);
        assert_eq!(yaw_of(&rot), 0.0, "after the release a hover is inert again");
    }

    #[test]
    fn release_keeps_the_yaw_and_ends_the_drag() {
        let mut rot = PreviewRotation::new(0.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.moved([320.0, 100.0]);
        rot.release();
        assert!(!rot.is_dragging());
        assert_eq!(yaw_of(&rot), -120.0, "no snap-back");
        rot.moved([0.0, 100.0]);
        assert_eq!(yaw_of(&rot), -120.0, "moves after the release do nothing");
        // A new press starts from the yaw that was left, as Java's `yawStart` does.
        rot.press(RECT, [290.0, 100.0], LEFT);
        rot.moved([280.0, 100.0]);
        assert_eq!(yaw_of(&rot), -110.0);
    }

    #[test]
    fn drags_accumulate_through_a_full_turn_both_ways() {
        let mut rot = PreviewRotation::new(0.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.moved([600.0, 100.0]);
        assert_eq!(yaw_of(&rot), -400.0, "more than a full turn, unclamped");
        rot.moved([-200.0, 100.0]);
        assert_eq!(yaw_of(&rot), 400.0);
        rot.release();
        assert_eq!(yaw_of(&rot), 400.0, "the yaw survives the release at any angle");
    }

    #[test]
    fn a_cape_preview_starts_at_220_degrees() {
        // Java `BrowseScreen.java:173` `setYaw(220.0f)`: the cape's back shows, and the user can
        // turn away from it and back through the whole circle.
        let mut rot = PreviewRotation::new(220.0);
        assert_eq!(yaw_of(&rot), 220.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.moved([380.0, 100.0]);
        assert_eq!(yaw_of(&rot), 40.0);
        rot.reset();
        assert_eq!(yaw_of(&rot), 220.0);
        assert!(!rot.is_dragging());
    }

    #[test]
    fn reset_restores_the_initial_yaw_and_ends_a_drag() {
        let mut rot = PreviewRotation::new(0.0);
        rot.press(RECT, [200.0, 100.0], LEFT);
        rot.moved([100.0, 100.0]);
        rot.reset();
        assert_eq!(yaw_of(&rot), 0.0);
        assert!(!rot.is_dragging());
        rot.moved([400.0, 100.0]);
        assert_eq!(yaw_of(&rot), 0.0, "a closing screen cannot leave a live drag behind");
        rot.restart_at(45.0);
        assert_eq!(yaw_of(&rot), 45.0);
        rot.reset();
        assert_eq!(yaw_of(&rot), 45.0, "`restart_at` is the new starting point");
    }

    #[test]
    fn yaw_zero_is_the_engine_s_facing_the_viewer() {
        // The GL datum: `Turned { yaw: 0 }` and `At(centre)` both give body 180, head 180, and the
        // CPU overlay (`ui::preview3d`) derives its turn from this same look.
        let centre = [200.0, 150.0];
        let rot = PreviewRotation::new(0.0);
        let turned = crate::gui_capture::turn(rot.look(), centre);
        let at = crate::gui_capture::turn(GuiEntityLook::At(centre), centre);
        assert!((turned.body - 180.0).abs() < 1e-6);
        assert!((turned.body - at.body).abs() < 1e-6);
        assert!((turned.head - turned.body).abs() < 1e-6, "head turns with the body");
        assert!(turned.head_pitch.abs() < 1e-6 && turned.tilt.abs() < 1e-6);
        // 220° is `body 400`, still drawn (no clamp) — Browse's start.
        let cape = crate::gui_capture::turn(PreviewRotation::new(220.0).look(), centre);
        assert!((cape.body - 400.0).abs() < 1e-6);
    }

    #[test]
    fn the_rect_is_read_as_corners_not_x_y_width_height() {
        let corners = [300.0, 250.0, 100.0, 50.0];
        let mut rot = PreviewRotation::new(0.0);
        assert!(rot.press(corners, [200.0, 100.0], LEFT), "either corner order works");
        assert!(!rot.press(corners, [350.0, 100.0], LEFT));
    }
}
