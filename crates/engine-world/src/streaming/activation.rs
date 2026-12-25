//! Caller-driven ECS domain activity bitmasks.
//!
//! World Partition (`engine-world`) manages only 3-state cell residency (`Unloaded / Loaded / Activated`).
//! Individual simulation modules (`engine-physics`, `engine-uaf`, `engine-mover`, AI) independently
//! compute their own activation bands and publish entity domain flags via `World::set_entity_activity`.

pub use engine_core::ActivationBand;
use engine_core::EntityTags;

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

/// Per-entity domain activation flags driven by each simulation module (never by World Streaming).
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

    #[inline]
    pub const fn to_bits(self) -> u8 {
        (self.physics as u8)
            | ((self.animation as u8) << 1)
            | ((self.mover as u8) << 2)
            | ((self.ai as u8) << 3)
    }

    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        Self {
            physics: (bits & (1 << 0)) != 0,
            animation: (bits & (1 << 1)) != 0,
            mover: (bits & (1 << 2)) != 0,
            ai: (bits & (1 << 3)) != 0,
        }
    }

    #[inline]
    pub fn any(self) -> bool {
        self.physics || self.animation || self.mover || self.ai
    }

    #[inline]
    pub fn contains(self, domain: SimulationDomain) -> bool {
        match domain {
            SimulationDomain::Any => self.any(),
            SimulationDomain::Physics => self.physics,
            SimulationDomain::Animation => self.animation,
            SimulationDomain::Mover => self.mover,
            SimulationDomain::Ai => self.ai,
        }
    }

    pub(crate) fn apply(self, tags: &mut EntityTags) {
        use EntityTags as T;
        tags.remove(T::PHYSICS_ACTIVE | T::UAF_ACTIVE);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EntitySpawnDesc, Schedule, World};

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
}
