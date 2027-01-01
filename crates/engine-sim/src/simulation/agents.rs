//! Sparse work queues. Slot numbers are private to the handle list and
//! are rebuilt after compaction. Cross-frame identity always includes generation.
use super::*;
use crate::AgentController;
use engine_mover::MoverComponent;
use engine_uaf::UafInstance;
use engine_world::{MessageCursor, PhysicsActivityEvent, ResidencyEvent, streaming::chunk_coord};
use std::collections::{BTreeMap, BTreeSet};

#[inline]
fn xz_distance_sq(a: DVec3, b: DVec3) -> f64 {
    let d = a - b;
    d.x * d.x + d.z * d.z
}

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
    cursor: engine_world::DeltaCursor,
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
    // Teleports must reach ECS rows even when a mover outside all active
    // domains will neither simulate nor animate. Keep activity counts unchanged.
    pub(crate) sync_only: Vec<usize>,
    pub work: Vec<usize>,
    pub counts: AgentCounts,
    pub changed: Vec<EntityId>,
    lone_background: Option<(EntityId, f32)>,
    /// UE 5.10 MassLOD 250-bucket count-capped LOD & ±10% staggered tick scheduler.
    pub lod_buckets: engine_world::LodBucketScheduler,
    lod_inputs: Vec<engine_world::LodEntityInput>,
    lod_viewers: Vec<engine_world::LodViewer>,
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
    pub fn refresh(&mut self, w: &mut World, origin: DVec3, sim_cfg: &SimulationActivationConfig) {
        let (roster, rebuild) = self.collect_candidates(w);
        self.collect_wakeups(w, origin, sim_cfg);
        let npcs = roster.ids();
        let counts = self.evaluate_candidates(w, npcs, origin, sim_cfg, rebuild);
        // A recycled roster slot must not inherit its predecessor's time,
        // even when the membership change happened during a pause.
        if self.background.len() == 1 {
            let id = npcs[*self.background.first().unwrap()];
            if self.lone_background.is_none_or(|(owner, _)| owner != id) {
                self.lone_background = Some((id, 0.));
            }
        } else {
            self.lone_background = None;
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
            // A cold actor is already selected for its first palette.
            self.sync_only
                .retain(|i| self.cold.binary_search(i).is_err());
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
        self.cursor = self.cursor.poll(w).commit();
    }

    /// A project may teleport a sleeper in PreSimulation through PreMovement,
    /// after activation selected this frame's workers. Do not advance the
    /// activation cursor: it must still notice a moved sleeper next frame.
    pub(crate) fn collect_late_teleports(&mut self, w: &World, roster: &[EntityId]) {
        let selected = self.sync_only.len();
        let since = self.cursor.poll(w).since();
        if self.work.len() + selected == self.size || since == w.change_tick() {
            return;
        }
        let mut activity = w.column_reader::<AgentActivity>();
        for (id, mover) in w.delta::<MoverComponent>(since).changed() {
            if mover.has_pending_teleport()
                && let Some(a) = activity(id)
                && a.slot < self.size
                && roster.get(a.slot) == Some(&id)
                && self.work.binary_search(&a.slot).is_err()
                && w.has_component::<AgentController>(id)
            {
                self.sync_only.push(a.slot);
            }
        }
        if self.sync_only.len() != selected {
            self.sync_only.sort_unstable();
            self.sync_only.dedup();
        }
    }

    fn collect_candidates(&mut self, w: &mut World) -> (AgentRoster, bool) {
        let mut roster = AgentRoster::snapshot(w);
        let window = self
            .cursor
            .poll(w)
            .messages(&self.residency_cursor)
            .messages(&self.physics_activity_cursor)
            .watch::<AgentPolicy>();
        let since = window.since();
        let rebuild = window.rebuild()
            || self.size != roster.ids().len()
            || window.delta::<AgentActivity>().has_added_or_removed()
            || window.delta::<MoverComponent>().has_added_or_removed()
            || window.delta::<AgentController>().has_added_or_removed()
            || window.delta::<UafInstance>().has_added();
        self.thinking.clear();
        self.candidates.clear();
        self.changed.clear();
        // When `register_runtime_ecs_metadata` is active, `AgentPart` cascades automatically
        // on owner despawn; skip scanning in production and only sweep unregistered test worlds.
        if !w.is_component_registered::<AgentPart>()
            && (rebuild || w.delta::<AgentPart>(since).has_any())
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
            let npcs = std::sync::Arc::make_mut(&mut roster.0);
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
            if w.resource::<AgentRoster>()
                .is_none_or(|r| r.ids() != npcs.as_slice())
            {
                w.insert_resource(roster.clone());
            }
            let npcs = roster.ids();
            let same_world = self.cursor.source() == Some(w.world_id());
            if !same_world {
                self.lone_background = None;
            }
            self.lod_buckets
                .retain_entities(|id| same_world && w.component::<AgentActivity>(id).is_some());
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
            let has_inactive = self.awake.len() != self.size;
            self.candidates.append(&mut self.awake);
            // A checkpoint restore or project edit can move a sleeper while
            // all viewers stand still. Recheck only changed sleeping rows.
            if has_inactive {
                let mut activity = w.column_reader::<AgentActivity>();
                for (id, mover) in w.delta::<MoverComponent>(since).changed() {
                    if let Some(a) = activity(id)
                        && !a.systems.any()
                        && (mover.has_pending_teleport()
                            || (self.cells[a.slot].is_some()
                                && self.resting[a.slot].0 != mover.state.position))
                    {
                        self.candidates.push(a.slot);
                    }
                }
            }
            w.delta::<AgentPolicy>(since).apply(|id, _| {
                if let Some(a) = w.component::<AgentActivity>(id) {
                    self.candidates.push(a.slot);
                }
            });
        }
        // Reading both cursors also advances them on a full rebuild.
        let events = w
            .read_messages(&mut self.physics_activity_cursor)
            .map(|e| e.entity)
            .chain(
                w.read_messages(&mut self.residency_cursor)
                    .map(|e| e.entity),
            );
        if !rebuild {
            self.candidates
                .extend(events.filter_map(|id| w.component::<AgentActivity>(id).map(|a| a.slot)));
        }
        (roster, rebuild)
    }

    fn collect_wakeups(&mut self, w: &World, origin: DVec3, sim_cfg: &SimulationActivationConfig) {
        let cfg = w.config();
        if w.is_resource_changed::<SimulationActivationConfig>(self.cursor.poll(w).since())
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
            let resting = &self.resting;
            self.candidates
                .extend(self.background.iter().copied().filter(|&i| {
                    self.origins
                        .iter()
                        .all(|&o| xz_distance_sq(resting[i].0, o) > outer_sq)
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
                            xz_distance_sq(feet, o)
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
    }

    fn evaluate_candidates(
        &mut self,
        w: &World,
        npcs: &[EntityId],
        origin: DVec3,
        sim_cfg: &SimulationActivationConfig,
        rebuild: bool,
    ) -> AgentCounts {
        let cfg = w.config();
        let bg_sq = f64::from(sim_cfg.background_ai_m).powi(2);
        let mut counts = AgentCounts::default();
        self.candidates.sort_unstable();
        self.candidates.dedup();
        self.sync_only.clear();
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
                    if mover.is_some_and(MoverComponent::has_pending_teleport)
                        && controllers(id).is_some()
                    {
                        self.sync_only.push(slot);
                    }
                    let cell = chunk_coord(feet, cfg.chunk_size_m);
                    self.set_cell(slot, enabled.then_some((cell.x, cell.z)));
                    let nearby = enabled
                        && self
                            .origins
                            .iter()
                            .any(|&o| xz_distance_sq(feet, o) <= bg_sq);
                    self.resting[slot] = (feet, nearby);
                    if nearby {
                        self.background.insert(slot);
                    } else {
                        self.background.remove(&slot);
                    }
                }
            }
        }
        counts
    }

    pub fn tick_background(&mut self, w: &mut World, elapsed_s: f32, dt: f32) {
        self.counts.background_ticks = 0;
        if dt <= 0.0 {
            return;
        }
        let roster = AgentRoster::snapshot(w);
        let npcs = roster.ids();
        // AI without locomotion may update decisions, never transforms or physics.
        for &slot in &self.thinking {
            Self::tick_controller(w, npcs[slot], elapsed_s, dt);
        }
        self.schedule_lod(w, npcs, dt);
        if let Some((id, accumulated)) = &mut self.lone_background {
            *accumulated += dt;
            if *accumulated >= 0.25 {
                let delta = std::mem::take(accumulated);
                self.counts.background_ticks =
                    usize::from(Self::tick_controller(w, *id, elapsed_s, delta));
            }
            return;
        }
        for &slot in &self.background {
            let id = npcs[slot];
            if let Some(state) = self.lod_buckets.state(id)
                && state.should_tick
                && Self::tick_controller(w, id, elapsed_s, state.tick_dt.max(dt))
            {
                self.counts.background_ticks += 1;
            }
        }
    }

    fn tick_controller(w: &mut World, id: EntityId, elapsed_s: f32, dt: f32) -> bool {
        if let Some(position) = w.component::<MoverComponent>(id).map(|m| m.state.position)
            && let Some(controller) = w.component_mut::<AgentController>(id)
        {
            controller.behavior.background(position, elapsed_s, dt);
            return true;
        }
        false
    }

    fn schedule_lod(&mut self, w: &World, npcs: &[EntityId], dt: f32) {
        if self.background.is_empty() && self.awake.is_empty() && self.lod_inputs.is_empty() {
            return;
        }
        let mut cfg = self.lod_buckets.config();
        if cfg.tick_intervals_s[3] > 0.25 {
            cfg.tick_intervals_s[3] = 0.25;
            self.lod_buckets.set_config(cfg);
        }
        // Preserve registration order for equal-distance caps. Dormant slots consume
        // neither a component lookup nor a place in the live LOD histogram.
        self.lod_inputs.clear();
        let mut movers = w.column_reader::<MoverComponent>();
        let mut gather = |slot: usize| {
            let entity = npcs[slot];
            if let Some(m) = movers(entity) {
                self.lod_inputs.push(engine_world::LodEntityInput {
                    entity,
                    position: m.state.position,
                    radius: m.capsule_radius,
                });
            }
        };
        let mut awake = self.awake.iter().copied().peekable();
        for &slot in &self.background {
            while let Some(i) = awake.next_if(|&i| i < slot) {
                gather(i);
            }
            gather(slot);
        }
        awake.for_each(gather);
        self.lod_viewers.clear();
        self.lod_viewers.extend(
            self.origins
                .iter()
                .copied()
                .map(engine_world::LodViewer::omnidirectional),
        );
        self.lod_buckets
            .update(&self.lod_viewers, &self.lod_inputs, dt);
    }

    pub fn reduced(&mut self) {
        self.counts.active -= 1;
        self.counts.reduced += 1;
    }
}
