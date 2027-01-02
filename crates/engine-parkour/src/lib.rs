//! Optional fixed-step movement policy for individual actors.
//! The host supplies world-space intent, facing and action edges. The Mover
//! owns contact resolution, transitions, checkpoints and root motion.
mod kinetics;
#[cfg(test)]
mod tests;

use engine_core::{EntityId, time::FIXED_HZ};
use engine_mover::{
    ControlPlan, ControlStep, Launch, ModeId, MoveContext, MovementPolicy, MoverComponent,
    MoverInputCmd, MoverSyncState, VelocityOverride,
};
use glam::{DVec3, Quat, Vec3};

/// Jump and hold to request a mantle.
pub const JUMP: u32 = 0;
/// Dash on the ground or in the air.
pub const DASH: u32 = 1;
/// Hold to crouch or slide, tap twice in flight to dive.
pub const DUCK: u32 = 2;

const RUN_SPEED: f32 = 7.5;

const fn ticks(ms: u32) -> u32 {
    (ms * FIXED_HZ).div_ceil(1000)
}

const GROUND_DASH: u32 = ticks(620);
const BAR: u32 = ticks(4500);
const FULL: u32 = 3 * BAR;
const OPEN: u32 = ticks(300);
const CLOSE: u32 = ticks(500);
const WALL_RECOVERY: u32 = ticks(1250);
const SLIDE_ENTRY: f32 = 8.9;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BurstKind {
    Ground,
    Air,
    Down,
}

#[derive(Clone, Copy)]
struct Burst {
    kind: BurstKind,
    age: u32,
    heading: Vec3,
    missed: bool,
}

impl Burst {
    fn advance(&mut self, grounded: bool) -> bool {
        self.age += 1;
        match self.kind {
            BurstKind::Ground => self.age < GROUND_DASH,
            BurstKind::Air => !grounded && self.age < ticks(430),
            BurstKind::Down => !grounded && self.age < ticks(230),
        }
    }

    fn window(self) -> bool {
        self.kind == BurstKind::Ground && !self.missed && (OPEN..CLOSE).contains(&self.age)
    }
}

#[derive(Clone, Default)]
struct AirMoves {
    jump: bool,
    dash: bool,
    down: bool,
    wall_jump_used: bool,
    fatigue: u32,
    boost: u32,
    tap: u32,
}

/// Per-actor state. Use the default policy on a custom capsule, or create a
/// controller with the matching speeds and collision dimensions.
#[derive(Clone)]
pub struct Parkour {
    stamina: u32,
    burst: Option<Burst>,
    air: AirMoves,
    slide: Option<kinetics::Slide>,
    airborne: bool,
    climbing: Option<Vec3>,
    glide: Option<Vec3>,
}

impl Default for Parkour {
    fn default() -> Self {
        Self {
            stamina: FULL,
            burst: None,
            air: AirMoves::default(),
            slide: None,
            airborne: false,
            climbing: None,
            glide: None,
        }
    }
}

impl Parkour {
    /// Build a fresh Mover with this policy. Position is measured at the feet.
    pub fn controller(entity: EntityId, feet: DVec3, rotation: Quat) -> MoverComponent {
        let mut mover = MoverComponent::new(entity, feet, rotation);
        mover.capsule_radius = 0.33;
        mover.capsule_half_height = 0.49;
        mover.set_speeds(RUN_SPEED, RUN_SPEED);
        mover.jump_speed = 6.4;
        mover.set_policy(Some(Box::<Self>::default()));
        mover.set_gravity(-18.);
        mover
    }

    /// Remaining stamina in bars, including partial regeneration.
    pub fn stamina_bars(&self) -> f32 {
        self.stamina as f32 / BAR as f32
    }

    /// Whether a jump pressed at the current dash age can buy a long jump.
    pub fn can_dash_jump(&self) -> bool {
        self.stamina >= BAR && self.burst.is_some_and(Burst::window)
    }

    fn pay(&mut self, cost: u32) -> bool {
        let Some(rest) = self.stamina.checked_sub(cost) else {
            return false;
        };
        self.stamina = rest;
        true
    }

    fn start(&mut self, kind: BurstKind, heading: Vec3) {
        self.slide = None;
        self.burst = Some(Burst {
            kind,
            heading,
            age: 0,
            missed: false,
        });
    }

    fn advance(&mut self, state: &MoverSyncState) -> bool {
        self.stamina = (self.stamina + 1).min(FULL);
        self.glide = None;
        let landed = state.grounded && self.airborne;
        self.airborne = !state.grounded;
        if state.grounded {
            self.air = AirMoves::default();
        } else {
            self.slide = None;
            self.air.boost = self.air.boost.saturating_sub(1);
            self.air.tap = self.air.tap.saturating_sub(1);
            self.air.fatigue = self.air.fatigue.saturating_sub(1);
        }
        if self
            .burst
            .as_mut()
            .is_some_and(|b| !b.advance(state.grounded))
        {
            self.burst = None;
        }
        landed
    }

    fn ground_burst(
        &mut self,
        b: Burst,
        step: &ControlStep<'_>,
        cmd: &MoverInputCmd,
        plan: &mut ControlPlan,
    ) {
        if cmd.actions.pressed(JUMP) {
            if b.window() && self.pay(BAR) {
                self.burst = None;
                self.air.boost = ticks(250);
                plan.launch = Some(Launch {
                    velocity: b.heading * 20.65 + Vec3::Y * step.jump_speed,
                    ordinal: 1,
                });
                return;
            }
            self.burst = Some(Burst { missed: true, ..b });
        }
        if step.state.grounded
            && b.age >= OPEN
            && cmd.actions.held(DUCK)
            && step.state.velocity.with_y(0.).length() > SLIDE_ENTRY
        {
            self.burst = None;
            self.slide = Some(kinetics::Slide::new(1000));
            plan.low = Some(true);
        }
    }

    fn airborne_input(
        &mut self,
        step: &ControlStep<'_>,
        cmd: &MoverInputCmd,
        plan: &mut ControlPlan,
    ) {
        if cmd.actions.pressed(DUCK) && !self.air.down {
            if self.air.tap != 0 && self.pay(BAR / 2) {
                self.air.down = true;
                self.air.tap = 0;
                self.start(BurstKind::Down, step.state.velocity.with_y(0.) * 0.25);
                return;
            }
            self.air.tap = ticks(440);
        }
        if self.burst.is_some() {
            return;
        }
        if cmd.actions.pressed(JUMP) {
            if let Some(normal) = kinetics::wall(step, cmd.move_intent) {
                if !self.air.wall_jump_used || self.pay(BAR / 2) {
                    let fatigue = self.air.fatigue as f32 / WALL_RECOVERY as f32;
                    let velocity = kinetics::kick(step, normal, cmd.move_intent, fatigue);
                    self.air.wall_jump_used = true;
                    self.air.fatigue = WALL_RECOVERY;
                    plan.launch = Some(Launch {
                        velocity,
                        ordinal: 1,
                    });
                }
            } else if !self.air.jump && self.pay(BAR) {
                self.air.jump = true;
                plan.launch = Some(Launch {
                    velocity: step.state.velocity.with_y(step.jump_speed),
                    ordinal: 2,
                });
            }
        } else if cmd.actions.pressed(DASH) && !self.air.dash && self.pay(BAR) {
            self.air.dash = true;
            let dir = cmd.look_dir;
            let carried = step.state.velocity.with_y(0.);
            let heading = (dir * 16. + carried * 0.32).clamp_length_max(21.);
            self.start(BurstKind::Air, heading);
        }
    }

    fn surface(
        &mut self,
        step: &ControlStep<'_>,
        cmd: &mut MoverInputCmd,
        plan: &mut ControlPlan,
        landed: bool,
    ) {
        if step.can_stand && cmd.actions.pressed(JUMP) {
            self.slide = None;
            cmd.jump_pressed = true;
            return;
        }
        if step.can_stand && cmd.actions.pressed(DASH) && self.pay(BAR) {
            self.start(BurstKind::Ground, cmd.look_dir);
            return;
        }
        // The ceiling can hold a low stance, never the slide's light drag.
        if !step.can_stand || cmd.actions.held(DUCK) {
            plan.low = Some(true);
            let speed = step.state.velocity.with_y(0.).length();
            let downhill = kinetics::on_slope(step.state, cmd.move_intent);
            if let Some(slide) = &mut self.slide {
                if !slide.advance(speed, downhill) {
                    self.slide = None;
                }
            } else if cmd.actions.held(DUCK) && (speed > SLIDE_ENTRY || downhill) {
                self.slide = Some(kinetics::Slide::new(if landed { 750 } else { 600 }));
            }
        } else {
            self.slide = None;
        }
    }
}

impl MovementPolicy for Parkour {
    fn plan(&mut self, step: ControlStep<'_>, cmd: &mut MoverInputCmd) -> ControlPlan {
        let mut plan = ControlPlan {
            low: Some(false),
            ..Default::default()
        };
        let state = step.state;
        let landed = self.advance(state);
        let approach = cmd.move_intent.try_normalize();
        cmd.look_dir = approach.unwrap_or(cmd.look_dir);
        if let Some(path) = state.traversal {
            self.climbing = Some(path.probe.forward);
            self.burst = None;
            return plan;
        }
        if let Some(forward) = self.climbing.take()
            && landed
            && cmd.actions.held(DUCK)
        {
            self.glide = Some(forward);
            self.slide = Some(kinetics::Slide::new(750));
            plan.low = Some(true);
            return plan;
        }
        if let Some(burst) = self.burst.filter(|b| b.kind == BurstKind::Ground) {
            self.ground_burst(burst, &step, cmd, &mut plan);
        } else if !state.grounded {
            if step.can_stand {
                self.airborne_input(&step, cmd, &mut plan);
            } else {
                plan.low = Some(true);
            }
        } else {
            self.surface(&step, cmd, &mut plan, landed);
        }
        plan.mantle = cmd.actions.held(JUMP)
            && approach.is_some()
            && !cmd.jump_pressed
            && plan.launch.is_none()
            && self.burst.is_none()
            && step.can_stand
            && plan.low != Some(true);
        if let Some(b) = self.burst.filter(|b| b.kind != BurstKind::Down) {
            cmd.look_dir = b.heading.normalize_or_zero();
        } else if let Some(launch) = &plan.launch {
            cmd.look_dir = launch.velocity.with_y(0.).normalize_or_zero();
        } else {
            cmd.look_dir = approach.unwrap_or_default();
        }
        plan
    }

    fn velocity(
        &self,
        state: &MoverSyncState,
        cmd: &MoverInputCmd,
        ctx: MoveContext,
        default: Vec3,
    ) -> Option<VelocityOverride> {
        if let Some(burst) = self.burst
            && (!state.grounded || burst.kind == BurstKind::Ground)
        {
            return Some(VelocityOverride {
                linear: burst.motion(default),
                dashing: true,
            });
        }
        let flat = state.velocity.with_y(0.);
        let linear = if !state.grounded {
            kinetics::strafe(flat, cmd.move_intent, ctx, self.air.boost > 0).with_y(default.y)
        } else if let Some(dir) = self.glide {
            dir * 13.97
        } else if state.active_mode == ModeId::SLIDING {
            if let Some(slide) = &self.slide {
                slide.motion(state, ctx)
            } else {
                flat.lerp(cmd.move_intent * 2.25, (ctx.dt * 18.).min(1.))
            }
        } else {
            return None;
        };
        Some(VelocityOverride {
            linear,
            dashing: false,
        })
    }

    fn clear_input(&mut self) {
        self.air.tap = 0;
    }

    fn teleport(&mut self) {
        *self = Self::default();
    }
}
