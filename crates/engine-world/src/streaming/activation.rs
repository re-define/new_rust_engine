//! Simulation demand in horizontal world metres. Only simulation origins
//! participate. Visual lookahead and HLOD never expand these ranges.
use super::StreamingConfig;
use engine_core::EntityTags;
use glam::DVec3;

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationBand {
    pub enter_m: f32,
    pub exit_m: f32,
}
impl ActivationBand {
    fn contains(self, distance_sq: f64, was_active: bool) -> bool {
        distance_sq
            <= f64::from(if was_active {
                self.exit_m
            } else {
                self.enter_m
            })
            .powi(2)
    }
}

/// An agent may move without an active rigid body, or keep animating after
/// movement stops. Background AI uses a separate reduced-rate range.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationRanges {
    pub physics: ActivationBand,
    pub animation: ActivationBand,
    pub mover: ActivationBand,
    pub ai: ActivationBand,
    pub background_ai_m: f32,
}

/// Typed ECS systems select their domain once per job, then iterate the page bitmask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum SimulationDomain {
    Any,
    Physics,
    Animation,
    Mover,
    Ai,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SystemActivity {
    pub physics: bool,
    pub animation: bool,
    pub mover: bool,
    pub ai: bool,
}

impl SystemActivity {
    pub const ALL: Self = Self {
        physics: true,
        animation: true,
        mover: true,
        ai: true,
    };
    pub const NONE: Self = Self {
        physics: false,
        animation: false,
        mover: false,
        ai: false,
    };
    pub fn any(self) -> bool {
        self.physics || self.animation || self.mover || self.ai
    }
    pub(crate) fn apply(self, tags: &mut EntityTags) {
        use EntityTags as T;
        tags.remove(T::PHYSICS_ACTIVE | T::UAF_ACTIVE);
        // A static collider also supplies synchronous sweeps when the
        // simulation of independent rigid bodies has been suspended.
        if tags.contains(T::PHYSICS_CAPABLE)
            && (self.physics || (self.mover && tags.contains(T::STATIC_COLLIDER)))
        {
            tags.insert(T::PHYSICS_ACTIVE);
        }
        if self.animation && tags.contains(T::HAS_SKELETON) {
            tags.insert(T::UAF_ACTIVE);
        }
    }
}

impl StreamingConfig {
    pub fn ranges(&self) -> SimulationRanges {
        self.simulation.unwrap_or_else(|| {
            let band = ActivationBand {
                enter_m: self.active_radius_m,
                exit_m: self.active_radius_m + self.ring_hysteresis_m,
            };
            SimulationRanges {
                physics: band,
                animation: band,
                mover: band,
                ai: band,
                background_ai_m: self.prefetch_radius_m,
            }
        })
    }
}

impl SimulationRanges {
    fn bands(self) -> [ActivationBand; 4] {
        [self.physics, self.animation, self.mover, self.ai]
    }
    pub(super) fn validate(self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.bands().iter().all(|b| b.enter_m.is_finite()
                && b.exit_m.is_finite()
                && b.enter_m >= 0.
                && b.exit_m >= b.enter_m)
                && self.background_ai_m.is_finite()
                && self.background_ai_m >= self.ai.enter_m,
            "simulation ranges require finite 0 <= enter <= exit and background AI >= AI entry"
        );
        Ok(())
    }
    pub fn max_enter(self) -> f32 {
        self.bands().iter().map(|b| b.enter_m).fold(0., f32::max)
    }
    pub fn at(self, distance_sq: f64, previous: SystemActivity) -> SystemActivity {
        SystemActivity {
            physics: self.physics.contains(distance_sq, previous.physics),
            animation: self.animation.contains(distance_sq, previous.animation),
            mover: self.mover.contains(distance_sq, previous.mover),
            ai: self.ai.contains(distance_sq, previous.ai),
        }
    }
    pub fn at_position(
        self,
        pos: DVec3,
        primary: DVec3,
        extra: &[DVec3],
        previous: SystemActivity,
    ) -> SystemActivity {
        let dist = |origin: DVec3| {
            let d = pos - origin;
            d.x * d.x + d.z * d.z
        };
        let nearest = extra
            .iter()
            .copied()
            .map(dist)
            .fold(dist(primary), f64::min);
        self.at(nearest, previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkBlueprint, EntitySpawnDesc, Schedule, StreamSources, World};
    use glam::IVec3;

    fn band(enter_m: f32) -> ActivationBand {
        ActivationBand {
            enter_m,
            exit_m: enter_m + 2.,
        }
    }

    #[test]
    fn each_page_mask_survives_relocation_swap_remove_and_column_writes() -> anyhow::Result<()> {
        use SimulationDomain::*;
        let mut w = World::new(Default::default(), 4)?;
        let ids = w.spawn_batch((0..1088).map(|_| (EntitySpawnDesc::default(), (0u32,))))?;
        for (n, &id) in ids.iter().enumerate() {
            w.set_entity_activity(
                id,
                SystemActivity {
                    physics: n % 2 == 0,
                    animation: n % 3 == 0,
                    mover: n % 5 == 0,
                    ai: n % 7 == 0,
                },
            );
        }
        for &id in ids.iter().step_by(11) {
            w.insert_component(id, 0u8);
        }
        for &id in ids.iter().step_by(13) {
            w.despawn(id);
        }
        for (domain, divisor) in [(Physics, 2), (Animation, 3), (Mover, 5), (Ai, 7)] {
            let mut s = Schedule::default();
            let job = s.add_write::<u32>(|_, n, _, _| *n += 1);
            s.set_domain(job, domain);
            let since = w.change_tick();
            s.run_parallel(
                &mut w,
                Default::default(),
                &engine_jobs::WorkerPool::new("activity", 3),
            )?;
            let ordered = |mut list: Vec<_>| {
                list.sort_unstable_by_key(|id: &engine_core::EntityId| id.to_u64());
                list
            };
            let expected = ordered(
                ids.iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(n, id)| (n % divisor == 0 && n % 13 != 0).then_some(id))
                    .collect(),
            );
            assert_eq!(
                ordered(w.query_domain::<u32>(domain).map(|(id, _)| id).collect()),
                expected
            );
            assert_eq!(
                ordered(w.query_changed::<u32>(since).map(|(id, _)| id).collect()),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn mover_queries_keep_ground_while_dynamics_sleep_and_pose_work_continues() -> anyhow::Result<()>
    {
        let ranges = SimulationRanges {
            physics: band(5.),
            mover: band(17.),
            animation: band(60.),
            ai: band(12.),
            background_ai_m: 80.,
        };
        let mut cfg = StreamingConfig {
            chunk_size_m: 10.,
            simulation: Some(ranges),
            ..Default::default()
        };
        let mut w = World::new(cfg, 2)?;
        w.register_chunk_blueprint(ChunkBlueprint {
            detail_entities: vec![
                EntitySpawnDesc {
                    tags: EntityTags::PHYSICS_CAPABLE | EntityTags::STATIC_COLLIDER,
                    ..Default::default()
                },
                EntitySpawnDesc {
                    tags: EntityTags::PHYSICS_CAPABLE
                        | EntityTags::DYNAMIC_BODY
                        | EntityTags::HAS_SKELETON,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let src = |x| StreamSources {
            simulation: DVec3::new(x, 0., 5.),
            ..StreamSources::camera(DVec3::ZERO)
        };
        let initial = w.stream_sync(src(5.))?;
        assert_eq!(initial.physics_chunks, 1);
        let (entered, _) = w.take_streaming_physics_events();
        assert_eq!(entered.len(), 2);
        assert_eq!(w.stream_sync(src(11.))?.physics_chunks, 1); // exit band
        let walk = w.stream_sync(src(26.))?; // nearest edge 16, center 21
        assert_eq!(
            (
                walk.physics_chunks,
                walk.animation_chunks,
                walk.mover_chunks,
                walk.ai_chunks
            ),
            (0, 1, 1, 0)
        );
        assert_eq!(walk.committed_entities, 0);
        assert_eq!(
            w.take_streaming_physics_events(),
            (vec![], vec![entered[1]])
        );
        assert!(
            w.get_row(entered[1])
                .unwrap()
                .tags
                .contains(EntityTags::UAF_ACTIVE)
        );
        assert_eq!(w.stream_sync(src(40.))?.mover_chunks, 0);
        assert_eq!(
            w.take_streaming_physics_events(),
            (vec![], vec![entered[0]])
        );
        w.stream_sync(src(95.))?;
        assert!(
            !w.get_row(entered[1])
                .unwrap()
                .tags
                .contains(EntityTags::UAF_ACTIVE)
        );
        assert_eq!(w.stream_sync(src(11.))?.physics_chunks, 0);
        w.set_simulation_origins(&[DVec3::new(5., 0., 5.)])?;
        assert_eq!(w.stream_sync(src(95.))?.physics_chunks, 1);
        assert!(w.chunk(IVec3::ZERO).unwrap().activity.ai);
        cfg.simulation.as_mut().unwrap().physics.exit_m = 4.;
        assert!(cfg.validate().is_err());
        Ok(())
    }
}
