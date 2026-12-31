//! Compile only when activation, an instance, an edge or the world graph changes.
use super::*;
use crate::{GraphSystem, wsys};
use anyhow::ensure;
use engine_uaf::{
    DependencyTarget, EventDependencyOrdering, ScheduledModuleEvent, schedule_module_waves,
};

const GROUPS: [TickGroup; 5] = [
    TickGroup::PrePhysics,
    TickGroup::StartPhysics,
    TickGroup::DuringPhysics,
    TickGroup::EndPhysics,
    TickGroup::PostPhysics,
];

pub(super) struct Wave {
    pub owners: Vec<EntityId>,
    pub events: Vec<(usize, ScheduledModuleEvent)>,
    pub serial: usize,
    pub writable: bool,
}

pub(super) struct Plan {
    members: Vec<(EntityId, u64)>,
    world_order: Arc<Vec<Vec<usize>>>,
    pub groups: [Vec<Wave>; GROUPS.len()],
}

impl Plan {
    pub fn current(&self, members: &[(EntityId, u64)], graph: &WorldSystemGraph) -> Result<bool> {
        Ok(self.members == members && Arc::ptr_eq(&self.world_order, graph.batches()?))
    }

    pub fn compile(
        members: &[(EntityId, u64)],
        world: &World,
        graph: &WorldSystemGraph,
    ) -> Result<Self> {
        let world_order = Arc::clone(graph.batches()?);
        let order: HashMap<_, _> = world_order
            .iter()
            .flatten()
            .enumerate()
            .map(|(i, &node)| (graph.node_name(node), i))
            .collect();
        let mut instances = Vec::with_capacity(members.len());
        let mut slots = HashMap::with_capacity(members.len());
        for &(id, _) in members {
            let instance = world
                .component::<AnimationModule>(id)
                .context("animation module disappeared during planning")?
                .instance();
            check_world_order(instance, &order)?;
            slots.insert(id, instances.len());
            instances.push(instance);
        }
        let mut groups = std::array::from_fn(|_| Vec::new());
        // Validate all phases before draining the first queued task.
        for group in GROUPS {
            let waves = &mut groups[group as usize];
            for mut wave in schedule_module_waves(&instances, group)? {
                // Keep deterministic owner order in each execution lane.
                wave.sort_by_key(|e| !e.is_game_thread_task);
                let serial = wave.partition_point(|e| e.is_game_thread_task);
                waves.push(Wave {
                    writable: group == TickGroup::PrePhysics
                        && wave
                            .iter()
                            .any(|e| e.event_name.as_ref() != ModuleEventKind::EXECUTE_BINDINGS_GT),
                    owners: wave.iter().map(|e| e.entity).collect(),
                    events: wave.into_iter().map(|e| (slots[&e.entity], e)).collect(),
                    serial,
                });
            }
        }
        Ok(Self {
            members: members.to_vec(),
            world_order,
            groups,
        })
    }
}

/// Actor modules may reference world systems but cannot move an existing
/// physics or pose barrier. Reject contradictory edges instead of ignoring them.
fn check_world_order(instance: &UafModuleInstance, order: &HashMap<&str, usize>) -> Result<()> {
    for event in instance.module().events() {
        let (anchor, after) = match event.kind.tick_group() {
            TickGroup::PrePhysics => (wsys::EvaluateAnimation::NAME, false),
            TickGroup::StartPhysics => (wsys::PhysicsSimulation::NAME, false),
            TickGroup::DuringPhysics => (wsys::PhysicsSimulation::NAME, true),
            TickGroup::EndPhysics => (wsys::AnimationPostPhysics::NAME, false),
            TickGroup::PostPhysics => (wsys::AnimationPostPhysics::NAME, true),
        };
        for dependency in &event.dependencies {
            let DependencyTarget::WorldSystem { name } = &dependency.target else {
                continue;
            };
            let &external = order.get(name.as_ref()).with_context(|| {
                format!(
                    "UAF event '{}' references unknown world system '{name}'",
                    event.name
                )
            })?;
            let &boundary = order
                .get(anchor)
                .with_context(|| format!("missing UAF world boundary '{anchor}'"))?;
            let precedes = external < boundary || (after && external == boundary);
            ensure!(
                precedes == (dependency.ordering == EventDependencyOrdering::Before),
                "UAF event '{}' on {:?} conflicts with world system '{name}' at '{anchor}'",
                event.name,
                instance.entity()
            );
        }
    }
    Ok(())
}
