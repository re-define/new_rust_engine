//! Relay movement is a per-actor policy. No wall-clock or presentation frames
//! enter the gameplay timers. Mode transitions, contact and root motion belong
//! to the Mover. The authored distances and speeds are in metres and seconds.
mod kinetics;
#[cfg(test)]
mod tests;

use engine_sim::authoring::{
    ControlPlan, ControlStep, FIXED_HZ, Launch, ModeId, MoveContext, MovementPolicy, MoverInputCmd,
    MoverSyncState, VelocityOverride,
};
use glam::Vec3;

pub(super) const RUN_SPEED: f32 = 7.5;
const JUMP: u32 = 0;
const DASH: u32 = 1;
const DUCK: u32 = 2;
pub(super) const ACTIONS: [(u32, &str); 3] = [(JUMP, "jump"), (DASH, "dash"), (DUCK, "duck")];

const fn ticks(ms: u32) -> u32 {
    (ms * FIXED_HZ).div_ceil(1000)
}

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
            BurstKind::Ground => self.age < ticks(620),
            BurstKind::Air => !grounded && self.age < ticks(430),
            BurstKind::Down => !grounded && self.age < ticks(230),
        }
    }

    fn window(self) -> bool {
        self.kind == BurstKind::Ground && !self.missed && (OPEN..CLOSE).contains(&self.age)
    }
}

#[derive(Clone, Copy, Default)]
enum Flight {
    #[default]
    Fall,
    Jump,
    Long,
    Double,
    Wall,
    Slide,
}

#[derive(Clone, Default)]
struct AirMoves {
    jump: bool,
    dash: bool,
    down: bool,
    walls: u32,
    fatigue: u32,
    boost: u32,
    tap: u32,
    flight: Flight,
}

#[derive(Clone)]
pub(super) struct Traversal {
    stamina: u32,
    burst: Option<Burst>,
    air: AirMoves,
    slide: Option<kinetics::Slide>,
    airborne: bool,
    climbing: Option<Vec3>,
    glide: Option<Vec3>,
}

impl Default for Traversal {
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

impl Traversal {
    pub(super) fn bars(&self) -> f32 {
        self.stamina as f32 / BAR as f32
    }

    pub(super) fn window(&self) -> bool {
        self.stamina >= BAR && self.burst.is_some_and(Burst::window)
    }

    pub(super) fn action(&self, state: &MoverSyncState) -> &'static str {
        if state.traversal.is_some() {
            return "MANTLE";
        }
        if let Some(b) = self.burst {
            return match b.kind {
                BurstKind::Ground => "DASH",
                BurstKind::Air => "AIR DASH",
                BurstKind::Down => "DOWN DASH",
            };
        }
        if !state.grounded {
            return match self.air.flight {
                Flight::Fall => "FALL",
                Flight::Jump => "JUMP",
                Flight::Long => "DASH JUMP",
                Flight::Double => "AIR JUMP",
                Flight::Wall => "WALL JUMP",
                Flight::Slide => "SLIDE JUMP",
            };
        }
        if self.glide.is_some() {
            "MANTLE GLIDE"
        } else if self.slide.is_some() {
            "SLIDE"
        } else if state.active_mode == ModeId::SLIDING {
            "CROUCH"
        } else if state.velocity.with_y(0.).length_squared() > 0.05 {
            "RUN"
        } else {
            "IDLE"
        }
    }

    pub(super) fn inspect(&self, state: &MoverSyncState) -> serde_json::Value {
        let mut action = self.action(state).replace(' ', "_");
        action.make_ascii_lowercase();
        serde_json::json!({
            "action": action, "bars": self.bars(), "window": self.window(),
            "dash_ms": self.burst.map(|b| b.age * 1000 / FIXED_HZ),
            "walls": self.air.walls, "gain": self.air.boost > 0,
            "air_jump_spent": self.air.jump, "air_dash_spent": self.air.dash,
            "down_dash_spent": self.air.down, "low": state.active_mode == ModeId::SLIDING,
        })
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
        step: &ControlStep<'_>,
        cmd: &MoverInputCmd,
        plan: &mut ControlPlan,
    ) {
        let b = self.burst.unwrap();
        if cmd.actions.pressed(JUMP) {
            if b.window() && self.pay(BAR) {
                self.burst = None;
                self.air.boost = ticks(250);
                self.air.flight = Flight::Long;
                plan.launch = Some(Launch {
                    velocity: b.heading * 20.65 + Vec3::Y * step.jump_speed,
                    ordinal: 1,
                });
                return;
            }
            self.burst.as_mut().unwrap().missed = true;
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
                if self.air.walls == 0 || self.pay(BAR / 2) {
                    let fatigue = self.air.fatigue as f32 / WALL_RECOVERY as f32;
                    let velocity = kinetics::kick(step, normal, cmd.move_intent, fatigue);
                    self.air.walls += 1;
                    self.air.fatigue = WALL_RECOVERY;
                    self.air.flight = Flight::Wall;
                    plan.launch = Some(Launch {
                        velocity,
                        ordinal: 1,
                    });
                }
            } else if !self.air.jump && self.pay(BAR) {
                self.air.jump = true;
                self.air.flight = Flight::Double;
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
            self.air.flight = if self.slide.take().is_some() {
                Flight::Slide
            } else {
                Flight::Jump
            };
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

impl MovementPolicy for Traversal {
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
        if self.burst.is_some_and(|b| b.kind == BurstKind::Ground) {
            self.ground_burst(&step, cmd, &mut plan);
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
