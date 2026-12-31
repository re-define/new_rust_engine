use super::*;

#[test]
fn pose_resume_survives_paused_frames_and_missing_rigs_until_the_first_display_job() -> Result<()> {
    use engine_world::SkeletonComponent;

    for missing_rig in [false, true] {
        let (mut sim, cam) = mixed_actor_scene()?;
        let id = sim.agent_ids()[0];
        let step = |sim: &mut SimRuntime, input| -> Result<()> {
            let out = sim.step_cpu(cam.clone(), input)?;
            sim.recycle_snapshot_buffers(out.snapshot.into_buffers());
            Ok(())
        };
        sim.world
            .component_mut::<UafInstance>(id)
            .unwrap()
            .history
            .request(engine_uaf::HistoryScope::Full);
        for _ in 0..3 {
            step(&mut sim, FrameInput::BENCHMARK)?;
        }
        let actor = sim.agent(id).unwrap().uaf;
        let revision = actor.last_evaluation.revision;
        let samples = actor.history.len();
        assert!(samples >= 2 && !actor.palette.is_empty());
        let skeleton = sim.world.component::<SkeletonComponent>(id).unwrap().0;
        sim.world
            .component_mut::<crate::AgentPolicy>(id)
            .unwrap()
            .enabled = false;
        step(&mut sim, FrameInput::BENCHMARK)?;
        assert!(
            !sim.world
                .component::<AgentActivity>(id)
                .unwrap()
                .systems
                .animation
        );
        sim.world
            .component_mut::<crate::AgentPolicy>(id)
            .unwrap()
            .enabled = true;
        let blocked = if missing_rig {
            sim.world.component_mut::<SkeletonComponent>(id).unwrap().0 = AssetId::INVALID;
            FrameInput::BENCHMARK
        } else {
            FrameInput::interactive(0.1, 0.)
        };
        // The activity edge expires one frame before real work resumes.
        for first in [true, false] {
            step(&mut sim, blocked)?;
            let activity = sim.world.component::<AgentActivity>(id).unwrap();
            assert!(activity.systems.animation);
            assert_eq!(activity.pose_resumed, first);
            let actor = sim.agent(id).unwrap().uaf;
            assert_eq!(actor.last_evaluation.revision, revision);
            assert_eq!(actor.history.len(), samples);
        }
        if missing_rig {
            sim.world.component_mut::<SkeletonComponent>(id).unwrap().0 = skeleton;
        }
        for sample in 1..=2 {
            step(&mut sim, FrameInput::BENCHMARK)?;
            let slot = sim.world.component::<AgentActivity>(id).unwrap().slot;
            let input = sim
                .animation
                .inputs
                .iter()
                .find(|i| i.index == slot)
                .unwrap();
            assert_eq!(input.reset, sample == 1, "missing_rig={missing_rig}");
            let actor = sim.agent(id).unwrap().uaf;
            assert_eq!(actor.history.len(), sample, "missing_rig={missing_rig}");
            assert_eq!(actor.last_evaluation.revision, revision + sample as u64);
        }
    }
    Ok(())
}
