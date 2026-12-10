use crate::backend::{PhysicsBackend, PhysicsInputBuffer, PhysicsOutputBuffer};
use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, bounded};
use std::thread::{self, JoinHandle};

enum PhysCmd {
    Step {
        inputs: PhysicsInputBuffer,
        dt: f32,
        recycled_out: Option<PhysicsOutputBuffer>,
    },
    Shutdown,
}

/// Dedicated asynchronous Physics Thread using strict deterministic fixed-step accumulation,
/// recycled double-buffered Input/Output exchange, and lock-free `Arc<dyn PhysicsSceneQuery>` publishing.
pub struct PhysicsThread {
    tx: Sender<PhysCmd>,
    rx: Receiver<PhysicsOutputBuffer>,
    recycled_out: Option<PhysicsOutputBuffer>,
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
                const FIXED_DT: f32 = 1.0 / 60.0;
                const MAX_SUBSTEPS: u32 = 4;
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        PhysCmd::Shutdown => break,
                        PhysCmd::Step {
                            inputs,
                            dt,
                            recycled_out,
                        } => {
                            backend.sync_inputs(&inputs);
                            // Strict deterministic fixed-step accumulator (ZERO non-deterministic variable-dt fallback!)
                            accumulator = (accumulator + dt.clamp(0.0, 0.05)).min(FIXED_DT * MAX_SUBSTEPS as f32);
                            let mut substeps = 0u32;
                            while accumulator + 1e-6 >= FIXED_DT && substeps < MAX_SUBSTEPS {
                                backend.step(FIXED_DT);
                                accumulator = (accumulator - FIXED_DT).max(0.0);
                                substeps += 1;
                            }
                            let mut out = recycled_out.unwrap_or_default();
                            backend.write_outputs(&mut out);
                            out.substeps_executed = substeps;
                            out.interpolation_alpha = (accumulator / FIXED_DT).clamp(0.0, 1.0);
                            let _ = out_tx.send(out);
                        }
                    }
                }
            })?;

        Ok(Self {
            tx,
            rx,
            recycled_out: None,
            in_flight: false,
            join: Some(join),
        })
    }

    /// Return a previously consumed `PhysicsOutputBuffer` so its `Vec` allocations are recycled cleanly.
    pub fn recycle_output(&mut self, mut buf: PhysicsOutputBuffer) {
        buf.clear();
        self.recycled_out = Some(buf);
    }

    pub fn submit_step(&mut self, inputs: PhysicsInputBuffer, dt: f32) -> Result<()> {
        let recycled_out = self.recycled_out.take();
        self.tx.send(PhysCmd::Step {
            inputs,
            dt,
            recycled_out,
        })?;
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
        let mut saw_trigger_event = false;
        let mut saw_world_contact = false;
        let mut saw_query_hit = false;
        let mut contacts_seen = 0usize;
        let mut last_pt = DVec3::ZERO;

        for frame in 0..70 {
            let step_in = if frame == 0 {
                std::mem::take(&mut inputs)
            } else {
                PhysicsInputBuffer::default()
            };
            phys.submit_step(step_in, 1.0 / 60.0).unwrap();
            let out = phys.collect_previous_output().unwrap();
            if frame == 1
                && let Some(ref q) = out.query_snapshot
                && let Some(hit) = q.raycast_down(DVec3::new(0.0, 5.0, 0.0), 10.0, Some(ball))
            {
                assert_eq!(hit.hit_entity, Some(floor));
                assert!(hit.point.y.abs() < 0.15, "floor top should be near y=0, got {}", hit.point.y);
                saw_query_hit = true;
            }
            for c in &out.contacts {
                contacts_seen += 1;
                last_pt = c.point;
                if c.point.y.abs() < 0.6 {
                    saw_world_contact = true;
                }
            }
            if !out.trigger_events.is_empty() {
                saw_trigger_event = true;
            }
            for &(e, _pos, _rot, vel) in &out.dynamic_transforms {
                if e == ball && frame > 20 && vel.y > 4.0 {
                    hit_spring = true;
                }
            }
            phys.recycle_output(out);
        }
        assert!(hit_spring, "dynamic body should fall onto spring pad and bounce upward");
        assert!(saw_trigger_event, "generic trigger impulse event should fire");
        assert!(saw_query_hit, "double-buffered SceneQuerySnapshot must hit static floor");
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
            },
            mass: 0.0,
            friction: 0.6,
            restitution: 0.1,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: false,
            spring_impulse: 0.0,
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
            },
            mass: 3.0,
            friction: 0.5,
            restitution: 0.2,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: false,
            spring_impulse: 0.0,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: tri_e,
            kind: BodyKind::Static,
            position: far_base + DVec3::new(5.0, 0.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::TriMesh {
                vertices: vec![[-2.0, 0.0, -2.0], [2.0, 0.0, -2.0], [0.0, 0.0, 2.0]],
                indices: vec![[0, 1, 2]],
            },
            mass: 0.0,
            friction: 0.5,
            restitution: 0.1,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: false,
            spring_impulse: 0.0,
        });
        inputs.spawn_bodies.push(PhysicsBodySpawn {
            entity: comp_e,
            kind: BodyKind::Dynamic,
            position: far_base + DVec3::new(-3.0, 3.0, 0.0),
            rotation: Quat::IDENTITY,
            shape: ColliderShape::Compound {
                parts: vec![
                    ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], Box::new(ColliderShape::Box { half_extents: [0.4, 0.4, 0.4] })),
                    ([0.0, 0.6, 0.0], [0.0, 0.0, 0.0, 1.0], Box::new(ColliderShape::Sphere { radius: 0.3 })),
                ],
            },
            mass: 2.0,
            friction: 0.5,
            restitution: 0.2,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            is_spring_pad: false,
            spring_impulse: 0.0,
        });

        backend.sync_inputs(&inputs);
        assert_eq!(backend.physics_origin(), far_base);
        for _ in 0..30 {
            backend.step(1.0 / 60.0);
        }
        let mut out = PhysicsOutputBuffer::default();
        backend.write_outputs(&mut out);
        assert_eq!(out.physics_origin, far_base);
        let q = out.query_snapshot.as_ref().expect("query snapshot");
        let hit = q
            .raycast_down(far_base + DVec3::new(1.0, 5.0, 1.0), 10.0, None)
            .expect("heightfield hit at LWC coordinates");
        assert!((hit.point.x - (far_base.x + 1.0)).abs() < 0.05);
        assert!(hit.point.y.abs() < 0.2);
    }
}
