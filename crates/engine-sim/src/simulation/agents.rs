//! Sparse work queues. Slot numbers are private to the handle list and
//! are rebuilt after compaction. Cross-frame identity always includes generation.
use super::*;
use crate::AgentController;
use engine_mover::MoverComponent;
use engine_uaf::UafInstance;
use engine_world::{MessageCursor, PhysicsActivityEvent, ResidencyEvent, streaming::chunk_coord};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Clone, Copy, Debug)]
pub struct AgentCounts {
    /// Full-rate agents with at least one enabled domain, excluding reduced poses.
    pub active: usize,
    pub physics: usize,
    pub animation: usize,
    pub mover: usize,
    pub ai: usize,
    pub reduced: usize,
    pub background: usize,
    pub dormant: usize,
    pub checked: usize,
    pub cold: usize,
    pub background_ticks: usize,
}

#[derive(Default)]
pub struct AgentSets {
    world_id: u64,
    tick: u64,
    size: usize,
    origins: Vec<DVec3>,
    // Only sleeping actors need a wakeup index. Moving actors are always candidates.
    sleeping: BTreeMap<i32, BTreeMap<i32, BTreeSet<usize>>>,
    cells: Vec<Option<(i32, i32)>>,
    resting: Vec<(DVec3, bool)>,
    awake: Vec<usize>,
    background: BTreeSet<usize>,
    cold: Vec<usize>,
    candidates: Vec<usize>,
    activity_edits: Vec<(EntityId, AgentActivity)>,
    simulation_edits: Vec<(EntityId, SystemActivity)>,
    thinking: Vec<usize>,
    pub work: Vec<usize>,
    pub counts: AgentCounts,
    pub changed: Vec<EntityId>,
    background_time: f32,
    /// UE 5.10 MassLOD 250-bucket count-capped LOD & ±10% staggered tick scheduler.
    pub lod_buckets: engine_world::LodBucketScheduler,
    lod_inputs: Vec<engine_world::LodEntityInput>,
    /// Independent non-destructive message cursors into `World`'s unified structural event bus.
    residency_cursor: MessageCursor<ResidencyEvent>,
    physics_activity_cursor: MessageCursor<PhysicsActivityEvent>,
}

impl AgentSets {
    fn set_cell(&mut self, slot: usize, next: Option<(i32, i32)>) {
        let prev = std::mem::replace(&mut self.cells[slot], next);
        if prev == next {
            return;
        }
        if let Some((x, z)) = prev {
            let row = self.sleeping.get_mut(&z).unwrap();
            let set = row.get_mut(&x).unwrap();
            set.remove(&slot);
            if set.is_empty() {
                row.remove(&x);
            }
            if row.is_empty() {
                self.sleeping.remove(&z);
            }
        }
        if let Some((x, z)) = next {
            self.sleeping
                .entry(z)
                .or_default()
                .entry(x)
                .or_default()
                .insert(slot);
        }
    }
    pub fn refresh(
        &mut self,
        w: &mut World,
        origin: DVec3,
        sim_cfg: &SimulationActivationConfig,
    ) {
        let mut roster = w
            .remove_resource::<AgentRoster>()
            .unwrap_or_default();
        self.refresh_with_roster(w, &mut roster.0, origin, sim_cfg);
        w.insert_resource(roster);
    }

    fn refresh_with_roster(
        &mut self,
        w: &mut World,
        npcs: &mut Vec<EntityId>,
        origin: DVec3,
        sim_cfg: &SimulationActivationConfig,
    ) {
        let missed_messages = w.messages_missed(&self.residency_cursor)
            || w.messages_missed(&self.physics_activity_cursor);
        let residency_events: Vec<EntityId> = w
            .read_messages(&mut self.residency_cursor)
            .map(|ev| ev.entity)
            .collect();
        let physics_events: Vec<EntityId> = w
            .read_messages(&mut self.physics_activity_cursor)
            .map(|ev| ev.entity)
            .collect();
        let sim_cfg_changed = w.is_resource_changed::<SimulationActivationConfig>(self.tick);

        let rebuild = self.world_id != w.world_id()
            || self.size != npcs.len()
            || missed_messages
            || w.delta::<AgentActivity>(self.tick).has_added_or_removed()
            || w.delta::<MoverComponent>(self.tick).has_added_or_removed()
            || w.delta::<AgentController>(self.tick).has_added_or_removed()
            || w.delta::<UafInstance>(self.tick).has_added()
            || w.delta::<AgentPolicy>(self.tick).is_overflowed();
        let cfg = w.config();
        let mut counts = AgentCounts::default();
        self.thinking.clear();
        self.candidates.clear();
        self.changed.clear();
        // When `register_runtime_ecs_metadata` is active, `AgentPart` cascades automatically
        // on owner despawn; skip scanning in production and only sweep unregistered test worlds.
        if !w.is_component_registered::<AgentPart>()
            && (rebuild || w.delta::<AgentPart>(self.tick).has_any())
        {
            let retired: Vec<_> = w
                .query::<AgentPart>()
                .filter_map(|(id, p)| (!w.is_alive(p.0)).then_some(id))
                .collect();
            for id in retired {
                w.despawn(id);
            }
        }
        if rebuild {
            // Keep the registration order of the survivors. Pending actors
            // arrive from cell pages in arbitrary order and have no slot yet.
            let mut previous_slot = 0;
            npcs.retain(|&id| {
                let keep = w
                    .component::<AgentActivity>(id)
                    .is_some_and(|a| a.slot == previous_slot);
                previous_slot += 1;
                keep
            });
            let base = npcs.len();
            npcs.extend(
                w.query::<AgentActivity>()
                    .filter_map(|(id, a)| (a.slot == usize::MAX).then_some(id)),
            );
            npcs[base..].sort_unstable_by_key(|id| id.to_u64());
            self.world_id = w.world_id();
            self.size = npcs.len();
            self.cells.clear();
            self.cells.resize(self.size, None);
            self.resting.resize(self.size, Default::default());
            self.sleeping.clear();
            self.background.clear();
            self.awake.clear();
            self.cold.clear();
            self.candidates.extend(0..self.size);
            self.cold.extend((0..self.size).filter(|&i| {
                w.component::<UafInstance>(npcs[i])
                    .is_some_and(|a| a.palette.is_empty())
            }));
        } else {
            self.candidates.append(&mut self.awake);
            w.delta::<AgentPolicy>(self.tick).apply(|id, _| {
                if let Some(a) = w.component::<AgentActivity>(id) {
                    self.candidates.push(a.slot);
                }
            });
            for id in physics_events.into_iter().chain(residency_events) {
                if let Some(a) = w.component::<AgentActivity>(id) {
                    self.candidates.push(a.slot);
                }
            }
        }
        if sim_cfg_changed
            || self.origins.first() != Some(&origin)
            || self.origins[1..] != *w.simulation_origins()
        {
            self.origins.clear();
            self.origins.push(origin);
            self.origins.extend_from_slice(w.simulation_origins());
            // Include the old background ring even after a large teleport.
            let max_enter = sim_cfg.max_agent_enter_m();
            let active_sq = f64::from(max_enter).powi(2);
            let outer_sq = f64::from(sim_cfg.background_ai_m).powi(2);
            let distance = |p: DVec3, o: DVec3| {
                let d = p - o;
                d.x * d.x + d.z * d.z
            };
            let resting = &self.resting;
            self.candidates
                .extend(self.background.iter().copied().filter(|&i| {
                    self.origins
                        .iter()
                        .all(|&o| distance(resting[i].0, o) > outer_sq)
                }));
            let radius = DVec3::splat(f64::from(sim_cfg.background_ai_m.max(max_enter)));
            for &o in &self.origins {
                let min = chunk_coord(o - radius, cfg.chunk_size_m);
                let max = chunk_coord(o + radius, cfg.chunk_size_m);
                for (_, row) in self.sleeping.range(min.z..=max.z) {
                    for (_, slots) in row.range(min.x..=max.x) {
                        // Only actors that crossed a ring need an ECS lookup.
                        self.candidates.extend(slots.iter().copied().filter(|&i| {
                            let (feet, background) = resting[i];
                            distance(feet, o)
                                <= if background {
                                    active_sq
                                } else {
                                    outer_sq.max(active_sq)
                                }
                        }));
                    }
                }
            }
        }
        self.candidates.sort_unstable();
        self.candidates.dedup();
        self.activity_edits.clear();
        self.simulation_edits.clear();
        {
            let mut activity = w.column_reader::<AgentActivity>();
            let mut movers = w.column_reader::<MoverComponent>();
            let mut controllers = w.column_reader::<AgentController>();
            let mut policies = w.column_reader::<AgentPolicy>();
            for i in 0..self.candidates.len() {
                let slot = self.candidates[i];
                let id = npcs[slot];
                let prev = activity(id);
                let was = prev.map_or(SystemActivity::NONE, |a| a.systems);
                let mover = movers(id);
                let feet = mover.map_or(DVec3::ZERO, |m| m.state.position);
                let enabled = w.is_entity_activated(id)
                    && mover.is_some()
                    && controllers(id).is_some()
                    && policies(id).is_none_or(|p| p.enabled);
                let systems = if enabled {
                    sim_cfg.evaluate_agent(feet, origin, w.simulation_origins(), was)
                } else {
                    SystemActivity::NONE
                };
                counts.physics += usize::from(systems.physics);
                counts.animation += usize::from(systems.animation);
                counts.mover += usize::from(systems.mover);
                counts.ai += usize::from(systems.ai);
                if systems.ai && !systems.mover {
                    self.thinking.push(slot);
                }
                let ground = mover.and_then(|m| m.state.support);
                if prev.is_none_or(|p| {
                    p.slot != slot
                        || p.systems != systems
                        || p.resumed
                        || p.pose_resumed
                        || p.ground != ground
                }) {
                    let support = match prev {
                        Some(p) if p.ground == ground => p.support,
                        _ => ground.and_then(|id| w.authored_cell(id)),
                    };
                    self.activity_edits.push((
                        id,
                        AgentActivity {
                            slot,
                            systems,
                            resumed: systems.mover && !was.mover,
                            pose_resumed: systems.animation && !was.animation,
                            support,
                            ground,
                        },
                    ));
                }
                if rebuild || systems.physics != was.physics {
                    self.changed.push(id);
                }
                if rebuild || prev.is_none_or(|p| p.systems != systems) {
                    self.simulation_edits.push((id, systems));
                }
                if systems.any() {
                    self.awake.push(slot);
                    if self.cells[slot].is_some() {
                        self.set_cell(slot, None);
                        self.background.remove(&slot);
                    }
                } else {
                    let cell = chunk_coord(feet, cfg.chunk_size_m);
                    self.set_cell(slot, enabled.then_some((cell.x, cell.z)));
                    let nearby = enabled
                        && self.origins.iter().any(|o| {
                            let d = feet - *o;
                            d.x * d.x + d.z * d.z <= f64::from(sim_cfg.background_ai_m).powi(2)
                        });
                    self.resting[slot] = (feet, nearby);
                    if nearby {
                        self.background.insert(slot);
                    } else {
                        self.background.remove(&slot);
                    }
                }
            }
        }
        for (id, activity) in self.activity_edits.drain(..) {
            w.insert_component(id, activity);
        }
        for (id, active) in self.simulation_edits.drain(..) {
            w.set_entity_activity(id, active);
        }
        // Skip our own self-emitted `PhysicsActivityEvent`s without affecting sibling consumers
        // (`BodyBindings`, `physical::reconcile`), which read through independent `MessageCursor`s.
        let _ = w.read_messages(&mut self.physics_activity_cursor).count();
        self.cold.retain(|&i| {
            w.component::<UafInstance>(npcs[i])
                .is_some_and(|a| a.palette.is_empty())
        });
        self.work.clear();
        self.work.extend_from_slice(&self.awake);
        if !self.cold.is_empty() {
            self.work.extend_from_slice(&self.cold);
            self.work.sort_unstable();
            self.work.dedup();
        }
        self.counts = AgentCounts {
            active: self.awake.len(),
            reduced: 0,
            background: self.background.len(),
            dormant: self.size - self.awake.len() - self.background.len(),
            checked: self.candidates.len(),
            cold: self.cold.len(),
            ..counts
        };
        self.tick = w.change_tick();
    }
    pub fn tick_background(&mut self, w: &mut World, elapsed_s: f32, dt: f32) {
        let roster = w.remove_resource::<AgentRoster>().unwrap_or_default();
        self.tick_background_with_roster(w, &roster.0, elapsed_s, dt);
        w.insert_resource(roster);
    }

    fn tick_background_with_roster(
        &mut self,
        w: &mut World,
        npcs: &[EntityId],
        elapsed_s: f32,
        dt: f32,
    ) {
        // Full-rate AI without locomotion may update internal decisions but
        // cannot integrate transforms or enqueue physics actions.
        if dt > 0. {
            for &i in &self.thinking {
                let id = npcs[i];
                if let Some(pos) = w.component::<MoverComponent>(id).map(|m| m.state.position)
                    && let Some(controller) = w.component_mut::<AgentController>(id)
                {
                    controller.behavior.background(pos, elapsed_s, dt);
                }
            }
        }
        // Step the 250-bucket MassLOD scheduler over live agents so crowd counts stay capped
        // and distant background agents stagger their ticks by ±10% instead of spiking together.
        if !npcs.is_empty() && dt > 0. {
            let mut cfg = self.lod_buckets.config();
            if cfg.tick_intervals_s[3] > 0.25 {
                cfg.tick_intervals_s[3] = 0.25;
                self.lod_buckets.set_config(cfg);
            }
            self.lod_inputs.clear();
            let mut movers = w.column_reader::<MoverComponent>();
            for &id in npcs {
                if let Some(m) = movers(id) {
                    self.lod_inputs.push(engine_world::LodEntityInput {
                        entity: id,
                        position: m.state.position,
                        radius: m.capsule_radius,
                    });
                }
            }
            let viewers: Vec<engine_world::LodViewer> = self
                .origins
                .iter()
                .copied()
                .map(engine_world::LodViewer::omnidirectional)
                .collect();
            self.lod_buckets.update(&viewers, &self.lod_inputs, dt);
        }
        if self.background.is_empty() {
            self.background_time = 0.0;
            self.counts.background_ticks = 0;
            return;
        }
        if self.background.len() > 1 {
            let mut ticked = 0usize;
            for &i in &self.background {
                let id = npcs[i];
                let (should_tick, step_dt) = self
                    .lod_buckets
                    .state(id)
                    .map_or((false, 0.0), |s| (s.should_tick, s.tick_dt));
                if !should_tick {
                    continue;
                }
                if let Some(position) = w.component::<MoverComponent>(id).map(|m| m.state.position)
                    && let Some(controller) = w.component_mut::<AgentController>(id)
                {
                    controller
                        .behavior
                        .background(position, elapsed_s, step_dt.max(dt));
                    ticked += 1;
                }
            }
            self.counts.background_ticks = ticked;
            return;
        }
        self.background_time += dt;
        if self.background_time < 0.25 {
            return;
        }
        let delta = std::mem::take(&mut self.background_time);
        for &i in &self.background {
            let id = npcs[i];
            if let Some(position) = w.component::<MoverComponent>(id).map(|m| m.state.position)
                && let Some(controller) = w.component_mut::<AgentController>(id)
            {
                controller.behavior.background(position, elapsed_s, delta);
            }
        }
        self.counts.background_ticks = self.background.len();
    }
    pub fn reduced(&mut self) {
        self.counts.active -= 1;
        self.counts.reduced += 1;
    }
}
