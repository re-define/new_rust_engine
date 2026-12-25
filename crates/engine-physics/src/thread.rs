use crate::backend::{PhysicsBackend, PhysicsInputBuffer, PhysicsOutputBuffer};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use engine_core::time::{FIXED_DT, FrameTime};
use std::thread::{self, JoinHandle};

struct Step {
    inputs: PhysicsInputBuffer,
    time: FrameTime,
    recycled_out: Option<PhysicsOutputBuffer>,
}

/// Dedicated asynchronous Physics Thread using the runtime’s sealed step plan,
/// with one submission in flight and recyclable input/output buffers.
pub struct PhysicsThread {
    tx: Option<Sender<Step>>,
    rx: Receiver<(PhysicsOutputBuffer, PhysicsInputBuffer)>,
    recycled_out: Option<PhysicsOutputBuffer>,
    recycled_in: Option<PhysicsInputBuffer>,
    in_flight: bool,
    join: Option<JoinHandle<()>>,
}

impl PhysicsThread {
    pub fn spawn<B: PhysicsBackend>(backend: B) -> Result<Self> {
        Self::with_trace(backend, Default::default())
    }
    pub fn with_trace<B: PhysicsBackend>(
        mut backend: B,
        trace: engine_core::trace::Trace,
    ) -> Result<Self> {
        let (tx, cmd_rx) = bounded::<Step>(1);
        let (out_tx, rx) = bounded::<(PhysicsOutputBuffer, PhysicsInputBuffer)>(1);

        let join = thread::Builder::new()
            .name("engine-physics-thread".into())
            .spawn(move || {
                while let Ok(Step {
                    mut inputs,
                    time,
                    recycled_out,
                }) = cmd_rx.recv()
                {
                    let source = trace.frame(time.frame_id).step(time.steps.last_step);
                    let _simulation = source.span("Physics", "Advance");
                    source.mark(
                        "Physics",
                        "StepPlan",
                        &[("steps", u64::from(time.steps.count))],
                    );
                    backend.advance(&inputs, FIXED_DT, time.steps.count);
                    let mut out = recycled_out.unwrap_or_default();
                    backend.write_outputs(&mut out);
                    out.stamp = crate::PhysicsStamp {
                        submission_frame: time.frame_id,
                        steps: time.steps,
                    };
                    inputs.clear();
                    if out_tx.send((out, inputs)).is_err() {
                        break;
                    }
                }
            })?;

        Ok(Self {
            tx: Some(tx),
            rx,
            recycled_out: None,
            recycled_in: None,
            in_flight: false,
            join: Some(join),
        })
    }

    /// Take a recycled `PhysicsInputBuffer` (cleared, retaining `Vec` capacities) for the next frame.
    pub fn take_recycled_input(&mut self) -> PhysicsInputBuffer {
        self.recycled_in.take().unwrap_or_default()
    }

    /// Return a previously consumed `PhysicsOutputBuffer` so its `Vec` allocations are recycled cleanly.
    pub fn recycle_output(&mut self, mut buf: PhysicsOutputBuffer) {
        buf.clear();
        self.recycled_out = Some(buf);
    }

    pub fn submit_step(&mut self, inputs: PhysicsInputBuffer, time: FrameTime) -> Result<()> {
        anyhow::ensure!(
            !self.in_flight,
            "collect the previous physics step before submitting another"
        );
        let recycled_out = self.recycled_out.take();
        self.tx
            .as_ref()
            .expect("active physics thread")
            .send(Step {
                inputs,
                time,
                recycled_out,
            })?;
        self.in_flight = true;
        Ok(())
    }

    pub fn collect_previous_output(&mut self) -> Result<Option<PhysicsOutputBuffer>> {
        if !self.in_flight {
            return Ok(None);
        }
        self.in_flight = false;
        let (out, recycled_in) = self.rx.recv()?;
        self.recycled_in = Some(recycled_in);
        Ok(Some(out))
    }
}

impl Drop for PhysicsThread {
    fn drop(&mut self) {
        drop(self.tx.take());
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
    use engine_core::{
        EntityId,
        time::{EngineClock, FrameInput},
    };
    use glam::{DVec3, Quat, Vec3};

    #[test]
    fn interpolation_uses_final_substep_and_resets_on_teleport() {
        let mut clock = EngineClock::default();
        let mut phys = PhysicsThread::spawn(RapierBackend::new()).unwrap();
        let actor = EntityId::new(88, 1);
        let mut input = PhysicsInputBuffer::default();
        input.spawn_bodies.push(PhysicsBodySpawn {
            entity: actor,
            kind: BodyKind::Dynamic,
            position: DVec3::ZERO,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Sphere { radius: 0.3 }.into(),
            mass: 1.,
            friction: 0.5,
            restitution: 0.,
            linear_velocity: Vec3::X * 6.,
            angular_velocity: Vec3::Y,
        });
        phys.submit_step(input, clock.advance(FrameInput::offline(24).unwrap()))
            .unwrap();
        assert!(
            phys.submit_step(PhysicsInputBuffer::default(), clock.current())
                .is_err()
        );
        let out = phys.collect_previous_output().unwrap().unwrap();
        assert_eq!(out.stamp.steps, clock.current().steps);
        assert_eq!(out.stamp.submission_frame, 1);
        assert_eq!(out.stamp.steps.count, 2);
        let current = out.bodies[0].position;
        let previous = out.bodies[0].prev_position;
        assert!(previous.x > 0.09 && previous.x < 0.11);
        assert!((out.display_pose(0).0 - previous.lerp(current, 0.5)).length() < 1e-5);
        let mut input = PhysicsInputBuffer::default();
        let reset = DVec3::X * 1024.;
        input.viewer_origin = Some(reset);
        input.teleports.push((actor, reset));
        phys.submit_step(input, clock.advance(FrameInput::WARMUP))
            .unwrap();
        let new = phys.collect_previous_output().unwrap().unwrap();
        assert_eq!(new.stamp.submission_frame, 2);
        assert_eq!(new.stamp.steps.last_step, 2);
        assert_eq!(new.display_pose(0).0, reset);
    }

    #[test]
    fn rapier_double_buffered_fall_and_spring_bounce() {
        let mut clock = EngineClock::default();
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
            }
            .into(),
            mass: 0.0,
            friction: 0.5,
            restitution: 0.6,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        inputs.trigger_zones.push((floor, Vec3::new(0.0, 8.5, 0.0)));
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: ball,
            kind: BodyKind::Dynamic,
            position: DVec3::new(0.0, 2.5, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Sphere { radius: 0.4 }.into(),
            mass: 2.0,
            friction: 0.4,
            restitution: 0.5,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });

        let mut hit_spring = false;
        let mut saw_trigger_event = false;
        let mut saw_world_contact = false;
        let mut contacts_seen = 0usize;
        let mut last_pt = DVec3::ZERO;

        for frame in 0..70 {
            let step_in = if frame == 0 {
                std::mem::take(&mut inputs)
            } else {
                PhysicsInputBuffer::default()
            };
            phys.submit_step(step_in, clock.advance(FrameInput::BENCHMARK))
                .unwrap();
            let out = phys.collect_previous_output().unwrap().unwrap();
            for c in &out.contacts {
                contacts_seen += 1;
                last_pt = c.point;
                if c.point.y.abs() < 0.6 {
                    saw_world_contact = true;
                }
            }
            if !out.trigger_events.is_empty() {
                saw_trigger_event = true;
                // A fast render frame without a physics step must not replay contacts.
                phys.submit_step(
                    PhysicsInputBuffer::default(),
                    clock.advance(FrameInput::WARMUP),
                )
                .unwrap();
                let idle = phys.collect_previous_output().unwrap().unwrap();
                assert_eq!(idle.stamp.steps.count, 0);
                assert!(idle.trigger_events.is_empty() && idle.contacts.is_empty());
                assert_eq!(idle.step_ms, 0.0);
            }
            for sample in &out.bodies {
                if sample.entity == ball && frame > 20 && sample.linear_velocity.y > 4.0 {
                    hit_spring = true;
                }
            }
            phys.recycle_output(out);
        }
        assert!(
            hit_spring,
            "dynamic body should fall onto spring pad and bounce upward"
        );
        assert!(
            saw_trigger_event,
            "generic trigger impulse event should fire"
        );
        assert!(
            saw_world_contact,
            "contact points must be transformed into world space (contacts_seen={contacts_seen}, last_pt={last_pt:?})"
        );
    }

    #[test]
    fn lwc_floating_origin_and_extended_shapes_work() {
        let mut backend = RapierBackend::new();
        let far_base = DVec3::new(1024.0, 0.0, -2048.0);
        let hf_e = EntityId::new(10, 1);
        let hull_e = EntityId::new(11, 1);
        let tri_e = EntityId::new(12, 1);
        let comp_e = EntityId::new(13, 1);

        let mut inputs = PhysicsInputBuffer {
            viewer_origin: Some(far_base),
            ..Default::default()
        };
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: hf_e,
            kind: BodyKind::Static,
            position: far_base,
            rotation: Quat::IDENTITY,
            shape: ColliderShape::HeightField {
                nrows: 3,
                ncols: 3,
                heights: vec![0.0; 9],
                scale: [40.0, 1.0, 40.0],
            }
            .into(),
            mass: 0.0,
            friction: 0.6,
            restitution: 0.1,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: hull_e,
            kind: BodyKind::Dynamic,
            position: far_base + DVec3::new(0.0, 4.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::ConvexHull {
                points: vec![
                    [-0.5, -0.5, -0.5],
                    [0.5, -0.5, -0.5],
                    [0.0, -0.5, 0.5],
                    [0.0, 0.5, 0.0],
                ],
            }
            .into(),
            mass: 3.0,
            friction: 0.5,
            restitution: 0.2,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: tri_e,
            kind: BodyKind::Static,
            position: far_base + DVec3::new(5.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::TriMesh {
                vertices: vec![[-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [0.0, 0.0, 2.0]],
                indices: vec![[0, 1, 2]],
            }
            .into(),
            mass: 0.0,
            friction: 0.5,
            restitution: 0.1,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: comp_e,
            kind: BodyKind::Dynamic,
            position: far_base + DVec3::new(-3.0, 3.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Compound {
                parts: vec![
                    (
                        [0.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        Box::new(ColliderShape::Box {
                            half_extents: [0.4, 0.4, 0.4],
                        }),
                    ),
                    (
                        [0.0, 0.6, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        Box::new(ColliderShape::Sphere { radius: 0.3 }),
                    ),
                ],
            }
            .into(),
            mass: 2.0,
            friction: 0.5,
            restitution: 0.2,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
        });

        backend.sync_inputs(&inputs);
        assert_eq!(backend.physics_origin(), far_base);
        for _ in 0..30 {
            backend.step(1.0 / 60.0);
        }
        let mut out = PhysicsOutputBuffer::default();
        backend.write_outputs(&mut out);
        assert_eq!(out.physics_origin, far_base);
        use crate::{PhysicsSceneQuery, QueryWorld};
        let mut queries = QueryWorld::default();
        queries.sync_inputs(&inputs, 0);
        queries.sync_dynamics(&out);
        let q = queries.view();
        let hit = q
            .raycast_down(far_base + DVec3::new(1.0, 5.0, 1.0), 10.0, None)
            .expect("heightfield hit at LWC coordinates");
        assert!((hit.point.x - (far_base.x + 1.0)).abs() < 0.05);
        assert!(hit.point.y.abs() < 0.2);
    }
}
