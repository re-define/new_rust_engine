//! Cross-module topological wave scheduler for parallel/serial tick group dispatch.

use super::{
    DependencyTarget, EventDependencyOrdering, ScriptEventPhase, SystemDependency, TickGroup,
    UafModuleInstance,
};
use anyhow::{Context, Result, ensure};
use engine_core::EntityId;
use std::{collections::HashMap, sync::Arc};

/// One scheduled execution unit across a batch of `UafModuleInstance`s for a `TickGroup`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduledModuleEvent {
    pub entity: EntityId,
    pub event_name: Arc<str>,
    pub is_game_thread_task: bool,
    pub(super) index: usize,
    pub(super) schedule_id: u64,
}

/// Compiles cross-actor `SystemDependency` edges (`Prerequisite` / `Subsequent`) and intra-module
/// event order into deterministic topological waves for parallel/serial dispatch in a `TickGroup`.
pub fn schedule_module_waves(
    instances: &[&UafModuleInstance],
    tick_group: TickGroup,
) -> Result<Vec<Vec<ScheduledModuleEvent>>> {
    let mut nodes = Vec::new();
    let mut owners = HashMap::with_capacity(instances.len());
    let mut lookup = HashMap::new();
    for inst in instances.iter().copied().filter(|i| i.is_enabled()) {
        let owner = inst.entity();
        ensure!(
            owners.insert(owner, inst).is_none(),
            "duplicate UAF owner {owner:?}"
        );
        for (index, ev) in inst.module().events().iter().enumerate() {
            if ev.kind.tick_group() != tick_group || !inst.tick_functions()[index].enabled {
                continue;
            }
            lookup.insert((owner, index), nodes.len());
            nodes.push(ScheduledModuleEvent {
                entity: owner,
                event_name: Arc::clone(&ev.name),
                is_game_thread_task: ev.kind.is_game_thread_task(),
                index,
                schedule_id: inst.schedule_id(),
            });
        }
    }

    // A crowd has many nodes but few cross-owner edges. Keep these lists sparse.
    let mut adj = vec![Vec::<usize>::new(); nodes.len()];
    let mut indegree = vec![0usize; nodes.len()];
    let mut add_edge = |from: usize, to: usize| {
        // Duplicate declarations are harmless. Store and release the identical
        // number of edges to avoid quadratic scans of a popular leader.
        adj[from].push(to);
        indegree[to] += 1;
    };
    let mut previous = None;
    for (current, node) in nodes.iter().enumerate() {
        let inst = owners[&node.entity];
        let ev = &inst.module().events()[node.index];
        if let Some((owner, prior)) = previous
            && node.entity == owner
        {
            add_edge(prior, current);
        }
        previous = Some((node.entity, current));
        let mut link = |owner: EntityId, name: &str, prerequisite: bool| -> Result<()> {
            // Weak external reference. A streamed-out owner is not a reason
            // to tick it or to bind an unrelated entity reusing its slot.
            let Some(other) = owners.get(&owner) else {
                return Ok(());
            };
            let index = other.module().event_index(name).with_context(|| {
                format!(
                    "UAF {:?}.{} targets unknown event {owner:?}.{name}",
                    node.entity, ev.name
                )
            })?;
            let other_kind = &other.module().events()[index].kind;
            let here = (tick_group, ev.kind.phase());
            let there = (other_kind.tick_group(), other_kind.phase());
            ensure!(
                if prerequisite {
                    there <= here
                } else {
                    here <= there
                },
                "UAF dependency {:?}.{} and {owner:?}.{name} reverses a tick group or binding phase",
                node.entity,
                ev.name
            );
            if let Some(&other) = lookup.get(&(owner, index)) {
                if prerequisite {
                    add_edge(other, current);
                } else {
                    add_edge(current, other);
                }
            }
            Ok(())
        };
        for dep in &inst.tick_functions()[node.index].system_dependencies {
            link(
                dep.other_entity,
                &dep.other_event,
                dep.kind == SystemDependency::Prerequisite,
            )?;
        }
        for dep in &ev.dependencies {
            if let DependencyTarget::ModuleEvent {
                entity: Some(owner),
                event,
            } = &dep.target
            {
                link(
                    *owner,
                    event,
                    dep.ordering == EventDependencyOrdering::Before,
                )?;
            }
        }
    }

    let mut waves = Vec::new();
    let mut ready = [Vec::new(), Vec::new()];
    let phase = |i: usize| {
        let node = &nodes[i];
        let ev = &owners[&node.entity].module().events()[node.index];
        usize::from(ev.kind.phase() == ScriptEventPhase::Execute)
    };
    let mut waiting = [0; 2];
    for (i, &count) in indegree.iter().enumerate() {
        let p = phase(i);
        waiting[p] += 1;
        if count == 0 {
            ready[p].push(i);
        }
    }
    // No general event can see partially captured inputs, even for modules
    // without bindings or when GT prerequisites need several waves.
    for p in 0..2 {
        while waiting[p] != 0 {
            ensure!(
                !ready[p].is_empty(),
                "cycle in UAF {tick_group:?} at {:?}",
                nodes
                    .iter()
                    .enumerate()
                    .find(|(i, _)| phase(*i) == p && indegree[*i] != 0)
                    .map(|(_, ev)| (ev.entity, &ev.event_name))
            );
            let mut indices = std::mem::take(&mut ready[p]);
            indices.sort_unstable_by_key(|&i| {
                let ev = &nodes[i];
                (ev.entity.index, ev.entity.generation, ev.index)
            });
            waiting[p] -= indices.len();
            let mut wave = Vec::with_capacity(indices.len());
            for i in indices {
                wave.push(nodes[i].clone());
                for &next in &adj[i] {
                    indegree[next] -= 1;
                    if indegree[next] == 0 {
                        ready[phase(next)].push(next);
                    }
                }
            }
            waves.push(wave);
        }
    }
    Ok(waves)
}
