use super::*;
use engine_physics::{PhysicsSceneQuery, PhysicsStamp};

/// Stable per-frame view. No live solver or write access escapes the physics thread.
#[derive(Default)]
pub struct SceneQueries {
    source: Option<PhysicsStamp>,
    pub(super) snapshot: Option<Arc<dyn PhysicsSceneQuery>>,
    impulses: HashMap<EntityId, f32>,
}
impl SceneQueries {
    pub fn source_frame(&self) -> Option<u64> {
        self.source.map(|s| s.submission_frame)
    }
    pub fn stamp(&self) -> Option<PhysicsStamp> {
        self.source
    }
    pub fn spatial(&self) -> Option<&dyn PhysicsSceneQuery> {
        self.snapshot.as_deref()
    }
    pub fn impact(&self, id: EntityId) -> f32 {
        self.impulses.get(&id).copied().unwrap_or_default()
    }
}
impl EngineRuntime {
    pub(super) fn receive_physics(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        if let Some(out) = self.physics_thread.collect_previous_output()? {
            frame.timings.physics_solve += out.step_ms;
            frame.timings.physics_query_clone += out.query_clone_ms;
            frame.contacts += out.contacts.len();
            let prev = std::mem::replace(&mut self.last_physics_output, out);
            self.physics_thread.recycle_output(prev);
        }
        Ok(())
    }
    pub(super) fn publish_queries(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let contact_impulses = &mut self.contact_scratch;
        contact_impulses.clear();
        for c in &self.last_physics_output.contacts {
            for id in [c.entity_a, c.entity_b] {
                let owner = self
                    .world
                    .component::<crate::BoneCollider>(id)
                    .map_or(id, |b| b.owner);
                *contact_impulses.entry(owner).or_default() += c.impulse;
            }
        }
        if self.world.resource::<SceneQueries>().is_none() {
            self.world.insert_resource(SceneQueries::default());
        }
        let queries = self.world.resource_mut::<SceneQueries>().unwrap();
        let stamp = self.last_physics_output.stamp;
        queries.source = (stamp.submission_frame != 0).then_some(stamp);
        frame.query_stamp = queries.source;
        queries.snapshot = self.last_physics_output.query_snapshot.clone();
        std::mem::swap(&mut queries.impulses, contact_impulses);
        Ok(())
    }
    pub(super) fn writeback_physics(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let phys_in = &mut frame.physics;
        self.extraction_cache.display.clear();
        for (i, &(entity, pos, rot, _)) in self
            .last_physics_output
            .dynamic_transforms
            .iter()
            .enumerate()
        {
            let pose = self.last_physics_output.display_pose(i);
            if let Some(reset_pos) = self
                .respawn_policy
                .as_ref()
                .and_then(|policy| policy(entity, pos))
            {
                self.extraction_cache.invalidate_motion(entity);
                phys_in.teleports.push((entity, reset_pos));
                self.world.set_world_transform(entity, reset_pos, rot, None);
            } else {
                self.extraction_cache.display.insert(entity, pose);
                self.world.set_world_transform(entity, pos, rot, None);
            }
        }

        Ok(())
    }
    pub(super) fn bind_bodies(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let anim = &mut self.animation;
        let phys_in = &mut frame.physics;
        crate::physical::reconcile(
            &mut self.world,
            &mut anim.physical,
            &mut anim.binding_tick,
            &self.agents.changed,
        );
        self.bodies.sync(
            &mut self.world,
            &self.assets,
            &self.last_physics_output,
            phys_in,
        );
        for (entity, motor) in self.world.query::<RotationMotor>() {
            if motor.is_kinematic_physics
                && let Some(row) = self.world.get_row(entity)
                && row.tags.contains(EntityTags::PHYSICS_ACTIVE)
            {
                phys_in
                    .kinematic_targets
                    .push((entity, motor.center, motor.rotation()));
            }
        }
        Ok(())
    }
    pub(super) fn submit_physics(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        self.physics_thread
            .submit_step(std::mem::take(&mut frame.physics), frame.ctx.time)?;
        if frame.ctx.time.input.mode() == TimeMode::SingleStep {
            // A debugger step is a fence. Publish the new read view before returning.
            // Respawns and gameplay reactions still run at the next input boundary.
            self.receive_physics(frame)?;
            self.publish_queries(frame)?;
            for &(entity, pos, rot, _) in &self.last_physics_output.dynamic_transforms {
                self.world.set_world_transform(entity, pos, rot, None);
                self.extraction_cache.display.insert(entity, (pos, rot));
            }
        }
        Ok(())
    }
}
