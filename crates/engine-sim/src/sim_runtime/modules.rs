//! Optional per-agent module callbacks around the batched graph and physics stages.
//! Agents without a module keep the existing direct, grouped pose path.
mod plan;
#[cfg(test)]
mod tests;

use super::*;
use anyhow::ensure;
use engine_uaf::{
    ModuleEventKind, ModuleTaskContext, ScheduledModuleEvent, TickGroup, UafModuleInstance,
};
use plan::{Plan, Wave};

/// Motion and pose data for one animation event. No references into the mutable
/// world, worker scratch or the previous frame escape the callback.
pub struct AnimationModuleFrame<'a> {
    pub time: FrameTime,
    pub feedback: &'a PhysicsAnimFeedback,
    /// Skin matrices after pose publication. At PostPhysics these include the
    /// latest synchronized physical blend, also used by attachments.
    pub palette: Option<&'a [Mat4]>,
    actor: ActorAccess<'a>,
}

enum ActorAccess<'a> {
    Read(&'a UafInstance),
    Inputs(&'a mut UafInstance),
}

impl AnimationModuleFrame<'_> {
    pub fn actor(&self) -> &UafInstance {
        match &self.actor {
            ActorAccess::Inputs(actor) => actor,
            ActorAccess::Read(actor) => actor,
        }
    }

    /// Presentation inputs may be edited only before this frame's Update.
    /// Fixed-step graphs get their inputs from AgentBehavior::animation_step.
    pub fn presentation_inputs(&mut self) -> Option<&mut UafInstance> {
        match &mut self.actor {
            ActorAccess::Inputs(actor) if actor.simulation().is_none() => Some(actor),
            _ => None,
        }
    }
}

type Handler =
    dyn FnMut(&mut ModuleTaskContext<'_>, AnimationModuleFrame<'_>) -> Result<()> + Send + Sync;

/// Optional ECS component. Install alongside the matching UafInstance.
/// A handler is exclusive to its actor and may execute on worker threads.
pub struct AnimationModule {
    instance: UafModuleInstance,
    handler: Box<Handler>,
    last_frame: Option<u64>,
}

impl AnimationModule {
    pub fn new(
        instance: UafModuleInstance,
        handler: impl FnMut(&mut ModuleTaskContext<'_>, AnimationModuleFrame<'_>) -> Result<()>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            instance,
            handler: Box::new(handler),
            last_frame: None,
        }
    }

    pub fn instance(&self) -> &UafModuleInstance {
        &self.instance
    }
    pub fn instance_mut(&mut self) -> &mut UafModuleInstance {
        &mut self.instance
    }
    /// Last frame that reached EndTick, including publication of outputs.
    pub fn last_frame(&self) -> Option<u64> {
        self.last_frame
    }
}

#[derive(Default)]
pub(super) struct ModuleDispatch {
    members: Vec<(EntityId, u64)>,
    inputs: Vec<usize>,
    plan: Option<Plan>,
}

impl SimRuntime {
    pub(super) fn prepare_animation_modules(&mut self, frame: &Frame<'_>) -> Result<()> {
        let dispatch = &mut self.modules;
        dispatch.members.clear();
        dispatch.inputs.clear();
        if frame.ctx.dt() <= 0. {
            return Ok(());
        }
        if self.world.query::<AnimationModule>().next().is_none() {
            dispatch.plan = None;
            return Ok(());
        }
        {
            let roster = simulation::AgentRoster::snapshot(&self.world);
            let mut modules = self.world.column_reader::<AnimationModule>();
            for (index, input) in self.animation.inputs.iter().enumerate() {
                if input.cold {
                    continue;
                }
                let id = roster.ids()[input.index];
                let Some(module) = modules(id) else { continue };
                let instance = module.instance();
                if !instance.is_enabled() {
                    continue;
                }
                ensure!(
                    id == instance.entity()
                        && self
                            .world
                            .component::<UafInstance>(id)
                            .is_some_and(|a| a.entity == id),
                    "UAF owner mismatch on {id:?} for module '{}'",
                    instance.module().name()
                );
                dispatch.members.push((id, instance.schedule_id()));
                dispatch.inputs.push(index);
            }
        }
        if dispatch.inputs.is_empty() {
            dispatch.plan = None;
            return Ok(());
        }
        if let Some(plan) = &dispatch.plan
            && plan.current(&dispatch.members, &self.world_graph)?
        {
            return self.run_animation_modules(frame, TickGroup::PrePhysics);
        }
        dispatch.plan = Some(Plan::compile(
            &dispatch.members,
            &self.world,
            &self.world_graph,
        )?);
        self.run_animation_modules(frame, TickGroup::PrePhysics)
    }

    pub(super) fn run_animation_modules(
        &mut self,
        frame: &Frame<'_>,
        group: TickGroup,
    ) -> Result<()> {
        if self.modules.inputs.is_empty() {
            return Ok(());
        }
        let plan = self
            .modules
            .plan
            .as_ref()
            .context("missing UAF tick plan")?;
        let view = DispatchView {
            group,
            time: frame.ctx.time,
            dt: frame.ctx.dt(),
            skins: &frame.skins,
            animation: &self.animation,
            inputs: &self.modules.inputs,
        };
        for wave in &plan.groups[group as usize] {
            view.run(wave, &mut self.world, &self.workers)?;
        }
        Ok(())
    }
}

struct DispatchView<'a> {
    group: TickGroup,
    time: FrameTime,
    dt: f32,
    skins: &'a [Mat4],
    animation: &'a AnimationScratch,
    inputs: &'a [usize],
}

type Row<'a, A> = Option<(&'a mut AnimationModule, A)>;

impl DispatchView<'_> {
    fn run(&self, wave: &Wave, world: &mut World, workers: &WorkerPool) -> Result<()> {
        if wave.writable {
            let mut rows = world.select_pair_mut::<AnimationModule, UafInstance>(&wave.owners)?;
            self.dispatch(wave, &mut rows, workers, |a| ActorAccess::Inputs(a))
        } else {
            let mut rows =
                world.select_mut_with_ref::<AnimationModule, UafInstance>(&wave.owners)?;
            self.dispatch(wave, &mut rows, workers, |a| ActorAccess::Read(a))
        }
    }

    fn dispatch<A: Send>(
        &self,
        wave: &Wave,
        rows: &mut [Row<'_, A>],
        workers: &WorkerPool,
        access: fn(&mut A) -> ActorAccess<'_>,
    ) -> Result<()> {
        let result = (|| {
            let (serial, parallel) = rows.split_at_mut(wave.serial);
            let (gt, other) = wave.events.split_at(wave.serial);
            self.execute(serial, gt, access)?;
            if parallel.len() < 16 || workers.total_slots() <= 1 {
                self.execute(parallel, other, access)?;
            } else {
                let grain = parallel.len().div_ceil(2 * workers.total_slots()).max(8);
                let mut replies = Vec::new();
                replies.resize_with(parallel.len().div_ceil(grain), || Ok(()));
                workers.scoped_dag(|dag| {
                    for ((batch, events), reply) in parallel
                        .chunks_mut(grain)
                        .zip(other.chunks(grain))
                        .zip(&mut replies)
                    {
                        dag.add(
                            "AnimationModule",
                            engine_jobs::JobPriority::Normal,
                            move |_| {
                                *reply = self.execute(batch, events, access);
                            },
                        );
                    }
                })?;
                for reply in replies {
                    reply?;
                }
            }
            Ok(())
        })();
        // EndTick is a per-owner commit. Drain completed peers even if another
        // callback failed. An action must never appear in a later frame.
        for (module, _) in rows.iter_mut().flatten() {
            module.instance.flush_main_thread_actions();
        }
        result
    }

    fn execute<A>(
        &self,
        rows: &mut [Row<'_, A>],
        events: &[(usize, ScheduledModuleEvent)],
        access: fn(&mut A) -> ActorAccess<'_>,
    ) -> Result<()> {
        for (row, (slot, event)) in rows.iter_mut().zip(events) {
            let (module, actor) = row
                .as_mut()
                .with_context(|| format!("UAF owner {:?} retired during a tick", event.entity))?;
            let feedback = &self.animation.inputs[self.inputs[*slot]].physics;
            let palette = if self.group == TickGroup::PrePhysics {
                None
            } else if let Some(&(first, count)) =
                self.animation.publication.current.get(&event.entity)
            {
                let start = first as usize;
                Some(
                    self.skins
                        .get(start..start + count as usize)
                        .context("UAF skin range outside current frame")?,
                )
            } else {
                None
            };
            let revision = module.instance.variables().output_revision();
            module.instance.run_scheduled(event, self.dt, |ctx| {
                let view = AnimationModuleFrame {
                    time: self.time,
                    feedback,
                    palette,
                    actor: access(actor),
                };
                ensure!(
                    view.actor().entity == event.entity,
                    "UAF actor changed during tick on {:?}",
                    event.entity
                );
                (module.handler)(ctx, view)
            })?;
            if module.instance.variables().output_revision() != revision {
                module.last_frame = Some(self.time.frame_id);
            }
        }
        Ok(())
    }
}
