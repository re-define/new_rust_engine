use crate::backend::{PhysicsBackend, PhysicsInputBuffer, PhysicsOutputBuffer};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::thread::{self, JoinHandle};

enum PhysCmd {
    Step {
        inputs: PhysicsInputBuffer,
        dt: f32,
    },
    Shutdown,
}

/// Dedicated asynchronous Physics Thread using double-buffered Input/Output exchange.
/// Frame N submits `PhysicsInputBuffer`; Physics Thread steps concurrently while GT extracts
/// `RenderSnapshot`; Frame N+1 collects `PhysicsOutputBuffer` at frame start.
pub struct PhysicsThread {
    tx: Sender<PhysCmd>,
    rx: Receiver<PhysicsOutputBuffer>,
    in_flight: bool,
    join: Option<JoinHandle<()>>,
}

impl PhysicsThread {
    pub fn spawn<B: PhysicsBackend>(mut backend: B) -> Result<Self> {
        let (tx, cmd_rx) = bounded::<PhysCmd>(2);
        let (out_tx, rx) = bounded::<PhysicsOutputBuffer>(2);

        let join = thread::Builder::new()
            .name("engine-physics-thread".into())
            .spawn(move || {
                let mut accumulator = 0.0f32;
                let fixed_dt = 1.0 / 60.0;
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        PhysCmd::Shutdown => break,
                        PhysCmd::Step { inputs, dt } => {
                            backend.sync_inputs(&inputs);
                            accumulator = (accumulator + dt.clamp(0.0, 0.05)).min(0.1);
                            let mut stepped = false;
                            while accumulator >= fixed_dt {
                                backend.step(fixed_dt);
                                accumulator -= fixed_dt;
                                stepped = true;
                            }
                            if !stepped && dt > 0.0 {
                                backend.step(dt.min(fixed_dt));
                            }
                            let mut out = PhysicsOutputBuffer::default();
                            backend.write_outputs(&mut out);
                            let _ = out_tx.send(out);
                        }
                    }
                }
            })?;

        Ok(Self {
            tx,
            rx,
            in_flight: false,
            join: Some(join),
        })
    }

    pub fn submit_step(&mut self, inputs: PhysicsInputBuffer, dt: f32) -> Result<()> {
        self.tx.send(PhysCmd::Step { inputs, dt })?;
        self.in_flight = true;
        Ok(())
    }

    pub fn collect_previous_output(&mut self) -> Option<PhysicsOutputBuffer> {
        if !self.in_flight {
            return None;
        }
        self.in_flight = false;
        self.rx.recv().ok()
    }
}

impl Drop for PhysicsThread {
    fn drop(&mut self) {
        let _ = self.tx.send(PhysCmd::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BodyKind, PhysicsBodySpawn};
    use crate::rapier_backend::RapierBackend;
    use engine_assets::ColliderShape;
    use engine_core::EntityId;
    use glam::{DVec3, Quat, Vec3};

    #[test]
    fn rapier_double_buffered_fall_and_spring_bounce() {
        let mut phys = PhysicsThread::spawn(RapierBackend::new()).unwrap();
        let floor = EntityId::new(1, 1);
        let ball = EntityId::new(2, 1);

        let mut inputs = PhysicsInputBuffer::default();
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: floor,
            kind: BodyKind::Static,
            position: DVec3::new(0.0, -0.5, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Box {
                half_extents: [20.0, 0.5, 20.0],
            },
            mass: 0.0,
            friction: 0.5,
            restitution: 0.6,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: true,
            spring_impulse: 8.5,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: ball,
            kind: BodyKind::Dynamic,
            position: DVec3::new(0.0, 2.5, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Sphere { radius: 0.4 },
            mass: 2.0,
            friction: 0.4,
            restitution: 0.5,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: false,
            spring_impulse: 0.0,
        });

        let mut hit_spring = false;
        for frame in 0..70 {
            let step_in = if frame == 0 {
                std::mem::take(&mut inputs)
            } else {
                PhysicsInputBuffer::default()
            };
            phys.submit_step(step_in, 1.0 / 60.0).unwrap();
            let out = phys.collect_previous_output().unwrap();
            for &(e, _pos, _rot, vel) in &out.dynamic_transforms {
                if e == ball && frame > 20 && vel.y > 4.0 {
                    hit_spring = true;
                }
            }
        }
        assert!(hit_spring, "dynamic body should fall onto spring pad and bounce upward");
    }
}
