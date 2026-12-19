use super::*;
use engine_physics::{PhysicsStamp, QueryView, QueryWorld};

pub use engine_core::time::QueryStamp;

/// Game-side collision data. Views are borrowed, so a system cannot retain an old
/// tree across a write boundary. Only the scoped controller jobs hold an Arc.
#[derive(Default)]
pub struct SceneQueries {
    source: Option<QueryStamp>,
    pub(super) spatial: Arc<QueryWorld>,
}
impl SceneQueries {
    pub fn stamp(&self) -> Option<QueryStamp> {
        self.source
    }
    pub fn spatial(&self) -> QueryView<'_> {
        self.spatial.view()
    }
    fn writer(&mut self) -> &mut QueryWorld {
        Arc::get_mut(&mut self.spatial).expect("controller jobs must join before query edits")
    }
}

/// Events belong to the last *completed* solve, independently of scene query freshness.
#[derive(Default)]
pub struct PhysicsFeedback {
    source: Option<PhysicsStamp>,
    impulses: HashMap<EntityId, engine_physics::StepImpulses>,
}
impl PhysicsFeedback {
    pub fn stamp(&self) -> Option<PhysicsStamp> {
        self.source
    }
    pub(super) fn samples(&self, id: EntityId) -> engine_physics::StepImpulses {
        self.impulses.get(&id).copied().unwrap_or_default()
    }
}

fn collect_impacts(
    world: &World,
    contacts: &[engine_physics::ContactEvent],
    impacts: &mut HashMap<EntityId, engine_physics::StepImpulses>,
) {
    // A heavy resting body can exceed the impulse threshold from gravity alone.
    // Require both closing motion and an incoming source at the contact point.
    const MIN_APPROACH_MPS: f32 = 1.;
    impacts.clear();
    for c in contacts {
        let [va, vb] = c.normal_speeds;
        if c.impulse <= 0. || va + vb < MIN_APPROACH_MPS {
            continue;
        }
        let [a, b] = [c.entity_a, c.entity_b].map(|id| {
            world
                .component::<crate::BoneCollider>(id)
                .map_or(id, |bone| bone.owner)
        });
        if a == b {
            continue;
        }
        for (owner, source, incoming) in [(a, b, vb), (b, a, va)] {
            if incoming < MIN_APPROACH_MPS
                || world
                    .component::<MoverComponent>(owner)
                    .is_some_and(|m| m.state.support == Some(source))
            {
                continue;
            }
            impacts.entry(owner).or_default().record(c);
        }
    }
}

#[test]
fn only_incoming_hits_reach_the_actor_through_bone_contacts() -> Result<()> {
    let mut world = World::new(Default::default(), 2)?;
    let actor = world.spawn(Default::default())?;
    let arm = world.spawn(Default::default())?;
    let floor = world.spawn(Default::default())?;
    let other = world.spawn(Default::default())?;
    world.insert_component(
        arm,
        crate::BoneCollider {
            owner: actor,
            joint: 1,
            weight: 1.,
            stiffness: 0.,
            damping: 0.,
        },
    );
    let mut mover = MoverComponent::new(actor, DVec3::ZERO, Quat::IDENTITY);
    mover.state.support = Some(floor);
    world.insert_component(actor, mover);
    let contact = |a, b, speeds| engine_physics::ContactEvent {
        substep: 1,
        entity_a: a,
        entity_b: b,
        point: DVec3::ZERO,
        normal: Vec3::Y,
        normal_speeds: speeds,
        impulse: 8.,
    };
    let mut impacts = HashMap::new();
    collect_impacts(
        &world,
        &[
            contact(arm, actor, [3., 3.]),   // same owner
            contact(arm, other, [6., 0.]),   // arm hits a static rail
            contact(floor, actor, [4., 2.]), // landing on a rising platform
            contact(other, arm, [0., 0.]),   // sustained load
            contact(arm, other, [-3., 3.]),  // co-moving
        ],
        &mut impacts,
    );
    assert!(!impacts.contains_key(&actor));
    for hit in [contact(other, arm, [4., 0.]), contact(arm, other, [0., 4.])] {
        collect_impacts(&world, &[hit], &mut impacts);
        assert_eq!(impacts[&actor].peak(), 8.);
        assert_eq!(impacts.len(), 1);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct QueryCursor {
    targets: usize,
    teleports: usize,
    shapes: usize,
}
impl QueryCursor {
    fn end(input: &PhysicsInputBuffer) -> Self {
        Self {
            targets: input.pose_targets.len(),
            teleports: input.teleports.len(),
            shapes: input.shape_changes.len(),
        }
    }
}
impl EngineRuntime {
    pub(super) fn receive_physics(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        if let Some(out) = self.physics_thread.collect_previous_output()? {
            frame.timings.physics_solve += out.step_ms;
            frame.contacts += out.contacts.len();
            let prev = std::mem::replace(&mut self.last_physics_output, out);
            self.physics_thread.recycle_output(prev);
            self.single_step_consumed = false;
        } else if self.single_step_consumed {
            // Previous SingleStep already consumed and published its contacts/transforms synchronously.
            // Clear transient event lists so the following frame does not replay impacts or writebacks.
            self.last_physics_output.contacts.clear();
            self.last_physics_output.trigger_events.clear();
            self.single_step_consumed = false;
        }
        Ok(())
    }
    pub(super) fn publish_feedback(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let output = &self.last_physics_output;
        let stamp = output.stamp;
        frame.simulation_stamp = (stamp.submission_frame != 0).then_some(stamp);
        let contact_impulses = &mut self.contact_scratch;
        collect_impacts(&self.world, &output.contacts, contact_impulses);
        let feedback = self.world.resource_mut::<PhysicsFeedback>().unwrap();
        feedback.source = frame.simulation_stamp;
        std::mem::swap(&mut feedback.impulses, contact_impulses);
        let start = Instant::now();
        self.world
            .resource_mut::<SceneQueries>()
            .unwrap()
            .writer()
            .sync_dynamics(output);
        frame.timings.physics_query_sync += start.elapsed().as_secs_f32() * 1000.;
        Ok(())
    }

    pub(super) fn sync_queries(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let queries = self.world.resource_mut::<SceneQueries>().unwrap();
        let time = frame.ctx.time;
        queries
            .writer()
            .sync_inputs(&frame.physics, time.steps.count);
        frame.query_cursor = QueryCursor::end(&frame.physics);
        queries.source = Some(QueryStamp {
            frame_id: time.frame_id,
            steps: time.steps,
        });
        frame.query_stamp = queries.source;
        Ok(())
    }

    pub(super) fn sync_query_edits(&mut self, frame: &mut Frame<'_>) -> Result<()> {
        let input = &frame.physics;
        let cursor = std::mem::replace(&mut frame.query_cursor, QueryCursor::end(input));
        self.world
            .resource_mut::<SceneQueries>()
            .unwrap()
            .writer()
            .sync_edits(
                &input.pose_targets[cursor.targets..],
                &input.teleports[cursor.teleports..],
                &input.shape_changes[cursor.shapes..],
            );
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
        let alpha = frame.ctx.time.steps.alpha;
        for (entity, motor) in self.world.query::<RotationMotor>() {
            let active = self
                .world
                .get_row(entity)
                .is_some_and(|row| row.tags.contains(EntityTags::PHYSICS_ACTIVE));
            if active {
                self.extraction_cache
                    .display
                    .insert(entity, (motor.center, motor.display_rotation(alpha)));
                if motor.is_kinematic_physics {
                    phys_in
                        .pose_targets
                        .push((entity, motor.center, motor.rotation()));
                }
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
            self.publish_feedback(frame)?;
            for &(entity, pos, rot, _) in &self.last_physics_output.dynamic_transforms {
                self.world.set_world_transform(entity, pos, rot, None);
                self.extraction_cache.display.insert(entity, (pos, rot));
            }
            self.single_step_consumed = true;
        }
        Ok(())
    }
}
