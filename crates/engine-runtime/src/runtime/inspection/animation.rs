//! A single, on-demand read of the last published CPU animation state.
//! Never advance a clock or evaluate a pose to satisfy an inspection request.
use super::EngineRuntime;
use engine_core::{AssetId, EntityId};
use engine_sim::{AgentActivity, AnimationEvents, AnimationModule, SceneControls};
use engine_telemetry::commands::InspectAnimation;
use engine_uaf::{MotionBank, SearchOutcome, SelectionReason, UafInstance};
use engine_world::{SkeletonComponent, SkinComponent, World};

#[cfg(test)]
mod tests;

const MAX_ITEMS: usize = 4;

impl EngineRuntime {
    pub(crate) fn inspect_animation(&self, target: InspectAnimation) -> String {
        describe(
            &self.sim.world,
            self.sim.frame_time().frame_id,
            self.studio.selected_entity,
            target,
            |id| {
                self.sim
                    .locomotion_sets
                    .get(&id)
                    .map(|(bank, _)| bank.as_ref())
            },
        )
    }
}

fn handle(id: EntityId) -> String {
    format!("#{}:g{}", id.index, id.generation)
}

fn describe<'a>(
    world: &World,
    frame: u64,
    selected: Option<EntityId>,
    target: InspectAnimation,
    bank_for: impl FnOnce(AssetId) -> Option<&'a MotionBank>,
) -> String {
    let requested = match target {
        InspectAnimation::Player => {
            let Some(controls) = world.resource::<SceneControls>() else {
                return "UAF: no controlled player. Use anim.inspect selected or an entity handle."
                    .into();
            };
            controls.actor
        }
        InspectAnimation::Selected => {
            let Some(id) = selected else {
                return "UAF: select an entity in ui chunks first.".into();
            };
            id
        }
        InspectAnimation::Entity { index, generation } => EntityId::new(index, generation),
    };
    if !world.is_alive(requested) {
        return format!("UAF {} is stale or not resident.", handle(requested));
    }
    // A skinned part can share a pose owned by a different entity generation.
    let id = world
        .component::<SkinComponent>(requested)
        .map_or(requested, |skin| skin.pose_source);
    let mut lines = vec![format!("UAF {}  frame={frame}", handle(requested))];
    if id != requested {
        if !world.is_alive(id) {
            return format!(
                "UAF {} has stale pose source {}.",
                handle(requested),
                handle(id)
            );
        }
        lines[0].push_str(&format!("  pose source={}", handle(id)));
    }
    match world.component::<UafInstance>(id) {
        Some(actor) if actor.entity == id => {
            let active = world
                .component::<AgentActivity>(id)
                .map(|a| a.systems.animation);
            let bank = world
                .component::<SkeletonComponent>(id)
                .map(|s| s.0)
                .filter(|s| s.is_valid())
                .and_then(bank_for);
            describe_pose(&mut lines, actor, active, bank);
        }
        Some(_) => lines.push("UafInstance owner mismatch".into()),
        None => lines.push("No UafInstance bound".into()),
    }
    describe_module(
        &mut lines,
        world.component::<AnimationModule>(id),
        id,
        frame,
    );
    describe_notifies(&mut lines, world.resource::<AnimationEvents>(), id, frame);
    lines.join("\n")
}

fn describe_pose(
    lines: &mut Vec<String>,
    actor: &UafInstance,
    active: Option<bool>,
    bank: Option<&MotionBank>,
) {
    let update = &actor.last_update;
    let eval = &actor.last_evaluation;
    let generation = actor.graph_generation();
    let step = actor.simulation().map_or_else(
        || "display".to_owned(),
        |s| {
            s.latest().map_or_else(
                || "fixed pending".to_owned(),
                |v| format!("step={}", v.step_id),
            )
        },
    );
    let state = match active {
        Some(true) => "active",
        Some(false) => "sleeping",
        None => "unmanaged",
    };
    lines.push(format!(
        "graph={}  {}  state={}  update={} eval={}  {step}",
        generation.map_or_else(|| "unbound".to_owned(), |g| g.to_string()),
        state,
        label(&actor.graph.state.name()),
        update.revision,
        eval.revision,
    ));
    // A newly installed graph must never interpret the previous graph's mask.
    let bound =
        match bank {
            None => {
                lines.push("No motion bank for this skeleton".into());
                None
            }
            Some(b) if generation == Some(b.graph.evaluation().generation()) => {
                lines.push(format!(
                    "active nodes={}  tasks={} samples={} cache hits={}",
                    names(b.graph.evaluation().active_nodes(&update.active)),
                    eval.task_count,
                    eval.samples,
                    eval.cache_hits,
                ));
                lines.push(format!(
                "VM rotations requested={} evaluated={}/{} sampled={} blended={} skipped tasks={}",
                eval.requested_rotations, eval.evaluated_rotations, b.bone_names.len(),
                eval.sampled_rotations, eval.blended_rotations, eval.skipped_tasks
            ));
                Some(b)
            }
            Some(b) => {
                lines.push(format!(
                    "Awaiting bind to graph={}",
                    b.graph.evaluation().generation()
                ));
                None
            }
        };
    if let Some(bank) = bound {
        let mut sequences = bank.graph.evaluation().active_sequences(actor);
        for (node, start, clock) in sequences.by_ref().take(MAX_ITEMS) {
            let clip = clip_at(bank, start)
                .map_or_else(|| "unavailable".to_owned(), |(name, _)| label(name));
            lines.push(format!(
                "sequence={}  clip={clip}  frame={:.3}  phase={:.3}",
                label(node),
                clock.frame,
                clock.phase
            ));
        }
        if sequences.next().is_some() {
            lines.push("more active sequences …".into());
        }
    }
    if actor.decision.reason != SelectionReason::Inactive {
        let sample = actor.current_sample;
        let clip = bound
            .and_then(|b| clip_at(b, sample))
            .map(|(name, offset)| format!("{}+{offset}", label(name)));
        lines.push(format!(
            "base sample={sample}+{:.3}  clip={}  rate={:.2} mirrored={}",
            actor.sample_fraction,
            clip.as_deref().unwrap_or("unavailable"),
            actor.playback_speed,
            actor.mirrored
        ));
        lines.push(motion(actor, bound));
    } else {
        lines.push("motion=inactive".into());
    }
    let count = actor.palette.len();
    let retained = actor.displayed_joint_count();
    let lod = if count == 0 {
        "pending"
    } else if retained < count {
        "reduced"
    } else {
        "full"
    };
    lines.push(format!(
        "display LOD={lod}  joints={retained}/{count}  local FK={}  pose age={:.1}ms",
        actor.solved_joints,
        actor.display_age_s() * 1000.
    ));
}

fn clip_at(bank: &MotionBank, sample: usize) -> Option<(&str, usize)> {
    let clips = bank.clips();
    let (range, name) = clips.get(clips.partition_point(|(r, _)| r.end <= sample))?;
    range
        .contains(&sample)
        .then(|| (name.as_str(), sample - range.start))
}

fn motion(actor: &UafInstance, bank: Option<&MotionBank>) -> String {
    let decision = actor.decision;
    let source = match bank {
        None => "unbound",
        Some(b) if b.pose_search_dimensions().is_some() => "PoseSearch",
        Some(b) if b.kd_tree.is_some() => "legacy KD",
        Some(_) => "clips",
    };
    let database = decision.database.map_or_else(
        || "-".to_owned(),
        |id| {
            bank.and_then(|b| b.database_name(id))
                .map_or_else(|| "retired".to_owned(), label)
        },
    );
    let search = match decision.search {
        SearchOutcome::Skipped => "skipped".to_owned(),
        SearchOutcome::NoIndex => "no index".to_owned(),
        SearchOutcome::NoMatch => "no match".to_owned(),
        SearchOutcome::Candidate(hit) => format!(
            "candidate={} cost={:.4} evaluated={}",
            hit.sample_index, hit.cost, hit.evaluated
        ),
    };
    format!(
        "motion={source}  db={database}  decision={} {:?}  {search}",
        decision.revision, decision.reason
    )
}

fn describe_module(
    lines: &mut Vec<String>,
    module: Option<&AnimationModule>,
    id: EntityId,
    frame: u64,
) {
    let Some(module) = module else {
        lines.push("module=none".into());
        return;
    };
    let instance = module.instance();
    if instance.entity() != id {
        lines.push("module owner mismatch".into());
        return;
    }
    let last = module.last_frame();
    let trace = if last == Some(frame) {
        names(instance.frame_trace().iter().map(|name| name.as_ref()))
    } else {
        "not current".to_owned()
    };
    lines.push(format!(
        "module={} {:?} enabled={} last={} output={} events={trace}",
        label(instance.module().name()),
        instance.init_state(),
        instance.is_enabled(),
        last.map_or_else(|| "never".to_owned(), |n| n.to_string()),
        instance.variables().output_revision()
    ));
}

fn describe_notifies(
    lines: &mut Vec<String>,
    events: Option<&AnimationEvents>,
    id: EntityId,
    frame: u64,
) {
    // Actor-local clocks can retain an older update while asleep. Only use
    // the sorted events actually published for this frame and generation.
    let Some(events) = events.filter(|e| e.frame_id == frame) else {
        lines.push("notifies=not published for this frame".into());
        return;
    };
    let key = (id.index, id.generation);
    let i = events
        .entries
        .partition_point(|(e, _)| (e.index, e.generation) < key);
    let tail = &events.entries[i..];
    let count = tail.partition_point(|(e, _)| *e == id);
    lines.push(format!("notifies={} of {count}", count.min(MAX_ITEMS)));
    for (_, event) in tail.iter().take(count.min(MAX_ITEMS)) {
        let step = event
            .step_id
            .map_or_else(String::new, |id| format!(" step={id}"));
        lines.push(format!(
            "  #{} {}.{} {:?}{step} t={:.3}",
            event.serial,
            label(&event.node),
            label(&event.name),
            event.kind,
            event.fraction
        ));
    }
}

fn names<'a>(mut iter: impl Iterator<Item = &'a str>) -> String {
    let mut list = iter
        .by_ref()
        .take(MAX_ITEMS)
        .map(label)
        .collect::<Vec<_>>()
        .join(", ");
    if iter.next().is_some() {
        list.push_str(", …");
    }
    if list.is_empty() {
        list.push('-');
    }
    list
}

fn label(text: &str) -> String {
    let mut chars = text.chars();
    let mut short: String = chars
        .by_ref()
        .take(48)
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}
