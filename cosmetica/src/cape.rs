//! Cape and elytra geometry, and the cape's cloak-chase physics, ported from Sunrise/Minecraft
//! 26.3 (`ba1f24e`) so a Cosmetica layer can replace the stock `StockLayer::Cape` /
//! `StockLayer::Wings` draws and still look like vanilla.
//!
//! # Space
//!
//! Everything here is in **vanilla model-root space, in texels**, the space the integrator gets
//! after `draw.scale([1,-1,-1]); draw.translate([0,-1.501,0])` (`ARCHITECTURE.md`, "Verified
//! engine facts"): y down, face of the head at -z, +x the player's left, 16 texels per block.
//! That is exactly the space of the baked `entity-models.json` polygons and of
//! `ModelPart` pivots, so the box data below is copied verbatim from the prepared resources and
//! only the pivots/rotations are re-derived here.
//!
//! The integrator then divides by 16 and draws. Two handy consequences of the axis convention,
//! used below: **+y is down** and **+z is behind the player**.
//!
//! # What is reproduced
//!
//! * The cloak chase: `ClientAvatarState` / `AvatarBob` (`camera.rs`), which trails a point
//!   behind the player and eases a quarter of the way to it each tick.
//! * `capeFlap` / `capeLean` / `capeLean2` (`AvatarBob::cape`,
//!   `crates/sunrise-client-render/src/camera.rs:1104-1124`).
//! * The cape model (`player#cape`, from the prepared `entity-models.json`) posed with the exact
//!   chain of `crates/sunrise-client/src/mobs/render.rs:1816-1852`.
//! * The elytra model (`elytra#main`) posed as `Game::wings_geometry` does
//!   (`crates/sunrise-client/src/game/interface/perspective.rs:1232-1311`), fed by the eased
//!   `LivingEntity.elytraAnimationState` angles (`crates/sunrise-client/src/mobs.rs:6065-6105`).
//!
//! # The 64x32 texture layout
//!
//! Cape and elytra share one 64x32 frame, as in vanilla: the cape faces live in the left half
//! (the outer face at u 1..11, v 1..17) and the wings in u 22..46, v 0..22 (their end caps take
//! the two 1-texel strips above the 20-texel sides). `uv` returned here is
//! unit coordinates of that one frame; an animated texture stacks frames vertically and the
//! renderer maps `v' = (frame + v) / frames`.
//!
//! # What a layer cannot see, and the fallbacks used
//!
//! Everything below is a documented approximation, not a silent guess:
//!
//! * `fallFlyTicks` (vanilla's `fallFlyingScale`, which pins the cape's lean while gliding) is
//!   not in `EntityRenderState`; [`AvatarAnim`] mirrors it from the tick hook and [`glide_scale`]
//!   weighs it, so [`CapeMotion::pose_gliding`] gets the
//!   same ease the body gets; standing is `0.0` (see also [`CapeMotion::pose`]).
//! * The wings' eased angles, the swim amount and the velocity are not in the render state
//!   either: [`AvatarAnim`] steps them per game tick from the client tick hook. On a client the
//!   API reads the glide flag, count and velocity of the local player only, so another player's
//!   glide comes from its synced pose, its count is kept the way the game keeps it, and its
//!   velocity is the tick's movement (position - xo).
//! * Vanilla's walk distance is `horizontalDistance * 0.6` per tick where the render state only
//!   offers `walk_animation_pos`; [`CapeMotion::pose`] maps it with
//!   [`WALK_DIST_PER_WALK_POS`] and [`bob_from_walk_speed`], while
//!   [`CapeMotion::pose_accumulated`] integrates the player's own positions and is exact.
//! * A swinging arm turns the body part (`anim.rs` `setupAttackAnimation`: up to ±0.2 rad of
//!   `body.yRot`) and the cape follows it. `cape_quads` cannot reproduce that turn — the body's
//!   swing is not part of its arguments — so the cape stays square to the body's facing.
//! * A sleeping player's model is moved and turned by the base transform, which the layer frame
//!   already carries; nothing here needs to know.
//!
//! Draw capes and elytras with a translucent render type: Vanilla uses `entitySolid` and
//! Cosmetica overrides both to `entityTranslucent` so partial alpha shows
//! (`SPEC-protocol.md` §6.5 B, `mixin/cape/CapeLayerMixin.java:31-42`,
//! `mixin/cape/ElytraLayerMixin.java:26-50`).

use crate::model::{Mat4, Quad};

// ---------------------------------------------------------------------------------------------
// Vanilla maths
// ---------------------------------------------------------------------------------------------

/// `trig::DEG_TO_RAD` — `crates/sunrise-core/src/geometry/trig.rs:4`.
pub const DEG_TO_RAD: f32 = f32::from_bits(0x3c8e_fa35);
/// `trig::RAD_TO_DEG` — `crates/sunrise-core/src/geometry/trig.rs:5`.
pub const RAD_TO_DEG: f32 = f32::from_bits(0x4265_2ee0);

/// `Mth.SIN`'s table scale, 65536 entries over one turn — `crates/sunrise-core/src/geometry/trig.rs:7`.
const SINE_SCALE: f64 = 10_430.378_350_470_453;

/// Vanilla's `Mth.sin`: a quantized sine table indexed by `(int)(angle * 10430.378…) & 65535`
/// (`crates/sunrise-core/src/geometry/trig.rs:18-20`). The entry is `sin(i / scale)`, computed
/// here rather than kept in a 256 KiB table; the argument is quantized exactly as vanilla
/// quantizes it, which is what makes the cape's `sin(walk * 6) * 32 * bob` term match.
pub fn vanilla_sin(angle: f64) -> f32 {
    let index = ((angle * SINE_SCALE) as i64 & 65535) as u32;
    (f64::from(index) / SINE_SCALE).sin() as f32
}

/// Vanilla's `Mth.cos`: the same table, a quarter turn (16384 entries) ahead —
/// `crates/sunrise-core/src/geometry/trig.rs:21-23`.
pub fn vanilla_cos(angle: f64) -> f32 {
    let index = ((angle * SINE_SCALE + 16384.0) as i64 & 65535) as u32;
    (f64::from(index) / SINE_SCALE).sin() as f32
}

/// `Mth.lerp(float, float, float)`.
fn lerp(alpha: f32, from: f32, to: f32) -> f32 {
    from + alpha * (to - from)
}

/// `Mth.lerp(double, double, double)` — `crates/sunrise-client-render/src/camera.rs:78`.
fn lerp_d(alpha: f64, from: f64, to: f64) -> f64 {
    from + alpha * (to - from)
}

/// `Mth.clamp(float, float, float)`: NaN stays NaN, no panic on an inverted range.
fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

// ---------------------------------------------------------------------------------------------
// Mat4 helpers (private: the shared Mat4 is only a type alias)
// ---------------------------------------------------------------------------------------------

const IDENTITY: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

/// `a * b`, i.e. `b` applied first — glam's `Mat4 * Mat4` order.
fn mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for (col, out_col) in out.iter_mut().enumerate() {
        for (row, cell) in out_col.iter_mut().enumerate() {
            *cell = a[0][row] * b[col][0]
                + a[1][row] * b[col][1]
                + a[2][row] * b[col][2]
                + a[3][row] * b[col][3];
        }
    }
    out
}

/// `Mat4::from_translation`, in texels.
fn translation(t: [f32; 3]) -> Mat4 {
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [t[0], t[1], t[2], 1.0],
    ]
}

/// `Mat4::from_rotation_x`: +y turns toward +z (glam is right-handed).
fn rotation_x(radians: f32) -> Mat4 {
    let (s, c) = radians.sin_cos();
    [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, c, s, 0.0],
        [0.0, -s, c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// `Mat4::from_rotation_y`: +z turns toward +x.
fn rotation_y(radians: f32) -> Mat4 {
    let (s, c) = radians.sin_cos();
    [
        [c, 0.0, -s, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [s, 0.0, c, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// `Mat4::from_rotation_z`: +x turns toward +y.
fn rotation_z(radians: f32) -> Mat4 {
    let (s, c) = radians.sin_cos();
    [
        [c, s, 0.0, 0.0],
        [-s, c, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

/// `m * (v, 1)`.
fn transform_point(m: &Mat4, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0],
        m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1],
        m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2],
    ]
}

// ---------------------------------------------------------------------------------------------
// Cape pose
// ---------------------------------------------------------------------------------------------

/// `capeFlap`, `capeLean`, `capeLean2` in DEGREES, exactly the three values vanilla extracts in
/// `AvatarRenderer.extractCapeState` (`AvatarBob::cape`,
/// `crates/sunrise-client-render/src/camera.rs:1104-1124`) and Sunrise applies at
/// `crates/sunrise-client/src/mobs/render.rs:1844-1847`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CapePose {
    pub flap: f32,
    pub lean: f32,
    pub lean2: f32,
}

// ---------------------------------------------------------------------------------------------
// Cape motion
// ---------------------------------------------------------------------------------------------

/// Most ticks one `update` will step, so a long stall (or an age jump) cannot spin here.
const MAX_STEPS_PER_UPDATE: i64 = 20;

/// `walk_dist` per unit of `walkAnimationPos`.
///
/// Vanilla adds `min(1, horizontalDistance * 4)` to the walk-animation position per tick
/// (`WalkAnimationState.update`) and `horizontalDistance * 0.6` to `walkDist`
/// (`ClientAvatarState.tick`, `crates/sunrise-client-render/src/camera.rs:1127-1129`), so
/// `walkDist = 0.15 * walkAnimationPos` while `horizontalDistance < 0.25` blocks/tick (i.e.
/// walking; up to 0.18 at a sprint's 0.3). An approximation, see [`CapeMotion::pose_accumulated`]
/// for the exact version computed from the player's own position.
pub const WALK_DIST_PER_WALK_POS: f32 = 0.15;

/// `bob` from `walkAnimationSpeed` — `min(0.1, horizontalDistance)` (`updateBob`,
/// `crates/sunrise-client-render/src/camera.rs:1132-1143`) against
/// `walkAnimationSpeed = min(1, horizontalDistance * 4)`.
pub fn bob_from_walk_speed(walk_speed: f32) -> f32 {
    let bob = walk_speed * 0.25;
    // Java's `Math.min(0.1F, d)`: NaN in, NaN out, no panic.
    if bob > 0.1 { 0.1 } else { bob }
}

// ---------------------------------------------------------------------------------------------
// The glide and swim ramps
// ---------------------------------------------------------------------------------------------

/// Vanilla's `LivingEntityRenderState.fallFlyingScale`: `clamp(ticks² / 100, 0, 1)`, the weight
/// the whole body's glide tilt grows by over ten ticks (`AvatarRenderer.setupRotations`,
/// `crates/sunrise-client/src/mobs/render.rs:1206-1212`).
///
/// No render state carries `fallFlyTicks`: [`PoseRamp`] counts it from `EntityRenderState.age`,
/// and the cape's `fallFlyingScale` term takes the same number.
pub fn glide_scale(ticks: f32) -> f32 {
    if !ticks.is_finite() || ticks <= 0.0 {
        return 0.0;
    }
    (ticks * ticks / 100.0).min(1.0)
}

/// The 20 Hz body state `AvatarRenderer.setupRotations` and the cape/wing layers read, mirrored
/// per entity because no render state carries it: `fallFlyTicks` and the glide flag, the eased
/// `swimAmount` with `isVisuallySwimming`/`isInWater`, the wings' eased angles and the delta
/// movement of this tick and the last.
///
/// The engine keeps this on its client copy of each player (`Mob::tick_avatar_pose`,
/// `crates/sunrise-client/src/mobs.rs:6136-6160`; the local player's in
/// `interface/perspective.rs:569-688`). [`AvatarAnim::advance`] runs the same steps from the
/// same inputs, read through the API in the client tick hook (which runs after the game tick),
/// once per game tick the entity lived (its `tick_count`), so a frame's `partial` lerps the
/// same two ticks the body's own draw lerps. Deriving the counts from the frames instead (the
/// first attempt) lagged the body by up to a tick and dropped the swim/crawl tilt the moment the
/// pose ended, while the engine eases it out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AvatarAnim {
    /// Whether [`advance`](Self::advance) has seen the entity yet.
    live: bool,
    /// `tick_count` at the last [`advance`](Self::advance).
    last_tick: Option<i32>,
    /// `LivingEntity.isFallFlying`.
    pub fall_flying: bool,
    /// `getFallFlyingTicks`, read from the game (exact).
    pub fall_fly_ticks: i32,
    swim_old: f32,
    swim: f32,
    /// `isVisuallySwimming` at the last tick (gates the swim pose's forward drop).
    pub visually_swimming: bool,
    /// `isInWater` at the last tick (picks the swim tilt's target).
    pub in_water: bool,
    pub elytra: ElytraMotion,
    /// `getDeltaMovement` this tick and the last (the gliding bank lerps them).
    pub velocity: [f64; 3],
    pub previous_velocity: [f64; 3],
}

/// One tick's inputs to [`AvatarAnim::advance`], as the API reports them after the game tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnimInput {
    /// `Entity.tickCount`; `None` when the API cannot say (then every call is one tick).
    pub tick_count: Option<i32>,
    pub fall_flying: bool,
    /// `getFallFlyingTicks` when the API can read it (the local player only); otherwise the
    /// count is kept here the way `tick_avatar_pose` keeps it (+1 a gliding tick, else 0).
    pub fall_fly_ticks: Option<i32>,
    /// `Entity.getPose()` is `swimming` / `fall_flying` / `crouching`.
    pub pose_swimming: bool,
    pub pose_fall_flying: bool,
    pub crouching: bool,
    pub in_water: bool,
    pub velocity: [f64; 3],
}

/// How many missed ticks [`AvatarAnim::advance`] replays before it just restarts from the input
/// (an entity out of view for a while): every eased value has settled by then.
const MAX_ANIM_CATCH_UP: i32 = 20;

impl AvatarAnim {
    /// Step the mirrored state for every game tick since the last call. A paused game (the hook
    /// still runs, the entities do not tick) leaves it untouched.
    pub fn advance(&mut self, input: AnimInput) {
        if !self.live {
            *self = Self::settled(input);
            return;
        }
        let steps = match (self.last_tick, input.tick_count) {
            (Some(last), Some(now)) => {
                let d = now.wrapping_sub(last);
                if !(0..=MAX_ANIM_CATCH_UP).contains(&d) {
                    // A re-created entity (its count restarted) or a long gap: settle on the input.
                    *self = Self::settled(input);
                    return;
                }
                d
            }
            // No tick count to go by: one call is one tick.
            _ => 1,
        };
        for _ in 0..steps {
            self.step(&input);
        }
        self.last_tick = input.tick_count.or(self.last_tick);
    }

    /// The state an entity seen for the first time is in: everything eased to where the inputs
    /// point (a player found mid-swim is lying down, not getting up from standing).
    fn settled(input: AnimInput) -> Self {
        let mut a = Self { live: true, last_tick: input.tick_count, ..Self::default() };
        for _ in 0..MAX_ANIM_CATCH_UP {
            a.step(&input);
        }
        a.previous_velocity = input.velocity;
        a
    }

    /// One game tick: `tick_avatar_pose`'s swim and wing steps and the velocity hand-over.
    fn step(&mut self, input: &AnimInput) {
        // `fallFlyTicks`: the game's own count when readable, else counted as the game counts it.
        self.fall_flying = input.fall_flying;
        self.fall_fly_ticks = match input.fall_fly_ticks {
            Some(exact) => exact,
            None if input.fall_flying => self.fall_fly_ticks.saturating_add(1),
            None => 0,
        };
        // LivingEntity.isVisuallySwimming: the swimming pose, or the gliding pose after the glide
        // ended (`mobs.rs:6147-6149`, `perspective.rs:569-570`).
        let visually = input.pose_swimming || (!input.fall_flying && input.pose_fall_flying);
        self.swim_old = self.swim;
        self.swim = if visually { (self.swim + 0.09).min(1.0) } else { (self.swim - 0.09).max(0.0) };
        self.visually_swimming = visually;
        self.in_water = input.in_water;
        let v = input.velocity.map(|c| c as f32);
        self.elytra.tick(input.fall_flying, input.crouching, v);
        self.previous_velocity = self.velocity;
        self.velocity = input.velocity;
    }

    /// Whether the tick hook has read this entity at least once.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// `LivingEntity.getSwimAmount(partial)`.
    pub fn swim_amount(&self, partial: f32) -> f32 {
        self.swim_old + partial * (self.swim - self.swim_old)
    }

    /// `fallFlyingScale` for this frame (0 when not gliding).
    pub fn glide_scale(&self, partial: f32) -> f32 {
        if self.fall_flying { glide_scale(self.fall_fly_ticks as f32 + partial) } else { 0.0 }
    }
}

/// `AvatarRenderer.setupRotations`' gliding bank, in DEGREES: the whole model's turn about its own
/// vertical axis while gliding into a direction other than the way the head looks
/// (`crates/sunrise-client/src/mobs/render.rs:1217-1227`: `base *= R_y(sign * acos(|dot|))`, the
/// dot of the horizontal velocity and the horizontal look direction, the sign from their cross
/// product).
///
/// The engine applies it to the body's base transform, so a cape, an elytra and an accessory drawn
/// in the layer frame must apply it too: without it they keep the un-banked pose while the body
/// rolls through them, which shows as the wings splaying away from the back whenever the wearer
/// turns while gliding.
///
/// `previous_velocity`/`velocity` are `Entity.getDeltaMovement` for the last tick and this one
/// (blocks a tick, read from the entity's position and `xo` — no render state carries them);
/// `partial` interpolates them exactly as the engine does. A wearer whose horizontal speed or
/// horizontal look length is ~zero (a vertical dive) banks by 0.
pub fn glide_bank_deg(
    yaw_deg: f32,
    pitch_deg: f32,
    previous_velocity: [f64; 3],
    velocity: [f64; 3],
    partial: f32,
) -> f32 {
    if ![yaw_deg, pitch_deg, partial].iter().all(|v| v.is_finite())
        || !previous_velocity.iter().chain(velocity.iter()).all(|v| v.is_finite())
    {
        return 0.0;
    }
    let v: [f64; 3] = std::array::from_fn(|i| lerp_d(f64::from(partial), previous_velocity[i], velocity[i]));
    // `(-Mth.sin(yaw), Mth.cos(yaw))` scaled by `Mth.cos(pitch)`, through the same quantized table
    // the engine's `jmath` trig uses.
    let yaw = f64::from(yaw_deg * DEG_TO_RAD);
    let view_scale = f64::from(vanilla_cos(f64::from(pitch_deg * DEG_TO_RAD)));
    let look_x = -f64::from(vanilla_sin(yaw)) * view_scale;
    let look_z = f64::from(vanilla_cos(yaw)) * view_scale;
    let view_length = look_x * look_x + look_z * look_z;
    let speed = v[0] * v[0] + v[2] * v[2];
    if speed <= f64::from(1.0e-5_f32) || view_length <= f64::from(1.0e-5_f32) {
        return 0.0;
    }
    let dot = (v[0] * look_x + v[2] * look_z) / (speed * view_length).sqrt();
    let sign = (v[0] * look_z - v[2] * look_x).signum();
    (sign * dot.abs().min(1.0).acos()).to_degrees() as f32
}

/// Per-entity cape state: vanilla's `ClientAvatarState` cloak chase, driven once per frame.
///
/// The chase itself is 20 Hz (`avatar.tick` at the start of every player tick,
/// `crates/sunrise-client/src/mobs.rs:6157`), but the mod only sees frames, so [`update`] steps
/// the chase for every whole tick that has elapsed since the last call and [`pose`] lerps the
/// remainder with the partial tick.
///
/// [`update`]: CapeMotion::update
/// [`pose`]: CapeMotion::pose
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CapeMotion {
    /// The frame's interpolated position (`EntityRenderState.position`), the anchor the cloak
    /// trail is measured from.
    position: [f64; 3],
    /// `xCloak`/`yCloak`/`zCloak`: a point trailing the player.
    cloak: [f64; 3],
    /// `xCloakO`/`yCloakO`/`zCloakO`: the same last tick, for the partial-tick lerp.
    cloak_o: [f64; 3],
    /// The walked distance (`ClientAvatarState.walkDist`) and its last tick.
    walk_dist: f32,
    walk_dist_o: f32,
    /// The walk bob (`ClientAvatarState.bob`) and its last tick.
    bob: f32,
    bob_o: f32,
    /// The whole tick last stepped (`age` without the partial tick).
    last_tick: i64,
    /// The client tick this state was last drawn at, for [`crate::render`]'s pruning of
    /// entities that have gone away.
    seen: u64,
    /// Whether the first `update` has placed the trail; vanilla starts it at the player.
    primed: bool,
}

impl Default for CapeMotion {
    fn default() -> Self {
        Self {
            position: [0.0; 3],
            cloak: [0.0; 3],
            cloak_o: [0.0; 3],
            walk_dist: 0.0,
            walk_dist_o: 0.0,
            bob: 0.0,
            bob_o: 0.0,
            last_tick: 0,
            seen: 0,
            primed: false,
        }
    }
}

impl CapeMotion {
    /// A state that has not seen a position yet: the first [`update`](Self::update) snaps the
    /// trail onto it, as vanilla does when a player appears.
    pub fn new() -> Self {
        Self::default()
    }

    /// `EntityRenderState.age` (ticks lived plus the partial tick) as a whole tick count.
    fn tick_of(age_ticks: f32) -> i64 {
        // `f32::floor` then saturating cast: NaN and infinities are handled without a panic.
        let floor = age_ticks.floor();
        if floor.is_finite() { floor as i64 } else { 0 }
    }

    /// Step the 20 Hz cloak chase and the walk/bob accumulators up to this frame.
    ///
    /// `position` is the frame's interpolated world position and `age_ticks` the render state's
    /// age (ticks plus partial tick), so the same call can be made once per frame regardless of
    /// frame rate. Two documented approximations:
    ///
    /// * vanilla feeds the chase the position from *before* the tick's move; here every stepped
    ///   tick is fed this frame's interpolated position (at most one tick of lag), and
    /// * the per-tick walked distance is this frame's displacement divided by the ticks elapsed
    ///   (exact at a steady 20 Hz frame rate).
    ///
    /// # Age discontinuities
    ///
    /// `age` is the entity's own lifetime (`Mob.age`: `Entity.baseTick`'s counter), which the
    /// client restarts at 0 when it re-creates the entity: a remote player who leaves tracking
    /// range and comes back, respawns, or is re-added with the same network id arrives with an
    /// age below what this state last saw. Ages also jump by more than [`MAX_STEPS_PER_UPDATE`]
    /// after a stall. Either way the old trail is meaningless — it belongs to another stretch of
    /// time (or another entity) — so the state re-primes instead of chasing, or `elapsed` would
    /// stay <= 0 for as long as the previous lifetime and a stationary player would keep a frozen
    /// world-space offset that the body turn swings into a plank (`pose` `lean` up to 150).
    pub fn update(&mut self, position: [f64; 3], age_ticks: f32) {
        if !position.iter().all(|c| c.is_finite()) || !age_ticks.is_finite() {
            return;
        }
        if !self.primed {
            self.prime(position, Self::tick_of(age_ticks));
            return;
        }
        let tick = Self::tick_of(age_ticks);
        if tick < self.last_tick || tick - self.last_tick > MAX_STEPS_PER_UPDATE {
            self.prime(position, tick);
            return;
        }
        let elapsed = tick - self.last_tick;
        if elapsed > 0 {
            let dx = position[0] - self.position[0];
            let dz = position[2] - self.position[2];
            let per_tick = ((dx * dx + dz * dz).sqrt() / elapsed as f64) as f32;
            for _ in 0..elapsed {
                self.step(per_tick, position);
            }
            self.last_tick = tick;
        }
        self.position = position;
    }

    /// Place the trail on the player and forget everything the previous stretch accumulated:
    /// vanilla's state for a player it has just seen, and the discontinuity case above.
    fn prime(&mut self, position: [f64; 3], tick: i64) {
        self.primed = true;
        self.cloak = position;
        self.cloak_o = position;
        self.walk_dist = 0.0;
        self.walk_dist_o = 0.0;
        self.bob = 0.0;
        self.bob_o = 0.0;
        self.last_tick = tick;
        self.position = position;
    }

    /// Note that this state was drawn at client tick `tick`. A client is told no per-entity
    /// removal, so the draw is the only evidence an entity still exists.
    pub fn mark_seen(&mut self, tick: u64) {
        self.seen = tick;
    }

    /// Whether this state has not been drawn since client tick `cutoff`.
    pub fn is_stale(&self, cutoff: u64) -> bool {
        self.seen < cutoff
    }

    /// One 20 Hz step: `AvatarBob::tick`'s `moveCloak` (`camera.rs:1088-1103`), `add_walked`
    /// (`camera.rs:1127-1129`) and `updateBob` (`camera.rs:1132-1143`) on the ground.
    fn step(&mut self, per_tick: f32, position: [f64; 3]) {
        self.cloak_o = self.cloak;
        for ((cloak, cloak_o), target) in self
            .cloak
            .iter_mut()
            .zip(self.cloak_o.iter_mut())
            .zip(position.iter())
        {
            let d = target - *cloak;
            if d > 10.0 || d < -10.0 {
                // A teleport: the trail is put there, not eased.
                *cloak = *target;
                *cloak_o = *target;
            } else {
                *cloak += d * 0.25;
            }
        }
        self.walk_dist_o = self.walk_dist;
        self.walk_dist += per_tick * 0.6;
        self.bob_o = self.bob;
        self.bob += (per_tick.min(0.1) - self.bob) * 0.4;
    }

    /// The cloak trail at this frame, in world blocks.
    pub fn cloak(&self, partial: f32) -> [f64; 3] {
        std::array::from_fn(|i| lerp_d(f64::from(partial), self.cloak_o[i], self.cloak[i]))
    }

    /// `AvatarBob::cape` (`crates/sunrise-client-render/src/camera.rs:1104-1124`) for a player
    /// that is not gliding: the cape's flap, lean and lean2 in degrees.
    ///
    /// * `body_rot_deg` — `LivingRenderState.body_rot` (degrees; 0 is south, 90 west), the same
    ///   value vanilla passes to `extractCapeState`.
    /// * `walk_pos`, `walk_speed` — `LivingRenderState.walk_animation_pos` /
    ///   `walk_animation_speed`, feeding the `sin(walk * 6) * 32 * bob` term through
    ///   [`WALK_DIST_PER_WALK_POS`] and [`bob_from_walk_speed`].
    /// * `crouching` — accepted for symmetry with [`cape_quads`]; vanilla's
    ///   `extractCapeState` has **no** crouch term. Crouching only tilts the body, which
    ///   `cape_quads` applies (`crates/sunrise-client/src/mobs/anim.rs:981-988`).
    /// * `partial` — the frame's partial tick.
    pub fn pose(
        &self,
        body_rot_deg: f32,
        walk_pos: f32,
        walk_speed: f32,
        _crouching: bool,
        partial: f32,
    ) -> CapePose {
        self.cape_pose(
            body_rot_deg,
            walk_pos * WALK_DIST_PER_WALK_POS,
            bob_from_walk_speed(walk_speed),
            0.0,
            partial,
        )
    }

    /// [`pose`](Self::pose) with vanilla's `fallFlyingScale` term, which pins the lean while the
    /// player glides (`cape.rs:1078-1090`).
    ///
    /// `fall_flying_scale` is `clamp(fallFlyTicks * fallFlyTicks / 100, 0, 1)` in vanilla, which
    /// the render state does not carry: `LivingRenderState.pose == Pose::FallFlying` is the only
    /// gliding signal a layer gets, so pass `1.0` then and `0.0` otherwise.
    pub fn pose_gliding(
        &self,
        body_rot_deg: f32,
        walk_pos: f32,
        walk_speed: f32,
        fall_flying_scale: f32,
        partial: f32,
    ) -> CapePose {
        self.cape_pose(
            body_rot_deg,
            walk_pos * WALK_DIST_PER_WALK_POS,
            bob_from_walk_speed(walk_speed),
            fall_flying_scale.clamp(0.0, 1.0),
            partial,
        )
    }

    /// [`pose`](Self::pose) for a caller with no walk-animation state (an inventory preview, a
    /// crash report re-render): uses the walk distance and bob accumulated from the positions
    /// passed to [`update`](Self::update), interpolated like vanilla does
    /// (`camera.rs:1109-1112, 1120-1121`). This is the exact tick-for-tick behaviour when the
    /// caller can drive `update` at 20 Hz.
    pub fn pose_accumulated(&self, body_rot_deg: f32, _crouching: bool, partial: f32) -> CapePose {
        self.cape_pose(
            body_rot_deg,
            lerp(partial, self.walk_dist_o, self.walk_dist),
            lerp(partial, self.bob_o, self.bob),
            0.0,
            partial,
        )
    }

    /// The body of `AvatarBob::cape`, `crates/sunrise-client-render/src/camera.rs:1104-1124`.
    fn cape_pose(
        &self,
        body_rot_deg: f32,
        walk: f32,
        bob: f32,
        fall_flying_scale: f32,
        partial: f32,
    ) -> CapePose {
        let d: [f64; 3] = std::array::from_fn(|i| {
            lerp_d(f64::from(partial), self.cloak_o[i], self.cloak[i]) - self.position[i]
        });
        // `Mth.sin` / `Mth.cos` of the body turn; note the negated cosine.
        let rad = f64::from(body_rot_deg * DEG_TO_RAD);
        let (sin, cos) = (f64::from(vanilla_sin(rad)), f64::from(-vanilla_cos(rad)));
        let mut flap = clamp(d[1] as f32 * 10.0, -6.0, 32.0);
        let lean = clamp(
            (d[0] * sin + d[2] * cos) as f32 * 100.0 * (1.0 - fall_flying_scale),
            0.0,
            150.0,
        );
        let lean2 = clamp((d[0] * cos - d[2] * sin) as f32 * 100.0, -20.0, 20.0);
        // The walk sway: `sin(walk * 6) * 32 * bob`.
        flap += vanilla_sin(f64::from(walk * 6.0)) * 32.0 * bob;
        CapePose { flap, lean, lean2 }
    }
}

// ---------------------------------------------------------------------------------------------
// Cape geometry
// ---------------------------------------------------------------------------------------------

/// `player#cape` → `body` → `cape` pivot in model-root texels, from the prepared resources
/// (`entity-models.json`, key `minecraft:player#cape`): 2 texels behind the body's centre, at
/// the body pivot's own height. Vanilla `PlayerCapeModel`:
/// `PartPose.offsetAndRotation(0, 0, 2, 0, π, 0)`.
const CAPE_PIVOT: [f32; 3] = [0.0, 0.0, 2.0];

/// The cape's six faces in cape-part-local texels, verbatim from `entity-models.json`
/// (`minecraft:player#cape`, `children.body.children.cape.polygons`): a 10 x 16 x 1 box spanning
/// x -5..5, y 0..16, z -1..0 with **no** inflation (the exporter bakes growth, and the cape box
/// has none). Face order is vanilla `Cube` polygon order — down, up, -x, -z, +x, +z — with
/// corners counter-clockwise seen from outside.
const CAPE_QUADS: [Quad; 6] = [
    // normal [0, -1, 0]
    Quad {
        pos: [
            [5.0, 0.0, 0.0],
            [-5.0, 0.0, 0.0],
            [-5.0, 0.0, -1.0],
            [5.0, 0.0, -1.0],
        ],
        uv: [
            [0.171_875, 0.0],
            [0.015_625, 0.0],
            [0.015_625, 0.031_25],
            [0.171_875, 0.031_25],
        ],
    },
    // normal [0, 1, 0]
    Quad {
        pos: [
            [5.0, 16.0, -1.0],
            [-5.0, 16.0, -1.0],
            [-5.0, 16.0, 0.0],
            [5.0, 16.0, 0.0],
        ],
        uv: [
            [0.328_125, 0.031_25],
            [0.171_875, 0.031_25],
            [0.171_875, 0.0],
            [0.328_125, 0.0],
        ],
    },
    // normal [-1, 0, 0]
    Quad {
        pos: [
            [-5.0, 0.0, -1.0],
            [-5.0, 0.0, 0.0],
            [-5.0, 16.0, 0.0],
            [-5.0, 16.0, -1.0],
        ],
        uv: [
            [0.015_625, 0.031_25],
            [0.0, 0.031_25],
            [0.0, 0.531_25],
            [0.015_625, 0.531_25],
        ],
    },
    // normal [0, 0, -1] — the outer face once the part is turned 180 degrees.
    Quad {
        pos: [
            [5.0, 0.0, -1.0],
            [-5.0, 0.0, -1.0],
            [-5.0, 16.0, -1.0],
            [5.0, 16.0, -1.0],
        ],
        uv: [
            [0.171_875, 0.031_25],
            [0.015_625, 0.031_25],
            [0.015_625, 0.531_25],
            [0.171_875, 0.531_25],
        ],
    },
    // normal [1, 0, 0]
    Quad {
        pos: [
            [5.0, 0.0, 0.0],
            [5.0, 0.0, -1.0],
            [5.0, 16.0, -1.0],
            [5.0, 16.0, 0.0],
        ],
        uv: [
            [0.187_5, 0.031_25],
            [0.171_875, 0.031_25],
            [0.171_875, 0.531_25],
            [0.187_5, 0.531_25],
        ],
    },
    // normal [0, 0, 1] — the inner face (against the player's back).
    Quad {
        pos: [
            [-5.0, 0.0, 0.0],
            [5.0, 0.0, 0.0],
            [5.0, 16.0, 0.0],
            [-5.0, 16.0, 0.0],
        ],
        uv: [
            [0.343_75, 0.031_25],
            [0.187_5, 0.031_25],
            [0.187_5, 0.531_25],
            [0.343_75, 0.531_25],
        ],
    },
];

/// `HumanoidModel.setupAnim`'s crouch: the body sinks 3.2 texels and tips 0.5 rad forward
/// (`crates/sunrise-client/src/mobs/anim.rs:981-988`). The cape hangs off the body, so it
/// inherits both.
const CROUCH_BODY_Y: f32 = 3.2;
const CROUCH_BODY_X_ROT: f32 = 0.5;

/// `CapeLayer` moves a cape out over a chestplate: `translate(0, -0.053125, 0.06875)` blocks,
/// applied after the model flip, i.e. in model-root space
/// (`crates/sunrise-client/src/game/interface/perspective.rs:1368`; the Java is
/// `render/NonHumanCapeLayer.java:95-97`). In texels: 0.85 texels *up* (model y is down) and
/// 1.1 texels *back* (+z is behind).
const CHESTPLATE_OFFSET: [f32; 3] = [0.0, -0.85, 1.1];

/// The cape's six quads in vanilla model-root space (texels), for one 64x32 frame.
///
/// Reproduces `CapeLayer` + `PlayerCapeModel`: the body's crouch pose, the cape's pivot, then
/// vanilla's rotation chain
/// `rot_y(-180°) * rot_x(6° + lean/2 + flap) * rot_z(lean2/2) * rot_y(180° - lean2/2)`
/// (`crates/sunrise-client/src/mobs/render.rs:1843-1849`). The model's own baked
/// `rot_y(180°)` cancels the chain's leading `rot_y(-180°)`, so the part's final rotation is
/// `rot_x(6° + lean/2 + flap) * rot_z(lean2/2) * rot_y(180° - lean2/2)` — exactly the quaternion
/// product Sunrise builds, since it also starts from the model's baked pose.
///
/// `wearing_chest_armor` adds vanilla's chestplate offset; `crouching` adds the body tilt.
pub fn cape_quads(pose: &CapePose, crouching: bool, wearing_chest_armor: bool) -> Vec<Quad> {
    let mut m = IDENTITY;
    if wearing_chest_armor {
        m = mul(&m, &translation(CHESTPLATE_OFFSET));
    }
    if crouching {
        m = mul(&m, &translation([0.0, CROUCH_BODY_Y, 0.0]));
        m = mul(&m, &rotation_x(CROUCH_BODY_X_ROT));
    }
    m = mul(&m, &translation(CAPE_PIVOT));
    let half_lean2 = (pose.lean2 / 2.0).to_radians();
    m = mul(
        &m,
        &rotation_x((6.0 + pose.lean / 2.0 + pose.flap).to_radians()),
    );
    m = mul(&m, &rotation_z(half_lean2));
    m = mul(&m, &rotation_y(std::f32::consts::PI - half_lean2));

    CAPE_QUADS
        .iter()
        .map(|q| Quad {
            pos: q.pos.map(|p| transform_point(&m, p)),
            uv: q.uv,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Elytra
// ---------------------------------------------------------------------------------------------

/// `WingsLayer` / `ElytraLayer` moves the wings 0.125 blocks back so they clear the body
/// (`crates/sunrise-client/src/game/interface/perspective.rs:1278`): 2 texels of +z.
const ELYTRA_OFFSET: [f32; 3] = [0.0, 0.0, 2.0];

/// `left_wing` pivot (model-root texels) — `entity-models.json`, `minecraft:elytra#main`.
const LEFT_WING_PIVOT: [f32; 3] = [5.0, 0.0, 0.0];
/// `right_wing` pivot — same model.
const RIGHT_WING_PIVOT: [f32; 3] = [-5.0, 0.0, 0.0];

/// A crouching wearer's wings drop 3 texels: `p[1] = if crouching { 3.0 } else { 0.0 }`
/// (`crates/sunrise-client/src/game/interface/perspective.rs:1283`).
const CROUCH_WING_Y: f32 = 3.0;

/// `left_wing` faces, verbatim from `entity-models.json` (`minecraft:elytra#main`): a
/// 12 x 22 x 4 box (10 x 20 x 2 with vanilla's 1-texel growth, which the exporter baked) spanning
/// x -11..1, y -1..21, z -1..3.
const LEFT_WING_QUADS: [Quad; 6] = [
    // normal [0, -1, 0]
    Quad {
        pos: [
            [1.0, -1.0, 3.0],
            [-11.0, -1.0, 3.0],
            [-11.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
        ],
        uv: [
            [0.531_25, 0.0],
            [0.375, 0.0],
            [0.375, 0.062_5],
            [0.531_25, 0.062_5],
        ],
    },
    // normal [0, 1, 0]
    Quad {
        pos: [
            [1.0, 21.0, -1.0],
            [-11.0, 21.0, -1.0],
            [-11.0, 21.0, 3.0],
            [1.0, 21.0, 3.0],
        ],
        uv: [
            [0.687_5, 0.062_5],
            [0.531_25, 0.062_5],
            [0.531_25, 0.0],
            [0.687_5, 0.0],
        ],
    },
    // normal [-1, 0, 0]
    Quad {
        pos: [
            [-11.0, -1.0, -1.0],
            [-11.0, -1.0, 3.0],
            [-11.0, 21.0, 3.0],
            [-11.0, 21.0, -1.0],
        ],
        uv: [
            [0.375, 0.062_5],
            [0.343_75, 0.062_5],
            [0.343_75, 0.687_5],
            [0.375, 0.687_5],
        ],
    },
    // normal [0, 0, -1]
    Quad {
        pos: [
            [1.0, -1.0, -1.0],
            [-11.0, -1.0, -1.0],
            [-11.0, 21.0, -1.0],
            [1.0, 21.0, -1.0],
        ],
        uv: [
            [0.531_25, 0.062_5],
            [0.375, 0.062_5],
            [0.375, 0.687_5],
            [0.531_25, 0.687_5],
        ],
    },
    // normal [1, 0, 0]
    Quad {
        pos: [
            [1.0, -1.0, 3.0],
            [1.0, -1.0, -1.0],
            [1.0, 21.0, -1.0],
            [1.0, 21.0, 3.0],
        ],
        uv: [
            [0.562_5, 0.062_5],
            [0.531_25, 0.062_5],
            [0.531_25, 0.687_5],
            [0.562_5, 0.687_5],
        ],
    },
    // normal [0, 0, 1]
    Quad {
        pos: [
            [-11.0, -1.0, 3.0],
            [1.0, -1.0, 3.0],
            [1.0, 21.0, 3.0],
            [-11.0, 21.0, 3.0],
        ],
        uv: [
            [0.718_75, 0.062_5],
            [0.562_5, 0.062_5],
            [0.562_5, 0.687_5],
            [0.718_75, 0.687_5],
        ],
    },
];

/// `right_wing` faces, verbatim from `entity-models.json` (`minecraft:elytra#main`): the same
/// box mirrored across x, so the exporter baked flipped (`.mirror()`) UVs into these.
const RIGHT_WING_QUADS: [Quad; 6] = [
    // normal [0, -1, 0]
    Quad {
        pos: [
            [-1.0, -1.0, -1.0],
            [11.0, -1.0, -1.0],
            [11.0, -1.0, 3.0],
            [-1.0, -1.0, 3.0],
        ],
        uv: [
            [0.531_25, 0.062_5],
            [0.375, 0.062_5],
            [0.375, 0.0],
            [0.531_25, 0.0],
        ],
    },
    // normal [0, 1, 0]
    Quad {
        pos: [
            [-1.0, 21.0, 3.0],
            [11.0, 21.0, 3.0],
            [11.0, 21.0, -1.0],
            [-1.0, 21.0, -1.0],
        ],
        uv: [
            [0.687_5, 0.0],
            [0.531_25, 0.0],
            [0.531_25, 0.062_5],
            [0.687_5, 0.062_5],
        ],
    },
    // normal [1, 0, 0]
    Quad {
        pos: [
            [11.0, 21.0, -1.0],
            [11.0, 21.0, 3.0],
            [11.0, -1.0, 3.0],
            [11.0, -1.0, -1.0],
        ],
        uv: [
            [0.375, 0.687_5],
            [0.343_75, 0.687_5],
            [0.343_75, 0.062_5],
            [0.375, 0.062_5],
        ],
    },
    // normal [0, 0, -1]
    Quad {
        pos: [
            [-1.0, 21.0, -1.0],
            [11.0, 21.0, -1.0],
            [11.0, -1.0, -1.0],
            [-1.0, -1.0, -1.0],
        ],
        uv: [
            [0.531_25, 0.687_5],
            [0.375, 0.687_5],
            [0.375, 0.062_5],
            [0.531_25, 0.062_5],
        ],
    },
    // normal [-1, 0, 0]
    Quad {
        pos: [
            [-1.0, 21.0, 3.0],
            [-1.0, 21.0, -1.0],
            [-1.0, -1.0, -1.0],
            [-1.0, -1.0, 3.0],
        ],
        uv: [
            [0.562_5, 0.687_5],
            [0.531_25, 0.687_5],
            [0.531_25, 0.062_5],
            [0.562_5, 0.062_5],
        ],
    },
    // normal [0, 0, 1]
    Quad {
        pos: [
            [11.0, 21.0, 3.0],
            [-1.0, 21.0, 3.0],
            [-1.0, -1.0, 3.0],
            [11.0, -1.0, 3.0],
        ],
        uv: [
            [0.718_75, 0.687_5],
            [0.562_5, 0.687_5],
            [0.562_5, 0.062_5],
            [0.718_75, 0.062_5],
        ],
    },
];

/// The elytra pose for one frame: the eased wing angles plus the wearer's stance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ElytraState {
    /// `ElytraAnimationState`'s angles in RADIANS, x/y/z as `LivingEntity.elytraAnimationState`
    /// holds them (`crates/sunrise-client/src/mobs.rs:6065-6105`). [`ElytraMotion`] produces
    /// them; they are not the model's baked values, they replace them.
    pub angles: [f32; 3],
    /// Whether the wearer crouches (drops the wings 3 texels).
    pub crouching: bool,
}

impl ElytraState {
    /// The angles a standing wearer eases to (`ElytraAnimation::RESTING`, `mobs.rs:6071-6075`):
    /// 15 degrees about x and -15 about z, which is also the elytra model's baked pose.
    pub const RESTING: [f32; 3] = [
        std::f32::consts::PI / 12.0,
        0.0,
        -std::f32::consts::PI / 12.0,
    ];

    /// A standing wearer at rest.
    pub fn standing() -> Self {
        Self {
            angles: Self::RESTING,
            crouching: false,
        }
    }

    /// A crouching wearer's eased angles, `[2π/9, 0.08726646, -π/4]`
    /// (`crates/sunrise-client/src/mobs.rs:6093-6094`).
    pub fn crouching() -> Self {
        Self {
            angles: [PI_2_OVER_9, 0.087_266_46, -std::f32::consts::FRAC_PI_4],
            crouching: true,
        }
    }

    /// Gliding angles for `ratio` = `1 - (|velocity.y| / |velocity|)^1.5` (0 for a level glide,
    /// toward 1 for a dive) — `crates/sunrise-client/src/mobs.rs:6079-6092`.
    pub fn gliding(ratio: f32) -> Self {
        use std::f32::consts::{FRAC_PI_2, PI};
        let ratio = ratio.clamp(0.0, 1.0);
        Self {
            angles: [
                PI / 12.0 + (PI / 9.0 - PI / 12.0) * ratio,
                0.0,
                -PI / 12.0 + (-FRAC_PI_2 + PI / 12.0) * ratio,
            ],
            crouching: false,
        }
    }
}

/// `2π/9`, the crouch target's x angle (`crates/sunrise-client/src/mobs.rs:6094`).
const PI_2_OVER_9: f32 = std::f32::consts::PI * 2.0 / 9.0;

/// `LivingEntity.elytraAnimationState`: the eased wing angles, ticked at 20 Hz and interpolated
/// per frame. Ported from `ElytraAnimation` (`crates/sunrise-client/src/mobs.rs:6065-6105`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ElytraMotion {
    old: [f32; 3],
    angles: [f32; 3],
}

impl ElytraMotion {
    pub fn new() -> Self {
        Self::default()
    }

    /// `ElytraAnimation::tick`, once per game tick.
    ///
    /// Which inputs a layer can get: `gliding` (`LivingRenderState.pose == Pose::FallFlying`)
    /// and `crouching` (`Pose::Crouching`) are in the render state. The **velocity** is not, so
    /// the dive ratio must be guessed — pass `gliding && velocity.is_some()` from a tick hook if
    /// you can, otherwise `1.0` (the wings fully spread, the common case) while gliding.
    pub fn tick(&mut self, gliding: bool, crouching: bool, velocity: [f32; 3]) {
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
        self.old = self.angles;
        let target = if gliding {
            let length =
                (velocity[0] * velocity[0] + velocity[1] * velocity[1] + velocity[2] * velocity[2])
                    .sqrt();
            // Sunrise computes this in f64 then narrows (`jmath::pow`).
            let ratio = if velocity[1] < 0.0 && length > 0.0 {
                1.0 - (f64::from(-velocity[1]) / f64::from(length)).powf(1.5) as f32
            } else {
                1.0
            };
            [
                PI / 12.0 + (PI / 9.0 - PI / 12.0) * ratio,
                0.0,
                -PI / 12.0 + (-FRAC_PI_2 + PI / 12.0) * ratio,
            ]
        } else if crouching {
            [PI_2_OVER_9, 0.087_266_46, -FRAC_PI_4]
        } else {
            ElytraState::RESTING
        };
        for (angle, target) in self.angles.iter_mut().zip(target) {
            *angle += (target - *angle) * 0.3;
        }
    }

    /// `ElytraAnimation::angles`: the eased angles for this frame.
    pub fn angles(&self, partial: f32) -> [f32; 3] {
        std::array::from_fn(|i| self.old[i] + (self.angles[i] - self.old[i]) * partial)
    }

    /// Both wings' angles plus `crouching`, ready for [`elytra_quads`].
    pub fn state(&self, crouching: bool, partial: f32) -> ElytraState {
        ElytraState {
            angles: self.angles(partial),
            crouching,
        }
    }
}

/// Both wings' quads in vanilla model-root space (texels), for one 64x32 frame.
///
/// Reproduces `Game::wings_geometry` (`perspective.rs:1232-1311`): the model is drawn on the
/// wearer's base transform moved 0.125 blocks back, with each wing's pose replaced by
/// `[x, y, z, angles[0], invert * angles[1], invert * angles[2]]` where `invert` is +1 for the
/// left wing and -1 for the right, and the y translation is 3 texels for a crouching wearer.
/// A part's pose composes as `translate * rot_z * rot_y * rot_x` (`mobs.rs:6018-6026`).
pub fn elytra_quads(state: ElytraState) -> Vec<Quad> {
    let mut out = Vec::with_capacity(12);
    let y = if state.crouching { CROUCH_WING_Y } else { 0.0 };
    let offset = translation(ELYTRA_OFFSET);
    // (pivot, invert, quads): the left wing turns +angles[1..3], the right one -angles[1..3].
    for (pivot, invert, quads) in [
        (LEFT_WING_PIVOT, 1.0f32, &LEFT_WING_QUADS),
        (RIGHT_WING_PIVOT, -1.0f32, &RIGHT_WING_QUADS),
    ] {
        let mut m = mul(&offset, &translation([pivot[0], y, pivot[2]]));
        m = mul(&m, &rotation_z(invert * state.angles[2]));
        m = mul(&m, &rotation_y(invert * state.angles[1]));
        m = mul(&m, &rotation_x(state.angles[0]));
        for q in quads {
            out.push(Quad {
                pos: q.pos.map(|p| transform_point(&m, p)),
                uv: q.uv,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden corner tolerance: the expectations below are decimal truncations of the exact
    /// rotation, and the module computes in f32.
    const EPS: f32 = 2.0e-3;

    fn close(got: [f32; 3], want: [f32; 3]) -> bool {
        (0..3).all(|i| (got[i] - want[i]).abs() <= EPS)
    }

    fn assert_corner(got: [f32; 3], want: [f32; 3], what: &str) {
        assert!(
            close(got, want),
            "{what}: got {got:?}, want {want:?} (tolerance {EPS})"
        );
    }

    fn normal(q: &Quad) -> [f32; 3] {
        let e1: [f32; 3] = std::array::from_fn(|i| q.pos[1][i] - q.pos[0][i]);
        let e2: [f32; 3] = std::array::from_fn(|i| q.pos[2][i] - q.pos[0][i]);
        [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ]
    }

    // -- vanilla maths ------------------------------------------------------------------------

    #[test]
    fn sine_table_is_vanilla_mth() {
        // `Mth.SIN` is exact at zero and at a quarter turn, and quantized to 1/10430.378 rad.
        assert_eq!(vanilla_sin(0.0), 0.0);
        assert_eq!(vanilla_sin(std::f64::consts::FRAC_PI_2), 1.0);
        assert_eq!(vanilla_cos(0.0), 1.0);
        // `Mth.sin(5.4)` = table[(5.4 * 10430.3783…) & 65535] = sin(56324 / 10430.3783…).
        assert!((vanilla_sin(5.4) - -0.772_767_1).abs() < 1.0e-6);
        // The quantization error stays under one table step's worth of sine.
        for i in 0..1000 {
            let a = f64::from(i) * 0.017_3;
            assert!((f64::from(vanilla_sin(a)) - a.sin()).abs() < 1.0e-3);
        }
    }

    // -- cape pose ----------------------------------------------------------------------------

    /// A remote player's entity is re-created with the same network id but `age` back at 0 (it
    /// left tracking range and came back, respawned, or changed dimension). If the chase were
    /// keyed only on `last_tick`, `elapsed` would stay <= 0 for as long as the *old* lifetime's
    /// age and the trail would freeze wherever it was — a constant world-space offset that the
    /// body turn then swings into a plank (`lean` up to 150 degrees).
    #[test]
    fn a_restarted_age_re_primes_the_trail() {
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        for tick in 1..=40 {
            motion.update([0.0, 0.0, 0.0], tick as f32);
        }
        // Five blocks away: not far enough to hit the `step` teleport snap.
        motion.update([5.0, 0.0, 0.0], 0.0);
        assert_eq!(motion.cloak(1.0), [5.0, 0.0, 0.0], "the trail must re-prime");
        // Still winding the age back further, as a slow first second looks.
        for tick in 0..=20 {
            motion.update([5.0, 0.0, 0.0], tick as f32);
            for body in [0.0f32, 90.0, 180.0, 270.0] {
                let pose = motion.pose(body, 0.0, 0.0, false, 0.5);
                assert!(
                    pose.lean.abs() < 0.01 && pose.lean2.abs() < 0.01,
                    "body {body} at age {tick}: {pose:?}"
                );
            }
        }
        // The chase still works afterwards: a 0.1-block tick keeps 75% of the gap.
        motion.update([5.1, 0.0, 0.0], 21.0);
        assert!((motion.cloak(1.0)[0] - 5.025).abs() < 1.0e-9);
        assert!((motion.pose(0.0, 0.0, 0.0, false, 1.0).lean2 - 7.5).abs() < 1.0e-4);
    }

    /// A gap longer than the step cap is a discontinuity (a stall, a re-added entity whose age
    /// kept rising), not a chase: the trail is put on the player instead of eased from a stale
    /// spot, which would otherwise leave a permanent lean.
    #[test]
    fn a_long_age_gap_re_primes_the_trail() {
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        motion.update([0.0, 0.0, 0.0], 1.0);
        // The entity appears again at age 100, three blocks away.
        motion.update([0.0, 0.0, 3.0], 100.0);
        assert_eq!(motion.cloak(1.0), [0.0, 0.0, 3.0]);
        assert_eq!(
            motion.pose(0.0, 0.0, 0.0, false, 1.0),
            CapePose {
                flap: 0.0,
                lean: 0.0,
                lean2: 0.0
            }
        );
    }

    #[test]
    fn standing_still_pose_is_zero() {
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        for tick in 1..=40 {
            motion.update([0.0, 0.0, 0.0], tick as f32);
            let pose = motion.pose(0.0, 0.0, 0.0, false, 0.5);
            assert_eq!(
                pose,
                CapePose {
                    flap: 0.0,
                    lean: 0.0,
                    lean2: 0.0
                }
            );
        }
    }

    #[test]
    fn walking_adds_the_sin_walk_sway() {
        // walk_pos 6 → walk_dist 6 * 0.15 = 0.9; walk_speed 1.0 → bob min(0.1, 0.25) = 0.1;
        // flap = sin(0.9 * 6) * 32 * 0.1 = -0.7727671 * 3.2.
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        let pose = motion.pose(0.0, 6.0, 1.0, false, 1.0);
        assert!((pose.flap - -2.472_854_9).abs() < 1.0e-4, "{pose:?}");
        assert_eq!(pose.lean, 0.0);
        assert_eq!(pose.lean2, 0.0);
        // No walk state, no sway.
        let still = motion.pose(0.0, 0.0, 0.0, false, 1.0);
        assert_eq!(still.flap, 0.0);
    }

    #[test]
    fn cloak_chase_eases_a_quarter_of_the_way_per_tick() {
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0); // primes the trail at the player
        assert_eq!(motion.cloak(1.0), [0.0, 0.0, 0.0]);
        // One whole tick of a 0.1-block step: the trail keeps 75% of the gap.
        motion.update([0.1, 0.0, 0.0], 1.0);
        let cloak = motion.cloak(1.0);
        assert!((cloak[0] - 0.025).abs() < 1.0e-9, "{cloak:?}");
        // Same tick seen at partial 0: the previous trail.
        assert_eq!(motion.cloak(0.0), [0.0, 0.0, 0.0]);
        // d = cloak - position = 0.025 - 0.1 = -0.075, so lean2 = -d.x * 100 = 7.5 at body 0.
        let pose = motion.pose(0.0, 0.0, 0.0, false, 1.0);
        assert!((pose.lean2 - 7.5).abs() < 1.0e-4, "{pose:?}");
        assert_eq!(pose.lean, 0.0);
        assert_eq!(pose.flap, 0.0);
        // Half a tick later the trail is halfway between 0 and 0.025: lean2 = 8.75.
        let half = motion.pose(0.0, 0.0, 0.0, false, 0.5);
        assert!((half.lean2 - 8.75).abs() < 1.0e-4, "{half:?}");
    }

    #[test]
    fn cloak_snaps_on_a_teleport() {
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        motion.update([20.0, 0.0, 0.0], 1.0);
        // |d| > 10 puts the trail (and its previous tick) on the player: no lean at all.
        assert_eq!(motion.cloak(0.0), [20.0, 0.0, 0.0]);
        assert_eq!(motion.cloak(1.0), [20.0, 0.0, 0.0]);
        let pose = motion.pose(0.0, 0.0, 0.0, false, 1.0);
        assert_eq!(
            pose,
            CapePose {
                flap: 0.0,
                lean: 0.0,
                lean2: 0.0
            }
        );
    }

    #[test]
    fn lean_follows_the_body_turn() {
        // A trail 0.05 behind in z with the body facing south (0): cos = -cos(0) = -1, so
        // lean = -d.z * 100 = 5 and lean2 = 0.
        let mut motion = CapeMotion::new();
        motion.update([0.0; 3], 0.0); // the trail starts on the player
        motion.update([0.0, 0.0, 0.05], 0.0);
        let pose = motion.pose(0.0, 0.0, 0.0, false, 0.0);
        assert!((pose.lean - 5.0).abs() < 1.0e-4, "{pose:?}");
        assert!(pose.lean2.abs() < 1.0e-4, "{pose:?}");
        // Body west (90 degrees): sin = 1, cos = 0, so the same trail gives no lean and no
        // swing; a trail 0.05 behind in +x gives lean = 5.
        let mut west = CapeMotion::new();
        west.update([0.0; 3], 0.0);
        west.update([-0.05, 0.0, 0.0], 0.0);
        let pose = west.pose(90.0, 0.0, 0.0, false, 0.0);
        assert!((pose.lean - 5.0).abs() < 1.0e-4, "{pose:?}");
        // Sideways drift at body 0 is all lean2: d.x = -0.05 gives lean2 = -d.x * 100 = 5.
        let mut side = CapeMotion::new();
        side.update([0.0; 3], 0.0);
        side.update([0.05, 0.0, 0.0], 0.0);
        let pose = side.pose(0.0, 0.0, 0.0, false, 0.0);
        assert!((pose.lean2 - 5.0).abs() < 1.0e-4, "{pose:?}");
    }

    #[test]
    fn flap_falls_and_clamps_like_vanilla() {
        // The trail half a block above the player: flap = -0.5 * 10 = -5.
        let mut motion = CapeMotion::new();
        motion.update([0.0; 3], 0.0);
        motion.update([0.0, 0.5, 0.0], 0.0);
        assert!((motion.pose(0.0, 0.0, 0.0, false, 0.0).flap - -5.0).abs() < 1.0e-5);
        // Three blocks above the player clamps to vanilla's -6 floor.
        let mut high = CapeMotion::new();
        high.update([0.0; 3], 0.0);
        high.update([0.0, 3.0, 0.0], 0.0);
        assert_eq!(high.pose(0.0, 0.0, 0.0, false, 0.0).flap, -6.0);
        // Five blocks below clamps to the 32 ceiling.
        let mut low = CapeMotion::new();
        low.update([0.0; 3], 0.0);
        low.update([0.0, -5.0, 0.0], 0.0);
        assert_eq!(low.pose(0.0, 0.0, 0.0, false, 0.0).flap, 32.0);
    }

    #[test]
    fn crouching_does_not_change_the_cape_angles() {
        // Vanilla's `extractCapeState` has no crouch term; the body tilt is geometry only.
        let mut motion = CapeMotion::new();
        motion.update([0.0; 3], 0.0);
        motion.update([0.0, 0.0, 0.05], 0.0);
        assert_eq!(
            motion.pose(30.0, 4.0, 0.6, false, 0.4),
            motion.pose(30.0, 4.0, 0.6, true, 0.4)
        );
    }

    #[test]
    fn gliding_pins_the_lean() {
        let mut motion = CapeMotion::new();
        motion.update([0.0; 3], 0.0);
        motion.update([0.0, 0.0, 0.05], 0.0);
        assert!((motion.pose(0.0, 0.0, 0.0, false, 0.0).lean - 5.0).abs() < 1.0e-4);
        assert_eq!(motion.pose_gliding(0.0, 0.0, 0.0, 1.0, 0.0).lean, 0.0);
        // fallFlyingScale 0 is the standing case.
        assert!((motion.pose_gliding(0.0, 0.0, 0.0, 0.0, 0.0).lean - 5.0).abs() < 1.0e-4);
    }

    // -- the glide and swim ramps ---------------------------------------------------------

    #[test]
    fn the_glide_tilt_eases_in_over_ten_ticks() {
        // Engine `AvatarRenderer.setupRotations`: `scale = min(ticks * ticks / 100, 1)` and the
        // whole body tilts by `scale * (-90 - pitch)`. A player who just started gliding is still
        // upright; a layer that used the full tilt from its first frame would fly off the body.
        assert_eq!(glide_scale(0.0), 0.0);
        assert!((glide_scale(5.0) - 0.25).abs() < 1e-6);
        assert!((glide_scale(7.5) - 0.5625).abs() < 1e-6);
        assert_eq!(glide_scale(10.0), 1.0);
        assert_eq!(glide_scale(20.0), 1.0);
        // A bad tick count never tilts, and a negative one is clamped to the start.
        assert_eq!(glide_scale(f32::NAN), 0.0);
        assert_eq!(glide_scale(-3.0), 0.0);
    }

    fn anim_input(tick: i32) -> AnimInput {
        AnimInput { tick_count: Some(tick), ..AnimInput::default() }
    }

    #[test]
    fn the_swim_amount_eases_in_and_back_out() {
        // `updateSwimAmount`: +0.09 a tick while visually swimming, -0.09 a tick after, so the
        // body (and with it every cosmetic) gets up over eleven ticks instead of snapping upright.
        let mut a = AvatarAnim::default();
        a.advance(anim_input(100));
        assert_eq!(a.swim_amount(1.0), 0.0);
        for t in 101..=105 {
            a.advance(AnimInput { pose_swimming: true, in_water: true, ..anim_input(t) });
        }
        assert!((a.swim_amount(1.0) - 0.45).abs() < 1e-5);
        assert!((a.swim_amount(0.5) - 0.405).abs() < 1e-5, "lerps the last two ticks");
        assert!(a.visually_swimming && a.in_water);
        // Out of the pose (the crawl/swim ends): it eases back down, not to zero at once.
        a.advance(anim_input(106));
        assert!((a.swim_amount(1.0) - 0.36).abs() < 1e-5);
        assert!(!a.visually_swimming);
        for t in 107..=111 {
            a.advance(anim_input(t));
        }
        assert_eq!(a.swim_amount(1.0), 0.0);
    }

    #[test]
    fn a_landed_glide_still_counts_as_visually_swimming() {
        // The gliding pose without the glide flag (the tick a glide ends) is `isVisuallySwimming`.
        let mut a = AvatarAnim::default();
        a.advance(anim_input(1));
        a.advance(AnimInput { pose_fall_flying: true, ..anim_input(2) });
        assert!(a.visually_swimming);
        a.advance(AnimInput { pose_fall_flying: true, fall_flying: true, fall_fly_ticks: Some(1), ..anim_input(3) });
        assert!(!a.visually_swimming);
    }

    #[test]
    fn the_glide_scale_uses_the_games_own_tick_count() {
        let mut a = AvatarAnim::default();
        a.advance(anim_input(10));
        assert_eq!(a.glide_scale(0.5), 0.0);
        a.advance(AnimInput { fall_flying: true, fall_fly_ticks: Some(5), ..anim_input(11) });
        assert!((a.glide_scale(0.0) - 0.25).abs() < 1e-6);
        assert!((a.glide_scale(0.5) - 0.3025).abs() < 1e-6);
    }

    #[test]
    fn another_players_glide_ticks_are_counted_like_the_game_counts_them() {
        // On a client the API reads the glide count of the local player only; another player's
        // is kept as `tick_avatar_pose` keeps it: +1 every gliding tick, 0 otherwise.
        let mut a = AvatarAnim::default();
        a.advance(anim_input(1));
        for t in 2..=6 {
            a.advance(AnimInput { fall_flying: true, pose_fall_flying: true, ..anim_input(t) });
        }
        assert_eq!(a.fall_fly_ticks, 5);
        assert!((a.glide_scale(0.0) - 0.25).abs() < 1e-6);
        a.advance(anim_input(7));
        assert_eq!(a.fall_fly_ticks, 0);
        assert_eq!(a.glide_scale(0.5), 0.0);
    }

    #[test]
    fn a_paused_game_does_not_advance_the_ease() {
        let mut a = AvatarAnim::default();
        a.advance(anim_input(50));
        a.advance(AnimInput { pose_swimming: true, ..anim_input(51) });
        let before = a;
        // The tick hook runs while paused; the entity's tick count does not move.
        a.advance(AnimInput { pose_swimming: true, ..anim_input(51) });
        assert_eq!(a, before);
        // Two ticks in one call (a slow frame) step twice.
        a.advance(AnimInput { pose_swimming: true, ..anim_input(53) });
        assert!((a.swim_amount(1.0) - 0.27).abs() < 1e-5);
    }

    #[test]
    fn a_restarted_or_new_entity_settles_on_its_inputs() {
        // First sight of a player mid-swim: already lying down.
        let mut a = AvatarAnim::default();
        a.advance(AnimInput { pose_swimming: true, in_water: true, ..anim_input(400) });
        assert_eq!(a.swim_amount(0.0), 1.0);
        // Its tick count restarts (re-added under the same id): settle again rather than step.
        a.advance(anim_input(3));
        assert_eq!(a.swim_amount(0.0), 0.0);
    }

    #[test]
    fn the_wings_ease_open_with_the_glide() {
        // `ElytraAnimation`: 30 % of the way a tick, so the wings open over several ticks.
        let mut a = AvatarAnim::default();
        a.advance(anim_input(0));
        let rest = a.elytra.angles(1.0);
        a.advance(AnimInput { fall_flying: true, fall_fly_ticks: Some(1), velocity: [0.5, 0.0, 0.0], ..anim_input(1) });
        let one = a.elytra.angles(1.0)[2];
        let target = -std::f32::consts::FRAC_PI_2;
        assert!(one < rest[2] && one > target, "{one}");
        assert!((one - (rest[2] + (target - rest[2]) * 0.3)).abs() < 1e-5);
    }

    #[test]
    fn a_straight_glide_does_not_bank() {
        // Facing -x (yaw 90) and moving -x: the flight axis is the look direction.
        assert!(glide_bank_deg(90.0, 0.0, [-0.5, -0.1, 0.0], [-0.6, -0.1, 0.0], 0.5).abs() < 1e-4);
        // A vertical dive has no horizontal heading to disagree with.
        assert_eq!(glide_bank_deg(90.0, 0.0, [0.0, -0.6, 0.0], [0.0, -0.6, 0.0], 0.0), 0.0);
        // No motion at all.
        assert_eq!(glide_bank_deg(33.0, 12.0, [0.0; 3], [0.0; 3], 0.5), 0.0);
    }

    #[test]
    fn a_glide_across_the_look_direction_banks_a_quarter_turn_each_way() {
        // Facing +z (yaw 0) but moving +x: the velocity is 90 degrees off the look direction. The
        // sign follows the cross product, so the two sides bank opposite ways.
        let east = glide_bank_deg(0.0, 0.0, [0.5, 0.0, 0.0], [0.5, 0.0, 0.0], 0.0);
        let west = glide_bank_deg(0.0, 0.0, [-0.5, 0.0, 0.0], [-0.5, 0.0, 0.0], 0.0);
        assert!((east - 90.0).abs() < 1e-3, "{east}");
        assert!((west + 90.0).abs() < 1e-3, "{west}");
    }

    #[test]
    fn the_glide_bank_lerps_the_velocity_with_the_partial_tick() {
        // Halfway between moving +x and moving -z: a 45 degree bank.
        let bank = glide_bank_deg(0.0, 0.0, [0.5, 0.0, 0.0], [0.0, 0.0, -0.5], 0.5);
        assert!((bank.abs() - 45.0).abs() < 1e-3, "{bank}");
    }

    #[test]
    fn the_glide_bank_ignores_bad_input() {
        assert_eq!(glide_bank_deg(f32::NAN, 0.0, [0.5; 3], [0.5; 3], 0.0), 0.0);
        assert_eq!(glide_bank_deg(0.0, 0.0, [f64::NAN; 3], [0.5; 3], 0.0), 0.0);
        assert_eq!(glide_bank_deg(0.0, 0.0, [0.5; 3], [0.5; 3], f32::INFINITY), 0.0);
    }

    #[test]
    fn the_cape_lean_unpins_as_the_glide_ramps() {
        // Vanilla's cape lean is `(1 - fallFlyingScale)` of the drift, so a third of the way into
        // the glide the lean must still be two thirds there: passing the scale instead of a
        // hard 1.0 from the first frame is what keeps the cloak on the wearer's back.
        let mut motion = CapeMotion::new();
        motion.update([0.0; 3], 0.0);
        motion.update([0.0, 0.0, 0.05], 0.0);
        let full = motion.pose_gliding(0.0, 0.0, 0.0, 1.0, 0.0).lean;
        let none = motion.pose(0.0, 0.0, 0.0, false, 0.0).lean;
        let early = motion.pose_gliding(0.0, 0.0, 0.0, glide_scale(5.0), 0.0).lean;
        assert_eq!(full, 0.0);
        assert!((none - 5.0).abs() < 1e-4);
        assert!((early - 3.75).abs() < 1e-4, "{early}");
    }

    #[test]
    fn accumulated_walk_reproduces_the_same_term() {
        // Ten ticks of 0.1 blocks: walkDist = 10 * 0.1 * 0.6 = 0.6 and bob = 0.1 * (1 - 0.6^10)
        // = 0.0993953, so flap = sin(0.6 * 6) * 32 * bob = -1.4074041.
        let mut motion = CapeMotion::new();
        motion.update([0.0, 0.0, 0.0], 0.0);
        for tick in 1..=10 {
            motion.update([0.1 * f64::from(tick), 0.0, 0.0], f32::from(tick as u8));
        }
        let pose = motion.pose_accumulated(0.0, false, 1.0);
        assert!((pose.flap - -1.407_404_1).abs() < 1.0e-4, "{pose:?}");
    }

    // -- cape geometry ------------------------------------------------------------------------

    /// The cape box at rest: `rot_y(180°)` starts it behind the body, then vanilla's 6-degree
    /// base tilt tips the hem 1 texel further back over 16 texels of height.
    #[test]
    fn cape_box_at_rest() {
        let quads = cape_quads(&CapePose::default(), false, false);
        assert_eq!(quads.len(), 6);
        let want: [[[f32; 3]; 4]; 6] = [
            // down
            [
                [-5.0, 0.0, 2.0],
                [5.0, 0.0, 2.0],
                [5.0, -0.1045, 2.9945],
                [-5.0, -0.1045, 2.9945],
            ],
            // up
            [
                [-5.0, 15.8078, 4.667],
                [5.0, 15.8078, 4.667],
                [5.0, 15.9124, 3.6725],
                [-5.0, 15.9124, 3.6725],
            ],
            // -x
            [
                [5.0, -0.1045, 2.9945],
                [5.0, 0.0, 2.0],
                [5.0, 15.9124, 3.6725],
                [5.0, 15.8078, 4.667],
            ],
            // -z, the face that shows once the part is turned
            [
                [-5.0, -0.1045, 2.9945],
                [5.0, -0.1045, 2.9945],
                [5.0, 15.8078, 4.667],
                [-5.0, 15.8078, 4.667],
            ],
            // +x
            [
                [-5.0, 0.0, 2.0],
                [-5.0, -0.1045, 2.9945],
                [-5.0, 15.8078, 4.667],
                [-5.0, 15.9124, 3.6725],
            ],
            // +z, against the player's back
            [
                [5.0, 0.0, 2.0],
                [-5.0, 0.0, 2.0],
                [-5.0, 15.9124, 3.6725],
                [5.0, 15.9124, 3.6725],
            ],
        ];
        for (face, quad) in quads.iter().enumerate() {
            for (corner, corner_want) in want[face].iter().enumerate() {
                assert_corner(
                    quad.pos[corner],
                    *corner_want,
                    &format!("cape face {face} corner {corner}"),
                );
            }
        }
        // The hem is a block below the shoulder line and behind the body's back (z = +2).
        assert!(quads[3].pos[2][1] > 15.5 && quads[3].pos[2][1] < 16.1);
        assert!(quads[3].pos[3][2] > 4.5);
    }

    #[test]
    fn cape_winding_faces_outward() {
        let quads = cape_quads(&CapePose::default(), false, false);
        let down = normal(&quads[0]);
        let up = normal(&quads[1]);
        let outer = normal(&quads[3]);
        let inner = normal(&quads[5]);
        let left = normal(&quads[2]);
        let right = normal(&quads[4]);
        // The box is y-down and z-behind: the named face's normal must point that way.
        assert!(down[1] < 0.0, "down {down:?}");
        assert!(up[1] > 0.0, "up {up:?}");
        assert!(outer[2] > 0.0, "outer {outer:?}");
        assert!(inner[2] < 0.0, "inner {inner:?}");
        assert!(left[0] > 0.0, "left {left:?}");
        assert!(right[0] < 0.0, "right {right:?}");
    }

    #[test]
    fn crouching_tilts_the_cape_with_the_body() {
        // The body sinks 3.2 texels and tips 0.5 rad forward (`anim.rs:981-988`), so the cape's
        // pivot lands at (0, 2.2411, 1.7552) and the hem swings back to z > 11.
        let quads = cape_quads(&CapePose::default(), true, false);
        assert_corner(quads[0].pos[0], [-5.0, 2.2411, 1.7552], "crouch down c0");
        assert_corner(quads[0].pos[2], [5.0, 1.6726, 2.5778], "crouch down c2");
        assert_corner(quads[1].pos[0], [-5.0, 14.8352, 11.6743], "crouch up c0");
        assert!(quads[1].pos[0][2] > 11.0);
    }

    #[test]
    fn chestplate_moves_the_cape_out_and_up() {
        let rest = cape_quads(&CapePose::default(), false, false);
        let plate = cape_quads(&CapePose::default(), false, true);
        for (a, b) in rest.iter().zip(&plate) {
            for corner in 0..4 {
                let moved: [f32; 3] = std::array::from_fn(|i| b.pos[corner][i] - a.pos[corner][i]);
                assert_corner(moved, [0.0, -0.85, 1.1], "chestplate offset");
            }
        }
    }

    #[test]
    fn cape_uvs_are_the_64x32_layout() {
        let quads = cape_quads(&CapePose::default(), false, false);
        for q in &quads {
            for uv in q.uv {
                assert!((0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1]));
                // The cape half of the frame: u 0..22/64, v 0..17/32.
                assert!(uv[0] <= 22.0 / 64.0 + 1.0e-6);
                assert!(uv[1] <= 17.0 / 32.0 + 1.0e-6);
            }
        }
        // The outer face is the region a cape texture's artwork fills: u 1..11, v 1..17.
        assert_eq!(quads[3].uv[1], [1.0 / 64.0, 1.0 / 32.0]);
        assert_eq!(quads[3].uv[2], [1.0 / 64.0, 17.0 / 32.0]);
        assert_eq!(quads[3].uv[0], [11.0 / 64.0, 1.0 / 32.0]);
        assert_eq!(quads[3].uv[3], [11.0 / 64.0, 17.0 / 32.0]);
    }

    // -- elytra -------------------------------------------------------------------------------

    #[test]
    fn elytra_at_rest() {
        let quads = elytra_quads(ElytraState::standing());
        assert_eq!(quads.len(), 12);
        // Left wing, bottom face: pivot (5, 0, 0) turned 15 degrees about x and -15 about z,
        // 2 texels back.
        let want = [
            [5.515, -1.9418, 4.639],
            [-6.0761, 1.164, 4.639],
            [-5.8082, 2.164, 0.7753],
            [5.7829, -0.9418, 0.7753],
        ];
        for (corner, corner_want) in want.iter().enumerate() {
            assert_corner(quads[0].pos[corner], *corner_want, "left wing bottom");
        }
        // The right wing is the mirror: x negated and the corners reversed.
        for (corner, corner_want) in want.iter().rev().enumerate() {
            let mirror = [-corner_want[0], corner_want[1], corner_want[2]];
            assert_corner(quads[6].pos[corner], mirror, "right wing bottom");
        }
        // Both wings span the whole back: the left tip reaches x = +11, the right one -11.
        let left_max = quads[..6]
            .iter()
            .flat_map(|q| q.pos)
            .fold(f32::MIN, |a, p| a.max(p[0]));
        let right_min = quads[6..]
            .iter()
            .flat_map(|q| q.pos)
            .fold(f32::MAX, |a, p| a.min(p[0]));
        assert!((left_max - 11.2829).abs() < EPS);
        assert!((right_min - -11.2829).abs() < EPS);
        // The wings hang behind the body, not through it.
        let min_z = quads
            .iter()
            .flat_map(|q| q.pos)
            .fold(f32::MAX, |a, p| a.min(p[2]));
        assert!(min_z > 0.7, "{min_z}");
    }

    #[test]
    fn elytra_crouch_drops_and_folds_the_wings() {
        let rest = elytra_quads(ElytraState::standing());
        let crouch = elytra_quads(ElytraState::crouching());
        assert_eq!(crouch.len(), 12);
        let want = [
            [3.9012, 0.2883, 3.5619],
            [-4.5518, 8.7413, 4.6078],
            [-2.9226, 10.7482, 1.5552],
            [5.5304, 2.2953, 0.5094],
        ];
        for (corner, corner_want) in want.iter().enumerate() {
            assert_corner(
                crouch[0].pos[corner],
                *corner_want,
                "crouch left wing bottom",
            );
        }
        // Folding back: the hem moves further behind than at rest.
        let rest_z = rest[1].pos.iter().fold(f32::MIN, |a, p| a.max(p[2]));
        let crouch_z = crouch[1].pos.iter().fold(f32::MIN, |a, p| a.max(p[2]));
        assert!(crouch_z > rest_z, "{crouch_z} vs {rest_z}");
    }

    #[test]
    fn elytra_crouch_offset_is_three_texels_down() {
        // Same angles, only the stance changes: the wings drop exactly 3 texels.
        let angles = ElytraState::RESTING;
        let flat = elytra_quads(ElytraState {
            angles,
            crouching: false,
        });
        let down = elytra_quads(ElytraState {
            angles,
            crouching: true,
        });
        for (a, b) in flat.iter().zip(&down) {
            for corner in 0..4 {
                assert!((b.pos[corner][1] - a.pos[corner][1] - 3.0).abs() < 1.0e-4);
                assert!((b.pos[corner][0] - a.pos[corner][0]).abs() < 1.0e-4);
            }
        }
    }

    #[test]
    fn elytra_uvs_are_the_64x32_layout() {
        for state in [ElytraState::standing(), ElytraState::crouching()] {
            for q in elytra_quads(state) {
                for uv in q.uv {
                    assert!((0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1]));
                    // The wings' half of the frame: u 22/64..46/64, v 0..22/32 (the box's
                    // end caps take the two 1-texel strips above the 20-texel sides).
                    assert!(uv[0] >= 22.0 / 64.0 - 1.0e-6 && uv[0] <= 46.0 / 64.0 + 1.0e-6);
                    assert!(uv[1] <= 22.0 / 32.0 + 1.0e-6);
                }
            }
        }
    }

    #[test]
    fn wings_ease_between_ground_flight_and_crouch() {
        // The engine's own expectations (`mobs.rs` `elytra_tests`).
        let mut wings = ElytraMotion::new();
        wings.tick(false, false, [0.0; 3]);
        assert!((wings.angles(1.0)[0] - std::f32::consts::PI / 12.0 * 0.3).abs() < 1.0e-6);
        assert_eq!(wings.angles(0.0), [0.0; 3]);
        for _ in 0..40 {
            wings.tick(true, false, [1.0, 0.0, 0.0]);
        }
        assert!((wings.angles(1.0)[2] + std::f32::consts::FRAC_PI_2).abs() < 1.0e-5);
        for _ in 0..40 {
            wings.tick(false, true, [0.0; 3]);
        }
        assert!((wings.angles(1.0)[1] - 0.087_266_46).abs() < 1.0e-5);
        assert!((wings.angles(1.0)[0] - PI_2_OVER_9).abs() < 1.0e-5);
    }

    #[test]
    fn gliding_angles_follow_the_dive_ratio() {
        // ratio 0 is a level glide (the standing tilt), ratio 1 a dive (wings swept back).
        let level = ElytraState::gliding(0.0).angles;
        assert!((level[0] - std::f32::consts::PI / 12.0).abs() < 1.0e-6);
        assert!((level[2] + std::f32::consts::PI / 12.0).abs() < 1.0e-6);
        let dive = ElytraState::gliding(1.0).angles;
        assert!((dive[0] - std::f32::consts::PI / 9.0).abs() < 1.0e-6);
        assert!((dive[2] + std::f32::consts::FRAC_PI_2).abs() < 1.0e-6);
    }

    // -- the real asset fixture ---------------------------------------------------------------

    /// A real Cosmetica cape (OptiFine's, via Notch's entry on `api.cloaks.gg`), fetched once and
    /// kept in `testdata/`: a 64x32 RGBA frame holding both the cape and the elytra layout.
    const CAPE_PNG: &[u8] = include_bytes!("../../testdata/notch-cape.png");

    fn png_header(bytes: &[u8]) -> Option<(u32, u32, u8, u8)> {
        if bytes.len() < 26 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
            return None;
        }
        let word = |at: usize| -> u32 {
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        Some((word(16), word(20), bytes[24], bytes[25]))
    }

    #[test]
    fn fixture_is_a_64x32_rgba_cape_frame() {
        let (width, height, depth, colour) = png_header(CAPE_PNG).expect("PNG header");
        assert_eq!((width, height), (64, 32));
        assert_eq!(depth, 8);
        assert_eq!(colour, 6, "8-bit RGBA");
    }
}

