//! Cross-module topological wave scheduler for parallel/serial tick group dispatch.

use super::{
    DependencyTarget, EventDependencyOrdering, SystemDependency, TickGroup, UafModuleInstance,
};
use anyhow::{Result, ensure};
use engine_core::EntityId;
use std::{collections::HashMap, sync::Arc};

/// One scheduled execution unit across a batch of `UafModuleInstance`s for a `TickGroup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledModuleEvent {
    pub entity: EntityId,
    pub event_name: Arc<str>,
    pub is_game_thread_task: bool,
}

/// Compiles cross-actor `SystemDependency` edges (`Prerequisite` / `Subsequent`) and intra-module
/// event order into deterministic topological waves for parallel/serial dispatch in a `TickGroup`.
pub fn schedule_module_waves(
    instances: &[&UafModuleInstance],
    tick_group: TickGroup,
) -> Result<Vec<Vec<ScheduledModuleEvent>>> {
    let mut nodes: Vec<(EntityId, usize, Arc<str>, bool)> = Vec::new();
    let mut lookup: HashMap<(EntityId, Arc<str>), usize> = HashMap::new();
    for inst in instances {
        if !inst.is_enabled() {
            continue;
        }
        for (idx, ev) in inst.module().events().iter().enumerate() {
            if ev.kind.tick_group() != tick_group || !inst.tick_functions()[idx].enabled {
                continue;
            }
            let name: Arc<str> = ev.kind.name().into();
            let id = nodes.len();
            lookup.insert((inst.entity(), name.clone()), id);
            nodes.push((inst.entity(), idx, name, ev.kind.is_game_thread_task()));
        }
    }
    let n = nodes.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    let mut adj = vec![Vec::<usize>::new(); n];
    let mut indegree = vec![0usize; n];
    let mut add_edge = |from: usize, to: usize| {
        if from != to && !adj[from].contains(&to) {
            adj[from].push(to);
            indegree[to] += 1;
        }
    };

    for inst in instances {
        if !inst.is_enabled() {
            continue;
        }
        let mut prev_in_group: Option<usize> = None;
        for (idx, ev) in inst.module().events().iter().enumerate() {
            if ev.kind.tick_group() != tick_group || !inst.tick_functions()[idx].enabled {
                continue;
            }
            let current = lookup[&(inst.entity(), Arc::from(ev.kind.name()))];
            // Preserve linear event chain inside each module instance.
            if let Some(prev) = prev_in_group {
                add_edge(prev, current);
            }
            prev_in_group = Some(current);

            // Wire cross-module dependencies (`AddSystemTickDependency`).
            for dep in &inst.tick_functions()[idx].system_dependencies {
                if let Some(&other) = lookup.get(&(dep.other_entity, dep.other_event.clone())) {
                    match dep.kind {
                        SystemDependency::Prerequisite => add_edge(other, current),
                        SystemDependency::Subsequent => add_edge(current, other),
                    }
                }
            }
            // Wire statically declared cross-module dependencies in the module asset.
            for dep in &ev.dependencies {
                if let DependencyTarget::ModuleEvent {
                    entity: Some(other_entity),
                    event,
                } = &dep.target
                    && let Some(&other) = lookup.get(&(*other_entity, event.clone()))
                {
                    match dep.ordering {
                        EventDependencyOrdering::Before => add_edge(other, current),
                        EventDependencyOrdering::After => add_edge(current, other),
                    }
                }
            }
        }
    }

    let mut waves = Vec::new();
    let mut ready: Vec<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
    let mut visited = 0;
    while !ready.is_empty() {
        ready.sort_by_key(|&i| (nodes[i].0.index, nodes[i].0.generation, nodes[i].1));
        let wave_indices = std::mem::take(&mut ready);
        let mut wave = Vec::with_capacity(wave_indices.len());
        for i in wave_indices {
            visited += 1;
            wave.push(ScheduledModuleEvent {
                entity: nodes[i].0,
                event_name: nodes[i].2.clone(),
                is_game_thread_task: nodes[i].3,
            });
            for &next in &adj[i] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready.push(next);
                }
            }
        }
        waves.push(wave);
    }
    ensure!(
        visited == n,
        "cycle detected across UAF module instances in tick group {tick_group:?}"
    );
    Ok(waves)
}
